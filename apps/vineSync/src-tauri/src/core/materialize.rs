//! 物化引擎（P4）：把逻辑库的 pending 操作落到本地卷。
//!
//! 设计约束（见 AGENTS.md）：
//! - **库是权威，物化单向（库 → 盘）**；不做双向对账。
//! - 执行顺序：按操作 id 顺序，每个操作内 rename → mkdir → copy → delete → rmdir。
//!   rename 排最前，避免「复制 + 删除」重演历史版本备份事故。
//! - 所有相对路径做穿越校验（拒绝 `..` 与绝对路径），并统一转系统分隔符 + 长路径。
//! - 目标已存在时按配置的 `version_on_replace` 决定是否先移入版本备份。
//! - 单步失败即停止，当前操作标记 `failed`，其余保持 pending 供修正后重试。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;

use super::copy::{clear_readonly, safe_copy_checked};
use super::version::move_to_version;
use super::to_long_path;
use crate::model::{Config, Counts};
use crate::storage::db::{Db, NewLog};
use crate::storage::vault::{list_roots, probe_volume, VaultRootInfo};
use crate::storage::vault_ops::{self, OpPayload, PhysStep};

/// 物化步骤的对外形态
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StepDto {
    pub op_id: i64,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub size: u64,
}

/// 物化预览
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterializePlan {
    pub steps: Vec<StepDto>,
    pub totals: PlanTotals,
    pub warnings: Vec<String>,
    pub roots: Vec<VaultRootInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanTotals {
    pub ops: usize,
    pub renames: usize,
    pub copies: usize,
    pub deletes: usize,
    pub dirs: usize,
    pub bytes: u64,
}

/// 物化结果
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterializeResult {
    pub applied_ops: usize,
    pub failed_ops: usize,
    pub steps_done: usize,
    pub versioned: usize,
    pub errors: Vec<String>,
    pub canceled: bool,
    pub message: String,
    /// 是否配置了镜像落点
    pub mirror_enabled: bool,
    /// 镜像下发完成的步骤数
    pub mirror_steps_done: usize,
    /// 镜像下发错误（主卷已生效，仅记入警告，不回滚操作）
    pub mirror_errors: Vec<String>,
}

// ---------------------------------------------------------------------------
// 路径与步骤辅助
// ---------------------------------------------------------------------------

/// 把逻辑相对路径（`/` 分隔）转成本卷上的物理路径。
/// 拒绝绝对路径、空路径与 `..` 穿越；目录和文件名中的 `\` 已被逻辑层拒绝。
pub(crate) fn phys_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() {
        return Err("相对路径为空".into());
    }
    if rel.contains("..") {
        return Err(format!("相对路径不合法（含 ..）: {rel}"));
    }
    let p = Path::new(rel);
    if p.is_absolute() || rel.starts_with('/') || rel.contains(':') {
        return Err(format!("相对路径不合法（绝对路径或盘符）: {rel}"));
    }
    let normalized = rel.replace('/', "\\");
    Ok(to_long_path(&root.join(normalized)))
}

fn step_priority(step: &PhysStep) -> u8 {
    match step {
        PhysStep::Rename { .. } => 0,
        PhysStep::Mkdir { .. } => 1,
        PhysStep::Copy { .. } => 2,
        PhysStep::Delete { .. } => 3,
        PhysStep::Rmdir { .. } => 4,
    }
}

fn kind_of(step: &PhysStep) -> &'static str {
    match step {
        PhysStep::Rename { .. } => "rename",
        PhysStep::Mkdir { .. } => "mkdir",
        PhysStep::Copy { .. } => "copy",
        PhysStep::Delete { .. } => "delete",
        PhysStep::Rmdir { .. } => "rmdir",
    }
}

/// 找到待物化操作所属的库根。
/// 为稳妥，物化只处理**单库**场景：pending 操作涉及多个根时直接报错。
fn resolve_single_root(
    conn: &rusqlite::Connection,
    ops: &[(i64, OpPayload)],
) -> Result<(String, VaultRootInfo), String> {
    let mut root_ids = std::collections::BTreeSet::new();
    for (id, _) in ops {
        let rid: String = conn
            .query_row("SELECT root_id FROM operations WHERE id = ?1", rusqlite::params![id], |r| r.get(0))
            .map_err(|e| format!("读取操作归属失败: {e}"))?;
        root_ids.insert(rid);
    }
    if root_ids.len() != 1 {
        return Err(format!(
            "待物化操作横跨 {} 个库，请逐库执行（当前 {}）",
            root_ids.len(),
            root_ids.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let rid = root_ids.iter().next().cloned().unwrap_or_default();
    let root = list_roots(conn)?
        .into_iter()
        .find(|r| r.id == rid)
        .ok_or_else(|| format!("库根不存在: {rid}"))?;
    Ok((rid, root))
}

// ---------------------------------------------------------------------------
// 预览
// ---------------------------------------------------------------------------

pub fn preview(db_path: &Path) -> Result<MaterializePlan, String> {
    let db = Db::open(db_path)?;
    let conn = db.connection();
    let ops = vault_ops::pending_ops(conn)?;
    let roots = list_roots(conn)?;
    if ops.is_empty() {
        return Ok(MaterializePlan {
            steps: vec![],
            totals: PlanTotals {
                ops: 0,
                renames: 0,
                copies: 0,
                deletes: 0,
                dirs: 0,
                bytes: 0,
            },
            warnings: vec![],
            roots,
        });
    }

    let (_, root) = resolve_single_root(conn, &ops)?;
    let mut steps = Vec::new();
    let mut totals = PlanTotals {
        ops: ops.len(),
        renames: 0,
        copies: 0,
        deletes: 0,
        dirs: 0,
        bytes: 0,
    };
    let mut warnings = Vec::new();

    let probe = probe_volume(&root.root_path)?;
    if !probe.available {
        warnings.push(format!("卷 {} 当前不可达，物化将失败", root.name));
    }
    if !root.mirror_volume_id.is_empty() {
        if root.mirror_root_path.is_empty() {
            warnings.push("镜像落点路径为空，物化时镜像下发将跳过".into());
        } else if !Path::new(&root.mirror_root_path).is_dir() {
            warnings.push(format!("镜像目录 {} 不存在，本次不会下发到镜像", root.mirror_root_path));
        } else {
            let mprobe = probe_volume(&root.mirror_root_path)?;
            if !mprobe.available {
                warnings.push(format!("镜像卷 {} 当前不可达，本次不会下发到镜像", root.mirror_root_path));
            }
        }
    }

    let base = Path::new(&root.root_path);
    for (op_id, payload) in &ops {
        for step in payload.steps.iter() {
            match step {
                PhysStep::Rename { from, to } => {
                    totals.renames += 1;
                    if let Ok(p) = phys_path(base, from) {
                        if !p.exists() {
                            warnings.push(format!("{from} 在卷上不存在，rename 将失败"));
                        }
                    }
                    if let Ok(p) = phys_path(base, to) {
                        if p.exists() {
                            warnings.push(format!("目标 {to} 已存在，将按覆盖策略处理"));
                        }
                    }
                    steps.push(StepDto {
                        op_id: *op_id,
                        kind: "rename".into(),
                        from: from.clone(),
                        to: to.clone(),
                        size: 0,
                    });
                }
                PhysStep::Mkdir { rel } => {
                    totals.dirs += 1;
                    steps.push(StepDto {
                        op_id: *op_id,
                        kind: "mkdir".into(),
                        from: String::new(),
                        to: rel.clone(),
                        size: 0,
                    });
                }
                PhysStep::Copy { from, to, size, .. } => {
                    totals.copies += 1;
                    totals.bytes += *size;
                    if let Ok(p) = phys_path(base, from) {
                        if !p.is_file() {
                            warnings.push(format!("源文件 {from} 不存在，copy 将失败"));
                        }
                    }
                    if let Ok(p) = phys_path(base, to) {
                        if p.exists() {
                            warnings.push(format!("目标 {to} 已存在，将按覆盖策略处理"));
                        }
                    }
                    steps.push(StepDto {
                        op_id: *op_id,
                        kind: "copy".into(),
                        from: from.clone(),
                        to: to.clone(),
                        size: *size,
                    });
                }
                PhysStep::Delete { rel, size, .. } => {
                    totals.deletes += 1;
                    if let Ok(p) = phys_path(base, rel) {
                        if !p.is_file() {
                            warnings.push(format!("待删文件 {rel} 不存在，将跳过"));
                        }
                    }
                    steps.push(StepDto {
                        op_id: *op_id,
                        kind: "delete".into(),
                        from: rel.clone(),
                        to: String::new(),
                        size: *size,
                    });
                }
                PhysStep::Rmdir { rel } => {
                    totals.dirs += 1;
                    steps.push(StepDto {
                        op_id: *op_id,
                        kind: "rmdir".into(),
                        from: rel.clone(),
                        to: String::new(),
                        size: 0,
                    });
                }
            }
        }
    }

    Ok(MaterializePlan {
        steps,
        totals,
        warnings,
        roots,
    })
}

// ---------------------------------------------------------------------------
// 执行
// ---------------------------------------------------------------------------

/// 处理目标已存在的通用逻辑：按配置移入版本备份，否则删除。
pub(crate) fn vacate_target(
    base: &Path,
    rel: &str,
    config: &Config,
    is_dir: bool,
    versioned: &mut usize,
) -> Result<(), String> {
    let target = phys_path(base, rel)?;
    if !target.exists() {
        return Ok(());
    }
    if is_dir {
        std::fs::remove_dir_all(&target).map_err(|e| format!("清理目标目录失败 {rel}: {e}"))?;
        return Ok(());
    }
    if config.version_on_replace {
        move_to_version(
            base,
            rel,
            config.version_max_count,
            &config.version_timestamp_format,
        )?;
        *versioned += 1;
    } else {
        clear_readonly(&target);
        std::fs::remove_file(&target).map_err(|e| format!("删除已存在的目标失败 {rel}: {e}"))?;
    }
    Ok(())
}

/// 执行一步物理操作
fn apply_step(
    base: &Path,
    step: &PhysStep,
    config: &Config,
    versioned: &mut usize,
) -> Result<(), String> {
    match step {
        PhysStep::Mkdir { rel } => {
            let p = phys_path(base, rel)?;
            std::fs::create_dir_all(&p).map_err(|e| format!("创建目录失败 {rel}: {e}"))?;
            Ok(())
        }
        PhysStep::Rename { from, to } => {
            let src = phys_path(base, from)?;
            let dst = phys_path(base, to)?;
            if !src.exists() {
                return Err(format!("改名源不存在: {from}"));
            }
            vacate_target(base, to, config, src.is_dir(), versioned)?;
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建目标父目录失败: {e}"))?;
            }
            clear_readonly(&src);
            if let Err(e) = std::fs::rename(&src, &dst) {
                if src.is_dir() {
                    // 跨目录移动目录时，Windows 上偶发 sharing violation，重试一次
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    std::fs::rename(&src, &dst)
                        .map_err(|e2| format!("改名失败 {from} → {to}: {e} / {e2}"))?;
                } else {
                    return Err(format!("改名失败 {from} → {to}: {e}"));
                }
            }
            Ok(())
        }
        PhysStep::Copy {
            from,
            to,
            size,
            mtime_ns,
        } => {
            let src = phys_path(base, from)?;
            if !src.is_file() {
                return Err(format!("源文件不存在或不是文件: {from}"));
            }
            vacate_target(base, to, config, false, versioned)?;
            let dst = phys_path(base, to)?;
            safe_copy_checked(&src, &dst, *mtime_ns, || Ok(()))?;
            let actual = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
            if actual != *size {
                return Err(format!(
                    "复制校验失败 {to}: 期望 {size} 字节，实际 {actual} 字节"
                ));
            }
            Ok(())
        }
        PhysStep::Delete { rel, .. } => {
            let p = phys_path(base, rel)?;
            if !p.exists() {
                return Ok(()); // 幂等：已删
            }
            if !p.is_file() {
                return Err(format!("待删路径不是文件: {rel}"));
            }
            if config.version_on_delete {
                move_to_version(
                    base,
                    rel,
                    config.version_max_count,
                    &config.version_timestamp_format,
                )?;
                *versioned += 1;
            } else {
                clear_readonly(&p);
                std::fs::remove_file(&p).map_err(|e| format!("删除文件失败 {rel}: {e}"))?;
            }
            Ok(())
        }
        PhysStep::Rmdir { rel } => {
            let p = phys_path(base, rel)?;
            if !p.exists() {
                return Ok(());
            }
            // 非空目录不强行删（避免误删未纳入逻辑库的文件）
            match std::fs::remove_dir(&p) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
                Err(e) => Err(format!("删除目录失败 {rel}: {e}")),
            }
        }
    }
}

/// 把一步物理操作重放到镜像卷。
///
/// 镜像与主落点共享同一个根相对路径（`primary_rel`），只是基目录不同。
/// 镜像下发时若镜像卷上源不存在（例如镜像落后），按 `version_on_replace`
/// 处理目标后容错跳过，避免整个物化失败；所有错误由调用方收集为警告。
fn apply_mirror_step(
    mirror_base: &Path,
    step: &PhysStep,
    config: &Config,
    versioned: &mut usize,
) -> Result<(), String> {
    match step {
        PhysStep::Mkdir { rel } => {
            let p = phys_path(mirror_base, rel)?;
            std::fs::create_dir_all(&p).map_err(|e| format!("镜像建目录失败 {rel}: {e}"))?;
            Ok(())
        }
        PhysStep::Rename { from, to } => {
            let src = phys_path(mirror_base, from)?;
            if !src.exists() {
                return Ok(()); // 镜像上源不存在：容错跳过
            }
            let dst = phys_path(mirror_base, to)?;
            vacate_target(mirror_base, to, config, src.is_dir(), versioned)?;
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("镜像创建目标父目录失败: {e}"))?;
            }
            clear_readonly(&src);
            if let Err(e) = std::fs::rename(&src, &dst) {
                if src.is_dir() {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    std::fs::rename(&src, &dst)
                        .map_err(|e2| format!("镜像改名失败 {from} → {to}: {e} / {e2}"))?;
                } else {
                    return Err(format!("镜像改名失败 {from} → {to}: {e}"));
                }
            }
            Ok(())
        }
        PhysStep::Copy {
            from,
            to,
            size,
            mtime_ns,
        } => {
            let src = phys_path(mirror_base, from)?;
            if !src.is_file() {
                return Ok(()); // 镜像上复制源不存在：容错跳过
            }
            vacate_target(mirror_base, to, config, false, versioned)?;
            let dst = phys_path(mirror_base, to)?;
            safe_copy_checked(&src, &dst, *mtime_ns, || Ok(()))?;
            let actual = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
            if actual != *size {
                return Err(format!("镜像复制校验失败 {to}: 期望 {size} 字节，实际 {actual} 字节"));
            }
            Ok(())
        }
        PhysStep::Delete { rel, .. } => {
            let p = phys_path(mirror_base, rel)?;
            if !p.exists() {
                return Ok(());
            }
            if !p.is_file() {
                return Err(format!("镜像待删路径不是文件: {rel}"));
            }
            if config.version_on_delete {
                move_to_version(
                    mirror_base,
                    rel,
                    config.version_max_count,
                    &config.version_timestamp_format,
                )?;
                *versioned += 1;
            } else {
                clear_readonly(&p);
                std::fs::remove_file(&p).map_err(|e| format!("镜像删除文件失败 {rel}: {e}"))?;
            }
            Ok(())
        }
        PhysStep::Rmdir { rel } => {
            let p = phys_path(mirror_base, rel)?;
            if !p.exists() {
                return Ok(());
            }
            match std::fs::remove_dir(&p) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
                Err(e) => Err(format!("镜像删除目录失败 {rel}: {e}")),
            }
        }
    }
}

/// 执行物化。`db_path` 自行开连接，不占用 GUI 的 AppCtx 数据库锁。
/// `progress(done, total, label)` 每步回调一次。
pub fn execute(
    db_path: &Path,
    config: &Config,
    cancel: &AtomicBool,
    progress: impl Fn(usize, usize, &str),
) -> Result<MaterializeResult, String> {
    let started = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
    let db = Db::open(db_path)?;
    let ops = vault_ops::pending_ops(db.connection())?;
    let empty = |msg: &str| MaterializeResult {
        applied_ops: 0,
        failed_ops: 0,
        steps_done: 0,
        versioned: 0,
        errors: vec![],
        canceled: false,
        message: msg.into(),
        mirror_enabled: false,
        mirror_steps_done: 0,
        mirror_errors: vec![],
    };
    if ops.is_empty() {
        return Ok(empty("没有待物化的操作"));
    }

    let (_, root) = resolve_single_root(db.connection(), &ops)?;
    let probe = probe_volume(&root.root_path)?;
    if !probe.available {
        return Err(format!("卷 {} 不可达，无法物化", root.name));
    }
    let base = Path::new(&root.root_path);

    // 镜像落点：配置且当前可达才下发；不可达只记警告，不影响主卷物化
    let mirror_enabled = !root.mirror_volume_id.is_empty() && !root.mirror_root_path.is_empty();
    let mirror_base_opt: Option<&Path> = if mirror_enabled {
        // 必须同时满足：镜像目录本身存在 且 所属卷可用。
        // 只看 probe_volume 不够——它探测的是盘符根，目录被删仍返回 available。
        let mirror_path = Path::new(&root.mirror_root_path);
        if !mirror_path.is_dir() {
            None
        } else {
            match probe_volume(&root.mirror_root_path) {
                Ok(p) if p.available => Some(mirror_path),
                Ok(_) => None,
                Err(e) => {
                    return Ok(MaterializeResult {
                        mirror_enabled: true,
                        mirror_errors: vec![format!("镜像卷探测失败: {e}")],
                        ..empty("镜像卷探测失败")
                    });
                }
            }
        }
    } else {
        None
    };
    let mut mirror_errors: Vec<String> = Vec::new();
    if mirror_enabled && mirror_base_opt.is_none() {
        mirror_errors.push(format!(
            "镜像卷 {} 当前不可达，本次未下发到镜像",
            root.mirror_root_path
        ));
    }

    // 进度总数 = 主步骤 × (1 + 是否下发镜像)
    let primary_steps: usize = ops.iter().map(|(_, p)| p.steps.len()).sum();
    let total = if mirror_base_opt.is_some() {
        primary_steps * 2
    } else {
        primary_steps
    };
    let mut done = 0usize;
    let mut mirror_done = 0usize;
    let mut applied = 0usize;
    let mut versioned = 0usize;
    let mut errors = Vec::new();

    let make_canceled = |applied: usize, done: usize, mirror_done: usize, versioned: usize, errors: Vec<String>, mirror_errors: Vec<String>| MaterializeResult {
        applied_ops: applied,
        failed_ops: 0,
        steps_done: done,
        versioned,
        errors,
        canceled: true,
        message: "用户取消".into(),
        mirror_enabled,
        mirror_steps_done: mirror_done,
        mirror_errors,
    };

    for (op_id, payload) in &ops {
        if cancel.load(Ordering::SeqCst) {
            return Ok(make_canceled(applied, done, mirror_done, versioned, errors, mirror_errors));
        }

        let mut steps: Vec<PhysStep> = payload.steps.clone();
        steps.sort_by_key(step_priority);
        let mut op_error: Option<String> = None;

        for step in &steps {
            if cancel.load(Ordering::SeqCst) {
                return Ok(make_canceled(applied, done, mirror_done, versioned, errors, mirror_errors));
            }
            let label = match step {
                PhysStep::Rename { from, to } => format!("改名 {from} → {to}"),
                PhysStep::Mkdir { rel } => format!("建目录 {rel}"),
                PhysStep::Copy { to, .. } => format!("复制 {to}"),
                PhysStep::Delete { rel, .. } => format!("删除 {rel}"),
                PhysStep::Rmdir { rel } => format!("清理目录 {rel}"),
            };
            if let Err(e) = apply_step(base, step, config, &mut versioned) {
                op_error = Some(format!("操作 {op_id} 步骤 {}: {e}", kind_of(step)));
                break;
            }
            done += 1;
            progress(done, total, &label);
        }

        if let Some(e) = op_error {
            vault_ops::mark_op(db.connection(), *op_id, "failed")?;
            errors.push(e);
            break; // 主卷失败：后续操作可能依赖当前结果，停止；镜像也不再下发
        }

        // 主卷成功后重放镜像（镜像失败不影响操作的 applied 状态）
        if let Some(mbase) = mirror_base_opt {
            if cancel.load(Ordering::SeqCst) {
                return Ok(make_canceled(applied, done, mirror_done, versioned, errors, mirror_errors));
            }
            for step in &steps {
                if cancel.load(Ordering::SeqCst) {
                    return Ok(make_canceled(applied, done, mirror_done, versioned, errors, mirror_errors));
                }
                let label = match step {
                    PhysStep::Rename { from, to } => format!("镜像 改名 {from} → {to}"),
                    PhysStep::Mkdir { rel } => format!("镜像 建目录 {rel}"),
                    PhysStep::Copy { to, .. } => format!("镜像 复制 {to}"),
                    PhysStep::Delete { rel, .. } => format!("镜像 删除 {rel}"),
                    PhysStep::Rmdir { rel } => format!("镜像 清理目录 {rel}"),
                };
                if let Err(e) = apply_mirror_step(mbase, step, config, &mut versioned) {
                    mirror_errors.push(format!("操作 {op_id} 镜像步骤 {}: {e}", kind_of(step)));
                }
                mirror_done += 1;
                progress(done + mirror_done, total, &label);
            }
        }

        vault_ops::mark_op(db.connection(), *op_id, "applied")?;
        applied += 1;
    }

    let failed = if errors.is_empty() { 0 } else { 1 };
    let status = if errors.is_empty() && mirror_errors.is_empty() { "ok" } else { "partial" };
    let counts = Counts {
        added: ops.iter().map(|(_, p)| p.steps.iter().filter(|s| matches!(s, PhysStep::Copy { .. })).count() as i64).sum(),
        updated: ops.iter().map(|(_, p)| p.steps.iter().filter(|s| matches!(s, PhysStep::Rename { .. })).count() as i64).sum(),
        deleted: ops.iter().map(|(_, p)| p.steps.iter().filter(|s| matches!(s, PhysStep::Delete { .. } | PhysStep::Rmdir { .. })).count() as i64).sum(),
        versioned: versioned as i64,
        skipped: 0,
        failed,
    };
    let message = format!(
        "物化完成：{} 个操作，{} 步，{} 个版本备份{}{}",
        applied,
        done,
        versioned,
        if errors.is_empty() { String::new() } else { format!("，{} 个失败", errors.len()) },
        if mirror_enabled {
            format!("，镜像 {} 步{}", mirror_done, if mirror_errors.is_empty() { String::new() } else { format!("（{} 个警告）", mirror_errors.len()) })
        } else {
            String::new()
        }
    );
    let log = NewLog {
        pair_id: format!("vault:{}", root.id),
        pair_name: format!("逻辑库物化 · {}", root.name),
        started_at: started,
        finished_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
        status: status.into(),
        counts,
        trigger: "materialize".into(),
        message: message.clone(),
    };
    db.insert_log(&log)?;

    Ok(MaterializeResult {
        applied_ops: applied,
        failed_ops: failed as usize,
        steps_done: done,
        versioned,
        errors,
        canceled: false,
        message,
        mirror_enabled,
        mirror_steps_done: mirror_done,
        mirror_errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::vault::import_vault;
    use crate::storage::vault_ops;

    struct Fx {
        dir: PathBuf,
        src: PathBuf,
    }

    fn fixture(tag: &str) -> (Fx, Db, String) {
        let dir = std::env::temp_dir().join(format!("vinesync_mat_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("state.db")).unwrap();
        let src = dir.join("data");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), b"AAAA").unwrap();
        std::fs::write(src.join("sub").join("b.txt"), b"BBBBBB").unwrap();
        let rid = import_vault(db.connection(), "T", &src, "V", &[], &[])
            .unwrap()
            .root_id;
        (
            Fx {
                dir: dir.clone(),
                src,
            },
            db,
            rid,
        )
    }

    fn find_rel(conn: &rusqlite::Connection, rid: &str, rel: &str) -> String {
        conn.query_row(
            "SELECT id FROM vault_nodes WHERE root_id = ?1 AND primary_rel = ?2 AND status = 'inLibrary'",
            rusqlite::params![rid, rel],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn run(fx: &Fx, cfg: &Config) -> MaterializeResult {
        let cancel = AtomicBool::new(false);
        execute(&fx.dir.join("state.db"), cfg, &cancel, |_, _, _| {}).unwrap()
    }

    #[test]
    fn rename_then_materialize_moves_physical_file() {
        let (fx, db, rid) = fixture("rename");
        let id = find_rel(db.connection(), &rid, "sub/b.txt");
        vault_ops::rename_node(db.connection(), &id, "c.txt").unwrap();
        drop(db);

        let r = run(&fx, &Config::default());
        assert_eq!(r.applied_ops, 1);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(fx.src.join("sub").join("c.txt").is_file());
        assert!(!fx.src.join("sub").join("b.txt").exists());
        assert_eq!(std::fs::read(fx.src.join("sub").join("c.txt")).unwrap(), b"BBBBBB");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn copy_then_materialize_duplicates_file() {
        let (fx, db, rid) = fixture("copy");
        let id = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::copy_node(db.connection(), &id, None, Some("a_copy.txt")).unwrap();
        drop(db);

        let r = run(&fx, &Config::default());
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert!(fx.src.join("a_copy.txt").is_file());
        assert_eq!(std::fs::read(fx.src.join("a.txt")).unwrap(), b"AAAA");
        assert_eq!(std::fs::read(fx.src.join("a_copy.txt")).unwrap(), b"AAAA");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn delete_then_materialize_uses_version_backup() {
        let (fx, db, rid) = fixture("delete");
        let cfg = Config::default();
        assert!(cfg.version_on_delete);
        let id = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::delete_node(db.connection(), &id).unwrap();
        drop(db);

        let r = run(&fx, &cfg);
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.versioned, 1);
        assert!(!fx.src.join("a.txt").exists());
        let backed: Vec<_> = std::fs::read_dir(fx.src.join("版本备份"))
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(backed.len(), 1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn preview_reports_pending_plan() {
        let (fx, db, rid) = fixture("preview");
        let id = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::copy_node(db.connection(), &id, None, None).unwrap();
        drop(db);

        let plan = preview(&fx.dir.join("state.db")).unwrap();
        assert_eq!(plan.totals.ops, 1);
        assert_eq!(plan.totals.copies, 1);
        assert_eq!(plan.steps.len(), 1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    /// 直接配置镜像落点（绕过注册校验，专注测重放行为）
    fn set_mirror(fx: &Fx, rid: &str, mirror_dir: &Path) {
        let db = Db::open(&fx.dir.join("state.db")).unwrap();
        db.connection()
            .execute(
                "UPDATE vault_roots SET mirror_volume_id = 'M', mirror_root_path = ?1 WHERE id = ?2",
                rusqlite::params![mirror_dir.to_string_lossy().to_string(), rid],
            )
            .unwrap();
    }

    #[test]
    fn mirror_replay_copy_to_second_root() {
        let (fx, db, rid) = fixture("mirror_copy");
        let mirror = fx.dir.join("mirror");
        std::fs::create_dir_all(&mirror).unwrap();
        std::fs::write(mirror.join("a.txt"), b"AAAA").unwrap(); // 镜像已有源文件
        set_mirror(&fx, &rid, &mirror);
        let id = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::copy_node(db.connection(), &id, None, Some("a_copy.txt")).unwrap();
        drop(db);

        let r = run(&fx, &Config::default());
        assert!(r.errors.is_empty(), "primary: {:?}", r.errors);
        assert!(r.mirror_enabled);
        assert_eq!(r.mirror_steps_done, 1);
        assert!(r.mirror_errors.is_empty(), "mirror: {:?}", r.mirror_errors);
        assert!(fx.src.join("a_copy.txt").is_file());
        assert!(mirror.join("a_copy.txt").is_file(), "镜像应有副本");
        assert_eq!(std::fs::read(mirror.join("a_copy.txt")).unwrap(), b"AAAA");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn mirror_replay_rename_and_delete() {
        let (fx, db, rid) = fixture("mirror_rename");
        let mirror = fx.dir.join("mirror");
        std::fs::create_dir_all(mirror.join("sub")).unwrap();
        std::fs::write(mirror.join("a.txt"), b"AAAA").unwrap();
        std::fs::write(mirror.join("sub").join("b.txt"), b"BBBBBB").unwrap();
        set_mirror(&fx, &rid, &mirror);
        let id = find_rel(db.connection(), &rid, "sub/b.txt");
        vault_ops::rename_node(db.connection(), &id, "c.txt").unwrap();
        let a = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::delete_node(db.connection(), &a).unwrap();
        drop(db);

        let r = run(&fx, &Config::default());
        assert!(r.errors.is_empty(), "primary: {:?}", r.errors);
        assert!(r.mirror_errors.is_empty(), "mirror: {:?}", r.mirror_errors);
        assert_eq!(r.mirror_steps_done, 2);
        assert!(mirror.join("sub").join("c.txt").is_file());
        assert!(!mirror.join("sub").join("b.txt").exists());
        assert!(!mirror.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn mirror_offline_only_warns_primary_still_applied() {
        let (fx, db, rid) = fixture("mirror_offline");
        let missing = fx.dir.join("no_such_mirror");
        set_mirror(&fx, &rid, &missing);
        let id = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::copy_node(db.connection(), &id, None, None).unwrap();
        drop(db);

        let r = run(&fx, &Config::default());
        assert!(r.errors.is_empty());
        assert_eq!(r.applied_ops, 1, "主卷成功即标记 applied");
        assert_eq!(r.mirror_steps_done, 0);
        assert!(!r.mirror_errors.is_empty(), "镜像不可达应有警告");
        assert!(fx.src.join("a.txt (2).txt").is_file() || fx.src.join("a (2).txt").is_file());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn mirror_missing_source_is_tolerated() {
        let (fx, db, rid) = fixture("mirror_lag");
        let mirror = fx.dir.join("mirror");
        std::fs::create_dir_all(&mirror).unwrap();
        set_mirror(&fx, &rid, &mirror);
        // 镜像上没有任何源文件，重放 copy/rename 应容错跳过而非失败
        let id = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::copy_node(db.connection(), &id, None, None).unwrap();
        drop(db);

        let r = run(&fx, &Config::default());
        assert!(r.errors.is_empty());
        assert!(r.mirror_errors.is_empty(), "缺源是容错跳过，不算错误");
        assert_eq!(r.applied_ops, 1);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn cancel_stops_before_any_step() {
        let (fx, db, rid) = fixture("cancel");
        let id = find_rel(db.connection(), &rid, "a.txt");
        vault_ops::copy_node(db.connection(), &id, None, None).unwrap();
        drop(db);

        let cancel = AtomicBool::new(false);
        cancel.store(true, Ordering::SeqCst);
        let r = execute(
            &fx.dir.join("state.db"),
            &Config::default(),
            &cancel,
            |_, _, _| {},
        )
        .unwrap();
        assert!(r.canceled);
        assert_eq!(r.steps_done, 0);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}
