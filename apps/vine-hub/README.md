<h1 align="center">VineHub · 宿主主面板</h1>

<p align="center">
  <strong>把一组文件类工具收进同一个窗口，同时保留每个工具的独立运行能力</strong>
</p>

<p align="center">
  <code>本地工具</code> · <code>Tauri 2 + Rust + React</code>
</p>

---

**VineHub** 是 VineHub monorepo 的宿主程序：单窗口 + iframe 面板 + sidecar 插件调度。插件化只是给每个工具增加「被宿主编排」的能力，不是把它变成宿主的附庸——宿主不存在时，每个工具照常双击运行。

架构与协议文档见上级目录的 `docs/`（`architecture.md` 总体方案、`bridge-spec.md` iframe 桥 v1）；插件接口定义见 `crates/vine-plugin-api`，宿主核心见 `crates/vine-host-core`。

## 功能

- **插件列表**：侧边栏由 registry 动态生成，点击进入插件详情
- **插件详情**：查看路径、覆盖插件目录、诊断日志、卸载插件
- **任务中心**：跨插件的任务列表、进度、取消与重试
- **设置**：插件目录、语言、主题等宿主级选项

## 开发

```powershell
npm install
npm run tauri dev                        # 开发窗口（开发期回退到仓库根 plugins/ 作为插件源）
npm run typecheck                        # tsc --noEmit
cargo build -p vine-hub
cargo test  -p vine-hub
cargo clippy -p vine-hub --all-targets   # 要求零警告
```

## 插件目录与发现

- **开发期**：优先使用仓库根 `plugins/`（第一方 manifest，entry 指向 workspace `target/` 下的 exe）。
- **安装版**：`%APPDATA%\VineHub\plugins\`，首次启动时从安装目录 `resources` 播种第一方 manifest；可在数据库 `settings[plugins.dir]` 覆盖。
- **入口解析顺序**：绝对路径 > 插件目录相对路径 > 设置页路径覆盖 > 安装版 exe 目录（externalBin 布局）。
- **故障隔离**：单个插件解析失败只影响自己（标为「不可用」并显示原因），不影响其他插件。

## 插件包（`.vpkg`）

`.vpkg` 是一个 zip 包，内含：

```text
plugin.json        清单（schemaVersion 1；结构校验含 apiVersion 兼容门禁）
manifest.sha256    sha256sum 风格校验清单：<64位hex> <path>，覆盖包内除自身外的全部文件
<其余文件树>        入口 exe、面板 dist、图标等
```

导入流程「先验后动」：清单覆盖完整性、逐文件 sha256、路径安全（拒绝 zip-slip、绝对路径、`..`）、解压总量 2 GiB 上限 → 全部通过后才解压到暂存目录 → 校验入口存在 → 原子换名替换旧版（失败自动回滚，旧版保留）。

安装版支持在插件详情页卸载：删除插件目录，可选同时清理宿主侧 stderr 日志与登记记录（任务历史保留）。

## 桌面安装包

```powershell
powershell -ExecutionPolicy Bypass -File tools\package-desktop.ps1
```

脚本依次完成：编译 release sidecar → 复制为 `src-tauri/binaries/{exe}-x86_64-pc-windows-msvc.exe` → 构建四个 Web 面板并拷入插件资源目录 → 生成安装版 manifest → 调用 `tauri build` 产出安装包。

> 注意：`tauri.bundle.conf.json` 的 `bundle.targets` 目前只有 `["nsis"]`，所以实际只产出 NSIS 安装包；仍写着「NSIS + MSI」的打包脚本提示文字是旧描述。需要 MSI 时把 `targets` 改回 `["nsis", "msi"]` 并准备好 WiX 工具链。

- bundle 配置位于 `tauri.bundle.conf.json` overlay，日常 `cargo build` 不校验 externalBin，仅打包时启用。
- 首次打包时 Tauri 会从 GitHub 下载 NSIS / WiX 工具链并缓存到 `%LOCALAPPDATA%\tauri`；离线环境可手动放置（文件哈希需与 tauri-bundler 内置值一致）。
- 安装版布局：主程序与第一方 sidecar exe 同目录；`plugins/` 资源目录只含第一方 manifest，首次启动时播种到 `%APPDATA%\VineHub\plugins\`（只补缺失，不覆盖已有内容）。

## 常见问题

**杀毒软件误报 sidecar**：未签名的 sidecar exe 可能被 Windows Defender 或第三方杀软拦截。启动失败且错误为「拒绝访问 / os error 5 / Access is denied」时，请把对应 exe 加入白名单，网络下载的文件先解除锁定（属性 → 解除锁定）。

## 许可

MIT（VineTurtleStudio 内部项目）。