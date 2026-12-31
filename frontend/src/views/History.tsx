import {
  createEffect,
  createMemo,
  createSignal,
  For,
  on,
  onCleanup,
  onMount,
  Show,
  untrack,
  type JSX,
} from "solid-js";
import { fileSrc } from "../host";
import {
  Copy,
  CloudOff,
  Link,
  RefreshCw,
  ExternalLink,
  Trash2,
  Edit3,
  UploadCloud,
  Search,
  Scissors,
  X,
  Type,
  Pin,
} from "../icons";
import { api, type HistoryEntry } from "../api";
import type { CaptureHistory } from "../captureHistory";
import { createThumbnailQueue } from "./thumbnailQueue";
import { resizeEditorCanvas } from "./editorCanvas";
import { createHistoryHints } from "./historyHints";
import { createHistoryFilter, type FilterKind } from "./historyFilter";
import { hdrSupported } from "../hdrSupport";
import { TrimModal } from "../components/TrimModal";
import {
  computeColumnCount,
  computeGridWindow,
  createTileDateFormatter,
  DEFAULT_OVERSCAN_ROWS,
  gridWindowEquals,
  thumbBoxFor,
  thumbSize,
  THUMB_WIDTH,
  tileWidthFor,
  TILE_GAP,
  TILE_MIN_WIDTH,
} from "./historyGrid";
import { scrollToTop } from "./scroll";

// the hdr pill only shows where captures can produce hdr files
const FILTER_PILLS = () =>
  (["all", "images", "gifs", "videos", "hdr"] as FilterKind[]).filter(
    (kind) => !(kind === "hdr" && !hdrSupported()),
  );

// grid tiles use a cached backend thumbnail: full-size animated gifs in
// <img> decode to gigabytes across a grid, and files outside the asset
// scope render blank
// gif and mp4 would lose their motion in the editor, and the image crate
// decodes neither avif nor jxl, so these open and copy as plain files
const latestUpload = (e: HistoryEntry) => e.uploads[e.uploads.length - 1];

const fileOnly = (e: HistoryEntry) =>
  e.is_gif || e.is_mp4 || /\.(avif|jxl)$/i.test(e.path);

const requestThumbnail = createThumbnailQueue(api.historyThumbnail);
// jpegs of about 25 KB, for tiles that come back
const THUMB_CACHE_LIMIT = 100;
const thumbCache = new Map<string, Blob>();

function cacheThumb(key: string, value: Blob) {
  if (thumbCache.size >= THUMB_CACHE_LIMIT) {
    const oldest = thumbCache.keys().next().value;
    if (oldest !== undefined) thumbCache.delete(oldest);
  }
  thumbCache.set(key, value);
}

// the engine keeps the pixels of every <img> source for as long as the page lives, so a tile
// has its thumbnail on a canvas, which is freed with the tile
function ThumbImg(props: { path: string; cacheKey: string; box: number }) {
  let canvas!: HTMLCanvasElement;
  onCleanup(() => (canvas.width = 0));

  createEffect(() => {
    const { path, cacheKey: key, box } = props;
    let current = true;
    onCleanup(() => (current = false));
    const show = async (jpeg: Blob) => {
      try {
        const image = await createImageBitmap(jpeg);
        if (current) {
          const { w, h } = thumbSize(image.width, image.height, box);
          resizeEditorCanvas(canvas, w, h);
          canvas.getContext("2d")?.drawImage(image, 0, 0, w, h);
        }
        image.close();
      } catch {
        // the tile stays empty, and a reload asks for its thumbnail again
        thumbCache.delete(key);
      }
    };
    const cached = thumbCache.get(key);
    if (cached) {
      void show(cached);
      return;
    }
    onCleanup(requestThumbnail(path, (hex) => {
      if (!hex) return;
      const jpeg = new Blob([Uint8Array.fromHex(hex)], { type: "image/jpeg" });
      cacheThumb(key, jpeg);
      void show(jpeg);
    }));
  });

  // most thumbnails are 16:9, and a canvas that starts at their size leaves the layout alone
  // when they are drawn
  const start = untrack(() => thumbSize(THUMB_WIDTH, (THUMB_WIDTH * 9) / 16, props.box));
  return <canvas ref={canvas} class="tile-img" width={start.w} height={start.h} aria-hidden="true" />;
}

function ThumbVideo(props: { path: string }) {
  let target!: HTMLVideoElement;
  onCleanup(() => {
    target?.pause();
  });
  return (
    <video
      ref={target}
      class="tile-img"
      src={`${fileSrc(props.path)}#t=0.1`}
      muted
      loop
      playsinline
      preload="metadata"
      aria-hidden="true"
      onMouseEnter={(event) => {
        void event.currentTarget.play().catch(() => {});
      }}
      onMouseLeave={(event) => {
        event.currentTarget.pause();
        if (event.currentTarget.readyState >= HTMLMediaElement.HAVE_METADATA) {
          event.currentTarget.currentTime = 0.1;
        }
      }}
    />
  );
}

function VirtualTileGrid(props: {
  entries: HistoryEntry[];
  layoutTick: number;
  scrollReset: number;
  renderTile: (entry: HistoryEntry, thumbBox: () => number) => JSX.Element;
}) {
  let tilesEl!: HTMLDivElement;
  let gridEl!: HTMLDivElement;
  let scroller: HTMLElement | null = null;

  const [containerWidth, setContainerWidth] = createSignal(0);
  const [viewportHeight, setViewportHeight] = createSignal(0);
  const [scrollTop, setScrollTop] = createSignal(0);
  const [gridOffsetTop, setGridOffsetTop] = createSignal(0);
  const [rowHeight, setRowHeight] = createSignal(0);
  const [pixelRatio, setPixelRatio] = createSignal(window.devicePixelRatio);
  const [hidden, setHidden] = createSignal(document.hidden);

  const measure = () => {
    if (!tilesEl || !gridEl) return;
    setPixelRatio(window.devicePixelRatio);
    const width = tilesEl.clientWidth;
    if (width > 0) setContainerWidth(width);
    if (scroller) {
      const vh = scroller.clientHeight;
      if (vh > 0) setViewportHeight(vh);
      const scrollRect = scroller.getBoundingClientRect();
      const tilesRect = tilesEl.getBoundingClientRect();
      const offsetTop = Math.max(
        0,
        tilesRect.top + tilesEl.clientTop - scrollRect.top + scroller.scrollTop,
      );
      setGridOffsetTop(offsetTop);
      setScrollTop(scroller.scrollTop);
    }
    const firstTile = gridEl.firstElementChild as HTMLElement | null;
    if (firstTile) {
      const measured = firstTile.getBoundingClientRect().height;
      if (measured > 0 && Math.abs(measured - untrack(rowHeight)) > 0.5) {
        setRowHeight(measured);
      }
    }
  };

  let measuring = 0;
  const measureSoon = () => {
    cancelAnimationFrame(measuring);
    measuring = requestAnimationFrame(measure);
  };

  const thumbBox = createMemo(() => {
    const columns = computeColumnCount(containerWidth());
    return thumbBoxFor(tileWidthFor(containerWidth(), columns) * pixelRatio());
  });

  // thumbnails at their full size take four times the memory, so fewer wait out of sight. the
  // hub also stays loaded in the tray, where only what it opens with has to be ready
  const overscanRows = createMemo(() => {
    if (hidden()) return 0;
    return thumbBox() < THUMB_WIDTH ? DEFAULT_OVERSCAN_ROWS : 1;
  });

  const gridWindow = createMemo(
    () =>
      computeGridWindow({
        itemCount: props.entries.length,
        containerWidth: containerWidth(),
        viewportHeight: viewportHeight(),
        scrollTop: scrollTop(),
        gridOffsetTop: gridOffsetTop(),
        rowHeight: rowHeight(),
        minTileWidth: TILE_MIN_WIDTH,
        gap: TILE_GAP,
        overscanRows: overscanRows(),
      }),
    undefined,
    { equals: gridWindowEquals },
  );

  const visibleEntries = createMemo(() => {
    const win = gridWindow();
    return props.entries.slice(win.startIndex, win.endIndex);
  });

  onMount(() => {
    scroller = tilesEl.closest(".content") as HTMLElement | null;
    measure();
    measureSoon();

    const onScroll = () => {
      if (!scroller) return;
      setScrollTop(scroller.scrollTop);
    };
    scroller?.addEventListener("scroll", onScroll, { passive: true });
    const onVisibility = () => setHidden(document.hidden);
    document.addEventListener("visibilitychange", onVisibility);
    // a ResizeObserver would have the engine lay the whole page out on every scrolled frame
    window.addEventListener("resize", measure);

    onCleanup(() => {
      cancelAnimationFrame(measuring);
      scroller?.removeEventListener("scroll", onScroll);
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("resize", measure);
    });
  });

  createEffect(
    on(
      () => props.layoutTick,
      () => measure(),
      { defer: true },
    ),
  );

  createEffect(
    on(
      () => props.scrollReset,
      () => {
        scrollToTop(scroller);
        setScrollTop(0);
      },
      { defer: true },
    ),
  );

  // clamp scroll when the list shrinks after delete, refresh, or resize, and measure again as
  // the scrollbar can come or go with it
  createEffect(
    on(
      () => [props.entries.length, gridWindow().totalHeight] as const,
      () => {
        if (!scroller) return;
        const maxScroll = Math.max(
          0,
          scroller.scrollHeight - scroller.clientHeight,
        );
        if (scroller.scrollTop > maxScroll) {
          scroller.scrollTo({ top: maxScroll });
        }
        if (scroller.scrollTop !== untrack(scrollTop)) {
          setScrollTop(scroller.scrollTop);
        }
        measureSoon();
      },
      { defer: true },
    ),
  );

  return (
    <div class="tiles" ref={tilesEl}>
      <div
        class="tiles-spacer"
        style={{ height: `${gridWindow().topSpacer}px` }}
        aria-hidden="true"
      />
      <div class="tiles-grid" ref={gridEl}>
        <For each={visibleEntries()}>{(entry) => props.renderTile(entry, thumbBox)}</For>
      </div>
      <div
        class="tiles-spacer"
        style={{ height: `${gridWindow().bottomSpacer}px` }}
        aria-hidden="true"
      />
    </div>
  );
}

function formatBytes(b: number): string {
  if (b < 1024) return `${b} B`;
  if (b < 1024 * 1024) return `${(b / 1024).toFixed(1)} KB`;
  return `${(b / 1024 / 1024).toFixed(2)} MB`;
}

export function History({ entries, loading, failed, refetch, catchUp }: CaptureHistory) {
  const formatDate = createTileDateFormatter();
  const renderDate = (unix: number) => {
    const date = formatDate(unix);
    return <span class="date" title={date}>{date}</span>;
  };
  const hints = createHistoryHints(() => !loading() && !failed() && entries()?.length === 0);
  // track which path is in the "confirm delete" state. Second click on the
  // trash icon within 4s commits; otherwise the prompt resets.
  const [confirmDelete, setConfirmDelete] = createSignal<string | null>(null);
  const [search, setSearch] = createSignal("");
  const [filter, setFilter] = createSignal<FilterKind>("all");
  // path of the recording currently open in the trim modal, or null
  const [trimPath, setTrimPath] = createSignal<string | null>(null);

  const matchEntries = createHistoryFilter();
  const filtered = createMemo(() => matchEntries(entries() ?? [], search(), filter()));

  let armTimer: ReturnType<typeof setTimeout> | undefined;
  let errorTimer: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => { clearTimeout(armTimer); clearTimeout(errorTimer); });

  const armDelete = (path: string) => {
    clearTimeout(armTimer);
    setConfirmDelete(path);
    armTimer = setTimeout(() => {
      if (confirmDelete() === path) setConfirmDelete(null);
    }, 4000);
  };

  // single transient banner for tile actions: copy / reveal / re-upload all
  // succeed without changing the grid, so without this they look dead even
  // when they worked. errors surface here too instead of silently no-op'ing
  const [flash, setFlash] = createSignal<{ tone: "ok" | "err"; msg: string } | null>(null);
  let flashTimer: ReturnType<typeof setTimeout>;
  onCleanup(() => clearTimeout(flashTimer));
  const showFlash = (tone: "ok" | "err", msg: string) => {
    setFlash({ tone, msg });
    clearTimeout(flashTimer);
    flashTimer = setTimeout(() => setFlash(null), tone === "err" ? 6000 : 2500);
  };
  const openCapture = (entry: HistoryEntry) => {
    const action = fileOnly(entry)
      ? api.openInExplorer(entry.path)
      : api.openEditor(entry.path);
    action.catch((error: unknown) => showFlash("err", `open failed: ${error}`));
  };
  const doReupload = (path: string) => {
    showFlash("ok", "uploading...");
    api.reuploadCapture(path)
      .then(() => {
        showFlash("ok", "re-uploaded");
        catchUp();
      })
      .catch((e: unknown) => showFlash("err", `upload failed: ${e}`));
  };
  const doCopyLink = (url: string) => {
    navigator.clipboard.writeText(url)
      .then(() => showFlash("ok", "link copied"))
      .catch(() => showFlash("err", "failed to copy to clipboard"));
  };
  const [deletingRemote, setDeletingRemote] = createSignal<string | null>(null);
  const doDeleteRemote = (path: string, url: string) => {
    setDeletingRemote(path);
    api.deleteRemoteUpload(path, url)
      .then((deleted) => {
        if (!deleted) return;
        showFlash("ok", "deleted from host");
        catchUp();
      })
      .catch((e: unknown) => showFlash("err", `host delete failed: ${e}`))
      .finally(() => setDeletingRemote(null));
  };
  const doCopy = (path: string) => {
    api.copyCaptureToClipboard(path)
      .then(() => showFlash("ok", "copied to clipboard"))
      .catch((e: unknown) => showFlash("err", `copy failed: ${e}`));
  };
  const doReveal = (path: string) => {
    api.openInExplorer(path)
      .then(() => showFlash("ok", "revealed in file explorer"))
      .catch((e: unknown) => showFlash("err", `open failed: ${e}`));
  };
  const doEdit = (path: string) => {
    api.openEditor(path).catch((e: unknown) => showFlash("err", `editor failed: ${e}`));
  };
  const doOcr = (path: string) => {
    showFlash("ok", "extracting text...");
    api.runOcr(path)
      .then((text: string) => {
        if (!text || text.trim() === "") {
          showFlash("err", "no text found in image");
        } else {
          navigator.clipboard.writeText(text)
            .then(() => showFlash("ok", `OCR: text copied (${text.length} chars)`))
            .catch(() => showFlash("err", "failed to copy to clipboard"));
        }
      })
      .catch((e: unknown) => showFlash("err", `OCR failed: ${e}`));
  };
  const doPin = (path: string) => {
    api.pinImage(path)
      .catch((e: unknown) => showFlash("err", `pin failed: ${e}`));
  };
  const doDelete = (path: string) => {
    api.deleteCapture(path).then(() => {
      setConfirmDelete(null);
      catchUp();
      showFlash("ok", "deleted");
    }).catch((e: unknown) => {
      setConfirmDelete(null);
      showFlash("err", `delete failed: ${e}`);
    });
  };

  let headRef!: HTMLDivElement;
  const [scrollReset, setScrollReset] = createSignal(0);
  createEffect(
    on(
      [search, filter],
      () => {
        const scroller = headRef?.closest(".content") as HTMLElement | null;
        scrollToTop(scroller);
        setScrollReset((n) => n + 1);
      },
      { defer: true },
    ),
  );

  return (
    <>
      <div class="view-head" ref={headRef}>
        <h1>history</h1>
        <span class="lede">
          {loading()
            ? "reading dir..."
            : failed() ? "history unavailable" : (() => {
                const total = entries()?.length ?? 0;
                const shown = filtered().length;
                return shown === total
                  ? `${total} files in output dir`
                  : `${shown} of ${total} files match`;
              })()}
        </span>
      </div>

      <div class="history-toolbar" style="margin-bottom: 18px;">
        <div class="history-controls">
          <label class="history-search">
            <Search size={11} stroke-width={1.5} />
            <input
              type="text"
              placeholder="filter by filename..."
              value={search()}
              onInput={(e) => setSearch(e.currentTarget.value)}
            />
            <Show when={search()}>
              <button
                type="button"
                class="search-clear"
                title="clear"
                onClick={() => setSearch("")}
              >
                <X size={10} stroke-width={1.5} />
              </button>
            </Show>
          </label>
          <button class="btn" data-variant="ghost" onClick={() => refetch()}>
            <RefreshCw size={12} stroke-width={1.5} />
            reload
          </button>
          <div class="history-filters">
            <For each={FILTER_PILLS()}>
              {(k) => (
                <button
                  type="button"
                  class="filter-pill"
                  classList={{ "is-active": filter() === k }}
                  onClick={() => setFilter(k)}
                >
                  {k}
                </button>
              )}
            </For>
          </div>
        </div>
      </div>

      <Show when={flash()}>
        <div
          class="flash"
          data-tone={flash()!.tone}
          style="margin-bottom: 12px;"
          role={flash()!.tone === "err" ? "alert" : "status"}
          aria-live={flash()!.tone === "err" ? "assertive" : "polite"}
          aria-atomic="true"
        >
          {flash()!.msg}
        </div>
      </Show>

      <Show
        when={entries() && entries()!.length > 0}
        fallback={
          <Show
            when={!loading() && !failed()}
            fallback={
              <div class="empty">
                <span class="stick" />
                {loading() ? "reading..." : "history unavailable. reload to try again."}
              </div>
            }
          >
            <div class="empty">
              <span class="stick" />
              no captures yet
              <Show
                when={hints().screenshotHotkey}
                fallback={<p>choose <strong>region</strong> in the title bar to capture a region.</p>}
              >
                {(key) => <p>press <kbd>{key()}</kbd> to capture a region.</p>}
              </Show>
              <Show when={hints().recordGifHotkey}>
                {(key) => <p>press <kbd>{key()}</kbd> to record a GIF.</p>}
              </Show>
              <p class="muted" style="margin-top: 8px; font-size: 11px;">
                set capture shortcuts in <strong>tasks</strong> · destinations live in <strong>destinations</strong>.
              </p>
              <Show when={hints().outputDir}>
                <p class="muted" style="margin-top: 12px; font-size: 10px;">
                  reading from <code>{hints().outputDir}</code>
                </p>
              </Show>
            </div>
          </Show>
        }
      >
        <Show
          when={filtered().length > 0}
          fallback={
            <div class="empty">
              <span class="stick" />
              no matches
              <p>nothing in the output dir matches your filter.</p>
            </div>
          }
        >
          <VirtualTileGrid
            entries={filtered()}
            layoutTick={flash() ? 1 : 0}
            scrollReset={scrollReset()}
            renderTile={(e, thumbBox) => (
              <div
                class="tile"
                role="group"
                aria-label={e.filename}
              >
                <button
                  type="button"
                  class="tile-open"
                  aria-label={`open ${e.filename}`}
                  onClick={() => openCapture(e)}
                >
                  <Show
                    when={e.is_mp4}
                    fallback={
                      <ThumbImg
                        path={e.path}
                        box={thumbBox()}
                        cacheKey={`${e.path}\0${e.size_bytes}\0${e.modified_unix}`}
                      />
                    }
                  >
                    <ThumbVideo path={e.path} />
                  </Show>
                  <div class="tile-meta">
                    <div class="name" title={e.path}>
                      {e.filename}
                    </div>
                    <div class="stats">
                      <span>{formatBytes(e.size_bytes)}</span>
                      <span>·</span>
                      {renderDate(e.modified_unix)}
                      <Show when={e.has_hdr}>
                        <span>·</span>
                        <span
                          class="tile-tag"
                          title="HDR sidecar present (.hdr.png)"
                        >
                          HDR
                        </span>
                      </Show>
                      <Show when={latestUpload(e)}>
                        {(upload) => (
                          <>
                            <span>·</span>
                            <span class="tile-tag" title={upload().url}>
                              uploaded
                            </span>
                          </>
                        )}
                      </Show>
                    </div>
                  </div>
                </button>
                <div class="tile-actions">
                  <Show when={e.is_mp4 || e.is_gif}>
                    <button
                      class="icon-btn"
                      title={e.is_mp4 ? "trim or export gif" : "trim"}
                      onClick={() => setTrimPath(e.path)}
                    >
                      <Scissors size={12} stroke-width={1.5} />
                    </button>
                  </Show>
                  <Show when={!fileOnly(e)}>
                    <button
                      class="icon-btn"
                      title="edit"
                      onClick={() => doEdit(e.path)}
                    >
                      <Edit3 size={12} stroke-width={1.5} />
                    </button>
                    <button
                      class="icon-btn"
                      title="extract text (OCR)"
                      onClick={() => doOcr(e.path)}
                    >
                      <Type size={12} stroke-width={1.5} />
                    </button>
                    <button
                      class="icon-btn"
                      title="pin to screen"
                      onClick={() => doPin(e.path)}
                    >
                      <Pin size={12} stroke-width={1.5} />
                    </button>
                  </Show>
                  <button
                    class="icon-btn"
                    title="re-upload"
                    onClick={() => doReupload(e.path)}
                  >
                    <UploadCloud size={12} stroke-width={1.5} />
                  </button>
                  <Show when={latestUpload(e)}>
                    {(upload) => (
                      <>
                        <button
                          class="icon-btn"
                          title={`copy link: ${upload().url}`}
                          onClick={() => doCopyLink(upload().url)}
                        >
                          <Link size={12} stroke-width={1.5} />
                        </button>
                        <Show when={upload().deletable}>
                          <button
                            class="icon-btn"
                            title={`delete from ${upload().destination}`}
                            disabled={deletingRemote() === e.path}
                            onClick={() => doDeleteRemote(e.path, upload().url)}
                          >
                            <CloudOff size={12} stroke-width={1.5} />
                          </button>
                        </Show>
                      </>
                    )}
                  </Show>
                  <button
                    class="icon-btn"
                    title="open in os viewer"
                    onClick={() => doReveal(e.path)}
                  >
                    <ExternalLink size={12} stroke-width={1.5} />
                  </button>
                  <button
                    class="icon-btn"
                    title="copy to clipboard"
                    onClick={() => doCopy(e.path)}
                  >
                    <Copy size={12} stroke-width={1.5} />
                  </button>
                  <button
                    class="icon-btn"
                    classList={{ "is-arm": confirmDelete() === e.path }}
                    title={
                      confirmDelete() === e.path
                        ? "click again to confirm"
                        : "delete"
                    }
                    onClick={() =>
                      confirmDelete() === e.path
                        ? doDelete(e.path)
                        : armDelete(e.path)
                    }
                  >
                    <Trash2 size={12} stroke-width={1.5} />
                  </button>
                </div>
              </div>
            )}
          />
        </Show>
      </Show>

      <Show when={trimPath()}>
        <TrimModal
          path={trimPath()!}
          onClose={() => setTrimPath(null)}
          onDone={(msg) => {
            setTrimPath(null);
            showFlash("ok", msg);
            catchUp();
          }}
        />
      </Show>
    </>
  );
}
