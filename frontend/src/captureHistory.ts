import { batch, createEffect, createMemo, createSignal, on, onCleanup } from "solid-js";
import { api, type HistoryEntry } from "./api";
import { listen } from "./host";

export type CaptureHistory = ReturnType<typeof createCaptureHistory>;

// A save or a delete brings a fresh snapshot, not fresh files for every slot. Solid's
// <For> uses object identity, so preserve unchanged local image tiles. Videos
// and upload actions have independent state; always take their latest rows.
function reuseLocalImages(previous: HistoryEntry[] | undefined, next: HistoryEntry[]) {
  if (!previous?.length || !next.length) return next;
  const byPath = new Map<string, HistoryEntry>();
  for (const row of previous) {
    if (!row.is_mp4 && !row.uploads?.length) byPath.set(row.path, row);
  }
  return next.map((row) => {
    const old = byPath.get(row.path);
    if (!old || row.is_mp4 || row.uploads?.length) return row;
    return old.filename === row.filename && old.size_bytes === row.size_bytes &&
      old.modified_unix === row.modified_unix && old.has_hdr === row.has_hdr &&
      old.is_gif === row.is_gif ? old : row;
  });
}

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

  const refresh = async (keepTiles: boolean) => {
    if (disposed) return;
    clearTimeout(timer);
    timer = undefined;
    const id = ++revision;
    setLoading(true);
    let rows: HistoryEntry[] | undefined;
    let newest: Pick<HistoryEntry, "path" | "filename"> | undefined;
    let error = false;
    try {
      if (open()) {
        rows = await api.listCaptures();
        const first = rows[0];
        newest = first && { path: first.path, filename: first.filename };
      } else {
        newest = (await api.latestCapture()) ?? undefined;
      }
    } catch (reason) {
      if (id !== revision) return;
      error = true;
      report("could not load captures: " + reason);
    }
    // A newer refresh (including a delete) takes precedence over late replies.
    if (id !== revision) return;
    batch(() => {
      setLatest(newest);
      setFailed(error);
      const snapshot = open() ? rows : undefined;
      setEntries((previous) => keepTiles && snapshot ? reuseLocalImages(previous, snapshot) : snapshot);
      setLoading(false);
    });
  };
  // Explicit reload must also retry previously failed thumbnails.
  const refetch = () => refresh(false);
  const catchUp = () => refresh(true);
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
      void catchUp();
      timer = setTimeout(() => { timer = undefined; }, 250);
    } else {
      clearTimeout(timer);
      timer = setTimeout(catchUp, 250);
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
  const revealLatest = async () => {
    const current = latest();
    if (!disposed && current) await api.openInExplorer(current.path);
  };
  return { entries, latest, loading, failed, refetch, catchUp, revealLatest };
}
