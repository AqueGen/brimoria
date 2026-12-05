import { useEffect, useState } from "react";
import { lang, t } from "../i18n";
import { call } from "../state/tauri";
import type { AccountView, ResetCredit } from "../state/types";
import { useMutation, type Mutation } from "../state/useMutation";
import { dayMonth } from "./format";

const pad = (n: number) => String(n).padStart(2, "0");

function inputDate(timestamp: number | null) {
  if (timestamp == null) return "";
  const d = new Date(timestamp * 1000);
  const time = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  return lang === "en" ? `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${time}` : `${pad(d.getDate())}.${pad(d.getMonth() + 1)}.${d.getFullYear()} ${time}`;
}

function parseDate(value: string) {
  const m = (lang === "en" ? /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2})$/ : /^(\d{2})\.(\d{2})\.(\d{4}) (\d{2}):(\d{2})$/).exec(value.trim());
  if (!m) return NaN;
  const [year, month, day] = lang === "en" ? [+m[1], +m[2], +m[3]] : [+m[3], +m[2], +m[1]];
  const date = new Date(year, month - 1, day, +m[4], +m[5]);
  const valid = date.getFullYear() === year && date.getMonth() === month - 1 && date.getDate() === day && date.getHours() === +m[4] && date.getMinutes() === +m[5];
  return valid ? Math.floor(date.getTime() / 1000) : NaN;
}

export function ManualCreditPanel({account, disabled = false, mutation, compact = false}: {account: AccountView; disabled?: boolean; mutation?: Mutation; compact?: boolean}) {
  const localMutation = useMutation();
  const operations = mutation ?? localMutation;
  const [credits,setCredits] = useState<ResetCredit[]>(account.credits);
  const [editing,setEditing] = useState<string | null>(null);
  const [kind,setKind] = useState("");
  const [status,setStatus] = useState("available");
  const [granted,setGranted] = useState("");
  const [expires,setExpires] = useState("");
  const [loaded,setLoaded] = useState<ResetCredit | null>(null);
  const [busy,setBusy] = useState(false);
  const [error,setError] = useState(false);
  const accountId = account.provider?.id;
  const load = () => call<ResetCredit[]>("list_manual_credits",{accountId}).then(records => setCredits(records ?? []));
  useEffect(() => {load().catch(() => setError(true));},[accountId]);
  const clear = () => {setEditing(null);setLoaded(null);setKind("");setStatus("available");setGranted("");setExpires("");};
  const run = async (cmd: string,args: Record<string,unknown>) => {
    if (disabled) return;
    await operations.run(`claude:credit:${account.key}`, async () => {
      setBusy(true);setError(false);
      try {await call(cmd,{accountId,...args});await load();clear();}
      catch {setError(true);}
      finally {setBusy(false);}
    });
  };
  const save = () => {
    const date = (value: string, original: number | null | undefined) => !value.trim() ? null : loaded && value === inputDate(original ?? null) ? original! : parseDate(value);
    const grantedAt = date(granted, loaded?.grantedAt); const expiresAt = date(expires, loaded?.expiresAt);
    if ([grantedAt,expiresAt].some(value => value != null && (!Number.isFinite(value) || value < 0)) || (grantedAt != null && expiresAt != null && grantedAt > expiresAt)) {setError(true);return;}
    void run("put_manual_credit",{credit:{id:editing,kind:kind.trim(),status,grantedAt,expiresAt}});
  };
  return <section className="manual-credits" aria-label={t("credit.title")}>
    {!compact && <><h3>{t("credit.title")}</h3><p className="quiet">{t("credit.notice")}</p>
    <p className="quiet">{t("credit.reminderContext")}</p></>}
    {error && <p role="alert" className="err">{t("credit.error")}</p>}
    {!credits.length && <p className="quiet">{t("credit.empty")}</p>}
    {credits.map((c, index) => <div className="credit-record" key={c.id}>
      <div className="credit-label"><strong>{account.presentationMasked ? t("general.credit", { n: index + 1 }) : c.kind}</strong>
        <span className={`chip${c.status === "available" ? " act-t" : ""}`}>{t(`credit.${c.status as "available" | "redeemed" | "expired"}`)}</span>
      </div>
      <div className="credit-dates quiet">
        <span>{c.expiresAt == null ? t("ui.noExpiry") : t("ui.expiresAt", { date: dayMonth(c.expiresAt) })}</span>
        {c.grantedAt != null && <span>{t("ui.grantedOn", { date: dayMonth(c.grantedAt) })}</span>}
        <span>{t(`credit.${c.source ?? "api"}`)}</span>
      </div>
      <div className="strip"><button className="btn small" disabled={busy || disabled} onClick={() => {setEditing(c.id);setLoaded(c);setKind(c.kind);setStatus(c.status);setGranted(inputDate(c.grantedAt));setExpires(inputDate(c.expiresAt));}}>{t("credit.edit")}</button>
      <button className="btn small danger" disabled={busy || disabled} onClick={() => void run("delete_manual_credit",{id:c.id})}>{t("credit.delete")}</button></div>
    </div>)}
    <form className="credit-form" onSubmit={e => {e.preventDefault();save();}}>
      {(!account.presentationMasked || !editing) && <label>{t("credit.kind")}<input value={kind} placeholder={t("credit.kindPlaceholder")} required maxLength={128}
        type={account.presentationMasked ? "password" : "text"} disabled={busy || disabled} onChange={e => setKind(e.target.value)} /></label>}
      <label>{t("credit.status")}<select value={status} disabled={busy || disabled} onChange={e => setStatus(e.target.value)}>{(["available","redeemed","expired"] as const).map(value => <option key={value} value={value}>{t(`credit.${value}`)}</option>)}</select></label>
      <label>{t("credit.granted")}<input type="text" inputMode="numeric" placeholder={t("reset.dateFormat")} maxLength={16} value={granted} disabled={busy || disabled} onChange={e => setGranted(e.target.value)} /></label>
      <label>{t("credit.expires")}<input type="text" inputMode="numeric" placeholder={t("reset.dateFormat")} maxLength={16} value={expires} disabled={busy || disabled} onChange={e => setExpires(e.target.value)} /></label>
      <div className="strip"><button className="btn small" disabled={busy || disabled || !kind.trim()}>{t("credit.save")}</button>{editing && <button type="button" className="btn small" disabled={busy} onClick={clear}>{t("row.cancel")}</button>}</div>
    </form>
    <p className="quiet credit-hint">{t("credit.datesOptional")}</p>
  </section>;
}
