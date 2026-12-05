import { useEffect, useState } from "react";
import { t } from "../i18n";
import type { Policy } from "../state/automation";
import type { AccountView } from "../state/types";
import { switchSummary, type SwitchPage } from "./AccountHistory";
import { dayMonth, hhmm, span } from "./format";

type Record = SwitchPage[1]["records"][number];

export const strategyLabel = (strategy: Policy["strategy"]) =>
  t(strategy === "best" ? "ui.mostRoom" : strategy === "in-order" ? "strategy.in-order" : "strategy.consume-first");

export function noReady(accounts: AccountView[], now: number) {
  const nearest = accounts
    .filter(a => !a.active && a.saved && !a.disabled && a.freeAt != null && a.freeAt > now && !Number.isNaN(new Date(a.freeAt * 1000).getTime()))
    .reduce<AccountView | undefined>((best, a) => !best || a.freeAt! < best.freeAt! ? a : best, undefined);
  const at = nearest?.freeAt;
  const time = at == null ? "" : new Date(at * 1000).toDateString() === new Date(now * 1000).toDateString() ? hhmm(at) : `${dayMonth(at)} ${hhmm(at)}`;
  const name = nearest?.provider?.alias ?? nearest?.email ?? "";
  const limit = accounts.some(a => a.active && a.blocked);
  const text = limit ? (nearest ? t("ui.allAtLimitFree", { name, time }) : t("ui.allAtLimit"))
    : nearest ? t("ui.nextNoneFree", { name, time }) : t("ui.nextNone");
  return { text, limit };
}

export function SwitchingStatus({ policy, paused, observedAt, last, accounts, editing, onEdit, nextName, primaryNext }: {
  nextName?: string | null; primaryNext?: boolean;
  policy: Policy; paused: boolean; observedAt?: number; last?: Record; accounts: AccountView[]; editing: boolean; onEdit: () => void;
}) {
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));
  useEffect(() => {
    const timer = setInterval(() => setNow(Math.floor(Date.now() / 1000)), 1000);
    return () => clearInterval(timer);
  }, []);
  const noReadyLine = noReady(accounts, now);
  const every = span(policy.cadenceSeconds);
  const due = observedAt ? observedAt + policy.cadenceSeconds - now : null;
  const next = due == null ? null : due > 0 ? t("ui.nextIn", { time: span(due) }) : t("ui.checkingNow");
  return <div className="switching-status">
    <div className="switching-status-text">
      <p>
        {paused ? <strong className="err">{t("setting.paused")}</strong> : policy.autoSwitch ? <>
          <strong>{t("ui.statusOn", { percent: policy.baseThreshold, strategy: strategyLabel(policy.strategy) })}</strong>
          <span>{t("ui.statusEvery", { every })}</span>
          {next && <span>{t("ui.statusNext", { next })}</span>}
          <span>{t("ui.statusPause", { pause: span(policy.cooldownSeconds) })}</span>
        </> : <strong>{t("ui.statusOff")}</strong>}
      </p>
      {nextName !== undefined && <p className="switching-next">
        {nextName ? <><strong>{t("ui.nextAccount", { name: nextName })}</strong><span>({t(primaryNext ? "ui.nextWhy.primary" : `ui.nextWhy.${policy.strategy}`)})</span></>
          : noReadyLine.limit ? <strong className="warn-t">{noReadyLine.text}</strong> : <span>{noReadyLine.text}</span>}
      </p>}
      {last && <p className="switching-last">
        <span>{t("ui.lastAutomatic")}</span>
        <span className="switching-summary">{dayMonth(last.at)} {hhmm(last.at)}{" · "}{switchSummary(last, accounts)}</span>
      </p>}
    </div>
    <button type="button" className="text-button switching-edit" aria-expanded={editing} onClick={onEdit}>{t(editing ? "ui.closeSwitching" : "ui.editSwitching")}</button>
  </div>;
}
