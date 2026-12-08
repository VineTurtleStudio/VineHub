import { invoke } from "@tauri-apps/api/core";
import type {
  AppInfo,
  Config,
  FilterTestDto,
  LogRow,
  Preview,
  RestoreResult,
  StateDto,
  VersionFileInfo,
  VolumeInfo,
  VolumeProbe,
  VaultImportResult,
  VaultNodeInfo,
  VaultRootInfo,
  VaultStatus,
  VaultOpResult,
  VaultOpInfo,
  MaterializePlan,
  MaterializeResult,
  MirrorSeedResult,
  BatchResult,
  ReconcileApplyResult,
  ReconcileReport,
  RecycleItem,
  RecycleExpireResult,
  VaultCapacity,
} from "./types";
import { hubInvoke, hubTaskRequest, isHubEmbedded } from "./host-bridge";

// P3.3 双模：hub iframe → host-bridge（postMessage）；独立 → 原生 invoke。

export const getState = () =>
  isHubEmbedded()
    ? hubInvoke<StateDto>("state.get", "get_state")
    : invoke<StateDto>("get_state");

export const getAppInfo = () =>
  isHubEmbedded()
    ? hubInvoke<AppInfo>("app.info", "get_app_info")
    : invoke<AppInfo>("get_app_info");

export const saveConfig = (config: Config) =>
  isHubEmbedded()
    ? hubInvoke<StateDto>("config.save", "save_config", { config })
    : invoke<StateDto>("save_config", { config });

export type TaskProgress = (done: number, total: number, msg: string | null) => void;

export const previewSync = (pairId?: string | null, onProgress?: TaskProgress) =>
  isHubEmbedded()
    ? hubTaskRequest<Preview>(
        "sync.preview",
        { pairId: pairId ?? null },
        onProgress,
      )
    : invoke<Preview>("preview_sync", { request: { pairId: pairId ?? null } });

export const startSync = (
  pairId?: string | null,
  trigger = "manual",
  onProgress?: TaskProgress,
) =>
  isHubEmbedded()
    ? hubTaskRequest("sync.start", { pairId: pairId ?? null, trigger }, onProgress)
    : invoke<void>("start_sync", {
        request: { pairId: pairId ?? null, trigger },
      });

export const getHistory = (limit?: number) =>
  isHubEmbedded()
    ? hubInvoke<{ rows: LogRow[] }>("history.list", "get_history", {
        limit: limit ?? null,
      }).then((r) => r.rows)
    : invoke<LogRow[]>("get_history", { limit: limit ?? null });

export const clearHistory = () =>
  isHubEmbedded()
    ? hubInvoke("history.clear", "clear_history").then(() => undefined)
    : invoke<void>("clear_history");

export const cleanupVersions = (pairId?: string | null) =>
  isHubEmbedded()
    ? hubInvoke<{ count: number }>("versions.cleanup", "cleanup_versions", {
        pairId: pairId ?? null,
      }).then((r) => r.count)
    : invoke<number>("cleanup_versions", {
        request: { pairId: pairId ?? null },
      });

// C.1 版本备份浏览与还原
export const listVersionFiles = (pairId: string) =>
  isHubEmbedded()
    ? hubInvoke<{ files: VersionFileInfo[] }>("versions.list", "list_version_files", {
        pairId,
      }).then((r) => r.files)
    : invoke<VersionFileInfo[]>("list_version_files", { pairId });

export const restoreVersionFile = (pairId: string, verRel: string, toSource: boolean) =>
  isHubEmbedded()
    ? hubInvoke<RestoreResult>("versions.restore", "restore_version_file", {
        pairId,
        verRel,
        toSource,
      })
    : invoke<RestoreResult>("restore_version_file", {
        pairId,
        verRel,
        toSource,
      });

export const testFilter = (include: string[], exclude: string[], path: string) =>
  isHubEmbedded()
    ? hubInvoke<FilterTestDto>("filter.test", "test_filter", {
        include,
        exclude,
        path,
      })
    : invoke<FilterTestDto>("test_filter", { include, exclude, path });

export const exportHistory = (path: string, rows: LogRow[]) =>
  isHubEmbedded()
    ? hubInvoke<{ count: number }>("history.export", "export_history", {
        path,
        rows,
      }).then((r) => r.count)
    : invoke<number>("export_history", { path, rows });

// 暂停仅作用于 GUI 进程内的同步器；宿主模式暂不支持（无在线同步器）
export const setSyncPaused = (paused: boolean) =>
  isHubEmbedded()
    ? Promise.resolve()
    : invoke<void>("set_sync_paused", { paused });

// ---- 库模式（P1+P2）：本地卷 + 只读逻辑树 ----

export const volumeList = () =>
  isHubEmbedded()
    ? hubInvoke<{ volumes: VolumeInfo[] }>("volume.list", "volume_list").then(
        (r) => r.volumes,
      )
    : invoke<VolumeInfo[]>("volume_list");

export const volumeProbe = (path: string) =>
  isHubEmbedded()
    ? hubInvoke<VolumeProbe>("volume.probe", "volume_probe", { path })
    : invoke<VolumeProbe>("volume_probe", { path });

export const volumeRegister = (path: string, label: string, role: string) =>
  isHubEmbedded()
    ? hubInvoke<VolumeInfo>("volume.register", "volume_register", {
        path,
        label,
        role,
      })
    : invoke<VolumeInfo>("volume_register", { path, label, role });

export const volumeUnregister = (id: string) =>
  isHubEmbedded()
    ? hubInvoke("volume.unregister", "volume_unregister", { id })
    : invoke<void>("volume_unregister", { id });

export const vaultStatus = () =>
  isHubEmbedded()
    ? hubInvoke<VaultStatus>("vault.status", "vault_status")
    : invoke<VaultStatus>("vault_status");

/** 建库是长扫描：hub 模式走任务式协议，独立模式走异步 command。 */
export const vaultImport = (
  name: string,
  rootPath: string,
  volumeId: string,
  include: string[],
  exclude: string[],
  onProgress?: TaskProgress,
) =>
  isHubEmbedded()
    ? hubTaskRequest<VaultImportResult>(
        "vault.import",
        { name, rootPath, volumeId, include, exclude },
        onProgress,
      )
    : invoke<VaultImportResult>("vault_import", {
        name,
        rootPath,
        volumeId,
        include,
        exclude,
      });

export const vaultRoots = () =>
  isHubEmbedded()
    ? hubInvoke<{ roots: VaultRootInfo[] }>("vault.list", "vault_roots", {
        rootId: "",
      }).then((r) => r.roots)
    : invoke<VaultRootInfo[]>("vault_roots");

export const vaultList = (rootId: string, parentId: string | null): Promise<VaultNodeInfo[]> =>
  isHubEmbedded()
    ? hubInvoke<{ nodes: VaultNodeInfo[]; roots: VaultRootInfo[] }>(
        "vault.list",
        "vault_list",
        { rootId, parentId },
      ).then((r) => r.nodes)
    : invoke<VaultNodeInfo[]>("vault_list", { rootId, parentId });

export const vaultClear = () =>
  isHubEmbedded()
    ? hubInvoke("vault.clear", "vault_clear")
    : invoke<void>("vault_clear");

// ---- P3：逻辑操作（只改库） ----

export const vaultRename = (id: string, newName: string): Promise<VaultOpResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.rename", "vault_rename", { id, newName })
    : invoke("vault_rename", { id, newName });

export const vaultMove = (
  id: string,
  newParentId: string | null,
  newName?: string,
): Promise<VaultOpResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.move", "vault_move", { id, newParentId, newName })
    : invoke("vault_move", { id, newParentId, newName });

export const vaultCopy = (
  id: string,
  newParentId: string | null,
  newName?: string,
): Promise<VaultOpResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.copy", "vault_copy", { id, newParentId, newName })
    : invoke("vault_copy", { id, newParentId, newName });

export const vaultDelete = (id: string): Promise<VaultOpResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.delete", "vault_delete", { id })
    : invoke("vault_delete", { id });

export const vaultUndo = (rootId: string): Promise<VaultOpResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.undo", "vault_undo", { rootId })
    : invoke("vault_undo", { rootId });

export const vaultOps = (rootId: string, limit = 50): Promise<VaultOpInfo[]> =>
  isHubEmbedded()
    ? hubInvoke("vault.ops", "vault_ops_list", { rootId, limit })
    : invoke("vault_ops_list", { rootId, limit });

// ---- P4：物化 ----

export const materializePreview = (): Promise<MaterializePlan> =>
  isHubEmbedded()
    ? hubInvoke("materialize.preview", "materialize_preview")
    : invoke("materialize_preview");

export const materializeStart = (
  onProgress?: (done: number, total: number, msg: string | null) => void,
): Promise<MaterializeResult> =>
  isHubEmbedded()
    ? hubTaskRequest<MaterializeResult>(
        "materialize.start",
        {},
        onProgress ?? (() => {}),
      )
    : invoke("materialize_start");

export const materializeCancel = (): Promise<void> =>
  isHubEmbedded()
    ? hubInvoke("materialize.cancel", "", {}).then(() => {}).catch(() => {})
    : invoke<void>("materialize_cancel");

// ---- P5：显式扫描对账 ----

/** 预览只扫描、不写盘；hub 模式走 task 协议，独立模式走异步 command。 */
export const vaultReconcile = (
  rootId: string,
  onProgress?: TaskProgress,
): Promise<ReconcileReport> =>
  isHubEmbedded()
    ? hubTaskRequest<ReconcileReport>("vault.reconcile", { rootId }, onProgress)
    : invoke<ReconcileReport>("vault_reconcile_preview", { rootId });

export const vaultReconcileApply = (
  rootId: string,
  acceptAdded: boolean,
  acceptRemoved: boolean,
  acceptModified: boolean,
): Promise<ReconcileApplyResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.reconcile.apply", "vault_reconcile_apply", {
        rootId,
        acceptAdded,
        acceptRemoved,
        acceptModified,
      })
    : invoke("vault_reconcile_apply", {
        rootId,
        acceptAdded,
        acceptRemoved,
        acceptModified,
      });

// ---- P6：体验项 ----

export const vaultRecycleList = (rootId?: string): Promise<RecycleItem[]> =>
  isHubEmbedded()
    ? hubInvoke("vault.recycle.list", "vault_recycle_list", { rootId: rootId ?? null })
    : invoke("vault_recycle_list", { rootId: rootId ?? null });

export const vaultRecycleRestore = (id: string): Promise<{ affected: number }> =>
  isHubEmbedded()
    ? hubInvoke("vault.recycle.restore", "vault_recycle_restore", { id })
    : invoke("vault_recycle_restore", { id });

export const vaultRecyclePurge = (id: string): Promise<{ affected: number }> =>
  isHubEmbedded()
    ? hubInvoke("vault.recycle.purge", "vault_recycle_purge", { id })
    : invoke("vault_recycle_purge", { id });

export const vaultRecycleExpire = (): Promise<RecycleExpireResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.recycle.expire", "vault_recycle_expire")
    : invoke("vault_recycle_expire");

export const vaultSearch = (
  query: string,
  rootId?: string,
  limit = 100,
): Promise<VaultNodeInfo[]> =>
  isHubEmbedded()
    ? hubInvoke("vault.search", "vault_search", { query, rootId: rootId ?? null, limit })
    : invoke("vault_search", { query, rootId: rootId ?? null, limit });

export const vaultBatch = (
  ids: string[],
  op: string,
  newParentId: string | null,
  newNamePrefix?: string,
): Promise<BatchResult> =>
  isHubEmbedded()
    ? hubInvoke("vault.batch", "vault_batch", {
        ids,
        op,
        newParentId,
        newNamePrefix: newNamePrefix ?? "",
      })
    : invoke("vault_batch", {
        ids,
        op,
        newParentId,
        newNamePrefix: newNamePrefix ?? "",
      });

export const vaultCapacity = (): Promise<VaultCapacity> =>
  isHubEmbedded()
    ? hubInvoke("vault.capacity", "vault_capacity")
    : invoke("vault_capacity");

/** P8：镜像全量初始化（Hub 走 task 协议，独立模式走异步 command）。 */
export const vaultSeedMirror = (
  rootId: string,
  onProgress?: TaskProgress,
): Promise<MirrorSeedResult> =>
  isHubEmbedded()
    ? hubTaskRequest<MirrorSeedResult>("vault.seedMirror", { rootId }, onProgress)
    : invoke<MirrorSeedResult>("vault_seed_mirror", { rootId });

export const vaultSetMirror = (
  rootId: string,
  mirrorVolumeId: string,
  mirrorRootPath: string,
): Promise<VaultRootInfo> =>
  isHubEmbedded()
    ? hubInvoke("vault.setMirror", "vault_set_mirror", {
        rootId,
        mirrorVolumeId,
        mirrorRootPath,
      })
    : invoke("vault_set_mirror", {
        rootId,
        mirrorVolumeId,
        mirrorRootPath,
      });

export function newPairId(): string {
  if (typeof crypto !== "undefined" && "randomUUID" in crypto) {
    return crypto.randomUUID();
  }
  return "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, (c) => {
    const r = (Math.random() * 16) | 0;
    const v = c === "x" ? r : (r & 0x3) | 0x8;
    return v.toString(16);
  });
}
