import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const playwright = process.env.BRIMORIA_VISUAL_PLAYWRIGHT ?? "node_modules/.cache/visual/node_modules/playwright/index.mjs";
const { chromium } = await import(pathToFileURL(resolve(playwright)).href);

const endpoint = process.env.BRIMORIA_VISUAL_CDP;
if (!endpoint) throw new Error("Set BRIMORIA_VISUAL_CDP to the isolated WebView2 debugger");
const output = resolve("plan2-screens");
const manifest = resolve(output, "plan5-evidence.json");
const popupOnly = process.argv.includes("--popup-only");
const wideOnly = process.argv.includes("--wide-only");
if (popupOnly && wideOnly) throw new Error("Choose one capture subset");
const replacedWidth = popupOnly ? 320 : wideOnly ? 1400 : null;
const previous = replacedWidth ? JSON.parse(await readFile(manifest, "utf8")) : null;
if (previous?.failures.length) throw new Error("Run the full matrix after a failed capture");
const browser = await chromium.connectOverCDP(endpoint);
const [context] = browser.contexts();
const main = context.pages().find(page => new URL(page.url()).pathname === "/");
const popup = context.pages().find(page => new URL(page.url()).pathname === "/popup.html");
if (!main || !popup) throw new Error("The isolated main and popup WebView2 targets are required");
await mkdir(output, { recursive: true });
const evidence = previous?.evidence.filter(entry => entry.geometry.width !== replacedWidth) ?? [];
const failures = [];
for (const page of [main, popup]) page.on("pageerror", error => failures.push(error.message));

async function load(page, language, width, state = "redesign", theme = "dark") {
  await main.evaluate(async requestedWidth => {
    if (window.__BRIMORIA_VISUAL_FIXTURE__ !== true) throw new Error("Outside the isolated fixture");
    await window.__TAURI_INTERNALS__.invoke("visual_fixture_window", { width: requestedWidth });
  }, page === popup ? 0 : width);
  await page.evaluate(async ({ requestedTheme, state }) => {
    if (window.__BRIMORIA_VISUAL_FIXTURE__ !== true) throw new Error("Outside the isolated fixture");
    localStorage.removeItem("brimoria-fixture-order");
    if (state === "empty") {
      localStorage.setItem("brimoria-fixture-order", JSON.stringify({
        revision: 0, providers: ["claude", "codex"], claude: {}, codex: {}, issue: null,
      }));
    }
    localStorage.removeItem("brimoria-fixture-general");
    sessionStorage.removeItem("brimoria-fixture-import");
    if (requestedTheme === "light") {
      const { defaultGeneralView } = await import("/src/state/presentation.ts");
      localStorage.setItem("brimoria-fixture-general", JSON.stringify({
        ...defaultGeneralView, effective: { ...defaultGeneralView.effective, theme: "light" },
      }));
    }
  }, { requestedTheme: theme, state });
  const path = page === popup ? "popup.html" : "";
  await page.goto(`http://localhost:1420/${path}?state=${state}&lang=${language}`);
  const height = { 320: 420, 560: 420, 760: 560, 1400: 900 }[width];
  await page.waitForFunction(({ width, height, language }) => window.__BRIMORIA_VISUAL_FIXTURE__ === true &&
    document.documentElement.lang === language && innerWidth === width && innerHeight === height, { width, height, language });
  await page.locator(state === "render-crash" ? ".render-recovery" : page === main ? ".shell-nav" : ".popup-header").waitFor();
}

async function capture(page, language, width, screen, reference) {
  await page.evaluate(() => document.fonts.ready);
  const geometry = await page.evaluate(() => {
    const rect = element => element && [element.getBoundingClientRect().top, element.getBoundingClientRect().bottom];
    const actions = document.querySelector(".shell-heading-actions")?.getBoundingClientRect();
    const tabs = document.querySelector(".shell-tab:last-child")?.getBoundingClientRect();
    const rail = document.querySelector(".shell-nav")?.getBoundingClientRect();
    const filters = document.querySelector(".home-filter")?.getBoundingClientRect();
    const pageActions = document.querySelector(".accounts-heading .page-actions")?.getBoundingClientRect();
    const oneLine = ".shell-tab, .ledger-row.head > span, .ledger-resets .chip, .ledger-action button, .popup-updated, .popup-summary > *, .popup-header .chip";
    const controls = ".btn, .settings-section-header .text-button, .settings-nav button, .setting-popover, .quota-cell .reset, .ledger-state > .chip, .ledger-state > .chip > span";
    const clippedLabels = [...document.querySelectorAll(`${oneLine}, ${controls}`)]
      .filter(el => el.getClientRects().length && (el.scrollWidth > el.clientWidth + 1 ||
        el.matches(oneLine) && el.getBoundingClientRect().right > innerWidth + 1))
      .map(el => el.textContent.trim());
    const issues = [];
    const visible = selector => [...document.querySelectorAll(selector)].filter(el => el.getClientRects().length);
    const name = el => `${el.tagName.toLowerCase()}.${[...el.classList].join(".")}:${el.textContent.trim().slice(0, 40)}`;
    const area = (a, b) => Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left)) * Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
    const canvas = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    const rgba = value => {
      canvas.clearRect(0, 0, 1, 1);
      canvas.fillStyle = "#000";
      canvas.fillStyle = value;
      canvas.fillRect(0, 0, 1, 1);
      const [r, g, b, a] = canvas.getImageData(0, 0, 1, 1).data;
      return [r, g, b, a / 255];
    };
    const over = (top, under) => [0, 1, 2].map(i => top[i] * top[3] + under[i] * (1 - top[3])).concat(1);
    const backdrop = el => {
      const stack = [];
      for (let node = el; node; node = node.parentElement) stack.push(rgba(getComputedStyle(node).backgroundColor));
      return stack.reduceRight((under, layer) => over(layer, under), [0, 0, 0, 1]);
    };
    const luminance = ([r, g, b]) => [r, g, b].map(v => v / 255).map(v => v <= .03928 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4)
      .reduce((sum, v, i) => sum + v * [.2126, .7152, .0722][i], 0);
    const contrast = (a, b) => (Math.max(luminance(a), luminance(b)) + .05) / (Math.min(luminance(a), luminance(b)) + .05);
    const textBox = el => {
      const range = document.createRange();
      range.selectNodeContents(el);
      return range.getBoundingClientRect();
    };

    for (const parent of visible(".kv, .setting-label, .page-heading, .attention-item, .panel-actions, .svc, .ledger-name, .ledger-state, .credit-record, .legacy-sources dl > div, .popup-header, .pwho, .account-heading")) {
      const children = [...parent.children].filter(child => child.getClientRects().length && getComputedStyle(child).position !== "absolute");
      for (let i = 0; i < children.length; i += 1) for (let j = i + 1; j < children.length; j += 1) {
        if (area(children[i].getBoundingClientRect(), children[j].getBoundingClientRect()) > 1) issues.push(`overlap in ${name(parent)}: ${name(children[i])} / ${name(children[j])}`);
      }
    }
    const truncatable = ".attention-item > span, .service-count, .account-heading h1, .ledger-name .email, .ledger-missing, .pemail, .phealth, .kv .k, .kv code, .setting-label > span, .history-picker, .history-picker select";
    for (const el of visible(truncatable).filter(el => !el.matches("select"))) {
      if (el.scrollWidth <= el.clientWidth + 1 && el.scrollHeight <= el.clientHeight + 1) continue;
      const style = getComputedStyle(el);
      const clamped = style.webkitLineClamp !== "none";
      if (style.overflow === "visible" || !(style.textOverflow === "ellipsis" || clamped) || !(el.title || el.closest("[title]"))) issues.push(`clipped without ellipsis or title: ${name(el)}`);
    }
    for (const select of visible("select")) {
      const style = getComputedStyle(select);
      const font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
      canvas.font = font;
      const text = select.selectedOptions[0]?.textContent ?? "";
      const room = select.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight) - 20;
      if (canvas.measureText(text).width > room + 1 && style.textOverflow !== "ellipsis") issues.push(`select text clipped: ${text}`);
    }
    for (const button of visible(".setting-help-button")) {
      const label = button.closest(".setting-label, .model-overrides-title")?.querySelector("span:not(.setting-help):not(.modified-dot), h3");
      if (!label) continue;
      const lines = [...(() => { const range = document.createRange(); range.selectNodeContents(label); return range.getClientRects(); })()];
      const last = lines[lines.length - 1];
      const box = button.getBoundingClientRect();
      if (!last || Math.abs((box.top + box.bottom) / 2 - (last.top + last.bottom) / 2) > 10 || box.left - last.right > 14 || box.left < last.right - 1) issues.push(`info icon not next to its label: ${label.textContent.trim()}`);
    }
    const rows = visible(".settings-card .form-row");
    for (const row of rows) {
      const label = row.querySelector(".setting-label");
      const help = row.querySelector(".setting-help-button");
      if (label && help && row.getBoundingClientRect().height > 70 && !row.querySelector("small")) issues.push(`setting row is taller than two lines: ${label.textContent.trim()}`);
    }
    for (const el of visible(".phealth, .chip.crit-t, .account-health, .ledger-missing.crit-t")) {
      const ratio = contrast(rgba(getComputedStyle(el).color), backdrop(el));
      if (ratio < 4.5) issues.push(`low contrast ${ratio.toFixed(2)}: ${name(el)}`);
    }
    for (const chip of visible(".prow .chip")) {
      const own = over(rgba(getComputedStyle(chip).backgroundColor), backdrop(chip.parentElement));
      const parent = backdrop(chip.parentElement);
      if (Math.max(...[0, 1, 2].map(i => Math.abs(own[i] - parent[i]))) < 8 && !getComputedStyle(chip).borderTopWidth.startsWith("1")) issues.push(`popup chip blends into its row: ${name(chip)}`);
    }
    const headingKids = visible(".account-heading > *");
    if (headingKids.length) {
      const centers = headingKids.map(el => { const box = el.getBoundingClientRect(); return (box.top + box.bottom) / 2; });
      if (Math.max(...centers) - Math.min(...centers) > 4) issues.push("account header controls are not on one row");
    }
    const detailTops = visible(".account-page .account-details dl > dt").map(el => el.getBoundingClientRect().top);
    const detailGaps = detailTops.slice(1).map((top, i) => top - detailTops[i]);
    if (detailGaps.length > 1 && Math.max(...detailGaps) - Math.min(...detailGaps) > 2 &&
        visible(".account-page .account-details dl > *").every(el => el.getBoundingClientRect().height <= 36)) issues.push(`uneven account info rows: ${detailGaps.map(Math.round)}`);
    for (const dd of visible(".legacy-sources dd")) {
      const dt = dd.parentElement.querySelector("dt");
      if (parseFloat(getComputedStyle(dd).fontSize) < parseFloat(getComputedStyle(dt).fontSize) - 1) issues.push(`import count smaller than its label: ${dd.textContent}`);
    }
    const resetTitle = document.querySelector(".reset-card h2");
    const resetSub = document.querySelector(".reset-card .manual-credits h3");
    if (resetTitle && resetSub && parseFloat(getComputedStyle(resetSub).fontSize) < parseFloat(getComputedStyle(resetTitle).fontSize)) issues.push("reset card subheading is smaller than the card title");
    for (const dates of visible(".credit-dates")) {
      const spans = [...dates.children].map(el => el.getBoundingClientRect());
      const total = spans.reduce((sum, box) => sum + box.width, 0) + 8 * (spans.length - 1);
      if (spans.length > 1 && total <= dates.clientWidth && new Set(spans.map(box => Math.round(box.top))).size > 1) issues.push("credit dates are stacked with room to spare");
    }
    return {
      issues,
      width: innerWidth, height: innerHeight, scale: devicePixelRatio, documentWidth: document.documentElement.scrollWidth,
      content: [...document.querySelectorAll(".main, .plist")].map(el => [el.clientWidth, el.scrollWidth]),
      popupBody: rect(document.querySelector(".plist")), popupRows: [...document.querySelectorAll(".prow, .popup-summary")].map(rect),
      navigation: getComputedStyle(document.querySelector(".shell-nav") ?? document.body).flexDirection,
      column: document.querySelector(".content")?.getBoundingClientRect().width,
      headerOverlap: innerWidth < 900 && !!(actions && tabs && tabs.right > actions.left),
      railOverflow: innerWidth >= 900 && [...document.querySelectorAll(".shell-tabs .chip")]
        .some(chip => rail && chip.getBoundingClientRect().right > rail.right),
      filterOverlap: innerWidth >= 900 && !!(filters && pageActions && filters.right > pageActions.left && filters.bottom > pageActions.top),
      invalidLedgerRows: [...document.querySelectorAll(".ledger-row")].filter(row => {
        const bounds = row.getBoundingClientRect();
        const cells = [...row.children].filter(cell => cell.getClientRects().length);
        const visible = cells.map(cell => cell.getBoundingClientRect());
        const outside = visible.some(cell => cell.left < bounds.left - 1 || cell.right > bounds.right + 1);
        const overlapping = visible.some((cell, i) => i > 0 && visible[i - 1].right > cell.left + 1);
        const wrapped = cells.some(cell => getComputedStyle(cell).gridRowStart !== "1");
        const email = row.querySelector(".ledger-name .email");
        const plan = row.querySelector(".ledger-plan");
        const collision = email && plan && email.getBoundingClientRect().right > plan.getBoundingClientRect().left;
        const missingEllipsis = email && email.scrollWidth > email.clientWidth + 1
          && (getComputedStyle(email).textOverflow !== "ellipsis" || !email.title);
        return outside || overlapping || wrapped || collision || missingEllipsis;
      }).length,
      settingsNavLeft: document.querySelector(".settings-nav")?.getBoundingClientRect().left,
      settingsCardRight: document.querySelector(".settings-content .settings-card")?.getBoundingClientRect().right,
      backupPadding: (() => {
        const panel = document.querySelector(".recovery-panel");
        const button = panel?.querySelector("header button");
        if (!button) return null;
        return panel.getBoundingClientRect().right - button.getBoundingClientRect().right;
      })(),
      garbledText: document.body.innerText.includes("???"),
      clippedLabels,
      theme: document.documentElement.dataset.theme,
    };
  });
  const filename = `plan5-${language}-${width}x${geometry.height}-${screen}.png`;
  await page.screenshot({ path: resolve(output, filename), scale: "css" });
  evidence.push({ filename, reference, geometry });
  if (geometry.issues.length || geometry.headerOverlap || geometry.railOverflow || geometry.filterOverlap || geometry.garbledText || geometry.clippedLabels.length || geometry.invalidLedgerRows || (geometry.backupPadding != null && geometry.backupPadding < 14) ||
    geometry.documentWidth > width || geometry.content.some(([size, scroll]) => scroll > size) ||
    geometry.popupRows.some(([top, bottom]) => top < geometry.popupBody[0] || bottom > geometry.popupBody[1]) ||
    screen === "popup-light" && geometry.theme !== "light" ||
    screen === "popup-dark" && geometry.theme !== "dark" ||
    page === main && (geometry.column > 960 || (screen !== "render-crash" && geometry.navigation !== (width < 900 ? "row" : "column")))) {
    failures.push(`${filename}: ${JSON.stringify(geometry)}`);
  }
}

const nav = index => main.locator(".shell-tab").nth(index).click();
const settings = index => main.locator(".settings-nav button").nth(index).click();
const mockup = name => `docs/design/mockup-${name}.png`;
const design = "docs/design/design.md";

try {
  for (const language of ["en", "uk", "ru"]) {
    if (!popupOnly && !wideOnly) {
      await load(main, language, 560, "redesign");
      await main.getByTestId("row-claude-live").waitFor();
      await capture(main, language, 560, "accounts", design);
    }
    for (const width of popupOnly ? [] : wideOnly ? [1400] : [760, 1400]) {
      const shot = (screen, reference = design) => capture(main, language, width, screen, reference);
      await load(main, language, width);
      await main.locator(".auto-chip").last().waitFor();
      await shot("accounts", mockup(width === 760 ? "main-760x560" : "main-1400x900"));
      const providerOrder = await main.locator(".service .svc h2").allTextContents();
      await main.getByTestId("row-claude-live").locator(".ledger-name button").click();
      await main.locator(".history-chart").waitFor();
      await shot("account-details", mockup("details"));
      await main.locator(".account-details").scrollIntoViewIfNeeded();
      await shot("account-info", mockup("details"));
      await main.locator(".account-details .page-heading button").click();
      await main.locator(".account-details").scrollIntoViewIfNeeded();
      await shot("account-technical");
      await nav(1);
      await main.locator(".reset-card .manual-credits").first().waitFor();
      await shot("free-resets");
      await nav(2);
      await main.locator(".history-chart").waitFor();
      await shot("history", mockup("details"));
      if (width === 1400 && language === "en") {
        const range = main.locator(".history-controls .segmented").first();
        await range.getByRole("button", { name: "30 days" }).click();
        await main.locator(".history-chart").waitFor();
        await main.locator(".forecast-key").click();
        await main.locator(".chart-projection").waitFor();
        await main.locator(".history-controls .segmented").last().getByRole("button", { name: "Weekly" }).click();
        await main.locator(".history-chart").waitFor();
        await main.locator(".chart-readings summary").click();
        await main.locator(".chart-readings select").selectOption({ index: 1 });
        await main.locator(".chart-selection").waitFor({ state: "attached" });
      }
      await nav(3);
      await main.locator(".general-settings").waitFor();
      await shot("settings-general");
      await settings(1);
      await main.locator('.decision-preview[data-ready="true"]').waitFor();
      const info = main.locator(".settings-card .form-row .setting-help-button").nth(1);
      const row = main.locator(".settings-card .form-row").nth(1);
      const before = await row.boundingBox();
      await info.focus();
      await main.locator(".setting-popover").waitFor();
      const after = await row.boundingBox();
      if (before.height !== after.height) failures.push(`Setting help moved the layout at ${width} in ${language}`);
      const covered = await main.evaluate(() => {
        const popover = document.querySelector(".setting-popover").getBoundingClientRect();
        const row = document.activeElement.closest(".form-row");
        return [row, row.nextElementSibling].filter(Boolean)
          .flatMap(el => [...el.querySelectorAll("button, select, input")])
          .filter(el => !el.closest(".setting-help") && el.getClientRects().length)
          .filter(el => {
            const box = el.getBoundingClientRect();
            return box.left < popover.right && box.right > popover.left && box.top < popover.bottom && box.bottom > popover.top;
          }).length;
      });
      if (covered) failures.push(`Setting help covers ${covered} controls at ${width} in ${language}`);
      await shot("settings-switching", mockup("settings"));
      await info.press("Escape");
      await main.locator(".setting-popover").waitFor({ state: "hidden" });
      await info.click();
      await main.locator(".setting-popover").waitFor();
      const away = await main.evaluate(() => {
        const box = document.querySelector(".setting-popover").getBoundingClientRect();
        return [[4, 4], [innerWidth - 20, 4], [4, innerHeight - 4], [innerWidth - 20, innerHeight - 4]]
          .find(([x, y]) => x < box.left || x > box.right || y < box.top || y > box.bottom);
      });
      await main.mouse.click(...away);
      await main.locator(".setting-popover").waitFor({ state: "hidden" });
      await main.locator(".advanced-settings summary").click();
      await main.locator(".advanced-settings summary").evaluate(element => element.scrollIntoView({ block: "start" }));
      if (await main.locator(".advanced-settings > summary").count() !== 1 ||
          await main.locator(".advanced-settings .advanced-reset button").count() !== 1 ||
          await main.locator(".advanced-settings .settings-section-header").count()) failures.push("Duplicate Advanced title or section reset");
      await shot("settings-switching-advanced");
      await main.locator(".settings-header button").last().click();
      await main.locator('.decision-preview[data-ready="true"]').waitFor();
      await shot("settings-switching-codex", mockup("settings"));
      await settings(2);
      await main.locator(".settings-card .form-row").first().waitFor();
      await shot("settings-alerts");
      await main.locator(".settings-header button").last().click();
      await main.locator(".settings-card .form-row").first().waitFor();
      await shot("settings-alerts-codex");
      await settings(3);
      await main.locator(".recovery-panel .quiet").last().waitFor();
      await shot("settings-accounts-and-data");
      await main.locator(".settings-content > .settings-card").first().locator("button").click();
      await main.locator(".legacy-sources").waitFor();
      await shot("settings-import-from-ccswap", mockup("add-import"));
      await main.locator(".legacy-panel .strip button").last().click();
      await main.locator(".legacy-panel").waitFor({ state: "hidden" });
      await main.locator(".support-diagnostics > summary").click();
      await main.locator(".support-diagnostics .support-status").waitFor();
      await main.locator(".support-diagnostics > summary").scrollIntoViewIfNeeded();
      await shot("settings-diagnostics");
      await main.locator(".local-reset > button").click();
      const decline = main.locator(".local-reset .discard-warning button").first();
      await decline.evaluate(element => element.scrollIntoView({ block: "end" }));
      await shot("settings-erase-confirmation");
      await decline.press("Escape");
      await nav(0);
      await main.locator(".page-actions .pri").click();
      await main.locator(".surface-dialog").waitFor();
      await shot("add-account", mockup("add-import"));
      await main.locator(".surface-dialog .segmented").getByRole("button", { name: "Codex", exact: true }).click();
      await main.locator(".dialog-actions > button").first().click();
      await main.locator(".login-panel .kv").first().waitFor();
      await shot("codex-sign-in");
      await load(main, language, width);
      await main.locator(".page-actions .pri").click();
      await main.locator(".dialog-actions > button").last().click();
      await main.locator(".legacy-sources").waitFor();
      await shot("legacy-import", mockup("add-import"));
      await load(main, language, width, "login");
      await main.locator(".claude-login-code input").waitFor();
      await shot("claude-sign-in");
      await load(main, language, width, "login-timeout");
      await main.locator(".login-panel [role=alert]").waitFor();
      await shot("claude-sign-in-timeout");
      await load(main, language, width, "redesign-switch");
      await main.getByTestId("row-codex-second").locator(".ledger-action button").click();
      const restart = main.locator(".restart-notice");
      await restart.waitFor();
      if (!await main.locator(".service > .svc + .restart-notice").count()) failures.push("Codex restart callout is outside its group");
      const restartOrder = await main.locator(".service .svc h2").allTextContents();
      if (restartOrder.length !== 2 || restartOrder.join() !== providerOrder.join()) failures.push("Codex restart changed the saved provider order");
      await restart.scrollIntoViewIfNeeded();
      await shot("codex-switch", mockup("codex-switch"));
      await load(main, language, width, "empty");
      await main.locator(".account-empty").waitFor();
      await shot("empty");
      await main.locator(".account-empty .pri").click();
      if (await main.locator(".surface-dialog .segmented button").first().textContent() !== "Claude Code") failures.push("Empty account dialog ignored saved provider order");
      await shot("empty-add-account");
      await load(main, language, width, "error");
      await main.locator(".attention-item.crit").waitFor();
      if (await main.locator(".service .empty input").count()) failures.push("Empty provider shows an enrollment form");
      await shot("error");
      await load(main, language, width, "render-crash");
      await shot("render-crash");
      await main.locator(".render-recovery button").first().click();
      await main.locator(".shell-nav").waitFor();
      await load(main, language, width, "update-skipped");
      await nav(3);
      await main.locator(".manual-update button").click();
      await main.locator(".manual-update [role=status]").scrollIntoViewIfNeeded();
      await shot("settings-update-skipped");
    }
    if (wideOnly) continue;
    for (const theme of ["dark", "light"]) {
      await load(popup, language, 320, "redesign", theme);
      await popup.getByTestId("prow-codex-live").waitFor();
      await popup.locator(".popup-header .chip").waitFor();
      await capture(popup, language, 320, `popup-${theme}`, mockup(theme === "dark" ? "popup-320x420" : "popup-light"));
    }
    await popup.getByTestId("prow-codex-second").click();
    await popup.locator(".restart-notice").waitFor();
    await capture(popup, language, 320, "popup-restart", design);
    await load(popup, language, 320, "empty");
    await popup.locator(".pempty").waitFor();
    await capture(popup, language, 320, "popup-empty", design);
    await load(popup, language, 320, "error");
    await popup.locator(".phealth").first().waitFor();
    await capture(popup, language, 320, "popup-error", design);
    await load(popup, language, 320, "render-crash");
    await capture(popup, language, 320, "popup-render-crash", design);
  }
} catch (error) {
  failures.push(error.message);
  throw error;
} finally {
  await writeFile(manifest, JSON.stringify({ surface: "native WebView2", evidence, failures }, null, 2));
  await browser.close();
}
for (const shot of evidence.filter(({ filename, geometry }) => filename.endsWith("-settings-general.png") && geometry.width === 1400)) {
  const prefix = shot.filename.split("-settings-general")[0];
  for (const other of evidence.filter(({ filename, geometry }) => filename.startsWith(`${prefix}-settings-`) && geometry.settingsNavLeft != null)) {
    if (Math.abs(shot.geometry.settingsNavLeft - other.geometry.settingsNavLeft) > 1 ||
        Math.abs(shot.geometry.settingsCardRight - other.geometry.settingsCardRight) > 1) failures.push(`Settings navigation or card misaligned in ${other.filename}`);
  }
}
await writeFile(manifest, JSON.stringify({ surface: "native WebView2", evidence, failures }, null, 2));
if (failures.length) throw new Error(failures.join("\n"));
