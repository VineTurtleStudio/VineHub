<h1 align="center">VinePress（藤压）</h1>

<p align="center">
  <strong>面向个人媒体库的文件整理与批量归档工具</strong>
</p>

<p align="center">
  <code>本地工具</code> · <code>Tauri 2 + Rust + TypeScript</code>
</p>

---

**VinePress** 把分散在多层文件夹里的专辑、小说、图册、漫画、乐谱、演唱会视频等资料，识别成可编辑的归档项目，批量生成说明文件，并按「最小压缩单位」批量压缩导出。输出目录镜像原始相对路径，适合长期归档与上传网盘前的整理。

## 功能特性

- **智能识别**：递归扫描目录，自动区分「内容单位」与「分类容器」，内置专辑、小说、图册、漫画、乐谱、演唱会、视频、资料、其它 9 种类型
- **手动修正**：支持强制为单位、强制为容器、拆分复合文件夹、并入上级、恢复自动识别与目录重命名，覆盖规则随项目保存
- **项目管理**：项目以 `vinepress.json` 持久化，支持批量编辑、搜索、类型筛选与排序
- **自动填充元数据**：从目录名、已有说明文件、音频标签（FLAC Vorbis / ID3v2 / WAV LIST-INFO）、CUE 与 README 推断标题、艺人、日期、厂牌、品番、曲目等；逐条给出提案，用户确认后才写入
- **说明文件**：专辑信息、资料信息、作品信息三种模板，批量生成 `<单位名>.txt`；支持字段级对比与批量核对（只读）
- **文件面板**：在项目根目录内浏览、打开、定位、新建、重命名、移入回收站、复制与移动文件
- **重复文件查找**：按大小分组再做全文 SHA-256 确认，只读报告，删除走系统回收站
- **批量压缩导出**：每个单位一个压缩包，输出路径镜像原始相对路径；支持 RAR（密码、注释、900 MiB 分卷）与 ZIP（内置实现）；导出前自检、可取消、可续跑
- **导出清单与增量**：生成 `vinepress-manifest.json` 记录每个压缩包的大小、时间、SHA-256 与内容指纹；支持完整性校验与未变动单位增量跳过
- **封面与体验**：条目封面缩略图（命名图 → 内嵌封面 → 目录内最大图）、命令面板（`Ctrl+K`）、全局搜索（`Ctrl+Shift+F`）、高级筛选、可调布局、深浅主题、中英文界面
- **命名检查**：按 Windows / 百度网盘 / 阿里云盘 / 天翼云盘 / 通用网盘 / 对象存储六档规则检查并批量修复文件名

## 识别规则概览

扫描根目录视为容器，自上而下递归判定每个目录：

1. 含内容文件 → 判定为单位（叶子），停止下钻
2. 无子目录且含非系统文件（含 `.txt`）→ 单位；仅系统文件或空目录 → 忽略
3. 名称是类别词容器（画集、漫画、小说、CG、乐谱、电子书等）→ 继续下钻
4. 子目录名全部是碟片 / 分卷名（Type-A、通常盤、Disc N、Vol.NN、Scan 等）→ 母文件夹单位
5. 其它情况 → 容器，继续下钻

说明文件（`.txt`）、`desktop.ini`、`.log`、`.bat`、`.bak`、`.cfg`、`.ini`、`Thumbs.db` 与空目录不计入内容文件。

## 开发与构建

```bash
npm install
npm run tauri dev          # 开发（Vite + Tauri 热更新）
npm run build              # 前端构建 → dist/
npm run tauri build        # 打包桌面应用
npx tsc --noEmit           # 前端类型检查
cd src-tauri && cargo test # Rust 单元测试与识别规则回归
```

环境要求：Node.js ≥ 18、Rust stable（MSVC 工具链）、WebView2。导出 RAR 需要本机安装 WinRAR（`Rar.exe`）；选择 ZIP 格式则不需要外部工具。

## 目录结构

```text
vinePress/
├── index.html                前端入口
├── src/                      前端（零框架 TypeScript + Vite）
│   ├── main.ts / api.ts / state.ts / ui.ts
│   ├── menu.ts / layout.ts / settings.ts / styles.css
└── src-tauri/
    ├── src/
    │   ├── commands.rs       Tauri 命令桥接
    │   ├── scan/             目录扫描、文件统计与识别规则
    │   ├── detect.rs         单位 / 容器树判定
    │   ├── meta.rs           自动填充、说明文件解析与封面提取
    │   ├── naming.rs         命名规则检查与批量修复
    │   ├── kindx.rs          说明文件索引与只读比对
    │   ├── fsops.rs          文件浏览与根目录内文件操作
    │   ├── dupes.rs          重复文件查找
    │   ├── notes.rs          说明文件模板与渲染
    │   ├── project.rs        项目模型与 JSON 持久化
    │   ├── archive.rs        压缩工具链探测与导出执行
    │   ├── export.rs         导出计划、分卷、密码标签与清单写入
    │   ├── manifest.rs       导出清单与完整性校验
    │   └── rpc.rs            VineHub sidecar 接口
    └── tauri.conf.json
```

纯逻辑模块（`scan` / `detect` / `meta` / `fsops` / `notes` / `export` / `project` / `dupes` / `manifest`）零 Tauri 依赖，可直接用 `cargo test` 覆盖；`commands.rs` 只负责序列化、任务互斥与路径校验，所有写操作被限制在项目根目录内。

## 说明

- **源文件安全**：删除类操作一律移入系统回收站；写操作带有根目录前缀校验，且拒绝把目标放在源目录内部。
- **导出安全**：导出前自动自检（RAR 缺失、目录不存在、密码方案失效、输出根不可写等）；覆盖模式先把旧包改名备份，成功后才删除。

## 许可

MIT（VineTurtleStudio 内部项目）。