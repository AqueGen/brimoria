import fs from "node:fs";
import path from "node:path";

const TAG_RE = /^v(\d+)\.(\d+)\.(\d+)$/;
const REQUIRED = ["windows-x86_64", "darwin-aarch64", "darwin-x86_64"];

function fail(message) {
  console.error(message);
  process.exit(1);
}

function parseTag(tag) {
  const m = TAG_RE.exec(tag ?? "");
  if (!m) throw new Error(`not a vX.Y.Z tag: ${tag}`);
  return m.slice(1).map(Number);
}

export function checkManifest({ manifest, assets, tag, repo, pubkey }) {
  if ("v" + manifest.version !== tag) throw new Error(`latest.json version ${manifest.version} does not match ${tag}`);
  const platforms = manifest.platforms ?? {};
  for (const k of REQUIRED) if (!platforms[k]) throw new Error(`latest.json has no ${k}`);
  const prefix = `https://api.github.com/repos/${repo}/releases/assets/`;
  const checks = [];
  for (const [key, entry] of Object.entries(platforms)) {
    if (!entry?.signature || !entry?.url) throw new Error(`${key} has no signature or url`);
    if (!entry.url.startsWith(prefix)) throw new Error(`${key} url is not an asset of ${repo}: ${entry.url}`);
    const id = entry.url.slice(prefix.length);
    if (!/^\d+$/.test(id) || !assets.has(id)) throw new Error(`${key} points to asset ${id}, which this draft does not have`);
    checks.push({ key, id, signature: strictBase64(entry.signature, key) });
  }
  return { checks, pub: strictBase64(pubkey, "plugins.updater.pubkey") };
}

function strictBase64(value, what) {
  const bytes = Buffer.from(value, "base64");
  if (bytes.toString("base64") !== value) throw new Error(`${what} is not plain standard base64, which the updater rejects`);
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    throw new Error(`${what} is not valid UTF-8, which the updater rejects`);
  }
}

export function shouldMarkLatest(tag, status, body) {
  const mine = parseTag(tag);
  if (status === "404") return true;
  if (status !== "200") throw new Error(`latest release lookup failed with HTTP ${status}`);
  const latestTag = JSON.parse(body).tag_name;
  if (!TAG_RE.test(latestTag ?? "")) throw new Error(`published latest release has an unexpected tag: ${latestTag}`);
  const other = parseTag(latestTag);
  for (let i = 0; i < 3; i++) if (mine[i] !== other[i]) return mine[i] > other[i];
  return true;
}

if (process.argv[1]?.endsWith("release-gate.mjs")) {
  const [cmd, ...args] = process.argv.slice(2);
  try {
    if (cmd === "manifest") {
      const [dir, tag, repo, confPath] = args;
      parseTag(tag);
      const assets = new Map(
        fs.readFileSync(path.join(dir, "assets.tsv"), "utf8").trim().split("\n").map((l) => l.split("\t")),
      );
      const manifestId = [...assets].find(([, name]) => name === "latest.json")?.[0];
      if (!manifestId) throw new Error("the draft has no latest.json");
      const manifest = JSON.parse(fs.readFileSync(path.join(dir, manifestId), "utf8"));
      const pubkey = JSON.parse(fs.readFileSync(confPath, "utf8")).plugins.updater.pubkey;
      const { checks, pub } = checkManifest({ manifest, assets, tag, repo, pubkey });
      fs.writeFileSync(path.join(dir, "updater.pub"), pub);
      checks.forEach((c, i) => fs.writeFileSync(path.join(dir, `entry-${i}.sig`), c.signature));
      fs.writeFileSync(path.join(dir, "checks.tsv"), checks.map((c, i) => `entry-${i}.sig\t${c.id}`).join("\n") + "\n");
    } else if (cmd === "latest") {
      const [tag, status, bodyFile] = args;
      console.log(shouldMarkLatest(tag, status, fs.readFileSync(bodyFile, "utf8")));
    } else {
      throw new Error("usage: release-gate.mjs manifest <dir> <tag> <repo> <tauri.conf.json> | latest <tag> <status> <body>");
    }
  } catch (e) {
    fail(e.message);
  }
}
