import { createRoot, createSignal } from "solid-js";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { AppConfig } from "../api";
import { setConfigDirty } from "../dirty";
import { config, mutateConfig, refetchConfig, setCaptureTaskSaveState } from "../store";
import { createHistoryHints } from "./historyHints";

const invoke = vi.hoisted(() => vi.fn((): Promise<unknown> => new Promise(() => {})));
vi.mock("../host", () => ({ invoke }));

const saved = (directory: string) => ({
  output: { directory },
  capture_tasks: [
    { id: "region", capture_mode: "region", hotkey: "Ctrl+R" },
    { id: "screenshot-save-clipboard", capture_mode: "region", hotkey: "F8" },
    { id: "other-gif", capture_mode: "region-gif", hotkey: "F9" },
  ],
}) as AppConfig;
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
let dispose: () => void;

function mount(empty = true) {
  const [needed, setNeeded] = createSignal(empty);
  const hints = createRoot((stop) => {
    dispose = stop;
    return createHistoryHints(needed);
  });
  return { hints, setNeeded };
}

beforeEach(async () => {
  setConfigDirty(false);
  setCaptureTaskSaveState({ kind: "idle" });
  invoke.mockResolvedValueOnce(saved("/saved"));
  await refetchConfig();
  expect(config.state).toBe("ready");
  invoke.mockClear();
});

afterEach(() => dispose?.());

describe("History empty-state hints", () => {
  it("uses the hub's settled task bindings without another full config read", () => {
    const { hints, setNeeded } = mount(false);
    setNeeded(true);
    expect(hints()).toEqual({ outputDir: "/saved", screenshotHotkey: "F8", recordGifHotkey: "F9" });
    setNeeded(false);
    setNeeded(true);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("waits for the hub fetch and uses the new saved output path", async () => {
    let finish!: (value: AppConfig) => void;
    invoke.mockReturnValueOnce(new Promise<AppConfig>((resolve) => { finish = resolve; }));
    const pending = refetchConfig();
    const { hints } = mount();
    expect(hints().outputDir).toBe("");
    finish(saved("/new"));
    await pending;
    expect(hints().outputDir).toBe("/new");
    expect(invoke).toHaveBeenCalledOnce();
  });

  it("never fetches hints for a populated grid, or replaces an unsaved draft", async () => {
    const draft = saved("/draft");
    setConfigDirty(true);
    mutateConfig(draft);
    invoke.mockResolvedValueOnce(saved("/disk"));
    const { hints, setNeeded } = mount(false);
    expect(invoke).not.toHaveBeenCalled();
    setNeeded(true);
    await settle();
    expect(hints().outputDir).toBe("/disk");
    expect(invoke).toHaveBeenCalledWith("get_config");
    expect(config()).toBe(draft);
  });

  it("ignores a late fallback when a pending or failed task save is resolved", async () => {
    setCaptureTaskSaveState({ kind: "saving" });
    let finish!: (value: AppConfig) => void;
    invoke.mockReturnValueOnce(new Promise<AppConfig>((resolve) => { finish = resolve; }));
    const { hints } = mount();
    setCaptureTaskSaveState({ kind: "error", message: "offline" });
    expect(invoke).toHaveBeenCalledOnce();
    mutateConfig(saved("/confirmed"));
    setCaptureTaskSaveState({ kind: "saved", count: 3 });
    finish(saved("/old"));
    await settle();
    expect(hints().outputDir).toBe("/confirmed");
  });

  it("coalesces repeated empty refreshes and ignores a fallback after disposal", async () => {
    setConfigDirty(true);
    let finish!: (value: AppConfig) => void;
    invoke.mockReturnValueOnce(new Promise<AppConfig>((resolve) => { finish = resolve; }));
    const { hints, setNeeded } = mount();
    setNeeded(false);
    setNeeded(true);
    expect(invoke).toHaveBeenCalledOnce();
    dispose();
    finish(saved("/too-late"));
    await settle();
    expect(hints().outputDir).toBe("");
  });

  it("does not substitute a different task for a named task with no binding", () => {
    const unbound = saved("/new");
    unbound.capture_tasks[1].hotkey = "";
    mutateConfig(unbound);
    const { hints } = mount();
    expect(hints().screenshotHotkey).toBe("your screenshot key");
    expect(invoke).not.toHaveBeenCalled();
  });

  it("keeps safe defaults when both saved reads fail", async () => {
    invoke.mockRejectedValueOnce(new Error("load")).mockRejectedValueOnce(new Error("retry"));
    await refetchConfig();
    const { hints } = mount();
    await settle();
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(hints()).toEqual({
      outputDir: "", screenshotHotkey: "your screenshot key", recordGifHotkey: "Ctrl+Shift+G",
    });
  });
});
