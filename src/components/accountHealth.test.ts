import { expect, test } from "vitest";
import type { AccountView } from "../state/types";
import { accountHealth } from "./accountHealth";

const NOW = 1_800_000_000;
const limited = (health: string, usage: unknown) => ({
  service: "claude", key: "k", email: "a@x.com", updatedAt: NOW - 3600, windows: [], error: null,
  provider: { id: "i", alias: null, identity: null, health, refresh: null, usage,
    request: { operation: "usage", source: "oauth_usage", timestamp: NOW, outcome: "rate_limited", status: 429, last_success: null, retry_at: NOW + 60 } },
}) as unknown as AccountView;

test("a first-read 429 with no usage keeps the account unusable", () => {
  const h = accountHealth(limited("unavailable", null), NOW);
  expect(h.rateLimited).toBe(true);
  expect(h.unusable).toBe(true);
});

test("a 429 with stale cached usage stays usable", () => {
  const h = accountHealth(limited("stale", { windows: [] }), NOW);
  expect(h.rateLimited).toBe(true);
  expect(h.unusable).toBe(false);
});
