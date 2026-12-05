import { chromium } from "../node_modules/.cache/visual/node_modules/playwright/index.mjs";
import { mkdir, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

const output = resolve("plan2-screens");
await mkdir(output, {recursive:true});
const browser = await chromium.launch({executablePath:"C:/Program Files/Google/Chrome/Application/chrome.exe",headless:true});
const evidence = [];
try {
  for (const lang of ["en","uk","ru"]) {
    for (const [name,width,height,url] of [
      ["table-smallest",560,420,"/?state=visual"],
      ["table-small",760,560,"/?state=visual"],
      ["table-normal",1100,700,"/?state=visual"],
      ["popup-smallest",320,420,"/popup.html?state=visual"],
      ["popup-normal",320,420,"/popup.html?state=visual"],
      ["recovery",760,560,"/?state=recovery"],
      ["restore",760,560,"/?state=restore"],
      ["login",760,560,"/?state=login"],
      ["details",760,560,"/?state=visual"],
      ["unsaved",760,560,"/?state=unsaved-claude"],
      ["credits-smallest",560,420,"/?state=visual"],
      ["credits-normal",1100,700,"/?state=visual"],
    ]) {
      const page = await browser.newPage({viewport:{width,height},deviceScaleFactor:1,locale:lang === "uk" ? "uk-UA" : lang === "ru" ? "ru-RU" : "en-US"});
      const errors = [];
      page.on("pageerror", e => errors.push(e.message));
      await page.goto(`http://127.0.0.1:1420${url}&lang=${lang}`);
      await page.locator(".brand, .popup-service").first().waitFor();
      await page.waitForTimeout(600);
      await page.evaluate(() => document.fonts.ready);
      if (name === "recovery") {
        await page.locator(".recovery-panel").scrollIntoViewIfNeeded();
        await page.locator(".recovery-entry .danger").first().click();
      }
      if (name === "restore") {
        await page.locator(".recovery-panel").scrollIntoViewIfNeeded();
        await page.locator(".recovery-entry .strip button").nth(1).click();
      }
      if (name === "details") await page.locator('[data-service="claude"] .more').first().click();
      if (name.startsWith("credits")) {
        await page.locator('[data-service="claude"] .more').first().click();
        await page.locator('.manual-credits input:not([type])').fill('session');
        await page.locator('.manual-credits form button').first().click();
        await page.locator('.credit-record').waitFor();
        await page.locator('.manual-credits').scrollIntoViewIfNeeded();
      }
      if (name === "restore" || name === "recovery") await page.locator('.discard-warning').scrollIntoViewIfNeeded();
      await page.keyboard.press("Tab");
      await page.screenshot({path:resolve(output,`${lang}-${name}.png`)});
      evidence.push({path:resolve(output,`${lang}-${name}.png`),lang,name,width,height,errors,layout:await page.evaluate(() => ({viewport:innerWidth,document:document.documentElement.scrollWidth,scrollable:[...document.querySelectorAll('.main,.plist')].map(e=>({height:e.clientHeight,content:e.scrollHeight}))}))});
      await page.close();
    }
  }
  await writeFile(resolve(output,"evidence.json"), JSON.stringify(evidence,null,2));
  console.log(JSON.stringify(evidence));
} finally {await browser.close();}
