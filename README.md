# Brimoria

Brimoria is a tray app for people who use more than one Claude Code or Codex subscription account. It shows the limits of every saved account, switches the active account in one click, and can switch automatically when the current account runs low.

Windows is the main platform. macOS builds are published too, but on macOS only Codex accounts are supported for now; Claude Code account management is Windows-only.

## Install

Download the latest installer from [Releases](https://github.com/AqueGen/brimoria/releases/latest).

- **Windows:** run `Brimoria_x.y.z_x64-setup.exe`. The installer is not code-signed, so Windows SmartScreen may show "Windows protected your PC". Click **More info**, then **Run anyway**.
- **macOS:** open the `.dmg` and drag Brimoria to Applications. The app is not notarized, so macOS blocks the first start. Open **System Settings > Privacy & Security**, find the message about Brimoria and click **Open Anyway**, then confirm.

Brimoria updates itself. Updates are signed, and the app installs only updates signed by this project's key.

## What it does

- Shows the 5-hour and weekly limits of every saved Claude Code and Codex account, with reset times.
- Switches the active account from the tray popup or the main window. **Best** picks the usable account with the most limit left; **Next** and **Next available** rotate through saved accounts; **Consume first** uses the account whose weekly limit resets soonest.
- Switches automatically when the active account reaches a threshold (default 90%), with a cooldown and safety checks. You can set a primary account to return to.
- Notifies you at 80% usage, after automatic switches, when limits recover, and when a sign-in fails.
- Reminds you about reset credits before they expire (default 7, 3 and 1 days before).
- Keeps a limit history with charts and a forecast.
- Interface in English, Ukrainian and Russian.

Every setting has an info button that explains what it changes and how it affects your limits.

## Privacy

- Account credentials stay on your computer, in the Brimoria data folder and in the places Claude Code and Codex already use. Brimoria never sends them anywhere except to the provider they belong to.
- Brimoria talks only to the account providers (Anthropic for Claude usage and token refresh, the local Codex CLI for Codex) and to GitHub for update checks.
- There is no telemetry and no analytics.
- **Settings > Data** can erase all Brimoria data from the computer.

## Build from source

You need Node.js 24, pnpm and a stable Rust toolchain ([Tauri prerequisites](https://tauri.app/start/prerequisites/)).

```
pnpm install
pnpm tauri dev
```

Checks: `pnpm test`, `pnpm build`, `cargo test --manifest-path src-tauri/Cargo.toml`. Release steps are in [docs/RELEASING.md](docs/RELEASING.md).

## Licence

MIT, see [LICENSE](LICENSE). Bundled open source components are listed in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md); code adapted from ccswap and claude-swap is credited in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Brimoria is an independent project. It is not affiliated with Anthropic or OpenAI.
