//! `--rpc` 模式：sidecar JSON-RPC over stdio（协议 v1，vineSync）。
//!
//! - argv 最早分流进入本模块，跳过 Tauri GUI / 单实例 / 托盘 / 触发器线程
//! - 方法面：`sync.preview`（试算不落盘）/ `sync.start`（执行同步）/ `task.cancel`
//! - ack 先回 taskId，进度走 `task.progress`，终态以同 id 第二响应返回
//! - 配置读取与 GUI 相同路径（便携模式或 %APPDATA%\studio.vineturtle.vinesync\config.json）

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use vine_plugin_api::{
    PluginInfo, RequestId, RpcError, RpcRequest, RpcResponse, ScanStartResult, TaskCancelParams,
    TaskProgressParams, codes, method, parse_request_line, to_line,
};

use crate::model::{ChangeKind, Config, Counts, DeletePolicy, PairConfig};
use crate::runtime;

const PLUGIN_ID: &str = "vine.sync";
const CAPABILITIES: &[&str] = &[
    "preview",
    "sync",
    "cancel",
    "state",
    "config",
    "history",
    "filter",
    "versions",
    "info",
    "volume",
    "vault",
    "materialize",
];

struct TaskEntry {
    cancel: Arc<AtomicBool>,
}

struct RpcState {
    stdout: Mutex<std::io::Stdout>,
    tasks: Mutex<HashMap<String, TaskEntry>>,
    next_task: AtomicU64,
    /// GUI 与 RPC 共用同一 config.json；每次请求现读（不缓存）保证一致。
    app_dir: PathBuf,
}

impl RpcState {
    fn send_line(&self, line: &str) {
        let mut out = self.stdout.lock().expect("stdout lock");
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }

    fn send_message(&self, message: &impl Serialize) {
        match to_line(message) {
            Ok(line) => self.send_line(&line),
            Err(e) => eprintln!("[vinesync] 编码消息失败: {}", e.message),
        }
    }

    fn send_notification(&self, method_name: &str, params: impl Serialize) {
        let mut note = RpcRequest::notification(method_name);
        match serde_json::to_value(params) {
            Ok(v) => note.params = Some(v),
            Err(e) => {
                eprintln!("[vinesync] 通知参数序列化失败: {e}");
                return;
            }
        }
        self.send_message(&note);
    }

    fn load_config(&self) -> Config {
        crate::storage::config::load(&self.app_dir.join("config.json"))
    }
}

fn headless_app_dir() -> PathBuf {
    // 测试/隔离：显式指定数据目录时优先（CI 与协议测试不触碰真实 %APPDATA%）
    if let Ok(dir) = std::env::var("VINESYNC_DATA_DIR") {
        let p = PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    if let Some(portable) = crate::storage::paths::portable_data_dir() {
        return portable;
    }
    let appdata = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    appdata.join("studio.vineturtle.vinesync")
}

/// RPC 模式主循环（stdin EOF 即退出）。
pub fn run() -> ExitCode {
    eprintln!(
        "[vinesync] rpc mode started (api {}, pid {})",
        vine_plugin_api::HOST_API_VERSION,
        std::process::id()
    );

    let state = Arc::new(RpcState {
        stdout: Mutex::new(std::io::stdout()),
        tasks: Mutex::new(HashMap::new()),
        next_task: AtomicU64::new(0),
        app_dir: headless_app_dir(),
    });

    // 启动时清理一次过期回收站（只清索引）；失败仅记日志，不影响协议服务
    {
        let keep_days = state.load_config().recycle_keep_days;
        if let Ok(db) = open_vault_db(&state) {
            if let Err(e) = crate::storage::vault_extras::recycle_expire(
                db.connection(),
                keep_days,
                &crate::storage::vault_extras::expiry_cutoff(keep_days),
            ) {
                eprintln!("[vinesync] 回收站自动过期失败: {e}");
            }
        }
    }

    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        match parse_request_line(&line) {
            Ok(req) => handle_request(&state, req),
            Err(e) => {
                eprintln!("[vinesync] 无法解析的请求行: {}", e.message);
                state.send_message(&RpcResponse::error(None, e.into_rpc_error()));
            }
        }
    }

    eprintln!("[vinesync] rpc stdin closed");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let active = state.tasks.lock().expect("tasks lock").len();
        if active == 0 {
            break;
        }
        if std::time::Instant::now() >= deadline {
            eprintln!("[vinesync] 等待在途任务超时（{active} 个），强制退出");
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    eprintln!("[vinesync] rpc mode exit");
    ExitCode::SUCCESS
}

fn handle_request(state: &Arc<RpcState>, req: RpcRequest) {
    let Some(id) = req.id.clone() else {
        if req.method == method::TASK_CANCEL {
            match serde_json::from_value::<TaskCancelParams>(req.params.clone().unwrap_or(Value::Null))
            {
                Ok(params) => {
                    let tasks = state.tasks.lock().expect("tasks lock");
                    if let Some(task) = tasks.get(&params.task_id) {
                        task.cancel.store(true, Ordering::SeqCst);
                        eprintln!("[vinesync] task {} cancel requested (notification)", params.task_id);
                    }
                }
                Err(e) => eprintln!("[vinesync] task.cancel 参数非法: {e}"),
            }
        }
        return;
    };

    let response = match req.method.as_str() {
        method::PLUGIN_INFO => success(
            id,
            PluginInfo {
                id: PLUGIN_ID.into(),
                version: env!("CARGO_PKG_VERSION").into(),
                api_version: vine_plugin_api::HOST_API_VERSION.into(),
                capabilities: CAPABILITIES.iter().map(|s| s.to_string()).collect(),
            },
        ),
        method::PING => success(id, json!({ "pong": true })),
        method::SYNC_PREVIEW => handle_sync_preview(state, id, req.params),
        method::SYNC_START => handle_sync_start(state, id, req.params),
        method::STATE_GET => handle_state_get(state, id),
        method::CONFIG_SAVE => handle_config_save(state, id, req.params),
        method::HISTORY_LIST => handle_history_list(state, id, req.params),
        method::HISTORY_CLEAR => handle_history_clear(state, id),
        method::HISTORY_EXPORT => handle_history_export(id, req.params),
        method::FILTER_TEST => handle_filter_test(id, req.params),
        method::VERSIONS_CLEANUP => handle_versions_cleanup(state, id, req.params),
        method::VERSIONS_LIST => handle_versions_list(state, id, req.params),
        method::VERSIONS_RESTORE => handle_versions_restore(state, id, req.params),
        method::APP_INFO => handle_app_info(state, id),
        method::VOLUME_LIST => handle_volume_list(state, id),
        method::VOLUME_PROBE => handle_volume_probe(id, req.params),
        method::VOLUME_REGISTER => handle_volume_register(state, id, req.params),
        method::VOLUME_UNREGISTER => handle_volume_unregister(state, id, req.params),
        method::VAULT_STATUS => handle_vault_status(state, id),
        method::VAULT_IMPORT => handle_vault_import(state, id, req.params),
        method::VAULT_LIST => handle_vault_list(state, id, req.params),
        method::VAULT_CLEAR => handle_vault_clear(state, id),
        method::VAULT_RENAME => handle_vault_simple_op(state, id, req.params, "rename"),
        method::VAULT_MOVE => handle_vault_simple_op(state, id, req.params, "move"),
        method::VAULT_COPY => handle_vault_simple_op(state, id, req.params, "copy"),
        method::VAULT_DELETE => handle_vault_simple_op(state, id, req.params, "delete"),
        method::VAULT_UNDO => handle_vault_undo(state, id, req.params),
        method::VAULT_OPS => handle_vault_ops(state, id, req.params),
        method::MATERIALIZE_PREVIEW => handle_materialize_preview(state, id),
        method::MATERIALIZE_START => handle_materialize_start(state, id),
        method::MATERIALIZE_CANCEL => handle_materialize_cancel(state, id),
        method::VAULT_RECONCILE => handle_vault_reconcile(state, id, req.params),
        method::VAULT_RECONCILE_APPLY => handle_vault_reconcile_apply(state, id, req.params),
        method::VAULT_RECYCLE_LIST => handle_vault_recycle_list(state, id, req.params),
        method::VAULT_RECYCLE_RESTORE => handle_vault_recycle_change(state, id, req.params, "restore"),
        method::VAULT_RECYCLE_PURGE => handle_vault_recycle_change(state, id, req.params, "purge"),
        method::VAULT_RECYCLE_EXPIRE => handle_vault_recycle_expire(state, id),
        method::VAULT_SEARCH => handle_vault_search(state, id, req.params),
        method::VAULT_BATCH => handle_vault_batch(state, id, req.params),
        method::VAULT_CAPACITY => handle_vault_capacity(state, id),
        method::VAULT_SET_MIRROR => handle_vault_set_mirror(state, id, req.params),
        method::VAULT_SEED_MIRROR => handle_vault_seed_mirror(state, id, req.params),
        method::TASK_CANCEL => handle_task_cancel(state, id, req.params),
        other => RpcResponse::error(
            Some(id),
            RpcError::new(codes::METHOD_NOT_FOUND, format!("方法不存在: {other}")),
        ),
    };
    state.send_message(&response);
}

fn success(id: RequestId, result: impl Serialize) -> RpcResponse {
    match RpcResponse::success(id, result) {
        Ok(r) => r,
        Err(e) => RpcResponse::error(None, e.into_rpc_error()),
    }
}

fn invalid_params(id: RequestId, message: impl Into<String>) -> RpcResponse {
    RpcResponse::error(Some(id), RpcError::new(codes::INVALID_PARAMS, message.into()))
}

/// 同步请求参数：`pairId` 引用 config.json 中的对；或直接给 source/dest 临时对。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SyncParams {
    #[serde(default)]
    pair_id: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    dest: Option<String>,
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    delete_policy: Option<DeletePolicy>,
}

fn resolve_pair(state: &RpcState, params: &SyncParams) -> Result<(PairConfig, Config), String> {
    let mut config = state.load_config();
    let pair = if let Some(id) = &params.pair_id {
        config
            .pairs
            .iter()
            .find(|p| &p.id == id)
            .cloned()
            .ok_or_else(|| format!("配置中不存在同步对: {id}"))?
    } else {
        let source = params
            .source
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .ok_or("缺少 source（或 pairId）")?;
        let dest = params
            .dest
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .ok_or("缺少 dest（或 pairId）")?;
        PairConfig {
            id: "adhoc".into(),
            name: format!("adhoc {}", std::process::id()),
            source: source.clone(),
            dest: dest.clone(),
            enabled: true,
            include: params.include.clone(),
            exclude: params.exclude.clone(),
            interval_minutes: None,
        }
    };
    if crate::model::dest_root_unsafe(&pair) {
        return Err("目标不能是驱动器根目录".into());
    }
    if !std::path::Path::new(&pair.source).is_dir() {
        return Err(format!("源目录不存在: {}", pair.source));
    }
    if let Some(policy) = params.delete_policy {
        config.delete_policy = policy;
    }
    Ok((pair, config))
}

fn spawn_task(state: &Arc<RpcState>) -> Result<(String, Arc<AtomicBool>), RpcError> {
    let task_id = format!("t-{}", state.next_task.fetch_add(1, Ordering::SeqCst) + 1);
    let cancel = Arc::new(AtomicBool::new(false));
    let mut tasks = state.tasks.lock().expect("tasks lock");
    if tasks.len() >= 2 {
        return Err(RpcError::new(
            codes::PLUGIN_INTERNAL,
            "并发任务已达上限（2），请稍后再试",
        ));
    }
    tasks.insert(task_id.clone(), TaskEntry { cancel: cancel.clone() });
    Ok((task_id, cancel))
}

fn counts_json(c: &Counts) -> Value {
    json!({
        "added": c.added,
        "updated": c.updated,
        "deleted": c.deleted,
        "versioned": c.versioned,
        "skipped": c.skipped,
        "failed": c.failed,
    })
}

fn handle_sync_preview(
    state: &Arc<RpcState>,
    id: RequestId,
    params: Option<Value>,
) -> RpcResponse {
    let params: SyncParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let (pair, config) = match resolve_pair(state, &params) {
        Ok(v) => v,
        Err(e) => return invalid_params(id, e),
    };
    let (task_id, cancel) = match spawn_task(state) {
        Ok(t) => t,
        Err(e) => return RpcResponse::error(Some(id), e),
    };

    let ack = success(id.clone(), ScanStartResult { task_id: task_id.clone() });
    let state = state.clone();
    let terminal_id = id;
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let task = task_id.clone();
        state.send_notification(
            method::TASK_PROGRESS,
            TaskProgressParams {
                task_id: task.clone(),
                done: 0,
                total: 2,
                msg: Some("扫描源与目标…".into()),
            },
        );

        let db = crate::storage::db::Db::open(&state.app_dir.join("state.db")).ok();
        let terminal = match match db.as_ref() {
            Some(db) => runtime::compute_changes_ex(None, Some(db), &pair, &config),
            None => runtime::compute_changes(None, &pair, &config).map(|(src, dst, diff, notes)| {
                runtime::ComputeResult {
                    src,
                    dst,
                    diff,
                    notes,
                    identities: Default::default(),
                    hash_verified: 0,
                    hash_equal: Default::default(),
                }
            }),
        } {
            Ok(computed) => {
                let d = computed.diff;
                let notes = computed.notes;
                let mut counts = Counts::default();
                let mut total_bytes = 0u64;
                let mut changes = Vec::new();
                for ch in &d.changes {
                    match ch.kind {
                        ChangeKind::Add => counts.added += 1,
                        ChangeKind::Update => counts.updated += 1,
                        ChangeKind::Delete => counts.deleted += 1,
                        ChangeKind::Versioned => counts.versioned += 1,
                        ChangeKind::Rename => counts.updated += 1,
                    }
                    total_bytes += ch.size;
                    if changes.len() < 1000 {
                        changes.push(json!({
                            "pairId": pair.id,
                            "pairName": pair.name,
                            "kind": ch.kind,
                            "relPath": ch.rel,
                            "size": ch.size,
                        }));
                    }
                }
                json!({
                    "taskId": task,
                    "pairId": pair.id,
                    "counts": counts_json(&counts),
                    "totalBytes": total_bytes,
                    "suppressed": d.suppressed,
                    "skipped": notes.skipped,
                    "scanNotes": notes.messages(),
                    "truncated": d.changes.len() > 1000,
                    "changeCount": d.changes.len(),
                    "changes": changes,
                    "cancelled": cancel.load(Ordering::SeqCst),
                    "elapsedMs": start.elapsed().as_millis() as u64,
                })
            }
            Err(e) => json!({
                "taskId": task,
                "error": e,
                "cancelled": cancel.load(Ordering::SeqCst),
            }),
        };
        state.send_message(&success(terminal_id, terminal));
        state.tasks.lock().expect("tasks lock").remove(&task_id);
        eprintln!("[vinesync] preview task {task_id} finished");
    });

    ack
}

fn handle_sync_start(
    state: &Arc<RpcState>,
    id: RequestId,
    params: Option<Value>,
) -> RpcResponse {
    let params: SyncParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let (pair, config) = match resolve_pair(state, &params) {
        Ok(v) => v,
        Err(e) => return invalid_params(id, e),
    };
    let (task_id, cancel) = match spawn_task(state) {
        Ok(t) => t,
        Err(e) => return RpcResponse::error(Some(id), e),
    };

    let ack = success(id.clone(), ScanStartResult { task_id: task_id.clone() });
    let state = state.clone();
    let terminal_id = id;
    std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let task = task_id.clone();
        let progress_task = task_id.clone();
        state.send_notification(
            method::TASK_PROGRESS,
            TaskProgressParams {
                task_id: progress_task.clone(),
                done: 0,
                total: 100,
                msg: Some("扫描并计算差异…".into()),
            },
        );

        let terminal = (|| {
            let db = crate::storage::db::Db::open(&state.app_dir.join("state.db")).ok();
            let computed = match db.as_ref() {
                Some(db) => runtime::compute_changes_ex(None, Some(db), &pair, &config)?,
                None => {
                    let (src, dst, diff, notes) = runtime::compute_changes(None, &pair, &config)?;
                    runtime::ComputeResult {
                        src,
                        dst,
                        diff,
                        notes,
                        identities: Default::default(),
                        hash_verified: 0,
                        hash_equal: Default::default(),
                    }
                }
            };
            let d = computed.diff;
            let total = d.changes.len();
            // 扫描/哈希阶段没有细粒度事件时，至少给出阶段切换，避免 UI 长时间停在 0%。
            state.send_notification(
                method::TASK_PROGRESS,
                TaskProgressParams {
                    task_id: progress_task.clone(),
                    done: 1,
                    total: (total as u64).saturating_add(1),
                    msg: Some(format!("扫描完成，待处理 {total} 项")),
                },
            );
            let threads = config.copy_threads.clamp(1, 16) as usize;
            let paused = AtomicBool::new(false);
            let mut written_paths: Vec<std::path::PathBuf> = Vec::new();
            let (counts, errors) = runtime::apply_changes(
                &pair,
                &config,
                &d.changes,
                threads,
                &paused,
                &cancel,
                |done, ch| {
                    if matches!(ch.kind, ChangeKind::Add | ChangeKind::Update) {
                        if let Some(rel) = &ch.src_rel {
                            written_paths.push(
                                crate::core::to_long_path(std::path::Path::new(&pair.dest)).join(rel),
                            );
                        }
                    }
                    if done % 50 == 0 || done == total {
                        state.send_notification(
                            method::TASK_PROGRESS,
                            TaskProgressParams {
                                task_id: progress_task.clone(),
                                done: (done as u64).saturating_add(1),
                                total: (total as u64).saturating_add(1),
                                msg: Some(format!("{:?} {}", ch.kind, ch.rel)),
                            },
                        );
                    }
                },
            );
            if counts.failed == 0 {
                runtime::align_verified_mtimes(&pair, &computed.src, &computed.hash_equal);
                if let Some(db) = db.as_ref() {
                    let _ = db.sync_file_state(&pair.id, &computed.src);
                    let _ = db.save_file_identities(&pair.id, &computed.identities);
                }
                crate::core::clear_hash_cache_for(&written_paths);
            }
            let cancelled = cancel.load(Ordering::SeqCst);
            Ok::<_, String>(json!({
                "taskId": task,
                "pairId": pair.id,
                "ok": counts.failed == 0,
                "counts": counts_json(&counts),
                "totalChanges": total,
                "failures": errors.iter().take(20).cloned().collect::<Vec<_>>(),
                "failureCount": errors.len(),
                "cancelled": cancelled,
                "elapsedMs": start.elapsed().as_millis() as u64,
            }))
        })();

        let payload = match terminal {
            Ok(v) => v,
            Err(e) => json!({
                "taskId": task,
                "ok": false,
                "error": e,
                "cancelled": cancel.load(Ordering::SeqCst),
            }),
        };
        state.send_message(&success(terminal_id, payload));
        state.tasks.lock().expect("tasks lock").remove(&task_id);
        eprintln!("[vinesync] sync task {task_id} finished");
    });

    ack
}

/// 状态：headless 无在线同步器，pair_states 为空；syncing/queued 恒 false。
fn state_payload(state: &RpcState) -> crate::model::StateDto {
    crate::model::StateDto {
        config: state.load_config(),
        pair_states: Vec::new(),
        syncing: false,
        queued: false,
    }
}

fn handle_state_get(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    success(id, state_payload(state))
}

fn handle_config_save(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SaveParams {
        config: Config,
    }
    let SaveParams { mut config } = match serde_json::from_value::<SaveParams>(params.unwrap_or(Value::Null))
    {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    for p in &mut config.pairs {
        crate::commands::normalize_pair(p);
    }
    // 传旧配置：旧记录（如换盘后源目录已不存在）不应阻挡删除/新增其它文件夹对
    let previous = state.load_config();
    if let Err(e) = crate::commands::validate_config_with_previous(&config, Some(&previous)) {
        return invalid_params(id, e);
    }
    if let Ok(db) = crate::storage::db::Db::open(&state.app_dir.join("state.db")) {
        crate::commands::migrate_pair_snapshots(&previous, &config, &db);
    }
    let path = state.app_dir.join("config.json");
    if let Err(e) = crate::storage::config::save(&path, &config) {
        return RpcResponse::error(
            Some(id),
            RpcError::new(codes::PLUGIN_INTERNAL, format!("保存配置失败: {e}")),
        );
    }
    // 保存后回读，保证响应与磁盘一致
    success(id, state_payload(state))
}

fn handle_history_list(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct HistoryParams {
        #[serde(default)]
        limit: Option<u32>,
    }
    let params: HistoryParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db_path = state.app_dir.join("state.db");
    let db = match crate::storage::db::Db::open(&db_path) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(
                Some(id),
                RpcError::new(codes::PLUGIN_INTERNAL, format!("打开历史库失败: {e}")),
            )
        }
    };
    match db.history(params.limit.unwrap_or(300)) {
        Ok(rows) => success(id, json!({ "rows": rows })),
        Err(e) => RpcResponse::error(
            Some(id),
            RpcError::new(codes::PLUGIN_INTERNAL, format!("读取历史失败: {e}")),
        ),
    }
}

fn handle_history_clear(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let db_path = state.app_dir.join("state.db");
    match crate::storage::db::Db::open(&db_path).and_then(|db| db.clear_history()) {
        Ok(()) => success(id, json!({ "ok": true })),
        Err(e) => RpcResponse::error(
            Some(id),
            RpcError::new(codes::PLUGIN_INTERNAL, format!("清空历史失败: {e}")),
        ),
    }
}

fn handle_history_export(id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ExportParams {
        path: String,
        rows: Vec<crate::model::LogRow>,
    }
    let ExportParams { path, rows } = match serde_json::from_value::<ExportParams>(params.unwrap_or(Value::Null))
    {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    if rows.is_empty() {
        return invalid_params(id, "没有可导出的记录");
    }
    let csv = crate::commands::build_history_csv(&rows);
    match std::fs::write(&path, csv) {
        Ok(()) => success(id, json!({ "count": rows.len(), "path": path })),
        Err(e) => RpcResponse::error(
            Some(id),
            RpcError::new(codes::PLUGIN_INTERNAL, format!("写入文件失败: {e}")),
        ),
    }
}

fn handle_filter_test(id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct FilterParams {
        include: Vec<String>,
        exclude: Vec<String>,
        path: String,
    }
    let FilterParams {
        include,
        exclude,
        path,
    } = match serde_json::from_value::<FilterParams>(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    match crate::commands::test_filter(include, exclude, path) {
        Ok(dto) => success(id, dto),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_versions_cleanup(
    state: &Arc<RpcState>,
    id: RequestId,
    params: Option<Value>,
) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct CleanupParams {
        #[serde(default)]
        pair_id: Option<String>,
    }
    let params: CleanupParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let config = state.load_config();
    let keep = config.version_keep_days;
    let pairs: Vec<PairConfig> = match &params.pair_id {
        Some(pid) => {
            match config.pairs.iter().find(|p| &p.id == pid).cloned() {
                Some(p) => vec![p],
                None => return invalid_params(id, format!("配置中不存在同步对: {pid}")),
            }
        }
        None => config.pairs.clone(),
    };
    let mut total = 0u32;
    for p in pairs {
        if !crate::core::drive_available(&p.dest) {
            continue;
        }
        match crate::core::version::cleanup(std::path::Path::new(&p.dest), keep) {
            Ok(n) => total += n,
            Err(e) => {
                return RpcResponse::error(
                    Some(id),
                    RpcError::new(codes::PLUGIN_INTERNAL, format!("清理版本失败: {e}")),
                )
            }
        }
    }
    success(id, json!({ "count": total }))
}

fn handle_versions_list(
    state: &Arc<RpcState>,
    id: RequestId,
    params: Option<Value>,
) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PairParams {
        pair_id: String,
    }
    let params: PairParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let config = state.load_config();
    let p = match config.pairs.iter().find(|p| p.id == params.pair_id).cloned() {
        Some(p) => p,
        None => return invalid_params(id, format!("配置中不存在同步对: {}", params.pair_id)),
    };
    if !crate::core::drive_available(&p.dest) {
        return invalid_params(id, "目标盘不可用");
    }
    match crate::core::version::list_versions(
        std::path::Path::new(&p.dest),
        &config.version_timestamp_format,
        5000,
    ) {
        Ok(list) => success(id, json!({ "files": list })),
        Err(e) => RpcResponse::error(
            Some(id),
            RpcError::new(codes::PLUGIN_INTERNAL, format!("读取版本列表失败: {e}")),
        ),
    }
}

fn handle_versions_restore(
    state: &Arc<RpcState>,
    id: RequestId,
    params: Option<Value>,
) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RestoreParams {
        pair_id: String,
        ver_rel: String,
        #[serde(default)]
        to_source: bool,
    }
    let params: RestoreParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let config = state.load_config();
    let p = match config.pairs.iter().find(|p| p.id == params.pair_id).cloned() {
        Some(p) => p,
        None => return invalid_params(id, format!("配置中不存在同步对: {}", params.pair_id)),
    };
    if !crate::core::drive_available(&p.dest) {
        return invalid_params(id, "目标盘不可用");
    }
    if params.to_source && !crate::core::drive_available(&p.source) {
        return invalid_params(id, "源盘不可用");
    }
    match crate::core::version::restore_version(
        std::path::Path::new(&p.dest),
        Some(std::path::Path::new(&p.source)),
        &params.ver_rel,
        params.to_source,
        &config.version_timestamp_format,
    ) {
        Ok(original_rel) => success(
            id,
            json!({ "originalRel": original_rel, "restoredSource": params.to_source }),
        ),
        Err(e) => RpcResponse::error(
            Some(id),
            RpcError::new(codes::PLUGIN_INTERNAL, format!("还原失败: {e}")),
        ),
    }
}

// ---------- 库模式（P1+P2）：卷注册与只读逻辑树 ----------

fn open_vault_db(state: &RpcState) -> Result<crate::storage::db::Db, String> {
    crate::storage::db::Db::open(&state.app_dir.join("state.db"))
}

fn handle_volume_list(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    let mut volumes = match crate::storage::vault::list_volumes(db.connection()) {
        Ok(v) => v,
        Err(e) => return invalid_params(id, e),
    };
    for v in &mut volumes {
        if let Ok(p) = crate::storage::vault::probe_volume(&v.root_path) {
            v.online = p.available;
            v.capacity_bytes = p.capacity_bytes;
            v.free_bytes = p.free_bytes;
        }
    }
    success(id, json!({ "volumes": volumes }))
}

fn handle_volume_probe(id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ProbeParams {
        path: String,
    }
    let p: ProbeParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    match crate::storage::vault::probe_volume(p.path.trim()) {
        Ok(probe) => success(id, probe),
        Err(e) => RpcResponse::error(Some(id), RpcError::new(codes::PLUGIN_INTERNAL, e)),
    }
}

fn handle_volume_register(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RegisterParams {
        path: String,
        #[serde(default)]
        label: String,
        #[serde(default)]
        role: String,
    }
    let p: RegisterParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    match crate::storage::vault::register_volume(db.connection(), p.path.trim(), &p.label, &p.role) {
        Ok(v) => success(id, v),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_volume_unregister(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UnregisterParams {
        id: String,
    }
    let p: UnregisterParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    match crate::storage::vault::unregister_volume(db.connection(), &p.id) {
        Ok(()) => success(id, json!({ "ok": true })),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_status(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    match crate::storage::vault::status(db.connection()) {
        Ok(s) => success(id, s),
        Err(e) => invalid_params(id, e),
    }
}

/// 建库扫描可能耗时数分钟，走 task 协议：先回 taskId，完成后第二响应送终态。
fn handle_vault_import(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ImportParams {
        name: String,
        root_path: String,
        volume_id: String,
        #[serde(default)]
        include: Vec<String>,
        #[serde(default)]
        exclude: Vec<String>,
    }
    let p: ImportParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    if !std::path::Path::new(&p.root_path).is_dir() {
        return invalid_params(id, format!("目录不存在或不可读: {}", p.root_path));
    }
    let (task_id, _cancel) = match spawn_task(state) {
        Ok(t) => t,
        Err(e) => return RpcResponse::error(Some(id), e),
    };
    let ack = success(id.clone(), ScanStartResult { task_id: task_id.clone() });
    let terminal_id = id;
    let st = state.clone();
    std::thread::spawn(move || {
        st.send_notification(
            method::TASK_PROGRESS,
            TaskProgressParams {
                task_id: task_id.clone(),
                done: 0,
                total: 1,
                msg: Some("正在只读扫描目录建库…".into()),
            },
        );
        let terminal = match crate::storage::db::Db::open(&st.app_dir.join("state.db")) {
            Err(e) => json!({ "taskId": task_id, "error": e }),
            Ok(db) => {
                match crate::storage::vault::import_vault(
                    db.connection(),
                    &p.name,
                    std::path::Path::new(&p.root_path),
                    &p.volume_id,
                    &p.include,
                    &p.exclude,
                ) {
                    Ok(r) => json!({
                        "taskId": task_id,
                        "rootId": r.root_id,
                        "files": r.files,
                        "dirs": r.dirs,
                        "skipped": r.skipped,
                        "symlinks": r.symlinks,
                        "caseCollisions": r.case_collisions,
                    }),
                    Err(e) => json!({ "taskId": task_id, "error": e }),
                }
            }
        };
        st.send_message(&success(terminal_id, terminal));
        st.tasks.lock().expect("tasks lock").remove(&task_id);
        eprintln!("[vinesync] vault.import task {task_id} finished");
    });
    ack
}

fn handle_vault_list(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ListParams {
        root_id: String,
        #[serde(default)]
        parent_id: Option<String>,
    }
    let p: ListParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    match crate::storage::vault::list_children(db.connection(), &p.root_id, p.parent_id.as_deref()) {
        Ok(nodes) => success(id, json!({
            "nodes": nodes,
            "roots": crate::storage::vault::list_roots(db.connection()).unwrap_or_default(),
        })),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_clear(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    match crate::storage::vault::clear(db.connection()) {
        Ok(()) => success(id, json!({ "ok": true })),
        Err(e) => invalid_params(id, e),
    }
}

/// P3 逻辑操作：rename/move/copy/delete 共用一套参数解析。
fn handle_vault_simple_op(
    state: &Arc<RpcState>,
    id: RequestId,
    params: Option<Value>,
    op: &str,
) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OpParams {
        /// 节点 id（vaultNode.id）
        id: String,
        #[serde(default)]
        new_name: Option<String>,
        #[serde(default)]
        new_parent_id: Option<String>,
    }
    let p: OpParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    let conn = db.connection();
    let result = match op {
        "rename" => {
            let name = p.new_name.as_deref().ok_or("rename 缺少 newName");
            match name {
                Ok(n) => crate::storage::vault_ops::rename_node(conn, p.id.trim(), n),
                Err(e) => Err(e.into()),
            }
        }
        "move" => crate::storage::vault_ops::move_node(
            conn,
            p.id.trim(),
            p.new_parent_id.as_deref(),
            p.new_name.as_deref(),
        ),
        "copy" => crate::storage::vault_ops::copy_node(
            conn,
            p.id.trim(),
            p.new_parent_id.as_deref(),
            p.new_name.as_deref(),
        ),
        "delete" => crate::storage::vault_ops::delete_node(conn, p.id.trim()),
        other => Err(format!("不支持的逻辑操作: {other}")),
    };
    match result {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_undo(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UndoParams {
        root_id: String,
    }
    let p: UndoParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    match crate::storage::vault_ops::undo_last(db.connection(), p.root_id.trim()) {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_ops(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OpsParams {
        root_id: String,
        #[serde(default)]
        limit: Option<i64>,
    }
    let p: OpsParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => {
            return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e))
        }
    };
    match crate::storage::vault_ops::list_ops(db.connection(), p.root_id.trim(), p.limit.unwrap_or(50)) {
        Ok(ops) => success(id, ops),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_materialize_preview(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    match crate::core::materialize::preview(&state.app_dir.join("state.db")) {
        Ok(plan) => success(id, plan),
        Err(e) => invalid_params(id, e),
    }
}

/// 物化可能耗时数分钟，走 task 协议：先回 taskId，完成后第二响应送终态。
fn handle_materialize_start(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let (task_id, cancel) = match spawn_task(state) {
        Ok(t) => t,
        Err(e) => return RpcResponse::error(Some(id), e),
    };
    let ack = success(id.clone(), ScanStartResult { task_id: task_id.clone() });
    let terminal_id = id;
    let st = state.clone();
    let db_path = st.app_dir.join("state.db");
    let config = st.load_config();
    std::thread::spawn(move || {
        st.send_notification(
            method::TASK_PROGRESS,
            TaskProgressParams {
                task_id: task_id.clone(),
                done: 0,
                total: 1,
                msg: Some("正在准备物化…".into()),
            },
        );
        let terminal = match crate::core::materialize::execute(
            &db_path,
            &config,
            &cancel,
            |done, total, label| {
                st.send_notification(
                    method::TASK_PROGRESS,
                    TaskProgressParams {
                        task_id: task_id.clone(),
                        done: done as u64,
                        total: total as u64,
                        msg: Some(label.to_string()),
                    },
                );
            },
        ) {
            Ok(r) => serde_json::to_value(r).unwrap_or_else(|_| json!({ "error": "序列化结果失败" })),
            Err(e) => json!({ "error": e }),
        };
        st.send_message(&success(terminal_id, terminal));
        st.tasks.lock().expect("tasks lock").remove(&task_id);
        eprintln!("[vinesync] materialize task {task_id} finished");
    });
    ack
}

fn handle_materialize_cancel(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let tasks = state.tasks.lock().expect("tasks lock");
    if tasks.is_empty() {
        return invalid_params(id, "当前没有运行中的任务");
    }
    for task in tasks.values() {
        task.cancel.store(true, Ordering::SeqCst);
    }
    success(id, json!({ "ok": true }))
}

fn handle_app_info(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    success(
        id,
        json!({
            "portable": crate::storage::paths::portable_data_dir().is_some(),
            "dataDir": state.app_dir.to_string_lossy(),
            "exePath": std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            "version": env!("CARGO_PKG_VERSION"),
        }),
    )
}

// ---- P5/P6：对账与体验项 ----

/// 对账扫描可能耗时数分钟，走 task 协议。
fn handle_vault_reconcile(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct P {
        root_id: String,
    }
    let p: P = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let (task_id, cancel) = match spawn_task(state) {
        Ok(t) => t,
        Err(e) => return RpcResponse::error(Some(id), e),
    };
    let ack = success(id.clone(), ScanStartResult { task_id: task_id.clone() });
    let terminal_id = id;
    let st = state.clone();
    let db_path = st.app_dir.join("state.db");
    let root_id = p.root_id.trim().to_string();
    std::thread::spawn(move || {
        st.send_notification(
            method::TASK_PROGRESS,
            TaskProgressParams {
                task_id: task_id.clone(),
                done: 0,
                total: 1,
                msg: Some("正在扫描主落点…".into()),
            },
        );
        let terminal = match crate::storage::vault_reconcile::preview_at(&db_path, &root_id) {
            Ok(r) => serde_json::to_value(r).unwrap_or_else(|_| json!({ "error": "序列化结果失败" })),
            Err(e) => json!({ "error": e }),
        };
        let _ = cancel;
        st.send_message(&success(terminal_id, terminal));
        st.tasks.lock().expect("tasks lock").remove(&task_id);
        eprintln!("[vinesync] reconcile task {task_id} finished");
    });
    ack
}

fn handle_vault_reconcile_apply(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct P {
        root_id: String,
        #[serde(default)]
        accept_added: bool,
        #[serde(default)]
        accept_removed: bool,
        #[serde(default)]
        accept_modified: bool,
    }
    let p: P = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    match crate::storage::vault_reconcile::apply(
        db.connection(),
        &crate::storage::vault_reconcile::ReconcileApplyOptions {
            root_id: p.root_id,
            accept_added: p.accept_added,
            accept_removed: p.accept_removed,
            accept_modified: p.accept_modified,
        },
    ) {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_recycle_list(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct P {
        #[serde(default)]
        root_id: Option<String>,
    }
    let p: P = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    match crate::storage::vault_extras::recycle_list(db.connection(), p.root_id.as_deref()) {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_recycle_change(state: &Arc<RpcState>, id: RequestId, params: Option<Value>, op: &str) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct P {
        id: String,
    }
    let p: P = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    let r = if op == "restore" {
        crate::storage::vault_extras::recycle_restore(db.connection(), p.id.trim())
    } else {
        crate::storage::vault_extras::recycle_purge(db.connection(), p.id.trim())
    };
    match r {
        Ok(n) => success(id, json!({ "affected": n })),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_recycle_expire(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let keep_days = state.load_config().recycle_keep_days;
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    match crate::storage::vault_extras::recycle_expire(
        db.connection(),
        keep_days,
        &crate::storage::vault_extras::expiry_cutoff(keep_days),
    ) {
        Ok(r) => success(id, r),
        Err(e) => RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    }
}

fn handle_vault_search(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct P {
        query: String,
        #[serde(default)]
        root_id: Option<String>,
        #[serde(default)]
        limit: Option<i64>,
    }
    let p: P = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    match crate::storage::vault_extras::search(
        db.connection(),
        p.root_id.as_deref(),
        &p.query,
        p.limit.unwrap_or(100),
    ) {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_batch(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    let p: crate::storage::vault_extras::BatchRequest =
        match serde_json::from_value(params.unwrap_or(Value::Null)) {
            Ok(p) => p,
            Err(e) => return invalid_params(id, format!("参数非法: {e}")),
        };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    match crate::storage::vault_extras::batch(db.connection(), &p) {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_capacity(state: &Arc<RpcState>, id: RequestId) -> RpcResponse {
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    match crate::storage::vault_extras::capacity(db.connection()) {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

fn handle_vault_set_mirror(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct P {
        root_id: String,
        #[serde(default)]
        mirror_volume_id: String,
        #[serde(default)]
        mirror_root_path: String,
    }
    let p: P = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    let db = match open_vault_db(state) {
        Ok(db) => db,
        Err(e) => return RpcResponse::error(None, RpcError::new(codes::PLUGIN_INTERNAL, e)),
    };
    match crate::storage::vault::set_root_mirror(
        db.connection(),
        p.root_id.trim(),
        p.mirror_volume_id.trim(),
        p.mirror_root_path.trim(),
    ) {
        Ok(r) => success(id, r),
        Err(e) => invalid_params(id, e),
    }
}

/// 镜像全量初始化耗时可能数分钟，走 task 协议：先回 taskId，完成后第二响应送终态。
fn handle_vault_seed_mirror(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct P {
        root_id: String,
    }
    let p: P = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };
    if p.root_id.trim().is_empty() {
        return invalid_params(id, "rootId 不能为空");
    }
    let (task_id, cancel) = match spawn_task(state) {
        Ok(t) => t,
        Err(e) => return RpcResponse::error(Some(id), e),
    };
    let ack = success(id.clone(), ScanStartResult { task_id: task_id.clone() });
    let terminal_id = id;
    let st = state.clone();
    let db_path = st.app_dir.join("state.db");
    let config = st.load_config();
    let root_id = p.root_id.trim().to_string();
    std::thread::spawn(move || {
        st.send_notification(
            method::TASK_PROGRESS,
            TaskProgressParams {
                task_id: task_id.clone(),
                done: 0,
                total: 1,
                msg: Some("正在准备镜像初始化…".into()),
            },
        );
        let terminal = match crate::core::mirror_seed::execute(
            &db_path,
            &config,
            &root_id,
            &cancel,
            |done, total, label| {
                st.send_notification(
                    method::TASK_PROGRESS,
                    TaskProgressParams {
                        task_id: task_id.clone(),
                        done: done as u64,
                        total: total as u64,
                        msg: Some(label.to_string()),
                    },
                );
            },
        ) {
            Ok(r) => serde_json::to_value(r).unwrap_or_else(|_| json!({ "error": "序列化结果失败" })),
            Err(e) => json!({ "error": e }),
        };
        st.send_message(&success(terminal_id, terminal));
        st.tasks.lock().expect("tasks lock").remove(&task_id);
        eprintln!("[vinesync] seed mirror task {task_id} finished");
    });
    ack
}

fn handle_task_cancel(state: &Arc<RpcState>, id: RequestId, params: Option<Value>) -> RpcResponse {
    let params: TaskCancelParams = match serde_json::from_value(params.unwrap_or(Value::Null)) {
        Ok(p) => p,
        Err(e) => return invalid_params(id, format!("参数非法: {e}")),
    };

    let tasks = state.tasks.lock().expect("tasks lock");
    match tasks.get(&params.task_id) {
        Some(task) => {
            task.cancel.store(true, Ordering::SeqCst);
            drop(tasks);
            eprintln!("[vinesync] task {} cancel requested", params.task_id);
            success(
                id,
                json!({ "ok": true, "taskId": params.task_id, "msg": "已请求取消，终态稍后送达" }),
            )
        }
        None => RpcResponse::error(
            Some(id),
            RpcError::new(codes::TASK_NOT_FOUND, format!("任务不存在: {}", params.task_id)),
        ),
    }
}
