import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { test, expect, vi } from "vitest";
import { fixtureSnapshot } from "../dev/fixtures";
import { setLang } from "../i18n";
const call = vi.fn();
vi.mock("../state/tauri", () => ({call: (...a: unknown[]) => call(...a)}));
import { ManualCreditPanel } from "./ManualCreditPanel";
test("manual entry with unknown expiry can be edited and removed without redemption", async () => {
  let credits: unknown[] = [];
  call.mockImplementation((cmd: string) => {
    if (cmd === "list_manual_credits") return Promise.resolve(credits);
    if (cmd === "put_manual_credit") credits=[{id:"credit-id",kind:"session",status:"available",source:"manual",grantedAt:null,expiresAt:null}];
    if (cmd === "delete_manual_credit") credits=[];
    return Promise.resolve();
  });
  render(<ManualCreditPanel account={fixtureSnapshot("combined").accounts[1]} />);
  expect(screen.getByText(/does not grant or redeem/)).toBeTruthy();
  await userEvent.type(screen.getByRole("textbox",{name:"Kind"}),"session");
  await userEvent.click(screen.getByRole("button",{name:"Save record"}));
  expect(await screen.findByRole("button",{name:"Edit"})).toBeTruthy();
  await userEvent.click(screen.getByRole("button",{name:"Edit"}));
  await userEvent.click(screen.getByRole("button",{name:"Save record"}));
  expect(call).toHaveBeenCalledWith("put_manual_credit",expect.objectContaining({credit:expect.objectContaining({id:"credit-id",expiresAt:null})}));
  await userEvent.click(screen.getByRole("button",{name:"Delete record"}));
  await waitFor(() => expect(screen.queryByRole("button",{name:"Edit"})).toBeNull());
  expect(call.mock.calls.some(([cmd]) => String(cmd).includes("consume"))).toBe(false);
});

test.each(["en", "ru", "uk"] as const)("a status-only edit keeps exact timestamps (%s)", async lang => {
  setLang(lang);
  call.mockClear();
  const grantedAt = Math.floor(new Date(2026, 10, 3, 8, 15, 12).getTime() / 1000);
  const expiresAt = Math.floor(new Date(2026, 11, 5, 9, 30, 47).getTime() / 1000);
  const credit = { id: "c", kind: "weekly", status: "available", source: "manual", grantedAt, expiresAt };
  call.mockImplementation((command: string) => Promise.resolve(command === "list_manual_credits" ? [credit] : undefined));
  render(<ManualCreditPanel account={fixtureSnapshot("combined").accounts[1]} />);
  await userEvent.click(await screen.findByRole("button", { name: /^(Edit|Редагувати|Изменить)$/ }));
  await userEvent.selectOptions(screen.getAllByRole("combobox")[0], "redeemed");
  await userEvent.click(screen.getByRole("button", { name: /^(Save record|Зберегти запис|Сохранить запись)$/ }));
  await waitFor(() => expect(call).toHaveBeenCalledWith("put_manual_credit", expect.objectContaining({ credit: expect.objectContaining({ grantedAt, expiresAt, status: "redeemed" }) })));
  setLang("en");
});

test("compact mode hides the heading and notice", async () => {
  call.mockResolvedValue([]);
  render(<ManualCreditPanel account={fixtureSnapshot("combined").accounts[1]} compact />);
  expect(screen.queryByText(/does not grant or redeem/)).toBeNull();
  expect(screen.queryByRole("heading", {name: "Manual tracking"})).toBeNull();
  expect(await screen.findByRole("button",{name:"Save record"})).toBeTruthy();
});

test("masking hides fetched credit labels and an existing edit without dropping the saved kind", async () => {
  const sentinel = "private-label@example.invalid";
  const credit = { id: "fixture-credit", kind: sentinel, status: "available", source: "manual", grantedAt: null, expiresAt: null };
  call.mockImplementation((command: string) => Promise.resolve(command === "list_manual_credits" ? [credit] : undefined));
  const account = fixtureSnapshot("combined").accounts[1];
  const { rerender } = render(<ManualCreditPanel account={account} />);
  expect(await screen.findByText(new RegExp(sentinel))).toBeTruthy();
  await userEvent.click(screen.getByRole("button", { name: "Edit" }));
  rerender(<ManualCreditPanel account={{ ...account, presentationMasked: true }} />);
  expect(screen.queryByText(new RegExp(sentinel))).toBeNull();
  expect(screen.queryByDisplayValue(sentinel)).toBeNull();
  await userEvent.click(screen.getByRole("button", { name: "Save record" }));
  expect(call).toHaveBeenCalledWith("put_manual_credit", expect.objectContaining({ credit: expect.objectContaining({ kind: sentinel }) }));
});

test("date inputs follow the app locale and save unix seconds", async () => {
  setLang("ru");
  call.mockImplementation((command: string) => Promise.resolve(command === "list_manual_credits" ? [] : undefined));
  render(<ManualCreditPanel account={fixtureSnapshot("combined").accounts[1]} />);
  expect(screen.getAllByPlaceholderText("ДД.ММ.ГГГГ ЧЧ:ММ")).toHaveLength(2);
  expect(document.querySelector("input[type=datetime-local]")).toBeNull();
  await userEvent.type(screen.getByRole("textbox", { name: "Тип" }), "weekly");
  await userEvent.type(screen.getByLabelText("Истекает"), "05.12.2026 09:30");
  await userEvent.click(screen.getByRole("button", { name: "Сохранить запись" }));
  const expiresAt = Math.floor(new Date(2026, 11, 5, 9, 30).getTime() / 1000);
  await waitFor(() => expect(call).toHaveBeenCalledWith("put_manual_credit", expect.objectContaining({ credit: expect.objectContaining({ expiresAt }) })));
  setLang("en");
});

test("an unreal date is refused", async () => {
  setLang("ru");
  call.mockClear();
  call.mockImplementation((command: string) => Promise.resolve(command === "list_manual_credits" ? [] : undefined));
  render(<ManualCreditPanel account={fixtureSnapshot("combined").accounts[1]} />);
  await userEvent.type(screen.getByRole("textbox", { name: "Тип" }), "weekly");
  await userEvent.type(screen.getByLabelText("Истекает"), "31.02.2026 09:30");
  await userEvent.click(screen.getByRole("button", { name: "Сохранить запись" }));
  expect(await screen.findByRole("alert")).toBeTruthy();
  expect(call.mock.calls.some(([command]) => command === "put_manual_credit")).toBe(false);
  setLang("en");
});
