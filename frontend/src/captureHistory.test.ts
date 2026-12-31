import { createRoot, createSignal } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HistoryEntry } from "./api";
import { createCaptureHistory } from "./captureHistory";

const { list, latestOnly, reveal, listen } = vi.hoisted(() => ({
  list: vi.fn(), latestOnly: vi.fn(), reveal: vi.fn(), listen: vi.fn(),
}));
vi.mock("./api", () => ({
  api: { listCaptures: list, latestCapture: latestOnly, openInExplorer: reveal },
}));
vi.mock("./host", () => ({ listen }));

const files = (...names: string[]) => names.map((filename) => ({ filename, path: "/fixture/" + filename }) as HistoryEntry);
const settle = () => vi.advanceTimersByTimeAsync(0);
const stop = vi.fn();
const report = vi.fn();
let dispose: () => void;
let saved: () => void;

function mount() {
  const [open, setOpen] = createSignal(true);
  const history = createRoot((cleanup) => {
    dispose = cleanup;
    return createCaptureHistory(open, report);
  });
  return { ...history, setOpen };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  listen.mockImplementation(async (_event: string, handler: () => void) => {
    saved = handler;
    return stop;
  });
  list.mockResolvedValue(files("a", "b"));
});

afterEach(() => {
  dispose();
  vi.useRealTimers();
});

describe("hub capture history", () => {
  it("uses one list, keeps only the newest row off-tab and scans again on return", async () => {
    const { entries, latest, refetch, setOpen } = mount();
    await settle();
    expect(list).toHaveBeenCalledTimes(1);
    expect(entries()).toEqual(files("a", "b"));
    setOpen(false);
    expect(entries()).toBeUndefined();
    expect(latest()).toEqual(files("a")[0]);
    list.mockResolvedValue(files("c", "a", "b"));
    latestOnly.mockResolvedValue(files("c")[0]);
    saved();
    await settle();
    expect(entries()).toBeUndefined();
    expect(latest()).toEqual(files("c")[0]);
    setOpen(true);
    await settle();
    expect(entries()).toEqual(files("c", "a", "b"));
    expect(list).toHaveBeenCalledTimes(2);
    expect(latestOnly).toHaveBeenCalledOnce();
    list.mockResolvedValue([]);
    refetch();
    await settle();
    expect(entries()).toEqual([]);
    expect(latest()).toBeUndefined();
  });

  it("keeps off-tab bursts compact, and stale footer replies cannot overwrite a reopened grid", async () => {
    const { entries, latest, setOpen, loading } = mount();
    await settle();
    setOpen(false);
    latestOnly.mockResolvedValueOnce(files("b")[0]);
    saved();
    saved();
    saved();
    await settle();
    expect(latest()).toEqual(files("b")[0]);
    expect(entries()).toBeUndefined();
    expect(latestOnly).toHaveBeenCalledOnce();
    let finish!: (row: HistoryEntry) => void;
    latestOnly.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    await vi.advanceTimersByTimeAsync(250);
    expect(latestOnly).toHaveBeenCalledTimes(2);
    expect(list).toHaveBeenCalledOnce();
    expect(loading()).toBe(true);
    list.mockResolvedValue(files("new", "b", "a"));
    setOpen(true);
    await settle();
    finish(files("stale")[0]);
    await settle();
    expect(entries()).toEqual(files("new", "b", "a"));
    expect(latest()).toEqual(files("new")[0]);
    expect(loading()).toBe(false);
  });

  it("reveals the winning path, not a stale same-name result, and ignores a cleared footer", async () => {
    const { latest, setOpen, refetch, revealLatest } = mount();
    await settle();
    setOpen(false);
    let finish!: (row: HistoryEntry) => void;
    latestOnly.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    const pending = refetch();
    const current = { filename: "same.jpg", path: "/current/same.jpg" };
    latestOnly.mockResolvedValueOnce(current);
    await refetch();
    finish(files("same.jpg")[0]);
    await pending;
    expect(latest()).toEqual(current);
    await revealLatest();
    expect(reveal).toHaveBeenCalledWith(current.path);
    latestOnly.mockResolvedValueOnce(null);
    await refetch();
    await revealLatest();
    expect(reveal).toHaveBeenCalledOnce();
  });

  it("distinguishes an empty folder from failure off-tab, then refreshes on return", async () => {
    const { latest, setOpen, failed, refetch } = mount();
    await settle();
    setOpen(false);
    latestOnly.mockResolvedValueOnce(null);
    await refetch();
    expect(latest()).toBeUndefined();
    expect(failed()).toBe(false);
    latestOnly.mockRejectedValueOnce(new Error("offline"));
    await refetch();
    expect(failed()).toBe(true);
    expect(report).toHaveBeenCalledWith(expect.stringContaining("offline"));
    setOpen(true);
    await settle();
    expect(latest()).toEqual(files("a")[0]);
    expect(failed()).toBe(false);
  });

  it("shows a first save immediately, coalesces bursts and cancels pending work on disposal", async () => {
    const { entries } = mount();
    await settle();
    list.mockResolvedValue(files("c"));
    saved();
    await settle();
    expect(entries()).toEqual(files("c"));
    list.mockResolvedValue(files("d"));
    saved();
    saved();
    await vi.advanceTimersByTimeAsync(249);
    expect(list).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(list).toHaveBeenCalledTimes(3);
    expect(entries()).toEqual(files("d"));
    saved();
    saved();
    dispose();
    await vi.advanceTimersByTimeAsync(500);
    expect(stop).toHaveBeenCalledOnce();
    expect(list).toHaveBeenCalledTimes(4);
  });

  it("keeps unchanged image identities across saves and deletes, not manual retries", async () => {
    const images = (...names: string[]) => files(...names).map(row => ({
      ...row, size_bytes: 10, modified_unix: 123, is_gif: false, is_mp4: false, has_hdr: false, uploads: [],
    }));
    const first = images("a", "b", "c");
    list.mockResolvedValueOnce(first);
    const { entries, refetch, catchUp } = mount();
    await settle();
    const next = images("new", "c", "a");
    list.mockResolvedValue(next);
    saved();
    await settle();
    expect(entries()).toEqual(next);
    expect(entries()![1]).toBe(first[2]);
    expect(entries()![2]).toBe(first[0]);
    expect(next[1]).not.toBe(first[2]);
    list.mockResolvedValueOnce(images("new", "a"));
    await catchUp();
    expect(entries()).toHaveLength(2);
    expect(entries()![1]).toBe(first[0]);
    await refetch();
    expect(entries()![1]).toBe(next[1]);
  });

  it("never reuses overwritten, reclassified, uploaded or video rows", async () => {
    const original = files("size", "mtime", "hdr", "gif", "same", "other", "link", "gone", "video");
    const link = { url: "fixture", uploaded_unix: 123, destination: "local", deletable: false };
    original[7].uploads = [link];
    original[8].is_mp4 = true;
    const fresh = original.map(row => ({ ...row }));
    fresh[0].size_bytes = 99;
    fresh[1].modified_unix = 456;
    fresh[2].has_hdr = true;
    fresh[3].is_gif = true;
    fresh[4].path = "/other/same";
    fresh[5].filename = "renamed";
    fresh[6].uploads = [link];
    fresh[7].uploads = [];
    list.mockResolvedValueOnce(original).mockResolvedValue(fresh);
    const { entries } = mount();
    await settle();
    saved();
    saved();
    await vi.advanceTimersByTimeAsync(250);
    fresh.forEach((row, i) => expect(entries()![i]).toBe(row));
  });

  it("does not restore old rows after a delete or on switching away mid-scan", async () => {
    let finish!: (rows: HistoryEntry[]) => void;
    list.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    const { entries, latest, refetch, setOpen } = mount();
    list.mockResolvedValueOnce([]);
    await refetch();
    finish(files("deleted"));
    await settle();
    expect(entries()).toEqual([]);
    expect(latest()).toBeUndefined();

    list.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
    const pending = refetch();
    setOpen(false);
    finish(files("new", "old"));
    await pending;
    expect(entries()).toBeUndefined();
    expect(latest()).toEqual(files("new")[0]);
  });

  it("ignores superseded failures and handles a failed refresh without a stale footer", async () => {
    let fail!: (e: Error) => void;
    list.mockReturnValueOnce(new Promise((_, reject) => { fail = reject; }));
    const { entries, latest, loading, failed, refetch } = mount();
    saved();
    await settle();
    fail(new Error("old"));
    await settle();
    expect(entries()).toEqual(files("a", "b"));
    expect(report).not.toHaveBeenCalled();
    list.mockRejectedValueOnce(new Error("offline"));
    refetch();
    await settle();
    expect(report).toHaveBeenCalledWith(expect.stringContaining("offline"));
    expect(entries()).toBeUndefined();
    expect(latest()).toBeUndefined();
    expect(failed()).toBe(true);
    refetch();
    expect(loading()).toBe(true);
    await settle();
    expect(failed()).toBe(false);
    expect(entries()).toEqual(files("a", "b"));
  });
});
