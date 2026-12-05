use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    pub kind: String,
    pub used_percent: Option<f64>,
    pub resets_at: Option<i64>,
    pub active: Option<bool>,
}

impl UsageWindow {
    pub fn counts(&self) -> bool {
        self.used_percent.is_some() || self.active != Some(false)
    }

    pub fn effective(&self, now: i64) -> Option<f64> {
        self.used_percent.map(|p| crate::domain::effective_percent(p, self.resets_at, now))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub windows: Vec<UsageWindow>,
    pub usage_allowed: Option<bool>,
}

impl From<&crate::domain::AccountLimits> for Usage {
    fn from(limits: &crate::domain::AccountLimits) -> Self {
        Self {
            usage_allowed: limits.usage_allowed,
            windows: limits.windows.iter().map(|w| UsageWindow {
                kind: w.kind.clone(),
                used_percent: Some(w.used_percent),
                resets_at: w.resets_at,
                active: Some(true),
            }).collect(),
        }
    }
}

impl Usage {
    pub fn selectable_headroom(&self, now: i64) -> Option<f64> {
        if self.usage_allowed == Some(false) {
            return Some(0.0);
        }
        let general: Vec<_> = self
            .windows
            .iter()
            .filter(|w| w.counts() && matches!(w.kind.as_str(), "5h" | "weekly"))
            .collect();
        if general.is_empty() {
            return None;
        }
        let mut worst: f64 = 0.0;
        for w in general {
            worst = worst.max(w.effective(now)?);
        }
        Some((100.0 - worst).max(0.0))
    }

    pub fn blocked(&self, threshold: f64, models: &[String], now: i64) -> Option<bool> {
        if self.usage_allowed == Some(false) {
            return Some(true);
        }
        let mut unknown = self.selectable_headroom(now).is_none();
        for w in self.windows.iter().filter(|w| w.counts()).filter(|w| {
            matches!(w.kind.as_str(), "5h" | "weekly")
                || w.kind
                    .strip_prefix("weekly:")
                    .is_some_and(|m| models.iter().any(|s| s == m))
        }) {
            match w.effective(now) {
                Some(p) if p >= threshold => return Some(true),
                None => unknown = true,
                _ => (),
            }
        }
        if unknown { None } else { Some(false) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidUsage;

fn percentage(v: Option<&Value>) -> Result<Option<f64>, InvalidUsage> {
    match v {
        Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .filter(|p| p.is_finite() && *p >= 0.0)
            .map(Some)
            .ok_or(InvalidUsage),
        None => Err(InvalidUsage),
    }
}

fn reset(v: Option<&Value>) -> Result<Option<i64>, InvalidUsage> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .map(|d| Some(d.timestamp()))
            .map_err(|_| InvalidUsage),
        _ => Err(InvalidUsage),
    }
}

fn label(v: &Value) -> Result<String, InvalidUsage> {
    v.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 80
                && s.chars()
                    .all(|c| c.is_alphanumeric() || " ._:-/".contains(c))
        })
        .map(str::to_owned)
        .ok_or(InvalidUsage)
}

pub fn parse(value: &Value) -> Result<Usage, InvalidUsage> {
    if !value.is_object() {
        return Err(InvalidUsage);
    }
    let mut windows = BTreeMap::new();
    for (field, kind) in [("five_hour", "5h"), ("seven_day", "weekly")] {
        match value.get(field) {
            None | Some(Value::Null) => (),
            Some(Value::Object(m)) if m.is_empty() => (),
            Some(v) if v.is_object() => {
                windows.insert(
                    kind.to_owned(),
                    UsageWindow {
                        kind: kind.into(),
                        used_percent: percentage(v.get("utilization"))?,
                        resets_at: reset(v.get("resets_at"))?,
                        active: Some(true),
                    },
                );
            }
            _ => return Err(InvalidUsage),
        }
    }
    match value.get("limits") {
        None | Some(Value::Null) => (),
        Some(Value::Array(limits)) => {
            for v in limits {
                let raw = label(&v["kind"])?;
                let kind = match raw.as_str() {
                    "session" => "5h".to_owned(),
                    "weekly_all" => "weekly".to_owned(),
                    "weekly_scoped" => format!(
                        "weekly:{}",
                        match v.pointer("/scope/model/display_name") {
                            None | Some(Value::Null) => "unknown".to_owned(),
                            Some(v) => label(v)?,
                        }
                    ),
                    _ => raw,
                };
                let active = match v.get("is_active") {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(b)) => Some(*b),
                    _ => return Err(InvalidUsage),
                };
                let entry = UsageWindow {
                    kind: kind.clone(),
                    used_percent: percentage(Some(v.get("percent").unwrap_or(&Value::Null)))?,
                    resets_at: reset(v.get("resets_at"))?,
                    active,
                };
                windows.insert(kind, entry);
            }
        }
        _ => return Err(InvalidUsage),
    }
    if windows.is_empty() {
        return Err(InvalidUsage);
    }
    Ok(Usage {
        windows: windows.into_values().collect(),
        usage_allowed: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_nullable_utc_and_passed_resets_preserve_uncertainty() {
        let u = parse(&json!({"five_hour":{"utilization":75,"resets_at":"2026-12-02T12:00:00Z"},"seven_day":{"utilization":null}})).unwrap();
        assert_eq!(u.windows[0].kind, "5h");
        assert_eq!(u.windows[0].resets_at, Some(1796212800));
        assert_eq!(u.windows[0].effective(1796212801), Some(0.0));
        assert_eq!(u.windows[1].effective(i64::MAX), None);
        assert_eq!(u.selectable_headroom(0), None);
        assert!(parse(&json!({})).is_err());
        assert!(parse(&json!({"five_hour":null,"seven_day":null})).is_err());
    }

    #[test]
    fn modern_windows_win_and_scoped_inactive_and_unknown_limits_survive() {
        let u = parse(&json!({"seven_day":{"utilization":5},"limits":[
            {"kind":"weekly_all","percent":80,"is_active":true},
            {"kind":"weekly_scoped","percent":100,"is_active":true,"scope":{"model":{"display_name":"Future model"}}},
            {"kind":"future_kind","percent":null,"is_active":false},
            {"kind":"session","percent":20,"is_active":true}
        ]})).unwrap();
        assert_eq!(u.windows.len(), 4);
        assert_eq!(
            u.windows
                .iter()
                .find(|w| w.kind == "weekly")
                .unwrap()
                .used_percent,
            Some(80.0)
        );
        assert!(u.windows.iter().any(|w| w.kind == "weekly:Future model"));
        assert!(
            u.windows
                .iter()
                .any(|w| w.kind == "future_kind" && w.active == Some(false))
        );
        assert_eq!(u.selectable_headroom(0), Some(20.0));
        assert_eq!(u.blocked(90.0, &[], 0), Some(false));
        assert_eq!(u.blocked(90.0, &["Future model".into()], 0), Some(true));
    }

    #[test]
    fn malformed_measurements_do_not_become_healthy_zeros() {
        for bad in [json!("10"), json!(true), json!(-1), json!({})] {
            assert!(parse(&json!({"five_hour":{"utilization":bad}})).is_err());
            assert!(parse(&json!({"limits":[{"kind":"weekly_all","percent":bad}]})).is_err());
        }
        for bad in [
            json!({"five_hour":{"resets_at":null}}),
            json!({"limits":true}),
            json!({"five_hour":{"utilization":0,"resets_at":"tomorrow"}}),
            json!({"limits":[{"kind":"weekly_all","percent":0,"is_active":"true"}]}),
        ] {
            assert!(parse(&bad).is_err());
        }
        assert!(
            serde_json::from_str::<serde_json::Value>(r#"{"five_hour":{"utilization":NaN}}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<serde_json::Value>(r#"{"five_hour":{"utilization":1e999}}"#)
                .is_err()
        );
    }

    #[test]
    fn duplicates_are_deterministic_and_missing_models_are_explicit_unknowns() {
        let u = parse(&json!({"limits":[{"kind":"weekly_all","percent":50},{"kind":"weekly_all","percent":70},{"kind":"weekly_scoped","percent":20}]})).unwrap();
        assert_eq!(u.windows.len(), 2);
        assert_eq!(
            u.windows
                .iter()
                .find(|w| w.kind == "weekly")
                .unwrap()
                .used_percent,
            Some(70.0)
        );
        assert!(u.windows.iter().any(|w| w.kind == "weekly:unknown"));
        assert_eq!(u.selectable_headroom(0), Some(30.0));
        let nonbinding =
            parse(&json!({"limits":[{"kind":"weekly_all","percent":0,"is_active":false}]}))
                .unwrap();
        assert_eq!(nonbinding.selectable_headroom(0), Some(100.0));
    }

    #[test]
    fn is_active_is_a_display_hint_not_a_validity_gate() {
        let u = parse(&json!({"limits":[
            {"kind":"session","percent":15,"is_active":false},
            {"kind":"weekly_all","percent":47,"is_active":true}]}))
        .unwrap();
        assert_eq!(u.windows.len(), 2);
        assert_eq!(u.selectable_headroom(0), Some(53.0));
        assert_eq!(u.blocked(10.0, &[], 0), Some(true));
        assert_eq!(u.blocked(50.0, &[], 0), Some(false));
        let no_flag = parse(&json!({"limits":[{"kind":"weekly_all","percent":47}]})).unwrap();
        assert_eq!(no_flag.selectable_headroom(0), Some(53.0));
        let null = parse(&json!({"limits":[{"kind":"weekly_all","percent":null}]})).unwrap();
        assert_eq!(null.selectable_headroom(0), None);
        assert_eq!(null.blocked(10.0, &[], 0), None);
        let idle_model = parse(&json!({"limits":[
            {"kind":"weekly_all","percent":47,"is_active":true},
            {"kind":"weekly_scoped","percent":null,"is_active":false,"scope":{"model":{"display_name":"Fable"}}}]}))
        .unwrap();
        assert_eq!(idle_model.blocked(90.0, &["Fable".to_owned()], 0), Some(false));
    }

    #[test]
    fn an_omitted_percent_is_an_unmeasured_row_not_an_invalid_response() {
        for row in [json!({"kind":"weekly_scoped","is_active":false}), json!({"kind":"weekly_scoped"})] {
            let u = parse(&json!({"limits":[{"kind":"weekly_all","percent":47,"is_active":true}, row]})).unwrap();
            assert_eq!(u.windows.iter().find(|w| w.kind == "weekly").unwrap().used_percent, Some(47.0));
            assert_eq!(u.windows.iter().find(|w| w.kind == "weekly:unknown").unwrap().used_percent, None);
        }
    }
}
