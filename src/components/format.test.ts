import { afterEach, expect, test } from "vitest";
import { setLang } from "../i18n";
import { dayMonth } from "./format";

afterEach(() => setLang("en"));

test("en dates are day then 3-letter month", () => {
  setLang("en");
  expect(dayMonth(new Date(2026, 8, 5, 12).getTime() / 1000)).toBe("5 Sep");
  expect(dayMonth(new Date(2026, 4, 5, 12).getTime() / 1000)).toBe("5 May");
});
