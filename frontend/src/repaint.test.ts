import { expect, it, vi } from "vitest";
import { repaintPage } from "./repaint";

it("changes the background under the page and changes it back", () => {
  vi.useFakeTimers();
  const style = { backgroundColor: "" };
  repaintPage({ style } as HTMLElement);
  expect(style.backgroundColor).not.toBe("");
  vi.runAllTimers();
  expect(style.backgroundColor).toBe("");
  vi.useRealTimers();
});
