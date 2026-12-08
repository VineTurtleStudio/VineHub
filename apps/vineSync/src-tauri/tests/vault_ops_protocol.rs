//! P3/P4 协议级集成测试：spawn 真实 `vinesync --rpc`，验证逻辑操作与物化 RPC。
//! 数据落 VINESYNC_DATA_DIR 隔离目录，不触碰真实 %APPDATA%。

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

    fn recv_plain(&self, id: i64) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(line) = self.rx.recv_timeout(remaining) else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"] == id && msg.get("method").is_none() {
                return msg;
            }
        }
        panic!("id={id} 未在超时内收到响应");
    }

    fn recv_terminal(&self, id: i64, timeout: Duration) -> Value {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(line) = self.rx.recv_timeout(remaining) else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"] != id || msg.get("method").is_some() {
                continue;
            }
            let r = &msg["result"];
            if r.get("error").is_some() || r.get("appliedOps").is_some() || r.get("rootId").is_some() {
                return msg;
            }
        }
        panic!("id={id} 任务未在超时内结束");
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
        "vinesync-opsrpc-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn setup(client: &mut Client, src: &std::path::Path) -> String {
    client.request(
        1,
        "volume.register",
        Some(serde_json::json!({
            "path": src.display().to_string(),
            "label": "T",
            "role": "primary",
        })),
    );
    let reg = client.recv_plain(1);
    let serial = reg["result"]["serial"].as_str().unwrap().to_string();

    client.request(
        2,
        "vault.import",
        Some(serde_json::json!({
            "name": "T",
            "rootPath": src.display().to_string(),
            "volumeId": serial,
        })),
    );
    let ack = client.recv_plain(2);
    assert!(ack["result"]["taskId"].is_string());
    let done = client.recv_terminal(2, Duration::from_secs(30));
    done["result"]["rootId"].as_str().unwrap().to_string()
}

#[test]
fn plugin_info_advertises_new_capabilities() {
    let data = temp_dir("caps");
    let mut client = Client::spawn(&data);
    client.request(1, "plugin.info", None);
    let resp = client.recv_plain(1);
    let caps: Vec<&str> = resp["result"]["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(caps.contains(&"materialize"));
    assert!(caps.contains(&"vault"));
    let _ = std::fs::remove_dir_all(&data);
}

#[test]
fn logical_ops_and_materialize_roundtrip() {
    let data = temp_dir("data");
    let src = temp_dir("src");
    std::fs::write(src.join("a.txt"), "AAAA").unwrap();

    let mut client = Client::spawn(&data);
    let root_id = setup(&mut client, &src);

    // 取 a.txt 的节点 id
    client.request(
        3,
        "vault.list",
        Some(serde_json::json!({ "rootId": root_id, "parentId": null })),
    );
    let list = client.recv_plain(3);
    let node = list["result"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "a.txt")
        .cloned()
        .unwrap();
    let node_id = node["id"].as_str().unwrap();

    // 逻辑改名
    client.request(
        4,
        "vault.rename",
        Some(serde_json::json!({ "id": node_id, "newName": "z.txt" })),
    );
    let ren = client.recv_plain(4);
    assert!(ren.get("error").is_none(), "rename 失败: {ren}");
    assert_eq!(ren["result"]["kind"], "rename");

    // 操作记录
    client.request(
        5,
        "vault.ops",
        Some(serde_json::json!({ "rootId": root_id })),
    );
    let ops = client.recv_plain(5);
    assert_eq!(ops["result"].as_array().unwrap().len(), 1);

    // 物化预览
    client.request(6, "materialize.preview", None);
    let plan = client.recv_plain(6);
    assert_eq!(plan["result"]["totals"]["ops"], 1);
    assert_eq!(plan["result"]["totals"]["renames"], 1);

    // 物化执行
    client.request(7, "materialize.start", None);
    let ack = client.recv_plain(7);
    assert!(ack["result"]["taskId"].is_string());
    let done = client.recv_terminal(7, Duration::from_secs(30));
    assert!(
        done["result"]["error"].is_null(),
        "物化不应失败: {done}"
    );
    assert_eq!(done["result"]["appliedOps"], 1);
    assert!(src.join("z.txt").is_file());
    assert!(!src.join("a.txt").exists());

    // 再改名并撤销（未物化）
    client.request(
        8,
        "vault.list",
        Some(serde_json::json!({ "rootId": root_id, "parentId": null })),
    );
    let list2 = client.recv_plain(8);
    let z = list2["result"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == "z.txt")
        .cloned()
        .unwrap();
    client.request(
        9,
        "vault.rename",
        Some(serde_json::json!({ "id": z["id"], "newName": "y.txt" })),
    );
    let _ = client.recv_plain(9);
    client.request(
        10,
        "vault.undo",
        Some(serde_json::json!({ "rootId": root_id })),
    );
    let undo = client.recv_plain(10);
    assert!(undo.get("error").is_none(), "undo 失败: {undo}");

    // 无待物化操作时预览为空
    client.request(11, "materialize.preview", None);
    let plan2 = client.recv_plain(11);
    assert_eq!(plan2["result"]["totals"]["ops"], 0);

    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
}
