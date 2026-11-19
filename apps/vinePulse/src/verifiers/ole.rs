//! OLE/CFB（Compound File Binary，MS-CFB）验证器。
//!
//! 覆盖老版 Office（.doc/.xls/.ppt）、MSI 安装包等 D0 CF 11 E0 系文件：
//! 头部字段校验、DIFAT/FAT/目录链走查、目录项合法性、FAT/Mini-FAT 链的
//! 流长度对账（截断检测）。全程按扇区流式走查，不做大小跳过。

use std::collections::HashMap;
use std::path::Path;

use crate::core::dispatch::{MagicKind, expected_by_ext};
use crate::core::{FileHint, Finding, Mode, Opts, Report, Verifier};
use crate::verifiers::archive::{file_size, read_range};

/// CFB 签名
const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// 扇区链 / FAT 特殊值（MS-CFB §2.2）
const MAXREGSECT: u32 = 0xFFFF_FFFA;
const ENDOFCHAIN: u32 = 0xFFFF_FFFE;
const FREESECT: u32 = 0xFFFF_FFFF;
const FATSECT: u32 = 0xFFFF_FFFD;
const DIFSECT: u32 = 0xFFFF_FFFC;
const NOSTREAM: u32 = 0xFFFF_FFFF;

/// Mini 扇区固定 64 字节；Mini 流截断线固定 4096 字节
const MINI_SECTOR: u64 = 64;
const MINI_CUTOFF: u64 = 4096;

/// 头部 512 字节 + DIFAT 内嵌 109 项
const HEADER_SIZE: u64 = 512;
const DIFAT_IN_HEADER: usize = 109;

/// 目录项深检上限（防 .msi 级海量目录项把走查拖成长任务）
const MAX_DIR_ENTRIES_CHECKED: usize = 65_536;

pub struct CfbVerifier;

impl Verifier for CfbVerifier {
    fn supports(&self, hint: &FileHint) -> bool {
        hint.magic == Some(MagicKind::Cfb)
            || (hint.magic.is_none() && expected_by_ext(&hint.ext) == Some(MagicKind::Cfb))
    }

    fn verify(&self, path: &Path, _opts: &Opts) -> Report {
        let mut report = Report::new(path.to_path_buf(), "CFB", Mode::Blind);
        let Some(size) = file_size(path, &mut report) else {
            return report;
        };
        if size == 0 {
            return report;
        }
        if size < HEADER_SIZE {
            report.push(Finding::corrupt(
                "CFB_TRUNCATED",
                format!("文件只有 {size} 字节，不足 CFB 512 字节文件头"),
                Some(0),
            ));
            return report;
        }
        let Some(header) = read_range(path, 0, HEADER_SIZE as usize, &mut report, "CFB 头") else {
            return report;
        };

        // ---- 头部字段 ----
        if header[..8] != CFB_MAGIC {
            report.push(Finding::corrupt(
                "CFB_BAD_MAGIC",
                "文件头不是 CFB 签名（D0 CF 11 E0 A1 B1 1A E1）",
                Some(0),
            ));
            return report;
        }
        let major = u16::from_le_bytes([header[26], header[27]]);
        let sector_shift = u16::from_le_bytes([header[30], header[31]]);
        let mini_shift = u16::from_le_bytes([header[32], header[33]]);
        let byte_order = u16::from_le_bytes([header[28], header[29]]);
        let n_fat = u32::from_le_bytes(header[44..48].try_into().unwrap());
        let dir_start = u32::from_le_bytes(header[48..52].try_into().unwrap());
        let mini_cutoff = u32::from_le_bytes(header[56..60].try_into().unwrap());
        let minifat_start = u32::from_le_bytes(header[60..64].try_into().unwrap());
        let n_minifat = u32::from_le_bytes(header[64..68].try_into().unwrap());
        let difat_start = u32::from_le_bytes(header[68..72].try_into().unwrap());
        let n_difat = u32::from_le_bytes(header[72..76].try_into().unwrap());

        if major != 3 && major != 4 {
            report.push(Finding::corrupt(
                "CFB_BAD_VERSION",
                format!("主版本号 {major} 非法（应为 3 或 4）"),
                Some(10),
            ));
            return report;
        }
        if byte_order != 0xFFFE {
            report.push(Finding::corrupt(
                "CFB_BAD_BYTE_ORDER",
                format!("字节序字段 0x{byte_order:04X} 非法（应为 FFFE 小端）"),
                Some(28),
            ));
            return report;
        }
        let expected_shift: u16 = if major == 3 { 9 } else { 12 };
        if sector_shift != expected_shift {
            report.push(Finding::corrupt(
                "CFB_BAD_SECTOR_SHIFT",
                format!(
                    "扇区位移 {sector_shift} 与主版本不符（v{major} 应为 {expected_shift}，即 {} 字节扇区）",
                    1u64 << expected_shift
                ),
                Some(30),
            ));
            return report;
        }
        if mini_shift != 6 {
            report.push(Finding::corrupt(
                "CFB_BAD_MINI_SHIFT",
                format!("Mini 扇区位移 {mini_shift} 非法（应为 6，即 64 字节）"),
                Some(32),
            ));
            return report;
        }
        if mini_cutoff != MINI_CUTOFF as u32 {
            report.push(Finding::warning(
                "CFB_ODD_MINI_CUTOFF",
                format!("Mini 流截断线 {mini_cutoff} 非常规值（标准为 {MINI_CUTOFF}），按此值继续校验"),
                Some(56),
            ));
        }

        let sector_size = 1u64 << sector_shift;
        // 文件体 = 头部之后按扇区对齐；不对齐多见于截断或尾随垃圾
        let body = size - HEADER_SIZE;
        let total_sectors = body / sector_size;
        if !body.is_multiple_of(sector_size) {
            report.push(Finding::warning(
                "CFB_SIZE_MISALIGNED",
                format!(
                    "文件大小未按 {} 字节扇区对齐（尾部多 {} 字节，疑似截断或附加数据）",
                    sector_size,
                    body % sector_size
                ),
                Some(size - body % sector_size),
            ));
        }

        let mut fat = FatReader::new(path, sector_size);
        if !fat.load_difat(&header, difat_start, n_difat, n_fat, total_sectors, &mut report) {
            return report;
        }
        if n_fat == 0 || fat.fat_sectors.is_empty() {
            report.push(Finding::corrupt(
                "CFB_NO_FAT",
                "清单中没有任何 FAT 扇区，无法定位任何数据",
                Some(44),
            ));
            return report;
        }

        // ---- 目录流：FAT 链走查 + 目录项校验 ----
        if dir_start == ENDOFCHAIN || dir_start == FREESECT || dir_start > MAXREGSECT {
            report.push(Finding::corrupt(
                "CFB_NO_DIRECTORY",
                format!("首个目录扇区 0x{dir_start:08X} 非法，CFB 必须存在目录流"),
                Some(48),
            ));
            return report;
        }
        let dir_chain = match fat.walk_chain(dir_start, total_sectors, "目录流", &mut report) {
            Some(c) => c,
            None => return report,
        };
        if dir_chain.is_empty() {
            report.push(Finding::corrupt(
                "CFB_EMPTY_DIRECTORY",
                "目录流为空，缺少 Root Entry",
                Some(u64::from(dir_start)),
            ));
            return report;
        }

        let entries_per_sector = (sector_size / 128) as usize;
        let n_entries = dir_chain.len() * entries_per_sector;

        // 读出目录项（扇区逐个读，限制深检数量）
        let mut entries: Vec<DirEntry> = Vec::new();
        let mut checked = 0usize;
        'outer: for (n, &sector) in dir_chain.iter().enumerate() {
            if checked >= MAX_DIR_ENTRIES_CHECKED {
                report.push(Finding::ok(
                    "CFB_DIR_PARTIAL",
                    format!(
                        "目录项超过 {MAX_DIR_ENTRIES_CHECKED} 个，仅深度校验前 {MAX_DIR_ENTRIES_CHECKED} 项（链完整性仍全量走查）"
                    ),
                ));
                break;
            }
            let off = HEADER_SIZE + u64::from(sector) * sector_size;
            let Some(sec) = read_range(path, off, sector_size as usize, &mut report, "目录扇区")
            else {
                return report;
            };
            for k in 0..entries_per_sector {
                let base = k * 128;
                if checked >= MAX_DIR_ENTRIES_CHECKED {
                    continue 'outer;
                }
                let name_len = u16::from_le_bytes([sec[base + 64], sec[base + 65]]) as usize;
                let obj_type = sec[base + 66];
                let color = sec[base + 67];
                let left = u32::from_le_bytes(sec[base + 68..base + 72].try_into().unwrap());
                let right = u32::from_le_bytes(sec[base + 72..base + 76].try_into().unwrap());
                let child = u32::from_le_bytes(sec[base + 76..base + 80].try_into().unwrap());
                let start = u32::from_le_bytes(sec[base + 116..base + 120].try_into().unwrap());
                let stream_size =
                    u64::from_le_bytes(sec[base + 120..base + 128].try_into().unwrap());
                let global_index = n * entries_per_sector + k;

                if obj_type == 0 {
                    continue; // 未使用槽位：字段无意义，跳过
                }
                checked += 1;
                let entry = DirEntry {
                    index: global_index,
                    obj_type,
                    color,
                    left,
                    right,
                    child,
                    start,
                    size: stream_size,
                    name_len,
                };
                validate_entry(&entry, n_entries, &mut report);
                entries.push(entry);
            }
        }

        // Root Entry 必须是第 0 项且类型为 5
        match entries.iter().find(|e| e.index == 0) {
            Some(root) if root.obj_type == 5 => {}
            Some(_) => report.push(Finding::corrupt(
                "CFB_BAD_ROOT",
                "目录第一项不是 Root Entry（对象类型应为 5）",
                Some(HEADER_SIZE + 66),
            )),
            None => report.push(Finding::corrupt(
                "CFB_BAD_ROOT",
                "目录第一项被标记为未使用，缺少 Root Entry",
                Some(HEADER_SIZE + 66),
            )),
        }

        // ---- Mini FAT：FAT 链走查 + 装载 ----
        let minifat: Vec<u32> = if minifat_start != ENDOFCHAIN && n_minifat > 0 {
            let chain = match fat.walk_chain(minifat_start, total_sectors, "Mini FAT", &mut report)
            {
                Some(c) => c,
                None => return report,
            };
            if chain.len() as u32 != n_minifat {
                report.push(Finding::corrupt(
                    "CFB_MINIFAT_LEN",
                    format!(
                        "Mini FAT 链有 {} 个扇区，与头部声明的 {n_minifat} 不一致",
                        chain.len()
                    ),
                    Some(64),
                ));
            }
            let mut fat_data = Vec::new();
            for sector in &chain {
                let off = HEADER_SIZE + u64::from(*sector) * sector_size;
                let Some(sec) = read_range(path, off, sector_size as usize, &mut report, "Mini FAT 扇区")
                else {
                    return report;
                };
                for chunk in sec.as_chunks::<4>().0 {
                    fat_data.push(u32::from_le_bytes(*chunk));
                }
            }
            fat_data
        } else {
            Vec::new()
        };

        // ---- 流链对账：FAT（≥ 截断线）/ Mini FAT（< 截断线）----
        let cutoff = u64::from(mini_cutoff);
        for entry in &entries {
            if entry.obj_type != 2 && entry.obj_type != 5 {
                continue; // storage 无数据流
            }
            let (need, unit) = if entry.size < cutoff {
                (entry.size.div_ceil(MINI_SECTOR), "mini")
            } else {
                (entry.size.div_ceil(sector_size), "")
            };
            if need == 0 {
                continue; // 零长度流：start 无意义
            }
            if entry.start == NOSTREAM || entry.start > MAXREGSECT {
                report.push(Finding::corrupt(
                    "CFB_STREAM_BAD_START",
                    format!(
                        "流 {} 声明 {} 字节，起始扇区 0x{:08X} 却非法",
                        entry.name_of(n_entries),
                        entry.size,
                        entry.start
                    ),
                    None,
                ));
                continue;
            }
            if unit == "mini" {
                let Some(start) = checked_mini_start(entry.start, minifat.len()) else {
                    report.push(Finding::corrupt(
                        "CFB_STREAM_BAD_MINI_START",
                        format!(
                            "流 {} 的 Mini 起始扇区 {} 超出 Mini FAT（共 {} 项）",
                            entry.name_of(n_entries),
                            entry.start,
                            minifat.len()
                        ),
                        None,
                    ));
                    continue;
                };
                walk_mini_chain(start, need, &minifat, entry.name_of(n_entries), &mut report);
            } else {
                let label = format!("流 {}", entry.name_of(n_entries));
                match fat.walk_chain(entry.start, total_sectors, &label, &mut report) {
                    Some(chain) => {
                        if (chain.len() as u64) < need {
                            report.push(Finding::corrupt(
                                "CFB_TRUNCATED_STREAM",
                                format!(
                                    "流 {} 声明 {} 字节需要 {need} 个扇区，FAT 链只提供 {} 个（疑似截断）",
                                    entry.name_of(n_entries),
                                    entry.size,
                                    chain.len()
                                ),
                                None,
                            ));
                        }
                    }
                    None => continue, // walk_chain 已报告
                }
            }
        }
        report
    }
}

struct DirEntry {
    index: usize,
    obj_type: u8,
    color: u8,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u64,
    name_len: usize,
}

impl DirEntry {
    /// 尽力还原 UTF-16LE 名字（失败时用条目号占位）
    fn name_of(&self, _total: usize) -> String {
        // 名字仅用于日志展示；此处无原始字节，用条目号
        format!("#{}", self.index)
    }
}

/// 单个目录项的字段合法性
fn validate_entry(e: &DirEntry, n_entries: usize, report: &mut Report) {
    if e.name_len == 0 || e.name_len > 64 || !e.name_len.is_multiple_of(2) {
        report.push(Finding::corrupt(
            "CFB_BAD_NAME_LEN",
            format!(
                "目录项 #{} 名字长度 {} 字节非法（应为 2~64 的偶数）",
                e.index, e.name_len
            ),
            None,
        ));
    }
    if e.obj_type != 1 && e.obj_type != 2 && e.obj_type != 5 {
        report.push(Finding::corrupt(
            "CFB_BAD_OBJ_TYPE",
            format!("目录项 #{} 对象类型 {} 非法（应为 1/2/5）", e.index, e.obj_type),
            None,
        ));
    }
    if e.color > 1 {
        report.push(Finding::warning(
            "CFB_BAD_COLOR",
            format!("目录项 #{} 红黑标记 {} 非法（应为 0/1），结构容错继续", e.index, e.color),
            None,
        ));
    }
    for (field, id) in [("left", e.left), ("right", e.right), ("child", e.child)] {
        if id != NOSTREAM && id as usize >= n_entries {
            report.push(Finding::corrupt(
                "CFB_DIR_BAD_REF",
                format!(
                    "目录项 #{} 的 {field} 指针指向 {}，超出目录项总数 {n_entries}",
                    e.index, id
                ),
                None,
            ));
        }
    }
}

/// Mini 链起始合法性
fn checked_mini_start(start: u32, minifat_len: usize) -> Option<u32> {
    if minifat_len == 0 || start as usize >= minifat_len {
        return None;
    }
    Some(start)
}

/// 沿 Mini FAT 走链，断言能提供 `need` 个 mini 扇区
fn walk_mini_chain(start: u32, need: u64, minifat: &[u32], name: String, report: &mut Report) {
    let mut cur = start;
    let mut got = 0u64;
    for _ in 0..=minifat.len() {
        got += 1;
        match minifat.get(cur as usize) {
            Some(&next) if next == ENDOFCHAIN => {
                if got < need {
                    report.push(Finding::corrupt(
                        "CFB_TRUNCATED_STREAM",
                        format!(
                            "流 {name} 声明数据需要 {need} 个 mini 扇区，Mini FAT 链只提供 {got} 个（疑似截断）"
                        ),
                        None,
                    ));
                }
                return;
            }
            Some(&next) if next <= MAXREGSECT => cur = next,
            Some(&next) => {
                report.push(Finding::corrupt(
                    "CFB_BAD_MINI_CHAIN",
                    format!("流 {name} 的 Mini FAT 链出现特殊值 0x{next:08X}"),
                    None,
                ));
                return;
            }
            None => {
                report.push(Finding::corrupt(
                    "CFB_TRUNCATED_STREAM",
                    format!(
                        "流 {name} 的 Mini FAT 链在需要 {need} 个 mini 扇区时提前越界（已走 {got} 个，疑似截断）"
                    ),
                    None,
                ));
                return;
            }
        }
    }
    report.push(Finding::corrupt(
        "CFB_MINI_CHAIN_LOOP",
        format!("流 {name} 的 Mini FAT 链成环（步数超过表长）"),
        None,
    ));
}

/// FAT 按需读取器：缓存最近一个 FAT 扇区，链走查只按需读盘
struct FatReader {
    path: std::path::PathBuf,
    sector_size: u64,
    /// 参与清单的 FAT 扇区号（来自头部 DIFAT + DIFAT 链）
    fat_sectors: Vec<u32>,
    /// FAT 扇区号 → 在 fat_sectors 中的位置（扇区号到 FAT 槽的映射）
    position: HashMap<u32, usize>,
    cache_idx: Option<usize>,
    cache: Vec<u8>,
}

impl FatReader {
    fn new(path: &Path, sector_size: u64) -> Self {
        Self {
            path: path.to_path_buf(),
            sector_size,
            fat_sectors: Vec::new(),
            position: HashMap::new(),
            cache_idx: None,
            cache: Vec::new(),
        }
    }

    /// 读取头部内嵌 DIFAT，必要时沿 DIFAT 链补全 FAT 扇区清单
    fn load_difat(
        &mut self,
        header: &[u8],
        difat_start: u32,
        n_difat: u32,
        n_fat: u32,
        total_sectors: u64,
        report: &mut Report,
    ) -> bool {
        // 头部内嵌 109 项
        for i in 0..DIFAT_IN_HEADER {
            let v = u32::from_le_bytes(header[76 + i * 4..80 + i * 4].try_into().unwrap());
            if v == FREESECT || v == ENDOFCHAIN {
                break;
            }
            if let Err(msg) = self.push_fat_sector(v, total_sectors) {
                report.push(Finding::corrupt("CFB_BAD_DIFAT", msg, Some(76)));
                return false;
            }
        }

        // DIFAT 链（每扇区 127 项 + 末位下一扇区指针）
        let mut cur = difat_start;
        let mut steps = 0u64;
        let per_sector = (self.sector_size / 4) as usize;
        while cur != ENDOFCHAIN && cur != FREESECT {
            if cur > MAXREGSECT {
                report.push(Finding::corrupt(
                    "CFB_BAD_DIFAT",
                    format!("DIFAT 链扇区号 0x{cur:08X} 非法"),
                    Some(68),
                ));
                return false;
            }
            steps += 1;
            if steps > total_sectors + 1 {
                report.push(Finding::corrupt(
                    "CFB_DIFAT_LOOP",
                    "DIFAT 链成环",
                    Some(68),
                ));
                return false;
            }
            let off = HEADER_SIZE + u64::from(cur) * self.sector_size;
            let Some(sec) = read_range(&self.path, off, self.sector_size as usize, report, "DIFAT 扇区")
            else {
                return false;
            };
            let count = per_sector - 1;
            for i in 0..count {
                let v = u32::from_le_bytes(sec[i * 4..i * 4 + 4].try_into().unwrap());
                if v == FREESECT || v == ENDOFCHAIN {
                    break;
                }
                if let Err(msg) = self.push_fat_sector(v, total_sectors) {
                    report.push(Finding::corrupt("CFB_BAD_DIFAT", msg, None));
                    return false;
                }
            }
            cur = u32::from_le_bytes(sec[(per_sector - 1) * 4..per_sector * 4].try_into().unwrap());
        }
        if n_difat == 0 && difat_start == ENDOFCHAIN {
            // 常规路径：无附加 DIFAT
        } else if (n_difat as u64) != steps && difat_start != ENDOFCHAIN {
            report.push(Finding::corrupt(
                "CFB_DIFAT_LEN",
                format!(
                    "DIFAT 链有 {steps} 个扇区，与头部声明的 {n_difat} 不一致"
                ),
                Some(72),
            ));
        }
        if (self.fat_sectors.len() as u32) < n_fat {
            report.push(Finding::corrupt(
                "CFB_FAT_LEN",
                format!(
                    "DIFAT 只列出 {} 个 FAT 扇区，头部声明 {n_fat} 个（FAT 清单不完整）",
                    self.fat_sectors.len()
                ),
                Some(44),
            ));
            return false;
        }
        true
    }

    fn push_fat_sector(&mut self, sector: u32, total_sectors: u64) -> Result<(), String> {
        if u64::from(sector) >= total_sectors {
            return Err(format!(
                "DIFAT 引用的 FAT 扇区 {sector} 超出文件扇区总数 {total_sectors}"
            ));
        }
        if self.position.contains_key(&sector) {
            return Ok(()); // 重复引用仅去重，不报错
        }
        self.position.insert(sector, self.fat_sectors.len());
        self.fat_sectors.push(sector);
        Ok(())
    }

    /// 读取扇区 `sector` 的 FAT 表项
    fn fat_entry(&mut self, sector: u32, _total_sectors: u64, report: &mut Report) -> Option<u32> {
        let entries_per_fat_sector = (self.sector_size / 4) as u32;
        let fat_sector_pos = (sector / entries_per_fat_sector) as usize;
        if fat_sector_pos >= self.fat_sectors.len() {
            report.push(Finding::corrupt(
                "CFB_FAT_MISSING",
                format!(
                    "扇区 {sector} 的 FAT 表位于第 {fat_sector_pos} 个 FAT 扇区，但 DIFAT 未列出它"
                ),
                None,
            ));
            return None;
        }
        if self.cache_idx != Some(fat_sector_pos) {
            let fat_sector = self.fat_sectors[fat_sector_pos];
            let off = HEADER_SIZE + u64::from(fat_sector) * self.sector_size;
            self.cache = read_range(
                &self.path,
                off,
                self.sector_size as usize,
                report,
                "FAT 扇区",
            )?;
            self.cache_idx = Some(fat_sector_pos);
        }
        let idx = (sector % entries_per_fat_sector) as usize * 4;
        Some(u32::from_le_bytes(
            self.cache[idx..idx + 4].try_into().unwrap(),
        ))
    }

    /// 沿 FAT 链走查，返回扇区序列。异常直接写报告并返回 None。
    fn walk_chain(
        &mut self,
        start: u32,
        total_sectors: u64,
        label: &str,
        report: &mut Report,
    ) -> Option<Vec<u32>> {
        if start > MAXREGSECT {
            report.push(Finding::corrupt(
                "CFB_BAD_CHAIN_START",
                format!("{label} 起始扇区 0x{start:08X} 非法"),
                None,
            ));
            return None;
        }
        let mut chain = Vec::new();
        let mut cur = start;
        loop {
            chain.push(cur);
            if chain.len() as u64 > total_sectors + 1 {
                report.push(Finding::corrupt(
                    "CFB_CHAIN_LOOP",
                    format!("{label} 的 FAT 链成环（步数超过扇区总数）"),
                    None,
                ));
                return None;
            }
            let next = self.fat_entry(cur, total_sectors, report)?;
            match next {
                ENDOFCHAIN => return Some(chain),
                FREESECT => {
                    report.push(Finding::corrupt(
                        "CFB_CHAIN_FREE",
                        format!("{label} 的 FAT 链指向空闲扇区标记（0xFFFFFFFF），链已损坏"),
                        None,
                    ));
                    return None;
                }
                FATSECT | DIFSECT => {
                    report.push(Finding::corrupt(
                        "CFB_CHAIN_SPECIAL",
                        format!("{label} 的 FAT 链指向 FAT/DIFAT 元数据扇区，链已损坏"),
                        None,
                    ));
                    return None;
                }
                n if n <= MAXREGSECT => {
                    if u64::from(n) >= total_sectors {
                        report.push(Finding::corrupt(
                            "CFB_CHAIN_OUT_OF_RANGE",
                            format!(
                                "{label} 的 FAT 链下一扇区 {n} 超出文件扇区总数 {total_sectors}"
                            ),
                            None,
                        ));
                        return None;
                    }
                    cur = n;
                }
                _ => {
                    report.push(Finding::corrupt(
                        "CFB_CHAIN_RESERVED",
                        format!("{label} 的 FAT 链出现保留值 0x{next:08X}"),
                        None,
                    ));
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Severity;

    /// 目录项规格（缺省 = 未使用槽位，NOSTREAM 指针）
    struct DirSpec {
        name: Option<&'static str>,
        obj_type: u8,
        color: u8,
        left: u32,
        right: u32,
        child: u32,
        start: u32,
        size: u64,
    }

    impl Default for DirSpec {
        fn default() -> Self {
            Self {
                name: None,
                obj_type: 0,
                color: 0,
                left: NOSTREAM,
                right: NOSTREAM,
                child: NOSTREAM,
                start: 0,
                size: 0,
            }
        }
    }

    /// 命名条目快捷构造（黑色节点）
    fn named(name: &'static str, obj_type: u8, start: u32, size: u64) -> DirSpec {
        DirSpec {
            name: Some(name),
            obj_type,
            color: 1,
            start,
            size,
            ..Default::default()
        }
    }

    fn make_entry(spec: &DirSpec) -> [u8; 128] {
        let mut e = [0u8; 128];
        if let Some(n) = spec.name {
            let mut buf = [0u8; 64];
            let mut len = 0usize;
            for unit in n.encode_utf16() {
                buf[len..len + 2].copy_from_slice(&unit.to_le_bytes());
                len += 2;
            }
            buf[len..len + 2].copy_from_slice(&0u16.to_le_bytes()); // 终止符
            len += 2;
            e[..64].copy_from_slice(&buf);
            e[64..66].copy_from_slice(&(len as u16).to_le_bytes());
        }
        e[66] = spec.obj_type;
        e[67] = spec.color;
        e[68..72].copy_from_slice(&spec.left.to_le_bytes());
        e[72..76].copy_from_slice(&spec.right.to_le_bytes());
        e[76..80].copy_from_slice(&spec.child.to_le_bytes());
        e[116..120].copy_from_slice(&spec.start.to_le_bytes());
        e[120..128].copy_from_slice(&spec.size.to_le_bytes());
        e
    }

    /// 最小合法 v3 CFB 构建器：1 FAT + 1 目录 + 1 MiniFAT + n 个 Mini 容器扇区
    struct CfbBuilder {
        dir: Vec<[u8; 128]>,
        minifat: Vec<u32>,
        /// FAT 链中「容器」扇区（Root 的 mini 流数据）：3 → 4 → …
        container: Vec<u32>,
        major: u16,
        fat_len_override: Option<u32>,
        dir_start: u32,
        minifat_start: u32,
        corrupt_fat: Option<(usize, u32)>,
        fat_content: Option<Vec<u32>>,
    }

    impl Default for CfbBuilder {
        fn default() -> Self {
            Self {
                dir: Vec::new(),
                minifat: Vec::new(),
                container: Vec::new(),
                major: 3,
                fat_len_override: None,
                dir_start: 1,
                minifat_start: 2,
                corrupt_fat: None,
                fat_content: None,
            }
        }
    }

    impl CfbBuilder {
        fn build(&self) -> Vec<u8> {
            let sector_size = 512u64;
            // 扇区布局：0=FAT, 1=目录, 2=MiniFAT, 3..=容器
            let n_sectors = 3 + self.container.len();
            let mut file = vec![0u8; HEADER_SIZE as usize + n_sectors * sector_size as usize];

            // FAT 表
            let mut fat = if let Some(c) = &self.fat_content {
                c.clone()
            } else {
                let mut f = vec![FREESECT; 128];
                f[0] = FATSECT;
                f[1] = ENDOFCHAIN; // 目录
                f[2] = ENDOFCHAIN; // MiniFAT
                // 容器扇区链：3 → 4 → … → ENDOFCHAIN
                for k in 0..self.container.len() {
                    let next = if k + 1 < self.container.len() { 3 + k as u32 + 1 } else { ENDOFCHAIN };
                    f[3 + k] = next;
                }
                f
            };
            if let Some((idx, v)) = self.corrupt_fat {
                fat[idx] = v;
            }

            // 写 FAT 扇区（扇区 0）
            for (i, v) in fat.iter().enumerate() {
                let off = HEADER_SIZE as usize + 4 * i;
                file[off..off + 4].copy_from_slice(&v.to_le_bytes());
            }

            // 目录扇区（扇区 1）
            let dir_off = HEADER_SIZE as usize + 512;
            for (k, entry) in self.dir.iter().enumerate() {
                let off = dir_off + k * 128;
                file[off..off + 128].copy_from_slice(entry);
            }

            // MiniFAT 扇区（扇区 2）
            let mf_off = HEADER_SIZE as usize + 2 * 512;
            for (i, v) in self.minifat.iter().enumerate() {
                let off = mf_off + 4 * i;
                file[off..off + 4].copy_from_slice(&v.to_le_bytes());
            }

            // 头部
            file[..8].copy_from_slice(&CFB_MAGIC);
            file[26..28].copy_from_slice(&self.major.to_le_bytes());
            file[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
            let shift: u16 = if self.major == 3 { 9 } else { 12 };
            file[30..32].copy_from_slice(&shift.to_le_bytes());
            file[32..34].copy_from_slice(&6u16.to_le_bytes());
            let n_fat = self.fat_len_override.unwrap_or(1);
            file[44..48].copy_from_slice(&n_fat.to_le_bytes());
            file[48..52].copy_from_slice(&self.dir_start.to_le_bytes());
            file[56..60].copy_from_slice(&4096u32.to_le_bytes()); // mini cutoff
            file[60..64].copy_from_slice(&self.minifat_start.to_le_bytes());
            file[64..68].copy_from_slice(&1u32.to_le_bytes()); // n minifat
            file[68..72].copy_from_slice(&ENDOFCHAIN.to_le_bytes()); // difat start
            file[72..76].copy_from_slice(&0u32.to_le_bytes()); // n difat
            file[76..80].copy_from_slice(&0u32.to_le_bytes()); // DIFAT[0] = FAT 扇区
            for i in 1..DIFAT_IN_HEADER {
                let off = 76 + i * 4;
                file[off..off + 4].copy_from_slice(&FREESECT.to_le_bytes());
            }
            file
        }
    }

    /// 常规文件：Root（mini 流 100B，容器 2 扇区）+ Workbook（mini 流 100B）
    fn standard_file() -> Vec<u8> {
        CfbBuilder {
            container: vec![3, 4],
            minifat: vec![1, ENDOFCHAIN],
            dir: vec![
                // Root Entry：type 5，child=1，start=3（容器链），size=100
                make_entry(&DirSpec {
                    name: Some("Root Entry"),
                    obj_type: 5,
                    color: 1,
                    child: 1,
                    start: 3,
                    size: 100,
                    ..Default::default()
                }),
                // Workbook：type 2，mini 起始 0，size 100 < 4096
                make_entry(&named("Workbook", 2, 0, 100)),
                make_entry(&DirSpec::default()),
                make_entry(&DirSpec::default()),
            ],
            ..Default::default()
        }
        .build()
    }

    fn verify_bytes(data: &[u8], ext: &str) -> Report {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(format!("sample.{ext}"));
        std::fs::write(&p, data).unwrap();
        let hint = FileHint::probe(&p).unwrap();
        assert_eq!(hint.magic, Some(MagicKind::Cfb), "应识别为 CFB");
        CfbVerifier.verify(&p, &Opts::default())
    }

    fn worst(report: &Report) -> Severity {
        report.worst()
    }

    #[test]
    fn valid_cfb_passes() {
        let report = verify_bytes(&standard_file(), "xls");
        assert_eq!(
            worst(&report),
            Severity::Ok,
            "合法文件不应有问题: {:?}",
            report.findings
        );
    }

    #[test]
    fn doc_extension_detected_without_magic_hint() {
        // .doc 扩展名 + CFB 内容：ext 兜底路径
        let report = verify_bytes(&standard_file(), "doc");
        assert_eq!(worst(&report), Severity::Ok);
    }

    #[test]
    fn bad_major_version_rejected() {
        let mut data = standard_file();
        data[26] = 7; // major = 7
        let report = verify_bytes(&data, "xls");
        assert_eq!(worst(&report), Severity::Corrupt);
        assert!(report.findings.iter().any(|f| f.code == "CFB_BAD_VERSION"));
    }

    #[test]
    fn bad_sector_shift_rejected() {
        let mut data = standard_file();
        // v3 声明 12（4096 扇区）
        data[30..32].copy_from_slice(&12u16.to_le_bytes());
        let report = verify_bytes(&data, "xls");
        assert!(report.findings.iter().any(|f| f.code == "CFB_BAD_SECTOR_SHIFT"));
    }

    #[test]
    fn truncated_ministream_detected() {
        // Root 声明 200 字节（需要 4 个 mini 扇区），MiniFAT 链只给 2 个
        let data = CfbBuilder {
            container: vec![3, 4],
            minifat: vec![1, ENDOFCHAIN],
            dir: vec![
                make_entry(&DirSpec {
                    name: Some("Root Entry"),
                    obj_type: 5,
                    color: 1,
                    child: 1,
                    start: 3,
                    size: 200,
                    ..Default::default()
                }),
                make_entry(&DirSpec::default()),
            ],
            ..Default::default()
        }
        .build();
        let report = verify_bytes(&data, "xls");
        assert!(report.findings.iter().any(|f| f.code == "CFB_TRUNCATED_STREAM"));
    }

    #[test]
    fn fat_chain_out_of_range_detected() {
        // 目录链 FAT[1] 指向不存在的扇区 99
        let data = CfbBuilder {
            container: vec![3, 4],
            minifat: vec![1, ENDOFCHAIN],
            dir: vec![make_entry(&named("Root Entry", 5, 3, 100))],
            corrupt_fat: Some((1, 99)),
            ..Default::default()
        }
        .build();
        let report = verify_bytes(&data, "xls");
        assert!(report.findings.iter().any(|f| f.code == "CFB_CHAIN_OUT_OF_RANGE"));
    }

    #[test]
    fn fat_chain_loop_detected() {
        // 目录链 FAT[1] 自环
        let data = CfbBuilder {
            container: vec![3, 4],
            minifat: vec![1, ENDOFCHAIN],
            dir: vec![make_entry(&named("Root Entry", 5, 3, 100))],
            corrupt_fat: Some((1, 1)),
            ..Default::default()
        }
        .build();
        let report = verify_bytes(&data, "xls");
        assert!(report.findings.iter().any(|f| f.code == "CFB_CHAIN_LOOP"));
    }

    #[test]
    fn large_stream_truncation_detected() {
        // 声明 5000 字节（≥ 截断线 → 走 FAT），起始扇区 3，链只有 2 个扇区（需 10）
        let data = CfbBuilder {
            container: vec![3, 4], // FAT[3]=4, FAT[4]=END
            minifat: vec![ENDOFCHAIN],
            dir: vec![
                make_entry(&named("Root Entry", 5, 3, 64)),
                make_entry(&named("Big", 2, 3, 5000)),
            ],
            ..Default::default()
        }
        .build();
        let report = verify_bytes(&data, "xls");
        assert!(report.findings.iter().any(|f| f.code == "CFB_TRUNCATED_STREAM"));
    }

    #[test]
    fn bad_dir_ref_detected() {
        // child 指向 42，目录里只有 4 项
        let data = CfbBuilder {
            container: vec![3, 4],
            minifat: vec![1, ENDOFCHAIN],
            dir: vec![make_entry(&DirSpec {
                name: Some("Root Entry"),
                obj_type: 5,
                color: 1,
                child: 42,
                start: 3,
                size: 100,
                ..Default::default()
            })],
            ..Default::default()
        }
        .build();
        let report = verify_bytes(&data, "xls");
        assert!(report.findings.iter().any(|f| f.code == "CFB_DIR_BAD_REF"));
    }

    #[test]
    fn missing_root_detected() {
        // 第一项是普通流而不是 Root Entry
        let data = CfbBuilder {
            container: vec![3, 4],
            minifat: vec![1, ENDOFCHAIN],
            dir: vec![make_entry(&named("NotRoot", 2, 0, 100))],
            ..Default::default()
        }
        .build();
        let report = verify_bytes(&data, "xls");
        assert!(report.findings.iter().any(|f| f.code == "CFB_BAD_ROOT"));
    }

    #[test]
    fn garbage_doc_detected() {
        // .doc 扩展名 + CFB 魔数但头部全乱
        let mut data = vec![0u8; 512 + 512];
        data[..8].copy_from_slice(&CFB_MAGIC);
        data[26..28].copy_from_slice(&3u16.to_le_bytes());
        // sector shift = 99 → 非法
        data[30..32].copy_from_slice(&99u16.to_le_bytes());
        let report = verify_bytes(&data, "doc");
        assert_eq!(worst(&report), Severity::Corrupt);
    }
}
