import { beforeEach, describe, expect, it, vi } from "vitest";
import { watchBarState, type BarState } from "./recbarState";

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock("../host", () => ({ invoke, listen }));
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const armed: BarState = { mode: "armed", active_ms: 0, width: 800, height: 600 };

describe("cold recording bar", () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it("does not fetch or update a bar disposed before the listener is ready", async () => {
    const off = vi.fn();
    const apply = vi.fn();
    listen.mockResolvedValueOnce(off);
    const stop = watchBarState(apply);
    stop();
    listen.mock.calls[0][1]({ payload: armed });
    await settle();
    expect(invoke).not.toHaveBeenCalled();
    expect(apply).not.toHaveBeenCalled();
    expect(off).toHaveBeenCalledOnce();
  });

  it("reads the current frame after subscribing and ignores a stale reply", async () => {
    const off = vi.fn();
    const apply = vi.fn();
    let ready!: () => void;
    let reply!: (state: BarState) => void;
    listen.mockReturnValueOnce(new Promise((resolve) => { ready = () => resolve(off); }));
    invoke.mockReturnValueOnce(new Promise((resolve) => { reply = resolve; }));
    const stop = watchBarState(apply);
    expect(invoke).not.toHaveBeenCalled();
    ready();
    await settle();
    expect(invoke).toHaveBeenCalledWith("recbar_status");
    const recording = { ...armed, mode: "recording" };
    listen.mock.calls[0][1]({ payload: recording });
    reply(armed);
    await settle();
    expect(apply).toHaveBeenCalledExactlyOnceWith(recording);
    stop();
    await settle();
    expect(off).toHaveBeenCalledOnce();
  });

  it("recovers an arm that happened before the bar loaded", async () => {
    const apply = vi.fn();
    listen.mockResolvedValueOnce(vi.fn());
    invoke.mockResolvedValueOnce(armed);
    const stop = watchBarState(apply);
    await settle();
    expect(apply).toHaveBeenCalledExactlyOnceWith(armed);
    stop();
  });
});
