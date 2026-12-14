import { describe, expect, it, vi } from "vitest";
import { applyBlur } from "./editorPixelate";
import type { BlurOp } from "./editorShapes";

const op: BlurOp = { kind: "blur", origin: { x: -2, y: 1 }, size: { w: 12, h: 10 }, radius: 4 };

describe("editor pixelate", () => {
  it("writes back the same readback with clipped, independently averaged RGBA cells", () => {
    const data = new Uint8ClampedArray(7 * 5 * 4);
    for (let i = 0; i < data.length; i++) data[i] = (i * 43 + 29) % 256;
    const original = data.slice();
    const image = { data };
    const getImageData = vi.fn(() => image);
    const putImageData = vi.fn();
    const ctx = { canvas: { width: 7, height: 6 }, getImageData, putImageData };
    applyBlur(ctx as unknown as CanvasRenderingContext2D, op);
    expect(getImageData).toHaveBeenCalledExactlyOnceWith(0, 1, 7, 5);
    expect(putImageData).toHaveBeenCalledExactlyOnceWith(image, 0, 1);
    expect(putImageData.mock.calls[0][0]).toBe(image);
    for (let y = 0; y < 5; y++) {
      for (let x = 0; x < 7; x++) {
        const left = x < 4 ? 0 : 4;
        const top = y < 4 ? 0 : 4;
        for (let channel = 0; channel < 4; channel++) {
          let sum = 0, count = 0;
          for (let py = top; py < Math.min(top + 4, 5); py++) {
            for (let px = left; px < Math.min(left + 4, 7); px++) {
              sum += original[(py * 7 + px) * 4 + channel];
              count++;
            }
          }
          expect(data[(y * 7 + x) * 4 + channel]).toBe(Math.floor(sum / count));
        }
      }
    }
  });

  it("skips a fully off-canvas operation", () => {
    const ctx = { canvas: { width: 10, height: 10 }, getImageData: vi.fn() };
    applyBlur(ctx as unknown as CanvasRenderingContext2D, { ...op, origin: { x: 10, y: 0 } });
    expect(ctx.getImageData).not.toHaveBeenCalled();
  });
});
