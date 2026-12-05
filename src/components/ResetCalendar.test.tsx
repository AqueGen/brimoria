import { render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { fixtureSnapshot } from "../dev/fixtures";
import { setLang } from "../i18n";
vi.mock("../state/tauri", () => ({ call: () => Promise.resolve([]) }));
import { ResetCalendar } from "./ResetCalendar";

const mutation = { pending: null, run: (_id: string, fn: () => Promise<void>) => fn() } as never;
const snap = () => fixtureSnapshot("redesign");
const show = (accounts = snap().accounts, takenAt = snap().takenAt) =>
  render(<ResetCalendar accounts={accounts} takenAt={takenAt} mutation={mutation} locked={false} />);

const at = (h: number) => { vi.useFakeTimers(); vi.setSystemTime(new Date(2026, 11, 4, h, 0)); };
beforeEach(() => at(10));
afterEach(() => { setLang("en"); vi.useRealTimers(); });

test("groups resets by day with urgency, undated group, past group and the Codex count line", () => {
  const { container } = show();
  const days = [...container.querySelectorAll("section.reset-day")];
  expect(days).toHaveLength(4);
  expect(within(days[0] as HTMLElement).getByText("work@acme.test")).toBeTruthy();
  expect(days[0].querySelector(".reset-item.crit")).toBeTruthy();
  expect(days[1].querySelector(".reset-item.warn")).toBeTruthy();
  expect(days[2].querySelector(".reset-item.warn, .reset-item.crit")).toBeNull();
  expect(within(days[3] as HTMLElement).getByText("No expiry date")).toBeTruthy();
  const note = container.querySelector("p.reset-counts") as HTMLElement;
  expect(note.textContent).toBe("work@acme.test: Codex reports 3 resets, 2 of them with a date");
  expect(days[2].contains(note)).toBe(true);
  expect(note.querySelector("strong")?.textContent).toBe("work@acme.test");
  const past = container.querySelector("details.reset-past") as HTMLDetailsElement;
  expect(past.open).toBe(false);
  expect(within(past).getByText("Redeemed")).toBeTruthy();
  expect(within(past).getByText(/^Valid until /)).toBeTruthy();
  expect(within(past).getByText(/^Expired /)).toBeTruthy();
  expect(within(past).queryByText(/^Expires /)).toBeNull();
  expect(screen.getByText("Claude resets entered by hand")).toBeTruthy();
});

test("shows the empty state with the Claude hint and follows the language", () => {
  const accounts = snap().accounts.map(a => ({ ...a, credits: [], provider: a.provider && { ...a.provider, availableCreditCount: null } }));
  show(accounts);
  expect(screen.getByText(/No free resets right now\. Brimoria cannot read Claude resets/)).toBeTruthy();
});

test("Russian copy and relative day labels", () => {
  setLang("ru");
  show();
  expect(screen.getByText("сегодня")).toBeTruthy();
  expect(screen.getByText(/через 5 дн/)).toBeTruthy();
  expect(screen.getByText(/Сбросы Claude, добавленные вручную/)).toBeTruthy();
});

test("late evening: a reset 2 hours ahead falls on tomorrow", () => {
  at(23);
  setLang("ru");
  show();
  expect(screen.getByText("завтра")).toBeTruthy();
  expect(screen.queryByText("сегодня")).toBeNull();
});

test("a credit with no status and no expiry is shown as unknown, not as past", () => {
  const accounts = snap().accounts.map(a => a.service === "codex" ? { ...a, credits: [{ id: "bare", kind: "", grantedAt: null, expiresAt: null, status: "" } as never] } : a);
  const { container } = show(accounts);
  const past = container.querySelector("details.reset-past");
  expect(past?.textContent ?? "").not.toContain("Expired");
  expect(screen.getAllByText("Status unknown").length).toBeGreaterThan(0);
  expect(container.querySelector("section.reset-day:last-of-type li")).toBeTruthy();
});

test("a past-dated available credit is expired", () => {
  const accounts = snap().accounts.map(a => a.service === "codex" ? { ...a, credits: [{ ...a.credits[0], id: "old", status: "available", expiresAt: snap().takenAt - 3600 }] } : a);
  const { container } = show(accounts);
  expect(within(container.querySelector("details.reset-past") as HTMLElement).getAllByText("Expired").length).toBeGreaterThan(0);
});

test.each([false, true])("every row exposes its provider name (masked: %s)", masked => {
  const accounts = snap().accounts.map(a => ({ ...a, presentationMasked: masked }));
  const { container } = show(accounts);
  const rows = [...container.querySelectorAll("li.reset-item")];
  expect(rows.length).toBeGreaterThan(0);
  for (const row of rows) expect(row.textContent).toMatch(/Codex|Claude Code/);
  expect(rows.some(r => r.textContent?.includes("Codex"))).toBe(true);
  expect(rows.some(r => r.textContent?.includes("Claude Code"))).toBe(true);
});
