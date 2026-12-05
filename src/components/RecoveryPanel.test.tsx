import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, test, expect, vi } from "vitest";
const call = vi.fn();
vi.mock("../state/tauri", () => ({call: (...a: unknown[]) => call(...a)}));
import { RecoveryPanel } from "./RecoveryPanel";
import { fixtureSnapshot } from "../dev/fixtures";
beforeEach(() => {call.mockReset();});
const expand = async () => {
  await userEvent.click(await screen.findByRole("button", {name: /Backup copies \(\d+\)/}));
  await userEvent.click(screen.getByRole("button", {name: /Interrupted|Unclaimed|Saved/}));
};
test("restoring an interrupted switch requires its separate live-pair confirmation", async () => {
  call.mockImplementation((cmd: string) => Promise.resolve(cmd === "list_recovery" ? [{id:"switch-id",service:"claude",createdAt:null,reason:"switch",readability:"readable",identity:null}] : undefined));
  render(<RecoveryPanel accounts={[]} />);
  await expand();
  await userEvent.click(await screen.findByRole("button",{name:"Restore interrupted switch"}));
  expect(call).not.toHaveBeenCalledWith("rollback_switch",expect.anything());
  expect(screen.getByText(/live login and config/)).toBeTruthy();
  await userEvent.click(screen.getByRole("button",{name:"Confirm restoration"}));
  await waitFor(() => expect(call).toHaveBeenCalledWith("rollback_switch",{id:"switch-id",confirmed:true}));
});
test("failed initial enumeration stays unknown and offers retry instead of claiming empty", async () => {
  call.mockRejectedValueOnce("unreadable").mockResolvedValueOnce([]);
  render(<RecoveryPanel accounts={[]} />);
  expect(await screen.findByRole("alert")).toBeTruthy();
  expect(screen.queryByText("No recovery entries.")).toBeNull();
  await userEvent.click(screen.getByRole("button",{name:"Check for backups"}));
  expect(await screen.findByText("No recovery entries.")).toBeTruthy();
});
test("failed adoption keeps its retry control and selected immutable target", async () => {
  call.mockImplementation((cmd: string) => cmd === "list_recovery" ? Promise.resolve([{id:"opaque", service:"claude", createdAt:null, reason:"refresh", readability:"unknown", identity:null}]) : Promise.reject(new Error(`busy: ${cmd}`)));
  render(<RecoveryPanel accounts={fixtureSnapshot("combined").accounts} />);
  await expand();
  const select = await screen.findByRole("combobox");
  await userEvent.selectOptions(select,"e6dcc028-2c62-4b37-870e-0995edcce392");
  await userEvent.click(screen.getByRole("button", {name:"Recover to saved account"}));
  expect(await screen.findByRole("alert")).toBeTruthy();
  expect((screen.getByRole("button", {name:"Recover to saved account"}) as HTMLButtonElement).disabled).toBe(false);
  expect(call).toHaveBeenCalledWith("recover_backup", {id:"opaque",accountId:"e6dcc028-2c62-4b37-870e-0995edcce392"});
});
test("recovery failure remains retryable and discard needs a concrete confirmation", async () => {
  call.mockImplementation((cmd: string) => cmd === "list_recovery" ? Promise.resolve([{id:"opaque", service:"claude", createdAt:null, reason:"refresh", readability:"unknown", identity:null}]) : cmd === "recover_backup" ? Promise.reject("busy") : Promise.resolve());
  render(<RecoveryPanel accounts={[]} />);
  await expand();
  expect(await screen.findByText(/Unknown ownership/)).toBeTruthy();
  await userEvent.click(screen.getByRole("button", {name:"Discard"}));
  expect(call).not.toHaveBeenCalledWith("discard_backup", expect.anything());
  expect(screen.getByText(/permanently/)).toBeTruthy();
  await userEvent.click(screen.getByRole("button", {name:"Confirm discard"}));
  await waitFor(() => expect(call).toHaveBeenCalledWith("discard_backup", {id:"opaque",confirmed:true}));
});
test("backups are collapsed by default and show buttons only for an expanded entry", async () => {
  call.mockImplementation((cmd: string) => Promise.resolve(cmd === "list_recovery" ? [
    {id:"a", service:"claude", createdAt:Date.now()/1000 - 7200, reason:"switch", readability:"readable", identity:"work@acme.test"},
    {id:"b", service:"codex", createdAt:null, reason:"backup", readability:"unknown", identity:null},
  ] : undefined));
  render(<RecoveryPanel accounts={[]} />);
  const group = await screen.findByRole("button", {name: "Backup copies (2)"});
  expect(screen.queryByText("Before deleting, check each entry.")).toBeNull();
  expect(screen.queryByText(/Interrupted switch/)).toBeNull();
  expect(screen.queryByRole("button", {name: "Discard"})).toBeNull();
  await userEvent.click(group);
  expect(screen.getByText("Before deleting, check each entry.")).toBeTruthy();
  expect(screen.getByText(/2 hours ago/)).toBeTruthy();
  expect(screen.getByText(/work@acme.test/)).toBeTruthy();
  expect(screen.queryByRole("button", {name: "Discard"})).toBeNull();
  await userEvent.click(screen.getByRole("button", {name: /Interrupted switch/}));
  expect(screen.getAllByRole("button", {name: "Discard"})).toHaveLength(1);
});
