# Next account in the provider card

Owner decision 2026-12-04: the manual strategy menu (Best account, Next in list, Next with room, Resets soonest, one-shot models) is too clever and does not show which account comes next. Replace it with one visible answer.

## Behaviour

- The status line in each provider card gets a third line: "Next: <name> - <why>". The name is the account auto-switch would move to when the active account reaches its threshold (or is disabled, or fails checks), with the current settings:
  - in list order: the first usable account by list position, other than the active one;
  - most room left: the primary account if it is usable, otherwise the usable account with the most headroom;
  - resets soonest: the primary account if it is usable, otherwise the usable account whose weekly limit resets first.
  - "usable" is the same rule auto-switch uses: saved, enabled, verified, fresh quota under its threshold with margin.
- When no account qualifies, the line says "Next: no other account is ready".
- The card header shows one button "Switch to <name>" in place of the split button and menu. It switches to exactly that account with the same command as the row Switch button. It is hidden when there is no next account.
- "Reset account order" moves from the menu into the Change panel.
- Each strategy in the Change panel gets a one-line explanation under the strategy buttons for the selected option.
- The tray popup keeps its own Best button; out of scope.

## Backend

- `decision::next_target(input, positions) -> Option<Target>` shares the candidate and ranking code with `automatic`.
- `Preview` gains `next: Option<Target>`; `preview_automation` already returns it to the UI.

## Not kept

- Manual Next in list / Next with room / Resets soonest / one-shot model selection in the card. The row Switch button covers any other account. The `switch_strategy` command stays for the popup.
