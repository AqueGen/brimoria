import { invoke } from "@tauri-apps/api/core";
import { listen as tauriListen } from "@tauri-apps/api/event";
import type { AccountView, Service } from "./types";
import type { Policy, SettingsChange } from "./automation";

const inTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const nativeFixture = import.meta.env.DEV && inTauri && "__BRIMORIA_VISUAL_FIXTURE__" in window;
const mock = import.meta.env.DEV && typeof window !== "undefined" && (!inTauri || nativeFixture);

type Handler = (payload: never) => void;
const mockCredits = new Map<string,import("./types").ResetCredit[]>();
const mockHandlers = new Map<string, Set<Handler>>();
const mockPolicies = new Map<Service, Policy>();
const mockActiveAccounts = new Map<Service, string>();
const repairedPolicies = new Set<Service>();
let mockRevision = 0;

export function devState(): string | null {
  if (!mock) return null;
  return new URLSearchParams(window.location.search).get("state") ?? "normal";
}

function mockEmit(event: string, payload: unknown) {
  mockHandlers.get(event)?.forEach((h) => (h as (p: unknown) => void)(payload));
}

function delay<T>(value: T): Promise<T> {
  return new Promise((resolve) => setTimeout(() => resolve(value), 300));
}

async function mockCall(cmd: string, args?: Record<string, unknown>): Promise<unknown> {
  if (cmd === "get_general_settings" || cmd === "update_general_settings" || cmd === "recover_general_settings") {
    const { defaultGeneralView } = await import("./presentation");
    const key = "brimoria-fixture-general";
    const fallback = { ...defaultGeneralView, autostart: true };
    const previous = JSON.parse(localStorage.getItem(key) ?? "null") ?? (devState() === "settings-recovery"
      ? { ...fallback, diagnostics: [[null, "damagedFile"]], effective: { ...fallback.effective, maskIdentities: true } }
      : fallback);
    if (cmd === "get_general_settings") return previous;
    if (!args || args.revision !== previous.revision) throw "revisionConflict";
    const field = String(args.key);
    const view = { ...previous, revision: previous.revision + 1 };
    if (cmd === "recover_general_settings") {
      if (args.confirmed !== true) return previous;
      view.effective = view.defaults;
      view.diagnostics = [];
    } else if (field === "autostart") view.autostart = args.value ?? true;
    else view.effective = { ...view.effective, [field]: args.value ?? view.defaults[field] };
    localStorage.setItem(key, JSON.stringify(view));
    mockEmit("general-settings", view);
    return view;
  }
  const { fixtureSnapshot, fixturePolicy, fixtureSettings, LOGIN_LINES } = await import("../dev/fixtures");
  const state = devState() ?? "normal";
  if (cmd === "get_token_usage") return (await import("../dev/usage")).fixtureUsage(args);
  if (cmd === "get_account_history") return (await import("../dev/usage")).fixtureHistory(args);
  if (cmd === "get_accounts_history") return (await import("../dev/usage")).fixtureHistories(args);
  if (cmd === "get_switch_journal") {
    const ids = fixtureSnapshot(state).accounts.filter(a => a.service === "claude" && a.saved && a.provider?.id).map(a => a.provider!.id!);
    return (await import("../dev/usage")).fixtureSwitches("claude", ids);
  }
  if (cmd === "get_journal_health") return state === "journal-unavailable" ? "unavailable" : "ready";
  const snapshot = () => {
    const fixture = fixtureSnapshot(state);
    return { ...fixture, accounts: fixture.accounts.map(account => {
      const activeKey = mockActiveAccounts.get(account.service);
      return activeKey === undefined ? account : { ...account, active: account.key === activeKey };
    }) };
  };
  const activate = (target: AccountView) => {
    mockActiveAccounts.set(target.service, target.key);
    mockEmit("snapshot", snapshot());
    if (target.service === "codex") mockEmit("codex-restart-required", null);
  };
  if (cmd === "get_account_order" || cmd === "update_account_order") {
    type Order = import("./accountOrder").OrderView;
    const file = "brimoria-fixture-order";
    const defaults = (service: Service) => {
      const accounts = snapshot().accounts.filter(account => account.saved && account.service === service && account.provider?.id);
      if (!/^(redesign|no-target)/.test(state)) accounts.sort((a, b) => a.key.localeCompare(b.key));
      return Object.fromEntries(accounts.map((account, i) => [i + 1, account.provider!.id!]));
    };
    const order: Order = JSON.parse(localStorage.getItem(file) ?? "null") ??
      { revision: 0, providers: /^(redesign|no-target)/.test(state) ? ["claude", "codex"] : ["codex", "claude"], codex: defaults("codex"), claude: defaults("claude"), issue: null };
    if (cmd === "get_account_order") return order;
    if (args?.revision !== order.revision) throw "stale";
    const edit = args?.edit as import("./accountOrder").Edit;
    if (edit.op === "swapProviders") order.providers.reverse();
    if (edit.op === "resetProviders") order.providers = ["codex", "claude"];
    if (edit.op === "resetAccounts") order[edit.service] = defaults(edit.service);
    if (edit.op === "slot") {
      const slots = order[edit.service];
      const from = Object.keys(slots).find(position => slots[position] === edit.id)!;
      const occupant = slots[edit.position];
      delete slots[from];
      slots[edit.position] = edit.id;
      if (occupant && occupant !== edit.id) slots[from] = occupant;
    }
    if (edit.op === "move") {
      const slots = order[edit.service];
      const keys = Object.keys(slots);
      const ids = keys.map(position => slots[position]).filter(id => id !== edit.id);
      ids.splice(ids.indexOf(edit.anchor) + Number(edit.after), 0, edit.id);
      order[edit.service] = Object.fromEntries(keys.map((position, i) => [position, ids[i]]));
    }
    order.revision++;
    localStorage.setItem(file, JSON.stringify(order));
    mockEmit("account-order", order);
    return order;
  }
  if (cmd === "get_snapshot") return snapshot();
  if (cmd === "get_support_summary") {
    const general = await mockCall("get_general_settings") as import("./presentation").GeneralView;
    const providers = (["codex", "claude"] as const).map(service => ({
      service, settings: [],
      requests: snapshot().accounts.filter(account => account.service === service && account.provider).map((account, index) => ({
        service, account: index + 1, active: account.active, verified: account.provider!.verified ?? false,
        health: account.provider!.health, request: account.provider!.request, correlationId: null,
      })),
    }));
    return {
      app: "Brimoria", version: "0.1.0", platform: "windows",
      generalSettings: general.diagnostics, providers, recoveryEntries: 0, history: "ready",
      recording: general.effective.recordRequestDiagnostics, traceUnavailable: false, recentRequests: [],
    };
  }
  if (cmd === "get_update_state") {
    return new URLSearchParams(window.location.search).get("update") === "1" ? { version: "0.9.0" } : null;
  }
  if (cmd === "update_is_configured") return state !== "update-unconfigured";
  if (cmd === "check_for_update") return delay(state === "update-error" ? "failed" : state === "update-skipped" ? "skipped" : "current");
  if (cmd === "legacy_preview" || cmd === "legacy_apply") {
    const seeded = state === "legacy";
    if (!seeded && cmd === "legacy_preview" && !args?.manual) return null;
    if (cmd === "legacy_apply" && args?.confirmed !== true) throw "busy";
    const already = sessionStorage.getItem("brimoria-fixture-import");
    const complete = cmd === "legacy_apply";
    if (complete) sessionStorage.setItem("brimoria-fixture-import", "done");
    if (already && !args?.manual && !complete) return null;
    return delay({ id: "legacy-fixture", sources: [
      ["claudeBackup", { eligible: already ? 0 : 2, imported: complete ? 2 : 0, retryable: 1, custody: 1 }],
      ["cxswap", { eligible: already ? 0 : 1, imported: complete ? 1 : 0, unsupported: 1 }],
    ] });
  }
  if (cmd === "legacy_skip") {
    sessionStorage.setItem("brimoria-fixture-import", "skipped");
    return;
  }
  if (cmd === "save_active") return delay("saved@example.com");
  const service = args?.service as Service;
  const policy = () => mockPolicies.get(service) ?? fixturePolicy;
  const damaged = () => state === "automation-damaged" && !repairedPolicies.has(service);
  if (cmd === "switch_account") {
    const target = snapshot().accounts.find(a => a.service === service && a.key === args?.key);
    await delay(undefined);
    if (target && !target.active && !target.disabled) activate(target);
    return;
  }
  if (cmd === "get_automation_settings") {
    const view = fixtureSettings(policy(), mockRevision);
    if (damaged()) {
      view.diagnostics = [{ field: null, code: "damagedFile" }];
      view.paused = { switching: true, limitNotifications: true, weeklyWarning: true };
    }
    return delay(view);
  }
  if (cmd === "update_automation_settings") {
    if (args?.revision !== mockRevision) throw { field: null, code: "revisionConflict" };
    const change = args.change as SettingsChange;
    const effective = { ...policy(), modelThresholds: { ...policy().modelThresholds } };
    if (change.op === "set") Object.assign(effective, { [change.key]: change.value });
    else if (change.op === "reset") Object.assign(effective, { [change.key]: fixturePolicy[change.key] });
    else if (change.op === "setModel") effective.modelThresholds[change.name.trim().toLowerCase()] = change.threshold;
    else if (change.op === "resetModel") delete effective.modelThresholds[change.name];
    else { Object.assign(effective, fixturePolicy); repairedPolicies.add(service); }
    mockPolicies.set(service, effective);
    return delay(fixtureSettings(effective, ++mockRevision));
  }
  if (cmd === "preview_automation" || cmd === "switch_strategy") {
    const target = snapshot().accounts.find(a => a.service === service && a.key === "codex-second");
    const preview = cmd === "preview_automation";
    const decision = damaged() ? { action: "defer", detail: { reason: "settingsDamaged" } }
      : preview && !policy().autoSwitch ? { action: "stay", reason: "autoSwitchOff" }
      : preview && state === "redesign" ? { action: "stay", reason: "activeUsable" }
      : target?.active ? { action: "stay", reason: "currentWins" }
      : target && service === "codex" ? { action: "switch", target: { service, accountId: target.provider?.id, key: target.key },
          detail: preview ? { reason: "activeIneligible", departure: { reason: "quota", gate: { cause: "window", kind: "5h", threshold: policy().baseThreshold, used: 100 }, exhausted: true } }
            : { reason: "manual", strategy: args?.strategy } }
      : { action: "stay", reason: "noEligibleTarget" };
    const next = snapshot().accounts.find(a => a.service === service && !a.active && a.saved && !a.disabled && !a.blocked && a.provider?.id);
    if (preview) return delay({ next: next && { service, accountId: next.provider!.id, key: next.key }, decision, executionChecks: decision.action === "switch" ? ["ownershipAndGeneration", "settingsAndObservation", "savedTarget", "pendingOperationsAndRecovery", "externalSessions"] : [] });
    await new Promise(resolve => setTimeout(resolve, 1300));
    const changed = decision.action === "switch";
    if (changed && target) activate(target);
    return { decision, changed };
  }
  if (cmd === "list_account_aliases") return [];
  if (cmd === "list_manual_credits") return mockCredits.get(String(args!.accountId)) ?? snapshot().accounts.find(a => a.provider?.id === args!.accountId)?.credits.filter(c => c.source === "manual") ?? [];
  if (cmd === "put_manual_credit") {
    const credit = args!.credit as import("./types").ResetCredit;
    const record = {...credit,id:credit.id ?? crypto.randomUUID(),source:"manual" as const};
    const id=String(args!.accountId);
    mockCredits.set(id,[...(mockCredits.get(id) ?? []).filter(c => c.id !== record.id),record]);
    return record;
  }
  if (cmd === "delete_manual_credit") {const id=String(args!.accountId);mockCredits.set(id,(mockCredits.get(id) ?? []).filter(c => c.id !== args!.id)); return;}
  if (cmd === "list_recovery") {
    if (state === "redesign") return [
      { id: "fixture-refresh", service: "claude", createdAt: snapshot().takenAt, reason: "refresh", readability: "readable", identity: null },
      { id: "fixture-switch", service: "claude", createdAt: null, reason: "switch", readability: "unreadable", identity: null },
      { id: "fixture-unclaimed", service: "claude", createdAt: null, reason: "unclaimed", readability: "unknown", identity: null },
      { id: "fixture-backup", service: "codex", createdAt: snapshot().takenAt, reason: "backup", readability: "readable", identity: null },
      { id: "fixture-backup-undated", service: "codex", createdAt: null, reason: "backup", readability: "unknown", identity: null },
    ];
    return state === "recovery" || state === "restore" ? [{id:"5a39e650-8686-4e71-9227-a7a67fcf1f9e", service:"claude", createdAt:null, reason:state === "restore" ? "switch" : "refresh", readability:"unknown", identity:null}] : [];
  }
  if (cmd === "start_account_login" && args?.service === "claude") {
    setTimeout(() => {
      if (state === "login-timeout") return mockEmit("login-done", { ok: false, error: "login.claudeTimeout" });
      mockEmit("claude-login-prompt", { kind: "browser", url: "https://claude.com/cai/oauth/authorize?code=true&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback" });
      mockEmit("claude-login-prompt", { kind: "code" });
    }, 300);
  }
  if (cmd === "start_codex_login" || (cmd === "start_account_login" && args?.service === "codex")) {
    setTimeout(() => LOGIN_LINES.forEach((line) => mockEmit("login-output", { line })), 300);
  }
  if (cmd === "cancel_codex_login" || cmd === "cancel_account_login") {
    setTimeout(() => mockEmit("login-done", { ok: false, error: "cancelled" }), 300);
  }
  return delay(undefined);
}

export async function backendReady(): Promise<void> {
  if (mock) return;
  while (!(await invoke<boolean>("backend_ready").catch(() => false))) {
    await new Promise(resolve => setTimeout(resolve, 50));
  }
}

export function call<T = unknown>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (nativeFixture && (cmd === "get_account_history" || cmd === "get_accounts_history" || cmd === "get_switch_journal")) return invoke<T>(cmd, args);
  if (mock) return mockCall(cmd, args) as Promise<T>;
  return invoke<T>(cmd, args);
}

export const accountCommands = {
  startLogin: (service: Service, alias: string | null = null) => call<void>("start_account_login", { service, alias }),
  cancelLogin: () => call<void>("cancel_account_login"),
  aliases: (service: Service) => call<[string, string | null][]>("list_account_aliases", { service }),
  setAlias: (service: Service, id: string, alias: string | null) => call<void>("set_account_alias", { service, id, alias }),
};

export function listen<T>(event: string, cb: (payload: T) => void): Promise<() => void> {
  if (!mock) return tauriListen<T>(event, (e) => cb(e.payload));
  const set = mockHandlers.get(event) ?? new Set<Handler>();
  mockHandlers.set(event, set);
  const handler: Handler = payload => cb(payload);
  set.add(handler);
  const sync = (change: StorageEvent) => {
    if (change.newValue && ((event === "general-settings" && change.key === "brimoria-fixture-general")
      || (event === "account-order" && change.key === "brimoria-fixture-order"))) cb(JSON.parse(change.newValue));
  };
  if (event === "general-settings" || event === "account-order") window.addEventListener("storage", sync);
  return Promise.resolve(() => {
    set.delete(handler);
    if (event === "general-settings" || event === "account-order") window.removeEventListener("storage", sync);
  });
}

let mockAutostart = true;

export const autostart = {
  isEnabled: async (): Promise<boolean> =>
    mock ? mockAutostart : (await import("@tauri-apps/plugin-autostart")).isEnabled(),
  enable: async (): Promise<void> => {
    if (mock) mockAutostart = true;
    else await (await import("@tauri-apps/plugin-autostart")).enable();
  },
  disable: async (): Promise<void> => {
    if (mock) mockAutostart = false;
    else await (await import("@tauri-apps/plugin-autostart")).disable();
  },
};
