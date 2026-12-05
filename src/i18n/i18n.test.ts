import { afterEach, describe, expect, test, vi } from "vitest";
import { dicts, errorMessage, pickLang, setLang, t, tn } from "./index";

afterEach(() => setLang("en"));

describe("pickLang", () => {
  test.each([
    [["uk-UA", "en-US"], "uk"],
    [["en-US", "uk"], "en"],
    [["ru"], "ru"],
    [["de-DE", "ru-RU"], "en"],
    [["de-DE", "fr"], "en"],
    [[], "en"],
  ])("%j -> %s", (langs, want) => expect(pickLang(langs)).toBe(want));
});

describe("tn", () => {
  test.each([
    [1, "Імпортовано 1 акаунт"],
    [2, "Імпортовано 2 акаунти"],
    [5, "Імпортовано 5 акаунтів"],
    [11, "Імпортовано 11 акаунтів"],
    [21, "Імпортовано 21 акаунт"],
    [22, "Імпортовано 22 акаунти"],
    [25, "Імпортовано 25 акаунтів"],
  ])("uk %i", (n, want) => {
    setLang("uk");
    expect(tn("app.imported", n)).toBe(want);
  });

  test.each([
    [1, "Импортирован 1 аккаунт"],
    [2, "Импортировано 2 аккаунта"],
    [5, "Импортировано 5 аккаунтов"],
    [11, "Импортировано 11 аккаунтов"],
    [21, "Импортирован 21 аккаунт"],
    [22, "Импортировано 22 аккаунта"],
    [25, "Импортировано 25 аккаунтов"],
  ])("ru %i", (n, want) => {
    setLang("ru");
    expect(tn("app.imported", n)).toBe(want);
  });

  test("en", () => {
    expect(tn("app.imported", 1)).toBe("Imported 1 account");
    expect(tn("app.imported", 2)).toBe("Imported 2 accounts");
  });
});

test("every English key exists in uk and ru with the same shape", () => {
  for (const l of ["uk", "ru"] as const) {
    expect(Object.keys(dicts[l]).sort()).toEqual(Object.keys(dicts.en).sort());
    for (const [k, v] of Object.entries(dicts.en)) {
      expect(typeof dicts[l][k]).toBe(typeof v);
      if (typeof v === "object") expect(Object.keys(dicts[l][k] as object).sort()).toEqual(["few", "many", "one", "other"]);
    }
  }
});

test("interpolation fills named placeholders", () => {
  expect(t("app.added", { key: "a@x.com" })).toBe("Added a@x.com");
});

test("missing translations use English and then the key, logging once per language", () => {
  setLang("uk");
  const previous = dicts.uk["app.imported"];
  const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
  delete dicts.uk["app.imported"];
  try {
    expect(tn("app.imported", 21)).toBe("Imported 21 accounts");
    expect(tn("app.imported", 1)).toBe("Imported 1 account");
    const unknown = "details.unrecognized_fixture" as Parameters<typeof t>[0];
    expect(t(unknown)).toBe(unknown);
    expect(warn.mock.calls).toEqual([["Missing translation: uk:app.imported"], ["Missing translation: uk:details.unrecognized_fixture"]]);
  } finally {
    dicts.uk["app.imported"] = previous;
    warn.mockRestore();
  }
});

describe("errorMessage", () => {
  test("known codes", () => {
    expect(errorMessage("needs login")).toBe("Needs login");
    expect(errorMessage("codex not found")).toBe("Codex not found - install the Codex CLI");
    expect(errorMessage("a sign-in is already running")).toBe("A sign-in is already running");
    expect(errorMessage("cancelled")).toBe("Cancelled");
    expect(errorMessage("no saved Codex login for a@x.com")).toBe("No saved Codex login for a@x.com");
    expect(errorMessage("Codex is not signed in")).toBe("Codex is not signed in");
    expect(errorMessage("could not check which Codex account is signed in: closed")).toBe("Could not check which Codex account is signed in");
    expect(errorMessage("the saved login for a@x.com (pro) belongs to b@x.com (plus); the previous login was restored")).toBe("The saved login did not match, the previous login was restored");
    expect(errorMessage("file error: denied")).toBe("File error: denied");
    expect(errorMessage("update_busy")).toBe("Could not stop the accounts in time, try updating again");
    expect(errorMessage("no update is ready")).toBe("No update is ready");
    expect(errorMessage("codex app-server did not answer in time")).toBe("Codex did not answer in time");
    expect(errorMessage("codex app-server closed")).toBe("Codex closed unexpectedly");
    expect(errorMessage("codex login failed (exit code: 1)")).toBe("Sign-in failed");
    expect(errorMessage("could not save the login: denied")).toBe("Could not save the login: denied");
    setLang("uk");
    expect(errorMessage("codex app-server closed")).toBe("Codex несподівано закрився");
    setLang("ru");
    expect(errorMessage("could not save the login: denied")).toBe("Не удалось сохранить вход: denied");
  });
  test("unknown goes through the generic key", () => {
    expect(errorMessage("boom")).toBe("Error: boom");
  });
  test("translated", () => {
    setLang("uk");
    expect(errorMessage("cancelled")).toBe("Скасовано");
    setLang("ru");
    expect(errorMessage("no saved Codex login for a@x.com")).toBe("Нет сохранённого входа Codex для a@x.com");
  });
});
