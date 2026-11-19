# vineSync — 开发约定

现代 Windows 文件夹镜像同步备份工具：D 盘指定文件夹 → F 盘，支持定时 / 实时 / 手动触发、
三档删除策略、版本备份、哈希校验。修改前先读本文件与 `README.md`。

## 常用命令（Windows / PowerShell）

```powershell
npm.cmd install          # 首次
npm.cmd run tauri dev    # 联调（前端热更新 + cargo）
npm.cmd run typecheck    # tsc --noEmit（提交前必过）
npm.cmd run build        # typecheck + vite build
cargo test               # 46 项（RUST_TEST_THREADS=4 已在根 .cargo/config.toml 钉死防 Defender 风暴）
cargo clippy --all-targets   # 必须零警告

# E2E 冒烟（~90 秒，完全隔离：数据落 .testdata\app\portable_data，不碰真实数据）
powershell -NoProfile -ExecutionPolicy Bypass -File tools\e2e-smoke.ps1

# 便携版打包（需先 tauri build 出 release exe）
npm.cmd run package:portable   # → dist-portable/vinesync-portable-v<ver>.zip
```

- `npm` 必须写 `npm.cmd`（npm.ps1 被执行策略禁用）。
- PowerShell 写文件必须显式 `-Encoding UTF8`；含中文的 `.ps1` 必须 UTF-8 with BOM。
- 不碰用户真实数据：E2E 用便携舞台隔离；测试里的同步目标一律 `tempfile` 临时目录。

## 分层约定

- `src-tauri/src/core/`（filter / scan / diff / copy / version）：**纯逻辑，零 Tauri 依赖**，
  全部单测在此（tempfile 造真实文件树）。
- `src-tauri/src/runtime.rs`：同步协调器（互斥、排队、进度/扫描事件、通知）；单例 Syncer。
- `src-tauri/src/trigger.rs`：定时调度线程 + `notify` 实时监控（防抖）+ 目标盘可用性探测
  （UNC share 根探测、线程化 8 秒超时）。
- `src-tauri/src/storage/`：config.json（原子写、缺省项回填）+ SQLite `state.db`
  （sync_log / pair_state / file_state 三表）+ paths（便携模式解析）。
- `src-tauri/src/commands.rs`：薄桥接（Tauri command + 事件广播）。
- `src-tauri/src/msg.rs`：后端消息中英双语（全局语言状态）。
- `src/api.ts`：前端唯一 invoke 出口；`src/host-bridge.ts`：双模适配（hub iframe 内走
  postMessage 桥，独立运行走原生 invoke）——改动 Tauri 调用先看这两处。
- 配置字段见 README「数据模型」；**新增 config 字段必须回填默认值**（旧 config.json 兼容）。

## 关键不变量（改动不得破坏，均有对应测试）

1. **安全复制**：写入 `<目标>.vinesync.tmp` → 校验大小 →（深度校验开启时回读哈希）→
   原子重命名覆盖 → 回写源 mtime。断电不留半截正式文件。
2. **校验不过绝不删源**：删除只作用于目标侧；跨盘移动语义不存在（单向镜像 D→F）。
3. **目标端不可见路径剪除**：源端被过滤/无权访问的路径不会导致镜像策略误删目标副本。
4. **reparse point（symlink/junction）扫描一律剪枝**；环形联接探针防死递归。
5. **长路径**：所有 fs 调用过 `to_long_path`（`\\?\` / `\\?\UNC\`）。
6. **同步互斥**：执行期间新触发合并为「待同步」；F 盘不可用记 skipped，恢复后自动补同步。
7. **只读文件**：复制后先清 tmp 只读属性再回写 mtime；覆盖后按源恢复只读语义。
8. **复制失败重试 3 次**（递增延迟），单文件失败不中断整批，残留 tmp 下次扫描清理。

## RPC（sidecar 模式）

- `--rpc`：行分隔 JSON-RPC over stdio；方法面 `sync.preview / sync.start / state.get /
  config.save / history.list·clear·export / filter.test / versions.cleanup / app.info /
  plugin.info / ping / task.cancel`。
- 协议级集成测试在 `src-tauri/tests/rpc_protocol.rs`（spawn 真 exe，`VINESYNC_DATA_DIR`
  隔离数据目录）；DTO 变更先改 `crates/vine-plugin-api/src/rpc.rs` 并跑其测试。

## 编码 / 协作红线

- 中文源文件一律用编辑工具修改，**禁用 PowerShell `Set-Content`/`-replace`**（UTF-8→GBK 损坏）。
- 新增依赖必须进根 `Cargo.toml [workspace.dependencies]`，应用侧写 `{ workspace = true }`；
  `[profile]` 只能在根。
- 协议/清单格式变更需同步 `plugins/vine.sync/plugin.json` 与根 README。
- 不动 `/reports/`；不动其他 app 的目录。
