import { chromium } from "../node_modules/.cache/visual/node_modules/playwright/index.mjs";
import { mkdir, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

const output = resolve("plan2-screens");
const endpoint = process.env.BRIMORIA_VISUAL_CDP;
if (!endpoint) throw new Error("Set BRIMORIA_VISUAL_CDP to the isolated WebView2 debugger");
const browser = await chromium.connectOverCDP(endpoint);
const [context] = browser.contexts();
const main = context.pages().find(page => new URL(page.url()).pathname === "/");
const popup = context.pages().find(page => new URL(page.url()).pathname === "/popup.html");
if (!main || !popup) throw new Error("The isolated main and popup WebView2 targets are required");
await mkdir(output, { recursive: true });
const evidence = [];
const errors = [];
for (const page of [main, popup]) page.on("pageerror", error => errors.push(error.message));

const native = (command, args) => main.evaluate(async ({ command, args }) => {
  if (window.__BRIMORIA_VISUAL_FIXTURE__ !== true) throw new Error("Outside the isolated fixture");
  return window.__TAURI_INTERNALS__.invoke(command, args);
}, { command, args });

async function load(page, language, size, state = "automation") {
  if (page === main) await native("visual_fixture_window", { width: size });
  else await native("visual_fixture_window", { width: 0 });
  const route = page === main ? "" : "popup.html";
  await page.goto(`http://localhost:1420/${route}?state=${state}&lang=${language}`);
  await page.waitForFunction(({ width, height, language }) => window.__BRIMORIA_VISUAL_FIXTURE__ === true &&
    document.documentElement.lang === language && innerWidth === width && innerHeight === height,
  { width: size, height: size === 760 ? 560 : 420, language });
  await page.locator(page === main ? ".ft" : ".pft").waitFor();
  await page.evaluate(() => document.fonts.ready);
}

async function capture(page, lang, description) {
  const filename = `plan4-${lang}-${description}.png`;
  const geometry = await page.evaluate(() => ({
    width: innerWidth, height: innerHeight, scale: devicePixelRatio,
    document: document.documentElement.scrollWidth,
    content: [...document.querySelectorAll(".main, .plist")].map(element => [element.clientWidth, element.scrollWidth]),
  }));
  await page.screenshot({ path: resolve(output, filename), scale: "css" });
  evidence.push({ filename, lang, surface: "native WebView2", geometry });
  if (geometry.document > geometry.width || geometry.content.some(([width, content]) => content > width) || errors.length) {
    throw new Error(`${filename} has a layout or JavaScript error: ${JSON.stringify({ geometry, errors })}`);
  }
}

try {
  for (const language of ["en", "uk", "ru"]) {
    await load(main, language, 560);
    await main.evaluate(() => localStorage.removeItem("brimoria-fixture-general"));
    await load(main, language, 560);
    await main.getByTestId("row-codex-live").waitFor();
    await capture(main, language, "main-small");
    await main.getByTestId("row-codex-live").locator(".more").click();
    await main.getByTestId("row-codex-live").locator(".history-row > button").click();
    const history = main.locator(".history-panel").first();
    await history.locator("canvas").waitFor();
    await history.locator(".history-detail select").focus();
    await history.locator(".history-detail select").press("ArrowDown");
    await history.evaluate(element => element.scrollIntoView({ block: "start" }));
    await capture(main, language, "history");

    await load(main, language, 760);
    await main.getByTestId("row-codex-live").waitFor();
    await capture(main, language, "main");
    await main.locator(".ft > button[aria-expanded]").last().click();
    const general = main.locator(".general-settings");
    await general.locator("summary").click();
    const controls = general.locator(".setting-row");
    if (await controls.count() !== await controls.locator(".setting-help-button").count()) throw new Error("Missing general settings help");
    const theme = controls.first().locator("select");
    await theme.selectOption("light");
    await main.waitForFunction(() => document.documentElement.dataset.theme === "light");
    const trace = controls.nth(7);
    const help = trace.locator(".setting-help-button");
    await help.focus();
    await trace.getByRole("tooltip").waitFor();
    await capture(main, language, "trace-help-light");
    await help.press("Escape");
    await trace.getByRole("tooltip").waitFor({ state: "hidden" });
    await theme.selectOption("system");
    await main.waitForFunction(() => document.documentElement.dataset.theme === "system");

    const support = main.locator(".support-diagnostics");
    await support.locator("summary").first().click();
    await support.locator(".support-status").waitFor();
    await main.evaluate(() => Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText: async text => { window.fixtureClipboard = JSON.parse(text); } },
    }));
    await support.locator(".strip > button").last().click();
    await main.waitForFunction(() => window.fixtureClipboard?.providers.length === 2);
    const copied = await main.evaluate(() => JSON.stringify(window.fixtureClipboard));
    if (copied.includes("@") || copied.includes("organization_uuid") || copied.includes("workspace alias")) {
      throw new Error("Support copy exposed synthetic private values");
    }
    await support.locator("summary").first().evaluate(element => element.scrollIntoView({ block: "start" }));
    await capture(main, language, "support-system");

    await load(main, language, 560, "settings-recovery");
    await main.evaluate(() => localStorage.removeItem("brimoria-fixture-general"));
    await load(main, language, 560, "settings-recovery");
    await main.locator(".ft > button[aria-expanded]").last().click();
    const repair = main.locator(".general-settings > button").first();
    await repair.click();
    const repairConfirmation = main.locator(".general-settings .discard-warning");
    await repairConfirmation.scrollIntoViewIfNeeded();
    await capture(main, language, "settings-recovery");
    await repairConfirmation.locator("button").last().click();
    await repairConfirmation.waitFor({ state: "hidden" });

    const reset = main.locator(".local-reset");
    await reset.locator("button").click();
    const cancel = reset.locator(".discard-warning button").first();
    await cancel.waitFor();
    await main.waitForFunction(() => document.activeElement === document.querySelector(".local-reset .discard-warning button"));
    await cancel.scrollIntoViewIfNeeded();
    await capture(main, language, "reset-confirmation");
    await cancel.press("Escape");
    await main.waitForFunction(() => document.activeElement === document.querySelector(".local-reset > button"));

    await load(popup, language, 320);
    await popup.getByTestId("prow-codex-live").waitFor();
    await capture(popup, language, "popup");
  }
  await native("visual_fixture_window", { width: 0 });
  let shortcut = "registered";
  try { await native("visual_fixture_shortcut", { binding: "Ctrl+Alt+B" }); }
  catch (issue) { shortcut = String(issue); }
  const popupState = await native("visual_fixture_popup_state");
  await writeFile(resolve(output, "plan4-evidence.json"), JSON.stringify({ evidence, native: { shortcut, popupState }, errors }, null, 2));
} finally {
  await browser.close();
}
