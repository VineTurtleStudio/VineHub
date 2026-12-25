<div align="center">

🍇 **葡叶酱 · VineTurtle Studio**

# VineHub · 藤巢

**把一堆文件类工具收进一个主面板，同时保留每个工具的独立运行能力**

`本地工具` · `现役` · `Tauri 2 + React + Rust`

<a href="#-简体中文">简体中文</a> ·
<a href="#-繁體中文">繁體中文</a> ·
<a href="#-english">English</a> ·
<a href="#-日本語">日本語</a>

[![CI](https://github.com/VineTurtleStudio/VineHub/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/VineTurtleStudio/VineHub/actions/workflows/ci.yml)

</div>

---

## 🇨🇳 简体中文

VineHub 是一个 **monorepo（Cargo workspace + 多个 Vite 前端）**：里面既有一个统一主面板 `vine-hub`，也有一组各自独立可运行的桌面工具。

插件化只是给每个工具**增加「被宿主编排」的能力**，不是把它变成宿主的附庸——hub 不存在时，每个工具照常双击运行。

### 包含的应用

| 应用 | 做什么 | 形态 |
|---|---|---|
| **VineHub** | 宿主主面板：单窗口 + iframe 面板 + sidecar 插件调度 | Tauri 2 + React 19 |
| **VinePulse** | 文件损坏检测（图片 / 音视频 / 文档 / 压缩包 / 数据库，支持哈希清单比对与盲检） | Tauri 2 |
| **VinePress** | 文件整理与批量归档（识别 9 类目录，按最小压缩单位批量导出） | Tauri 2 + Rust + TS |
| **VineSync** | Windows 文件夹同步备份（镜像式同步） | Tauri 2 + React + Rust |
| **VineCurator** | 本地媒体资产管理（层级分类、标签、智能集合、全文检索） | Tauri 2 + TS |
| **VineSeal** | 复制 / 移动后哈希校验（「转移即校验」，校验不过绝不删源） | Rust 单 exe |
| **VineFerry** | 文件摆渡：类资源管理器的双栏面板 + 转移校验 | Rust + egui |
| **VineCursor** | 光标 / 指针编辑（开发中） | Tauri 2 |

### 环境要求

| 依赖 | 版本 |
|---|---|
| Node.js | ≥ 20（建议 20 / 22 LTS） |
| Rust | ≥ 1.85（workspace 使用 `edition = "2024"`） |
| 系统 | Windows 10/11（需 WebView2 + MSVC 生成工具）已在本机验证；macOS 13+ / Ubuntu 22+ 尚未验证（见下方平台支持） |

> Windows 上 Rust 的 MSVC 工具链会自动探测 VS Build Tools 与 Windows SDK，无需手动跑 `vcvars64.bat`。

> CI：GitHub Actions 在 `windows-latest` 上执行质量门禁（5 个前端包 `npm ci` + `npm run build`，然后 `cargo test --workspace`）。工作流已配置，首次运行结果待 CI 验证；打包与 `rustfmt` / `clippy` 不在 CI 阻断范围内。

### 平台支持

目前只有 **Windows 10/11** 做过本机验证。macOS / Linux 尚未验证——只有部分 crate 保留了非 Windows 的代码分支，不代表已支持。

| 应用 | Windows 10/11 | macOS / Linux | 说明 |
|---|---|---|---|
| VineHub | 本机已验证 | 未验证 | 含 Windows 专属代码（进程 Job Object 等） |
| VinePulse | 本机已验证 | 未验证 | 含 Windows 专属分支 |
| VinePress | 本机已验证 | 未验证 | 含 Windows 专属分支（文件操作、扫描） |
| VineSync | 本机已验证 | 未支持 | Windows 专用：文件夹镜像同步；打包目标仅 nsis / msi |
| VineCurator | 本机已验证 | 未验证 | 含 Windows 专属分支（OCR、缩略图、外部工具） |
| VineCursor | 本机已验证（开发中） | 未验证 | 代码中未见 Windows 专属分支，但也没有在其他平台构建过 |
| VineSeal | 本机已验证 | 未验证 | 单 exe；依赖 `windows-sys` |
| VineFerry | 已封存 | — | 由 VineSeal 接替，不在 Cargo workspace 内 |

「本机已验证」= 在 Windows 开发机上跑过 `cargo test --workspace`（以及对应前端包的 `npm run build`）；「未验证」= 未测试、未构建。

### 快速开始

克隆后先确认 Rust 侧能整体编译：

```bash
cargo build
```

然后进入你想跑的应用，安装前端依赖并启动开发模式：

```bash
cd apps/vine-hub
npm install
npm run tauri dev
```

其他应用同理（`apps/vinePulse`、`apps/vinePress`、`apps/vineSync`、`apps/vineCurator`、`apps/VineCursor`）。打包：

```bash
npm run tauri build
```

### 仓库结构

```
apps/            各个应用（每个是独立的 Tauri 工程）
  vine-hub/        宿主主面板
  vinePulse/  vinePress/  vineSync/  vineCurator/
  vineSeal/   vineFerry/  vineCursor/
crates/
  vine-host-core/  宿主核心（面板管理、插件生命周期）
  vine-plugin-api/ 插件接口定义（JSON-RPC over stdio）
plugins/         插件包（.vpkg，开发期可直接放目录）
docs/            架构与桥接协议文档
```

### 插件是怎么工作的

- 运行时**全 sidecar**：插件是独立进程，通过 **JSON-RPC over stdio** 通信，崩溃不会带走宿主
- 插件 UI 走 **iframe 隔离**，因此插件前端用什么框架都行
- 插件分发是一个 zip（`.vpkg`），开发期直接放目录即可
- 接口定义见 `crates/vine-plugin-api`，协议说明见 `docs/bridge-spec.md`

### 常见问题

- **`cargo build` 报链接错误**：确认已安装 VS Build Tools 的 C++ 生成工具与 Windows SDK
- **`npm run tauri dev` 打不开窗口**：先在应用目录执行 `npm install`，并确认 Node ≥ 20
- **只想用某一个工具**：直接进它的目录 `npm run tauri dev`，不需要启动 hub

## 🇹🇼 繁體中文

VineHub 是一個 **monorepo（Cargo workspace + 多個 Vite 前端）**：裡面既有一個統一面板 `vine-hub`，也有一組可各自獨立執行的桌面工具。

外掛化只是替每個工具**加上「被宿主編排」的能力**，不是讓它變成宿主的附屬品——hub 不存在時，每個工具照常雙擊執行。

### 包含的應用程式

| 應用 | 功能 | 形式 |
|---|---|---|
| **VineHub** | 宿主主面板：單視窗 + iframe 面板 + sidecar 外掛調度 | Tauri 2 + React 19 |
| **VinePulse** | 檔案損壞偵測（圖片 / 影音 / 文件 / 壓縮檔 / 資料庫） | Tauri 2 |
| **VinePress** | 檔案整理與批次歸檔（辨識 9 類目錄） | Tauri 2 + Rust + TS |
| **VineSync** | Windows 資料夾同步備份（鏡像式） | Tauri 2 + React + Rust |
| **VineCurator** | 本機媒體資產管理（分類、標籤、智慧集合、全文檢索） | Tauri 2 + TS |
| **VineSeal** | 複製 / 移動後雜湊校驗（校驗失敗絕不刪除來源） | Rust 單 exe |
| **VineFerry** | 檔案擺渡：類檔案總管的雙欄面板 + 轉移校驗 | Rust + egui |
| **VineCursor** | 游標 / 指標編輯（開發中） | Tauri 2 |

### 環境需求

| 依賴 | 版本 |
|---|---|
| Node.js | ≥ 20（建議 20 / 22 LTS） |
| Rust | ≥ 1.85（workspace 使用 `edition = "2024"`） |
| 系統 | Windows 10/11（WebView2 + MSVC 工具）已在本機驗證；macOS 13+ / Ubuntu 22+ 尚未驗證（見下方平台支援） |

> CI：GitHub Actions 在 `windows-latest` 上執行品質門禁（5 個前端套件 `npm ci` + `npm run build`，接著 `cargo test --workspace`）。工作流程已設定，首次執行結果待 CI 驗證；打包與 `rustfmt` / `clippy` 不在 CI 阻斷範圍內。

### 平台支援

目前只有 **Windows 10/11** 做過本機驗證。macOS / Linux 尚未驗證——只有部分 crate 保留了非 Windows 的程式碼分支，不代表已支援。

| 應用程式 | Windows 10/11 | macOS / Linux | 說明 |
|---|---|---|---|
| VineHub | 本機已驗證 | 未驗證 | 含 Windows 專屬程式碼（行程 Job Object 等） |
| VinePulse | 本機已驗證 | 未驗證 | 含 Windows 專屬分支 |
| VinePress | 本機已驗證 | 未驗證 | 含 Windows 專屬分支（檔案操作、掃描） |
| VineSync | 本機已驗證 | 不支援 | Windows 專用：資料夾鏡像同步；打包目標僅 nsis / msi |
| VineCurator | 本機已驗證 | 未驗證 | 含 Windows 專屬分支（OCR、縮圖、外部工具） |
| VineCursor | 本機已驗證（開發中） | 未驗證 | 程式碼中未見 Windows 專屬分支，但也沒有在其他平台建置過 |
| VineSeal | 本機已驗證 | 未驗證 | 單一 exe；相依 `windows-sys` |
| VineFerry | 已封存 | — | 由 VineSeal 接替，不在 Cargo workspace 內 |

「本機已驗證」= 在 Windows 開發機上跑過 `cargo test --workspace`（以及對應前端套件的 `npm run build`）；「未驗證」= 未測試、未建置。

### 快速開始

```bash
cargo build
```

```bash
cd apps/vine-hub
npm install
npm run tauri dev
```

打包：`npm run tauri build`

### 倉庫結構

```
apps/            各應用（各自獨立的 Tauri 專案）
crates/          vine-host-core（宿主核心）、vine-plugin-api（外掛介面）
plugins/         外掛包（.vpkg）
docs/            架構與橋接協定文件
```

### 外掛運作方式

- 執行時**全 sidecar**：外掛是獨立行程，以 **JSON-RPC over stdio** 通訊，崩潰不會拖垮宿主
- 外掛 UI 以 **iframe 隔離**，前端框架不限
- 外掛以 zip（`.vpkg`）分發，開發期直接放目錄即可

## 🇬🇧 English

VineHub is a **monorepo (Cargo workspace + several Vite front ends)**: a unified host shell called `vine-hub`, plus a set of desktop tools that each still run on their own.

Plugins only **add the ability to be orchestrated by the host** — they never become dependent on it. If the hub is not running, every tool still launches standalone.

### What's inside

| App | Purpose | Stack |
|---|---|---|
| **VineHub** | host shell: single window, iframe panels, sidecar plugin scheduling | Tauri 2 + React 19 |
| **VinePulse** | file corruption detection (images / audio / video / documents / archives / databases) | Tauri 2 |
| **VinePress** | file organisation and batch archiving (9 folder archetypes) | Tauri 2 + Rust + TS |
| **VineSync** | Windows folder mirror-backup | Tauri 2 + React + Rust |
| **VineCurator** | local media asset manager (hierarchy, tags, smart collections, full-text search) | Tauri 2 + TS |
| **VineSeal** | hash verification after copy / move — never deletes the source on mismatch | single Rust exe |
| **VineFerry** | file ferry: explorer-like two-pane panel with transfer verification | Rust + egui |
| **VineCursor** | cursor / pointer editor (in progress) | Tauri 2 |

### Requirements

| Dependency | Version |
|---|---|
| Node.js | ≥ 20 (20 / 22 LTS recommended) |
| Rust | ≥ 1.85 (workspace uses `edition = "2024"`) |
| OS | Windows 10/11 (WebView2 + MSVC build tools), verified locally; macOS 13+ / Ubuntu 22+ not verified yet (see Platform support below) |

> CI: GitHub Actions runs the quality gate on `windows-latest` (5 frontend packages `npm ci` + `npm run build`, then `cargo test --workspace`). The workflow is configured but awaiting its first CI run; packaging and `rustfmt` / `clippy` are not enforced in CI yet.

### Platform support

Only **Windows 10/11** has been verified locally so far. macOS / Linux are not verified yet — a few crates keep non-Windows code branches, but that does not mean they are supported.

| App | Windows 10/11 | macOS / Linux | Notes |
|---|---|---|---|
| VineHub | Verified locally | Not verified | Contains Windows-specific code (process Job Objects, etc.) |
| VinePulse | Verified locally | Not verified | Contains Windows-specific branches |
| VinePress | Verified locally | Not verified | Contains Windows-specific branches (file operations, scanning) |
| VineSync | Verified locally | Not supported | Windows-only: folder mirror sync; bundle targets are nsis / msi only |
| VineCurator | Verified locally | Not verified | Contains Windows-specific branches (OCR, thumbnails, external tools) |
| VineCursor | Verified locally (in development) | Not verified | No Windows-specific branches found, but never built on other platforms |
| VineSeal | Verified locally | Not verified | Single exe; depends on `windows-sys` |
| VineFerry | Archived | — | Superseded by VineSeal; not part of the Cargo workspace |

"Verified locally" = `cargo test --workspace` (plus the app's frontend `npm run build`) was run on a Windows dev machine; "Not verified" = not tested or built.

### Quick start

```bash
cargo build
```

```bash
cd apps/vine-hub
npm install
npm run tauri dev
```

Build a release bundle with `npm run tauri build`.

### Layout

```
apps/            one Tauri project per app
crates/          vine-host-core (host logic), vine-plugin-api (plugin contract)
plugins/         plugin packages (.vpkg)
docs/            architecture and bridge protocol
```

### How plugins work

- **Everything is a sidecar**: plugins are separate processes talking **JSON-RPC over stdio**, so a crash cannot take down the host
- Plugin UIs run in **isolated iframes**, so any front-end framework works
- Plugins ship as a zip (`.vpkg`); during development you can just drop a folder in

### Troubleshooting

- **Linker errors on `cargo build`** — install the C++ build tools and Windows SDK from VS Build Tools
- **`npm run tauri dev` shows no window** — run `npm install` inside the app folder and check Node ≥ 20
- **Only need one tool** — run it from its own folder; the hub is not required

## 🇯🇵 日本語

VineHub は **monorepo（Cargo workspace + 複数の Vite フロントエンド）** です。統合パネル `vine-hub` と、単体でも動くデスクトップツール群をまとめています。

プラグイン化は各ツールに**ホストから編成される能力を追加するだけ**で、依存関係を作るものではありません。hub がなくても各ツールはそのまま起動できます。

### 収録アプリ

| アプリ | 役割 | 構成 |
|---|---|---|
| **VineHub** | ホストパネル（単一ウィンドウ + iframe パネル + sidecar プラグイン） | Tauri 2 + React 19 |
| **VinePulse** | ファイル破損検査（画像 / 音声動画 / 文書 / 圧縮 / DB） | Tauri 2 |
| **VinePress** | ファイル整理と一括アーカイブ（9 種類のフォルダを判定） | Tauri 2 + Rust + TS |
| **VineSync** | Windows フォルダのミラー同期バックアップ | Tauri 2 + React + Rust |
| **VineCurator** | ローカルメディア管理（階層・タグ・スマートコレクション・全文検索） | Tauri 2 + TS |
| **VineSeal** | コピー / 移動後のハッシュ検証（不一致なら元を消さない） | Rust 単体 exe |
| **VineFerry** | ファイル運搬：エクスプローラー風 2 ペイン + 転送検証 | Rust + egui |
| **VineCursor** | カーソル / ポインター編集（開発中） | Tauri 2 |

### 必要なもの

| 依存 | バージョン |
|---|---|
| Node.js | ≥ 20（20 / 22 LTS 推奨） |
| Rust | ≥ 1.85（`edition = "2024"`） |
| OS | Windows 10/11（WebView2 + MSVC ビルドツール）はローカル検証済み。macOS 13+ / Ubuntu 22+ は未検証（下記「プラットフォーム対応」参照） |

> CI：GitHub Actions が `windows-latest` で品質ゲート（5 つのフロントエンドパッケージの `npm ci` + `npm run build`、続いて `cargo test --workspace`）を実行します。ワークフローは設定済みで、初回実行の結果は CI で検証待ちです。パッケージングと `rustfmt` / `clippy` は CI のブロッキング対象ではありません。

### プラットフォーム対応

現時点で **Windows 10/11** のみがローカル検証済みです。macOS / Linux は未検証で、一部の crate に非 Windows 向けのコード分岐が残っているだけであり、対応を意味するものではありません。

| アプリ | Windows 10/11 | macOS / Linux | 備考 |
|---|---|---|---|
| VineHub | ローカル検証済み | 未検証 | Windows 専用コードあり（プロセスの Job Object など） |
| VinePulse | ローカル検証済み | 未検証 | Windows 専用の分岐あり |
| VinePress | ローカル検証済み | 未検証 | Windows 専用の分岐あり（ファイル操作、スキャン） |
| VineSync | ローカル検証済み | 非対応 | Windows 専用：フォルダーのミラー同期。バンドル対象は nsis / msi のみ |
| VineCurator | ローカル検証済み | 未検証 | Windows 専用の分岐あり（OCR、サムネイル、外部ツール） |
| VineCursor | ローカル検証済み（開発中） | 未検証 | Windows 専用の分岐は見当たらないが、他プラットフォームでのビルド実績なし |
| VineSeal | ローカル検証済み | 未検証 | 単体 exe、`windows-sys` に依存 |
| VineFerry | アーカイブ済み | — | VineSeal に引き継ぎ、Cargo workspace 外 |

「ローカル検証済み」= Windows 開発機で `cargo test --workspace`（および該当アプリのフロントエンド `npm run build`）を実行したもの。「未検証」= テストもビルドも未実施。

### クイックスタート

```bash
cargo build
```

```bash
cd apps/vine-hub
npm install
npm run tauri dev
```

リリースビルドは `npm run tauri build`。

### 構成

```
apps/            各アプリ（Tauri プロジェクト）
crates/          vine-host-core（ホスト本体）、vine-plugin-api（プラグイン仕様）
plugins/         プラグインパッケージ（.vpkg）
docs/            アーキテクチャとブリッジ仕様
```

### プラグインの仕組み

- **すべて sidecar**：プラグインは別プロセスで **JSON-RPC over stdio** により通信。クラッシュしてもホストは落ちません
- プラグイン UI は **iframe 分離**。フロントエンドのフレームワークは自由
- 配布は zip（`.vpkg`）。開発中はフォルダを置くだけ

### よくある問題

- **`cargo build` でリンクエラー** — VS Build Tools の C++ と Windows SDK をインストール
- **`npm run tauri dev` で窓が出ない** — アプリのフォルダで `npm install`、Node ≥ 20 を確認
- **1 つのツールだけ使いたい** — そのフォルダで直接起動すれば hub は不要
---

## 许可 / License

本项目以 [MIT](./LICENSE) 许可证发布。

Licensed under the [MIT License](./LICENSE).
