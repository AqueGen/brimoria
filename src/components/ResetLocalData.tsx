import { useEffect, useRef, useState } from "react";
import { t } from "../i18n";
import { call } from "../state/tauri";

const resetIssues = ["busy", "recoveryRequired", "unsafePath", "unavailable", "incomplete"] as const;
type ResetIssue = typeof resetIssues[number];

export function ResetLocalData({ pending, onIncomplete, disabled }: {
  pending: boolean;
  onIncomplete: () => void;
  disabled?: boolean;
}) {
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [issue, setIssue] = useState<ResetIssue>();
  const opener = useRef<HTMLButtonElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  useEffect(() => { if (confirm) cancel.current?.focus(); }, [confirm]);

  const decline = () => {
    setConfirm(false);
    setIssue(undefined);
    requestAnimationFrame(() => opener.current?.focus());
  };
  const reset = async () => {
    setBusy(true);
    setIssue(undefined);
    try {
      await call("reset_local_data", { confirmed: true });
    } catch (error) {
      const code = resetIssues.find(code => code === error) ?? "unavailable";
      setIssue(code);
      setBusy(false);
      if (code === "incomplete") onIncomplete();
    }
  };

  return <section className="local-reset" aria-label={t("reset.title")} aria-busy={busy}>
    <h3>{t("reset.title")}</h3>
    {pending
      ? <p role="alert">{t("reset.incomplete")}</p>
      : <p className="quiet">{t("reset.description")}</p>}
    {issue && !(pending && issue === "incomplete") && <p className="err" role="alert">{t(`reset.${issue}`)}</p>}
    {busy && <p role="status">{t("reset.running")}</p>}
    {pending ? <button className="btn danger" type="button" disabled={busy} onClick={() => void reset()}>{t("reset.retry")}</button>
      : confirm ? <div className="discard-warning" onKeyDown={event => {
        if (event.key === "Escape" && !busy) decline();
      }}>
        <p>{t("reset.confirmation")}</p>
        <div className="strip">
          <button ref={cancel} className="btn small" type="button" disabled={busy} onClick={decline}>{t("row.cancel")}</button>
          <button className="btn small danger" type="button" disabled={disabled || busy} onClick={() => void reset()}>{t("reset.confirm")}</button>
        </div>
      </div> : <button ref={opener} className="btn danger" type="button" disabled={disabled || busy}
        onClick={() => { setConfirm(true); setIssue(undefined); }}>{t("reset.title")}</button>}
  </section>;
}
