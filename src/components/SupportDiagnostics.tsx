import { useState } from "react";
import { lang, t } from "../i18n";
import { call } from "../state/tauri";
import type { Diagnostic } from "../state/automation";
import type { ProviderMetadata, RequestMetadata, Service } from "../state/types";

export interface SupportRequest {
  correlationId: string | null;
  service: Service;
  account: number;
  active: boolean;
  health: ProviderMetadata["health"];
  verified: boolean;
  request: RequestMetadata | null;
}

export interface SupportSummary {
  app: string;
  version: string;
  platform: string;
  generalSettings: [string | null, string][];
  providers: { service: Service; settings: Diagnostic[]; requests: SupportRequest[] }[];
  recoveryEntries: number | null;
  history: "ready" | "starting" | "unavailable" | "corrupt" | "full" | "gaps" | null;
  recording: boolean;
  traceUnavailable: boolean;
  recentRequests: SupportRequest[];
}

const providerName = (service: Service) => service === "claude" ? "Claude Code" : "Codex";
const when = (seconds: number) => new Date(seconds * 1000).toLocaleString(lang);

function Requests({ entries }: { entries: SupportRequest[] }) {
  if (!entries.length) return <p className="quiet">{t("support.noRequests")}</p>;
  return <ul className="support-requests">{entries.map(({ service, account, active, health, verified, request, correlationId }, index) =>
    <li key={correlationId ?? index}>
      <strong>{providerName(service)} · {t("general.account", { n: account })}</strong>
      {active && ` · ${t("support.active")}`}
      <p>{t(`details.${health}`)} · {t(verified ? "support.verified" : "support.unverified")}</p>
      {request && <p className="quiet">
        {t(`details.${request.source}`)} · {t(request.outcome ? "support.requestFailed" : "details.success")}
        {request.status !== null && ` (${request.status})`} · {when(request.timestamp)}
        {request.last_success !== null && request.last_success !== request.timestamp && ` · ${t("details.lastSuccess")} ${when(request.last_success)}`}
        {request.retry_at !== null && ` · ${t("details.retry")} ${when(request.retry_at)}`}
      </p>}
    </li>)}</ul>;
}

export function SupportDiagnostics() {
  const [summary, setSummary] = useState<SupportSummary>();
  const [status, setStatus] = useState<"loading" | "copied" | "loadFailed" | "copyFailed">();
  const load = async () => {
    setStatus("loading");
    try {
      const value = await call<SupportSummary>("get_support_summary");
      setSummary(value);
      setStatus(undefined);
    } catch {
      setStatus("loadFailed");
    }
  };
  const copy = async () => {
    if (!summary) return;
    try {
      await navigator.clipboard.writeText(JSON.stringify(summary, null, 2));
      setStatus("copied");
    } catch {
      setStatus("copyFailed");
    }
  };
  return <details className="settings-group support-diagnostics" onToggle={event => {
    if (event.currentTarget.open && !summary && !status) void load();
  }}>
    <summary>{t("support.title")}</summary>
    <div className="strip">
      <button className="btn small" disabled={status === "loading"} onClick={() => void load()}>{t("support.reload")}</button>
      <button className="btn small" disabled={!summary || status === "loading"} onClick={() => void copy()}>{t("support.copy")}</button>
    </div>
    {status && <p role={status.endsWith("Failed") ? "alert" : "status"}>{t(`support.${status}`)}</p>}
    {summary && <>
      <p>{summary.app} {summary.version} · {summary.platform}</p>
      <dl className="support-status">
        <dt>{t("general.title")}</dt><dd>{t("support.issues", { n: summary.generalSettings.length })}</dd>
        {summary.providers.map(provider => <div key={provider.service}>
          <dt>{providerName(provider.service)}</dt><dd>{t("support.issues", { n: provider.settings.length })}</dd>
        </div>)}
        <dt>{t("recovery.title")}</dt><dd>{summary.recoveryEntries ?? t("details.unavailable")}</dd>
        <dt>{t("support.history")}</dt><dd>{t(summary.history === "ready" ? "support.ready" : summary.history === "starting" ? "support.loading" : `journal.${summary.history ?? "unavailable"}`)}</dd>
        <dt>{t("general.recordRequestDiagnostics")}</dt><dd>{t(summary.traceUnavailable ? "details.unavailable" : summary.recording ? "general.on" : "general.off")}</dd>
      </dl>
      <Requests entries={summary.providers.flatMap(provider => provider.requests)} />
      <details>
        <summary>{t("support.recent")}</summary>
        <Requests entries={summary.recentRequests} />
      </details>
    </>}
  </details>;
}
