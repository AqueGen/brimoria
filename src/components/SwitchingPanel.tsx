import { useEffect, useRef, useState, type ReactNode } from "react";
import { t } from "../i18n";
import type { Policy, Preview, SettingsView } from "../state/automation";
import { call } from "../state/tauri";
import type { AccountView, Service } from "../state/types";
import type { Mutation } from "../state/useMutation";
import { decisionText } from "./automationText";
import { SettingHelp } from "./SettingHelp";
import { strategyLabel } from "./SwitchingStatus";

const strategies = ["in-order", "best", "consume-first"] as const;

export function SwitchingPanel({ service, view, accounts, masked, takenAt, orderRevision, locked, mutation, onView, onClose, onOpenSettings, footer }: {
  service: Service; view: SettingsView; accounts: AccountView[]; masked: boolean; takenAt: number; orderRevision?: number; locked: boolean; mutation: Mutation;
  onView: (view: SettingsView) => void; onClose: () => void; onOpenSettings: () => void; footer?: ReactNode;
}) {
  const { effective } = view;
  const [draft, setDraft] = useState<string | null>(null);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [failed, setFailed] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const pending = mutation.pending === `settings:${service}`;
  const disabled = locked || pending;

  useEffect(() => {
    let current = true;
    call<Preview>("preview_automation", { service }).then(result => { if (current) setPreview(result); }, () => {});
    return () => { current = false; };
  }, [service, view, takenAt, orderRevision]);

  useEffect(() => {
    const key = (event: KeyboardEvent) => { if (event.key === "Escape") onClose(); };
    const outside = (event: MouseEvent) => {
      const target = event.target as Element;
      if (!ref.current?.contains(target) && !target.closest(".switching-edit")) onClose();
    };
    document.addEventListener("keydown", key);
    document.addEventListener("mousedown", outside);
    return () => { document.removeEventListener("keydown", key); document.removeEventListener("mousedown", outside); };
  }, [onClose]);

  const save = (key: "baseThreshold" | "strategy" | "cadenceSeconds" | "cooldownSeconds", value: Policy[typeof key]) => {
    if (disabled) return;
    void mutation.run(`settings:${service}`, async () => {
      setFailed(false);
      try {
        onView(await call<SettingsView>("update_automation_settings", { service, revision: view.revision, change: { op: "set", key, value } }));
      } catch {
        setFailed(true);
        try { onView(await call<SettingsView>("get_automation_settings", { service })); } catch { setFailed(true); }
      }
      setDraft(null);
    });
  };
  const value = draft ?? String(effective.baseThreshold);
  const parsed = Number(value);
  const valid = value !== "" && Number.isFinite(parsed) && parsed >= 40 && parsed <= 99.9;
  const commit = () => { if (valid && parsed !== effective.baseThreshold) save("baseThreshold", parsed); else setDraft(null); };
  const label = t("setting.baseThreshold");
  const help = (key: "baseThreshold" | "strategy" | "cadenceSeconds" | "cooldownSeconds", text: (policy: Policy) => string) =>
    <SettingHelp label={t(`setting.${key}`)} text={t(`help.${key}`)} defaultValue={text(view.defaults)} currentValue={text(effective)} switching={service} />;

  return <div className="switching-panel" ref={ref} role="group" aria-label={t("ui.switchingPanel")}>
    <div className="switching-row"><span>{label}{help("baseThreshold", policy => `${policy.baseThreshold}%`)}</span>
      <span className="setting-inputs">
        <input type="range" min={40} max={99.9} step={0.1} value={valid ? parsed : effective.baseThreshold} aria-label={label} disabled={disabled}
          onChange={event => setDraft(event.target.value)} onPointerUp={commit} onKeyUp={commit} onBlur={commit} />
        <span className="numeric-setting"><input type="number" min={40} max={99.9} step="any" aria-label={label} value={value} disabled={disabled}
          aria-invalid={!valid || undefined} onChange={event => setDraft(event.target.value)} onBlur={commit}
          onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }} /><span>%</span></span>
      </span></div>
    <div className="switching-row"><span>{t("setting.strategy")}{help("strategy", policy => strategyLabel(policy.strategy))}</span>
      <div className="segmented" role="group" aria-label={t("setting.strategy")}>
        {strategies.map(strategy => <button key={strategy} type="button" className="btn small" disabled={disabled} aria-pressed={effective.strategy === strategy}
          onClick={() => { if (effective.strategy !== strategy) save("strategy", strategy); }}>{t(strategy === "best" ? "ui.mostRoom" : strategy === "in-order" ? "strategy.in-order" : "strategy.consume-first")}</button>)}
      </div></div>
    <p className="quiet switching-explain">{t(`strategy.explain.${effective.strategy}`)}</p>
    {(["cadenceSeconds", "cooldownSeconds"] as const).map(key => <TimingRow key={key} name={key} value={effective[key]} disabled={disabled} save={value => save(key, value)}
      help={help(key, policy => t("ui.secondsShort", { n: policy[key] }))} />)}
    {failed && <p className="err" role="alert">{t("setting.saveFailed")}</p>}
    {preview && <p className="quiet switching-preview">{decisionText(preview.decision, accounts, masked)}</p>}
    <div className="switching-footer"><button type="button" className="text-button" onClick={onOpenSettings}>{t("ui.allSwitching")}</button>{footer}</div>
  </div>;
}

const limits = { cadenceSeconds: [15, 3600], cooldownSeconds: [0, 86400] } as const;

function TimingRow({ name, value, disabled, save, help }: { name: keyof typeof limits; value: number; disabled: boolean; save: (value: number) => void; help: ReactNode }) {
  const [draft, setDraft] = useState<string | null>(null);
  const [min, max] = limits[name];
  const text = draft ?? String(value);
  const parsed = Number(text);
  const valid = text !== "" && Number.isInteger(parsed) && parsed >= min && parsed <= max;
  const commit = () => { if (valid && parsed !== value) save(parsed); setDraft(null); };
  return <div className="switching-row"><span>{t(`setting.${name}`)}{help}</span>
    <input type="number" min={min} max={max} step={1} aria-label={t(`setting.${name}`)} value={text} disabled={disabled} aria-invalid={!valid || undefined}
      onChange={event => setDraft(event.target.value)} onBlur={commit} onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }} /></div>;
}
