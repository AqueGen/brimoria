import { chromium } from "../node_modules/.cache/visual/node_modules/playwright/index.mjs";
import { mkdir, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

const output = resolve("plan2-screens");
const endpoint = process.env.BRIMORIA_VISUAL_CDP;
const browser = endpoint
  ? await chromium.connectOverCDP(endpoint)
  : await chromium.launch({ executablePath: "C:/Program Files/Google/Chrome/Application/chrome.exe", headless: true });
const evidence = [];
const context = endpoint ? browser.contexts()[0] : await browser.newContext({ deviceScaleFactor: 1 });
const pageErrors = new Map();

await mkdir(output, { recursive: true });

async function nativeWindow(main, width) {
  await main.evaluate(width => {
    if (window.__BRIMORIA_VISUAL_FIXTURE__ !== true) throw new Error("The WebView is outside the visual fixture");
    return window.__TAURI_INTERNALS__.invoke("visual_fixture_window", { width });
  }, width);
}

function observe(page) {
  const errors = [];
  pageErrors.set(page, errors);
  page.on("pageerror", error => errors.push(error.message));
}

async function fixturePage(page, path, lang, width, height, state = "automation") {
  if (!endpoint) await page.setViewportSize({ width, height });
  await page.goto(`http://localhost:1420/${path}?state=${state}&lang=${lang}`, { waitUntil: "domcontentloaded" });
  await page.locator(path ? ".popup-service" : '[data-testid="row-codex-live"]').first().waitFor();
  await page.waitForFunction(({ lang, width, height }) =>
    document.documentElement.lang === lang && innerWidth === width && innerHeight === height, { lang, width, height });
  await page.evaluate(() => document.fonts.ready);
}

async function capture(page, lang, name) {
  const filename = `plan3-${lang}-${name}.png`;
  const layout = await page.evaluate(() => ({
    width: innerWidth, height: innerHeight, document: document.documentElement.scrollWidth,
    scrollable: [...document.querySelectorAll(".main,.plist")].map(element => ({
      width: element.clientWidth, contentWidth: element.scrollWidth,
      height: element.clientHeight, contentHeight: element.scrollHeight,
    })),
  }));
  await page.screenshot({ path: resolve(output, filename), scale: "css", timeout: 8000 });
  const errors = [...pageErrors.get(page)];
  evidence.push({ filename, lang, surface: endpoint ? "native WebView2" : "Chromium", ...layout, errors });
  if (errors.length || layout.document > layout.width || layout.scrollable.some(area => area.contentWidth > area.width)) {
    throw new Error(`Layout or JS failure for ${filename}: ${JSON.stringify({ layout, errors })}`);
  }
}

try {
  const main = endpoint ? context.pages().find(page => new URL(page.url()).pathname === "/") : await context.newPage();
  if (!main) throw new Error("Native fixture main window was not found");
  observe(main);
  if (endpoint) await nativeWindow(main, 0);
  const popup = endpoint ? context.pages().find(page => new URL(page.url()).pathname === "/popup.html") : await context.newPage();
  if (!popup) throw new Error("Native fixture popup was not found");
  observe(popup);
  for (const lang of ["en", "uk", "ru"]) {
    for (const [size, width, height] of [["smallest", 560, 420], ["normal", 760, 560]]) {
      if (endpoint) await nativeWindow(main, width);
      await fixturePage(main, "", lang, width, height);
      await capture(main, lang, `main-${size}`);
      if (size === "smallest") {
        const models = main.locator(".strategy-models").first();
        await models.locator("summary").click();
        await models.locator("select").selectOption("named");
        await models.locator("input").fill("Fable, Sonnet");
        await capture(main, lang, "strategy-models");
        await models.locator(".setting-help-button").focus();
        await models.getByRole("tooltip").waitFor();
        await capture(main, lang, "strategy-models-help");
        await models.locator("summary").click();
        await main.getByTestId("row-claude-second").scrollIntoViewIfNeeded();
        await capture(main, lang, "main-health");
      }
      if (size === "smallest") {
        await main.getByTestId("row-codex-second").locator(".email").click();
      } else {
        await main.locator(".strategies button").first().click();
      }
      const restart = main.locator(".restart-notice");
      await restart.getByRole("status").waitFor();
      await main.locator('[data-testid="row-codex-second"][data-active="true"]').waitFor();
      await main.locator(".main").evaluate(element => element.scrollTop = 0);
      await capture(main, lang, `main-restart-${size}`);
      await restart.getByRole("button").click();
      await restart.waitFor({ state: "hidden" });
      await fixturePage(main, "", lang, width, height);
      await main.locator(".ft > button[aria-expanded]").last().click();
      await main.locator(".setting-row").first().waitFor();
      const fields = main.locator(".setting-row, .model-overrides-title");
      if (await fields.count() !== await fields.locator(".setting-help-button").count()) {
        throw new Error(`Missing setting help in ${lang}`);
      }
      await main.locator(".main").evaluate(element => element.scrollTop = 0);
      await capture(main, lang, `settings-${size}`);
      if (size === "smallest") {
        const help = fields.first().locator(".setting-help-button");
        await help.focus();
        await fields.first().getByRole("tooltip").waitFor();
        await capture(main, lang, "settings-help");
        await help.press("Escape");
        await fields.first().getByRole("tooltip").waitFor({ state: "hidden" });
      }
      await main.locator(".preview-control button").click();
      await main.locator(".decision-preview").waitFor();
      if (size === "normal") await main.locator(".decision-preview summary").click();
      await capture(main, lang, `preview-${size}`);
      if (size === "normal") {
        for (const [index, name] of [[1, "settings-thresholds"], [3, "settings-reminders"]]) {
          const group = main.locator(".settings-group").nth(index);
          await group.locator("summary").click();
          await group.evaluate(element => element.scrollIntoView({ block: "start" }));
          await capture(main, lang, name);
          const row = group.locator(".setting-row").first();
          await row.locator(".setting-help-button").focus();
          await row.getByRole("tooltip").waitFor();
          await capture(main, lang, `${name}-help`);
          await group.locator("summary").click();
        }
        await main.locator(".main").evaluate(element => element.scrollTop = 0);
        await main.locator(".settings-header button").last().click();
        await main.locator(".preview-control button").click();
        await main.locator(".decision-preview").waitFor();
        await capture(main, lang, "preview-claude-no-target");
      }
    }
    if (endpoint) await nativeWindow(main, 0);
    await fixturePage(popup, "popup.html", lang, 320, 420);
    if (await popup.locator(".phealth").count() !== 3) throw new Error(`Unexpected health status count in ${lang}`);
    await capture(popup, lang, "popup");
    const autostartHelp = popup.locator(".pft .setting-help-button");
    await autostartHelp.hover();
    await popup.getByRole("tooltip").waitFor();
    await capture(popup, lang, "popup-autostart-help");
    await popup.locator(".popup-service").first().hover();
    await popup.getByRole("tooltip").waitFor({ state: "hidden" });
    await popup.getByTestId("prow-claude-unsaved").scrollIntoViewIfNeeded();
    await capture(popup, lang, "popup-health");
    await popup.locator(".popup-service.claude header button").click();
    await capture(popup, lang, "popup-pending");
    await popup.locator(".pmsg[role=status]").waitFor();
    await capture(popup, lang, "popup-no-target");
    const restart = popup.locator(".restart-notice");
    if (await restart.isVisible()) throw new Error(`Unexpected restart notice for Claude in ${lang}`);
    await popup.locator(".popup-service.codex header button").click();
    await restart.getByRole("status").waitFor();
    await popup.locator('[data-testid="prow-codex-second"][data-active="true"]').waitFor();
    await capture(popup, lang, "popup-restart");
  }
  if (endpoint) await nativeWindow(main, 760);
  await fixturePage(main, "", "en", 760, 560, "automation-damaged");
  await main.getByRole("button", { name: "Settings" }).click();
  await main.getByText("Affected automation is paused until settings are repaired.").waitFor();
  await capture(main, "en", "settings-damaged");
  await main.getByRole("button", { name: "Reset this service to defaults" }).click();
  await main.getByRole("button", { name: "Confirm", exact: true }).click();
  await main.getByText("Settings saved.").waitFor();
  if (await main.locator(".setting-row select").first().inputValue() !== "true") throw new Error("Reset did not restore automatic switching");
  await main.locator(".main").evaluate(element => element.scrollTop = 0);
  await capture(main, "en", "settings-repaired");
} finally {
  await writeFile(resolve(output, "plan3-evidence.json"), JSON.stringify(evidence, null, 2));
  await browser.close();
}

console.log(`Captured ${evidence.length} screenshots under plan2-screens`);
