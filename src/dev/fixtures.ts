import type { AccountView, Snapshot } from "../state/types";
import type { Policy, SettingsView } from "../state/automation";

export const LOGIN_LINES = [
  "Starting device code sign-in",
  "Open https://auth.openai.com/codex/device in your browser",
  "Enter this one-time code: ABCD-12345",
  "Waiting for sign-in...",
];

export const fixturePolicy: Policy = {
  autoSwitch: true, primary: null, strategy: "best", windows: "both", models: { mode: "none" },
  baseThreshold: 90, weeklyFallback: null, fiveHourThreshold: null, weeklyThreshold: null, modelThresholds: {},
  cadenceSeconds: 60, cooldownSeconds: 300, hysteresis: 10, failureCount: 3, approachingThreshold: 80,
  weeklyWarning: false, weeklyWarningHours: 6, weeklyWarningUnused: 40,
};

export function fixtureSettings(effective = fixturePolicy, revision = 0): SettingsView {
  return {
    revision, policyRevision: revision, effective, defaults: fixturePolicy, configuredPrimary: effective.primary, diagnostics: [],
    paused: { switching: false, limitNotifications: false, weeklyWarning: false },
  };
}

function account(now: number, over: Partial<AccountView>): AccountView {
  return {
    service: "codex",
    key: "a",
    email: "a@example.com",
    plan: "Team",
    active: false,
    saved: true,
    disabled: false,
    windows: [
      { kind: "5h", usedPercent: 12, resetsAt: now + 2 * 3600 },
      { kind: "weekly", usedPercent: 8, resetsAt: now + 3 * 86400 },
    ],
    credits: [],
    blocked: false,
    headroom: 80,
    error: null,
    updatedAt: now,
    ...over,
  };
}

function windows(now: number, h5: number, weekly: number) {
  return [
    { kind: "5h", usedPercent: h5, resetsAt: now + 2 * 3600 },
    { kind: "weekly", usedPercent: weekly, resetsAt: now + 3 * 86400 },
  ];
}

export function fixtureSnapshot(name: string): Snapshot {
  const now = Math.floor(Date.now() / 1000);
  const takenAt = now;
  const credit = {
    id: "c1",
    kind: "reset",
    grantedAt: now - 86400,
    expiresAt: now + 20 * 86400,
    status: "available",
  };
  switch (name) {
    case "redesign":
    case "redesign-switch": {
      const base = fixtureSnapshot("automation");
      const [codex, codexSpare, , claude, claudeExtra] = base.accounts;
      const metadata = { ...claude.provider!, identity: null, request: null, usage: null };
      const source = (key: string, alias: string, h5: number, week: number, id: string, model?: number) =>
        account(now, { service: "claude", key, plan: "Pro", email: `${key}@example.test`,
          windows: windows(now + 14 * 60, h5, week), headroom: 100 - Math.max(h5, week), provider: { ...metadata, id, alias,
            usage: model == null ? null : { usage_allowed: true,
              windows: [{ kind: "weekly:Fable", active: true, used_percent: model, resets_at: now + 3 * 86400 }] } } });
      return { ...base, accounts: [
        { ...claude, email: "research-and-engineering.workspace@example.test", provider: { ...metadata, id: claudeExtra.provider!.id, alias: null,
          request: { operation: "usage", source: "oauth_usage", timestamp: now, outcome: null, status: 200, last_success: now, retry_at: null },
          usage: { usage_allowed: true,
          windows: [{ kind: "weekly:Fable", active: true, used_percent: 38, resets_at: now + 4 * 86400 }] } },
          plan: "Max", windows: windows(now + 14 * 60, 62, 41), headroom: 38, updatedAt: now - 20 },
        { ...source("claude-main", "Work main", 12, 8, "10000000-0000-4000-8000-000000000001", 5), plan: "Max", credits: [
          { ...credit, id: "manual-5d", kind: "weekly reset", source: "manual", expiresAt: now + 5 * 86400 },
          { ...credit, id: "manual-open", kind: "weekly reset", source: "manual", expiresAt: null } ] },
        { ...source("claude-personal", "Personal", 100, 74, "10000000-0000-4000-8000-000000000002", 93), blocked: true },
        { ...source("claude-spare", "Spare 2", 0, 3, "10000000-0000-4000-8000-000000000003"),
          provider: { ...metadata, id: "10000000-0000-4000-8000-000000000003", alias: "Spare 2",
            usage: { usage_allowed: true, windows: [{ kind: "weekly:Fable", active: null, used_percent: null, resets_at: null }] } } },
        { ...source("claude-team", "Team seat", 0, 0, "10000000-0000-4000-8000-000000000004"), plan: "Team", windows: [], error: "needs login" },
        { ...codex, email: "work@acme.test", headroom: 28, windows: windows(now, 72, 40), blocked: false,
          provider: { ...codex.provider!, usage: null, quotaState: "usable", availableCreditCount: 3 },
          credits: [{ ...credit, id: "codex-soon", kind: "codexRateLimits", source: "api", expiresAt: now + 7200 },
            { ...credit, id: "codex-20d", kind: "codexRateLimits", source: "api", expiresAt: now + 20 * 86400 }] },
        { ...codexSpare, plan: "Plus", windows: windows(now, 4, 11), headroom: 89, provider: { ...codexSpare.provider!, alias: null },
          credits: [{ ...credit, id: "codex-used", kind: "codexRateLimits", source: "api", status: "redeemed", grantedAt: now - 20 * 86400, expiresAt: now + 10 * 86400 },
            { ...credit, id: "codex-old", kind: "codexRateLimits", source: "api", status: "expired", grantedAt: now - 40 * 86400, expiresAt: now - 3 * 86400 }] },
        ...[["claude-limited-new", "Limited, no data", []], ["claude-limited-old", "Limited, old values", windows(now - 3600, 34, 21)]].map(([key, alias, w], i) => {
          const a = source(key as string, alias as string, 0, 0, `10000000-0000-4000-8000-00000000001${i}`);
          return { ...a, windows: w as AccountView["windows"], updatedAt: now - 3600,
            provider: { ...a.provider!, health: "stale" as const,
              request: { operation: "usage" as const, source: "oauth_usage" as const, timestamp: now, outcome: "rate_limited" as const, status: 429, last_success: i ? now - 3600 : null, retry_at: now + 25 * 60 } } };
        }),
      ] };
    }
    case "no-target": {
      const base = fixtureSnapshot("redesign");
      let n = 0;
      return { ...base, accounts: base.accounts.map(a => a.service !== "claude" ? a
        : (freeAt => ({ ...a, blocked: true, freeAt, windows: a.windows.map(w => !freeAt ? w : w.kind === (freeAt - now > 5 * 3600 ? "weekly" : "5h") ? { ...w, usedPercent: 100, resetsAt: freeAt } : w.kind === "5h" ? { ...w, usedPercent: 40 } : w) }))(
          a.error || !a.windows.length ? null : now + [47 * 60, 3 * 3600 + 20 * 60, 26 * 3600, 50 * 60, 5 * 3600][n++ % 5])) };
    }
    case "automation":
    case "automation-damaged": {
      const base = fixtureSnapshot("visual");
      const [live, claude, stale, claudeLogin] = base.accounts;
      const metadata = { id: "bb92fd32-8e94-4955-90ee-c2ec1b72394b", alias: null, health: "fresh" as const, identity: null, usage: null, request: null, refresh: null };
      return {
        takenAt,
        observations: [
          { service: "codex", generation: 7, settingsRevision: 0, observedAt: now, ownership: "verified", consecutiveFailures: 0 },
          { service: "claude", generation: 3, settingsRevision: 0, observedAt: now, ownership: "verified", consecutiveFailures: 0 },
        ],
        accounts: [
          { ...live, windows: windows(now, 100, 81), blocked: true, provider: { ...metadata, creditsAssociated: true, quotaState: "exhausted",
              usage: { usage_allowed: true, windows: [{ kind: "5h:Research", used_percent: 42, resets_at: null, active: true }] } },
            credits: [{ ...credit, id: "fixture-reset-01", kind: "codexRateLimits", source: "api", expiresAt: now + 7200 }] },
          account(now, { key: "codex-second", email: "backup@example.test", provider: { ...metadata, id: "175f55d4-17ec-43b1-ac70-ad55b76c50cb", alias: "Extended workspace alias for visual verification" } }),
          account(now, { key: "codex-login", email: "reauth@example.test", windows: [], error: "needs login", provider: { ...metadata, id: null, health: "needs_login" } }),
          claude,
          { ...stale, provider: { ...stale.provider!, request: { ...stale.provider!.request!, last_success: now - 3600 } } },
          claudeLogin,
        ],
      };
    }
    case "unsaved-claude": {
      const base = fixtureSnapshot("combined");
      base.accounts[1].saved = false;
      base.accounts[1].provider!.id = null;
      return base;
    }
    case "visual":
    case "recovery": {
      const base = fixtureSnapshot("combined");
      const claude = base.accounts[1];
      const inactive = { ...claude, active:false, key:"claude-second", email:"claude@example.test", provider:{...claude.provider!,id:"8c960858-ea16-4f84-abf9-a44ba472a989",alias:"Research workspace with a deliberately long alias for layout checks",identity:{...claude.provider!.identity!,organization_uuid:"second-organization"},health:"stale" as const,refresh:"recovery_required" as const,usage:{usage_allowed:false,windows:[{kind:"5h",used_percent:100,resets_at:now+3600,active:true},{kind:"weekly:Fable",used_percent:95,resets_at:now+86400,active:true}]}},windows:windows(now,100,75),blocked:true,updatedAt:now-3600 };
      return {takenAt, accounts:[{...base.accounts[0],credits:[credit]},claude,inactive,{...claude,key:"claude-unsaved",saved:false,active:false,provider:{...claude.provider!,id:null,alias:null,health:"needs_login",refresh:"busy"},error:"needs login"}]};
    }
    case "combined":
      return {
        takenAt,
        accounts: [
          account(now, { key: "codex-live", active: true }),
          account(now, {
            service: "claude", key: "claude-live", active: true, email: "claude@example.test", plan: "Max", windows: [], headroom: 0,
            provider: {
              id: "e6dcc028-2c62-4b37-870e-0995edcce392", alias: "Research",
              identity: { account_uuid: "d10b7c03-6baa-4e46-b077-00fd437bda24", organization_uuid: "3ed016dd-17be-4845-9074-36c6ab0bbe59", email: "claude@example.test", subscription: "Max" },
              usage: { windows: [{ kind: "5h", used_percent: null, resets_at: null, active: null }], usage_allowed: null },
              health: "fresh", refresh: null,
              request: { operation: "usage", source: "oauth_usage", timestamp: now, outcome: null, status: 200, last_success: now, retry_at: null },
            },
          }),
        ],
      };
    case "loading":
      return { accounts: [], takenAt: 0 };
    case "empty":
    case "login":
      return { accounts: [], takenAt };
    case "blocked":
      return {
        takenAt,
        accounts: [
          account(now, {
            key: "act",
            email: "darya@example.com",
            active: true,
            windows: windows(now, 40, 92),
            headroom: 8,
          }),
          account(now, {
            key: "blk",
            email: "alex@example.com",
            blocked: true,
            windows: [
              { kind: "5h", usedPercent: 100, resetsAt: now + 5400 },
              { kind: "weekly", usedPercent: 78, resetsAt: now + 4 * 86400 },
            ],
            headroom: 0,
          }),
        ],
      };
    case "error":
      return {
        takenAt,
        accounts: [
          account(now, { key: "e1", email: "team.login.requiring.attention@example.test", plan: "Team", windows: [], error: "needs login", updatedAt: 0 }),
          account(now, { key: "e2", email: "engineering.workspace.unavailable@example.test", plan: "Team", windows: [], error: "codex not found", updatedAt: 0 }),
        ],
      };
    case "unsaved":
      return {
        takenAt,
        accounts: [
          account(now, {
            key: "live",
            email: "live@example.com",
            active: true,
            saved: false,
            windows: windows(now, 22, 15),
          }),
          account(now, { key: "s1", email: "saved@example.com", windows: windows(now, 5, 30) }),
        ],
      };
    case "stale":
      return {
        takenAt,
        accounts: [
          account(now, {
            key: "a",
            email: "darya@example.com",
            active: true,
            windows: windows(now, 34, 61),
          }),
          account(now, {
            key: "b",
            email: "old@example.com",
            windows: windows(now, 12, 8),
            updatedAt: now - 3 * 3600,
          }),
        ],
      };
    default:
      return {
        takenAt,
        accounts: [
          account(now, {
            key: "a",
            email: "darya@example.com",
            active: true,
            windows: windows(now, 34, 61),
            credits: [credit, { ...credit, id: "c2", expiresAt: now + 40 * 86400 }],
          }),
          account(now, {
            key: "b",
            email: "alex@example.com",
            plan: "Plus",
            windows: windows(now, 12, 8),
          }),
        ],
      };
  }
}
