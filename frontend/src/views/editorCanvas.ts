/** A canvas dimension assignment resets its backing image, even for the same value. */
export function resizeEditorCanvas(canvas: Pick<HTMLCanvasElement, "width" | "height">, w: number, h: number) {
  const oldWidth = canvas.width;
  // Shrink before growing on a rotation so we never request a larger intermediate image.
  if (w < oldWidth) canvas.width = w;
  if (h !== canvas.height) canvas.height = h;
  if (w > oldWidth) canvas.width = w;
}
