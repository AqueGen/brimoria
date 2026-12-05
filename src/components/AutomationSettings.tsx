import { useEffect, useId, useState, type ReactNode } from "react";
import { lang, t } from "../i18n";
import type { Diagnostic, Field, ModelSelection, Policy, Preview, SettingsChange, SettingsView } from "../state/automation";
import { call } from "../state/tauri";
import type { AccountView, Service } from "../state/types";
import type { Mutation } from "../state/useMutation";
import { actionError, decisionText, serviceName } from "./automationText";
import { SettingHelp } from "./SettingHelp";

const diagnosticCodes = ["unknownSetting", "invalidValue", "primaryMissing", "primaryDisabled", "damagedFile", "unreadable", "newerSchema", "revisionConflict", "busy", "saveFailed"] as const;
const services = ["codex", "claude"] as const;
const timings = ["cadenceSeconds", "cooldownSeconds", "hysteresis", "failureCount"] as const;
const thresholds = ["baseThreshold", "weeklyFallback", "fiveHourThreshold", "weeklyThreshold"] as const;
const reminderNumbers = ["approachingThreshold", "weeklyWarningHours", "weeklyWarningUnused"] as const;
const switchingFields = new Set<Field>([
  "autoSwitch", "primary", "strategy", "windows", "models", ...thresholds, ...timings,
]);
type NumberField = typeof timings[number] | typeof thresholds[number] | typeof reminderNumbers[number];
const ranges: Record<NumberField, [number, number, number]> = {
  baseThreshold: [40, 99.9, 0.1], weeklyFallback: [50, 99.9, 0.1],
  fiveHourThreshold: [1, 99.9, 0.1], weeklyThreshold: [1, 99.9, 0.1],
  cadenceSeconds: [15, 3600, 1], cooldownSeconds: [0, 86400, 1],
  hysteresis: [0, 50, 0.1], failureCount: [1, 100, 1],
  approachingThreshold: [1, 100, 0.1], weeklyWarningHours: [1, 168, 1], weeklyWarningUnused: [1, 100, 0.1],
};

function diagnosticText(diagnostic: Diagnostic) {
  const message = t(`setting.${diagnostic.code}`);
  return diagnostic.field ? `${t(`setting.${diagnostic.field}`)} · ${message}` : message;
}

function asDiagnostic(error: unknown): Diagnostic {
  if (typeof error === "object" && error && "code" in error && diagnosticCodes.some(code => code === error.code)) return error as Diagnostic;
  return { field: null, code: "saveFailed" };
}

export function AutomationSettings({ accounts, locked, mutation, masked = false, initialService = "claude", alerts = false, takenAt }: {
  accounts: AccountView[]; locked: boolean; mutation: Mutation; masked?: boolean; initialService?: Service; alerts?: boolean; takenAt: number;
}) {
  const [service, setService] = useState<Service>(initialService);
  return <section className="automation-settings" aria-label={t("setting.title")}>
    <header className="settings-header">
      <div className="segmented" role="group" aria-label={t("nav.provider")}>
        {[...services].reverse().map(provider => <button key={provider} type="button" className="btn" aria-pressed={service === provider} disabled={mutation.pending !== null} onClick={() => setService(provider)}>{serviceName(provider)}</button>)}
      </div>
      <span className="quiet">{t("ui.serviceRules", { service: serviceName(service) })}</span>
    </header>
    <ServiceSettings key={service} service={service} alerts={alerts} accounts={accounts.filter(a => a.service === service)} locked={locked} mutation={mutation} masked={masked} takenAt={takenAt} />
  </section>;
}

function ServiceSettings({ service, alerts, accounts, locked, mutation, masked, takenAt }: {
  service: Service; alerts: boolean; accounts: AccountView[]; locked: boolean; mutation: Mutation; masked: boolean; takenAt: number;
}) {
  const [view, setView] = useState<SettingsView | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState(false);
  const [drafts, setDrafts] = useState<Partial<Record<Field, string>>>({});
  const [modelName, setModelName] = useState("");
  const [modelThreshold, setModelThreshold] = useState("");
  const [modelMode, setModelMode] = useState<ModelSelection["mode"] | null>(null);
  const [error, setError] = useState<Diagnostic | null>(null);
  const [saved, setSaved] = useState(false);
  const [undo, setUndo] = useState<SettingsChange[]>([]);
  const [confirm, setConfirm] = useState(false);
  const [preview, setPreview] = useState<Preview | null>(null);
  const [previewError, setPreviewError] = useState(false);
  const [previewing, setPreviewing] = useState(false);
  const [previewRequest, setPreviewRequest] = useState(0);
  const pending = mutation.pending === `settings:${service}`;
  const modelList = useId();
  const heading = useId();

  useEffect(() => {
    let current = true;
    setLoading(true);
    setPreview(null);
    call<SettingsView>("get_automation_settings", { service })
      .then(result => { if (current) { setView(result); setLoadError(false); } })
      .catch(() => { if (current) setLoadError(true); })
      .finally(() => { if (current) setLoading(false); });
    return () => { current = false; };
  }, [service]);

  useEffect(() => {
    if (alerts || !view || loading || loadError) return;
    let current = true;
    setPreviewing(true);
    setPreviewError(false);
    void call<Preview>("preview_automation", { service })
      .then(result => { if (current) setPreview(result); }, () => { if (current) setPreviewError(true); })
      .finally(() => { if (current) setPreviewing(false); });
    return () => { current = false; };
  }, [alerts, view, service, loading, loadError, previewRequest, takenAt]);

  const reload = async () => {
    setLoading(true);
    setLoadError(false);
    try { setView(await call<SettingsView>("get_automation_settings", { service })); }
    catch { setLoadError(true); }
    finally { setLoading(false); }
  };

  const change = async (edits: SettingsChange | SettingsChange[], reversing = false) => {
    if (!view || locked) return;
    await mutation.run(`settings:${service}`, async () => {
      setError(null);
      setSaved(false);
      const list = Array.isArray(edits) ? edits : [edits];
      let updated = view;
      const previous: SettingsChange[] = [];
      try {
        for (const edit of list) {
          const policy = updated.effective;
          const restore = (key: Field): SettingsChange => ({ op: "set", key, value: key === "primary" ? updated.configuredPrimary : policy[key] });
          const previousModels = Object.entries(policy.modelThresholds).map(([name, threshold]): SettingsChange => ({ op: "setModel", name, threshold }));
          const canRestore = !updated.diagnostics.some(d => d.code === "damagedFile" && !d.field);
          let inverse: SettingsChange[];
          if (edit.op === "resetService") inverse = canRestore ? [
            ...(Object.keys(policy) as Field[]).filter(key => key !== "modelThresholds" && JSON.stringify(policy[key]) !== JSON.stringify(updated.defaults[key])).map(restore),
            ...previousModels,
          ] : [];
          else if ("key" in edit) inverse = edit.key === "modelThresholds" ? previousModels : [restore(edit.key)];
          else {
            const name = edit.name.trim().toLowerCase();
            const threshold = policy.modelThresholds[name];
            inverse = [threshold == null ? { op: "resetModel", name } : { op: "setModel", name, threshold }];
          }
          updated = await call<SettingsView>("update_automation_settings", { service, revision: updated.revision, change: edit });
          previous.unshift(...inverse);
          setView(updated);
        }
        setUndo(reversing ? [] : previous);
        setSaved(!reversing);
        setConfirm(false);
        setDrafts({});
        setModelMode(null);
        if (list.some(edit => edit.op === "setModel" || edit.op === "resetService")) { setModelName(""); setModelThreshold(""); }
      } catch (reason) {
        const diagnostic = asDiagnostic(reason);
        setError(diagnostic);
        setUndo(diagnostic.code === "revisionConflict" || reversing ? [] : previous);
        setSaved(diagnostic.code !== "revisionConflict" && previous.length > 0 && !reversing);
        setDrafts({});
        setModelMode(null);
        if (diagnostic.code === "revisionConflict") {
          setPreview(null);
          await reload();
        }
      }
    });
  };

  if (loading && !view) return <p role="status" className="quiet">{t("setting.loading")}</p>;
  if (!view || loadError) return <div className="strip"><p role="alert" className="err">{t("setting.loadFailed")}</p><button className="btn" onClick={() => void reload()}>{t("setting.retry")}</button></div>;

  const { effective, defaults, configuredPrimary, diagnostics, paused } = view;
  const number = new Intl.NumberFormat(lang);
  const disabled = pending || locked || loading;
  const readOnly = diagnostics.some(d => d.code === "newerSchema" || d.code === "unreadable");
  const repairNeeded = diagnostics.some(d => d.code === "damagedFile" && !d.field);
  const fieldDisabled = disabled || readOnly || repairNeeded;
  const setDraft = (key: Field, value: string) => setDrafts(previous => ({ ...previous, [key]: value }));
  const options = (values: readonly string[], labels: readonly string[]) => values.map((value, i) => <option key={value} value={value}>{labels[i]}</option>);
  const onOff = (value: boolean) => t(value ? "setting.enabled" : "setting.disabled");
  const names = [...new Set(accounts.flatMap(a => [...a.windows, ...(a.provider?.usage?.windows ?? [])].flatMap(w => w.kind.startsWith("weekly:") && w.kind !== "weekly:unknown" ? [w.kind.slice(7)] : [])))];
  const primaryAccounts = accounts.filter(a => a.saved && a.provider?.id);
  const primaryId = configuredPrimary?.accountId ?? "";
  const primaryLabel = (id: string) => {
    if (!id) return t("setting.none");
    const account = primaryAccounts.find(a => a.provider?.id === id);
    if (!account) return t("setting.primaryMissing");
    const name = masked ? account.email : account.provider?.alias ?? account.key;
    return account.disabled ? `${name} · ${t("row.disabled")}` : name;
  };

  const saveField = (key: Field, value: Policy[Field]) => { if (!fieldDisabled) void change({ op: "set", key, value }); };
  const fieldForm = (key: Field, controls: ReactNode, effectiveText: string, defaultText: string, currentText = defaultText) => {
    const label = t(`setting.${key}`);
    const changed = JSON.stringify(key === "primary" ? configuredPrimary : effective[key]) !== JSON.stringify(defaults[key]);
    const hint = key === "autoSwitch" ? "ui.autoHint" : key === "baseThreshold" ? "ui.thresholdHint" : key === "approachingThreshold" ? "ui.warnHint" : undefined;
    return <div className="setting-row form-row" key={key}>
      <div className="setting-label">
        {changed && <span className="modified-dot" />}
        <span>{label}</span>
        <SettingHelp label={label} text={t(`help.${key}`)} defaultValue={defaultText} currentValue={currentText} switching={switchingFields.has(key) ? service : undefined}
          onReset={changed ? () => void change({ op: "reset", key }) : undefined} disabled={fieldDisabled} />
        {hint && <small>{t(hint)}</small>}
        {effectiveText && <small>{effectiveText}</small>}
        {error?.field === key && <small className="err">{diagnosticText(error)}</small>}
      </div>
      <div className="setting-inputs">{controls}</div>
    </div>;
  };

  const select = (key: Field, current: string, choices: ReactNode, format: (value: string) => string, convert: (value: string) => Policy[Field], defaultValue: string) => {
    return fieldForm(key, <select aria-label={t(`setting.${key}`)} disabled={fieldDisabled} value={current}
      onChange={event => saveField(key, convert(event.target.value))}>{choices}</select>, "", format(defaultValue), format(current));
  };

  const toggle = (key: "autoSwitch" | "weeklyWarning") => fieldForm(key,
    <button type="button" className="toggle-switch" role="switch" aria-label={t(`setting.${key}`)} aria-checked={effective[key]}
      disabled={fieldDisabled} onClick={() => saveField(key, !effective[key])} />, "", onOff(defaults[key]), onOff(effective[key]));
  const numeric = (key: NumberField) => {
    const current = effective[key];
    const fallback = key === "fiveHourThreshold" ? effective.baseThreshold : effective.weeklyFallback ?? effective.baseThreshold;
    const optional = defaults[key] == null;
    const draft = drafts[key] ?? String(current ?? "");
    const [min, max, step] = ranges[key];
    const value = draft === "" ? null : Number(draft);
    const invalid = value == null ? !optional : !Number.isFinite(value) || value < min || value > max || (step === 1 && !Number.isInteger(value));
    const currentText = current != null ? number.format(current) : t("setting.inherited", { value: number.format(fallback) });
    const differs = draft !== String(current ?? "");
    const note = invalid ? t("setting.range", { min: number.format(min), max: number.format(max) }) : current == null ? currentText : "";
    const label = t(`setting.${key}`);
    const hasSlider = key === "baseThreshold" || key === "approachingThreshold";
    const unit = hasSlider || step !== 1 ? "%" : "";
    const updateSlider = (target: HTMLInputElement) => { if (Number(target.value) !== current) saveField(key, Number(target.value)); };
    return fieldForm(key, <>
      {hasSlider && <input type="range" min={min} max={max} step={step} value={value ?? current ?? min} aria-label={label} disabled={fieldDisabled}
        onChange={event => setDraft(key, event.target.value)} onPointerUp={event => updateSlider(event.currentTarget)}
        onKeyUp={event => updateSlider(event.currentTarget)} onBlur={event => updateSlider(event.currentTarget)} />}
      <span className="numeric-setting"><input aria-label={label} type="number" min={min} max={max} step={step === 1 ? 1 : "any"} required={!optional}
        value={draft} placeholder={number.format(current ?? (optional ? fallback : defaults[key]!))} disabled={fieldDisabled} aria-invalid={invalid || undefined} onChange={event => setDraft(key, event.target.value)}
        onBlur={() => { if (differs && !invalid) saveField(key, value); }}
        onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }} />{unit && <span>{unit}</span>}</span>
    </>, note, defaults[key] == null ? t("setting.none") : `${number.format(defaults[key]!)}${unit}`, `${currentText}${unit}`);
  };

  const mode = modelMode ?? effective.models.mode;
  const savedModel = effective.models.mode === "named" ? effective.models.name : "";
  const model = drafts.models ?? savedModel;
  const modelLabel = (value: ModelSelection["mode"]) => t(`setting.${value}`);
  const modelControls = <>
    <select aria-label={t("setting.models")} disabled={fieldDisabled} value={mode} onChange={event => {
      const next = event.target.value as ModelSelection["mode"];
      if (next === "named") setModelMode(next); else saveField("models", { mode: next });
    }}>{options(["none", "named", "all"], [t("setting.none"), t("setting.named"), t("setting.all")])}</select>
    {mode === "named" && <input aria-label={t("setting.modelNames")} list={modelList} required value={model} disabled={fieldDisabled}
      onChange={event => setDraft("models", event.target.value)} onBlur={() => { if (model.trim() && model.trim() !== savedModel) saveField("models", { mode, name: model.trim() }); }}
      onKeyDown={event => { if (event.key === "Enter") event.currentTarget.blur(); }} />}
  </>;
  const thresholdValue = Number(modelThreshold);
  const validModelThreshold = modelName.trim() && thresholdValue >= 1 && thresholdValue <= 99.9;
  const strategyLabel = (value: string) => t(value === "best" ? "ui.mostRoom" : value === "in-order" ? "strategy.in-order" : "strategy.consume-first");
  const windowLabel = (value: string) => t(value === "both" ? "setting.both" : value === "5h" ? "table.h5" : "table.weekly");

  const resetFields = (keys: readonly Field[]) => {
    const changed = keys.filter(key => JSON.stringify(key === "primary" ? configuredPrimary : effective[key]) !== JSON.stringify(defaults[key]) || diagnostics.some(d => d.field === key));
    if (changed.length) void change(changed.map(key => ({ op: "reset", key })));
  };
  const sectionHeader = (title: string, keys: readonly Field[]) => <header className="settings-section-header">
    <h2>{title}</h2><button type="button" className="text-button" disabled={fieldDisabled} onClick={() => resetFields(keys)}>{t("ui.resetSection")}</button>
  </header>;
  const advancedKeys: Field[] = ["primary", "windows", "models", ...thresholds.filter(key => key !== "baseThreshold"), "modelThresholds", ...timings];

  return <div className="service-settings">
    {!alerts && <section className="decision-preview" aria-labelledby={heading} aria-live="polite" data-ready={!!preview}>
      <header className="page-heading"><h2 id={heading}>{t("ui.preview")}</h2>
        <button className="btn small" disabled={pending || previewing || loading} onClick={() => setPreviewRequest(n => n + 1)}>{t("ui.checkAgain")}</button></header>
      {previewError && <p role="alert" className="err">{actionError("unavailable")}</p>}
      {previewing && !preview && <p role="status" className="quiet">{t("setting.previewLoading")}</p>}
      {preview && <p>{decisionText(preview.decision, accounts, masked)}</p>}
      <p className="quiet">{t("ui.previewHelp")}</p>
      {!!preview?.executionChecks.length && <details>
        <summary>{t("setting.execution")}</summary>
        <ul>{preview.executionChecks.map(check => <li key={check}>{t(`check.${check}`)}</li>)}</ul>
      </details>}
    </section>}
    {Object.values(paused).some(Boolean) && <p className="warn-t" role="status">{t("setting.paused")}</p>}
    {diagnostics.map(diagnostic => <p className="warn-t" key={`${diagnostic.field}:${diagnostic.code}`}>{diagnosticText(diagnostic)}</p>)}
    <div className="settings-feedback" aria-live="polite">
      {error && <p className="err" role="alert">{diagnosticText(error)}</p>}
      {pending && <p className="quiet">{t("setting.saving")}</p>}
    </div>
    {saved && <div className="settings-toast"><span role="status">{t("setting.saved")}</span>
      {undo.length > 0 && <button type="button" className="btn small" disabled={disabled} onClick={() => void change(undo, true)}>{t("ui.undo")}</button>}
      <button type="button" className="btn small" aria-label={t("app.dismiss")} onClick={() => setSaved(false)}>×</button>
    </div>}
    <datalist id={modelList}>{names.map(name => <option key={name} value={name} />)}</datalist>
    {!alerts && <>
    <section className="settings-card">
      {sectionHeader(t("ui.basics"), ["autoSwitch", "baseThreshold", "strategy", "approachingThreshold"])}
      {toggle("autoSwitch")}
      {numeric("baseThreshold")}
      {fieldForm("strategy", <div className="segmented" role="group" aria-label={t("setting.strategy")}>
        {(["in-order", "best", "consume-first"] as const).map(strategy => <button key={strategy} type="button" className="btn small" disabled={fieldDisabled}
          aria-pressed={effective.strategy === strategy} onClick={() => { if (effective.strategy !== strategy) saveField("strategy", strategy); }}>{strategyLabel(strategy)}</button>)}
      </div>, "", strategyLabel(defaults.strategy), strategyLabel(effective.strategy))}
      {numeric("approachingThreshold")}
    </section>
    <details className="settings-card advanced-settings">
      <summary>{t("ui.advanced")} <span className="quiet">{t("ui.advancedHint")}</span></summary>
      {effective.strategy !== "in-order" && select("primary", primaryId, <>{!primaryAccounts.some(a => a.provider?.id === primaryId) && primaryId && <option value={primaryId} disabled>{primaryLabel(primaryId)}</option>}<option value="">{t("setting.none")}</option>{primaryAccounts.map(a => <option key={a.provider!.id} value={a.provider!.id!} disabled={a.disabled}>{primaryLabel(a.provider!.id!)}</option>)}</>, primaryLabel, value => value ? { service, accountId: value } : null, "")}
      {select("windows", effective.windows, options(["both", "5h", "weekly"], ["both", "5h", "weekly"].map(windowLabel)), windowLabel, value => value as Policy["windows"], defaults.windows)}
      {fieldForm("models", modelControls, "", modelLabel(defaults.models.mode), savedModel || modelLabel(effective.models.mode))}
      {thresholds.filter(key => key !== "baseThreshold").map(numeric)}
      {timings.map(numeric)}
      <div className="model-overrides">
        <div className="model-overrides-title">
          <h3>{t("setting.modelThresholds")}</h3>
          <SettingHelp label={t("setting.modelThresholds")} text={t("help.modelThresholds")} defaultValue={t("setting.none")} switching={service}
            currentValue={Object.entries(effective.modelThresholds).map(([name, value]) => `${name} ${number.format(value)}%`).join(", ") || t("setting.none")}
            onReset={Object.keys(effective.modelThresholds).length ? () => void change({ op: "reset", key: "modelThresholds" }) : undefined} disabled={fieldDisabled} />
        </div>
        <p className="quiet">{t("setting.inherited", { value: number.format(effective.weeklyFallback ?? effective.baseThreshold) })}</p>
        {Object.entries(effective.modelThresholds).map(([name, threshold]) => <div className="strip" key={name}><span>{name} · {number.format(threshold)}%</span><button className="btn small" disabled={fieldDisabled} aria-label={t("setting.resetModel", { model: name })} onClick={() => void change({ op: "resetModel", name })}>{t("setting.reset")}</button></div>)}
        <form className="strip" onSubmit={event => { event.preventDefault(); if (validModelThreshold && !fieldDisabled) void change({ op: "setModel", name: modelName, threshold: thresholdValue }); }}>
          <label>{t("setting.modelName")}<input list={modelList} required maxLength={80} value={modelName} disabled={fieldDisabled} onChange={event => setModelName(event.target.value)} /></label>
          <label>{t("setting.threshold")}<input type="number" required min={1} max={99.9} step="any" placeholder={number.format(effective.weeklyFallback ?? effective.baseThreshold)} value={modelThreshold} disabled={fieldDisabled} onChange={event => setModelThreshold(event.target.value)} /></label>
          <button className="btn small pri" disabled={fieldDisabled || !validModelThreshold}>{t("setting.modelAdd")}</button>
        </form>
      </div>
      <div className="advanced-reset"><button className="btn small" type="button" disabled={fieldDisabled} onClick={() => resetFields(advancedKeys)}>{t("ui.resetAdvanced")}</button></div>
    </details>
    </>}
    {alerts && <section className="settings-card">
      {sectionHeader(t("nav.alerts"), ["approachingThreshold", "weeklyWarning", "weeklyWarningHours", "weeklyWarningUnused"])}
      {numeric("approachingThreshold")}
      {toggle("weeklyWarning")}
      {numeric("weeklyWarningHours")}
      {numeric("weeklyWarningUnused")}
    </section>}
    {repairNeeded && <div className="settings-reset strip">
      {confirm ? <><span>{t("setting.confirmReset", { service: serviceName(service) })}</span><button className="btn danger" disabled={disabled || readOnly} onClick={() => void change({ op: "resetService" })}>{t("row.confirm")}</button><button className="btn" onClick={() => setConfirm(false)}>{t("row.cancel")}</button></> :
        <button className="btn" disabled={disabled || readOnly} onClick={() => setConfirm(true)}>{t("setting.resetService")}</button>}
    </div>}
  </div>;
}
