//! 库模式（P1+P2）：本地卷注册 + 逻辑文件树。
//!
//! 设计约束（见 AGENTS.md）：
//! - 库是权威，物理盘只是落点；本模块所有操作**只读磁盘、不写磁盘**（除 state.db 自身）。
//! - 卷用卷序列号标识，不用盘符（盘符会漂移）。
//! - 扫描复用 core/scan.rs，且 `clean_temp = false`：绝不清理用户目录里的任何东西。

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::core::scan::{scan_with_progress, ScanOutput};
use crate::core::filter::Filter;
use rusqlite::{params, Connection};

/// 探测到的本地卷信息（只读探测结果，尚未注册）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeProbe {
    /// 卷序列号（十六进制）；探测失败时为空串
    pub serial: String,
    /// 规范化后的卷根路径
    pub root: String,
    pub label: String,
    pub capacity_bytes: u64,
    pub free_bytes: u64,
    pub available: bool,
}

/// 已注册的本地卷
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeInfo {
    /// 与 serial 相同，便于前端统一按 id 处理
    pub id: String,
    pub serial: String,
    pub label: String,
    pub root_path: String,
    pub capacity_bytes: u64,
    pub free_bytes: u64,
    pub online: bool,
    /// primary / mirror / spare
    pub role: String,
    pub last_seen: String,
}

/// 逻辑库中的根节点（一次导入对应一个根）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultRootInfo {
    pub id: String,
    pub name: String,
    pub volume_id: String,
    pub root_path: String,
    /// 镜像落点所在卷序列号；空串表示未配置镜像
    pub mirror_volume_id: String,
    /// 镜像落点的根目录路径；空串表示未配置镜像
    pub mirror_root_path: String,
    pub file_count: i64,
    pub dir_count: i64,
    pub created_at: String,
    pub last_import_at: String,
}

/// 逻辑文件树节点（只读展示）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultNodeInfo {
    pub id: String,
    pub root_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    /// dir / file
    pub kind: String,
    pub size: u64,
    pub mtime_ns: i64,
    /// 主落点相对路径
    pub primary_rel: String,
    pub has_children: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultStatus {
    pub volumes: usize,
    pub roots: usize,
    pub files: i64,
    pub dirs: i64,
    pub pending_ops: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultImportResult {
    pub root_id: String,
    pub files: usize,
    pub dirs: usize,
    pub skipped: usize,
    pub symlinks: usize,
    pub case_collisions: usize,
}

/// 探测路径所属卷的容量与序列号（不写任何文件）。
/// 本地盘很快；UNC 不可达时 `drive_available_timeout` 已在命令层做 8 秒超时。
pub fn probe_volume(path: &str) -> Result<VolumeProbe, String> {
    let root = volume_root(path);
    if !Path::new(&root).exists() {
        return Ok(VolumeProbe {
            serial: String::new(),
            root,
            label: String::new(),
            capacity_bytes: 0,
            free_bytes: 0,
            available: false,
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeInformationW};

        let wide: Vec<u16> = std::ffi::OsStr::new(&root)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free_avail,
                &mut total_bytes,
                &mut total_free,
            )
        };
        if ok == 0 {
            return Ok(VolumeProbe {
                serial: String::new(),
                root,
                label: String::new(),
                capacity_bytes: 0,
                free_bytes: 0,
                available: false,
            });
        }
        let mut serial: u32 = 0;
        let mut max_component: u32 = 0;
        let mut flags: u32 = 0;
        let mut label_buf = [0u16; 256];
        let mut fs_buf = [0u16; 256];
        let ok2 = unsafe {
            GetVolumeInformationW(
                wide.as_ptr(),
                label_buf.as_mut_ptr(),
                label_buf.len() as u32,
                &mut serial,
                &mut max_component,
                &mut flags,
                fs_buf.as_mut_ptr(),
                fs_buf.len() as u32,
            )
        };
        let label = if ok2 == 0 {
            String::new()
        } else {
            let n = label_buf.iter().position(|c| *c == 0).unwrap_or(label_buf.len());
            String::from_utf16_lossy(&label_buf[..n])
        };
        Ok(VolumeProbe {
            serial: if ok2 == 0 { String::new() } else { format!("{serial:08X}") },
            root,
            label,
            capacity_bytes: total_bytes,
            free_bytes: free_avail,
            available: true,
        })
    }
    #[cfg(unix)]
    {
        // 非 Windows 仅用于测试/交叉编译：用 dev 号充当稳定标识。
        use std::os::unix::fs::MetadataExt;
        let dev = std::fs::metadata(&root)
            .map(|m| m.dev())
            .map_err(|e| format!("读取卷信息失败: {e}"))?;
        Ok(VolumeProbe {
            serial: format!("dev{dev}"),
            root,
            label: String::new(),
            capacity_bytes: 0,
            free_bytes: 0,
            available: true,
        })
    }
    #[cfg(not(any(windows, unix)))]
    {
        Ok(VolumeProbe {
            serial: String::new(),
            root,
            label: String::new(),
            capacity_bytes: 0,
            free_bytes: 0,
            available: false,
        })
    }
}

/// 取卷根：`C:\a\b` → `C:\`；`\\server\share\x` → `\\server\share`
fn volume_root(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return format!("{}\\", &path[..2]);
    }
    if let Some(rest) = path.strip_prefix("\\\\") {
        let mut parts = rest.split('\\').filter(|s| !s.is_empty());
        if let (Some(host), Some(share)) = (parts.next(), parts.next()) {
            return format!("\\\\{host}\\{share}");
        }
    }
    path.to_string()
}

fn now_str() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

// ---------- 卷 ----------

pub fn list_volumes(conn: &Connection) -> Result<Vec<VolumeInfo>, String> {
    let mut st = conn
        .prepare(
            "SELECT serial, label, root_path, capacity_bytes, free_bytes, online, role, last_seen
             FROM volumes ORDER BY role, label, serial",
        )
        .map_err(|e| format!("查询卷失败: {e}"))?;
    let rows = st
        .query_map([], |r| {
            Ok(VolumeInfo {
                id: r.get(0)?,
                serial: r.get(0)?,
                label: r.get(1)?,
                root_path: r.get(2)?,
                capacity_bytes: r.get::<_, i64>(3)? as u64,
                free_bytes: r.get::<_, i64>(4)? as u64,
                online: r.get::<_, i32>(5)? != 0,
                role: r.get(6)?,
                last_seen: r.get(7)?,
            })
        })
        .map_err(|e| format!("读取卷失败: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("读取卷失败: {e}"))
}

/// 注册（或更新）卷。返回注册后的卷信息。
pub fn register_volume(
    conn: &Connection,
    path: &str,
    label: &str,
    role: &str,
) -> Result<VolumeInfo, String> {
    let role = match role {
        "mirror" | "spare" => role,
        _ => "primary",
    };
    let probe = probe_volume(path)?;
    if !probe.available || probe.serial.is_empty() {
        return Err(format!("无法读取卷序列号：{path}"));
    }
    let label = label.trim();
    let label = if label.is_empty() { &probe.label } else { label };
    let now = now_str();
    conn.execute(
        "INSERT INTO volumes (serial, label, root_path, capacity_bytes, free_bytes, online, role, last_seen)
         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7)
         ON CONFLICT(serial) DO UPDATE SET
             label=excluded.label, root_path=excluded.root_path,
             capacity_bytes=excluded.capacity_bytes, free_bytes=excluded.free_bytes,
             online=1, role=excluded.role, last_seen=excluded.last_seen",
        params![
            probe.serial,
            label,
            probe.root,
            probe.capacity_bytes as i64,
            probe.free_bytes as i64,
            role,
            now
        ],
    )
    .map_err(|e| format!("注册卷失败: {e}"))?;
    list_volumes(conn)?
        .into_iter()
        .find(|v| v.serial == probe.serial)
        .ok_or_else(|| "注册后未能读回卷信息".to_string())
}

pub fn unregister_volume(conn: &Connection, serial: &str) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    // 引用该卷的根节点保留但标记为空落点；不删逻辑节点（库是权威）。
    tx.execute(
        "UPDATE vault_roots SET volume_id = '' WHERE volume_id = ?1",
        params![serial],
    )
    .map_err(|e| format!("解除卷引用失败: {e}"))?;
    // 镜像引用同样只清空、不删节点
    tx.execute(
        "UPDATE vault_roots SET mirror_volume_id = '', mirror_root_path = '' WHERE mirror_volume_id = ?1",
        params![serial],
    )
    .map_err(|e| format!("解除镜像引用失败: {e}"))?;
    tx.execute("DELETE FROM volumes WHERE serial = ?1", params![serial])
        .map_err(|e| format!("注销卷失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交事务失败: {e}"))
}

/// 为库根配置/清除镜像落点。
///
/// 约束：
/// - `mirror_volume_id` 为空串表示清除镜像；此时忽略 `mirror_root_path`。
/// - 镜像卷必须已注册、当前在线、角色为 mirror/spare，且不能与主落点同卷。
/// - `mirror_root_path` 为空时取该卷注册时的 root_path；非空时必须是已存在目录，
///   且规范化后必须位于该卷内（防止把镜像写到别的卷）。
/// - 只改 `vault_roots` 索引行，不写任何用户目录。
pub fn set_root_mirror(
    conn: &Connection,
    root_id: &str,
    mirror_volume_id: &str,
    mirror_root_path: &str,
) -> Result<VaultRootInfo, String> {
    let root: VaultRootInfo = conn
        .query_row(
            "SELECT id, name, volume_id, root_path, mirror_volume_id, mirror_root_path,
                    file_count, dir_count, created_at, last_import_at
             FROM vault_roots WHERE id = ?1",
            params![root_id],
            |r| {
                Ok(VaultRootInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    volume_id: r.get(2)?,
                    root_path: r.get(3)?,
                    mirror_volume_id: r.get(4)?,
                    mirror_root_path: r.get(5)?,
                    file_count: r.get(6)?,
                    dir_count: r.get(7)?,
                    created_at: r.get(8)?,
                    last_import_at: r.get(9)?,
                })
            },
        )
        .map_err(|_| format!("库根不存在: {root_id}"))?;

    let (vol_id, vol_path) = if mirror_volume_id.trim().is_empty() {
        (String::new(), String::new())
    } else {
        let serial = mirror_volume_id.trim();
        if serial == root.volume_id {
            return Err("镜像卷不能与主落点相同".into());
        }
        let info = list_volumes(conn)?
            .into_iter()
            .find(|v| v.serial == serial)
            .ok_or_else(|| format!("镜像卷未注册: {serial}"))?;
        if !info.online {
            return Err(format!("镜像卷 {} 当前离线，无法配置", info.label));
        }
        if info.role != "mirror" && info.role != "spare" {
            return Err(format!("卷 {} 的角色是 {}，不能作为镜像", info.label, info.role));
        }
        let chosen = if mirror_root_path.trim().is_empty() {
            info.root_path.clone()
        } else {
            let p = std::path::Path::new(mirror_root_path.trim());
            if !p.is_dir() {
                return Err(format!("镜像目录不存在或不是目录: {mirror_root_path}"));
            }
            let canonical = std::fs::canonicalize(p)
                .map_err(|e| format!("读取镜像目录失败: {e}"))?;
            let vol_root = std::fs::canonicalize(&info.root_path)
                .unwrap_or_else(|_| std::path::PathBuf::from(&info.root_path));
            if !canonical.starts_with(&vol_root) {
                return Err("镜像目录不在所选卷内".into());
            }
            canonical.to_string_lossy().to_string()
        };
        // 规范化后再确认可用
        let probe = probe_volume(&chosen)?;
        if !probe.available {
            return Err(format!("镜像落点不可达: {chosen}"));
        }
        (serial.to_string(), chosen)
    };

    conn.execute(
        "UPDATE vault_roots SET mirror_volume_id = ?1, mirror_root_path = ?2 WHERE id = ?3",
        params![vol_id, vol_path, root_id],
    )
    .map_err(|e| format!("保存镜像落点失败: {e}"))?;

    list_roots(conn)?
        .into_iter()
        .find(|r| r.id == root_id)
        .ok_or_else(|| "保存后未能读回库根".into())
}

// ---------- 逻辑库 ----------

/// 从本地目录只读扫描建库。不清临时文件、不改源目录。
pub fn import_vault(
    conn: &Connection,
    name: &str,
    root_path: &Path,
    volume_id: &str,
    include: &[String],
    exclude: &[String],
) -> Result<VaultImportResult, String> {
    if !root_path.is_dir() {
        return Err(format!("目录不存在或不可读: {}", root_path.display()));
    }
    let filter = Filter::new(include, exclude)?;
    let ScanOutput {
        files,
        skipped,
        symlinks,
        case_collisions,
        ..
    } = scan_with_progress(root_path, &filter, false, |_| {})?;

    let root_id = uuid::Uuid::new_v4().to_string();
    let root_name = if name.trim().is_empty() {
        root_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| root_path.to_string_lossy().to_string())
    } else {
        name.trim().to_string()
    };
    let now = now_str();

    // 收集所有目录路径（父在子前，BTreeSet 字典序天然满足）
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for meta in files.values() {
        // 扫描器相对路径用 '\\' 分隔，逻辑树统一存 '/'
        let rel = meta.rel.replace('\\', "/");
        let mut parts: Vec<&str> = rel.split('/').collect();
        if parts.pop().is_none() {
            continue;
        }
        let mut cur = String::new();
        for part in parts {
            if cur.is_empty() {
                cur = part.to_string();
            } else {
                cur.push('/');
                cur.push_str(part);
            }
            dirs.insert(cur.clone());
        }
    }

    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    tx.execute(
        "INSERT INTO vault_roots (id, name, volume_id, root_path, include_pat, exclude_pat, file_count, dir_count, created_at, last_import_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7, ?7)",
        params![
            root_id,
            root_name,
            volume_id,
            root_path.to_string_lossy().to_string(),
            include.join("\n"),
            exclude.join("\n"),
            now
        ],
    )
    .map_err(|e| format!("创建库根失败: {e}"))?;

    // 顶级节点的 parent_id 为 NULL（root_id 只作为逻辑根标识，不占一行节点）。
    let mut id_by_path: BTreeMap<String, String> = BTreeMap::new();

    let mut ins_node = tx
        .prepare(
            "INSERT INTO vault_nodes (id, root_id, parent_id, name, kind, size, mtime_ns, file_id, content_hash, primary_volume_id, primary_rel, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'inLibrary')",
        )
        .map_err(|e| format!("准备节点写入失败: {e}"))?;

    for dir in &dirs {
        let id = uuid::Uuid::new_v4().to_string();
        let parent = dir.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let parent_id = id_by_path.get(parent).cloned();
        let name = dir.rsplit('/').next().unwrap_or(dir);
        ins_node
            .execute(params![
                id,
                root_id,
                parent_id,
                name,
                "dir",
                0i64,
                0i64,
                None::<String>,
                None::<String>,
                volume_id,
                dir
            ])
            .map_err(|e| format!("写入目录节点失败: {e}"))?;
        id_by_path.insert(dir.clone(), id);
    }
    drop(ins_node);

    let mut ins_file = tx
        .prepare(
            "INSERT INTO vault_nodes (id, root_id, parent_id, name, kind, size, mtime_ns, file_id, content_hash, primary_volume_id, primary_rel, status)
             VALUES (?1, ?2, ?3, ?4, 'file', ?5, ?6, ?7, ?8, ?9, ?10, 'inLibrary')",
        )
        .map_err(|e| format!("准备文件写入失败: {e}"))?;
    for meta in files.values() {
        let rel = meta.rel.replace('\\', "/");
        let parent = rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let parent_id = id_by_path.get(parent).cloned();
        let name = rel.rsplit('/').next().unwrap_or(&rel);
        ins_file
            .execute(params![
                uuid::Uuid::new_v4().to_string(),
                root_id,
                parent_id,
                name,
                meta.size as i64,
                meta.mtime_ns,
                None::<String>,
                None::<String>,
                volume_id,
                rel
            ])
            .map_err(|e| format!("写入文件节点失败: {e}"))?;
    }
    drop(ins_file);

    tx.execute(
        "UPDATE vault_roots SET file_count = ?1, dir_count = ?2 WHERE id = ?3",
        params![files.len() as i64, dirs.len() as i64, root_id],
    )
    .map_err(|e| format!("更新库统计失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交建库事务失败: {e}"))?;

    Ok(VaultImportResult {
        root_id,
        files: files.len(),
        dirs: dirs.len(),
        skipped: skipped.len(),
        symlinks,
        case_collisions: case_collisions.len(),
    })
}

pub fn list_roots(conn: &Connection) -> Result<Vec<VaultRootInfo>, String> {
    let mut st = conn
        .prepare(
            "SELECT id, name, volume_id, root_path, mirror_volume_id, mirror_root_path,
                    file_count, dir_count, created_at, last_import_at
             FROM vault_roots ORDER BY created_at",
        )
        .map_err(|e| format!("查询库根失败: {e}"))?;
    let rows = st
        .query_map([], |r| {
            Ok(VaultRootInfo {
                id: r.get(0)?,
                name: r.get(1)?,
                volume_id: r.get(2)?,
                root_path: r.get(3)?,
                mirror_volume_id: r.get(4)?,
                mirror_root_path: r.get(5)?,
                file_count: r.get(6)?,
                dir_count: r.get(7)?,
                created_at: r.get(8)?,
                last_import_at: r.get(9)?,
            })
        })
        .map_err(|e| format!("读取库根失败: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("读取库根失败: {e}"))
}

/// 列出直接子节点。parent_id = None 表示各库根的顶级节点。
pub fn list_children(
    conn: &Connection,
    root_id: &str,
    parent_id: Option<&str>,
) -> Result<Vec<VaultNodeInfo>, String> {
    let mut st = conn
        .prepare(
            "SELECT n.id, n.root_id, n.parent_id, n.name, n.kind, n.size, n.mtime_ns, n.primary_rel,
                    EXISTS(SELECT 1 FROM vault_nodes c WHERE c.parent_id = n.id AND c.status = 'inLibrary') AS has_children
             FROM vault_nodes n
             WHERE n.root_id = ?1 AND n.parent_id IS ?2 AND n.status = 'inLibrary'
             ORDER BY n.kind DESC, n.name COLLATE NOCASE",
        )
        .map_err(|e| format!("查询节点失败: {e}"))?;
    let rows = st
        .query_map(params![root_id, parent_id], |r| {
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
        .map_err(|e| format!("读取节点失败: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("读取节点失败: {e}"))
}

pub fn status(conn: &Connection) -> Result<VaultStatus, String> {
    let scalar = |sql: &str| -> Result<i64, String> {
        conn.query_row(sql, [], |r| r.get(0)).map_err(|e| format!("读取库状态失败: {e}"))
    };
    Ok(VaultStatus {
        volumes: scalar("SELECT COUNT(*) FROM volumes")? as usize,
        roots: scalar("SELECT COUNT(*) FROM vault_roots")? as usize,
        files: scalar("SELECT COUNT(*) FROM vault_nodes WHERE kind='file' AND status='inLibrary'")?,
        dirs: scalar("SELECT COUNT(*) FROM vault_nodes WHERE kind='dir' AND status='inLibrary'")?,
        pending_ops: scalar("SELECT COUNT(*) FROM operations WHERE status='pending'")?,
    })
}

/// 只清逻辑库，不碰任何磁盘文件。
pub fn clear(conn: &Connection) -> Result<(), String> {
    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    for sql in [
        "DELETE FROM operations",
        "DELETE FROM vault_nodes",
        "DELETE FROM vault_roots",
    ] {
        tx.execute(sql, []).map_err(|e| format!("清空逻辑库失败: {e}"))?;
    }
    tx.commit().map_err(|e| format!("提交事务失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::db::Db;

    fn temp_db(tag: &str) -> (std::path::PathBuf, Db) {
        let dir = std::env::temp_dir().join(format!("vinesync_vault_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("state.db")).unwrap();
        (dir, db)
    }

    #[test]
    fn import_builds_tree_without_touching_disk() {
        let (dir, db) = temp_db("import");
        let root = dir.join("src");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("a").join("one.txt"), b"hello").unwrap();
        std::fs::write(root.join("b").join("two.txt"), b"world!!").unwrap();
        std::fs::write(root.join("root.txt"), b"x").unwrap();

        let conn = db.connection();
        let r = import_vault(conn, "测试库", &root, "VOL1", &[], &[]).unwrap();
        assert_eq!(r.files, 3);
        assert_eq!(r.dirs, 2);

        let roots = list_roots(conn).unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].name, "测试库");

        let top = list_children(conn, &roots[0].id, None).unwrap();
        assert_eq!(top.len(), 3, "顶级应有 a / b / root.txt");
        assert_eq!(top.iter().filter(|n| n.kind == "dir").count(), 2);
        assert_eq!(top.iter().filter(|n| n.kind == "file").count(), 1);

        let a = top.iter().find(|n| n.name == "a").unwrap();
        let kids = list_children(conn, &roots[0].id, Some(&a.id)).unwrap();
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].name, "one.txt");
        assert_eq!(kids[0].size, 5);
        assert_eq!(kids[0].primary_rel, "a/one.txt");

        let st = status(conn).unwrap();
        assert_eq!(st.files, 3);
        assert_eq!(st.dirs, 2);
        assert_eq!(st.pending_ops, 0);

        // 导入是只读的：源文件与目录仍在
        assert!(root.join("a").join("one.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_mirror_rejects_same_volume_and_clears() {
        let (dir, db) = temp_db("mirror");
        let root = dir.join("src");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("x.txt"), b"x").unwrap();
        let conn = db.connection();
        let r = import_vault(conn, "PRIMARY-SERIAL", &root, "V", &[], &[]).unwrap();

        // 同卷（相同 serial）拒绝作为镜像
        assert!(set_root_mirror(conn, &r.root_id, "PRIMARY-SERIAL", "").is_err());
        // 未注册的卷拒绝
        assert!(set_root_mirror(conn, &r.root_id, "UNKNOWN-SERIAL", "").is_err());
        // 清除镜像：空 id 直接清空，不校验其它约束
        let cleared = set_root_mirror(conn, &r.root_id, "", "").unwrap();
        assert!(cleared.mirror_volume_id.is_empty());
        assert!(cleared.mirror_root_path.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unregister_clears_mirror_reference() {
        let (dir, db) = temp_db("mirror_unreg");
        let root = dir.join("src");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("x.txt"), b"x").unwrap();
        let conn = db.connection();
        let r = import_vault(conn, "", &root, "V", &[], &[]).unwrap();
        conn.execute(
            "UPDATE vault_roots SET mirror_volume_id = 'MV', mirror_root_path = '/m' WHERE id = ?1",
            rusqlite::params![r.root_id],
        ).unwrap();
        // 注销不存在的卷也应清理其镜像引用（引用清空独立于卷删除）
        conn.execute(
            "UPDATE volumes SET role = 'mirror' WHERE serial = 'MV'",
            [],
        ).unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO volumes (serial, label, root_path, role) VALUES ('MV', 'M', '/m', 'mirror')",
            [],
        ).unwrap();
        unregister_volume(conn, "MV").unwrap();
        let cleared: String = conn.query_row(
            "SELECT mirror_volume_id FROM vault_roots WHERE id = ?1",
            rusqlite::params![r.root_id],
            |row| row.get(0),
        ).unwrap();
        assert!(cleared.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn filters_and_clear_are_safe() {
        let (dir, db) = temp_db("filter");
        let root = dir.join("src");
        std::fs::create_dir_all(root.join("skip")).unwrap();
        std::fs::write(root.join("keep.txt"), b"k").unwrap();
        std::fs::write(root.join("skip").join("drop.txt"), b"d").unwrap();
        let conn = db.connection();
        let r = import_vault(conn, "", &root, "V", &[], &["skip/**".into()]).unwrap();
        assert_eq!(r.files, 1);
        clear(conn).unwrap();
        assert_eq!(status(conn).unwrap().files, 0);
        assert!(root.join("skip").join("drop.txt").exists(), "清库不得删磁盘文件");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
