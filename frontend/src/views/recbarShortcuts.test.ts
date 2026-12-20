import { describe, expect, it } from "vitest";
import { recordingBarShortcut } from "./recbarShortcuts";

const press = (key: string, extra: Partial<KeyboardEvent> = {}) => ({
  key,
  defaultPrevented: false,
  isComposing: false,
  altKey: false,
  ctrlKey: false,
  metaKey: false,
  shiftKey: false,
  ...extra,
});

describe("recording bar shortcuts", () => {
  it("leaves Enter and Escape to the focused size picker", () => {
    expect(recordingBarShortcut("armed", press("Enter"), "select")).toBeUndefined();
    expect(recordingBarShortcut("armed", press("Escape"), "select")).toBeUndefined();
  });

  it("does not override keyboard activation of a focused button", () => {
    expect(recordingBarShortcut("armed", press("Enter"), "button")).toBeUndefined();
    expect(recordingBarShortcut("recording", press(" "), "button")).toBeUndefined();
    expect(recordingBarShortcut("paused", press(" "), "button")).toBeUndefined();
    expect(recordingBarShortcut("armed", press("Escape"), "button")).toBe("cancel");
  });

  it("keeps background shortcuts scoped to the current mode", () => {
    expect(recordingBarShortcut("armed", press("Enter"))).toBe("record");
    expect(recordingBarShortcut("armed", press("Escape"))).toBe("cancel");
    expect(recordingBarShortcut("armed", press(" "))).toBeUndefined();
    expect(recordingBarShortcut("idle", press("Enter"))).toBeUndefined();
    expect(recordingBarShortcut("idle", press(" "))).toBeUndefined();
    expect(recordingBarShortcut("recording", press("Enter"))).toBeUndefined();
    expect(recordingBarShortcut("recording", press(" "))).toBe("toggle-pause");
    expect(recordingBarShortcut("paused", press(" "))).toBe("toggle-pause");
  });

  it("does not take over a handled, composing or modified key", () => {
    expect(recordingBarShortcut("armed", press("Enter", { defaultPrevented: true }))).toBeUndefined();
    expect(recordingBarShortcut("armed", press("Enter", { isComposing: true }))).toBeUndefined();
    expect(recordingBarShortcut("recording", press(" ", { ctrlKey: true }))).toBeUndefined();
    expect(recordingBarShortcut("paused", press(" ", { shiftKey: true }))).toBeUndefined();
  });
});
