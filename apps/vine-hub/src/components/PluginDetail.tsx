import { useCallback, useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import type { LogFileInfo, PluginView } from "../types";
import {
  getHostApiVersion,
  openLogsDir,
  openPluginDir,
  pluginLogs,
  readPluginLog,
  taskStart,
} from "../api";
import { PulsePanel } from "./PulsePanel";
import { PanelFrame } from "./PanelFrame";

interface Props {
  plugin: PluginView;
  busy: boolean;
  onLaunch: () => void;
  onOverrideSave: (path: string | null) => void;
  onToggleEnabled: () => void;
  onUninstall: (id: string, deleteData: boolean) => void;
  onNotify: (level: "info" | "error", message: string) => void;
}

function formatSize(size: number): string {
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KiB`;
  return `${(size / 1024 / 1024).toFixed(1)} MiB`;
}

function formatUnix(secs: number): string {
  if (!secs) return "—";
  return new Date(secs * 1000).toLocaleString();
}

/** apiVersion 门禁提示：major 不同或 minor 高于宿主即不兼容。 */
function apiIncompatible(pluginApi: string, hostApi: string): boolean {
  const parse = (v: string) => v.split(".").map((n) => parseInt(n, 10) || 0);
  const [pm, pn] = parse(pluginApi);
  const [hm, hn] = parse(hostApi);
  return pm !== hm || pn > hn;
}

export function PluginDetail({
  plugin,
  busy,
  onLaunch,
  onOverrideSave,
  onToggleEnabled,
  onUninstall,
  onNotify,
}: Props) {
  const [draft, setDraft] = useState<string>(plugin.entryOverride ?? "");

  // P4.3：宿主 api 版本 + sidecar 日志
  const [hostApi, setHostApi] = useState<string>("");
  const [logs, setLogs] = useState<LogFileInfo[]>([]);
  const [logContent, setLogContent] = useState<{ name: string; text: string } | null>(
    null,
  );
  const [logLoading, setLogLoading] = useState(false);

  // P4.1：卸载确认态
  const [confirmUninstall, setConfirmUninstall] = useState(false);
  const [deleteData, setDeleteData] = useState(true);

  // 切换插件时同步草稿与面板选择
  const [lastId, setLastId] = useState(plugin.id);
  const [activePanel, setActivePanel] = useState<string | null>(null);
  if (lastId !== plugin.id) {
    setLastId(plugin.id);
    setDraft(plugin.entryOverride ?? "");
    setActivePanel(null);
    setConfirmUninstall(false);
    setLogContent(null);
  }

  const refreshLogs = useCallback(
    async (id: string) => {
      try {
        setLogs(await pluginLogs(id));
      } catch {
        setLogs([]);
      }
    },
    [],
  );

  useEffect(() => {
    void (async () => {
      try {
        setHostApi(await getHostApiVersion());
      } catch {
        /* ignore */
      }
      void refreshLogs(plugin.id);
    })();
  }, [plugin.id, refreshLogs]);

  const viewLog = async (name: string) => {
    setLogLoading(true);
    try {
      const text = await readPluginLog(plugin.id, name);
      setLogContent({ name, text });
    } catch (e) {
      onNotify("error", String(e));
    } finally {
      setLogLoading(false);
    }
  };

  // ---------- D：命令型插件（vine.seal）转移表单 ----------
  const isTransferPlugin = (plugin.commands ?? []).includes("transfer.start");
  const [tfSources, setTfSources] = useState("");
  const [tfDest, setTfDest] = useState("");
  const [tfMode, setTfMode] = useState("copy");
  const [tfAlgo, setTfAlgo] = useState("sha256");
  const [tfConflict, setTfConflict] = useState("rename");
  const [tfPerfect, setTfPerfect] = useState(false);
  const [tfSkipIdentical, setTfSkipIdentical] = useState(true);
  const [tfBusy, setTfBusy] = useState(false);
  if (lastId !== plugin.id && (tfDest || tfSources)) {
    setTfDest("");
    setTfSources("");
    setTfMode("copy");
  }

  const pickDestDir = async () => {
    const picked = await open({ directory: true, multiple: false });
    if (picked && !Array.isArray(picked)) setTfDest(picked);
  };

  const startTransfer = async () => {
    setTfBusy(true);
    try {
      await taskStart(plugin.id, "transfer.start", {
        sources: tfSources
          .split("\n")
          .map((s) => s.trim())
          .filter(Boolean),
        dest: tfDest,
        mode: tfMode,
        algo: tfAlgo,
        conflict: tfConflict,
        perfect: tfPerfect,
        skipIdentical: tfSkipIdentical,
      });
      onNotify("info", "转移任务已发起，可在任务中心查看进度与结果");
    } catch (e) {
      onNotify("error", String(e));
    } finally {
      setTfBusy(false);
    }
  };

  const panels = plugin.panels ?? [];
  const currentPanel =
    panels.find((p) => p.id === activePanel) ?? panels[0] ?? null;

  const pickExe = async () => {
    const path = await open({
      multiple: false,
      filters: [{ name: "可执行文件", extensions: ["exe"] }],
    });
    if (path && !Array.isArray(path)) {
      setDraft(path);
    }
  };

  const apiBad = hostApi !== "" && apiIncompatible(plugin.apiVersion, hostApi);

  return (
    <section className="detail">
      <header className="detail-header">
        <div>
          <h1>{plugin.name}</h1>
          <div className="detail-subtitle">{plugin.id}</div>
        </div>
        <div className="detail-actions">
          <button
            className="btn primary"
            disabled={busy || !plugin.available}
            onClick={onLaunch}
            title={plugin.available ? "启动独立程序" : "不可启动：请检查入口路径"}
          >
            启动独立程序
          </button>
          <button className="btn ghost" onClick={onToggleEnabled} disabled={busy}>
            {plugin.enabled ? "停用" : "启用"}
          </button>
          <button className="btn ghost danger" onClick={() => setConfirmUninstall(true)} disabled={busy}>
            卸载…
          </button>
        </div>
      </header>

      <div className="badges">
        <span className="badge">{plugin.kind}</span>
        <span className="badge">v{plugin.version}</span>
        <span className={"badge" + (apiBad ? " warn" : "")}>
          api {plugin.apiVersion}
          {hostApi ? ` / 宿主 ${hostApi}` : ""}
          {apiBad ? "（不兼容）" : ""}
        </span>
        <span className={"badge " + (plugin.available ? "ok" : "warn")}>
          {plugin.available ? "可启动" : (plugin.statusReason ?? "不可用")}
        </span>
      </div>

      {confirmUninstall && (
        <div className="card uninstall-confirm">
          <h2>确认卸载 {plugin.name}？</h2>
          <p className="hint">
            将删除插件目录 <code className="path">{plugin.root}</code>。插件的独立安装（若另行安装过）不受影响。
          </p>
          <label className="checkbox-row">
            <input
              type="checkbox"
              checked={deleteData}
              onChange={(e) => setDeleteData(e.target.checked)}
            />
            同时清理宿主侧 stderr 日志与登记记录（任务历史保留）
          </label>
          <div className="row">
            <button
              className="btn primary"
              disabled={busy}
              onClick={() => {
                setConfirmUninstall(false);
                onUninstall(plugin.id, deleteData);
              }}
            >
              确认卸载
            </button>
            <button className="btn ghost" onClick={() => setConfirmUninstall(false)}>
              取消
            </button>
          </div>
        </div>
      )}

      <div className="card">
        <h2>可执行文件</h2>
        <div className="field">
          <label>解析结果</label>
          <code className="path">{plugin.resolvedEntry ?? "（未找到）"}</code>
        </div>
        <div className="field">
          <label>路径覆盖（设置页同款能力）</label>
          <div className="row">
            <input
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              placeholder="留空则按 manifest 的 entry 解析"
              spellCheck={false}
            />
            <button className="btn ghost" onClick={pickExe} disabled={busy}>
              浏览…
            </button>
            <button
              className="btn"
              disabled={busy || draft === (plugin.entryOverride ?? "")}
              onClick={() => onOverrideSave(draft.trim() === "" ? null : draft)}
            >
              保存
            </button>
            {plugin.entryOverride && (
              <button
                className="btn ghost"
                disabled={busy}
                onClick={() => {
                  setDraft("");
                  onOverrideSave(null);
                }}
              >
                清除
              </button>
            )}
          </div>
        </div>
      </div>

      {/* P1 交付：vinePulse 原生面板（README P3 明确不迁移） */}
      {plugin.id === "vine.pulse" && plugin.kind === "sidecar" && (
        <PulsePanel pluginId={plugin.id} />
      )}

      {/* P3.1：manifest 面板（iframe + postMessage 桥接） */}
      {panels.length > 1 && (
        <div className="panel-tabs">
          {panels.map((p) => (
            <button
              key={p.id}
              className={
                "panel-tab" + (currentPanel?.id === p.id ? " active" : "")
              }
              onClick={() => setActivePanel(p.id)}
            >
              {p.title}
            </button>
          ))}
        </div>
      )}
      {currentPanel && (
        <PanelFrame
          pluginId={plugin.id}
          panel={currentPanel}
          onNotify={onNotify}
        />
      )}

      <div className="card">
        <h2>诊断（P4.3）</h2>
        <div className="field">
          <label>插件目录</label>
          <div className="row">
            <code className="path">{plugin.root || "（未就绪）"}</code>
            <button
              className="btn ghost"
              disabled={busy || !plugin.root}
              onClick={() => {
                openPluginDir(plugin.id).catch((e) => onNotify("error", String(e)));
              }}
            >
              打开插件目录
            </button>
          </div>
        </div>
        <div className="field">
          <label>sidecar stderr 日志</label>
          {logs.length === 0 ? (
            <p className="hint">暂无日志（sidecar 尚未在宿主内运行过）。</p>
          ) : (
            <ul className="log-list">
              {logs.map((f) => (
                <li key={f.name}>
                  <button
                    className="log-item"
                    onClick={() => void viewLog(f.name)}
                    disabled={logLoading}
                  >
                    {f.name}
                  </button>
                  <span className="log-meta">
                    {formatSize(f.size)} · {formatUnix(f.modifiedUnix)}
                  </span>
                </li>
              ))}
            </ul>
          )}
          <div className="row">
            <button
              className="btn ghost"
              disabled={busy || logs.length === 0}
              onClick={() => {
                openLogsDir().catch((e) => onNotify("error", String(e)));
              }}
            >
              打开日志目录
            </button>
          </div>
          {logContent && (
            <div className="log-view-wrap">
              <div className="row log-view-title">
                <code>{logContent.name}</code>
                <button className="btn ghost" onClick={() => setLogContent(null)}>
                  收起
                </button>
              </div>
              <pre className="log-view">{logContent.text}</pre>
            </div>
          )}
        </div>
      </div>

      {/* D：命令型插件（无面板、声明 transfer.start）从 hub 直接发起转移 */}
      {isTransferPlugin && (
        <div className="card">
          <h2>发起转移（校验过才落正式名，校验不过绝不删源）</h2>
          <div className="field">
            <label>源文件 / 目录（每行一个）</label>
            <textarea
              value={tfSources}
              onChange={(e) => setTfSources(e.target.value)}
              rows={3}
              spellCheck={false}
              placeholder={"D:\\数据\\a.zip\nD:\\数据\\b 文件夹"}
            />
          </div>
          <div className="field">
            <label>目标目录</label>
            <div className="row">
              <input
                value={tfDest}
                onChange={(e) => setTfDest(e.target.value)}
                placeholder="目标必须已存在"
                spellCheck={false}
              />
              <button className="btn ghost" onClick={pickDestDir} disabled={tfBusy}>
                浏览…
              </button>
            </div>
          </div>
          <div className="field">
            <div className="row">
              <label className="compact">
                模式{" "}
                <select value={tfMode} onChange={(e) => setTfMode(e.target.value)}>
                  <option value="copy">复制</option>
                  <option value="move">移动</option>
                </select>
              </label>
              <label className="compact">
                算法{" "}
                <select value={tfAlgo} onChange={(e) => setTfAlgo(e.target.value)}>
                  <option value="sha256">sha256</option>
                  <option value="xxh3">xxh3（快）</option>
                  <option value="crc32">crc32</option>
                  <option value="md5">md5</option>
                </select>
              </label>
              <label className="compact">
                冲突{" "}
                <select value={tfConflict} onChange={(e) => setTfConflict(e.target.value)}>
                  <option value="rename">改名保留</option>
                  <option value="skip">跳过</option>
                  <option value="overwrite">覆盖</option>
                </select>
              </label>
              <label className="compact checkbox">
                <input
                  type="checkbox"
                  checked={tfPerfect}
                  onChange={(e) => setTfPerfect(e.target.checked)}
                />
                完美校验
              </label>
              <label className="compact checkbox">
                <input
                  type="checkbox"
                  checked={tfSkipIdentical}
                  onChange={(e) => setTfSkipIdentical(e.target.checked)}
                />
                跳过同文件
              </label>
            </div>
          </div>
          <div className="row">
            <button
              className="btn primary"
              disabled={tfBusy || !tfDest || !tfSources.trim()}
              onClick={() => void startTransfer()}
            >
              {tfBusy ? "发起中…" : "发起转移任务"}
            </button>
            <span className="hint">进度与结果见「任务中心」</span>
          </div>
        </div>
      )}

      <div className="card">
        <h2>生命周期</h2>
        <p className="hint">
          {plugin.kind === "sidecar" ? (
            <>
              当前为 <code>sidecar</code> 形态：宿主拉起子进程走 JSON-RPC over
              stdio；独立 CLI 与 hub 插件共用同一 core，独立运行能力 100% 保留。
            </>
          ) : (
            <>
              当前为 <code>external</code> 形态：hub 仅负责一键启动独立程序，
              独立运行能力 100% 保留。升级 sidecar 只改 manifest 的 kind 字段。
            </>
          )}
        </p>
      </div>
    </section>
  );
}
