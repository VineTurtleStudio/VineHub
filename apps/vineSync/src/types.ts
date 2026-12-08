// 与 Rust 后端 (src-tauri/src/model.rs) 对应的类型定义

export type DeletePolicy = "versioned" | "mirror" | "addOnly";
export type TriggerMode = "manual" | "interval" | "realtime";
export type Theme = "system" | "dark" | "light";
export type ChangeKind = "add" | "update" | "delete" | "versioned" | "rename";
export type Language = "zh" | "en";
export type AfterSyncAction = "none" | "script" | "shutdown";

export interface TriggerConfig {
  mode: TriggerMode;
  intervalMinutes: number;
  debounceMs: number;
}

export interface PairConfig {
  id: string;
  name: string;
  source: string;
  dest: string;
  enabled: boolean;
  include: string[];
  exclude: string[];
  /** 定时同步间隔覆盖（分钟，null = 使用全局间隔） */
  intervalMinutes: number | null;
}

export interface Config {
  pairs: PairConfig[];
  deletePolicy: DeletePolicy;
  trigger: TriggerConfig;
  hashVerify: boolean;
  notifyOnFinish: boolean;
  confirmBeforeSync: boolean;
  versionKeepDays: number;
  versionOnReplace: boolean;
  versionOnDelete: boolean;
  versionMaxCount: number;
  copyThreads: number;
  theme: Theme;
  language: Language;
  autostart: boolean;
  afterSyncAction: AfterSyncAction;
  afterSyncScript: string;
  versionTimestampFormat: string;
  verifyAfterCopy: boolean;
  /** 哈希轮换天数：0 = 每次全量，>0 = 该天数内覆盖全库 */
  hashRotationDays: number;
  diffScan: boolean;
  /** 修改时间容差（毫秒），0 = 精确比较 */
  mtimeToleranceMs: number;
  /** 回收站保留天数，0 = 关闭自动过期 */
  recycleKeepDays: number;
}

export interface PairState {
  pairId: string;
  lastSyncAt: string | null;
  lastStatus: string | null;
  added: number;
  updated: number;
  deleted: number;
  versioned: number;
  failed: number;
  message: string;
}

export interface StateDto {
  config: Config;
  pairStates: PairState[];
  syncing: boolean;
  queued: boolean;
}

export interface Counts {
  added: number;
  updated: number;
  deleted: number;
  versioned: number;
  skipped: number;
  failed: number;
}

export interface Change {
  pairId: string;
  pairName: string;
  kind: ChangeKind;
  relPath: string;
  size: number;
}

export interface Preview {
  changes: Change[];
  counts: Counts;
  totalBytes: number;
  suppressed: number;
  targetUnavailable: boolean;
  errors: string[];
}

export interface LogRow {
  id: number;
  pairId: string;
  pairName: string;
  startedAt: string;
  finishedAt: string;
  status: string;
  added: number;
  updated: number;
  deleted: number;
  versioned: number;
  skipped: number;
  failed: number;
  trigger: string;
  message: string;
}

export interface StartedEvt {
  trigger: string;
  pairs: number;
}

export interface ProgressEvt {
  pairName: string;
  relPath: string;
  action: ChangeKind;
  done: number;
  total: number;
  /** 已完成变更的累计传输字节数（仅新增/更新计入） */
  bytes: number;
}

/** 过滤器测试结果 */
export interface FilterTestDto {
  matched: boolean;
  reason: string;
}

/** 版本备份中的一份历史版本 */
export interface VersionFileInfo {
  versionPath: string;
  verRel: string;
  originalRel: string;
  stamp: string;
  size: number;
  mtimeUnix: number;
}

/** 版本还原结果 */
export interface RestoreResult {
  originalRel: string;
  restoredSource: boolean;
}

export interface FinishedEvt {
  ok: boolean;
  trigger: string;
  pairs: number;
  counts: Counts;
  failures: number;
  targetUnavailable: boolean;
  durationMs: number;
  message: string;
}

/** 扫描 / 哈希校验进度 */
export interface ScanProgressEvt {
  pairName: string;
  phase: "source" | "target" | "hash";
  files: number;
  /** 该阶段总量（0 = 未知，扫描阶段即如此） */
  total: number;
  relPath: string;
}

/** 应用信息（便携标识、数据目录等） */
export interface AppInfo {
  portable: boolean;
  dataDir: string;
  exePath: string;
  version: string;
}

// ---- 库模式（P1+P2）：本地卷 + 只读逻辑树 ----

/** 只读探测到的卷信息（尚未注册） */
export interface VolumeProbe {
  serial: string;
  root: string;
  label: string;
  capacityBytes: number;
  freeBytes: number;
  available: boolean;
}

/** 已注册为在用的本地卷 */
export interface VolumeInfo {
  id: string;
  serial: string;
  label: string;
  rootPath: string;
  capacityBytes: number;
  freeBytes: number;
  online: boolean;
  /** primary | mirror | spare */
  role: string;
  lastSeen: string;
}

/** 逻辑库根（一次导入对应一个根） */
export interface VaultRootInfo {
  id: string;
  name: string;
  volumeId: string;
  rootPath: string;
  /** 镜像卷序列号，空串表示未配置 */
  mirrorVolumeId: string;
  /** 镜像落点根目录，空串表示未配置 */
  mirrorRootPath: string;
  fileCount: number;
  dirCount: number;
  createdAt: string;
  lastImportAt: string;
}

/** 逻辑文件树节点（只读） */
export interface VaultNodeInfo {
  id: string;
  rootId: string;
  parentId: string | null;
  name: string;
  /** dir | file */
  kind: string;
  size: number;
  mtimeNs: number;
  primaryRel: string;
  hasChildren: boolean;
}

export interface VaultStatus {
  volumes: number;
  roots: number;
  files: number;
  dirs: number;
  pendingOps: number;
}

export interface VaultImportResult {
  rootId: string;
  files: number;
  dirs: number;
  skipped: number;
  symlinks: number;
  caseCollisions: number;
}

// ---- P3/P4：逻辑操作与物化 ----

export interface VaultOpResult {
  opId: number;
  kind: string;
  nodeId: string;
  name: string;
  affected: number;
  steps: number;
}

export interface VaultOpInfo {
  id: number;
  rootId: string;
  kind: string;
  nodeId: string | null;
  fromPath: string | null;
  toPath: string | null;
  status: string;
  createdAt: string;
  appliedAt: string | null;
  steps: number;
}

export interface MaterializeStep {
  opId: number;
  kind: string;
  from: string;
  to: string;
  size: number;
}

export interface MaterializePlan {
  steps: MaterializeStep[];
  totals: {
    ops: number;
    renames: number;
    copies: number;
    deletes: number;
    dirs: number;
    bytes: number;
  };
  warnings: string[];
  roots: VaultRootInfo[];
}

export interface MaterializeResult {
  appliedOps: number;
  failedOps: number;
  stepsDone: number;
  versioned: number;
  errors: string[];
  canceled: boolean;
  message: string;
  /** 是否配置了镜像落点 */
  mirrorEnabled: boolean;
  /** 镜像下发步骤数 */
  mirrorStepsDone: number;
  /** 镜像下发警告（不影响主卷） */
  mirrorErrors: string[];
}

/** P8：镜像全量初始化结果 */
export interface MirrorSeedResult {
  rootId: string;
  rootName: string;
  filesScanned: number;
  filesCopied: number;
  filesSkipped: number;
  bytesCopied: number;
  versioned: number;
  scanSkipped: number;
  errors: string[];
  canceled: boolean;
  message: string;
}

// ---- P5/P6：对账与体验项 ----

export interface ReconcileChange {
  kind: "added" | "removed" | "modified";
  path: string;
  nodeKind: "dir" | "file";
  nodeId: string | null;
  oldSize: number;
  newSize: number;
  oldMtimeNs: number;
  newMtimeNs: number;
}

export interface ReconcileReport {
  rootId: string;
  rootName: string;
  rootPath: string;
  scannedFiles: number;
  added: number;
  removed: number;
  modified: number;
  skipped: number;
  symlinks: number;
  conflicts: string[];
  changes: ReconcileChange[];
}

export interface ReconcileApplyResult {
  addedFiles: number;
  addedDirs: number;
  removed: number;
  modified: number;
}

export interface RecycleItem {
  id: string;
  rootId: string;
  rootName: string;
  name: string;
  kind: string;
  primaryRel: string;
}

export interface RecycleExpireResult {
  expired: number;
  groups: number;
  skipped: number;
}

export interface RootCapacity {
  id: string;
  name: string;
  volumeId: string;
  files: number;
  dirs: number;
  bytes: number;
}

export interface VolumeCapacity {
  id: string;
  label: string;
  role: string;
  rootPath: string;
  capacityBytes: number;
  freeBytes: number;
  online: boolean;
  files: number;
  bytes: number;
}

export interface VaultCapacity {
  volumes: VolumeCapacity[];
  roots: RootCapacity[];
  totalBytes: number;
}

export interface BatchResult {
  done: number;
  results: VaultOpResult[];
  error: string | null;
}
