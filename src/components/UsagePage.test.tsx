import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import type { AccountView } from "../state/types";

const call = vi.fn();
vi.mock("../state/tauri", () => ({ call: (...a: unknown[]) => call(...a) }));

import { UsagePage, compact } from "./UsagePage";

const kinds = (total: number, cacheRead = 0) => ({ total, input: total, cacheWrite: 0, cacheRead, output: 0, reasoning: 0 });
const first = "bb92fd32-8e94-4955-90ee-c2ec1b72394b";
const accounts = [{
  service: "codex", key: "a", email: "a@example.com", plan: "plus", active: true, saved: true, disabled: false, windows: [], credits: [],
  blocked: false, headroom: 1, error: null, updatedAt: 0, provider: { id: first, alias: null },
}] as unknown as AccountView[];
const usage = (over = {}) => ({
  buckets: [{ start: 1_700_000_000, perAccount: { [first]: kinds(1500, 9_000_000) } }],
  projects: [{ path: "E:\\work\\a", label: "a", total: 1000 }, { path: "E:\\work\\b", label: "b", total: 500 }],
  otherTotal: 0,
  totals: { [first]: kinds(1500, 9_000_000) },
  progress: { done: 3, total: 3, bytes: 0, running: false, indexed: true },
  folderFound: true,
  folder: "~/.codex/sessions",
  ...over,
});

beforeEach(() => { call.mockReset(); call.mockResolvedValue(usage()); });

test("asks for 7 days and all accounts by default", async () => {
  render(<UsagePage accounts={accounts} services={["codex"]} />);
  await waitFor(() => expect(call).toHaveBeenCalledWith("get_token_usage", { service: "codex", range: "week", accounts: null, project: null }));
  expect(screen.getByRole("button", { name: /7|week/i, pressed: true })).toBeTruthy();
});

test("clicking a project filters by it and clicking again clears it", async () => {
  render(<UsagePage accounts={accounts} services={["codex"]} />);
  const button = await screen.findByTitle("E:\\work\\a");
  await userEvent.click(button);
  await waitFor(() => expect(call).toHaveBeenLastCalledWith("get_token_usage", expect.objectContaining({ project: "E:\\work\\a" })));
  await userEvent.click(screen.getByTitle("E:\\work\\a"));
  await waitFor(() => expect(call).toHaveBeenLastCalledWith("get_token_usage", expect.objectContaining({ project: null })));
});

test("shows the not-found state with the folder", async () => {
  call.mockResolvedValue(usage({ folderFound: false, totals: {} }));
  render(<UsagePage accounts={accounts} services={["codex"]} />);
  expect(await screen.findByText(/~\/\.codex\/sessions/)).toBeTruthy();
});

test("shows reading progress while the index is running", async () => {
  call.mockResolvedValue(usage({ progress: { done: 2, total: 5, bytes: 0, running: true, indexed: false } }));
  render(<UsagePage accounts={accounts} services={["codex"]} />);
  expect(await screen.findByText(/2\/5/)).toBeTruthy();
});

test("cache reads are shown only in the detail, not in the totals", async () => {
  render(<UsagePage accounts={accounts} services={["codex"]} />);
  const bar = await screen.findByRole("img", { name: /1\.5k/i });
  expect(screen.getAllByText(new RegExp(compact(9_000_000)))).toHaveLength(1);
  await userEvent.hover(bar);
  expect(await screen.findByText(new RegExp(`${compact(9_000_000)}$`))).toBeTruthy();
});

test("a hidden other-account chip stays so it can be shown again", async () => {
  call.mockImplementation(async (_cmd: string, args: { accounts: string[] | null }) =>
    args.accounts && !args.accounts.includes("other") ? usage() : usage({ totals: { [first]: kinds(1500), other: kinds(70) } }));
  render(<UsagePage accounts={accounts} services={["codex"]} />);
  await userEvent.click(await screen.findByRole("button", { name: /Other/ }));
  await waitFor(() => expect(call).toHaveBeenLastCalledWith("get_token_usage", expect.objectContaining({ accounts: [first, "untracked", "unknown"] })));
  const chip = screen.getByRole("button", { name: /Other/ });
  expect(chip.getAttribute("aria-pressed")).toBe("false");
  await userEvent.click(chip);
  await waitFor(() => expect(call).toHaveBeenLastCalledWith("get_token_usage", expect.objectContaining({ accounts: null })));
});

test("tokens of a removed account keep a row in the detail table", async () => {
  const gone = "10000000-0000-4000-8000-00000000dead";
  call.mockResolvedValue(usage({
    buckets: [{ start: 1_700_000_000, perAccount: { [first]: kinds(1500), [gone]: kinds(700) } }],
    totals: { [first]: kinds(1500), [gone]: kinds(700) },
  }));
  render(<UsagePage accounts={accounts} services={["codex"]} />);
  const row = (await screen.findByText("Removed account")).closest("tr")!;
  expect(row.textContent).toContain(compact(700));
});
