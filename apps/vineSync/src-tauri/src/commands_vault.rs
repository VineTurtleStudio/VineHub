//! 库模式（P1+P2）的 Tauri 命令层：薄桥接，逻辑在 storage::vault。
//! 所有命令只读磁盘（除 state.db 自身），不修改用户文件。

use crate::core::materialize;
use crate::storage::vault;
use crate::storage::vault_extras;
use crate::storage::vault_ops;
use crate::storage::vault_reconcile;
use crate::AppCtx;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};

#[tauri::command]
pub fn volume_list(app: tauri::AppHandle) -> Result<Vec<vault::VolumeInfo>, String> {
    let mut volumes = {
        let ctx = app.state::<AppCtx>();
        let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
        vault::list_volumes(db.connection())?
    };
    // 实时刷新在线状态与容量：本地卷探测很快；UNC 不可达时交由前端超时提示。
    for v in &mut volumes {
        if let Ok(p) = vault::probe_volume(&v.root_path) {
            v.online = p.available;
            v.capacity_bytes = p.capacity_bytes;
            v.free_bytes = p.free_bytes;
        }
    }
    Ok(volumes)
}

#[tauri::command]
pub fn volume_probe(path: String) -> Result<vault::VolumeProbe, String> {
    vault::probe_volume(path.trim())
}

#[tauri::command]
pub fn volume_register(
    app: tauri::AppHandle,
    path: String,
    label: String,
    role: String,
) -> Result<vault::VolumeInfo, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::register_volume(db.connection(), path.trim(), &label, &role)
}

#[tauri::command]
pub fn volume_unregister(app: tauri::AppHandle, id: String) -> Result<(), String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::unregister_volume(db.connection(), &id)
}

#[tauri::command]
pub fn vault_status(app: tauri::AppHandle) -> Result<vault::VaultStatus, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::status(db.connection())
}

/// 从本地目录只读扫描建库。放线程池执行，5 万文件扫描不阻塞 UI。
#[tauri::command(async)]
pub fn vault_import(
    app: tauri::AppHandle,
    name: String,
    root_path: String,
    volume_id: String,
    include: Vec<String>,
    exclude: Vec<String>,
) -> Result<vault::VaultImportResult, String> {
    let path = PathBuf::from(root_path.trim());
    if !path.is_dir() {
        return Err(format!("目录不存在或不可读: {}", path.display()));
    }
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::import_vault(
        db.connection(),
        &name,
        &path,
        volume_id.trim(),
        &include,
        &exclude,
    )
}

#[tauri::command]
pub fn vault_roots(app: tauri::AppHandle) -> Result<Vec<vault::VaultRootInfo>, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::list_roots(db.connection())
}

#[tauri::command]
pub fn vault_list(
    app: tauri::AppHandle,
    root_id: String,
    parent_id: Option<String>,
) -> Result<Vec<vault::VaultNodeInfo>, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::list_children(db.connection(), &root_id, parent_id.as_deref())
}

/// 只清逻辑库，不碰磁盘文件。
#[tauri::command]
pub fn vault_clear(app: tauri::AppHandle) -> Result<(), String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::clear(db.connection())
}

// ---- P3：逻辑操作（只改库，不落盘） ----

#[tauri::command]
pub fn vault_rename(
    app: tauri::AppHandle,
    id: String,
    new_name: String,
) -> Result<vault_ops::VaultOpResult, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_ops::rename_node(db.connection(), id.trim(), new_name.trim())
}

#[tauri::command]
pub fn vault_move(
    app: tauri::AppHandle,
    id: String,
    new_parent_id: Option<String>,
    new_name: Option<String>,
) -> Result<vault_ops::VaultOpResult, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_ops::move_node(
        db.connection(),
        id.trim(),
        new_parent_id.as_deref(),
        new_name.as_deref(),
    )
}

#[tauri::command]
pub fn vault_copy(
    app: tauri::AppHandle,
    id: String,
    new_parent_id: Option<String>,
    new_name: Option<String>,
) -> Result<vault_ops::VaultOpResult, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_ops::copy_node(
        db.connection(),
        id.trim(),
        new_parent_id.as_deref(),
        new_name.as_deref(),
    )
}

#[tauri::command]
pub fn vault_delete(
    app: tauri::AppHandle,
    id: String,
) -> Result<vault_ops::VaultOpResult, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_ops::delete_node(db.connection(), id.trim())
}

#[tauri::command]
pub fn vault_undo(
    app: tauri::AppHandle,
    root_id: String,
) -> Result<vault_ops::VaultOpResult, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_ops::undo_last(db.connection(), root_id.trim())
}

#[tauri::command]
pub fn vault_ops_list(
    app: tauri::AppHandle,
    root_id: String,
    limit: Option<i64>,
) -> Result<Vec<vault_ops::OpInfo>, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_ops::list_ops(db.connection(), root_id.trim(), limit.unwrap_or(50))
}

// ---- P4：物化 ----

#[tauri::command]
pub fn materialize_preview(app: tauri::AppHandle) -> Result<materialize::MaterializePlan, String> {
    let ctx = app.state::<AppCtx>();
    materialize::preview(&ctx.data_dir.join("state.db"))
}

/// 落盘执行放线程池，避免大文件复制阻塞 UI。
#[tauri::command(async)]
pub fn materialize_start(app: tauri::AppHandle) -> Result<materialize::MaterializeResult, String> {
    let ctx = app.state::<AppCtx>();
    let config = ctx.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancels = app.state::<MaterializeCancels>();
    let mut map = cancels.lock.lock().unwrap_or_else(|e| e.into_inner());
    if !map.is_empty() {
        return Err("已有物化任务在运行".into());
    }
    let token = uuid::Uuid::new_v4().to_string();
    map.insert(token.clone(), cancel.clone());
    drop(map);

    let app_handle = app.clone();
    let token_for_thread = token.clone();
    let cancels_for_thread = app.state::<MaterializeCancels>();
    let result = materialize::execute(
        &ctx.data_dir.join("state.db"),
        &config,
        &cancel,
        |done, total, label| {
            let _ = app_handle.emit(
                "vault-materialize-progress",
                serde_json::json!({ "done": done, "total": total, "label": label }),
            );
        },
    );

    let mut map = cancels_for_thread.lock.lock().unwrap_or_else(|e| e.into_inner());
    map.remove(&token_for_thread);
    result
}

#[tauri::command]
pub fn materialize_cancel(app: tauri::AppHandle) -> Result<(), String> {
    let cancels = app.state::<MaterializeCancels>();
    let map = cancels.lock.lock().unwrap_or_else(|e| e.into_inner());
    if map.is_empty() {
        return Err("当前没有运行中的物化任务".into());
    }
    for c in map.values() {
        c.store(true, Ordering::SeqCst);
    }
    Ok(())
}

/// 物化任务的取消标志集合（GUI 侧同时只允许一个任务）
pub struct MaterializeCancels {
    pub lock: Mutex<std::collections::HashMap<String, Arc<AtomicBool>>>,
}

/// 启动回收站自动过期线程：启动时立即清理一次，此后每小时一次。
/// 配置随进程内修改即时生效（每次读取共享 Config），关闭时 keep_days=0 空转。
pub fn start_recycle_expire_thread(app: tauri::AppHandle) {
    std::thread::spawn(move || loop {
        {
            let ctx = app.state::<AppCtx>();
            let keep_days = ctx
                .config
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recycle_keep_days;
            let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(e) = vault_extras::recycle_expire(
                db.connection(),
                keep_days,
                &vault_extras::expiry_cutoff(keep_days),
            ) {
                eprintln!("[vinesync] 回收站自动过期失败: {e}");
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(3600));
    });
}

// ---- P5：显式扫描对账 ----

/// 只读扫描主落点，输出与逻辑树的差异；不写用户文件。
#[tauri::command(async)]
pub fn vault_reconcile_preview(app: tauri::AppHandle, root_id: String) -> Result<vault_reconcile::ReconcileReport, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_reconcile::preview(db.connection(), root_id.trim())
}

/// 按勾选类别把差异写回逻辑库；不写用户文件。
#[tauri::command]
pub fn vault_reconcile_apply(
    app: tauri::AppHandle,
    root_id: String,
    accept_added: bool,
    accept_removed: bool,
    accept_modified: bool,
) -> Result<vault_reconcile::ReconcileApplyResult, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_reconcile::apply(
        db.connection(),
        &vault_reconcile::ReconcileApplyOptions {
            root_id,
            accept_added,
            accept_removed,
            accept_modified,
        },
    )
}

// ---- P6：体验项 ----

#[tauri::command]
pub fn vault_recycle_list(app: tauri::AppHandle, root_id: Option<String>) -> Result<Vec<vault_extras::RecycleItem>, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_extras::recycle_list(db.connection(), root_id.as_deref())
}

#[tauri::command]
pub fn vault_recycle_restore(app: tauri::AppHandle, id: String) -> Result<usize, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_extras::recycle_restore(db.connection(), id.trim())
}

/// 只清索引行，不删磁盘文件。
#[tauri::command]
pub fn vault_recycle_purge(app: tauri::AppHandle, id: String) -> Result<usize, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_extras::recycle_purge(db.connection(), id.trim())
}

/// 回收站自动过期：只清索引，不碰磁盘。
#[tauri::command]
pub fn vault_recycle_expire(app: tauri::AppHandle) -> Result<vault_extras::RecycleExpireResult, String> {
    let ctx = app.state::<AppCtx>();
    let keep_days = ctx.config.lock().unwrap_or_else(|e| e.into_inner()).recycle_keep_days;
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_extras::recycle_expire(
        db.connection(),
        keep_days,
        &vault_extras::expiry_cutoff(keep_days),
    )
}

#[tauri::command]
pub fn vault_search(
    app: tauri::AppHandle,
    root_id: Option<String>,
    query: String,
    limit: Option<i64>,
) -> Result<Vec<vault::VaultNodeInfo>, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_extras::search(db.connection(), root_id.as_deref(), &query, limit.unwrap_or(100))
}

#[tauri::command]
pub fn vault_batch(
    app: tauri::AppHandle,
    ids: Vec<String>,
    op: String,
    new_parent_id: Option<String>,
    new_name_prefix: Option<String>,
) -> Result<vault_extras::BatchResult, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_extras::batch(
        db.connection(),
        &vault_extras::BatchRequest {
            ids,
            op,
            new_parent_id,
            new_name_prefix,
        },
    )
}

#[tauri::command]
pub fn vault_capacity(app: tauri::AppHandle) -> Result<vault_extras::VaultCapacity, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault_extras::capacity(db.connection())
}

/// 配置/清除库根镜像落点（只改索引，不写用户文件）。
#[tauri::command]
pub fn vault_set_mirror(
    app: tauri::AppHandle,
    root_id: String,
    mirror_volume_id: String,
    mirror_root_path: String,
) -> Result<vault::VaultRootInfo, String> {
    let ctx = app.state::<AppCtx>();
    let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
    vault::set_root_mirror(
        db.connection(),
        root_id.trim(),
        mirror_volume_id.trim(),
        mirror_root_path.trim(),
    )
}

/// P8：镜像全量初始化。把主落点现有内容整体复制到镜像，放线程池避免卡 UI。
/// 复用物化的取消令牌：同一时刻只允许一个「写盘型库任务」运行。
#[tauri::command(async)]
pub fn vault_seed_mirror(
    app: tauri::AppHandle,
    root_id: String,
) -> Result<crate::core::mirror_seed::MirrorSeedResult, String> {
    let ctx = app.state::<AppCtx>();
    let config = ctx.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancels = app.state::<MaterializeCancels>();
    {
        let mut map = cancels.lock.lock().unwrap_or_else(|e| e.into_inner());
        if !map.is_empty() {
            return Err("已有物化或镜像初始化任务在运行".into());
        }
        map.insert(uuid::Uuid::new_v4().to_string(), cancel.clone());
    }

    let app_handle = app.clone();
    let result = crate::core::mirror_seed::execute(
        &ctx.data_dir.join("state.db"),
        &config,
        root_id.trim(),
        &cancel,
        |done, total, label| {
            let _ = app_handle.emit(
                "vault-mirror-seed-progress",
                serde_json::json!({ "done": done, "total": total, "label": label }),
            );
        },
    );

    cancels.lock.lock().unwrap_or_else(|e| e.into_inner()).clear();
    result
}
