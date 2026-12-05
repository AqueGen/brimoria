import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { t } from "../i18n";
import { defaultGeneralView } from "../state/presentation";
import { GeneralSettings } from "./GeneralSettings";

const setup = () => {
  const edit = vi.fn(async () => undefined);
  const props = { current: defaultGeneralView, edit, recover: vi.fn() } as unknown as Parameters<typeof GeneralSettings>[0];
  render(<GeneralSettings {...props} />);
  return { edit, input: screen.getByRole("textbox", { name: t("general.resetReminderDays") }) as HTMLInputElement };
};

test("reset reminder days show the default and save a sorted list", async () => {
  const { edit, input } = setup();
  expect(input.value).toBe("7, 3, 1");
  await userEvent.clear(input);
  await userEvent.type(input, "2 14, 5{Enter}");
  expect(edit).toHaveBeenCalledWith("resetReminderDays", [14, 5, 2], 0);
});

test("reset reminder days reject out of range values without saving", async () => {
  const { edit, input } = setup();
  await userEvent.clear(input);
  await userEvent.type(input, "0, 40{Enter}");
  expect((await screen.findByRole("alert")).textContent).toBe(t("general.invalidReminderDays"));
  expect(edit).not.toHaveBeenCalled();
});

test("separator-only reminder text is invalid and empty text turns reminders off", async () => {
  const { edit, input } = setup();
  await userEvent.clear(input);
  await userEvent.type(input, ",,,{Enter}");
  expect((await screen.findByRole("alert")).textContent).toBe(t("general.invalidReminderDays"));
  expect(edit).not.toHaveBeenCalled();
  await userEvent.clear(input);
  await userEvent.keyboard("{Enter}");
  expect(edit).toHaveBeenCalledWith("resetReminderDays", [], 0);
});
