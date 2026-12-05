import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { setLang, t } from "../i18n";
import type { AccountView, Snapshot } from "../state/types";

const call = vi.fn();
let onCodexSwitch: () => void;
let snapshot: Snapshot = { accounts: [], takenAt: 1 };
vi.mock("../state/tauri", () => ({
  call: (...a: unknown[]) => call(...a),
  listen: (event: string, callback: () => void) => {
    if (event === "codex-restart-required") onCodexSwitch = callback;
    return Promise.resolve(() => {});
  },
}));
vi.mock("../state/useSnapshot", () => ({ useSnapshot: () => snapshot }));
vi.mock("../state/useUpdate", () => ({ useUpdate: () => ({ version: null, installing: false, install: vi.fn() }) }));

import { Popup } from "./Popup";
import { defaultGeneralView } from "../state/presentation";

const NOW = 1_800_000_000;

function acct(over: Partial<AccountView> = {}): AccountView {
  return {
    service: "codex",
    key: "k",
    email: "a@x.com",
    plan: "Team",
    active: false,
    saved: true,
    disabled: false,
    windows: [
      { kind: "5h", usedPercent: 12, resetsAt: NOW + 3600 },
      { kind: "weekly", usedPercent: 8, resetsAt: NOW + 86400 },
    ],
    credits: [],
    blocked: false,
    headroom: 80,
    error: null,
    updatedAt: NOW,
    ...over,
  };
}

beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class {
    observe() {}
    disconnect() {}
  });
  call.mockReset();
  call.mockResolvedValue(undefined);
  snapshot = { accounts: [], takenAt: 1 };
});
afterEach(() => {
  vi.unstubAllGlobals();
  setLang("en");
});

test("renders rows with percentages and marks the active one", () => {
  snapshot = {
    takenAt: 1,
    accounts: [acct({ key: "a", email: "a@x.com", active: true }), acct({ key: "b", email: "b@x.com" })],
  };
  render(<Popup />);
  expect(screen.getAllByText("5h")).toHaveLength(2);
  expect(screen.getAllByText("wk")).toHaveLength(2);
  expect(screen.getAllByText("12%")).toHaveLength(2);
  expect(screen.getAllByText("8%")).toHaveLength(2);
  expect(screen.getByTestId("prow-a").getAttribute("data-active")).toBe("true");
  expect(screen.getByTestId("prow-a").getAttribute("aria-current")).toBe("true");
  expect(screen.getByTestId("prow-b").getAttribute("data-active")).toBe("false");
  expect(screen.getByTestId("prow-b").getAttribute("aria-current")).toBeNull();
  expect(screen.queryByText("active")).toBeNull();
  expect(screen.getByText("b@x.com").getAttribute("title")).toBe("b@x.com");
});

test("each bar and percent take their own window severity", () => {
  snapshot = {
    takenAt: 1,
    accounts: [
      acct({
        windows: [
          { kind: "5h", usedPercent: 95, resetsAt: NOW + 3600 },
          { kind: "weekly", usedPercent: 40, resetsAt: NOW + 86400 },
        ],
      }),
    ],
  };
  render(<Popup />);
  expect(screen.getByText("95%").className).toContain("crit-t");
  expect(screen.getByText("40%").className).toContain("ok-t");
  const fills = screen.getByTestId("prow-k").querySelectorAll("[data-fill]");
  expect(fills[0].className).toBe("crit");
  expect(fills[1].className).toBe("ok");
});

test("a blocked account shows when it resets", () => {
  snapshot = {
    takenAt: 1,
    accounts: [
      acct({
        blocked: true,
        windows: [
          { kind: "5h", usedPercent: 100, resetsAt: NOW + 3600 },
          { kind: "weekly", usedPercent: 40, resetsAt: NOW + 86400 },
        ],
      }),
    ],
  };
  render(<Popup />);
  expect(screen.getByText(/^resets at \d\d:\d\d$/)).toBeTruthy();
  const fills = screen.getByTestId("prow-k").querySelectorAll("[data-fill]");
  expect(fills[0].className).toBe("crit");
  expect(fills[1].className).toBe("ok");
});

test("error rows show the error text instead of bars and keep the active marker", () => {
  snapshot = { takenAt: 1, accounts: [acct({ error: "needs login", active: true })] };
  render(<Popup />);
  expect(screen.getByText(t("ui.signInNeeded"))).toBeTruthy();
  expect(screen.queryByText("12%")).toBeNull();
  expect(screen.getByTestId("prow-k").getAttribute("aria-current")).toBe("true");
});

test("a missing Codex CLI error gets an install hint", () => {
  snapshot = { takenAt: 1, accounts: [acct({ error: "codex not found" })] };
  render(<Popup />);
  expect(screen.getByText("Codex not found - install the Codex CLI")).toBeTruthy();
});

test("an unsaved login gets a not saved chip", () => {
  snapshot = { takenAt: 1, accounts: [acct({ key: "a", saved: false }), acct({ key: "b", email: "b@x.com" })] };
  render(<Popup />);
  const chips = screen.getAllByText("not saved");
  expect(chips).toHaveLength(1);
  expect(chips[0].getAttribute("title")).toBe("This login is not saved yet - open Brimoria to save it");
});

test("clicking an inactive row locks the others across snapshots until the command settles", async () => {
  let settle: () => void = () => {};
  call.mockImplementation((cmd: string) => (cmd === "switch_account" ? new Promise<void>((r) => (settle = r)) : Promise.resolve()));
  snapshot = { takenAt: 1, accounts: [acct({ key: "a", active: true }), acct({ key: "b", email: "b@x.com" }), acct({ service: "claude", key: "c", email: "c@x.com" })] };
  const { rerender } = render(<Popup />);
  await userEvent.click(screen.getByTestId("prow-b"));
  expect(call).toHaveBeenCalledWith("switch_account", { service: "codex", key: "b" });
  await userEvent.click(screen.getByTestId("prow-c"));
  expect(call).toHaveBeenCalledTimes(1);
  snapshot = { ...snapshot, takenAt: 2 };
  rerender(<Popup />);
  expect(screen.getByTestId("prow-c").getAttribute("data-locked")).toBe("true");
  settle();
  await waitFor(() => expect(screen.getByTestId("prow-c").getAttribute("data-locked")).toBe("false"));
});

test("a failed switch shows the error, releases the lock and the next click clears it", async () => {
  call.mockImplementation((cmd: string) => (cmd === "switch_account" ? Promise.reject("codex is busy") : Promise.resolve()));
  snapshot = { takenAt: 1, accounts: [acct({ key: "a", active: true }), acct({ key: "b", email: "b@x.com" })] };
  render(<Popup />);
  await userEvent.click(screen.getByTestId("prow-b"));
  expect(await screen.findByText("Error: codex is busy")).toBeTruthy();
  await waitFor(() => expect(screen.getByTestId("prow-b").getAttribute("data-locked")).toBe("false"));
  call.mockResolvedValue(undefined);
  await userEvent.click(screen.getByTestId("prow-b"));
  await waitFor(() => expect(screen.queryByText("Error: codex is busy")).toBeNull());
});

test("clicking the active row does nothing", async () => {
  snapshot = { takenAt: 1, accounts: [acct({ key: "a", active: true })] };
  render(<Popup />);
  await userEvent.click(screen.getByTestId("prow-a"));
  expect(call).not.toHaveBeenCalled();
});

test("the popup shows restart guidance after a switch and preserves it across snapshots until dismissed", async () => {
  const { rerender } = render(<Popup />);
  expect(screen.queryByText(t("ui.popupRestart"))).toBeNull();
  await act(async () => onCodexSwitch());
  expect(screen.getByRole("status").textContent).toBe(t("ui.popupRestart"));
  snapshot = { takenAt: NOW, accounts: [acct({ active: true })] };
  rerender(<Popup />);
  expect(screen.getByRole("status").textContent).toBe(t("ui.popupRestart"));
  await userEvent.click(screen.getByRole("button", { name: t("ui.gotIt") }));
  expect(screen.queryByText(t("ui.popupRestart"))).toBeNull();
});

test("Switch to next uses the preview's next account and locks the sections until it returns", async () => {
  let settle: (value: unknown) => void = () => {};
  call.mockImplementation((cmd: string, args?: { service: string }) =>
    cmd === "preview_automation" ? Promise.resolve(args?.service === "claude" ? { decision: { action: "stay", reason: "activeUsable" }, executionChecks: [], next: { service: "claude", accountId: "n", key: "next" } } : undefined)
      : cmd === "switch_account" ? new Promise(resolve => { settle = resolve; }) : Promise.resolve(undefined));
  snapshot = { takenAt: 1, accounts: [acct({ service: "claude", key: "active", active: true, email: "act@x.com" }), acct({ service: "claude", key: "next", email: "next@x.com" }), acct()] };
  render(<Popup initial={defaultGeneralView} />);
  expect(await screen.findByText(t("ui.nextAccount", { name: "next@x.com" }))).toBeTruthy();
  const next = screen.getByRole("button", { name: `Claude Code · ${t("ui.switchTo", { name: "next@x.com" })}` });
  next.focus();
  await userEvent.keyboard("{Enter}");
  expect(call).toHaveBeenCalledWith("switch_account", { service: "claude", key: "next" });
  expect((screen.getByRole("button", { name: `Codex · ${t("ui.switchNext")}` }) as HTMLButtonElement).disabled).toBe(true);
  settle(undefined);
  await userEvent.click(screen.getByRole("button", { name: t("popup.open") }));
  expect(call).toHaveBeenCalledWith("open_main");
});

const nextPreview = { decision: { action: "stay", reason: "activeUsable" }, executionChecks: [], next: { service: "claude", accountId: "n", key: "next" } };
const nextButton = (name = "next@x.com") => screen.queryByRole("button", { name: `Claude Code \u00b7 ${t("ui.switchTo", { name })}` }) as HTMLButtonElement | null;

test("the next-account button is disabled while a refreshed preview is pending and after a rejected one", async () => {
  let pendingPreview: (value: unknown) => void = () => {};
  let mode: "ok" | "hold" | "reject" = "ok";
  call.mockImplementation((cmd: string, args?: { service: string }) => {
    if (cmd !== "preview_automation" || args?.service !== "claude") return Promise.resolve(undefined);
    return mode === "ok" ? Promise.resolve(nextPreview) : mode === "reject" ? Promise.reject("boom") : new Promise(r => { pendingPreview = r; });
  });
  snapshot = { takenAt: 1, accounts: [acct({ service: "claude", key: "active", active: true, email: "act@x.com" }), acct({ service: "claude", key: "next", email: "next@x.com" })] };
  const { rerender } = render(<Popup initial={defaultGeneralView} />);
  await waitFor(() => expect(nextButton()?.disabled).toBe(false));
  mode = "hold";
  snapshot = { ...snapshot, takenAt: 2 };
  rerender(<Popup initial={defaultGeneralView} />);
  expect(screen.getByRole("button", { name: `Claude Code \u00b7 ${t("ui.switchNext")}` })).toHaveProperty("disabled", true);
  await act(async () => pendingPreview(nextPreview));
  await waitFor(() => expect(nextButton()?.disabled).toBe(false));
  mode = "reject";
  snapshot = { ...snapshot, takenAt: 3 };
  rerender(<Popup initial={defaultGeneralView} />);
  await waitFor(() => expect(screen.getByRole("button", { name: `Claude Code \u00b7 ${t("ui.switchNext")}` })).toHaveProperty("disabled", true));
  mode = "ok";
  snapshot = { ...snapshot, takenAt: 4 };
  rerender(<Popup initial={defaultGeneralView} />);
  await waitFor(() => expect(nextButton()?.disabled).toBe(false));
  mode = "hold";
  const observation = { service: "claude" as const, settingsRevision: 0, observedAt: 4, ownership: "verified" as const, consecutiveFailures: 0 };
  snapshot = { ...snapshot, observations: [{ ...observation, generation: 2 }] };
  rerender(<Popup initial={defaultGeneralView} />);
  expect(screen.getByRole("button", { name: `Claude Code \u00b7 ${t("ui.switchNext")}` })).toHaveProperty("disabled", true);
});

test("the next-account button stays disabled when the preview target is blocked in the current row", async () => {
  call.mockImplementation((cmd: string, args?: { service: string }) => Promise.resolve(cmd === "preview_automation" && args?.service === "claude" ? nextPreview : undefined));
  snapshot = { takenAt: 1, accounts: [acct({ service: "claude", key: "active", active: true, email: "act@x.com" }), acct({ service: "claude", key: "next", email: "next@x.com", blocked: true })] };
  render(<Popup initial={defaultGeneralView} />);
  await waitFor(() => expect(call).toHaveBeenCalledWith("preview_automation", { service: "claude" }));
  expect(nextButton()).toBeNull();
});

test.each(["en", "uk", "ru"] as const)("shows exactly one dual-field sign-in status per provider in %s", locale => {
  setLang(locale);
  const provider: NonNullable<AccountView["provider"]> = { id: null, alias: null, identity: null, usage: null, health: "needs_login", request: null, refresh: null };
  snapshot = { takenAt: NOW, accounts: [acct({ key: "codex", provider, error: "needs login" }), acct({ service: "claude", key: "claude", provider, error: "needs login" })] };
  render(<Popup />);
  for (const service of ["codex", "claude"]) {
    const row = screen.getByTestId(`prow-${service}`);
    expect(row.querySelectorAll(".phealth")).toHaveLength(1);
    expect(row.querySelector(".phealth")?.textContent).toBe(t("ui.signInNeeded"));
    expect(row.textContent?.split(t("ui.signInNeeded"))).toHaveLength(2);
  }
});

test("stale quota retains its last-success context and one specific recovery status", () => {
  const provider: NonNullable<AccountView["provider"]> = { id: null, alias: null, identity: null, usage: null, health: "stale", request: null, refresh: "recovery_required" };
  snapshot = { takenAt: NOW, accounts: [
    acct({ key: "stale", provider, updatedAt: NOW - 3600 }),
    acct({ key: "unknown", service: "claude", provider: { ...provider, health: "unknown_identity", refresh: null }, error: "needs login" }),
  ] };
  render(<Popup />);
  const stale = screen.getByTestId("prow-stale");
  expect(stale.querySelector(".phealth")?.textContent).toMatch(/Backup recovery required · stale/);
  expect(stale.querySelector(".phealth")?.getAttribute("title")).toMatch(/Last successful read/);
  expect(stale.textContent).toContain("12%");
  const unknown = screen.getByTestId("prow-unknown");
  expect(unknown.querySelector(".phealth")?.textContent).toBe("Account identity unconfirmed");
  expect(unknown.textContent).not.toContain("12%");
});

test("shows measured Codex scoped quota", () => {
  const provider: NonNullable<AccountView["provider"]> = { id: null, alias: null, identity: null, health: "fresh", request: null, refresh: null,
    usage: { usage_allowed: true, windows: [{ kind: "weekly:Fable", used_percent: 67, resets_at: null, active: true }] } };
  snapshot = { takenAt: NOW, accounts: [acct({ provider })] };
  render(<Popup />);
  expect(screen.getByTitle("Fable · weekly · 67%")).toBeTruthy();
});

test("a switch error survives a new snapshot, clears on success and after 10 s", async () => {
  call.mockImplementation((cmd: string) => (cmd === "switch_account" ? Promise.reject("codex is busy") : Promise.resolve()));
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    snapshot = { takenAt: 1, accounts: [acct({ key: "a", active: true }), acct({ key: "b", email: "b@x.com" })] };
    const { rerender } = render(<Popup />);
    await userEvent.click(screen.getByTestId("prow-b"));
    expect(await screen.findByText("Error: codex is busy")).toBeTruthy();
    snapshot = { ...snapshot, takenAt: 2 };
    rerender(<Popup />);
    expect(screen.getByText("Error: codex is busy")).toBeTruthy();
    await act(() => vi.advanceTimersByTimeAsync(10_001));
    expect(screen.queryByText("Error: codex is busy")).toBeNull();
  } finally {
    vi.useRealTimers();
  }
});

test("a successful switch clears an earlier error", async () => {
  call.mockImplementationOnce(() => Promise.reject("codex is busy"));
  snapshot = { takenAt: 1, accounts: [acct({ key: "a", active: true }), acct({ key: "b", email: "b@x.com" })] };
  render(<Popup />);
  await userEvent.click(screen.getByTestId("prow-b"));
  expect(await screen.findByText("Error: codex is busy")).toBeTruthy();
  await userEvent.click(screen.getByTestId("prow-b"));
  await waitFor(() => expect(screen.queryByText("Error: codex is busy")).toBeNull());
});

test("no accounts shows the empty state with an Add account button", async () => {
  render(<Popup />);
  expect(screen.getByText("No accounts yet")).toBeTruthy();
  expect(screen.getByText("Add a Codex or Claude Code account to start tracking limits.")).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Add account" }));
  expect(call).toHaveBeenCalledWith("open_main");
});

test("the tray keeps the active and best candidate and lets the user reach the remaining accounts", async () => {
  snapshot = { takenAt: NOW, accounts: [acct({ key: "a", active: true }), acct({ key: "b", headroom: 70 }),
    acct({ key: "c", headroom: 90 }), acct({ key: "d", blocked: true })] };
  render(<Popup />);
  expect(screen.getByTestId("prow-a")).toBeTruthy();
  expect(screen.getByTestId("prow-c")).toBeTruthy();
  expect(screen.queryByTestId("prow-b")).toBeNull();
  expect(screen.queryByRole("checkbox")).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "+2 more" }));
  expect(call).toHaveBeenCalledWith("open_main");
});

test("renders in Ukrainian", () => {
  setLang("uk");
  snapshot = { takenAt: 1, accounts: [acct({ saved: false })] };
  render(<Popup />);
  expect(screen.getByText("не збережено")).toBeTruthy();
  expect(screen.getByText("Відкрити Brimoria")).toBeTruthy();
});

test("renders in Russian", () => {
  setLang("ru");
  snapshot = { takenAt: 1, accounts: [] };
  render(<Popup />);
  expect(screen.getByText("Аккаунтов пока нет")).toBeTruthy();
  expect(screen.getByText(/Добавьте аккаунт Codex или Claude Code/)).toBeTruthy();
});

test("Switch to next is disabled without a next account", async () => {
  snapshot = { takenAt: 1, accounts: [acct({ active: true })] };
  render(<Popup initial={defaultGeneralView} />);
  expect((screen.getByRole("button", { name: `Codex · ${t("ui.switchNext")}` }) as HTMLButtonElement).disabled).toBe(true);
});
