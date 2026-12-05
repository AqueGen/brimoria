# Brimoria redesign proposal

## Owner decisions approved 2026-12-03

- Use `#a8b5c8` for secondary text in the dark theme.
- Call reset credits **Free resets** in English, **Безкоштовні скидання** in Ukrainian and **Бесплатные сбросы** in Russian.
- Use **Best account** as the primary action on the provider split button. Put the other strategies in its menu.
- Save settings when they change and offer Undo in a toast.
- Apply this design to Free resets, all-account History, Alerts and resets, Accounts and data, and empty and error states.

Sources: screenshots in `plan2-screens`, `plan3-screens`, `plan4-screens`, the owner's installed settings screenshot, the independent UI review and the 2026-11-30 spec. Mockups sit next to this file (`mockup-*.html` and `.png`). Fonts in the PNGs fall back to Segoe UI if IBM Plex Sans is not installed on the rendering PC.

## 1. Problems in the current UI

### Whole app
- No app shell. Navigation is a bar of four buttons at the bottom (Refresh, Add account, Backup recovery, Settings). It eats height, Settings looks disabled, and nothing shows where you are.
- Settings, history, diagnostics and backups are all folded into one long scroll. There is a scroll inside a scroll in some screens.
- Three or four button styles, no clear primary action.
- Body text is 12-13 px with weak contrast. Status words ("active", "Needs login") are tiny coloured text, not chips.
- At wide windows the content hugs the left or sits in a narrow column with about 600 px of dead space on each side. Sections have different widths.

### Main window
- Each service has four buttons (Best, Next, Next available, Consume first), a hidden "Models for next quota-based switch" fold, an "i" and "Reset account order". That is 7 controls before the first account.
- Rows mix name, plan chip, state words, reset notes, a "5h - Research - 42%" per-model line, credit text and the source ("API"). No fixed height, so rows jump.
- Reset times ("18:57", "6 Dec") have no label. A reader cannot tell if it is a reset or a return time.
- "Unknown" is shown for both "no data yet" and "broken login".
- The "..." menu is a faint 28 px target.

### Tray popup
- "Needs login" appears twice. Three stacked orange state lines. Mixed footer button styles. The footer cuts the last row. "Start at login" and "i" sit in the popup, which is the wrong place for a setting.

### Settings
- Every row has its own "i" that expands inline and pushes content down. Every row also has its own "Reset" button. That is 20 or more identical buttons.
- 11 or more settings are visible at once, though 99% of people need 3 or 4. Names are internal words: "Binding quota windows", "Binding model quotas", "Hysteresis", "Base threshold", "Weekly and model fallback".
- "Preview decision" is a button that only works on saved settings, while edits are a draft until saved. Two modes and no explanation.
- "Swap providers" and "Reset provider order" take a whole card for a rare need.

### Details and history
- The chart squeezes all points to the right edge. The legend wraps. Axis labels carry a long "GMT+2" text. The chart sits in a nested scroll area.
- Details show GUIDs, "Request outcome", "Source" to everyone. These are only for bug reports.
- Diagnostics: key/value gap is huge, and "Fresh - Identity unverified" repeats for every account.

## 2. New information architecture

One shell. Four places, always visible, with a clear active state. No footer button bar.

| Place | What is there |
| --- | --- |
| Accounts (home) | One list per service. Attention strip. Add account. Refresh. |
| Free resets | Reset credits of all accounts with expiry, "Use now", reminders. |
| History | Usage chart for the chosen account, forecast, switch markers. Reached also from an account page. |
| Settings | General, Switching (per service), Alerts and resets, Accounts and data. |

Account page (route, not an inline expander): back arrow, three limit cards, usage history, account info. "Show technical details" opens GUID, source, last request outcome. Rename and Remove live in the account menu.

Settings pages:
- General: language, theme, start with Windows, global hotkey, update checks, hide emails, which service to show first (a two-button switch; replaces "Swap providers" and "Reset provider order").
- Switching: service switch (Claude Code / Codex), the live "What would Brimoria do right now?" card, Basics, collapsed Advanced.
- Alerts and resets: warn level, weekly-limit reminder, free-reset reminders, auto-use of expiring Codex resets.
- Accounts and data: Restore from backup (was "Backup recovery"), Diagnostics for bug reports (was "Support diagnostics"), Erase Brimoria data (danger zone at the bottom).

Basics (visible, 4 settings per service): Switch accounts automatically, Switch when usage reaches, When switching prefer, Warn me at.

Advanced (collapsed, one line of names visible): Preferred account, Limits that count (5-hour, weekly, both), Model limits that count, Different trigger for the 5-hour limit, Different trigger for the weekly limit, Check usage every, Wait between switches, Safety margin for the next account, Failed checks before switching.

Rules:
- Settings save when changed. There is no draft mode, so the live card always reflects what is saved. A toast offers Undo.
- No per-row Reset. One "Reset section to defaults" link in each section header. A changed setting shows a small amber dot, and its help popover has "Reset to default".
- The tray popup has no settings. It has: switch an account, Auto-switch chip, refresh, Open Brimoria.

## 3. Layout grid and widths

- Spacing scale 4, 8, 12, 16, 24. Card radius 12, control radius 8. Controls 34 px high (30 px small). Minimum text 13 px, body 14 px, row name 15 px.
- Shell: below 900 px wide, a top bar (52 px) with tabs. From 900 px, a left rail 200 px. The same four items in both.
- Content: one column. Every block in a page has the same width. Content max width is 960 px at wide windows, centred in the space right of the rail. Settings: sub-menu 180 px plus a form column, all form blocks identical width.
- 760 x 560 (smallest supported): top bar, one scroll area. Columns: account (flex), 5-hour 150, weekly 150, action 96, menu 34. About 4.5 rows fit before scrolling, so the attention strip is one line.
- 1400 x 900: rail 200 plus 960 container. The extra width buys two more columns: Model limit (130) and Free resets (110). Nothing else stretches.
- Popup 320 x 420: header 40, body (active account and the best candidate per service, a "+N more" line that summarises the rest), footer 46. Never cut a row; if rows do not fit, they collapse into the summary line.
- Row height is 54 px minimum and fixed per type. Columns line up across both services. Column headers repeat in the narrow layout.

## 4. Component rules

Buttons (three kinds only): Primary (light fill, one per screen: Add account, Open Brimoria, Sign in when needed), Secondary (muted fill), Danger (red outline, only in Erase data). A ghost style is allowed for Cancel. Never use green for a button, green means "ok".

Chips: one shape for state. Active (green, with a check icon), Limit reached - back 18:57 (red), Sign-in needed (red, lock icon), plan (grey). State is never only a colour: it also has text or an icon.

Account row: left edge bar (green active, red active-but-blocked), name 15 px, plan chip, then one state chip or the email. Two quota cells, each with a percentage, a bar and a labelled line "resets in 2 h 14 min" or "resets Sat 06:00". The thin tick on the bar marks the switch point. One action button ("Switch", "Switch anyway" when blocked, "Sign in" when login is broken), and a 34 px menu button with a label for screen readers. GUIDs, source and request outcome never show here.

Bars: 8 px high, rounded. Severity: green below 70, amber 70-89, red 90 or more or blocked. The percentage text takes the same colour and is bold mono, so colour is never the only signal. "No data yet" is plain grey text and is different from "Sign-in needed".

Service header: badge, name, "5 accounts", Auto chip (opens Switching settings), and one split button "Best account" with a menu: Next in list, Next with room, Resets soonest. The default is the only visible action.

Info popover (replaces the inline "i"):
- A 22 px round button next to the label, `aria-expanded`, `aria-label="About <setting>"`.
- Click, Enter or Space opens a floating card that is positioned over the content, never in the flow. Hover for 400 ms may preview it. It flips above if there is no room below.
- Closes on Esc (focus returns to the button), on click outside, and when another popover opens. Only one is open at a time.
- Implementation: HTML `popover="auto"` with `popovertarget` gives Esc, outside click and top-layer for free in the Tauri 2 webview (Chromium based on Windows). Add `role="dialog"` and `aria-labelledby`. Fallback for the macOS webview: same markup with a small script.
- Content has three fixed parts, plain words, 40 words each at most: What it does. Effect on your limits (how limits get used, when accounts get switched). Default value and when to change it. Every setting explains its effect on limits and switching.

Forms: label left (15 px, semibold), one-line helper under it in grey (13 px), control right in a fixed 300 px column. Toggle for on/off, slider with a number for percentages, two-way segmented control for choices of two or three, field with unit for numbers. Section header holds the title and one "Reset section to defaults" link. Errors show under the field in red with an icon and text, and the old value stays saved.

Empty states: a dashed card with one sentence and one primary button ("No Claude accounts yet. Add your first account." plus Add account, and "Import 3 accounts found from ccswap").

Error states: a callout with an icon, one sentence on what happened, one sentence on what to do, one button. Example: "Team seat needs sign-in. Brimoria cannot read its limits." plus Sign in. Errors that affect one account appear in the attention strip and on that row, not as stacked orange lines.

Notices: the Codex restart notice is a warning callout inside the Codex card, above the rows, with a "Got it" button. It stays until dismissed and never covers rows. The Claude Code switch needs no restart, so it gets a one-line toast.

Light theme: same tokens, mapped in the table below. The popup mockup in light is `mockup-popup-light.html`.

| Token | Dark | Light |
| --- | --- | --- |
| background | #0f172a | #f1f5f9 |
| card | #1b2336 | #ffffff |
| muted | #272f42 | #e8edf4 |
| line | #334155 | #cbd5e1 |
| text | #f8fafc | #0f172a |
| sub text | #a8b5c8 (was #94a3b8; lighter for contrast) | #475569 |
| ok / warn / crit | #22c55e / #f59e0b / #ef4444 | #15803d / #b45309 / #b91c1c |
| Claude / Codex | #d97757 / #38bdf8 | #c2410c / #0369a1 |
| primary button | #e2e8f0 on #0f172a text | #0f172a on #f8fafc text |

## 5. Copy changes

| Today | New name | One-line help |
| --- | --- | --- |
| Preview decision (plus "Preview uses saved settings. Draft edits take effect after saving.") | What would Brimoria do right now? (a live card, not a button; "Check again") | "A read-only check with your current settings. Nothing is switched." |
| Automatic switching | Switch accounts automatically | When the account in use gets close to its limit, move to a better one. |
| Base threshold | Switch when usage reaches | Used for both the 5-hour and the weekly limit. |
| Automatic strategy: Best / Consume first | When switching, prefer: Most room left / Resets soonest | Most room left keeps the safest account. Resets soonest uses limits that would refill first. |
| Primary account | Preferred account (Advanced) | Brimoria goes back to it when it has room again. |
| Binding quota windows | Limits that count (Advanced): 5-hour, Weekly, Both | Which limit can trigger a switch. |
| Binding model quotas | Model limits that count (Advanced) | Extra limits, for example Fable weekly, that can trigger a switch. |
| Weekly and model fallback / 5-hour override / Weekly override | Different trigger for the weekly limit / for the 5-hour limit (Advanced) | Empty means the main trigger is used. |
| Polling cadence | Check usage every (Advanced) | Shorter is faster to react, and sends more requests. |
| Cooldown | Wait between switches (Advanced) | Stops switching back and forth. |
| Hysteresis | Safety margin for the next account (Advanced) | The new account must be this far below the trigger. |
| Consecutive failure count | Failed checks before switching (Advanced) | Avoids a switch because of a short network problem. |
| Best / Next / Next available / Consume first | Most room left / Next in list / Next with room / Resets soonest | The default shown as the button "Best account"; the others in its menu. |
| Reset credits | Free resets | |
| Backup recovery | Restore from backup | Logins that Brimoria saved but could not match to an account. |
| Support diagnostics | Diagnostics for bug reports | |
| Reset local data | Erase Brimoria data | Removes accounts copies, settings and history. Your Claude Code and Codex logins stay. |
| Swap providers, Reset provider order | Show first: Claude Code / Codex (General) | |
| Needs login | Sign-in needed | |
| Quota blocked / stale / back 19:20 | Limit reached - back 19:20 | Always a verb and a label with a time. |
| Quota | Limit (everywhere) | |
| Unknown | No data yet, or Sign-in needed | Two different states. |

Dialog copy for add account: "Sign in with the browser" (opens the sign-in page, current login untouched), "Save the login I use right now", "Found on this PC from older tools" with the line "ccswap and cxswap files are only copied, never changed."

Popover text for "Switch when usage reaches" (example for all others): What it does: Brimoria moves to another account once the one in use has used this much of its limit. Effect on your limits: lower switches earlier and keeps more room in reserve; higher uses each account longer but you may hit the limit before a switch. Default 90%: lower it if you often hit a limit in the middle of a task.

## 6. Mockup index

| File | Screen |
| --- | --- |
| mockup-main-760x560 | Main window, smallest size |
| mockup-main-1400x900 | Main window, wide, with model and free-reset columns |
| mockup-popup-320x420 (and -light) | Tray popup |
| mockup-settings | Switching settings for Claude Code, "i" popover open |
| mockup-details | Account page with limit history and forecast |
| mockup-add-import | Add account and import from older tools |
| mockup-codex-switch | Codex switch with restart notice |

## 7. Not covered, to do in the build plan
Free resets page, History page for all accounts, Alerts and Accounts and data pages, error and empty states as separate mockups, uk and ru text length check (Ukrainian and Russian strings are about 20% longer; columns use flexible name width and nowrap chips, so only popovers and helper lines grow).
