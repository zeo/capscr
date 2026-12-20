import type { HistoryEntry } from "../api";

export type FilterKind = "all" | "images" | "gifs" | "videos" | "hdr";

export function createHistoryFilter() {
  let previous: {
    list: HistoryEntry[];
    needle: string;
    kind: FilterKind;
    rows: HistoryEntry[];
  } | undefined;

  return (list: HistoryEntry[], query: string, kind: FilterKind): HistoryEntry[] => {
    const needle = query.trim().toLowerCase();
    const last = previous?.list === list && previous.kind === kind ? previous : undefined;
    if (last?.needle === needle) return last.rows;

    // A longer substring can only narrow the last result, not introduce
    // new matches. A new snapshot, kind, or broader query starts over.
    const source = last?.needle && needle.includes(last.needle) ? last.rows : list;
    const rows = kind === "all" && !needle ? list : source.filter((entry) => {
      if (kind === "gifs" && !entry.is_gif) return false;
      if (kind === "videos" && !entry.is_mp4) return false;
      if (kind === "images" && (entry.is_gif || entry.is_mp4)) return false;
      if (kind === "hdr" && !entry.has_hdr) return false;
      return !needle || entry.filename.toLowerCase().includes(needle);
    });
    previous = { list, needle, kind, rows };
    return rows;
  };
}
