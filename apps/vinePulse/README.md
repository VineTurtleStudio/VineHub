# VinePulse

给文件「把脉」——一款能检测各类文件是否损坏的桌面端工具。支持图片 / 音视频 / 文档 / 压缩包 / 数据库与数据文件，以及任意类型的通用完整性检测；同时支持「哈希清单比对」与「无参考值盲检」两种模式。

## 特性

- **单文件交付**：Rust + egui 编译为单个 exe，无运行时依赖，内存占用低
- **双模式检测**
  - 哈希模式：导入 `.sha256` / `.md5` / `.sfv` 清单，或自动寻找同名 sidecar 文件比对
  - 盲检模式：魔数识别真实类型 → 格式结构解析 → 可选深度解码
- **全面检测模式（`-F/--full`）**：取消全部大小限制，启用内容级强化检查（归档成员嵌套递归、PDF 流解压）——慢但最彻底
- **四级结论**：`Ok`（正常）/ `Warning`（可疑）/ `Corrupt`（确认损坏）/ `Unknown`（无法判定）
- **精确定位**：问题附带字节偏移（offset），可指出损坏发生的位置
- **外部工具增强**：启动时探测 `ffmpeg/ffprobe/7z`，存在则升级为深度解码测试；不存在则降级为纯 Rust 结构校验
- **中文界面**：拖拽扫描、结果过滤排序、问题详情、报告导出

## 快速开始

```powershell
cargo build --release          # 构建（产物：target\release\vine-pulse.exe）
cargo test                     # 运行损坏样本回归测试
cargo clippy --all-targets     # 代码检查（应零警告）
cargo run -- <路径...>         # 扫描文件或目录
```

构建环境要求（M1 时已在本机配好）：

- Rust stable + MSVC toolchain；`.cargo/config.toml` 内置了本机 `link.exe` 与
  Windows SDK 的库搜索路径，因此**普通 PowerShell 即可直接 cargo build**
- 若升级 VS Build Tools 导致 MSVC 版本号变化，需同步更新 `.cargo/config.toml`
  中的版本目录；或改用「x64 Native Tools 命令提示符」构建

> `main.rs` 按 argv 最早分流：`--rpc` → sidecar 模式；无参数 → eframe 图形界面；带参数 → CLI。三种模式共用同一套核心引擎（`src/lib.rs`）。

## CLI 用法

```text
vine-pulse [选项] <文件或目录>...

选项:
  -m, --manifest <文件>        哈希清单模式（.sha256 / .md5 / .sfv），以清单中的
                               文件为扫描目标并比对哈希；盲检模式下则会自动寻找
                               同名 sidecar（如 a.zip.sha256）比对
  -j, --json <输出文件>        导出 JSON 报告
  -d, --deep                   强制深度/核心校验（超过大小阈值的检查也执行）
  -F, --full                   全面检测模式：取消全部大小限制，深度解码、核心校验
                               与内容级强化检查（嵌套递归、流解压）一律执行
      --max-deep-size <MB>     深度解码大小阈值（默认 64；小于等于该值总是深度解码；
                               核心完整性校验（归档 CRC、SQLite/FLAC 校验）≤512 MiB 一律执行）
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

## 项目状态

- [x] **M1 核心引擎**：core 分发器 + 通用/PNG/JPEG/ZIP 验证器 + 哈希模式 + CLI + 损坏样本回归测试
- [x] **M2 验证器补全**：全部格式验证器（音视频 / 文档 / 数据 / 压缩包）
- [x] **M3 桌面界面**：egui 完整界面（无参数启动；带参数仍走 CLI，`--rpc` 最早分流）
- [x] **M4 打磨交付**：外部工具探测、并行扫描优化、exe 图标/版本信息 + 绿色版打包（`pack-portable.ps1` → `VinePulse-<版本>-windows-x64.zip`）
- [x] **GUI 体验改造**（2026-10-15）：FlacValidator 模式流式显示问题文件 + 进度统计面板（失败/速度/ETA）+ 双击定位/右键菜单（定位/打开/复制路径）+ 默认「仅有问题」过滤 + 窗口紧凑化
- [x] **第二轮改进**（2026-10-15）：修复 ID3v2 前缀的 FLAC 误判为 MP3（`detect_magic` 跳过 ID3 标签识别真实签名，`FileHint::probe` 按需扩窗）+ 结果表「首因」徽章列（悬停看完整问题列表）+ 大批量扫描卡顿修复（`Report.size` 由目录遍历携带、去掉每文件 `metadata()` stat 与每帧 `to_vec()` 深拷贝）+ 状态栏速度 EWMA 平滑
- [x] **第三轮：完美检测**（2026-10-15）：FLAC 金标准校验——完整解码整段音频并按 RFC 9639 §8.2 计算 PCM MD5，与 STREAMINFO 存储值比对（等价 `flac -t` / FlacValidator）；阈值与 CLI `--max-deep-size` 可调；熵采样从头/中/尾 3 点改为全文件均匀 32 点
- [x] **第四轮：降噪与行业对齐**（2026-10-15）：「未执行的检查」与「损坏」分离（对齐 BATON/存档行业惯例）——`FLAC_NO_MD5`/`FLAC_MD5_SKIPPED`/`FLAC_TOO_LARGE`/`LOW_ENTROPY` 均降为 Ok 级说明（详情仍可见，不再拖成未知/可疑）；FLAC MD5 取消 64 MiB 软阈值，≤512 MiB 一律全量解码金标准校验，>512 MiB 默认跳过、勾选「强制深度解码」(-d) 时改走**流式全量 MD5**（只读头部取 STREAMINFO，GB 级整轨不占内存）；新增 `REPEATED_FILL` 重复填充检测（无魔数文件 top-2 字节值占比 ≥90% → 可疑，补上低熵降级后的空档）
- [x] **第五轮：全格式真验证**（2026-10-15）：消灭一切「大小跳过」类 Unknown——JPEG/GIF/BMP/WebP/TIFF/MP3 结构遍历全部改流式（`core::stream::ByteStream` + BufReader，内存恒定、不限文件大小），`JPEG_TOO_LARGE`/`IMAGE_TOO_LARGE`/`MP3_TOO_LARGE` 移除；zip 逐条 CRC、gzip 解压 CRC、SQLite quick_check 升级为**核心完整性校验**（`FULL_CHECK_LIMIT` ≤512 MiB 一律执行，超限只记 Ok 级说明，-d/调高阈值可强制，全程流式），`SEVENZ_HEADER_TOO_LARGE` 移除（超大后续头改流式 CRC32），gzip 解压输出上限 512 MiB → 8 GiB、超限降为 Ok 说明；`DECODE_SKIPPED`（ffmpeg/image 资源限制）降为 Ok 级；新增 8 个 513 MiB 稀疏大文件回归测试，测试 127 → 135
- [x] **第六轮：全面检测模式与格式版图**（2026-10-15）：新增 `-F/--full` 全面检测模式（CLI/GUI/RPC 全接线，`Opts.full` 取消全部大小限制并启用内容级强化检查）；BMP RLE4/RLE8 压缩数据逐像素解码校验；新增 ELF/PE/Mach-O 二进制验证器（`verifiers/binary.rs`：头/程序头/节表结构遍历、入口与分节一致性）、HEIC/AVIF 容器（ftyp box 家族）、ICO/CUR 图标目录、TTF/OTF/WOFF/WOFF2 字体（表目录校验，`verifiers/font.rs`）、xz/bzip2/zstd/lz4 流级解压校验、ASF（WMA/WMV）容器；全面模式下 zip/tar 归档成员嵌套递归检测（仅一层、成员 ≤64 MiB，内层 finding 带成员名前缀）与 PDF FlateDecode 逐流解压校验（`/Length` 支持直接值与 `N G R` 间接引用、dict 窗口防误报、解压输出 512 MiB 炸弹上限）；测试 135 → 200 全绿
- [x] **第七轮：误报修复**（2026-11-14）：MP3 尾部填充降噪（帧链末尾无更多帧时不再报 `MP3_BAD_FRAME` 损坏——≤64 KiB 降 `MP3_TAIL_PADDING` Ok 级说明、更大降 `MP3_TAIL_DATA` 可疑；中段 `MP3_GARBAGE` 仍损坏）；FLAC 跳过 ID3v2 前缀（`id3_tag_len` 定位 `fLaC` 签名，消灭带标签 FLAC 的 `FLAC_BAD_MAGIC` 假损坏，偏移改 base+4）；加密 ZIP 条目降为说明（双路识别：解压需密码报错 + 标志位 `encrypted()`，新 `ZIP_ENCRYPTED` Ok 级，不再误报 `ZIP_DECOMPRESS_FAILED`/`ZIP_BAD_ENTRY`）；新增 mp3_tailing_padding / zip_encrypted 回归测试
- [x] **第八轮：大 FLAC 漏检修复**（2026-11-14）：>512 MiB 的 FLAC 不再跳过结构校验——新增 `verify_flac_streaming` 滑动窗口逐帧 CRC8/CRC16 流式遍历（内存有界 ~12 MiB，索引式窗口超半窗才压缩摊还 O(1)），消灭「大文件默认 Ok 跳过」导致的真实损坏漏检（536 MiB 损坏整轨此前报正常，现 `FLAC_TRUNCATED` 精确抓到）；删除死代码 `read_head_streaminfo_md5`，改写 2 个大文件跳过旧测试锁新行为
- [x] **第九轮：OLE/CFB 验证器**（2026-11-19）：新增老版 Office / MSI 容器检测（`verifiers/ole.rs`，覆盖 `.doc/.xls/.ppt/.msi` 等 D0 CF 11 E0 系）——头部字段校验（主版本/扇区位移/字节序/Mini 截断线）、DIFAT（内嵌 109 项 + 链式扩展）与 FAT 扇区清单走查、目录流 FAT 链与目录项合法性（名字长度/对象类型/红黑标记/兄弟父子指针越界）、流链长度对账（≥ 截断线走 FAT、< 走 Mini-FAT，截断/成环/空闲标记均报损坏）；按扇区流式走查、FAT 扇区单缓存恒定内存；RPC `scan.start` 参数新增 `manifest`（哈希清单模式，对齐 CLI `-m`，hub 面板同步提供清单导入与 `-F` 全面检测开关）；测试 200 → 230+ 全绿

## 技术栈

| 项 | 选型 |
|---|---|
| 语言 | Rust（MSVC toolchain） |
| GUI | egui / eframe |
| 音视频解码 | symphonia（纯 Rust）+ 可选外部 ffmpeg |
| SQLite 检测 | rusqlite（bundled）`PRAGMA quick_check` |
| 哈希 | sha2、md-5、crc32fast |
| 格式解析 | zip、png、image 等 |
| 报告导出 | serde / serde_json |

## 架构

```
vinePulse/
├── Cargo.toml                # package name: vine-pulse
├── src/
│   ├── main.rs               # 入口：--rpc / GUI / CLI 按 argv 最早分流
│   ├── lib.rs                # 模块导出，供 CLI 与测试共用
│   ├── core/
│   │   ├── mod.rs            # Verifier trait / Severity / Report 定义
│   │   ├── dispatch.rs       # 魔数 + 扩展名 → 选择验证器
│   │   ├── hash.rs           # 哈希清单模式
│   │   ├── entropy.rs        # 通用熵分析（盲检辅助）
│   │   └── walker.rs         # 目录遍历、并行扫描、进度/取消
│   ├── verifiers/
│   │   ├── generic.rs        # 空文件、魔数不符、全零/重复填充、低熵说明
│   │   ├── image.rs          # PNG 块 CRC、JPEG marker + 解码
│   │   ├── archive.rs        # ZIP 逐条 CRC、EOCD
│   │   ├── media.rs          # [M2] MP4 box 树、AVI/WAV RIFF、MP3 帧链、FLAC CRC
│   │   ├── doc.rs            # [M2] PDF、OOXML/ODF、文本编码
│   │   ├── data.rs           # [M2] SQLite quick_check、CSV、Parquet
│   │   ├── binary.rs         # [第六轮] ELF/PE/Mach-O 二进制结构
│   │   └── font.rs           # [第六轮] TTF/OTF/WOFF/WOFF2 表目录
│   └── ui/
│       ├── mod.rs            # [M3] 状态机、页面切换
│       ├── scan_view.rs      # [M3] 拖拽、结果表格（过滤/排序）、进度
│       └── detail_view.rs    # [M3] 问题详情、报告导出(JSON/HTML/CSV)
└── tests/
    └── integration.rs        # 运行时生成损坏样本的回归测试（另有按格式拆分的测试文件）
```

## 核心设计

```rust
enum Severity { Ok, Warning, Corrupt, Unknown }

struct Finding {
    severity: Severity,
    code: &'static str,     // 问题编码，如 "PNG_BAD_CRC"
    message: String,        // 中文描述
    offset: Option<u64>,    // 损坏字节位置
}

struct Report {
    path: PathBuf,
    file_type: String,      // 魔数识别的真实类型
    mode: Mode,             // Hash / Blind
    findings: Vec<Finding>,
    duration: Duration,
}

trait Verifier {
    fn supports(&self, hint: &FileHint) -> bool;
    fn verify(&self, path: &Path, opts: &Opts) -> Report;
}
```

- **分发**：先读魔数判断真实类型，扩展名仅作提示（可发现伪装/改名的文件）
- **深度解码可开关**：按文件大小阈值或用户设置跳过，避免大文件卡顿
- **核心完整性校验必做**：归档逐条 CRC、gzip 解压 CRC、SQLite quick_check、FLAC MD5 在 ≤512 MiB 时一律执行（不受深度解码开关影响）；结构遍历全流式，任意大文件都不跳过
- **全面检测模式（`-F`）**：在上述之外再开内容级强化——zip/tar 成员嵌套递归检测（一层）、PDF FlateDecode 逐流解压校验；取消全部大小上限，适合终检

## 各格式检测点

| 类别 | 格式 | 检测方式 |
|---|---|---|
| 图片 | PNG | 逐块 CRC、IEND 存在性、尺寸一致性 |
| 图片 | JPEG | marker 流式遍历（不限文件大小）+ 全图解码 |
| 图片 | GIF/BMP/WebP | 流式结构遍历（不限文件大小）+ 解码；BMP RLE4/RLE8 逐像素解码校验 |
| 图片 | HEIC/AVIF | ftyp box 家族识别 + 基础容器结构 |
| 图片 | ICO/CUR | 目录项逐枚尺寸/偏移越界检查 |
| 音视频 | MP4/MOV | box 树遍历、长度越界、stco/stsc 索引越界；有 ffprobe 时深度解码 |
| 音视频 | WAV/AVI | RIFF 块遍历、fmt/data 一致性 |
| 音视频 | MP3/FLAC/OGG | 帧链流式遍历（不限文件大小）、FLAC CRC16 帧校验、OGG 页 CRC；尾部填充降噪（末尾无更多帧 ≤64 KiB 记 `MP3_TAIL_PADDING` 说明）；FLAC 自动跳过 ID3v2 前缀，≤512 MiB 一律全解码 + STREAMINFO MD5 金标准比对，更大的滑动窗口逐帧 CRC 流式校验（内存有界），`-d` 时流式全解码 MD5；symphonia 深度解码 |
| 音视频 | ASF (WMA/WMV) | 头对象/子对象遍历、GUID 与长度越界 |
| 二进制 | ELF/PE/Mach-O | 头/程序头/节表结构遍历、入口与分节一致性、截断与越界 |
| 字体 | TTF/OTF/WOFF/WOFF2 | 表目录偏移/长度越界、表数量与校验和 |
| 文档 | PDF | header、xref/trailer、`%%EOF`、对象结构；`-F` 逐流 FlateDecode 解压校验 |
| 文档 | DOCX/XLSX/PPTX/ODT | ZIP 中央目录 + 内部结构（mimetype、内容类型） |
| 文档 | DOC/XLS/PPT（老版 Office）· MSI | CFB 容器：头字段、DIFAT/FAT 清单、目录链与目录项合法性、流链长度对账（截断/成环） |
| 文档 | TXT/CSV 文本 | 编码有效性、非法字节序列 |
| 压缩包 | ZIP | 逐条解压测试 CRC（≤512 MiB 必做，更大的记 Ok 说明）、中央目录完整性；加密条目记 `ZIP_ENCRYPTED` Ok 级说明；`-F` 成员嵌套递归检测 |
| 压缩包 | gzip | 解压 CRC32/ISIZE 校验（≤512 MiB 必做，输出上限 8 GiB，全程流式） |
| 压缩包 | tar | 结构遍历、块对齐、结束标记；`-F` 成员嵌套递归检测 |
| 压缩包 | xz/bzip2/zstd/lz4 | 流级解压校验（不限大小、流式） |
| 压缩包 | 7z/RAR | 签名头 + 后续头流式 CRC32（不限大小）；有 `7z t` 时深度测试，否则头部结构检查 |
| 数据 | SQLite | `PRAGMA quick_check`（rusqlite bundled；≤512 MiB 必做，更大的记 Ok 说明） |
| 数据 | CSV | 全量解析、列数一致性 |
| 数据 | Parquet | `PAR1` 魔数 + footer 完整性 |
| 通用 | 任意文件 | 空文件、魔数与扩展名不符、疑似截断、全零填充/重复填充（REPEATED_FILL）、熵异常（Ok 级说明）、哈希清单比对 |

## 桌面端功能

1. 拖拽文件/文件夹（或文件选择器），批量扫描 + 进度条 + 可取消；扫描中流式显示问题文件（FlacValidator 模式），实时统计失败数 / 速度 / ETA
2. 结果表格：文件名、类型、结论、问题数；**默认只显示问题文件**（可切「全部」查看正常文件）、按列排序、搜索过滤
3. 行交互：**双击在资源管理器中定位**；右键菜单「在资源管理器中定位 / 打开文件 / 复制路径」
4. 详情面板：每个问题的描述与字节偏移
5. 工具栏：导入哈希清单 / 导出报告 / 设置（外部工具路径、深度解码开关、熵阈值）
6. 中文界面；窗口紧凑布局（960×600 默认，可缩放 760×480 ~ 1280×860）

## 里程碑

1. [x] **M1 核心引擎**：`core` 分发器 + 通用/PNG/JPEG/ZIP 验证器 + 哈希模式 + CLI + 损坏样本回归测试
2. [x] **M2 验证器补全**：其余格式验证器（音视频 / 文档 / 数据 / 其他压缩包）
3. [x] **M3 桌面界面**：egui 完整界面（拖拽、表格、详情、导出）
4. [x] **M4 打磨交付**：外部工具探测、并行扫描优化、exe 图标/版本信息 + 绿色版打包
5. [x] **GUI 体验改造**：流式问题文件 + 进度统计 + 双击定位/右键菜单 + 窗口优化（2026-10-15）
6. [x] **第二轮改进**：ID3v2/FLAC 误判修复 + 首因徽章列 + 大批量扫描性能修复 + 速度平滑（2026-10-15）
7. [x] **第三轮：完美检测**：FLAC 全解码 + STREAMINFO MD5 金标准比对 + 阈值可调 + 熵采样 32 点（2026-10-15）
8. [x] **第四轮：降噪与行业对齐**：「未执行 ≠ 损坏」降噪 + FLAC MD5 取消软阈值（GB 整轨 `-d` 流式全解码）+ REPEATED_FILL 重复填充检测（2026-10-15）
9. [x] **第五轮：全格式真验证**：大小跳过类 Unknown 全部消灭（流式结构遍历）+ 核心校验 ≤512 MiB 必做 + DECODE_SKIPPED 降噪 + 135 测试（2026-10-15）
10. [x] **第六轮：全面检测模式与格式版图**：`-F` 全面模式 + ELF/PE/Mach-O/HEIC/AVIF/ICO/字体/xz/bz2/zstd/lz4/ASF + 归档嵌套递归 + PDF 流解压 + 200 测试（2026-10-15）
11. [x] **第七轮：误报修复**：MP3 尾部填充降噪 + FLAC 跳过 ID3v2 前缀 + 加密 ZIP 降为说明（2026-11-14）
12. [x] **第八轮：大 FLAC 漏检修复**：>512 MiB FLAC 滑动窗口逐帧 CRC 流式校验（内存有界 ~12 MiB）（2026-11-14）
13. [x] **第九轮：OLE/CFB 验证器**：老版 Office / MSI（`.doc/.xls/.ppt/.msi`）容器结构走查 + RPC 清单模式（2026-11-19）

## 测试策略

`tests/integration.rs` 与按格式拆分的测试文件（`image_formats` / `media` / `archive_formats` / `doc_data_formats` / `binary_formats` / `font_formats` / `compress_formats` / `full_content` 等）在运行时生成样本并施加破坏手段，断言各验证器输出正确的 `Severity`：

- 截断文件（砍掉尾部 N 字节）
- 翻转 IDAT / 归档数据区字节（触发 CRC 不符）
- 破坏魔数/文件头
- 空文件、全零填充、扩展名与内容不符
- 513 MiB 稀疏大文件：断言流式结构校验照常触发（无 `*_TOO_LARGE` 类跳过）
- 哈希清单（sha256 / sfv / sidecar）篡改前后对比

## 风险与备注

- 本机 MSVC 构建环境：VS Build Tools 2022（含 C++ 工具集）+ Windows SDK 10.0.26100，
  链接路径固化在 `.cargo/config.toml`，升级工具链后需同步更新
- RAR 深度测试依赖外部 7z，否则降级为结构检查
- 大文件解码耗时 → 大小阈值 + 可关闭深度解码
- Cargo package 名为 `vine-pulse`（crate 名全小写 + 连字符规范）
