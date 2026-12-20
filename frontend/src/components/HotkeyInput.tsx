import { createSignal, For, onCleanup, Show } from "solid-js";
import { listen } from "../host";
import { X } from "../icons";
import {
  splitHotkey,
  eventToHotkey,
  META_LABEL,
} from "../keys";
import { api } from "../api";
import { createHotkeyCaptureCoordinator, type HotkeyCaptureAttempt } from "./hotkeyCaptureSession";

interface Props {
  value: string;
  onChange: (next: string) => void;
  disabled?: boolean;
}

interface CapturedPayload {
  vk: number;
  mods: number;
  hotkey: string;
}

const beginCapture = createHotkeyCaptureCoordinator<CapturedPayload>({
  subscribe: (receive) => listen<CapturedPayload>("capscr://hotkey-captured", (event) => receive(event.payload)),
  arm: api.startHotkeyCapture,
  disarm: api.cancelHotkeyCapture,
});

const RISKY_BARE_OK = new Set([
  "F1","F2","F3","F4","F5","F6","F7","F8","F9","F10","F11","F12",
  "F13","F14","F15","F16","F17","F18","F19","F20","F21","F22","F23","F24",
  "Mouse4","Mouse5",
  "Pause","PrintScreen","ScrollLock",
  "Numpad0","Numpad1","Numpad2","Numpad3","Numpad4",
  "Numpad5","Numpad6","Numpad7","Numpad8","Numpad9",
  "NumpadAdd","NumpadSubtract","NumpadMultiply","NumpadDivide","NumpadDecimal","NumpadEnter",
]);

/**
 * Click → arms the backend LL hook to capture the next non-modifier
 * keydown → records the exact vk Windows delivers (so NumLock state,
 * FN-modified laptop keys, and unusual layouts all bind correctly).
 * On linux the backend has no hook to arm and the browser-side keydown
 * capture below records the chord instead. Esc cancels. Backspace clears.
 */
export function HotkeyInput(props: Props) {
  const [capturing, setCapturing] = createSignal(false);
  const [warning, setWarning] = createSignal<string | null>(null);

  let session: HotkeyCaptureAttempt<CapturedPayload> | null = null;
  let disposed = false;
  let escHandler: ((e: KeyboardEvent) => void) | null = null;
  let mousedownHandler: ((e: MouseEvent) => void) | null = null;

  const stop = () => session?.stop();

  const stopped = () => {
    session = null;
    if (escHandler) {
      window.removeEventListener("keydown", escHandler, true);
      escHandler = null;
    }
    if (mousedownHandler) {
      window.removeEventListener("mousedown", mousedownHandler, true);
      mousedownHandler = null;
    }
    setCapturing(false);
  };

  const accept = (payload: CapturedPayload, attempt: HotkeyCaptureAttempt<CapturedPayload>) => {
    const stripped = payload.hotkey.split("+").pop() ?? payload.hotkey;
    if (payload.mods === 0 && !RISKY_BARE_OK.has(stripped)) {
      setWarning(
        `${payload.hotkey} would steal that key from every app — add a modifier (Ctrl / Alt / Shift / ${META_LABEL}).`,
      );
      attempt.rearm();
      return;
    }
    attempt.stop();
    props.onChange(payload.hotkey);
  };

  const begin = () => {
    if (capturing() || props.disabled || disposed) return;
    setWarning(null);
    // Reserve the control synchronously, including while the listener and
    // native arm request are still pending.
    setCapturing(true);
    const attempt = beginCapture({
      receive: accept,
      failed: (error) => setWarning(String(error)),
      stopped,
    });
    session = attempt;

    // The browser fallback shares the same ownership as the native event.
    // Escape can cancel setup; other keys only consume events once armed.
    escHandler = (e: KeyboardEvent) => {
      const bare = !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey;
      if (e.code === "Escape" && bare) {
        e.preventDefault();
        e.stopPropagation();
        stop();
      } else if (e.code === "Backspace" && bare) {
        e.preventDefault();
        e.stopPropagation();
        stop();
        props.onChange("");
      } else {
        const parsed = eventToHotkey(e);
        if (parsed && attempt.receive({
          vk: 0,
          mods: parsed.modifiers.length,
          hotkey: parsed.combined,
        })) {
          e.preventDefault();
          e.stopPropagation();
        }
      }
    };
    window.addEventListener("keydown", escHandler, true);

    mousedownHandler = (e: MouseEvent) => {
      // 3 is back (Mouse4), 4 is forward (Mouse5).
      if (e.button !== 3 && e.button !== 4) return;
      const modifiers: string[] = [];
      if (e.ctrlKey) modifiers.push("Ctrl");
      if (e.altKey) modifiers.push("Alt");
      if (e.shiftKey) modifiers.push("Shift");
      if (e.metaKey) modifiers.push("Win");
      const btnName = e.button === 3 ? "Mouse4" : "Mouse5";
      const combined = [...modifiers, btnName].join("+");
      if (attempt.receive({
        vk: e.button === 3 ? 0x05 : 0x06,
        mods: modifiers.length,
        hotkey: combined,
      })) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    window.addEventListener("mousedown", mousedownHandler, true);
  };

  onCleanup(() => {
    disposed = true;
    stop();
  });

  const clear = (e: MouseEvent) => {
    e.stopPropagation();
    stop();
    props.onChange("");
    setWarning(null);
  };

  return (
    <div>
      <div
        class="hk"
        classList={{ "is-capturing": capturing() }}
        data-disabled={props.disabled ? "true" : undefined}
      >
        <div
          class="hk-display"
          onClick={begin}
          role="button"
          aria-disabled={props.disabled}
          aria-label={
            capturing()
              ? "press a key combination"
              : props.value
                ? `change hotkey, current binding ${props.value}`
                : "bind hotkey"
          }
          tabIndex={props.disabled ? -1 : 0}
          onKeyDown={(e) => {
            if (!capturing() && !props.disabled && (e.key === "Enter" || e.key === " ")) {
              e.preventDefault();
              begin();
            }
          }}
        >
          <Show
            when={capturing()}
            fallback={
              <Show
                when={props.value}
                fallback={<span class="ph">click to bind…</span>}
              >
                <For each={splitHotkey(props.value)}>
                  {(p, i) => (
                    <>
                      {i() > 0 && <span class="hk-sep">+</span>}
                      <span class="hk-chip">{p}</span>
                    </>
                  )}
                </For>
              </Show>
            }
          >
            <span>press a key… (esc to cancel)</span>
          </Show>
        </div>
        <Show when={props.value && !capturing() && !props.disabled}>
          <button
            type="button"
            class="hk-clear"
            aria-label="Clear hotkey"
            onClick={clear}
          >
            <X size={12} stroke-width={1.5} />
          </button>
        </Show>
      </div>
      <Show when={warning()}>
        <div class="hk-warning">{warning()}</div>
      </Show>
    </div>
  );
}
