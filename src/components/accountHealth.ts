import { errorMessage, lang, t } from "../i18n";
import type { AccountView } from "../state/types";
import { hhmm } from "./format";

export function accountHealth(account: AccountView, takenAt: number) {
  const { provider, error, updatedAt } = account;
  const health = provider?.health;
  const lastSuccess = provider?.request?.last_success ?? (updatedAt || null);
  const stale = health === "stale" || (!health && updatedAt > 0 && updatedAt < takenAt - 120);
  const recovery = health === "recovery_required" || provider?.refresh === "recovery_required";
  const needsLogin = !recovery && health !== "unknown_identity" && (health === "needs_login" || error === "needs login");
  const rateLimited = provider?.request?.outcome === "rate_limited" && !needsLogin && !recovery && health !== "unknown_identity";
  const service = account.service === "codex" ? "Codex" : "Claude";
  const retryAt = provider?.request?.retry_at ?? null;
  const specific = error && error !== "needs login";
  const showUsage = stale || rateLimited || (!error && (!health || health === "fresh"));
  const staleText = lastSuccess == null ? t("details.stale") : t("row.stale", { time: hhmm(lastSuccess) });
  let message: string | null = null;
  if (rateLimited) message = retryAt == null ? t("health.rateLimited", { service }) : t("health.rateLimitedRetry", { service, time: hhmm(retryAt) });
  else if (recovery) message = t("details.recovery_required");
  else if (health === "unknown_identity") message = t("details.unknown_identity");
  else if (specific && !stale) message = errorMessage(error);
  else if (needsLogin) message = t("error.needsLogin");
  else if (stale) message = staleText;
  else if (health && health !== "fresh") message = t(`details.${health}`);
  if (stale && !rateLimited && message !== staleText) message = `${message} · ${staleText}`;
  const lastSuccessText = lastSuccess == null ? null : new Date(lastSuccess * 1000).toLocaleString(lang);
  const unusable = needsLogin || recovery || health === "unknown_identity" ||
    (!stale && (Boolean(error) || health === "unavailable" || health === "paused"));
  return { message, rateLimited, needsLogin, stale, showUsage, lastSuccessText, unusable };
}
