<h1 align="center">VineSeal（藤印）</h1>

<p align="center">
  <strong>文件复制 / 移动 + 转移后哈希校验的极简工具：转移即校验，校验不过绝不删源</strong>
</p>

<p align="center">
  <code>本地工具</code> · <code>Rust + egui</code> · <code>单文件 exe</code>
</p>

---

**VineSeal** 是一个单窗口小工具，围绕一条安全不变量构建：写入临时文件 → 复读比对 → 原子改名，断电或中断不会留下半截正式文件。它是 vineFerry 的后继项目，只保留「转移即校验」的核心能力，不做文件管理器。

## 核心保证

- **写入 `目标.seal.tmp` → 写后复读比对 → 原子改名**：绝不直接写最终文件名
- **源哈希与写入共享同一次读取**（边写边算），写完后再复读目标文件比对；可选「完美校验」额外复读源文件
- **移动 = 复制 + 校验，校验通过才删源**（跨盘）；同盘走 `rename` 快路径
- **失败不伤源**：校验不过或出错时源文件原封不动，删除临时文件并逐文件报告，单文件失败不中断整批

## 三种运行形态

同一个 exe 同时支持三种形态：

| 形态 | 触发方式 | 说明 |
|---|---|---|
| GUI | 无参数双击 / 运行 | 单窗口：选源 / 目标 → 模式与算法 → 进度与结果表，不含文件浏览功能 |
| CLI | `vine-seal copy\|move\|verify\|hash` | 退出码 0 = 全部成功 / 1 = 有失败或校验不符 / 2 = 参数错误 |
| Sidecar | `--rpc` | 行分隔 JSON-RPC v1，由 VineHub 拉起（`plugins/vine.seal`） |

## 命令行用法

```text
vine-seal copy <源>... <目标目录> [-c skip|overwrite|rename] [-a sha256|xxh3|crc32|md5] [--perfect] [--no-skip-identical]
vine-seal move <源>... <目标目录> [同上]
vine-seal verify <路径> --hash <期望哈希> [-a 算法]      # 单文件按期望哈希校验
vine-seal verify -m <清单文件> <基目录> [-a 算法]        # 按清单校验目录
vine-seal hash <路径> [-a 算法]                         # 计算并打印哈希
```

- 冲突策略默认 `rename`（`name (2).ext` 去重）；`skip` 跳过同名；`overwrite` 覆盖。
- 默认算法 `sha256`（与 `sha256sum` 互通）；大流量场景可用 `-a xxh3` 提速。
- 清单格式兼容 `sha256sum`（`hash *path`）、SFV（`HASH  path`）与通用单空白分隔，可与 VinePulse 互通。
- release 版为 GUI 子系统，在 PowerShell 中需要退出码或输出时，可通过管道（`& vine-seal hash f | Out-String; $LASTEXITCODE`）或 `cmd /c "vine-seal ..."` 调用。

## VineHub 插件接口

`plugins/vine.seal` 声明 `kind: sidecar`，能力为 `transfer` / `verify` / `cancel`：

- `plugin.info` / `ping`
- `transfer.start`：`sources`、`dest`、`mode`（copy / move）、`algo`、`conflict`、`perfect`、`skipIdentical` → ack `taskId` → `task.progress` → 终态响应
- `verify.start`：按清单、目录或单文件校验 → ack → 进度 → 终态
- `task.cancel`：取消在途任务；stdin 关闭后最多等待 10 秒

## 构建与测试

```powershell
cargo build -p vine-seal --release      # 产物：target\release\vine-seal.exe
cargo test -p vine-seal                 # 单元测试 + 协议集成测试
cargo clippy -p vine-seal --all-targets # 要求零警告
```

免安装便携版：

```powershell
powershell -ExecutionPolicy Bypass -File tools\package-portable.ps1
# 产物：dist-portable\vineseal-portable.zip（vine-seal.exe + 使用说明 + README）
```

## 项目结构

```text
apps/vineSeal/
├── Cargo.toml              package vine-seal，[lib] vine_seal + [[bin]] vine-seal
├── src/
│   ├── main.rs             入口分流：--rpc → rpc；copy/move/verify/hash → cli；否则 GUI
│   ├── cli.rs              子命令解析、stderr 进度、退出码 0/1/2
│   ├── rpc.rs              stdio 行分隔 JSON-RPC v1 sidecar
│   ├── core/               纯逻辑层（hash / paths / conflict / plan / transfer / verify）
│   └── ui/                 单窗口界面与主题
├── tools/
│   └── package-portable.ps1  便携版打包脚本
└── tests/
    └── rpc_protocol.rs     协议级集成测试

（VineHub monorepo 根）plugins/vine.seal/   sidecar 插件清单
```

技术栈：Rust 2024、eframe / egui、rfd、sha2 / md-5 / xxhash-rust / crc32fast、walkdir、filetime、windows-sys。

## 许可

MIT（VineTurtleStudio 内部项目）。