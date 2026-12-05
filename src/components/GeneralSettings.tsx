import { useState } from "react";
import { t } from "../i18n";
import type { GeneralPreferences, usePresentation } from "../state/presentation";
import { SettingHelp } from "./SettingHelp";

type Field = keyof GeneralPreferences | "autostart";
type Edit = [Field, string | boolean | number[] | undefined];

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

export function parseReminderDays(text: string): number[] | undefined {
  if (!text.trim()) return [];
  const days = text.split(/[\s,;]+/).filter(Boolean).map(Number);
  if (!days.length) return undefined;
  if (days.length > 5 || days.some(day => !Number.isInteger(day) || day < 1 || day > 30) || new Set(days).size !== days.length) return undefined;
  return days.sort((a, b) => b - a);
}

export function GeneralSettings({ current, edit, recover }: ReturnType<typeof usePresentation>) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const [shortcut, setShortcut] = useState<string>();
  const [reminderDays, setReminderDays] = useState<string>();
  const [reminderError, setReminderError] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [undo, setUndo] = useState<{ revision: number; edits: Edit[] }>();
  const values = current.effective;
  const damaged = current.diagnostics.some(([, code]) => code === "damagedFile");
  const readOnly = current.diagnostics.some(([, code]) => ["damagedFile", "newerSchema", "unreadable"].includes(code));
  const run = async (operation: () => Promise<void>) => {
    setPending(true);
    setError(undefined);
    try {
      await operation();
    } catch (reason) {
      setError(reason === "busy" ? t("setting.busy") : reason === "revisionConflict" || reason === "invalidValue" || reason === "autostartUnavailable" || reason === "shortcutConflict" || reason === "shortcutUnavailable"
        ? t(`general.${reason}`) : t("general.saveFailed"));
    } finally {
      setPending(false);
    }
  };
  const currentValue = (key: Field) => key === "autostart" ? current.autostart : values[key];
  const defaultValue = (key: Field) => key === "autostart" ? true : current.defaults[key];
  const apply = (edits: Edit[], revision = current.revision, reversing = false) => run(async () => {
    const previous: Edit[] = [];
    setUndo(undefined);
    try {
      for (const [key, value] of edits) {
        const next = await edit(key, value, revision);
        revision = next?.revision ?? revision;
        const old = currentValue(key);
        if (old != null) previous.unshift([key, old]);
      }
    } finally {
      if (!reversing && previous.length) setUndo({ revision, edits: previous });
      setShortcut(undefined);
      setReminderDays(undefined);
      setReminderError(false);
    }
  });
  const change = (key: Field, value?: string | boolean | number[]) => apply([[key, value]]);
  const row = (field: Field, label: string, help: string, defaultLabel: string, control: React.ReactNode, currentLabel?: string) =>
    <div className="setting-row form-row general-row" key={field}>
      <div className="setting-label">
        {!same(currentValue(field), defaultValue(field)) && currentValue(field) != null && <span className="modified-dot" />}
        <span>{label}</span>
        <SettingHelp label={label} text={help} defaultValue={defaultLabel} currentValue={currentLabel}
          onReset={currentValue(field) != null && !same(currentValue(field), defaultValue(field)) ? () => void change(field) : undefined}
          disabled={pending || (field === "autostart" ? current.autostart === null : readOnly)} />
      </div>
      <div className="setting-inputs">{control}</div>
    </div>;
  const choice = (field: keyof GeneralPreferences, help: string, options: [string, string][]) => {
    const label = t(`general.${field}`);
    const currentValue = String(values[field]);
    const name = (value: string) => options.find(option => option[0] === value)?.[1] ?? t("details.unknown");
    const control = options.length <= 3
      ? <div className="segmented" role="group" aria-label={label}>
        {options.map(([value, option]) => <button type="button" className="btn small" key={value}
          aria-pressed={value === currentValue} disabled={pending || readOnly}
          onClick={() => { if (value !== currentValue) void change(field, value); }}>{option}</button>)}
      </div>
      : <select aria-label={label} value={currentValue} disabled={pending || readOnly}
        onChange={event => void change(field, event.target.value)}>
        {options.map(([value, option]) => <option value={value} key={value}>{option}</option>)}
      </select>;
    return row(field, label, `${help} ${t("general.noQuota")}`, name(String(current.defaults[field])), control, name(currentValue));
  };
  const toggle = (field: "maskIdentities" | "automaticUpdateChecks" | "recordRequestDiagnostics" | "autostart", label: string, help: string) => {
    const value = currentValue(field);
    const onOff = (on: string | boolean | number[] | undefined | null) => t(on == null ? "details.unknown" : on ? "general.on" : "general.off");
    return row(field, label, help, onOff(defaultValue(field)), value == null
      ? <span className="quiet">{t("details.unknown")}</span>
      : <button type="button" className="toggle-switch" role="switch" aria-label={label} aria-checked={!!value}
        disabled={pending || (field !== "autostart" && readOnly)} onClick={() => void change(field, !value)} />, onOff(value));
  };
  return <section className="settings-card general-settings">
    <header className="settings-section-header"><h2>{t("general.title")}</h2>
      <button className="text-button" disabled={pending || readOnly} onClick={() => {
        const fields: Field[] = [...Object.keys(values) as (keyof GeneralPreferences)[], "autostart"];
        const changed = fields.filter(key => currentValue(key) != null && !same(currentValue(key), defaultValue(key)));
        if (changed.length) void apply(changed.map(key => [key, undefined]));
      }}>{t("ui.resetSection")}</button></header>
    {error && <p role="alert" className="err">{error}</p>}
    {current.diagnostics.map(([field, code], i) => <p role="status" key={i}>
      {field && `${t(`general.${field}`)} · `}
      {code === "damagedFile" ? t("support.generalDamaged") :
        code === "invalidValue" || code === "unknownSetting" || code === "newerSchema" || code === "shortcutConflict" || code === "shortcutUnavailable" ? t(`general.${code}`) : t("general.unreadable")}
    </p>)}
    {damaged && (confirm ? <div className="discard-warning">
      <p>{t("support.repairConfirm")}</p>
      <div className="strip">
        <button className="btn small danger" disabled={pending} onClick={() => void run(async () => {
          await recover();
          setConfirm(false);
          setShortcut(undefined);
        })}>{t("support.repair")}</button>
        <button className="btn small" disabled={pending} onClick={() => setConfirm(false)}>{t("row.cancel")}</button>
      </div>
    </div> : <button className="btn small" disabled={pending} onClick={() => setConfirm(true)}>{t("support.repair")}</button>)}
    {choice("theme", t("general.helpTheme"), [["dark", t("general.dark")], ["light", t("general.light")], ["system", t("general.system")]])}
    {choice("providerView", t("general.helpProvider"), [["both", t("general.both")], ["codex", "Codex"], ["claude", "Claude Code"]])}
    {choice("organizationTags", t("general.helpOrganization"), [["auto", t("general.auto")], ["always", t("general.always")], ["never", t("general.never")]])}
    {toggle("maskIdentities", t("general.maskIdentities"), `${t("general.helpMask")} ${t("general.noQuota")}`)}
    {choice("language", t("general.helpLanguage"), [["system", t("general.system")], ["en", "English"], ["uk", "Українська"], ["ru", "Русский"]])}
    {toggle("automaticUpdateChecks", t("general.automaticUpdateChecks"), `${t("general.helpUpdates")} ${t("general.noQuota")}`)}
    {row("popupShortcut", t("general.popupShortcut"), `${t("general.helpShortcut")} ${t("general.noQuota")}`, current.defaults.popupShortcut,
      <input aria-label={t("general.popupShortcut")} value={shortcut ?? values.popupShortcut} maxLength={48} disabled={pending || readOnly} onChange={event => setShortcut(event.target.value)}
        onBlur={() => { if (shortcut !== undefined && shortcut !== values.popupShortcut) void change("popupShortcut", shortcut); }}
        onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }} />, values.popupShortcut)}
    {row("resetReminderDays", t("general.resetReminderDays"), `${t("general.helpResetReminderDays")} ${t("general.noQuota")}`, current.defaults.resetReminderDays.join(", "),
      <><input aria-label={t("general.resetReminderDays")} aria-invalid={reminderError} value={reminderDays ?? values.resetReminderDays.join(", ")} maxLength={40} disabled={pending || readOnly}
        onChange={event => { setReminderDays(event.target.value); setReminderError(false); }}
        onBlur={() => {
          if (reminderDays === undefined) return;
          const days = parseReminderDays(reminderDays);
          if (!days) setReminderError(true);
          else if (!same(days, values.resetReminderDays)) void change("resetReminderDays", days);
          else setReminderDays(undefined);
        }}
        onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }} />
      {reminderError && <p role="alert" className="err">{t("general.invalidReminderDays")}</p>}</>, values.resetReminderDays.join(", "))}
    {toggle("recordRequestDiagnostics", t("general.recordRequestDiagnostics"), `${t("general.helpTrace")} ${t("general.noQuota")}`)}
    {toggle("autostart", t("popup.autostart"), `${t("help.autostart")} ${t("help.codexSwitches")} ${t("help.claudeSwitches")}`)}
    {undo && <div className="settings-toast"><span role="status">{t("setting.saved")}</span>
      <button type="button" className="btn small" disabled={pending} onClick={() => void apply(undo.edits, undo.revision, true)}>{t("ui.undo")}</button>
      <button type="button" className="btn small" aria-label={t("app.dismiss")} onClick={() => setUndo(undefined)}>×</button>
    </div>}
  </section>;
}
