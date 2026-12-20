type RemoveListener = () => void;

type CaptureBridge<T> = {
  subscribe: (receive: (payload: T) => void) => Promise<RemoveListener>;
  arm: () => Promise<void>;
  disarm: () => Promise<void>;
};

export type HotkeyCaptureAttempt<T> = {
  receive: (payload: T) => boolean;
  rearm: () => void;
  stop: () => void;
};

type CaptureHandlers<T> = {
  receive: (payload: T, attempt: HotkeyCaptureAttempt<T>) => void;
  failed: (error: unknown) => void;
  stopped: () => void;
};

// The native picker has one arm flag for the whole hub. A stale arm reply
// must be followed by its disarm before another picker can arm.
export function createHotkeyCaptureCoordinator<T>(bridge: CaptureBridge<T>) {
  let owner: HotkeyCaptureAttempt<T> | undefined;
  let nativeQueue = Promise.resolve();

  const enqueue = (work: () => Promise<void>) => {
    const pending = nativeQueue.then(work);
    nativeQueue = pending.catch(() => {});
    return pending;
  };

  return (handlers: CaptureHandlers<T>): HotkeyCaptureAttempt<T> => {
    owner?.stop();
    let stopped = false;
    let armStarted = false;
    let armQueued = false;
    let unsubscribe: RemoveListener | undefined;

    const fail = (error: unknown) => {
      if (stopped) return;
      handlers.failed(error);
      attempt.stop();
    };

    const attempt: HotkeyCaptureAttempt<T> = {
      receive(payload) {
        if (stopped || owner !== attempt || !armStarted) return false;
        handlers.receive(payload, attempt);
        return true;
      },
      rearm() {
        if (stopped || owner !== attempt || armQueued) return;
        armQueued = true;
        void enqueue(async () => {
          armQueued = false;
          if (stopped || owner !== attempt) return;
          armStarted = true;
          await bridge.arm();
        }).catch(fail);
      },
      stop() {
        if (stopped) return;
        stopped = true;
        if (owner === attempt) owner = undefined;
        try {
          unsubscribe?.();
        } finally {
          unsubscribe = undefined;
          // Set when the request starts, not just when it replies: a
          // canceled request might arm the hook before its promise settles.
          if (armStarted) void enqueue(bridge.disarm).catch(() => {});
          handlers.stopped();
        }
      },
    };
    owner = attempt;

    void (async () => {
      try {
        const remove = await bridge.subscribe((payload) => { attempt.receive(payload); });
        if (stopped) remove();
        else {
          unsubscribe = remove;
          attempt.rearm();
        }
      } catch (error) {
        fail(error);
      }
    })();
    return attempt;
  };
}
