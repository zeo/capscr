// the ratios a shift-drag snaps to; src/overlay/selection.rs keeps the same
// list and both read src/overlay/fixtures/aspect.json in their tests
const ASPECT_RATIOS = [1, 16 / 9, 16 / 10, 4 / 3, 21 / 9];

export const aspectTarget = (width: number, height: number): number | null => {
  if (width <= 0 || height <= 0) return null;
  const ratio = width / height;
  return ASPECT_RATIOS.reduce((best, candidate) =>
    Math.abs(ratio - candidate) < Math.abs(ratio - best) ? candidate : best,
  );
};

type KeyChange = Pick<KeyboardEvent, "type" | "key" | "code" | "shiftKey" | "altKey" | "ctrlKey">;

// the engine gives mouse events no modifier flags, and on linux the event of a modifier's own
// key still has the flags from before it, so the state is kept from key to key
export const modifierTracker = () => {
  const down = new Map<string, string>();
  return (e: KeyChange) => {
    // with shift held x11 names the alt key meta
    const key = e.code.startsWith("Alt") && e.key !== "AltGraph" ? "Alt" : e.key;
    if (e.type === "keydown") down.set(e.code, key);
    else down.delete(e.code);
    const held = (name: string, flag: boolean) => (key === name ? [...down.values()].includes(name) : flag);
    return { shift: held("Shift", e.shiftKey), alt: held("Alt", e.altKey), ctrl: held("Control", e.ctrlKey) };
  };
};
