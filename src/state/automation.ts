import type { Service } from "./types";

export const manualStrategies = ["best", "next", "next-available", "consume-first"] as const;
export type ManualStrategy = typeof manualStrategies[number];
export type ModelSelection = { mode: "none" | "all" } | { mode: "named"; name: string };
export type AccountChoice = { service: Service; accountId: string };

export interface Policy {
  autoSwitch: boolean;
  primary: AccountChoice | null;
  strategy: "in-order" | "best" | "consume-first";
  windows: "both" | "5h" | "weekly";
  models: ModelSelection;
  baseThreshold: number;
  weeklyFallback: number | null;
  fiveHourThreshold: number | null;
  weeklyThreshold: number | null;
  modelThresholds: Record<string, number>;
  cadenceSeconds: number;
  cooldownSeconds: number;
  hysteresis: number;
  failureCount: number;
  approachingThreshold: number;
  weeklyWarning: boolean;
  weeklyWarningHours: number;
  weeklyWarningUnused: number;
}

export type Field = keyof Policy;
export type DiagnosticCode = "unknownSetting" | "invalidValue" | "primaryMissing" | "primaryDisabled" | "damagedFile" | "unreadable" | "newerSchema" | "revisionConflict" | "busy" | "saveFailed";
export interface Diagnostic {
  field: Field | null;
  code: DiagnosticCode;
}
export interface SettingsView {
  revision: number;
  policyRevision: number;
  effective: Policy;
  defaults: Policy;
  configuredPrimary: AccountChoice | null;
  diagnostics: Diagnostic[];
  paused: { switching: boolean; limitNotifications: boolean; weeklyWarning: boolean };
}
export type SettingsChange =
  | { op: "set"; key: Field; value: Policy[Field] }
  | { op: "reset"; key: Field }
  | { op: "setModel"; name: string; threshold: number }
  | { op: "resetModel"; name: string }
  | { op: "resetService" };

type StayReason = "autoSwitchOff" | "activeUsable" | "primaryAlreadyActive" | "currentWins" | "noEligibleTarget" | "noActiveAccount";
type DeferReason = "settingsDamaged" | "noObservation" | "staleObservation" | "unknownOwner" | "activeQuotaUnknown" | "recoveryRequired";
type QuotaGate = { cause: "providerDenial" } | { cause: "window"; kind: string; threshold: number; used: number };
export type Departure =
  | { reason: "quota"; gate: QuotaGate; exhausted: boolean }
  | { reason: "failures"; consecutive: number; threshold: number }
  | { reason: "activeDisabled" };
export type Decision =
  | { action: "stay"; reason: StayReason }
  | { action: "defer"; detail: { reason: DeferReason } | { reason: "cooldown"; remainingSeconds: number } }
  | { action: "switch"; target: AccountChoice & { key: string }; detail:
      | { reason: "manual"; strategy: ManualStrategy }
      | { reason: "primaryReturn"; departure: Departure | null }
      | { reason: "orderMove"; departure: Departure | null }
      | { reason: "activeIneligible"; departure: Departure } };

export type ExecutionCheck = "ownershipAndGeneration" | "settingsAndObservation" | "savedTarget" | "pendingOperationsAndRecovery" | "externalSessions";
export interface Preview { decision: Decision; executionChecks: ExecutionCheck[]; next?: (AccountChoice & { key: string }) | null }
export interface StrategyResult { decision: Decision; changed: boolean }
export type ActionError = "busy" | "superseded" | "unsafeSession" | "recoveryRequired" | "verificationFailed" | "unavailable" | "invalidModels";

export interface AutomationActivity {
  service: Service;
  outcome: { kind: "deferred"; reason: ActionError } | null;
}
