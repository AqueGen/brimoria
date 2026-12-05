import { render, screen } from "@testing-library/react";
import { expect, test } from "vitest";
import { t } from "../i18n";
import type { Policy } from "../state/automation";
import type { AccountView } from "../state/types";
import { SwitchingStatus } from "./SwitchingStatus";

const policy = { autoSwitch: true, baseThreshold: 90, strategy: "best", cadenceSeconds: 60, cooldownSeconds: 300 } as Policy;

test("paused switching replaces the active rules in the status line", () => {
  // Arrange
  render(<SwitchingStatus policy={policy} paused accounts={[]} editing={false} onEdit={() => {}} />);

  // Assert
  expect(screen.getByText(t("setting.paused"))).toBeTruthy();
  expect(screen.queryByText(t("ui.statusOn", { percent: 90, strategy: t("ui.mostRoom") }))).toBeNull();
});

const row = (over: Partial<AccountView>) => ({ service: "claude", key: "k", email: "a@example.test", saved: true, disabled: false, active: false, blocked: false, ...over }) as AccountView;
const nowSec = Math.floor(Date.now() / 1000);

test("the next line adds the nearest free time of the other accounts", () => {
  // Arrange
  const accounts = [row({ active: true }), row({ key: "b", email: "late@example.test", freeAt: nowSec + 7200 }), row({ key: "c", email: "soon@example.test", freeAt: nowSec + 600 })];

  // Act
  render(<SwitchingStatus policy={policy} paused={false} accounts={accounts} editing={false} onEdit={() => {}} nextName={null} />);

  // Assert
  expect(screen.getByText(/soon@example\.test/)).toBeTruthy();
  expect(screen.queryByText(/late@example\.test/)).toBeNull();
});

test("the next line stays plain without a future free time", () => {
  // Arrange
  const accounts = [row({ active: true }), row({ key: "b", freeAt: nowSec - 5 }), row({ key: "c", freeAt: null })];

  // Act
  render(<SwitchingStatus policy={policy} paused={false} accounts={accounts} editing={false} onEdit={() => {}} nextName={null} />);

  // Assert
  expect(screen.getByText(t("ui.nextNone"))).toBeTruthy();
});

test("an unrepresentable free time is skipped instead of breaking the line", () => {
  // Arrange
  const accounts = [row({ active: true }), row({ key: "b", email: "far@example.test", freeAt: Number.MAX_SAFE_INTEGER }), row({ key: "c", email: "soon@example.test", freeAt: nowSec + 600 })];

  // Act
  render(<SwitchingStatus policy={policy} paused={false} accounts={accounts} editing={false} onEdit={() => {}} nextName={null} />);

  // Assert
  expect(screen.getByText(/soon@example\.test/)).toBeTruthy();
  expect(screen.queryByText(/far@example\.test/)).toBeNull();
});

test("a blocked active account turns the line into the all-at-limit warning", () => {
  // Arrange
  const accounts = [row({ active: true, blocked: true }), row({ key: "b", email: "soon@example.test", blocked: true, freeAt: nowSec + 600 })];

  // Act
  render(<SwitchingStatus policy={policy} paused={false} accounts={accounts} editing={false} onEdit={() => {}} nextName={null} />);

  // Assert
  const line = screen.getByText(new RegExp(`^${t("ui.allAtLimit")}`));
  expect(line.className).toContain("warn-t");
  expect(line.textContent).toContain("soon@example.test");
  expect(line.textContent).not.toContain(t("ui.nextNone"));
});
