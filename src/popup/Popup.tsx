import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { accountHealth } from "../components/accountHealth";
import { CodexRestartNotice } from "../components/CodexRestartNotice";
import { Icon } from "../components/Icon";
import { Mark } from "../components/Mark";
import { serviceName } from "../components/automationText";
import { noReady } from "../components/SwitchingStatus";
import { backAt, dayMonth, hhmm, usageWindowLabel } from "../components/format";
import { UsageBar, barLevel } from "../components/UsageBar";
import { severity } from "../components/severity";
import { errorMessage, t } from "../i18n";
import { call } from "../state/tauri";
import type { AccountView } from "../state/types";
import type { Service } from "../state/types";
import type { Preview, SettingsView } from "../state/automation";
import { useMutation } from "../state/useMutation";
import { useSnapshot } from "../state/useSnapshot";
import { activeProviders, effectiveAccounts, usePresentation, type GeneralView } from "../state/presentation";
import { orderAccounts, useAccountOrder, type OrderView } from "../state/accountOrder";
import "../theme.css";
import "../redesign.css";
import "./popup.css";

const ERROR_TTL = 10_000;

function Win({ label, a, kind }: { label: string; a: AccountView; kind: string }) {
  const w = a.windows.find((x) => x.kind === kind);
  if (!w) return <span className="pwindow-unknown"><span className="plabel">{label}</span><span>{t("details.unknown")}</span></span>;
  const level = barLevel(w.usedPercent, false);
  return (
    <>
      <span className="plabel">{label}</span>
      <UsageBar percent={w.usedPercent} blocked={false} />
      <span className={`mono ppct ${level}-t`}>{Math.round(w.usedPercent)}%</span>
    </>
  );
}

function resetsText(a: AccountView) {
  const back = backAt(a);
  if (back == null) return null;
  const five = a.windows.find((w) => w.kind === "5h");
  return five?.resetsAt === back ? t("popup.resetsAt", { time: hhmm(back) }) : t("popup.resetsOn", { date: dayMonth(back) });
}

function Row({ a, takenAt, locked, pending, onSwitch }: { a: AccountView; takenAt: number; locked: boolean; pending: boolean; onSwitch: () => void }) {
  const health = accountHealth(a, takenAt);
  const clickable = !a.active && !a.disabled && !health.unusable && !locked;
  const resets = health.showUsage && !health.stale ? resetsText(a) : null;
  const status = health.needsLogin ? t("ui.signInNeeded") : health.message ?? resets ?? (a.blocked ? t("row.quotaBlocked") : null);
  const models = health.showUsage ? a.provider?.usage?.windows.filter(w => w.kind !== "5h" && w.kind !== "weekly")
    .map(w => {
      const used = w.used_percent == null ? t("ui.noData")
        : `${Math.round(w.resets_at != null && w.resets_at <= takenAt ? 0 : w.used_percent)}%`;
      return `${usageWindowLabel(w.kind)} · ${used}`;
    }).join("\n") : undefined;
  return (
    <div
      className={`prow${clickable ? " clickable" : ""}`}
      data-testid={`prow-${a.presentationMasked ? (a.provider?.id ?? a.service) : a.key}`}
      data-active={a.active}
      data-locked={locked}
      aria-current={a.active ? "true" : undefined}
      role={clickable ? "button" : undefined}
      tabIndex={clickable ? 0 : undefined}
      aria-label={clickable ? (a.provider?.alias ?? a.email) : undefined}
      aria-description={models || undefined}
      onKeyDown={e => {if (clickable && (e.key === "Enter" || e.key === " ")) {e.preventDefault();onSwitch();}}}
      onClick={() => clickable && onSwitch()}
    >
      <span className={`dot ${severity(a)}`} />
      <span className="pwho">
        <span className="pemail" title={[a.provider?.alias, a.email, a.provider?.identity?.organization_uuid].filter(Boolean).join(" · ")}>
          {a.provider?.alias ?? a.email}
        </span>
        {!a.saved && (
          <span className="chip unsaved" title={t("popup.notSavedHint")}>
            {t("popup.notSaved")}
          </span>
        )}
        {a.plan && <span className="chip">{a.plan}</span>}
        {pending && <span className="tag">{t("popup.switching")}</span>}
      </span>
      {health.showUsage && <span className={`psub${health.stale ? " stale" : ""}`} title={models || undefined}>
        <Win label={t("popup.h5")} a={a} kind="5h" />
        <Win label={t("popup.week")} a={a} kind="weekly" />
      </span>}
      {status && <span className={`phealth ${health.stale ? "warn-t" : health.message || a.blocked ? "crit-t" : "quiet"}`}
        title={health.stale && health.lastSuccessText ? t("health.lastSuccess", { date: health.lastSuccessText }) : status}>{status}</span>}
    </div>
  );
}

export function Popup({ initial, initialOrder }: { initial?: GeneralView; initialOrder?: OrderView } = {}) {
  const snapshot = useSnapshot();
  const { current } = usePresentation(initial);
  const masked = current.effective.maskIdentities;
  const order = useAccountOrder(initialOrder);
  const providers = activeProviders(current.effective.providerView, order.view.providers);
  const { pending, run } = useMutation();
  const [policies, setPolicies] = useState<Partial<Record<Service, boolean>>>({});
  const [error, setError] = useState<string | null>(null);
  const [previews, setPreviews] = useState<Partial<Record<Service, { stamp: string; preview: Preview }>>>({});
  const list = useRef<HTMLDivElement>(null);
  const [compact, setCompact] = useState(false);
  const presentedAccounts = effectiveAccounts(snapshot.accounts, current.effective).filter(a => providers.includes(a.service));
  const accounts = initialOrder ? orderAccounts(presentedAccounts, order.view) : presentedAccounts;
  const fail = (e: unknown) => setError(errorMessage(e instanceof Error ? e.message : String(e)));

  useLayoutEffect(() => {
    const element = list.current;
    if (!element) return;
    const measure = () => setCompact(element.clientHeight > 0 && element.clientHeight < 292);
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    measure();
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (!error) return;
    const t = setTimeout(() => setError(null), ERROR_TTL);
    return () => clearTimeout(t);
  }, [error]);
  const codexRevision = snapshot.observations?.find(o => o.service === "codex")?.settingsRevision;
  const claudeRevision = snapshot.observations?.find(o => o.service === "claude")?.settingsRevision;
  useEffect(() => {
    if (!initial) return;
    let current = true;
    for (const service of ["claude", "codex"] as const) {
      void call<SettingsView>("get_automation_settings", { service }).then(view => {
        if (current && view) setPolicies(previous => ({ ...previous, [service]: view.effective.autoSwitch }));
      }).catch(() => {});
    }
    return () => { current = false; };
  }, [initial, codexRevision, claudeRevision]);

  const takenAt = snapshot.takenAt;
  const orderRevision = order.view.revision;
  const generations = (snapshot.observations ?? []).map(o => `${o.service}${o.generation}`).join(",");
  const stamp = `${takenAt}:${generations}:${codexRevision}:${claudeRevision}:${orderRevision}`;
  useEffect(() => {
    if (!initial || !takenAt) return;
    let live = true;
    for (const service of ["claude", "codex"] as const) {
      const settle = (preview: Preview | null | undefined) => {
        if (live) setPreviews(previous => ({ ...previous, [service]: preview ? { stamp, preview } : undefined }));
      };
      void call<Preview>("preview_automation", { service }).then(settle).catch(() => settle(undefined));
    }
    return () => { live = false; };
  }, [initial, stamp]);

  const open = () => call("open_main").catch(fail);
  const switchTo = (a: AccountView) => {
    void run(`${a.service}:row:${a.key}`, async () => {
      setError(null);
      try { await call("switch_account", { service: a.service, key: a.key }); }
      catch (error) { fail(error); }
    });
  };
  const enabled = providers.filter(service => policies[service]);
  const autoLabel = enabled.length ? t("ui.popupAutoOn") : t("ui.autoOff");
  const known = providers.some(service => policies[service] !== undefined);

  return (
    <div className="popup">
      <header className="popup-header"><Mark size={22} /><strong>Brimoria</strong>
        {known && <span className={`chip${enabled.length ? " act-t" : ""}`} title={enabled.map(serviceName).join(", ")}>{autoLabel}</span>}
      </header>
      <div className="plist" ref={list}>
        {snapshot.takenAt === 0 ? (
          <p className="quiet">{t("app.loading")}</p>
        ) : accounts.length ? (
          providers.map(service => {
            const rows = accounts.filter(a => a.service === service);
            if (!rows.length) return null;
            const active = rows.find(a => a.active);
            const candidates = rows.filter(a => !a.active && !a.disabled && !a.blocked && !a.error && (!a.provider || a.provider.health === "fresh"));
            const bestRow = candidates.reduce<AccountView | undefined>((best, a) => !best || a.headroom > best.headroom ? a : best, undefined);
            const held = previews[service];
            const preview = held?.stamp === stamp ? held.preview : undefined;
            const stale = preview?.decision.action === "defer" && preview.decision.detail.reason === "staleObservation";
            const target = preview?.next && !stale ? rows.find(a => a.key === preview.next!.key) : undefined;
            const next = target && !target.active && !target.disabled && !target.blocked && !accountHealth(target, takenAt).unusable ? target : undefined;
            const nextName = next && (next.provider?.alias ?? next.email);
            const noReadyLine = noReady(rows, takenAt);
            const first = active ?? bestRow ?? rows[0];
            const second = (active && bestRow) || candidates.find(a => a !== first) || (rows.length <= 2 ? rows.find(a => a !== first) : undefined);
            const shown = !compact && second ? [first, second] : [first];
            const rest = rows.filter(a => !shown.includes(a));
            const blocked = rest.filter(a => a.blocked).length;
            const signIn = rest.filter(a => accountHealth(a, snapshot.takenAt).needsLogin).length;
            return <section className={`popup-service ${service}`} key={service}>
              <header className="popup-service-header">
                <span className="provider-badge" style={{ background: `var(--${service})` }}>{service === "claude" ? "C" : "X"}</span>
                <h2>{serviceName(service)}</h2>
                <button className="btn small popup-next-button" disabled={!next || pending !== null} title={nextName ? t("ui.switchTo", { name: nextName }) : t("ui.switchNext")}
                  aria-label={`${serviceName(service)} · ${nextName ? t("ui.switchTo", { name: nextName }) : t("ui.switchNext")}`} onClick={() => next && switchTo(next)}>
                  {next && pending === `${service}:row:${next.key}` ? t("popup.switching") : t("ui.switch")}
                </button>
              </header>
              {nextName ? <p className="popup-next" title={nextName}>{t("ui.nextAccount", { name: nextName })}</p>
                : preview && !stale && <p className={`popup-next${noReadyLine.limit ? " warn-t" : ""}`} title={noReadyLine.text}>{noReadyLine.text}</p>}
              {shown.map(a => <Row key={`${a.service}:${a.key}:${a.saved}`} a={a} takenAt={snapshot.takenAt} locked={pending !== null} pending={pending === `${a.service}:row:${a.key}`} onSwitch={() => switchTo(a)} />)}
              {rest.length > 0 && <div className="popup-summary">
                {blocked > 0 && <span className="chip crit-t">{t("ui.popupBlocked", { n: blocked })}</span>}
                {signIn > 0 && <span className="chip crit-t">{t("ui.popupSignIn", { n: signIn })}</span>}
                <button className="text-button" onClick={open}>{t("ui.more", { n: rest.length })}</button>
              </div>}
            </section>;
          })
        ) : (
          <div className="pempty">
            <div className="pempty-providers" aria-hidden="true">
              {providers.map(service => <span className="provider-badge" key={service} style={{ background: `var(--${service})` }}>{service === "claude" ? "C" : "X"}</span>)}
            </div>
            <p className="ptitle">{t("popup.emptyTitle")}</p>
            <p>{providers.length > 1 ? t("ui.emptyAccounts", { first: serviceName(providers[0]), second: serviceName(providers[1]) })
              : t("ui.emptyProvider", { provider: serviceName(providers[0]) })}</p>
            <button className="btn pri" onClick={open}>
              {t("app.addAccount")}
            </button>
          </div>
        )}
      </div>
      {error && <p className="pmsg crit-t" role="alert">{masked ? t("action.unavailable") : error}</p>}
      <CodexRestartNotice />
      <footer className="pft">
        <span className="quiet popup-updated">{snapshot.takenAt > 0 && t("ui.updatedAt", { time: hhmm(snapshot.takenAt) })}</span>
        <button className="btn small" aria-label={t("app.refresh")} title={t("app.refresh")} onClick={() => void call("refresh_now").catch(fail)}><Icon name="refresh" /></button>
        <button className="btn pri small" onClick={open}>
          {t("popup.open")}
        </button>
      </footer>
    </div>
  );
}
