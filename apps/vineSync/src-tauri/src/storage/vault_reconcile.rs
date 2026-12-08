//! P5：显式扫描对账（库为权威，磁盘变化只能通过这里导入）。
//!
//! 两阶段：
//! 1. `preview`：只读扫描主落点，与逻辑树比对，输出 added / removed / modified / conflicts。
//! 2. `apply`：按用户勾选的类别把差异写回逻辑树，**不写任何用户文件**。
//!
//! 安全约束：
//! - 有未物化操作时拒绝 apply（避免对账与物化互相踩踏）；
//! - 扫描复用 `core/scan.rs` 且 `clean_temp = false`；
//! - 删除侧只做软删（`status='deleted'`），真正的物理删除永远走物化引擎。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rusqlite::{params, Connection};

use super::db::Db;
use crate::core::filter::Filter;
use crate::core::scan::scan_with_progress;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileChange {
    /// added / removed / modified
    pub kind: String,
    /// 统一用 '/' 的相对路径
    pub path: String,
    /// dir / file
    pub node_kind: String,
    pub node_id: Option<String>,
    pub old_size: u64,
    pub new_size: u64,
    pub old_mtime_ns: i64,
    pub new_mtime_ns: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileReport {
    pub root_id: String,
    pub root_name: String,
    pub root_path: String,
    pub scanned_files: usize,
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub skipped: usize,
    pub symlinks: usize,
    /// 不允许 apply 的原因（如存在未物化操作）
    pub conflicts: Vec<String>,
    pub changes: Vec<ReconcileChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileApplyOptions {
    pub root_id: String,
    #[serde(default)]
    pub accept_added: bool,
    #[serde(default)]
    pub accept_removed: bool,
    #[serde(default)]
    pub accept_modified: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileApplyResult {
    pub added_files: usize,
    pub added_dirs: usize,
    pub removed: usize,
    pub modified: usize,
}

#[derive(Debug, Clone)]
struct LogicalNode {
    id: String,
    kind: String,
    size: u64,
    mtime_ns: i64,
}

#[derive(Debug, Clone)]
struct DiskEntry {
    size: u64,
    mtime_ns: i64,
    identity: Option<u128>,
}

fn now_str() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

fn normalize(rel: &str) -> String {
    rel.replace('\\', "/")
}

fn read_root(conn: &Connection, root_id: &str) -> Result<(String, String, Vec<String>, Vec<String>), String> {
    conn.query_row(
        "SELECT name, root_path, include_pat, exclude_pat FROM vault_roots WHERE id = ?1",
        params![root_id],
        |r| {
            let name: String = r.get(0)?;
            let path: String = r.get(1)?;
            let inc: String = r.get(2)?;
            let exc: String = r.get(3)?;
            Ok((
                name,
                path,
                inc.lines().filter(|s| !s.trim().is_empty()).map(|s| s.trim().to_string()).collect(),
                exc.lines().filter(|s| !s.trim().is_empty()).map(|s| s.trim().to_string()).collect(),
            ))
        },
    )
    .map_err(|e| format!("读取库根失败: {e}"))
}

fn logical_nodes(conn: &Connection, root_id: &str) -> Result<BTreeMap<String, LogicalNode>, String> {
    let mut st = conn
        .prepare(
            "SELECT primary_rel, id, kind, size, mtime_ns
             FROM vault_nodes WHERE root_id = ?1 AND status = 'inLibrary'",
        )
        .map_err(|e| format!("查询逻辑节点失败: {e}"))?;
    let rows = st
        .query_map(params![root_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                LogicalNode {
                    id: r.get(1)?,
                    kind: r.get(2)?,
                    size: r.get::<_, i64>(3)? as u64,
                    mtime_ns: r.get(4)?,
                },
            ))
        })
        .map_err(|e| format!("读取逻辑节点失败: {e}"))?;
    let mut map = BTreeMap::new();
    for row in rows {
        let (rel, node) = row.map_err(|e| format!("读取逻辑节点失败: {e}"))?;
        map.insert(rel, node);
    }
    Ok(map)
}

type DiskScan = (BTreeMap<String, DiskEntry>, BTreeSet<String>, usize, usize);

fn disk_entries(root_path: &Path, include: &[String], exclude: &[String]) -> Result<DiskScan, String> {
    if !root_path.is_dir() {
        return Err(format!("主落点目录不可读: {}", root_path.display()));
    }
    let filter = Filter::new(include, exclude)?;
    let out = scan_with_progress(root_path, &filter, false, |_| {})
        .map_err(|e| format!("扫描主落点失败: {e}"))?;

    let mut files = BTreeMap::new();
    let mut dirs = BTreeSet::new();
    for (rel, meta) in &out.files {
        let rel = normalize(rel);
        let identity = out.ids.get(rel.as_str()).copied();
        files.insert(
            rel.clone(),
            DiskEntry {
                size: meta.size,
                mtime_ns: meta.mtime_ns,
                identity,
            },
        );
        let mut parts: Vec<&str> = rel.split('/').collect();
        if parts.pop().is_none() {
            continue;
        }
        let mut cur = String::new();
        for p in parts {
            if cur.is_empty() {
                cur = p.to_string();
            } else {
                cur.push('/');
                cur.push_str(p);
            }
            dirs.insert(cur.clone());
        }
    }
    Ok((files, dirs, out.skipped.len(), out.symlinks))
}

/// 只读比对，输出报告。
pub fn preview(conn: &Connection, root_id: &str) -> Result<ReconcileReport, String> {
    let (name, root_path, include, exclude) = read_root(conn, root_id)?;
    let path = Path::new(&root_path);
    let (disk_files, disk_dirs, skipped, symlinks) = disk_entries(path, &include, &exclude)?;
    let lib = logical_nodes(conn, root_id)?;

    let mut changes = Vec::new();
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut modified = 0usize;

    // 磁盘有、库里没有
    for (rel, d) in &disk_files {
        if !lib.contains_key(rel) {
            added += 1;
            changes.push(ReconcileChange {
                kind: "added".into(),
                path: rel.clone(),
                node_kind: "file".into(),
                node_id: None,
                old_size: 0,
                new_size: d.size,
                old_mtime_ns: 0,
                new_mtime_ns: d.mtime_ns,
            });
        }
    }
    for rel in &disk_dirs {
        if !lib.contains_key(rel) {
            added += 1;
            changes.push(ReconcileChange {
                kind: "added".into(),
                path: rel.clone(),
                node_kind: "dir".into(),
                node_id: None,
                old_size: 0,
                new_size: 0,
                old_mtime_ns: 0,
                new_mtime_ns: 0,
            });
        }
    }

    // 库里有、磁盘没有
    for (rel, n) in &lib {
        if !disk_files.contains_key(rel) && !disk_dirs.contains(rel) {
            removed += 1;
            changes.push(ReconcileChange {
                kind: "removed".into(),
                path: rel.clone(),
                node_kind: n.kind.clone(),
                node_id: Some(n.id.clone()),
                old_size: n.size,
                new_size: 0,
                old_mtime_ns: n.mtime_ns,
                new_mtime_ns: 0,
            });
        }
    }

    // 两边都有但元数据不同（只对文件；目录 size 恒为 0）
    for (rel, n) in &lib {
        if let Some(d) = disk_files.get(rel) {
            if n.kind == "file" && (n.size != d.size || n.mtime_ns != d.mtime_ns) {
                modified += 1;
                changes.push(ReconcileChange {
                    kind: "modified".into(),
                    path: rel.clone(),
                    node_kind: "file".into(),
                    node_id: Some(n.id.clone()),
                    old_size: n.size,
                    new_size: d.size,
                    old_mtime_ns: n.mtime_ns,
                    new_mtime_ns: d.mtime_ns,
                });
            }
        }
    }
    changes.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.path.cmp(&b.path)));

    let pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM operations WHERE root_id = ?1 AND status = 'pending'",
            params![root_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let mut conflicts = Vec::new();
    if pending > 0 {
        conflicts.push(format!("有 {pending} 条未物化操作，请先物化或撤销后再对账"));
    }
    if !path.is_dir() {
        conflicts.push(format!("主落点目录不可读: {}", path.display()));
    }

    Ok(ReconcileReport {
        root_id: root_id.to_string(),
        root_name: name,
        root_path,
        scanned_files: disk_files.len(),
        added,
        removed,
        modified,
        skipped,
        symlinks,
        conflicts,
        changes,
    })
}

/// 把勾选的差异写回逻辑树。只读磁盘，不写用户文件。
pub fn apply(conn: &Connection, opts: &ReconcileApplyOptions) -> Result<ReconcileApplyResult, String> {
    let root_id = opts.root_id.trim();
    if !opts.accept_added && !opts.accept_removed && !opts.accept_modified {
        return Err("未选择任何要导入的差异".into());
    }
    let report = preview(conn, root_id)?;
    if !report.conflicts.is_empty() {
        return Err(report.conflicts.join("；"));
    }
    let (_, root_path, include, exclude) = read_root(conn, root_id)?;
    let path = Path::new(&root_path);
    let (disk_files, disk_dirs, _, _) = disk_entries(path, &include, &exclude)?;
    let mut lib = logical_nodes(conn, root_id)?;

    let tx = conn.unchecked_transaction().map_err(|e| format!("开启对账事务失败: {e}"))?;
    let mut result = ReconcileApplyResult {
        added_files: 0,
        added_dirs: 0,
        removed: 0,
        modified: 0,
    };

    // 删除侧：软删节点及整棵子树
    if opts.accept_removed {
        let targets: Vec<String> = report
            .changes
            .iter()
            .filter(|c| c.kind == "removed")
            .filter_map(|c| c.node_id.clone())
            .collect();
        let mut ids: BTreeSet<String> = BTreeSet::new();
        for id in targets {
            let mut st = tx
                .prepare(
                    "WITH RECURSIVE sub(id) AS (
                        SELECT id FROM vault_nodes WHERE id = ?1
                        UNION ALL
                        SELECT n.id FROM vault_nodes n JOIN sub ON n.parent_id = sub.id
                     )
                     SELECT id FROM sub",
                )
                .map_err(|e| format!("查询待删子树失败: {e}"))?;
            let rows = st
                .query_map(params![id], |r| r.get::<_, String>(0))
                .map_err(|e| format!("读取待删子树失败: {e}"))?;
            for nid in rows.flatten() {
                ids.insert(nid);
            }
        }
        for nid in &ids {
            tx.execute(
                "UPDATE vault_nodes SET status = 'deleted' WHERE id = ?1",
                params![nid],
            )
            .map_err(|e| format!("软删节点失败: {e}"))?;
        }
        result.removed = ids.len();
        for c in report.changes.iter().filter(|c| c.kind == "removed") {
            lib.remove(c.path.as_str());
        }
    }

    // 新增侧：先补齐目录（父在子前），再建文件
    if opts.accept_added {
        let mut st = tx
            .prepare(
                "INSERT INTO vault_nodes (id, root_id, parent_id, name, kind, size, mtime_ns,
                     file_id, content_hash, primary_volume_id, primary_rel, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, NULL, NULL,
                     (SELECT volume_id FROM vault_roots WHERE id = ?2), ?6, 'inLibrary')",
            )
            .map_err(|e| format!("准备新增节点失败: {e}"))?;

        for rel in &disk_dirs {
            if lib.contains_key(rel) {
                continue;
            }
            let (parent_rel, name) = match rel.rsplit_once('/') {
                Some((p, n)) => (Some(p), n),
                None => (None, rel.as_str()),
            };
            let parent_id = parent_rel.and_then(|p| lib.get(p)).map(|n| n.id.clone());
            let id = uuid::Uuid::new_v4().to_string();
            st.execute(params![id, root_id, parent_id, name, "dir", rel])
                .map_err(|e| format!("新增目录节点失败: {e}"))?;
            lib.insert(
                rel.clone(),
                LogicalNode {
                    id,
                    kind: "dir".into(),
                    size: 0,
                    mtime_ns: 0,
                },
            );
            result.added_dirs += 1;
        }

        drop(st);
        let mut fst = tx
            .prepare(
                "INSERT INTO vault_nodes (id, root_id, parent_id, name, kind, size, mtime_ns,
                     file_id, content_hash, primary_volume_id, primary_rel, status)
                 VALUES (?1, ?2, ?3, ?4, 'file', ?5, ?6, ?7, NULL,
                     (SELECT volume_id FROM vault_roots WHERE id = ?2), ?8, 'inLibrary')",
            )
            .map_err(|e| format!("准备新增文件失败: {e}"))?;

        for (rel, d) in &disk_files {
            if lib.contains_key(rel) {
                continue;
            }
            let (parent_rel, name) = match rel.rsplit_once('/') {
                Some((p, n)) => (Some(p), n),
                None => (None, rel.as_str()),
            };
            let parent_id = parent_rel.and_then(|p| lib.get(p)).map(|n| n.id.clone());
            let id = uuid::Uuid::new_v4().to_string();
            let identity = d.identity.map(|v| format!("{v:032x}"));
            fst.execute(params![
                id,
                root_id,
                parent_id,
                name,
                d.size as i64,
                d.mtime_ns,
                identity,
                rel
            ])
            .map_err(|e| format!("新增文件节点失败: {e}"))?;
            result.added_files += 1;
        }
        drop(fst);
    }

    // 修改侧：回写大小/时间/文件身份
    if opts.accept_modified {
        let mut st = tx
            .prepare(
                "UPDATE vault_nodes SET size = ?1, mtime_ns = ?2, file_id = ?3 WHERE id = ?4",
            )
            .map_err(|e| format!("准备更新节点失败: {e}"))?;
        for c in report.changes.iter().filter(|c| c.kind == "modified") {
            let Some(id) = c.node_id.as_deref() else { continue };
            let identity = disk_files
                .get(c.path.as_str())
                .and_then(|d| d.identity)
                .map(|v| format!("{v:032x}"));
            st.execute(params![c.new_size as i64, c.new_mtime_ns, identity, id])
                .map_err(|e| format!("更新节点元数据失败: {e}"))?;
            result.modified += 1;
        }
        drop(st);
    }

    // 刷新库统计
    let files: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM vault_nodes WHERE root_id = ?1 AND kind = 'file' AND status = 'inLibrary'",
            params![root_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let dirs: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM vault_nodes WHERE root_id = ?1 AND kind = 'dir' AND status = 'inLibrary'",
            params![root_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    tx.execute(
        "UPDATE vault_roots SET file_count = ?1, dir_count = ?2, last_import_at = ?3 WHERE id = ?4",
        params![files, dirs, now_str(), root_id],
    )
    .map_err(|e| format!("更新库统计失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交对账失败: {e}"))?;
    Ok(result)
}

/// 供 RPC 用：自行打开数据库（不占 GUI 锁）
pub fn preview_at(db_path: &Path, root_id: &str) -> Result<ReconcileReport, String> {
    let db = Db::open(db_path)?;
    preview(db.connection(), root_id)
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::db::Db;
    use crate::storage::vault::{import_vault, status};
    use rusqlite::OptionalExtension;
    use crate::storage::vault_ops;

    struct Fx {
        dir: std::path::PathBuf,
        src: std::path::PathBuf,
        db: Db,
        rid: String,
    }

    fn fixture(tag: &str) -> Fx {
        let dir = std::env::temp_dir().join(format!("vinesync_recon_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("state.db")).unwrap();
        let src = dir.join("data");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"AAAA").unwrap();
        std::fs::write(src.join("sub").join("b.txt"), b"BBBBBB").unwrap();
        let rid = import_vault(db.connection(), "T", &src, "V", &[], &[]).unwrap().root_id;
        Fx { dir, src, db, rid }
    }

    fn find_rel(conn: &Connection, rid: &str, rel: &str) -> bool {
        conn.query_row(
            "SELECT 1 FROM vault_nodes WHERE root_id = ?1 AND primary_rel = ?2",
            params![rid, rel],
            |_| Ok(()),
        )
        .optional()
        .unwrap()
        .is_some()
    }

    #[test]
    fn preview_detects_added_removed_modified() {
        let fx = fixture("preview");
        std::fs::write(fx.src.join("new.txt"), b"NEW").unwrap();
        std::fs::remove_file(fx.src.join("a.txt")).unwrap();
        std::fs::write(fx.src.join("sub").join("b.txt"), b"BBBBBBBBBB").unwrap();

        let r = preview(fx.db.connection(), &fx.rid).unwrap();
        assert_eq!(r.added, 1, "{:#?}", r.changes);
        assert_eq!(r.removed, 1);
        assert_eq!(r.modified, 1);
        assert!(r.conflicts.is_empty());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn apply_only_writes_logical_tree() {
        let fx = fixture("apply");
        std::fs::write(fx.src.join("new.txt"), b"NEW").unwrap();
        std::fs::remove_file(fx.src.join("a.txt")).unwrap();
        std::fs::write(fx.src.join("sub").join("b.txt"), b"BBBBBBBBBB").unwrap();

        let r = apply(
            fx.db.connection(),
            &ReconcileApplyOptions {
                root_id: fx.rid.clone(),
                accept_added: true,
                accept_removed: true,
                accept_modified: true,
            },
        )
        .unwrap();
        assert_eq!(r.added_files, 1);
        assert_eq!(r.removed, 1);
        assert_eq!(r.modified, 1);
        let conn = fx.db.connection();
        assert!(find_rel(conn, &fx.rid, "new.txt"));
        // 磁盘内容完全不变
        assert!(!fx.src.join("a.txt").exists());
        assert_eq!(std::fs::read(fx.src.join("sub").join("b.txt")).unwrap(), b"BBBBBBBBBB");
        assert_eq!(status(conn).unwrap().files, 2);
        // 软删节点仍在表里，只是不在活动树
        assert!(conn
            .query_row(
                "SELECT 1 FROM vault_nodes WHERE primary_rel = 'a.txt' AND status = 'deleted'",
                [],
                |_| Ok(())
            )
            .is_ok());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn pending_ops_block_apply() {
        let fx = fixture("conflict");
        let id: String = fx
            .db
            .connection()
            .query_row(
                "SELECT id FROM vault_nodes WHERE primary_rel = 'a.txt'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        vault_ops::rename_node(fx.db.connection(), &id, "renamed.txt").unwrap();
        let r = preview(fx.db.connection(), &fx.rid).unwrap();
        assert!(!r.conflicts.is_empty());
        assert!(apply(
            fx.db.connection(),
            &ReconcileApplyOptions {
                root_id: fx.rid.clone(),
                accept_added: true,
                accept_removed: false,
                accept_modified: false,
            },
        )
        .is_err());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}
