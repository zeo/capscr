import { describe, expect, it } from "vitest";
import {
  bboxOf,
  extendPenDraft,
  clipBox,
  handleAt,
  handlesOf,
  hitTest,
  hitTestTop,
  inkOf,
  moveOp,
  resizeOp,
  restyleOp,
  tileAround,
  type MeasureText,
  type Op,
  type PenOp,
  type RectOp,
} from "./editorShapes";

const measure: MeasureText = (op) => ({ w: op.text.length * 10, h: op.text.split("\n").length * 20 });

const rect: RectOp = { kind: "rect", origin: { x: 10, y: 10 }, size: { w: 100, h: 50 }, color: "#ff0000", width: 3, fill: false };
const arrow: Op = { kind: "arrow", from: { x: 0, y: 0 }, to: { x: 100, y: 0 }, color: "#ff0000", width: 4 };
const text: Op = { kind: "text", origin: { x: 50, y: 50 }, text: "hello", color: "#ffffff", fontSize: 16 };
const step: Op = { kind: "step", center: { x: 200, y: 200 }, number: 1, color: "#ff0000", radius: 16 };
const pen: Op = { kind: "pen", points: [{ x: 0, y: 0 }, { x: 10, y: 10 }, { x: 20, y: 0 }], color: "#000000", width: 2 };
const highlight: Op = { kind: "highlight", from: { x: 0, y: 0 }, to: { x: 100, y: 0 }, color: "#ffff00", width: 3 };

describe("hitTest", () => {
  it("hits a line near its segment and misses past its tolerance", () => {
    expect(hitTest(arrow, { x: 50, y: 5 }, measure)).toBe(true);
    expect(hitTest(arrow, { x: 50, y: 20 }, measure)).toBe(false);
  });

  it("uses the wider rendered marker width for highlights", () => {
    expect(hitTest(highlight, { x: 50, y: 7 }, measure)).toBe(true);
  });

  it("covers boxes, text extents, steps and pen strokes", () => {
    expect(hitTest(rect, { x: 60, y: 30 }, measure)).toBe(true);
    expect(hitTest(rect, { x: 200, y: 30 }, measure)).toBe(false);
    expect(hitTest(text, { x: 95, y: 60 }, measure)).toBe(true);
    expect(hitTest(text, { x: 120, y: 60 }, measure)).toBe(false);
    expect(hitTest(step, { x: 210, y: 210 }, measure)).toBe(true);
    expect(hitTest(pen, { x: 15, y: 5 }, measure)).toBe(true);
    expect(hitTest(pen, { x: 10, y: 30 }, measure)).toBe(false);
  });

  it("returns the topmost hit", () => {
    const below: Op = { ...rect, origin: { x: 0, y: 0 } };
    expect(hitTestTop([below, rect], { x: 60, y: 30 }, measure)).toBe(1);
    expect(hitTestTop([below, rect], { x: 500, y: 500 }, measure)).toBeNull();
  });
});

describe("freehand pen", () => {
  it("reuses the draft buffer, notifying only on accepted points", () => {
    const draft: PenOp = { kind: "pen", points: [{ x: 1, y: 1 }], width: 3, color: "#000" };
    expect(extendPenDraft(draft, { x: 2, y: 2 })).toBe(draft);
    const next = extendPenDraft(draft, { x: 3, y: 1 });
    expect(next).not.toBe(draft);
    expect(next.points).toBe(draft.points);
    expect(next.points).toEqual([{ x: 1, y: 1 }, { x: 3, y: 1 }]);
    expect(extendPenDraft(next, { x: 4, y: 1 })).toBe(next);
  });

  it("bounds long strokes without spreading them as function arguments", () => {
    const points = Array(150_000).fill({ x: 10, y: 2 });
    points[0] = { x: -4, y: 10 };
    points[points.length - 1] = { x: 2, y: -3 };
    expect(bboxOf({ kind: "pen", points, width: 2, color: "#000" }, measure))
      .toEqual({ x: -9, y: -8, w: 24, h: 23 });
  });
});

describe("bboxOf", () => {
  it("normalizes boxes dragged up and left", () => {
    const flipped: Op = { ...rect, origin: { x: 110, y: 60 }, size: { w: -100, h: -50 } };
    expect(bboxOf(flipped, measure)).toEqual({ x: 6, y: 6, w: 108, h: 58 });
  });

  it("measures multi-line text through the injected measure", () => {
    expect(bboxOf({ ...text, text: "ab\ncd" } as Op, measure)).toEqual({ x: 46, y: 46, w: 58, h: 48 });
  });
});

describe("moveOp", () => {
  it("shifts every point of each kind", () => {
    expect(moveOp(arrow, 5, 6)).toMatchObject({ from: { x: 5, y: 6 }, to: { x: 105, y: 6 } });
    expect(moveOp(rect, 5, 6)).toMatchObject({ origin: { x: 15, y: 16 }, size: rect.size });
    expect(moveOp(step, -10, 0)).toMatchObject({ center: { x: 190, y: 200 } });
    expect(moveOp(pen, 1, 1)).toMatchObject({ points: [{ x: 1, y: 1 }, { x: 11, y: 11 }, { x: 21, y: 1 }] });
  });
});

describe("handles and resize", () => {
  it("gives boxes eight handles, lines two and the rest none", () => {
    expect(handlesOf(rect)).toHaveLength(8);
    expect(handlesOf(arrow).map((h) => h.handle)).toEqual(["from", "to"]);
    expect(handlesOf(text)).toEqual([]);
    expect(handlesOf(pen)).toEqual([]);
  });

  it("finds the handle under the pointer within the radius", () => {
    expect(handleAt(rect, { x: 111, y: 61 }, 4)).toBe("se");
    expect(handleAt(rect, { x: 60, y: 9 }, 4)).toBe("n");
    expect(handleAt(rect, { x: 60, y: 30 }, 4)).toBeNull();
  });

  it("moves only the dragged edges of a box", () => {
    expect(resizeOp(rect, "se", { x: 150, y: 100 })).toMatchObject({ origin: { x: 10, y: 10 }, size: { w: 140, h: 90 } });
    expect(resizeOp(rect, "n", { x: 999, y: 0 })).toMatchObject({ origin: { x: 10, y: 0 }, size: { w: 100, h: 60 } });
  });

  it("flips a box dragged past its opposite edge", () => {
    expect(resizeOp(rect, "e", { x: 0, y: 30 })).toMatchObject({ origin: { x: 0, y: 10 }, size: { w: 10, h: 50 } });
  });

  it("moves a single line endpoint", () => {
    expect(resizeOp(arrow, "to", { x: 50, y: 50 })).toMatchObject({ from: { x: 0, y: 0 }, to: { x: 50, y: 50 } });
  });
});

describe("restyleOp", () => {
  it("applies only fields the kind carries", () => {
    expect(restyleOp(rect, { color: "#00ff00", fontSize: 40, fill: true })).toEqual({ ...rect, color: "#00ff00", fill: true });
    expect(restyleOp(text, { width: 9, fontSize: 30 })).toEqual({ ...text, fontSize: 30 });
    expect(restyleOp(step, { radius: 24 })).toEqual({ ...step, radius: 24 });
  });

  it("maps the block setting onto a pixelate radius", () => {
    const blur: Op = { kind: "blur", origin: { x: 0, y: 0 }, size: { w: 10, h: 10 }, radius: 12 };
    expect(restyleOp(blur, { block: 20, color: "#ffffff" })).toEqual({ ...blur, radius: 20 });
  });

  it("returns the same object when nothing changes", () => {
    expect(restyleOp(rect, { color: rect.color, fontSize: 30 })).toBe(rect);
  });
});

describe("clipBox", () => {
  it("trims both edges of a box hanging off the image", () => {
    expect(clipBox({ x: -60, y: 10, w: 160, h: 50 }, 300, 200)).toEqual({ x: 0, y: 10, w: 100, h: 50 });
    expect(clipBox({ x: 250, y: 180, w: 100, h: 100 }, 300, 200)).toEqual({ x: 250, y: 180, w: 50, h: 20 });
  });

  it("covers every pixel a fractional box touches", () => {
    expect(clipBox({ x: 1.5, y: 2.5, w: 3, h: 3 }, 300, 200)).toEqual({ x: 1, y: 2, w: 4, h: 4 });
  });

  it("comes back empty for a box outside the image", () => {
    expect(clipBox({ x: -50, y: 0, w: 20, h: 20 }, 300, 200).w).toBeLessThanOrEqual(0);
  });
});

describe("inkOf", () => {
  it("holds the wings of a thick arrow head, which reach past the hit box", () => {
    const thick: Op = { ...arrow, width: 20 };
    const wing = 30;
    expect(bboxOf(thick, measure).y).toBeGreaterThan(-wing);
    const ink = inkOf(thick, measure);
    expect(ink.y).toBeLessThanOrEqual(-wing);
    expect(ink.y + ink.h).toBeGreaterThanOrEqual(wing);
  });

  it("holds the whole head of an arrow shorter than it", () => {
    const short: Op = { ...arrow, to: { x: 4, y: 0 }, width: 20 };
    expect(inkOf(short, measure).x).toBeLessThanOrEqual(4 - 60);
  });
});

describe("tileAround", () => {
  const box = (x: number, y: number, w: number, h: number) => ({ x, y, w, h });

  it("holds every box and stays inside the image", () => {
    const boxes = [box(70, -5, 10, 10), box(130.5, 60, 4, 5)];
    expect(tileAround(boxes, 1000, 1000, 1000, 1000)?.image).toEqual(box(70, 0, 65, 65));
    expect(tileAround(boxes, 100, 50, 100, 50)?.image).toEqual(box(70, 0, 30, 50));
  });

  it("widens to edges that are whole on screen and in the mipmap drawn there", () => {
    const { image, screen } = tileAround([box(701, 333, 200, 90)], 3840, 2160, 1356, 763)!;
    for (const [at, size, on, shown, blocks] of [
      [image.x, image.w, screen.x, 1356, 1920],
      [image.y, image.h, screen.y, 763, 1080],
    ]) {
      for (const edge of [at, at + size]) {
        const shownAt = ((edge / 2) * shown) / blocks;
        expect(edge % 2).toBe(0);
        expect(Math.abs(shownAt - Math.round(shownAt))).toBeLessThan(1 / 32);
      }
      expect(on).toBe(Math.round(((at / 2) * shown) / blocks));
    }
    expect(image.x).toBeLessThanOrEqual(701);
    expect(image.x + image.w).toBeGreaterThanOrEqual(901);
  });

  it("leaves out the odd last column a half size image never shows", () => {
    expect(tileAround([box(0, 0, 999, 999)], 999, 999, 499, 499)).toEqual({
      image: box(0, 0, 998, 998),
      screen: box(0, 0, 499, 499),
    });
  });

  it("is empty for boxes outside the image and before the image has a size on screen", () => {
    expect(tileAround([box(300, 0, 10, 10)], 100, 100, 100, 100)).toBeNull();
    expect(tileAround([box(0, 0, 10, 10)], 100, 100, 0, 0)).toBeNull();
  });
});
