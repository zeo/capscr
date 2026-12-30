import { describe, expect, it } from "vitest";
import {
  bboxOf,
  extendPenDraft,
  clipBox,
  cutToView,
  devicePixel,
  frameAround,
  handleAt,
  handlesOf,
  hitTest,
  hitTestTop,
  inkOf,
  moveOp,
  resizeOp,
  restyleOp,
  shadeAround,
  sidesOf,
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

describe("devicePixel", () => {
  it("rounds a half away from zero, also when float error leaves it just under", () => {
    expect([553.6666, 553.6667, 553.65].map((at) => devicePixel(at, 1.5))).toEqual([831, 831, 830]);
    expect([-553.6666, -553.65].map((at) => devicePixel(at, 1.5))).toEqual([-831, -830]);
    expect(devicePixel(417.2571, 1.75)).toBe(730);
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
      block: 2,
    });
  });

  it("is empty for boxes outside the image and before the image has a size on screen", () => {
    expect(tileAround([box(300, 0, 10, 10)], 100, 100, 100, 100)).toBeNull();
    expect(tileAround([box(0, 0, 10, 10)], 100, 100, 0, 0)).toBeNull();
  });
});

// how many of the boxes cover each pixel of a w x h image
const coverage = (boxes: { x: number; y: number; w: number; h: number }[], w: number, h: number) => {
  const counts = new Uint8Array(w * h);
  for (const box of boxes) {
    for (let y = box.y; y < box.y + box.h; y++) {
      for (let x = box.x; x < box.x + box.w; x++) counts[y * w + x]++;
    }
  }
  return counts;
};

describe("frameAround", () => {
  const cases = [
    { name: "a large crop", box: { x: 500.5, y: 300.25, w: 2200, h: 1400 }, count: 4 },
    { name: "one that leaves the image", box: { x: 2000, y: -200, w: 3000, h: 1500 }, count: 2 },
    { name: "one too thin for a gap in the middle", box: { x: 500, y: 300, w: 2200, h: 90 }, count: 1 },
    { name: "a crop just begun", box: { x: 700, y: 400, w: 0, h: 0 }, count: 1 },
  ];

  it.each(cases)("holds the sides of $name, without overlap", ({ box, count }) => {
    for (const [shownW, shownH] of [[3840, 2160], [1356, 763], [960, 540]]) {
      const tiles = frameAround(box, 3840, 2160, shownW, shownH);
      expect(tiles).toHaveLength(count);
      const counts = coverage(tiles.map(({ image }) => image), 3840, 2160);
      expect(Math.max(...tiles.map(({ image }) => image.x + image.w))).toBeLessThanOrEqual(3840);
      for (const reach of [-8, 0, 8]) {
        const [left, top] = [Math.floor(box.x - reach), Math.floor(box.y - reach)];
        const [right, bottom] = [Math.floor(box.x + box.w + reach), Math.floor(box.y + box.h + reach)];
        const check = (x: number, y: number) => {
          if (x < 0 || y < 0 || x >= 3840 || y >= 2160) return;
          if (counts[y * 3840 + x] !== 1) throw new Error(`${counts[y * 3840 + x]} at ${x},${y} of ${shownW}`);
        };
        for (let x = left; x <= right; x++) [top, bottom].forEach((y) => check(x, y));
        for (let y = top; y <= bottom; y++) [left, right].forEach((x) => check(x, y));
      }
    }
  });

  it("is empty for a crop outside the image", () => {
    expect(frameAround({ x: 500, y: 0, w: 20, h: 20 }, 100, 100, 50, 50)).toEqual([]);
  });
});

describe("shadeAround", () => {
  it("leaves out only the crop, on the nearest device pixels", () => {
    const counts = coverage(shadeAround({ x: 20.5, y: 10, w: 50, h: 30 }, 100, 80, 150, 120, 0), 150, 120);
    for (let y = 0; y < 120; y++) {
      for (let x = 0; x < 150; x++) {
        const kept = x >= 31 && x < 106 && y >= 15 && y < 60;
        if (counts[y * 150 + x] !== (kept ? 0 : 1)) throw new Error(`${counts[y * 150 + x]} at ${x},${y}`);
      }
    }
  });

  it("is the whole image for a crop outside it, and more by the spill", () => {
    const outside = { x: 500, y: 0, w: 20, h: 20 };
    expect(coverage(shadeAround(outside, 100, 100, 50, 50, 0), 50, 50).every((count) => count === 1)).toBe(true);
    expect(shadeAround({ x: 10, y: 10, w: 200, h: 200 }, 100, 100, 50, 50, 1)).toEqual([
      { x: -1, y: -1, w: 52, h: 6 },
      { x: -1, y: 5, w: 6, h: 46 },
    ]);
  });
});

describe("cutToView", () => {
  const image = { w: 1000, h: 700 };
  const crops = [
    { name: "a crop", crop: { x: 180.5, y: 130.25, w: 420, h: 300 } },
    { name: "a crop past the view's far edges", crop: { x: 300, y: 200, w: 690, h: 480 } },
    { name: "a crop outside the view", crop: { x: 2, y: 2, w: 20, h: 20 } },
  ];

  // the engine shows a canvas in every device pixel the view touches, and a box only where
  // the view covers half of one
  it.each(crops)("shades every pixel the view shows of the image around $name, once", ({ crop }) => {
    for (const dpr of [1, 1.25, 1.5, 1.75, 2]) {
      const [shownW, shownH] = [Math.round(image.w * dpr), Math.round(image.h * dpr)];
      const shade = shadeAround(crop, image.w, image.h, shownW, shownH, 0);
      const shaded = coverage(shade, shownW, shownH);
      for (const [scrollX, scrollY] of [[0, 0], [61, 43], [530, 291]]) {
        const view = { x: 7 * dpr + scrollX, y: 97 * dpr + scrollY, w: 499 * dpr, h: 333 * dpr };
        const [farX, farY] = [view.x + view.w, view.y + view.h];
        // as the page reads it, to a whole css pixel
        const { within, edges } = cutToView(shade, { ...view, w: view.w + dpr / 2, h: view.h - dpr / 2 });
        const boxes = coverage(within, shownW, shownH);
        const onEdge = (x: number, y: number) =>
          edges.filter((e) => x >= e.x && x < e.x + e.w && y >= e.y && y < e.y + e.h).length;
        for (let y = Math.floor(view.y); y < Math.min(shownH, Math.ceil(farY)); y++) {
          for (let x = Math.floor(view.x); x < Math.min(shownW, Math.ceil(farX)); x++) {
            const at = y * shownW + x;
            const boxed =
              x >= Math.round(view.x) && x < Math.round(farX) && y >= Math.round(view.y) && y < Math.round(farY);
            const count = (boxed ? boxes[at] : 0) + (shaded[at] ? onEdge(x, y) : 0);
            if (count !== shaded[at]) throw new Error(`${count} at ${x},${y} of ${dpr}x`);
          }
        }
      }
    }
  });

  it("leaves boxes whole that lie well inside the view", () => {
    const box = { x: 20, y: 30, w: 100, h: 50 };
    expect(cutToView([box], { x: 0, y: 0, w: 300.5, h: 200.25 })).toEqual({ within: [box], edges: [] });
  });
});

describe("sidesOf", () => {
  it("covers a box's sides without overlap and leaves out its middle", () => {
    const counts = coverage(sidesOf({ x: 20.5, y: 30, w: 100, h: 60.25 }, 8), 200, 200);
    expect(Math.max(...counts)).toBe(1);
    const at = (x: number, y: number) => counts[y * 200 + x];
    expect([at(12, 22), at(12, 60), at(128, 98), at(70, 22), at(28, 60)]).toEqual([1, 1, 1, 1, 1]);
    expect([at(70, 60), at(11, 60), at(70, 100)]).toEqual([0, 0, 0]);
  });

  it("is one box when there is no middle", () => {
    expect(sidesOf({ x: 20, y: 30, w: 100, h: 10 }, 8)).toEqual([{ x: 12, y: 22, w: 116, h: 26 }]);
  });
});
