import { useEffect, useState } from "react";
import { initLang, setLang, t } from "../i18n";
import { call, listen } from "./tauri";
import type { AccountView, Service } from "./types";

export interface GeneralPreferences {
  theme: "dark" | "light" | "system";
  providerView: "both" | Service;
  organizationTags: "auto" | "always" | "never";
  maskIdentities: boolean;
  language: "system" | "en" | "uk" | "ru";
  automaticUpdateChecks: boolean;
  popupShortcut: string;
  recordRequestDiagnostics: boolean;
  resetReminderDays: number[];
}

export interface GeneralView {
  revision: number;
  effective: GeneralPreferences;
  defaults: GeneralPreferences;
  diagnostics: [keyof GeneralPreferences | null, string][];
  autostart: boolean | null;
}

export const defaultGeneral: GeneralPreferences = {
  theme: "dark",
  providerView: "both",
  organizationTags: "auto",
  maskIdentities: false,
  language: "system",
  automaticUpdateChecks: true,
  popupShortcut: "Ctrl+Alt+B",
  recordRequestDiagnostics: false,
  resetReminderDays: [7, 3, 1],
};

export const defaultGeneralView: GeneralView = {
  revision: 0,
  effective: defaultGeneral,
  defaults: defaultGeneral,
  diagnostics: [],
  autostart: null,
};

export function activeProviders(view: GeneralPreferences["providerView"], order: readonly Service[] = ["codex", "claude"]): readonly Service[] {
  return view === "both" ? order : [view];
}

export function effectiveAccounts(accounts: AccountView[], preferences: GeneralPreferences): AccountView[] {
  const emails = new Map<string, number>();
  for (const account of accounts) {
    const key = `${account.service}:${account.email.toLowerCase()}`;
    if (account.email) emails.set(key, (emails.get(key) ?? 0) + 1);
  }
  const stable = [...accounts].sort((a, b) => (a.provider?.id ?? a.key).localeCompare(b.provider?.id ?? b.key));
  const labels = new Map(stable.map((account, index) => [account, t("general.account", { n: index + 1 })]));
  const privateWindow = (kind: string, index: number) =>
    ["5h", "weekly"].includes(kind) ? kind : t("general.window", { n: index + 1 });
  return accounts.map(account => {
    const provider = account.provider;
    const showOrganization = !preferences.maskIdentities && (preferences.organizationTags === "always"
      || (preferences.organizationTags === "auto" && (emails.get(`${account.service}:${account.email.toLowerCase()}`) ?? 0) > 1));
    if (!preferences.maskIdentities) {
      return { ...account, provider: provider && { ...provider, identity: showOrganization ? provider.identity : null } };
    }
    return {
      ...account,
      presentationMasked: true,
      email: labels.get(account)!,
      plan: "",
      error: account.error ? t("details.unknown") : null,
      windows: account.windows.map((window, i) => ({ ...window, kind: privateWindow(window.kind, i) })),
      credits: account.credits.map(credit => ({ ...credit, kind: credit.kind === "codexRateLimits" ? credit.kind : "" })),
      provider: provider && {
        ...provider,
        alias: null,
        identity: null,
        usage: provider.usage && { ...provider.usage,
          windows: provider.usage.windows.map((window, i) => ({ ...window, kind: privateWindow(window.kind, i) })) },
      },
    };
  });
}

export function applyPresentation(preferences: GeneralPreferences) {
  if (preferences.language === "system") initLang();
  else setLang(preferences.language);
  document.documentElement.dataset.theme = preferences.theme;
}

export async function initialPresentation(): Promise<GeneralView> {
  let view: GeneralView;
  try { view = await call<GeneralView>("get_general_settings") ?? defaultGeneralView; }
  catch { view = { ...defaultGeneralView, effective: { ...defaultGeneral, maskIdentities: true } }; }
  applyPresentation(view.effective);
  return view;
}

export function usePresentation(initial?: GeneralView) {
  const [current, setCurrent] = useState(initial ?? defaultGeneralView);
  useEffect(() => {
    if (!initial) return;
    let live = true;
    let off: (() => void) | undefined;
    const receive = (view?: GeneralView) => {
      if (live && view) setCurrent(previous => view.revision >= previous.revision ? view : previous);
    };
    listen<GeneralView>("general-settings", receive).then(async unlisten => {
      if (!live) return unlisten();
      off = unlisten;
      receive(await call<GeneralView>("get_general_settings"));
    }).catch(() => {});
    return () => { live = false; off?.(); };
  }, [initial]);
  if (initial || current !== defaultGeneralView) applyPresentation(current.effective);
  const receive = (view?: GeneralView) => {
    if (view) setCurrent(previous => view.revision >= previous.revision ? view : previous);
  };
  const edit = async (key: keyof GeneralPreferences | "autostart", value?: string | boolean | number[], revision = current.revision) => {
    try {
      const view = await call<GeneralView>("update_general_settings", { revision, key, value });
      receive(view);
      return view;
    } catch (error) {
      if (error === "revisionConflict") {
        const view = await call<GeneralView>("get_general_settings");
        if (view) setCurrent(previous => view.revision >= previous.revision ? view : previous);
      }
      throw error;
    }
  };
  const recover = async () => receive(await call<GeneralView>("recover_general_settings", { revision: current.revision, confirmed: true }));
  return { current, edit, recover };
}
