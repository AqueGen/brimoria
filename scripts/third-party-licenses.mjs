import { execFileSync } from "node:child_process";
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const run = (cmd, args, cwd) => execFileSync(cmd, args, { cwd, encoding: "utf8", shell: process.platform === "win32", maxBuffer: 256 << 20 });
const LICENCE_FILE = /^(licen[cs]e|copying|notice|unlicense|copyright)([-._].*)?$/i;

const licenceTexts = (dir) => readdirSync(dir, { withFileTypes: true })
  .filter((entry) => entry.isFile() && LICENCE_FILE.test(entry.name))
  .sort((a, b) => a.name.localeCompare(b.name))
  .map((entry) => readFileSync(join(dir, entry.name), "utf8").replace(/\r\n/g, "\n").trim());

const shipped = new Set(run("cargo", ["tree", "-e", "normal", "--target", "all", "--prefix", "none", "-f", "{p}"], "src-tauri")
  .split(/\r?\n/).map((line) => line.replace(" (*)", "").replace(" (proc-macro)", "").split(" ").slice(0, 2).join(" ")).filter(Boolean));
const metadata = JSON.parse(run("cargo", ["metadata", "--format-version", "1", "--locked"], "src-tauri"));
const rust = metadata.packages
  .filter((p) => shipped.has(`${p.name} v${p.version}`) && p.name !== "brimoria")
  .map((p) => ({ name: p.name, version: p.version, licence: p.license ?? "", authors: p.authors ?? [], source: p.repository ?? `https://crates.io/crates/${p.name}`, texts: licenceTexts(dirname(p.manifest_path)) }));

const js = Object.values(JSON.parse(run("pnpm", ["licenses", "list", "--prod", "--json"], "."))).flat()
  .flatMap((p) => p.paths.map((path) => {
    const pkg = JSON.parse(readFileSync(join(path, "package.json"), "utf8"));
    return { name: pkg.name, version: pkg.version, licence: pkg.license ?? "", source: p.homepage ?? `https://www.npmjs.com/package/${pkg.name}`, texts: licenceTexts(path) };
  }));

const packages = [...js, ...rust].sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));
const existing = packages.flatMap((p) => p.texts);
const standard = (marker) => existing.find((text) => text.startsWith(marker) || text.includes(`\n${marker}`));
// Upstream licence files for crates that publish none, copied verbatim from each project's repository (see scripts/licence-texts/README.md).
const VENDORED = {
  "alloc-stdlib": "rust-alloc-no-stdlib.txt",
  block2: "objc2.txt", objc2: "objc2.txt", "objc2-encode": "objc2.txt", "objc2-foundation": "objc2.txt",
  dlopen2: "dlopen2.txt", dlopen2_derive: "dlopen2.txt",
  "webview2-com": "webview2-rs.txt", "webview2-com-macros": "webview2-rs.txt", "webview2-com-sys": "webview2-rs.txt",
};
for (const p of packages.filter((p) => p.texts.length === 0)) {
  const vendored = VENDORED[p.name];
  const text = vendored ? readFileSync(join("scripts", "licence-texts", vendored), "utf8").replace(/\r\n/g, "\n").trim()
    : /Apache-2\.0/.test(p.licence) ? standard("Apache License")
    : /MPL-2\.0/.test(p.licence) ? standard("Mozilla Public License Version 2.0")
    : undefined;
  if (text) p.texts = [text];
}
const missing = packages.filter((p) => p.texts.length === 0);
if (missing.length) {
  console.error(`No verified licence text for: ${missing.map((p) => `${p.name} ${p.version} (${p.licence}, ${p.source})`).join("; ")}. Copy the upstream licence file into scripts/licence-texts/ and map it in VENDORED.`);
  process.exit(1);
}
const groups = new Map();
for (const p of packages.filter((p) => p.texts.length)) {
  const text = p.texts.join("\n\n----\n\n");
  groups.set(text, [...(groups.get(text) ?? []), `${p.name} ${p.version}`]);
}

const out = [
  "# Third-party licences",
  "",
  "Brimoria ships the open source components below. Each keeps its own licence. Identical licence texts are printed once, after the list of components they cover. Code adapted from ccswap and claude-swap is credited in THIRD_PARTY_NOTICES.md.",
  "",
  "Regenerate with `node scripts/third-party-licenses.mjs`.",
  "",
  "## Components",
  "",
  "| Component | Version | Licence | Source |",
  "|---|---|---|---|",
  ...packages.map((p) => `| ${p.name} | ${p.version} | ${p.licence} | ${p.source} |`),
  "",
  "## Licence texts",
  "",
  ...[...groups].flatMap(([text, names]) => [`### ${names.join(", ")}`, "", "```text", text, "```", ""]),
];
writeFileSync("THIRD_PARTY_LICENSES.md", out.join("\n"));
console.log(`components ${packages.length}, texts ${groups.size}, without file ${missing.length}`);
