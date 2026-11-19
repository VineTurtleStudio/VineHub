use super::copy::clear_readonly;
use super::systemtime_to_ns;
use super::E;
use chrono::{Duration, Local};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const VERSION_DIR: &str = "版本备份";

/// 将目标端文件移动到版本备份目录，返回其相对路径
/// 目录结构：`<dest>/版本备份/<相对子路径>/<文件名>_<时间戳>.<扩展名>`
/// `ts_fmt` 为 chrono 格式串（配置 `versionTimestampFormat`），结果会剔除
/// 文件名非法字符；移动后将修改时间更新为当前时间（便于按天数清理）；
/// `max_count > 0` 时按份数上限裁剪该文件的历史版本（按 mtime 取最旧）。
pub fn move_to_version(dest_root: &Path, dst_rel: &str, max_count: u32, ts_fmt: &str) -> E<String> {
    let src = dest_root.join(dst_rel);
    if !src.exists() {
        return Err(crate::msg!("待备份文件不存在: {dst_rel}", "File to back up not found: {dst_rel}"));
    }

    let rel_path = Path::new(dst_rel);
    let file_name = rel_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| crate::msg!("无效路径: {dst_rel}", "Invalid path: {dst_rel}"))?;
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let ext = Path::new(file_name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();

    let ts = version_timestamp(ts_fmt);
    let mut ver_rel = PathBuf::from(VERSION_DIR);
    if let Some(parent) = rel_path.parent() {
        if !parent.as_os_str().is_empty() {
            ver_rel.push(parent);
        }
    }

    let mut candidate = ver_rel.join(format!("{stem}_{ts}{ext}"));
    let mut n = 1u32;
    while dest_root.join(&candidate).exists() && n < 10_000 {
        candidate = ver_rel.join(format!("{stem}_{ts}_{n}{ext}"));
        n += 1;
    }

    let target = dest_root.join(&candidate);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            crate::msg!(
                "创建版本目录失败 {}: {e}",
                "Failed to create version directory {}: {e}",
                parent.display()
            )
        })?;
    }

    if let Err(e) = std::fs::rename(&src, &target) {
        clear_readonly(&src);
        std::fs::rename(&src, &target).map_err(|e2| {
            crate::msg!(
                "移入版本备份失败 {}: {e} / {e2}",
                "Failed to move to version backup {}: {e} / {e2}",
                src.display()
            )
        })?;
    }

    // 以备份时间作为版本文件的修改时间（便于按天清理）。
    // 只读文件先清除只读属性，否则打开写入会失败 → mtime 保留源文件旧时间，
    // 会被按天清理误删刚备份的历史
    clear_readonly(&target);
    if let Ok(f) = std::fs::File::options().write(true).open(&target) {
        let now_ns = systemtime_to_ns(std::time::SystemTime::now());
        let _ = f.set_modified(super::ns_to_systemtime(now_ns));
    }

    // 按份数上限裁剪该文件的历史版本
    if max_count > 0 {
        if let Some(ver_dir) = target.parent() {
            enforce_max_count(ver_dir, stem, &ext, max_count);
        }
    }

    Ok(candidate.to_string_lossy().replace('/', "\\"))
}

/// 按配置格式生成时间戳并剔除文件名非法字符；结果为空时退回默认格式
pub(crate) fn version_timestamp(fmt: &str) -> String {
    let raw = Local::now().format(fmt).to_string();
    let clean: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32
            {
                '-'
            } else {
                c
            }
        })
        .collect();
    let trimmed = clean.trim_matches(|c: char| c == '-' || c == '.' || c == ' ');
    if trimmed.is_empty() {
        Local::now().format("%Y-%m-%d_%H-%M-%S").to_string()
    } else {
        clean
    }
}

/// 保留同一原文件最近 `max_count` 份历史版本，删除更旧的。
/// 以文件修改时间排序（备份时已写入备份时刻），mtime 相同时按名字
/// 字典序兜底；时间戳格式可自定义，因此不再依赖名字顺序。
fn enforce_max_count(ver_dir: &Path, stem: &str, ext: &str, max_count: u32) {
    let prefix = format!("{stem}_");
    let mut versions: Vec<(String, i64)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(ver_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !entry.path().is_file() {
                continue;
            }
            let Some(rest) = name.strip_prefix(prefix.as_str()) else { continue };
            if !rest.ends_with(ext) || rest.len() <= ext.len() {
                continue;
            }
            let stamp = &rest[..rest.len() - ext.len()];
            // 时间戳以数字开头，借此排除 `report_v2_…` 这类撞前缀的其他文件
            if stamp.starts_with(|c: char| c.is_ascii_digit()) {
                let mtime = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .map(super::systemtime_to_ns)
                    .unwrap_or(0);
                versions.push((name, mtime));
            }
        }
    }
    if versions.len() as u32 <= max_count {
        return;
    }
    versions.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    for (name, _) in versions.iter().take(versions.len() - max_count as usize) {
        let _ = std::fs::remove_file(ver_dir.join(name));
    }
}

/// 清理版本备份中超过 `keep_days` 天的文件，返回删除数量；同时清理空目录
pub fn cleanup(dest_root: &Path, keep_days: u32) -> E<u32> {
    let dest_root = crate::core::to_long_path(dest_root);
    let dest_root = dest_root.as_path();
    let vroot = dest_root.join(VERSION_DIR);
    if !vroot.exists() {
        return Ok(0);
    }

    let cutoff = Local::now() - Duration::days(keep_days as i64);
    let cutoff_ns = cutoff.timestamp_nanos_opt().unwrap_or(i64::MAX);
    let mut removed = 0u32;

    for entry in WalkDir::new(&vroot).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let mtime_ns = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .map(super::systemtime_to_ns)
            .unwrap_or(0);
        if mtime_ns < cutoff_ns
            && std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
    }

    prune_empty_dirs(&vroot);
    Ok(removed)
}

/// 递归删除空目录（含根目录自身，若为空）
fn prune_empty_dirs(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                prune_empty_dirs(&p);
            }
        }
    }
    let empty = std::fs::read_dir(dir).map(|mut rd| rd.next().is_none()).unwrap_or(false);
    if empty {
        let _ = std::fs::remove_dir(dir);
    }
}

// ---------------------------------------------------------------------------
// 版本备份浏览与还原（P4 收尾：版本恢复 UI）
// ---------------------------------------------------------------------------

/// 版本备份中的一份历史版本
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionFileInfo {
    /// 版本文件绝对路径
    pub version_path: String,
    /// 相对目标根的版本文件路径（`版本备份\<子路径>\<名>_<时间戳>.<扩展名>`）
    pub ver_rel: String,
    /// 还原后的原始相对路径（目标根下）
    pub original_rel: String,
    /// 时间戳字符串（文件名内嵌，格式随配置）
    pub stamp: String,
    pub size: u64,
    /// 版本文件修改时间（Unix 秒；即备份时刻）
    pub mtime_unix: i64,
}

/// 解析版本文件名 `<stem>_<时间戳>[.<扩展名>]` → (stem, 时间戳)。
///
/// 时间戳格式可配置且可能含下划线（默认 `%Y-%m-%d_%H-%M-%S`），因此不能简单按
/// 最后一个下划线切分。策略：按时间戳格式渲染出的形状掩码从右往左尝试每个
/// `_` 切分点；都失败时退回「最后一个下划线」，且时间戳必须以数字开头
/// （排除 `report_v2_旧文件` 这类撞名）。
pub fn parse_version_name(name: &str, ts_fmt: &str) -> Option<(String, String)> {
    fn shape_mask(s: &str) -> String {
        s.chars()
            .map(|c| if c.is_ascii_digit() { 'D' } else { c })
            .collect()
    }
    // 掩码：把「当前时刻按该格式渲染」的数字位泛化成 D；
    // 掩码为空（格式渲染不出内容）时直接放弃形状匹配
    let mask = shape_mask(&version_timestamp(ts_fmt));
    let has_mask = mask.contains('D');

    // 先剥扩展名（`<stem>_<ts>.<ext>` 中的 <ext> 与时间戳形状无关）
    let path = Path::new(name);
    let body = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);

    let mut fallback: Option<(String, String)> = None;
    for (idx, ch) in body.char_indices() {
        if ch != '_' || idx == 0 || idx + 1 >= body.len() {
            continue;
        }
        let stem = body[..idx].to_string();
        let tail = body[idx + 1..].to_string();
        // 兜底候选：最后一个下划线，且尾巴以数字开头
        if !tail.contains('_') && tail.starts_with(|c: char| c.is_ascii_digit()) {
            fallback = Some((stem.clone(), tail.clone()));
        }
        // 形状匹配：同长度，数字位对数字位，字面位完全一致
        if has_mask && tail.len() == mask.len() && shape_mask(&tail) == mask {
            return Some((stem, tail));
        }
    }
    fallback
}

/// 还原后的原始相对路径：`版本备份\<子路径>\<stem>_<ts>.<ext>` → `<子路径>\<stem>.<ext>`
fn original_rel_of(ver_rel: &str, ts_fmt: &str) -> E<String> {
    let norm = ver_rel.replace('/', "\\");
    let prefix = format!("{VERSION_DIR}\\");
    let rest = norm
        .strip_prefix(&prefix)
        .ok_or_else(|| crate::msg!("不是版本备份路径: {ver_rel}", "Not a version path: {ver_rel}"))?;

    let file = rest
        .rsplit('\\')
        .next()
        .filter(|f| !f.is_empty())
        .ok_or_else(|| crate::msg!("无效路径: {ver_rel}", "Invalid path: {ver_rel}"))?;
    let (stem, _ts) = parse_version_name(file, ts_fmt).ok_or_else(|| {
        crate::msg!(
            "无法从文件名解析时间戳: {file}",
            "Cannot parse timestamp from filename: {file}"
        )
    })?;
    let ext = Path::new(file)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    let dir = &rest[..rest.len() - file.len()];
    let mut orig = String::new();
    if !dir.is_empty() {
        orig.push_str(dir.trim_end_matches('\\'));
        orig.push('\\');
    }
    orig.push_str(&stem);
    orig.push_str(&ext);
    Ok(orig)
}

/// 列出目标根下的全部版本备份（最多 `limit` 条，按备份时间倒序）
pub fn list_versions(dest_root: &Path, ts_fmt: &str, limit: usize) -> E<Vec<VersionFileInfo>> {
    let dest_root = crate::core::to_long_path(dest_root);
    let vroot = dest_root.join(VERSION_DIR);
    if !vroot.exists() {
        return Ok(Vec::new());
    }

    let mut out: Vec<VersionFileInfo> = Vec::new();
    for entry in WalkDir::new(&vroot).follow_links(false).into_iter().filter_map(|e| e.ok()) {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let ver_rel = match path.strip_prefix(&dest_root) {
            Ok(rel) => rel.to_string_lossy().replace('/', "\\"),
            Err(_) => continue,
        };
        let file = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let Some((stem, stamp)) = parse_version_name(&file, ts_fmt) else {
            continue; // 撞名的非版本文件（如用户自放的说明）跳过
        };
        let ext = Path::new(&file)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        let dir_rel = ver_rel
            .trim_start_matches(&format!("{VERSION_DIR}\\"))
            .rsplit_once('\\')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        let mut orig = String::new();
        if !dir_rel.is_empty() {
            orig.push_str(&dir_rel);
            orig.push('\\');
        }
        orig.push_str(&stem);
        orig.push_str(&ext);
        let meta = entry.metadata().ok();
        out.push(VersionFileInfo {
            version_path: path.to_string_lossy().replace('/', "\\"),
            ver_rel: ver_rel.clone(),
            original_rel: orig,
            stamp,
            size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
            mtime_unix: meta
                .and_then(|m| m.modified().ok())
                .map(super::systemtime_to_ns)
                .unwrap_or(0)
                / 1_000_000_000,
        });
        if out.len() >= limit {
            break;
        }
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.mtime_unix));
    Ok(out)
}

/// 把一份版本备份还原到原始路径。
///
/// - 始终还原到目标根（撤销删除 / 恢复被覆盖的副本）
/// - `to_source` = true 时同时还原到源根（真正找回数据；下次同步按源为准传播）
///
/// 目标已存在时覆盖。返回原始相对路径。
pub fn restore_version(
    dest_root: &Path,
    source_root: Option<&Path>,
    ver_rel: &str,
    to_source: bool,
    ts_fmt: &str,
) -> E<String> {
    if ver_rel.contains("..") {
        return Err(crate::msg!("路径不合法（含 ..）", "Invalid path (contains '..')"));
    }
    let dest_root = crate::core::to_long_path(dest_root);
    let ver_file = dest_root.join(ver_rel.replace('/', "\\"));
    if !ver_file.is_file() {
        return Err(crate::msg!(
            "版本文件不存在: {ver_rel}",
            "Version file not found: {ver_rel}"
        ));
    }
    let orig = original_rel_of(ver_rel, ts_fmt)?;

    let restore_to = |root: &Path| -> E<()> {
        let root = crate::core::to_long_path(root);
        let target = root.join(&orig);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                crate::msg!("创建目录失败 {}: {e}", "Failed to create directory {}: {e}", parent.display())
            })?;
        }
        let _ = std::fs::remove_file(&target);
        std::fs::copy(&ver_file, &target).map_err(|e| {
            crate::msg!(
                "还原失败 {}: {e}",
                "Failed to restore {}: {e}",
                target.display()
            )
        })?;
        Ok(())
    };

    restore_to(&dest_root)?;
    if to_source {
        let Some(src) = source_root else {
            return Err(crate::msg!("缺少源目录配置", "Missing source directory"));
        };
        restore_to(src)?;
    }
    Ok(orig)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, data: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    #[test]
    fn parse_version_name_handles_default_and_custom_formats() {
        // 默认格式（时间戳自身含下划线）
        let (stem, ts) = parse_version_name("年终总结_2026-10-08_21-30-00.docx", "%Y-%m-%d_%H-%M-%S").unwrap();
        assert_eq!(stem, "年终总结");
        assert_eq!(ts, "2026-10-08_21-30-00");

        // 自定义无下划线格式
        let (stem, ts) = parse_version_name("a_20261008.zip", "%Y%m%d").unwrap();
        assert_eq!(stem, "a");
        assert_eq!(ts, "20261008");

        // 数字开头撞名兜底（形状不匹配当前格式时退回最后一个下划线）
        let (stem, ts) = parse_version_name("report_v2_20261008.txt", "%Y%m%d").unwrap();
        assert_eq!(stem, "report_v2");
        assert_eq!(ts, "20261008");

        // 无数字尾巴的普通文件不误判
        assert!(parse_version_name("说明_v2.txt", "%Y%m%d").is_none());
        assert!(parse_version_name("plainfile.txt", "%Y%m%d").is_none());
    }

    #[test]
    fn list_and_restore_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        let src = tmp.path().join("src");
        let fmt = "%Y-%m-%d_%H-%M-%S";

        // 两个版本 + 一个撞名的普通文件
        write_file(
            &dest.join("版本备份\\报告\\报告_2026-10-08_21-30-00.docx"),
            b"old v1",
        );
        write_file(
            &dest.join("版本备份\\报告\\报告_2026-10-09_08-00-00.docx"),
            b"old v2",
        );
        write_file(&dest.join("版本备份\\说明_v2.txt"), b"not a version");

        let list = list_versions(&dest, fmt, 100).unwrap();
        assert_eq!(list.len(), 2, "撞名文件不应进入版本列表: {list:?}");
        let v = list
            .iter()
            .find(|v| v.stamp == "2026-10-08_21-30-00")
            .unwrap();
        assert_eq!(v.original_rel, "报告\\报告.docx");
        assert_eq!(v.size, 6);

        // 还原到目标 + 源（源上原始文件不存在）
        let orig = restore_version(&dest, Some(&src), &v.ver_rel, true, fmt).unwrap();
        assert_eq!(orig, "报告\\报告.docx");
        assert_eq!(std::fs::read(dest.join(&orig)).unwrap(), b"old v1");
        assert_eq!(std::fs::read(src.join(&orig)).unwrap(), b"old v1");

        // 只还原到目标
        let v2 = list.iter().find(|v| v.stamp == "2026-10-09_08-00-00").unwrap();
        let orig2 = restore_version(&dest, Some(&src), &v2.ver_rel, false, fmt).unwrap();
        assert_eq!(orig2, "报告\\报告.docx");
        assert_eq!(std::fs::read(dest.join(&orig2)).unwrap(), b"old v2");
        // 源未被第二次还原触碰
        assert_eq!(std::fs::read(src.join(&orig2)).unwrap(), b"old v1");
    }

    #[test]
    fn restore_rejects_escape_and_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        let fmt = "%Y%m%d";

        assert!(restore_version(&dest, None, "..\\evil", false, fmt).is_err());
        assert!(restore_version(&dest, None, "版本备份\\a_1.docx", false, fmt).is_err());
        // 非 版本备份 前缀被拒
        assert!(restore_version(&dest, None, "其他\\a_1.docx", false, fmt).is_err());
    }
}
