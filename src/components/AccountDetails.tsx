import { useState, type ReactNode } from "react";
import { lang, t } from "../i18n";
import { call } from "../state/tauri";
import type { AccountView } from "../state/types";
import { ManualCreditPanel } from "./ManualCreditPanel";
import { useMutation, type Mutation } from "../state/useMutation";

export function AccountDetails({ account: a, disabled = false, mutation, page = false, editing = false, info }: {
  account: AccountView; disabled?: boolean; mutation?: Mutation; page?: boolean; editing?: boolean; info?: ReactNode;
}) {
  const localMutation = useMutation();
  const operations = mutation ?? localMutation;
  const [alias, setAlias] = useState(a.provider?.alias ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const [saved, setSaved] = useState(false);
  const p = a.provider;
  const request = p?.request;
  const [technical, setTechnical] = useState(!page);
  const outcome = request?.outcome;
  const failure = outcome === "unauthorized" ? "details.needs_login" : outcome === "forbidden" || outcome === "organization_policy" ? "details.policy" : outcome === "rate_limited" ? "details.throttled" : outcome === "tls" ? "details.tls" : outcome === "timeout" ? "details.timeout" : outcome === "network" || outcome === "offline" ? "details.network" : outcome === "server" || outcome === "http" ? "details.server" : outcome === "app_server" ? "details.appServer" : outcome === "unavailable" ? "details.unavailable" : "details.invalid";
  const when = (n: number | null | undefined) => n ? new Date(n * 1000).toLocaleString(lang) : t("details.unknown");
  const save = async (value: string | null) => {
    if (disabled) return;
    await operations.run(`${a.service}:alias:${a.key}`, async () => {
      setBusy(true); setError(false); setSaved(false);
      try {
        await call("set_account_alias", {service: a.service, id: p!.id, alias: value});
        if (value === null) setAlias("");
        setSaved(true);
      } catch { setError(true); }
      finally {setBusy(false);}
    });
  };
  return <section className="account-details" aria-label={t("details.title")}>
    {page && <header className="page-heading"><h2>{t("nav.accountInfo")}</h2>
      <button className="btn small" aria-expanded={technical} onClick={() => setTechnical(!technical)}>{t("nav.technical")}</button></header>}
    <dl>
      {info}
      {technical && <>
      <dt>{t("details.identity")}</dt><dd>{a.email}{p?.identity?.organization_uuid ? ` · ${p.identity.organization_uuid}` : a.plan && ` · ${a.plan}`}</dd>
      <dt>{t("details.source")}</dt><dd>{request ? t(`details.${request.source}`) : t("details.unknown")}</dd>
      <dt>{t("details.outcome")}</dt><dd>{p ? t(`details.${p.health}`) : t("details.unknown")}{request && <> · {t(outcome ? failure : "details.success")}{request.status != null && ` (${request.status})`}</>}</dd>
      <dt>{t("details.lastSuccess")}</dt><dd>{when(request?.last_success)}</dd>
      {request?.retry_at != null && <><dt>{t("details.retry")}</dt><dd>{when(request.retry_at)}</dd></>}
      </>}
    </dl>
    {(!page || editing) && !a.presentationMasked && a.saved && p?.id && <form className="alias-form" onSubmit={e => {e.preventDefault(); void save(alias.trim());}}>
      <label>{t("details.alias")}<input autoFocus={page} value={alias} maxLength={128} onChange={e => {setAlias(e.target.value);setSaved(false);}} disabled={busy || disabled} /></label>
      <button className="btn small" disabled={busy || disabled || !alias.trim()}>{t("details.saveAlias")}</button>
      <button type="button" className="btn small" disabled={busy || disabled} onClick={() => void save(null)}>{t("details.clearAlias")}</button>
      {error && <span role="alert" className="err">{t("error.alias")}</span>}
      {saved && <span role="status">{t("details.success")}</span>}
    </form>}
    {!page && a.service === "claude" && a.saved && p?.id && <ManualCreditPanel account={a} disabled={disabled || busy} mutation={operations} />}
  </section>;
}
