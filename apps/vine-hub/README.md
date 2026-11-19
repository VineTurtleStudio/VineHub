# vine-hub · VineHub 宿主主面板

VineTurtleStudio 文件类工具的统一入口：单窗口 + iframe 面板 + sidecar 插件调度。
每个插件仍是独立可运行的程序（独立运行能力 100% 保留）；hub 只增加「被编排」的能力。

架构与协议文档见仓库根 `docs/`（`architecture.md` 总体方案、`bridge-spec.md` iframe 桥 v1）；
插件接口定义见 `crates/vine-plugin-api`，宿主核心见 `crates/vine-host-core`。

## 开发

```powershell
npm install
npm run tauri dev      # 开发窗口（dev 期自动回退到仓库根 plugins/ 目录作为插件源）
npm run typecheck      # tsc --noEmit
cargo build -p vine-hub
cargo test  -p vine-hub
cargo clippy -p vine-hub --all-targets   # 必须零警告
```

界面：侧边栏（registry 动态生成）→ 插件详情（路径覆盖 / 诊断日志 / 卸载）、
任务中心（跨插件任务列表 / 进度 / 取消 / 重试）、设置。

## 插件目录与发现

- 开发期：优先仓库根 `plugins/`（7 份第一方 manifest，entry 指向 workspace `target/` 下的 exe）。
- 安装版：`%APPDATA%\VineHub\plugins\`，首次启动从安装目录 resources 播种第一方 manifest；
  可在数据库 `settings[plugins.dir]` 覆盖。
- 入口解析顺序：绝对路径 > 插件目录相对 > 设置页路径覆盖 > 安装版 exe 目录（externalBin 布局）。
- 单插件解析失败只影响自己（标「不可用」并显示原因），不影响其他插件。

## `.vpkg` 插件包（P4.1）

`.vpkg` = zip，内含：

```
plugin.json        清单（schemaVersion 1；结构校验含 apiVersion 兼容门禁）
manifest.sha256    sha256sum 风格校验清单：<64位hex> <path>，覆盖包内除自身外的全部文件
<其余任意文件树>    入口 exe、面板 dist、图标等
```

导入时**先验后动**：清单覆盖完整性（包内文件 ⊆ 清单 且 清单 ⊆ 包内文件）、逐文件 sha256、
路径安全（拒绝 zip-slip / 绝对路径 / `..`）、解压总量 2 GiB 上限 → 全部通过后才解压到
暂存目录 → 入口存在性校验 → 原子换名替换旧版（失败自动回滚，旧版原样保留）。

安装版还支持**卸载**（插件详情页）：删除插件目录，可选同时清理宿主侧 stderr 日志与登记记录
（任务历史保留）。

## 桌面安装包（P4.2）

```powershell
powershell -ExecutionPolicy Bypass -File tools\package-desktop.ps1
# 1. cargo build --release 六个 sidecar
# 2. exe → src-tauri/binaries/{exe}-x86_64-pc-windows-msvc.exe（externalBin 命名约定）
# 3. 四个 web 面板 npm build，dist 拷入 src-tauri/resources/plugins/{id}/dist
# 4. 依据仓库 plugins/ 生成安装版 manifest（entry → 裸 exe 文件名；vinePulse 用原生面板不声明 dist）
# 5. npm run tauri build -- --config src-tauri\tauri.bundle.conf.json → NSIS + MSI
```

- bundle 配置放在 `tauri.bundle.conf.json` overlay：日常 dev 构建（`cargo build`）不校验
  externalBin 存在性，只有打包时通过 `--config` 合并启用。
- vine.ferry 已封存，不打包。首次打包 Tauri 会从 GitHub 下载 NSIS / WiX 工具链缓存到
  `%LOCALAPPDATA%\tauri`；离线环境可手动放置（文件哈希需与 tauri-bundler 内置值一致）。
- 安装版布局：主程序与六个 sidecar exe 同目录；`plugins/` 资源目录仅含第一方 manifest，
  首次启动播种到 `%APPDATA%\VineHub\plugins\`（只补缺失，不覆盖已存在内容）。

## 杀软误报（P4.4）

未签名的 sidecar exe 可能被 Windows Defender / 第三方杀软误拦。启动或拉起失败且错误为
「拒绝访问 / os error 5 / Access is denied」时，界面会给出可行动提示：
把对应 exe 加入白名单（排除项），网络下载的文件先解除「文件锁定」（属性 → 解除锁定）。

## 许可

MIT（VineTurtleStudio 内部项目）。
