//! 镜像全量初始化（P8）：把主落点现有内容整体复制到已配置的镜像落点。
//!
//! 与 P7 的差异：P7 只重放「本次物化变更」，首次接入镜像时需要先把主落点
//! 已有内容补齐。本模块做一次性（可安全重复）的全量播种：
//! - **只读主落点、只写镜像目录**，绝不改主卷任何字节；
//! - 使用库根登记的 include/exclude 过滤器，与建库/对账保持同一范围；
//! - size + mtime（含 `mtimeToleranceMs` 容差）一致即跳过，重复运行只补差异；
//! - 单个文件复制失败记入错误并继续其余文件，最后汇总（与物化的「失败即停」不同）；
//! - 镜像目录与主落点互相包含时拒绝，避免把镜像自身扫进去造成无限递归；
//! - 目标已存在且内容不同时，按 `versionOnReplace` 把旧文件移入镜像侧版本备份。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use serde::Serialize;

use super::copy::{probe_writable, safe_copy_checked};
use super::filter::Filter;
use super::materialize::{phys_path, vacate_target};
use super::scan::scan_with_progress;
use crate::model::{Config, Counts};
use crate::storage::db::{Db, NewLog};
use crate::storage::vault::{list_roots, probe_volume, VaultRootInfo};

/// 镜像初始化结果
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorSeedResult {
    pub root_id: String,
    pub root_name: String,
    pub files_scanned: usize,
    pub files_copied: usize,
    pub files_skipped: usize,
    pub bytes_copied: u64,
    pub versioned: usize,
    /// 主落点扫描时因权限等原因跳过的路径数（只读诊断，不影响结果）
    pub scan_skipped: usize,
    pub errors: Vec<String>,
    pub canceled: bool,
    pub message: String,
}

fn split_patterns(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// 校验前置条件并解析出两个落点与过滤器。
/// 保持数据库连接的生命周期由调用方持有，写日志时复用同一连接。
fn resolve(
    db: Db,
    root_id: &str,
) -> Result<(Db, VaultRootInfo, PathBuf, PathBuf, Filter), String> {
    let root = list_roots(db.connection())?
        .into_iter()
        .find(|r| r.id == root_id.trim())
        .ok_or_else(|| format!("库根不存在: {root_id}"))?;
    if root.mirror_volume_id.is_empty() || root.mirror_root_path.is_empty() {
        return Err("该库根尚未配置镜像落点，请先在上方保存镜像设置".into());
    }
    let primary = Path::new(&root.root_path).to_path_buf();
    if !primary.is_dir() {
        return Err(format!("主落点不存在或不是目录: {}", root.root_path));
    }
    let mirror = Path::new(&root.mirror_root_path).to_path_buf();
    if !mirror.is_dir() {
        return Err(format!("镜像目录不存在或不是目录: {}", root.mirror_root_path));
    }

    // 互相包含检查：镜像位于主落点内会把自身反复复制；主落点位于镜像内语义颠倒。
    let primary_c = std::fs::canonicalize(&primary).unwrap_or_else(|_| primary.clone());
    let mirror_c = std::fs::canonicalize(&mirror).unwrap_or_else(|_| mirror.clone());
    if mirror_c.starts_with(&primary_c) {
        return Err("镜像目录位于主落点内部，请把镜像放到独立目录".into());
    }
    if primary_c.starts_with(&mirror_c) {
        return Err("主落点位于镜像目录内部，无法安全初始化".into());
    }

    // 必须是「目录存在 + 卷在线 + 卷序列号与配置一致」三重校验，
    // 防止盘符漂移/目录换卷后把数据写到错误的盘上。
    let probe = probe_volume(&root.mirror_root_path)?;
    if !probe.available {
        return Err(format!("镜像卷当前不可达: {}", root.mirror_root_path));
    }
    if probe.serial != root.mirror_volume_id {
        return Err(format!(
            "镜像目录所属卷 ({}) 与已配置镜像卷 ({}) 不一致，请重新配置镜像",
            probe.serial, root.mirror_volume_id
        ));
    }

    let (include_pat, exclude_pat): (String, String) = db
        .connection()
        .query_row(
            "SELECT include_pat, exclude_pat FROM vault_roots WHERE id = ?1",
            rusqlite::params![root.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| format!("读取库过滤器失败: {e}"))?;
    let filter = Filter::new(
        &split_patterns(&include_pat),
        &split_patterns(&exclude_pat),
    )?;
    Ok((db, root, primary, mirror, filter))
}

/// 判断镜像上的目标文件是否已是期望版本：大小相同且 mtime 在容差内。
/// 回写 mtime 由 `safe_copy_checked` 保证，因此该判据足以支撑幂等重跑。
fn already_current(dst: &Path, expected_size: u64, expected_ns: i64, tolerance_ms: i64) -> bool {
    let Ok(md) = std::fs::metadata(dst) else { return false };
    if !md.is_file() || md.len() != expected_size {
        return false;
    }
    let Ok(actual) = md.modified() else { return false };
    let expected: SystemTime = super::ns_to_systemtime(expected_ns);
    let diff = actual
        .duration_since(expected)
        .unwrap_or_else(|e| e.duration());
    diff.as_nanos() as i64 <= tolerance_ms.max(0).saturating_mul(1_000_000)
}

/// 执行镜像全量初始化。
/// `db_path` 自行开连接，不占用 GUI 的 AppCtx 数据库锁。
/// `progress(done, total, label)` 在复制阶段每文件回调一次。
pub fn execute(
    db_path: &Path,
    config: &Config,
    root_id: &str,
    cancel: &AtomicBool,
    progress: impl Fn(usize, usize, &str),
) -> Result<MirrorSeedResult, String> {
    let started = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
    let (db, root, primary, mirror, filter) = resolve(Db::open(db_path)?, root_id)?;

    // 预检可写性，避免扫完几万文件才在第一个文件上报「拒绝访问」。
    probe_writable(&mirror)?;

    progress(0, 1, "正在扫描主落点…");
    let scan = scan_with_progress(&primary, &filter, false, |_| {})?;
    let files: Vec<_> = scan.files.into_iter().collect();
    let total = files.len();

    let mut result = MirrorSeedResult {
        root_id: root.id.clone(),
        root_name: root.name.clone(),
        files_scanned: total,
        files_copied: 0,
        files_skipped: 0,
        bytes_copied: 0,
        versioned: 0,
        scan_skipped: scan.skipped.len(),
        errors: Vec::new(),
        canceled: false,
        message: String::new(),
    };
    progress(0, total.max(1), "准备复制到镜像…");

    for (idx, (rel_win, meta)) in files.iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            result.canceled = true;
            break;
        }
        let rel = rel_win.replace('\\', "/");
        progress(idx, total.max(1), &format!("镜像 {rel}"));

        let (src, dst) = match (phys_path(&primary, &rel), phys_path(&mirror, &rel)) {
            (Ok(s), Ok(d)) => (s, d),
            (Err(e), _) | (_, Err(e)) => {
                result.errors.push(format!("{rel}: {e}"));
                continue;
            }
        };
        if !src.is_file() {
            result.errors.push(format!("{rel}: 主落点源文件不存在或不是文件"));
            continue;
        }
        if already_current(&dst, meta.size, meta.mtime_ns, config.mtime_tolerance_ms) {
            result.files_skipped += 1;
            continue;
        }
        if dst.exists() && !dst.is_file() {
            result.errors.push(format!("{rel}: 镜像目标被非文件占用，请手工处理"));
            continue;
        }

        // 先完成校验、再移走旧文件（失败时目标保持原样），避免留下失败窗口。
        let mut hook_versioned = 0usize;
        let hook = || vacate_target(&mirror, &rel, config, false, &mut hook_versioned);
        match safe_copy_checked(&src, &dst, meta.mtime_ns, hook) {
            Ok(()) => {
                result.files_copied += 1;
                result.bytes_copied += meta.size;
                result.versioned += hook_versioned;
            }
            Err(e) => result.errors.push(format!("{rel}: {e}")),
        }
    }

    if !result.canceled {
        progress(total, total.max(1), "镜像初始化完成");
    }

    let status = if result.canceled {
        "canceled"
    } else if result.errors.is_empty() {
        "ok"
    } else {
        "partial"
    };
    result.message = format!(
        "镜像初始化{}：扫描 {} 个文件，复制 {} 个，跳过 {} 个（已是最新），版本备份 {} 个{}{}",
        if result.canceled { "取消" } else { "完成" },
        result.files_scanned,
        result.files_copied,
        result.files_skipped,
        result.versioned,
        if result.errors.is_empty() {
            String::new()
        } else {
            format!("，{} 个失败", result.errors.len())
        },
        if result.scan_skipped == 0 {
            String::new()
        } else {
            format!("，跳过 {} 个不可访问路径", result.scan_skipped)
        },
    );
    let counts = Counts {
        added: result.files_copied as i64,
        updated: 0,
        deleted: 0,
        versioned: result.versioned as i64,
        skipped: result.files_skipped as i64,
        failed: result.errors.len() as i64,
    };
    db.insert_log(&NewLog {
        pair_id: format!("vault:{}", root.id),
        pair_name: format!("逻辑库镜像初始化 · {}", root.name),
        started_at: started,
        finished_at: chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
        status: status.into(),
        counts,
        trigger: "mirror_seed".into(),
        message: result.message.clone(),
    })?;

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::vault::import_vault;

    struct Fx {
        dir: PathBuf,
        primary: PathBuf,
        mirror: PathBuf,
    }

    /// 建库后直接写镜像列（绕过卷注册校验，专注测复制行为）
    fn fixture(tag: &str) -> (Fx, Db, String) {
        let dir = std::env::temp_dir().join(format!("vinesync_seed_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("state.db")).unwrap();
        let primary = dir.join("primary");
        let mirror = dir.join("mirror");
        std::fs::create_dir_all(primary.join("sub")).unwrap();
        std::fs::create_dir_all(&mirror).unwrap();
        std::fs::write(primary.join("a.txt"), b"AAAA").unwrap();
        std::fs::write(primary.join("sub").join("b.txt"), b"BBBBBB").unwrap();
        let rid = import_vault(db.connection(), "T", &primary, "P", &[], &[]).unwrap().root_id;
        let serial = probe_volume(mirror.to_str().unwrap()).unwrap().serial;
        db.connection()
            .execute(
                "UPDATE vault_roots SET mirror_volume_id = ?1, mirror_root_path = ?2 WHERE id = ?3",
                rusqlite::params![serial, mirror.to_string_lossy().to_string(), rid],
            )
            .unwrap();
        (Fx { dir, primary, mirror }, db, rid)
    }

    fn run(fx: &Fx, rid: &str, cfg: &Config, cancel: &AtomicBool) -> MirrorSeedResult {
        execute(
            &fx.dir.join("state.db"),
            cfg,
            rid,
            cancel,
            |_, _, _| {},
        )
        .unwrap()
    }

    #[test]
    fn seeds_whole_tree_to_mirror() {
        let (fx, _db, rid) = fixture("basic");
        let r = run(&fx, &rid, &Config::default(), &AtomicBool::new(false));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.files_copied, 2);
        assert!(fx.mirror.join("a.txt").is_file());
        assert_eq!(
            std::fs::read(fx.mirror.join("sub").join("b.txt")).unwrap(),
            b"BBBBBB"
        );
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn rerun_skips_current_files() {
        let (fx, _db, rid) = fixture("rerun");
        let cfg = Config::default();
        let first = run(&fx, &rid, &cfg, &AtomicBool::new(false));
        assert_eq!(first.files_copied, 2);
        let second = run(&fx, &rid, &cfg, &AtomicBool::new(false));
        assert_eq!(second.files_copied, 0);
        assert_eq!(second.files_skipped, 2);
        assert!(second.errors.is_empty(), "{:?}", second.errors);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn copies_only_files_changed_since_first_run() {
        let (fx, _db, rid) = fixture("delta");
        let cfg = Config::default();
        run(&fx, &rid, &cfg, &AtomicBool::new(false));
        std::fs::write(fx.primary.join("a.txt"), b"NEW-A").unwrap();
        let delta = run(&fx, &rid, &cfg, &AtomicBool::new(false));
        assert_eq!(delta.files_copied, 1);
        assert_eq!(delta.files_skipped, 1);
        assert_eq!(std::fs::read(fx.mirror.join("a.txt")).unwrap(), b"NEW-A");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn mirror_never_touched_when_cancelled() {
        let (fx, _db, rid) = fixture("cancel");
        let cancel = AtomicBool::new(true);
        let r = run(&fx, &rid, &Config::default(), &cancel);
        assert!(r.canceled);
        assert_eq!(r.files_copied, 0);
        assert!(!fx.mirror.join("a.txt").exists());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn rejects_mirror_inside_primary() {
        let (fx, db, rid) = fixture("nested");
        db.connection()
            .execute(
                "UPDATE vault_roots SET mirror_root_path = ?1 WHERE id = ?2",
                rusqlite::params![fx.primary.join("inside").to_string_lossy().to_string(), rid],
            )
            .unwrap();
        std::fs::create_dir_all(fx.primary.join("inside")).unwrap();
        let err = execute(
            &fx.dir.join("state.db"),
            &Config::default(),
            &rid,
            &AtomicBool::new(false),
            |_, _, _| {},
        )
        .unwrap_err();
        assert!(err.contains("主落点内部"), "{err}");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn respects_mtime_tolerance() {
        let (fx, _db, rid) = fixture("tolerance");
        let mut cfg = Config::default();
        run(&fx, &rid, &cfg, &AtomicBool::new(false));

        // 把镜像副本的 mtime 往回挪 3ms：严格模式（容差 0）应重拷
        let dst = fx.mirror.join("a.txt");
        let shift = |ms: u64| {
            let md = std::fs::metadata(&dst).unwrap();
            let earlier = md.modified().unwrap() - std::time::Duration::from_millis(ms);
            std::fs::File::options()
                .write(true)
                .open(&dst)
                .unwrap()
                .set_modified(earlier)
                .unwrap();
        };
        shift(3);
        let strict = run(&fx, &rid, &cfg, &AtomicBool::new(false));
        assert_eq!(strict.files_copied, 1, "容差 0 时 3ms 偏差应重拷");

        // 容差 10ms 时应视为一致，直接跳过
        cfg.mtime_tolerance_ms = 10;
        shift(3);
        let tolerant = run(&fx, &rid, &cfg, &AtomicBool::new(false));
        assert_eq!(tolerant.files_copied, 0);
        assert_eq!(tolerant.files_skipped, 2);
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn versions_replaced_file_on_mirror() {
        let (fx, _db, rid) = fixture("versioned");
        let cfg = Config::default();
        assert!(cfg.version_on_replace, "默认应在覆盖前留档");
        run(&fx, &rid, &cfg, &AtomicBool::new(false));

        std::fs::write(fx.primary.join("a.txt"), b"NEW-A").unwrap();
        let r = run(&fx, &rid, &cfg, &AtomicBool::new(false));
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.files_copied, 1);
        assert_eq!(r.versioned, 1);
        assert_eq!(std::fs::read(fx.mirror.join("a.txt")).unwrap(), b"NEW-A");
        assert!(fx.mirror.join("版本备份").is_dir(), "镜像侧应留旧版本");
        let _ = std::fs::remove_dir_all(&fx.dir);
    }

    #[test]
    fn applies_include_filter_from_vault_root() {
        let (fx, db, rid) = fixture("filter");
        std::fs::write(fx.primary.join("skip.tmp"), b"SKIP").unwrap();
        db.connection()
            .execute(
                "UPDATE vault_roots SET exclude_pat = ?1 WHERE id = ?2",
                rusqlite::params!["*.tmp", rid],
            )
            .unwrap();
        let r = run(&fx, &rid, &Config::default(), &AtomicBool::new(false));
        assert!(r.errors.is_empty());
        assert_eq!(r.files_copied, 2);
        assert!(!fx.mirror.join("skip.tmp").exists());
        let _ = std::fs::remove_dir_all(&fx.dir);
    }
}
