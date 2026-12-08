//! 重命名识别回归：源端改名后目标端原子改名，不产生整目录重新复制/版本备份。
//! spawn 真实 `vinesync --rpc`，走完整 config/sync 流程。

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::Value;

struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
}

impl Client {
    fn spawn(data_dir: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_vinesync"))
            .arg("--rpc")
            .env("VINESYNC_DATA_DIR", data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn vinesync --rpc");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self { child, stdin, rx }
    }

    fn request(&mut self, id: i64, method: &str, params: Value) {
        let req = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        writeln!(self.stdin, "{req}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn response(&self, id: i64, timeout: Duration) -> Option<Value> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(line) = self.rx.recv_timeout(remaining) else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"] == id && msg.get("method").is_none() {
                return Some(msg);
            }
        }
        None
    }

    fn terminal(&self, id: i64, timeout: Duration) -> Option<Value> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(line) = self.rx.recv_timeout(remaining) else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"] == id && msg.get("method").is_none() {
                let r = &msg["result"];
                if r.get("counts").is_some() || r.get("error").is_some() {
                    return Some(msg);
                }
            }
        }
        None
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "vinesync-rename-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn renamed_folder_uses_atomic_rename_without_recopy() {
    let root = temp_dir("case");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(src.join("A")).unwrap();
    for i in 0..5 {
        std::fs::write(src.join("A").join(format!("f{i}.txt")), format!("payload-{i}")).unwrap();
    }
    std::fs::create_dir_all(&dst).unwrap();

    let mut client = Client::spawn(&root.join("data"));
    client.request(
        1,
        "config.save",
        serde_json::json!({
            "config": {
                "hashVerify": false,
                "deletePolicy": "versioned",
                "hashRotationDays": 7,
                "pairs": [{
                    "id": "p1", "name": "rename", "enabled": true,
                    "source": src.display().to_string(),
                    "dest": dst.display().to_string(),
                    "include": [], "exclude": [], "intervalMinutes": null
                }]
            }
        }),
    );
    let cfg_resp = client.response(1, Duration::from_secs(10)).expect("config.save 响应");
    assert!(cfg_resp.get("error").is_none(), "config.save 失败: {cfg_resp}");

    client.request(2, "sync.start", serde_json::json!({ "pairId": "p1" }));
    let first = client.terminal(2, Duration::from_secs(30)).expect("首轮同步终态");
    assert_eq!(first["result"]["ok"], true, "首轮同步应成功: {first}");

    // 源端目录改名：内容、mtime 完全不变
    std::fs::rename(src.join("A"), src.join("B")).unwrap();

    client.request(3, "sync.preview", serde_json::json!({ "pairId": "p1" }));
    let preview = client.terminal(3, Duration::from_secs(30)).expect("改名预览终态");
    let changes = preview["result"]["changes"].as_array().unwrap();
    assert_eq!(
        preview["result"]["counts"]["added"], 0,
        "改名不应产生新增: {preview}"
    );
    assert_eq!(
        preview["result"]["counts"]["deleted"], 0,
        "改名不应产生删除: {preview}"
    );
    assert_eq!(
        preview["result"]["counts"]["versioned"], 0,
        "改名不应产生版本备份: {preview}"
    );
    assert!(
        changes.iter().any(|c| c["kind"] == "rename"),
        "预览应包含 rename: {preview}"
    );

    client.request(4, "sync.start", serde_json::json!({ "pairId": "p1" }));
    let second = client.terminal(4, Duration::from_secs(30)).expect("改名同步终态");
    assert_eq!(second["result"]["ok"], true, "改名同步应成功: {second}");
    assert!(dst.join("B").join("f0.txt").exists(), "目标端应改名到 B");
    assert!(!dst.join("A").exists(), "目标端旧目录 A 应不存在");
    assert!(
        !dst.join("版本备份").exists(),
        "改名不应往版本备份里塞文件"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn recreating_pair_with_same_paths_keeps_snapshot() {
    let root = temp_dir("recreate");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    for i in 0..3 {
        std::fs::write(src.join(format!("f{i}.txt")), format!("v{i}")).unwrap();
    }

    let mut client = Client::spawn(&root.join("data"));
    let cfg = |id: &str| {
        serde_json::json!({
            "config": {
                "hashVerify": false,
                "hashRotationDays": 7,
                "pairs": [{
                    "id": id, "name": "p", "enabled": true,
                    "source": src.display().to_string(),
                    "dest": dst.display().to_string(),
                    "include": [], "exclude": [], "intervalMinutes": null
                }]
            }
        })
    };
    client.request(1, "config.save", cfg("p1"));
    assert!(client.response(1, Duration::from_secs(10)).is_some());
    client.request(2, "sync.start", serde_json::json!({ "pairId": "p1" }));
    let first = client.terminal(2, Duration::from_secs(30)).expect("首轮同步终态");
    assert_eq!(first["result"]["ok"], true);

    // 删除旧对、以全新 id 重建相同路径
    client.request(3, "config.save", cfg("p2"));
    let resp = client.response(3, Duration::from_secs(10)).expect("重建配置响应");
    assert!(resp.get("error").is_none(), "{resp}");

    let conn = rusqlite::Connection::open(root.join("data").join("state.db")).unwrap();
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM file_state WHERE pair_id = 'p2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 3, "重建同路径文件夹对应继承快照: {n}");

    client.request(4, "sync.preview", serde_json::json!({ "pairId": "p2" }));
    let preview = client.terminal(4, Duration::from_secs(30)).expect("重建后预览终态");
    assert_eq!(
        preview["result"]["changeCount"], 0,
        "两端完全一致时重建文件夹对不应产生变更: {preview}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn renamed_folder_with_new_file_keeps_atomic_rename() {
    let root = temp_dir("case-add");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(src.join("A")).unwrap();
    for i in 0..4 {
        std::fs::write(src.join("A").join(format!("f{i}.txt")), format!("v{i}")).unwrap();
    }
    std::fs::create_dir_all(&dst).unwrap();

    let mut client = Client::spawn(&root.join("data"));
    client.request(
        1,
        "config.save",
        serde_json::json!({
            "config": {
                "hashVerify": false,
                "deletePolicy": "versioned",
                "pairs": [{
                    "id": "p1", "name": "rename-add", "enabled": true,
                    "source": src.display().to_string(),
                    "dest": dst.display().to_string(),
                    "include": [], "exclude": [], "intervalMinutes": null
                }]
            }
        }),
    );
    assert!(client.response(1, Duration::from_secs(10)).is_some());
    client.request(2, "sync.start", serde_json::json!({ "pairId": "p1" }));
    assert_eq!(
        client.terminal(2, Duration::from_secs(30)).expect("首轮同步")["result"]["ok"],
        true
    );

    // 目录改名 + 新目录下追加文件：同批 Add 不得抢先创建目标目录把改名挤失败。
    std::fs::rename(src.join("A"), src.join("B")).unwrap();
    std::fs::write(src.join("B").join("new.txt"), "new").unwrap();

    client.request(3, "sync.preview", serde_json::json!({ "pairId": "p1" }));
    let preview = client.terminal(3, Duration::from_secs(30)).expect("预览终态");
    let counts = &preview["result"]["counts"];
    assert_eq!(counts["added"], 1, "只有新文件是新增: {preview}");
    assert_eq!(counts["versioned"], 0, "改名不应产生版本备份: {preview}");
    let changes = preview["result"]["changes"].as_array().unwrap();
    assert!(changes.iter().any(|c| c["kind"] == "rename"), "应保留改名: {preview}");

    client.request(4, "sync.start", serde_json::json!({ "pairId": "p1" }));
    let result = client.terminal(4, Duration::from_secs(30)).expect("改名同步终态");
    assert_eq!(result["result"]["ok"], true, "{result}");
    for i in 0..4 {
        assert!(
            dst.join("B").join(format!("f{i}.txt")).exists(),
            "原有文件应随目录改名到位"
        );
    }
    assert!(dst.join("B").join("new.txt").exists());
    assert!(!dst.join("A").exists(), "旧目录不应残留");
    assert!(!dst.join("版本备份").exists(), "不应产生版本备份");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn chained_renames_fall_back_to_safe_copy() {
    let root = temp_dir("chain");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(src.join("A")).unwrap();
    std::fs::create_dir_all(src.join("B")).unwrap();
    std::fs::write(src.join("A").join("f.txt"), "from-A").unwrap();
    std::fs::write(src.join("B").join("g.txt"), "from-B").unwrap();
    std::fs::create_dir_all(&dst).unwrap();

    let mut client = Client::spawn(&root.join("data"));
    client.request(
        1,
        "config.save",
        serde_json::json!({
            "config": {
                "hashVerify": false,
                "deletePolicy": "mirror",
                "pairs": [{
                    "id": "p1", "name": "chain", "enabled": true,
                    "source": src.display().to_string(),
                    "dest": dst.display().to_string(),
                    "include": [], "exclude": [], "intervalMinutes": null
                }]
            }
        }),
    );
    assert!(client.response(1, Duration::from_secs(10)).is_some());
    client.request(2, "sync.start", serde_json::json!({ "pairId": "p1" }));
    assert_eq!(client.terminal(2, Duration::from_secs(30)).expect("首轮同步")["result"]["ok"], true);

    // B→C 且 A→B：两个改名互相依赖，必须回退到安全复制而不是猜顺序。
    std::fs::rename(src.join("B"), src.join("C")).unwrap();
    std::fs::rename(src.join("A"), src.join("B")).unwrap();

    client.request(3, "sync.preview", serde_json::json!({ "pairId": "p1" }));
    let preview = client.terminal(3, Duration::from_secs(30)).expect("链式改名预览");
    let changes = preview["result"]["changes"].as_array().unwrap();
    assert!(
        !changes.iter().any(|c| c["kind"] == "rename"),
        "链式改名不应生成 rename: {preview}"
    );

    client.request(4, "sync.start", serde_json::json!({ "pairId": "p1" }));
    let result = client.terminal(4, Duration::from_secs(30)).expect("链式改名同步");
    assert_eq!(result["result"]["ok"], true, "{result}");
    assert_eq!(std::fs::read_to_string(dst.join("B").join("f.txt")).unwrap(), "from-A");
    assert_eq!(std::fs::read_to_string(dst.join("C").join("g.txt")).unwrap(), "from-B");
    // mirror 策略只删文件不删空目录，旧目录允许残留，但里面不能有文件。
    if dst.join("A").exists() {
        assert_eq!(std::fs::read_dir(dst.join("A")).unwrap().count(), 0);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn renamed_single_file_uses_atomic_rename() {
    let root = temp_dir("file");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("a.txt"), "same-content").unwrap();

    let mut client = Client::spawn(&root.join("data"));
    client.request(
        1,
        "config.save",
        serde_json::json!({
            "config": {
                "hashVerify": false,
                "deletePolicy": "versioned",
                "pairs": [{
                    "id": "p1", "name": "file-rename", "enabled": true,
                    "source": src.display().to_string(),
                    "dest": dst.display().to_string(),
                    "include": [], "exclude": [], "intervalMinutes": null
                }]
            }
        }),
    );
    assert!(client.response(1, Duration::from_secs(10)).is_some());
    client.request(2, "sync.start", serde_json::json!({ "pairId": "p1" }));
    assert_eq!(client.terminal(2, Duration::from_secs(30)).expect("首轮同步")["result"]["ok"], true);

    std::fs::rename(src.join("a.txt"), src.join("z.txt")).unwrap();
    client.request(3, "sync.preview", serde_json::json!({ "pairId": "p1" }));
    let preview = client.terminal(3, Duration::from_secs(30)).expect("改名预览");
    let counts = &preview["result"]["counts"];
    assert_eq!(counts["added"], 0, "单文件改名不应重复制: {preview}");
    assert_eq!(counts["versioned"], 0, "不应留版本备份: {preview}");
    assert_eq!(counts["updated"], 1, "应有一条改名（计入 updated）: {preview}");

    client.request(4, "sync.start", serde_json::json!({ "pairId": "p1" }));
    let result = client.terminal(4, Duration::from_secs(30)).expect("改名同步");
    assert_eq!(result["result"]["ok"], true, "{result}");
    assert_eq!(std::fs::read_to_string(dst.join("z.txt")).unwrap(), "same-content");
    assert!(!dst.join("a.txt").exists());
    assert!(!dst.join("版本备份").exists());
    let _ = std::fs::remove_dir_all(&root);
}

/// 跨卷镜像：两端文件身份必然不同，必须靠内容摘要识别整目录改名，
/// 不能把源目录整棵复制、目标旧目录整棵做版本备份。
#[test]
fn cross_volume_directory_rename_detected_by_content() {
    let root = temp_dir("cross-volume");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(src.join("Key")).unwrap();
    std::fs::create_dir_all(dst.join("Key图文资料库")).unwrap();
    for i in 0..3 {
        let name = format!("f{i}.txt");
        std::fs::write(src.join("Key").join(&name), format!("v{i}")).unwrap();
        std::fs::write(dst.join("Key图文资料库").join(&name), format!("v{i}")).unwrap();
    }

    let mut client = Client::spawn(&root.join("data"));
    client.request(
        1,
        "config.save",
        serde_json::json!({
            "config": {
                "hashVerify": false,
                "deletePolicy": "versioned",
                "pairs": [{
                    "id": "p1", "name": "cross-volume", "enabled": true,
                    "source": src.display().to_string(),
                    "dest": dst.display().to_string(),
                    "include": [], "exclude": [], "intervalMinutes": null
                }]
            }
        }),
    );
    assert!(client.response(1, Duration::from_secs(10)).is_some());

    client.request(2, "sync.preview", serde_json::json!({ "pairId": "p1" }));
    let preview = client.terminal(2, Duration::from_secs(30)).expect("跨卷预览");
    let counts = &preview["result"]["counts"];
    assert_eq!(counts["added"], 0, "内容一致的目录改名不应新增: {preview}");
    assert_eq!(counts["versioned"], 0, "不应产生版本备份: {preview}");
    let changes = preview["result"]["changes"].as_array().unwrap();
    assert!(
        changes.iter().any(|c| c["kind"] == "rename"),
        "应识别为整目录改名: {preview}"
    );

    client.request(3, "sync.start", serde_json::json!({ "pairId": "p1" }));
    let result = client.terminal(3, Duration::from_secs(30)).expect("跨卷同步");
    assert_eq!(result["result"]["ok"], true, "{result}");
    assert!(!dst.join("Key图文资料库").exists(), "旧目录应被改名而非备份");
    for i in 0..3 {
        assert_eq!(
            std::fs::read_to_string(dst.join("Key").join(format!("f{i}.txt"))).unwrap(),
            format!("v{i}")
        );
    }
    assert!(!dst.join("版本备份").exists(), "不应产生版本备份");
    let _ = std::fs::remove_dir_all(&root);
}
