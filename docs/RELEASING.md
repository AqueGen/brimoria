# Releasing Brimoria

Releases are managed by [release-please](https://github.com/googleapis/release-please) in `.github/workflows/release.yml`.

## How a release happens

1. Merge pull requests into `main` with [Conventional Commits](https://www.conventionalcommits.org/) titles (`feat: ...`, `fix: ...`). Squash merges use the PR title as the commit message.
2. On every push to `main`, release-please opens or updates a release pull request. It bumps the version in `version.txt`, `package.json`, `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`, and writes `CHANGELOG.md`. Before 1.0, `feat` bumps the minor version and `fix` the patch version.
3. Before merging the release pull request, run `node scripts/third-party-licenses.mjs` on its branch if dependencies changed since the last release, and commit `THIRD_PARTY_LICENSES.md` (it is bundled into every installer).
4. Merge the release pull request. release-please creates the `vX.Y.Z` tag and a draft GitHub release with the changelog. The tag is created at once (`force-tag-creation`), so the next release pull request starts from it. A draft is invisible to installed apps.
5. In the same workflow run, the `build` job builds Windows (NSIS + MSI), macOS aarch64 and macOS x86_64 one after another (`max-parallel: 1`) from the release commit, signs the updater bundles and uploads them and `latest.json` to the draft.
6. The `publish` job downloads the draft's assets and runs `scripts/release-gate.mjs`: the `latest.json` version matches the tag, `windows-x86_64`, `darwin-aarch64` and `darwin-x86_64` are present, and every entry (including installer-specific ones such as `windows-x86_64-msi`) points to an asset of this draft whose signature verifies with `minisign` against `plugins.updater.pubkey` of the release commit. Only then it publishes the release and marks it as latest. A release older than the published latest one is published without the latest mark, so the updater feed never goes backwards; a failed lookup of the latest release stops the publication.

The first release is `0.1.0` (`initial-version` in `release-please-config.json`; the manifest starts at the `0.0.0` bootstrap marker).

Installed apps read `https://github.com/AqueGen/brimoria/releases/latest/download/latest.json`, so they see a release only after `publish` succeeds.

## If a release run fails

The draft stays. Fix the cause, then open Actions > Release > Run workflow, enter the tag (for example `v0.1.0`) and run it. The run finds the draft by its tag, builds its commit again, uploads the assets and publishes after the same check. Re-running only the failed jobs of the original run also works when the cause was temporary.

Tags and releases created with `GITHUB_TOKEN` do not start other workflows, so the build runs inside the release workflow. Pull requests created with `GITHUB_TOKEN` do not start CI either, so CI does not run on the release pull request (it only changes versions and the changelog). To run CI on it anyway, close and reopen it by hand.

Repository setting needed once: Settings > Actions > General > "Allow GitHub Actions to create and approve pull requests".

The tauri-action README (action-v1.0.0) does not say whether concurrent matrix jobs overwrite each other's `latest.json`, so the jobs run one at a time.

## Pinned actions

`actions/checkout`, `pnpm/action-setup`, `actions/setup-node` and `tauri-apps/tauri-action` are pinned to exact release tags. `googleapis/release-please-action@v4`, `dtolnay/rust-toolchain@stable` and `swatinem/rust-cache@v2` use a moving ref.

## macOS and Gatekeeper

macOS builds are not Apple-signed or notarized. On first run macOS blocks the app; the user opens System Settings > Privacy & Security and clicks Open Anyway. The updater signature is a separate mechanism and works regardless.

## Updater signing key

The public key is in `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`. Repository secrets:

- `TAURI_SIGNING_PRIVATE_KEY` - the content of the private key file
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` - its password

The private key and its password are kept outside the repository by the maintainer. The `publish` job checks signatures against the public key in the release commit, so a secret that does not match that key fails the release instead of shipping updates clients would reject.

Rotating the key breaks updates for every installed copy: they only trust the old public key. Rotate only when the key is compromised or lost, and treat it as the case below.

## If the private key is lost

Installed copies only accept updates signed by the key whose public half is inside them. With the key lost, every installed copy can never update again: users must download and reinstall a new build by hand, and that build carries a new public key.
