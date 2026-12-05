import { render } from "@testing-library/react";
import { expect, test } from "vitest";
import { UsageBar } from "./UsageBar";

function fillClass(percent: number, blocked = false) {
  const { container } = render(<UsageBar percent={percent} blocked={blocked} />);
  return container.querySelector("[data-fill]")!.className;
}

test("ok below 70", () => {
  expect(fillClass(69)).toContain("ok");
});

test("warn from 70", () => {
  expect(fillClass(70)).toContain("warn");
  expect(fillClass(89)).toContain("warn");
});

test("crit from 90", () => {
  expect(fillClass(90)).toContain("crit");
});

test("crit when blocked", () => {
  expect(fillClass(10, true)).toContain("crit");
});

test("width follows percent and is clamped", () => {
  const { container } = render(<UsageBar percent={150} blocked={false} />);
  expect((container.querySelector("[data-fill]") as HTMLElement).style.width).toBe("100%");
});
