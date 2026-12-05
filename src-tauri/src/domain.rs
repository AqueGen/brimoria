use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Claude,
    Codex,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitWindow {
    pub kind: String,
    pub used_percent: f64,
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetCredit {
    pub id: String,
    pub kind: String,
    pub granted_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub status: String,
    #[serde(default)]
    pub source: CreditSource,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CreditSource {
    #[default]
    Api,
    ClaudeCode,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLimits {
    pub windows: Vec<LimitWindow>,
    pub usage_allowed: Option<bool>,
    pub credits: Vec<ResetCredit>,
    pub available_credit_count: Option<u64>,
    #[serde(skip)]
    pub account_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Ok,
    Warn,
    Crit,
}

pub fn effective_used(w: &LimitWindow, now: i64) -> f64 {
    effective_percent(w.used_percent, w.resets_at, now)
}

pub fn effective_percent(used: f64, resets_at: Option<i64>, now: i64) -> f64 {
    match resets_at {
        Some(t) if t <= now => 0.0,
        _ => used,
    }
}

fn is_general(kind: &str) -> bool {
    kind == "5h" || kind == "weekly"
}

pub fn is_blocked(l: &AccountLimits, threshold: f64, blocking_models: &[String], now: i64) -> bool {
    l.usage_allowed == Some(false)
        || l.windows.iter().any(|w| {
            let counts = is_general(&w.kind)
                || w.kind
                    .split_once(':')
                    .is_some_and(|(_, m)| blocking_models.iter().any(|b| b == m));
            counts && effective_used(w, now) >= threshold
        })
}

pub fn headroom(l: &AccountLimits, now: i64) -> f64 {
    let worst = l
        .windows
        .iter()
        .filter(|w| is_general(&w.kind))
        .map(|w| effective_used(w, now))
        .fold(0.0, f64::max);
    100.0 - worst
}

pub fn severity(pct: f64, blocked: bool) -> Severity {
    if blocked || pct >= 90.0 {
        Severity::Crit
    } else if pct >= 70.0 {
        Severity::Warn
    } else {
        Severity::Ok
    }
}

pub fn account_key(email: &str, plan: &str) -> String {
    format!("{email} ({plan})")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(kind: &str, used: f64, resets_at: Option<i64>) -> LimitWindow {
        LimitWindow { kind: kind.into(), used_percent: used, resets_at }
    }

    fn lim(ws: &[(&str, f64)], usage_allowed: bool) -> AccountLimits {
        AccountLimits {
            windows: ws.iter().map(|(k, u)| w(k, *u, None)).collect(),
            usage_allowed: Some(usage_allowed),
            credits: vec![],
            available_credit_count: None,
            account_id: None,
        }
    }

    #[test] fn past_reset_counts_as_zero() { assert_eq!(effective_used(&w("5h", 100.0, Some(10)), 20), 0.0); }
    #[test] fn blocked_when_general_window_at_threshold() { assert!(is_blocked(&lim(&[("5h", 90.0)], true), 90.0, &[], 0)); }
    #[test] fn not_blocked_below_threshold() { assert!(!is_blocked(&lim(&[("5h", 89.9), ("weekly", 50.0)], true), 90.0, &[], 0)); }
    #[test] fn usage_not_allowed_blocks() { assert!(is_blocked(&lim(&[("5h", 10.0)], false), 90.0, &[], 0)); }
    #[test] fn model_window_blocks_only_when_ticked() {
        let l = lim(&[("5h", 10.0), ("weekly:Fable", 100.0)], true);
        assert!(!is_blocked(&l, 90.0, &[], 0));
        assert!(is_blocked(&l, 90.0, &["Fable".into()], 0));
    }
    #[test] fn headroom_uses_worst_general_window() { assert_eq!(headroom(&lim(&[("5h", 40.0), ("weekly", 70.0), ("weekly:Fable", 99.0)], true), 0), 30.0); }
    #[test] fn severity_bands() { assert_eq!(severity(69.9, false), Severity::Ok); assert_eq!(severity(70.0, false), Severity::Warn); assert_eq!(severity(90.0, false), Severity::Crit); assert_eq!(severity(5.0, true), Severity::Crit); }
    #[test] fn key_format() { assert_eq!(account_key("a@b.c", "team"), "a@b.c (team)"); }
}
