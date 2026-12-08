import { useCallback, useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import * as api from "../api";
import { isHubEmbedded } from "../host-bridge";
import { useI18n } from "../i18n";
import { formatBytes } from "../utils";
import type {
  BatchResult,
  MaterializePlan,
  ReconcileReport,
  RecycleItem,
  VaultCapacity,
  VaultNodeInfo,
  VaultOpInfo,
  VaultRootInfo,
  VaultStatus,
  VolumeInfo,
  VolumeProbe,
} from "../types";
import {
  IconAlert,
  IconArrowRight,
  IconCheck,
  IconEye,
  IconFolder,
  IconPlus,
  IconSync,
  IconTrash,
} from "./Icons";

interface Props {
  onToast: (kind: "ok" | "err" | "warn", title: string, desc?: string) => void;
}

interface Crumb {
  id: string;
  name: string;
}

export default function VaultView({ onToast }: Props) {
  const { t } = useI18n();
  const [volumes, setVolumes] = useState<VolumeInfo[]>([]);
  const [status, setStatus] = useState<VaultStatus | null>(null);
  const [roots, setRoots] = useState<VaultRootInfo[]>([]);
  const [rootId, setRootId] = useState<string | null>(null);
  const [crumbs, setCrumbs] = useState<Crumb[]>([]);
  const [nodes, setNodes] = useState<VaultNodeInfo[]>([]);

  const [volPath, setVolPath] = useState("");
  const [volLabel, setVolLabel] = useState("");
  const [volRole, setVolRole] = useState("primary");
  const [probe, setProbe] = useState<VolumeProbe | null>(null);

  const [impName, setImpName] = useState("");
  const [impPath, setImpPath] = useState("");
  const [impVolume, setImpVolume] = useState("");
  const [importing, setImporting] = useState(false);
  const [progressMsg, setProgressMsg] = useState("");

  // P3/P4：选中节点、操作、物化
  const [selected, setSelected] = useState<VaultNodeInfo | null>(null);
  const [dirOptions, setDirOptions] = useState<VaultNodeInfo[]>([]);
  const [moveTarget, setMoveTarget] = useState<string>("");
  const [ops, setOps] = useState<VaultOpInfo[]>([]);
  const [plan, setPlan] = useState<MaterializePlan | null>(null);
  const [matRunning, setMatRunning] = useState(false);
  const [matMsg, setMatMsg] = useState("");

  // P5/P6：对账、回收站、搜索、批量、容量
  const [checkedIds, setCheckedIds] = useState<string[]>([]);
  const [batchOp, setBatchOp] = useState("copy");
  const [batchPrefix, setBatchPrefix] = useState("");
  const [query, setQuery] = useState("");
  const [searchResults, setSearchResults] = useState<VaultNodeInfo[]>([]);
  const [recycle, setRecycle] = useState<RecycleItem[]>([]);
  const [expiring, setExpiring] = useState(false);
  const [capacity, setCapacity] = useState<VaultCapacity | null>(null);
  const [recon, setRecon] = useState<ReconcileReport | null>(null);
  const [reconRunning, setReconRunning] = useState(false);
  const [reconMsg, setReconMsg] = useState("");
  const [acceptAdded, setAcceptAdded] = useState(true);
  const [acceptRemoved, setAcceptRemoved] = useState(false);
  const [acceptModified, setAcceptModified] = useState(true);

  // 镜像落点配置（P7）与全量初始化（P8）
  const [mirVolume, setMirVolume] = useState("");
  const [mirPath, setMirPath] = useState("");
  const [seedRunning, setSeedRunning] = useState(false);
  const [seedMsg, setSeedMsg] = useState("");

  const loadExtras = useCallback(async () => {
    try {
      const [r, c] = await Promise.all([
        api.vaultRecycleList(),
        api.vaultCapacity(),
      ]);
      setRecycle(r);
      setCapacity(c);
    } catch (e) {
      onToast("err", t("vaultErrExtras"), String(e));
    }
  }, [onToast, t]);

  const load = useCallback(async () => {
    try {
      const [v, s, r] = await Promise.all([
        api.volumeList(),
        api.vaultStatus(),
        api.vaultRoots(),
      ]);
      setVolumes(v);
      setStatus(s);
      setRoots(r);
      setRootId((prev) =>
        prev && r.some((x) => x.id === prev) ? prev : r[0]?.id ?? null,
      );
      setImpVolume((prev) =>
        prev && v.some((x) => x.id === prev) ? prev : v[0]?.id ?? "",
      );
      await loadExtras();
    } catch (e) {
      onToast("err", t("vaultErrLoad"), String(e));
    }
  }, [onToast, t, loadExtras]);

  useEffect(() => {
    void load();
  }, [load]);

  // 切换库根时把镜像表单同步为该根当前配置
  useEffect(() => {
    const r = roots.find((x) => x.id === rootId);
    setMirVolume(r?.mirrorVolumeId ?? "");
    setMirPath(r?.mirrorRootPath ?? "");
  }, [rootId, roots]);

  const parentId = crumbs.length ? crumbs[crumbs.length - 1].id : null;
  useEffect(() => {
    if (!rootId) {
      setNodes([]);
      return;
    }
    let alive = true;
    api
      .vaultList(rootId, parentId)
      .then((list) => {
        if (alive) setNodes(list);
      })
      .catch((e) => onToast("err", t("vaultErrLoad"), String(e)));
    return () => {
      alive = false;
    };
  }, [rootId, parentId, onToast, t]);

  const doProbe = async () => {
    try {
      const p = await api.volumeProbe(volPath);
      setProbe(p);
    } catch (e) {
      onToast("err", t("vaultErrProbe"), String(e));
    }
  };

  const doRegister = async () => {
    try {
      const v = await api.volumeRegister(volPath, volLabel, volRole);
      await load();
      setImpVolume(v.id);
      setVolLabel("");
      setProbe(null);
      onToast("ok", t("vaultBtnRegister"), v.label || v.rootPath);
    } catch (e) {
      onToast("err", t("vaultErrRegister"), String(e));
    }
  };

  const doUnregister = async (id: string) => {
    try {
      await api.volumeUnregister(id);
      await load();
    } catch (e) {
      onToast("err", t("vaultErrUnregister"), String(e));
    }
  };

  const pickDir = async () => {
    if (isHubEmbedded()) return;
    const picked = await open({ directory: true, multiple: false });
    if (typeof picked === "string") setImpPath(picked);
  };

  const doImport = async () => {
    if (!impVolume) {
      onToast("warn", t("vaultNoVolume"));
      return;
    }
    setImporting(true);
    setProgressMsg(t("vaultImporting"));
    try {
      const r = await api.vaultImport(
        impName,
        impPath,
        impVolume,
        [],
        [],
        (_done, _total, msg) => {
          if (msg) setProgressMsg(msg);
        },
      );
      onToast(
        "ok",
        t("vaultImportTitle"),
        t("vaultImportDone", { files: r.files, dirs: r.dirs }),
      );
      await load();
      setRootId(r.rootId);
      setCrumbs([]);
    } catch (e) {
      onToast("err", t("vaultErrImport"), String(e));
    } finally {
      setImporting(false);
      setProgressMsg("");
    }
  };

  const doClear = async () => {
    if (!window.confirm(t("vaultConfirmClear"))) return;
    try {
      await api.vaultClear();
      setRootId(null);
      setCrumbs([]);
      await load();
    } catch (e) {
      onToast("err", t("vaultErrClear"), String(e));
    }
  };

  // ---- 镜像落点（P7） ----

  const pickMirrorDir = async () => {
    if (isHubEmbedded()) return;
    try {
      const picked = await open({ directory: true, multiple: false });
      if (typeof picked === "string") setMirPath(picked);
    } catch {
      /* 用户取消 */
    }
  };

  const doSetMirror = async (clear: boolean) => {
    if (!rootId) return;
    try {
      await api.vaultSetMirror(
        rootId,
        clear ? "" : mirVolume,
        clear ? "" : mirPath,
      );
      onToast("ok", clear ? t("vaultMirrorClear") : t("vaultMirrorSave"));
      await load();
    } catch (e) {
      onToast("err", t("vaultErrMirror"), String(e));
    }
  };

  const doSeedMirror = async () => {
    const r = roots.find((x) => x.id === rootId);
    if (!r || !r.mirrorVolumeId || seedRunning) return;
    if (!window.confirm(t("vaultMirrorSeedConfirm", { name: r.name }))) return;
    setSeedRunning(true);
    setSeedMsg("");
    try {
      const result = await api.vaultSeedMirror(r.id, (done, total, msg) => {
        setSeedMsg(t("vaultMirrorSeedRunning", { done, total, label: msg ?? "" }));
      });
      onToast(
        result.canceled || result.errors.length ? "warn" : "ok",
        result.canceled
          ? t("vaultMatCanceled")
          : result.errors.length
            ? t("vaultErrMirrorSeed")
            : t("vaultMirrorSeedDone"),
        result.message,
      );
      for (const e of result.errors.slice(0, 5)) {
        onToast("warn", t("vaultErrMirrorSeed"), e);
      }
    } catch (e) {
      onToast("err", t("vaultErrMirrorSeed"), String(e));
    } finally {
      setSeedRunning(false);
      setSeedMsg("");
    }
  };

  const openNode = (n: VaultNodeInfo) => {
    setSelected(n);
    if (n.kind !== "dir" || !n.hasChildren) return;
    setCrumbs((prev) => [...prev, { id: n.id, name: n.name }]);
  };

  // ---- P3/P4 ----

  const refreshAfterOp = useCallback(async () => {
    await Promise.all([
      api.vaultList(rootId!, parentId).then(setNodes),
      api.vaultStatus().then(setStatus),
      rootId ? api.vaultOps(rootId, 50).then(setOps) : Promise.resolve(),
    ]);
    // 刷新目录选项（当前目录列表里的子目录）
    if (rootId) {
      const all = await api.vaultList(rootId, parentId);
      setDirOptions(all.filter((n) => n.kind === "dir"));
      setMoveTarget("");
    }
    setSelected(null);
    setCheckedIds([]);
    await loadExtras();
  }, [rootId, parentId, loadExtras]);

  // 收集所有目录作为移动目标（含根目录选项）
  useEffect(() => {
    if (!rootId) {
      setDirOptions([]);
      return;
    }
    let alive = true;
    api
      .vaultList(rootId, null)
      .then((top) => {
        if (!alive) return;
        // 顶级目录 + 当前节点的子目录，够用且开销小
        const dirs = top.filter((n) => n.kind === "dir");
        setDirOptions(dirs);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [rootId, parentId]);

  useEffect(() => {
    if (!rootId) {
      setOps([]);
      return;
    }
    let alive = true;
    api
      .vaultOps(rootId, 50)
      .then((list) => {
        if (alive) setOps(list);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [rootId]);

  const runOp = async (
    label: string,
    fn: () => Promise<{ affected: number; kind: string }>,
  ) => {
    try {
      const r = await fn();
      onToast(
        "ok",
        label,
        t("vaultOpDone", { kind: r.kind, n: r.affected }),
      );
      await refreshAfterOp();
    } catch (e) {
      onToast("err", t("vaultOpFailed"), String(e));
    }
  };

  const doRename = async () => {
    if (!selected) return onToast("warn", t("vaultNoSelection"));
    const name = window.prompt(t("vaultBtnRename"), selected.name);
    if (!name || !name.trim()) return;
    await runOp(t("vaultBtnRename"), () => api.vaultRename(selected.id, name.trim()));
  };

  const doCopy = async () => {
    if (!selected) return onToast("warn", t("vaultNoSelection"));
    const target = moveTarget || null;
    await runOp(t("vaultBtnCopy"), () => api.vaultCopy(selected.id, target));
  };

  const doMove = async () => {
    if (!selected) return onToast("warn", t("vaultNoSelection"));
    const target = moveTarget || null;
    await runOp(t("vaultBtnMove"), () => api.vaultMove(selected.id, target));
  };

  const doDelete = async () => {
    if (!selected) return onToast("warn", t("vaultNoSelection"));
    if (!window.confirm(t("vaultConfirmDelete", { name: selected.name }))) return;
    await runOp(t("vaultBtnDelete"), () => api.vaultDelete(selected.id));
  };

  const doUndo = async () => {
    if (!rootId) return;
    try {
      const r = await api.vaultUndo(rootId);
      onToast("ok", t("vaultBtnUndo"), t("vaultUndoDone", { kind: r.kind }));
      await refreshAfterOp();
    } catch (e) {
      onToast("err", t("vaultBtnUndo"), String(e));
    }
  };

  const doPreview = async () => {
    try {
      const p = await api.materializePreview();
      setPlan(p);
      if (p.steps.length === 0) onToast("warn", t("vaultMatPreviewTitle"), t("vaultMatEmpty"));
    } catch (e) {
      onToast("err", t("vaultErrMat"), String(e));
    }
  };

  const doMaterialize = async () => {
    if (matRunning) return;
    if (!plan || plan.totals.ops === 0) {
      onToast("warn", t("vaultMatStart"), t("vaultMatEmpty"));
      return;
    }
    if (!window.confirm(t("vaultMatConfirm", { ops: plan.totals.ops }))) return;
    setMatRunning(true);
    setMatMsg("");
    try {
      const r = await api.materializeStart((done, total, msg) => {
        setMatMsg(t("vaultMatRunning", { done, total, label: msg ?? "" }));
      });
      onToast(
        r.canceled ? "warn" : r.errors.length ? "warn" : "ok",
        r.canceled
          ? t("vaultMatCanceled")
          : r.errors.length
            ? t("vaultMatFailed")
            : t("vaultMatDone"),
        r.message,
      );
      if (r.mirrorErrors.length) {
        for (const e of r.mirrorErrors) onToast("warn", t("vaultMirror"), e);
      }
      setPlan(null);
      await Promise.all([
        api.vaultStatus().then(setStatus),
        rootId ? api.vaultOps(rootId, 50).then(setOps) : Promise.resolve(),
      ]);
    } catch (e) {
      onToast("err", t("vaultErrMat"), String(e));
    } finally {
      setMatRunning(false);
      setMatMsg("");
    }
  };

  // ---- P5/P6 ----

  const toggleCheck = (id: string) =>
    setCheckedIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );

  const doReconcile = async () => {
    if (!rootId) return onToast("warn", t("vaultTreeEmpty"));
    setReconRunning(true);
    setReconMsg("");
    setRecon(null);
    try {
      const r = await api.vaultReconcile(rootId, (_done, _total, msg) => {
        setReconMsg(t("vaultReconcileRunning", { label: msg ?? "" }));
      });
      setRecon(r);
      setAcceptAdded(r.added > 0);
      setAcceptRemoved(false);
      setAcceptModified(r.modified > 0);
    } catch (e) {
      onToast("err", t("vaultErrReconcile"), String(e));
    } finally {
      setReconRunning(false);
      setReconMsg("");
    }
  };

  const doReconcileApply = async () => {
    if (!rootId || !recon) return;
    if (!window.confirm(t("vaultReconcileConfirm"))) return;
    try {
      const r = await api.vaultReconcileApply(
        rootId,
        acceptAdded,
        acceptRemoved,
        acceptModified,
      );
      onToast(
        "ok",
        t("vaultSecReconcile"),
        t("vaultReconcileDone", {
          a: r.addedFiles,
          d: r.addedDirs,
          r: r.removed,
          m: r.modified,
        }),
      );
      setRecon(null);
      await Promise.all([
        api.vaultRoots().then(setRoots),
        api.vaultStatus().then(setStatus),
        api.vaultList(rootId, parentId).then(setNodes),
        loadExtras(),
      ]);
    } catch (e) {
      onToast("err", t("vaultErrReconcile"), String(e));
    }
  };

  const doSearch = async () => {
    try {
      setSearchResults(await api.vaultSearch(query, rootId ?? undefined));
    } catch (e) {
      onToast("err", t("vaultErrExtras"), String(e));
    }
  };

  const doRecycleChange = async (item: RecycleItem, purge: boolean) => {
    if (purge && !window.confirm(t("vaultRecycleConfirm", { name: item.name }))) return;
    try {
      const r = purge
        ? await api.vaultRecyclePurge(item.id)
        : await api.vaultRecycleRestore(item.id);
      onToast("ok", t("vaultSecRecycle"), t("vaultRecycleDone", { n: r.affected }));
      await Promise.all([
        loadExtras(),
        api.vaultStatus().then(setStatus),
        api.vaultList(rootId ?? item.rootId, parentId).then(setNodes),
      ]);
    } catch (e) {
      onToast("err", t("vaultErrExtras"), String(e));
    }
  };

  const doRecycleExpire = async () => {
    setExpiring(true);
    try {
      const r = await api.vaultRecycleExpire();
      onToast(
        "ok",
        t("vaultSecRecycle"),
        t("vaultRecycleExpireDone", { n: r.expired, s: r.skipped, g: r.groups }),
      );
      await Promise.all([
        loadExtras(),
        api.vaultStatus().then(setStatus),
        api.vaultList(rootId ?? "", parentId).then(setNodes),
      ]);
    } catch (e) {
      onToast("err", t("vaultRecycleExpireErr"), String(e));
    } finally {
      setExpiring(false);
    }
  };

  const doBatch = async () => {
    if (checkedIds.length === 0) return onToast("warn", t("vaultNoSelection"));
    if (
      batchOp === "delete" &&
      !window.confirm(t("vaultBatchConfirmDelete", { n: checkedIds.length }))
    )
      return;
    try {
      const r: BatchResult = await api.vaultBatch(
        checkedIds,
        batchOp,
        moveTarget || null,
        batchPrefix,
      );
      if (r.error) {
        onToast("warn", t("vaultBatchFailed"), r.error);
      } else {
        onToast("ok", t("vaultSecBatch", { n: r.done }), t("vaultBatchDone", { n: r.done }));
      }
      await refreshAfterOp();
    } catch (e) {
      onToast("err", t("vaultErrExtras"), String(e));
    }
  };

  const roleLabel = (role: string) =>
    role === "mirror"
      ? t("vaultRoleMirror")
      : role === "spare"
        ? t("vaultRoleSpare")
        : t("vaultRolePrimary");

  return (
    <div className="vault-view">
      <div className="page-head">
        <div>
          <h1>{t("vaultTitle")}</h1>
          <p className="muted">{t("vaultHint")}</p>
        </div>
        {status && (
          <span className="chip">
            {t("vaultStatus", {
              v: status.volumes,
              r: status.roots,
              f: status.files,
              d: status.dirs,
            })}
          </span>
        )}
      </div>

      <section className="section">
        <div className="section-title">
          <IconFolder width={15} height={15} /> {t("vaultSecVolumes")}
        </div>
        {volumes.length === 0 ? (
          <div className="empty">
            <div className="empty-title">{t("vaultVolEmpty")}</div>
            <div className="muted">{t("vaultVolEmptyDesc")}</div>
          </div>
        ) : (
          <div className="vault-vol-list">
            {volumes.map((v) => (
              <div className="vault-vol" key={v.id}>
                <div className="vault-vol-main">
                  <div className="vault-vol-name">
                    {v.label || v.id}
                    <span className={`status-tag ${v.online ? "ok" : "warn"}`}>
                      {v.online ? t("vaultOnline") : t("vaultOffline")}
                    </span>
                    <span className="chip">{roleLabel(v.role)}</span>
                  </div>
                  <div className="mono muted vault-vol-path">{v.rootPath}</div>
                  <div className="muted vault-vol-meta">
                    {formatBytes(v.freeBytes)} / {formatBytes(v.capacityBytes)} ·{" "}
                    {v.id}
                  </div>
                </div>
                <button
                  className="btn btn-ghost btn-sm"
                  onClick={() => void doUnregister(v.id)}
                >
                  <IconTrash width={13} height={13} /> {t("vaultBtnUnregister")}
                </button>
              </div>
            ))}
          </div>
        )}

        <div className="vault-form">
          <div className="input-row">
            <input
              className="input"
              placeholder="D:\\或 \\\\server\\share\\"
              value={volPath}
              onChange={(e) => setVolPath(e.target.value)}
            />
            <button
              className="btn btn-ghost"
              disabled={!volPath.trim()}
              onClick={() => void doProbe()}
            >
              <IconEye width={14} height={14} /> {t("vaultBtnProbe")}
            </button>
          </div>
          {probe && (
            <div className={`notice ${probe.available ? "" : "warn"}`}>
              {probe.available
                ? t("vaultProbeResult", {
                    label: probe.label || "-",
                    serial: probe.serial || "-",
                    free: formatBytes(probe.freeBytes),
                    total: formatBytes(probe.capacityBytes),
                  })
                : t("vaultProbeFail")}
            </div>
          )}
          <div className="input-row">
            <input
              className="input"
              placeholder={t("vaultLabelVol")}
              value={volLabel}
              onChange={(e) => setVolLabel(e.target.value)}
            />
            <select
              className="input"
              value={volRole}
              onChange={(e) => setVolRole(e.target.value)}
            >
              <option value="primary">{t("vaultRolePrimary")}</option>
              <option value="mirror">{t("vaultRoleMirror")}</option>
              <option value="spare">{t("vaultRoleSpare")}</option>
            </select>
            <button
              className="btn btn-primary"
              disabled={!volPath.trim()}
              onClick={() => void doRegister()}
            >
              <IconPlus width={14} height={14} /> {t("vaultBtnRegister")}
            </button>
          </div>
        </div>
      </section>

      <section className="section">
        <div className="section-title">
          <IconPlus width={15} height={15} /> {t("vaultImportTitle")}
        </div>
        <div className="vault-form">
          <div className="input-row">
            <input
              className="input"
              placeholder={t("vaultRootName")}
              value={impName}
              onChange={(e) => setImpName(e.target.value)}
            />
            <select
              className="input"
              value={impVolume}
              onChange={(e) => setImpVolume(e.target.value)}
            >
              {volumes.length === 0 && <option value="">{t("vaultNoVolume")}</option>}
              {volumes.map((v) => (
                <option key={v.id} value={v.id}>
                  {v.label || v.id} · {v.rootPath}
                </option>
              ))}
            </select>
          </div>
          <div className="input-row">
            <input
              className="input"
              placeholder={t("vaultRootPath")}
              value={impPath}
              onChange={(e) => setImpPath(e.target.value)}
            />
            {!isHubEmbedded() && (
              <button className="btn btn-ghost" onClick={() => void pickDir()}>
                <IconFolder width={14} height={14} /> ...
              </button>
            )}
            <button
              className="btn btn-primary"
              disabled={importing || !impPath.trim() || !impVolume}
              onClick={() => void doImport()}
            >
              {importing ? t("vaultImporting") : t("vaultBtnImport")}
            </button>
          </div>
          {progressMsg && <div className="notice">{progressMsg}</div>}
        </div>
      </section>

      <section className="section">
        <div className="section-title">
          <IconEye width={15} height={15} /> {t("vaultSecTree")}
          {roots.length > 0 && (
            <button className="btn btn-ghost btn-sm vault-clear" onClick={() => void doClear()}>
              <IconTrash width={13} height={13} /> {t("vaultBtnClear")}
            </button>
          )}
        </div>
        <div className="notice">{t("vaultOpHint")}</div>

        {roots.length === 0 ? (
          <div className="empty">
            <div className="empty-title">{t("vaultTreeEmpty")}</div>
            <div className="muted">{t("vaultTreeEmptyDesc")}</div>
          </div>
        ) : (
          <>
            <div className="vault-roots">
              {roots.map((r) => (
                <button
                  key={r.id}
                  className={`vault-root-tab ${rootId === r.id ? "active" : ""}`}
                  onClick={() => {
                    setRootId(r.id);
                    setCrumbs([]);
                  }}
                >
                  {r.name}
                  <span className="muted"> {r.fileCount}</span>
                </button>
              ))}
            </div>
            {/* 镜像落点配置 */}
            <div className="vault-mirror">
              <div className="vault-mirror-head">
                <IconSync width={14} height={14} /> {t("vaultMirror")}
                <span className="muted">
                  {roots.find((x) => x.id === rootId)?.mirrorVolumeId
                    ? roots.find((x) => x.id === rootId)?.mirrorRootPath
                    : t("vaultMirrorNone")}
                </span>
              </div>
              <div className="notice">{t("vaultMirrorHint")}</div>
              <div className="input-row">
                <select
                  className="input"
                  value={mirVolume}
                  onChange={(e) => setMirVolume(e.target.value)}
                >
                  <option value="">{t("vaultMirrorVolume")}</option>
                  {volumes
                    .filter((v) => v.id !== roots.find((x) => x.id === rootId)?.volumeId)
                    .map((v) => (
                      <option key={v.id} value={v.id}>
                        {v.label} ({v.role})
                      </option>
                    ))}
                </select>
                <input
                  className="input"
                  placeholder={t("vaultMirrorPath")}
                  value={mirPath}
                  onChange={(e) => setMirPath(e.target.value)}
                />
                {!isHubEmbedded() && (
                  <button className="btn btn-ghost" onClick={() => void pickMirrorDir()}>
                    {t("vaultMirrorPick")}
                  </button>
                )}
                <button
                  className="btn btn-primary btn-sm"
                  disabled={!mirVolume}
                  onClick={() => void doSetMirror(false)}
                >
                  {t("vaultMirrorSave")}
                </button>
                {roots.find((x) => x.id === rootId)?.mirrorVolumeId && (
                  <button
                    className="btn btn-ghost btn-sm"
                    onClick={() => void doSetMirror(true)}
                  >
                    {t("vaultMirrorClear")}
                  </button>
                )}
              </div>
              <div className="notice">{t("vaultMirrorSeedHint")}</div>
              {seedMsg && <div className="vault-seed-msg">{seedMsg}</div>}
              <button
                className="btn btn-ghost btn-sm"
                disabled={
                  !rootId ||
                  !roots.find((x) => x.id === rootId)?.mirrorVolumeId ||
                  seedRunning
                }
                onClick={() => void doSeedMirror()}
              >
                {t("vaultMirrorSeed")}
              </button>
            </div>

            <div className="vault-crumbs">
              {crumbs.map((c, i) => (
                <span key={c.id}>
                  <button
                    className="vault-crumb"
                    onClick={() => setCrumbs((prev) => prev.slice(0, i))}
                  >
                    {c.name}
                  </button>
                  <IconArrowRight width={12} height={12} />
                </span>
              ))}
            </div>
            <div className="table-wrap">
              <table className="vault-table">
                <thead>
                  <tr>
                    <th style={{ width: 28 }}>
                      <input
                        type="checkbox"
                        checked={nodes.length > 0 && checkedIds.length === nodes.length}
                        onChange={(e) =>
                          setCheckedIds(e.target.checked ? nodes.map((n) => n.id) : [])
                        }
                      />
                    </th>
                    <th>{t("vaultRootName")}</th>
                    <th>{t("vaultLabelRole")}</th>
                    <th>{t("thAdded")}</th>
                  </tr>
                </thead>
                <tbody>
                  {nodes.length === 0 && (
                    <tr>
                      <td colSpan={4} className="muted">
                        {t("vaultTreeEmptyDesc")}
                      </td>
                    </tr>
                  )}
                  {nodes.map((n) => (
                    <tr
                      key={n.id}
                      className={`${n.kind === "dir" && n.hasChildren ? "clickable" : ""} ${selected?.id === n.id ? "vault-selected" : ""}`}
                      onClick={() => openNode(n)}
                    >
                      <td onClick={(e) => e.stopPropagation()}>
                        <input
                          type="checkbox"
                          checked={checkedIds.includes(n.id)}
                          onChange={() => toggleCheck(n.id)}
                        />
                      </td>
                      <td>
                        <IconFolder width={14} height={14} /> {n.name}
                      </td>
                      <td>
                        {n.kind === "dir" ? t("vaultKindDir") : t("vaultKindFile")}
                      </td>
                      <td>{n.kind === "file" ? formatBytes(n.size) : "-"}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            {status && status.pendingOps > 0 && (
              <div className="notice">
                <IconCheck width={13} height={13} />{" "}
                {t("vaultPendingOps", { n: status.pendingOps })}
              </div>
            )}

            {/* 逻辑操作工具栏 */}
            <div className="vault-opbar">
              <div className="vault-selected-line">
                {selected
                  ? t("vaultSelected", { name: selected.name })
                  : t("vaultNoSelection")}
              </div>
              <div className="input-row">
                <select
                  className="input"
                  value={moveTarget}
                  onChange={(e) => setMoveTarget(e.target.value)}
                >
                  <option value="">{t("vaultRootTarget")}</option>
                  {dirOptions.map((d) => (
                    <option key={d.id} value={d.id}>
                      {d.primaryRel}
                    </option>
                  ))}
                </select>
                <button className="btn btn-ghost btn-sm" onClick={() => void doCopy()} disabled={!selected}>
                  {t("vaultBtnCopy")}
                </button>
                <button className="btn btn-ghost btn-sm" onClick={() => void doMove()} disabled={!selected}>
                  {t("vaultBtnMove")}
                </button>
              </div>
              <div className="input-row">
                <button className="btn btn-ghost btn-sm" onClick={() => void doRename()} disabled={!selected}>
                  {t("vaultBtnRename")}
                </button>
                <button className="btn btn-ghost btn-sm" onClick={() => void doDelete()} disabled={!selected}>
                  <IconTrash width={13} height={13} /> {t("vaultBtnDelete")}
                </button>
                <button className="btn btn-ghost btn-sm" onClick={() => void doUndo()}>
                  {t("vaultBtnUndo")}
                </button>
              </div>
            </div>

            {/* P6：批量操作 */}
            <div className="vault-opbar">
              <div className="vault-selected-line">
                {t("vaultSecBatch", { n: checkedIds.length })}
              </div>
              <div className="input-row">
                <button className="btn btn-ghost btn-sm" onClick={() => setCheckedIds(nodes.map((n) => n.id))}>
                  {t("vaultBtnSelectAll")}
                </button>
                <button className="btn btn-ghost btn-sm" onClick={() => setCheckedIds([])}>
                  {t("vaultBtnClearSelection")}
                </button>
                <select
                  className="input"
                  value={batchOp}
                  onChange={(e) => setBatchOp(e.target.value)}
                >
                  <option value="copy">{t("vaultBatchCopy")}</option>
                  <option value="move">{t("vaultBatchMove")}</option>
                  <option value="delete">{t("vaultBatchDelete")}</option>
                  <option value="rename-prefix">{t("vaultBatchPrefixOp")}</option>
                </select>
                <input
                  className="input"
                  value={batchPrefix}
                  onChange={(e) => setBatchPrefix(e.target.value)}
                  placeholder={t("vaultBatchPrefix")}
                />
                <button
                  className="btn btn-primary btn-sm"
                  onClick={() => void doBatch()}
                  disabled={checkedIds.length === 0}
                >
                  {t("vaultSecBatch", { n: checkedIds.length })}
                </button>
              </div>
            </div>
          </>
        )}
      </section>

      {/* P6：搜索 */}
      <section className="section">
        <div className="section-title">
          <IconEye width={15} height={15} /> {t("vaultSecSearch")}
        </div>
        <div className="input-row">
          <input
            className="input"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") void doSearch();
            }}
            placeholder={t("vaultSearchPlaceholder")}
          />
          <button className="btn btn-ghost" onClick={() => void doSearch()} disabled={!query.trim()}>
            {t("vaultSecSearch")}
          </button>
        </div>
        {searchResults.length > 0 ? (
          <div className="table-wrap">
            <table className="vault-table">
              <thead>
                <tr>
                  <th>{t("vaultRootName")}</th>
                  <th>{t("vaultLabelRole")}</th>
                  <th>{t("vaultRootPath")}</th>
                </tr>
              </thead>
              <tbody>
                {searchResults.map((n) => (
                  <tr key={n.id}>
                    <td>{n.name}</td>
                    <td>{n.kind === "dir" ? t("vaultKindDir") : t("vaultKindFile")}</td>
                    <td className="mono">{n.primaryRel}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          query.trim() && <div className="muted">{t("vaultSearchEmpty")}</div>
        )}
      </section>

      {/* P5：显式扫描对账 */}
      <section className="section">
        <div className="section-title">
          <IconSync width={15} height={15} /> {t("vaultSecReconcile")}
        </div>
        <div className="notice">{t("vaultReconcileHint")}</div>
        <div className="input-row">
          <button
            className="btn btn-ghost"
            onClick={() => void doReconcile()}
            disabled={!rootId || reconRunning}
          >
            {t("vaultBtnReconcile")}
          </button>
        </div>
        {reconMsg && <div className="notice">{reconMsg}</div>}
        {recon && (
          <div className="vault-plan">
            {recon.conflicts.map((c, i) => (
              <div className="notice warn" key={i}>
                {t("vaultReconcileConflict", { text: c })}
              </div>
            ))}
            <div className="vault-plan-summary">
              {recon.added + recon.removed + recon.modified === 0
                ? t("vaultReconcileEmpty")
                : t("vaultReconcileSummary", {
                    n: recon.scannedFiles,
                    a: recon.added,
                    r: recon.removed,
                    m: recon.modified,
                  })}
            </div>
            <div className="input-row">
              <label className="vault-check">
                <input
                  type="checkbox"
                  checked={acceptAdded}
                  onChange={(e) => setAcceptAdded(e.target.checked)}
                  disabled={recon.added === 0}
                />
                {t("vaultAcceptAdded", { n: recon.added })}
              </label>
              <label className="vault-check">
                <input
                  type="checkbox"
                  checked={acceptRemoved}
                  onChange={(e) => setAcceptRemoved(e.target.checked)}
                  disabled={recon.removed === 0}
                />
                {t("vaultAcceptRemoved", { n: recon.removed })}
              </label>
              <label className="vault-check">
                <input
                  type="checkbox"
                  checked={acceptModified}
                  onChange={(e) => setAcceptModified(e.target.checked)}
                  disabled={recon.modified === 0}
                />
                {t("vaultAcceptModified", { n: recon.modified })}
              </label>
            </div>
            <button
              className="btn btn-primary"
              onClick={() => void doReconcileApply()}
              disabled={
                recon.conflicts.length > 0 ||
                (!acceptAdded && !acceptRemoved && !acceptModified)
              }
            >
              {t("vaultBtnReconcileApply")}
            </button>
            {recon.changes.length > 0 && (
              <div className="table-wrap">
                <table className="vault-table">
                  <thead>
                    <tr>
                      <th>{t("vaultLabelRole")}</th>
                      <th>{t("vaultLabelRole")}</th>
                      <th>{t("vaultRootPath")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {recon.changes.slice(0, 100).map((c, i) => (
                      <tr key={i}>
                        <td>{c.kind}</td>
                        <td>{c.nodeKind}</td>
                        <td className="mono">{c.path}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        )}
      </section>

      {/* P6：回收站 */}
      <section className="section">
        <div className="section-title">
          <IconAlert width={15} height={15} /> {t("vaultSecRecycle")}
        </div>
        <div className="notice">
          {t("vaultRecycleHint")}
          <button
            className="btn btn-ghost btn-sm"
            style={{ marginLeft: 8 }}
            disabled={expiring}
            onClick={() => void doRecycleExpire()}
          >
            {expiring ? t("vaultRecycleExpiring") : t("vaultRecycleExpireBtn")}
          </button>
        </div>
        {recycle.length === 0 ? (
          <div className="muted">{t("vaultRecycleEmpty")}</div>
        ) : (
          <div className="table-wrap">
            <table className="vault-table">
              <thead>
                <tr>
                  <th>{t("vaultRootName")}</th>
                  <th>{t("vaultRootPath")}</th>
                  <th>{t("vaultLabelRole")}</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {recycle.map((item) => (
                  <tr key={item.id}>
                    <td>{item.name}</td>
                    <td className="mono">{item.primaryRel}</td>
                    <td>{item.rootName}</td>
                    <td>
                      <button
                        className="btn btn-ghost btn-sm"
                        onClick={() => void doRecycleChange(item, false)}
                      >
                        {t("vaultBtnRestore")}
                      </button>
                      <button
                        className="btn btn-ghost btn-sm"
                        onClick={() => void doRecycleChange(item, true)}
                      >
                        {t("vaultBtnPurge")}
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>

      {/* P6：容量 */}
      <section className="section">
        <div className="section-title">
          <IconSync width={15} height={15} /> {t("vaultSecCapacity")}
        </div>
        {!capacity || (capacity.volumes.length === 0 && capacity.roots.length === 0) ? (
          <div className="muted">{t("vaultCapacityEmpty")}</div>
        ) : (
          <div className="vault-plan">
            <div className="vault-plan-summary">
              {t("vaultCapacityTotal", { b: formatBytes(capacity.totalBytes) })}
            </div>
            {capacity.roots.map((r) => (
              <div className="vault-selected-line" key={r.id}>
                {t("vaultCapacityRoot", {
                  n: r.name,
                  f: r.files,
                  b: formatBytes(r.bytes),
                })}
              </div>
            ))}
            {capacity.volumes.map((v) => (
              <div className="vault-selected-line" key={v.id}>
                {t("vaultCapacityVolume", {
                  n: v.label || v.id,
                  u: formatBytes(v.bytes),
                  c: formatBytes(v.capacityBytes),
                  p: v.capacityBytes > 0
                    ? Math.round((v.bytes / v.capacityBytes) * 100)
                    : 0,
                })}
              </div>
            ))}
          </div>
        )}
      </section>

      {/* P4：物化到硬盘 */}
      <section className="section">
        <div className="section-title">
          <IconArrowRight width={15} height={15} /> {t("vaultSecOps")}
        </div>
        <div className="input-row">
          <button className="btn btn-ghost" onClick={() => void doPreview()} disabled={matRunning}>
            {t("vaultMatPreview")}
          </button>
          <button
            className="btn btn-primary"
            onClick={() => void doMaterialize()}
            disabled={matRunning || !plan || plan.totals.ops === 0}
          >
            {t("vaultMatStart")}
          </button>
          {matRunning && (
            <button
              className="btn btn-ghost"
              onClick={() => void api.materializeCancel()}
            >
              {t("vaultMatCancel")}
            </button>
          )}
        </div>
        {matMsg && <div className="notice">{matMsg}</div>}
        {plan && (
          <div className="vault-plan">
            <div className="vault-plan-summary">
              {plan.totals.ops === 0
                ? t("vaultMatEmpty")
                : t("vaultMatSummary", {
                    ops: plan.totals.ops,
                    r: plan.totals.renames,
                    c: plan.totals.copies,
                    d: plan.totals.deletes,
                    b: formatBytes(plan.totals.bytes),
                  })}
            </div>
            {plan.warnings.slice(0, 8).map((w, i) => (
              <div className="notice warn" key={i}>
                {t("vaultMatWarn", { text: w })}
              </div>
            ))}
            {plan.steps.length > 0 && (
              <div className="table-wrap">
                <table className="vault-table">
                  <thead>
                    <tr>
                      <th>#</th>
                      <th>{t("vaultLabelRole")}</th>
                      <th>{t("vaultRootPath")}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {plan.steps.slice(0, 100).map((s, i) => (
                      <tr key={i}>
                        <td>{s.opId}</td>
                        <td>{s.kind}</td>
                        <td className="mono">{s.from || s.to}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        )}

        {/* 操作记录 */}
        <div className="section-title vault-ops-head">
          <IconCheck width={15} height={15} /> {t("vaultOpsTitle")}
        </div>
        {ops.length === 0 ? (
          <div className="muted">{t("vaultOpsEmpty")}</div>
        ) : (
          <div className="table-wrap">
            <table className="vault-table">
              <thead>
                <tr>
                  <th>#</th>
                  <th>{t("vaultLabelRole")}</th>
                  <th>{t("vaultRootPath")}</th>
                  <th>{t("vaultLabelRole")}</th>
                </tr>
              </thead>
              <tbody>
                {ops.map((o) => (
                  <tr key={o.id}>
                    <td>{o.id}</td>
                    <td>{o.kind}</td>
                    <td className="mono">{o.toPath || o.fromPath || "-"}</td>
                    <td>
                      <span className={`status-tag ${o.status === "applied" ? "ok" : o.status === "failed" ? "failed" : "warn"}`}>
                        {o.status === "pending"
                          ? t("vaultOpStatusPending")
                          : o.status === "applied"
                            ? t("vaultOpStatusApplied")
                            : o.status === "failed"
                              ? t("vaultOpStatusFailed")
                              : t("vaultOpStatusCancelled")}
                      </span>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </section>
    </div>
  );
}
