import { getCurrentWindow } from "@tauri-apps/api/window";
import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent,
} from "react";
import { getPlayWall } from "../api";
import type { WallItem } from "../types";
import {
  draft_to_library_query,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";
import {
  clamp_offset,
  player_box,
  reveal_offset,
  tile_height,
  tile_position,
  tile_width,
  visible_indexes,
  wall_columns,
  wall_margin,
  type Point,
} from "../utils/playWall";
import { path_to_asset_url } from "../utils/spritePreview";
import WallPlayer from "./WallPlayer";

/** Pointer travel below this is a click, not a drag */
const drag_threshold = 6;
/** Room under the video for the title and version buttons */
const player_bar_height = 96;

const read_view = () => ({
  width: window.innerWidth,
  height: window.innerHeight,
});

interface WallTileProps {
  item: WallItem;
  index: number;
  columns: number;
  focusable: boolean;
  onOpen: (index: number) => void;
}

const WallTile = memo(function WallTile({
  item,
  index,
  columns,
  focusable,
  onOpen,
}: WallTileProps) {
  const [cover, setCover] = useState<string | null>(null);
  const { x, y } = tile_position(index, columns);

  useEffect(() => {
    let cancelled = false;
    setCover(null);
    if (item.coverImage) {
      void path_to_asset_url(item.coverImage).then((url) => {
        if (!cancelled) setCover(url);
      });
    }
    return () => {
      cancelled = true;
    };
  }, [item.coverImage]);

  const versions = item.versions.length;
  return (
    <button
      type="button"
      data-index={index}
      tabIndex={focusable ? 0 : -1}
      aria-label={`播放 ${item.title}${versions > 1 ? `，${versions} 個版本` : ""}`}
      onClick={() => onOpen(index)}
      className="group absolute overflow-hidden rounded bg-neutral-800 text-left text-white focus:outline-none focus-visible:ring-4 focus-visible:ring-blue-400"
      style={{ left: x, top: y, width: tile_width, height: tile_height }}
    >
      {cover ? (
        <img
          src={cover}
          alt=""
          draggable={false}
          decoding="async"
          onError={() => setCover(null)}
          className="h-full w-full object-cover"
        />
      ) : (
        <span className="flex h-full items-center justify-center p-3 text-center text-xs text-neutral-300">
          {item.title}
        </span>
      )}
      {versions > 1 && (
        <span className="absolute right-1.5 top-1.5 rounded bg-black/70 px-1.5 py-0.5 text-xs">
          {versions} 個版本
        </span>
      )}
      <span className="absolute inset-x-0 bottom-0 truncate bg-black/70 px-2 py-1 text-xs opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100">
        {item.number ? `${item.number} ` : ""}
        {item.title}
      </span>
    </button>
  );
});

interface PlayWallProps {
  library: LibraryFilterDraft;
  onClose: () => void;
  onOpenFile: (fileId: number) => void;
}

export default function PlayWall({
  library,
  onClose,
  onOpenFile,
}: PlayWallProps) {
  const [items, setItems] = useState<WallItem[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [view, setView] = useState(read_view);
  const [offset, setOffset] = useState<Point>({
    x: wall_margin,
    y: wall_margin,
  });
  const [active, setActive] = useState(0);
  const [opened, setOpened] = useState<number | null>(null);
  const [fullscreen, setFullscreen] = useState(false);
  const wall_ref = useRef<HTMLDivElement>(null);
  const drag = useRef<(Point & { start: Point; moved: boolean }) | null>(null);
  const skip_click = useRef(false);
  const focus_wanted = useRef(true);

  const count = items?.length ?? 0;
  const columns = wall_columns(count);
  const query = useMemo(() => draft_to_library_query(library), [library]);
  const position = clamp_offset(offset, count, columns, view);

  useEffect(() => {
    let cancelled = false;
    getPlayWall(query)
      .then((next) => {
        if (!cancelled) setItems(next);
      })
      .catch((err) => {
        if (!cancelled)
          setError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      cancelled = true;
    };
  }, [query]);

  useEffect(() => {
    const on_resize = () => setView(read_view());
    window.addEventListener("resize", on_resize);
    return () => window.removeEventListener("resize", on_resize);
  }, []);

  // Leaving the wall any way must not leave the whole app in fullscreen
  useEffect(() => {
    if (!fullscreen) return;
    const set = (on: boolean) =>
      getCurrentWindow()
        .setFullscreen(on)
        .catch((err) => console.error("Failed to change fullscreen:", err));
    void set(true);
    return () => void set(false);
  }, [fullscreen]);

  useEffect(() => {
    if (!focus_wanted.current || opened != null) return;
    const target =
      wall_ref.current?.querySelector<HTMLElement>(
        `[data-index="${active}"]`
      ) ?? wall_ref.current;
    target?.focus({ preventScroll: true });
    if (count > 0) focus_wanted.current = false;
  }, [active, opened, count, offset]);

  const open = useCallback((index: number) => {
    setActive(index);
    setOpened(index);
  }, []);

  const close_player = () => {
    focus_wanted.current = true;
    setOpened(null);
  };

  const on_key = (event: KeyboardEvent) => {
    if (event.key === "Escape") {
      event.preventDefault();
      if (opened != null) close_player();
      else onClose();
      return;
    }
    const step = {
      ArrowLeft: -1,
      ArrowRight: 1,
      ArrowUp: -columns,
      ArrowDown: columns,
    }[event.key];
    if (step == null || opened != null || count === 0) return;
    event.preventDefault();
    const next = active + step;
    if (next < 0 || next >= count) return;
    focus_wanted.current = true;
    setActive(next);
    setOffset(reveal_offset(position, next, columns, view));
  };

  // On window: focus falls to the page when a video in focus is replaced
  const on_key_ref = useRef(on_key);
  on_key_ref.current = on_key;
  useEffect(() => {
    const listener = (event: KeyboardEvent) => on_key_ref.current(event);
    window.addEventListener("keydown", listener);
    return () => window.removeEventListener("keydown", listener);
  }, []);

  const on_pointer_down = (event: PointerEvent) => {
    skip_click.current = false;
    if (event.button !== 0 || opened != null) return;
    drag.current = {
      ...position,
      start: { x: event.clientX, y: event.clientY },
      moved: false,
    };
  };

  const on_pointer_move = (event: PointerEvent<HTMLDivElement>) => {
    const from = drag.current;
    if (!from) return;
    const dx = event.clientX - from.start.x;
    const dy = event.clientY - from.start.y;
    if (!from.moved) {
      if (Math.hypot(dx, dy) < drag_threshold) return;
      from.moved = true;
      // Capturing earlier would take the click away from the cover
      event.currentTarget.setPointerCapture?.(event.pointerId);
    }
    setOffset(
      clamp_offset({ x: from.x + dx, y: from.y + dy }, count, columns, view)
    );
  };

  const end_drag = () => {
    skip_click.current = drag.current?.moved ?? false;
    drag.current = null;
  };

  const shown = visible_indexes(position, count, columns, view);
  const tab_stop = shown.includes(active) ? active : shown[0];
  const opened_item = opened != null ? items?.[opened] : undefined;

  return (
    <div
      ref={wall_ref}
      role="dialog"
      aria-modal="true"
      aria-label="播放牆"
      tabIndex={-1}
      className="fixed inset-0 z-50 overflow-clip bg-black text-white focus:outline-none"
    >
      <div
        data-testid="wall-surface"
        className={`absolute inset-0 touch-none select-none ${
          opened == null ? "cursor-grab active:cursor-grabbing" : ""
        }`}
        onPointerDown={on_pointer_down}
        onPointerMove={on_pointer_move}
        onPointerUp={end_drag}
        onPointerCancel={end_drag}
        onWheel={(e) => {
          if (opened != null) return;
          setOffset(
            clamp_offset(
              { x: position.x - e.deltaX, y: position.y - e.deltaY },
              count,
              columns,
              view
            )
          );
        }}
        onClickCapture={(e) => {
          if (!skip_click.current) return;
          skip_click.current = false;
          e.preventDefault();
          e.stopPropagation();
        }}
      >
        <div
          className="absolute left-0 top-0 will-change-transform"
          style={{
            transform: `translate3d(${position.x}px, ${position.y}px, 0)`,
          }}
          {...(opened != null ? { inert: "" } : {})}
        >
          {items &&
            shown.map((index) => (
              <WallTile
                key={items[index].versions[0].fileId}
                item={items[index]}
                index={index}
                columns={columns}
                focusable={index === tab_stop}
                onOpen={open}
              />
            ))}
        </div>
      </div>

      {(!items || count === 0) && (
        <p
          role={error ? "alert" : "status"}
          className="pointer-events-none absolute inset-0 flex items-center justify-center p-6 text-center text-sm text-neutral-300"
        >
          {error ?? (items ? "目前的篩選沒有可播放的影片" : "載入中…")}
        </p>
      )}

      <div className="absolute right-4 top-4 flex items-center gap-2 text-sm">
        {count > 0 && (
          <span className="rounded bg-black/70 px-2 py-1">{count} 部</span>
        )}
        <button
          type="button"
          onClick={() => setFullscreen((on) => !on)}
          className="rounded bg-neutral-800/90 px-3 py-1.5 ring-1 ring-white/20 hover:bg-neutral-700"
        >
          {fullscreen ? "離開全螢幕" : "全螢幕"}
        </button>
        <button
          type="button"
          onClick={onClose}
          className="rounded bg-neutral-800/90 px-3 py-1.5 ring-1 ring-white/20 hover:bg-neutral-700"
        >
          回到片庫
        </button>
      </div>

      {opened_item && opened != null && (
        <>
          <div
            className="absolute inset-0 bg-black/60"
            onClick={close_player}
          />
          <WallPlayer
            item={opened_item}
            box={player_box(
              {
                x: tile_position(opened, columns).x + position.x,
                y: tile_position(opened, columns).y + position.y,
              },
              view,
              player_bar_height
            )}
            onClose={close_player}
            onOpenFile={onOpenFile}
          />
        </>
      )}
    </div>
  );
}
