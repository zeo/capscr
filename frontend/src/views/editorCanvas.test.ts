import { describe, expect, it } from "vitest";
import { resizeEditorCanvas } from "./editorCanvas";

function track(w: number, h: number) {
  const sizes: number[][] = [];
  const canvas = {
    get width() { return w; },
    get height() { return h; },
    set width(value: number) { w = value; sizes.push([w, h]); },
    set height(value: number) { h = value; sizes.push([w, h]); },
  };
  return { canvas, sizes };
}

describe("resizeEditorCanvas", () => {
  it("does not reset either dimension on a repaint and only sets the changed side on a crop", () => {
    const { canvas, sizes } = track(3840, 2160);
    resizeEditorCanvas(canvas, 3840, 2160);
    expect(sizes).toEqual([]);
    resizeEditorCanvas(canvas, 3839, 2160);
    resizeEditorCanvas(canvas, 3839, 2159);
    expect(sizes).toEqual([[3839, 2160], [3839, 2159]]);
  });

  it("shrinks before growing when rotating in either direction", () => {
    const { canvas, sizes } = track(2160, 3840);
    resizeEditorCanvas(canvas, 3840, 2160);
    resizeEditorCanvas(canvas, 2160, 3840);
    expect(sizes).toEqual([[2160, 2160], [3840, 2160], [2160, 2160], [2160, 3840]]);
  });
});
