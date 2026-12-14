import { invoke, listen } from "../host";

export type BarState = {
  mode: "idle" | "armed" | "recording" | "paused";
  active_ms: number;
  width: number;
  height: number;
};

// a cold bar can mount in the middle of arming, moving or starting.
// subscribe before reading, and never overwrite a newer push with a late reply
export function watchBarState(apply: (state: BarState) => void) {
  let disposed = false;
  let revision = 0;
  const unlisten = listen<BarState>("recbar://state", (event) => {
    revision++;
    if (!disposed) apply(event.payload);
  }).catch(() => undefined);
  void unlisten.then(async () => {
    if (disposed) return;
    const id = revision;
    const initial = await invoke<BarState>("recbar_status").catch(() => undefined);
    if (!disposed && initial && id === revision) apply(initial);
  });
  return () => {
    disposed = true;
    void unlisten.then((off) => off?.());
  };
}
