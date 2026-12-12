import { batch, createEffect, createMemo, createSignal, on, onCleanup } from "solid-js";
import { api, type HistoryEntry } from "./api";
import { listen } from "./host";

export type CaptureHistory = ReturnType<typeof createCaptureHistory>;

// The status bar and the grid read the same snapshot. Listing the directory
// twice would also keep up to 1,000 duplicate entries in the hidden hub.
export function createCaptureHistory(isOpen: () => boolean, report: (message: string) => void) {
  const open = createMemo(isOpen);
  const [entries, setEntries] = createSignal<HistoryEntry[]>();
  const [latest, setLatest] = createSignal<Pick<HistoryEntry, "path" | "filename">>();
  const [loading, setLoading] = createSignal(false);
  const [failed, setFailed] = createSignal(false);
  let disposed = false;
  let revision = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;

  const refetch = async () => {
    if (disposed) return;
    clearTimeout(timer);
    timer = undefined;
    const id = ++revision;
    setLoading(true);
    let rows: HistoryEntry[] | undefined;
    try {
      rows = await api.listCaptures();
    } catch (error) {
      if (id !== revision) return;
      report("could not load captures: " + error);
    }
    // A newer refresh (including a delete) takes precedence over late replies.
    if (id !== revision) return;
    batch(() => {
      const first = rows?.[0];
      setLatest(first && { path: first.path, filename: first.filename });
      setFailed(!rows);
      setEntries(open() ? rows : undefined);
      setLoading(false);
    });
  };
  void refetch();

  // Keep just the newest entry on other tabs. Revisit the filesystem
  // when returning; captures may also change outside the app.
  createEffect(on(open, (visible) => {
    if (visible) void refetch();
    else setEntries(undefined);
  }, { defer: true }));

  // Show the first save immediately, coalescing any burst into one follow-up.
  const unlisten = listen("capscr://capture-saved", () => {
    if (disposed) return;
    if (timer === undefined) {
      void refetch();
      timer = setTimeout(() => { timer = undefined; }, 250);
    } else {
      clearTimeout(timer);
      timer = setTimeout(refetch, 250);
    }
  }).catch((error) => {
    if (!disposed) report("history listener failed: " + error);
  });
  onCleanup(() => {
    disposed = true;
    revision++;
    clearTimeout(timer);
    void unlisten.then((stop) => stop?.());
  });
  return { entries, latest, loading, failed, refetch };
}
