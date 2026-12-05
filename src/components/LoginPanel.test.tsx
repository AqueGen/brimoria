import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { call, listen } from "../state/tauri";
import { LoginPanel } from "./LoginPanel";

vi.mock("../state/tauri", () => ({ call: vi.fn(), listen: vi.fn() }));

test("Claude fixture exposes browser and paste-code controls without displaying the submitted code", async () => {
  const handlers = new Map<string, (payload: never) => void>();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event, handler);
    return () => handlers.delete(event);
  });
  vi.mocked(call).mockResolvedValue(undefined);
  const user = userEvent.setup();
  const copy = vi.spyOn(navigator.clipboard, "writeText");
  render(<LoginPanel service="claude" onClose={vi.fn()} onAdded={vi.fn()} onError={vi.fn()} />);
  const url = "https://claude.com/cai/oauth/authorize?response_type=code";
  const emit = (name: string, value: unknown) => handlers.get(name)?.(value as never);
  act(() => {
    emit("claude-login-prompt", { kind: "browser", url });
    emit("claude-login-prompt", { kind: "code" });
  });
  expect(screen.getByText(url)).toBeTruthy();
  await user.click(screen.getByRole("button", { name: "Open in browser" }));
  expect(call).toHaveBeenLastCalledWith("open_claude_login_url");
  await user.click(screen.getByRole("button", { name: "Copy link" }));
  expect(copy).toHaveBeenCalledWith(url);
  const field = screen.getByLabelText("Paste the code from Claude if the browser shows one");
  expect(field.getAttribute("type")).toBe("password");
  await user.type(field, "fixture-code");
  await user.click(screen.getByRole("button", { name: "Submit code" }));
  expect(call).toHaveBeenLastCalledWith("submit_claude_login_code", { code: "fixture-code" });
  expect(screen.queryByText("fixture-code")).toBeNull();
  act(() => emit("login-done", { ok: false, error: "login.claudeTimeout" }));
  expect(screen.getByRole("alert").textContent).toContain("within 20 seconds");
});

test("Claude code prompt without a link says the browser did not open and keeps the field for a retry", async () => {
  const handlers = new Map<string, (payload: never) => void>();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event, handler);
    return () => handlers.delete(event);
  });
  vi.mocked(call).mockResolvedValue(undefined);
  const user = userEvent.setup();
  render(<LoginPanel service="claude" onClose={vi.fn()} onAdded={vi.fn()} onError={vi.fn()} />);
  const emit = (name: string, value: unknown) => handlers.get(name)?.(value as never);
  act(() => emit("claude-login-prompt", { kind: "code" }));
  expect(screen.getByRole("status").textContent).toContain("browser did not open");
  expect(screen.queryByRole("button", { name: "Open in browser" })).toBeNull();
  const field = screen.getByLabelText("Paste the code from Claude if the browser shows one");
  await user.type(field, "bad-code");
  await user.click(screen.getByRole("button", { name: "Submit code" }));
  act(() => emit("claude-login-prompt", { kind: "rejected" }));
  expect(screen.getByRole("alert").textContent).toContain("did not accept");
  await user.type(screen.getByLabelText("Paste the code from Claude if the browser shows one"), "fixture-code");
  await user.click(screen.getByRole("button", { name: "Submit code" }));
  expect(call).toHaveBeenLastCalledWith("submit_claude_login_code", { code: "fixture-code" });
});

test("a rejection that arrives before the code write resolves keeps the retry alert", async () => {
  const handlers = new Map<string, (payload: never) => void>();
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    handlers.set(event, handler);
    return () => handlers.delete(event);
  });
  let resolveWrite!: () => void;
  vi.mocked(call).mockImplementation(async (command: string) => {
    if (command === "submit_claude_login_code") return new Promise<undefined>(resolve => { resolveWrite = () => resolve(undefined); });
    return undefined;
  });
  const user = userEvent.setup();
  render(<LoginPanel service="claude" onClose={vi.fn()} onAdded={vi.fn()} onError={vi.fn()} />);
  const emit = (name: string, value: unknown) => handlers.get(name)?.(value as never);
  act(() => emit("claude-login-prompt", { kind: "code" }));
  await user.type(screen.getByLabelText("Paste the code from Claude if the browser shows one"), "bad-code");
  await user.click(screen.getByRole("button", { name: "Submit code" }));
  act(() => emit("claude-login-prompt", { kind: "rejected" }));
  await act(async () => resolveWrite());
  expect(screen.getByRole("alert").textContent).toContain("did not accept");
});
