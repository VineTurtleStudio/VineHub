<h1 align="center">VineCurator</h1>

<p align="center">
  <strong>本地优先的媒体库索引与策展工具</strong>
</p>

<p align="center">
  <code>本地工具</code> · <code>Tauri 2 + Rust + TypeScript</code> · <code>SQLite FTS5</code>
</p>

---

**VineCurator** 用来统一管理本机与外置盘上的音乐、视频、电子书、图册和扫描本：只读扫描原始目录，把元数据索引到本地 SQLite，提供层级分类、标签、智能集合、全文检索、重复检测、OCR 队列、缩略图与备份。原始媒体文件永远只读，不修改、不删除。

## 功能

- **多根目录索引**：可登记多个媒体根目录，以相对路径存储条目；外置盘换盘符可在设置里重定向，索引不失效
- **增量扫描**：首轮只记录大小与 mtime 指纹，完整 SHA-256 交由后台任务按需计算，支持进度事件与断点续扫
- **元数据**：调用 ffprobe / ExifTool 读取音视频与图片信息，只读导入 beets、Calibre 的现有媒体库
- **分类、标签与智能集合**：树形分类、受控标签词表（含同义词与合并）、规则自动打标、按目录结构自动分类；智能集合使用白名单查询构建
- **全文检索**：SQLite FTS5 索引标题、标签、备注、OCR 文本，支持搜索高亮与命令面板（`Ctrl+K`）
- **浏览与预览**：分类树 / 虚拟滚动列表 / 封面网格 / 详情面板联动，支持键盘导航、批量编辑、灯箱预览图片与视频
- **重复检测**：先按大小分组，再以部分哈希与完整哈希两阶段确认，只读报告，不自动删除
- **OCR 队列**：调用 OCRmyPDF + Tesseract 处理 PDF，识别文本写入索引并可检索，原始文件保持不变
- **备份与迁移**：SQLite 元数据快照（`VACUUM INTO`）、可选 restic 推送、标签与分类 JSON 导入导出
- **本地账号与审计**：本地管理员登录（Argon2），写操作全部记入审计日志

## 技术栈

| 层 | 选型 |
|---|---|
| 桌面框架 | Tauri 2（Rust 后端） |
| 前端 | 零框架 TypeScript + Vite |
| 数据库 | SQLite 3 + FTS5（rusqlite + r2d2 连接池，WAL） |
| 后台任务 | 后台线程 + JobState 单飞 + 进度事件 |
| 外部工具 | ffprobe、ffmpeg、ExifTool、beets、Calibre、OCRmyPDF + Tesseract（缺失时降级，不崩溃） |

## 开发与构建

```powershell
npm install
npm run tauri dev          # 开发模式（前端端口 5175）
npm run tauri build        # 打包桌面应用
npm run lint               # tsc --noEmit
npm run fmt                # prettier 格式化
cd src-tauri; cargo test   # Rust 单元与集成测试
```

## 目录结构

```text
vineCurator/
├── src-tauri/
│   ├── src/
│   │   ├── commands.rs          Tauri 命令桥接
│   │   ├── db/                  连接池、迁移、仓储
│   │   ├── scan/ meta/          扫描与元数据纯逻辑
│   │   ├── categories.rs / tags.rs / smart.rs / rules.rs
│   │   ├── browse.rs / fts.rs / shell.rs
│   │   ├── tasks.rs / thumbs.rs / dupes.rs / ocr.rs / backup.rs / port.rs
│   │   └── auth.rs / audit.rs / autocat.rs
│   ├── migrations/              顺序 SQL 迁移（只增不改）
│   └── tests/                   迁移、扫描、元数据、检索、OCR、备份等测试
├── src/
│   ├── main.ts / api.ts / state.ts / ui.ts / layout.ts / menu.ts / settings.ts
│   ├── features/                分类树、集合与打标
│   └── styles/
├── docs/                        架构、迁移与同步说明
└── collab/                      远端协作设计占位（暂缓）
```

## 设计约定

- **只读不变量**：对原始媒体文件没有任何修改或删除命令，仅提供打开与定位；删除类操作只针对索引。
- **存储与检索分离**：媒体留在原盘，索引数据库放本地 AppData，派生数据（缩略图、OCR 副本）独立目录，可整目录删除重建。
- **本地优先**：离线可用，SQLite 为唯一真相源；迁移只增不改。

## 许可

MIT（VineTurtleStudio 内部项目）。