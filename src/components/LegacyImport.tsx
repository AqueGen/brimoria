import { useId, useState } from "react";
import { lang, t } from "../i18n";

type Source = "claudeBackup" | "codexBackup" | "cxswap";
type Outcome = "eligible" | "imported" | "skipped" | "unsupported" | "retryable" | "conflicts";
type Reason = "custody" | "unsafeEntries" | "changed" | "verification";
export interface LegacyView {
  id: string;
  sources: [Source, Record<Outcome | Reason, number>][];
}
export type LegacyIssue = "busy" | "changed" | "unavailable";
export const migrationIssue = (error: unknown): LegacyIssue =>
  error === "busy" || error === "changed" ? error : "unavailable";

export function LegacyImport({ view, summary, issue, loading, locked, onImport, onRetry, onClose }: {
  view?: LegacyView;
  summary: boolean;
  issue?: LegacyIssue;
  loading: boolean;
  locked: boolean;
  onImport: (id: string) => void;
  onRetry: () => void;
  onClose: () => void;
}) {
  const heading = useId();
  const [retired, setRetired] = useState(false);
  const rows = view?.sources.filter(([, counts]) => Object.values(counts).some(Boolean)) ?? [];
  const eligible = rows.some(([, counts]) => counts.eligible > 0);
  const retryable = rows.some(([, counts]) => counts.retryable > 0);
  const selected: Outcome[] = summary ? ["imported", "skipped", "unsupported", "retryable", "conflicts"] : ["eligible", "unsupported", "retryable"];
  const reasons: Reason[] = ["custody", "unsafeEntries", "changed", "verification"];
  const format = new Intl.NumberFormat(lang);
  return <section className="legacy-panel" aria-labelledby={heading} aria-busy={loading}>
    <h2 id={heading}>{t(summary ? "legacy.summary" : "legacy.title")}</h2>
    {loading && <p role="status">{t("legacy.working")}</p>}
    {issue && <p role="alert">{t(`legacy.error.${issue}`)}</p>}
    {!summary && eligible && <p>{t("legacy.explain")}</p>}
    {!loading && !issue && !rows.length && <p>{t("legacy.empty")}</p>}
    {!!rows.length && <ul className="legacy-sources">
      {rows.map(([source, counts]) => <li key={source}>
        <h3>{t(`legacy.source.${source}`)}</h3>
        <dl>
          {selected.filter(outcome => counts[outcome] > 0).map(outcome => <div key={outcome}>
            <dt>{t(`legacy.count.${outcome}`)}</dt><dd className="mono">{format.format(counts[outcome])}</dd>
          </div>)}
        </dl>
        {reasons.filter(reason => counts[reason] > 0).map(reason =>
          <p key={reason} className="quiet">{t(`legacy.reason.${reason}`)}</p>)}
      </li>)}
    </ul>}
    {!summary && eligible && <label className="legacy-confirm">
      <input type="checkbox" checked={retired} disabled={locked} onChange={event => setRetired(event.target.checked)} />
      {t("legacy.retired")}
    </label>}
    <div className="strip">
      {!summary && eligible && view && <button className="btn pri" disabled={locked || !retired} onClick={() => onImport(view.id)}>{t("legacy.import")}</button>}
      {(issue || retryable && (summary || !eligible)) && <button className="btn" disabled={locked} onClick={() => { setRetired(false); onRetry(); }}>{t("legacy.retry")}</button>}
      <button className="btn" disabled={locked} onClick={onClose}>{t(!summary && view && rows.length ? "legacy.skip" : "legacy.close")}</button>
    </div>
  </section>;
}
