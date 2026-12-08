//! 库模式协议级集成测试：spawn 真实 `vinesync --rpc`，验证卷注册与只读建库。
//! 数据落 VINESYNC_DATA_DIR 隔离目录，不触碰真实 %APPDATA%；源目录用 tempfile 风格临时目录。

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

    fn request(&mut self, id: i64, method: &str, params: Option<Value>) {
        let mut req = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if let Some(p) = params {
            req["params"] = p;
        }
        let line = serde_json::to_string(&req).unwrap();
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn recv_for(&self, id: i64, timeout: Duration, terminal: bool) -> Option<Value> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Some(line) = self.rx.recv_timeout(remaining).ok() else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"] != id || msg.get("method").is_some() {
                continue;
            }
            if !terminal {
                return Some(msg);
            }
            let r = &msg["result"];
            if r.get("rootId").is_some() || r.get("error").is_some() || msg.get("error").is_some() {
                return Some(msg);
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
        "vinesync-vault-{tag}-{}-{}",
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
fn plugin_info_advertises_vault_capabilities() {
    let data = temp_dir("caps");
    let mut client = Client::spawn(&data);
    client.request(1, "plugin.info", None);
    let resp = client.recv_for(1, Duration::from_secs(5), false).unwrap();
    let caps: Vec<&str> = resp["result"]["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(caps.contains(&"volume"), "应声明 volume 能力");
    assert!(caps.contains(&"vault"), "应声明 vault 能力");
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn volume_register_and_vault_import_roundtrip() {
    let data = temp_dir("data");
    let src = temp_dir("src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("a.txt"), "aaaa").unwrap();
    std::fs::write(src.join("sub").join("b.txt"), "bbbbbb").unwrap();

    let mut client = Client::spawn(&data);

    client.request(10, "vault.status", None);
    let st = client.recv_for(10, Duration::from_secs(5), false).unwrap();
    assert_eq!(st["result"]["roots"], 0);

    client.request(
        11,
        "volume.register",
        Some(serde_json::json!({
            "path": src.display().to_string(),
            "label": "测试卷",
            "role": "primary",
        })),
    );
    let reg = client.recv_for(11, Duration::from_secs(10), false).unwrap();
    assert!(
        reg.get("error").is_none(),
        "注册卷不应失败: {}",
        reg
    );
    let serial = reg["result"]["serial"].as_str().unwrap().to_string();
    assert!(!serial.is_empty(), "卷序列号不得为空");

    client.request(12, "volume.list", None);
    let list = client.recv_for(12, Duration::from_secs(5), false).unwrap();
    assert_eq!(list["result"]["volumes"].as_array().unwrap().len(), 1);

    client.request(
        13,
        "vault.import",
        Some(serde_json::json!({
            "name": "测试库",
            "rootPath": src.display().to_string(),
            "volumeId": serial,
            "include": [],
            "exclude": [],
        })),
    );
    let ack = client.recv_for(13, Duration::from_secs(5), false).unwrap();
    assert!(ack["result"]["taskId"].is_string(), "建库应先回 taskId");
    let done = client.recv_for(13, Duration::from_secs(30), true).unwrap();
    assert!(
        done["result"]["error"].is_null(),
        "建库不应失败: {done}"
    );
    assert_eq!(done["result"]["files"], 2);
    let root_id = done["result"]["rootId"].as_str().unwrap().to_string();

    client.request(
        14,
        "vault.list",
        Some(serde_json::json!({ "rootId": root_id, "parentId": null })),
    );
    let nodes = client.recv_for(14, Duration::from_secs(5), false).unwrap();
    let arr = nodes["result"]["nodes"].as_array().unwrap();
    assert_eq!(arr.len(), 2, "顶级应为 a.txt 与 sub");
    assert!(arr.iter().any(|n| n["name"] == "sub" && n["kind"] == "dir"));

    client.request(15, "vault.clear", None);
    let cleared = client.recv_for(15, Duration::from_secs(5), false).unwrap();
    assert_eq!(cleared["result"]["ok"], true);
    client.request(16, "vault.status", None);
    let st = client.recv_for(16, Duration::from_secs(5), false).unwrap();
    assert_eq!(st["result"]["files"], 0);

    // 清库后源文件仍在
    assert!(src.join("a.txt").exists());
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
}

/// P8：`vault.seedMirror` 走 task 协议，camelCase 参数正确解析；
/// 未配置镜像时以终态 error 返回，而不是一直挂起。
#[test]
fn vault_seed_mirror_uses_task_and_camel_case_params() {
    let data = temp_dir("seedproto");
    let src = temp_dir("seedproto-src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), "aaaa").unwrap();

    let mut client = Client::spawn(&data);
    client.request(
        30,
        "volume.register",
        Some(serde_json::json!({
            "path": src.display().to_string(),
            "label": "主卷",
            "role": "primary",
        })),
    );
    let reg = client.recv_for(30, Duration::from_secs(10), false).unwrap();
    let serial = reg["result"]["serial"].as_str().unwrap().to_string();

    client.request(
        31,
        "vault.import",
        Some(serde_json::json!({
            "name": "种子库",
            "rootPath": src.display().to_string(),
            "volumeId": serial,
            "include": [],
            "exclude": [],
        })),
    );
    let ack = client.recv_for(31, Duration::from_secs(5), false).unwrap();
    assert!(ack["result"]["taskId"].is_string());
    let done = client.recv_for(31, Duration::from_secs(30), true).unwrap();
    let root_id = done["result"]["rootId"].as_str().unwrap().to_string();

    // snake_case 参数不被接受（前端必须传 rootId）
    client.request(
        32,
        "vault.seedMirror",
        Some(serde_json::json!({ "root_id": root_id })),
    );
    let bad = client.recv_for(32, Duration::from_secs(5), false).unwrap();
    assert!(bad.get("error").is_some(), "snake_case 应被拒绝: {bad}");

    // camelCase 参数被接受：先回 taskId，随后终态报告「尚未配置镜像」
    client.request(
        33,
        "vault.seedMirror",
        Some(serde_json::json!({ "rootId": root_id })),
    );
    let ack = client.recv_for(33, Duration::from_secs(5), false).unwrap();
    assert!(ack["result"]["taskId"].is_string(), "应先回 taskId: {ack}");
    let terminal = client.recv_for(33, Duration::from_secs(20), true).unwrap();
    let err = terminal["result"]["error"].as_str().unwrap_or_default();
    assert!(err.contains("镜像"), "未配置镜像应报错: {terminal}");

    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
}

/// P8 成功路径：真实 sidecar 把主落点整棵树播种到镜像，重跑只跳过。
#[test]
fn vault_seed_mirror_copies_tree_and_is_idempotent() {
    let data = temp_dir("seedok");
    let src = temp_dir("seedok-src");
    let mirror = temp_dir("seedok-mirror");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(&mirror).unwrap();
    std::fs::write(src.join("a.txt"), "aaaa").unwrap();
    std::fs::write(src.join("sub").join("b.txt"), "bbbbbb").unwrap();

    let mut client = Client::spawn(&data);
    client.request(
        40,
        "volume.register",
        Some(serde_json::json!({
            "path": src.display().to_string(),
            "label": "主卷",
            "role": "primary",
        })),
    );
    let reg = client.recv_for(40, Duration::from_secs(10), false).unwrap();
    let serial = reg["result"]["serial"].as_str().unwrap().to_string();

    client.request(
        41,
        "vault.import",
        Some(serde_json::json!({
            "name": "种子库",
            "rootPath": src.display().to_string(),
            "volumeId": serial,
            "include": [],
            "exclude": [],
        })),
    );
    let ack = client.recv_for(41, Duration::from_secs(5), false).unwrap();
    assert!(ack["result"]["taskId"].is_string());
    let done = client.recv_for(41, Duration::from_secs(30), true).unwrap();
    let root_id = done["result"]["rootId"].as_str().unwrap().to_string();

    // 取镜像目录的真实卷 serial；测试机两个临时目录通常同卷，
    // 故不通过 setMirror（它要求不同卷），直接写索引配置被测方法。
    client.request(
        42,
        "volume.register",
        Some(serde_json::json!({
            "path": mirror.display().to_string(),
            "label": "镜像卷",
            "role": "mirror",
        })),
    );
    let reg = client.recv_for(42, Duration::from_secs(10), false).unwrap();
    let mirror_serial = reg["result"]["serial"].as_str().unwrap().to_string();
    {
        let conn = rusqlite::Connection::open(data.join("state.db")).unwrap();
        conn.execute(
            "UPDATE vault_roots SET mirror_volume_id = ?1, mirror_root_path = ?2 WHERE id = ?3",
            rusqlite::params![mirror_serial, mirror.display().to_string(), root_id],
        )
        .unwrap();
    }

    client.request(
        43,
        "vault.seedMirror",
        Some(serde_json::json!({ "rootId": root_id })),
    );
    let ack = client.recv_for(43, Duration::from_secs(5), false).unwrap();
    assert!(ack["result"]["taskId"].is_string());
    let first = client.recv_for(43, Duration::from_secs(30), true).unwrap();
    assert_eq!(first["result"]["filesCopied"], 2, "{first}");
    assert!(mirror.join("a.txt").is_file());
    assert_eq!(std::fs::read(mirror.join("sub").join("b.txt")).unwrap(), b"bbbbbb");

    client.request(
        44,
        "vault.seedMirror",
        Some(serde_json::json!({ "rootId": root_id })),
    );
    let ack = client.recv_for(44, Duration::from_secs(5), false).unwrap();
    assert!(ack["result"]["taskId"].is_string());
    let second = client.recv_for(44, Duration::from_secs(30), true).unwrap();
    assert_eq!(second["result"]["filesCopied"], 0, "{second}");
    assert_eq!(second["result"]["filesSkipped"], 2, "{second}");

    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&mirror);
}
