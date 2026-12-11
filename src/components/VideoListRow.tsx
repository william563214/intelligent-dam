import { useEffect, useState } from "react";
import type { MouseEvent } from "react";
import type { FileWithMetadata, ScanPhashProgressEvent } from "../types";
import { display_title, split_actor_and_tags } from "../utils/fileDetail";
import { status_badge_class } from "../utils/fileStatus";
import { processing_label_with_scan_progress } from "../utils/scanPhashProgress";
import { path_to_asset_url } from "../utils/spritePreview";
import {
  format_duration_seconds,
  resolution_label,
  should_show_pending_marker,
  should_show_status_badge,
} from "../utils/videoCardMedia";

interface VideoListRowProps {
  fileWithMetadata: FileWithMetadata;
  selected?: boolean;
  onToggleSelect?: () => void;
  onOpen?: () => void;
  scanPhashProgress?: ScanPhashProgressEvent | null;
}

export default function VideoListRow({
  fileWithMetadata,
  selected = false,
  onToggleSelect,
  onOpen,
  scanPhashProgress = null,
}: VideoListRowProps) {
  const { file, metadata, tags } = fileWithMetadata;
  const [cover_url, set_cover_url] = useState<string | null>(null);

  const title = display_title(fileWithMetadata);
  const cover_image = metadata?.cover_image;
  const duration_label = format_duration_seconds(file.duration);
  const resolution = resolution_label(file.width, file.height);
  const show_status = should_show_status_badge(file.status);
  const pending_marker = should_show_pending_marker(
    file.status,
    !!fileWithMetadata.metadataMergePending,
    !!fileWithMetadata.scrapeChoicePending
  );
  const { actors, otherTags } = split_actor_and_tags(tags);
  const visible_actors = actors.slice(0, 3);
  const visible_tags = otherTags.slice(0, 3);
  const extra_tag_count =
    Math.max(0, actors.length - visible_actors.length) +
    Math.max(0, otherTags.length - visible_tags.length);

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

  const stop_row_nav = (event: MouseEvent) => {
    event.stopPropagation();
  };

  return (
    <div
      className="grid grid-cols-[auto_auto_minmax(0,1.4fr)_minmax(0,1.2fr)_minmax(0,1fr)_auto_auto] items-center gap-3 rounded-lg bg-white px-3 py-2 shadow-sm hover:bg-gray-50 cursor-pointer"
      data-testid="video-list-row"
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
    >
      <label
        className="flex items-center gap-1 text-xs text-gray-600"
        onClick={stop_row_nav}
      >
        <input
          type="checkbox"
          checked={selected}
          onChange={() => onToggleSelect?.()}
          data-testid="video-list-row-select"
          aria-label={`選取 ${title}`}
        />
      </label>

      <div
        className="h-12 w-20 shrink-0 overflow-hidden rounded bg-gray-200"
        data-testid="video-list-row-thumb"
      >
        {cover_url ? (
          <img
            src={cover_url}
            alt=""
            className="h-full w-full object-cover"
            onError={() => set_cover_url(null)}
          />
        ) : (
          <div className="flex h-full w-full items-center justify-center text-gray-400 text-[10px]">
            無封面
          </div>
        )}
      </div>

      <div className="min-w-0">
        <div className="flex items-center gap-1.5">
          <span
            className="truncate font-medium text-gray-900"
            data-testid="video-list-row-title"
            title={title}
          >
            {title}
          </span>
          {pending_marker && (
            <span
              className="inline-flex h-2 w-2 shrink-0 rounded-full bg-amber-500"
              title="待處理／待複核"
              aria-label="待處理／待複核"
              data-testid="video-list-row-pending"
            />
          )}
        </div>
      </div>

      <div className="min-w-0">
        <span
          className="block truncate font-mono text-xs text-gray-500"
          data-testid="video-list-row-path"
          title={file.path}
        >
          {file.path}
        </span>
      </div>

      <div
        className="flex min-w-0 flex-wrap items-center gap-1"
        data-testid="video-list-row-tags"
      >
        {visible_actors.map((tag) => (
          <span
            key={tag.id}
            className="max-w-[6rem] truncate rounded bg-violet-100 px-1.5 py-0.5 text-[11px] text-violet-900"
          >
            {tag.name}
          </span>
        ))}
        {visible_tags.map((tag) => (
          <span
            key={tag.id}
            className="max-w-[6rem] truncate rounded bg-blue-50 px-1.5 py-0.5 text-[11px] text-blue-800"
          >
            {tag.name}
          </span>
        ))}
        {extra_tag_count > 0 && (
          <span className="text-[11px] text-gray-500">+{extra_tag_count}</span>
        )}
      </div>

      <div
        className="flex min-w-[5.5rem] items-center gap-1"
        data-testid="video-list-row-status"
      >
        {show_status ? (
          <span
            className={`px-1.5 py-0.5 text-[11px] rounded ${status_badge_class(file.status)}`}
            title={file.status}
          >
            {processing_label_with_scan_progress(file.status, scanPhashProgress)}
          </span>
        ) : (
          <span className="text-[11px] text-gray-400">就緒</span>
        )}
      </div>

      <div
        className="min-w-[4.5rem] text-right text-[11px] tabular-nums text-gray-600"
        data-testid="video-list-row-media"
      >
        {[duration_label, resolution].filter(Boolean).join(" · ") || "—"}
      </div>
    </div>
  );
}
