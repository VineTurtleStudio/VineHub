<h1 align="center">VineFerry（藤渡）· 已封存</h1>

<p align="center">
  <strong>类资源管理器的文件复制 / 移动与转移后哈希校验工具</strong>
</p>

<p align="center">
  <code>本地工具</code> · <code>已归档</code> · <code>Rust + egui</code>
</p>

---

> **这是存档项目，不再维护。** vineFerry 已从 VineHub workspace 的 members 中移除，`cargo build` / `cargo test` 不再编译本项目。后继项目为 [VineSeal](../vineSeal/README.md)：只保留「转移即校验、校验不过绝不删源」的核心能力，以单窗口极简 GUI + CLI + VineHub 插件的形式实现，不再做文件管理功能。

## 当时的功能

- **文件管理面板**：左侧导航树（快速访问、驱动器、目录树）+ 右侧文件区，支持单栏 / 双栏、多标签页、地址栏面包屑与历史、只读预览窗格
- **文件操作**：复制、移动、重命名、新建文件夹、删除到回收站，支持拖放与系统剪贴板
- **转移即校验**：边写边计算源哈希 → 回读目标校验 → 原子重命名；移动时校验通过才删除源
- **校验与清单**：支持 SHA-256 / xxHash3 / CRC32 / MD5，生成与校验 `.sha256` / `.md5` / `.sfv` 清单，可与 VinePulse 互通
- **任务与历史**：转移队列、进度与速度、失败重试、断点续传、SQLite 历史记录、CSV / JSON 报告、转移预设与完成后动作
- **CLI 模式**：`vine-ferry copy|move <源>... <目标>`，退出码 0 / 1 / 2，支持导出报告
- **VineHub sidecar**：通过 `--rpc` 提供 `transfer.start` / `verify.start` / `history.list` 等 JSON-RPC 接口

## 封存原因

项目最初定位为「复制 / 移动 + 转移后校验」的轻量工具，核心引擎（`src/core/`）稳定并有完整单测；但后续演进成资源管理器式文件管理器，UI 层不断膨胀，继续追求「完美文件管理器」的成本已超出收益，因此封存并由 VineSeal 接替核心能力。

## 目录结构

```text
apps/vineFerry/
├── src/                 Rust 后端（引擎、文件面板、GUI、CLI、RPC）
├── ARCHIVED.md          封存说明与恢复步骤
├── Cargo.toml
└── README.md
```

## 如何恢复

如果以后需要它的文件管理能力：

1. 在 VineHub 根 `Cargo.toml` 的 `[workspace] members` 中重新加入 `"apps/vineFerry"`；
2. 执行 `cargo build -p vine-ferry` 确认可编译；
3. 更新或移除 `ARCHIVED.md`。

`plugins/vine.ferry/plugin.json` 仍然保留；封存期间因 exe 不再构建，VineHub 中会显示为不可用，属预期状态。

## 许可

MIT（VineTurtleStudio 内部项目）。