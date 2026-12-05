use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_positioner::{Position, WindowExt};

use crate::commands::AppState;
use crate::domain::{Severity, effective_used, severity};
use crate::i18n::{self, Lang, error_text, tr};
use crate::poller::{AccountView, Snapshot};

const TRAY_ID: &str = "main";
const SIZE: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    Ok,
    Warn,
    Crit,
    Idle,
}

fn general_worst(a: &AccountView, now: i64) -> f64 {
    a.windows
        .iter()
        .filter(|w| w.kind == "5h" || w.kind == "weekly")
        .map(|w| effective_used(w, now))
        .fold(0.0, f64::max)
}

fn account_state(a: &AccountView, now: i64) -> TrayState {
    if a.error.is_some() || a.blocked {
        return TrayState::Crit;
    }
    if a.provider.as_ref().is_some_and(|p| p.health != crate::claude::http::Health::Fresh) || !a.windows.iter().any(|w| w.kind == "5h" || w.kind == "weekly") {return TrayState::Idle;}
    match severity(general_worst(a, now), a.blocked) {
        Severity::Ok => TrayState::Ok,
        Severity::Warn => TrayState::Warn,
        Severity::Crit => TrayState::Crit,
    }
}

fn rank(s: TrayState) -> u8 {
    match s {
        TrayState::Idle => 0,
        TrayState::Ok => 1,
        TrayState::Warn => 2,
        TrayState::Crit => 3,
    }
}

pub fn tray_state(snap: &Snapshot) -> TrayState {
    snap.accounts
        .iter()
        .filter(|a| a.active)
        .map(|a| account_state(a, snap.taken_at))
        .max_by_key(|s| rank(*s))
        .unwrap_or(TrayState::Idle)
}

const TOOLTIP_MAX: usize = 127;

pub fn tray_tooltip(snap: &Snapshot, lang: Lang) -> String {
    let text = tooltip_text(snap, lang);
    if text.encode_utf16().count() <= TOOLTIP_MAX {
        return text;
    }
    let mut cut = String::new();
    let mut units = 0;
    for c in text.chars() {
        units += c.len_utf16();
        if units > TOOLTIP_MAX - 3 {
            break;
        }
        cut.push(c);
    }
    format!("{cut}...")
}

fn tooltip_text(snap: &Snapshot, lang: Lang) -> String {
    let load = |a: &AccountView| {
        if let Some(error) = &a.error {
            return error_text(lang, error);
        }
        let unknown = || tr(lang, "unknown").to_owned();
        if a.provider.as_ref().is_some_and(|p| p.health != crate::claude::http::Health::Fresh) {
            return unknown();
        }
        ["5h", "weekly"].map(|kind| a.windows.iter().find(|w| w.kind == kind)
            .map(|w| format!("{}%", effective_used(w, snap.taken_at).round())).unwrap_or_else(unknown)).join(" / ")
    };
    if snap.accounts.iter().any(|a| a.active && a.service == crate::domain::Service::Claude) {
        let parts: Vec<String> = [crate::domain::Service::Codex, crate::domain::Service::Claude].iter().filter_map(|s| {
            let a = snap.accounts.iter().find(|a| a.active && a.service == *s)?;
            let name = if *s == crate::domain::Service::Claude {"Claude"} else {"Codex"};
            Some(format!("{name} {}", load(a)))
        }).collect();
        return format!("Brimoria - {}", parts.join("; "));
    }
    let Some(a) = snap.accounts.iter().find(|a| a.active && a.service == crate::domain::Service::Codex) else {
        return tr(lang, "no_active").into();
    };
    format!("Brimoria - Codex {} {}", a.email, load(a))
}

fn colour(s: TrayState) -> [u8; 3] {
    match s {
        TrayState::Ok => [0x22, 0xc5, 0x5e],
        TrayState::Warn => [0xf5, 0x9e, 0x0b],
        TrayState::Crit => [0xef, 0x44, 0x44],
        TrayState::Idle => [0x94, 0xa3, 0xb8],
    }
}

const MARK: [(u32, u32, u32, u32); 7] = [
    (2, 2, 30, 6),
    (2, 10, 6, 30),
    (10, 10, 14, 30),
    (2, 26, 14, 30),
    (18, 10, 22, 30),
    (26, 10, 30, 30),
    (18, 26, 30, 30),
];

fn in_mark(x: u32, y: u32) -> bool {
    MARK.iter().any(|&(x0, y0, x1, y1)| x >= x0 && x < x1 && y >= y0 && y < y1)
}

fn icon(s: TrayState) -> Image<'static> {
    let [r, g, b] = colour(s);
    let mut px = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            px.extend_from_slice(&[r, g, b, if in_mark(x, y) { 255 } else { 0 }]);
        }
    }
    Image::new_owned(px, SIZE, SIZE)
}

pub fn update(app: &AppHandle, snap: &Snapshot) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(icon(tray_state(snap))));
        let (lang, mask) = presentation(app);
        let _ = tray.set_tooltip(Some(presented_tooltip(snap, lang, mask)));
    }
}

fn presentation(app: &AppHandle) -> (Lang, bool) {
    app.try_state::<crate::general_settings::GeneralSettings>()
        .map(|settings| {
            let preferences = settings.view().effective;
            (preferences.lang(), preferences.mask_identities)
        })
        .unwrap_or_else(|| (i18n::current(), false))
}

fn presented_tooltip(snap: &Snapshot, lang: Lang, mask: bool) -> String {
    if !mask {
        return tray_tooltip(snap, lang);
    }
    let mut shielded = snap.clone();
    for row in &mut shielded.accounts {
        row.email = i18n::masked_account(lang, row.provider.as_ref().and_then(|p| p.id.as_deref()));
        if row.error.is_some() {
            row.error = Some(tr(lang, "unknown").into());
        }
    }
    tray_tooltip(&shielded, lang)
}

struct TrayMenu([MenuItem<tauri::Wry>; 3]);

pub(crate) fn apply_presentation(app: &AppHandle, snap: &Snapshot) {
    let (lang, _) = presentation(app);
    if let Some(menu) = app.try_state::<TrayMenu>() {
        for (item, label) in menu.0.iter().zip(["open", "refresh", "quit"]) {
            let _ = item.set_text(tr(lang, label));
        }
    }
    update(app, snap);
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

static POPUP_HIDDEN_AT: AtomicI64 = AtomicI64::new(0);

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

pub fn hide_popup(w: &WebviewWindow) {
    POPUP_HIDDEN_AT.store(now_ms(), Ordering::Relaxed);
    let _ = w.hide();
}

pub(crate) fn show_popup(app: &AppHandle) {
    let Some(popup) = app.get_webview_window("popup") else { return };
    if !popup.is_visible().unwrap_or(false) {
        if popup.move_window_constrained(Position::TrayCenter).is_err() {
            let monitor = app.cursor_position().ok()
                .and_then(|point| app.monitor_from_point(point.x, point.y).ok().flatten())
                .or_else(|| app.primary_monitor().ok().flatten());
            if let (Some(monitor), Ok(size)) = (monitor, popup.outer_size()) {
                let work = monitor.work_area();
                let x = work.position.x + work.size.width.saturating_sub(size.width).saturating_sub(12) as i32;
                let y = work.position.y + work.size.height.saturating_sub(size.height).saturating_sub(12) as i32;
                let _ = popup.set_position(tauri::PhysicalPosition::new(x, y));
            }
        }
        let _ = popup.show();
    }
    let _ = popup.set_focus();
}

fn toggle_popup(app: &AppHandle) {
    let Some(w) = app.get_webview_window("popup") else { return };
    if w.is_visible().unwrap_or(false) {
        hide_popup(&w);
    } else if now_ms() - POPUP_HIDDEN_AT.load(Ordering::Relaxed) > 250 {
        show_popup(app);
    }
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let (lang, _) = presentation(app);
    let open = MenuItem::with_id(app, "open", tr(lang, "open"), true, None::<&str>)?;
    let refresh = MenuItem::with_id(app, "refresh", tr(lang, "refresh"), app.try_state::<AppState>().is_some(), None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", tr(lang, "quit"), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &refresh, &quit])?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon(TrayState::Idle))
        .tooltip(tr(lang, "no_active"))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "refresh" => {
                if let Some(state) = app.try_state::<AppState>() {
                    state.refresh_manual();
                }
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            tauri_plugin_positioner::on_tray_event(tray.app_handle(), &event);
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                toggle_popup(tray.app_handle());
            }
        })
        .build(app)?;
    app.manage(TrayMenu([open, refresh, quit]));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_halves_cleanly_to_16_px() {
        for y in (0..SIZE).step_by(2) {
            for x in (0..SIZE).step_by(2) {
                let v = in_mark(x, y);
                assert!([(x + 1, y), (x, y + 1), (x + 1, y + 1)].iter().all(|&(a, b)| in_mark(a, b) == v), "block {x},{y}");
            }
        }
        assert!(in_mark(16, 3) && !in_mark(16, 8) && !in_mark(8, 20) && in_mark(8, 28) && !in_mark(16, 28));
    }
    use crate::domain::LimitWindow;
    use crate::domain::Service;

    fn acct(active: bool, five: f64, weekly: f64, blocked: bool, error: Option<&str>) -> AccountView {
        AccountView {
            service: Service::Codex,
            key: "k".into(),
            email: "a@x.com".into(),
            plan: "team".into(),
            active,
            saved: true,
            disabled: false,
            windows: vec![
                LimitWindow { kind: "5h".into(), used_percent: five, resets_at: None },
                LimitWindow { kind: "weekly".into(), used_percent: weekly, resets_at: None },
            ],
            credits: vec![],
            blocked,
            headroom: 0.0,
            free_at: None,
            error: error.map(String::from),
            updated_at: 0,
            provider: None,
        }
    }

    fn snap(accounts: Vec<AccountView>) -> Snapshot {
        Snapshot { accounts, taken_at: 1000, observations: vec![] }
    }

    #[test]
    fn tray_colour_is_worst_active_severity() {
        assert_eq!(tray_state(&snap(vec![])), TrayState::Idle);
        assert_eq!(tray_state(&snap(vec![acct(false, 100.0, 100.0, true, None)])), TrayState::Idle);
        assert_eq!(tray_state(&snap(vec![acct(true, 50.0, 10.0, false, None)])), TrayState::Ok);
        assert_eq!(tray_state(&snap(vec![acct(true, 75.0, 10.0, false, None)])), TrayState::Warn);
        assert_eq!(tray_state(&snap(vec![acct(true, 10.0, 10.0, true, None)])), TrayState::Crit);
        assert_eq!(tray_state(&snap(vec![acct(true, 10.0, 10.0, false, Some("needs login"))])), TrayState::Crit);
        assert_eq!(
            tray_state(&snap(vec![acct(true, 50.0, 10.0, false, None), acct(false, 100.0, 100.0, true, None)])),
            TrayState::Ok
        );
    }

    #[test]
    fn tooltip_names_the_active_account_and_its_windows() {
        assert_eq!(tray_tooltip(&snap(vec![]), Lang::En), "Brimoria - Codex: no active account");
        assert_eq!(
            tray_tooltip(&snap(vec![acct(true, 41.6, 8.0, false, None)]), Lang::En),
            "Brimoria - Codex a@x.com 42% / 8%"
        );
        assert_eq!(
            tray_tooltip(&snap(vec![acct(true, 41.6, 8.0, false, Some("needs login"))]), Lang::En),
            "Brimoria - Codex a@x.com needs login"
        );
        assert_eq!(
            tray_tooltip(&snap(vec![acct(true, 41.6, 8.0, false, Some("needs login"))]), Lang::Uk),
            "Brimoria - Codex a@x.com потрібен вхід"
        );
        assert_eq!(
            tray_tooltip(&snap(vec![acct(true, 41.6, 8.0, false, Some("codex not found"))]), Lang::Ru),
            "Brimoria - Codex a@x.com CLI не найден"
        );
        assert_eq!(tray_tooltip(&snap(vec![]), Lang::Uk), "Brimoria - Codex: немає активного акаунта");
        assert_eq!(tray_tooltip(&snap(vec![]), Lang::Ru), "Brimoria - Codex: нет активного аккаунта");
    }

    #[test]
    fn masked_tooltip_omits_identity_and_raw_error() {
        let row = acct(true, 40.0, 10.0, false, Some("identity-sentinel"));
        let tooltip = presented_tooltip(&snap(vec![row]), Lang::Uk, true);
        assert!(tooltip.contains("Акаунт"));
        assert!(!tooltip.contains("a@x.com"));
        assert!(!tooltip.contains("identity-sentinel"));
    }

    #[test]
    fn long_tooltip_is_cut_on_a_char_boundary() {
        let long = "ошибка ".repeat(40);
        let t = tray_tooltip(&snap(vec![acct(true, 1.0, 1.0, false, Some(&long))]), Lang::En);
        assert_eq!(t.chars().count(), 127);
        assert!(t.ends_with("..."));
    }

    #[test]
    fn tooltip_counts_utf16_units_and_keeps_surrogate_pairs() {
        let long = "😀".repeat(100);
        let t = tray_tooltip(&snap(vec![acct(true, 1.0, 1.0, false, Some(&long))]), Lang::En);
        assert!(t.encode_utf16().count() <= 127);
        assert!(t.ends_with("😀..."));
    }

    #[test]
    fn tooltip_and_severity_include_both_services_and_unknown_is_not_zero() {
        let codex = acct(true, 10.0, 20.0, false, None);
        let mut claude = acct(true, 95.0, 25.0, true, None);
        claude.service = crate::domain::Service::Claude;
        let both = snap(vec![codex, claude.clone()]);
        let tooltip = tray_tooltip(&both, Lang::En);
        assert!(tooltip.contains("Codex") && tooltip.contains("Claude"));
        assert_eq!(tray_state(&both), TrayState::Crit);
        claude.windows.clear(); claude.blocked = false;
        assert!(tray_tooltip(&snap(vec![claude.clone()]), Lang::En).contains("unknown"));
        assert_eq!(tray_state(&snap(vec![claude])), TrayState::Idle);
        let mut codex = acct(true, 10.0, 20.0, false, None);
        codex.windows.remove(0);
        assert!(tray_tooltip(&snap(vec![codex.clone()]), Lang::En).ends_with("unknown / 20%"));
        codex.windows.clear();
        codex.blocked = true;
        assert_eq!(tray_state(&snap(vec![codex])), TrayState::Crit);
    }
}
