import { describe, expect, it, vi } from "vitest";
import { createThumbnailQueue } from "./thumbnailQueue";

function fixture() {
  const pending = new Map<string, ReturnType<typeof Promise.withResolvers<string>>>();
  const load = vi.fn((path: string) => {
    const result = Promise.withResolvers<string>();
    pending.set(path, result);
    return result.promise;
  });
  const publish = vi.fn();
  const request = createThumbnailQueue(load);
  const add = (path: string) => request(path, publish);
  return { add, load, publish, pending };
}

describe("virtual history thumbnails", () => {
  it("only starts work for surviving tiles as decoder capacity becomes available", async () => {
    const { add, load, publish, pending } = fixture();
    const first = Array.from({ length: 28 }, (_, i) => add(String(i)));
    expect(load).toHaveBeenCalledTimes(4);
    for (const cancel of first) cancel();
    for (let i = 28; i < 999; i++) add(String(i))();
    add("999");
    expect(load).toHaveBeenCalledTimes(4);
    pending.get("2")!.resolve("obsolete.jpg");
    await Promise.resolve();
    expect(load).toHaveBeenCalledTimes(5);
    expect(load).toHaveBeenLastCalledWith("999");
    expect(publish).not.toHaveBeenCalled();
    pending.get("999")!.resolve("last.jpg");
    await Promise.resolve();
    expect(publish).toHaveBeenCalledExactlyOnceWith("last.jpg");
  });

  it("advances past failures in order and suppresses disposed errors", async () => {
    const { add, load, publish, pending } = fixture();
    const stop = add("old");
    for (const name of ["bad", "b", "c", "d", "e"]) add(name);
    stop();
    pending.get("old")!.reject(new Error("deleted"));
    await Promise.resolve();
    expect(load).toHaveBeenLastCalledWith("d");
    expect(publish).not.toHaveBeenCalled();
    pending.get("bad")!.reject(new Error("invalid image"));
    await Promise.resolve();
    expect(load).toHaveBeenLastCalledWith("e");
    expect(publish).toHaveBeenCalledExactlyOnceWith(undefined);
  });

  it("cancels the old subscription, not a remounted tile with the same path", async () => {
    const { add, load, publish, pending } = fixture();
    for (const name of ["a", "b", "c", "d"]) add(name);
    const stop = add("again");
    add("again");
    stop();
    stop();
    pending.get("a")!.resolve("a.jpg");
    pending.get("b")!.resolve("b.jpg");
    await Promise.resolve();
    expect(load).toHaveBeenCalledTimes(5);
    pending.get("again")!.resolve("again.jpg");
    await Promise.resolve();
    expect(publish.mock.calls).toEqual([["a.jpg"], ["b.jpg"], ["again.jpg"]]);
  });
});
