import { useEffect, useState } from "react";
import { t } from "../i18n";
import { call } from "../state/tauri";

type JournalHealth = "starting" | "ready" | "unavailable" | "corrupt" | "full" | "gaps";

export function JournalStatus({ enabled }: { enabled: boolean }) {
  const [health, setHealth] = useState<JournalHealth>();
  useEffect(() => {
    if (!enabled) return;
    let live = true;
    const refresh = () => call<JournalHealth>("get_journal_health")
      .then(value => { if (live) setHealth(value); })
      .catch(() => { if (live) setHealth("unavailable"); });
    void refresh();
    const timer = setInterval(refresh, 5000);
    return () => { live = false; clearInterval(timer); };
  }, [enabled]);
  if (!health || health === "ready" || health === "starting") return null;
  return <p className="pmsg warn-t" role="status">{t(`journal.${health}`)}</p>;
}
