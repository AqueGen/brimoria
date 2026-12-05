import { afterEach } from "vitest";
import { cleanup } from "@testing-library/react";
import { setLang } from "./i18n";

afterEach(() => {
  cleanup();
  setLang("en");
});
