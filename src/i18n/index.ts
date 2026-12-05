import { devState } from "../state/tauri";
import { en } from "./en";
import { ru } from "./ru";
import { uk } from "./uk";

export type Lang = "en" | "uk" | "ru";
type Plural = { one: string; few: string; many: string; other: string };
export type Dict = { [K in keyof typeof en]: (typeof en)[K] extends string ? string : Plural };
type Key = keyof typeof en;
type Vars = Record<string, string | number>;

export const dicts: Record<Lang, Record<string, string | Record<string, string>>> = { en, uk, ru };

export let lang: Lang = "en";
const englishRules = new Intl.PluralRules("en");
let rules = englishRules;
const missing = new Set<string>();
const owns = (dictionary: object, key: string) => Object.prototype.hasOwnProperty.call(dictionary, key);

export function pickLang(langs: readonly string[]): Lang {
  const p = (langs[0] ?? "").toLowerCase();
  if (p.startsWith("uk")) return "uk";
  if (p.startsWith("ru")) return "ru";
  return "en";
}

export function setLang(l: Lang) {
  lang = l;
  rules = new Intl.PluralRules(l);
  document.documentElement.lang = l;
}

export function initLang() {
  const forced = devState() ? new URLSearchParams(window.location.search).get("lang") : null;
  setLang(forced === "uk" || forced === "ru" || forced === "en" ? forced : pickLang(navigator.languages));
}

const fill = (s: string, vars?: Vars) =>
  s.replace(/\{(\w+)\}/g, (m, k: string) => (vars && k in vars ? String(vars[k]) : m));

function translation(key: Key) {
  if (owns(dicts[lang], key) && dicts[lang][key] != null) return { value: dicts[lang][key], plural: rules };
  const warning = `${lang}:${key}`;
  if (!missing.has(warning)) {
    missing.add(warning);
    console.warn(`Missing translation: ${warning}`);
  }
  return { value: owns(dicts.en, key) ? dicts.en[key] ?? key : key, plural: englishRules };
}

export function t(key: Key, vars?: Vars): string {
  const { value: v } = translation(key);
  return fill(typeof v === "string" ? v : v.other, vars);
}

export function tn(key: Key, count: number, vars?: Vars): string {
  const { value: v, plural } = translation(key);
  const s = typeof v === "string" ? v : (v[plural.select(count)] ?? v.other);
  return fill(s, { n: count, ...vars });
}

const NO_SAVED = "no saved Codex login for ";

export function errorMessage(raw: string): string {
  const action = (["action.busy", "action.superseded", "action.unsafeSession", "action.recoveryRequired", "action.verificationFailed", "action.unavailable"] as const)
    .find(key => key === raw);
  if (action) return t(action);
  if (raw === "Claude OAuth client rejected") return t("error.claudeClient");
  if (raw === "Claude usage unavailable" || raw === "Claude account store unavailable") return t("details.unavailable");
  if (raw.startsWith("Claude session")) return t("error.claudeSessionBusy");
  if (raw.startsWith("Claude account operation is busy") || raw.includes("operation busy")) return t("error.claudeBusy");
  if (raw.startsWith("Claude identity") || raw.startsWith("Claude ownership")) return t("error.claudeIdentity");
  if (raw.toLowerCase().includes("recovery")) return t("error.recovery");
  if (raw === "needs login") return t("error.needsLogin");
  if (raw === "codex not found") return t("error.codexMissing");
  if (raw === "a sign-in is already running") return t("error.signInRunning");
  if (raw === "cancelled") return t("error.cancelled");
  if (raw.startsWith(NO_SAVED)) return t("error.noSaved", { who: raw.slice(NO_SAVED.length) });
  if (raw === "Codex is not signed in") return t("error.notSignedIn");
  if (raw.startsWith("could not check which Codex account is signed in")) return t("error.probe");
  if (raw.endsWith("; the previous login was restored")) return t("error.mismatch");
  if (raw.startsWith("file error: ")) return t("error.file", { detail: raw.slice(12) });
  if (raw === "codex app-server did not answer in time") return t("error.timeout");
  if (raw === "codex app-server closed") return t("error.closed");
  if (raw.startsWith("codex login failed (")) return t("error.loginFailed");
  if (raw.startsWith("could not save the login: ")) return t("error.saveLogin", { detail: raw.slice(26) });
  if (raw === "update_busy") return t("error.updateBusy");
  if (raw === "no update is ready") return t("error.noUpdate");
  return t("error.generic", { detail: raw });
}
