import { onCleanup, onMount } from "solid-js";
import { fileSrc, invoke } from "../host";
import { aspectTarget, modifierTracker } from "./selection";

interface WindowRect {
  id: number;
  handle?: string;
  x: number;
  y: number;
  width: number;
  height: number;
}

interface SelectorContext {
  origin_x: number;
  origin_y: number;
  frame_width: number;
  frame_height: number;
  windows: WindowRect[];
}

const CLICK_THRESHOLD = 5;
const MAGNIFIER_SIZE = 120;
const DRAG_CHANNEL = "capscr-selector-drag";

interface SharedDrag {
  startX: number;
  startY: number;
  endX: number;
  endY: number;
  mouseDown: boolean;
  scaleX: number;
  scaleY: number;
  shiftHeld: boolean;
}

export function Selector() {
  let backdrop!: HTMLImageElement;
  let root!: HTMLDivElement;
  let outline!: HTMLDivElement;
  let sizeLabel!: HTMLDivElement;
  let loupe!: HTMLCanvasElement;
  let colorLabel!: HTMLDivElement;

  let ctxInfo: SelectorContext | null = null;
  const loupePatch = document.createElement("canvas");
  let loupeBusy = false;
  let cursorX = -1;
  let cursorY = -1;
  let startX = 0;
  let startY = 0;
  let endX = 0;
  let endY = 0;
  let mouseDown = false;
  let dragStarted = false;
  let hovered: WindowRect | null = null;
  let zoom = 8;
  let shiftHeld = false;
  let altHeld = false;
  let ctrlHeld = false;
  let finished = false;
  let raf = 0;
  let selectionScaleX = 1;
  let selectionScaleY = 1;
  const dragChannel = new BroadcastChannel(DRAG_CHANNEL);

  const finish = (outcome: Record<string, unknown>) => {
    if (finished) return;
    finished = true;
    invoke("selector_finish", { outcome }).catch(() => {});
  };

  const scale = () => ({
    sx: (ctxInfo?.frame_width ?? window.innerWidth) / window.innerWidth,
    sy: (ctxInfo?.frame_height ?? window.innerHeight) / window.innerHeight,
  });

  const toFrame = (e: MouseEvent) => {
    const { sx, sy } = scale();
    return { x: Math.round(e.clientX * sx), y: Math.round(e.clientY * sy) };
  };

  const toDesktop = (e: MouseEvent) => ({
    x: e.clientX + (ctxInfo?.origin_x ?? 0),
    y: e.clientY + (ctxInfo?.origin_y ?? 0),
  });

  const shareDrag = () => {
    dragChannel.postMessage({
      startX,
      startY,
      endX,
      endY,
      mouseDown,
      scaleX: selectionScaleX,
      scaleY: selectionScaleY,
      shiftHeld,
    } satisfies SharedDrag);
  };

  const snappedEnd = () => {
    if (!shiftHeld) return { ex: endX, ey: endY };
    const dx = endX - startX;
    const dy = endY - startY;
    const width = Math.abs(dx);
    const target = aspectTarget(width, Math.abs(dy));
    if (target === null) return { ex: endX, ey: endY };
    return { ex: endX, ey: startY + Math.sign(dy || 1) * Math.round(width / target) };
  };

  const hasSelection = () => {
    const { ex, ey } = snappedEnd();
    return (
      dragStarted &&
      (Math.abs(ex - startX) > CLICK_THRESHOLD || Math.abs(ey - startY) > CLICK_THRESHOLD)
    );
  };

  const selectionRect = () => {
    const { ex, ey } = snappedEnd();
    return {
      left: Math.min(startX, ex),
      top: Math.min(startY, ey),
      width: Math.abs(ex - startX),
      height: Math.abs(ey - startY),
    };
  };

  const windowAt = (clientX: number, clientY: number) => {
    if (!ctxInfo) return null;
    const vx = clientX + ctxInfo.origin_x;
    const vy = clientY + ctxInfo.origin_y;
    return (
      ctxInfo.windows.find(
        (candidate) =>
          vx >= candidate.x &&
          vx < candidate.x + candidate.width &&
          vy >= candidate.y &&
          vy < candidate.y + candidate.height,
      ) ?? null
    );
  };

  // the frame's pixels stay on the native side, the loupe and the picker ask for the few they show
  const readFrame = (x: number, y: number, width: number, height: number) =>
    invoke<number[]>("selector_pixels", { x, y, width, height });

  const channels = (pixel: number) => [pixel & 0xff, (pixel >> 8) & 0xff, (pixel >> 16) & 0xff];

  const position = (element: HTMLElement, left: number, top: number, width: number, height: number) => {
    element.style.left = `${left}px`;
    element.style.top = `${top}px`;
    element.style.width = `${Math.max(0, width)}px`;
    element.style.height = `${Math.max(0, height)}px`;
  };

  const loadFrame = async () => {
    const path = await invoke<string>("selector_frame");
    await new Promise<void>((resolve, reject) => {
      backdrop.onload = () => resolve();
      backdrop.onerror = () => reject(new Error("selector frame image failed to load"));
      backdrop.src = fileSrc(path);
    });
  };

  const loupeWanted = () => altHeld && cursorX >= 0 && cursorY >= 0;

  // draws the loupe where the pointer is, again for as long as it moved on while its pixels came
  const trackLoupe = async () => {
    if (loupeBusy) return;
    loupeBusy = true;
    try {
      for (let drawn = false; !drawn && loupeWanted(); ) {
        const [x, y, shownZoom] = [cursorX, cursorY, zoom];
        await drawLoupe(x, y);
        drawn = x === cursorX && y === cursorY && shownZoom === zoom;
      }
    } catch (error) {
      console.error("selector loupe failed", error);
    }
    loupeBusy = false;
  };

  const drawLoupe = async (x: number, y: number) => {
    if (!ctxInfo) return;
    const { sx, sy } = scale();
    const sourceWidth = Math.max(1, Math.floor((MAGNIFIER_SIZE * sx) / zoom));
    const sourceHeight = Math.max(1, Math.floor((MAGNIFIER_SIZE * sy) / zoom));
    const sourceX = Math.max(0, Math.min(x - sourceWidth / 2, ctxInfo.frame_width - sourceWidth));
    const sourceY = Math.max(0, Math.min(y - sourceHeight / 2, ctxInfo.frame_height - sourceHeight));
    const patchX = Math.floor(sourceX);
    const patchY = Math.floor(sourceY);
    const patchWidth = Math.min(sourceWidth + 1, ctxInfo.frame_width - patchX);
    const patchHeight = Math.min(sourceHeight + 1, ctxInfo.frame_height - patchY);
    const pixels = await readFrame(patchX, patchY, patchWidth, patchHeight);
    const g = loupe.getContext("2d");
    const patch = loupePatch.getContext("2d");
    if (!g || !patch || !loupeWanted()) return;

    const screenX = x / sx;
    const screenY = y / sy;
    let left = screenX + 30;
    let top = screenY + 30;
    if (left + MAGNIFIER_SIZE > window.innerWidth) left = Math.max(0, screenX - MAGNIFIER_SIZE - 30);
    if (top + MAGNIFIER_SIZE + 19 > window.innerHeight) top = Math.max(0, screenY - MAGNIFIER_SIZE - 49);
    loupe.style.left = `${left}px`;
    loupe.style.top = `${top}px`;
    colorLabel.style.left = `${left}px`;
    colorLabel.style.top = `${top + MAGNIFIER_SIZE + 2}px`;

    const dpr = window.devicePixelRatio || 1;
    const size = Math.round(MAGNIFIER_SIZE * dpr);
    if (loupe.width !== size || loupe.height !== size) {
      loupe.width = size;
      loupe.height = size;
    }
    loupePatch.width = patchWidth;
    loupePatch.height = patchHeight;
    const image = patch.createImageData(patchWidth, patchHeight);
    new Uint32Array(image.data.buffer).set(pixels);
    patch.putImageData(image, 0, 0);
    g.imageSmoothingEnabled = false;
    g.drawImage(
      loupePatch,
      sourceX - patchX,
      sourceY - patchY,
      sourceWidth,
      sourceHeight,
      0,
      0,
      size,
      size,
    );
    g.strokeStyle = "#808080";
    g.lineWidth = dpr;
    g.beginPath();
    g.moveTo(size / 2 - 10 * dpr, size / 2);
    g.lineTo(size / 2 + 10 * dpr, size / 2);
    g.moveTo(size / 2, size / 2 - 10 * dpr);
    g.lineTo(size / 2, size / 2 + 10 * dpr);
    g.stroke();

    const inFrame = x < ctxInfo.frame_width && y < ctxInfo.frame_height;
    const color = channels(inFrame ? pixels[(y - patchY) * patchWidth + x - patchX] : 0);
    colorLabel.textContent = `#${color.map((channel) => channel.toString(16).padStart(2, "0")).join("")}`;
    [loupe, colorLabel].forEach((element) => (element.style.display = "block"));
  };

  const render = () => {
    raf = 0;
    if (!ctxInfo) return;
    if (loupeWanted()) void trackLoupe();
    else [loupe, colorLabel].forEach((element) => (element.style.display = "none"));

    let rect: { left: number; top: number; width: number; height: number } | null = null;
    let label = "";
    if (mouseDown || hasSelection()) {
      const selected = selectionRect();
      rect = {
        left: selected.left - ctxInfo.origin_x,
        top: selected.top - ctxInfo.origin_y,
        width: selected.width,
        height: selected.height,
      };
      label = `${Math.round(selected.width * selectionScaleX)}x${Math.round(selected.height * selectionScaleY)}`;
    } else if (hovered) {
      rect = {
        left: hovered.x - ctxInfo.origin_x,
        top: hovered.y - ctxInfo.origin_y,
        width: hovered.width,
        height: hovered.height,
      };
    }

    if (!rect) {
      [outline, sizeLabel].forEach((element) => {
        element.style.display = "none";
      });
      return;
    }

    const left = Math.max(0, rect.left);
    const top = Math.max(0, rect.top);
    const right = Math.min(window.innerWidth, rect.left + rect.width);
    const bottom = Math.min(window.innerHeight, rect.top + rect.height);
    outline.style.display = "block";
    position(outline, left, top, right - left, bottom - top);

    if (label) {
      sizeLabel.style.display = "block";
      sizeLabel.textContent = label;
      sizeLabel.style.left = `${left + 5}px`;
      sizeLabel.style.top = `${top > 24 ? top - 21 : bottom + 5}px`;
    } else {
      sizeLabel.style.display = "none";
    }
  };

  const schedule = () => {
    if (!raf) raf = requestAnimationFrame(render);
  };

  const commitRegion = () => {
    if (!ctxInfo) return finish({ kind: "cancelled" });
    const rect = selectionRect();
    finish({
      kind: "region",
      x: Math.round(rect.left),
      y: Math.round(rect.top),
      width: Math.max(1, Math.round(rect.width)),
      height: Math.max(1, Math.round(rect.height)),
    });
  };

  const onMouseMove = (e: MouseEvent) => {
    const point = toFrame(e);
    cursorX = point.x;
    cursorY = point.y;
    if (mouseDown) {
      const desktop = toDesktop(e);
      endX = desktop.x;
      endY = desktop.y;
      shareDrag();
    } else if (!hasSelection()) {
      const nextHovered = windowAt(e.clientX, e.clientY);
      if (nextHovered === hovered && !altHeld) return;
      hovered = nextHovered;
    }
    schedule();
  };

  const onMouseLeave = () => {
    cursorX = -1;
    cursorY = -1;
    if (!mouseDown && !hasSelection()) hovered = null;
    schedule();
  };

  const onMouseDown = async (e: MouseEvent) => {
    if (e.button !== 0) return;
    const point = toFrame(e);
    if (altHeld) {
      try {
        const [pixel] = await readFrame(point.x, point.y, 1, 1);
        const [r, g, b] = channels(pixel);
        finish({ kind: "color", r, g, b });
      } catch (error) {
        console.error("selector color pick failed", error);
      }
      return;
    }
    const desktop = toDesktop(e);
    const { sx, sy } = scale();
    selectionScaleX = sx;
    selectionScaleY = sy;
    startX = desktop.x;
    startY = desktop.y;
    endX = desktop.x;
    endY = desktop.y;
    mouseDown = true;
    dragStarted = true;
    shareDrag();
    schedule();
  };

  const onMouseUp = (e: MouseEvent) => {
    if (e.button !== 0 || !mouseDown) return;
    const desktop = toDesktop(e);
    endX = desktop.x;
    endY = desktop.y;
    mouseDown = false;
    shareDrag();
    if (Math.abs(endX - startX) <= CLICK_THRESHOLD && Math.abs(endY - startY) <= CLICK_THRESHOLD) {
      const target = windowAt(e.clientX, e.clientY);
      finish(
        target
          ? {
              kind: "window",
              id: target.id,
              handle: target.handle ?? null,
              x: target.x,
              y: target.y,
            }
          : { kind: "full_screen" },
      );
    } else if (!ctrlHeld) {
      commitRegion();
    } else {
      schedule();
    }
  };

  let heldAfter = modifierTracker();
  const readModifiers = (e: KeyboardEvent) => {
    ({ shift: shiftHeld, alt: altHeld, ctrl: ctrlHeld } = heldAfter(e));
  };

  // wayland sends no key releases to a window that loses the keyboard. the engine reports the
  // loss to the focused element alone, so the root takes the focus back to hear of the next one
  const onBlur = () => {
    heldAfter = modifierTracker();
    shiftHeld = altHeld = ctrlHeld = false;
    root.focus();
    schedule();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    readModifiers(e);
    if (e.key === "Escape") return finish({ kind: "cancelled" });
    if (e.key === "Enter" || e.key === " ") {
      return hasSelection() ? commitRegion() : finish({ kind: "full_screen" });
    }
    const arrows: Record<string, [number, number]> = {
      ArrowLeft: [-1, 0],
      ArrowRight: [1, 0],
      ArrowUp: [0, -1],
      ArrowDown: [0, 1],
    };
    const delta = arrows[e.key];
    if (!delta) return schedule();
    e.preventDefault();
    const [dx, dy] = delta;
    if (e.ctrlKey && e.shiftKey && dragStarted) {
      startX += dx;
      startY += dy;
    } else if (e.ctrlKey && dragStarted) {
      startX += dx;
      startY += dy;
      endX += dx;
      endY += dy;
    } else if (e.shiftKey) {
      if (!dragStarted) {
        const { sx, sy } = scale();
        startX = cursorX / sx + (ctxInfo?.origin_x ?? 0);
        startY = cursorY / sy + (ctxInfo?.origin_y ?? 0);
        endX = startX;
        endY = startY;
        dragStarted = true;
      }
      endX += dx;
      endY += dy;
    } else {
      cursorX += dx;
      cursorY += dy;
    }
    if (dragStarted) shareDrag();
    schedule();
  };

  const onKeyUp = (e: KeyboardEvent) => {
    readModifiers(e);
    schedule();
  };

  const onWheel = (e: WheelEvent) => {
    e.preventDefault();
    zoom = e.deltaY < 0 ? Math.min(zoom + 1, 30) : Math.max(zoom - 1, 2);
    schedule();
  };

  const onContextMenu = (e: MouseEvent) => {
    e.preventDefault();
    finish({ kind: "cancelled" });
  };

  onMount(async () => {
    document.body.style.cursor = "crosshair";
    dragChannel.onmessage = (event: MessageEvent<SharedDrag>) => {
      const next = event.data;
      if (![next.startX, next.startY, next.endX, next.endY].every(Number.isFinite)) return;
      startX = next.startX;
      startY = next.startY;
      endX = next.endX;
      endY = next.endY;
      mouseDown = next.mouseDown;
      selectionScaleX = next.scaleX;
      selectionScaleY = next.scaleY;
      shiftHeld = next.shiftHeld;
      dragStarted = true;
      schedule();
    };
    try {
      ctxInfo = await invoke<SelectorContext>("selector_context");
      await loadFrame();
      render();
      await invoke("selector_ready");
    } catch (error) {
      console.error("selector boot failed", error);
      finish({ kind: "cancelled" });
      return;
    }
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("resize", schedule);
    root.focus();
    schedule();
  });

  onCleanup(() => {
    document.body.style.cursor = "";
    window.removeEventListener("keydown", onKeyDown);
    window.removeEventListener("keyup", onKeyUp);
    window.removeEventListener("resize", schedule);
    dragChannel.close();
    if (raf) cancelAnimationFrame(raf);
  });

  return (
    <div
      ref={root}
      class="selector"
      tabIndex={-1}
      onBlur={onBlur}
      onMouseMove={onMouseMove}
      onMouseLeave={onMouseLeave}
      onMouseDown={onMouseDown}
      onMouseUp={onMouseUp}
      onWheel={onWheel}
      onContextMenu={onContextMenu}
    >
      <img ref={backdrop} class="selector-backdrop" alt="" draggable={false} />
      <div ref={outline} class="selector-outline" />
      <div ref={sizeLabel} class="selector-label" />
      <canvas ref={loupe} class="selector-loupe" />
      <div ref={colorLabel} class="selector-color" />
    </div>
  );
}
