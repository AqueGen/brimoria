import { test } from "node:test";
import assert from "node:assert/strict";
import { checkManifest, shouldMarkLatest } from "./release-gate.mjs";

const repo = "AqueGen/brimoria";
const url = (id) => `https://api.github.com/repos/${repo}/releases/assets/${id}`;
const sig = Buffer.from("untrusted comment: signature\nRUT...\n").toString("base64");
const pubkey = Buffer.from("untrusted comment: minisign public key\nRWS...\n").toString("base64");
const assets = new Map([["11", "Brimoria_0.1.0_x64-setup.exe"], ["12", "Brimoria_0.1.0_x64_en-US.msi"], ["13", "Brimoria_aarch64.app.tar.gz"], ["14", "Brimoria_x64.app.tar.gz"], ["15", "latest.json"]]);
const manifest = () => ({
  version: "0.1.0",
  platforms: {
    "windows-x86_64": { signature: sig, url: url(11) },
    "windows-x86_64-nsis": { signature: sig, url: url(11) },
    "windows-x86_64-msi": { signature: sig, url: url(12) },
    "darwin-aarch64": { signature: sig, url: url(13) },
    "darwin-aarch64-app": { signature: sig, url: url(13) },
    "darwin-x86_64": { signature: sig, url: url(14) },
    "darwin-x86_64-app": { signature: sig, url: url(14) },
  },
});

test("every entry of a manifest in the tauri-action format is checked", () => {
  // Act
  const { checks, pub } = checkManifest({ manifest: manifest(), assets, tag: "v0.1.0", repo, pubkey });
  // Assert
  assert.equal(checks.length, 7);
  assert.deepEqual(checks.find((c) => c.key === "windows-x86_64-msi"), { key: "windows-x86_64-msi", id: "12", signature: "untrusted comment: signature\nRUT...\n" });
  assert.match(pub, /minisign public key/);
});

test("a stale installer-specific entry fails", () => {
  // Arrange
  const m = manifest();
  m.platforms["windows-x86_64-msi"].url = url(99);
  // Act / Assert
  assert.throws(() => checkManifest({ manifest: m, assets, tag: "v0.1.0", repo, pubkey }), /asset 99/);
});

test("a version that differs from the tag, a missing platform or a foreign url fails", () => {
  assert.throws(() => checkManifest({ manifest: manifest(), assets, tag: "v0.2.0", repo, pubkey }), /does not match/);
  const missing = manifest();
  delete missing.platforms["darwin-x86_64"];
  assert.throws(() => checkManifest({ manifest: missing, assets, tag: "v0.1.0", repo, pubkey }), /no darwin-x86_64/);
  const foreign = manifest();
  foreign.platforms["darwin-aarch64"].url = "https://github.com/x/y/releases/download/v0.1.0/a.tar.gz";
  assert.throws(() => checkManifest({ manifest: foreign, assets, tag: "v0.1.0", repo, pubkey }), /not an asset/);
});

test("a line-wrapped signature or public key fails", () => {
  // Arrange
  const m = manifest();
  m.platforms["darwin-aarch64-app"].signature = sig.slice(0, 20) + "\n" + sig.slice(20);
  // Act / Assert
  assert.throws(() => checkManifest({ manifest: m, assets, tag: "v0.1.0", repo, pubkey }), /darwin-aarch64-app is not plain standard base64/);
  assert.throws(() => checkManifest({ manifest: manifest(), assets, tag: "v0.1.0", repo, pubkey: pubkey + "\n" }), /pubkey is not plain/);
});

test("canonical base64 with invalid UTF-8 fails", () => {
  // Arrange
  const bad = Buffer.from([0x75, 0xff, 0x0a]).toString("base64");
  const m = manifest();
  m.platforms["windows-x86_64-msi"].signature = bad;
  // Act / Assert
  assert.throws(() => checkManifest({ manifest: m, assets, tag: "v0.1.0", repo, pubkey }), /windows-x86_64-msi is not valid UTF-8/);
  assert.throws(() => checkManifest({ manifest: manifest(), assets, tag: "v0.1.0", repo, pubkey: bad }), /pubkey is not valid UTF-8/);
});

test("latest mark: first release, newer, same, older, lookup failure, bad tags", () => {
  assert.equal(shouldMarkLatest("v0.1.0", "404", '{"message":"Not Found"}'), true);
  assert.equal(shouldMarkLatest("v0.10.0", "200", '{"tag_name":"v0.9.3"}'), true);
  assert.equal(shouldMarkLatest("v0.2.0", "200", '{"tag_name":"v0.2.0"}'), true);
  assert.equal(shouldMarkLatest("v0.1.0", "200", '{"tag_name":"v0.2.0"}'), false);
  assert.throws(() => shouldMarkLatest("v0.1.0", "502", ""), /HTTP 502/);
  assert.throws(() => shouldMarkLatest("v0.1.0", "000", ""), /HTTP 000/);
  assert.throws(() => shouldMarkLatest("0.1.0", "404", ""), /vX.Y.Z/);
  assert.throws(() => shouldMarkLatest("v0.1.0", "200", '{"tag_name":"nightly"}'), /unexpected tag/);
});
