import { expect, it } from "vitest";
import fixtureText from "../../../src/overlay/fixtures/aspect.json?raw";
import { aspectTarget, modifierTracker } from "./selection";

type Case = { width: number; height: number; snap: [number, number] | null };

it("snaps like the native selectors", () => {
  for (const { width, height, snap } of JSON.parse(fixtureText) as Case[]) {
    expect(aspectTarget(width, height), `${width}x${height}`).toBe(snap ? snap[0] / snap[1] : null);
  }
});

const NONE = { shiftKey: false, altKey: false, ctrlKey: false };

it("follows a modifier whose own event still has the state from before it", () => {
  const heldAfter = modifierTracker();
  const alt = { key: "Alt", code: "AltLeft" };
  expect(heldAfter({ type: "keydown", ...alt, ...NONE }).alt).toBe(true);
  expect(heldAfter({ type: "keyup", ...alt, ...NONE, altKey: true }).alt).toBe(false);
});

it("holds a modifier until the last of its two keys is up", () => {
  const heldAfter = modifierTracker();
  heldAfter({ type: "keydown", key: "Shift", code: "ShiftLeft", ...NONE });
  heldAfter({ type: "keydown", key: "Shift", code: "ShiftRight", ...NONE, shiftKey: true });
  expect(heldAfter({ type: "keyup", key: "Shift", code: "ShiftLeft", ...NONE, shiftKey: true }).shift).toBe(true);
  expect(heldAfter({ type: "keyup", key: "Shift", code: "ShiftRight", ...NONE, shiftKey: true }).shift).toBe(false);
});

it("knows alt under shift, where x11 calls it meta", () => {
  const heldAfter = modifierTracker();
  heldAfter({ type: "keydown", key: "Shift", code: "ShiftLeft", ...NONE });
  const meta = { key: "Unidentified(Xkb(0xFFE7))", code: "AltLeft" };
  expect(heldAfter({ type: "keydown", ...meta, ...NONE, shiftKey: true })).toEqual({ shift: true, alt: true, ctrl: false });
  expect(heldAfter({ type: "keyup", ...meta, ...NONE, shiftKey: true, altKey: true })).toEqual({ shift: true, alt: false, ctrl: false });
});

it("takes the flags of any other key as they are, and altgr for no modifier", () => {
  const heldAfter = modifierTracker();
  heldAfter({ type: "keydown", key: "Alt", code: "AltLeft", ...NONE });
  expect(heldAfter({ type: "keydown", key: "a", code: "KeyA", ...NONE }).alt).toBe(false);
  expect(heldAfter({ type: "keydown", key: "ArrowLeft", code: "ArrowLeft", ...NONE, ctrlKey: true }).ctrl).toBe(true);
  expect(heldAfter({ type: "keydown", key: "AltGraph", code: "AltRight", ...NONE }).alt).toBe(false);
});
