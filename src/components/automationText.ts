import { lang, t } from "../i18n";
import type { AccountView, Service } from "../state/types";
import type { ActionError, Decision, Departure } from "../state/automation";
import { usageWindowLabel } from "./format";

export const serviceName = (service: Service) => service === "codex" ? "Codex" : "Claude Code";

const actionErrors: readonly ActionError[] = ["busy", "superseded", "unsafeSession", "recoveryRequired", "verificationFailed", "unavailable", "invalidModels"];

export function actionError(error: unknown) {
  const code = actionErrors.find(code => code === error) ?? "unavailable";
  return t(`action.${code}`);
}

function gateText(gate: Extract<Departure, { reason: "quota" }>["gate"], masked = false) {
  if (gate.cause === "providerDenial") return t("decision.providerDenial");
  const number = new Intl.NumberFormat(lang);
  const window = gate.kind === "5h" ? t("table.h5") : gate.kind === "weekly" ? t("table.weekly") : masked ? t("details.unknown") : usageWindowLabel(gate.kind);
  return t("decision.window", { window, used: number.format(gate.used), threshold: number.format(gate.threshold) });
}

function departureText(departure: Departure, masked = false) {
  if (departure.reason === "quota") return gateText(departure.gate, masked);
  if (departure.reason === "failures") return t("decision.failures", { n: departure.consecutive, threshold: departure.threshold });
  return t("decision.activeDisabled");
}

export function decisionText(decision: Decision, accounts: AccountView[], masked = false) {
  switch (decision.action) {
    case "stay": return t(`decision.${decision.reason}`);
    case "defer": {
      const { detail } = decision;
      return detail.reason === "cooldown" ? t("decision.cooldown", { n: detail.remainingSeconds }) : t(`decision.${detail.reason}`);
    }
    case "switch": {
      const { target, detail } = decision;
      const account = accounts.find(a => a.service === target.service && a.provider?.id === target.accountId);
      const name = masked ? account?.email ?? t("details.unknown") : account?.provider?.alias ?? account?.key ?? target.key;
      if (detail.reason === "manual") return t("decision.switchTarget", { name });
      if (detail.reason === "primaryReturn") {
        const text = t("decision.primaryReturn", { name });
        return detail.departure ? `${text} ${departureText(detail.departure, masked)}` : text;
      }
      if (detail.reason === "orderMove") {
        return detail.departure ? `${t("decision.orderMove", { name })} ${departureText(detail.departure, masked)}` : t("decision.orderReturn", { name });
      }
      return t("decision.switchReason", { name, reason: departureText(detail.departure, masked) });
    }
  }
}

export function strategyResultText(result: import("../state/automation").StrategyResult, accounts: AccountView[], masked = false) {
  if (result.changed && result.decision.action === "switch") {
    const target = result.decision.target;
    const account = accounts.find(a => a.service === target.service && a.provider?.id === target.accountId);
    return t("decision.switched", { name: masked ? account?.email ?? t("details.unknown") : account?.provider?.alias ?? target.key });
  }
  if (result.decision.action === "switch") return t("decision.noChange");
  return decisionText(result.decision, accounts, masked);
}
