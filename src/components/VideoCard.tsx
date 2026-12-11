import { useEffect, useRef, useState } from "react";
import type { MouseEvent } from "react";
import type { FileWithMetadata, ScanPhashProgressEvent } from "../types";
import { split_actor_and_tags } from "../utils/fileDetail";
import { status_badge_class } from "../utils/fileStatus";
import { processing_label_with_scan_progress } from "../utils/scanPhashProgress";
import {
  cue_at_progress,
  idle_sprite_first_cell_style,
  load_sprite_preview,
  path_to_asset_url,
  scrub_background_style,
  should_show_idle_sprite_first_cell,
  sprite_path_from_stored,
  sprite_preview_should_load,
  type sprite_cue,
  type sprite_preview,
} from "../utils/spritePreview";
import {
  format_duration_seconds,
  is_organized,
  resolution_label,
  should_show_pending_marker,
  should_show_status_badge,
} from "../utils/videoCardMedia";

interface VideoCardProps {
  fileWithMetadata: FileWithMetadata;
  /** Open detail page (#132 route; card chrome polish is #131) */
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

export default function VideoCard({
  fileWithMetadata,
  onOpen,
  onResolveSuspected,
  onResolvePathCollision,
  resolveBusy = false,
  scanPhashProgress = null,
}: VideoCardProps) {
  const { file, metadata, tags, suspectedDuplicate, pathCollision } =
    fileWithMetadata;
  const media_ref = useRef<HTMLDivElement>(null);
  const tags_menu_ref = useRef<HTMLDivElement>(null);
  const [is_hovering, set_is_hovering] = useState(false);
  const [has_hovered, set_has_hovered] = useState(false);
  const [cover_url, set_cover_url] = useState<string | null>(null);
  const [idle_sprite_url, set_idle_sprite_url] = useState<string | null>(null);
  const [preview, set_preview] = useState<sprite_preview | null>(null);
  const [sprite_url, set_sprite_url] = useState<string | null>(null);
  const [active_cue, set_active_cue] = useState<sprite_cue | null>(null);
  const [scrub_progress, set_scrub_progress] = useState(0);
  const [preview_failed, set_preview_failed] = useState(false);
  const [tags_open, set_tags_open] = useState(false);

  const title = metadata?.title || file.path.split(/[/\\]/).pop() || "未知標題";
  const cover_image = metadata?.cover_image;
  const sprite_sheet_path = metadata?.sprite_sheet_path;
  const cover_present = !!cover_image;
  const show_idle_sprite = should_show_idle_sprite_first_cell(
    cover_present,
    sprite_sheet_path
  );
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
  const visible_actors = actors.slice(0, 2);
  const extra_actors = actors.slice(2);
  const extra_actor_count = extra_actors.length;
  const extra_actor_title = extra_actors.map((tag) => tag.name).join("、");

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

  // Idle first cell only needs the sibling jpg path no VTT fetch
  useEffect(() => {
    let cancelled = false;
    set_idle_sprite_url(null);
    if (!show_idle_sprite || !sprite_sheet_path) return;

    const jpg_path = sprite_path_from_stored(sprite_sheet_path);
    path_to_asset_url(jpg_path)
      .then((url) => {
        if (!cancelled) set_idle_sprite_url(url);
      })
      .catch(() => {
        if (!cancelled) set_idle_sprite_url(null);
      });

    return () => {
      cancelled = true;
    };
  }, [show_idle_sprite, sprite_sheet_path]);

  useEffect(() => {
    set_has_hovered(false);
    set_preview(null);
    set_sprite_url(null);
    set_active_cue(null);
    set_preview_failed(false);
  }, [sprite_sheet_path]);

  useEffect(() => {
    let cancelled = false;
    if (!sprite_preview_should_load(has_hovered, sprite_sheet_path)) {
      return;
    }
    if (!sprite_sheet_path) return;

    (async () => {
      try {
        const loaded = await load_sprite_preview(sprite_sheet_path);
        if (cancelled || !loaded) {
          if (!cancelled) set_preview_failed(true);
          return;
        }
        const url = await path_to_asset_url(loaded.sprite_path);
        if (cancelled) return;
        set_preview(loaded);
        set_sprite_url(url);
        set_active_cue(loaded.cues[0] || null);
      } catch {
        if (!cancelled) set_preview_failed(true);
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [has_hovered, sprite_sheet_path]);

  useEffect(() => {
    if (!tags_open) return;

    const on_pointer_down = (event: Event) => {
      const target = event.target as Node | null;
      if (!target) return;
      if (tags_menu_ref.current?.contains(target)) return;
      set_tags_open(false);
    };
    const on_key_down = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        set_tags_open(false);
      }
    };

    document.addEventListener("mousedown", on_pointer_down);
    document.addEventListener("keydown", on_key_down);
    return () => {
      document.removeEventListener("mousedown", on_pointer_down);
      document.removeEventListener("keydown", on_key_down);
    };
  }, [tags_open]);

  const update_scrub = (client_x: number) => {
    const el = media_ref.current;
    if (!el || !preview) return;
    const rect = el.getBoundingClientRect();
    if (rect.width <= 0) return;
    const progress = Math.min(1, Math.max(0, (client_x - rect.left) / rect.width));
    set_scrub_progress(progress);
    set_active_cue(cue_at_progress(preview, progress));
  };

  const handle_mouse_enter = (event: MouseEvent<HTMLDivElement>) => {
    set_is_hovering(true);
    set_has_hovered(true);
    if (preview && sprite_url && !preview_failed) {
      update_scrub(event.clientX);
    }
  };

  const handle_mouse_move = (event: MouseEvent<HTMLDivElement>) => {
    if (!is_hovering) return;
    if (preview && sprite_url && !preview_failed) {
      update_scrub(event.clientX);
    }
  };

  const handle_mouse_leave = () => {
    set_is_hovering(false);
    set_scrub_progress(0);
    if (preview?.cues[0]) set_active_cue(preview.cues[0]);
  };

  const format_file_size = (bytes: number): string => {
    if (bytes < 1024) return bytes + " B";
    if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(2) + " KB";
    if (bytes < 1024 * 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(2) + " MB";
    return (bytes / (1024 * 1024 * 1024)).toFixed(2) + " GB";
  };

  const show_sprite =
    is_hovering && !!preview && !!sprite_url && !!active_cue && !preview_failed;
  const display_sprite_url = sprite_url || idle_sprite_url;
  const stop_card_nav = (event: MouseEvent) => {
    event.stopPropagation();
  };

  return (
    <div
      className="bg-white rounded-lg shadow-md hover:shadow-lg transition-shadow cursor-pointer"
      data-testid="video-card"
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
      onMouseEnter={handle_mouse_enter}
      onMouseMove={handle_mouse_move}
      onMouseLeave={handle_mouse_leave}
    >
      <div
        ref={media_ref}
        className="relative aspect-video bg-gray-200 overflow-hidden rounded-t-lg"
        data-testid="video-card-media"
      >
        {display_sprite_url && (
          <img
            src={display_sprite_url}
            alt=""
            className="hidden"
            onError={() => {
              if (sprite_url) set_preview_failed(true);
              set_idle_sprite_url(null);
            }}
          />
        )}
        {show_sprite && preview && active_cue && sprite_url ? (
          <div
            className="absolute inset-0"
            style={scrub_background_style(preview, active_cue, sprite_url)}
            role="img"
            aria-label={`${title} 預覽`}
          />
        ) : cover_url ? (
          <img
            src={cover_url}
            alt={title}
            className="w-full h-full object-cover"
            onError={() => set_cover_url(null)}
          />
        ) : idle_sprite_url ? (
          <div
            className="absolute inset-0"
            style={idle_sprite_first_cell_style(idle_sprite_url)}
            role="img"
            aria-label={`${title} 封面預覽`}
          />
        ) : (
          <div className="w-full h-full flex items-center justify-center text-gray-400">
            <svg
              className="w-16 h-16"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
            >
              <path
                strokeLinecap="round"
                strokeLinejoin="round"
                strokeWidth={2}
                d="M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z"
              />
            </svg>
          </div>
        )}
        {show_status && (
          <span
            className={`absolute left-2 bottom-2 z-[1] px-2 py-0.5 text-xs rounded shadow ${status_badge_class(file.status)}`}
            data-testid="video-card-status"
            title={file.status}
          >
            {processing_label_with_scan_progress(file.status, scanPhashProgress)}
          </span>
        )}
        {resolution && (
          <span
            className="absolute right-2 top-2 z-[1] px-1.5 py-0.5 text-[11px] font-medium rounded bg-black/70 text-white"
            data-testid="video-card-resolution"
          >
            {resolution}
          </span>
        )}
        {duration_label && (
          <span
            className="absolute right-2 bottom-2 z-[1] px-1.5 py-0.5 text-[11px] font-medium rounded bg-black/70 text-white tabular-nums"
            data-testid="video-card-duration"
          >
            {duration_label}
          </span>
        )}
        {show_sprite && (
          <div className="absolute left-0 right-0 bottom-0 h-1 bg-black/30">
            <div
              className="h-full bg-white/90"
              style={{ width: `${scrub_progress * 100}%` }}
            />
          </div>
        )}
      </div>
      <div className="p-4">
        <div className="flex items-start justify-between gap-2 mb-1">
          <h3 className="font-semibold text-gray-900 truncate">{title}</h3>
          <div
            className="flex items-center gap-1.5 shrink-0"
            data-testid="video-card-markers"
          >
            {organized && (
              <span
                className="inline-flex h-5 w-5 items-center justify-center rounded-full bg-emerald-100 text-emerald-700"
                title="已整理"
                aria-label="已整理"
                data-testid="video-card-organized"
              >
                <svg
                  className="h-3.5 w-3.5"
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
            {pending_marker && (
              <span
                className="inline-flex h-2.5 w-2.5 rounded-full bg-amber-500"
                title="待處理／待複核"
                aria-label="待處理／待複核"
                data-testid="video-card-pending"
              />
            )}
          </div>
        </div>
        {metadata?.studio && (
          <p className="text-sm text-gray-600 truncate mb-1">
            {metadata.studio}
          </p>
        )}
        {metadata?.release_date && (
          <p className="text-xs text-gray-500 mb-2">
            {metadata.release_date}
          </p>
        )}
        {(visible_actors.length > 0 ||
          extra_actor_count > 0 ||
          otherTags.length > 0) && (
          <div className="flex flex-wrap items-center gap-1 mb-2">
            {visible_actors.map((tag) => (
              <span
                key={tag.id}
                className="px-2 py-1 bg-violet-100 text-violet-900 text-xs rounded"
                data-testid="video-card-actor"
              >
                {tag.name}
              </span>
            ))}
            {extra_actor_count > 0 && (
              <span
                className="px-2 py-1 bg-violet-50 text-violet-700 text-xs rounded"
                data-testid="video-card-extra-actors"
                title={extra_actor_title}
              >
                +{extra_actor_count}
              </span>
            )}
            {otherTags.length > 0 && (
              <div className="relative" ref={tags_menu_ref}>
                <button
                  type="button"
                  className="px-2 py-1 bg-gray-100 text-gray-700 text-xs rounded hover:bg-gray-200"
                  data-testid="video-card-tags-toggle"
                  aria-expanded={tags_open}
                  onClick={(event) => {
                    stop_card_nav(event);
                    set_tags_open((open) => !open);
                  }}
                >
                  標籤 +{otherTags.length}
                </button>
                {tags_open && (
                  <div
                    className="absolute left-0 z-20 mt-1 min-w-[10rem] max-w-[16rem] rounded border border-gray-200 bg-white p-2 shadow-lg"
                    data-testid="video-card-tags-popover"
                    onClick={stop_card_nav}
                  >
                    <ul className="flex flex-col gap-1">
                      {otherTags.map((tag) => (
                        <li
                          key={tag.id}
                          className="px-2 py-1 bg-blue-50 text-blue-800 text-xs rounded"
                        >
                          {tag.name}
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>
            )}
          </div>
        )}
        {fileWithMetadata.sourceIds &&
          fileWithMetadata.sourceIds.length > 0 && (
            <div className="flex flex-wrap gap-1 mb-2">
              {fileWithMetadata.sourceIds.map((row) => {
                const href = row.url || null;
                return href ? (
                  <a
                    key={`${row.source}-${row.remoteId}`}
                    href={href}
                    target="_blank"
                    rel="noreferrer"
                    className="px-2 py-0.5 bg-slate-100 text-slate-700 text-xs rounded hover:bg-slate-200"
                    title={row.remoteId}
                    onClick={stop_card_nav}
                  >
                    {row.source}
                  </a>
                ) : (
                  <span
                    key={`${row.source}-${row.remoteId}`}
                    className="px-2 py-0.5 bg-slate-100 text-slate-700 text-xs rounded"
                    title={row.remoteId}
                  >
                    {row.source}
                  </span>
                );
              })}
            </div>
          )}
        <p className="text-xs text-gray-500">{format_file_size(file.size)}</p>
        {file.status === "suspected_duplicate" && suspectedDuplicate && (
          <div className="mt-3 pt-3 border-t border-orange-100">
            <p className="text-xs text-orange-900 mb-2">
              {suspectedDuplicate.distance === 0
                ? `與 #${suspectedDuplicate.keeperId} 完全相同（exact 降級為疑似）`
                : `疑似重複（Hamming ${suspectedDuplicate.distance}）`}
              {" "}相對：
              <span className="block truncate" title={suspectedDuplicate.keeperPath}>
                {suspectedDuplicate.keeperPath.split(/[/\\]/).pop()}
              </span>
            </p>
            {onResolveSuspected && (
              <div className="flex gap-2">
                <button
                  type="button"
                  disabled={resolveBusy}
                  onClick={(e) => {
                    stop_card_nav(e);
                    void onResolveSuspected(file.id, "confirm");
                  }}
                  className="px-2 py-1 text-xs bg-orange-600 text-white rounded hover:bg-orange-700 disabled:opacity-50"
                >
                  確認重複
                </button>
                <button
                  type="button"
                  disabled={resolveBusy}
                  onClick={(e) => {
                    stop_card_nav(e);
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
        {file.status === "path_collision" && pathCollision && (
          <div className="mt-3 pt-3 border-t border-yellow-100">
            <p className="text-xs text-yellow-900 mb-2">
              目的地已存在
              {pathCollision.occupantFileId != null
                ? `（媒體庫 #${pathCollision.occupantFileId}）`
                : ""}
              ：
              <span
                className="block truncate"
                title={pathCollision.desiredPath}
              >
                {pathCollision.desiredPath.split(/[/\\]/).pop()}
              </span>
            </p>
            <p className="text-[11px] text-yellow-800/90 mb-2">
              若曾中斷覆寫，同目錄可能留下{" "}
              <code className="text-[10px]">.idam-bak</code>
              ；請手動刪除後再覆寫同一目的地，否則會擋住復原。
            </p>
            {onResolvePathCollision && (
              <div className="flex flex-wrap gap-2">
                <button
                  type="button"
                  disabled={resolveBusy}
                  onClick={(e) => {
                    stop_card_nav(e);
                    void onResolvePathCollision(
                      file.id,
                      "suffix",
                      pathCollision.desiredPath
                    );
                  }}
                  className="px-2 py-1 text-xs bg-yellow-600 text-white rounded hover:bg-yellow-700 disabled:opacity-50"
                >
                  加後綴
                </button>
                <button
                  type="button"
                  disabled={resolveBusy}
                  onClick={(e) => {
                    stop_card_nav(e);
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
                  onClick={(e) => {
                    stop_card_nav(e);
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
    </div>
  );
}
