import { useEffect, useState } from "react";
import type { KeyboardEvent, MouseEvent } from "react";
import type { FileWithMetadata, ScanPhashProgressEvent } from "../types";
import { display_title } from "../utils/fileDetail";
import { status_label } from "../utils/fileStatus";
import { processing_label_with_scan_progress } from "../utils/scanPhashProgress";
import { path_to_asset_url } from "../utils/spritePreview";
import {
  format_duration_seconds,
  resolution_label,
  should_show_pending_marker,
  should_show_status_badge,
} from "../utils/videoCardMedia";

interface VideoWallTileProps {
  fileWithMetadata: FileWithMetadata;
  selected?: boolean;
  onToggleSelect?: () => void;
  onOpen?: () => void;
  onResolveSuspected?: (
    fileId: number,
    action: "confirm" | "ignore"
  ) => Promise<void>;
  onResolvePathCollision?: (
    fileId: number,
    action: "suffix" | "skip" | "overwrite",
    desiredPath: string
  ) => Promise<void>;
  resolveBusy?: boolean;
  scanPhashProgress?: ScanPhashProgressEvent | null;
}

export default function VideoWallTile({
  fileWithMetadata,
  selected = false,
  onToggleSelect,
  onOpen,
  onResolveSuspected,
  onResolvePathCollision,
  resolveBusy = false,
  scanPhashProgress = null,
}: VideoWallTileProps) {
  const { file, metadata, suspectedDuplicate, pathCollision } =
    fileWithMetadata;
  const [cover_url, set_cover_url] = useState<string | null>(null);

  const title = display_title(fileWithMetadata);
  const cover_image = metadata?.cover_image;
  const duration_label = format_duration_seconds(file.duration);
  const resolution = resolution_label(file.width, file.height);
  const show_status = should_show_status_badge(file.status);
  const status_text = show_status
    ? processing_label_with_scan_progress(file.status, scanPhashProgress)
    : null;
  const pending_marker = should_show_pending_marker(
    file.status,
    !!fileWithMetadata.metadataMergePending,
    !!fileWithMetadata.scrapeChoicePending
  );
  const show_suspected =
    file.status !== "missing" && !!suspectedDuplicate;
  // Both panels have the same place on the tile, so one after the other
  const show_collision =
    file.status !== "missing" && !!pathCollision && !show_suspected;
  const show_resolve = show_suspected || show_collision;

  useEffect(() => {
    let cancelled = false;
    set_cover_url(null);
    if (!cover_image) return;

    path_to_asset_url(cover_image)
      .then((url) => {
        if (!cancelled) set_cover_url(url);
      })
      .catch(() => {
        if (!cancelled) set_cover_url(cover_image);
      });

    return () => {
      cancelled = true;
    };
  }, [cover_image]);

  const stop_tile_nav = (event: MouseEvent) => {
    event.stopPropagation();
  };

  const handle_open_key = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!onOpen) return;
    if (event.target !== event.currentTarget) return;
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      onOpen();
    }
  };

  return (
    <div
      className={`group relative aspect-video overflow-hidden rounded bg-gray-800 ${
        selected ? "ring-2 ring-blue-500" : ""
      }`}
      data-testid="video-wall-tile"
      data-selected={selected ? "true" : "false"}
    >
      <label
        className={`absolute left-1 top-1 z-20 flex items-center rounded bg-black/60 px-1.5 py-0.5 text-[10px] text-white transition-opacity ${
          selected
            ? "opacity-100"
            : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100"
        }`}
      >
        <input
          type="checkbox"
          checked={selected}
          onChange={() => onToggleSelect?.()}
          data-testid="video-wall-tile-select"
          aria-label={`選取 ${title}`}
          className="mr-1"
        />
        選取
      </label>

      <div
        className="absolute inset-0 cursor-pointer focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-400"
        data-testid="video-wall-tile-open"
        onClick={() => onOpen?.()}
        onKeyDown={handle_open_key}
        role={onOpen ? "button" : undefined}
        tabIndex={onOpen ? 0 : undefined}
        aria-label={onOpen ? title : undefined}
      >
        {cover_url ? (
          <img
            src={cover_url}
            alt=""
            loading="lazy"
            decoding="async"
            className="absolute inset-0 h-full w-full object-cover"
            data-testid="video-wall-tile-cover"
            onError={() => set_cover_url(null)}
          />
        ) : (
          <div
            className="absolute inset-0 flex items-center justify-center bg-gray-700 text-gray-400 text-xs"
            data-testid="video-wall-tile-placeholder"
          >
            無封面
          </div>
        )}

        {pending_marker && (
          <span
            className="absolute right-1.5 top-1.5 z-10 h-2 w-2 rounded-full bg-amber-400 shadow"
            title="待處理／待複核"
            aria-label="待處理／待複核"
            data-testid="video-wall-tile-pending"
          />
        )}

        <div
          className={`absolute inset-x-0 bottom-0 z-[1] bg-gradient-to-t from-black/80 via-black/40 to-transparent px-1.5 pb-1.5 pt-6 transition-opacity ${
            show_resolve
              ? "opacity-100"
              : "opacity-0 group-hover:opacity-100 group-focus-within:opacity-100"
          }`}
          data-testid="video-wall-tile-meta"
        >
          <div
            className="truncate text-[11px] font-medium text-white"
            data-testid="video-wall-tile-title"
            title={title}
          >
            {title}
          </div>
          <div className="mt-0.5 flex flex-wrap items-center gap-1 text-[10px] text-white/90">
            {status_text && (
              <span
                className="rounded bg-black/50 px-1 py-0.5"
                data-testid="video-wall-tile-status"
                title={file.status}
              >
                {status_text}
              </span>
            )}
            {(duration_label || resolution) && (
              <span
                className="tabular-nums"
                data-testid="video-wall-tile-media"
              >
                {[duration_label, resolution].filter(Boolean).join(" · ")}
              </span>
            )}
          </div>
        </div>
      </div>

      {show_suspected && suspectedDuplicate && onResolveSuspected && (
        <div
          className="absolute inset-x-1 bottom-1 z-20 flex flex-wrap gap-1 rounded bg-black/75 p-1 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100"
          data-testid="video-wall-tile-suspected"
          onClick={stop_tile_nav}
        >
          {/* An offline drive can turn the status into ready; then only 忽略 works */}
          {file.status === "suspected_duplicate" && (
            <button
              type="button"
              disabled={resolveBusy}
              data-testid="video-wall-tile-confirm-duplicate"
              title={
                suspectedDuplicate.distance === 0
                  ? `與 #${suspectedDuplicate.keeperId} 完全相同`
                  : `畫面特徵相近（差異 ${suspectedDuplicate.distance}／64）`
              }
              onClick={(e) => {
                stop_tile_nav(e);
                void onResolveSuspected(file.id, "confirm");
              }}
              className="px-1.5 py-0.5 text-[10px] bg-blue-600 text-white rounded disabled:opacity-50"
            >
              確認重複
            </button>
          )}
          <button
            type="button"
            disabled={resolveBusy}
            data-testid="video-wall-tile-ignore-duplicate"
            onClick={(e) => {
              stop_tile_nav(e);
              void onResolveSuspected(file.id, "ignore");
            }}
            className="px-1.5 py-0.5 text-[10px] bg-gray-100 text-gray-800 rounded disabled:opacity-50"
          >
            忽略
          </button>
        </div>
      )}

      {show_collision && pathCollision && onResolvePathCollision && (
        <div
          className="absolute inset-x-1 bottom-1 z-20 flex flex-wrap gap-1 rounded bg-black/75 p-1 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100"
          data-testid="video-wall-tile-collision"
          onClick={stop_tile_nav}
        >
          <button
            type="button"
            disabled={resolveBusy}
            data-testid="video-wall-tile-collision-suffix"
            title={pathCollision.desiredPath}
            onClick={(e) => {
              stop_tile_nav(e);
              void onResolvePathCollision(
                file.id,
                "suffix",
                pathCollision.desiredPath
              );
            }}
            className="px-1.5 py-0.5 text-[10px] bg-blue-600 text-white rounded disabled:opacity-50"
          >
            加後綴
          </button>
          <button
            type="button"
            disabled={resolveBusy}
            data-testid="video-wall-tile-collision-skip"
            onClick={(e) => {
              stop_tile_nav(e);
              void onResolvePathCollision(
                file.id,
                "skip",
                pathCollision.desiredPath
              );
            }}
            className="px-1.5 py-0.5 text-[10px] bg-gray-100 text-gray-800 rounded disabled:opacity-50"
          >
            跳過
          </button>
          <button
            type="button"
            disabled={resolveBusy}
            data-testid="video-wall-tile-collision-overwrite"
            onClick={(e) => {
              stop_tile_nav(e);
              void onResolvePathCollision(
                file.id,
                "overwrite",
                pathCollision.desiredPath
              );
            }}
            className="px-1.5 py-0.5 text-[10px] bg-red-600 text-white rounded disabled:opacity-50"
          >
            覆蓋
          </button>
        </div>
      )}

      {show_resolve && !onResolveSuspected && !onResolvePathCollision && (
        <div
          className="pointer-events-none absolute inset-x-1 bottom-1 z-20 rounded bg-black/70 px-1.5 py-1 text-[10px] text-white opacity-0 group-hover:opacity-100"
          data-testid="video-wall-tile-resolve-hint"
        >
          {show_suspected
            ? `待處理：${status_label("suspected_duplicate")}`
            : `待處理：${status_label("path_collision")}`}
        </div>
      )}
    </div>
  );
}
