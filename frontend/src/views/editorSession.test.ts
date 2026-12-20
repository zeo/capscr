import { describe, expect, it, vi } from "vitest";
import { createHistory, current, isDirty, markSaved, push, undo } from "./editorHistory";
import { runForEditorSession } from "./editorSession";

describe("capture editor operation feedback", () => {
  it("doesn't mark a replacement of the same path saved or dirty when the old save completes", async () => {
    const path = "capture.png";
    let session = 0;
    let history = createHistory("original pixels");
    const exported = current(history);
    const pending = Promise.withResolvers<string>();
    const error = vi.fn();
    const completion = runForEditorSession(
      () => session,
      () => pending.promise,
      (writtenPath) => {
        if (writtenPath === path) history = markSaved(history, exported);
      },
      error,
    );
    session++;
    history = createHistory("replacement pixels");
    pending.resolve(path);
    await completion;
    expect(current(history).base).toBe("replacement pixels");
    expect(isDirty(history)).toBe(false);
    expect(error).not.toHaveBeenCalled();
  });

  it("lets a previous capture's operation finish without publishing success or failure there", async () => {
    for (const fail of [false, true]) {
      let session = 0;
      const pending = Promise.withResolvers<string>();
      const work = vi.fn(() => pending.promise);
      const success = vi.fn();
      const error = vi.fn();
      const completion = runForEditorSession(() => session, work, success, error);
      session++;
      if (fail) pending.reject(new Error("old upload failed"));
      else pending.resolve("https://example.test/old-capture");
      await completion;
      expect(work).toHaveBeenCalledOnce();
      expect(success).not.toHaveBeenCalled();
      expect(error).not.toHaveBeenCalled();
    }
  });

  it("marks the actual saved snapshot if the open capture changed in place during the save", async () => {
    let history = push(createHistory("base"), { base: "annotations", ops: [] });
    const exported = current(history);
    const pending = Promise.withResolvers<void>();
    const error = vi.fn();
    const completion = runForEditorSession(
      () => 1,
      () => pending.promise,
      () => { history = markSaved(history, exported); },
      error,
    );
    history = push(history, { base: "pasted in same session", ops: [] });
    pending.resolve();
    await completion;
    expect(isDirty(history)).toBe(true);
    expect(isDirty(undo(history))).toBe(false);
    expect(error).not.toHaveBeenCalled();
  });

  it("still reports errors from the open capture", async () => {
    const success = vi.fn();
    const error = vi.fn();
    const failure = new Error("clipboard is busy");
    await runForEditorSession(() => 1, () => Promise.reject(failure), success, error);
    expect(success).not.toHaveBeenCalled();
    expect(error).toHaveBeenCalledExactlyOnceWith(failure);
  });
});
