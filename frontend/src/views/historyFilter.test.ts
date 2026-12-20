import { describe, expect, it } from "vitest";
import type { HistoryEntry } from "../api";
import { createHistoryFilter } from "./historyFilter";

function capture(filename: string, fields: Partial<HistoryEntry> = {}): HistoryEntry {
  return {
    path: "/captures/" + filename,
    filename,
    size_bytes: 4096,
    modified_unix: 1735689600000,
    is_gif: false,
    is_mp4: false,
    has_hdr: false,
    uploads: [],
    ...fields,
  };
}

describe("History filename filtering", () => {
  it("keeps unchanged row identity and order as mixed-case searches narrow and broaden", () => {
    const alpha = capture("Σcreen_İris.PNG");
    const beta = capture("RECAP.jpg");
    const gamma = capture("CAPTURE.png");
    const rows = [alpha, beta, gamma];
    const filter = createHistoryFilter();
    expect(filter(rows, "   ", "all")).toBe(rows);
    expect(filter(rows, "CAP", "all")).toEqual([beta, gamma]);
    const narrowed = filter(rows, " CAPT ", "all");
    expect(narrowed).toEqual([gamma]);
    expect(narrowed[0]).toBe(gamma);
    expect(filter(rows, "capt", "all")).toBe(narrowed);
    expect(filter(rows, "xCAPT", "all")).toEqual([]);
    expect(filter(rows, "CAP", "all")).toEqual([beta, gamma]);
    expect(filter(rows, "ι", "all")).toEqual([]);
    expect(filter(rows, " İRIS ", "all")).toEqual([alpha]);
    expect(filter(rows, "", "all")).toBe(rows);
  });

  it("reconsiders the entire list when the capture kind or snapshot changes", () => {
    const video = capture("new shot.mp4", { is_mp4: true });
    const still = capture("neat shot.png", { has_hdr: true });
    const gif = capture("next shot.gif", { is_gif: true });
    const rows = [video, still, gif];
    const filter = createHistoryFilter();
    expect(filter(rows, "ne", "gifs")).toEqual([gif]);
    expect(filter(rows, "shot", "gifs")).toEqual([gif]);
    expect(filter(rows, "neat", "images")).toEqual([still]);
    expect(filter(rows, "shot", "videos")).toEqual([video]);
    expect(filter(rows, "shot", "hdr")).toEqual([still]);

    const replacement = { ...still };
    const newStill = capture("newer shot.png", { has_hdr: true });
    const fresh = [newStill, replacement];
    const result = filter(fresh, "shot.", "hdr");
    expect(result).toEqual(fresh);
    expect(result[1]).toBe(replacement);
    expect(filter([], "shot.", "hdr")).toEqual([]);
  });
});
