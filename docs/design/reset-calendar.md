# Reset calendar

## Decision

Owner, 2026-12-04: Brimoria never spends a free reset. Using a reset is irreversible and resets are few. The only way Brimoria can spend one is the Codex app-server call `account/rateLimitResetCredit/consume`. We cannot test that call safely. The owner applies resets himself in his accounts. The Resets page becomes a calendar that shows which resets exist and when they expire.

Removed:

- the "Use now" button and its confirmation on the Resets page;
- the setting "Automatically use expiring Codex free resets" (`autoUseCredit`), its help text and its pause flag;
- the backend command `use_codex_credit`, automatic redemption in the automation loop, and the redemption journal writes.

Kept:

- reading Codex resets from `account/read` (`rateLimitResetCredits`);
- Claude manual reset records (Brimoria cannot read Claude resets);
- expiry reminders (14 days and the last 24 hours);
- the Accounts page reset chip and the sidebar badge;
- the "expiring" attention item on the Accounts page.

## Facts checked

- Live snapshot, 2026-12-04: each Codex account has its own resets. The ids and grant times differ, so there is nothing to deduplicate. Each reset is valid for 30 days from `grantedAt` (`expiresAt - grantedAt` = 2,592,000 s).
- [OpenAI help 20001507](https://help.openai.com/en/articles/20001507-paid-weekly-work-and-codex-rate-limit-resets) covers paid instant resets only. It says a reset "immediately restores both 5-hour and weekly usage" and changes the weekly schedule. It does not say how a free or banked reset is applied. So the page text must not name a screen or command.
- `autoUseCredit` defaults to `false` (`src-tauri/src/automation/settings.rs:107`).

## Resets page

Title "Resets". Below it, one line: "A free reset restores an account's usage limits. Brimoria only shows resets; apply one yourself in that account." No screen or command is named.

### Calendar

One list for all visible providers, grouped by expiry day, soonest first.

- Day header: the date with weekday, plus a relative label ("today", "tomorrow", "in 9 days").
- Each item shows:
  - provider icon and account name (masked names when masking is on);
  - reset number for that account ("Reset 1");
  - expiry time;
  - granted date in quiet text;
  - source: "Codex" or "entered manually" for Claude.
- Urgency follows the reminder windows:
  - red when 24 hours or less are left;
  - amber when 14 days or less are left;
  - neutral otherwise.
- A reset without `expiresAt` goes to a final group, "No expiry date".
- Used and expired resets go to a collapsed group, "Past" (closed by default), with the status chip.
- Codex accounts whose `availableCreditCount` is higher than the listed resets show one quiet line: "Codex reports N resets, M with dates."
- Empty state: "No free resets right now." For Claude it adds: "Brimoria cannot read Claude resets. Add one by hand below."

### Claude manual records

Below the calendar there is a collapsed section, "Claude resets entered by hand", with the existing ManualCreditPanel for each saved Claude account. Behaviour does not change. Records appear in the calendar like Codex ones. Date inputs must show the app locale format, not `mm/dd/yyyy` (persona finding). If the native input cannot be localised, use a date plus time input pair that follows the locale.

### Other screens

- Accounts page reset chip: unchanged ("2 resets, 13 Dec").
- Settings > Codex > Alerts: the auto-use toggle and its help are gone.
- Old settings files that contain `autoUseCredit` must still load without error, and the value is ignored.

## Acceptance

1. Nothing in the UI or the Tauri command list can spend a reset. `grep -rn "rateLimitResetCredit/consume\|use_codex_credit\|autoUseCredit" src src-tauri/src` finds only the settings-migration tolerance and tests that prove it.
2. Fixture `?state=redesign` shows a calendar with these groups: one reset under 24 h, one at 5 days, one at 20 days, one without expiry, one past.
3. The live dev build shows the 4 real Codex resets in two day groups (13 Dec and 26 Dec), each item with its account name.
4. `pnpm test`, `pnpm build` (tsc) and `cargo test --lib` pass.
5. Screens pass `ui-visual-gate`:
   - Resets page at 1240x840 and at 760x600, dark and light;
   - empty state;
   - masked names;
   - Settings > Codex > Alerts.

## Open

- Where exactly a free reset is applied in Codex is not documented. The hint stays generic until we know.
