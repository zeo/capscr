import { clipBox, type BlurOp } from "./editorShapes";

export function applyBlur(ctx: CanvasRenderingContext2D, op: BlurOp) {
  // reading outside the canvas would count transparent black at the edges
  const { x, y, w, h } = clipBox({ ...op.origin, ...op.size }, ctx.canvas.width, ctx.canvas.height);
  if (w <= 0 || h <= 0) return;

  // cells never overlap, so the readback can double as the output
  const cell = Math.max(4, op.radius);
  const image = ctx.getImageData(x, y, w, h);
  const pixels = new Uint32Array(image.data.buffer);
  for (let cy = 0; cy < h; cy += cell) {
    const y1 = Math.min(cy + cell, h);
    for (let cx = 0; cx < w; cx += cell) {
      averageCell(pixels, w, cx, cy, Math.min(cx + cell, w), y1);
    }
  }
  ctx.putImageData(image, x, y);
}

// a call per cell gets compiled, where one long loop over the image would stay interpreted.
// fill and copyWithin box every element of the array in ceri, whatever range they are given
function averageCell(pixels: Uint32Array, stride: number, x0: number, y0: number, x1: number, y1: number) {
  let r = 0, g = 0, b = 0, a = 0;
  for (let row = y0 * stride; row < y1 * stride; row += stride) {
    // two channels at a time; a row of a cell is far too short to overflow 16 bits
    let rb = 0, ga = 0;
    for (let i = row + x0; i < row + x1; i++) {
      const pixel = pixels[i];
      rb += pixel & 0xff00ff;
      ga += (pixel >>> 8) & 0xff00ff;
    }
    r += rb & 0xffff;
    b += rb >>> 16;
    g += ga & 0xffff;
    a += ga >>> 16;
  }
  const n = (x1 - x0) * (y1 - y0);
  const mean = ((r / n) | 0) | (((g / n) | 0) << 8) | (((b / n) | 0) << 16) | (((a / n) | 0) << 24);
  for (let row = y0 * stride; row < y1 * stride; row += stride) {
    for (let i = row + x0; i < row + x1; i++) pixels[i] = mean;
  }
}
