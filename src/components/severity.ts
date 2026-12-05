import type { AccountView } from "../state/types";
import { barLevel } from "./UsageBar";

const RANK = { ok: 0, warn: 1, crit: 2 } as const;

export function severity(a: AccountView): "ok" | "warn" | "crit" | "idle" {
  if (a.error || a.blocked) return "crit";
  const general = a.windows.filter((w) => w.kind === "5h" || w.kind === "weekly");
  if ((a.disabled && !a.active) || !general.length) return "idle";
  const worst = general
    .map((w) => barLevel(w.usedPercent, false) as keyof typeof RANK)
    .reduce((x, y) => (RANK[y] > RANK[x] ? y : x), "ok" as keyof typeof RANK);
  return worst === "ok" && !a.active ? "idle" : worst;
}
