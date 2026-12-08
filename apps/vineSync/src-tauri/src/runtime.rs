use crate::core::filter::Filter;
use crate::core::{
    copy, diff_with_verified, drive_available, rename, scan, version, Change, DiffResult, FileMeta,
};
use crate::model::*;
use crate::storage::db::{Db, FileIdentity, NewLog};
use crate::AppCtx;
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};
use tauri_plugin_notification::NotificationExt;

pub fn now_str() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

// ---------- 同步请求与工作线程 ----------

#[derive(Clone)]
pub struct SyncReq {
    pub pair_ids: Vec<String>,
    pub trigger: String,
}

#[derive(Clone)]
pub struct Syncer {
    tx: Sender<SyncReq>,
    pub running: Arc<AtomicBool>,
    pub queued: Arc<AtomicBool>,
    /// 暂停标志：置位时工作线程在文件粒度等待，恢复后继续
    pub paused: Arc<AtomicBool>,
}

impl Syncer {
    pub fn spawn(app: tauri::AppHandle) -> Self {
        let (tx, rx) = channel::<SyncReq>();
        let running = Arc::new(AtomicBool::new(false));
        let queued = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        {
            let running = running.clone();
            let queued = queued.clone();
            std::thread::spawn(move || worker_loop(app, rx, running, queued));
        }
        Self { tx, running, queued, paused }
    }

    pub fn request(&self, req: SyncReq) {
        if self.running.load(Ordering::SeqCst) {
            self.queued.store(true, Ordering::SeqCst);
        }
        let _ = self.tx.send(req);
    }
}

fn worker_loop(
    app: tauri::AppHandle,
    rx: Receiver<SyncReq>,
    running: Arc<AtomicBool>,
    queued: Arc<AtomicBool>,
) {
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        // 短窗口合并重复触发（实时监控的事件风暴）
        std::thread::sleep(Duration::from_millis(80));
        while let Ok(r) = rx.try_recv() {
            batch.push(r);
        }
        let (ids, trigger) = merge_batch(batch);
        running.store(true, Ordering::SeqCst);
        queued.store(false, Ordering::SeqCst);
        run_sync(&app, &ids, &trigger);
        running.store(false, Ordering::SeqCst);
    }
}

fn merge_batch(batch: Vec<SyncReq>) -> (Vec<String>, String) {
    let mut all = false;
    let mut has_manual = false;
    let mut has_realtime = false;
    let mut ids: Vec<String> = Vec::new();
    for r in batch {
        if r.pair_ids.is_empty() {
            all = true;
        }
        for id in r.pair_ids {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        match r.trigger.as_str() {
            "manual" => has_manual = true,
            "realtime" => has_realtime = true,
            _ => {}
        }
    }
    let trigger = if has_manual {
        "manual"
    } else if has_realtime {
        "realtime"
    } else {
        "interval"
    };
    (if all { Vec::new() } else { ids }, trigger.to_string())
}

// ---------- 对外入口 ----------

pub fn request_sync(app: &tauri::AppHandle, pair_ids: Vec<String>, trigger: &str) {
    let ctx = app.state::<AppCtx>();
    ctx.syncer.request(SyncReq { pair_ids, trigger: trigger.to_string() });
}

pub fn state_dto(app: &tauri::AppHandle) -> Result<StateDto, String> {
    let ctx = app.state::<AppCtx>();
    let config = ctx.config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut pair_states = Vec::new();
    {
        let db = ctx.db.lock().unwrap_or_else(|e| e.into_inner());
        for p in &config.pairs {
            let st = db.pair_state(&p.id)?;
            pair_states.push(st.unwrap_or_else(|| PairStateDto {
                pair_id: p.id.clone(),
                pair_name: p.name.clone(),
                ..Default::default()
            }));
        }
    }
    Ok(StateDto {
        config,
        pair_states,
        syncing: ctx.syncer.running.load(Ordering::SeqCst),
        queued: ctx.syncer.queued.load(Ordering::SeqCst),
    })
}

/// 预览返回的最大变更条数（counts/total_bytes 仍按全量统计，前端提示截断）
const PREVIEW_MAX_CHANGES: usize = 1000;

pub fn preview(app: &tauri::AppHandle, pair_id: Option<String>) -> Result<PreviewDto, String> {
    let config = app
        .state::<AppCtx>()
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    let pairs: Vec<&PairConfig> = match &pair_id {
        Some(id) => config.pairs.iter().filter(|p| &p.id == id).collect(),
        None => config.pairs.iter().filter(|p| p.enabled).collect(),
    };

    let mut dto = PreviewDto {
        changes: Vec::new(),
        counts: Counts::default(),
        total_bytes: 0,
        suppressed: 0,
        target_unavailable: false,
        errors: Vec::new(),
    };

    for pair in pairs {
        if !drive_available(&pair.dest) {
            dto.target_unavailable = true;
            dto.errors.push(crate::msg::err_pair_target_unavailable(&pair.name));
            continue;
        }
        if !Path::new(&pair.source).is_dir() {
            dto.errors.push(crate::msg::err_pair_source_missing(&pair.name));
            continue;
        }
        // 目标目录可写性预检：只读/受限目录在预览阶段就报出来，
        // 不让用户白等一整轮扫描后在每个文件上看到「拒绝访问 (os error 5)」
        if let Err(e) = copy::probe_writable(Path::new(&pair.dest)) {
            dto.errors.push(format!(
                "{}{}{e}",
                pair.name,
                crate::msg::pair_err_sep()
            ));
            continue;
        }
        if crate::model::dest_root_unsafe(pair) {
            dto.errors.push(crate::msg::err_pair_dest_root(&pair.name));
            continue;
        }
        match compute_changes(Some(app), pair, &config) {
            Ok((_src, _dst, d, notes)) => {
                dto.suppressed += d.suppressed;
                // 被跳过/被合并的路径直接列在预览错误里，避免「文件莫名没备份」
                dto.errors.extend(notes.messages());
                for ch in &d.changes {
                    match ch.kind {
                        ChangeKind::Add => dto.counts.added += 1,
                        ChangeKind::Update => dto.counts.updated += 1,
                        ChangeKind::Delete => dto.counts.deleted += 1,
                        ChangeKind::Versioned => dto.counts.versioned += 1,
                        ChangeKind::Rename => dto.counts.updated += 1,
                    }
                    if matches!(ch.kind, ChangeKind::Add | ChangeKind::Update) {
                        dto.total_bytes += ch.size;
                    }
                    if dto.changes.len() >= PREVIEW_MAX_CHANGES {
                        continue;
                    }
                    dto.changes.push(ChangeDto {
                        pair_id: pair.id.clone(),
                        pair_name: pair.name.clone(),
                        kind: ch.kind,
                        rel_path: ch.rel.clone(),
                        size: ch.size,
                    });
                }
            }
            Err(e) => dto.errors.push(format!(
                "{}{}{e}",
                pair.name,
                crate::msg::pair_err_sep()
            )),
        }
    }

    Ok(dto)
}

// ---------- 同步执行 ----------

struct PairOutcome {
    counts: Counts,
    errors: Vec<String>,
}

fn run_sync(app: &tauri::AppHandle, ids: &[String], trigger: &str) {
    let config = app
        .state::<AppCtx>()
        .config
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let force_log = trigger == "manual";

    let pairs: Vec<PairConfig> = config
        .pairs
        .iter()
        .filter(|p| p.enabled && (ids.is_empty() || ids.iter().any(|i| i == &p.id)))
        .cloned()
        .collect();

    let started = Instant::now();
    // 新一轮同步开始时清除暂停标志（上一轮的暂停不遗留）
    app.state::<AppCtx>()
        .syncer
        .paused
        .store(false, Ordering::SeqCst);
    let _ = app.emit(
        "sync-started",
        StartedEvt { trigger: trigger.to_string(), pairs: pairs.len() },
    );

    let mut total = Counts::default();
    let mut failures_total = 0usize;
    let mut target_unavailable = false;
    let mut ok = true;
    let mut run_errors: Vec<String> = Vec::new();

    for pair in &pairs {
        let started_at = now_str();

        if !drive_available(&pair.dest) {
            target_unavailable = true;
            let skip_msg = crate::msg!("目标盘不可用，已跳过", "Target unavailable, skipped");
            record_result(
                app,
                pair,
                &started_at,
                "skipped",
                &Counts::default(),
                trigger,
                &skip_msg,
                force_log,
            );
            continue;
        }
        if !Path::new(&pair.source).is_dir() {
            ok = false;
            let msg = crate::msg!("源目录不存在", "Source directory not found");
            record_result(app, pair, &started_at, "failed", &Counts::default(), trigger, &msg, true);
            run_errors.push(format!("{}{}{msg}", pair.name, crate::msg::pair_err_sep()));
            continue;
        }
        if crate::model::dest_root_unsafe(pair) {
            ok = false;
            let msg = crate::msg::err_pair_dest_root(&pair.name);
            record_result(app, pair, &started_at, "failed", &Counts::default(), trigger, &msg, true);
            run_errors.push(msg);
            continue;
        }
        // 目标目录必须可建可写：失败要立刻记失败并给出准确目录，
        // 否则后续每个文件都会各报一次「拒绝访问 (os error 5)」
        if let Err(e) = copy::ensure_dir(Path::new(&pair.dest)) {
            ok = false;
            record_result(app, pair, &started_at, "failed", &Counts::default(), trigger, &e, true);
            run_errors.push(format!("{}{}{e}", pair.name, crate::msg::pair_err_sep()));
            continue;
        }

        match sync_pair(app, pair, &config, &started_at, trigger, force_log) {
            Ok(outcome) => {
                total.added += outcome.counts.added;
                total.updated += outcome.counts.updated;
                total.deleted += outcome.counts.deleted;
                total.versioned += outcome.counts.versioned;
                total.skipped += outcome.counts.skipped;
                total.failed += outcome.counts.failed;
                if outcome.counts.failed > 0 {
                    ok = false;
                    failures_total += outcome.counts.failed as usize;
                    for e in outcome.errors.iter().take(2) {
                        run_errors.push(e.clone());
                    }
                }
            }
            Err(e) => {
                ok = false;
                record_result(app, pair, &started_at, "failed", &Counts::default(), trigger, &e, true);
                run_errors.push(format!("{}{}{e}", pair.name, crate::msg::pair_err_sep()));
            }
        }
    }

    let mut message = String::new();
    if target_unavailable {
        message.push_str(&crate::msg!("目标盘不可用；", "Target unavailable; "));
    }
    message.push_str(&crate::msg::summary(&total));
    if failures_total > 0 {
        message.push_str(&crate::msg!("；失败 {failures_total} 个", "; {failures_total} failed"));
    }
    if !run_errors.is_empty() {
        let item_sep = if crate::msg::en() { "; " } else { "，" };
        message.push_str(&format!(
            "{}{}",
            crate::msg::err_list_sep(),
            run_errors.join(item_sep)
        ));
    }
    if message.len() > 500 {
        message.truncate(500);
    }

    let evt = FinishedEvt {
        ok,
        trigger: trigger.to_string(),
        pairs: pairs.len(),
        counts: total,
        failures: failures_total,
        target_unavailable,
        duration_ms: started.elapsed().as_millis() as u64,
        message,
    };
    let _ = app.emit("sync-finished", evt.clone());
    notify_finish(app, &config, &evt);

    // 全部成功（无失败、目标盘可用、至少执行了一个文件夹对）才执行同步后动作
    if ok && failures_total == 0 && !target_unavailable && !pairs.is_empty() {
        run_after_action(&config);
    }
}

/// 同步全部成功后的附加动作（脚本 / 关机），仅记录日志、不阻塞同步线程
pub(crate) fn run_after_action(config: &Config) {
    match config.after_sync_action {
        AfterSyncAction::None => {}
        AfterSyncAction::Script => {
            let script = config.after_sync_script.trim();
            if script.is_empty() {
                log::warn!("after-sync action skipped: empty script path");
                return;
            }
            let (prog, args) = resolve_script_command(script);
            match std::process::Command::new(&prog).args(&args).spawn() {
                Ok(_) => log::info!("after-sync script launched: {script}"),
                Err(e) => log::warn!("after-sync script failed to launch {script}: {e}"),
            }
        }
        AfterSyncAction::Shutdown => {
            let r = if cfg!(windows) {
                std::process::Command::new("shutdown")
                    .args(["/s", "/t", "60", "/c", "vineSync after-sync"])
                    .spawn()
            } else {
                std::process::Command::new("shutdown").args(["-h", "now"]).spawn()
            };
            match r {
                Ok(_) => log::info!("after-sync shutdown scheduled (60s grace)"),
                Err(e) => log::warn!("after-sync shutdown failed: {e}"),
            }
        }
    }
}

/// 按扩展名选择脚本启动方式：`.ps1` 走 PowerShell、`.bat`/`.cmd` 走 cmd /C，其余直接执行
pub(crate) fn resolve_script_command(script: &str) -> (String, Vec<String>) {
    let ext = Path::new(script)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "ps1" => (
            "powershell.exe".to_string(),
            vec![
                "-NoProfile".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
                "-File".to_string(),
                script.to_string(),
            ],
        ),
        "bat" | "cmd" => ("cmd.exe".to_string(), vec!["/C".to_string(), script.to_string()]),
        _ => (script.to_string(), Vec::new()),
    }
}

fn sync_pair(
    app: &tauri::AppHandle,
    pair: &PairConfig,
    config: &Config,
    started_at: &str,
    trigger: &str,
    force_log: bool,
) -> Result<PairOutcome, String> {
    let computed = compute_changes_ex(Some(app), None, pair, config)?;
    let src_map = computed.src;
    let d = computed.diff;
    let notes = computed.notes;
    let identities = computed.identities;
    // 本轮哈希轮换实际校验过的文件数：即使 0 变更也要写回 hash_at，
    // 否则到期文件下一轮仍算到期，变成每次同步都重复全盘校验。
    let hash_verified = computed.hash_verified;
    let hash_equal = computed.hash_equal;
    let total = d.changes.len();
    let mut counts = Counts { skipped: d.suppressed, ..Counts::default() };
    let mut errors: Vec<String> = Vec::new();
    let mut last_emit = Instant::now() - Duration::from_millis(500);

    let threads = config.copy_threads.clamp(1, 16) as usize;
    let mut bytes_done: u64 = 0;
    let mut written_paths: Vec<std::path::PathBuf> = Vec::new();
    let paused = app.state::<AppCtx>().syncer.paused.clone();
    let (applied, errs) =
            apply_changes(pair, config, &d.changes, threads, &paused, &AtomicBool::new(false), |done, ch| {
        if matches!(ch.kind, ChangeKind::Add | ChangeKind::Update) {
            bytes_done += ch.size;
            if let Some(rel) = &ch.src_rel {
                written_paths.push(crate::core::to_long_path(Path::new(&pair.dest)).join(rel));
            }
        }
        if last_emit.elapsed() >= Duration::from_millis(120) || done == total {
            last_emit = Instant::now();
            let _ = app.emit(
                "sync-progress",
                ProgressEvt {
                    pair_name: pair.name.clone(),
                    rel_path: ch.rel.clone(),
                    action: ch.kind,
                    done,
                    total,
                    bytes: bytes_done,
                },
            );
        }
    });
    counts.added += applied.added;
    counts.updated += applied.updated;
    counts.deleted += applied.deleted;
    counts.versioned += applied.versioned;
    counts.failed += applied.failed;
    errors.extend(errs);

    // 只失效本轮真正写入的路径，未变更文件的摘要缓存继续复用
    crate::core::clear_hash_cache_for(&written_paths);

    // 扫描阶段被跳过的路径必须能定位：只报一个数字无法排查「文件遗漏」
    errors.extend(notes.messages());

    // 对账：计划的新增/更新若既没成功也没失败，说明有变更被丢弃（内部缺陷兜底）
    let planned_io = d
        .changes
        .iter()
        .filter(|c| matches!(c.kind, ChangeKind::Add | ChangeKind::Update))
        .count();
    let done_io = (applied.added + applied.updated + applied.failed) as usize;
    if planned_io > done_io {
        let lost = planned_io - done_io;
        errors.push(crate::msg!(
            "内部校验：计划 {planned_io} 项新增/更新，实际只处理 {done_io} 项（{lost} 项未执行，请反馈此日志）",
            "Internal check: {planned_io} add/update planned but only {done_io} handled ({lost} dropped; please report this log)"
        ));
    }

    // 同步后自动清理过期版本备份（保留天数取设置值；失败不影响同步结果）
    if let Err(e) = version::cleanup(Path::new(&pair.dest), config.version_keep_days) {
        log::warn!("version backup auto cleanup failed for {}: {e}", pair.name);
    }

    let status = if counts.failed > 0 {
        if counts.total_changes() > 0 {
            "partial"
        } else {
            "failed"
        }
    } else {
        "ok"
    };
    let message = build_message(&counts, &errors);
    record_result(app, pair, started_at, status, &counts, trigger, &message, force_log);

    // 内容已确认一致、只是时间戳不同的目标文件：只对齐 mtime，不复制内容。
    // 否则每轮都会把它们当「疑似变更」强制读两遍哈希，大目录又会出现卡顿感。
    if counts.failed == 0 {
        align_verified_mtimes(pair, &src_map, &hash_equal);
    }

    if should_persist_snapshot(&counts, hash_verified, snapshot_empty(app, &pair.id)) {
        let ctx = app.state::<AppCtx>();
        let db = ctx.db.lock();
        if let Ok(db) = db {
            let _ = db.sync_file_state(&pair.id, &src_map);
            let _ = db.save_file_identities(&pair.id, &identities);
        }
    }

    Ok(PairOutcome { counts, errors })
}

pub(crate) fn compute_changes(
    app: Option<&tauri::AppHandle>,
    pair: &PairConfig,
    config: &Config,
) -> Result<DiffResult3, String> {
    let r = compute_changes_ex(app, None, pair, config)?;
    Ok((r.src, r.dst, r.diff, r.notes))
}

/// 计算差异时的完整输出：额外带回文件身份/摘要，供同步成功后写回快照。
pub(crate) struct ComputeResult {
    pub src: BTreeMap<String, FileMeta>,
    pub dst: BTreeMap<String, FileMeta>,
    pub diff: DiffResult,
    pub notes: ScanNotes,
    pub identities: BTreeMap<String, FileIdentity>,
    /// 本轮哈希轮换实际校验通过的文件数（供 0 变更时仍写回 hash_at）
    pub hash_verified: usize,
    /// 内容已确认一致、仅时间戳不同的条目：同步成功后对齐目标 mtime，
    /// 避免下一轮又把它们当作「疑似变更」重复读盘
    pub hash_equal: std::collections::HashSet<String>,
}

pub(crate) fn compute_changes_ex(
    app: Option<&tauri::AppHandle>,
    db_override: Option<&Db>,
    pair: &PairConfig,
    config: &Config,
) -> Result<ComputeResult, String> {
    let filter = Filter::new(&pair.include, &pair.exclude)?;
    // 超长路径（>260）：根路径转 verbatim，子路径 join 继承前缀
    let src_root = crate::core::to_long_path(Path::new(&pair.source));
    let dst_root = crate::core::to_long_path(Path::new(&pair.dest));

    // 源端扫描：每 250ms 上报一次进度（last rel 复用缓冲区，避免每文件分配）
    let mut src_files = 0u64;
    let mut src_last = Instant::now() - Duration::from_millis(250);
    let mut src_last_rel = String::new();
    let src_out = scan::scan_with_progress(&src_root, &filter, false, |rel| {
        src_files += 1;
        src_last_rel.clear();
        src_last_rel.push_str(rel);
        if src_last.elapsed() >= Duration::from_millis(250) {
            src_last = Instant::now();
            emit_scan(app, pair, "source", src_files, rel);
        }
    })?;
    emit_scan(app, pair, "source", src_files, &src_last_rel);

    // 快速扫描（差分）：开启 diff_scan 且该文件夹对上次同步成功（status=ok）时，
    // 目标端清单直接取上次成功同步的 file_state 快照，跳过目标目录遍历。
    // 前提：复制会把目标文件的大小/mtime 对齐源文件，快照即可代表目标状态。
    // 代价：目标端的外部改动（手工增删）在下次完整扫描前不可见。
    let fast_scan = match app {
        Some(a) if config.diff_scan => {
            let ctx = a.state::<AppCtx>();
            let last_ok = ctx
                .db
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pair_state(&pair.id)
                .ok()
                .flatten()
                .map(|s| s.last_status.as_deref() == Some("ok"))
                .unwrap_or(false);
            last_ok
        }
        _ => false,
    };

    let mut dst_out = scan::ScanOutput::default();
    let mut dst_map = match (fast_scan, app) {
        (true, Some(a)) => {
            let ctx = a.state::<AppCtx>();
            let snap = ctx
                .db
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .load_file_state(&pair.id)?;
            emit_scan(app, pair, "target", snap.len() as u64, "");
            snap
        }
        _ => {
            // 目标端扫描（清理临时文件）
            let mut dst_files = 0u64;
            let mut dst_last = Instant::now() - Duration::from_millis(250);
            let mut dst_last_rel = String::new();
            let scanned = scan::scan_with_progress(&dst_root, &filter, true, |rel| {
                dst_files += 1;
                dst_last_rel.clear();
                dst_last_rel.push_str(rel);
                if dst_last.elapsed() >= Duration::from_millis(250) {
                    dst_last = Instant::now();
                    emit_scan(app, pair, "target", dst_files, rel);
                }
            })?;
            emit_scan(app, pair, "target", dst_files, &dst_last_rel);
            dst_out = scanned;
            std::mem::take(&mut dst_out.files)
        }
    };

    // 扫描阶段的「被跳过」信息必须可定位：只给数字无法排查文件遗漏
    let notes = ScanNotes {
        skipped: src_out.skipped.len() + dst_out.skipped.len(),
        skipped_samples: src_out
            .skipped
            .iter()
            .chain(dst_out.skipped.iter())
            .take(5)
            .cloned()
            .collect(),
        symlinks: src_out.symlinks,
        case_collisions: src_out.case_collisions.clone(),
    };

    // 源端不可见的路径同步从目标清单剔除，避免被误判为“已删除”而清理副本
    scan::prune_under(&mut dst_map, &src_out.skipped);
    let src_map = src_out.files;

    // 上次成功快照：重命名识别与哈希轮换都依赖它。预览（无 app/db）时退化为空快照，
    // 不会写任何状态；同步与 RPC 会传入真实 db。
    let app_ctx = app.map(|a| a.state::<AppCtx>());
    let db_guard = match (app_ctx.as_ref(), db_override) {
        (Some(ctx), None) => Some(ctx.db.lock().unwrap_or_else(|e| e.into_inner())),
        _ => None,
    };
    let db_ref = db_override.or(db_guard.as_deref());
    let old_map = match db_ref {
        Some(db) => db.load_file_state(&pair.id)?,
        None => BTreeMap::new(),
    };
    let mut identities = match db_ref {
        Some(db) => db.load_file_identities(&pair.id)?,
        None => BTreeMap::new(),
    };
    // 把当前源端身份写回（保留旧摘要/校验时间），供本轮改名识别与同步后持久化。
    for (key, id) in &src_out.ids {
        let entry = identities.entry(key.clone()).or_default();
        entry.file_id = Some(*id);
        // 内容可能已变：元数据不同的文件旧摘要立即作废，交回轮换重新校验。
        if let (Some(s), Some(om)) = (src_map.get(key), old_map.get(key)) {
            if s.size != om.size || s.mtime_ns != om.mtime_ns {
                entry.hash = None;
                entry.hash_at = 0;
            }
        }
    }

    // 严格配对改名：身份 + 内容双重校验，失败则回退原复制路径。
    let mut rename_plan = rename::detect_renames(
        &src_root,
        &dst_root,
        &src_map,
        &dst_map,
        &old_map,
        &identities,
        &src_out.ids,
        config,
    );

    // 跨卷镜像（如 C:→E:）文件身份必然不同，身份配对认不出整目录改名。
    // 对残余的新增/多余路径再做一次严格内容配对：只有 SHA-256 完全一致才配对，
    // 目录改名仍要求整棵子树一一对应，否则整批回退安全复制 + 版本备份。
    let has_unmatched = src_map.keys().any(|k| !dst_map.contains_key(k))
        || dst_map.keys().any(|k| !src_map.contains_key(k));
    if has_unmatched {
        emit_scan_full(app, pair, "hash", 0, 0, "跨卷改名内容比对…");
    }
    let content_plan = rename::detect_content_renames(
        &src_root,
        &dst_root,
        &src_map,
        &dst_map,
        &rename_plan,
        config.copy_threads.clamp(1, 16) as usize,
    );
    for r in content_plan.renames {
        rename_plan.renames.push(r);
    }
    for k in content_plan.covered_src {
        rename_plan.covered_src.insert(k);
    }
    for k in content_plan.covered_dst {
        rename_plan.covered_dst.insert(k);
    }
    if rename::has_dependency(&rename_plan.renames) {
        rename_plan = rename::RenamePlan::default();
    }

    // 哈希校验：只对「大小与 mtime 都相同」的候选比对；轮换模式下只比对到期文件。
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // 哈希阶段承担两件事：
    //  1) 强制内容确认：大小相同但 mtime 不同的配对，必须读内容才能避免误复制（与开关无关）；
    //  2) 可选轮换校验：hashVerify 开启时按到期时间抽查 mtime 也相同的稳定文件。
    let hash_out = {
        let due = if !config.hash_verify || config.hash_rotation_days == 0 {
            None
        } else {
            let days = config.hash_rotation_days as i64;
            let mut set = std::collections::HashSet::new();
            for (key, s) in &src_map {
                let Some(dm) = dst_map.get(key) else { continue };
                if s.size != dm.size || s.mtime_ns != dm.mtime_ns {
                    continue;
                }
                let base = identities
                    .get(key)
                    .filter(|i| i.hash_at > 0)
                    .map(|i| i.hash_at)
                    .unwrap_or_else(|| {
                        // 未校验过的文件按桶错峰启用：桶 0 立即到期，桶 b 在第 b 天到期。
                        // 旧写法 `now - b 天` 会让 now-base = b*86400 < days*86400，
                        // 所有文件永远不到期，轮换形同虚设。
                        let bucket = rename::rotation_bucket(key, config.hash_rotation_days) as i64;
                        now_secs - (days - bucket) * 86400
                    });
                if now_secs - base >= days * 86400 {
                    set.insert(key.clone());
                }
            }
            Some(set)
        };
        hash_compare(
            app,
            pair,
            &src_map,
            &dst_map,
            &src_root,
            &dst_root,
            config.copy_threads.clamp(1, 16) as usize,
            due.as_ref(),
            config.hash_verify,
            config.mtime_tolerance_ms * 1_000_000,
        )
    };
    let hash_verified = hash_out.verified.len();
    for (key, digest) in hash_out.verified {
        let e = identities.entry(key).or_default();
        e.hash = Some(digest);
        e.hash_at = now_secs;
    }
    let hash_differs = hash_out.differs;
    let hash_equal = hash_out.equal;

    let mut d = diff_with_verified(
        &src_map,
        &dst_map,
        config.delete_policy,
        config.version_on_delete,
        &hash_differs,
        &hash_equal,
        config.mtime_tolerance_ms * 1_000_000,
    );
    // 改名项不再走「新增 + 删除/版本备份」，改为目标端原子改名。
    d.changes.retain(|c| match c.kind {
        ChangeKind::Add => c
            .src_rel
            .as_deref()
            .map(|r| !rename_plan.covered_src.contains(&normalize(r)))
            .unwrap_or(true),
        ChangeKind::Delete | ChangeKind::Versioned => c
            .dst_rel
            .as_deref()
            .map(|r| !rename_plan.covered_dst.contains(&normalize(r)))
            .unwrap_or(true),
        _ => true,
    });
    for r in rename_plan.renames {
        d.changes.push(Change {
            kind: ChangeKind::Rename,
            rel: r.to_rel.clone(),
            size: 0,
            src_rel: Some(r.to_rel),
            dst_rel: Some(r.from_rel),
            is_dir: r.is_dir,
        });
    }
    Ok(ComputeResult {
        src: src_map,
        dst: dst_map,
        diff: d,
        notes,
        identities,
        hash_verified,
        hash_equal,
    })
}

fn normalize(rel: &str) -> String {
    crate::core::normalize_key(rel)
}

/// 哈希校验阶段：对候选（大小+mtime 相同）文件并行比对两端 SHA-256。
///
/// 旧实现把哈希放在 `diff` 里逐文件串行执行，且不上报任何进度：几十万文件的
/// 备份盘上，界面会长时间停在最后一次扫描路径上，看起来就是「卡住」。这里按
/// 复制线程数分片并行，并每 200ms 上报 `phase = "hash"` 的进度。
#[derive(Default)]
struct HashOutcome {
    differs: std::collections::HashSet<String>,
    /// 内容相同但 mtime 不同的条目：diff 必须忽略时间戳差异，不能整文件复制
    equal: std::collections::HashSet<String>,
    /// 本轮已校验的源摘要，用于持久化轮换进度
    verified: BTreeMap<String, [u8; 32]>,
}

#[allow(clippy::too_many_arguments)]
fn hash_compare(
    app: Option<&tauri::AppHandle>,
    pair: &PairConfig,
    src_map: &BTreeMap<String, FileMeta>,
    dst_map: &BTreeMap<String, FileMeta>,
    src_root: &Path,
    dst_root: &Path,
    threads: usize,
    due: Option<&std::collections::HashSet<String>>,
    rotation_enabled: bool,
    mtime_tolerance_ns: i64,
) -> HashOutcome {
    let candidates: Vec<(&String, &FileMeta, &FileMeta)> = src_map
        .iter()
        .filter_map(|(key, s)| {
            let d = dst_map.get(key)?;
            if s.size != d.size {
                return None;
            }
            let mtime_close = (s.mtime_ns - d.mtime_ns).abs() <= mtime_tolerance_ns;
            if !mtime_close {
                // 大小相同、时间戳不同：这是「疑似变更」，必须读内容才能决定
                // 是真正更新还是仅仅时间戳漂移。不受 hashVerify/轮换开关影响，
                // 否则内容一致的手工复制会被整文件重拷一遍。
                return Some((key, s, d));
            }
            // 时间一致：按用户设置做轮换校验；关闭哈希时完全不读盘
            if rotation_enabled && due.is_none_or(|set| set.contains(key)) {
                Some((key, s, d))
            } else {
                None
            }
        })
        .collect();
    if candidates.is_empty() {
        return HashOutcome::default();
    }

    let total = candidates.len();
    let shards = threads.clamp(1, 16).min(total);
    let chunk = total.div_ceil(shards);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let differs: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let equal_paths: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let verified: Mutex<Vec<(String, [u8; 32])>> = Mutex::new(Vec::new());
    let last_emit = Mutex::new(Instant::now() - Duration::from_millis(200));

    std::thread::scope(|s| {
        for shard in candidates.chunks(chunk) {
            let done = &done;
            let differs = &differs;
            let equal_paths = &equal_paths;
            let verified = &verified;
            let last_emit = &last_emit;
            s.spawn(move || {
                for (key, sm, dm) in shard {
                    let src_digest = crate::core::file_digest_cached(
                        &src_root.join(&sm.rel),
                        sm.size,
                        sm.mtime_ns,
                    );
                    let dst_digest = crate::core::file_digest_cached(
                        &dst_root.join(&dm.rel),
                        dm.size,
                        dm.mtime_ns,
                    );
                    let equal = match (&src_digest, &dst_digest) {
                        (Ok(a), Ok(b)) => a == b,
                        // 任一端读不了：按「内容不同」处理（进入更新，失败会进失败计数）
                        _ => false,
                    };
                    if !equal {
                        differs.lock().unwrap_or_else(|e| e.into_inner()).push((*key).clone());
                    } else {
                        equal_paths.lock().unwrap_or_else(|e| e.into_inner()).push((*key).clone());
                        if let Ok(d) = src_digest {
                            verified.lock().unwrap_or_else(|e| e.into_inner()).push(((*key).clone(), d));
                        }
                    }

                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let emit = n == total || {
                        let mut slot = last_emit.lock().unwrap_or_else(|e| e.into_inner());
                        if slot.elapsed() >= Duration::from_millis(200) {
                            *slot = Instant::now();
                            true
                        } else {
                            false
                        }
                    };
                    if emit {
                        emit_scan_full(app, pair, "hash", n as u64, total as u64, &sm.rel);
                    }
                }
            });
        }
    });

    HashOutcome {
        differs: differs.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().collect(),
        equal: equal_paths.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().collect(),
        verified: verified
            .into_inner()
            .unwrap_or_else(|e| e.into_inner())
            .into_iter()
            .collect(),
    }
}

fn emit_scan(app: Option<&tauri::AppHandle>, pair: &PairConfig, phase: &str, files: u64, rel: &str) {
    emit_scan_full(app, pair, phase, files, 0, rel);
}

fn emit_scan_full(
    app: Option<&tauri::AppHandle>,
    pair: &PairConfig,
    phase: &str,
    files: u64,
    total: u64,
    rel: &str,
) {
    if let Some(app) = app {
        let _ = app.emit(
            "scan-progress",
            ScanProgressEvt {
                pair_name: pair.name.clone(),
                phase: phase.to_string(),
                files,
                total,
                rel_path: rel.to_string(),
            },
        );
    }
}

/// (源清单, 目标清单(已剔除源端不可见路径), 差异, 扫描阶段的可解释信息)
pub(crate) type DiffResult3 = (
    BTreeMap<String, FileMeta>,
    BTreeMap<String, FileMeta>,
    DiffResult,
    ScanNotes,
);

/// 扫描阶段「被跳过 / 被合并」的路径统计（供日志与预览说明遗漏风险）
#[derive(Debug, Clone, Default)]
pub(crate) struct ScanNotes {
    pub(crate) skipped: usize,
    skipped_samples: Vec<String>,
    pub(crate) symlinks: usize,
    case_collisions: Vec<String>,
}

impl ScanNotes {
    /// 生成可直接展示的说明；无跳过时返回空
    pub(crate) fn messages(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.skipped > 0 {
            let n = self.skipped;
            let sample = if self.skipped_samples.is_empty() {
                String::new()
            } else {
                format!("（{}）", self.skipped_samples.join("、"))
            };
            out.push(crate::msg!(
                "扫描跳过 {n} 个不可访问路径{sample}，这些路径的内容不会进入备份",
                "Scan skipped {n} inaccessible path(s){sample}; their contents are not backed up"
            ));
        }
        if self.symlinks > 0 {
            let n = self.symlinks;
            out.push(crate::msg!(
                "跳过 {n} 个符号链接/目录联接（默认不跟随，链接目标中的文件不会进入备份）",
                "Skipped {n} symlink/junction(s) (not followed; their targets are not backed up)"
            ));
        }
        if !self.case_collisions.is_empty() {
            let n = self.case_collisions.len();
            let sample = self.case_collisions.join("、");
            out.push(crate::msg!(
                "{n} 组路径仅大小写不同，目标卷上无法共存，已保留其一：{sample}",
                "{n} path(s) differ only in case and cannot coexist on the destination; kept the first: {sample}"
            ));
        }
        out
    }
}

fn apply_change(pair: &PairConfig, ch: &Change, config: &Config) -> Result<(), String> {
    let src_root = crate::core::to_long_path(Path::new(&pair.source));
    let dst_root = crate::core::to_long_path(Path::new(&pair.dest));
    let policy = config.delete_policy;
    match ch.kind {
        ChangeKind::Add => {
            let rel = ch
                .src_rel
                .as_ref()
                .ok_or_else(|| crate::msg!("内部错误：缺少源路径", "Internal error: missing source path"))?;
            let src = src_root.join(rel);
            let dst = dst_root.join(rel);
            let mtime_ns = file_mtime_ns(&src);
            if config.verify_after_copy {
                copy::safe_copy_checked(&src, &dst, mtime_ns, || Ok(()))?;
            } else {
                copy::safe_copy(&src, &dst, mtime_ns)?;
            }
            Ok(())
        }
        ChangeKind::Update => {
            let rel = ch
                .src_rel
                .as_ref()
                .ok_or_else(|| crate::msg!("内部错误：缺少源路径", "Internal error: missing source path"))?;
            let src = src_root.join(rel);
            let dst = dst_root.join(rel);
            let mtime_ns = file_mtime_ns(&src);
            // 策略 B（纯镜像）始终不备份；A/C 受「覆盖前备份」开关控制
                    if policy != DeletePolicy::Mirror && config.version_on_replace {
                        if let Some(dst_rel) = &ch.dst_rel {
                            // 新文件先暂存并通过 Perfect 校验，才把旧文件移入版本备份，最后原子改名
                            let dst_rel = dst_rel.clone();
                            let max_count = config.version_max_count;
                            let ts_fmt = config.version_timestamp_format.clone();
                            let hook = move || {
                                version::move_to_version(&dst_root, &dst_rel, max_count, &ts_fmt)
                                    .map(|_| ())
                            };
                            if config.verify_after_copy {
                                copy::safe_copy_checked(&src, &dst, mtime_ns, hook)
                            } else {
                                copy::safe_copy_hook(&src, &dst, mtime_ns, hook)
                            }
                        } else if config.verify_after_copy {
                            copy::safe_copy_checked(&src, &dst, mtime_ns, || Ok(()))
                        } else {
                            copy::safe_copy(&src, &dst, mtime_ns)
                        }
                    } else if config.verify_after_copy {
                        copy::safe_copy_checked(&src, &dst, mtime_ns, || Ok(()))
                    } else {
                        copy::safe_copy(&src, &dst, mtime_ns)
                    }
        }
        ChangeKind::Rename => {
            let from_rel = ch
                .dst_rel
                .as_ref()
                .ok_or_else(|| crate::msg!("内部错误：缺少改名来源", "Internal error: missing rename source"))?;
            let to_rel = ch
                .src_rel
                .as_ref()
                .ok_or_else(|| crate::msg!("内部错误：缺少改名目标", "Internal error: missing rename target"))?;
            let from = dst_root.join(from_rel);
            let to = dst_root.join(to_rel);
            if !from.exists() {
                // 上一轮已改名（重试场景），视为完成
                return Ok(());
            }
            if ch.is_dir && !from.is_dir() {
                return Err(crate::msg!(
                    "计划中的目录改名，但目标盘对应路径不是目录: {}",
                    "Planned directory rename but destination path is not a directory: {}",
                    from_rel
                ));
            }
            if !ch.is_dir && !from.is_file() {
                return Err(crate::msg!(
                    "计划中的文件改名，但目标盘对应路径不是文件: {}",
                    "Planned file rename but destination path is not a file: {}",
                    from_rel
                ));
            }
            if to.exists() || to.starts_with(&from) {
                return Err(crate::msg!(
                    "改名目标已存在或位于源目录内，已跳过: {} → {}",
                    "Rename target exists or is inside the source directory; skipped: {} → {}",
                    from_rel,
                    to_rel
                ));
            }
            if let Some(parent) = to.parent() {
                copy::ensure_dir(parent)?;
            }
            std::fs::rename(&from, &to).map_err(|e| {
                crate::msg!("改名失败 {from_rel} → {to_rel}: {e}", "Rename failed {from_rel} → {to_rel}: {e}")
            })
        }
        ChangeKind::Delete => {
            let dst_rel = ch
                .dst_rel
                .as_ref()
                .ok_or_else(|| crate::msg!("内部错误：缺少目标路径", "Internal error: missing destination path"))?;
            let dst = dst_root.join(dst_rel);
            if dst.exists() {
                std::fs::remove_file(&dst)
                    .map_err(|e| crate::msg!("删除失败: {e}", "Delete failed: {e}"))?;
            }
            Ok(())
        }
        ChangeKind::Versioned => {
            let dst_rel = ch
                .dst_rel
                .as_ref()
                .ok_or_else(|| crate::msg!("内部错误：缺少目标路径", "Internal error: missing destination path"))?;
            version::move_to_version(&dst_root, dst_rel, config.version_max_count, &config.version_timestamp_format)
                .map(|_| ())
        }
    }
}

fn file_mtime_ns(src: &Path) -> i64 {
    std::fs::metadata(src)
        .and_then(|m| m.modified())
        .map(crate::core::systemtime_to_ns)
        .unwrap_or(0)
}

// ---------- 变更执行（顺序 / 多线程并行 + 自动重试） ----------

/// 失败自动重试：最多 3 次尝试、递增延迟，缓解瞬时文件占用与网络抖动
fn apply_change_retry(pair: &PairConfig, ch: &Change, config: &Config) -> Result<(), String> {
    let mut attempt = 0u32;
    loop {
        match apply_change(pair, ch, config) {
            Ok(()) => return Ok(()),
            Err(e) => {
                attempt += 1;
                if attempt >= 3 {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(if attempt == 1 { 150 } else { 350 }));
            }
        }
    }
}

fn bump_kind(counts: &mut Counts, kind: ChangeKind) {
    match kind {
        ChangeKind::Add => counts.added += 1,
        ChangeKind::Update => counts.updated += 1,
        ChangeKind::Delete => counts.deleted += 1,
        ChangeKind::Versioned => counts.versioned += 1,
        // 改名不产生数据传输，归入「更新」计数以便历史/卡片保持一致
        ChangeKind::Rename => counts.updated += 1,
    }
}

/// 暂停标志置位时在文件粒度等待（每 100ms 检查一次）
fn wait_while_paused(paused: &AtomicBool) {
    while paused.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 执行一组变更：`threads == 1` 或变更很少时顺序执行，否则多线程并行。
/// 每个文件失败自动重试；`paused` 置位时在文件粒度等待恢复；
/// `on_progress(done, ch)` 在调用线程按完成顺序回调。
/// 各变更互不依赖（每条对应不同相对路径），并行是安全的。
pub(crate) fn apply_changes(
    pair: &PairConfig,
    config: &Config,
    changes: &[Change],
    threads: usize,
    paused: &AtomicBool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(usize, &Change),
) -> (Counts, Vec<String>) {
    let mut counts = Counts::default();
    let mut errors: Vec<String> = Vec::new();
    let mut done = 0usize;

    // 改名先行且串行：同批 Add 若先创建了新的目标目录，整目录改名就会因
    // 「目标已存在」失败，退化成重新复制整棵子树。先做改名即可避开竞态。
    for ch in changes.iter().filter(|c| c.kind == ChangeKind::Rename) {
        if cancel.load(Ordering::SeqCst) {
            return (counts, errors);
        }
        wait_while_paused(paused);
        match apply_change_retry(pair, ch, config) {
            Ok(()) => bump_kind(&mut counts, ch.kind),
            Err(e) => {
                counts.failed += 1;
                errors.push(format!("{}：{e}", ch.rel));
            }
        }
        done += 1;
        on_progress(done, ch);
    }

    let rest: Vec<&Change> = changes.iter().filter(|c| c.kind != ChangeKind::Rename).collect();
    if rest.is_empty() || cancel.load(Ordering::SeqCst) {
        return (counts, errors);
    }

    if threads <= 1 || rest.len() < threads * 2 {
        for ch in rest {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            wait_while_paused(paused);
            match apply_change_retry(pair, ch, config) {
                Ok(()) => bump_kind(&mut counts, ch.kind),
                Err(e) => {
                    counts.failed += 1;
                    errors.push(format!("{}：{e}", ch.rel));
                }
            }
            done += 1;
            on_progress(done, ch);
        }
        return (counts, errors);
    }

    let queue: Mutex<VecDeque<usize>> = Mutex::new((0..rest.len()).collect());
    let (tx, rx) = channel::<(usize, Result<(), String>)>();

    let (io_counts, io_errors) = std::thread::scope(|s| {
        let rest = &rest;
        for _ in 0..threads {
            let tx = tx.clone();
            let queue = &queue;
            s.spawn(move || {
                loop {
                    if cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    let idx = {
                        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
                        q.pop_front()
                    };
                    let Some(idx) = idx else { break };
                    wait_while_paused(paused);
                    let r = apply_change_retry(pair, rest[idx], config);
                    if tx.send((idx, r)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut counts = Counts::default();
        let mut errors: Vec<String> = Vec::new();
        for (idx, result) in rx {
            let ch = rest[idx];
            match result {
                Ok(()) => bump_kind(&mut counts, ch.kind),
                Err(e) => {
                    counts.failed += 1;
                    errors.push(format!("{}：{e}", ch.rel));
                }
            }
            done += 1;
            on_progress(done, ch);
        }
        (counts, errors)
    });
    counts.added += io_counts.added;
    counts.updated += io_counts.updated;
    counts.deleted += io_counts.deleted;
    counts.versioned += io_counts.versioned;
    counts.skipped += io_counts.skipped;
    counts.failed += io_counts.failed;
    errors.extend(io_errors);
    (counts, errors)
}

// ---------- 状态与日志 ----------

// 8 个参数均为同层级的状态字段，拆 struct 反而增加调用噪音；内部辅助函数
#[allow(clippy::too_many_arguments)]
fn record_result(
    app: &tauri::AppHandle,
    pair: &PairConfig,
    started_at: &str,
    status: &str,
    counts: &Counts,
    trigger: &str,
    message: &str,
    force_log: bool,
) {
    let finished_at = now_str();
    let st = PairStateDto {
        pair_id: pair.id.clone(),
        pair_name: pair.name.clone(),
        last_sync_at: Some(finished_at.clone()),
        last_status: Some(status.to_string()),
        added: counts.added,
        updated: counts.updated,
        deleted: counts.deleted,
        versioned: counts.versioned,
        failed: counts.failed,
        message: message.to_string(),
    };
    let ctx = app.state::<AppCtx>();
    let db = match ctx.db.lock() {
        Ok(db) => db,
        Err(e) => e.into_inner(),
    };
    let _ = db.upsert_pair_state(&st);
    let should_log = force_log
        || counts.total_changes() > 0
        || counts.failed > 0
        || status != "ok";
    if should_log {
        let _ = db.insert_log(&NewLog {
            pair_id: pair.id.clone(),
            pair_name: pair.name.clone(),
            started_at: started_at.to_string(),
            finished_at,
            status: status.to_string(),
            counts: counts.clone(),
            trigger: trigger.to_string(),
            message: message.to_string(),
        });
    }
}

/// 内容比对已确认两端一致、仅 mtime 不同的目标文件：只把时间戳对齐到源。
/// 不改内容、不进版本备份；失败（只读/占用）就跳过，下一轮仍会做强制内容确认。
pub(crate) fn align_verified_mtimes(
    pair: &PairConfig,
    src: &BTreeMap<String, FileMeta>,
    keys: &std::collections::HashSet<String>,
) {
    if keys.is_empty() {
        return;
    }
    let dst_root = crate::core::to_long_path(Path::new(&pair.dest));
    for key in keys {
        let Some(meta) = src.get(key) else { continue };
        let dst = dst_root.join(&meta.rel);
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&dst) {
            let _ = f.set_modified(crate::core::ns_to_systemtime(meta.mtime_ns));
        }
    }
}

/// 快照写回判定：成功同步且「有变更 / 本轮校验了哈希 / 首次快照」时才写。
/// 0 变更但哈希轮换校验过文件也必须写回 hash_at，否则到期文件每轮重复校验。
fn should_persist_snapshot(counts: &Counts, hash_verified: usize, snapshot_empty: bool) -> bool {
    counts.failed == 0
        && (counts.total_changes() > 0 || hash_verified > 0 || snapshot_empty)
}

fn snapshot_empty(app: &tauri::AppHandle, pair_id: &str) -> bool {
    let ctx = app.state::<AppCtx>();
    let db = match ctx.db.lock() {
        Ok(db) => db,
        Err(e) => e.into_inner(),
    };
    db.file_state_count(pair_id).map(|n| n == 0).unwrap_or(false)
}

fn build_message(counts: &Counts, errors: &[String]) -> String {
    let mut msg = crate::msg::summary(counts);
    if !errors.is_empty() {
        let item_sep = if crate::msg::en() { "; " } else { "，" };
        msg.push_str(&format!(
            "{}{}",
            crate::msg::err_list_sep(),
            errors.join(item_sep)
        ));
        if errors.len() > 2 {
            msg.push_str(crate::msg::err_list_more());
        }
    }
    msg
}

fn notify_finish(app: &tauri::AppHandle, config: &Config, evt: &FinishedEvt) {
    if !config.notify_on_finish {
        return;
    }
    let interesting = evt.counts.total_changes() > 0
        || evt.failures > 0
        || evt.target_unavailable
        || evt.trigger == "manual";
    if !interesting {
        return;
    }
    let title = if evt.ok {
        crate::msg!("vineSync 同步完成", "vineSync sync finished")
    } else {
        crate::msg!("vineSync 同步存在问题", "vineSync sync issues")
    };
    let _ = app
        .notification()
        .builder()
        .title(title)
        .body(evt.message.clone())
        .show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_change_hash_rotation_still_persists_snapshot() {
        let clean = Counts::default();
        // 0 变更 + 本轮校验过哈希：必须写回 hash_at
        assert!(should_persist_snapshot(&clean, 3, false));
        // 0 变更且没校验哈希、已有快照：无需写库
        assert!(!should_persist_snapshot(&clean, 0, false));
        // 首次同步即使是 0 变更也要建立快照
        assert!(should_persist_snapshot(&clean, 0, true));
        // 有失败时不写回快照，避免把未落盘的状态当成成功基线
        let failed = Counts { failed: 1, added: 1, ..Counts::default() };
        assert!(!should_persist_snapshot(&failed, 3, true));
    }

    fn tmp_pair(name: &str) -> (std::path::PathBuf, std::path::PathBuf, PairConfig) {
        let base = std::env::temp_dir().join(format!("vs_apply_{name}_{}", std::process::id()));
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let pair = PairConfig {
            name: name.into(),
            source: src.to_string_lossy().to_string(),
            dest: dst.to_string_lossy().to_string(),
            ..Default::default()
        };
        (src, dst, pair)
    }

    fn add_change(rel: &str) -> Change {
        Change {
            kind: ChangeKind::Add,
            rel: rel.to_string(),
            size: 0,
            src_rel: Some(rel.to_string()),
            dst_rel: None,
            is_dir: false,
        }
    }

    #[test]
    fn hash_compare_only_flags_content_differences() {
        // 同尺寸、同 mtime：只有内容不同才会被哈希阶段标记
        let (src, dst, pair) = tmp_pair("hashcmp");
        let mut maps: (BTreeMap<String, FileMeta>, BTreeMap<String, FileMeta>) =
            (BTreeMap::new(), BTreeMap::new());
        for i in 0..40 {
            let name = format!("f{i:02}.bin");
            let body = format!("{:04}", i); // 4 字节定长，便于制造同尺寸
            std::fs::write(src.join(&name), &body).unwrap();
            let dst_body = if i % 20 == 7 { "XXXX".to_string() } else { body.clone() };
            std::fs::write(dst.join(&name), dst_body).unwrap();
            let mtime = std::fs::metadata(src.join(&name)).unwrap().modified().unwrap();
            std::fs::File::options()
                .write(true)
                .open(dst.join(&name))
                .unwrap()
                .set_modified(mtime)
                .unwrap();
            let md = std::fs::metadata(src.join(&name)).unwrap();
            let meta = FileMeta {
                rel: name.clone(),
                size: md.len(),
                mtime_ns: crate::core::systemtime_to_ns(md.modified().unwrap()),
            };
            maps.0.insert(crate::core::normalize_key(&name), meta.clone());
            maps.1.insert(
                crate::core::normalize_key(&name),
                FileMeta { rel: name, ..meta },
            );
        }

        let out = hash_compare(None, &pair, &maps.0, &maps.1, &src, &dst, 4, None, true, 0);
        let mut got: Vec<String> = out.differs.into_iter().collect();
        got.sort();
        assert_eq!(
            got,
            vec!["f07.bin".to_string(), "f27.bin".to_string()],
            "只有内容被改的条目应进入差异集合"
        );

        // 哈希阶段不改动磁盘
        assert_eq!(fs_read(&dst.join("f07.bin")), "XXXX");
    }

    #[test]
    fn hash_compare_skips_entries_with_different_size() {
        // 大小/时间已能判定的条目不会进入哈希候选（避免无谓读盘）
        let (src, dst, pair) = tmp_pair("hashskip");
        std::fs::write(src.join("a.bin"), "AAAA").unwrap();
        std::fs::write(dst.join("a.bin"), "AAAAAA").unwrap();
        let md = std::fs::metadata(src.join("a.bin")).unwrap();
        let meta = FileMeta {
            rel: "a.bin".into(),
            size: md.len(),
            mtime_ns: crate::core::systemtime_to_ns(md.modified().unwrap()),
        };
        let mut src_map = BTreeMap::new();
        src_map.insert("a.bin".to_string(), meta.clone());
        let mut dst_map = BTreeMap::new();
        dst_map.insert("a.bin".to_string(), FileMeta { size: 9, ..meta });
        let out = hash_compare(None, &pair, &src_map, &dst_map, &src, &dst, 4, None, true, 0);
        assert!(out.differs.is_empty(), "尺寸不同不该进哈希候选");
    }

    #[test]
    fn apply_changes_parallel_copies_all_files() {
        let (src, dst, pair) = tmp_pair("par");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "A").unwrap();
        std::fs::write(src.join("sub\\b.txt"), "BB").unwrap();
        std::fs::write(src.join("c.txt"), "CCC").unwrap();

        let changes = vec![add_change("a.txt"), add_change("sub\\b.txt"), add_change("c.txt")];
        let mut progress: Vec<usize> = Vec::new();
        let (counts, errors) = apply_changes(
            &pair,
            &Config::default(),
            &changes,
            4,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            |done, _| {
                progress.push(done);
            },
        );

        assert!(errors.is_empty(), "errors: {errors:?}");
        assert_eq!(counts.added, 3);
        assert_eq!(counts.failed, 0);
        assert_eq!(fs_read(&dst.join("a.txt")), "A");
        assert_eq!(fs_read(&dst.join("sub\\b.txt")), "BB");
        assert_eq!(fs_read(&dst.join("c.txt")), "CCC");
        assert_eq!(progress.len(), 3);
        assert_eq!(*progress.last().unwrap(), 3);
        let _ = std::fs::remove_dir_all(base_of(&pair));
    }

    #[test]
    fn apply_changes_records_failures_and_still_progresses() {
        let (src, dst, pair) = tmp_pair("fail");
        std::fs::write(src.join("ok.txt"), "ok").unwrap();

        // src_rel 指向不存在的文件 → 重试 3 次后失败，不影响其余变更
        let changes = vec![
            add_change("missing.txt"),
            Change {
                kind: ChangeKind::Add,
                rel: "ok.txt".into(),
                size: 0,
                src_rel: Some("ok.txt".into()),
                dst_rel: None,
                is_dir: false,
            },
        ];
        let mut last_done = 0usize;
        let (counts, errors) = apply_changes(
            &pair,
            &Config::default(),
            &changes,
            2,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
            |done, _| {
                last_done = done;
            },
        );

        assert_eq!(counts.failed, 1);
        assert_eq!(counts.added, 1);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("missing.txt"));
        assert_eq!(last_done, 2);
        assert_eq!(fs_read(&dst.join("ok.txt")), "ok");
        let _ = std::fs::remove_dir_all(base_of(&pair));
    }

    #[test]
    fn apply_changes_pause_blocks_until_resumed() {
        let (src, dst, pair) = tmp_pair("pause");
        std::fs::write(src.join("a.txt"), "A").unwrap();
        std::fs::write(src.join("b.txt"), "B").unwrap();
        let changes = vec![add_change("a.txt"), add_change("b.txt")];

        let paused = Arc::new(AtomicBool::new(true));
        let flag = paused.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(false, Ordering::SeqCst);
        });
        let start = Instant::now();
        let (counts, errors) =
            apply_changes(&pair, &Config::default(), &changes, 1, &paused, &AtomicBool::new(false), |_, _| {});
        h.join().unwrap();

        assert!(errors.is_empty(), "errors: {errors:?}");
        assert_eq!(counts.added, 2);
        assert!(
            start.elapsed() >= Duration::from_millis(150),
            "暂停期间不应执行变更"
        );
        assert_eq!(fs_read(&dst.join("a.txt")), "A");
        let _ = std::fs::remove_dir_all(base_of(&pair));
    }

    #[test]
    fn resolve_script_command_by_extension() {
        let (p, a) = resolve_script_command("C:\\x\\run.ps1");
        assert_eq!(p, "powershell.exe");
        assert!(a.contains(&"-File".to_string()));
        assert_eq!(a.last().unwrap(), "C:\\x\\run.ps1");

        let (p, a) = resolve_script_command("C:\\x\\task.bat");
        assert_eq!(p, "cmd.exe");
        assert_eq!(a[0], "/C");

        let (p, a) = resolve_script_command("C:\\x\\tool.exe");
        assert_eq!(p, "C:\\x\\tool.exe");
        assert!(a.is_empty());
    }

    #[test]
    fn verify_copy_hash_detects_mismatch() {
        let (src, dst, pair) = tmp_pair("verify");
        std::fs::write(src.join("a.txt"), "hello").unwrap();
        std::fs::write(dst.join("b.txt"), "other").unwrap();

        let a = crate::core::file_digest(&src.join("a.txt")).unwrap();
        let b = crate::core::file_digest(&dst.join("b.txt")).unwrap();
        assert_ne!(a, b, "不同内容的摘要必须不同");
        let _ = std::fs::remove_dir_all(base_of(&pair));
    }

    fn fs_read(p: &std::path::Path) -> String {
        std::fs::read_to_string(p).unwrap()
    }

    fn base_of(pair: &PairConfig) -> std::path::PathBuf {
        std::path::Path::new(&pair.source)
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default()
    }
}
