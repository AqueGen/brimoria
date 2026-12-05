import { useEffect, useState } from "react";
import { lang, t } from "../i18n";
import { call } from "../state/tauri";
import type { AccountView, Service } from "../state/types";
import { serviceName } from "./automationText";
import { dayMonth, hhmm, locale, usageWindowLabel } from "./format";
import { SettingHelp } from "./SettingHelp";

type Window = {
  band: "fiveHour" | "weekly" | "other";
  scope: "fable" | "opus" | "sonnet" | "haiku" | { reported: number[] } | null;
};
type CreditSource = "codexConfirmed" | "codexReconciled" | "claudeManual";
type Detail = { at: number } & (
  { kind: "point"; used: number; cycle: number } |
  { kind: "gap"; through: number } |
  { kind: "incoming" | "outgoing" | "reset" } |
  { kind: "credit"; source: CreditSource }
);
interface History {
  from: number;
  until: number;
  window: Window;
  windows: Window[];
  details: Detail[];
  latest: [number, number] | null;
  forecast: { status: "uncertain" | "exhausted" } | { status: "estimate"; at: number };
  switchThreshold: number | null;
  partial: boolean;
}

type Cursor = { at: number; id: string };
type Switch = Cursor & {
  service: Service;
  account: string | null;
  target: string | null;
  reason: "named" | "strategy" | "automatic" | "primaryReturn" | "recovery" | "external";
  trigger?: { window: string; used: number; threshold: number };
};
export type SwitchPage = [number, { records: Switch[]; next: Cursor | null }];

export function historyTime(at: number, timeZone?: string) {
  return new Intl.DateTimeFormat(lang === "en" ? "en-GB" : lang, {
    day: "numeric", month: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23", timeZoneName: "shortOffset", timeZone,
  }).format(at * 1000);
}

type Range = "day" | "week" | "month";

export function axisLabel(at: number, range: Range) {
  if (range === "day") return hhmm(at);
  if (range === "month") return dayMonth(at);
  return `${new Intl.DateTimeFormat(locale(), { weekday: "short" }).format(at * 1000)}, ${dayMonth(at)}`;
}

const percent = (value: number) => new Intl.NumberFormat(lang, { maximumFractionDigits: 1 }).format(value);

function windowLabel(window: Window, index: number, masked: boolean) {
  const period = window.band === "fiveHour" ? t("table.h5") : window.band === "weekly" ? t("table.weekly") : "";
  if (!window.scope && period) return period;
  const label = !masked && typeof window.scope === "string"
    ? window.scope[0].toUpperCase() + window.scope.slice(1)
    : t("history.reported", { n: index + 1 });
  return period ? `${period} · ${label}` : label;
}

function description(detail: Detail) {
  if (detail.kind === "point") return t("history.point", { used: percent(detail.used) });
  if (detail.kind === "credit") return t(`history.${detail.source}`);
  return t(`history.${detail.kind}`);
}

function detailTime(detail: Detail) {
  const start = historyTime(detail.at);
  return detail.kind === "gap" && detail.through > detail.at ? `${start} – ${historyTime(detail.through)}` : start;
}

const startOf = (history: History, range: Range) => range === "day"
  ? history.details.reduce((earliest, detail) => Math.min(earliest, detail.at), Math.max(history.from, history.until - 30 * 60))
  : Math.min(history.from, ...history.details.map(detail => detail.at));
const plotX = (at: number, start: number, end: number) => 2 + 676 * Math.max(0, Math.min(1, (at - start) / Math.max(1, end - start)));
const plotY = (used: number) => 4 + 152 * (1 - Math.max(0, Math.min(100, used)) / 100);

function plotLine(history: History, x: (at: number) => number) {
  const gaps = history.details.filter(detail => detail.kind === "gap");
  const points = history.details.filter(detail => detail.kind === "point");
  const joins = points.map((point, index) => {
    const last = points[index - 1];
    return last?.cycle === point.cycle &&
      !gaps.some(gap => gap.at < point.at && gap.through > last.at);
  });
  const path = points.map((point, index) => `${joins[index] ? "L" : "M"}${x(point.at)},${plotY(point.used)}`).join(" ");
  return { points, joins, path };
}

function HistoryPlot({ history, service, selected, forecastAt, range }: {
  history: History; service: Service; selected?: Detail; forecastAt?: number; range: Range;
}) {
  const start = startOf(history, range);
  const end = Math.max(history.until, forecastAt ?? history.until);
  const x = (at: number) => plotX(at, start, end);
  const y = plotY;
  const { points, joins, path } = plotLine(history, x);
  const latest = history.latest;
  const cross = selected ? x(selected.at) : null;
  const axisTime = (at: number) => axisLabel(at, range);
  return <div className="history-plot" aria-hidden="true">
    <div className="history-axis"><span>100%</span><span>50%</span><span>0%</span></div>
    <svg className="history-chart" viewBox="0 0 680 160" preserveAspectRatio="none" style={{ color: `var(--${service})` }}>
      {[100, 50, 0].map(used => <line key={used} className="chart-grid" x1="2" x2="678" y1={y(used)} y2={y(used)} />)}
      {history.switchThreshold != null && <line className="chart-threshold" x1="2" x2="678" y1={y(history.switchThreshold)} y2={y(history.switchThreshold)} />}
      {history.details.filter(detail => detail.kind === "incoming" || detail.kind === "outgoing").map((event, i) => {
        const position = x(event.at);
        const outgoing = event.kind === "outgoing";
        const base = outgoing ? 4 : 156;
        return <g key={i} className={outgoing ? "chart-outgoing" : "chart-incoming"}>
          <line className="chart-event" x1={position} x2={position} y1="4" y2="156" />
          <path d={`M${position - 4},${base} h8 l-4,${outgoing ? 7 : -7} z`} />
          <title>{description(event)} · {detailTime(event)}</title>
        </g>;
      })}
      <path className="chart-usage" d={path} />
      {points.map((point, i) => !joins[i] && !joins[i + 1] &&
        <ellipse key={i} cx={x(point.at)} cy={y(point.used)} rx="1.7" ry="1.7" fill="currentColor" />)}
      {forecastAt != null && latest && <line className="chart-projection" x1={x(latest[0])} y1={y(latest[1])} x2={x(forecastAt)} y2={y(100)} />}
      {cross != null && <line className="chart-selection" x1={cross} x2={cross} y1="4" y2="156" />}
    </svg>
    <div className="history-time-axis">
      {[0, 1, 2, 3, 4].map(tick => <span key={tick}>{axisTime(start + (end - start) * tick / 4)}</span>)}
    </div>
  </div>;
}

type Peer = { id: string; name: string; series: number };
type Segment = { from: number; to: number; id: string | null };
type Entry<T> = { Ok: T } | { Err: unknown };

const RANGE_SECONDS = { day: 86400, week: 7 * 86400, month: 30 * 86400 };

function activeSegments(records: Switch[], start: number, end: number): Segment[] {
  const sorted = [...records].sort((a, b) => a.at - b.at);
  const earlier = sorted.filter(record => record.at < start);
  const before = earlier[earlier.length - 1];
  const inside = sorted.filter(record => record.at >= start && record.at <= end);
  if (!inside.length) return [{ from: start, to: end, id: before?.target ?? null }];
  return [{ from: start, to: inside[0].at, id: before?.target ?? inside[0].account },
    ...inside.map((record, i) => ({ from: record.at, to: inside[i + 1]?.at ?? end, id: record.target }))];
}

function MultiPlot({ lines, peers, segments, threshold, start, end, current, range }: {
  lines: { peer: Peer; history: History }[]; peers: Peer[]; segments: Segment[]; threshold: number | null; start: number; end: number; current?: string; range: Range;
}) {
  const [hover, setHover] = useState<number | null>(null);
  const x = (at: number) => plotX(at, start, end);
  const step = Math.max(1, Math.round((end - start) / 50));
  const fraction = hover == null ? 0 : (hover - start) / Math.max(1, end - start);
  const share = (at: number) => `${(100 * Math.max(0, Math.min(1, (at - start) / Math.max(1, end - start)))).toFixed(3)}%`;
  const activeId = hover == null ? undefined : segments.find(segment => hover >= segment.from && hover < segment.to)?.id
    ?? (hover >= end ? segments[segments.length - 1]?.id : undefined);
  const active = peers.find(peer => peer.id === activeId);
  const axisTime = (at: number) => axisLabel(at, range);
  const move = (event: React.PointerEvent<HTMLDivElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    if (box.width > 0) setHover(start + (end - start) * Math.max(0, Math.min(1, (event.clientX - box.left) / box.width)));
  };
  const key = (event: React.KeyboardEvent) => {
    const now = hover ?? end;
    const next = event.key === "ArrowLeft" ? now - step : event.key === "ArrowRight" ? now + step
      : event.key === "Home" ? start : event.key === "End" ? end : null;
    if (event.key === "Escape") setHover(null);
    if (next == null) return;
    event.preventDefault();
    setHover(Math.max(start, Math.min(end, next)));
  };
  return <div className="history-plot history-multi">
    <div className="history-axis" aria-hidden="true"><span>100%</span><span>50%</span><span>0%</span></div>
    <div className="history-canvas" role="group" tabIndex={0} aria-label={t("history.title")}
      onPointerMove={move} onPointerDown={move} onPointerLeave={() => setHover(null)}
      onFocus={() => setHover(value => value ?? end)} onBlur={() => setHover(null)} onKeyDown={key}>
      <svg className="history-chart" viewBox="0 0 680 160" preserveAspectRatio="none" aria-hidden="true">
        {[100, 50, 0].map(used => <line key={used} className="chart-grid" x1="2" x2="678" y1={plotY(used)} y2={plotY(used)} />)}
        {threshold != null && <line className="chart-threshold" x1="2" x2="678" y1={plotY(threshold)} y2={plotY(threshold)} />}
        {[...lines].sort((a, b) => Number(a.peer.id === current) - Number(b.peer.id === current)).map(({ peer, history }) =>
          <path key={peer.id} className="chart-usage" data-series={peer.series} data-current={peer.id === current || undefined} d={plotLine(history, x).path} />)}
        {hover != null && <line className="chart-selection" x1={x(hover)} x2={x(hover)} y1="4" y2="156" />}
      </svg>
      <div className="history-band" aria-hidden="true">
        {segments.map((segment, i) => <span key={i} data-series={peers.find(peer => peer.id === segment.id)?.series ?? "none"}
          style={{ left: share(segment.from), width: `calc(${share(segment.to)} - ${share(segment.from)})` }} />)}
      </div>
      {hover != null && <div className="history-tip" role="status" style={{ left: share(hover), transform: fraction > 0.6 ? "translateX(-100%)" : undefined }}>
        <strong>{historyTime(hover)}</strong>
        {lines.map(({ peer, history }) => {
          const used = plotLine(history, x).points.filter(point => point.at <= hover).pop()?.used;
          return <span key={peer.id}><i data-series={peer.series} />{peer.name}: {used == null ? "–" : `${percent(used)}%`}</span>;
        })}
        {active && <span>{t("history.activeAt", { name: active.name })}</span>}
      </div>}
    </div>
    <div className="history-time-axis" aria-hidden="true">
      {[0, 1, 2, 3, 4].map(tick => <span key={tick}>{axisTime(start + (end - start) * tick / 4)}</span>)}
    </div>
  </div>;
}

export function AccountHistory({ account, takenAt, showForecast = false, accounts = [] }: {
  account: AccountView; takenAt: number; showForecast?: boolean; accounts?: AccountView[];
}) {
  const [range, setRange] = useState<"day" | "week" | "month">("day");
  const [window, setWindow] = useState("");
  const [plain, setPlain] = useState<History | null>();
  const [many, setMany] = useState<Record<string, History | null> | null>();
  const [switches, setSwitches] = useState<Switch[]>([]);
  const [off, setOff] = useState<string[]>([]);
  const [windows, setWindows] = useState<Window[]>([]);
  const [index, setIndex] = useState("");
  const [forecast, setForecast] = useState(showForecast);
  const [retry, setRetry] = useState(0);
  const { service } = account;
  const id = account.provider?.id;
  const peers: Peer[] = accounts.filter(a => a.service === service && a.saved && a.provider?.id)
    .map((a, series) => ({ id: a.provider!.id!, name: a.provider?.alias || a.email, series: series % 8 }));
  const peerKey = peers.map(peer => peer.id).join(",");
  const multi = showForecast && peers.length > 1;
  const picked = peers.filter(peer => !off.includes(peer.id));
  const one = multi && picked.length === 1 ? picked[0] : null;
  useEffect(() => {
    if (multi) return;
    let active = true;
    call<History>("get_account_history", { service, id, range, window: window ? JSON.parse(window) : null })
      .then(value => {
        if (!active) return;
        setPlain(value ?? null);
        if (value) setWindows(value.windows);
      }, () => { if (active) setPlain(null); });
    return () => { active = false; };
  }, [multi, service, id, range, window, takenAt, retry]);
  useEffect(() => {
    if (!multi) return;
    let active = true;
    call<[string, Entry<History>][]>("get_accounts_history", { service, ids: peerKey.split(","), range, window: window ? JSON.parse(window) : null })
      .then(entries => {
        if (!active) return;
        if (!Array.isArray(entries)) { setMany(null); return; }
        const byId = Object.fromEntries(entries.map(([key, entry]) => [key, "Ok" in entry ? entry.Ok : null]));
        setMany(byId);
        const first = Object.values(byId).find(Boolean);
        if (first) setWindows(first.windows);
      }, () => { if (active) setMany(null); });
    return () => { active = false; };
  }, [multi, service, peerKey, range, window, takenAt, retry]);
  useEffect(() => {
    if (!multi) return;
    let active = true;
    (async () => {
      const found: Switch[] = [];
      let page: SwitchPage | undefined;
      for (let i = 0; i < 50; i++) {
        page = await call<SwitchPage>("get_switch_journal", { cursor: page?.[1].next ?? null, until: page?.[0] ?? null });
        found.push(...page[1].records.filter(record => record.service === service));
        if (!page[1].next || found.some(record => record.at < takenAt - RANGE_SECONDS[range])) break;
      }
      if (active) setSwitches(found);
    })().catch(() => { if (active) setSwitches([]); });
    return () => { active = false; };
  }, [multi, service, range, takenAt]);
  const grouped = multi && !one;
  const result = grouped ? undefined : multi ? many && (many[one!.id] ?? null) : plain;
  const loading = grouped ? many === undefined : result === undefined;
  const failed = grouped ? many === null : result === null;
  const wanted = window || JSON.stringify(windows[0]);
  const usable = (peer: Peer) => {
    const history = many?.[peer.id];
    return history && JSON.stringify(history.window) === wanted && history.details.some(detail => detail.kind === "point") ? history : null;
  };
  const lines = picked.flatMap(peer => { const history = usable(peer); return history ? [{ peer, history }] : []; });
  const groupThreshold = lines.map(line => line.history.switchThreshold).find(value => value != null) ?? null;
  const toggle = (peerId: string) => setOff(list => list.includes(peerId) ? list.filter(item => item !== peerId)
    : list.length + 1 < peers.length ? [...list, peerId] : list);
  const start = Math.min(...lines.map(line => startOf(line.history, range)));
  const end = Math.max(...lines.map(line => line.history.until));
  const selectedWindow = result ? JSON.stringify(result.window) : window || JSON.stringify(windows[0]);
  const selected = index === "" ? undefined : result?.details[Number(index)];
  const forecastAt = forecast && result?.forecast.status === "estimate" ? result.forecast.at : undefined;
  const threshold = result?.switchThreshold;
  const latest = result?.latest;
  const switchAt = forecastAt != null && latest && threshold != null && latest[1] < threshold && threshold < 100
    ? latest[0] + (forecastAt - latest[0]) * (threshold - latest[1]) / (100 - latest[1]) : null;
  const reset = () => { setPlain(undefined); setMany(undefined); setIndex(""); };
  const chooseWindow = (value: string) => { setWindow(value); reset(); };
  const standard = windows.filter(option => !option.scope && option.band !== "other");
  const scoped = windows.filter(option => !standard.includes(option));
  return <section className="history-panel" aria-label={t("history.title")}>
    <header className="history-heading">
      <h2>{t("history.title")}</h2>
      <div className="history-controls">
        <span className="control-label" aria-hidden="true">{t("history.rangeLabel")}</span>
        <div className="segmented" role="group" aria-label={t("history.range")}>
          {(["day", "week", "month"] as const).map(period => <button key={period} type="button" className="btn small" aria-pressed={range === period}
            onClick={() => { if (range !== period) { setRange(period); reset(); } }}>
            {t(`history.${period}`)}
          </button>)}
        </div>
        {!!standard.length && <span className="control-label" aria-hidden="true">{t("history.windowLabel")}</span>}
        {!!standard.length && <div className="segmented" role="group" aria-label={t("history.window")}>
          {standard.map((option, i) => {
            const value = JSON.stringify(option);
            return <button key={value} type="button" className="btn small" aria-pressed={selectedWindow === value}
              onClick={() => { if (selectedWindow !== value) chooseWindow(value); }}>
              {windowLabel(option, i, !!account.presentationMasked)}
            </button>;
          })}
          {!!scoped.length && <select aria-label={t("history.models")} value={scoped.some(option => JSON.stringify(option) === selectedWindow) ? selectedWindow : ""}
            onChange={event => chooseWindow(event.target.value)}>
            <option value="" disabled>{t("history.models")}</option>
            {scoped.map((option, i) => <option key={JSON.stringify(option)} value={JSON.stringify(option)}>
              {windowLabel(option, i, !!account.presentationMasked)}
            </option>)}
          </select>}
        </div>}
      </div>
    </header>
    {multi && <div className="history-accounts" role="group" aria-label={t("history.accounts")}>
      <button type="button" className="btn small" aria-pressed={!off.length} onClick={() => setOff([])}>{t("history.all")}</button>
      {peers.map(peer => <button key={peer.id} type="button" className="btn small history-chip" aria-pressed={!off.includes(peer.id)} onClick={() => toggle(peer.id)}>
        <i data-series={peer.series} />{peer.name}
        {!!many && !usable(peer) && <small>{t("history.noData")}</small>}
      </button>)}
    </div>}
    {loading && <p role="status">{t("history.loading")}</p>}
    {failed && <p role="status">{t("history.unavailable")} <button className="btn small" onClick={() => { reset(); setRetry(attempt => attempt + 1); }}>{t("history.retry")}</button></p>}
    {grouped && many && <>
      {lines.length ? <MultiPlot lines={lines} peers={peers} segments={activeSegments(switches, start, end)} threshold={groupThreshold} start={start} end={end} current={id ?? undefined} range={range} />
        : <p role="status">{t("history.empty")}</p>}
      {!!lines.length && <div className="chart-footer" style={{ "--chart-ink": `var(--${service})` } as React.CSSProperties}>
        <div className="chart-key">
          <span className="band-key">{t("history.activeBand")}</span>
          {groupThreshold != null && <span className="threshold-key" title={t("history.switchThreshold", { used: percent(groupThreshold) })}>{t("history.switchPoint")}</span>}
        </div>
      </div>}
    </>}
    {result && <>
      {!!result.details.length && <HistoryPlot history={result} service={service} selected={selected} forecastAt={forecastAt} range={range} />}
      {!latest && <p role="status">{t("history.empty")}</p>}
      <div className="chart-footer" style={{ "--chart-ink": `var(--${service})` } as React.CSSProperties}>
        <div className="chart-key">
          <span className="usage-key">{t("history.usage")}</span>
          <button type="button" className="forecast-key" aria-pressed={forecast} onClick={() => setForecast(value => !value)}>{t("history.forecast")}</button>
          <SettingHelp text={t("history.forecastHelp")} label={t("history.forecast")} defaultValue={t(showForecast ? "setting.enabled" : "history.hidden")}
            currentValue={t(forecast ? "setting.enabled" : "history.hidden")} />
          {result.details.some(detail => detail.kind === "incoming") && <span className="incoming-key">{t("history.incoming")}</span>}
          {result.details.some(detail => detail.kind === "outgoing") && <span className="outgoing-key">{t("history.outgoing")}</span>}
          {threshold != null && <span className="threshold-key" title={t("history.switchThreshold", { used: percent(threshold) })}>{t("history.switchPoint")}</span>}
        </div>
        {forecast && <p className="chart-estimate" role="status"
          title={forecastAt != null ? t("history.estimate", { time: historyTime(forecastAt) }) : undefined}>
          {switchAt != null && threshold != null ? t("history.switchEstimate", { used: percent(threshold), time: hhmm(switchAt) })
            : forecastAt != null ? t("history.estimate", { time: hhmm(forecastAt) })
            : t(result.forecast.status === "exhausted" ? "history.exhausted" : "history.uncertain")}
        </p>}
      </div>
      {result.partial && <p className="chart-gap">{t("history.partial")}</p>}
      {!!result.details.length && <details className="chart-readings">
        <summary>{t("history.readings")}{result.partial && <span title={t("history.partial")}> · {t("history.incomplete")}</span>}</summary>
        {latest && <p>{t("history.latest", { used: percent(latest[1]), time: historyTime(latest[0]) })}</p>}
        <select aria-label={t("history.detail")} value={index} onChange={event => setIndex(event.target.value)}>
          <option value="">{t("history.detail")}</option>
          {result.details.map((detail, i) => <option value={i} key={i}>{detailTime(detail)} · {description(detail)}</option>)}
        </select>
        {selected && <p role="status"><strong>{description(selected)}</strong> ? {detailTime(selected)}</p>}
      </details>}
    </>}
  </section>;
}

function endpointName(record: Switch, id: string | null, accounts: AccountView[]) {
  if (!id) return null;
  const known = accounts.find(account => account.service === record.service && account.saved && account.provider?.id === id);
  return known ? known.provider?.alias || known.email : null;
}

function flapSummary(record: Switch, count: number, accounts: AccountView[]) {
  const name = (id: string | null) => endpointName(record, id, accounts) ?? t(id ? "history.removedAccount" : "history.unknownAccount");
  const [a, b] = [name(record.account), name(record.target)];
  return <span className="flap-line">
    <b className="flap-badge" aria-hidden="true">⇄</b><span className="flap-name" title={a}>{a}</span><span aria-hidden="true">↔</span><span className="flap-name" title={b}>{b}</span>
    <span className="flap-count">{t("history.flap", { n: count })}</span>
  </span>;
}

export function switchSummary(record: Switch, accounts: AccountView[]) {
  const line = switchLine(record, accounts);
  const trigger = record.trigger;
  if (!trigger) return line;
  const masked = accounts.length === 0 || accounts.some(account => account.presentationMasked);
  const window = trigger.window === "5h" ? t("ui.h5") : trigger.window === "weekly" ? t("ui.weekly") : masked ? t("details.unknown") : usageWindowLabel(trigger.window);
  return `${line} · ${window.replace(/ /g, " ").replace(/-/g, "‑")} ${Math.round(trigger.used)}%`;
}

function switchLine(record: Switch, accounts: AccountView[]) {
  const source = endpointName(record, record.account, accounts);
  const target = endpointName(record, record.target, accounts);
  if (!source && target) return t("history.switchTo", { target });
  if (source && !target && !record.target) return t("history.switchFrom", { source });
  return t("history.switchLine", {
    source: source ?? t(record.account ? "history.removedAccount" : "history.unknownAccount"),
    target: target ?? t(record.target ? "history.removedAccount" : "history.unknownAccount"),
  });
}

type Grouped = Switch & { count: number; first: Switch };

export function groupSameMinute(records: Switch[]): Grouped[] {
  const grouped: Grouped[] = [];
  for (const record of records) {
    const last = grouped[grouped.length - 1];
    const previous = last?.first;
    const reversal = previous && previous.service === record.service && previous.reason === record.reason
      && Math.floor(previous.at / 60) === Math.floor(record.at / 60)
      && record.account != null && record.target != null && record.account !== record.target
      && record.account === previous.target && record.target === previous.account;
    if (last && reversal && !last.trigger && !record.trigger) {
      last.count++;
      last.first = record;
    } else grouped.push({ ...record, count: 1, first: record });
  }
  return grouped;
}

export function SwitchJournal({ accounts, services }: { accounts: AccountView[]; services: readonly Service[] }) {
  const [pages, setPages] = useState<SwitchPage[]>([]);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState(false);
  const last = pages[pages.length - 1];
  function request(page?: SwitchPage) {
    return call<SwitchPage>("get_switch_journal", { cursor: page?.[1].next ?? null, until: page?.[0] ?? null });
  }
  useEffect(() => {
    let alive = true;
    request().then(page => { if (alive) setPages([page]); }, () => { if (alive) setError(true); })
      .finally(() => { if (alive) setBusy(false); });
    return () => { alive = false; };
  }, []);
  const load = async () => {
    setBusy(true);
    setError(false);
    try {
      const page = await request(last);
      setPages(previous => [...previous, page]);
    } catch { setError(true); }
    finally { setBusy(false); }
  };
  const records = groupSameMinute(pages.flatMap(([, page]) => page.records).filter(record => services.includes(record.service)));
  return <section className="history-panel" aria-label={t("history.journal")}>
    <h2>{t("history.journal")}</h2>
    {busy && <p role="status">{t("history.loading")}</p>}
    {error && <p role="status">{t("history.unavailable")} <button className="btn small" onClick={() => void load()}>{t("history.retry")}</button></p>}
    {!busy && !error && !records.length && !last?.[1].next && <p>{t("history.noSwitches")}</p>}
    {!!records.length && <ol className="switch-entries">
      {records.map((record, index) => {
        const date = dayMonth(record.at);
        const previous = records[index - 1];
        const showDate = !previous || dayMonth(previous.at) !== date;
        const showGroup = showDate || previous?.service !== record.service;
        return <li key={record.id}>
          {showGroup && <strong className="switch-date">{showDate && `${date} · `}{serviceName(record.service)}</strong>}
          <time title={historyTime(record.at)} dateTime={new Date(record.at * 1000).toISOString()}>{hhmm(record.at)}</time>
          <span>{record.count > 1 ? flapSummary(record.first, record.count, accounts) : switchSummary(record.first, accounts)}</span>
          <span className="quiet">{t(`history.${record.reason}`)}</span>
        </li>;
      })}
    </ol>}
    {last?.[1].next && !error && <button className="btn small" disabled={busy} onClick={() => void load()}>{t("history.more")}</button>}
  </section>;
}
