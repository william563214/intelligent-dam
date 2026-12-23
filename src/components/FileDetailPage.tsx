import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  getFileDetail,
  openWithDefaultPlayer,
  revealInExplorer,
  setFileRating,
} from "../api";
import type { FileDetail, FileWithMetadata, Tag } from "../types";
import {
  file_detail_missing_message,
  format_app_route,
  navigate_app_route,
  safe_external_href,
  type FileDetailTab,
} from "../utils/appRoute";
import { status_badge_class, status_label } from "../utils/fileStatus";
import {
  builtin_player_placeholder,
  display_title,
  file_detail_as_with_metadata,
  file_detail_tab_options,
  format_file_size,
  format_last_played_at,
  format_play_count,
  local_time,
  open_with_default_player_label,
  open_with_default_player_title,
  organize_batch_label,
  rating_clear_label,
  rating_stars,
  reveal_in_explorer_label,
  reveal_in_explorer_title,
  split_actor_and_tags,
} from "../utils/fileDetail";
import {
  default_library_filter_draft,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";
import { path_to_asset_url } from "../utils/spritePreview";
import MetadataEditorPanel from "./MetadataEditorPanel";
import { format_duration_seconds } from "../utils/videoCardMedia";

interface FileDetailPageProps {
  fileId: number;
  detailTab: FileDetailTab;
  library: LibraryFilterDraft;
}

export default function FileDetailPage({
  fileId,
  detailTab,
  library,
}: FileDetailPageProps) {
  const [detail, setDetail] = useState<FileDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [missing, setMissing] = useState(false);
  const [coverUrl, setCoverUrl] = useState<string | null>(null);
  const [copyMessage, setCopyMessage] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionBusy, setActionBusy] = useState<"open" | "reveal" | null>(null);
  const [ratingBusy, setRatingBusy] = useState(false);
  const detail_request_id = useRef(0);
  const shown_id = useRef(fileId);
  shown_id.current = fileId;
  // Once opened, the editor stays so unsaved edits survive a look at another tab
  const edited_id = useRef<number | null>(null);
  if (detailTab === "metadata") edited_id.current = fileId;

  const loadDetail = useCallback(async () => {
    const request_id = detail_request_id.current + 1;
    detail_request_id.current = request_id;
    try {
      setLoading(true);
      setError(null);
      setMissing(false);
      const row = await getFileDetail(fileId);
      if (request_id !== detail_request_id.current) {
        return null;
      }
      if (!row) {
        setDetail(null);
        setMissing(true);
        return null;
      }
      setDetail(row);
      return row;
    } catch (err) {
      if (request_id !== detail_request_id.current) {
        return null;
      }
      setDetail(null);
      setError(err instanceof Error ? err.message : String(err));
      return null;
    } finally {
      if (request_id === detail_request_id.current) {
        setLoading(false);
      }
    }
  }, [fileId]);

  useEffect(() => {
    void loadDetail();
  }, [loadDetail]);

  const editor_file = useMemo(
    () => (detail ? file_detail_as_with_metadata(detail) : null),
    [detail]
  );

  useEffect(() => {
    let cancelled = false;
    const cover = detail?.metadata?.cover_image;
    setCoverUrl(null);
    if (!cover) return;
    path_to_asset_url(cover)
      .then((url) => {
        if (!cancelled) setCoverUrl(url);
      })
      .catch(() => {
        if (!cancelled) setCoverUrl(cover);
      });
    return () => {
      cancelled = true;
    };
  }, [detail?.metadata?.cover_image]);

  const goLibrary = (patch?: Partial<LibraryFilterDraft>) => {
    navigate_app_route({
      kind: "tab",
      tab: "browser",
      library: { ...library, ...patch, page: patch?.page ?? library.page },
    });
  };

  const setTab = (tab: FileDetailTab) => {
    navigate_app_route(
      {
        kind: "file",
        fileId,
        detailTab: tab,
        library,
      },
      true
    );
  };

  const reloadFile = async (id: number): Promise<FileWithMetadata | null> => {
    const row = await getFileDetail(id);
    // The user may have gone to another file meanwhile
    if (id === shown_id.current) {
      setMissing(!row);
      setDetail(row);
    }
    return row && file_detail_as_with_metadata(row);
  };

  const copyPath = async () => {
    if (!detail) return;
    try {
      await navigator.clipboard.writeText(detail.file.path);
      setCopyMessage("已複製路徑");
    } catch {
      setCopyMessage("複製失敗");
    }
  };

  const runOpenWithDefaultPlayer = async () => {
    if (!detail || actionBusy) return;
    setActionBusy("open");
    setActionError(null);
    try {
      await openWithDefaultPlayer(detail.file.id);
      await reloadFile(detail.file.id);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setActionBusy(null);
    }
  };

  const runRevealInExplorer = async () => {
    if (!detail || actionBusy) return;
    setActionBusy("reveal");
    setActionError(null);
    try {
      await revealInExplorer(detail.file.id);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setActionBusy(null);
    }
  };

  const runSetRating = async (next: number | null) => {
    if (!detail || ratingBusy) return;
    const current = detail.file.rating ?? null;
    const value = next != null && next === current ? null : next;
    setRatingBusy(true);
    setActionError(null);
    try {
      await setFileRating(detail.file.id, value);
      setDetail((prev) =>
        prev?.file.id === detail.file.id
          ? { ...prev, file: { ...prev.file, rating: value } }
          : prev
      );
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setRatingBusy(false);
    }
  };

  if (loading) {
    return (
      <div className="flex items-center justify-center h-64">
        <div className="text-gray-500">載入中...</div>
      </div>
    );
  }

  if (missing) {
    return (
      <div className="space-y-4">
        <button
          type="button"
          onClick={() => goLibrary()}
          className="text-sm text-blue-600 hover:underline"
        >
          ← 返回片庫
        </button>
        <div className="bg-white rounded-lg shadow p-6 text-gray-700">
          {file_detail_missing_message(fileId)}
        </div>
      </div>
    );
  }

  if (error || !detail) {
    return (
      <div className="space-y-4">
        <button
          type="button"
          onClick={() => goLibrary()}
          className="text-sm text-blue-600 hover:underline"
        >
          ← 返回片庫
        </button>
        <div className="bg-white rounded-lg shadow p-6 text-red-600">
          {error || "載入失敗"}
        </div>
      </div>
    );
  }

  const { actors, otherTags } = split_actor_and_tags(detail.tags || []);
  const title = display_title(detail);
  const batchLabel = organize_batch_label(
    detail.lastOrganizeBatchId,
    detail.lastOrganizeBatchAt
  );

  const renderClickableTag = (
    tag: Tag,
    onClick: () => void,
    className: string
  ) => (
    <button
      key={tag.id}
      type="button"
      onClick={onClick}
      className={className}
      title={`以「${tag.name}」篩選片庫`}
    >
      {tag.name}
    </button>
  );

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between gap-4 flex-wrap">
        <button
          type="button"
          onClick={() => goLibrary()}
          className="text-sm text-blue-600 hover:underline"
        >
          ← 返回片庫
        </button>
        <span
          className={`px-2 py-0.5 text-xs rounded ${status_badge_class(
            detail.file.status
          )}`}
          title={detail.file.status}
        >
          {status_label(detail.file.status)}
        </span>
      </div>

      <div className="border-b flex gap-4 flex-wrap">
        {file_detail_tab_options.map((opt) => (
          <button
            key={opt.value}
            type="button"
            onClick={() => setTab(opt.value)}
            className={`py-2 px-1 border-b-2 text-sm font-medium ${
              detailTab === opt.value
                ? "border-blue-500 text-blue-600"
                : "border-transparent text-gray-500 hover:text-gray-700"
            }`}
          >
            {opt.label}
          </button>
        ))}
      </div>

      {detailTab === "overview" && (
        <div className="grid items-start gap-6 xl:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
          <div className="space-y-4">
            <div className="bg-gray-100 rounded-lg overflow-hidden aspect-video flex items-center justify-center relative">
              {coverUrl ? (
                <img
                  src={coverUrl}
                  alt={title}
                  className="w-full h-full object-contain bg-gray-900"
                />
              ) : (
                <div className="text-gray-400 text-sm p-6 text-center">
                  {builtin_player_placeholder}
                </div>
              )}
              {coverUrl ? (
                <div className="absolute bottom-2 left-2 right-2 text-xs text-white bg-black/70 rounded px-2 py-1">
                  {builtin_player_placeholder}
                </div>
              ) : null}
            </div>

            <div className="flex flex-wrap gap-2 items-center">
              <button
                type="button"
                disabled={actionBusy !== null}
                title={open_with_default_player_title}
                onClick={() => void runOpenWithDefaultPlayer()}
                className="btn-primary"
              >
                {actionBusy === "open"
                  ? "開啟中..."
                  : open_with_default_player_label}
              </button>
              <button
                type="button"
                disabled={actionBusy !== null}
                title={reveal_in_explorer_title}
                onClick={() => void runRevealInExplorer()}
                className="btn"
              >
                {actionBusy === "reveal"
                  ? "開啟總管中..."
                  : reveal_in_explorer_label}
              </button>
            </div>
            {actionError ? (
              <div
                role="alert"
                className="text-sm text-red-600 bg-red-50 border border-red-100 rounded px-3 py-2"
              >
                {actionError}
              </div>
            ) : null}
          </div>

          <div className="bg-white rounded-lg shadow p-4 space-y-3">
            <h2 className="text-xl font-semibold text-gray-900">{title}</h2>
            <div className="space-y-2">
              <div className="text-sm text-gray-500">評分</div>
              <div
                className="flex flex-wrap items-center gap-1"
                role="group"
                aria-label="影片評分"
              >
                {rating_stars.map((star) => {
                  const active =
                    detail.file.rating != null && star <= detail.file.rating;
                  return (
                    <button
                      key={star}
                      type="button"
                      disabled={ratingBusy || actionBusy !== null}
                      aria-label={`${star} 星`}
                      aria-pressed={detail.file.rating === star}
                      title={
                        detail.file.rating === star
                          ? "再次點擊可清除評分"
                          : `設為 ${star} 星`
                      }
                      onClick={() => void runSetRating(star)}
                      className={`h-8 w-8 text-lg leading-none rounded ${
                        active
                          ? "text-amber-600"
                          : "text-gray-400 hover:text-amber-600"
                      } disabled:opacity-50 disabled:cursor-not-allowed`}
                    >
                      ★
                    </button>
                  );
                })}
                <button
                  type="button"
                  disabled={
                    ratingBusy ||
                    actionBusy !== null ||
                    detail.file.rating == null
                  }
                  onClick={() => void runSetRating(null)}
                  className="ml-2 px-2 py-1 text-xs text-gray-600 bg-gray-100 rounded hover:bg-gray-200 disabled:opacity-50 disabled:cursor-not-allowed"
                >
                  {rating_clear_label}
                </button>
              </div>
              <p className="text-sm text-gray-700">
                播放次數：{format_play_count(detail.file.play_count)}
              </p>
              <p className="text-sm text-gray-700">
                上次觀看：
                {format_last_played_at(detail.file.last_played_at)}
              </p>
            </div>
            {detail.metadata?.studio ? (
              <p className="text-sm text-gray-700">
                廠商：
                <button
                  type="button"
                  className="ml-1 text-blue-600 hover:underline"
                  onClick={() =>
                    goLibrary({
                      ...default_library_filter_draft(library.pageSize),
                      studio: detail.metadata?.studio || "",
                      page: 1,
                    })
                  }
                >
                  {detail.metadata.studio}
                </button>
              </p>
            ) : (
              <p className="text-sm text-gray-400">廠商：—</p>
            )}
            <p className="text-sm text-gray-700">
              日期：{detail.metadata?.release_date || "—"}
            </p>
            <div>
              <div className="text-sm text-gray-500 mb-1">演員</div>
              {actors.length > 0 ? (
                <div className="flex flex-wrap gap-1">
                  {actors.map((tag) =>
                    renderClickableTag(
                      tag,
                      () =>
                        goLibrary({
                          ...default_library_filter_draft(library.pageSize),
                          tagIds: [tag.id],
                          page: 1,
                        }),
                      "px-2 py-1 bg-gray-100 text-gray-800 text-xs rounded hover:bg-gray-200"
                    )
                  )}
                </div>
              ) : (
                <span className="text-sm text-gray-400">—</span>
              )}
            </div>
            <div>
              <div className="text-sm text-gray-500 mb-1">標籤</div>
              {otherTags.length > 0 ? (
                <div className="flex flex-wrap gap-1">
                  {otherTags.map((tag) =>
                    renderClickableTag(
                      detail.aiTagIds?.includes(tag.id)
                        ? { ...tag, name: `${tag.name}（AI）` }
                        : tag,
                      () =>
                        goLibrary({
                          ...default_library_filter_draft(library.pageSize),
                          tagIds: [tag.id],
                          page: 1,
                        }),
                      "px-2 py-1 bg-gray-100 text-gray-800 text-xs rounded hover:bg-gray-200"
                    )
                  )}
                </div>
              ) : (
                <span className="text-sm text-gray-400">—</span>
              )}
            </div>
            <div>
              <div className="text-sm text-gray-500 mb-1">說明</div>
              <p className="text-sm text-gray-800 whitespace-pre-wrap">
                {detail.metadata?.summary || "—"}
              </p>
            </div>
            <div>
              <div className="text-sm text-gray-500 mb-1">來源連結</div>
              {detail.sourceIds && detail.sourceIds.length > 0 ? (
                <ul className="space-y-1 text-sm">
                  {detail.sourceIds.map((row) => {
                    const href = safe_external_href(row.url);
                    return (
                      <li key={`${row.source}-${row.remoteId}`}>
                        <span className="text-gray-600">{row.source}: </span>
                        {href ? (
                          <a
                            href={href}
                            target="_blank"
                            rel="noreferrer"
                            className="text-teal-700 underline break-all"
                          >
                            {row.remoteId}
                          </a>
                        ) : (
                          <span className="font-mono break-all">
                            {row.remoteId}
                          </span>
                        )}
                      </li>
                    );
                  })}
                </ul>
              ) : (
                <span className="text-sm text-gray-400">—</span>
              )}
            </div>
          </div>
        </div>
      )}

      {detailTab === "file" && (
        <div className="bg-white rounded-lg shadow p-4 space-y-3">
          <div>
            <div className="text-sm text-gray-500 mb-1">路徑</div>
            <div className="flex items-start gap-2 flex-wrap">
              <code className="text-sm break-all flex-1">
                {detail.file.path}
              </code>
              <button
                type="button"
                onClick={() => void copyPath()}
                className="px-2 py-1 text-xs bg-gray-100 rounded hover:bg-gray-200"
              >
                複製路徑
              </button>
            </div>
            {copyMessage ? (
              <p className="text-xs text-teal-700 mt-1">{copyMessage}</p>
            ) : null}
          </div>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3 text-sm">
            <div>
              <div className="text-gray-500">大小</div>
              <div>{format_file_size(detail.file.size)}</div>
            </div>
            <div>
              <div className="text-gray-500">狀態</div>
              <div>{status_label(detail.file.status)}</div>
            </div>
            <div>
              <div className="text-gray-500">phash</div>
              <div className="font-mono break-all">
                {detail.file.phash || "—"}
              </div>
            </div>
            <div>
              <div className="text-gray-500">匯入時間</div>
              <div>
                {detail.file.created_at
                  ? local_time(detail.file.created_at)
                  : "—"}
              </div>
            </div>
            <div>
              <div className="text-gray-500">整理時間</div>
              <div>
                {detail.organizedAt ? local_time(detail.organizedAt) : "—"}
              </div>
            </div>
            <div>
              <div className="text-gray-500">整理批次</div>
              <div>{batchLabel || "—"}</div>
            </div>
            <div>
              <div className="text-gray-500">時長</div>
              <div>{format_duration_seconds(detail.file.duration) || "—"}</div>
            </div>
            <div>
              <div className="text-gray-500">解析度</div>
              <div>
                {detail.file.width && detail.file.height
                  ? `${detail.file.width}×${detail.file.height}`
                  : "—"}
              </div>
            </div>
            <div>
              <div className="text-gray-500">編碼</div>
              <div>
                {[detail.file.video_codec, detail.file.audio_codec]
                  .filter(Boolean)
                  .join("／") || "—"}
              </div>
            </div>
          </div>
        </div>
      )}

      {edited_id.current === fileId && editor_file && (
        <div hidden={detailTab !== "metadata"}>
          <MetadataEditorPanel
            file={editor_file}
            reloadFile={reloadFile}
            onReloaded={(item) => {
              setDetail((prev) =>
                prev?.file.id === item.file.id ? { ...prev, ...item } : prev
              );
            }}
          />
        </div>
      )}
    </div>
  );
}

/** Exported for static markup tests */
export function file_detail_hash(fileId: number, tab?: FileDetailTab): string {
  return format_app_route({
    kind: "file",
    fileId,
    detailTab: tab || "overview",
    library: default_library_filter_draft(),
  });
}
