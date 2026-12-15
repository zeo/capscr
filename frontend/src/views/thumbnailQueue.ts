// There are two native thumbnail decoders. Feed them one extra pair so a
// fast scroll can't enqueue the rest of the library behind the IPC boundary.
const IN_FLIGHT = 4;
type Publish = (src: string | undefined) => void;
type Request = { path: string; publish?: Publish };

export function createThumbnailQueue(load: (path: string) => Promise<string>) {
  const waiting = new Set<Request>();
  let active = 0;

  async function run(request: Request) {
    active++;
    let src: string | undefined;
    try {
      src = await load(request.path);
    } catch {
      // The grid renders its usual placeholder on failure.
    } finally {
      active--;
      drain();
    }
    request.publish?.(src);
  }

  function drain() {
    for (const request of waiting) {
      if (active >= IN_FLIGHT) break;
      waiting.delete(request);
      void run(request);
    }
  }

  return (path: string, publish: Publish) => {
    const request: Request = { path, publish };
    waiting.add(request);
    drain();
    return () => {
      // Already-running native jobs cannot be cancelled. Release the tile
      // callback immediately and never publish an obsolete result.
      waiting.delete(request);
      request.publish = undefined;
    };
  };
}
