import { useState, useEffect, useCallback } from "react";
import { getAllFiles, getFileDetail, listMetadataMergePending } from "../api";
import type { FileWithMetadata, MetadataMergePending } from "../types";
import { file_detail_as_with_metadata } from "../utils/fileDetail";
import { status_badge_class, status_label } from "../utils/fileStatus";
import { pending_badge_label } from "../utils/metadataMergeReview";
import { confirm_discard_changes } from "../utils/unsavedChanges";
import MetadataEditorPanel from "./MetadataEditorPanel";

export default function ManualOrganize() {
  const [files, setFiles] = useState<FileWithMetadata[]>([]);
  const [selectedFile, setSelectedFile] = useState<FileWithMetadata | null>(
    null
  );
  const [loading, setLoading] = useState(false);
  const [pendingAll, setPendingAll] = useState<MetadataMergePending[]>([]);

  const refreshPending = useCallback(async () => {
    try {
      const rows = await listMetadataMergePending(null);
      setPendingAll(rows);
    } catch (err) {
      console.error("Failed to load merge pending:", err);
    }
  }, []);

  const loadFiles = async (keepSelectedId?: number) => {
    try {
      setLoading(true);
      const data = await getAllFiles();
      setFiles(data);
      await refreshPending();
      if (keepSelectedId !== undefined) {
        const refreshed =
          data.find((f) => f.file.id === keepSelectedId) || null;
        setSelectedFile(refreshed);
      }
    } catch (err) {
      console.error("Failed to load files:", err);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void loadFiles();
  }, []);

  const reloadFile = async (
    fileId: number
  ): Promise<FileWithMetadata | null> => {
    const row = await getFileDetail(fileId);
    const refreshed = row && file_detail_as_with_metadata(row);
    setFiles((prev) =>
      refreshed
        ? prev.map((f) => (f.file.id === fileId ? refreshed : f))
        : prev.filter((f) => f.file.id !== fileId)
    );
    await refreshPending();
    // The user may have picked another file while this was loading
    setSelectedFile((current) =>
      current?.file.id === fileId ? refreshed : current
    );
    return refreshed;
  };

  const pendingCountFor = (fileId: number) =>
    pendingAll.filter((p) => p.fileId === fileId).length;

  if (loading && files.length === 0) {
    return (
      <div className="flex items-center justify-center h-64">
        <div className="text-gray-500">載入中...</div>
      </div>
    );
  }

  return (
    <div>
      <div className="flex items-center justify-between mb-4 gap-4 flex-wrap">
        <h2 className="text-xl font-semibold text-gray-900">手動整理</h2>
        {pendingAll.length > 0 ? (
          <span className="px-2 py-1 text-xs rounded bg-amber-100 text-amber-900">
            {pending_badge_label(pendingAll.length)}
          </span>
        ) : null}
      </div>
      <div className="grid gap-6 lg:grid-cols-2">
        <div>
          <h3 className="text-lg font-semibold mb-2">選擇檔案</h3>
          <div className="bg-white rounded-lg shadow max-h-80 lg:max-h-[75vh] overflow-y-auto">
            {files.map((file) => {
              const pendingN = pendingCountFor(file.file.id);
              return (
                <button
                  type="button"
                  key={file.file.id}
                  onClick={async () => {
                    if (
                      file.file.id === selectedFile?.file.id ||
                      (await confirm_discard_changes())
                    ) {
                      setSelectedFile(file);
                    }
                  }}
                  className={`block w-full p-3 text-left border-b hover:bg-gray-50 ${
                    selectedFile?.file.id === file.file.id
                      ? "bg-blue-50 border-blue-500"
                      : ""
                  }`}
                >
                  <div className="font-medium truncate">
                    {file.metadata?.title ||
                      file.file.path.split(/[/\\]/).pop()}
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
                </button>
              );
            })}
          </div>
        </div>
        <div>
          {selectedFile ? (
            <MetadataEditorPanel
              file={selectedFile}
              reloadFile={reloadFile}
              onReloaded={(file) => {
                setSelectedFile(file);
                void refreshPending();
              }}
            />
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
