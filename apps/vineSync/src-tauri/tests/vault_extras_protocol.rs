//! P5/P6 协议级集成测试：spawn 真实 `vinesync --rpc`，验证对账与体验项 RPC。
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
        writeln!(self.stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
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

    fn recv_terminal(&self, id: i64, marker: &str) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let Ok(line) = self.rx.recv_timeout(remaining) else { break };
            let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
            if msg["id"] != id || msg.get("method").is_some() {
                continue;
            }
            if msg["result"].get(marker).is_some() || msg["result"].get("error").is_some() {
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
        "vinesync-extrasrpc-{tag}-{}-{}",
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
    let done = client.recv_terminal(2, "rootId");
    done["result"]["rootId"].as_str().unwrap().to_string()
}

#[test]
fn recycle_search_capacity_and_batch_roundtrip() {
    let data = temp_dir("data");
    let src = temp_dir("src");
    std::fs::write(src.join("a.txt"), b"AAAA").unwrap();
    std::fs::write(src.join("b.txt"), b"BBBBBB").unwrap();
    let mut client = Client::spawn(&data);
    let rid = setup(&mut client, &src);

    // 容量
    client.request(10, "vault.capacity", None);
    let cap = client.recv_plain(10);
    assert_eq!(cap["result"]["totalBytes"], 10);

    // 搜索
    client.request(
        11,
        "vault.search",
        Some(serde_json::json!({ "rootId": rid, "query": "b.txt" })),
    );
    let found = client.recv_plain(11);
    assert_eq!(found["result"].as_array().unwrap().len(), 1);

    // 删除 → 回收站 → 还原
    client.request(
        12,
        "vault.delete",
        Some(serde_json::json!({ "id": found["result"][0]["id"] })),
    );
    let del = client.recv_plain(12);
    assert!(del["result"]["opId"].is_number());
    client.request(13, "vault.recycle.list", Some(serde_json::json!({ "rootId": rid })));
    let items = client.recv_plain(13);
    assert_eq!(items["result"].as_array().unwrap().len(), 1);
    client.request(
        14,
        "vault.recycle.restore",
        Some(serde_json::json!({ "id": items["result"][0]["id"] })),
    );
    let restored = client.recv_plain(14);
    assert_eq!(restored["result"]["affected"], 1);
    client.request(15, "vault.recycle.list", Some(serde_json::json!({ "rootId": rid })));
    assert!(client.recv_plain(15)["result"].as_array().unwrap().is_empty());

    // 批量复制
    client.request(
        16,
        "vault.list",
        Some(serde_json::json!({ "rootId": rid, "parentId": null })),
    );
    let list = client.recv_plain(16);
    let ids: Vec<Value> = list["result"]["nodes"].as_array().unwrap().to_vec();
    client.request(
        17,
        "vault.batch",
        Some(serde_json::json!({
            "ids": [ids[0]["id"], ids[1]["id"]],
            "op": "copy",
            "newParentId": null,
        })),
    );
    let batch = client.recv_plain(17);
    assert_eq!(batch["result"]["done"], 2);

    client.request(18, "vault.status", None);
    assert_eq!(client.recv_plain(18)["result"]["files"], 4);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn reconcile_preview_and_apply_roundtrip() {
    let data = temp_dir("data");
    let src = temp_dir("src");
    std::fs::write(src.join("a.txt"), b"AAAA").unwrap();
    let mut client = Client::spawn(&data);
    let rid = setup(&mut client, &src);

    // 软件外新增文件
    std::fs::write(src.join("outside.txt"), b"OUTSIDE").unwrap();

    client.request(20, "vault.reconcile", Some(serde_json::json!({ "rootId": rid })));
    let ack = client.recv_plain(20);
    assert!(ack["result"]["taskId"].is_string());
    let report = client.recv_terminal(20, "rootId");
    assert_eq!(report["result"]["added"], 1, "{report}");
    assert!(report["result"]["conflicts"].as_array().unwrap().is_empty());

    client.request(
        21,
        "vault.reconcile.apply",
        Some(serde_json::json!({
            "rootId": rid,
            "acceptAdded": true,
            "acceptRemoved": false,
            "acceptModified": false,
        })),
    );
    let applied = client.recv_plain(21);
    assert_eq!(applied["result"]["addedFiles"], 1, "{applied}");
    assert!(src.join("outside.txt").is_file(), "对账不得改磁盘");

    client.request(22, "vault.status", None);
    assert_eq!(client.recv_plain(22)["result"]["files"], 2);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn recycle_expire_method_returns_camel_case_counts() {
    let data = temp_dir("data");
    let src = temp_dir("src");
    std::fs::write(src.join("a.txt"), b"AAAA").unwrap();
    let mut client = Client::spawn(&data);
    let _rid = setup(&mut client, &src);

    // 默认保留 30 天，刚删的节点不会过期
    client.request(40, "vault.recycle.expire", None);
    let r = client.recv_plain(40);
    assert!(r["result"]["expired"].is_number(), "{r}");
    assert!(r["result"]["groups"].is_number(), "{r}");
    assert!(r["result"]["skipped"].is_number(), "{r}");
    assert_eq!(r["result"]["expired"], 0);

    // 刚软删一个节点再触发，同样不应过期（时间未到）
    client.request(
        41,
        "vault.list",
        Some(serde_json::json!({ "rootId": _rid, "parentId": null })),
    );
    let list = client.recv_plain(41);
    let nodes = list["result"]["nodes"].as_array().unwrap();
    let file_id = nodes[0]["id"].as_str().unwrap().to_string();
    client.request(
        42,
        "vault.delete",
        Some(serde_json::json!({ "id": file_id })),
    );
    let _ = client.recv_plain(42);
    client.request(43, "vault.recycle.expire", None);
    let r = client.recv_plain(43);
    assert_eq!(r["result"]["expired"], 0, "{r}");
    assert!(src.join("a.txt").is_file(), "过期清理不得碰磁盘");
    client.request(44, "vault.recycle.list", Some(serde_json::json!({ "rootId": _rid })));
    assert_eq!(client.recv_plain(44)["result"].as_array().unwrap().len(), 1);

    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn set_mirror_rejects_same_volume_and_unknown_and_clears() {
    let data = temp_dir("data");
    let src = temp_dir("src");
    std::fs::write(src.join("a.txt"), b"AAAA").unwrap();
    let mut client = Client::spawn(&data);
    let rid = setup(&mut client, &src);

    // 同卷 serial 作为镜像 → 拒绝（从 volume.list 取已注册卷的 id）
    let serial: String = {
        client.request(30, "volume.list", None);
        let r = client.recv_plain(30);
        let arr = r["result"]["volumes"].as_array().expect("volume.list 应返回 volumes 数组");
        arr[0]["id"].as_str().unwrap().to_string()
    };
    client.request(
        31,
        "vault.setMirror",
        Some(serde_json::json!({
            "rootId": rid,
            "mirrorVolumeId": serial,
            "mirrorRootPath": "",
        })),
    );
    let same = client.recv_plain(31);
    assert!(!same["error"].is_null(), "同卷必须拒绝");

    // 未注册卷 → 拒绝
    client.request(
        32,
        "vault.setMirror",
        Some(serde_json::json!({
            "rootId": rid,
            "mirrorVolumeId": "NO-SUCH-VOLUME",
            "mirrorRootPath": "",
        })),
    );
    let unknown = client.recv_plain(32);
    assert!(!unknown["error"].is_null());

    // 清除 → 成功且字段为空
    client.request(
        33,
        "vault.setMirror",
        Some(serde_json::json!({
            "rootId": rid,
            "mirrorVolumeId": "",
            "mirrorRootPath": "",
        })),
    );
    let cleared = client.recv_plain(33);
    assert_eq!(cleared["result"]["mirrorVolumeId"], "");
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(&src);
}
