import { useEffect, useState } from "react";
import type { KeyboardEvent, MouseEvent } from "react";
import type { FileWithMetadata, ScanPhashProgressEvent } from "../types";
import { display_title, split_actor_and_tags } from "../utils/fileDetail";
import { status_badge_class } from "../utils/fileStatus";
import { processing_label_with_scan_progress } from "../utils/scanPhashProgress";
import { path_to_asset_url } from "../utils/spritePreview";
import {
  format_duration_seconds,
  is_organized,
  resolution_label,
  should_show_pending_marker,
  should_show_status_badge,
} from "../utils/videoCardMedia";

interface VideoListRowProps {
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

export default function VideoListRow({
  fileWithMetadata,
  selected = false,
  onToggleSelect,
  onOpen,
  onResolveSuspected,
  onResolvePathCollision,
  resolveBusy = false,
  scanPhashProgress = null,
}: VideoListRowProps) {
  const { file, metadata, tags, suspectedDuplicate, pathCollision } =
    fileWithMetadata;
  const [cover_url, set_cover_url] = useState<string | null>(null);

  const title = display_title(fileWithMetadata);
  const cover_image = metadata?.cover_image;
  const duration_label = format_duration_seconds(file.duration);
  const resolution = resolution_label(file.width, file.height);
  const show_status = should_show_status_badge(file.status);
  const organized = is_organized(fileWithMetadata.organizedAt);
  const pending_marker = should_show_pending_marker(
    file.status,
    !!fileWithMetadata.metadataMergePending,
    !!fileWithMetadata.scrapeChoicePending
  );
  const { actors, otherTags } = split_actor_and_tags(tags);
  const visible_actors = actors.slice(0, 3);
  const visible_tags = otherTags.slice(0, 3);
  const hidden_tags = [
    ...actors.slice(visible_actors.length),
    ...otherTags.slice(visible_tags.length),
  ];
  const extra_tag_count = hidden_tags.length;
  const extra_tag_title = hidden_tags.map((tag) => tag.name).join("、");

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
      className={`rounded-lg px-3 py-2 shadow-sm ${
        selected
          ? "bg-blue-50 ring-1 ring-blue-200"
          : "bg-white hover:bg-gray-50"
      }`}
      data-testid="video-list-row"
      data-selected={selected ? "true" : "false"}
    >
      <div className="flex items-center gap-3">
        <label className="flex shrink-0 items-center gap-1 text-xs text-gray-600">
          <input
            type="checkbox"
            checked={selected}
            onChange={() => onToggleSelect?.()}
            data-testid="video-list-row-select"
            aria-label={`選取 ${title}`}
          />
        </label>

        <div
          className="grid min-w-0 flex-1 cursor-pointer grid-cols-[auto_minmax(0,1fr)_auto] sm:grid-cols-[auto_minmax(0,1fr)_auto_auto] lg:grid-cols-[auto_minmax(0,1.4fr)_minmax(0,1.2fr)_minmax(0,1fr)_auto_auto] items-center gap-3"
          data-testid="video-list-row-open"
          onClick={() => onOpen?.()}
          onKeyDown={handle_open_key}
          role={onOpen ? "button" : undefined}
          tabIndex={onOpen ? 0 : undefined}
          aria-label={onOpen ? title : undefined}
        >
          <div
            className="h-12 w-20 shrink-0 overflow-hidden rounded bg-gray-200"
            data-testid="video-list-row-thumb"
          >
            {cover_url ? (
              <img
                src={cover_url}
                alt=""
                loading="lazy"
                decoding="async"
                className="h-full w-full object-cover"
                data-testid="video-list-row-cover"
                onError={() => set_cover_url(null)}
              />
            ) : (
              <div
                className="flex h-full w-full items-center justify-center text-gray-400 text-[10px]"
                data-testid="video-list-row-placeholder"
              >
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

          <div className="hidden min-w-0 lg:block">
            <span
              className="block truncate font-mono text-xs text-gray-500"
              data-testid="video-list-row-path"
              title={file.path}
            >
              {file.path}
            </span>
          </div>

          <div
            className="hidden min-w-0 flex-wrap items-center gap-1 lg:flex"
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
              <span
                className="text-[11px] text-gray-500"
                data-testid="video-list-row-extra-tags"
                title={extra_tag_title}
              >
                +{extra_tag_count}
              </span>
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
                {processing_label_with_scan_progress(
                  file.status,
                  scanPhashProgress
                )}
              </span>
            ) : (
              <span className="text-[11px] text-gray-400">就緒</span>
            )}
            {organized && (
              <span
                className="inline-flex h-4 w-4 items-center justify-center rounded-full bg-emerald-100 text-emerald-700"
                title="已整理"
                aria-label="已整理"
                data-testid="video-list-row-organized"
              >
                <svg
                  className="h-3 w-3"
                  viewBox="0 0 20 20"
                  fill="currentColor"
                  aria-hidden="true"
                >
                  <path
                    fillRule="evenodd"
                    d="M16.704 5.29a1 1 0 010 1.42l-7.25 7.25a1 1 0 01-1.42 0l-3.25-3.25a1 1 0 111.42-1.42l2.54 2.54 6.54-6.54a1 1 0 011.42 0z"
                    clipRule="evenodd"
                  />
                </svg>
              </span>
            )}
          </div>

          <div
            className="hidden min-w-[4.5rem] text-right sm:block text-[11px] tabular-nums text-gray-600"
            data-testid="video-list-row-media"
          >
            {[duration_label, resolution].filter(Boolean).join(" · ") || "—"}
          </div>
        </div>
      </div>

      {file.status !== "missing" && suspectedDuplicate && (
        <div
          className="mt-2 flex flex-wrap items-center gap-2 border-t border-orange-100 pt-2"
          data-testid="video-list-row-suspected"
          onClick={stop_row_nav}
        >
          <p className="text-xs text-orange-900">
            {suspectedDuplicate.distance === 0
              ? `與 #${suspectedDuplicate.keeperId} 畫面特徵相同`
              : `畫面特徵相近（差異 ${suspectedDuplicate.distance}／64）`}
            {" "}相對：
            <span
              className="ml-1 inline-block max-w-[12rem] truncate align-bottom"
              title={suspectedDuplicate.keeperPath}
            >
              {suspectedDuplicate.keeperPath.split(/[/\\]/).pop()}
            </span>
          </p>
          {onResolveSuspected && (
            <div className="flex gap-2">
              {/* An offline drive can turn the status into ready; then only 忽略 works */}
              {file.status === "suspected_duplicate" && (
                <button
                  type="button"
                  disabled={resolveBusy}
                  data-testid="video-list-row-confirm-duplicate"
                  onClick={(e) => {
                    stop_row_nav(e);
                    void onResolveSuspected(file.id, "confirm");
                  }}
                  className="px-2 py-1 text-xs bg-blue-600 text-white rounded hover:bg-blue-700 disabled:opacity-50"
                >
                  確認重複
                </button>
              )}
              <button
                type="button"
                disabled={resolveBusy}
                data-testid="video-list-row-ignore-duplicate"
                onClick={(e) => {
                  stop_row_nav(e);
                  void onResolveSuspected(file.id, "ignore");
                }}
                className="px-2 py-1 text-xs bg-gray-100 text-gray-800 rounded hover:bg-gray-200 disabled:opacity-50"
              >
                忽略
              </button>
            </div>
          )}
        </div>
      )}

      {file.status !== "missing" && pathCollision && (
        <div
          className="mt-2 flex flex-wrap items-center gap-2 border-t border-yellow-100 pt-2"
          data-testid="video-list-row-collision"
          onClick={stop_row_nav}
        >
          <p className="text-xs text-yellow-900">
            目的地已存在
            {pathCollision.occupantFileId != null
              ? `（媒體庫 #${pathCollision.occupantFileId}）`
              : ""}
            ：
            <span
              className="ml-1 inline-block max-w-[12rem] truncate align-bottom"
              title={pathCollision.desiredPath}
            >
              {pathCollision.desiredPath.split(/[/\\]/).pop()}
            </span>
          </p>
          {onResolvePathCollision && (
            <div className="flex flex-wrap gap-2">
              <button
                type="button"
                disabled={resolveBusy}
                data-testid="video-list-row-collision-suffix"
                onClick={(e) => {
                  stop_row_nav(e);
                  void onResolvePathCollision(
                    file.id,
                    "suffix",
                    pathCollision.desiredPath
                  );
                }}
                className="px-2 py-1 text-xs bg-blue-600 text-white rounded hover:bg-blue-700 disabled:opacity-50"
              >
                加後綴
              </button>
              <button
                type="button"
                disabled={resolveBusy}
                data-testid="video-list-row-collision-skip"
                onClick={(e) => {
                  stop_row_nav(e);
                  void onResolvePathCollision(
                    file.id,
                    "skip",
                    pathCollision.desiredPath
                  );
                }}
                className="px-2 py-1 text-xs bg-gray-100 text-gray-800 rounded hover:bg-gray-200 disabled:opacity-50"
              >
                跳過
              </button>
              <button
                type="button"
                disabled={resolveBusy}
                data-testid="video-list-row-collision-overwrite"
                onClick={(e) => {
                  stop_row_nav(e);
                  void onResolvePathCollision(
                    file.id,
                    "overwrite",
                    pathCollision.desiredPath
                  );
                }}
                className="px-2 py-1 text-xs bg-red-600 text-white rounded hover:bg-red-700 disabled:opacity-50"
              >
                覆蓋
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
