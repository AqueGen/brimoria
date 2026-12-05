import { afterAll, beforeEach, expect, test, vi } from "vitest";
const { invoke } = vi.hoisted(() => {
  vi.resetModules();
  Object.defineProperty(window, "__TAURI_INTERNALS__", { value: {}, configurable: true });
  return { invoke: vi.fn().mockResolvedValue(undefined) };
});
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
import { accountCommands } from "./tauri";
import { fixtureSnapshot } from "../dev/fixtures";
beforeEach(() => invoke.mockClear());
afterAll(() => Reflect.deleteProperty(window, "__TAURI_INTERNALS__"));

test("alias and login commands preserve service and immutable ID", async () => {
  await accountCommands.setAlias("claude", "fixture-account-id", "Work");
  await accountCommands.setAlias("codex", "other-id", null);
  await accountCommands.startLogin("claude", "Research");
  await accountCommands.cancelLogin();
  expect(invoke.mock.calls).toEqual([
    ["set_account_alias", { service: "claude", id: "fixture-account-id", alias: "Work" }],
    ["set_account_alias", { service: "codex", id: "other-id", alias: null }],
    ["start_account_login", { service: "claude", alias: "Research" }],
    ["cancel_account_login", undefined],
  ]);
});

test("combined fixture has two active providers and preserves unavailable measurements", () => {
  const snapshot = fixtureSnapshot("combined");
  expect(snapshot.accounts.filter((a) => a.active).map((a) => a.service)).toEqual(["codex", "claude"]);
  const claude = snapshot.accounts.find((a) => a.service === "claude")!;
  expect(claude.provider?.usage?.windows[0].used_percent).toBeNull();
  expect(claude.windows).toEqual([]);
  expect(claude.headroom).toBe(0);
  expect(claude.provider?.request?.source).toBe("oauth_usage");
  expect(claude.provider?.alias).toBe("Research");
});
