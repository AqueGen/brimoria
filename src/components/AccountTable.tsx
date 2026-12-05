import { useEffect, useRef, useState, type DragEvent, type KeyboardEvent } from "react";
import { t, tn } from "../i18n";
import { call } from "../state/tauri";
import type { AccountView, LimitWindow } from "../state/types";
import { useMutation, type Mutation } from "../state/useMutation";
import { accountHealth } from "./accountHealth";
import { backAt, dayMonth, hhmm, resetTime, usageWindowLabel } from "./format";
import { severity } from "./severity";
import { UsageBar, barLevel } from "./UsageBar";
import { AccountDetails } from "./AccountDetails";
import { AccountHistory } from "./AccountHistory";
import { Icon } from "./Icon";
import { EnrollmentPosition, enrollmentPosition } from "./Ordering";
import { orderError, positionKey, type OrderController } from "../state/accountOrder";

export function availableResets(a: AccountView, takenAt: number) {
  return a.credits.filter(c => c.status === "available" && (c.expiresAt == null || c.expiresAt > takenAt));
}

function resetsLine(a: AccountView, takenAt: number) {
  const counted = availableResets(a, takenAt);
  const n = a.service === "codex" ? a.provider?.availableCreditCount ?? counted.length : counted.length;
  if (!n) return "–";
  const soonest = counted
    .map((c) => c.expiresAt)
    .filter((t): t is number => t != null)
    .sort((x, y) => x - y)[0];
  const date = soonest == null ? null : dayMonth(soonest);
  return <span title={date ? tn("row.creditsNext", n, { date }) : tn("row.credits", n)}>
    <span className="chip warn-t">{tn("ui.resetCount", n)}</span>
    {date && <span className="reset-until">{t("ui.resetChip", { date })}</span>}
  </span>;
}

function Cells({
  column,
  w,
  stale,
  takenAt,
  threshold,
}: {
  column: "session" | "weekly";
  w?: LimitWindow;
  stale: boolean;
  takenAt: number;
  threshold?: number;
}) {
  if (!w) return <span className={`ph unread ledger-${column}`}>{t("ui.noData")}</span>;
  const level = barLevel(w.usedPercent, false);
  const full = w.resetsAt == null ? undefined : resetTime(w.resetsAt, takenAt, w.kind === "5h");
  return (
    <span className={`quota-cell ledger-${column}`}>
      <span className="quota-meter"><span className={`pct mono ${level}-t${stale ? " dim" : ""}`}>{Math.round(w.usedPercent)}%</span>
        <UsageBar percent={w.usedPercent} blocked={false} threshold={threshold} /></span>
      {full && <span className="reset" title={full}>{full}</span>}
    </span>
  );
}

interface RowProps {
  a: AccountView;
  takenAt: number;
  pending: string | null;
  mutation: Mutation;
  onSwitch: (a: AccountView) => void;
  onSignIn: () => void;
  run: (cmd: string, args: Record<string, unknown>) => void;
  order?: OrderController;
  reorderable?: boolean;
  accounts: AccountView[];
  thresholds?: [number, number];
  onDetails?: (account: AccountView) => void;
  drag?: { id: string; service: AccountView["service"] } | null;
  drop?: { id: string; after: boolean } | null;
  onDragStart?: (id: string, service: AccountView["service"]) => void;
  onDragOver?: (id: string, after: boolean) => void;
  onDragEnd?: () => void;
  onDrop?: (id: string, after: boolean) => void;
  onKeyMove?: (a: AccountView, dir: -1 | 1) => void;
}

function Row({ a, takenAt, pending, mutation, onSwitch, onSignIn, run, order, reorderable = true, accounts, thresholds, onDetails, drag, drop, onDragStart, onDragOver, onDragEnd, onDrop, onKeyMove }: RowProps) {
  const [menu, setMenu] = useState(false);
  const [anchor, setAnchor] = useState<{ top?: number; bottom?: number; right: number }>({ right: 0 });
  const menuRef = useRef<HTMLDivElement>(null);
  const moreRef = useRef<HTMLButtonElement>(null);
  const [details, setDetails] = useState(false);
  const [history, setHistory] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [position, setPosition] = useState("");
  const placement = enrollmentPosition(position, order?.view);
  const { message, rateLimited, needsLogin, stale, showUsage, lastSuccessText, unusable } = accountHealth(a, takenAt);
  const canSwitch = !unusable && !a.active && !a.disabled && pending === null;
  const back = showUsage && !stale ? backAt(a) : null;
  const detail = message && !needsLogin && !stale && !showUsage ? message : null;
  const credits = resetsLine(a, takenAt);
  const windows = a.windows;
  const models = showUsage ? a.provider?.usage?.windows.filter(w => w.kind !== "5h" && w.kind !== "weekly") ?? [] : [];
  const w5 = windows.find((w) => w.kind === "5h");
  const wk = windows.find((w) => w.kind === "weekly");
  const isPending = pending === `${a.service}:row:${a.key}`;
  const service = a.service;
  const limitedOnly = rateLimited && !w5 && !wk;
  const sev = severity(rateLimited ? { ...a, error: null } : a);
  const hasDetails = a.saved || (a.service === "codex" && (a.credits.length > 0 || !!a.provider?.availableCreditCount));

  const rowId = order && reorderable ? positionKey(a) : undefined;
  const canDrop = !!drag && !!rowId && drag.service === a.service && drag.id !== rowId;
  const isAfter = (e: DragEvent) => {
    const r = e.currentTarget.getBoundingClientRect();
    return e.clientY > r.top + r.height / 2;
  };

  const toggleMenu = () => {
    const r = moreRef.current?.getBoundingClientRect();
    if (r && !menu) setAnchor(r.bottom > window.innerHeight - 190
      ? { bottom: window.innerHeight - r.top + 4, right: window.innerWidth - r.right }
      : { top: r.bottom + 4, right: window.innerWidth - r.right });
    setMenu((m) => !m);
    setConfirm(false);
  };
  const closeMenu = () => {
    setMenu(false);
    setConfirm(false);
    moreRef.current?.focus();
  };
  const items = () => Array.from(menuRef.current?.querySelectorAll<HTMLElement>('[role="menuitem"]:not(:disabled)') ?? []);

  useEffect(() => {
    if (!menu) return;
    items()[0]?.focus({ preventScroll: true });
    const outside = (e: MouseEvent) => {
      const n = e.target as Node;
      if (!menuRef.current?.contains(n) && !moreRef.current?.contains(n)) closeMenu();
    };
    const dismiss = () => setMenu(false);
    document.addEventListener("mousedown", outside);
    window.addEventListener("resize", dismiss);
    window.addEventListener("scroll", dismiss, true);
    return () => {
      document.removeEventListener("mousedown", outside);
      window.removeEventListener("resize", dismiss);
      window.removeEventListener("scroll", dismiss, true);
    };
  }, [menu]);

  useEffect(() => { if (menu && confirm) items()[0]?.focus({ preventScroll: true }); }, [confirm]);

  const menuKey = (e: KeyboardEvent) => {
    const list = items();
    const at = list.indexOf(document.activeElement as HTMLElement);
    const go = (i: number) => { e.preventDefault(); list[(i + list.length) % list.length]?.focus(); };
    if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); closeMenu(); }
    else if (e.key === "ArrowDown") go(at + 1);
    else if (e.key === "ArrowUp") go(at < 0 ? -1 : at - 1);
    else if (e.key === "Home") go(0);
    else if (e.key === "End") go(-1);
    else if (e.key === "Tab") setMenu(false);
  };
  return (
    <div
      className="acct"
      data-testid={`row-${a.presentationMasked ? (a.provider?.id ?? a.service) : a.key}`}
      data-active={a.active}
      data-service={a.service}
      data-pending={isPending}
      data-stale={stale}
      data-disabled={a.disabled}
      data-severity={sev}
      data-limited-only={limitedOnly}
      data-dragging={!!rowId && drag?.id === rowId}
      data-drop={drop && drop.id === rowId ? (drop.after ? "after" : "before") : undefined}
      onDragOver={e => {
        if (!canDrop || !rowId) return;
        e.preventDefault();
        onDragOver?.(rowId, isAfter(e));
      }}
      onDrop={e => {
        if (!canDrop || !rowId) return;
        e.preventDefault();
        onDrop?.(rowId, isAfter(e));
      }}
    >
      <div
        className={`row ledger-row${canSwitch ? " clickable" : ""}`}
        onClick={() => canSwitch && onSwitch(a)}
        onContextMenu={(e) => {
          e.preventDefault();
          if (hasDetails && pending === null) toggleMenu();
        }}
      >
        {rowId && <button
          type="button"
          className="drag-handle"
          draggable
          aria-label={t("order.moveAccount", { account: a.provider?.alias ?? a.email })}
          onClick={e => e.stopPropagation()}
          onDragStart={e => {
            e.stopPropagation();
            e.dataTransfer.effectAllowed = "move";
            e.dataTransfer.setData("text/plain", rowId);
            onDragStart?.(rowId, a.service);
          }}
          onDragEnd={onDragEnd}
          onKeyDown={e => {
            if (!e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
            e.preventDefault();
            e.stopPropagation();
            onKeyMove?.(a, e.key === "ArrowUp" ? -1 : 1);
          }}
        ><Icon name="grip" /></button>}
        <span className="who">
          <span className="ledger-name">
          <span className="email" title={a.email}>{a.provider?.alias ?? a.email}</span>
          {a.plan && <span className="chip ledger-plan" title={a.plan}><span>{a.plan}</span></span>}
          </span>
          <span className="ledger-state">
          {isPending ? <span className="chip">{t("row.switching")}</span> :
            message && !detail && !rateLimited ? <span className={stale ? "chip stale-chip" : "chip crit-t account-health"} title={stale && lastSuccessText ? t("health.lastSuccess", { date: lastSuccessText }) : message}>
              {needsLogin && <Icon name="lock" />}<span title={message}>{needsLogin ? t("ui.signInNeeded") : message}</span>
            </span> :
            a.disabled ? <span className="chip">{t("row.disabled")}</span> :
            back != null ? <span className="chip crit-t">{t("ui.blockedBack", { time: hhmm(back) })}</span> :
            a.blocked && !stale ? <span className="chip crit-t">{t("row.quotaBlocked")}</span> :
            a.active && a.saved ? <span className="chip act-t"><Icon name="check" />{t("row.active")}</span> :
            a.provider?.alias && <span className="quiet truncate" title={a.email}>{a.email}</span>}
          </span>
        </span>
        {showUsage && !limitedOnly ? <>
          <Cells column="session" w={w5} stale={stale} takenAt={takenAt} threshold={thresholds?.[0]} />
          <Cells column="weekly" w={wk} stale={stale} takenAt={takenAt} threshold={thresholds?.[1]} />
        </> : <span className={`ledger-missing ${!limitedOnly && detail ? "crit-t" : "quiet"}`} title={(limitedOnly ? message : detail) ?? undefined}>{limitedOnly ? t("ui.noData") : detail ?? t(needsLogin ? "ui.noUsageSignIn" : "ui.noData")}</span>}
        <div className="ledger-model quiet">
          {models.length ? models.map(w => {
            const amount = w.used_percent == null ? null : w.resets_at != null && w.resets_at <= takenAt ? 0 : w.used_percent;
            const label = usageWindowLabel(w.kind);
            return <div className="model-value" key={w.kind} title={label} data-measured={amount != null}>
              {amount != null ? <><strong className={`mono ${barLevel(amount, false)}-t`}>{Math.round(amount)}%</strong><span>{label}</span></> : <span title={`${label}: ${t("ui.noData")}`}>–</span>}
            </div>;
          }) : "–"}
        </div>
        <span className="ledger-resets quiet">{credits}</span>
        <div className="ledger-action">
          {a.active && !a.saved && !needsLogin && (
            <button
              className="btn small unsaved"
              disabled={pending !== null || (!!position && !placement)}
              title={t("row.notSaved")}
              onClick={(e) => {
                e.stopPropagation();
                run("save_active", { service, ...(placement && { placement }) });
              }}
            >
              {t("row.save")}
            </button>
          )}
          {needsLogin && (
            <button
              className="btn small pri"
              disabled={pending !== null}
              onClick={(e) => {
                e.stopPropagation();
                onSignIn();
              }}
            >
              {t("row.signIn")}
            </button>
          )}
          {!needsLogin && !a.active && !a.disabled && <button className="btn small" disabled={!canSwitch}
            aria-label={t(a.blocked ? "ui.switchAnyway" : "ui.switch")} title={t(a.blocked ? "ui.switchAnyway" : "ui.switch")}
            onClick={event => { event.stopPropagation(); onSwitch(a); }}>{t(a.blocked ? "ui.switchAnywayShort" : "ui.switch")}</button>}
        </div>
        {hasDetails && (
          <button
            ref={moreRef}
            className="more ledger-menu"
            aria-label={t("row.actions")}
            aria-haspopup="menu"
            aria-expanded={menu}
            disabled={pending !== null}
            onClick={(e) => {
              e.stopPropagation();
              toggleMenu();
            }}
          >
            <Icon name="more" />
          </button>
        )}
      </div>
      {order && a.active && !a.saved && <EnrollmentPosition value={position} setValue={setPosition} order={order.view} service={service} accounts={accounts} />}
      {menu && (
        <div ref={menuRef} role="menu" aria-label={t("row.actions")} className="floating-menu row-popover" style={anchor} onKeyDown={menuKey}>
          {confirm ? <>
            <span className="row-popover-ask">{t("row.removeAsk", { email: a.email })}</span>
            <button role="menuitem" className="btn small" onClick={() => setConfirm(false)}>{t("row.cancel")}</button>
            <button role="menuitem" className="btn small danger" disabled={pending !== null} onClick={() => { closeMenu(); run("remove_account", { service, key: a.key }); }}>{t("row.confirm")}</button>
          </> : <>
            <button role="menuitem" className="btn small" onClick={() => { closeMenu(); if (onDetails) onDetails(a); else setDetails(d => !d); }}>{t("details.title")}</button>
            {a.saved && <button role="menuitem" className="btn small" disabled={pending !== null} onClick={() => { closeMenu(); run("set_disabled", { service, key: a.key, on: !a.disabled }); }}>
              {a.disabled ? t("row.enable") : t("row.disable")}
            </button>}
            {a.saved && <hr role="separator" />}
            {a.saved && <button role="menuitem" className="btn small danger" disabled={pending !== null} onClick={() => setConfirm(true)}>{t("row.remove")}</button>}
          </>}
        </div>
      )}
      {details && !onDetails && <AccountDetails account={a} disabled={pending !== null} mutation={mutation} />}
      {details && !onDetails && a.saved && a.provider?.id && <div className="history-row">
        <button className="btn small" aria-expanded={history} onClick={() => setHistory(open => !open)}>{t("history.title")}</button>
        {history && <AccountHistory account={a} takenAt={takenAt} />}
      </div>}
    </div>
  );
}

export function AccountTable({
  accounts,
  takenAt,
  onError,
  onSignIn,
  locked = false,
  mutation,
  order,
  reorderable = true,
  thresholds,
  onDetails,
  onSwitched,
}: {
  accounts: AccountView[];
  takenAt: number;
  onError: (message: string) => void;
  onSignIn: () => void;
  locked?: boolean;
  mutation?: Mutation;
  order?: OrderController;
  reorderable?: boolean;
  thresholds?: [number, number];
  onDetails?: (account: AccountView) => void;
  onSwitched?: (account: AccountView) => void;
}) {
  const localMutation = useMutation();
  const operations = mutation ?? localMutation;

  const run = (cmd: string, args: Record<string, unknown>, id = cmd, onSuccess?: () => void) => {
    if (locked) return;
    void operations.run(id, async () => {
      try { await call(cmd, args); onSuccess?.(); }
      catch (e) { onError(String(e)); }
    });
  };

  const onSwitch = (a: AccountView) => {
    run("switch_account", { service: a.service, key: a.key }, `${a.service}:row:${a.key}`, () => onSwitched?.(a));
  };

  const [drag, setDrag] = useState<{ id: string; service: AccountView["service"] } | null>(null);
  const [drop, setDrop] = useState<{ id: string; after: boolean } | null>(null);
  const endDrag = () => { setDrag(null); setDrop(null); };
  const move = (service: AccountView["service"], id: string, anchor: string, after: boolean) => {
    if (!order) return;
    void order.update({ op: "move", service, id, anchor, after }).catch(e => onError(orderError(e)));
  };
  const keyMove = (a: AccountView, dir: -1 | 1) => {
    const id = positionKey(a);
    const peers = accounts.filter(x => x.service === a.service && positionKey(x));
    const target = peers[peers.findIndex(x => positionKey(x) === id) + dir];
    const anchor = target && positionKey(target);
    if (id && anchor) move(a.service, id, anchor, dir === 1);
  };

  const hasModels = accounts.some(a => a.provider?.usage?.windows.some(w => w.kind !== "5h" && w.kind !== "weekly" && w.used_percent != null));
  return (
    <div className="table" data-models={hasModels}>
      <div className="row head ledger-row">
        <span className="ledger-identity">{t("table.account")}</span>
        <span className="ledger-session">{t("ui.h5")}</span>
        <span className="ledger-weekly">{t("ui.weekly")}</span>
        <span className="ledger-model">{t("ui.models")}</span>
        <span className="ledger-resets" title={t("nav.resets")}>{t("nav.resetsShort")}</span>
      </div>
      {accounts.map((a) => (
        <Row
          key={`${a.service}:${a.provider?.id ?? a.key}:${a.saved}`}
          a={a}
          takenAt={takenAt}
          pending={operations.pending ?? (locked ? "locked" : null)}
          mutation={operations}
          onSwitch={onSwitch}
          onSignIn={onSignIn}
          run={run}
          order={order}
          reorderable={reorderable}
          accounts={accounts}
          thresholds={thresholds}
          onDetails={onDetails}
          drag={drag}
          drop={drop}
          onDragStart={(id, service) => setDrag({ id, service })}
          onDragOver={(id, after) => setDrop(d => d?.id === id && d.after === after ? d : { id, after })}
          onDragEnd={endDrag}
          onDrop={(anchor, after) => {
            if (drag) move(drag.service, drag.id, anchor, after);
            endDrag();
          }}
          onKeyMove={keyMove}
        />
      ))}
    </div>
  );
}
