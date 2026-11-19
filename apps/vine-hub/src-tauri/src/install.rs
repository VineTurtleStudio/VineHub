//! P4.1 `.vpkg` 正式化：安装 / 覆盖更新 / 回滚 / 卸载。
//!
//! 包结构（zip）：`plugin.json` + 任意文件树 + **必须**的 `manifest.sha256`
//! （sha256sum 风格清单：`<64位hex> <path>`，覆盖包内除自身外的全部文件）。
//!
//! 安装流程（先验后动）：
//! 1. 校验清单：覆盖完整性、逐文件 sha256、路径安全、zip-slip、总量上限
//! 2. manifest 结构校验（含 apiVersion 兼容门禁）
//! 3. 解压到暂存目录 `.{id}.incoming` → 入口文件存在性校验
//! 4. 原子换名：旧版 → `.{id}.backup` → 暂存 → 目标；任一步失败回滚旧版
//!
//! 任一步失败：已安装的旧版本保持原样，暂存目录清理干净。

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};
use vine_plugin_api::{PluginManifest, PLUGIN_MANIFEST_FILENAME};

/// 校验清单文件名（固定，位于包根）。
pub const CHECKSUM_FILENAME: &str = "manifest.sha256";

/// 解压总量上限：插件包不应有 2 GiB 级内容（防 zip 炸弹）。
const MAX_TOTAL_UNCOMPRESSED: u64 = 2 * 1024 * 1024 * 1024;

/// sha256 流式缓冲（128 KiB）。
const HASH_BUF_SIZE: usize = 128 * 1024;

/// 安装结果。
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub plugin_id: String,
    pub name: String,
    pub version: String,
    /// true = 覆盖更新了已存在的插件目录。
    pub was_update: bool,
}

/// 安装错误：均带用户可读中文原因。
type InstallError = String;

/// 从包中读出并校验 manifest（不落盘，供命令层提前杀 sidecar 用）。
pub fn inspect_vpkg(zip_path: &Path) -> Result<PluginManifest, InstallError> {
    let mut archive = open_archive(zip_path)?;
    let manifest_idx = find_entry(&mut archive, PLUGIN_MANIFEST_FILENAME)
        .ok_or_else(|| format!("包内未找到 {PLUGIN_MANIFEST_FILENAME}"))?;
    let json = read_entry_string(&mut archive, manifest_idx)?;
    PluginManifest::from_json(&json).map_err(|e| format!("manifest 校验失败: {e}"))
}

/// 安装 / 覆盖更新一个 `.vpkg`。失败时已装旧版原样保留。
pub fn install_vpkg(zip_path: &Path, plugins_dir: &Path) -> Result<InstallOutcome, InstallError> {
    let manifest = inspect_vpkg(zip_path)?;
    let mut archive = open_archive(zip_path)?;

    // 1. 校验清单（先验后动：任何不一致在解压前拒绝）
    let checksums = match find_entry(&mut archive, CHECKSUM_FILENAME) {
        Some(idx) => parse_checksums(&read_entry_string(&mut archive, idx)?)?,
        None => {
            return Err(format!(
                "包内缺少 {CHECKSUM_FILENAME} 校验清单（伪造包或旧格式包），拒绝安装"
            ))
        }
    };
    verify_all_entries(&mut archive, &checksums)?;

    // 2. 解压到暂存目录
    let incoming = plugins_dir.join(format!(".incoming-{}", manifest.id));
    let backup = plugins_dir.join(format!(".backup-{}", manifest.id));
    let target = plugins_dir.join(&manifest.id);
    let _ = std::fs::remove_dir_all(&incoming);
    std::fs::create_dir_all(&incoming)
        .map_err(|e| format!("无法创建暂存目录 {}: {e}", incoming.display()))?;
    if let Err(e) = extract_all(&mut archive, &incoming) {
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(e);
    }

    // 3. 入口文件存在性（暂存目录为插件根）
    if let Err(e) = manifest.validate_with_root(&incoming) {
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(format!("包不完整（{e}）"));
    }

    // 4. 原子换名：旧版 → backup → 暂存 → 目标，失败回滚
    let was_update = target.is_dir();
    if was_update {
        let _ = std::fs::remove_dir_all(&backup);
        if let Err(e) = std::fs::rename(&target, &backup) {
            let _ = std::fs::remove_dir_all(&incoming);
            return Err(format!(
                "旧版本无法移出（插件可能正在运行，请先停止后重试）: {e}"
            ));
        }
    }
    if let Err(e) = std::fs::rename(&incoming, &target) {
        if was_update {
            let _ = std::fs::rename(&backup, &target);
        }
        let _ = std::fs::remove_dir_all(&incoming);
        return Err(format!("安装失败（已回滚旧版本）: {e}"));
    }
    let _ = std::fs::remove_dir_all(&backup);

    Ok(InstallOutcome {
        plugin_id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        was_update,
    })
}

/// 卸载插件目录（仅允许合法插件 id，防路径穿越）。
pub fn uninstall_plugin_dir(plugins_dir: &Path, id: &str) -> Result<(), InstallError> {
    if !vine_plugin_api::manifest::is_valid_plugin_id(id) {
        return Err(format!("非法插件 id: {id}"));
    }
    let dir = plugins_dir.join(id);
    if !dir.is_dir() {
        return Err(format!("插件目录不存在: {}", dir.display()));
    }
    std::fs::remove_dir_all(&dir)
        .map_err(|e| format!("删除插件目录失败（文件可能被占用）: {e}"))
}

// ---------- 内部实现 ----------

fn open_archive(zip_path: &Path) -> Result<zip::ZipArchive<std::fs::File>, InstallError> {
    let file = std::fs::File::open(zip_path).map_err(|e| format!("无法打开包文件: {e}"))?;
    zip::ZipArchive::new(file).map_err(|_| "不是合法的 zip 包".to_string())
}

/// 按文件名（不含目录前缀）找包内条目索引。
fn find_entry<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    filename: &str,
) -> Option<usize> {
    (0..archive.len()).find(|&i| {
        archive
            .by_index(i)
            .ok()
            .and_then(|f| f.enclosed_name())
            .map(|name| name.file_name().and_then(|n| n.to_str()) == Some(filename))
            .unwrap_or(false)
    })
}

fn read_entry_string<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
) -> Result<String, InstallError> {
    let mut file = archive.by_index(index).map_err(|e| e.to_string())?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| format!("读取包内文件失败: {e}"))?;
    Ok(text)
}

/// 解析 sha256sum 风格清单：`<hex64>[ *]<path>`；`#` 注释与空行跳过。
fn parse_checksums(text: &str) -> Result<Vec<(String, String)>, InstallError> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (line_no, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let err = |msg: &str| format!("{CHECKSUM_FILENAME} 第 {} 行非法: {msg}", line_no + 1);
        let (hex, rest) = trimmed
            .split_once(char::is_whitespace)
            .ok_or_else(|| err("缺少哈希与路径分隔"))?;
        let hex = hex.to_ascii_lowercase();
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(err("哈希必须是 64 位十六进制"));
        }
        let mut path = rest.trim_start().to_string();
        if let Some(stripped) = path.strip_prefix('*') {
            path = stripped.to_string();
        }
        path = path.replace('\\', "/");
        if let Some(stripped) = path.strip_prefix("./") {
            path = stripped.to_string();
        }
        if !vine_plugin_api::manifest::is_safe_plugin_relative_path(&path) {
            return Err(err(&format!("路径越界或非法: {path}")));
        }
        if out.iter().any(|(_, p)| p == &path) {
            return Err(err(&format!("路径重复: {path}")));
        }
        out.push((hex, path));
    }
    if out.is_empty() {
        return Err(format!("{CHECKSUM_FILENAME} 为空"));
    }
    Ok(out)
}

/// 包名规范化：zip 分隔符统一为 `/`，去 `./` 前缀；不安全路径直接拒绝。
fn normalize_entry_name(raw: &str) -> Result<String, InstallError> {
    let name = raw.replace('\\', "/");
    let name = name.strip_prefix("./").unwrap_or(&name).to_string();
    if !vine_plugin_api::manifest::is_safe_plugin_relative_path(&name) {
        return Err(format!("包内存在越界或非法路径条目: {raw}"));
    }
    Ok(name)
}

/// 逐条目校验 sha256：双向对账（包内文件 ⊆ 清单 且 清单 ⊆ 包内文件）。
fn verify_all_entries<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    checksums: &[(String, String)],
) -> Result<(), InstallError> {
    use std::collections::HashSet;
    let listed: HashSet<&str> = checksums.iter().map(|(_, p)| p.as_str()).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;

    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
        if file.is_dir() {
            continue;
        }
        let name = normalize_entry_name(file.name())?;
        if name == CHECKSUM_FILENAME {
            continue;
        }
        if !listed.contains(name.as_str()) {
            return Err(format!(
                "包内文件未列入校验清单: {name}（伪造包），拒绝安装"
            ));
        }
        let expected = checksums
            .iter()
            .find(|(_, p)| p == &name)
            .map(|(h, _)| h.clone())
            .expect("刚检查过 contains");
        total = total.saturating_add(file.size());
        if total > MAX_TOTAL_UNCOMPRESSED {
            return Err("包解压总量超过 2 GiB 上限（疑似 zip 炸弹），拒绝安装".to_string());
        }
        let actual = hash_entry(&mut file)?;
        if actual != expected {
            return Err(format!(
                "文件哈希不符: {name}（损坏包或伪造包），拒绝安装"
            ));
        }
        if !seen.insert(name.clone()) {
            return Err(format!("包内存在重复条目: {name}"));
        }
    }

    for (_, path) in checksums {
        if !seen.contains(path) {
            return Err(format!("校验清单引用了包内不存在的文件: {path}"));
        }
    }
    Ok(())
}

/// 流式计算条目 sha256（128 KiB 缓冲，恒定内存）。
fn hash_entry(file: &mut zip::read::ZipFile<'_>) -> Result<String, InstallError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_SIZE];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取包内数据失败: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// 解压全部条目到 `dest`（enclosed_name 已防 zip-slip）。
fn extract_all<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
    dest: &Path,
) -> Result<(), InstallError> {
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = file.enclosed_name() else {
            continue; // 越界条目在校验阶段已拒绝，此处兜底跳过
        };
        let out = dest.join(rel);
        if file.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut outfile = std::fs::File::create(&out).map_err(|e| e.to_string())?;
            std::io::copy(&mut file, &mut outfile).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// ---------- 测试 ----------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;

    /// 测试包构建选项。
    struct VpkgOpts {
        /// 是否写入 manifest.sha256。
        with_checksum: bool,
        /// Some((路径, 内容))：该文件以替换内容写入 zip，清单仍按原内容计算 → 哈希不符。
        mangle: Option<(&'static str, &'static [u8])>,
        /// 在 zip 里追加一个未列入清单的文件 → 「未列入校验清单」。
        unlisted: Option<(&'static str, &'static [u8])>,
        /// 在清单里追加一个包内不存在的路径 → 「引用不存在的文件」。
        phantom: Option<&'static str>,
    }

    impl Default for VpkgOpts {
        fn default() -> Self {
            Self {
                with_checksum: true,
                mangle: None,
                unlisted: None,
                phantom: None,
            }
        }
    }

    /// 构建一个合法的 vpkg 字节流（manifest.sha256 覆盖 files + plugin.json）。
    fn build_vpkg(manifest_id: &str, entry: &str, files: &[(&str, &[u8])], opts: &VpkgOpts) -> Vec<u8> {
        let manifest_json = format!(
            r#"{{
                "schemaVersion": 1,
                "id": "{manifest_id}",
                "name": "Test Plugin",
                "version": "0.2.0",
                "apiVersion": "1.0",
                "kind": "sidecar",
                "entry": "{entry}",
                "panels": [],
                "commands": [],
                "permissions": {{ "fs.read": [], "fs.write": [], "net": false, "exec": false }},
                "dataDir": "{manifest_id}",
                "minHubVersion": "0.1.0"
            }}"#
        );

        // 清单行：按「原始内容」计算（mangle 只改 zip 里的实际内容）
        let mut lines: Vec<String> = files
            .iter()
            .map(|(name, content)| format!("{}  {name}", sha256_hex(content)))
            .chain(std::iter::once(format!(
                "{}  plugin.json",
                sha256_hex(manifest_json.as_bytes())
            )))
            .collect();
        if let Some(phantom) = opts.phantom {
            lines.push(format!("{}  {phantom}", "0".repeat(64)));
        }

        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);

            if opts.with_checksum {
                zip.start_file(CHECKSUM_FILENAME, options).unwrap();
                zip.write_all(lines.join("\n").as_bytes()).unwrap();
            }
            for (name, content) in files {
                let actual = opts
                    .mangle
                    .filter(|(m, _)| m == name)
                    .map(|(_, c)| c)
                    .unwrap_or(content);
                zip.start_file(*name, options).unwrap();
                zip.write_all(actual).unwrap();
            }
            zip.start_file("plugin.json", options).unwrap();
            zip.write_all(manifest_json.as_bytes()).unwrap();
            if let Some((name, content)) = opts.unlisted {
                zip.start_file(name, options).unwrap();
                zip.write_all(content).unwrap();
            }
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    fn sha256_hex(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    fn write_temp_zip(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn good_files() -> Vec<(&'static str, &'static [u8])> {
        vec![
            ("bin/app.exe", b"binary-bytes" as &[u8]),
            ("dist/index.html", b"<html></html>"),
        ]
    }

    #[test]
    fn install_new_creates_plugin_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg("vine.demo", "bin/app.exe", &good_files(), &VpkgOpts::default()),
        );

        let out = install_vpkg(&zip, &plugins).unwrap();
        assert_eq!(out.plugin_id, "vine.demo");
        assert!(!out.was_update);
        assert!(plugins.join("vine.demo/bin/app.exe").is_file());
        assert!(plugins.join("vine.demo/dist/index.html").is_file());
        // 暂存/备份目录无残留
        assert!(!plugins.join(".incoming-vine.demo").exists());
        assert!(!plugins.join(".backup-vine.demo").exists());
    }

    #[test]
    fn install_update_replaces_old_and_keeps_new() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        let target = plugins.join("vine.demo");
        std::fs::create_dir_all(target.join("old")).unwrap();
        std::fs::write(target.join("old/stale.txt"), b"old").unwrap();

        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg("vine.demo", "bin/app.exe", &good_files(), &VpkgOpts::default()),
        );
        let out = install_vpkg(&zip, &plugins).unwrap();
        assert!(out.was_update);
        assert!(target.join("bin/app.exe").is_file());
        assert!(!target.join("old").exists(), "旧版残留应被整体替换");
        assert!(!plugins.join(".backup-vine.demo").exists());
    }

    #[test]
    fn missing_checksum_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg(
                "vine.demo",
                "bin/app.exe",
                &good_files(),
                &VpkgOpts {
                    with_checksum: false,
                    ..Default::default()
                },
            ),
        );
        let err = install_vpkg(&zip, &plugins).unwrap_err();
        assert!(err.contains("manifest.sha256"), "实际: {err}");
        assert!(!plugins.join("vine.demo").exists());
    }

    #[test]
    fn hash_mismatch_rejected_and_existing_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        // 预装旧版
        let target = plugins.join("vine.demo");
        std::fs::create_dir_all(target.join("bin")).unwrap();
        std::fs::write(target.join("bin/app.exe"), b"old-version").unwrap();

        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg(
                "vine.demo",
                "bin/app.exe",
                &good_files(),
                &VpkgOpts {
                    mangle: Some(("bin/app.exe", b"TAMPERED" as &[u8])),
                    ..Default::default()
                },
            ),
        );
        let err = install_vpkg(&zip, &plugins).unwrap_err();
        assert!(err.contains("哈希不符"), "实际: {err}");
        // 旧版原样保留
        assert_eq!(
            std::fs::read(target.join("bin/app.exe")).unwrap(),
            b"old-version"
        );
        assert!(!plugins.join(".incoming-vine.demo").exists());
        assert!(!plugins.join(".backup-vine.demo").exists());
    }

    #[test]
    fn unlisted_file_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg(
                "vine.demo",
                "bin/app.exe",
                &good_files(),
                &VpkgOpts {
                    unlisted: Some(("extra.bin", b"smuggled" as &[u8])),
                    ..Default::default()
                },
            ),
        );
        let err = install_vpkg(&zip, &plugins).unwrap_err();
        assert!(err.contains("未列入校验清单"), "实际: {err}");
        assert!(!plugins.join("vine.demo").exists());
    }

    #[test]
    fn phantom_checksum_entry_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg(
                "vine.demo",
                "bin/app.exe",
                &good_files(),
                &VpkgOpts {
                    phantom: Some("ghost.txt"),
                    ..Default::default()
                },
            ),
        );
        let err = install_vpkg(&zip, &plugins).unwrap_err();
        assert!(err.contains("包内不存在的文件"), "实际: {err}");
    }

    #[test]
    fn zip_slip_entry_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        // zip 条目名带 ../：normalize_entry_name 应直接拒绝（先验后动）；
        // 包内同时带合法 plugin.json + manifest.sha256，保证前面的结构检查可过
        let bytes = {
            let manifest_json = r#"{ "schemaVersion": 1, "id": "vine.demo", "name": "d", "version": "0.2.0",
                     "apiVersion": "1.0", "kind": "sidecar", "entry": "bin/app.exe",
                     "permissions": {}, "dataDir": "vine.demo", "minHubVersion": "0.1.0" }"#;
            let mut buf = std::io::Cursor::new(Vec::new());
            {
                let mut zip = zip::ZipWriter::new(&mut buf);
                let options = zip::write::SimpleFileOptions::default();
                zip.start_file(CHECKSUM_FILENAME, options).unwrap();
                zip.write_all(format!("{}  plugin.json", sha256_hex(manifest_json.as_bytes())).as_bytes())
                    .unwrap();
                zip.start_file("plugin.json", options).unwrap();
                zip.write_all(manifest_json.as_bytes()).unwrap();
                zip.start_file("../evil.txt", options).unwrap();
                zip.write_all(b"x").unwrap();
                zip.finish().unwrap();
            }
            buf.into_inner()
        };
        let zip = write_temp_zip(tmp.path(), "p.vpkg", &bytes);
        let err = install_vpkg(&zip, &plugins).unwrap_err();
        assert!(err.contains("越界"), "实际: {err}");
        assert!(!tmp.path().join("evil.txt").exists());
    }

    #[test]
    fn missing_entry_file_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        // 文件表里没有 bin/app.exe，manifest 却声明它是入口
        let files = vec![("dist/index.html", b"<html>" as &[u8])];
        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg("vine.demo", "bin/app.exe", &files, &VpkgOpts::default()),
        );
        let err = install_vpkg(&zip, &plugins).unwrap_err();
        assert!(err.contains("包不完整"), "实际: {err}");
        assert!(!plugins.join("vine.demo").exists());
    }

    #[test]
    fn failed_install_rolls_back_to_old_version() {
        // 占住旧版目录里的文件 → backup 改名失败 → 旧版必须原样保留
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        let target = plugins.join("vine.demo");
        std::fs::create_dir_all(target.join("bin")).unwrap();
        std::fs::write(target.join("bin/app.exe"), b"old-version").unwrap();
        let guard = std::fs::File::open(target.join("bin/app.exe")).unwrap();

        let zip = write_temp_zip(
            tmp.path(),
            "p.vpkg",
            &build_vpkg("vine.demo", "bin/app.exe", &good_files(), &VpkgOpts::default()),
        );
        let result = install_vpkg(&zip, &plugins);
        drop(guard);
        // Windows 上目录被占用时改名失败；其他平台可能成功——两种结果都合法，
        // 但失败时旧版必须完好、暂存目录清理干净
        if let Err(e) = result {
            assert!(e.contains("无法移出") || e.contains("回滚"), "实际: {e}");
            assert_eq!(
                std::fs::read(target.join("bin/app.exe")).unwrap(),
                b"old-version"
            );
            assert!(!plugins.join(".incoming-vine.demo").exists());
            assert!(!plugins.join(".backup-vine.demo").exists());
        }
    }

    #[test]
    fn uninstall_removes_dir_and_rejects_bad_id() {
        let tmp = tempfile::tempdir().unwrap();
        let plugins = tmp.path().join("plugins");
        let target = plugins.join("vine.demo");
        std::fs::create_dir_all(target.join("bin")).unwrap();
        std::fs::write(target.join("bin/app.exe"), b"x").unwrap();

        uninstall_plugin_dir(&plugins, "vine.demo").unwrap();
        assert!(!target.exists());

        assert!(uninstall_plugin_dir(&plugins, "../evil").is_err());
        assert!(uninstall_plugin_dir(&plugins, "vine.demo").is_err());
    }

    #[test]
    fn checksum_parser_variants() {
        let text = format!(
            "# comment\n\
             {}  a.bin\n\
             {} *b.bin\n\
             \n\
             {} ./c/d.txt\n",
            "ab".repeat(32),
            "AB".repeat(32),
            "11".repeat(32)
        );
        let list = parse_checksums(&text).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].1, "a.bin");
        assert_eq!(list[1].1, "b.bin");
        assert_eq!(list[1].0, "ab".repeat(32));
        assert_eq!(list[2].1, "c/d.txt");

        // 坏哈希
        assert!(parse_checksums("zz  a.bin").is_err());
        // 越界路径
        let escape = format!("{}  ../x.txt", "a".repeat(64));
        assert!(parse_checksums(&escape).is_err());
        // 空清单
        assert!(parse_checksums("").is_err());
    }
}
