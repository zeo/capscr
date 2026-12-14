import { clipBox, type BlurOp } from "./editorShapes";

export function applyBlur(ctx: CanvasRenderingContext2D, op: BlurOp) {
  // reading outside the canvas would count transparent black at the edges
  const { x, y, w, h } = clipBox({ ...op.origin, ...op.size }, ctx.canvas.width, ctx.canvas.height);
  if (w <= 0 || h <= 0) return;

  // cells never overlap, so the readback can double as the output
  const cell = Math.max(4, op.radius);
  const image = ctx.getImageData(x, y, w, h);
  const data = image.data;
  const stride = w * 4;
  for (let cy = 0; cy < h; cy += cell) {
    const y1 = Math.min(cy + cell, h);
    const row = cy * stride;
    for (let cx = 0; cx < w; cx += cell) {
      const x1 = Math.min(cx + cell, w);
      let r = 0, g = 0, b = 0, a = 0;
      for (let py = cy; py < y1; py++) {
        const end = py * stride + x1 * 4;
        for (let i = py * stride + cx * 4; i < end; i += 4) {
          r += data[i];
          g += data[i + 1];
          b += data[i + 2];
          a += data[i + 3];
        }
      }
      const n = (x1 - cx) * (y1 - cy);
      r = (r / n) | 0;
      g = (g / n) | 0;
      b = (b / n) | 0;
      a = (a / n) | 0;
      for (let i = row + cx * 4; i < row + x1 * 4; i += 4) {
        data[i] = r;
        data[i + 1] = g;
        data[i + 2] = b;
        data[i + 3] = a;
      }
    }
    // every remaining row in this band has the same mosaic
    for (let py = cy + 1; py < y1; py++) {
      data.copyWithin(py * stride, row, row + stride);
    }
  }
  ctx.putImageData(image, x, y);
}
