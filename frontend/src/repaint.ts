// the engine sends a window only what changed since its last frame. a background that changes
// under the whole page makes it send everything, and #root covers it, so nobody sees it change.
// the change back does the same once more, for a window manager that maps the window late
export function repaintPage(root: HTMLElement = document.documentElement) {
  root.style.backgroundColor = "var(--ink-2)";
  setTimeout(() => {
    root.style.backgroundColor = "";
  }, 250);
}
