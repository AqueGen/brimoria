import { useState, type ReactNode } from "react";
import { lang, t, tn } from "../i18n";
import type { AccountView, Service } from "../state/types";
import type { Mutation } from "../state/useMutation";
import { AccountDetails } from "./AccountDetails";
import { AccountHistory, SwitchJournal } from "./AccountHistory";
import { ResetCalendar } from "./ResetCalendar";
import { serviceName } from "./automationText";
import { dayMonth, resetTime, usageWindowLabel } from "./format";
import { Icon } from "./Icon";
import { barLevel, UsageBar } from "./UsageBar";
import { availableResets } from "./AccountTable";
import { SettingHelp } from "./SettingHelp";
import { call } from "../state/tauri";

export const accountRef = (account: AccountView) => `${account.service}:${account.provider?.id ?? account.key}`;

export function AccountPage({ account, accounts, takenAt, mutation, locked, back, actions, manageResets, thresholds }: {
  account: AccountView; accounts?: AccountView[]; takenAt: number; mutation: Mutation; locked: boolean; back: () => void;
  actions?: ReactNode; manageResets: () => void; thresholds?: [number, number];
}) {
  const [editing, setEditing] = useState(false);
  const [menu, setMenu] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [issue, setIssue] = useState(false);
  const resets = availableResets(account, takenAt);
  const count = account.service === "codex" ? account.provider?.availableCreditCount ?? resets.length : resets.length;
  const expires = resets.flatMap(credit => credit.expiresAt == null ? [] : [credit.expiresAt]).sort((a, b) => a - b)[0];
  const success = account.provider?.request?.last_success ?? account.updatedAt;
  const elapsed = Math.max(0, takenAt - success);
  const relative = new Intl.RelativeTimeFormat(lang, { numeric: "auto" });
  const last = success <= 0 ? t("details.unknown") : elapsed < 60
    ? relative.format(-elapsed, "second") : elapsed < 3600
      ? relative.format(-Math.floor(elapsed / 60), "minute") : elapsed < 86400
        ? relative.format(-Math.floor(elapsed / 3600), "hour") : dayMonth(success);
  const enabledLabel = t(account.disabled ? "general.off" : "general.on");
  const changeAccount = (remove = false) => void mutation.run(`${account.service}:details:${account.key}`, async () => {
    setIssue(false);
    try {
      const args = { service: account.service, key: account.key };
      if (remove) {
        await call("remove_account", args);
        back();
      } else await call("set_disabled", { ...args, on: !account.disabled });
    } catch { setIssue(true); }
  });
  const measured = account.provider?.usage?.windows.filter(w => w.kind !== "weekly" && w.kind !== "5h")
    .map(w => ({ kind: w.kind, value: w.used_percent != null ? w.resets_at != null && w.resets_at <= takenAt ? 0 : w.used_percent : null, resetsAt: w.resets_at })) ?? [];
  const limits = ["5h", "weekly"].map(kind => {
    const window = account.windows.find(item => item.kind === kind);
    return { kind, value: window?.usedPercent ?? null, resetsAt: window?.resetsAt };
  }).concat(measured);

  return <section className={`account-page${editing ? " editing" : ""}`}>
    <header className="page-heading account-heading">
      <button className="btn icon-button" aria-label={t("nav.back")} onClick={back}><Icon name="back" /></button>
      <span className="provider-badge" style={{ background: `var(--${account.service})` }}>{account.service === "claude" ? "C" : "X"}</span>
      <h1 title={account.provider?.alias ?? account.email}>{account.provider?.alias ?? account.email}</h1>
      {account.plan && <span className="chip">{account.plan}</span>}
      {account.active && <span className="chip act-t"><Icon name="check" />{t("row.active")}</span>}
      {account.saved && account.provider?.id && !account.presentationMasked && <button className="btn account-rename" type="button"
        disabled={locked} aria-expanded={editing} onClick={() => setEditing(!editing)}>{t("ui.rename")}</button>}
      {account.saved && <div className="detail-menu" onKeyDown={event => {
        if (event.key === "Escape") { setMenu(false); setConfirm(false); }
      }}>
        <button type="button" className="btn icon-button" aria-label={t("row.actions")} aria-expanded={menu} onClick={() => {
          setMenu(value => !value); setConfirm(false);
        }}><Icon name="more" /></button>
        {menu && <div className="floating-menu">
          {confirm && <p>{t("row.removeAsk", { email: account.email })}</p>}
          <button type="button" className="btn small danger" disabled={locked}
            onClick={() => confirm ? changeAccount(true) : setConfirm(true)}>{t(confirm ? "row.confirm" : "row.remove")}</button>
          {confirm && <button type="button" className="btn small" onClick={() => setConfirm(false)}>{t("row.cancel")}</button>}
        </div>}
      </div>}
      {actions}
    </header>
    <div className="limit-cards">
      {limits.map(({ kind, value, resetsAt }) => <section className="limit-card" key={kind}>
        <h2>{kind === "5h" ? t("ui.h5") : kind === "weekly" ? t("ui.weekly") : usageWindowLabel(kind)}</h2>
        {value == null ? <span className="quiet">{t("ui.noData")}</span> : <>
          <strong className={`mono ${barLevel(value, false)}-t`}>{Math.round(value)}%</strong>
          <UsageBar percent={value} blocked={false} threshold={kind === "5h" ? thresholds?.[0] : kind === "weekly" ? thresholds?.[1] : undefined} />
          {resetsAt != null && <span className="quiet">{resetTime(resetsAt, takenAt, kind === "5h" || kind.startsWith("5h:"))}</span>}
        </>}
      </section>)}
    </div>
    {account.saved && account.provider?.id && <AccountHistory account={account} takenAt={takenAt} showForecast accounts={accounts} />}
    <AccountDetails account={account} disabled={locked} mutation={mutation} page editing={editing} info={<>
      <dt>{t("ui.email")}</dt><dd>{account.email}</dd>
      <dt>{t("ui.lastRead")}</dt><dd>{last}{account.provider?.health === "fresh" && success > 0 && ` · ${t("details.success")}`}</dd>
      <dt>{t("nav.resets")}</dt><dd className="account-reset-summary">
        {expires == null ? tn("ui.resetCount", count) : tn("ui.resetCountDate", count, { date: dayMonth(expires) })}
        {(count > 0 || account.service === "claude" && account.saved) &&
          <button className="btn small" type="button" onClick={manageResets}>{t("ui.show")}</button>}
      </dd>
      {account.saved && <>
        <dt className="account-auto-label">{t("ui.accountAuto")}
          <SettingHelp label={t("ui.accountAuto")} text={t("ui.accountAutoHelp")} defaultValue={t("general.on")} currentValue={enabledLabel} />
        </dt>
        <dd><button type="button" className="toggle-switch" role="switch" aria-label={t("ui.accountAuto")}
          aria-checked={!account.disabled} disabled={locked} onClick={() => changeAccount()} /></dd>
      </>}
      {issue && <dd role="alert" className="crit-t">{t("action.unavailable")}</dd>}
    </>} />
  </section>;
}

export function HistoryPage({ accounts, services, takenAt }: { accounts: AccountView[]; services: readonly Service[]; takenAt: number }) {
  const [choice, setChoice] = useState("");
  const options = accounts.filter(a => a.saved && a.provider?.id && services.includes(a.service));
  const selected = options.find(a => accountRef(a) === choice) ?? options[0];
  return <>
    <h1 className="page-title">{t("nav.history")}</h1>
    {selected ? <>
      <label className="history-picker">{t("table.account")}<select value={accountRef(selected)} onChange={event => setChoice(event.target.value)}>
        {options.map(a => <option key={accountRef(a)} value={accountRef(a)}>{a.provider?.alias ?? a.email} · {serviceName(a.service)}</option>)}
      </select></label>
      <AccountHistory key={accountRef(selected)} account={selected} takenAt={takenAt} />
    </> : <p className="empty-card">{t("nav.noHistory")}</p>}
    <SwitchJournal accounts={accounts} services={services} />
  </>;
}

export function ResetsPage({ accounts, takenAt, mutation, locked }: {
  accounts: AccountView[]; takenAt: number; mutation: Mutation; locked: boolean;
}) {
  return <>
    <h1 className="page-title">{t("nav.resets")}</h1>
    <ResetCalendar accounts={accounts} takenAt={takenAt} mutation={mutation} locked={locked} />
  </>;
}
