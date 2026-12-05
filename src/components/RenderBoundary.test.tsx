import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, test, vi } from "vitest";
import { RenderBoundary } from "./RenderBoundary";

test("a render failure presents its details and can return to Accounts", async () => {
  const user = userEvent.setup();
  const copy = vi.spyOn(navigator.clipboard, "writeText");
  const back = vi.fn();
  render(<RenderBoundary fixtureError onBack={back}><h1>Accounts</h1></RenderBoundary>, { onCaughtError: () => {} });
  expect(screen.getByRole("alert").textContent).toContain("Simulated render failure");
  await user.click(screen.getByRole("button", { name: "Copy details" }));
  expect(copy).toHaveBeenCalledWith("Simulated render failure");
  await user.click(screen.getByRole("button", { name: "Back to accounts" }));
  expect(back).toHaveBeenCalledOnce();
  expect(screen.getByRole("heading", { name: "Accounts" })).toBeTruthy();
});
