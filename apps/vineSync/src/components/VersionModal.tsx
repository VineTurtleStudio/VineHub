import { useEffect, useState } from "react";
import { listVersionFiles, restoreVersionFile } from "../api";
import type { VersionFileInfo } from "../types";
import { formatBytes } from "../utils";
import { useI18n } from "../i18n";
import { IconAlert, IconClock, IconX } from "./Icons";

interface Props {
  pairId: string;
  pairName: string;
  onClose: () => void;
  onToast: (kind: "ok" | "err" | "warn", title: string, desc?: string) => void;
  onChanged: () => void;
}

/** 版本备份浏览与还原（C.1）：按原路径分组，支持还原到目标 / 目标+源 */
export default function VersionModal({ pairId, pairName, onClose, onToast, onChanged }: Props) {
  const { t } = useI18n();
  const [files, setFiles] = useState<VersionFileInfo[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busyVer, setBusyVer] = useState<string | null>(null);

  useEffect(() => {
    void (async () => {
      try {
        setFiles(await listVersionFiles(pairId));
      } catch (e) {
        setError(String(e));
      }
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pairId]);

  const restore = async (f: VersionFileInfo, toSource: boolean) => {
    setBusyVer(f.verRel);
    try {
      const r = await restoreVersionFile(pairId, f.verRel, toSource);
      onToast("ok", t("toastRestored", { path: r.originalRel }));
      onChanged();
      onClose();
    } catch (e) {
      onToast("err", t("toastRestoreFailed"), String(e));
    } finally {
      setBusyVer(null);
    }
  };

  // 按原始路径分组（同一路径的多个版本排在一起，新的在上）
  const groups = new Map<string, VersionFileInfo[]>();
  for (const f of files ?? []) {
    const g = groups.get(f.originalRel) ?? [];
    g.push(f);
    groups.set(f.originalRel, g);
  }

  return (
    <div className="modal-backdrop" onMouseDown={onClose}>
      <div className="modal wide" onMouseDown={(e) => e.stopPropagation()}>
        <div className="modal-head">
          <IconClock width={18} height={18} style={{ color: "var(--accent)" }} />
          <h3>{t("versionTitle", { name: pairName })}</h3>
          <span className="spacer" />
          <button className="icon-btn" onClick={onClose}>
            <IconX width={16} height={16} />
          </button>
        </div>

        <div className="modal-body">
          <div className="notice info">
            <IconAlert width={16} height={16} style={{ flex: "0 0 auto" }} />
            <span>{t("versionHint")}</span>
          </div>

          {error && (
            <div className="notice err">
              <IconAlert width={16} height={16} style={{ flex: "0 0 auto" }} />
              <span>{error}</span>
            </div>
          )}

          {files && files.length === 0 && (
            <div className="notice info" style={{ marginBottom: 0 }}>
              <span>{t("versionEmpty")}</span>
            </div>
          )}

          {files && files.length > 0 && (
            <div className="change-list">
              {[...groups.entries()].map(([orig, versions]) => (
                <div key={orig}>
                  <div className="version-group" title={orig}>
                    {orig}
                  </div>
                  {versions.map((f) => (
                    <div className="change-row" key={f.verRel}>
                      <span className="kind version">{f.stamp}</span>
                      <span className="rel" title={f.versionPath}>
                        {orig}
                      </span>
                      <span className="size">{formatBytes(f.size)}</span>
                      <span className="version-actions">
                        <button
                          className="btn btn-sm"
                          disabled={busyVer !== null}
                          onClick={() => void restore(f, false)}
                          title={t("restoreDestT")}
                        >
                          {busyVer === f.verRel ? t("restoring") : t("restoreDest")}
                        </button>
                        <button
                          className="btn btn-primary btn-sm"
                          disabled={busyVer !== null}
                          onClick={() => void restore(f, true)}
                          title={t("restoreSourceT")}
                        >
                          {t("restoreSource")}
                        </button>
                      </span>
                    </div>
                  ))}
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="modal-foot">
          <button className="btn" onClick={onClose}>
            {t("btnClose")}
          </button>
        </div>
      </div>
    </div>
  );
}
