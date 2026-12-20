import type { BarState } from "./recbarState";

type KeyPress = Pick<KeyboardEvent,
  "key" | "defaultPrevented" | "isComposing" | "altKey" | "ctrlKey" | "metaKey" | "shiftKey"
>;

export function recordingBarShortcut(
  mode: BarState["mode"],
  event: KeyPress,
  focusedControl?: string,
): "record" | "cancel" | "toggle-pause" | undefined {
  if (
    event.defaultPrevented || event.isComposing ||
    event.altKey || event.ctrlKey || event.metaKey || event.shiftKey
  ) return;

  // Escape cancels an armed selection, except when the size picker owns it.
  if (mode === "armed" && event.key === "Escape" && focusedControl !== "select") return "cancel";
  // Let focused controls handle their own Enter and Space.
  if (focusedControl) return;
  if (mode === "armed" && event.key === "Enter") return "record";
  if ((mode === "recording" || mode === "paused") && event.key === " ") return "toggle-pause";
}
