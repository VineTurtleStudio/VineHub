<h1 align="center">VineSync</h1>

<p align="center">
  <strong>Windows 文件夹镜像同步与备份工具：支持定时、实时监控与逻辑文件库</strong>
</p>

<p align="center">
  <code>本地工具</code> · <code>Tauri 2 + React + Rust</code> · <code>中英双语</code>
</p>

---

**VineSync** 把源文件夹单向镜像到目标文件夹：新增、修改自动同步，删除行为由策略决定，覆盖或删除的旧文件可带时间戳进入版本备份。除传统的「文件夹对镜像」外，还提供「文件库」模式：先在 SQLite 中组织逻辑文件树，确认后物化到硬盘，并支持镜像卷下发。

## 功能特性

### 文件夹对镜像

- **多组文件夹对**：每对可独立启用 / 停用，支持包含 / 排除 glob 过滤器；无权限访问的子树自动跳过，不会误判为删除
- **单向镜像**：以源为准；大小不同直接同步，大小相同但修改时间不同会做 SHA-256 内容确认，内容一致只对齐时间戳不重复复制
- **改名识别**：优先用 Windows 文件索引 + 内容摘要配对，跨卷改用严格内容配对；识别后直接原子重命名，不重新复制
- **安全复制 + 完美校验**（默认开启）：边写边算 SHA-256 → 回读临时文件校验 → 再读源文件确认未改动 → 原子覆盖目标 → 回写修改时间
- **删除策略（三选一）**
  - A. 镜像 + 版本备份（默认）：被删除 / 被覆盖的文件带时间戳移入 `版本备份/` 目录
  - B. 纯镜像：目标与源完全一致
  - C. 只增改不删：删除不传播，覆盖前自动版本备份
- **触发方式**：手动、定时（默认每 10 分钟，可对单个文件夹对覆盖间隔）、实时监控（防抖后自动同步）
- **同步预览**：执行前展示新增 / 更新 / 删除 / 版本备份清单与体积统计
- **日志与通知**：系统托盘常驻、系统通知、SQLite 同步历史
- **进阶能力**：开机自启、单实例、UNC / NAS 路径探测、扫描进度、中英双语、便携版（`vinesync.portable` 标记，数据存放在 `portable_data\`）

### 文件库

- **本地卷注册**：以卷序列号而非盘符标识，盘符漂移免疫
- **逻辑操作**：改名、移动、复制、删除、撤销只改 SQLite 逻辑树与操作日志，不碰磁盘；确认后「物化到硬盘」才真正落盘
- **扫描对账**：只读扫描主落点，列出新增 / 删除 / 修改差异，按勾选写回逻辑树
- **镜像卷下发**：物化成功后按相同相对路径重放到镜像卷；支持初始化镜像与增量补差异
- **回收站、搜索、批量操作与容量面板**：删除为软删，过期索引自动清理，绝不删除磁盘文件

## 技术栈

| 层 | 选型 |
|---|---|
| 应用框架 | Tauri 2 |
| 前端 | React 19 + TypeScript + Vite（内置 i18n） |
| 后端 | Rust（同步引擎、文件监控、调度、托盘、通知） |
| 数据库 | SQLite（rusqlite bundled）：同步历史、状态与文件库索引 |
| 配置 | `config.json`（文件夹对、删除策略、触发方式、主题、语言） |

## 开发与构建

环境要求：Rust stable（MSVC）、Node.js ≥ 18、WebView2、MSVC 构建工具。

```powershell
npm install

npm run tauri dev                  # 开发（前后端热更新）
npm run typecheck                  # 前端类型检查
npm run build                      # 前端构建
npm run tauri build                # 打包 NSIS + MSI 安装包
npm run tauri build -- --no-bundle # 仅产出 release exe
npm run package:portable           # 便携版 zip（需先 tauri build）
powershell -NoProfile -ExecutionPolicy Bypass -File tools\e2e-smoke.ps1  # E2E 冒烟
```

打包时 Tauri 会从 GitHub 下载 NSIS / WiX 工具链并缓存到 `%LOCALAPPDATA%\tauri`；离线环境可手动放置对应版本。

## 目录结构

```text
vineSync/
├── src/                      前端（React + TS）：主页、设置、历史、预览弹窗、i18n
├── src-tauri/
│   └── src/
│       ├── commands.rs       文件夹对、同步、扫描等 Tauri 命令
│       ├── commands_vault.rs 文件库命令（逻辑树、物化、镜像卷）
│       ├── core/             filter / scan / diff / copy / version
│       ├── runtime.rs        同步协调（互斥、排队、进度与通知）
│       ├── trigger.rs        定时调度、notify 实时监控与防抖
│       ├── rpc.rs            宿主桥接（VineHub sidecar）
│       └── storage/          config.json、SQLite、便携路径解析
├── tools/                    图标生成、便携版打包、E2E 冒烟脚本
└── public/                   图标等静态资源
```

## 数据与安全

- 配置位于安装版 `%APPDATA%\studio.vineturtle.vinesync\config.json`，便携版 `<exe>\portable_data\config.json`。
- 复制先写临时文件并回读校验，通过后原子改名，断电或中断不会损坏目标文件。
- 文件库操作默认只改索引，删除为软删；回收站与对账均不修改磁盘文件。
- 日志与历史保存在本地 SQLite，不上传任何数据。

## 许可

MIT（VineTurtleStudio 内部项目）。