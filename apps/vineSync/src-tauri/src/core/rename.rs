//! 重命名识别：只把「文件身份一致 + 内容校验一致」的源/目标路径配对为改名。
//!
//! 目标端改名是同卷原子操作，不搬动数据、不经过临时文件；任一步校验不过就
//! 不配对，回退到原有「安全复制 + 版本备份」路径，绝不冒险覆盖数据。

use super::{file_digest_cached, normalize_key, FileMeta};
use crate::model::Config;
use crate::storage::db::FileIdentity;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Rename {
    /// 目标端旧相对路径（显示用，保留原始大小写）
    pub from_rel: String,
    /// 目标端新相对路径（显示用，保留原始大小写）
    pub to_rel: String,
    /// 是否为整个目录改名
    pub is_dir: bool,
}

#[derive(Debug, Default)]
pub struct RenamePlan {
    pub renames: Vec<Rename>,
    /// 已配对的源端规范化 key（不再生成 Add）
    pub covered_src: HashSet<String>,
    /// 已配对的目标端规范化 key（不再生成 Delete/Versioned）
    pub covered_dst: HashSet<String>,
}

#[derive(Clone)]
struct Candidate {
    old_key: String,
    new_key: String,
    old_rel: String,
    new_rel: String,
}

fn parent_of(key: &str) -> &str {
    key.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn under(key: &str, dir: &str) -> bool {
    dir.is_empty() || key == dir || key.starts_with(&format!("{dir}/"))
}

fn suffix_of<'a>(key: &'a str, dir: &str) -> &'a str {
    if dir.is_empty() {
        key
    } else {
        &key[dir.len() + 1..]
    }
}

/// 稳定错峰桶：未校验过的文件按 key 分散到 0..days-1 天，
/// 避免首次启用轮换时同一轮全部到期。
pub fn rotation_bucket(key: &str, days: u32) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.as_bytes() {
        h = (h ^ (*b as u64)).wrapping_mul(0x100000001b3);
    }
    h % days.max(1) as u64
}

/// 找出可安全改名的文件对。
///
/// 严格条件（缺一不可）：
/// 1. 源端当前文件身份 == 上次成功快照里的身份（Windows FileIndex / Unix inode）；
/// 2. 目标端旧路径仍存在且大小一致；目标端新路径不存在；
/// 3. 大小一致、mtime 在容差内；
/// 4. 源端当前摘要 == 快照摘要（无摘要时与目标端旧文件摘要比对）。
#[allow(clippy::too_many_arguments)]
pub fn detect_renames(
    src_root: &Path,
    dst_root: &Path,
    src: &BTreeMap<String, FileMeta>,
    dst: &BTreeMap<String, FileMeta>,
    old: &BTreeMap<String, FileMeta>,
    old_ids: &BTreeMap<String, FileIdentity>,
    src_ids: &BTreeMap<String, u128>,
    config: &Config,
) -> RenamePlan {
    let mut plan = RenamePlan::default();
    if src_ids.is_empty() || old_ids.is_empty() {
        return plan;
    }

    let tol_ns = config.mtime_tolerance_ms.saturating_mul(1_000_000);
    let mut by_id: HashMap<u128, Vec<String>> = HashMap::new();
    for (key, ident) in old_ids {
        if let Some(id) = ident.file_id {
            by_id.entry(id).or_default().push(key.clone());
        }
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for (new_key, s) in src {
        let Some(id) = src_ids.get(new_key) else { continue };
        let Some(old_keys) = by_id.get(id) else { continue };
        for old_key in old_keys {
            if old_key == new_key || plan.covered_dst.contains(old_key) {
                continue;
            }
            let Some(om) = old.get(old_key) else { continue };
            let Some(dm) = dst.get(old_key) else { continue };
            if dst.contains_key(new_key) || s.size != om.size || s.size != dm.size {
                continue;
            }
            if (s.mtime_ns - om.mtime_ns).abs() > tol_ns {
                continue;
            }
            // 新路径的父目录若已被文件占住，改名必然失败，直接放弃配对。
            let new_key_norm = normalize_key(&s.rel);
            let new_parent = parent_of(&new_key_norm);
            if !new_parent.is_empty() && dst_root.join(new_parent).is_file() {
                continue;
            }
            let src_hash = match file_digest_cached(
                &src_root.join(&s.rel),
                s.size,
                s.mtime_ns,
            ) {
                Ok(h) => h,
                Err(_) => continue,
            };
            let content_ok = match old_ids.get(old_key).and_then(|i| i.hash) {
                Some(h) => h == src_hash,
                None => match file_digest_cached(&dst_root.join(&dm.rel), dm.size, dm.mtime_ns) {
                    Ok(h) => h == src_hash,
                    Err(_) => false,
                },
            };
            if !content_ok {
                continue;
            }
            candidates.push(Candidate {
                old_key: old_key.clone(),
                new_key: new_key.clone(),
                old_rel: dm.rel.clone(),
                new_rel: s.rel.clone(),
            });
            break;
        }
    }

    // 按 (旧父目录, 新父目录) 聚合；整棵子树都配对成功时才做一次目录改名。
    let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, c) in candidates.iter().enumerate() {
        let key = (
            parent_of(&c.old_key).to_string(),
            parent_of(&c.new_key).to_string(),
        );
        groups.entry(key).or_default().push(i);
    }

    let mut used_old: HashSet<String> = HashSet::new();
    let mut used_new: HashSet<String> = HashSet::new();
    for ((old_dir, new_dir), idxs) in groups {
        let old_subtree: Vec<&String> = dst.keys().filter(|k| under(k, &old_dir)).collect();
        let new_subtree: Vec<&String> = src.keys().filter(|k| under(k, &new_dir)).collect();
        let suffix_match = idxs.iter().all(|&i| {
            suffix_of(&candidates[i].old_key, &old_dir)
                == suffix_of(&candidates[i].new_key, &new_dir)
        });
        let target_free = new_dir.is_empty() || !dst_root.join(&new_dir).exists();
        // 旧目录必须整棵配对；新目录允许有「同批新增」的文件（目标端尚不存在），
        // 它们会走 Add，不能因为多了几个文件就把整目录改名退化成逐文件复制。
        let old_fully_paired = old_subtree
            .iter()
            .all(|k| idxs.iter().any(|&i| &candidates[i].old_key == *k));
        let new_extra_are_adds = new_subtree.iter().all(|k| {
            idxs.iter().any(|&i| &candidates[i].new_key == *k) || !dst.contains_key(*k)
        });
        let whole_tree = suffix_match && old_fully_paired && new_extra_are_adds;

        if whole_tree && target_free && !new_dir.is_empty() && !old_dir.is_empty() {
            // src/dst 的 key 是规范化小写路径，取样本文件的父目录以保留原始大小写。
            let sample = &candidates[idxs[0]];
            let parent_rel = |s: &str| {
                std::path::Path::new(s)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let from_rel = {
                let p = parent_rel(&sample.old_rel);
                if p.is_empty() { old_dir.clone() } else { p }
            };
            let to_rel = {
                let p = parent_rel(&sample.new_rel);
                if p.is_empty() { new_dir.clone() } else { p }
            };
            plan.renames.push(Rename { from_rel, to_rel, is_dir: true });
            // 只覆盖真正配对的条目：新目录里的「同批新增」文件必须保留 Add，
            // 否则会被目录改名一起吞掉，导致新文件根本没复制到目标端。
            for i in idxs {
                plan.covered_dst.insert(candidates[i].old_key.clone());
                used_old.insert(candidates[i].old_key.clone());
                plan.covered_src.insert(candidates[i].new_key.clone());
                used_new.insert(candidates[i].new_key.clone());
            }
        }
    }

    for c in candidates {
        if used_old.contains(&c.old_key) || used_new.contains(&c.new_key) {
            continue;
        }
        if dst_root.join(&c.new_key).exists() {
            continue;
        }
        plan.renames.push(Rename {
            from_rel: c.old_rel,
            to_rel: c.new_rel,
            is_dir: false,
        });
        plan.covered_dst.insert(c.old_key);
        plan.covered_src.insert(c.new_key);
    }

    // 链式/嵌套改名（A→B 且 B→C、A→B 且 B/x→B/y）会让执行顺序影响结果。
    // 宁可整批回退到「安全复制 + 版本备份」，也不冒险把内容搬到错误路径。
    if has_dependency(&plan.renames) {
        return RenamePlan::default();
    }
    plan
}

/// 组件级路径重叠：相等或互为祖先（"A" 与 "AB" 不算重叠）。
/// rel 里可能是 Windows 的 `\`，先统一成规范化 key 再比较。
fn overlapping(a: &str, b: &str) -> bool {
    let a = normalize_key(a);
    let b = normalize_key(b);
    let a = a.trim_matches('/');
    let b = b.trim_matches('/');
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

pub(crate) fn has_dependency(renames: &[Rename]) -> bool {
    for (i, a) in renames.iter().enumerate() {
        for b in renames.iter().skip(i + 1) {
            if overlapping(&a.from_rel, &b.from_rel)
                || overlapping(&a.from_rel, &b.to_rel)
                || overlapping(&a.to_rel, &b.from_rel)
                || overlapping(&a.to_rel, &b.to_rel)
            {
                return true;
            }
        }
    }
    false
}

/// 跨卷 / 无历史身份时的改名后备识别。
///
/// 身份配对在 C:→E: 这类跨卷镜像上必然失效（卷序列号不同，FileIndex 也不同）。
/// 这里只把「大小相同且 SHA-256 完全相同」的源新增 / 目标多余文件配对，
/// 目录级仍要求整棵子树一一对应；任何内容不一致都不配对，回退到安全复制 +
/// 版本备份，绝不猜。
pub fn detect_content_renames(
    src_root: &Path,
    dst_root: &Path,
    src: &BTreeMap<String, FileMeta>,
    dst: &BTreeMap<String, FileMeta>,
    existing: &RenamePlan,
    threads: usize,
) -> RenamePlan {
    let mut plan = RenamePlan::default();

    let src_only: Vec<(&String, &FileMeta)> = src
        .iter()
        .filter(|(k, _)| !dst.contains_key(*k) && !existing.covered_src.contains(*k))
        .collect();
    let dst_only: Vec<(&String, &FileMeta)> = dst
        .iter()
        .filter(|(k, _)| !src.contains_key(*k) && !existing.covered_dst.contains(*k))
        .collect();
    if src_only.is_empty() || dst_only.is_empty() {
        return plan;
    }

    struct Work<'a> {
        key: &'a str,
        rel: &'a str,
        size: u64,
        mtime: i64,
        root: &'a Path,
        is_src: bool,
    }
    let mut work: Vec<Work<'_>> = Vec::with_capacity(src_only.len() + dst_only.len());
    for (k, m) in &src_only {
        work.push(Work {
            key: k,
            rel: &m.rel,
            size: m.size,
            mtime: m.mtime_ns,
            root: src_root,
            is_src: true,
        });
    }
    for (k, m) in &dst_only {
        work.push(Work {
            key: k,
            rel: &m.rel,
            size: m.size,
            mtime: m.mtime_ns,
            root: dst_root,
            is_src: false,
        });
    }

    let digests: std::sync::Mutex<HashMap<(bool, String), [u8; 32]>> =
        std::sync::Mutex::new(HashMap::new());
    let shards = threads.clamp(1, 16).min(work.len());
    let chunk = work.len().div_ceil(shards);
    std::thread::scope(|s| {
        for shard in work.chunks(chunk) {
            let digests = &digests;
            s.spawn(move || {
                for w in shard {
                    if let Ok(h) = file_digest_cached(&w.root.join(w.rel), w.size, w.mtime) {
                        digests
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert((w.is_src, w.key.to_string()), h);
                    }
                }
            });
        }
    });
    let digests = digests.into_inner().unwrap_or_else(|e| e.into_inner());

    let mut dst_by_hash: HashMap<[u8; 32], Vec<String>> = HashMap::new();
    for ((is_src, key), h) in &digests {
        if !is_src {
            dst_by_hash.entry(*h).or_default().push(key.clone());
        }
    }

    let mut used_dst: HashSet<String> = HashSet::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    for (new_key, sm) in &src_only {
        let Some(h) = digests.get(&(true, (*new_key).clone())) else {
            continue;
        };
        let Some(old_keys) = dst_by_hash.get(h) else { continue };
        // 目标端新路径若已存在，改名必然失败，只能走复制
        if dst_root.join(new_key).exists() {
            continue;
        }
        for old_key in old_keys {
            if used_dst.contains(old_key) {
                continue;
            }
            let Some(dm) = dst.get(old_key) else { continue };
            used_dst.insert(old_key.clone());
            candidates.push(Candidate {
                old_key: old_key.clone(),
                new_key: (*new_key).clone(),
                old_rel: dm.rel.clone(),
                new_rel: sm.rel.clone(),
            });
            break;
        }
    }
    if candidates.is_empty() {
        return plan;
    }

    // 与身份配对共用同一套严格聚合：整棵子树配对才做目录改名，
    // 否则逐文件改名；链式/嵌套依赖整批回退。
    let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, c) in candidates.iter().enumerate() {
        groups
            .entry((
                parent_of(&c.old_key).to_string(),
                parent_of(&c.new_key).to_string(),
            ))
            .or_default()
            .push(i);
    }
    let mut used_old: HashSet<String> = HashSet::new();
    let mut used_new: HashSet<String> = HashSet::new();
    for ((old_dir, new_dir), idxs) in groups {
        let old_subtree: Vec<&String> = dst.keys().filter(|k| under(k, &old_dir)).collect();
        let new_subtree: Vec<&String> = src.keys().filter(|k| under(k, &new_dir)).collect();
        let suffix_match = idxs.iter().all(|&i| {
            suffix_of(&candidates[i].old_key, &old_dir)
                == suffix_of(&candidates[i].new_key, &new_dir)
        });
        let old_fully_paired = old_subtree
            .iter()
            .all(|k| idxs.iter().any(|&i| &candidates[i].old_key == *k));
        let new_extra_are_adds = new_subtree.iter().all(|k| {
            idxs.iter().any(|&i| &candidates[i].new_key == *k) || !dst.contains_key(*k)
        });
        let whole_tree = suffix_match && old_fully_paired && new_extra_are_adds;
        let target_free = new_dir.is_empty() || !dst_root.join(&new_dir).exists();

        if whole_tree && target_free && !new_dir.is_empty() && !old_dir.is_empty() {
            let sample = &candidates[idxs[0]];
            let parent_rel = |s: &str| {
                std::path::Path::new(s)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            let from_rel = {
                let p = parent_rel(&sample.old_rel);
                if p.is_empty() { old_dir.clone() } else { p }
            };
            let to_rel = {
                let p = parent_rel(&sample.new_rel);
                if p.is_empty() { new_dir.clone() } else { p }
            };
            plan.renames.push(Rename {
                from_rel,
                to_rel,
                is_dir: true,
            });
            for i in idxs {
                plan.covered_dst.insert(candidates[i].old_key.clone());
                used_old.insert(candidates[i].old_key.clone());
                plan.covered_src.insert(candidates[i].new_key.clone());
                used_new.insert(candidates[i].new_key.clone());
            }
        }
    }

    for c in candidates {
        if used_old.contains(&c.old_key) || used_new.contains(&c.new_key) {
            continue;
        }
        if dst_root.join(&c.new_key).exists() {
            continue;
        }
        plan.renames.push(Rename {
            from_rel: c.old_rel,
            to_rel: c.new_rel,
            is_dir: false,
        });
        plan.covered_dst.insert(c.old_key);
        plan.covered_src.insert(c.new_key);
    }

    if has_dependency(&plan.renames) {
        return RenamePlan::default();
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_bucket_spreads_keys() {
        let days = 7;
        let mut buckets = HashSet::new();
        for i in 0..100 {
            buckets.insert(rotation_bucket(&format!("dir/file{i}.txt"), days));
        }
        assert!(buckets.len() >= 5, "错峰桶应覆盖多天: {buckets:?}");
        assert!(buckets.iter().all(|b| *b < days as u64));
    }

    #[test]
    fn dependent_renames_are_rejected() {
        let mk = |from: &str, to: &str, is_dir| Rename {
            from_rel: from.into(),
            to_rel: to.into(),
            is_dir,
        };
        // A→B 且 B→C：执行顺序不同会得到不同结果，必须整批回退。
        assert!(has_dependency(&[
            mk("A", "B", true),
            mk("B", "C", true)
        ]));
        // 目标落在另一个改名的源子树内，同样有依赖。
        assert!(has_dependency(&[
            mk("A", "B", true),
            mk("B/old.txt", "B/new.txt", false)
        ]));
        // 互不重叠的改名可以安全执行。
        assert!(!has_dependency(&[
            mk("A", "B", true),
            mk("X.txt", "Y.txt", false)
        ]));
        // 组件级比较："A" 与 "AB" 不冲突。
        assert!(!has_dependency(&[mk("A", "B", true), mk("AB", "AC", true)]));
    }
}
