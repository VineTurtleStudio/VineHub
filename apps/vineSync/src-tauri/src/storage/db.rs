use crate::core::FileMeta;
use crate::model::{Counts, LogRow, PairStateDto};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sync_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    pair_id    TEXT NOT NULL,
    pair_name  TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT NOT NULL,
    status     TEXT NOT NULL,
    added      INTEGER NOT NULL DEFAULT 0,
    updated    INTEGER NOT NULL DEFAULT 0,
    deleted    INTEGER NOT NULL DEFAULT 0,
    versioned  INTEGER NOT NULL DEFAULT 0,
    skipped    INTEGER NOT NULL DEFAULT 0,
    failed     INTEGER NOT NULL DEFAULT 0,
    trigger_kind TEXT NOT NULL DEFAULT 'manual',
    message    TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_sync_log_id ON sync_log(id DESC);
CREATE TABLE IF NOT EXISTS pair_state (
    pair_id      TEXT PRIMARY KEY,
    pair_name    TEXT NOT NULL,
    last_sync_at TEXT,
    last_status  TEXT,
    added        INTEGER NOT NULL DEFAULT 0,
    updated      INTEGER NOT NULL DEFAULT 0,
    deleted      INTEGER NOT NULL DEFAULT 0,
    versioned    INTEGER NOT NULL DEFAULT 0,
    failed       INTEGER NOT NULL DEFAULT 0,
    message      TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS file_state (
    pair_id  TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    size     INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    file_id  TEXT,
    hash_hex TEXT,
    hash_at  INTEGER,
    PRIMARY KEY (pair_id, rel_path)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS volumes (
    serial         TEXT PRIMARY KEY,
    label          TEXT NOT NULL DEFAULT '',
    root_path      TEXT NOT NULL,
    capacity_bytes INTEGER NOT NULL DEFAULT 0,
    free_bytes     INTEGER NOT NULL DEFAULT 0,
    online         INTEGER NOT NULL DEFAULT 1,
    role           TEXT NOT NULL DEFAULT 'primary',
    last_seen      TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS vault_roots (
    id                TEXT PRIMARY KEY,
    name              TEXT NOT NULL,
    volume_id         TEXT NOT NULL DEFAULT '',
    root_path         TEXT NOT NULL,
    mirror_volume_id  TEXT NOT NULL DEFAULT '',
    mirror_root_path  TEXT NOT NULL DEFAULT '',
    include_pat       TEXT NOT NULL DEFAULT '',
    exclude_pat       TEXT NOT NULL DEFAULT '',
    file_count        INTEGER NOT NULL DEFAULT 0,
    dir_count         INTEGER NOT NULL DEFAULT 0,
    created_at        TEXT NOT NULL,
    last_import_at    TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS vault_nodes (
    id                TEXT PRIMARY KEY,
    root_id           TEXT NOT NULL,
    parent_id         TEXT,
    name              TEXT NOT NULL,
    kind              TEXT NOT NULL,
    size              INTEGER NOT NULL DEFAULT 0,
    mtime_ns          INTEGER NOT NULL DEFAULT 0,
    file_id           TEXT,
    content_hash      TEXT,
    primary_volume_id TEXT NOT NULL DEFAULT '',
    primary_rel       TEXT NOT NULL DEFAULT '',
    status            TEXT NOT NULL DEFAULT 'inLibrary',
    deleted_at        TEXT
);
CREATE INDEX IF NOT EXISTS idx_vault_nodes_tree ON vault_nodes(root_id, parent_id);
CREATE TABLE IF NOT EXISTS operations (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    root_id    TEXT NOT NULL,
    kind       TEXT NOT NULL,
    node_id    TEXT,
    from_path  TEXT,
    to_path    TEXT,
    payload    TEXT NOT NULL DEFAULT '{}',
    status     TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL,
    applied_at TEXT
);
"#;

/// 文件身份与校验时间（随 file_state 一起持久化）
#[derive(Debug, Clone, Default)]
pub struct FileIdentity {
    /// Windows 文件索引（卷序列号 + FileIndex），跨重命名不变
    pub file_id: Option<u128>,
    /// 上次校验通过时的 SHA-256 摘要
    pub hash: Option<[u8; 32]>,
    /// 上次校验的 Unix 秒；0 表示从未校验
    pub hash_at: i64,
}

fn hex_to_digest(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = s.as_bytes();
    for i in 0..32 {
        let hi = (bytes[2 * i] as char).to_digit(16)? as u8;
        let lo = (bytes[2 * i + 1] as char).to_digit(16)? as u8;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn digest_to_hex(d: [u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in d {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// 旧版 file_state 只有 (pair_id, rel_path, size, mtime_ns)，
/// 这里补建含 file_id/hash_hex/hash_at 的表并复制数据。
fn migrate_file_state(conn: &Connection) -> Result<(), String> {
    let has_hash_at: bool = conn
        .prepare("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'file_state'")
        .and_then(|mut st| {
            st.query_row([], |r| {
                let sql: String = r.get(0)?;
                Ok(sql.contains("hash_at"))
            })
        })
        .map_err(|e| crate::msg!("检查数据库版本失败: {e}", "Failed to check database version: {e}"))?;
    if has_hash_at {
        return Ok(());
    }
    let fail = |e: rusqlite::Error| crate::msg!("升级文件快照表失败: {e}", "Failed to upgrade file snapshot: {e}");
    let tx = conn.unchecked_transaction().map_err(fail)?;
    tx.execute_batch(
        "ALTER TABLE file_state RENAME TO file_state_old;
         CREATE TABLE file_state (
             pair_id  TEXT NOT NULL,
             rel_path TEXT NOT NULL,
             size     INTEGER NOT NULL,
             mtime_ns INTEGER NOT NULL,
             file_id  TEXT,
             hash_hex TEXT,
             hash_at  INTEGER,
             PRIMARY KEY (pair_id, rel_path)
         ) WITHOUT ROWID;
         INSERT INTO file_state (pair_id, rel_path, size, mtime_ns)
             SELECT pair_id, rel_path, size, mtime_ns FROM file_state_old;
         DROP TABLE file_state_old;",
    )
    .map_err(fail)?;
    tx.commit().map_err(fail)?;
    Ok(())
}

/// 旧版 vault_roots 没有镜像落点列，补列（不删数据、不改主落点）。
fn migrate_vault_roots(conn: &Connection) -> Result<(), String> {
    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(vault_roots)")
        .and_then(|mut st| {
            st.query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| crate::msg!("检查库根表结构失败: {e}", "Failed to inspect vault_roots: {e}"))?;
    let fail = |e: rusqlite::Error| crate::msg!("升级库根表失败: {e}", "Failed to upgrade vault_roots: {e}");
    if !columns.iter().any(|c| c == "mirror_volume_id") {
        conn.execute("ALTER TABLE vault_roots ADD COLUMN mirror_volume_id TEXT NOT NULL DEFAULT ''", [])
            .map_err(fail)?;
    }
    if !columns.iter().any(|c| c == "mirror_root_path") {
        conn.execute("ALTER TABLE vault_roots ADD COLUMN mirror_root_path TEXT NOT NULL DEFAULT ''", [])
            .map_err(fail)?;
    }
    Ok(())
}

/// 旧版 vault_nodes 没有删除时间列；补列后用对应的 delete 操作时间回填软删节点。
/// 找不到操作时间的节点留 NULL（视为未知时间，自动过期时跳过，避免误清）。
fn migrate_vault_nodes(conn: &Connection) -> Result<(), String> {
    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(vault_nodes)")
        .and_then(|mut st| {
            st.query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(|e| crate::msg!("检查节点表结构失败: {e}", "Failed to inspect vault_nodes: {e}"))?;
    if columns.iter().any(|c| c == "deleted_at") {
        return Ok(());
    }
    let fail = |e: rusqlite::Error| crate::msg!("升级节点表失败: {e}", "Failed to upgrade vault_nodes: {e}");
    conn.execute("ALTER TABLE vault_nodes ADD COLUMN deleted_at TEXT", [])
        .map_err(fail)?;
    conn.execute(
        "UPDATE vault_nodes SET deleted_at = (
            SELECT created_at FROM operations
            WHERE kind = 'delete' AND node_id = vault_nodes.id
            ORDER BY id DESC LIMIT 1
         ) WHERE status = 'deleted'",
        [],
    )
    .map_err(fail)?;
    Ok(())
}

pub struct NewLog {
    pub pair_id: String,
    pub pair_name: String,
    pub started_at: String,
    pub finished_at: String,
    pub status: String,
    pub counts: Counts,
    pub trigger: String,
    pub message: String,
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| crate::msg!("创建数据库目录失败: {e}", "Failed to create database directory: {e}"))?;
        }
        let conn = Connection::open(path).map_err(|e| crate::msg!("打开数据库失败: {e}", "Failed to open database: {e}"))?;
        let _ = conn.busy_timeout(Duration::from_secs(5));
        conn.execute_batch(SCHEMA).map_err(|e| crate::msg!("初始化数据库失败: {e}", "Failed to init database: {e}"))?;
        migrate_file_state(&conn)?;
        migrate_vault_roots(&conn)?;
        migrate_vault_nodes(&conn)?;
        Ok(Self { conn })
    }

    /// 供同层模块（storage::vault）复用连接；禁止在外部执行并发写事务。
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }

    /// 读取文件身份/摘要（key 为规范化相对路径）
    pub fn load_file_identities(&self, pair_id: &str) -> Result<BTreeMap<String, FileIdentity>, String> {
        let mut st = self
            .conn
            .prepare("SELECT rel_path, file_id, hash_hex, hash_at FROM file_state WHERE pair_id = ?1")
            .map_err(|e| crate::msg!("查询文件身份失败: {e}", "Failed to query file identities: {e}"))?;
        let rows = st
            .query_map(params![pair_id], |row| {
                let rel: String = row.get(0)?;
                let file_id: Option<String> = row.get(1)?;
                let hash_hex: Option<String> = row.get(2)?;
                let hash_at: i64 = row.get(3).unwrap_or(0);
                Ok((rel, file_id, hash_hex, hash_at))
            })
            .map_err(|e| crate::msg!("读取文件身份失败: {e}", "Failed to read file identities: {e}"))?;
        let mut out = BTreeMap::new();
        for r in rows {
            let (rel, file_id, hash_hex, hash_at) =
                r.map_err(|e| crate::msg!("读取文件身份失败: {e}", "Failed to read file identities: {e}"))?;
            let hash = hash_hex.and_then(|s| hex_to_digest(&s));
            out.insert(
                crate::core::normalize_key(&rel),
                FileIdentity {
                    file_id: file_id.and_then(|s| u128::from_str_radix(&s, 16).ok()),
                    hash,
                    hash_at,
                },
            );
        }
        Ok(out)
    }

    /// 仅更新已有快照行的身份/校验列，不改变 size/mtime/rel_path。
    pub fn save_file_identities(
        &self,
        pair_id: &str,
        identities: &BTreeMap<String, FileIdentity>,
    ) -> Result<(), String> {
        let fail = |e: rusqlite::Error| crate::msg!("保存文件身份失败: {e}", "Failed to save file identities: {e}");
        // 一次把 key→真实 rel_path 读进内存，避免每文件一次 SQL 查询。
        let mut rels = std::collections::HashMap::new();
        {
            let mut q = self
                .conn
                .prepare("SELECT rel_path FROM file_state WHERE pair_id = ?1")
                .map_err(fail)?;
            let rows = q
                .query_map(params![pair_id], |r| r.get::<_, String>(0))
                .map_err(fail)?;
            for r in rows {
                let rel = r.map_err(fail)?;
                rels.insert(crate::core::normalize_key(&rel), rel);
            }
        }
        let tx = self.conn.unchecked_transaction().map_err(fail)?;
        {
            let mut st = tx
                .prepare(
                    "UPDATE file_state SET file_id = ?3, hash_hex = ?4, hash_at = ?5
                     WHERE pair_id = ?1 AND rel_path = ?2",
                )
                .map_err(fail)?;
            for (key, ident) in identities {
                let Some(rel) = rels.get(key) else { continue };
                let id = ident.file_id.map(|v| format!("{v:032x}"));
                let hash = ident.hash.map(digest_to_hex);
                st.execute(params![pair_id, rel, id, hash, ident.hash_at]).map_err(fail)?;
            }
        }
        tx.commit().map_err(fail)?;
        Ok(())
    }

    /// 删除旧文件夹对后重建相同源/目标路径时，把快照（含身份/摘要）迁移到新 id。
    pub fn migrate_pair_snapshot(&self, from: &str, to: &str) -> Result<usize, String> {
        let fail = |e: rusqlite::Error| crate::msg!("迁移文件快照失败: {e}", "Failed to migrate file snapshot: {e}");
        let tx = self.conn.unchecked_transaction().map_err(fail)?;
        let n = tx
            .execute(
                "INSERT OR REPLACE INTO file_state
                    (pair_id, rel_path, size, mtime_ns, file_id, hash_hex, hash_at)
                 SELECT ?2, rel_path, size, mtime_ns, file_id, hash_hex, hash_at
                 FROM file_state WHERE pair_id = ?1",
                params![from, to],
            )
            .map_err(fail)?;
        tx.execute(
            "INSERT OR REPLACE INTO pair_state
                (pair_id, pair_name, last_sync_at, last_status, added, updated, deleted, versioned, failed, message)
             SELECT ?2, pair_name, last_sync_at, last_status, added, updated, deleted, versioned, failed, message
             FROM pair_state WHERE pair_id = ?1",
            params![from, to],
        )
        .map_err(fail)?;
        tx.commit().map_err(fail)?;
        Ok(n)
    }

    pub fn insert_log(&self, log: &NewLog) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO sync_log (pair_id, pair_name, started_at, finished_at, status,
                    added, updated, deleted, versioned, skipped, failed, trigger_kind, message)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    log.pair_id,
                    log.pair_name,
                    log.started_at,
                    log.finished_at,
                    log.status,
                    log.counts.added,
                    log.counts.updated,
                    log.counts.deleted,
                    log.counts.versioned,
                    log.counts.skipped,
                    log.counts.failed,
                    log.trigger,
                    log.message,
                ],
            )
            .map_err(|e| crate::msg!("写入同步日志失败: {e}", "Failed to write sync log: {e}"))?;
        Ok(())
    }

    pub fn history(&self, limit: u32) -> Result<Vec<LogRow>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT id, pair_id, pair_name, started_at, finished_at, status,
                        added, updated, deleted, versioned, skipped, failed, trigger_kind, message
                 FROM sync_log ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| crate::msg!("查询日志失败: {e}", "Failed to query log: {e}"))?;
        let rows = st
            .query_map(params![limit], |row| {
                Ok(LogRow {
                    id: row.get(0)?,
                    pair_id: row.get(1)?,
                    pair_name: row.get(2)?,
                    started_at: row.get(3)?,
                    finished_at: row.get(4)?,
                    status: row.get(5)?,
                    added: row.get(6)?,
                    updated: row.get(7)?,
                    deleted: row.get(8)?,
                    versioned: row.get(9)?,
                    skipped: row.get(10)?,
                    failed: row.get(11)?,
                    trigger: row.get(12)?,
                    message: row.get(13)?,
                })
            })
            .map_err(|e| crate::msg!("查询日志失败: {e}", "Failed to query log: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| crate::msg!("读取日志失败: {e}", "Failed to read log: {e}"))
    }

    pub fn clear_history(&self) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM sync_log", [])
            .map_err(|e| crate::msg!("清空日志失败: {e}", "Failed to clear log: {e}"))?;
        Ok(())
    }

    pub fn upsert_pair_state(&self, st: &PairStateDto) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO pair_state (pair_id, pair_name, last_sync_at, last_status,
                    added, updated, deleted, versioned, failed, message)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(pair_id) DO UPDATE SET
                    pair_name = excluded.pair_name,
                    last_sync_at = excluded.last_sync_at,
                    last_status = excluded.last_status,
                    added = excluded.added,
                    updated = excluded.updated,
                    deleted = excluded.deleted,
                    versioned = excluded.versioned,
                    failed = excluded.failed,
                    message = excluded.message",
                params![
                    st.pair_id,
                    st.pair_name,
                    st.last_sync_at,
                    st.last_status,
                    st.added,
                    st.updated,
                    st.deleted,
                    st.versioned,
                    st.failed,
                    st.message,
                ],
            )
            .map_err(|e| crate::msg!("更新同步状态失败: {e}", "Failed to update sync state: {e}"))?;
        Ok(())
    }

    pub fn pair_state(&self, pair_id: &str) -> Result<Option<PairStateDto>, String> {
        self.conn
            .query_row(
                "SELECT pair_id, pair_name, last_sync_at, last_status,
                        added, updated, deleted, versioned, failed, message
                 FROM pair_state WHERE pair_id = ?1",
                params![pair_id],
                |row| {
                    Ok(PairStateDto {
                        pair_id: row.get(0)?,
                        pair_name: row.get(1)?,
                        last_sync_at: row.get(2)?,
                        last_status: row.get(3)?,
                        added: row.get(4)?,
                        updated: row.get(5)?,
                        deleted: row.get(6)?,
                        versioned: row.get(7)?,
                        failed: row.get(8)?,
                        message: row.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(|e| crate::msg!("查询同步状态失败: {e}", "Failed to query sync state: {e}"))
    }

    pub fn replace_file_state(
        &self,
        pair_id: &str,
        files: &BTreeMap<String, FileMeta>,
    ) -> Result<(), String> {
        let tx = self
            .conn
            .unchecked_transaction()
            .map_err(|e| crate::msg!("更新文件快照失败: {e}", "Failed to update file snapshot: {e}"))?;
        tx.execute("DELETE FROM file_state WHERE pair_id = ?1", params![pair_id])
            .map_err(|e| crate::msg!("更新文件快照失败: {e}", "Failed to update file snapshot: {e}"))?;
        {
            let mut st = tx
                .prepare(
                    "INSERT INTO file_state (pair_id, rel_path, size, mtime_ns)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(|e| crate::msg!("更新文件快照失败: {e}", "Failed to update file snapshot: {e}"))?;
            for meta in files.values() {
                st.execute(params![pair_id, meta.rel, meta.size as i64, meta.mtime_ns])
                    .map_err(|e| crate::msg!("更新文件快照失败: {e}", "Failed to update file snapshot: {e}"))?;
            }
        }
        tx.commit().map_err(|e| crate::msg!("更新文件快照失败: {e}", "Failed to update file snapshot: {e}"))?;
        Ok(())
    }

    pub fn file_state_count(&self, pair_id: &str) -> Result<i64, String> {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM file_state WHERE pair_id = ?1",
                params![pair_id],
                |row| row.get(0),
            )
            .map_err(|e| crate::msg!("查询文件快照失败: {e}", "Failed to query file snapshot: {e}"))
    }

    /// 读取某文件夹对的上次成功同步快照（key 为规范化相对路径）
    pub fn load_file_state(
        &self,
        pair_id: &str,
    ) -> Result<BTreeMap<String, FileMeta>, String> {
        let mut st = self
            .conn
            .prepare(
                "SELECT rel_path, size, mtime_ns FROM file_state WHERE pair_id = ?1",
            )
            .map_err(|e| crate::msg!("查询文件快照失败: {e}", "Failed to query file snapshot: {e}"))?;
        let rows = st
            .query_map(params![pair_id], |row| {
                let rel: String = row.get(0)?;
                let size: i64 = row.get(1)?;
                let mtime_ns: i64 = row.get(2)?;
                Ok((rel, size, mtime_ns))
            })
            .map_err(|e| crate::msg!("查询文件快照失败: {e}", "Failed to query file snapshot: {e}"))?;
        let mut map = BTreeMap::new();
        for r in rows {
            let (rel, size, mtime_ns) =
                r.map_err(|e| crate::msg!("读取文件快照失败: {e}", "Read file snapshot failed: {e}"))?;
            let key = crate::core::normalize_key(&rel);
            map.insert(
                key,
                FileMeta { rel, size: size as u64, mtime_ns },
            );
        }
        Ok(map)
    }

    /// 增量更新文件快照：与旧快照比对后仅写入差异条目。
    /// 大目录下避免整表 DELETE + 重灌（初始同步旧表为空时直接走整表替换）。
    pub fn sync_file_state(
        &self,
        pair_id: &str,
        new: &BTreeMap<String, FileMeta>,
    ) -> Result<(), String> {
        let old = self.load_file_state(pair_id)?;
        if old.is_empty() {
            return self.replace_file_state(pair_id, new);
        }

        let fail = |e: rusqlite::Error| {
            crate::msg!("更新文件快照失败: {e}", "Failed to update file snapshot: {e}")
        };
        let mut removals: Vec<&str> = Vec::new();
        for (k, ov) in &old {
            match new.get(k) {
                None => removals.push(&ov.rel),
                // rel 大小写/分隔符变化：规范化 key 相同但主键不同，旧行需删
                Some(nv) if nv.rel != ov.rel => removals.push(&ov.rel),
                _ => {}
            }
        }
        let mut upserts: Vec<&FileMeta> = Vec::new();
        for (k, nv) in new {
            match old.get(k) {
                Some(ov)
                    if ov.rel == nv.rel && ov.size == nv.size && ov.mtime_ns == nv.mtime_ns => {}
                _ => upserts.push(nv),
            }
        }
        if removals.is_empty() && upserts.is_empty() {
            return Ok(());
        }

        let tx = self.conn.unchecked_transaction().map_err(fail)?;
        {
            let mut st = tx
                .prepare("DELETE FROM file_state WHERE pair_id = ?1 AND rel_path = ?2")
                .map_err(fail)?;
            for rel in &removals {
                st.execute(params![pair_id, rel]).map_err(fail)?;
            }
        }
        {
            let mut st = tx
                .prepare(
                    "INSERT OR REPLACE INTO file_state (pair_id, rel_path, size, mtime_ns)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(fail)?;
            for m in &upserts {
                st.execute(params![pair_id, m.rel, m.size as i64, m.mtime_ns])
                    .map_err(fail)?;
            }
        }
        tx.commit().map_err(fail)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_state_roundtrip_and_normalize() {
        let dir = std::env::temp_dir().join(format!("vinesync_db_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("t.db")).unwrap();

        let mut m = BTreeMap::new();
        m.insert(
            "a/b.txt".to_string(),
            FileMeta { rel: "A\\B.txt".into(), size: 10, mtime_ns: 123 },
        );
        m.insert(
            "c.txt".to_string(),
            FileMeta { rel: "c.txt".into(), size: 20, mtime_ns: 456 },
        );
        db.replace_file_state("p1", &m).unwrap();
        db.replace_file_state("p2", &BTreeMap::new()).unwrap();

        let loaded = db.load_file_state("p1").unwrap();
        assert_eq!(loaded.len(), 2);
        // key 为规范化路径（小写、分隔符统一），rel 保留原始写法
        let f = loaded.get("a/b.txt").expect("normalized key");
        assert_eq!(f.rel, "A\\B.txt");
        assert_eq!(f.size, 10);
        assert_eq!(f.mtime_ns, 123);

        // 其他 pair 不受影响；空/缺失 pair 返回空表
        assert!(db.load_file_state("p2").unwrap().is_empty());
        assert!(db.load_file_state("missing").unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_state_delta_writes_only_differences() {
        let dir = std::env::temp_dir().join(format!("vinesync_db_delta_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("t.db")).unwrap();

        // 初始整表写入
        let mut base = BTreeMap::new();
        base.insert("a.txt".into(), FileMeta { rel: "a.txt".into(), size: 10, mtime_ns: 1 });
        base.insert("b.txt".into(), FileMeta { rel: "b.txt".into(), size: 20, mtime_ns: 2 });
        db.sync_file_state("p", &base).unwrap();
        assert_eq!(db.file_state_count("p").unwrap(), 2);

        // 增量：a 变化、b 删除、c 新增
        let mut next = BTreeMap::new();
        next.insert("a.txt".into(), FileMeta { rel: "a.txt".into(), size: 11, mtime_ns: 3 });
        next.insert("c.txt".into(), FileMeta { rel: "c.txt".into(), size: 30, mtime_ns: 4 });
        db.sync_file_state("p", &next).unwrap();
        let loaded = db.load_file_state("p").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded["a.txt"].size, 11);
        assert!(loaded.contains_key("c.txt"));
        assert!(!loaded.contains_key("b.txt"));

        // 幂等：相同内容再次同步不报错、结果不变
        db.sync_file_state("p", &next).unwrap();
        assert_eq!(db.file_state_count("p").unwrap(), 2);

        // rel 大小写变化（规范化 key 相同）：旧行删除、新行插入，不产生重复
        let mut cased = BTreeMap::new();
        cased.insert("c.txt".into(), FileMeta { rel: "C.txt".into(), size: 30, mtime_ns: 4 });
        cased.insert("a.txt".into(), FileMeta { rel: "a.txt".into(), size: 11, mtime_ns: 3 });
        db.sync_file_state("p", &cased).unwrap();
        let loaded = db.load_file_state("p").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded["c.txt"].rel, "C.txt");
        assert_eq!(db.file_state_count("p").unwrap(), 2, "大小写变化不应产生重复行");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_file_state_schema_is_migrated() {
        let dir = std::env::temp_dir().join(format!("vinesync_db_legacy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("legacy.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE file_state (
                 pair_id TEXT NOT NULL, rel_path TEXT NOT NULL,
                 size INTEGER NOT NULL, mtime_ns INTEGER NOT NULL,
                 PRIMARY KEY (pair_id, rel_path)
             ) WITHOUT ROWID;
             INSERT INTO file_state VALUES ('p1', 'a.txt', 3, 123);",
        )
        .unwrap();
        drop(conn);

        let db = Db::open(&path).unwrap();
        let rows = db.load_file_state("p1").unwrap();
        assert_eq!(rows.len(), 1, "旧表数据迁移后必须保留");
        assert_eq!(rows["a.txt"].size, 3);
        let identities = db.load_file_identities("p1").unwrap();
        assert_eq!(identities["a.txt"].hash_at, 0, "旧行没有摘要，校验时间应为 0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_vault_roots_schema_migrates_without_data_loss() {
        let dir = std::env::temp_dir().join(format!(
            "vinesync_db_migrate_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.db");
        // 用旧版 schema 建库（vault_roots 无镜像列），写入一行数据
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE vault_roots (
                    id TEXT PRIMARY KEY, name TEXT NOT NULL, volume_id TEXT NOT NULL DEFAULT '',
                    root_path TEXT NOT NULL, include_pat TEXT NOT NULL DEFAULT '',
                    exclude_pat TEXT NOT NULL DEFAULT '', file_count INTEGER NOT NULL DEFAULT 0,
                    dir_count INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL,
                    last_import_at TEXT NOT NULL
                 );",
            )
            .unwrap();
            c.execute(
                "INSERT INTO vault_roots (id, name, volume_id, root_path, file_count, created_at, last_import_at)
                 VALUES ('R1', 'OldVault', 'S1', 'C:/old', 7, 't', 't')",
                [],
            )
            .unwrap();
        }
        // 打开即迁移
        let db = Db::open(&path).unwrap();
        let cols: Vec<String> = db
            .connection()
            .prepare("PRAGMA table_info(vault_roots)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(cols.contains(&"mirror_volume_id".to_string()));
        assert!(cols.contains(&"mirror_root_path".to_string()));
        let (name, files, mir): (String, i64, String) = db
            .connection()
            .query_row(
                "SELECT name, file_count, mirror_volume_id FROM vault_roots WHERE id = 'R1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(name, "OldVault");
        assert_eq!(files, 7, "原数据不能丢");
        assert_eq!(mir, "", "新列默认为空");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_vault_nodes_schema_migrates_deleted_at() {
        let dir = std::env::temp_dir().join(format!(
            "vinesync_db_migrate_nodes_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old_nodes.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE vault_roots (
                    id TEXT PRIMARY KEY, name TEXT NOT NULL, volume_id TEXT NOT NULL DEFAULT '',
                    root_path TEXT NOT NULL, mirror_volume_id TEXT NOT NULL DEFAULT '',
                    mirror_root_path TEXT NOT NULL DEFAULT '', include_pat TEXT NOT NULL DEFAULT '',
                    exclude_pat TEXT NOT NULL DEFAULT '', file_count INTEGER NOT NULL DEFAULT 0,
                    dir_count INTEGER NOT NULL DEFAULT 0, created_at TEXT NOT NULL,
                    last_import_at TEXT NOT NULL
                 );
                 CREATE TABLE vault_nodes (
                    id TEXT PRIMARY KEY, root_id TEXT NOT NULL, parent_id TEXT,
                    name TEXT NOT NULL, kind TEXT NOT NULL, size INTEGER NOT NULL DEFAULT 0,
                    mtime_ns INTEGER NOT NULL DEFAULT 0, file_id TEXT, content_hash TEXT,
                    primary_volume_id TEXT NOT NULL DEFAULT '', primary_rel TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT 'inLibrary'
                 );
                 CREATE TABLE operations (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, root_id TEXT NOT NULL, kind TEXT NOT NULL,
                    node_id TEXT, from_path TEXT, to_path TEXT, payload TEXT NOT NULL DEFAULT '{}',
                    status TEXT NOT NULL DEFAULT 'pending', created_at TEXT NOT NULL, applied_at TEXT
                 );
                 INSERT INTO vault_roots (id, name, root_path, created_at, last_import_at)
                   VALUES ('R', 'Old', 'C:/old', 't', 't');
                 INSERT INTO vault_nodes (id, root_id, name, kind, primary_rel, status)
                   VALUES ('N1', 'R', 'a.txt', 'file', 'a.txt', 'deleted'),
                          ('N2', 'R', 'b.txt', 'file', 'b.txt', 'inLibrary');
                 INSERT INTO operations (root_id, kind, node_id, status, created_at)
                   VALUES ('R', 'delete', 'N1', 'applied', '2020-05-05 10:00:00');",
            )
            .unwrap();
        }
        let db = Db::open(&path).unwrap();
        let cols: Vec<String> = db
            .connection()
            .prepare("PRAGMA table_info(vault_nodes)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(cols.contains(&"deleted_at".to_string()));
        let (at, live, untouched): (String, Option<String>, i64) = db
            .connection()
            .query_row(
                "SELECT n.deleted_at, o.node_id,
                        (SELECT COUNT(*) FROM vault_nodes WHERE status = 'inLibrary')
                 FROM vault_nodes n LEFT JOIN operations o ON o.node_id = n.id AND o.kind = 'delete'
                 WHERE n.id = 'N1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(at, "2020-05-05 10:00:00", "软删时间由 delete 操作回填");
        assert_eq!(live.as_deref(), Some("N1"));
        assert_eq!(untouched, 1, "活动节点不受影响");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
