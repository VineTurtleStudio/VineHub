//! 库模式逻辑操作（P3）：复制 / 移动 / 改名 / 删除 / 撤销。
//!
//! 设计约束（见 AGENTS.md）：
//! - **只改 SQLite 逻辑树与操作日志，绝不碰物理盘**；物理落地由 `core/materialize.rs` 负责。
//! - 每条操作在 `operations.payload` 里记录两类信息：
//!   1. `steps`：物化时要在卷上执行的原子物理步骤（按 rename → copy → delete 排序由物化器完成）。
//!   2. `undo`：操作前的节点快照，供撤销回滚逻辑树。
//! - 逻辑相对路径统一用 `/` 分隔（与 P2 建库一致）；物化器负责转成系统分隔符。
//! - 撤销只针对**尚未物化**的操作：直接回滚逻辑树并取消该操作。已物化的操作请从版本备份还原，
//!   避免实现复杂的反向物化（复制的反向删除、删除的反向版本还原）而引入误删风险。

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// 类型
// ---------------------------------------------------------------------------

/// 逻辑操作类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpKind {
    Copy,
    Move,
    Rename,
    Delete,
}

impl OpKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OpKind::Copy => "copy",
            OpKind::Move => "move",
            OpKind::Rename => "rename",
            OpKind::Delete => "delete",
        }
    }
}

/// 物化步骤（供 `core/materialize.rs` 消费）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PhysStep {
    /// 同卷原子改名/移动；目录移动自动覆盖整棵子树
    Rename { from: String, to: String },
    /// 复制单个文件（含大小与时间戳，物化后按此校验）
    Copy {
        from: String,
        to: String,
        size: u64,
        mtime_ns: i64,
    },
    /// 文件移入版本备份后删除
    Delete {
        rel: String,
        size: u64,
        mtime_ns: i64,
    },
    /// 建目录
    Mkdir { rel: String },
    /// 删空目录
    Rmdir { rel: String },
}

/// 撤销快照：把节点恢复成操作前的状态
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub primary_rel: String,
    pub status: String,
}

/// 操作载荷：物化步骤 + 撤销信息
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpPayload {
    pub steps: Vec<PhysStep>,
    pub undo: Vec<UndoEntry>,
    /// 本操作新建的节点 id，撤销时连同其子树一起删除
    pub created_ids: Vec<String>,
}

/// 逻辑节点完整行
#[derive(Debug, Clone)]
pub struct NodeRow {
    pub id: String,
    pub root_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub kind: String,
    pub size: i64,
    pub mtime_ns: i64,
    pub primary_volume_id: String,
    pub primary_rel: String,
    pub status: String,
}

/// 逻辑操作结果（回给 UI）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultOpResult {
    pub op_id: i64,
    pub kind: String,
    pub node_id: String,
    pub name: String,
    /// 受影响的节点数（含子树）
    pub affected: usize,
    /// 物化步骤数
    pub steps: usize,
}

/// 操作列表条目
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpInfo {
    pub id: i64,
    pub root_id: String,
    pub kind: String,
    pub node_id: Option<String>,
    pub from_path: Option<String>,
    pub to_path: Option<String>,
    pub status: String,
    pub created_at: String,
    pub applied_at: Option<String>,
    pub steps: usize,
}

// ---------------------------------------------------------------------------
// 内部辅助
// ---------------------------------------------------------------------------

fn now_str() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

const NODE_COLS: &str =
    "id, root_id, parent_id, name, kind, size, mtime_ns, primary_volume_id, primary_rel, status";

fn map_node(r: &rusqlite::Row<'_>) -> rusqlite::Result<NodeRow> {
    Ok(NodeRow {
        id: r.get(0)?,
        root_id: r.get(1)?,
        parent_id: r.get(2)?,
        name: r.get(3)?,
        kind: r.get(4)?,
        size: r.get(5)?,
        mtime_ns: r.get(6)?,
        primary_volume_id: r.get(7)?,
        primary_rel: r.get(8)?,
        status: r.get(9)?,
    })
}

pub fn get_node(conn: &Connection, id: &str) -> Result<Option<NodeRow>, String> {
    conn.query_row(
        &format!("SELECT {NODE_COLS} FROM vault_nodes WHERE id = ?1"),
        params![id],
        map_node,
    )
    .optional()
    .map_err(|e| format!("读取节点失败: {e}"))
}

/// 取整棵子树（含自身），按层级顺序：父在子前。
pub fn subtree(conn: &Connection, id: &str) -> Result<Vec<NodeRow>, String> {
    let root = get_node(conn, id)?.ok_or_else(|| format!("节点不存在: {id}"))?;
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let parent_id = out[i].id.clone();
        let mut st = conn
            .prepare(&format!(
                "SELECT {NODE_COLS} FROM vault_nodes WHERE parent_id = ?1 AND status = 'inLibrary' ORDER BY name COLLATE NOCASE"
            ))
            .map_err(|e| format!("准备子树查询失败: {e}"))?;
        let rows = st
            .query_map(params![parent_id], map_node)
            .map_err(|e| format!("查询子树失败: {e}"))?;
        for row in rows {
            out.push(row.map_err(|e| format!("读取子树节点失败: {e}"))?);
        }
        i += 1;
    }
    Ok(out)
}

/// 同父下生成不重名的名字；后缀加在扩展名之前（文件）或末尾（目录）。
fn unique_name(conn: &Connection, parent_id: Option<&str>, desired: &str, kind: &str) -> String {
    let exists = |name: &str| -> bool {
        conn.query_row(
            "SELECT 1 FROM vault_nodes
             WHERE parent_id IS ?1 AND name = ?2 AND status = 'inLibrary' LIMIT 1",
            params![parent_id, name],
            |_| Ok(()),
        )
        .optional()
        .map(|v| v.is_some())
        .unwrap_or(false)
    };
    if !exists(desired) {
        return desired.to_string();
    }
    for n in 2..=999 {
        let candidate = if kind == "file" {
            match desired.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() && ext.len() <= 8 => {
                    format!("{stem} ({n}).{ext}")
                }
                _ => format!("{desired} ({n})"),
            }
        } else {
            format!("{desired} ({n})")
        };
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{desired} ({})", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0))
}

fn join_rel(parent_rel: &str, name: &str) -> String {
    if parent_rel.is_empty() {
        name.to_string()
    } else {
        format!("{parent_rel}/{name}")
    }
}

/// 级联改写子树 primary_rel：把 `old_prefix` 开头替换为 `new_prefix`。
fn repath_subtree(
    conn: &Connection,
    nodes: &[NodeRow],
    old_prefix: &str,
    new_prefix: &str,
) -> Result<(), String> {
    let mut st = conn
        .prepare("UPDATE vault_nodes SET primary_rel = ?1 WHERE id = ?2")
        .map_err(|e| format!("准备路径改写失败: {e}"))?;
    for node in nodes {
        let new_rel = if node.primary_rel == old_prefix {
            new_prefix.to_string()
        } else if let Some(suffix) = node.primary_rel.strip_prefix(&format!("{old_prefix}/")) {
            format!("{new_prefix}/{suffix}")
        } else {
            node.primary_rel.clone()
        };
        st.execute(params![new_rel, node.id])
            .map_err(|e| format!("改写节点路径失败: {e}"))?;
    }
    Ok(())
}

fn undo_entry(node: &NodeRow) -> UndoEntry {
    UndoEntry {
        id: node.id.clone(),
        parent_id: node.parent_id.clone(),
        name: node.name.clone(),
        primary_rel: node.primary_rel.clone(),
        status: node.status.clone(),
    }
}

fn append_op(
    conn: &Connection,
    root_id: &str,
    kind: OpKind,
    node_id: &str,
    from_path: &str,
    to_path: &str,
    payload: &OpPayload,
) -> Result<i64, String> {
    let payload_json = serde_json::to_string(payload).map_err(|e| format!("序列化操作载荷失败: {e}"))?;
    conn.execute(
        "INSERT INTO operations (root_id, kind, node_id, from_path, to_path, payload, status, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7)",
        params![root_id, kind.as_str(), node_id, from_path, to_path, payload_json, now_str()],
    )
    .map_err(|e| format!("写入操作日志失败: {e}"))?;
    Ok(conn.last_insert_rowid())
}

fn require_live(node: &NodeRow) -> Result<(), String> {
    if node.status != "inLibrary" {
        return Err(format!("节点不在库中（status={}），无法操作", node.status));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 逻辑操作
// ---------------------------------------------------------------------------

/// 重命名（含同目录内改名）：改 name 与 primary_rel，记录 rename 步骤。
pub fn rename_node(conn: &Connection, id: &str, new_name: &str) -> Result<VaultOpResult, String> {
    let name = new_name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err("名称不合法（不能为空、.、.. 或含路径分隔符）".into());
    }
    let node = get_node(conn, id)?.ok_or_else(|| format!("节点不存在: {id}"))?;
    require_live(&node)?;
    let new_name = unique_name(conn, node.parent_id.as_deref(), name, &node.kind);
    let old_rel = node.primary_rel.clone();
    let new_rel = match node.parent_id.as_deref() {
        Some(pid) => {
            let parent = get_node(conn, pid)?.ok_or("父节点不存在")?;
            join_rel(&parent.primary_rel, &new_name)
        }
        None => new_name.clone(),
    };

    // 子节点的路径也会被前缀替换，撤销快照必须覆盖整棵子树
    let nodes = subtree(conn, id)?;
    let undo: Vec<UndoEntry> = nodes.iter().map(undo_entry).collect();

    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    tx.execute(
        "UPDATE vault_nodes SET name = ?1, primary_rel = ?2 WHERE id = ?3",
        params![new_name, new_rel, id],
    )
    .map_err(|e| format!("改名失败: {e}"))?;
    if node.kind == "dir" {
        repath_subtree(&tx, &nodes, &old_rel, &new_rel)?;
    }
    let payload = OpPayload {
        steps: vec![PhysStep::Rename {
            from: old_rel.clone(),
            to: new_rel.clone(),
        }],
        undo,
        created_ids: vec![],
    };
    let op_id = append_op(&tx, &node.root_id, OpKind::Rename, id, &old_rel, &new_rel, &payload)?;
    tx.commit().map_err(|e| format!("提交改名失败: {e}"))?;

    Ok(VaultOpResult {
        op_id,
        kind: OpKind::Rename.as_str().into(),
        node_id: id.into(),
        name: new_name,
        affected: nodes.len(),
        steps: payload_steps_len(&payload),
    })
}

/// 移动：把节点挂到新的父节点下（parent_id=None 表示库根顶级），可选改名。
/// 同卷内物化为一次原子 rename。
pub fn move_node(
    conn: &Connection,
    id: &str,
    new_parent_id: Option<&str>,
    new_name: Option<&str>,
) -> Result<VaultOpResult, String> {
    let node = get_node(conn, id)?.ok_or_else(|| format!("节点不存在: {id}"))?;
    require_live(&node)?;

    // 不能移进自己或自己的后代，否则逻辑树成环
    if let Some(pid) = new_parent_id {
        if pid == id {
            return Err("不能把节点移动到自身之下".into());
        }
        let parent = get_node(conn, pid)?.ok_or("目标父节点不存在")?;
        require_live(&parent)?;
        if parent.kind != "dir" {
            return Err("目标父节点不是目录".into());
        }
        if parent.root_id != node.root_id {
            return Err("不能跨库移动（请先导入到同一库）".into());
        }
        for d in subtree(conn, id)? {
            if d.id == pid {
                return Err("不能把节点移动到自己的子目录之下".into());
            }
        }
    }

    let desired = new_name.unwrap_or(&node.name).trim();
    if desired.is_empty() || desired == "." || desired == ".." || desired.contains('/') || desired.contains('\\') {
        return Err("名称不合法".into());
    }
    let name = unique_name(conn, new_parent_id, desired, &node.kind);
    let new_rel = match new_parent_id {
        Some(pid) => {
            let parent = get_node(conn, pid)?.ok_or("目标父节点不存在")?;
            join_rel(&parent.primary_rel, &name)
        }
        None => name.clone(),
    };
    let old_rel = node.primary_rel.clone();
    if new_rel == old_rel {
        return Err("目标位置与当前位置相同".into());
    }

    let nodes = subtree(conn, id)?;
    let mut undo = Vec::with_capacity(nodes.len());
    for n in &nodes {
        undo.push(undo_entry(n));
    }

    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    tx.execute(
        "UPDATE vault_nodes SET parent_id = ?1, name = ?2, primary_rel = ?3 WHERE id = ?4",
        params![new_parent_id, name, new_rel, id],
    )
    .map_err(|e| format!("移动节点失败: {e}"))?;
    repath_subtree(&tx, &nodes, &old_rel, &new_rel)?;

    let payload = OpPayload {
        steps: vec![PhysStep::Rename {
            from: old_rel.clone(),
            to: new_rel.clone(),
        }],
        undo,
        created_ids: vec![],
    };
    let op_id = append_op(&tx, &node.root_id, OpKind::Move, id, &old_rel, &new_rel, &payload)?;
    tx.commit().map_err(|e| format!("提交移动失败: {e}"))?;

    Ok(VaultOpResult {
        op_id,
        kind: OpKind::Move.as_str().into(),
        node_id: id.into(),
        name,
        affected: nodes.len(),
        steps: 1,
    })
}

/// 复制：递归克隆整棵子树到目标父节点下（parent_id=None 表示库根顶级）。
/// 物化为逐文件 Copy + 逐目录 Mkdir（目录先建）。
pub fn copy_node(
    conn: &Connection,
    id: &str,
    new_parent_id: Option<&str>,
    new_name: Option<&str>,
) -> Result<VaultOpResult, String> {
    let node = get_node(conn, id)?.ok_or_else(|| format!("节点不存在: {id}"))?;
    require_live(&node)?;
    let nodes = subtree(conn, id)?;

    if let Some(pid) = new_parent_id {
        let parent = get_node(conn, pid)?.ok_or("目标父节点不存在")?;
        require_live(&parent)?;
        if parent.kind != "dir" {
            return Err("目标父节点不是目录".into());
        }
        if parent.root_id != node.root_id {
            return Err("不能跨库复制（请先导入到同一库）".into());
        }
    }

    let desired = new_name.unwrap_or(&node.name).trim();
    if desired.is_empty() || desired == "." || desired == ".." || desired.contains('/') || desired.contains('\\') {
        return Err("名称不合法".into());
    }
    let name = unique_name(conn, new_parent_id, desired, &node.kind);
    let new_root_rel = match new_parent_id {
        Some(pid) => {
            let parent = get_node(conn, pid)?.ok_or("目标父节点不存在")?;
            join_rel(&parent.primary_rel, &name)
        }
        None => name.clone(),
    };
    let old_root_rel = node.primary_rel.clone();

    // 生成 id 映射与 rel 映射
    let mut id_map = std::collections::HashMap::new();
    let mut rel_map = std::collections::HashMap::new();
    for n in &nodes {
        id_map.insert(n.id.clone(), uuid::Uuid::new_v4().to_string());
        let new_rel = if n.id == id {
            new_root_rel.clone()
        } else if let Some(suffix) = n.primary_rel.strip_prefix(&format!("{old_root_rel}/")) {
            format!("{new_root_rel}/{suffix}")
        } else {
            // 理论上不会出现；保守地按名字重建
            join_rel(&new_root_rel, &n.name)
        };
        rel_map.insert(n.id.clone(), new_rel);
    }

    let mut steps = Vec::with_capacity(nodes.len());
    // 目录先建（父在子前，subtree 已保证顺序）
    for n in &nodes {
        if n.kind == "dir" {
            steps.push(PhysStep::Mkdir {
                rel: rel_map[&n.id].clone(),
            });
        }
    }
    // 再复制文件
    for n in &nodes {
        if n.kind == "file" {
            steps.push(PhysStep::Copy {
                from: n.primary_rel.clone(),
                to: rel_map[&n.id].clone(),
                size: n.size as u64,
                mtime_ns: n.mtime_ns,
            });
        }
    }

    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    let mut st = tx
        .prepare(
            "INSERT INTO vault_nodes
             (id, root_id, parent_id, name, kind, size, mtime_ns, file_id, content_hash, primary_volume_id, primary_rel, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?9, 'inLibrary')",
        )
        .map_err(|e| format!("准备复制节点失败: {e}"))?;
    for n in &nodes {
        let new_parent = if n.id == id {
            new_parent_id.map(|s| s.to_string())
        } else {
            id_map.get(n.parent_id.as_deref().unwrap_or("")).cloned()
        };
        st.execute(params![
            id_map[&n.id],
            node.root_id,
            new_parent,
            if n.id == id { name.clone() } else { n.name.clone() },
            n.kind,
            n.size,
            n.mtime_ns,
            n.primary_volume_id,
            rel_map[&n.id],
        ])
        .map_err(|e| format!("写入复制节点失败: {e}"))?;
    }
    drop(st);

    let payload = OpPayload {
        steps: steps.clone(),
        undo: vec![undo_entry(&node)],
        created_ids: nodes.iter().map(|n| id_map[&n.id].clone()).collect(),
    };
    let op_id = append_op(
        &tx,
        &node.root_id,
        OpKind::Copy,
        id,
        &old_root_rel,
        &new_root_rel,
        &payload,
    )?;
    tx.commit().map_err(|e| format!("提交复制失败: {e}"))?;

    Ok(VaultOpResult {
        op_id,
        kind: OpKind::Copy.as_str().into(),
        node_id: id_map[id].clone(),
        name,
        affected: nodes.len(),
        steps: steps.len(),
    })
}

/// 删除（软删）：子树标记 status='deleted'，物化时逐文件移入版本备份后删除。
pub fn delete_node(conn: &Connection, id: &str) -> Result<VaultOpResult, String> {
    let node = get_node(conn, id)?.ok_or_else(|| format!("节点不存在: {id}"))?;
    require_live(&node)?;
    let nodes = subtree(conn, id)?;

    // 深的目录排在前面，物化删目录时从叶子往根走
    let mut ordered: Vec<NodeRow> = nodes.clone();
    ordered.sort_by_key(|a| std::cmp::Reverse(a.primary_rel.len()));

    let mut steps = Vec::with_capacity(ordered.len());
    for n in &ordered {
        if n.kind == "file" {
            steps.push(PhysStep::Delete {
                rel: n.primary_rel.clone(),
                size: n.size as u64,
                mtime_ns: n.mtime_ns,
            });
        } else {
            steps.push(PhysStep::Rmdir {
                rel: n.primary_rel.clone(),
            });
        }
    }

    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;
    let mut st = tx
        .prepare("UPDATE vault_nodes SET status = 'deleted', deleted_at = ?2 WHERE id = ?1")
        .map_err(|e| format!("准备删除失败: {e}"))?;
    let deleted_at = now_str();
    for n in &nodes {
        st.execute(params![n.id, deleted_at]).map_err(|e| format!("标记删除失败: {e}"))?;
    }
    drop(st);

    let payload = OpPayload {
        steps: steps.clone(),
        undo: nodes.iter().map(undo_entry).collect(),
        created_ids: vec![],
    };
    let op_id = append_op(
        &tx,
        &node.root_id,
        OpKind::Delete,
        id,
        &node.primary_rel,
        "",
        &payload,
    )?;
    tx.commit().map_err(|e| format!("提交删除失败: {e}"))?;

    Ok(VaultOpResult {
        op_id,
        kind: OpKind::Delete.as_str().into(),
        node_id: id.into(),
        name: node.name,
        affected: nodes.len(),
        steps: steps.len(),
    })
}

/// 撤销最后一条**尚未物化**的操作：回滚逻辑树 + 取消该操作。
/// 已物化的操作不能用本函数撤销（会提示从版本备份还原）。
pub fn undo_last(conn: &Connection, root_id: &str) -> Result<VaultOpResult, String> {
    let row: Option<(i64, String, Option<String>, String)> = conn
        .query_row(
            "SELECT id, kind, node_id, payload FROM operations
             WHERE root_id = ?1 AND status = 'pending' ORDER BY id DESC LIMIT 1",
            params![root_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| format!("查询可撤销操作失败: {e}"))?;
    let (op_id, kind, node_id, payload_json) =
        row.ok_or("没有可撤销的待物化操作；已同步的操作请从版本备份还原")?;
    let payload: OpPayload = serde_json::from_str(&payload_json)
        .map_err(|e| format!("解析操作载荷失败: {e}"))?;

    let tx = conn.unchecked_transaction().map_err(|e| format!("开启事务失败: {e}"))?;

    // 1) 撤销新建的节点（复制操作）：连同其子树一起删。
    // created_ids 含子树全部节点，删父后子已不存在，直接按 id 删除即可（幂等）。
    for created in &payload.created_ids {
        tx.execute("DELETE FROM vault_nodes WHERE id = ?1", params![created])
            .map_err(|e| format!("撤销复制失败: {e}"))?;
    }
    // 2) 恢复快照
    for entry in &payload.undo {
        // 若节点已被上面的删除清理，跳过
        let exists: bool = tx
            .query_row(
                "SELECT 1 FROM vault_nodes WHERE id = ?1",
                params![entry.id],
                |_| Ok(true),
            )
            .optional()
            .map(|v| v.is_some())
            .unwrap_or(false);
        if !exists {
            continue;
        }
        tx.execute(
            "UPDATE vault_nodes SET parent_id = ?1, name = ?2, primary_rel = ?3, status = ?4, deleted_at = NULL WHERE id = ?5",
            params![entry.parent_id, entry.name, entry.primary_rel, entry.status, entry.id],
        )
        .map_err(|e| format!("回滚节点失败: {e}"))?;
    }
    tx.execute(
        "UPDATE operations SET status = 'cancelled' WHERE id = ?1",
        params![op_id],
    )
    .map_err(|e| format!("取消操作失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交撤销失败: {e}"))?;

    Ok(VaultOpResult {
        op_id,
        kind,
        node_id: node_id.unwrap_or_default(),
        name: String::new(),
        affected: payload.undo.len(),
        steps: 0,
    })
}

/// 列出库根的操作历史
pub fn list_ops(conn: &Connection, root_id: &str, limit: i64) -> Result<Vec<OpInfo>, String> {
    let limit = limit.clamp(1, 500);
    let mut st = conn
        .prepare(
            "SELECT id, root_id, kind, node_id, from_path, to_path, status, created_at, applied_at, payload
             FROM operations WHERE root_id = ?1 ORDER BY id DESC LIMIT ?2",
        )
        .map_err(|e| format!("准备操作查询失败: {e}"))?;
    let rows = st
        .query_map(params![root_id, limit], |r| {
            let payload: String = r.get(9)?;
            let steps = serde_json::from_str::<OpPayload>(&payload)
                .map(|p| p.steps.len())
                .unwrap_or(0);
            Ok(OpInfo {
                id: r.get(0)?,
                root_id: r.get(1)?,
                kind: r.get(2)?,
                node_id: r.get(3)?,
                from_path: r.get(4)?,
                to_path: r.get(5)?,
                status: r.get(6)?,
                created_at: r.get(7)?,
                applied_at: r.get(8)?,
                steps,
            })
        })
        .map_err(|e| format!("查询操作失败: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(|e| format!("读取操作失败: {e}"))
}

/// 取所有待物化操作的 (id, payload)
pub fn pending_ops(conn: &Connection) -> Result<Vec<(i64, OpPayload)>, String> {
    let mut st = conn
        .prepare("SELECT id, payload FROM operations WHERE status = 'pending' ORDER BY id")
        .map_err(|e| format!("准备待物化查询失败: {e}"))?;
    let rows = st
        .query_map([], |r| {
            let id: i64 = r.get(0)?;
            let json: String = r.get(1)?;
            Ok((id, json))
        })
        .map_err(|e| format!("查询待物化操作失败: {e}"))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, json) = row.map_err(|e| format!("读取待物化操作失败: {e}"))?;
        let p: OpPayload = serde_json::from_str(&json)
            .map_err(|e| format!("解析操作载荷失败: {e}"))?;
        out.push((id, p));
    }
    Ok(out)
}

/// 把操作标记为已物化 / 失败
pub fn mark_op(conn: &Connection, op_id: i64, status: &str) -> Result<(), String> {
    let applied_at = if status == "applied" {
        Some(now_str())
    } else {
        None
    };
    conn.execute(
        "UPDATE operations SET status = ?1, applied_at = ?2 WHERE id = ?3",
        params![status, applied_at, op_id],
    )
    .map_err(|e| format!("更新操作状态失败: {e}"))?;
    Ok(())
}

fn payload_steps_len(p: &OpPayload) -> usize {
    p.steps.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::db::Db;
    use crate::storage::vault::{import_vault, list_children, status};

    fn temp_db(tag: &str) -> (std::path::PathBuf, Db, String) {
        let dir = std::env::temp_dir().join(format!("vinesync_ops_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("state.db")).unwrap();
        let root = dir.join("src");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"hello").unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"world!!").unwrap();
        let rid = import_vault(db.connection(), "T", &root, "V", &[], &[])
            .unwrap()
            .root_id;
        (dir, db, rid)
    }

    fn find_by_rel(conn: &Connection, root_id: &str, rel: &str) -> Option<NodeRow> {
        conn.query_row(
            &format!("SELECT {NODE_COLS} FROM vault_nodes WHERE root_id = ?1 AND primary_rel = ?2"),
            params![root_id, rel],
            map_node,
        )
        .optional()
        .unwrap()
    }

    #[test]
    fn rename_updates_subtree_rel_and_records_undo() {
        let (dir, db, rid) = temp_db("rename");
        let conn = db.connection();
        let sub = find_by_rel(conn, &rid, "sub").unwrap();
        let r = rename_node(conn, &sub.id, "newsub").unwrap();
        assert_eq!(r.affected, 2, "目录 + 其下文件");
        assert_eq!(r.steps, 1);
        assert!(find_by_rel(conn, &rid, "sub").is_none());
        assert!(find_by_rel(conn, &rid, "newsub/b.txt").is_some());
        assert_eq!(status(conn).unwrap().pending_ops, 1);

        undo_last(conn, &rid).unwrap();
        assert!(find_by_rel(conn, &rid, "sub/b.txt").is_some());
        assert!(find_by_rel(conn, &rid, "newsub/b.txt").is_none());
        assert_eq!(status(conn).unwrap().pending_ops, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn move_rejects_cycle_and_repaths() {
        let (dir, db, rid) = temp_db("move");
        let conn = db.connection();
        let sub = find_by_rel(conn, &rid, "sub").unwrap();
        let file = find_by_rel(conn, &rid, "sub/b.txt").unwrap();
        assert!(move_node(conn, &sub.id, Some(&file.id), None).is_err(), "不能移进自身后代");

        let r = move_node(conn, &file.id, None, None).unwrap();
        assert_eq!(r.kind, "move");
        assert!(find_by_rel(conn, &rid, "b.txt").is_some());
        assert!(find_by_rel(conn, &rid, "sub/b.txt").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_creates_independent_subtree_and_undo_removes_it() {
        let (dir, db, rid) = temp_db("copy");
        let conn = db.connection();
        let sub = find_by_rel(conn, &rid, "sub").unwrap();
        let r = copy_node(conn, &sub.id, None, None).unwrap();
        assert_eq!(r.affected, 2);
        assert_eq!(r.steps, 2, "1 mkdir + 1 copy");
        // 出现 sub (2)
        assert!(find_by_rel(conn, &rid, "sub (2)/b.txt").is_some());
        assert_eq!(status(conn).unwrap().files, 3);

        undo_last(conn, &rid).unwrap();
        assert_eq!(status(conn).unwrap().files, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_is_soft_and_undo_restores() {
        let (dir, db, rid) = temp_db("delete");
        let conn = db.connection();
        let sub = find_by_rel(conn, &rid, "sub").unwrap();
        let r = delete_node(conn, &sub.id).unwrap();
        assert_eq!(r.affected, 2);
        assert_eq!(status(conn).unwrap().files, 1, "soft-deleted nodes excluded from active tree");
        let live = list_children(conn, &rid, None).unwrap();
        assert!(!live.iter().any(|n| n.name == "sub"), "软删节点不再出现在活动树");

        undo_last(conn, &rid).unwrap();
        assert!(find_by_rel(conn, &rid, "sub/b.txt").unwrap().status == "inLibrary");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn operations_exclude_deleted_from_tree() {
        let (dir, db, rid) = temp_db("tree");
        let conn = db.connection();
        let file = find_by_rel(conn, &rid, "a.txt").unwrap();
        delete_node(conn, &file.id).unwrap();
        let ops = list_ops(conn, &rid, 10).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].kind, "delete");
        assert_eq!(ops[0].status, "pending");
        assert_eq!(ops[0].steps, 1);
        let pending = pending_ops(conn).unwrap();
        assert_eq!(pending.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
