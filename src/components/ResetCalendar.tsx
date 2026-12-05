import { lang, t, tn } from "../i18n";
import type { AccountView, ResetCredit } from "../state/types";
import type { Mutation } from "../state/useMutation";
import { availableResets } from "./AccountTable";
import { serviceName } from "./automationText";
import { dayMonth, hhmm, locale } from "./format";
import { ManualCreditPanel } from "./ManualCreditPanel";

interface Item { account: AccountView; credit: ResetCredit; n: number }

const accountName = (a: AccountView) => a.provider?.alias ?? a.email;
const dayStart = (sec: number) => { const d = new Date(sec * 1000); return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime(); };
const level = (expiresAt: number | null, takenAt: number) =>
  expiresAt == null ? "" : expiresAt - takenAt <= 86400 ? "crit" : expiresAt - takenAt <= 14 * 86400 ? "warn" : "";

function source(item: Item) {
  if (item.account.service === "codex") return null;
  return item.credit.source === "claude-code" ? t("credit.claude-code") : t("reset.sourceManual");
}

function ResetItem({ item, takenAt, past, unknown }: { item: Item; takenAt: number; past?: boolean; unknown?: boolean }) {
  const { account, credit, n } = item;
  const status = past ? (credit.status === "redeemed" ? "redeemed" : "expired") : null;
  const note = status ? t(`credit.${status}`) : unknown ? t("reset.statusUnknown") : null;
  return <li className={`reset-item ${past || unknown ? "" : level(credit.expiresAt, takenAt)}`}>
    <span className="sr-only">{serviceName(account.service)}</span>
    <span className="provider-badge" aria-hidden="true" style={{ background: `var(--${account.service})` }}>{account.service === "claude" ? "C" : "X"}</span>
    <div className="reset-main">
      <strong>{accountName(account)}</strong>
      <span className="chip">{t("reset.n", { n })}</span>
      {note && <span className="chip">{note}</span>}
    </div>
    <div className="reset-meta quiet">
      <span className="reset-dates">
        {credit.expiresAt != null && <span>{past ? t(status === "redeemed" ? "reset.validUntil" : "reset.expiredOn", { date: dayMonth(credit.expiresAt) }) : t("reset.expiresTime", { time: hhmm(credit.expiresAt) })}</span>}
        {credit.grantedAt != null && <span>{t("ui.grantedOn", { date: dayMonth(credit.grantedAt) })}</span>}
      </span>
      {source(item) && <span className="chip reset-source">{source(item)}</span>}
    </div>
  </li>;
}

export function ResetCalendar({ accounts, takenAt, mutation, locked }: { accounts: AccountView[]; takenAt: number; mutation: Mutation; locked: boolean }) {
  const items: Item[] = accounts.flatMap(account => account.credits.map((credit, index) => ({ account, credit, n: index + 1 })));
  const active = new Set(accounts.flatMap(a => availableResets(a, takenAt)));
  const upcoming = items.filter(i => active.has(i.credit));
  const inactive = items.filter(i => !active.has(i.credit));
  const closed = (i: Item) => i.credit.status === "redeemed" || i.credit.status === "expired" || (i.credit.expiresAt != null && i.credit.expiresAt <= takenAt);
  const past = inactive.filter(closed);
  const unknown = inactive.filter(i => !closed(i));
  const dated = upcoming.filter(i => i.credit.expiresAt != null).sort((a, b) => a.credit.expiresAt! - b.credit.expiresAt!);
  const undated = upcoming.filter(i => i.credit.expiresAt == null);
  const groups = new Map<number, Item[]>();
  for (const item of dated) {
    const key = dayStart(item.credit.expiresAt!);
    groups.set(key, [...(groups.get(key) ?? []), item]);
  }
  const heading = new Intl.DateTimeFormat(locale(), { weekday: "long", day: "numeric", month: "long" });
  const relative = new Intl.RelativeTimeFormat(lang, { numeric: "auto" });
  const today = dayStart(takenAt);
  const counts = accounts.flatMap(account => {
    const count = account.service === "codex" ? account.provider?.availableCreditCount : null;
    const listed = availableResets(account, takenAt);
    return count != null && count > listed.length ? [{ account, count, dated: listed.filter(c => c.expiresAt != null).length }] : [];
  });
  const sections = [
    ...[...groups].map(([day, list]) => ({ key: String(day), list, title: <>{heading.format(day)} <span className="quiet">{relative.format(Math.round((day - today) / 86400000), "day")}</span></> })),
    ...(undated.length || unknown.length ? [{ key: "undated", list: [...undated, ...unknown], title: <>{t("reset.noExpiryGroup")}</> }] : []),
  ];
  const noteAt = (account: AccountView) => sections.map(s => s.list.some(i => i.account === account)).lastIndexOf(true);
  const countNote = ({ account, count, dated: m }: (typeof counts)[number]) => {
    const name = accountName(account);
    const [head, ...tail] = tn("reset.codexCount", count, { name, m }).split(name);
    return <p className="quiet reset-counts" key={account.key}>{head}<strong>{name}</strong>{tail.join(name)}</p>;
  };
  const claude = accounts.filter(a => a.service === "claude" && a.saved && a.provider?.id);
  const empty = !upcoming.length && !unknown.length && !counts.length;

  return <>
    <p className="quiet reset-note">{t("reset.explain")}</p>
    {empty && <p className="empty-card reset-empty">{t("reset.empty")}{claude.length > 0 && ` ${t("reset.emptyClaude")}`}</p>}
    {sections.map(({ key, title, list }, index) => <section className="reset-day" key={key}>
      <h2>{title}</h2>
      <ul>{list.map(item => <ResetItem key={`${item.account.key}:${item.credit.id}`} item={item} takenAt={takenAt} unknown={unknown.includes(item)} />)}</ul>
      {counts.filter(c => noteAt(c.account) === index).map(countNote)}
    </section>)}
    {counts.some(c => noteAt(c.account) < 0) && <div className="reset-day">{counts.filter(c => noteAt(c.account) < 0).map(countNote)}</div>}
    {past.length > 0 && <details className="reset-day reset-past">
      <summary>{t("reset.past")} ({past.length})</summary>
      <ul>{past.map(item => <ResetItem key={`${item.account.key}:${item.credit.id}`} item={item} takenAt={takenAt} past />)}</ul>
    </details>}
    {claude.length > 0 && <details className="reset-card">
      <summary>{t("reset.manualTitle")}</summary>
      <p className="quiet">{t("credit.notice")} {t("credit.reminderContext")}</p>
      {claude.map(account => <section className="reset-account" key={account.key}>
        <h3>{accountName(account)}</h3>
        <ManualCreditPanel account={account} disabled={locked} mutation={mutation} compact />
      </section>)}
    </details>}
  </>;
}
