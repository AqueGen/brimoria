import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, test, vi } from "vitest";
import { setLang } from "../i18n";
import { fixtureSnapshot } from "../dev/fixtures";
import { effectiveAccounts, defaultGeneral } from "../state/presentation";
import type { AccountView } from "../state/types";
import { AccountHistory, axisLabel, groupSameMinute, historyTime, switchSummary, SwitchJournal } from "./AccountHistory";

const { call } = vi.hoisted(() => ({ call: vi.fn() }));
vi.mock("../state/tauri", () => ({ call, devState: () => null }));
afterEach(() => setLang("en"));

test("journal uses masked labels, neutral endpoints and a stable pagination cursor", async () => {
  const accounts = effectiveAccounts(fixtureSnapshot("automation").accounts, { ...defaultGeneral, maskIdentities: true });
  const saved = accounts.find(account => account.service === "codex" && account.provider?.id)!;
  const at = 1_793_513_600;
  const next = { at, id: "pagination-fixture" };
  call.mockResolvedValueOnce([at, { records: [{
    at, id: "entry", service: "codex", account: saved.provider!.id, target: "removed", reason: "external",
  }], next }]).mockResolvedValueOnce([at, { records: [], next: null }]);
  render(<SwitchJournal accounts={accounts} services={["codex"]} />);
  expect(await screen.findByText(`From ${saved.email} to Unavailable account`)).toBeTruthy();
  expect(screen.queryByText(/example\.test/)).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Load earlier switches" }));
  expect(call).toHaveBeenLastCalledWith("get_switch_journal", { cursor: next, until: at });
});

test("localized details distinguish the repeated hour at daylight saving time fallback", () => {
  const first = Date.parse("2026-10-25T00:30:00Z") / 1000;
  const second = Date.parse("2026-10-25T01:30:00Z") / 1000;
  for (const language of ["en", "uk", "ru"] as const) {
    setLang(language);
    const early = historyTime(first, "Europe/Kyiv");
    const late = historyTime(second, "Europe/Kyiv");
    expect(early).toContain("03:30");
    expect(late).toContain("03:30");
    expect(early).not.toEqual(late);
  }
});

const T = 1_800_000_000;
const window5h = { band: "fiveHour", scope: null };
const history = (used: number[]) => ({
  Ok: {
    from: T - 86400, until: T, window: window5h, windows: [window5h, { band: "weekly", scope: null }],
    details: used.map((value, i) => ({ at: T - 3000 + i * 1000, kind: "point", used: value, cycle: 0 })),
    latest: used.length ? [T, used[used.length - 1]] : null,
    forecast: { status: "uncertain" }, switchThreshold: 90, partial: false,
  },
});
const peer = (id: string, alias: string) => ({ service: "codex", saved: true, email: `${alias}@x.test`, provider: { id, alias } }) as unknown as AccountView;
const peers = [peer("a", "Alpha"), peer("b", "Beta"), peer("c", "Gamma")];

function setup(records: unknown[] = []) {
  call.mockReset();
  call.mockImplementation(async (cmd: string) => {
    if (cmd === "get_switch_journal") return [T, { records, next: null }];
    if (cmd === "get_accounts_history") return [["a", history([10, 20, 30])], ["b", history([5, 6, 7])], ["c", history([])]];
    throw new Error(cmd);
  });
  return render(<AccountHistory account={peers[0]} accounts={peers} takenAt={T} showForecast />);
}

test("all accounts are on by default, one line per account with data, and no-data chip", async () => {
  const { container } = setup();
  expect(await screen.findByRole("button", { name: /Gamma/ })).toBeTruthy();
  await waitFor(() => expect(container.querySelectorAll("path.chart-usage[data-series]").length).toBe(2));
  expect(screen.getByRole("button", { name: "All" }).getAttribute("aria-pressed")).toBe("true");
  for (const name of [/Alpha/, /Beta/, /Gamma/]) expect(screen.getByRole("button", { name }).getAttribute("aria-pressed")).toBe("true");
  expect(screen.getByRole("button", { name: /Gamma/ }).textContent).toContain("no data");
  expect(screen.getByRole("button", { name: /Alpha/ }).textContent).not.toContain("no data");
  expect(screen.queryByRole("button", { name: "Forecast" })).toBeNull();
  expect(call.mock.calls.filter(([cmd]) => cmd === "get_accounts_history").length).toBe(1);
});

test("one chip gives the single chart with the forecast toggle and without another request", async () => {
  const { container } = setup();
  await screen.findByRole("button", { name: /Gamma/ });
  await userEvent.click(screen.getByRole("button", { name: /Beta/ }));
  await userEvent.click(screen.getByRole("button", { name: /Gamma/ }));
  expect(await screen.findByRole("button", { name: "Forecast" })).toBeTruthy();
  expect(container.querySelectorAll("path.chart-usage[data-series]").length).toBe(0);
  expect(container.querySelectorAll("path.chart-usage").length).toBe(1);
  expect(call.mock.calls.filter(([cmd]) => cmd === "get_accounts_history").length).toBe(1);
  expect(call.mock.calls.some(([cmd]) => cmd === "get_account_history")).toBe(false);
});

test("active band follows switch records and tooltip names the active account", async () => {
  const { container } = setup([{ at: T - 1500, id: "s", service: "codex", account: "a", target: "b", reason: "automatic" }]);
  await waitFor(() => expect(container.querySelectorAll(".history-band span").length).toBe(2));
  expect([...container.querySelectorAll(".history-band span")].map(span => span.getAttribute("data-series"))).toEqual(["0", "1"]);
  const canvas = screen.getByRole("group", { name: "Usage history" });
  canvas.focus();
  await userEvent.keyboard("{End}");
  const tip = await screen.findByText("Active: Beta");
  expect(tip.parentElement?.textContent).toContain("Alpha: 30%");
});

test("the predecessor is found behind a page of the other provider's switches", async () => {
  call.mockReset();
  const claude = Array.from({ length: 20 }, (_, i) => ({ at: T - 200_000 - i, id: `c${i}`, service: "claude", account: null, target: null, reason: "automatic" }));
  call.mockImplementation(async (cmd: string, args: { cursor: unknown }) => {
    if (cmd === "get_switch_journal") return args.cursor
      ? [T, { records: [{ at: T - 300_000, id: "s", service: "codex", account: "a", target: "b", reason: "automatic" }], next: null }]
      : [T, { records: claude, next: { at: T - 200_019, id: "c19" } }];
    if (cmd === "get_accounts_history") return [["a", history([10, 20, 30])], ["b", history([5, 6, 7])], ["c", history([])]];
    throw new Error(cmd);
  });
  const { container } = render(<AccountHistory account={peers[0]} accounts={peers} takenAt={T} showForecast />);
  await waitFor(() => expect(container.querySelector(".history-band span")?.getAttribute("data-series")).toBe("1"));
});

test("a switch before the range sets the account active at the range start", async () => {
  const { container } = setup([{ at: T - 200_000, id: "s", service: "codex", account: "a", target: "b", reason: "automatic" }]);
  await waitFor(() => expect(container.querySelectorAll(".history-band span").length).toBe(1));
  expect(container.querySelector(".history-band span")?.getAttribute("data-series")).toBe("1");
});

test("time axis shows times for 24 h, weekday and date for 7 days, date for 30 days", () => {
  const at = Date.parse("2026-12-02T12:00:00Z") / 1000;
  expect(axisLabel(at, "day")).toMatch(/^\d{2}:\d{2}$/);
  expect(axisLabel(at, "week")).toMatch(/^\p{L}+, 2 Dec$/u);
  expect(axisLabel(at, "month")).toBe("2 Dec");
  setLang("ru");
  expect(axisLabel(at, "month")).toMatch(/^2 дек/);
  expect(axisLabel(at, "week")).toMatch(/^\p{L}+, 2 дек/u);
});

test("journal speaks plain words and groups same-minute back and forth", async () => {
  const accounts = effectiveAccounts(fixtureSnapshot("automation").accounts, defaultGeneral);
  const [a, b] = accounts.filter(account => account.service === "codex" && account.saved && account.provider?.id);
  const at = 1_793_513_640;
  const rec = (id: string, offset: number, from: string, to: string, reason: string) =>
    ({ at: at + offset, id, service: "codex", account: from, target: to, reason }) as never;
  call.mockResolvedValueOnce([at, { records: [
    rec("3", 20, b.provider!.id!, a.provider!.id!, "named"),
    rec("2", 10, a.provider!.id!, b.provider!.id!, "named"),
    rec("1", 0, b.provider!.id!, a.provider!.id!, "named"),
    rec("0", -300, a.provider!.id!, b.provider!.id!, "external"),
  ], next: null }]);
  render(<SwitchJournal accounts={accounts} services={["codex"]} />);
  expect(await screen.findByText(/3× within a minute/)).toBeTruthy();
  expect(screen.getAllByText("You chose the account")).toHaveLength(1);
  expect(screen.getByText("Account changed outside Brimoria")).toBeTruthy();
  expect(groupSameMinute([rec("x", 0, "a", "b", "named")]).map(entry => entry.count)).toEqual([1]);
});

test("only consecutive reversals between the same two known accounts with one reason are grouped", () => {
  const at = 1_793_513_640;
  const rec = (offset: number, from: string | null, to: string | null, reason = "named") =>
    ({ at: at + offset, id: String(offset), service: "codex", account: from, target: to, reason }) as never;
  expect(groupSameMinute([rec(20, "b", "a"), rec(10, "a", "b")]).map(e => e.count)).toEqual([2]);
  expect(groupSameMinute([rec(20, "c", "b"), rec(10, "b", "a")]).map(e => e.count)).toEqual([1, 1]);
  expect(groupSameMinute([rec(20, "b", "a", "external"), rec(10, "a", "b")]).map(e => e.count)).toEqual([1, 1]);
  expect(groupSameMinute([rec(20, null, "a"), rec(10, "a", null)]).map(e => e.count)).toEqual([1, 1]);
});

test("switch summary appends the limit and rounded percent that triggered it", () => {
  const record = { at: 1, id: "a", service: "claude", account: null, target: null, reason: "automatic" } as never;
  const plain = switchSummary(record, []);
  const withTrigger = switchSummary({ ...(record as object), trigger: { window: "5h", used: 91.4, threshold: 90 } } as never, []);
  expect(withTrigger).toBe(`${plain} · 5‑hour limit 91%`);
  expect(plain).not.toContain("%");
});

test("switch summary hides a model window label when identities are masked", () => {
  const raw = fixtureSnapshot("automation").accounts;
  const record = { at: 1, id: "a", service: "claude", account: null, target: null, reason: "automatic", trigger: { window: "weekly:Private Model", used: 91.4, threshold: 90 } } as never;
  expect(switchSummary(record, effectiveAccounts(raw, defaultGeneral))).toMatch(/Private.Model/);
  const masked = switchSummary(record, effectiveAccounts(raw, { ...defaultGeneral, maskIdentities: true }));
  expect(masked).not.toMatch(/Private/);
  expect(masked).toContain("91%");
  expect(switchSummary(record, [])).not.toMatch(/Private/);
});

test("a switch with a trigger keeps its own row in a same-minute reversal", () => {
  const at = 1_793_513_640;
  const rec = (offset: number, from: string, to: string, trigger?: object) =>
    ({ at: at + offset, id: String(offset), service: "claude", account: from, target: to, reason: "automatic", trigger }) as never;
  const trigger = { window: "5h", used: 91.4, threshold: 90 };
  expect(groupSameMinute([rec(20, "b", "a"), rec(10, "a", "b", trigger)]).map(e => e.count)).toEqual([1, 1]);
  expect(groupSameMinute([rec(20, "b", "a", trigger), rec(10, "a", "b")]).map(e => e.count)).toEqual([1, 1]);
  expect(groupSameMinute([rec(20, "b", "a"), rec(10, "a", "b")]).map(e => e.count)).toEqual([2]);
});
