import { useEffect, useState } from "react";
import type { MouseEvent } from "react";
import type { FileWithMetadata } from "../types";
import { display_title } from "../utils/fileDetail";
import { path_to_asset_url } from "../utils/spritePreview";
import {
  format_duration_seconds,
  resolution_label,
  should_show_pending_marker,
} from "../utils/videoCardMedia";

interface VideoWallTileProps {
  fileWithMetadata: FileWithMetadata;
  selected?: boolean;
  onToggleSelect?: () => void;
  onOpen?: () => void;
}

export default function VideoWallTile({
  fileWithMetadata,
  selected = false,
  onToggleSelect,
  onOpen,
}: VideoWallTileProps) {
  const { file, metadata } = fileWithMetadata;
  const [cover_url, set_cover_url] = useState<string | null>(null);

  const title = display_title(fileWithMetadata);
  const cover_image = metadata?.cover_image;
  const duration_label = format_duration_seconds(file.duration);
  const resolution = resolution_label(file.width, file.height);
  const pending_marker = should_show_pending_marker(
    file.status,
    !!fileWithMetadata.metadataMergePending,
    !!fileWithMetadata.scrapeChoicePending
  );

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

  return (
    <div
      className="group relative aspect-video overflow-hidden rounded bg-gray-800 cursor-pointer focus:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
      data-testid="video-wall-tile"
      onClick={() => onOpen?.()}
      onKeyDown={(event) => {
        if (!onOpen) return;
        if (event.target !== event.currentTarget) return;
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onOpen();
        }
      }}
      role={onOpen ? "button" : undefined}
      tabIndex={onOpen ? 0 : undefined}
      aria-label={title}
    >
      {cover_url ? (
        <img
          src={cover_url}
          alt=""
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

      <label
        className="absolute left-1 top-1 z-10 flex items-center rounded bg-black/60 px-1.5 py-0.5 text-[10px] text-white opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 has-[:checked]:opacity-100"
        onClick={stop_tile_nav}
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

      {pending_marker && (
        <span
          className="absolute right-1.5 top-1.5 z-10 h-2 w-2 rounded-full bg-amber-400 shadow"
          title="待處理／待複核"
          aria-label="待處理／待複核"
          data-testid="video-wall-tile-pending"
        />
      )}

      <div
        className="absolute inset-x-0 bottom-0 z-[1] bg-gradient-to-t from-black/80 via-black/40 to-transparent px-1.5 pb-1.5 pt-6 opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100"
        data-testid="video-wall-tile-meta"
      >
        <div
          className="truncate text-[11px] font-medium text-white"
          data-testid="video-wall-tile-title"
          title={title}
        >
          {title}
        </div>
        {(duration_label || resolution) && (
          <div
            className="mt-0.5 text-[10px] tabular-nums text-white/90"
            data-testid="video-wall-tile-media"
          >
            {[duration_label, resolution].filter(Boolean).join(" · ")}
          </div>
        )}
      </div>
    </div>
  );
}
