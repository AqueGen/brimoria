import { useEffect, useState } from "react";
import { t } from "../i18n";
import { call, listen } from "./tauri";
import type { AccountView, Service } from "./types";

export interface OrderView {
  revision: number;
  providers: [Service, Service];
  codex: Record<string, string>;
  claude: Record<string, string>;
  issue: OrderIssue | null;
}
type OrderIssue = "recovered" | "unavailable" | "inventoryUnavailable" | "newerSchema" | "stale" | "invalid" | "saveFailed" | "busy" | "alreadySaved";
export type Edit =
  | { op: "swapProviders" | "resetProviders" }
  | { op: "resetAccounts"; service: Service }
  | { op: "slot"; service: Service; id: string; position: number }
  | { op: "move"; service: Service; id: string; anchor: string; after: boolean };

export interface Placement { revision: number; position: number }
export const MAX_POSITION = 100_000;
const blank: OrderView = { revision: 0, providers: ["codex", "claude"], codex: {}, claude: {}, issue: null };

export function orderError(error: unknown) {
  const code = String(error).replace(/^order\./, "");
  if (code === "inventoryUnavailable") return t("order.unavailable");
  const known = (["recovered", "unavailable", "newerSchema", "stale", "invalid", "saveFailed", "busy", "alreadySaved"] as const).find(x => x === code);
  return t(`order.${known ?? "saveFailed"}`);
}

export function positionKey(account: AccountView) {
  return account.saved ? account.provider?.id ?? undefined : undefined;
}

export function orderAccounts(accounts: AccountView[], order: OrderView): AccountView[] {
  const indexes = new Map((["codex", "claude"] as const).flatMap(service =>
    Object.entries(order[service]).map(([position, id]) => [`${service}:${id}`, Number(position)] as const)));
  const pinned = (account: AccountView) => Number(account.active && !account.saved);
  return [...accounts].sort((a, b) => pinned(b) - pinned(a)
    || (indexes.get(`${a.service}:${positionKey(a)}`) ?? Number.MAX_SAFE_INTEGER) - (indexes.get(`${b.service}:${positionKey(b)}`) ?? Number.MAX_SAFE_INTEGER)
    || (a.key < b.key ? -1 : a.key > b.key ? 1 : 0)
    || (positionKey(a) ?? "").localeCompare(positionKey(b) ?? ""));
}

export async function initialAccountOrder(): Promise<OrderView> {
  try { return await call<OrderView>("get_account_order") ?? blank; }
  catch { return { ...blank, issue: "unavailable" }; }
}

export function useAccountOrder(initial?: OrderView) {
  const [view, setView] = useState(initial ?? blank);
  function publish(next: OrderView) {
    setView(previous => next.revision >= previous.revision ? next : previous);
  }
  useEffect(() => {
    if (!initial) return;
    let mounted = true;
    let off: (() => void) | undefined;
    const accept = (next: OrderView) => { if (mounted && next) publish(next); };
    listen<OrderView>("account-order", accept).then(async release => {
      if (!mounted) return release();
      off = release;
      accept(await initialAccountOrder());
    }).catch(() => {});
    return () => { mounted = false; off?.(); };
  }, [initial]);
  const update = async (edit: Edit) => {
    try {
      const next = await call<OrderView>("update_account_order", { revision: view.revision, edit });
      publish(next);
      return next;
    } catch (error) {
      if (error === "stale") publish(await initialAccountOrder());
      throw error;
    }
  };
  return { view, update };
}

export type OrderController = ReturnType<typeof useAccountOrder>;
