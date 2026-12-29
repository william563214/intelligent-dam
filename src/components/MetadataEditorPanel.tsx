import { useCallback, useEffect, useRef, useState } from "react";
import {
  applyScrapeCandidate,
  generatePreview,
  getScrapeChoicePending,
  listFieldProvenance,
  listMetadataMergePending,
  lockMetadataField,
  resolveMetadataMergePending,
  scrapeFile,
  unlockMetadataField,
  getUndoableMetadataBatch,
  undoMetadataChangeBatchForFile,
  updateFileMetadata,
} from "../api";
import type {
  FieldProvenance,
  FileWithMetadata,
  Metadata,
  MetadataMergePending,
  ScrapeCandidate,
  Tag,
} from "../types";
import { status_badge_class, status_label } from "../utils/fileStatus";
import {
  adopt_blocked_message,
  can_adopt_pending,
  confirm_resolve_message,
  display_pending_value,
  field_label,
  is_pending_stale_error,
  is_undo_conflict_error,
  merge_fields,
  pending_stale_message,
  provenance_for_field,
  undo_batch_rejected_message,
} from "../utils/metadataMergeReview";
import { safe_external_href } from "../utils/appRoute";
import { ask } from "../utils/ask";
import { useUnsavedChanges } from "../utils/unsavedChanges";
import { scrape_result_needs_choice } from "../utils/scrapeCandidatePicker";
import ScrapeCandidatePicker from "./ScrapeCandidatePicker";

interface MetadataEditorPanelProps {
  file: FileWithMetadata;
  onReloaded?: (file: FileWithMetadata) => void;
  reloadFile: (fileId: number) => Promise<FileWithMetadata | null>;
}

/** One editor per file: edits and late answers never reach the next file */
const single_candidate_message = "刮削結果的番號與檔名不同，請確認後再套用";

export default function MetadataEditorPanel(props: MetadataEditorPanelProps) {
  return <MetadataEditor key={props.file.file.id} {...props} />;
}

function MetadataEditor({
  file,
  onReloaded,
  reloadFile,
}: MetadataEditorPanelProps) {
  const [selectedFile, setSelectedFile] = useState<FileWithMetadata>(file);
  const [scraping, setScraping] = useState(false);
  const [editing, setEditing] = useState(false);
  /** Only what the user changed; the rest follows the library */
  const [edits, setEdits] = useState<Partial<Metadata>>({});
  const [saving, setSaving] = useState(false);
  useUnsavedChanges(
    Object.entries(edits).some(
      ([key, value]) =>
        (value || "") !== (selectedFile.metadata?.[key as keyof Metadata] || "")
    ),
    saving,
    edits
  );
  const formData: Partial<Metadata> = { ...selectedFile.metadata, ...edits };
  const [pendingAll, setPendingAll] = useState<MetadataMergePending[]>([]);
  const [provenance, setProvenance] = useState<FieldProvenance[]>([]);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [candidates, setCandidates] = useState<ScrapeCandidate[] | null>(null);

  const mounted_ref = useRef(true);
  useEffect(() => {
    mounted_ref.current = true;
    return () => {
      mounted_ref.current = false;
    };
  }, []);

  const refreshPending = useCallback(async (fileId: number) => {
    try {
      const rows = await listMetadataMergePending(fileId);
      setPendingAll(rows);
    } catch (err) {
      console.error("Failed to load merge pending:", err);
    }
  }, []);

  const refreshProvenance = useCallback(async (fileId: number) => {
    try {
      const rows = await listFieldProvenance(fileId);
      setProvenance(rows);
    } catch (err) {
      console.error("Failed to load provenance:", err);
      setProvenance([]);
    }
  }, []);

  const applyReloaded = useCallback(
    async (fileId: number) => {
      const refreshed = await reloadFile(fileId);
      if (!mounted_ref.current) {
        return refreshed;
      }
      if (refreshed) {
        setSelectedFile(refreshed);
        onReloaded?.(refreshed);
        await refreshProvenance(refreshed.file.id);
      }
      await refreshPending(fileId);
      return refreshed;
    },
    [onReloaded, refreshPending, refreshProvenance, reloadFile]
  );

  // Load durable multi-match parked by pipeline / prior scrape (#134)
  const file_id = file.file.id;
  useEffect(() => {
    let cancelled = false;
    void getScrapeChoicePending(file_id)
      .then((pending) => {
        if (cancelled) return;
        if (pending && pending.candidates.length > 0) {
          setCandidates(pending.candidates);
          setStatusMessage(
            pending.candidates.length > 1
              ? `此檔有未完成的多筆候選（來源 ${pending.source}）請挑選一筆`
              : single_candidate_message
          );
        }
      })
      .catch((err) => {
        console.error("Failed to load scrape choice pending:", err);
      });
    return () => {
      cancelled = true;
    };
  }, [file_id]);

  useEffect(() => {
    setSelectedFile(file);
  }, [file]);

  useEffect(() => {
    void refreshProvenance(selectedFile.file.id);
    void refreshPending(selectedFile.file.id);
  }, [selectedFile, refreshPending, refreshProvenance]);

  const selectedPending = pendingAll.filter(
    (p) => p.fileId === selectedFile.file.id
  );

  const handleScrape = async () => {
    try {
      setScraping(true);
      setCandidates(null);
      const result = await scrapeFile(selectedFile.file.id);
      if (result.success && result.metadata) {
        await applyReloaded(selectedFile.file.id);
        const pendingN = result.pending_count ?? 0;
        const filledN = result.filled_count ?? 0;
        if (pendingN > 0) {
          setStatusMessage(`刮削完成：補空 ${filledN} 欄，待複核 ${pendingN} 欄`);
        } else {
          setStatusMessage(`刮削成功！已補空 ${filledN} 欄`);
        }
      } else if (
        scrape_result_needs_choice(result) &&
        result.candidates &&
        result.candidates.length > 0
      ) {
        setCandidates(result.candidates);
        await applyReloaded(selectedFile.file.id);
        setStatusMessage(
          result.candidates.length > 1
            ? "刮削找到多筆結果，請選擇一筆套用"
            : single_candidate_message
        );
      } else {
        await applyReloaded(selectedFile.file.id);
        alert(`刮削失敗: ${result.error || "未知錯誤"}`);
      }
    } catch (err) {
      alert(`刮削錯誤: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setScraping(false);
    }
  };

  const handlePickCandidate = async (candidate: ScrapeCandidate) => {
    try {
      setScraping(true);
      const result = await applyScrapeCandidate(selectedFile.file.id, candidate);
      if (result.success && result.metadata) {
        setCandidates(null);
        await applyReloaded(selectedFile.file.id);
        const pendingN = result.pending_count ?? 0;
        const filledN = result.filled_count ?? 0;
        if (pendingN > 0) {
          setStatusMessage(
            `已套用所選結果：補空 ${filledN} 欄，待複核 ${pendingN} 欄`
          );
        } else {
          setStatusMessage(`已套用所選刮削結果（補空 ${filledN} 欄）`);
        }
      } else {
        alert(`寫入失敗: ${result.error || "未知錯誤"}`);
      }
    } catch (err) {
      alert(`寫入錯誤: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setScraping(false);
    }
  };

  const handleGeneratePreview = async () => {
    try {
      setScraping(true);
      await generatePreview(selectedFile.file.id);
      await applyReloaded(selectedFile.file.id);
      alert("預覽生成成功！");
    } catch (err) {
      alert(`生成預覽錯誤: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setScraping(false);
    }
  };

  const handleSave = async () => {
    try {
      setScraping(true);
      setSaving(true);
      // Scrapes and previews may have filled other fields since this file was loaded
      const latest = await reloadFile(selectedFile.file.id);
      if (!latest) {
        throw new Error("這個檔案已不在媒體庫");
      }
      const next: Partial<Metadata> = { ...latest.metadata, ...edits };
      await updateFileMetadata(selectedFile.file.id, {
        file_id: selectedFile.file.id,
        title: next.title || null,
        studio: next.studio || null,
        release_date: next.release_date || null,
        summary: next.summary || null,
        cover_image: next.cover_image || null,
        sprite_sheet_path: next.sprite_sheet_path || null,
        source_type: next.source_type || null,
      });
      await applyReloaded(selectedFile.file.id);
      setEdits({});
      setEditing(false);
      setStatusMessage("儲存成功");
    } catch (err) {
      alert(`儲存錯誤: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSaving(false);
      setScraping(false);
    }
  };

  const handleResolve = async (
    item: MetadataMergePending,
    action: "keep" | "adopt"
  ) => {
    if (action === "adopt") {
      const locked = provenance_for_field(provenance, item.field)?.locked;
      if (!can_adopt_pending(locked, item.currentValue)) {
        alert(adopt_blocked_message(item.field));
        return;
      }
    }
    if (!(await ask(confirm_resolve_message(action, item.field)))) {
      return;
    }
    try {
      setScraping(true);
      await resolveMetadataMergePending(item.fileId, item.field, action);
      await applyReloaded(selectedFile.file.id);
      setStatusMessage(
        action === "keep"
          ? `已保留「${field_label(item.field)}」現值`
          : `已採用「${field_label(item.field)}」建議值`
      );
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      await applyReloaded(selectedFile.file.id);
      if (is_pending_stale_error(message)) {
        const friendly = pending_stale_message();
        setStatusMessage(friendly);
        alert(friendly);
      } else {
        alert(`複核失敗: ${message}`);
      }
    } finally {
      setScraping(false);
    }
  };

  const handleToggleLock = async (field: string, currentlyLocked: boolean) => {
    try {
      setScraping(true);
      if (currentlyLocked) {
        await unlockMetadataField(selectedFile.file.id, field);
        setStatusMessage(
          `已解鎖「${field_label(field)}」（C1：解鎖不當下填入，下次刮削再處理）`
        );
      } else {
        await lockMetadataField(selectedFile.file.id, field);
        setStatusMessage(`已鎖定「${field_label(field)}」`);
      }
      // Pass reloaded object (#141 N-a) let selectedFile effect load provenance/pending once
      const refreshed = await reloadFile(selectedFile.file.id);
      if (refreshed && mounted_ref.current) {
        if (onReloaded) {
          onReloaded(refreshed);
        } else {
          setSelectedFile(refreshed);
        }
      }
    } catch (err) {
      alert(`鎖定操作失敗: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setScraping(false);
    }
  };

  const runUndoForFile = async () => {
    try {
      setScraping(true);
      const fileId = selectedFile.file.id;
      const batch = await getUndoableMetadataBatch(fileId);
      if (!batch) {
        setStatusMessage("沒有可還原的變更");
        return;
      }
      if (
        batch.fileCount > 1 &&
        !(await ask(
          `上一批變更同時改了 ${batch.fileCount} 部影片，還原會讓它們全部回到變更前。\n\n確定要還原嗎？`
        ))
      ) {
        return;
      }
      await undoMetadataChangeBatchForFile(fileId, batch.id);
      setStatusMessage(`已還原 ${batch.fileCount} 部影片的上一批變更`);
      await applyReloaded(fileId);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      if (is_undo_conflict_error(message)) {
        alert(undo_batch_rejected_message(message));
      } else {
        alert(`還原失敗: ${message}`);
      }
    } finally {
      setScraping(false);
    }
  };

  const actorTags = (selectedFile.tags || []).filter(
    (t) => (t.category || "").toLowerCase() === "actor"
  );
  const otherTags = (selectedFile.tags || []).filter(
    (t) => (t.category || "").toLowerCase() !== "actor"
  );

  const renderTagList = (items: Tag[], emptyLabel: string) => {
    if (items.length === 0) {
      return <span className="text-sm text-gray-400">{emptyLabel}</span>;
    }
    return (
      <div className="flex flex-wrap gap-1">
        {items.map((tag) => (
          <span
            key={tag.id}
            className="px-2 py-1 bg-blue-100 text-blue-800 text-xs rounded"
          >
            {tag.name}
          </span>
        ))}
      </div>
    );
  };

  const renderFieldLockControls = (field: string) => {
    const prov = provenance_for_field(provenance, field);
    const locked = prov?.locked ?? false;
    return (
      <div className="flex items-center gap-2 mt-1 text-xs text-gray-500">
        <span>
          {locked ? "已鎖定" : "未鎖定"}
          {prov ? ` · ${prov.origin}` : ""}
        </span>
        <button
          type="button"
          disabled={scraping}
          onClick={() => handleToggleLock(field, locked)}
          className="underline text-teal-700 disabled:text-gray-400"
        >
          {locked ? "解鎖" : "鎖定"}
        </button>
      </div>
    );
  };

  return (
    <div className="space-y-4">
      {statusMessage ? (
        <div className="text-sm text-teal-800 bg-teal-50 border border-teal-100 rounded px-3 py-2">
          {statusMessage}
        </div>
      ) : null}

      {selectedPending.length > 0 ? (
        <div className="bg-amber-50 border border-amber-200 rounded-lg p-4 space-y-3">
          <h3 className="text-lg font-semibold text-amber-950">
            元資料複核（{selectedPending.length}）
          </h3>
          {selectedPending.map((item) => {
            const locked = provenance_for_field(provenance, item.field)?.locked;
            const adoptOk = can_adopt_pending(locked, item.currentValue);
            return (
              <div
                key={item.id}
                className="bg-white rounded border border-amber-100 p-3 space-y-2"
              >
                <div className="font-medium">
                  {field_label(item.field)}
                  <span className="ml-2 text-xs text-gray-500">
                    來源 {item.proposedSource}
                  </span>
                </div>
                <div className="text-sm grid grid-cols-2 gap-2">
                  <div>
                    <div className="text-gray-500 text-xs">現值</div>
                    <div className="break-words">
                      {display_pending_value(item.currentValue)}
                    </div>
                  </div>
                  <div>
                    <div className="text-gray-500 text-xs">建議值</div>
                    <div className="break-words">
                      {display_pending_value(item.proposedValue)}
                    </div>
                  </div>
                </div>
                <div className="flex gap-2">
                  <button
                    type="button"
                    disabled={scraping}
                    onClick={() => handleResolve(item, "keep")}
                    className="btn"
                  >
                    保留現值
                  </button>
                  <button
                    type="button"
                    disabled={scraping || !adoptOk}
                    title={adoptOk ? undefined : adopt_blocked_message(item.field)}
                    onClick={() => handleResolve(item, "adopt")}
                    className="btn-primary"
                  >
                    採用建議
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      ) : null}

      <div>
        <div className="flex items-center justify-between mb-2">
          <h3 className="text-lg font-semibold">編輯元資料</h3>
          <button
            type="button"
            disabled={scraping}
            onClick={() => runUndoForFile()}
            className="px-3 py-1 text-sm border border-gray-300 rounded hover:bg-gray-50 disabled:text-gray-400"
          >
            還原本檔上一批
          </button>
        </div>
        <div className="bg-white rounded-lg shadow p-4 space-y-4">
          <div className="text-sm text-gray-600 flex items-center gap-2">
            <span>狀態:</span>
            <span
              className={`px-2 py-0.5 text-xs rounded ${status_badge_class(
                selectedFile.file.status
              )}`}
              title={selectedFile.file.status}
            >
              {status_label(selectedFile.file.status)}
            </span>
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              標題
            </label>
            <input
              type="text"
              value={formData.title || ""}
              onChange={(e) =>
                setEdits({ ...edits, title: e.target.value })
              }
              disabled={!editing || saving}
              className="w-full px-3 py-2 border border-gray-300 rounded-md disabled:bg-gray-100"
            />
            {renderFieldLockControls("title")}
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              製片
            </label>
            <input
              type="text"
              value={formData.studio || ""}
              onChange={(e) =>
                setEdits({ ...edits, studio: e.target.value })
              }
              disabled={!editing || saving}
              className="w-full px-3 py-2 border border-gray-300 rounded-md disabled:bg-gray-100"
            />
            {renderFieldLockControls("studio")}
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              發行日期
            </label>
            <input
              type="text"
              value={formData.release_date || ""}
              onChange={(e) =>
                setEdits({
                  ...edits,
                  release_date: e.target.value,
                })
              }
              disabled={!editing || saving}
              className="w-full px-3 py-2 border border-gray-300 rounded-md disabled:bg-gray-100"
            />
            {renderFieldLockControls("release_date")}
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              簡介
            </label>
            <textarea
              value={formData.summary || ""}
              onChange={(e) =>
                setEdits({ ...edits, summary: e.target.value })
              }
              disabled={!editing || saving}
              rows={4}
              className="w-full px-3 py-2 border border-gray-300 rounded-md disabled:bg-gray-100"
            />
            {renderFieldLockControls("summary")}
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              封面圖片 URL
            </label>
            <input
              type="text"
              value={formData.cover_image || ""}
              onChange={(e) =>
                setEdits({
                  ...edits,
                  cover_image: e.target.value,
                })
              }
              disabled={!editing || saving}
              className="w-full px-3 py-2 border border-gray-300 rounded-md disabled:bg-gray-100"
            />
            {renderFieldLockControls("cover_image")}
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              演員
            </label>
            {renderTagList(actorTags, "尚無演員")}
            {renderFieldLockControls("actors")}
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              標籤
            </label>
            {renderTagList(otherTags, "尚無標籤")}
            {renderFieldLockControls("tags")}
          </div>
          <div>
            <label className="block text-sm font-medium text-gray-700 mb-1">
              來源 ID
            </label>
            {selectedFile.sourceIds && selectedFile.sourceIds.length > 0 ? (
              <ul className="space-y-1 text-sm">
                {selectedFile.sourceIds.map((row) => {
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
              <p className="text-sm text-gray-400">尚無來源 ID</p>
            )}
          </div>
          <div className="text-xs text-gray-500">
            可鎖定欄位：{merge_fields.map(field_label).join("、")}
          </div>
          {candidates && candidates.length > 0 ? (
            <ScrapeCandidatePicker
              candidates={candidates}
              busy={scraping}
              onSelect={(c) => void handlePickCandidate(c)}
              onCancel={() => setCandidates(null)}
            />
          ) : null}
          <div className="flex space-x-2 flex-wrap gap-y-2">
            {!editing ? (
              <>
                <button
                  onClick={() => setEditing(true)}
                  className="btn"
                >
                  編輯
                </button>
                <button
                  onClick={handleScrape}
                  disabled={scraping}
                  className="btn"
                >
                  {scraping ? "刮削中..." : "網路刮削"}
                </button>
                <button
                  onClick={handleGeneratePreview}
                  disabled={scraping}
                  className="btn"
                >
                  {scraping ? "生成中..." : "生成預覽"}
                </button>
              </>
            ) : (
              <>
                <button
                  onClick={handleSave}
                  disabled={scraping}
                  className="btn-primary"
                >
                  {scraping ? "儲存中..." : "儲存"}
                </button>
                <button
                  onClick={() => {
                    setEditing(false);
                    setEdits({});
                  }}
                  className="btn"
                >
                  取消
                </button>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
