# Account order as priority, drag reorder, switching panel on the Accounts page

Owner decisions, 2026-12-04:
- The drag handle is always visible. There is no separate "move mode".
- The default automatic strategy is "In list order".

## 1. Drag reorder (code area: account rows and ordering UI)

- Every saved account row shows a drag handle (six dots) at its left edge, always visible.
- Dragging a row and dropping it above or below another row of the same provider moves it there. The drop calls the existing `update_account_order` edit `{ op: "move", service, id, anchor, after }`.
- While dragging: the dragged row is semi-transparent, and a 2 px accent line shows the drop position. A drop on another provider's table is refused (no line shown).
- Keyboard: the handle is a focusable button with label "Move {account}". Alt+ArrowUp / Alt+ArrowDown on the focused handle (or row) moves the account one place up or down with the same `move` edit.
- A row click still switches. Starting a drag on the handle never switches.
- The old "Position" field, "Move relative to this account", "Move before", "Move after" and "Move or swap" controls are removed from the row menu. Provider order (Claude Code first or Codex first) stays where it is in Settings.
- The unsaved active account (pinned on top) has no handle.
- On an order error the row returns to its place and the existing order error text is shown.

## 2. "In list order" strategy (code area: switching rules)

- New automatic strategy `in-order` (Rust `Strategy::InOrder`), the new default. Existing saved choices `best` and `consume-first` keep working.
- Priority is the saved account order of that provider: the first row is used first.
- Leave the current account (quota gate, disabled, failures, exactly as today): go to the first eligible account in list order.
- Return: when the current account is usable but an account placed higher in the list is eligible (usable and with margin, as today), switch back to the higher one. Cooldown and hysteresis apply as they do for the primary-account return today.
- With `in-order`, the "Preferred account" setting is not used and is hidden in Settings; the top row is the preferred account. With the other strategies it works as today.
- Labels: en "In list order", uk "За порядком у списку", ru "По порядку в списке". Help text explains that the list order is the priority and the rows can be dragged.
- The decision preview ("What would Brimoria do right now?") names the reason: "Return to {name}, which is higher in your list." / "Move to {name}, the next account in your list."

## 3. Switching panel on the Accounts page (code area: switching rules)

- The "Auto 90%" chip in each provider card header becomes a button. It opens a compact panel inside that card, under the header.
- The panel shows: automatic switching on/off, the "Switch when usage reaches" threshold (slider + number), the strategy choice (In list order / Most room left / Resets soonest), and one line with the current decision preview for that provider ("Next: {name}, because ..." or "Stay on {name}: ...").
- It edits the same settings as Settings - Switching, through the same commands, so both places always agree. A link "All switching settings" opens Settings - Switching for that provider.
- Closing: the same chip button, Escape, or a click outside the panel.

## Checks

- Rust unit tests for `in-order`: departure picks the first eligible by position; return to a higher eligible account; stays when the current account is the highest eligible; respects cooldown; ignores `primary`.
- UI tests: drag drop calls `move` with the right anchor and side; Alt+Arrow moves; drag on the handle does not switch; the old position controls are gone; the header chip opens the panel and a threshold change calls the same settings update as Settings.
- Screens: Accounts page en/uk/ru at 760 and 1400 with the handle visible, during a drag, and with the switching panel open.
