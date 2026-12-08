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

# 便携版打包（必须先 tauri build；cargo build --release 会把 devUrl 编进去，打开是「拒绝连接」）
npm.cmd run tauri -- build --no-bundle
npm.cmd run package:portable   # → dist-portable/vinesync-portable-v<ver>.zip（自动校验 exe 内嵌前端资源）
```

- `npm` 必须写 `npm.cmd`（npm.ps1 被执行策略禁用）。
- 前端/后端 Tauri 插件版本必须一致（如 notification 两边同为 2.6.0），否则 `tauri build` 直接报错退出。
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
- `src-tauri/src/storage/vault.rs` + `commands_vault.rs`：库模式（P1+P2）。`volumes`
  用卷序列号标识本地盘（不用盘符）；`vault_roots` / `vault_nodes` 是逻辑文件树；
  `operations` 是意图日志。所有导入/浏览**只读磁盘**，不写用户文件。
- `src-tauri/src/storage/vault_ops.rs`：库模式 P3 逻辑操作（复制/移动/改名/删除/撤销），
  **只改 `vault_nodes` 与 `operations`**；每条操作 payload 记录物化步骤（rename/mkdir/
  copy/delete/rmdir）与撤销快照。删除为软删（`status='deleted'`），撤销仅作用于 pending。
- `src-tauri/src/storage/vault_reconcile.rs`：库模式 P5 显式扫描对账。preview 只读扫描主落点
  比对逻辑树，输出 added/removed/modified/conflicts；apply 按勾选写回索引，**不写用户文件**。
  有 pending 操作时拒绝 apply。
- `src-tauri/src/storage/vault_extras.rs`：库模式 P6 回收站（软删列表/还原/清除索引）、
  搜索、批量操作（失败反向撤销）、容量面板。全部只操作 SQLite。
- `src-tauri/src/core/materialize.rs`：库模式 P4 物化引擎，把 pending 操作落到本地卷。
  操作间按 id 顺序、操作内 `rename → mkdir → copy → delete → rmdir`；路径穿越校验、
  目标覆盖走版本备份、单步失败即停（当前 op 标 failed，其余保持 pending）。
  P7 起：主卷成功后按同一相对路径重放到镜像卷（`vault_roots.mirror_*`）；镜像失败/离线
  只记 `mirror_errors` 警告，绝不回滚已生效的主卷操作或把 op 标 failed。
- `src-tauri/src/core/mirror_seed.rs`：库模式 P8 镜像全量初始化。只读扫描主落点、只写镜像
  目录，按库根过滤器播种全量文件；size + mtime（含容差）一致即跳过，可安全重跑补差异；
  单文件失败记错误并继续其余文件。复用 `materialize::phys_path` / `vacate_target`。
- `src-tauri/src/commands.rs`：薄桥接（Tauri command + 事件广播）。
- `src-tauri/src/msg.rs`：后端消息中英双语（全局语言状态）。
- `src/api.ts`：前端唯一 invoke 出口；`src/host-bridge.ts`：双模适配（hub iframe 内走
  postMessage 桥，独立运行走原生 invoke）——改动 Tauri 调用先看这两处。
- 配置字段见 README「数据模型」；**新增 config 字段必须回填默认值**（旧 config.json 兼容）。

## 关键不变量（改动不得破坏，均有对应测试）

1. **安全复制**：写入 `<目标>.vinesync.tmp` → 校验大小 → **Perfect 校验（默认开启）**：
   写入时流式摘要 + 回读 tmp + 复读源三方一致 → 原子重命名覆盖 → 回写源 mtime。
   任一步不一致只清 tmp、旧目标不动；断电不留半截正式文件。
2. **改名识别**：`core/rename` 用文件身份（Windows `GetFileInformationByHandle` 的卷序列号 +
   FileIndex / Unix dev+ino）+ 内容摘要严格配对；跨卷（C:→E:）身份必然不同，
   对残余路径改用 `detect_content_renames` 的 SHA-256 严格配对（目录级要求整棵子树
   一一对应）。目标端原子 `rename`；目标已存在、内容不一致、身份缺失一律回退安全复制，
   绝不冒险覆盖。链式/嵌套改名整批回退；
   `apply_changes` 中改名先行且串行；目录改名必须整棵旧子树配对，只覆盖配对条目，
   同批新增文件保留 Add。
3. **快照身份**：`file_state` 的 `file_id/hash_hex/hash_at` 保存身份与轮换进度；删除后重建
   相同源/目标路径的文件夹对时，`migrate_pair_snapshots` 迁旧快照到新 id（GUI/RPC 都调用）。
4. **哈希轮换**：`hashRotationDays` 默认 7，未校验文件按 `base = now - (days - bucket) 天`
   错峰（桶 0 立即到期，桶 b 第 b 天到期）；0 = 每轮全量（旧行为）。摘要缓存只失效
   本轮写入路径，禁止整表清空。0 变更但本轮校验过哈希也必须写回快照（`hash_at`），
   否则到期文件每轮重复校验；有失败时不写回。
5. **进度状态机**：收到 `sync-progress` 必须清空 `scan`，否则复制进度条被隐藏；
   Hub iframe 模式 Tauri 事件 no-op，进度只能走 `hubTaskRequest` 的 `onProgress`。
6. **校验不过绝不删源**：删除只作用于目标侧；跨盘移动语义不存在（单向镜像 D→F）。
7. **目标端不可见路径剪除**：源端被过滤/无权访问的路径不会导致镜像策略误删目标副本。
8. **reparse point（symlink/junction）扫描一律剪枝**；环形联接探针防死递归。
9. **长路径**：所有 fs 调用过 `to_long_path`（`\\?\` / `\\?\UNC\`）。
10. **同步互斥**：执行期间新触发合并为「待同步」；F 盘不可用记 skipped，恢复后自动补同步。
11. **只读文件**：复制后先清 tmp 只读属性再回写 mtime；覆盖后按源恢复只读语义。
12. **复制失败重试 3 次**（递增延迟），单文件失败不中断整批，残留 tmp 下次扫描清理。
13. **时间戳漂移不是变更**：大小相同但 mtime 不同的配对必须强制内容确认（与 `hashVerify`
    开关无关）；内容一致时 `diff_with_verified` 的 `hash_equal` 必须豁免 mtime 判定，
    同步成功后 `align_verified_mtimes`（GUI/RPC 都调用）只对齐目标 mtime、不复制文件，
    避免下一轮重复强制哈希。内容不同则照常 update，绝不把可疑文件当一致。
14. **库模式建库/浏览只读**：`volume.*` / `vault.*`（除物化外）只读磁盘（除 `state.db`
    自身），`vault.import` 调 `scan_with_progress` 时 `clean_temp = false`，绝不清理用户
    目录里的任何文件；`vault.clear` 只删索引表，不删磁盘文件。库是权威，软件外改动只通过
    显式导入进入。
15. **逻辑操作与物化分离**：`vault.rename/move/copy/delete/undo` **绝不碰物理盘**，只改
    SQLite；只有 `materialize.start` 能写盘。物化必须 rename 优先（目录移动是一条原子
    rename），否则「复制 + 删除」会重演 51262 个版本备份事故。物化相对路径统一 `/` 分隔，
    必须做 `..` / 绝对路径穿越校验，并按 `version_on_replace` / `version_on_delete` 走版本备份。
16. **撤销边界**：`undo` 只回滚尚未物化（pending）的操作；已物化（applied）的操作不得用
    undo 反向物化，而是从版本备份还原，避免复杂反向逻辑引入误删。
17. **对账边界**：`vault.reconcile` 是软件外改动进入逻辑库的**唯一入口**，仍遵循库为权威；
    扫描只读磁盘且 `clean_temp = false`。存在 pending 操作时 apply 必须拒绝，避免与物化互相
    踩踏。apply 只写索引（删除侧为软删），任何情况下都不得据此删除用户文件。
18. **回收站与批量**：`vault.recycle.purge` 只清索引行，不删磁盘文件；还原时须取消对应的
    pending 删除操作。`vault.batch` 任一步失败必须反向撤销本次已成功的操作，禁止留下半批
    处理状态。
19. **镜像下发边界**：物化顺序恒为「主卷全部步骤成功 → 镜像重放」。镜像落点须目录存在且
    卷在线才下发；镜像卷必须是已注册、角色 mirror/spare 且与主卷 serial 不同。镜像侧失败或
    源缺失只能记入 `mirror_errors`，**不得**把操作标 failed、不得回滚主卷、不得中断后续操作。
    `vault_roots` 的镜像列由 `migrate_vault_roots` 自动补列，升级不得丢既有数据。
20. **镜像初始化边界**：`vault.seedMirror` 只写镜像目录，**绝不动主落点一个字节**。必须先校验
    镜像目录存在、卷在线且 serial 与配置一致，并拒绝镜像与主落点互相包含（防自我递归复制）。
    使用库根登记的 include/exclude 过滤器；size + mtime（含 `mtimeToleranceMs`）一致即跳过，
    重复运行只补差异。单文件失败记入 errors 后继续其余文件，不回滚已复制的文件。
21. **回收站过期边界**：`vault.recycle.expire` 只清 `vault_nodes` 索引行，**绝不碰磁盘文件**。
    `recycle_keep_days` 默认 30、0 = 关闭；删除时间未知（NULL）的节点跳过。子树中只要存在
    非 applied 的 delete 操作（pending / failed / cancelled）就整棵跳过（磁盘文件尚未删除
    或状态不确定，清索引会留下无法追踪的孤儿）；
    顶层项与其后代一起过期，避免残留半棵子树。软删写入 `deleted_at`，还原（restore/undo）
    清空该字段；`migrate_vault_nodes` 从 delete 操作时间回填旧库，升级不得丢数据。
    GUI 启动 + 每小时、RPC 进程启动时各自动过期一次，配置变更即时生效。

## RPC（sidecar 模式）

- `--rpc`：行分隔 JSON-RPC over stdio；方法面 `sync.preview / sync.start / state.get /
  config.save / history.list·clear·export / filter.test / versions.cleanup / app.info /
  plugin.info / ping / task.cancel`；库模式 `volume.list·probe·register·unregister /
  vault.status·import·list·clear / vault.rename·move·copy·delete·undo·ops /
  materialize.preview·start·cancel / vault.reconcile（task 式）·reconcile.apply /
  vault.recycle.list·restore·purge·expire / vault.search / vault.batch / vault.capacity /
  vault.setMirror / vault.seedMirror`
  （`vault.import`、`materialize.start`、`vault.reconcile`、`vault.seedMirror` 为 task 式：先回 taskId，
  进度走 `task.progress`，再送终态）。
- 协议级集成测试在 `src-tauri/tests/rpc_protocol.rs`（spawn 真 exe，`VINESYNC_DATA_DIR`
  隔离数据目录），库模式在 `src-tauri/tests/vault_protocol.rs`，逻辑操作与物化在
  `src-tauri/tests/vault_ops_protocol.rs`，对账与体验项在
  `src-tauri/tests/vault_extras_protocol.rs`；DTO 变更先改
  `crates/vine-plugin-api/src/rpc.rs` 并跑其测试。

## 编码 / 协作红线

- 中文源文件一律用编辑工具修改，**禁用 PowerShell `Set-Content`/`-replace`**（UTF-8→GBK 损坏）。
- 新增依赖必须进根 `Cargo.toml [workspace.dependencies]`，应用侧写 `{ workspace = true }`；
  `[profile]` 只能在根。
- 协议/清单格式变更需同步 `plugins/vine.sync/plugin.json` 与根 README。
- 不动 `/reports/`；不动其他 app 的目录。
