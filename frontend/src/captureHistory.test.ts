import { createRoot, createSignal } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HistoryEntry } from "./api";
import { createCaptureHistory } from "./captureHistory";

const { list, listen } = vi.hoisted(() => ({ list: vi.fn(), listen: vi.fn() }));
vi.mock("./api", () => ({ api: { listCaptures: list } }));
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
    saved();
    await settle();
    expect(entries()).toBeUndefined();
    expect(latest()).toEqual(files("c")[0]);
    setOpen(true);
    await settle();
    expect(entries()).toEqual(files("c", "a", "b"));
    expect(list).toHaveBeenCalledTimes(3);
    list.mockResolvedValue([]);
    refetch();
    await settle();
    expect(entries()).toEqual([]);
    expect(latest()).toBeUndefined();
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
