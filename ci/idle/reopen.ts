// Installed only into the disposable Windows diagnostics build. The marker
// proves the page processed frames with laid-out content, not DWM presentation.
import { appWindow, listen, windowLabel } from "@ceri/app";
import { config } from "./store";

const delay = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const frame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));

function visible(selector: string) {
  const node = document.querySelector(selector);
  if (!node?.isConnected) return false;
  const r = node.getBoundingClientRect();
  if (r.width <= 0 || r.height <= 0 || r.top < 0 || r.left < 0 ||
      r.bottom > innerHeight || r.right > innerWidth) return false;
  return typeof document.elementFromPoint !== "function" ||
    node.contains(document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2));
}

async function observeReopen() {
  // Leave the normal 15s tray settle + five samples undisturbed.
  await delay(22000);
  for (let i = 0; i < 60; i++) {
    const state = await appWindow.state();
    if (state.visible && !state.minimized) {
      // Do not change the title until after the independent 10s client probe.
      await delay(12500);
      await frame();
      await frame();
      const now = await appWindow.state();
      if (now.visible && !now.minimized && visible(".history-search input") && visible(".empty kbd")) {
        await appWindow.setTitle("capscr idle history layout");
      }
      return;
    }
    await delay(1000);
  }
}

if (windowLabel() === "hub") {
  let armed = false;
  void listen("capscr://close-requested", () => {
    if (armed || config()?.ui.free_memory_when_hidden !== false || !document.querySelector(".empty kbd")) return;
    armed = true;
    void observeReopen();
  });
}
