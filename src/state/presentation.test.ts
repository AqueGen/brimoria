import { describe, expect, it } from "vitest";
import { effectiveAccounts, defaultGeneral, activeProviders } from "./presentation";
import type { AccountView } from "./types";

const make = (id: string, org: string): AccountView => ({
  key: `private-key-${id}`, service: "claude", email: "private@example.invalid", plan: "private-plan",
  active: false, saved: true, disabled: false, windows: [], credits: [], blocked: false, headroom: 0,
  updatedAt: 0, error: "private-error",
  provider: { id, alias: `private-alias-${id}`, identity: { account_uuid: "private-id", organization_uuid: org, email: null, subscription: null }, usage: null, health: "fresh", request: null, refresh: null },
});

describe("general account presentation", () => {
  it("keeps different identities distinct in privacy mode and hides provider text", () => {
    const rows = effectiveAccounts([make("local-one", "private-org-one"), make("local-two", "private-org-two")], { ...defaultGeneral, maskIdentities: true });
    expect(rows[0].email).not.toBe(rows[1].email);
    expect(rows[0].key).toBe("private-key-local-one");
    const visible = rows.map(({ key, ...account }) => account);
    expect(JSON.stringify(visible)).not.toContain("private");
    expect(rows.every(row => row.presentationMasked)).toBe(true);
  });

  it("uses organizations only to distinguish matching visible emails in auto mode", () => {
    const first = make("local-one", "org-one");
    const second = make("local-two", "org-two");
    expect(effectiveAccounts([first], defaultGeneral)[0].provider?.identity).toBeNull();
    expect(effectiveAccounts([first, second], defaultGeneral).map(a => a.provider?.identity?.organization_uuid)).toEqual(["org-one", "org-two"]);
    expect(activeProviders("claude")).toEqual(["claude"]);
    expect(activeProviders("both")).toEqual(["codex", "claude"]);
  });
});
