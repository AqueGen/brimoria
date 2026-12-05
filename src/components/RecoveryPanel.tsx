import { useEffect, useState } from "react";
import { lang, t } from "../i18n";
import { call } from "../state/tauri";
import type { AccountView, RecoveryEntry, Service } from "../state/types";
import { useMutation, type Mutation } from "../state/useMutation";

export function RecoveryPanel({ accounts, disabled = false, mutation, masked = false, services = ["codex", "claude"] }: { accounts: AccountView[]; disabled?: boolean; mutation?: Mutation; masked?: boolean; services?: readonly Service[] }) {
  const localMutation = useMutation();
  const operations = mutation ?? localMutation;
  const [entries, setEntries] = useState<RecoveryEntry[]>([]);
  const [error, setError] = useState(false);
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<string | null>(null);
  const [restore, setRestore] = useState(false);
  const [loading, setLoading] = useState(true);
  const [open, setOpen] = useState(false);
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [target, setTarget] = useState<Record<string,string>>({});
  const load = () => {setLoading(true);return call<RecoveryEntry[]>("list_recovery").then(e => {setEntries(e ?? []);setError(false);}).finally(() => setLoading(false));};
  useEffect(() => {load().catch(() => setError(true));}, []);
  const run = async (cmd: string, args: Record<string, unknown>) => {
    if (disabled) return;
    await operations.run(cmd, async () => {
      setBusy(true); setError(false);
      try {await call(cmd, args); setConfirm(null); await load();}
      catch {setError(true);}
      finally {setBusy(false);}
    });
  };
  const shown = entries.filter(e => services.includes(e.service));
  const ago = (at: number) => {
    const seconds = Math.min(0, at - Date.now() / 1000);
    const [value, unit] = Math.abs(seconds) < 3600 ? [Math.round(seconds / 60), "minute"] as const
      : Math.abs(seconds) < 86400 ? [Math.round(seconds / 3600), "hour"] as const : [Math.round(seconds / 86400), "day"] as const;
    return new Intl.RelativeTimeFormat(lang, { numeric: "auto" }).format(value, unit);
  };
  return <section className="recovery-panel" aria-label={t("recovery.title")}>
    <header className="page-heading"><h3>{t("recovery.title")}</h3>
      <button className="btn small" disabled={busy || loading || disabled} onClick={() => load().catch(() => setError(true))}>{t("ui.checkBackups")}</button>
    </header>
    <p className="quiet">{t("ui.backupHelp")}</p>
    {error && <p role="alert" className="err">{t("error.recovery")}</p>}
    {!shown.length && !error && !loading && <p className="quiet">{t("recovery.empty")}</p>}
    {shown.length > 0 && <div className="recovery-group">
      <button type="button" className="disclosure" aria-expanded={open} onClick={() => setOpen(!open)}>{t("recovery.backups", { n: shown.length })}</button>
    </div>}
    {open && <p className="quiet">{t("recovery.backupsHelp")}</p>}
    {open && shown.map(e => <div className="recovery-entry" key={e.id}>
      <button type="button" className="disclosure recovery-summary" aria-expanded={expanded.has(e.id)} onClick={() => setExpanded(previous => { const next = new Set(previous); if (!next.delete(e.id)) next.add(e.id); return next; })}>
        <span>{e.service === "claude" ? "Claude Code" : "Codex"} · {t(`recovery.${e.reason}`)}</span>
        <span className="quiet" title={e.createdAt == null ? undefined : new Date(e.createdAt * 1000).toLocaleString(lang)}>{e.createdAt == null ? t("recovery.dateUnknown") : t("recovery.created", { time: ago(e.createdAt) })}{!masked && e.identity ? ` · ${t("recovery.account", { name: e.identity })}` : ""}</span>
      </button>
      {expanded.has(e.id) && <>
      <p className="quiet">{(masked ? null : e.identity) ?? t("recovery.unknown")}{e.readability !== "unknown" && ` · ${t(`recovery.${e.readability}`)}`}</p>
      <div className="strip">
        <label>{t("recovery.select")}<select value={target[e.id] ?? ""} disabled={disabled || busy} onChange={event => setTarget({...target, [e.id]:event.target.value})}>
          <option value="">{t("recovery.selectNone")}</option>
          {accounts.filter(a => a.saved && a.service === e.service && a.provider?.id).map(a => <option key={a.provider!.id} value={a.provider!.id!}>{a.provider?.alias ?? a.email} · {a.plan} · {a.provider?.identity?.organization_uuid}</option>)}
        </select></label>
        <button className="btn small" disabled={disabled || busy || !target[e.id] || e.service !== "claude"} onClick={() => void run("recover_backup", {id:e.id, accountId:target[e.id]})}>{t("recovery.recover")}</button>
        {e.reason === "switch" && <button className="btn small" disabled={disabled || busy} onClick={() => {setConfirm(e.id);setRestore(true);}}>{t("recovery.restore")}</button>}
        <button className="btn small danger" disabled={disabled || busy} onClick={() => {setConfirm(e.id);setRestore(false);}}>{t("recovery.discard")}</button>
      </div>
      {confirm === e.id && <div className="discard-warning" role="alert">
        <p>{t(restore ? "recovery.restoreWarning" : "recovery.warning")}</p>
        <button className="btn small danger" disabled={disabled || busy} onClick={() => void run(restore ? "rollback_switch" : "discard_backup", {id:e.id, confirmed:true})}>{t(restore ? "recovery.restoreConfirm" : "recovery.confirm")}</button>
        <button className="btn small" disabled={busy} onClick={() => setConfirm(null)}>{t("row.cancel")}</button>
      </div>}
      </>}
    </div>)}
  </section>;
}
