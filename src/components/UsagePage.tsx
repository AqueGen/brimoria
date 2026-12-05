import { useEffect, useState } from "react";
import { lang, t, tn } from "../i18n";
import { call } from "../state/tauri";
import type { AccountView, Service } from "../state/types";
import { serviceName } from "./automationText";
import { dayMonth, hhmm } from "./format";
import { SettingHelp } from "./SettingHelp";

type Period = "day" | "week" | "month";

interface Kinds { total: number; input: number; cacheWrite: number; cacheRead: number; output: number; reasoning: number }
export interface TokenUsage {
  buckets: { start: number; perAccount: Record<string, Kinds> }[];
  projects: { path: string; label: string; total: number }[];
  otherTotal: number;
  totals: Record<string, Kinds>;
  progress: { done: number; total: number; bytes: number; running: boolean; indexed: boolean };
  folderFound: boolean;
  folder: string;
}

const kindKeys = ["input", "cacheWrite", "output", "reasoning", "cacheRead"] as const;
const shades = 8;

export const compact = (value: number) =>
  new Intl.NumberFormat(lang === "en" ? "en-GB" : lang, { notation: "compact", maximumFractionDigits: 1 }).format(value);

export function UsagePage({ accounts, services }: { accounts: AccountView[]; services: readonly Service[] }) {
  const [choice, setChoice] = useState<Service>();
  const service = choice && services.includes(choice) ? choice : services[0];
  const [range, setRange] = useState<Period>("week");
  const [hidden, setHidden] = useState<string[]>([]);
  const [project, setProject] = useState<string>();
  const [data, setData] = useState<TokenUsage | null>();
  const [retry, setRetry] = useState(0);
  const [active, setActive] = useState<number>();
  const saved = accounts.filter(a => a.service === service && a.saved && a.provider?.id);
  const ids = saved.map(a => a.provider!.id!);
  const extra = ["untracked", "unknown", "other"] as const;
  const isExtra = (key: string): key is typeof extra[number] => (extra as readonly string[]).includes(key);
  const candidates = [...ids, ...extra];
  const shown = candidates.filter(key => !hidden.includes(key));
  const filter = hidden.some(key => candidates.includes(key)) ? shown : null;
  const filterKey = JSON.stringify(filter);
  const running = data?.progress.running === true;

  useEffect(() => {
    if (!service) return;
    let current = true;
    const load = () => call<TokenUsage>("get_token_usage", { service, range, accounts: filter, project: project ?? null })
      .then(value => { if (current) setData(value ?? null); }, () => { if (current) setData(null); });
    void load();
    const timer = running ? setInterval(() => void load(), 2000) : undefined;
    return () => { current = false; clearInterval(timer); };
  }, [service, range, filterKey, project, retry, running]);

  if (!service) return <><h1 className="page-title">{t("nav.usage")}</h1><p className="empty-card">{t("nav.noHistory")}</p></>;

  const colour = (key: string) => {
    const at = ids.indexOf(key);
    return at < 0 ? "var(--usage-grey)" : `var(--usage-${at % shades})`;
  };
  const name = (key: string) => {
    if (isExtra(key)) return t(`usage.${key}`);
    const account = saved.find(a => a.provider!.id === key);
    return account ? account.provider?.alias ?? account.email : t("usage.removed");
  };
  const choose = (next: Service) => { setChoice(next); setData(undefined); setProject(undefined); setHidden([]); setActive(undefined); };
  const buckets = data?.buckets ?? [];
  const peak = Math.max(1, ...buckets.map(b => Object.values(b.perAccount).reduce((sum, k) => sum + k.total, 0)));
  const slot = buckets.length ? 676 / buckets.length : 0;
  const stamp = (start: number) => range === "day" ? hhmm(start) : dayMonth(start);
  const hasData = !!data && Object.values(data.totals).some(k => k.total > 0 || k.cacheRead > 0);
  const projectPeak = Math.max(1, ...(data?.projects.map(p => p.total) ?? []), data?.otherTotal ?? 0);
  const detail = active === undefined ? undefined : buckets[active];
  const rows = Object.keys(data?.totals ?? {}).filter(key => !hidden.includes(key));
  const empty = { total: 0, input: 0, cacheWrite: 0, cacheRead: 0, output: 0, reasoning: 0 };

  return <>
    <h1 className="page-title">{t("nav.usage")}</h1>
    <section className="history-panel usage-panel" aria-label={t("usage.title")}>
      <header className="history-heading">
        <h2>{t("usage.title")}</h2>
        <div className="history-controls">
          {services.length > 1 && <div className="segmented" role="group" aria-label={t("nav.provider")}>
            {services.map(item => <button key={item} type="button" className="btn small" aria-pressed={service === item}
              onClick={() => { if (item !== service) choose(item); }}>{serviceName(item)}</button>)}
          </div>}
          <div className="segmented" role="group" aria-label={t("history.range")}>
            {(["day", "week", "month"] as const).map(period => <button key={period} type="button" className="btn small" aria-pressed={range === period}
              onClick={() => { if (range !== period) { setRange(period); setActive(undefined); } }}>{t(`history.${period}`)}</button>)}
          </div>
          <SettingHelp label={t("history.range")} text={t("usage.rangeHelp")} defaultValue={t("history.week")} currentValue={t(`history.${range}`)} />
        </div>
      </header>
      {data === undefined && <p role="status">{t("history.loading")}</p>}
      {data === null && <p role="status">{t("usage.unavailable")} <button type="button" className="btn small" onClick={() => { setData(undefined); setRetry(n => n + 1); }}>{t("history.retry")}</button></p>}
      {data && !data.folderFound && <p role="status">{t("usage.noLogs", { folder: data.folder })}</p>}
      {data && running && <div role="status" className="usage-progress">
        <p>{tn("usage.reading", data.progress.total, { done: data.progress.done })}</p>
        <progress max={Math.max(1, data.progress.total)} value={data.progress.done} />
      </div>}
      {data && data.folderFound && <>
        <div className="chart-key usage-accounts" role="group" aria-label={t("usage.accounts")}>
          {candidates.filter(key => ids.includes(key) || data.totals[key] || hidden.includes(key))
            .sort((a, b) => Number(!data.totals[a]?.total) - Number(!data.totals[b]?.total)).map(key => <button key={key} type="button" className="usage-chip" data-empty={!data.totals[key]?.total || undefined}
            aria-pressed={!hidden.includes(key)} onClick={() => setHidden(list => list.includes(key) ? list.filter(k => k !== key) : [...list, key])}>
            <span className="usage-swatch" style={{ background: colour(key) }} />{name(key)}
            <span className="usage-chip-total">{compact(data.totals[key]?.total ?? 0)}</span>
          </button>)}
        </div>
        {!hasData && !running && <p role="status">{t("usage.empty")}</p>}
        <svg className="history-chart usage-chart" viewBox="0 0 680 160" preserveAspectRatio="none" role="group" aria-label={t("usage.chart")}>
          <line className="chart-grid" x1="0" x2="680" y1="156" y2="156" />
          {buckets.map((bucket, i) => {
            let top = 156;
            const total = Object.values(bucket.perAccount).reduce((sum, k) => sum + k.total, 0);
            const x = 2 + i * slot + slot * 0.15;
            return <g key={bucket.start} className="usage-bar" tabIndex={0} role="img" data-active={active === i || undefined}
              aria-label={`${stamp(bucket.start)}: ${compact(total)}`}
              onMouseEnter={() => setActive(i)} onFocus={() => setActive(i)} onMouseLeave={() => setActive(undefined)} onBlur={() => setActive(undefined)}>
              <rect x={2 + i * slot} y="0" width={slot} height="156" fill="transparent" />
              {Object.entries(bucket.perAccount).filter(([, k]) => k.total > 0).map(([key, k]) => {
                const height = 152 * k.total / peak;
                top -= height;
                return <rect key={key} x={x} y={top} width={slot * 0.7} height={height} fill={colour(key)} />;
              })}
            </g>;
          })}
        </svg>
        <div className="history-time-axis usage-axis"><span>{buckets.length ? stamp(buckets[0].start) : ""}</span><span>{buckets.length ? stamp(buckets[buckets.length - 1].start) : ""}</span></div>
        <div className="usage-detail" role="status" aria-live="polite">
          <span className="usage-detail-title">
            <strong>{detail ? stamp(detail.start) : t("usage.rangeTotal")}</strong>
            <SettingHelp label={t("usage.cacheRead")} text={t("usage.cacheHelp")} defaultValue={t("usage.cacheDefault")} />
          </span>
          {!!rows.length && <table className="usage-table">
            <thead><tr><th>{t("usage.accounts")}</th><th>{t("usage.total")}</th>{kindKeys.map(kind => <th key={kind}>{t(`usage.${kind}`)}</th>)}</tr></thead>
            <tbody>{rows.map(key => {
              const k = (detail ? detail.perAccount[key] : data.totals[key]) ?? empty;
              return <tr key={key}>
                <td title={name(key)}><span className="usage-swatch" style={{ background: colour(key) }} />{name(key)}</td>
                <td className="usage-total">{compact(k.total)}</td>
                {kindKeys.map(kind => <td key={kind} className={kind === "cacheRead" ? "usage-cache" : undefined}>{compact(k[kind])}</td>)}
              </tr>;
            })}</tbody>
          </table>}
        </div>
        <h3 className="usage-heading">{t("usage.projects")}</h3>
        {project && <p className="quiet">{t("usage.filtered", { project: data.projects.find(p => p.path === project)?.label ?? project })}</p>}
        <ul className="usage-projects">
          {data.projects.map(item => <li key={item.path}>
            <button type="button" aria-pressed={project === item.path} title={item.path}
              onClick={() => { setProject(current => current === item.path ? undefined : item.path); setActive(undefined); }}>
              <span className="usage-project-name">{item.label}</span>
              <span className="usage-project-bar"><span style={{ width: `${100 * item.total / projectPeak}%` }} /></span>
              <span className="usage-project-total">{compact(item.total)}</span>
            </button>
          </li>)}
          {data.otherTotal > 0 && <li>
            <span className="usage-project-row">
              <span className="usage-project-name">{t("usage.otherProjects")}</span>
              <span className="usage-project-bar"><span style={{ width: `${100 * data.otherTotal / projectPeak}%` }} /></span>
              <span className="usage-project-total">{compact(data.otherTotal)}</span>
            </span>
          </li>}
        </ul>
      </>}
    </section>
  </>;
}
