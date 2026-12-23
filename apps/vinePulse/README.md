<h1 align="center">VinePulse</h1>

<p align="center">
  <strong>给文件「把脉」——检测各类文件是否损坏的桌面工具</strong>
</p>

<p align="center">
  <code>本地工具</code> · <code>Rust + egui</code> · <code>单文件 exe</code>
</p>

---

**VinePulse** 是一款本地文件完整性检测工具：支持图片、音视频、文档、压缩包、数据库、二进制与字体等格式，同时提供「哈希清单比对」与「无参考值盲检」两种模式。Rust + egui 编译为单个 exe，无运行时依赖，内存占用低。

## 特性

- **单文件交付**：一个 `vine-pulse.exe` 即可运行，绿色免安装
- **双模式检测**
  - 哈希模式：导入 `.sha256` / `.md5` / `.sfv` 清单，或自动寻找同名 sidecar 文件比对
  - 盲检模式：魔数识别真实类型 → 格式结构解析 → 可选深度解码
- **全面检测模式（`-F` / `--full`）**：取消文件大小限制，启用归档成员嵌套递归、PDF 流解压等内容级检查
- **四级结论**：`Ok`（正常）/ `Warning`（可疑）/ `Corrupt`（确认损坏）/ `Unknown`（无法判定）
- **精确定位**：问题附带字节偏移，指出损坏发生的位置
- **外部工具增强**：启动时探测 `ffmpeg` / `ffprobe` / `7z`，存在则升级为深度解码测试，不存在则降级为纯 Rust 结构校验
- **中文界面**：拖拽扫描、结果过滤排序、问题详情、报告导出（JSON / HTML / CSV）
- **三种形态**：无参数启动为 GUI，带参数为 CLI，`--rpc` 作为 VineHub sidecar

## 快速开始

需要 Rust stable（MSVC 工具链）：

```powershell
cargo build --release          # 产物：target\release\vine-pulse.exe
cargo test                     # 运行损坏样本回归测试
cargo clippy --all-targets     # 代码检查（应零警告）
cargo run -- <路径...>         # 扫描文件或目录
```

`main.rs` 按 argv 最早分流：`--rpc` → sidecar 模式；无参数 → 图形界面；带参数 → CLI。三种模式共用同一套核心引擎（`src/lib.rs`）。

## CLI 用法

```text
vine-pulse [选项] <文件或目录>...

选项:
  -m, --manifest <文件>        哈希清单模式（.sha256 / .md5 / .sfv），以清单中的
                               文件为扫描目标并比对哈希；盲检模式下会自动寻找
                               同名 sidecar（如 a.zip.sha256）比对
  -j, --json <输出文件>        导出 JSON 报告
  -d, --deep                   强制深度 / 核心校验（超过大小阈值的检查也执行）
  -F, --full                   全面检测模式：取消全部大小限制，深度解码、核心校验
                               与内容级强化检查一律执行
      --max-deep-size <MB>     深度解码大小阈值（默认 64）
  -q, --quiet                  仅输出有问题的文件
      --entropy-threshold <f>  低熵判定阈值（0~8，默认 0.5）
      --no-color               关闭彩色输出
  -h, --help                   显示帮助

退出码:
  0 = 全部正常   1 = 存在 Warning/Unknown   2 = 存在 Corrupt   3 = 参数/清单错误
```

示例：

```powershell
.\target\release\vine-pulse.exe .\samples -j report.json    # 盲检目录并导出报告
.\target\release\vine-pulse.exe -m checksums.sha256         # 哈希清单比对
```

## 支持的格式

| 类别 | 格式与检测方式 |
|---|---|
| 图片 | PNG（逐块 CRC、IEND、尺寸一致性）、JPEG（marker 流式遍历 + 全图解码）、GIF / BMP / WebP（流式结构遍历 + 解码，BMP RLE 逐像素校验）、HEIC / AVIF、ICO / CUR |
| 音视频 | MP4 / MOV（box 树、索引越界）、WAV / AVI（RIFF 块）、MP3 / FLAC / OGG（帧链流式遍历、CRC、FLAC 全解码 + STREAMINFO MD5 校验）、ASF（WMA / WMV） |
| 文档 | PDF（header、xref、trailer、对象结构，`-F` 逐流解压）、DOCX / XLSX / PPTX / ODT、DOC / XLS / PPT / MSI（CFB 容器）、TXT / CSV 编码有效性 |
| 压缩包 | ZIP（逐条 CRC、中央目录）、gzip、tar、xz / bzip2 / zstd / lz4、7z / RAR（结构检查，有 7z 时深度测试） |
| 数据 | SQLite（`PRAGMA quick_check`）、CSV、Parquet |
| 二进制 / 字体 | ELF / PE / Mach-O、TTF / OTF / WOFF / WOFF2 |
| 通用 | 空文件、魔数与扩展名不符、疑似截断、全零 / 重复填充、熵异常、哈希清单比对 |

多数结构校验采用流式读取，不受文件大小限制；核心完整性校验（归档 CRC、gzip CRC、SQLite quick_check、FLAC MD5）在 512 MiB 以内默认执行，超过时可使用 `-d` 强制。

## 桌面端功能

1. 拖拽文件或文件夹，批量扫描，显示进度并可取消；扫描中流式列出问题文件与实时统计
2. 结果表格：文件名、类型、结论、问题数；默认只显示问题文件（可切「全部」），支持排序与搜索过滤
3. 行交互：双击在资源管理器中定位；右键菜单支持定位、打开、复制路径
4. 详情面板：每个问题的描述与字节偏移
5. 工具栏：导入哈希清单、导出报告、设置（外部工具路径、深度解码开关、熵阈值）

## 项目结构

```text
vinePulse/
├── Cargo.toml                # package name: vine-pulse
├── src/
│   ├── main.rs               # 入口：--rpc / GUI / CLI 按 argv 最早分流
│   ├── lib.rs                # 模块导出，供 CLI 与测试共用
│   ├── core/                 # Verifier trait、分发、哈希、熵分析、目录遍历
│   ├── verifiers/            # 各格式验证器（image / media / doc / data / archive / binary / font / generic）
│   └── ui/                   # egui 界面：扫描视图、详情视图
└── tests/                     # 运行时生成损坏样本的回归测试
```

## 测试

回归测试在运行时生成样本并施加破坏：截断、翻转数据区字节、破坏文件头、空文件、全零填充、扩展名与内容不符、513 MiB 稀疏大文件、篡改哈希清单等，断言各验证器输出正确的问题编码与严重级别。

## 许可

MIT（VineTurtleStudio 内部项目）。