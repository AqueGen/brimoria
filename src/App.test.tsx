import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { RecoveryEntry, Snapshot } from "./state/types";
import type { SupportSummary } from "./components/SupportDiagnostics";
import { fixturePolicy, fixtureSettings, fixtureSnapshot } from "./dev/fixtures";
import { setLang, t } from "./i18n";
import { defaultGeneralView } from "./state/presentation";

const call = vi.fn();
const handlers: Record<string, (p: unknown) => void> = {};
const order: string[] = [];
vi.mock("./state/tauri", () => ({
  call: (...a: unknown[]) => {
    order.push(`call:${String(a[0])}`);
    return call(...a);
  },
  listen: (event: string, cb: (p: unknown) => void) => {
    handlers[event] = cb;
    order.push(`listen:${event}`);
    return Promise.resolve(() => {});
  },
  devState: () => null,
}));

import App from "./App";

const READY = 1_800_000_000;
let snap: Snapshot;
const preview = { id: "test-import", sources: [["cxswap", { eligible: 3 }]] };

beforeEach(() => {
  call.mockReset();
  order.length = 0;
  call.mockImplementation((cmd: string) =>
    Promise.resolve(cmd === "get_snapshot" ? snap : cmd === "legacy_preview" ? preview
      : cmd === "legacy_apply" ? { ...preview, sources: [["cxswap", { eligible: 3, imported: 3 }]] } : undefined),
  );
  snap = { accounts: [], takenAt: READY };
});
afterEach(() => setLang("en"));

test("Accounts and data renders realistic recovery, diagnostics, and erase states", async () => {
  const reasons = ["refresh", "switch", "unclaimed", "backup"] as const;
  const readability = ["readable", "unreadable", "unknown"] as const;
  const entries: RecoveryEntry[] = reasons.flatMap(reason => readability
    .filter(value => reason !== "unclaimed" || value !== "readable").map((value, index) => ({
    id: `${reason}-${value}`, reason, readability: value, identity: null,
    service: reason === "backup" ? "codex" as const : "claude" as const,
    createdAt: index === 0 ? READY : null,
  })));
  const summary: SupportSummary = {
    app: "Brimoria", version: "0.1.0", platform: "windows", generalSettings: [[null, "damagedFile"]],
    providers: [{ service: "codex", settings: [], requests: [] }, { service: "claude", settings: [], requests: [{
      correlationId: null, service: "claude", account: 1, active: true, health: "stale", verified: true,
      request: { operation: "usage", source: "oauth_usage", timestamp: READY, status: 429,
        outcome: "rate_limited", last_success: READY - 60, retry_at: READY + 60 },
    }] }],
    recoveryEntries: entries.length, history: "gaps", recording: true, traceUnavailable: false, recentRequests: [],
  };
  call.mockImplementation(async (cmd, args) => cmd === "get_snapshot" ? snap : cmd === "list_recovery" ? entries
    : cmd === "get_support_summary" ? summary : cmd === "legacy_preview" && args?.manual ? preview : undefined);
  const { container } = render(<App />);
  await userEvent.click(screen.getByRole("button", { name: t("app.settings") }));
  await userEvent.click(screen.getByRole("button", { name: t("nav.data") }));
  const recovery = within(screen.getByRole("region", { name: t("recovery.title") }));
  await userEvent.click(await recovery.findByRole("button", { name: /Backup copies \(11\)/ }));
  expect(recovery.getAllByText(/Saved backup/)).toHaveLength(3);
  expect(recovery.getAllByText(/Interrupted refresh|Interrupted switch|Unclaimed login|Saved backup/)).toHaveLength(11);
  for (const entry of recovery.getAllByRole("button", { name: /Interrupted refresh|Interrupted switch|Unclaimed login|Saved backup/ })) await userEvent.click(entry);
  expect(recovery.getAllByText(/Metadata readable/)).toHaveLength(3);
  expect(recovery.getAllByText(/Unreadable; retained/)).toHaveLength(4);
  await userEvent.click(recovery.getByRole("button", { name: t("ui.checkBackups") }));
  expect(call.mock.calls.filter(([cmd]) => cmd === "list_recovery")).toHaveLength(2);
  const diagnostics = container.querySelector<HTMLDetailsElement>(".support-diagnostics")!;
  diagnostics.open = true;
  fireEvent(diagnostics, new Event("toggle"));
  expect(await within(diagnostics).findByText(/Claude OAuth usage/)).toBeTruthy();
  const erase = within(screen.getByRole("region", { name: t("reset.title") }));
  await userEvent.click(erase.getByRole("button", { name: t("reset.title") }));
  expect(erase.getByText(t("reset.confirmation"))).toBeTruthy();
  await userEvent.click(erase.getByRole("button", { name: t("row.cancel") }));
  expect(call).not.toHaveBeenCalledWith("reset_local_data", expect.anything());
  await userEvent.click(screen.getByRole("button", { name: t("legacy.settingsAction") }));
  expect(await screen.findByRole("dialog", { name: t("legacy.title") })).toBeTruthy();
  expect(call).toHaveBeenCalledWith("legacy_preview", { manual: true });
});

const addDialog = async () => {
  await screen.findByText(t("popup.emptyTitle"));
  await userEvent.click(await screen.findByRole("button", { name: "Add account" }));
  return within(await screen.findByRole("dialog", { name: "Add account" }));
};
const importBtn = async () => (await addDialog()).getByRole("button", { name: /^Import from ccswap \/ claude-swap/ });
const signInBtn = async () => {
  const dialog = await addDialog();
  await userEvent.click(dialog.getByRole("button", { name: "Codex", exact: true }));
  return dialog.getByRole("button", { name: /^Sign in with the browser/ });
};
const switching = async (service = "Codex") => {
  await userEvent.click(screen.getByRole("button", { name: t("app.settings") }));
  await userEvent.click(screen.getByRole("button", { name: t("setting.switching") }));
  await userEvent.click(screen.getByRole("button", { name: service, exact: true }));
};

test("loading state shows a quiet line and no table", async () => {
  snap = { accounts: [], takenAt: 0 };
  render(<App />);
  expect(await screen.findByText("Reading accounts...")).toBeTruthy();
  expect(screen.queryByText(t("popup.emptyTitle"))).toBeNull();
});

test("empty state has one Add account action and opens with Claude Code selected", async () => {
  render(<App />);
  expect(await screen.findByText(t("popup.emptyTitle"))).toBeTruthy();
  expect(screen.getAllByRole("button", { name: "Add account" })).toHaveLength(1);
  const dialog = await addDialog();
  expect(dialog.getByRole("button", { name: "Claude Code", exact: true }).getAttribute("aria-pressed")).toBe("true");
  expect(dialog.getByRole("button", { name: /^Sign in with the browser/ })).toBeTruthy();
  expect(dialog.getByRole("button", { name: /^Save the login/ })).toBeTruthy();
});

test("claude section offers its own enrollment and save", async () => {
  render(<App />);
  const dialog = await addDialog();
  expect(dialog.getByRole("button", { name: /^Sign in with the browser/ })).toBeTruthy();
  await userEvent.click(dialog.getByRole("button", { name: /^Save the login/ }));
  expect(call).toHaveBeenCalledWith("save_active", {service: "claude"});
});

test("legacy import requires confirmation and shows the per-source result", async () => {
  render(<App />);
  await userEvent.click(await importBtn());
  const confirm = await screen.findByRole("button", { name: "Import accounts" }) as HTMLButtonElement;
  expect(confirm.disabled).toBe(true);
  expect(call.mock.calls.some(([cmd]) => cmd === "legacy_apply")).toBe(false);
  await userEvent.click(screen.getByRole("checkbox", { name: /stopped using the old tools/ }));
  await userEvent.click(confirm);
  expect(await screen.findByRole("heading", { name: "Legacy import results" })).toBeTruthy();
  expect(screen.getByText("Imported")).toBeTruthy();
  expect(call).toHaveBeenCalledWith("legacy_apply", { id: "test-import", confirmed: true });
});

test("a switch confirmation hides by itself after a few seconds", async () => {
  snap = { takenAt: READY, accounts: [
    { service: "claude", key: "a@x.com", email: "a@x.com", plan: "Max", active: true, saved: true, disabled: false, windows: [], credits: [], blocked: false, headroom: 50, error: null, updatedAt: READY },
    { service: "claude", key: "b@x.com", email: "b@x.com", plan: "Max", active: false, saved: true, disabled: false, windows: [], credits: [], blocked: false, headroom: 50, error: null, updatedAt: READY },
  ] };
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    const user = userEvent.setup({ advanceTimers: vi.advanceTimersByTime });
    render(<App />);
    await user.click(await screen.findByText("b@x.com"));
    const text = t("ui.accountSwitched", { provider: "Claude Code", account: "b@x.com" });
    expect(await screen.findByText(text)).toBeTruthy();
    act(() => { vi.advanceTimersByTime(6100); });
    expect(screen.queryByText(text)).toBeNull();
  } finally { vi.useRealTimers(); }
});

test("command errors show in an inline bar", async () => {
  call.mockImplementation((cmd: string) =>
    cmd === "get_snapshot" ? Promise.resolve(snap) : Promise.reject("no cxswap folder"),
  );
  render(<App />);
  await userEvent.click(await importBtn());
  expect((await screen.findByRole("alert")).textContent).toContain("Legacy import is unavailable");
  expect(screen.queryByText(/no cxswap folder/)).toBeNull();
});

test("sign-in starts only after both listeners are registered", async () => {
  render(<App />);
  await userEvent.click(await signInBtn());
  await waitFor(() => expect(call).toHaveBeenCalledWith("start_codex_login", { enrollmentOnly: true }));
  const start = order.indexOf("call:start_codex_login");
  expect(order.indexOf("listen:login-output")).toBeLessThan(start);
  expect(order.indexOf("listen:login-done")).toBeLessThan(start);
  expect(order.filter((o) => o === "call:start_codex_login")).toHaveLength(1);
});

test("while the panel is open there is no second entry point", async () => {
  render(<App />);
  await userEvent.click(await signInBtn());
  await screen.findByText("Sign in another Codex account");
  expect(screen.queryByRole("button", { name: /^Save the login/ })).toBeNull();
  expect((screen.getByRole("button", { name: "Add account" }) as HTMLButtonElement).disabled).toBe(true);
});

test("device sign-in panel shows url and code once each and a one-line status", async () => {
  render(<App />);
  await userEvent.click(await signInBtn());
  await waitFor(() => expect(call).toHaveBeenCalledWith("start_codex_login", { enrollmentOnly: true }));
  act(() => handlers["login-output"]({ line: "Open https://auth.example.com/device." }));
  act(() => handlers["login-output"]({ line: "Code: ABCD-12345" }));
  act(() => handlers["login-output"]({ line: "Waiting for sign-in..." }));
  expect(screen.getByText("https://auth.example.com/device")).toBeTruthy();
  expect(screen.getAllByText("ABCD-12345")).toHaveLength(1);
  expect(screen.getAllByRole("button", { name: "Copy" })).toHaveLength(2);
  expect(screen.getByText("Waiting for sign-in...")).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Show details" }));
  expect(screen.getAllByText(/ABCD-12345/).length).toBe(2);
  act(() => handlers["login-done"]({ ok: true, key: "new@x.com" }));
  expect(await screen.findByText("Added new@x.com")).toBeTruthy();
});

test("ansi colour codes are stripped from login lines", async () => {
  render(<App />);
  await userEvent.click(await signInBtn());
  await waitFor(() => expect(call).toHaveBeenCalledWith("start_codex_login", { enrollmentOnly: true }));
  act(() => handlers["login-output"]({ line: "Open \u001b[94mhttps://auth.example.com/x\u001b[0m" }));
  act(() => handlers["login-output"]({ line: "Code \u001b[1mWXYZ-98765\u001b[0m" }));
  expect(screen.getByText("https://auth.example.com/x")).toBeTruthy();
  expect(screen.getByText("WXYZ-98765")).toBeTruthy();
});

test("a failed start closes the panel and shows the error", async () => {
  call.mockImplementation((cmd: string) =>
    cmd === "start_codex_login" ? Promise.reject("codex not found") : Promise.resolve(snap),
  );
  render(<App />);
  await userEvent.click(await signInBtn());
  expect(await screen.findByText("Codex not found - install the Codex CLI")).toBeTruthy();
  expect(screen.queryByText("Sign in another Codex account")).toBeNull();
});

test("the header shows the Brimoria mark and name", async () => {
  render(<App />);
  expect(screen.getByRole("img", { name: "Brimoria" })).toBeTruthy();
  expect(screen.getByText("Brimoria")).toBeTruthy();
  await screen.findByText(t("popup.emptyTitle"));
});

test("live preview reads saved policy and changes, Undo and reset use successive revisions", async () => {
  snap = fixtureSnapshot("automation");
  let policy = fixturePolicy;
  let revision = 0;
  call.mockImplementation(async (cmd: string, args) => {
    if (cmd === "get_snapshot") return snap;
    if (cmd === "get_automation_settings") return fixtureSettings(policy, revision);
    if (cmd === "preview_automation") return { decision: { action: "defer", detail: { reason: "cooldown", remainingSeconds: 90 } }, executionChecks: [] };
    if (cmd === "update_automation_settings") {
      policy = { ...policy, autoSwitch: args.change.op === "set" ? args.change.value : fixturePolicy.autoSwitch };
      return fixtureSettings(policy, ++revision);
    }
  });
  render(<App />);
  await switching();
  const autoSwitch = await screen.findByRole("switch", { name: t("setting.autoSwitch") });
  expect(await screen.findByText(/90 s remaining/)).toBeTruthy();
  expect(call).toHaveBeenCalledWith("preview_automation", { service: "codex" });
  expect(call.mock.calls.some(([cmd]) => cmd === "update_automation_settings" || cmd === "switch_strategy")).toBe(false);
  await userEvent.click(autoSwitch);
  expect(await screen.findByText("Settings saved.")).toBeTruthy();
  expect(call).toHaveBeenCalledWith("update_automation_settings", { service: "codex", revision: 0, change: {op: "set", key: "autoSwitch", value: false} });
  await userEvent.click(screen.getByRole("button", { name: t("ui.undo") }));
  await waitFor(() => expect(autoSwitch.getAttribute("aria-checked")).toBe("true"));
  expect(call).toHaveBeenCalledWith("update_automation_settings", { service: "codex", revision: 1, change: {op: "set", key: "autoSwitch", value: true} });
  await userEvent.click(autoSwitch);
  await screen.findByText(t("setting.saved"));
  await userEvent.click(screen.getByRole("button", { name: t("help.about", { setting: t("setting.autoSwitch") }) }));
  await userEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: t("setting.reset") }));
  await waitFor(() => expect(autoSwitch.getAttribute("aria-checked")).toBe("true"));
  expect(call).toHaveBeenCalledWith("update_automation_settings", { service: "codex", revision: 3, change: {op: "reset", key: "autoSwitch"} });
});

test("the provider card shows switching status, toggles auto-switch and edits settings in place", async () => {
  snap = fixtureSnapshot("automation");
  let policy = fixturePolicy;
  call.mockImplementation(async (cmd: string, args) => {
    if (cmd === "get_snapshot") return snap;
    if (cmd === "get_automation_settings") return fixtureSettings(policy, 0);
    if (cmd === "preview_automation") return { decision: { action: "stay", reason: "activeUsable" }, executionChecks: [] };
    if (cmd === "update_automation_settings") {
      policy = { ...policy, [args.change.key]: args.change.value };
      return fixtureSettings(policy, 1);
    }
  });
  render(<App initial={defaultGeneralView} />);
  expect((await screen.findAllByText(/checks every 1 min/)).length).toBeGreaterThan(0);
  const toggle = (await screen.findAllByRole("switch", { name: t("setting.autoSwitch") }))[0];
  expect(toggle.getAttribute("aria-checked")).toBe("true");
  await userEvent.click(toggle);
  await waitFor(() => expect(call).toHaveBeenCalledWith("update_automation_settings", expect.objectContaining({ change: { op: "set", key: "autoSwitch", value: false } })));
  const edit = (await screen.findAllByRole("button", { name: t("ui.editSwitching") }))[0];
  await userEvent.click(edit);
  const panel = await screen.findByRole("group", { name: t("ui.switchingPanel") });
  expect(edit.getAttribute("aria-expanded")).toBe("true");
  const number = within(panel).getAllByLabelText(t("setting.baseThreshold")).find(e => (e as HTMLInputElement).type === "number")!;
  await userEvent.clear(number);
  await userEvent.type(number, "85");
  await userEvent.tab();
  await waitFor(() => expect(call).toHaveBeenCalledWith("update_automation_settings", expect.objectContaining({ change: { op: "set", key: "baseThreshold", value: 85 } })));
  await userEvent.click(within(panel).getByRole("button", { name: t("strategy.in-order") }));
  await waitFor(() => expect(call).toHaveBeenCalledWith("update_automation_settings", expect.objectContaining({ change: { op: "set", key: "strategy", value: "in-order" } })));
  const cadence = within(panel).getByLabelText(t("setting.cadenceSeconds"));
  await userEvent.clear(cadence);
  await userEvent.type(cadence, "30");
  await userEvent.tab();
  await waitFor(() => expect(call).toHaveBeenCalledWith("update_automation_settings", expect.objectContaining({ change: { op: "set", key: "cadenceSeconds", value: 30 } })));
  await userEvent.keyboard("{Escape}{Escape}");
  expect(screen.queryByRole("group", { name: t("ui.switchingPanel") })).toBeNull();
  expect(edit.getAttribute("aria-expanded")).toBe("false");
  await userEvent.click(edit);
  await userEvent.click(await screen.findByRole("button", { name: t("ui.allSwitching") }));
  expect(await screen.findByLabelText(t("setting.autoSwitch"))).toBeTruthy();
});

test("In list order is the first strategy option and hides the preferred account", async () => {
  snap = fixtureSnapshot("automation");
  let policy = { ...fixturePolicy, strategy: "in-order" as const };
  call.mockImplementation(async (cmd: string) => cmd === "get_snapshot" ? snap : cmd === "get_automation_settings" ? fixtureSettings(policy, 0) : undefined);
  render(<App />);
  await switching();
  const group = await screen.findByRole("group", { name: t("setting.strategy") });
  expect(within(group).getAllByRole("button")[0].textContent).toBe(t("strategy.in-order"));
  expect(within(group).getAllByRole("button")[0].getAttribute("aria-pressed")).toBe("true");
  await userEvent.click(screen.getByText(t("ui.advanced"), { selector: "summary" }));
  expect(screen.queryByLabelText(t("setting.primary"))).toBeNull();
});

test("settings keep the latest saved values when a primary account edit conflicts", async () => {
  snap = fixtureSnapshot("automation");
  const accountId = snap.accounts[1].provider!.id!;
  let current = fixtureSettings();
  let settle: (value: unknown) => void = () => {};
  call.mockImplementation((cmd: string) => {
    if (cmd === "get_snapshot") return Promise.resolve(snap);
    if (cmd === "get_automation_settings") return Promise.resolve(current);
    if (cmd === "update_automation_settings") return new Promise((_, reject) => { settle = reject; });
    return Promise.resolve();
  });
  render(<App />);
  await switching();
  await userEvent.click(await screen.findByText(t("ui.advanced"), { selector: "summary" }));
  const primary = await screen.findByLabelText(t("setting.primary")) as HTMLSelectElement;
  await userEvent.selectOptions(primary, accountId);
  expect(call).toHaveBeenCalledWith("update_automation_settings", { service: "codex", revision: 0, change: {op: "set", key: "primary", value: { service: "codex", accountId }} });
  expect(primary.disabled).toBe(true);
  current = fixtureSettings({ ...fixturePolicy, autoSwitch: false }, 2);
  await act(async () => settle({ field: null, code: "revisionConflict" }));
  expect(screen.getByText(/Settings changed elsewhere/)).toBeTruthy();
  expect(primary.value).toBe("");
  expect(screen.getByRole("switch", { name: t("setting.autoSwitch") }).getAttribute("aria-checked")).toBe("false");
});

test("damaged settings can be reset and out-of-range input is rejected on commit", async () => {
  const damaged = fixtureSettings();
  damaged.diagnostics = [{ field: null, code: "damagedFile" }];
  damaged.paused.switching = true;
  call.mockImplementation(async cmd => {
    if (cmd === "get_snapshot") return snap;
    if (cmd === "get_automation_settings") return damaged;
    if (cmd === "update_automation_settings") return fixtureSettings(fixturePolicy, 1);
  });
  render(<App />);
  await switching();
  expect(await screen.findByText(/Affected automation is paused/)).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Reset this service to defaults" }));
  await userEvent.click(screen.getByRole("button", { name: "Confirm" }));
  expect(await screen.findByText("Settings saved.")).toBeTruthy();
  await userEvent.click(screen.getByText(t("ui.advanced"), { selector: "summary" }));
  const input = screen.getByLabelText(t("setting.cadenceSeconds"));
  await userEvent.clear(input);
  await userEvent.type(input, "2");
  await userEvent.tab();
  expect(input.getAttribute("aria-invalid")).toBe("true");
  expect(call.mock.calls.filter(([cmd]) => cmd === "update_automation_settings")).toHaveLength(1);
});

test("the provider card names the next account and switches to exactly that account", async () => {
  snap = fixtureSnapshot("automation");
  let settle: (value: unknown) => void = () => {};
  call.mockImplementation((cmd: string, args) => {
    if (cmd === "get_snapshot") return Promise.resolve(snap);
    if (cmd === "get_automation_settings") return Promise.resolve(fixtureSettings(fixturePolicy, 0));
    if (cmd === "preview_automation") return Promise.resolve({ decision: { action: "stay", reason: "activeUsable" }, executionChecks: [],
      next: args.service === "codex" ? { service: "codex", accountId: "175f55d4-17ec-43b1-ac70-ad55b76c50cb", key: "codex-second" } : null });
    if (cmd === "switch_account") return new Promise(resolve => { settle = resolve; });
    return Promise.resolve();
  });
  render(<App initial={defaultGeneralView} />);
  const name = "Extended workspace alias for visual verification";
  expect(await screen.findByText(t("ui.nextAccount", { name }))).toBeTruthy();
  expect(screen.getByText(t("ui.nextNone"))).toBeTruthy();
  expect(screen.queryByRole("button", { name: t("ui.otherStrategies") })).toBeNull();
  const button = screen.getByRole("button", { name: t("ui.switchTo", { name }) });
  await userEvent.click(button);
  expect(call).toHaveBeenCalledWith("switch_account", { service: "codex", key: "codex-second" });
  expect(call.mock.calls.some(([cmd]) => cmd === "switch_strategy")).toBe(false);
  await act(async () => settle(undefined));
  expect(await screen.findByText(t("ui.accountSwitched", { provider: "Codex", account: name }))).toBeTruthy();
});

test("automation reports execution deferrals from the app worker", async () => {
  snap = fixtureSnapshot("automation");
  call.mockImplementation(async cmd => cmd === "get_snapshot" ? snap : cmd === "get_automation_activity"
    ? [{ service: "codex", outcome: { kind: "deferred", reason: "unsafeSession" } }]
    : undefined);
  render(<App />);
  expect(await screen.findByText(/Codex · A running Codex session may be using/)).toBeTruthy();
  await act(async () => handlers["automation-activity"]({ service: "codex", outcome: null }));
  expect(screen.queryByText(/A running Codex session may be using/)).toBeNull();
});

test.each(["en", "uk", "ru"] as const)("announces confirmed Codex switches in the main window in %s", async locale => {
  setLang(locale);
  render(<App />);
  await screen.findByText(t("popup.emptyTitle"));
  expect(screen.queryByText(t("switch.codexRestart"))).toBeNull();
  await act(async () => handlers["codex-restart-required"](null));
  expect(screen.getByRole("status").textContent).toBe(t("switch.codexRestart"));
  await userEvent.click(screen.getByRole("button", { name: t("ui.gotIt") }));
  expect(screen.queryByText(t("switch.codexRestart"))).toBeNull();
  await act(async () => handlers["codex-restart-required"](null));
  expect(screen.getByRole("status").textContent).toBe(t("switch.codexRestart"));
});

test.each(["en", "uk", "ru"] as const)("settings help shows defaults and provider-specific switching guidance in %s", async locale => {
  setLang(locale);
  snap = fixtureSnapshot("automation");
  call.mockImplementation((cmd: string) => Promise.resolve(cmd === "get_snapshot" ? snap :
    cmd === "get_automation_settings" ? fixtureSettings(fixturePolicy, 0) : undefined));
  render(<App />);
  await switching();
  for (const service of ["Codex", "Claude Code"]) {
    if (service === "Claude Code") await userEvent.click(screen.getByRole("button", { name: service, exact: true }));
    await screen.findByLabelText(t("setting.autoSwitch"));
    await userEvent.click(screen.getByText(t("ui.advanced"), { selector: "summary" }));
    const settings = screen.getByRole("region", { name: t("setting.title") });
    const reminderLabels = ["approachingThreshold", "weeklyWarning", "weeklyWarningHours", "weeklyWarningUnused"] as const;
    const reminders = reminderLabels.map(key => t("help.about", { setting: t(`setting.${key}`) }));
    const [helpPrefix] = t("help.about", { setting: "{label}" }).split("{label}");
    const helpButtons = within(settings).getAllByRole("button", { name: name => name.startsWith(helpPrefix) });
    expect(helpButtons).toHaveLength(15);
    for (const button of helpButtons) {
      await act(async () => button.focus());
      const tooltip = screen.getByRole("dialog");
      expect(button.getAttribute("aria-controls")).toBe(tooltip.id);
      expect(tooltip.querySelector("strong")?.textContent?.trim()).toBeTruthy();
      const affectsSwitching = !reminders.includes(button.getAttribute("aria-label") ?? "");
      expect(tooltip.textContent?.includes(t("help.codexSwitches"))).toBe(service === "Codex" && affectsSwitching);
      expect(tooltip.textContent?.includes(t("help.claudeSwitches"))).toBe(service === "Claude Code" && affectsSwitching);
      const [defaultPrefix] = t("help.default", { value: "{value}" }).split("{value}");
      expect(tooltip.textContent).toContain(defaultPrefix);
      await userEvent.keyboard("{Escape}");
      expect(screen.queryByRole("dialog")).toBeNull();
    }
  }
  await userEvent.click(screen.getByRole("button", { name: t("nav.alerts") }));
  for (const service of ["Codex", "Claude Code"]) {
    await userEvent.click(screen.getByRole("button", { name: service, exact: true }));
    const help = await screen.findByRole("button", { name: t("help.about", { setting: t("setting.weeklyWarning") }) });
    await userEvent.click(help);
    expect(screen.getByRole("dialog").textContent).toContain(t("help.weeklyWarning"));
    await userEvent.click(screen.getByRole("heading", { name: t("app.settings") }));
    expect(screen.queryByRole("dialog")).toBeNull();
  }
});

test("General shows the saved start-at-login value, edits it immediately and can undo", async () => {
  let general = { ...defaultGeneralView, autostart: true };
  call.mockImplementation(async (cmd, args) => {
    if (cmd === "get_snapshot") return snap;
    if (cmd === "get_general_settings") return general;
    if (cmd === "update_general_settings") return general = { ...general, revision: general.revision + 1, autostart: args.value };
  });
  render(<App initial={general} />);
  await userEvent.click(screen.getByRole("button", { name: t("app.settings") }));
  const setting = await screen.findByRole("switch", { name: t("popup.autostart") });
  expect(setting.getAttribute("aria-checked")).toBe("true");
  await userEvent.click(setting);
  expect(call).toHaveBeenCalledWith("update_general_settings", { revision: 0, key: "autostart", value: false });
  await userEvent.click(await screen.findByRole("button", { name: t("ui.undo") }));
  await waitFor(() => expect(setting.getAttribute("aria-checked")).toBe("true"));
});

test("a saved switching setting advances the shared write revision of the other provider and ignores older reads", async () => {
  const { mergePolicy } = await import("./App");
  const claude = fixtureSettings(fixturePolicy, 4);
  const codex = fixtureSettings(fixturePolicy, 4);
  const saved = mergePolicy({ claude, codex }, "claude", { ...claude, revision: 5 });
  expect(saved.codex?.revision).toBe(5);
  expect(saved.codex?.effective).toEqual(codex.effective);
  expect(mergePolicy(saved, "codex", { ...codex, revision: 4 })).toBe(saved);
});
