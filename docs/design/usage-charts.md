# Usage charts: all accounts on one chart, tokens per account and per project

Owner decisions, 2026-12-04:
- One chart in Account details can show all accounts of a provider. By default it shows all of them; the user can pick which ones.
- Token usage per account over time, and tokens per project.
- Token data comes from our own reading of the local logs (not ccusage).

## Facts checked 2026-12-04

- Claude Code writes one JSON line per event to `~/.claude/projects/<project>/<session>.jsonl`, plus subagent files in `<session>/` subfolders. Assistant lines have `timestamp`, `cwd`, `sessionId`, `requestId`, `message.id`, `message.model` and `message.usage` with `input_tokens`, `cache_creation_input_tokens`, `cache_read_input_tokens`, `output_tokens`. There is no account field.
- The same API response is written several times. In the 20 newest transcripts, 12275 lines carried `usage` but only 5974 unique `message.id + requestId` pairs. Counting must deduplicate on that pair.
- Codex writes `~/.codex/sessions/YYYY/MM/DD/*.jsonl` (303 files on this machine). The first line, `session_meta`, has `cwd`, `creator_account_id` and `creator_user_id`. `event_msg` lines of type `token_count` carry `info.last_token_usage` (`input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens`, `total_tokens`) and a running `total_token_usage`.
- Brimoria already keeps limit history per account in its journal (`journal.rs`) and draws one account in `AccountHistory.tsx`.

## 1. All accounts on one limit chart (code area: history UI and journal query)

- The chart in Account details gets an account picker above it: one chip per saved account of that provider, all on by default, plus "All". Each account has its own line colour; the colour is stable for that account in every chart.
- Lines show the same used % points as today, for the chosen window (5h or weekly). The switch threshold line stays.
- Hover or tap on the chart shows, for that moment, each account's used % and which account was active.
- The active account at each moment is marked under the chart as a thin band in that account's colour, built from switch records.
- The current one-account view stays available: picking a single chip gives exactly today's chart.
- New query: history for many accounts of one provider in one call, so the UI does not send one request per account.

## 2. Token usage from local logs (code area: new log reader in Rust)

- A background reader indexes the Claude and Codex log folders of the live homes. It reads only these fields: time, project folder (`cwd`), model, token counts, ids for deduplication, and for Codex the account ids. It never reads or stores message text.
- The index lives in Brimoria's app data folder. It remembers the read offset of each file, so a refresh reads only new lines. A changed or shorter file is read again from the start.
- Account attribution:
  - Codex: match `creator_account_id` + `creator_user_id` of the session to a saved account (workspace id + user id). No match: "Other account".
  - Claude: the logs have no account. Use Brimoria's switch journal: a line belongs to the account that was live at its timestamp, rounded down to the minute (the index keeps minute buckets to stay small, so a response in the same minute as a switch can go to the previous account). Lines from before the first journal record, or from a gap, go to "Unknown account".
- Project: the `cwd` folder. If `cwd` is a git worktree (its `.git` is a file that points to the main repo), it counts for the main repo. The label is the last folder name; the full path shows on hover.
- Total tokens shown = input + cache write + output (+ reasoning for Codex). Cache reads are shown separately in the hover detail, because they are very large and cheap and would hide everything else. The hover lists every kind.

## 3. Usage page (code area: new UI)

- A "Usage" tab in the main window, per provider.
- Range: 24 h (hourly bars), 7 days, 30 days (daily bars). Default 7 days.
- Chart 1: stacked bars of tokens per account over time. The account picker works like in section 1.
- Chart 2: top 8 projects by tokens in the range, as horizontal bars, plus "Other". Clicking a project filters chart 1 to that project.
- Small totals line: tokens in the range, per account.
- Empty states: "No logs found in {folder}" and "Reading logs..." with progress while the first index runs.

## Out of scope

- Money cost per token. Prices change and subscription use has no per-token bill.
- Logs from other machines or other config homes.
- Re-attributing old Claude logs from before Brimoria's journal started.

## Checks

- Rust tests with fixture log folders only (never the real home): dedup of repeated `message.id + requestId`; subagent files counted; offset resume reads only new lines; truncated file is re-read; Claude attribution by switch timeline including the "Unknown account" gap; Codex attribution by account ids and the "Other account" case; worktree path counts for its repo; no message text in the index file.
- UI tests: picker defaults to all; single pick equals today's chart; project click filters the time chart; empty and loading states.
- Performance: first index of 600 Claude transcripts and 300 Codex sessions under 10 s on this machine, refresh under 1 s; measure on a copy of the folders.
- Screens: Account details with 3+ accounts, Usage tab at 760 and 1400, en/uk/ru.

## Open questions for the owner

- Should cache reads count in the main total? Default in this spec: no, shown in hover only.
- Is "Usage" a separate tab, or a section under Account details? Default in this spec: separate tab.
