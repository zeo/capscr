import { createEffect, createSignal, onCleanup } from "solid-js";
import { api, type AppConfig } from "../api";
import { configDirty } from "../dirty";
import { captureTaskSaveState, config } from "../store";

function hintsFor(c?: AppConfig) {
  // Task bindings, not the legacy hotkeys.* fields, are what actually fire.
  const tasks = c?.capture_tasks ?? [];
  const hotkeyFor = (id: string, mode: "region" | "region-gif") => {
    const task = tasks.find((t) => t.id === id && t.capture_mode === mode) ??
      tasks.find((t) => t.capture_mode === mode && t.hotkey);
    return task?.hotkey || undefined;
  };
  return {
    outputDir: c?.output.directory ?? "",
    screenshotHotkey: hotkeyFor("screenshot-save-clipboard", "region"),
    recordGifHotkey: hotkeyFor("gif-save", "region-gif"),
  };
}

export function createHistoryHints(needed: () => boolean) {
  const defaults = hintsFor();
  const [hints, setHints] = createSignal(defaults);
  let fallback: Promise<ReturnType<typeof hintsFor>> | undefined;

  createEffect(() => {
    const save = captureTaskSaveState().kind;
    if (!configDirty() && save !== "saving" && save !== "error" && config.state !== "errored") {
      // The hub already loads this config. Don't suspend the grid or start
      // another IPC request while its initial read is still in flight.
      fallback = undefined;
      if (needed() && config.state === "ready") setHints(hintsFor(config()));
      return;
    }
    if (!needed()) return;

    // Only the saved bindings are safe to advertise. Never refetch over a
    // draft, and ignore late answers after a save, tab change or disposal.
    let live = true;
    onCleanup(() => { live = false; });
    setHints(defaults);
    fallback ??= api.getConfig().then(hintsFor).catch(() => defaults);
    void fallback.then((next) => {
      if (live) setHints(next);
    });
  });
  return hints;
}
