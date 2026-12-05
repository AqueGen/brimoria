import { createEvent, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { setLang, t } from "../i18n";
import type { AccountView } from "../state/types";
import type { OrderController } from "../state/accountOrder";

const call = vi.fn();
vi.mock("../state/tauri", () => ({ call: (...a: unknown[]) => call(...a) }));

import { AccountTable } from "./AccountTable";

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

function hhmm(sec: number) {
  const d = new Date(sec * 1000);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function renderTable(accounts: AccountView[], onError = vi.fn()) {
  render(<AccountTable accounts={accounts} takenAt={NOW} onError={onError} onSignIn={signIn} />);
  return onError;
}

const signIn = vi.fn();

test("Claude reset windows use effective measurements after a passed reset", () => {
  renderTable([acct({service:"claude",windows:[{kind:"5h",usedPercent:0,resetsAt:NOW-1}],provider:{id:null,alias:null,identity:null,health:"fresh",request:null,refresh:null,usage:{usage_allowed:null,windows:[{kind:"5h",used_percent:100,resets_at:NOW-1,active:true},{kind:"weekly:Fable",used_percent:100,resets_at:NOW-1,active:true}]}}})]);
  expect(screen.getAllByText("0%").length).toBeGreaterThan(0);
  expect(screen.queryByText("100%")).toBeNull();
  expect(screen.getByText("Fable · weekly").closest(".model-value")?.textContent).toContain("0%");
});

test("Claude unknown and scoped usage stay visible and actions use its immutable key", async () => {
  renderTable([acct({ service: "claude", key: "claude-id", windows: [], provider: {
    id: "immutable-id", alias: "Research", identity: null, health: "stale", request: null, refresh: "busy",
    usage: { usage_allowed: null, windows: [
      { kind: "5h", used_percent: null, resets_at: null, active: null },
      { kind: "weekly:Fable", used_percent: 95, resets_at: null, active: true },
    ] },
  } })]);
  expect(screen.getByText("Research")).toBeTruthy();
  expect(screen.getByText(/Fable/)).toBeTruthy();
  expect(screen.getAllByText(t("ui.noData")).length).toBeGreaterThan(0);
  await userEvent.click(screen.getByText("Research"));
  expect(call).toHaveBeenCalledWith("switch_account", { service: "claude", key: "claude-id" });
});

test("a Claude model window with is_active false still shows its measurement", () => {
  renderTable([acct({ service: "claude", key: "c", windows: [], provider: {
    id: null, alias: null, identity: null, health: "fresh", request: null, refresh: null,
    usage: { usage_allowed: null, windows: [{ kind: "weekly:Fable", used_percent: 12, resets_at: null, active: false }] },
  } })]);
  expect(screen.getByText("12%")).toBeTruthy();
});

test("clicking the account name switches; details open only from the row menu", async () => {
  const onDetails = vi.fn();
  render(<AccountTable accounts={[acct({ key: "b@x.com", email: "b@x.com" })]} takenAt={NOW} onError={vi.fn()} onSignIn={signIn} onDetails={onDetails} />);
  await userEvent.click(screen.getByText("b@x.com"));
  expect(call).toHaveBeenCalledWith("switch_account", { service: "codex", key: "b@x.com" });
  expect(onDetails).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: t("row.actions") }));
  await userEvent.click(screen.getByRole("menuitem", { name: t("details.title") }));
  expect(onDetails).toHaveBeenCalledTimes(1);
});

beforeEach(() => {
  signIn.mockReset();
  call.mockReset();
  call.mockResolvedValue(undefined);
});

test("marks the active row", () => {
  renderTable([acct({ key: "a", email: "a@x.com", active: true }), acct({ key: "b", email: "b@x.com" })]);
  expect(screen.getByTestId("row-a").getAttribute("data-active")).toBe("true");
  expect(screen.getByTestId("row-b").getAttribute("data-active")).toBe("false");
  expect(screen.getByText("Active")).toBeTruthy();
});

test("blocked account shows back time from the window at limit", () => {
  const reset = NOW + 5400;
  renderTable([
    acct({
      key: "b",
      blocked: true,
      windows: [
        { kind: "5h", usedPercent: 100, resetsAt: reset },
        { kind: "weekly", usedPercent: 40, resetsAt: NOW + 99999 },
      ],
    }),
  ]);
  expect(screen.getByText(t("ui.blockedBack", { time: hhmm(reset) }))).toBeTruthy();
});

test("blocked account without a window at limit falls back to weekly", () => {
  const reset = NOW + 7200;
  renderTable([
    acct({
      blocked: true,
      windows: [
        { kind: "5h", usedPercent: 10, resetsAt: NOW + 100 },
        { kind: "weekly", usedPercent: 50, resetsAt: reset },
      ],
    }),
  ]);
  expect(screen.getByText(t("ui.blockedBack", { time: hhmm(reset) }))).toBeTruthy();
});

test("error replaces bars and needs login offers Sign in", async () => {
  renderTable([acct({ error: "needs login", updatedAt: 0 })]);
  expect(screen.getByText(t("ui.signInNeeded"))).toBeTruthy();
  expect(screen.queryByText("12%")).toBeNull();
  expect(screen.getByTestId("row-k").getAttribute("data-severity")).toBe("crit");
  await userEvent.click(screen.getByRole("button", { name: "Sign in" }));
  expect(signIn).toHaveBeenCalledTimes(1);
  expect(call).not.toHaveBeenCalled();
});

test("other errors show only the text", () => {
  renderTable([acct({ error: "codex not found" })]);
  const message = "Codex not found - install the Codex CLI";
  expect(screen.getByText(message).getAttribute("title")).toBe(message);
  expect((screen.getByRole("button", { name: "Switch" }) as HTMLButtonElement).disabled).toBe(true);
  expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull();
});

test("dot severity follows the worst window, grey when disabled or healthy but inactive", () => {
  const w = (p: number) => [
    { kind: "5h", usedPercent: 10, resetsAt: NOW + 10 },
    { kind: "weekly", usedPercent: p, resetsAt: NOW + 10 },
  ];
  renderTable([
    acct({ key: "o", windows: w(20), active: true }),
    acct({ key: "i", windows: w(20) }),
    acct({ key: "w", windows: w(75) }),
    acct({ key: "c", windows: w(95) }),
    acct({ key: "d", windows: w(20), disabled: true }),
  ]);
  const sev = (k: string) => screen.getByTestId(`row-${k}`).getAttribute("data-severity");
  expect([sev("o"), sev("i"), sev("w"), sev("c"), sev("d")]).toEqual(["ok", "idle", "warn", "crit", "idle"]);
});

test("a disabled active account still shows its real load", () => {
  const windows = [
    { kind: "5h", usedPercent: 10, resetsAt: NOW + 10 },
    { kind: "weekly", usedPercent: 75, resetsAt: NOW + 10 },
  ];
  renderTable([acct({ key: "d", windows, disabled: true, active: true })]);
  expect(screen.getByTestId("row-d").getAttribute("data-severity")).toBe("warn");
});

test("blocked row does not repeat the back time in the 5h column", () => {
  const reset = NOW + 5400;
  renderTable([
    acct({
      blocked: true,
      windows: [
        { kind: "5h", usedPercent: 100, resetsAt: reset },
        { kind: "weekly", usedPercent: 40, resetsAt: NOW + 99999 },
      ],
    }),
  ]);
  expect(screen.queryByTitle(`resets ${hhmm(reset)}`)).toBeNull();
});

test("5h column labels the reset time in the cell", () => {
  renderTable([acct()]);
  const el = screen.getByText("resets in 1 h");
  expect(el.getAttribute("title")).toBe("resets in 1 h");
});

test("blocked account's 78% weekly window is warn, not crit", () => {
  renderTable([
    acct({
      blocked: true,
      windows: [
        { kind: "5h", usedPercent: 100, resetsAt: NOW + 5400 },
        { kind: "weekly", usedPercent: 78, resetsAt: NOW + 99999 },
      ],
    }),
  ]);
  const pct = screen.getByText("78%");
  expect(pct.className).toContain("warn-t");
  expect(pct.className).not.toContain("crit-t");
});

test("equal-content re-render keeps the switch lock", async () => {
  call.mockReturnValue(new Promise(() => {}));
  const list = () => [
    acct({ key: "a", active: true }),
    acct({ key: "b", email: "b@x.com" }),
    acct({ key: "c", email: "c@x.com" }),
  ];
  const { rerender } = render(<AccountTable accounts={list()} takenAt={NOW} onError={vi.fn()} onSignIn={signIn} />);
  await userEvent.click(screen.getByText("b@x.com"));
  rerender(<AccountTable accounts={list()} takenAt={NOW} onError={vi.fn()} onSignIn={signIn} />);
  await userEvent.click(screen.getByText("c@x.com"));
  expect(call).toHaveBeenCalledTimes(1);
});

test("a new snapshot keeps the switch lock until the operation settles", async () => {
  call.mockReturnValue(new Promise(() => {}));
  const list = () => [acct({ key: "a", active: true }), acct({ key: "b", email: "b@x.com" })];
  const { rerender } = render(<AccountTable accounts={list()} takenAt={NOW} onError={vi.fn()} onSignIn={signIn} />);
  await userEvent.click(screen.getByText("b@x.com"));
  rerender(<AccountTable accounts={list()} takenAt={NOW + 5} onError={vi.fn()} onSignIn={signIn} />);
  expect(screen.getByTestId("row-b").getAttribute("data-pending")).toBe("true");
});

test("unsaved live account shows label and Save button", async () => {
  renderTable([acct({ active: true, saved: false })]);
  const save = screen.getByRole("button", { name: "Save" });
  expect(save.getAttribute("title")).toBe("not saved");
  await userEvent.click(save);
  expect(call).toHaveBeenCalledWith("save_active", { service: "codex" });
});

test("unsaved active row has no Remove or Disable, saved row keeps them", async () => {
  renderTable([acct({ key: "u", email: "u@x.com", active: true, saved: false }), acct({ key: "s", email: "s@x.com" })]);
  const unsaved = screen.getByTestId("row-u");
  expect(unsaved.querySelector(".more")).toBeNull();
  await userEvent.pointer({ keys: "[MouseRight]", target: unsaved.querySelector(".row")! });
  expect(screen.queryByText("Remove")).toBeNull();
  expect(screen.queryByText("Disable")).toBeNull();
  await userEvent.click(screen.getByTestId("row-s").querySelector(".more")!);
  expect(screen.getByText("Remove")).toBeTruthy();
  expect(screen.getByText("Disable")).toBeTruthy();
});

test("clicking an inactive row switches to it", async () => {
  renderTable([acct({ key: "a", active: true }), acct({ key: "b", email: "b@x.com" })]);
  await userEvent.click(screen.getByText("b@x.com"));
  expect(call).toHaveBeenCalledWith("switch_account", { service: "codex", key: "b" });
});

test("clicking the active row does nothing", async () => {
  renderTable([acct({ key: "a", email: "a@x.com", active: true })]);
  await userEvent.click(screen.getByText("a@x.com"));
  expect(call).not.toHaveBeenCalled();
});

test("disabled row is not switchable and is labelled", async () => {
  renderTable([acct({ key: "d", email: "d@x.com", disabled: true })]);
  expect(screen.getByText("disabled")).toBeTruthy();
  await userEvent.click(screen.getByText("d@x.com"));
  expect(call).not.toHaveBeenCalled();
});

test("second click during a pending switch does nothing", async () => {
  call.mockReturnValue(new Promise(() => {}));
  renderTable([
    acct({ key: "a", active: true }),
    acct({ key: "b", email: "b@x.com" }),
    acct({ key: "c", email: "c@x.com" }),
  ]);
  await userEvent.click(screen.getByText("b@x.com"));
  await userEvent.click(screen.getByText("c@x.com"));
  await userEvent.click(screen.getByText("b@x.com"));
  expect(call).toHaveBeenCalledTimes(1);
  expect(screen.getByTestId("row-b").getAttribute("data-pending")).toBe("true");
});

test("failed switch reports the error and unlocks rows", async () => {
  call.mockRejectedValueOnce("boom");
  const onError = renderTable([acct({ key: "a", active: true }), acct({ key: "b", email: "b@x.com" })]);
  await userEvent.click(screen.getByText("b@x.com"));
  expect(onError).toHaveBeenCalledWith("boom");
  await userEvent.click(screen.getByText("b@x.com"));
  expect(call).toHaveBeenCalledTimes(2);
});

test("remove needs an inline confirm", async () => {
  renderTable([acct({ key: "b", email: "b@x.com" })]);
  await userEvent.click(screen.getByRole("button", { name: "Account actions" }));
  await userEvent.click(screen.getByRole("menuitem", { name: "Remove" }));
  expect(call).not.toHaveBeenCalled();
  expect(screen.getByText(/Remove b@x.com\?/)).toBeTruthy();
  await userEvent.click(screen.getByRole("menuitem", { name: "Confirm" }));
  expect(call).toHaveBeenCalledWith("remove_account", { service: "codex", key: "b" });
});

test("remove confirm can be cancelled", async () => {
  renderTable([acct({ key: "b" })]);
  await userEvent.click(screen.getByRole("button", { name: "Account actions" }));
  await userEvent.click(screen.getByRole("menuitem", { name: "Remove" }));
  await userEvent.click(screen.getByRole("menuitem", { name: "Cancel" }));
  expect(call).not.toHaveBeenCalled();
});

test("disable calls set_disabled", async () => {
  renderTable([acct({ key: "b" })]);
  await userEvent.click(screen.getByRole("button", { name: "Account actions" }));
  await userEvent.click(screen.getByRole("menuitem", { name: "Disable" }));
  expect(call).toHaveBeenCalledWith("set_disabled", { service: "codex", key: "b", on: true });
});

test("resets line shows count and soonest expiry", () => {
  const soon = new Date(2028, 0, 5).getTime() / 1000;
  const late = new Date(2028, 2, 9).getTime() / 1000;
  const credit = (id: string, expiresAt: number | null) => ({
    id,
    kind: "reset",
    grantedAt: null,
    expiresAt,
    status: "available",
  });
  renderTable([acct({ credits: [credit("1", late), credit("2", soon), credit("expired", NOW - 1)] })]);
  expect(screen.getByText("2 resets")).toBeTruthy();
  expect(screen.getByText("until 5 Jan")).toBeTruthy();
});

test("resets line is singular for one credit", () => {
  const soon = new Date(2028, 0, 5).getTime() / 1000;
  renderTable([
    acct({ credits: [{ id: "1", kind: "reset", grantedAt: null, expiresAt: soon, status: "available" }] }),
  ]);
  expect(screen.getByText("1 reset")).toBeTruthy();
  expect(screen.getByText("until 5 Jan")).toBeTruthy();
});

test("no resets line without credits", () => {
  renderTable([acct()]);
  expect(screen.queryByText(/available/)).toBeNull();
});

test("stale data shows a stale chip with the time", () => {
  const updated = NOW - 600;
  renderTable([acct({ updatedAt: updated })]);
  expect(screen.getByText(`stale - ${hhmm(updated)}`)).toBeTruthy();
  expect(screen.getByTestId("row-k").getAttribute("data-stale")).toBe("true");
});

test("fresh data has no stale chip", () => {
  renderTable([acct({ updatedAt: NOW - 60 })]);
  expect(screen.queryByText(/stale/)).toBeNull();
});

test("a row never updated (updatedAt 0) is not stale", () => {
  renderTable([acct({ updatedAt: 0, disabled: true })]);
  expect(screen.queryByText(/stale/)).toBeNull();
});

test("renders in Ukrainian", () => {
  setLang("uk");
  renderTable([acct({ active: true }), acct({ key: "b", email: "b@x.com", credits: [1, 2].map((n) => ({ id: String(n), kind: "reset", grantedAt: null, expiresAt: null, status: "available" })) })]);
  expect(screen.getByText("Активний")).toBeTruthy();
  expect(screen.getByText(t("ui.weekly"))).toBeTruthy();
  expect(screen.getByText("2 скидання")).toBeTruthy();
});

test("Codex shows scoped limits and the available credit count from the provider", () => {
  renderTable([acct({
    provider: {
      id: null, alias: null, identity: null, health: "fresh", refresh: null, request: null, availableCreditCount: 3,
      usage: { usage_allowed: true, windows: [{ kind: "weekly:Fable", used_percent: 67, resets_at: null, active: true }] },
    },
    credits: [{ id: "credit-one", kind: "codexRateLimits", grantedAt: null, expiresAt: NOW + 86400, status: "available" }],
  })]);
  expect(screen.getByText("Fable · weekly").closest(".model-value")?.textContent).toContain("67%");
  expect(screen.getByText("3 resets")).toBeTruthy();
});

test("a policy block shows each measured reset without predicting when the account is usable", () => {
  renderTable([acct({
    blocked: true,
    windows: [
      { kind: "5h", usedPercent: 55, resetsAt: NOW + 3600 },
      { kind: "weekly", usedPercent: 10, resetsAt: NOW + 86400 },
    ],
    provider: { id: null, alias: null, identity: null, health: "fresh", refresh: null, request: null, usage: null, quotaState: "blocked" },
  })]);
  expect(screen.getByText(t("row.quotaBlocked"))).toBeTruthy();
  expect(screen.queryByText(/back /)).toBeNull();
  expect(screen.getByText("resets in 1 h")).toBeTruthy();
});

test("renders in Russian", () => {
  setLang("ru");
  renderTable([acct({ error: "needs login" })]);
  expect(screen.getByText("Нужен вход")).toBeTruthy();
  expect(screen.getByText("Войти")).toBeTruthy();
});

function orderedRows() {
  const prov = (id: string) => ({ id, alias: null, identity: null, health: "fresh" as const, request: null, refresh: null, usage: null });
  const accounts = ["A", "B", "C"].map(n => acct({ key: n, email: `${n}@x.com`, provider: prov(n) }));
  const update = vi.fn().mockResolvedValue(undefined);
  const onError = vi.fn();
  const order = { view: { revision: 1, providers: ["codex", "claude"], codex: {}, claude: {}, issue: null }, update };
  render(<AccountTable accounts={accounts} takenAt={NOW} onError={onError} onSignIn={signIn} order={order as never} />);
  return { update, onError, handle: (n: string) => screen.getByRole("button", { name: `Move ${n}@x.com` }) };
}

test("dropping on the bottom half of a row moves the dragged account after it", () => {
  const { update, handle } = orderedRows();
  const rowA = screen.getByTestId("row-A");
  rowA.getBoundingClientRect = () => ({ top: 0, height: 100 }) as DOMRect;
  fireEvent.dragStart(handle("B"), { dataTransfer: { setData: vi.fn() } });
  for (const make of [createEvent.dragOver, createEvent.drop]) {
    const event = make(rowA);
    Object.defineProperty(event, "clientY", { value: 80 });
    fireEvent(rowA, event);
  }
  expect(update).toHaveBeenCalledWith({ op: "move", service: "codex", id: "B", anchor: "A", after: true });
});

test("Alt+ArrowUp on a handle moves the account before the row above", () => {
  const { update, handle } = orderedRows();
  fireEvent.keyDown(handle("B"), { key: "ArrowUp", altKey: true });
  expect(update).toHaveBeenCalledWith({ op: "move", service: "codex", id: "B", anchor: "A", after: false });
  update.mockClear();
  fireEvent.keyDown(handle("A"), { key: "ArrowUp", altKey: true });
  expect(update).not.toHaveBeenCalled();
});

test("clicking the handle does not switch and the row menu has no ordering controls", async () => {
  const { handle } = orderedRows();
  await userEvent.click(handle("B"));
  expect(call).not.toHaveBeenCalledWith("switch_account", expect.anything());
  await userEvent.click(screen.getAllByRole("button", { name: t("row.actions") })[0]);
  expect(screen.queryByText("Move before")).toBeNull();
});

test("rows have no drag handle while reordering is paused", () => {
  const update = vi.fn();
  const order = { view: { revision: 1, providers: ["codex", "claude"], codex: { "1": "id-a" }, claude: {}, issue: null }, update } as unknown as OrderController;
  render(<AccountTable accounts={[acct({ key: "a@x.com", email: "a@x.com", provider: { id: "id-a", alias: null, identity: null, health: "fresh", request: null, refresh: null } as AccountView["provider"] })]} takenAt={NOW} onError={vi.fn()} onSignIn={signIn} order={order} reorderable={false} />);
  expect(screen.queryByRole("button", { name: t("order.moveAccount", { account: "a@x.com" }) })).toBeNull();
});

test("the active row shows the badge once and no in-use label", () => {
  renderTable([acct({ active: true })]);
  expect(screen.getAllByText("Active")).toHaveLength(1);
  expect(screen.queryByText(t("ui.inUse"))).toBeNull();
});

const limited = (over: Partial<AccountView> = {}, retry: number | null = NOW + 1800) => acct({
  service: "claude", updatedAt: NOW - 3600, windows: [],
  provider: { id: "i", alias: null, identity: null, health: "stale", refresh: null, usage: null,
    request: { operation: "usage", source: "oauth_usage", timestamp: NOW, outcome: "rate_limited", status: 429, last_success: null, retry_at: retry } },
  ...over,
});

test("rate-limited account without values stays quiet and explains the retry in the tooltip", () => {
  renderTable([limited()]);
  const row = screen.getByTestId("row-k");
  const cell = row.querySelector(".ledger-missing")!;
  expect(cell.textContent).toBe("No data yet");
  expect(cell.getAttribute("title")).toContain(hhmm(NOW + 1800));
  expect(row.querySelector(".crit-t, .warn-t, .stale-chip")).toBeNull();
  expect(row.getAttribute("data-severity")).not.toBe("warn");
});

test("rate-limited account without 5h and weekly values still shows a measured model window", () => {
  const base = limited().provider!;
  renderTable([limited({ provider: { ...base, usage: { windows: [{ kind: "weekly:Fable", used_percent: 42, active: true, resets_at: NOW + 7200 }] } } as unknown as AccountView["provider"] })]);
  const row = screen.getByTestId("row-k");
  expect(row.getAttribute("data-limited-only")).toBe("true");
  expect(row.querySelector(".ledger-missing")!.textContent).toBe("No data yet");
  expect(row.querySelector(".ledger-model")!.textContent).toContain("42%");
});

test("rate-limited account keeps its last values and its active badge with no extra note", () => {
  renderTable([limited({ active: true, saved: true, error: "stale", windows: [{ kind: "5h", usedPercent: 34, resetsAt: NOW + 3600 }] })]);
  expect(screen.getByTestId("row-k").getAttribute("data-severity")).toBe("ok");
  const row = screen.getByTestId("row-k");
  expect(row.textContent).toContain("34%");
  expect(row.textContent).toContain("Active");
  expect(row.querySelector(".stale-chip, .crit-t")).toBeNull();
});

test("row menu is a floating menu: arrows move, Escape closes and returns focus", async () => {
  renderTable([acct({ key: "b", email: "b@x.com" })]);
  const button = screen.getByRole("button", { name: "Account actions" });
  await userEvent.click(button);
  expect(screen.getByRole("menu")).toBeTruthy();
  const items = screen.getAllByRole("menuitem");
  expect(items.map(i => i.textContent)).toEqual(["Account details", "Disable", "Remove"]);
  expect(screen.getByRole("separator")).toBeTruthy();
  expect(document.activeElement).toBe(items[0]);
  await userEvent.keyboard("{ArrowDown}");
  expect(document.activeElement).toBe(items[1]);
  await userEvent.keyboard("{ArrowUp}{ArrowUp}");
  expect(document.activeElement).toBe(items[2]);
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(document.activeElement).toBe(button);
});

test("an outside click closes the row menu", async () => {
  renderTable([acct({ key: "b", email: "b@x.com" })]);
  await userEvent.click(screen.getByRole("button", { name: "Account actions" }));
  await userEvent.click(document.body);
  expect(screen.queryByRole("menu")).toBeNull();
});

test("the model column is hidden when no account has model limits", () => {
  renderTable([acct()]);
  expect(document.querySelector(".table")?.getAttribute("data-models")).toBe("false");
});

test("a measured model row shows the model column even without the active flag", () => {
  renderTable([acct({service:"claude",windows:[],provider:{id:null,alias:null,identity:null,health:"fresh",request:null,refresh:null,usage:{usage_allowed:null,windows:[{kind:"weekly:Fable",used_percent:40,resets_at:NOW+3600,active:null}]}}})]);
  expect(document.querySelector(".table")?.getAttribute("data-models")).toBe("true");
});
