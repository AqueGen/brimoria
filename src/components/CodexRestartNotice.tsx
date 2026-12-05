import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import { listen } from "../state/tauri";
import { Icon } from "./Icon";

export function CodexRestartNotice({ visible, dismiss }: { visible?: boolean; dismiss?: () => void } = {}) {
  if (visible !== undefined) return visible && <RestartCallout dismiss={dismiss!} />;
  return <ListeningNotice />;
}

function ListeningNotice() {
  const [visible, setVisible] = useState(false);

  useEffect(() => {
    let active = true;
    const subscription = listen("codex-restart-required", () => {
      if (active) setVisible(true);
    }).catch(() => undefined);
    return () => {
      active = false;
      void subscription.then(unlisten => unlisten?.());
    };
  }, []);

  return visible && <RestartCallout compact dismiss={() => setVisible(false)} />;
}

function RestartCallout({ compact = false, dismiss }: { compact?: boolean; dismiss: () => void }) {
  const notice = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!compact) notice.current?.scrollIntoView?.({ block: "nearest" });
  }, [compact]);
  return <div ref={notice} className="notice restart-notice">
    <div className="restart-copy"><Icon name="alert" /><div><strong>{t("ui.restartTitle")}</strong><span role="status">{t(compact ? "ui.popupRestart" : "switch.codexRestart")}</span></div></div>
    <button type="button" className="btn small" onClick={dismiss}>{t("ui.gotIt")}</button>
  </div>;
}
