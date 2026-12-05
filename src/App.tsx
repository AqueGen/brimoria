import { useCallback, useEffect, useState } from "react";
import { AccountTable, availableResets } from "./components/AccountTable";
import { AddActions, type AddKind } from "./components/AddActions";
import { LoginPanel } from "./components/LoginPanel";
import { Mark } from "./components/Mark";
import { Icon } from "./components/Icon";
import { accountHealth } from "./components/accountHealth";
import { dayMonth } from "./components/format";
import type { SwitchPage } from "./components/AccountHistory";
import { ServiceSection } from "./components/ServiceSection";
import { SurfaceDialog } from "./components/SurfaceDialog";
import { UpdateButton } from "./components/UpdateButton";
import { RecoveryPanel } from "./components/RecoveryPanel";
import { SwitchingPanel } from "./components/SwitchingPanel";
import { SwitchingStatus } from "./components/SwitchingStatus";
import { SettingHelp } from "./components/SettingHelp";
import { AutomationSettings } from "./components/AutomationSettings";
import { GeneralSettings } from "./components/GeneralSettings";
import { SupportDiagnostics } from "./components/SupportDiagnostics";
import { ResetLocalData } from "./components/ResetLocalData";
import { JournalStatus } from "./components/JournalStatus";
import { UsagePage } from "./components/UsagePage";
import { AccountPage, accountRef, HistoryPage, ResetsPage } from "./components/AccountPages";
import { LegacyImport, migrationIssue, type LegacyIssue, type LegacyView } from "./components/LegacyImport";
import { AccountOrderReset, ProviderOrdering } from "./components/Ordering";
import { CodexRestartNotice } from "./components/CodexRestartNotice";
import { actionError, serviceName } from "./components/automationText";
import type { AutomationActivity, Preview, SettingsView } from "./state/automation";
import type { AccountView, Service } from "./state/types";
import { errorMessage, t } from "./i18n";
import { call, devState, listen } from "./state/tauri";
import { useSnapshot } from "./state/useSnapshot";
import { useMutation } from "./state/useMutation";
import { useUpdate } from "./state/useUpdate";
import { activeProviders, effectiveAccounts, usePresentation, type GeneralView } from "./state/presentation";
import { orderAccounts, orderError, useAccountOrder, type OrderView, type Placement } from "./state/accountOrder";
import "./theme.css";
import "./redesign.css";

type Page = "accounts" | "resets" | "history" | "usage" | "settings";
type SettingsPage = "general" | "switching" | "alerts" | "data";
const pages = ["accounts", "resets", "history", "usage", "settings"] as const;
const settingsLabels = { general: "general.title", switching: "setting.switching", alerts: "nav.alerts", data: "nav.data" } as const;
const wideLayout = "(min-width: 900px)";

type Policies = Partial<Record<Service, SettingsView>>;

export function mergePolicy(previous: Policies, provider: Service, view: SettingsView): Policies {
  const known = previous[provider];
  if (known && view.revision < known.revision) return previous;
  const next: Policies = { ...previous, [provider]: view };
  for (const other of ["claude", "codex"] as const) {
    const cached = next[other];
    if (other !== provider && cached && cached.revision < view.revision) next[other] = { ...cached, revision: view.revision };
  }
  return next;
}

interface Notice {
  kind: "ok" | "err";
  text: string;
  toast?: boolean;
}

export default function App({ initial, initialOrder, resetInitiallyPending = false }: {
  initial?: GeneralView; initialOrder?: OrderView; resetInitiallyPending?: boolean;
} = {}) {
  const snapshot = useSnapshot();
  const presentation = usePresentation(initial);
  const preferences = presentation.current.effective;
  const masked = preferences.maskIdentities;
  const order = useAccountOrder(initialOrder);
  const providers = activeProviders(preferences.providerView, order.view.providers);
  const presentedAccounts = effectiveAccounts(snapshot.accounts, preferences);
  const visibleAccounts = initialOrder ? orderAccounts(presentedAccounts, order.view) : presentedAccounts;
  const update = useUpdate();
  const [notice, setNotice] = useState<Notice | null>(null);
  useEffect(() => {
    if (notice?.kind !== "ok") return;
    const timer = setTimeout(() => setNotice(current => current === notice ? null : current), 6000);
    return () => clearTimeout(timer);
  }, [notice]);
  const [automationNotices, setAutomationNotices] = useState<Partial<Record<Service, Notice | null>>>({});
  const [menu, setMenu] = useState(false);
  const [login, setLogin] = useState<Service | null>(["login", "login-timeout"].includes(devState() ?? "") ? "claude" : null);
  const [placement, setPlacement] = useState<Placement>();
  const [enrollmentOnly, setEnrollmentOnly] = useState(false);
  const [service, setService] = useState<Service>("codex");
  const [wide, setWide] = useState(() => window.matchMedia?.(wideLayout)?.matches ?? false);
  const recoveryFixture = devState() === "recovery" || devState() === "restore";
  const [page, setPage] = useState<Page>(recoveryFixture ? "settings" : "accounts");
  const [settingsPage, setSettingsPage] = useState<SettingsPage>(recoveryFixture ? "data" : "general");
  const [settingsService, setSettingsService] = useState<Service>("claude");
  const [filter, setFilter] = useState<Service | "both">("both");
  const [details, setDetails] = useState<string>();
  const [policies, setPolicies] = useState<Partial<Record<Service, SettingsView>>>({});
  const [previews, setPreviews] = useState<Partial<Record<Service, Preview>>>({});
  const observationKey = snapshot.observations?.map(o => `${o.service}:${o.generation}:${o.settingsRevision}`).join() ?? "";
  const [restart, setRestart] = useState(false);
  const [automaticSwitches, setAutomaticSwitches] = useState<SwitchPage[1]["records"]>([]);
  const [resetPending, setResetPending] = useState(resetInitiallyPending);
  const [legacy, setLegacy] = useState<{ view?: LegacyView; summary: boolean; issue?: LegacyIssue }>();
  const [panel, setPanel] = useState<Service | null>(null);
  const mutation = useMutation();
  const busy = mutation.pending !== null;
  const settings = page === "settings";
  const selected = visibleAccounts.find(a => accountRef(a) === details);
  const shownProviders = providers.filter(provider => filter === "both" || provider === filter);
  const showRestart = restart && shownProviders.includes("codex");
  const showSettings = (section: SettingsPage, provider?: Service) => {
    setPage("settings");
    setSettingsPage(section);
    if (provider) setSettingsService(provider);
  };
  const navigate = (next: Page) => {
    setPage(next);
    setMenu(false);
    setDetails(undefined);
  };

  useEffect(() => {
    let current = true;
    const subscription = listen("navigate-accounts", () => {
      if (!current) return;
      setPage("accounts");
      setMenu(false);
      setDetails(undefined);
    }).catch(() => undefined);
    return () => { current = false; void subscription.then(off => off?.()); };
  }, []);

  useEffect(() => {
    const layout = window.matchMedia?.(wideLayout);
    if (!layout) return;
    const resize = () => setWide(layout.matches);
    layout.addEventListener("change", resize);
    return () => layout.removeEventListener("change", resize);
  }, []);

  useEffect(() => {
    if (page !== "accounts" || !initial) return;
    let current = true;
    for (const provider of ["claude", "codex"] as const) {
      void call<SettingsView>("get_automation_settings", { service: provider }).then(view => {
        if (current && view) setPolicies(previous => mergePolicy(previous, provider, view));
      }).catch(() => {});
    }
    return () => { current = false; };
  }, [page, initial, snapshot.observations?.find(o => o.service === "claude")?.settingsRevision,
    snapshot.observations?.find(o => o.service === "codex")?.settingsRevision]);

  useEffect(() => {
    let current = true;
    const subscription = listen("codex-restart-required", () => { if (current) setRestart(true); }).catch(() => undefined);
    return () => { current = false; void subscription.then(off => off?.()); };
  }, []);

  useEffect(() => {
    if (page !== "accounts" || !initial || !snapshot.takenAt) return;
    let current = true;
    void call<SwitchPage>("get_switch_journal", { cursor: null, until: null, automaticOnly: true })
      .then(result => { if (current) setAutomaticSwitches(result?.[1].records ?? []); }).catch(() => {});
    return () => { current = false; };
  }, [initial, page, snapshot.takenAt]);

  useEffect(() => {
    if (page !== "accounts" || !initial || !snapshot.takenAt) return;
    let current = true;
    for (const service of ["claude", "codex"] as const) {
      void call<Preview>("preview_automation", { service })
        .then(preview => { if (current && preview) setPreviews(previous => ({ ...previous, [service]: preview })); }).catch(() => {});
    }
    return () => { current = false; };
  }, [initial, page, snapshot.takenAt, observationKey, policies, order.view.revision]);

  useEffect(() => {
    if (!initial || resetPending) return;
    let active = true;
    call<LegacyView | null>("legacy_preview", { manual: false }).then(view => {
      if (active && view) setLegacy(previous => previous ?? { view, summary: false });
    }).catch(error => {
      if (active) setLegacy(previous => previous ?? { summary: false, issue: migrationIssue(error) });
    });
    return () => { active = false; };
  }, [initial, resetPending]);

  const openLegacy = () => {
    setMenu(false);
    void mutation.run("legacy-preview", async () => {
      setLegacy({ summary: false });
      try {
        const view = await call<LegacyView | null>("legacy_preview", { manual: true });
        setLegacy({ view: view ?? undefined, summary: false });
      } catch (error) { setLegacy({ summary: false, issue: migrationIssue(error) }); }
    });
  };

  useEffect(() => {
    let alive = true;
    let off: (() => void) | undefined;
    const received = new Set<Service>();
    const show = ({ service, outcome }: AutomationActivity) => {
      if (!alive) return;
      if (!outcome) {
        setAutomationNotices(previous => ({ ...previous, [service]: null }));
        return;
      }
      setAutomationNotices(previous => ({ ...previous, [service]: { kind: "err", text: `${serviceName(service)} · ${actionError(outcome.reason)}` } }));
    };
    listen<AutomationActivity>("automation-activity", activity => {
      received.add(activity.service);
      show(activity);
    }).then(async unlisten => {
      if (!alive) return unlisten();
      off = unlisten;
      const initial = await call<AutomationActivity[]>("get_automation_activity");
      for (const activity of initial ?? []) if (activity.outcome && !received.has(activity.service)) show(activity);
    }).catch(() => {});
    return () => { alive = false; off?.(); };
  }, []);

  const fail = useCallback((raw: string) => setNotice({ kind: "err", text: raw.startsWith("order.") ? orderError(raw) : errorMessage(raw) }), []);
  const closeLogin = useCallback(() => setLogin(null), []);
  const onAdded = useCallback((key: string) => {
    setLogin(null);
    setNotice({ kind: "ok", text: t("app.added", { key }) });
  }, []);
  const startLogin = useCallback((provider: Service = "codex", placement?: Placement, enrollmentOnly = false) => {
    setMenu(false);
    setNotice(null);
    setPlacement(placement);
    setEnrollmentOnly(enrollmentOnly);
    setLogin(provider);
  }, []);

  const loading = snapshot.takenAt === 0;
  const visibleCredits = visibleAccounts.filter(a => providers.includes(a.service)).flatMap(a => availableResets(a, snapshot.takenAt));
  const expiration = visibleCredits.reduce<number | null>((soonest, credit) =>
    credit.expiresAt != null && (soonest == null || credit.expiresAt < soonest) ? credit.expiresAt : soonest, null);
  const signIn = visibleAccounts.find(a => shownProviders.includes(a.service) && accountHealth(a, snapshot.takenAt).needsLogin);
  const accountsEmpty = !visibleAccounts.some(a => providers.includes(a.service));
  const openAdd = (provider?: Service) => {
    if (provider) setService(provider);
    else if (accountsEmpty) setService(providers.includes("claude") ? "claude" : providers[0]);
    setMenu(true);
  };
  const setAutoSwitch = (provider: Service, value: boolean) => {
    const view = policies[provider];
    if (!view) return;
    void mutation.run(`settings:${provider}`, async () => {
      try {
        const next = await call<SettingsView>("update_automation_settings", { service: provider, revision: view.revision, change: { op: "set", key: "autoSwitch", value } });
        setPolicies(previous => mergePolicy(previous, provider, next));
      } catch (e) {
        fail(String(e));
        try {
          const fresh = await call<SettingsView>("get_automation_settings", { service: provider });
          setPolicies(previous => mergePolicy(previous, provider, fresh));
        } catch { /* the error above is already shown */ }
      }
    });
  };
  const thresholdsFor = (provider: Service): [number, number] | undefined => {
    const policy = policies[provider]?.effective;
    if (policy?.autoSwitch) return [
      policy.fiveHourThreshold ?? policy.baseThreshold,
      policy.weeklyThreshold ?? policy.weeklyFallback ?? policy.baseThreshold,
    ];
  };

  const pick = (kind: AddKind, provider: Service = service, placement?: Placement) => {
    if (kind === "login") return startLogin(provider, placement, true);
    if (kind === "import") return openLegacy();
    setMenu(false);
    setNotice(null);
    void mutation.run(kind, async () => {
      try {
        const text = t("app.saved", { key: await call<string>("save_active", { service: provider, ...(placement && { placement }) }) });
        setNotice({ kind: "ok", text });
      } catch (e) { fail(String(e)); }
    });
  };

  const waiting = (preview: Preview) => preview.decision.action === "defer" && preview.decision.detail.reason === "staleObservation";
  const switchTo = (account: AccountView) => {
    if (login) return;
    void mutation.run(`${account.service}:row:${account.key}`, async () => {
      setNotice(null);
      try { await call("switch_account", { service: account.service, key: account.key }); switched(account); }
      catch (e) { setNotice({ kind: "err", text: actionError(e) }); }
    });
  };
  const switched = (account: AccountView) => setNotice({ kind: "ok", toast: account.service === "claude",
    text: t("ui.accountSwitched", { provider: serviceName(account.service), account: account.provider?.alias ?? account.email }) });

  if (resetPending) return <div className="app"><main className="main"><div className="content">
    <div className="brand"><Mark size={22} label="Brimoria" /><span>Brimoria</span></div>
    <ResetLocalData pending onIncomplete={() => setResetPending(true)} />
  </div></main></div>;

  const accountActions = <div className="page-actions">
    <button className="btn icon-button" title={t("app.refresh")} aria-label={t("app.refresh")} onClick={() => call("refresh_now").catch(e => fail(String(e)))}><Icon name="refresh" /></button>
    {(!accountsEmpty || loading) && <button className="btn pri" disabled={!!login || busy} aria-label={t("app.addAccount")} aria-expanded={menu} onClick={() => openAdd()}><Icon name="plus" /><span>{t("app.addAccount")}</span></button>}
  </div>;
  const navigation = <nav className="shell-nav" aria-label={t("nav.main")}>
    <div className="brand"><Mark size={22} label="Brimoria" /><span>Brimoria</span></div>
    <div className="shell-tabs">{pages.map(item => <button type="button" key={item} className="shell-tab" aria-current={page === item ? "page" : undefined} onClick={() => navigate(item)}>
      <Icon name={item} /><span title={item === "resets" ? t("nav.resets") : undefined}>{t(item === "settings" ? "app.settings" : item === "resets" ? "nav.resetsShort" : `nav.${item}`)}</span>
      {item === "resets" && visibleCredits.length > 0 && <span className="chip warn-t">{visibleCredits.length}</span>}
    </button>)}</div>
    <div className="shell-update"><UpdateButton update={update} onError={fail} /></div>
  </nav>;

  return (
    <div className="app redesign">
      {navigation}
      {page === "accounts" && !wide && <div className="shell-heading-actions">{accountActions}</div>}
      <main className="main" key={selected && page === "accounts" ? details : page}>
        <div className="content">
          {notice && (
            <div className={`notice ${notice.kind}${notice.toast ? " action-toast" : ""}`} role={notice.kind === "err" ? "alert" : "status"}>
              <span>{masked ? t(notice.kind === "ok" ? "details.success" : "action.unavailable") : notice.text}</span>
              <button className="x" aria-label={t("app.dismiss")} onClick={() => setNotice(null)}>
                <Icon name="close" />
              </button>
            </div>
          )}
          {providers.map(provider => {
            const activity = automationNotices[provider];
            return activity && <div key={provider} className={`notice ${activity.kind}`} role={activity.kind === "err" ? "alert" : "status"}>
              <span>{activity.text}</span>
              <button className="x" aria-label={t("app.dismiss")} onClick={() => setAutomationNotices(previous => ({ ...previous, [provider]: null }))}>x</button>
            </div>;
          })}
          {order.view.issue && <p role="status" className="warn-t">{orderError(order.view.issue)}</p>}
          <JournalStatus enabled={!!initial} />
          {settings && <>
            <h1 className="page-title">{t("app.settings")}</h1>
            <div className="settings-layout">
              <nav className="settings-nav" aria-label={t("app.settings")}>{(Object.keys(settingsLabels) as SettingsPage[]).map(item =>
                <button key={item} type="button" aria-current={settingsPage === item ? "page" : undefined} onClick={() => setSettingsPage(item)}>{t(settingsLabels[item])}</button>)}</nav>
              <div className="settings-content">
                {settingsPage === "general" && <><GeneralSettings {...presentation} />{initialOrder && <ProviderOrdering order={order} />}
                  {!update.version && <UpdateButton update={update} onError={fail} manual />}</>}
                {(settingsPage === "switching" || settingsPage === "alerts") && <AutomationSettings key={settingsPage} accounts={visibleAccounts} initialService={settingsService}
                  alerts={settingsPage === "alerts"} takenAt={snapshot.takenAt} masked={masked} locked={!!login || busy} mutation={mutation} />}
                {settingsPage === "data" && <><section className="settings-card" aria-label={t("legacy.section")}>
                  <div className="settings-section-header">
                    <h2>{t("legacy.section")}</h2>
                    <button className="btn small" disabled={!!login || busy} onClick={openLegacy}>{t("legacy.settingsAction")}</button>
                  </div>
                  </section><RecoveryPanel accounts={presentedAccounts} masked={masked} disabled={!!login || busy} mutation={mutation} />
                  <SupportDiagnostics /><ResetLocalData pending={false} onIncomplete={() => setResetPending(true)} disabled={busy} /></>}
              </div>
            </div>
          </>}
          {page === "accounts" && selected && <AccountPage key={details} account={selected} accounts={visibleAccounts} takenAt={snapshot.takenAt} mutation={mutation}
            locked={!!login || busy} back={() => setDetails(undefined)} actions={wide ? accountActions : undefined}
            manageResets={() => navigate("resets")} thresholds={thresholdsFor(selected.service)} />}
          {page === "accounts" && !selected && <>
            <div className="page-heading accounts-heading"><h1>{t("nav.accounts")}</h1>
              {providers.length > 1 && <div className="segmented home-filter" role="group" aria-label={t("nav.provider")}>
                {(["both", ...providers] as const).map(provider => <button key={provider} className="btn small" aria-pressed={filter === provider} onClick={() => setFilter(provider)}>
                  {provider === "both" ? t("nav.all") : serviceName(provider)}
                </button>)}
              </div>}
              {wide && accountActions}
            </div>
            {!showRestart && (signIn || expiration != null) && <div className="attention-strip">
              {signIn && <div className="attention-item crit"><Icon name="alert" /><span title={t("ui.signInAlert", { account: signIn.provider?.alias ?? signIn.email })}>{t("ui.signInAlert", { account: signIn.provider?.alias ?? signIn.email })}</span>
                <button className="btn small" disabled={!!login || busy} onClick={() => startLogin(signIn.service)}>{t("row.signIn")}</button></div>}
              {expiration != null && <div className="attention-item warn"><Icon name="resets" /><span title={t("ui.expiring", { date: dayMonth(expiration) })}>{t("ui.expiring", { date: dayMonth(expiration) })}</span>
                <button className="btn small" onClick={() => navigate("resets")}>{t("ui.show")}</button></div>}
            </div>}
            {loading ? <p className="quiet">{t("app.loading")}</p> : accountsEmpty ? <div className="empty-card account-empty">
              <div className="empty-providers" aria-hidden="true">{providers.map(provider =>
                <span className="provider-badge" key={provider} style={{ background: `var(--${provider})` }}>{provider === "claude" ? "C" : "X"}</span>)}</div>
              <h2>{t("popup.emptyTitle")}</h2>
              <p>{providers.length > 1 ? t("ui.emptyAccounts", { first: serviceName(providers[0]), second: serviceName(providers[1]) })
                : t("ui.emptyProvider", { provider: serviceName(providers[0]) })}</p>
              <button className="btn pri" disabled={!!login || busy} onClick={() => openAdd()}><Icon name="plus" />{t("app.addAccount")}</button>
            </div> : shownProviders.map(provider => {
            const ownAccounts = visibleAccounts.filter(a => a.service === provider);
            const restarting = provider === "codex" && showRestart;
            const accounts = restarting ? [...ownAccounts].sort((a, b) => Number(b.active) - Number(a.active)) : ownAccounts;
            const active = accounts.find(a => a.active);
            const activeName = active && (active.provider?.alias ?? active.email);
            const policy = policies[provider]?.effective;
            const preview = previews[provider];
            const nextKey = preview && !waiting(preview) ? preview.next?.key : undefined;
            const next = nextKey ? ownAccounts.find(a => a.key === nextKey) : undefined;
            const nextName = next && (next.provider?.alias ?? next.email);
            const actions = !!accounts.length && <>
              {policy && <span className="auto-toggle"><span aria-hidden="true">{t("ui.autoSwitchLabel")}</span>
                <SettingHelp label={t("setting.autoSwitch")} text={t("help.autoSwitch")} switching={provider}
                  defaultValue={t(policies[provider]!.defaults.autoSwitch ? "setting.enabled" : "setting.disabled")} currentValue={t(policy.autoSwitch ? "setting.enabled" : "setting.disabled")} />
                <button type="button" className="toggle-switch" role="switch" aria-label={t("setting.autoSwitch")} aria-checked={policy.autoSwitch}
                  disabled={!!login || mutation.pending !== null} onClick={() => setAutoSwitch(provider, !policy.autoSwitch)} /></span>}
              {accounts.length > 1 && <button type="button" className="btn small switch-next" title={next ? t("ui.switchTo", { name: nextName! }) : t("ui.noNextAccount")} aria-label={next ? t("ui.switchTo", { name: nextName! }) : `${t("ui.switchNext")}: ${t("ui.noNextAccount")}`} disabled={!next || !!login || busy}
                onClick={() => next && switchTo(next)}>{next && mutation.pending === `${provider}:row:${next.key}` ? t("row.switching") : t("ui.switchNext")}</button>}
            </>;
            return <ServiceSection key={provider} name={serviceName(provider)} count={accounts.length} active={activeName}
              activeFirst={restarting} letter={provider === "codex" ? "X" : "C"} accent={`var(--${provider})`} actions={actions}>
              {policy && !!accounts.length && <SwitchingStatus policy={policy} paused={policies[provider]!.paused.switching} accounts={ownAccounts} editing={panel === provider}
                nextName={preview && !waiting(preview) ? nextName ?? null : undefined} primaryNext={!!next && policy.primary?.accountId === next.provider?.id}
                observedAt={snapshot.observations?.find(o => o.service === provider)?.observedAt}
                last={automaticSwitches.find(record => record.service === provider)}
                onEdit={() => setPanel(panel === provider ? null : provider)} />}
              {panel === provider && policies[provider] && <SwitchingPanel service={provider} view={policies[provider]!} accounts={ownAccounts} masked={masked} takenAt={snapshot.takenAt}
                locked={!!login || busy} mutation={mutation} onView={view => setPolicies(previous => mergePolicy(previous, provider, view))} orderRevision={order.view.revision}
                onClose={() => setPanel(null)} onOpenSettings={() => { setPanel(null); showSettings("switching", provider); }}
                footer={initialOrder && accounts.some(a => a.saved) && <AccountOrderReset order={order} service={provider} />} />}
              {restarting && <CodexRestartNotice visible dismiss={() => setRestart(false)} />}
              {accounts.length ? <AccountTable accounts={accounts} order={initialOrder && order} reorderable={!restarting} takenAt={snapshot.takenAt} onError={fail} onSignIn={() => startLogin(provider)} locked={!!login} mutation={mutation}
                onDetails={account => setDetails(accountRef(account))}
                onSwitched={switched}
                thresholds={thresholdsFor(provider)} /> : <div className="empty">
                <p>{t(provider === "codex" ? "app.noCodex" : "app.noClaude")}</p>
                <button type="button" className="btn small" disabled={!!login || busy} onClick={() => openAdd(provider)}>{t("app.addAccount")}</button>
              </div>}
              </ServiceSection>;
          })}
          {showRestart && accountsEmpty && <CodexRestartNotice visible dismiss={() => setRestart(false)} />}
          {wide && !accountsEmpty && shownProviders.some(provider => thresholdsFor(provider)) && <p className="ledger-footer quiet">{t("ui.switchTick")}</p>}
          </>}
          {page === "history" && <HistoryPage accounts={presentedAccounts} services={providers} takenAt={snapshot.takenAt} />}
          {page === "usage" && <UsagePage accounts={presentedAccounts} services={providers} />}
          {page === "resets" && <ResetsPage accounts={visibleAccounts.filter(a => providers.includes(a.service))} takenAt={snapshot.takenAt} mutation={mutation} locked={!!login || busy} />}
        </div>
      </main>
          {menu && !login && (
            <SurfaceDialog label={t("app.addAccount")} onDismiss={() => setMenu(false)}>
              <header className="page-heading"><h1>{t("app.addAccount")}</h1><button data-initial-focus type="button" className="btn icon-button" aria-label={t("app.dismiss")} onClick={() => setMenu(false)}><Icon name="close" /></button></header>
              {providers.length > 1 && <div className="segmented" role="group" aria-label={t("nav.provider")}>{providers.map(provider => <button className="btn" key={provider} aria-pressed={service === provider} onClick={() => setService(provider)}>{serviceName(provider)}</button>)}</div>}
              <AddActions key={providers.length === 1 ? providers[0] : service} service={providers.length === 1 ? providers[0] : service}
                order={initialOrder && order.view} accounts={visibleAccounts} dialog primary
                onPick={(kind, position) => pick(kind, providers.length === 1 ? providers[0] : service, position)} />
            </SurfaceDialog>
          )}
      {legacy && !login && <SurfaceDialog label={t(legacy.summary ? "legacy.summary" : "legacy.title")}>
        <LegacyImport {...legacy} loading={mutation.pending?.startsWith("legacy-") ?? false} locked={busy}
          onRetry={openLegacy}
          onImport={id => void mutation.run("legacy-import", async () => {
            try {
              const view = await call<LegacyView>("legacy_apply", { id, confirmed: true });
              setLegacy({ view, summary: true });
            } catch (error) { setLegacy(previous => ({ ...previous!, issue: migrationIssue(error) })); }
          })}
          onClose={() => {
            if (legacy.summary || !legacy.view) { setLegacy(undefined); return; }
            const id = legacy.view.id;
            void mutation.run("legacy-skip", async () => {
              try {
                await call("legacy_skip", { id });
                setLegacy(undefined);
              } catch (error) { setLegacy(previous => ({ ...previous!, issue: migrationIssue(error) })); }
            });
          }} />
      </SurfaceDialog>}
      {login && <SurfaceDialog label={t(login === "claude" ? "login.claudeTitle" : "login.title")}>
        <LoginPanel service={login} masked={masked} placement={placement} enrollmentOnly={enrollmentOnly} onClose={closeLogin} onAdded={onAdded} onError={fail} />
      </SurfaceDialog>}
    </div>
  );
}
