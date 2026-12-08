//! P6：体验项——回收站、搜索、批量操作、容量面板。
//!
//! 全部只操作 SQLite 逻辑库；回收站是软删节点的视图，
//! 「彻底删除」也只删索引行，不碰用户磁盘文件。

use serde::{Deserialize, Serialize};
use rusqlite::{params, Connection};

use super::vault_ops::{self, VaultOpResult};
use crate::storage::vault::VaultNodeInfo;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecycleItem {
    pub id: String,
    pub root_id: String,
    pub root_name: String,
    pub name: String,
    pub kind: String,
    pub primary_rel: String,
}

/// 回收站自动过期结果（只清索引，不碰磁盘）。
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RecycleExpireResult {
    /// 被清除的节点数（含目录后代）
    pub expired: usize,
    /// 被清除的顶层目录/文件数
    pub groups: usize,
    /// 因删除时间未知或有未物化删除操作而跳过的顶层项数
    pub skipped: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RootCapacity {
    pub id: String,
    pub name: String,
    pub volume_id: String,
    pub files: i64,
    pub dirs: i64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeCapacity {
    pub id: String,
    pub label: String,
    pub role: String,
    pub root_path: String,
    pub capacity_bytes: u64,
    pub free_bytes: u64,
    pub online: bool,
    pub files: i64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultCapacity {
    pub volumes: Vec<VolumeCapacity>,
    pub roots: Vec<RootCapacity>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRequest {
    pub ids: Vec<String>,
    /// copy / move / delete / rename-prefix
    pub op: String,
    #[serde(default)]
    pub new_parent_id: Option<String>,
    #[serde(default)]
    pub new_name_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResult {
    pub done: usize,
    pub results: Vec<VaultOpResult>,
    /// 失败时已成功的操作会被反向撤销，这里记录原因
    pub error: Option<String>,
}

fn subtree_ids(conn: &Connection, id: &str) -> Result<Vec<String>, String> {
    let mut st = conn
        .prepare(
            "WITH RECURSIVE sub(id) AS (
                SELECT id FROM vault_nodes WHERE id = ?1
                UNION ALL
                SELECT n.id FROM vault_nodes n JOIN sub ON n.parent_id = sub.id
             )
             SELECT id FROM sub",
        )
        .map_err(|e| format!("查询子树失败: {e}"))?;
    let rows = st
        .query_map(params![id], |r| r.get::<_, String>(0))
        .map_err(|e| format!("读取子树失败: {e}"))?;
    let mut out = Vec::new();
    for id in rows.flatten() {
        out.push(id);
    }
    Ok(out)
}

fn cancel_pending_ops(conn: &Connection, ids: &[String]) -> Result<(), String> {
    for id in ids {
        conn.execute(
            "UPDATE operations SET status = 'cancelled', applied_at = NULL
             WHERE status = 'pending' AND node_id = ?1 AND kind = 'delete'",
            params![id],
        )
        .map_err(|e| format!("取消待物化删除失败: {e}"))?;
    }
    Ok(())
}

/// 回收站列表。root_id 为空表示全部库根。
pub fn recycle_list(conn: &Connection, root_id: Option<&str>) -> Result<Vec<RecycleItem>, String> {
    let mut st = conn
        .prepare(
            "SELECT n.id, n.root_id, r.name, n.name, n.kind, n.primary_rel
             FROM vault_nodes n JOIN vault_roots r ON r.id = n.root_id
             WHERE n.status = 'deleted' AND (?1 = '' OR n.root_id = ?1)
             ORDER BY n.primary_rel",
        )
        .map_err(|e| format!("查询回收站失败: {e}"))?;
    let rows = st
        .query_map(params![root_id.unwrap_or("")], |r| {
            Ok(RecycleItem {
                id: r.get(0)?,
                root_id: r.get(1)?,
                root_name: r.get(2)?,
                name: r.get(3)?,
                kind: r.get(4)?,
                primary_rel: r.get(5)?,
            })
        })
        .map_err(|e| format!("读取回收站失败: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("读取回收站失败: {e}"))
}

/// 还原软删节点及其子树；同时取消对应的待物化删除操作。
pub fn recycle_restore(conn: &Connection, id: &str) -> Result<usize, String> {
    let ids = subtree_ids(conn, id)?;
    if ids.is_empty() {
        return Err("节点不存在".into());
    }
    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    let mut restored = 0usize;
    for nid in &ids {
        restored += tx
            .execute(
                "UPDATE vault_nodes SET status = 'inLibrary', deleted_at = NULL WHERE id = ?1 AND status = 'deleted'",
                params![nid],
            )
            .map_err(|e| format!("还原节点失败: {e}"))?;
    }
    cancel_pending_ops(&tx, &ids)?;
    tx.commit().map_err(|e| format!("提交还原失败: {e}"))?;
    Ok(restored)
}

/// 彻底删除索引行（不碰磁盘），并取消对应的待物化删除操作。
pub fn recycle_purge(conn: &Connection, id: &str) -> Result<usize, String> {
    let ids = subtree_ids(conn, id)?;
    if ids.is_empty() {
        return Err("节点不存在".into());
    }
    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    cancel_pending_ops(&tx, &ids)?;
    let mut removed = 0usize;
    for nid in &ids {
        removed += tx
            .execute("DELETE FROM vault_nodes WHERE id = ?1", params![nid])
            .map_err(|e| format!("清除节点失败: {e}"))?;
    }
    tx.commit().map_err(|e| format!("提交清除失败: {e}"))?;
    Ok(removed)
}

/// 计算过期分界字符串（与删除时间同格式，字典序即时间序）。
pub fn expiry_cutoff(keep_days: u32) -> String {
    let days = i64::from(keep_days).min(36500);
    (chrono::Local::now() - chrono::Duration::days(days))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// 回收站自动过期：清除删除时间早于 cutoff 的软删节点索引。
///
/// 安全约束：
/// - cutoff 用 `YYYY-MM-DD HH:MM:SS`（与删除时间同格式），保留天数 <= 0 直接跳过。
/// - deleted_at 为空（旧库无法回填时间的节点）一律跳过，不猜测时间。
/// - 顶层项存在未物化的 delete 操作时整棵子树跳过：此时磁盘文件还在，
///   清索引会留下无法撤销的孤儿文件；等物化完成或撤销后再清理。
/// - 只删 vault_nodes 索引行和取消对应 delete 操作，绝不碰用户磁盘文件。
pub fn recycle_expire(
    conn: &Connection,
    keep_days: u32,
    cutoff: &str,
) -> Result<RecycleExpireResult, String> {
    let mut result = RecycleExpireResult::default();
    if keep_days == 0 {
        return Ok(result);
    }

    // 顶层软删项：parent 不是软删节点（子项随父项一起清理，避免重复计数）
    let mut st = conn
        .prepare(
            "SELECT n.id FROM vault_nodes n
             WHERE n.status = 'deleted'
               AND (n.parent_id IS NULL OR NOT EXISTS (
                    SELECT 1 FROM vault_nodes p WHERE p.id = n.parent_id AND p.status = 'deleted'))
             ORDER BY n.id",
        )
        .map_err(|e| format!("查询过期候选失败: {e}"))?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| format!("读取过期候选失败: {e}"))?;
    let mut candidates: Vec<String> = Vec::new();
    for row in rows {
        candidates.push(row.map_err(|e| format!("读取过期候选失败: {e}"))?);
    }
    drop(st);

    for id in candidates {
        let ids = subtree_ids(conn, &id)?;
        if ids.is_empty() {
            continue;
        }
        // 删除时间未知，或子树中还有未物化的删除操作 → 跳过
        let mut time_ok = true;
        {
            let mut st = conn
                .prepare("SELECT deleted_at FROM vault_nodes WHERE id = ?1")
                .map_err(|e| format!("查询删除时间失败: {e}"))?;
            for nid in &ids {
                let deleted_at: Option<String> = st
                    .query_row(params![nid], |r| r.get(0))
                    .map_err(|e| format!("读取删除时间失败: {e}"))?;
                if !deleted_at.is_some_and(|d| !d.is_empty() && d.as_str() <= cutoff) {
                    time_ok = false;
                    break;
                }
            }
        }
        if !time_ok {
            result.skipped += 1;
            continue;
        }
        // failed / cancelled 的 delete 操作同样不能过期：物化中途失败或已撤销时
        // 磁盘文件仍在（或状态不确定），清索引会留下无法追踪的孤儿。
        // 只放行已 applied 或根本没有 delete 操作的节点（对账软删属于后者）。
        let mut unresolved = false;
        {
            let mut st = conn
                .prepare("SELECT 1 FROM operations WHERE status <> 'applied' AND kind = 'delete' AND node_id = ?1 LIMIT 1")
                .map_err(|e| format!("查询未完结删除失败: {e}"))?;
            for nid in &ids {
                if st.exists(params![nid]).map_err(|e| format!("读取未完结删除失败: {e}"))? {
                    unresolved = true;
                    break;
                }
            }
        }
        if unresolved {
            result.skipped += 1;
            continue;
        }

        let tx = conn.unchecked_transaction().map_err(|e| format!("开启过期事务失败: {e}"))?;
        cancel_pending_ops(&tx, &ids)?;
        let mut removed = 0usize;
        for nid in &ids {
            removed += tx
                .execute("DELETE FROM vault_nodes WHERE id = ?1", params![nid])
                .map_err(|e| format!("清除过期节点失败: {e}"))?;
        }
        tx.commit().map_err(|e| format!("提交过期清理失败: {e}"))?;
        result.expired += removed;
        result.groups += 1;
    }

    Ok(result)
}

/// 按名称或相对路径搜索（只搜活动节点）。
pub fn search(conn: &Connection, root_id: Option<&str>, query: &str, limit: i64) -> Result<Vec<VaultNodeInfo>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let mut st = conn
        .prepare(
            "SELECT n.id, n.root_id, n.parent_id, n.name, n.kind, n.size, n.mtime_ns, n.primary_rel,
                    EXISTS(SELECT 1 FROM vault_nodes c WHERE c.parent_id = n.id AND c.status = 'inLibrary')
             FROM vault_nodes n
             WHERE n.status = 'inLibrary' AND (?1 = '' OR n.root_id = ?1)
               AND (instr(lower(n.name), lower(?2)) > 0 OR instr(lower(n.primary_rel), lower(?2)) > 0)
             ORDER BY n.kind DESC, n.name COLLATE NOCASE
             LIMIT ?3",
        )
        .map_err(|e| format!("准备搜索失败: {e}"))?;
    let rows = st
        .query_map(params![root_id.unwrap_or(""), q, limit], |r| {
            Ok(VaultNodeInfo {
                id: r.get(0)?,
                root_id: r.get(1)?,
                parent_id: r.get(2)?,
                name: r.get(3)?,
                kind: r.get(4)?,
                size: r.get::<_, i64>(5)? as u64,
                mtime_ns: r.get(6)?,
                primary_rel: r.get(7)?,
                has_children: r.get::<_, i32>(8)? != 0,
            })
        })
        .map_err(|e| format!("搜索失败: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("读取搜索结果失败: {e}"))
}

/// 批量逻辑操作。任一步失败时，反向撤销本次已成功的操作，避免半批处理。
pub fn batch(conn: &Connection, req: &BatchRequest) -> Result<BatchResult, String> {
    let mut result = BatchResult {
        done: 0,
        results: Vec::new(),
        error: None,
    };
    let mut done_roots: Vec<String> = Vec::new();

    for id in &req.ids {
        let node = match vault_ops::get_node(conn, id)? {
            Some(n) => n,
            None => {
                result.error = Some(format!("节点不存在: {id}"));
                break;
            }
        };
        let one = match req.op.as_str() {
            "copy" => vault_ops::copy_node(conn, id, req.new_parent_id.as_deref(), req.new_name_prefix.as_deref()),
            "move" => vault_ops::move_node(conn, id, req.new_parent_id.as_deref(), req.new_name_prefix.as_deref()),
            "delete" => vault_ops::delete_node(conn, id),
            "rename-prefix" => {
                let prefix = req.new_name_prefix.as_deref().unwrap_or("");
                vault_ops::rename_node(conn, id, &format!("{prefix}{}", node.name))
            }
            other => {
                result.error = Some(format!("不支持的批量操作: {other}"));
                break;
            }
        };
        match one {
            Ok(r) => {
                done_roots.push(node.root_id.clone());
                result.results.push(r);
                result.done += 1;
            }
            Err(e) => {
                result.error = Some(e);
                break;
            }
        }
    }

    if result.error.is_some() {
        for root in done_roots.iter().rev() {
            let _ = vault_ops::undo_last(conn, root);
        }
        result.done = 0;
        result.results.clear();
    }
    Ok(result)
}

/// 容量面板：按卷和库根汇总活动文件大小。
pub fn capacity(conn: &Connection) -> Result<VaultCapacity, String> {
    let mut st = conn
        .prepare(
            "SELECT serial AS id, label, role, root_path, capacity_bytes, free_bytes, online
             FROM volumes ORDER BY role, label",
        )
        .map_err(|e| format!("查询卷失败: {e}"))?;
    let rows = st
        .query_map([], |r| {
            Ok(VolumeCapacity {
                id: r.get(0)?,
                label: r.get(1)?,
                role: r.get(2)?,
                root_path: r.get(3)?,
                capacity_bytes: r.get::<_, i64>(4)? as u64,
                free_bytes: r.get::<_, i64>(5)? as u64,
                online: r.get::<_, i32>(6)? != 0,
                files: 0,
                bytes: 0,
            })
        })
        .map_err(|e| format!("读取卷失败: {e}"))?;
    let mut volumes: Vec<VolumeCapacity> = rows.collect::<Result<_, _>>().map_err(|e| format!("读取卷失败: {e}"))?;

    let mut rst = conn
        .prepare(
            "SELECT r.id, r.name, r.volume_id,
                    (SELECT COUNT(*) FROM vault_nodes n WHERE n.root_id = r.id AND n.kind = 'file' AND n.status = 'inLibrary'),
                    (SELECT COUNT(*) FROM vault_nodes n WHERE n.root_id = r.id AND n.kind = 'dir' AND n.status = 'inLibrary'),
                    (SELECT COALESCE(SUM(n.size), 0) FROM vault_nodes n WHERE n.root_id = r.id AND n.kind = 'file' AND n.status = 'inLibrary')
             FROM vault_roots r ORDER BY r.name",
        )
        .map_err(|e| format!("查询库容量失败: {e}"))?;
    let rows = rst
        .query_map([], |r| {
            Ok(RootCapacity {
                id: r.get(0)?,
                name: r.get(1)?,
                volume_id: r.get(2)?,
                files: r.get(3)?,
                dirs: r.get(4)?,
                bytes: r.get::<_, i64>(5)? as u64,
            })
        })
        .map_err(|e| format!("读取库容量失败: {e}"))?;
    let roots: Vec<RootCapacity> = rows.collect::<Result<_, _>>().map_err(|e| format!("读取库容量失败: {e}"))?;

    let mut total_bytes = 0u64;
    for root in &roots {
        total_bytes = total_bytes.saturating_add(root.bytes);
        if let Some(v) = volumes.iter_mut().find(|v| v.id == root.volume_id) {
            v.files += root.files;
            v.bytes = v.bytes.saturating_add(root.bytes);
        }
    }
    Ok(VaultCapacity {
        volumes,
        roots,
        total_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::db::Db;
    use crate::storage::vault::{import_vault, status};

    struct Fx {
        dir: std::path::PathBuf,
        db: Db,
        rid: String,
    }

    fn fixture(tag: &str) -> Fx {
        let dir = std::env::temp_dir().join(format!("vinesync_extras_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("state.db")).unwrap();
        let src = dir.join("data");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"AAAA").unwrap();
        std::fs::write(src.join("sub").join("b.txt"), b"BBBBBB").unwrap();
        let rid = import_vault(db.connection(), "T", &src, "V", &[], &[]).unwrap().root_id;
        Fx { dir, db, rid }
    }

    fn node_id(conn: &Connection, rid: &str, rel: &str) -> String {
        conn.query_row(
            "SELECT id FROM vault_nodes WHERE root_id = ?1 AND primary_rel = ?2",
            params![rid, rel],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn recycle_restore_and_purge_only_touch_index() {
        let fx = fixture("recycle");
        let conn = fx.db.connection();
        let id = node_id(conn, &fx.rid, "sub");
        vault_ops::delete_node(conn, &id).unwrap();

        let items = recycle_list(conn, Some(&fx.rid)).unwrap();
        assert_eq!(items.len(), 2, "目录 + 其下文件");
        let dir_item = items.iter().find(|i| i.kind == "dir").unwrap();
        assert_eq!(recycle_restore(conn, &dir_item.id).unwrap(), 2);
        assert!(recycle_list(conn, Some(&fx.rid)).unwrap().is_empty());
        assert_eq!(status(conn).unwrap().files, 2);

        vault_ops::delete_node(conn, &id).unwrap();
        let items = recycle_list(conn, Some(&fx.rid)).unwrap();
        let dir_item = items.iter().find(|i| i.kind == "dir").unwrap();
        assert_eq!(recycle_purge(conn, &dir_item.id).unwrap(), 2);
        assert!(recycle_list(conn, Some(&fx.rid)).unwrap().is_empty());
        assert_eq!(status(conn).unwrap().files, 1);
        assert!(fx.dir.join("data").join("sub").join("b.txt").is_file());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn recycle_restore_cancels_pending_delete_op() {
        let fx = fixture("cancel");
        let conn = fx.db.connection();
        let id = node_id(conn, &fx.rid, "a.txt");
        vault_ops::delete_node(conn, &id).unwrap();
        assert_eq!(status(conn).unwrap().pending_ops, 1);
        recycle_restore(conn, &id).unwrap();
        assert_eq!(status(conn).unwrap().pending_ops, 0);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn search_matches_name_and_path() {
        let fx = fixture("search");
        let conn = fx.db.connection();
        assert_eq!(search(conn, Some(&fx.rid), "b.TXT", 10).unwrap().len(), 1);
        assert_eq!(search(conn, Some(&fx.rid), "sub/", 10).unwrap().len(), 1);
        assert!(search(conn, Some(&fx.rid), "nothing", 10).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn batch_copy_and_rollback_on_bad_op() {
        let fx = fixture("batch");
        let conn = fx.db.connection();
        let a = node_id(conn, &fx.rid, "a.txt");
        let b = node_id(conn, &fx.rid, "sub/b.txt");
        let r = batch(
            conn,
            &BatchRequest {
                ids: vec![a, b],
                op: "copy".into(),
                new_parent_id: None,
                new_name_prefix: None,
            },
        )
        .unwrap();
        assert_eq!(r.done, 2);
        assert_eq!(status(conn).unwrap().files, 4);

        let a2 = node_id(conn, &fx.rid, "a.txt");
        let r = batch(
            conn,
            &BatchRequest {
                ids: vec![a2],
                op: "rename-prefix".into(),
                new_parent_id: None,
                new_name_prefix: Some("pre_".into()),
            },
        )
        .unwrap();
        assert_eq!(r.done, 1);

        let bad = batch(
            conn,
            &BatchRequest {
                ids: vec![node_id(conn, &fx.rid, "pre_a.txt")],
                op: "unknown".into(),
                new_parent_id: None,
                new_name_prefix: None,
            },
        )
        .unwrap();
        assert!(bad.error.is_some());
        assert_eq!(bad.done, 0);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    fn delete_old(conn: &Connection, rid: &str, rel: &str, when: &str, apply: bool) -> String {
        let id = node_id(conn, rid, rel);
        vault_ops::delete_node(conn, &id).unwrap();
        conn.execute(
            "UPDATE vault_nodes SET deleted_at = ?1 WHERE id = ?2",
            params![when, id],
        )
        .unwrap();
        if apply {
            conn.execute(
                "UPDATE operations SET status = 'applied', applied_at = ?1
                 WHERE status = 'pending' AND kind = 'delete' AND node_id = ?2",
                params![when, id],
            )
            .unwrap();
        }
        id
    }

    #[test]
    fn recycle_expire_clears_applied_old_items_only() {
        let fx = fixture("expire");
        let conn = fx.db.connection();
        let data = fx.dir.join("data");
        // 独立文件：已物化、过期 → 应清除
        delete_old(conn, &fx.rid, "a.txt", "2020-01-01 00:00:00", true);
        // 目录子树：已物化、过期 → 整棵子树一起清除
        let sub = node_id(conn, &fx.rid, "sub");
        vault_ops::delete_node(conn, &sub).unwrap();
        conn.execute(
            "UPDATE vault_nodes SET deleted_at = '2020-01-01 00:00:00' WHERE root_id = ?1",
            params![fx.rid],
        )
        .unwrap();
        conn.execute(
            "UPDATE operations SET status = 'applied', applied_at = '2020-01-01 00:00:00'
             WHERE status = 'pending' AND kind = 'delete'",
            [],
        )
        .unwrap();
        assert_eq!(recycle_list(conn, None).unwrap().len(), 3);

        let r = recycle_expire(conn, 30, "2026-01-01 00:00:00").unwrap();
        assert_eq!(r.groups, 2, "已过期的独立文件 + 目录子树");
        assert_eq!(r.expired, 3, "a.txt + sub + sub/b.txt");
        assert_eq!(r.skipped, 0);
        assert!(recycle_list(conn, None).unwrap().is_empty());
        // 关键：过期只清索引，磁盘文件一个都不能少
        assert!(data.join("a.txt").is_file());
        assert!(data.join("sub").join("b.txt").is_file());
        assert_eq!(status(conn).unwrap().files, 0);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn recycle_expire_mixed_scenario_keeps_pending_subtree() {
        let fx = fixture("expire_mixed");
        let conn = fx.db.connection();
        let data = fx.dir.join("data");
        // a.txt：已物化且过期 → 清
        delete_old(conn, &fx.rid, "a.txt", "2020-01-01 00:00:00", true);
        // sub 子树：删除时间过期但尚未物化 → 整棵跳过
        let sub = node_id(conn, &fx.rid, "sub");
        vault_ops::delete_node(conn, &sub).unwrap();
        conn.execute(
            "UPDATE vault_nodes SET deleted_at = '2020-01-01 00:00:00' WHERE root_id = ?1",
            params![fx.rid],
        )
        .unwrap();

        let r = recycle_expire(conn, 30, "2026-01-01 00:00:00").unwrap();
        assert_eq!(r.expired, 1, "只清已物化的 a.txt");
        assert_eq!(r.groups, 1);
        assert_eq!(r.skipped, 1, "未物化子树整体跳过");
        let items = recycle_list(conn, None).unwrap();
        assert_eq!(items.len(), 2, "sub + sub/b.txt 仍在回收站");
        assert!(data.join("sub").join("b.txt").is_file());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn recycle_expire_skips_pending_and_unknown_time() {
        let fx = fixture("expire_pending");
        let conn = fx.db.connection();
        // 未物化的删除：即使时间很旧也不能清（磁盘文件还在）
        delete_old(conn, &fx.rid, "a.txt", "2020-01-01 00:00:00", false);
        let r = recycle_expire(conn, 30, "2026-01-01 00:00:00").unwrap();
        assert_eq!(r.expired, 0);
        assert_eq!(r.skipped, 1);
        assert_eq!(recycle_list(conn, None).unwrap().len(), 1);

        // 时间未知（NULL）同样跳过
        conn.execute(
            "UPDATE operations SET status = 'applied' WHERE kind = 'delete'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE vault_nodes SET deleted_at = NULL WHERE status = 'deleted'",
            [],
        )
        .unwrap();
        let r = recycle_expire(conn, 30, "2026-01-01 00:00:00").unwrap();
        assert_eq!(r.expired, 0);
        assert_eq!(r.skipped, 1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn recycle_expire_disabled_when_zero_days() {
        let fx = fixture("expire_off");
        let conn = fx.db.connection();
        delete_old(conn, &fx.rid, "a.txt", "2020-01-01 00:00:00", true);
        let r = recycle_expire(conn, 0, "2026-01-01 00:00:00").unwrap();
        assert_eq!(r.expired, 0);
        assert_eq!(r.skipped, 0);
        assert_eq!(recycle_list(conn, None).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn restore_clears_deleted_at() {
        let fx = fixture("expire_restore");
        let conn = fx.db.connection();
        let id = delete_old(conn, &fx.rid, "a.txt", "2020-01-01 00:00:00", true);
        recycle_restore(conn, &id).unwrap();
        let deleted_at: Option<String> = conn
            .query_row("SELECT deleted_at FROM vault_nodes WHERE id = ?1", params![id], |r| r.get(0))
            .unwrap();
        assert!(deleted_at.is_none(), "还原后清除删除时间");
        let r = recycle_expire(conn, 30, "2026-01-01 00:00:00").unwrap();
        assert_eq!(r.expired, 0);
        assert_eq!(recycle_list(conn, None).unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn capacity_sums_active_files() {
        let fx = fixture("capacity");
        let conn = fx.db.connection();
        conn.execute(
            "INSERT INTO volumes (serial, label, root_path, capacity_bytes, free_bytes, role)
             VALUES ('V', 'Disk', 'C:/', 1000, 500, 'primary')",
            [],
        )
        .unwrap();
        let c = capacity(conn).unwrap();
        assert_eq!(c.total_bytes, 10, "AAAA(4) + BBBBBB(6)");
        assert_eq!(c.roots.len(), 1);
        assert_eq!(c.roots[0].files, 2);
        assert_eq!(c.volumes[0].files, 2);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}
