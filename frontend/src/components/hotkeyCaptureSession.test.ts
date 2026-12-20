import { describe, expect, it, vi } from "vitest";
import { createHotkeyCaptureCoordinator } from "./hotkeyCaptureSession";

const tick = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
const handlers = () => ({ receive: vi.fn(), failed: vi.fn(), stopped: vi.fn() });

describe("hotkey picker ownership", () => {
  it("removes late subscriptions without arming after the picker is stopped", async () => {
    const pending = Promise.withResolvers<() => void>();
    const remove = vi.fn();
    const bridge = {
      subscribe: vi.fn(() => pending.promise),
      arm: vi.fn(async () => {}),
      disarm: vi.fn(async () => {}),
    };
    const h = handlers();
    const attempt = createHotkeyCaptureCoordinator<string>(bridge)(h);
    attempt.stop();
    attempt.stop();
    pending.resolve(remove);
    await tick();
    expect(remove).toHaveBeenCalledOnce();
    expect(bridge.arm).not.toHaveBeenCalled();
    expect(bridge.disarm).not.toHaveBeenCalled();
    expect(h.stopped).toHaveBeenCalledOnce();
  });

  it("serializes the old pending arm, its disarm, and the next arm", async () => {
    const arm = Promise.withResolvers<void>();
    const order: string[] = [];
    const received: ((value: string) => void)[] = [];
    const remove = vi.fn();
    const bridge = {
      subscribe: vi.fn(async (receive: (value: string) => void) => {
        received.push(receive);
        return remove;
      }),
      arm: vi.fn(async () => {
        order.push("arm");
        if (order.length === 1) await arm.promise;
      }),
      disarm: vi.fn(async () => { order.push("disarm"); }),
    };
    const start = createHotkeyCaptureCoordinator(bridge);
    const old = handlers();
    const next = handlers();
    start(old);
    await tick();
    const attempt = start(next);
    await tick();
    expect(order).toEqual(["arm"]);
    expect(old.stopped).toHaveBeenCalledOnce();
    expect(remove).toHaveBeenCalledOnce();
    received[0]("stale");
    received[1]("too early");
    expect(old.receive).not.toHaveBeenCalled();
    expect(next.receive).not.toHaveBeenCalled();
    arm.resolve();
    await tick();
    expect(order).toEqual(["arm", "disarm", "arm"]);
    received[0]("old callback");
    received[1]("Ctrl+F1");
    expect(old.receive).not.toHaveBeenCalled();
    expect(next.receive).toHaveBeenCalledExactlyOnceWith("Ctrl+F1", attempt);
    attempt.stop();
    await tick();
    expect(order).toEqual(["arm", "disarm", "arm", "disarm"]);
    expect(remove).toHaveBeenCalledTimes(2);
  });

  it("doesn't let a queued re-arm resurrect an abandoned picker", async () => {
    const priorArm = Promise.withResolvers<void>();
    const bridge = {
      subscribe: vi.fn(async () => vi.fn()),
      arm: vi.fn(() => priorArm.promise),
      disarm: vi.fn(async () => {}),
    };
    const attempt = createHotkeyCaptureCoordinator<string>(bridge)(handlers());
    await tick();
    attempt.rearm();
    attempt.rearm();
    attempt.stop();
    priorArm.resolve();
    await tick();
    expect(bridge.arm).toHaveBeenCalledOnce();
    expect(bridge.disarm).toHaveBeenCalledOnce();
  });

  it("cleans up an arm that rejects and reports the error only to its owner", async () => {
    const error = new Error("mock arm failed");
    const remove = vi.fn();
    const bridge = {
      subscribe: vi.fn(async () => remove),
      arm: vi.fn(async () => { throw error; }),
      disarm: vi.fn(async () => {}),
    };
    const h = handlers();
    const attempt = createHotkeyCaptureCoordinator<string>(bridge)(h);
    await tick();
    expect(h.failed).toHaveBeenCalledExactlyOnceWith(error);
    expect(h.stopped).toHaveBeenCalledOnce();
    expect(remove).toHaveBeenCalledOnce();
    expect(bridge.disarm).toHaveBeenCalledOnce();
    expect(attempt.receive("late")).toBe(false);
  });
});
