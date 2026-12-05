import { fireEvent, render, screen, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { fixtureSnapshot } from "../dev/fixtures";
import { setLang, t } from "../i18n";
import { call } from "../state/tauri";
import type { RequestMetadata } from "../state/types";
import { AccountDetails } from "./AccountDetails";
import { SupportDiagnostics, type SupportRequest, type SupportSummary } from "./SupportDiagnostics";

vi.mock("../state/tauri", () => ({ call: vi.fn() }));

const usage: RequestMetadata = {
  operation: "usage", source: "oauth_usage", timestamp: 1796328000,
  outcome: null, status: 200, last_success: 1796328000, retry_at: null,
};
const profile: RequestMetadata = {
  ...usage, operation: "profile", source: "oauth_profile",
  outcome: "rate_limited", status: 429, retry_at: 1796328060,
};
const entry: SupportRequest = {
  service: "claude", correlationId: "10000000-0000-4000-8000-000000000001",
  account: 1, active: true, health: "fresh", verified: true, request: usage,
};
const summary: SupportSummary = {
  app: "Brimoria", version: "0.1.0", platform: "windows", generalSettings: [],
  providers: [{ service: "codex", settings: [], requests: [] },
    { service: "claude", settings: [], requests: [entry] }],
  recoveryEntries: 0, history: "ready", recording: true, traceUnavailable: false,
  recentRequests: [{ ...entry, health: "stale", request: profile }],
};

test.each(["en", "uk", "ru"] as const)("renders Claude request sources in diagnostics and account details in %s", async (language) => {
  setLang(language);
  try {
    vi.mocked(call).mockResolvedValue(summary);
    const account = fixtureSnapshot("combined").accounts.find(account => account.service === "claude")!;
    const { container } = render(<><SupportDiagnostics />
      <AccountDetails account={{ ...account, saved: false, provider: { ...account.provider!, request: profile } }} /></>);
    const diagnostics = container.querySelector<HTMLDetailsElement>(".support-diagnostics")!;
    diagnostics.open = true;
    fireEvent(diagnostics, new Event("toggle"));
    expect(await within(diagnostics).findByText(t("details.oauth_usage"), { exact: false })).toBeTruthy();
    expect(within(diagnostics).getByText(t("details.oauth_profile"), { exact: false })).toBeTruthy();
    expect(within(screen.getByRole("region", { name: t("details.title") })).getByText(t("details.oauth_profile"))).toBeTruthy();
  } finally {
    setLang("en");
  }
});
