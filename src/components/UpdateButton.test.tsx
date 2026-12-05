import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { dicts, setLang } from "../i18n";

const call = vi.fn();
const handlers: Record<string, (p: unknown) => void> = {};
vi.mock("../state/tauri", () => ({
  call: (...a: unknown[]) => call(...a),
  listen: (event: string, cb: (p: unknown) => void) => {
    handlers[event] = cb;
    return Promise.resolve(() => {});
  },
}));

import { useUpdate } from "../state/useUpdate";
import { UpdateButton } from "./UpdateButton";

function Host({ onError = () => {}, manual = false }: { onError?: (raw: string) => void; manual?: boolean }) {
  return <UpdateButton update={useUpdate()} onError={onError} manual={manual} />;
}

beforeEach(() => {
  call.mockReset();
  call.mockResolvedValue(null);
});
afterEach(() => setLang("en"));

test("no button until an update is ready, then it appears on update-ready", async () => {
  render(<Host />);
  await waitFor(() => expect(call).toHaveBeenCalledWith("get_update_state"));
  expect(screen.queryByRole("button")).toBeNull();
  act(() => handlers["update-ready"]({ version: "0.2.0" }));
  expect(await screen.findByRole("button", { name: "Update to 0.2.0" })).toBeTruthy();
});

test("a window opened later picks the ready state up from get_update_state", async () => {
  call.mockResolvedValue({ version: "0.3.0" });
  render(<Host />);
  expect(await screen.findByRole("button", { name: "Update to 0.3.0" })).toBeTruthy();
});

test("click calls install_update and the button is disabled while installing", async () => {
  call.mockImplementation((cmd: string) =>
    cmd === "get_update_state" ? Promise.resolve({ version: "0.2.0" }) : new Promise(() => {}),
  );
  render(<Host />);
  await userEvent.click(await screen.findByRole("button", { name: "Update to 0.2.0" }));
  expect(call).toHaveBeenCalledWith("install_update");
  const busy = await screen.findByRole("button", { name: "Updating..." });
  expect((busy as HTMLButtonElement).disabled).toBe(true);
});

test("a failed install re-enables the button and reports the error", async () => {
  const onError = vi.fn();
  call.mockImplementation((cmd: string) =>
    cmd === "get_update_state" ? Promise.resolve({ version: "0.2.0" }) : Promise.reject(new Error("boom")),
  );
  render(<Host onError={onError} />);
  await userEvent.click(await screen.findByRole("button", { name: "Update to 0.2.0" }));
  await waitFor(() => expect(onError).toHaveBeenCalledWith("boom"));
  expect(((await screen.findByRole("button", { name: "Update to 0.2.0" })) as HTMLButtonElement).disabled).toBe(false);
});

test("update labels exist in every language", () => {
  for (const lang of ["en", "uk", "ru"] as const) {
    setLang(lang);
    expect(dicts[lang]["update.install"]).toContain("{version}");
    expect(dicts[lang]["update.installing"]).toBeTruthy();
  }
  setLang("ru");
  expect(dicts.ru["update.install"]).toBe("Обновить до {version}");
  expect(dicts.uk["update.install"]).toBe("Оновити до {version}");
});

test("manual checks report an error and then no update", async () => {
  const outcomes = ["failed", "current"];
  call.mockImplementation(async (command: string) => {
    if (command === "update_is_configured") return true;
    if (command === "check_for_update") return outcomes.shift();
    return null;
  });
  render(<Host manual />);
  const button = await screen.findByRole("button", { name: "Check for updates" });
  await userEvent.click(button);
  expect(await screen.findByText("Could not check for a signed update. Try again.")).toBeTruthy();
  await userEvent.click(button);
  expect(await screen.findByText("This version is up to date.")).toBeTruthy();
});

test("an unconfigured build points to a signed release", async () => {
  call.mockImplementation(async (command: string) => command === "update_is_configured" ? false : null);
  render(<Host manual />);
  expect((await screen.findByRole("status")).textContent).toContain("install a signed Brimoria release");
});
