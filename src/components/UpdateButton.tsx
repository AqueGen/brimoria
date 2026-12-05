import { t } from "../i18n";
import type { UpdateHandle } from "../state/useUpdate";

export function UpdateButton({ update, onError, manual = false }: { update: UpdateHandle; onError: (raw: string) => void; manual?: boolean }) {
  if (!update.version) {
    if (!manual || update.configured == null) return null;
    if (!update.configured) return <p role="status">{t("update.unconfigured")}</p>;
    return <div className="manual-update">
      <button className="btn" disabled={update.checking} onClick={() => void update.check()}>
        {t(update.checking ? "update.checking" : "update.check")}
      </button>
      {update.result && update.result !== "ready" && <p role="status">{t(`update.${update.result}`)}</p>}
    </div>;
  }
  return (
    <button
      className="btn pri"
      disabled={update.installing}
      onClick={() => update.install().catch((e) => onError(e instanceof Error ? e.message : String(e)))}
    >
      {update.installing ? t("update.installing") : t("update.install", { version: update.version })}
    </button>
  );
}
