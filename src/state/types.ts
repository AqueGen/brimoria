export type Service = "codex" | "claude";

export interface RecoveryEntry {
  id: string;
  service: Service;
  createdAt: number | null;
  reason: "refresh" | "switch" | "unclaimed" | "backup";
  readability: "readable" | "unknown" | "unreadable";
  identity: string | null;
}

export interface LimitWindow {
  kind: string;
  usedPercent: number;
  resetsAt: number | null;
}

export interface ResetCredit {
  id: string;
  kind: string;
  grantedAt: number | null;
  expiresAt: number | null;
  status: string;
  source?: "api" | "claude-code" | "manual";
}

export interface AccountView {
  presentationMasked?: boolean;
  service: Service;
  key: string;
  email: string;
  plan: string;
  active: boolean;
  saved: boolean;
  disabled: boolean;
  windows: LimitWindow[];
  credits: ResetCredit[];
  blocked: boolean;
  headroom: number;
  freeAt?: number | null;
  error: string | null;
  updatedAt: number;
  provider?: ProviderMetadata | null;
}

export interface ClaudeIdentity {
  account_uuid: string;
  organization_uuid: string;
  email: string | null;
  subscription: string | null;
}

export interface ClaudeUsage {
  windows: { kind: string; used_percent: number | null; resets_at: number | null; active: boolean | null }[];
  usage_allowed: boolean | null;
}

export interface RequestMetadata {
  operation: "usage" | "profile";
  source: "oauth_usage" | "oauth_profile" | "codex_app_server";
  timestamp: number;
  outcome: "unauthorized" | "organization_policy" | "forbidden" | "rate_limited" | "server" | "http" | "tls" | "timeout" | "offline" | "network" | "invalid_json" | "invalid_response" | "too_large" | "unavailable" | "app_server" | null;
  status: number | null;
  last_success: number | null;
  retry_at: number | null;
}

export interface ProviderMetadata {
  id: string | null;
  alias: string | null;
  identity: ClaudeIdentity | null;
  usage: ClaudeUsage | null;
  health: "fresh" | "stale" | "unavailable" | "needs_login" | "unknown_identity" | "paused" | "recovery_required";
  request: RequestMetadata | null;
  refresh: "not_needed" | "deferred" | "refreshed" | "needs_login" | "invalid_client" | "recovery_required" | "changed" | "busy" | null;
  verified?: boolean;
  quotaState?: "unknown" | "usable" | "blocked" | "exhausted";
  availableCreditCount?: number | null;
  creditsAssociated?: boolean;
}

export interface Snapshot {
  accounts: AccountView[];
  takenAt: number;
  observations?: {
    service: Service;
    generation: number;
    settingsRevision: number;
    observedAt: number;
    ownership: "verified" | "signedOut" | "unknown";
    consecutiveFailures: number;
  }[];
}
