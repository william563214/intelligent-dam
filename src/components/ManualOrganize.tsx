import { useState, useEffect, useCallback } from "react";
import {
  applyScrapeCandidate,
  getAllFiles,
  scrapeFile,
  updateFileMetadata,
  generatePreview,
  listMetadataMergePending,
  resolveMetadataMergePending,
  listFieldProvenance,
  unlockMetadataField,
  lockMetadataField,
  undoMetadataChangeBatchForFile,
} from "../api";
import type {
  FileWithMetadata,
  FieldProvenance,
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
  is_undo_conflict_error,
  merge_fields,
  pending_badge_label,
  provenance_for_field,
  undo_batch_rejected_message,
} from "../utils/metadataMergeReview";
import { scrape_result_needs_choice } from "../utils/scrapeCandidatePicker";
import ScrapeCandidatePicker from "./ScrapeCandidatePicker";

export default function ManualOrganize() {
  const [files, setFiles] = useState<FileWithMetadata[]>([]);
  const [selectedFile, setSelectedFile] = useState<FileWithMetadata | null>(null);
  const [loading, setLoading] = useState(false);
  const [scraping, setScraping] = useState(false);
  const [editing, setEditing] = useState(false);
  const [formData, setFormData] = useState<Partial<Metadata>>({});
  const [pendingAll, setPendingAll] = useState<MetadataMergePending[]>([]);
  const [provenance, setProvenance] = useState<FieldProvenance[]>([]);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [candidates, setCandidates] = useState<ScrapeCandidate[] | null>(null);

  const refreshPending = useCallback(async () => {
    try {
      const rows = await listMetadataMergePending(null);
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

  const loadFiles = async (keepSelectedId?: number) => {
    try {
      setLoading(true);
      const data = await getAllFiles();
      setFiles(data);
      await refreshPending();
      if (keepSelectedId !== undefined) {
        const refreshed = data.find((f) => f.file.id === keepSelectedId) || null;
        setSelectedFile(refreshed);
        if (refreshed) {
          await refreshProvenance(refreshed.file.id);
        }
      }
    } catch (err) {
      console.error("Failed to load files:", err);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadFiles();
  }, []);

  useEffect(() => {
    if (selectedFile?.metadata) {
      setFormData(selectedFile.metadata);
    } else if (selectedFile) {
      setFormData({
        file_id: selectedFile.file.id,
        title: null,
        studio: null,
        release_date: null,
        summary: null,
        cover_image: null,
        sprite_sheet_path: null,
        source_type: null,
      });
    }
    if (selectedFile) {
      void refreshProvenance(selectedFile.file.id);
    } else {
      setProvenance([]);
    }
  }, [selectedFile, refreshProvenance]);

  const selectedPending = selectedFile
    ? pendingAll.filter((p) => p.fileId === selectedFile.file.id)
    : [];

  const pendingCountFor = (fileId: number) =>
    pendingAll.filter((p) => p.fileId === fileId).length;

  const handleScrape = async () => {
    if (!selectedFile) return;

    try {
      setScraping(true);
      setCandidates(null);
      // 由 Rust 端讀取持久化設定（AVDC / StashDB / ThePornDB）
      const result = await scrapeFile(selectedFile.file.id);
      if (result.success && result.metadata) {
        setFormData(result.metadata);
        await loadFiles(selectedFile.file.id);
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
        await loadFiles(selectedFile.file.id);
        setStatusMessage("刮削找到多筆結果，請選擇一筆套用");
      } else {
        await loadFiles(selectedFile.file.id);
        alert(`刮削失敗: ${result.error || "未知錯誤"}`);
      }
    } catch (err) {
      alert(`刮削錯誤: ${err instanceof Error ? err.message : "未知錯誤"}`);
    } finally {
      setScraping(false);
    }
  };

  const handlePickCandidate = async (candidate: ScrapeCandidate) => {
    if (!selectedFile) return;
    try {
      setScraping(true);
      const result = await applyScrapeCandidate(selectedFile.file.id, candidate);
      if (result.success && result.metadata) {
        setCandidates(null);
        setFormData(result.metadata);
        await loadFiles(selectedFile.file.id);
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
      alert(`寫入錯誤: ${err instanceof Error ? err.message : "未知錯誤"}`);
    } finally {
      setScraping(false);
    }
  };

  const handleGeneratePreview = async () => {
    if (!selectedFile) return;

    try {
      setScraping(true);
      await generatePreview(selectedFile.file.id);
      await loadFiles(selectedFile.file.id);
      alert("預覽生成成功！");
    } catch (err) {
      alert(`生成預覽錯誤: ${err instanceof Error ? err.message : "未知錯誤"}`);
    } finally {
      setScraping(false);
    }
  };

  const handleSave = async () => {
    if (!selectedFile) return;

    try {
      setScraping(true);
      const metadata: Metadata = {
        file_id: selectedFile.file.id,
        title: formData.title || null,
        studio: formData.studio || null,
        release_date: formData.release_date || null,
        summary: formData.summary || null,
        cover_image: formData.cover_image || null,
        sprite_sheet_path: formData.sprite_sheet_path || null,
        source_type: formData.source_type || null,
      };
      await updateFileMetadata(selectedFile.file.id, metadata);
      await loadFiles(selectedFile.file.id);
      setEditing(false);
      setStatusMessage("儲存成功");
    } catch (err) {
      alert(`儲存錯誤: ${err instanceof Error ? err.message : "未知錯誤"}`);
    } finally {
      setScraping(false);
    }
  };

  const handleResolve = async (
    item: MetadataMergePending,
    action: "keep" | "adopt"
  ) => {
    if (!selectedFile) return;
    if (action === "adopt") {
      const locked = provenance_for_field(provenance, item.field)?.locked;
      if (!can_adopt_pending(locked, item.currentValue)) {
        alert(adopt_blocked_message(item.field));
        return;
      }
    }
    if (!window.confirm(confirm_resolve_message(action, item.field))) {
      return;
    }
    try {
      setScraping(true);
      await resolveMetadataMergePending(item.fileId, item.field, action);
      await loadFiles(selectedFile.file.id);
      setStatusMessage(
        action === "keep"
          ? `已保留「${field_label(item.field)}」現值`
          : `已採用「${field_label(item.field)}」建議值`
      );
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      // Stale pending is cleared server-side; reload so the UI drops it
      await loadFiles(selectedFile.file.id);
      alert(`複核失敗: ${message}`);
    } finally {
      setScraping(false);
    }
  };

  const handleToggleLock = async (field: string, currentlyLocked: boolean) => {
    if (!selectedFile) return;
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
      await refreshProvenance(selectedFile.file.id);
      await refreshPending();
    } catch (err) {
      alert(`鎖定操作失敗: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setScraping(false);
    }
  };

  const runUndoForFile = async () => {
    if (!selectedFile) return;
    try {
      setScraping(true);
      const id = await undoMetadataChangeBatchForFile(selectedFile.file.id);
      setStatusMessage(`已還原本檔變更批次 #${id}`);
      await loadFiles(selectedFile.file.id);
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

  const actorTags = (selectedFile?.tags || []).filter(
    (t) => (t.category || "").toLowerCase() === "actor"
  );
  const otherTags = (selectedFile?.tags || []).filter(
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

  if (loading && files.length === 0) {
    return (
      <div className="flex items-center justify-center h-64">
        <div className="text-gray-500">載入中...</div>
      </div>
    );
  }

  return (
    <div className="p-6">
      <div className="flex items-center justify-between mb-4 gap-4 flex-wrap">
        <h2 className="text-2xl font-bold text-gray-900">手動整理</h2>
        {pendingAll.length > 0 ? (
          <span className="px-2 py-1 text-xs rounded bg-amber-100 text-amber-900">
            {pending_badge_label(pendingAll.length)}
          </span>
        ) : null}
      </div>
      {statusMessage ? (
        <div className="mb-4 text-sm text-teal-800 bg-teal-50 border border-teal-100 rounded px-3 py-2">
          {statusMessage}
        </div>
      ) : null}
      <div className="grid grid-cols-2 gap-6">
        <div>
          <h3 className="text-lg font-semibold mb-2">選擇檔案</h3>
          <div className="bg-white rounded-lg shadow max-h-96 overflow-y-auto">
            {files.map((file) => {
              const pendingN = pendingCountFor(file.file.id);
              return (
                <div
                  key={file.file.id}
                  onClick={() => {
                    setSelectedFile(file);
                    setCandidates(null);
                  }}
                  className={`p-3 border-b cursor-pointer hover:bg-gray-50 ${
                    selectedFile?.file.id === file.file.id
                      ? "bg-blue-50 border-blue-500"
                      : ""
                  }`}
                >
                  <div className="font-medium truncate">
                    {file.metadata?.title || file.file.path.split(/[/\\]/).pop()}
                  </div>
                  <div className="text-sm text-gray-500 truncate">
                    {file.file.path}
                  </div>
                  <div className="text-xs text-gray-400 mt-1 flex items-center gap-2 flex-wrap">
                    <span
                      className={`px-2 py-0.5 rounded ${status_badge_class(file.file.status)}`}
                      title={file.file.status}
                    >
                      {status_label(file.file.status)}
                    </span>
                    {pendingN > 0 ? (
                      <span className="px-2 py-0.5 rounded bg-amber-100 text-amber-900">
                        {pending_badge_label(pendingN)}
                      </span>
                    ) : null}
                    {file.tags.length > 0 ? (
                      <span>標籤 {file.tags.length}</span>
                    ) : null}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
        <div>
          {selectedFile ? (
            <div className="space-y-4">
              {selectedPending.length > 0 ? (
                <div className="bg-amber-50 border border-amber-200 rounded-lg p-4 space-y-3">
                  <h3 className="text-lg font-semibold text-amber-950">
                    元資料複核（{selectedPending.length}）
                  </h3>
                  {selectedPending.map((item) => {
                    const locked = provenance_for_field(
                      provenance,
                      item.field
                    )?.locked;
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
                            className="px-3 py-1.5 text-sm bg-gray-600 text-white rounded hover:bg-gray-700 disabled:bg-gray-400"
                          >
                            保留現值
                          </button>
                          <button
                            type="button"
                            disabled={scraping || !adoptOk}
                            title={
                              adoptOk
                                ? undefined
                                : adopt_blocked_message(item.field)
                            }
                            onClick={() => handleResolve(item, "adopt")}
                            className="px-3 py-1.5 text-sm bg-teal-600 text-white rounded hover:bg-teal-700 disabled:bg-gray-400"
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
                        setFormData({ ...formData, title: e.target.value })
                      }
                      disabled={!editing}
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
                        setFormData({ ...formData, studio: e.target.value })
                      }
                      disabled={!editing}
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
                        setFormData({
                          ...formData,
                          release_date: e.target.value,
                        })
                      }
                      disabled={!editing}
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
                        setFormData({ ...formData, summary: e.target.value })
                      }
                      disabled={!editing}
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
                        setFormData({
                          ...formData,
                          cover_image: e.target.value,
                        })
                      }
                      disabled={!editing}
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
                          const href = row.url || null;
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
                          className="px-4 py-2 bg-blue-500 text-white rounded hover:bg-blue-600"
                        >
                          編輯
                        </button>
                        <button
                          onClick={handleScrape}
                          disabled={scraping}
                          className="px-4 py-2 bg-green-500 text-white rounded hover:bg-green-600 disabled:bg-gray-400"
                        >
                          {scraping ? "刮削中..." : "網路刮削"}
                        </button>
                        <button
                          onClick={handleGeneratePreview}
                          disabled={scraping}
                          className="px-4 py-2 bg-purple-500 text-white rounded hover:bg-purple-600 disabled:bg-gray-400"
                        >
                          {scraping ? "生成中..." : "生成預覽"}
                        </button>
                      </>
                    ) : (
                      <>
                        <button
                          onClick={handleSave}
                          disabled={scraping}
                          className="px-4 py-2 bg-blue-500 text-white rounded hover:bg-blue-600 disabled:bg-gray-400"
                        >
                          {scraping ? "儲存中..." : "儲存"}
                        </button>
                        <button
                          onClick={() => {
                            setEditing(false);
                            if (selectedFile?.metadata) {
                              setFormData(selectedFile.metadata);
                            }
                          }}
                          className="px-4 py-2 bg-gray-500 text-white rounded hover:bg-gray-600"
                        >
                          取消
                        </button>
                      </>
                    )}
                  </div>
                </div>
              </div>
            </div>
          ) : (
            <div className="bg-white rounded-lg shadow p-4 text-center text-gray-500">
              請選擇一個檔案進行編輯
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
