import { useMemo, useState } from "react";
import type {
  BatchEditFilesMetadataRequest,
  CollectionEditMode,
  StudioEditMode,
  Tag,
} from "../types";
import {
  batch_edit_has_active_op,
  collection_mode_label,
  handle_confirm_batch_edit,
  studio_mode_label,
  summarize_batch_edit_changes,
} from "../utils/batchEditConfirm";

interface BatchMetadataEditDialogProps {
  fileIds: number[];
  availableTags: Tag[];
  availableStudios: string[];
  busy?: boolean;
  onSubmit: (request: BatchEditFilesMetadataRequest) => Promise<void>;
  onClose: () => void;
}

const collection_modes: CollectionEditMode[] = [
  "keep",
  "add",
  "remove",
  "replace",
];
const studio_modes: StudioEditMode[] = ["keep", "set", "clear"];

function parse_name_list(raw: string): string[] {
  return raw
    .split(/[,，\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function unique_sorted(names: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const name of names) {
    const key = name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(name);
  }
  return out.sort((a, b) => a.localeCompare(b, "zh-Hant"));
}

export default function BatchMetadataEditDialog({
  fileIds,
  availableTags,
  availableStudios,
  busy = false,
  onSubmit,
  onClose,
}: BatchMetadataEditDialogProps) {
  const [tagsMode, setTagsMode] = useState<CollectionEditMode>("keep");
  const [actorsMode, setActorsMode] = useState<CollectionEditMode>("keep");
  const [studioMode, setStudioMode] = useState<StudioEditMode>("keep");
  const [tagsInput, setTagsInput] = useState("");
  const [actorsInput, setActorsInput] = useState("");
  const [studioValue, setStudioValue] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [step, setStep] = useState<"edit" | "confirm">("edit");

  const tag_suggestions = useMemo(
    () =>
      unique_sorted(
        availableTags
          .filter((t) => (t.category || "").toLowerCase() === "tag")
          .map((t) => t.name)
      ),
    [availableTags]
  );
  const actor_suggestions = useMemo(
    () =>
      unique_sorted(
        availableTags
          .filter((t) => (t.category || "").toLowerCase() === "actor")
          .map((t) => t.name)
      ),
    [availableTags]
  );
  const studio_suggestions = useMemo(
    () => unique_sorted(availableStudios),
    [availableStudios]
  );

  const draft_request = useMemo((): BatchEditFilesMetadataRequest => {
    return {
      fileIds: [...fileIds],
      tags: {
        mode: tagsMode,
        names: parse_name_list(tagsInput),
      },
      actors: {
        mode: actorsMode,
        names: parse_name_list(actorsInput),
      },
      studio: {
        mode: studioMode,
        value: studioMode === "set" ? studioValue : null,
      },
    };
  }, [fileIds, tagsMode, actorsMode, studioMode, tagsInput, actorsInput, studioValue]);

  const change_lines = useMemo(
    () => summarize_batch_edit_changes(draft_request),
    [draft_request]
  );

  const validate_edit = (): string | null => {
    if (fileIds.length === 0) return "尚未選取任何影片";
    if (!batch_edit_has_active_op(draft_request)) {
      return "請至少設定一項變更（標籤／演員／廠商）";
    }
    if (
      (tagsMode === "add" || tagsMode === "remove") &&
      parse_name_list(tagsInput).length === 0
    ) {
      return "標籤新增／移除需要至少一個名稱";
    }
    if (
      (actorsMode === "add" || actorsMode === "remove") &&
      parse_name_list(actorsInput).length === 0
    ) {
      return "演員新增／移除需要至少一個名稱";
    }
    return null;
  };

  const go_confirm = () => {
    const msg = validate_edit();
    if (msg) {
      setError(msg);
      return;
    }
    setError(null);
    setStep("confirm");
  };

  const submit = async () => {
    const msg = validate_edit();
    if (msg) {
      setError(msg);
      setStep("edit");
      return;
    }
    const ok = await handle_confirm_batch_edit(fileIds.length, change_lines);
    if (!ok) return;
    try {
      setError(null);
      await onSubmit(draft_request);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
      setStep("edit");
    }
  };

  const append_name = (
    current: string,
    name: string,
    setter: (v: string) => void
  ) => {
    const existing = parse_name_list(current);
    if (existing.some((n) => n.toLowerCase() === name.toLowerCase())) return;
    setter(existing.concat(name).join(", "));
  };

  return (
    <div
      className="fixed inset-0 z-40 flex items-center justify-center bg-black/40 p-4"
      role="dialog"
      aria-modal="true"
      aria-labelledby="batch-edit-title"
      data-testid="batch-metadata-edit-dialog"
    >
      <div className="max-h-[90vh] w-full max-w-2xl overflow-y-auto rounded-lg bg-white p-5 shadow-xl">
        <div className="mb-4 flex items-start justify-between gap-3">
          <div>
            <h2 id="batch-edit-title" className="text-lg font-semibold text-gray-900">
              批次編輯
            </h2>
            <p className="mt-1 text-sm text-gray-600">
              已選 {fileIds.length} 部影片。未變更的欄位保持「不動」，不會改鎖定狀態。
            </p>
          </div>
          <button
            type="button"
            onClick={onClose}
            disabled={busy}
            className="rounded px-2 py-1 text-sm text-gray-500 hover:bg-gray-100 disabled:opacity-50"
            data-testid="batch-edit-close"
          >
            關閉
          </button>
        </div>

        {step === "edit" ? (
          <div className="space-y-5">
            <section data-testid="batch-edit-tags-section">
              <h3 className="mb-2 text-sm font-medium text-gray-800">標籤</h3>
              <div className="mb-2 flex flex-wrap gap-2">
                {collection_modes.map((mode) => (
                  <label
                    key={mode}
                    className="inline-flex items-center gap-1 text-sm text-gray-700"
                  >
                    <input
                      type="radio"
                      name="tags-mode"
                      value={mode}
                      checked={tagsMode === mode}
                      onChange={() => setTagsMode(mode)}
                      data-testid={`batch-edit-tags-mode-${mode}`}
                    />
                    {collection_mode_label(mode)}
                  </label>
                ))}
              </div>
              {tagsMode !== "keep" && (
                <>
                  <input
                    type="text"
                    value={tagsInput}
                    onChange={(e) => setTagsInput(e.target.value)}
                    placeholder="以逗號分隔 可輸入新名稱"
                    className="w-full rounded border border-gray-300 px-3 py-2 text-sm"
                    data-testid="batch-edit-tags-input"
                    list="batch-edit-tag-suggestions"
                  />
                  <datalist id="batch-edit-tag-suggestions">
                    {tag_suggestions.map((name) => (
                      <option key={name} value={name} />
                    ))}
                  </datalist>
                  <div className="mt-2 flex flex-wrap gap-1">
                    {tag_suggestions.slice(0, 12).map((name) => (
                      <button
                        key={name}
                        type="button"
                        onClick={() =>
                          append_name(tagsInput, name, setTagsInput)
                        }
                        className="rounded bg-gray-100 px-2 py-0.5 text-xs text-gray-700 hover:bg-gray-200"
                      >
                        {name}
                      </button>
                    ))}
                  </div>
                </>
              )}
            </section>

            <section data-testid="batch-edit-actors-section">
              <h3 className="mb-2 text-sm font-medium text-gray-800">演員</h3>
              <div className="mb-2 flex flex-wrap gap-2">
                {collection_modes.map((mode) => (
                  <label
                    key={mode}
                    className="inline-flex items-center gap-1 text-sm text-gray-700"
                  >
                    <input
                      type="radio"
                      name="actors-mode"
                      value={mode}
                      checked={actorsMode === mode}
                      onChange={() => setActorsMode(mode)}
                      data-testid={`batch-edit-actors-mode-${mode}`}
                    />
                    {collection_mode_label(mode)}
                  </label>
                ))}
              </div>
              {actorsMode !== "keep" && (
                <>
                  <input
                    type="text"
                    value={actorsInput}
                    onChange={(e) => setActorsInput(e.target.value)}
                    placeholder="以逗號分隔 可輸入新名稱"
                    className="w-full rounded border border-gray-300 px-3 py-2 text-sm"
                    data-testid="batch-edit-actors-input"
                    list="batch-edit-actor-suggestions"
                  />
                  <datalist id="batch-edit-actor-suggestions">
                    {actor_suggestions.map((name) => (
                      <option key={name} value={name} />
                    ))}
                  </datalist>
                  <div className="mt-2 flex flex-wrap gap-1">
                    {actor_suggestions.slice(0, 12).map((name) => (
                      <button
                        key={name}
                        type="button"
                        onClick={() =>
                          append_name(actorsInput, name, setActorsInput)
                        }
                        className="rounded bg-gray-100 px-2 py-0.5 text-xs text-gray-700 hover:bg-gray-200"
                      >
                        {name}
                      </button>
                    ))}
                  </div>
                </>
              )}
            </section>

            <section data-testid="batch-edit-studio-section">
              <h3 className="mb-2 text-sm font-medium text-gray-800">廠商</h3>
              <div className="mb-2 flex flex-wrap gap-2">
                {studio_modes.map((mode) => (
                  <label
                    key={mode}
                    className="inline-flex items-center gap-1 text-sm text-gray-700"
                  >
                    <input
                      type="radio"
                      name="studio-mode"
                      value={mode}
                      checked={studioMode === mode}
                      onChange={() => setStudioMode(mode)}
                      data-testid={`batch-edit-studio-mode-${mode}`}
                    />
                    {studio_mode_label(mode)}
                  </label>
                ))}
              </div>
              {studioMode === "set" && (
                <>
                  <input
                    type="text"
                    value={studioValue}
                    onChange={(e) => setStudioValue(e.target.value)}
                    placeholder="廠商名稱 空白視為清除"
                    className="w-full rounded border border-gray-300 px-3 py-2 text-sm"
                    data-testid="batch-edit-studio-input"
                    list="batch-edit-studio-suggestions"
                  />
                  <datalist id="batch-edit-studio-suggestions">
                    {studio_suggestions.map((name) => (
                      <option key={name} value={name} />
                    ))}
                  </datalist>
                  <div className="mt-2 flex flex-wrap gap-1">
                    {studio_suggestions.slice(0, 12).map((name) => (
                      <button
                        key={name}
                        type="button"
                        onClick={() => setStudioValue(name)}
                        className="rounded bg-gray-100 px-2 py-0.5 text-xs text-gray-700 hover:bg-gray-200"
                        data-testid={`batch-edit-studio-pick-${name}`}
                      >
                        {name}
                      </button>
                    ))}
                  </div>
                </>
              )}
            </section>
          </div>
        ) : (
          <div
            className="rounded border border-amber-200 bg-amber-50 p-4 text-sm text-amber-950"
            data-testid="batch-edit-confirm-step"
          >
            <p className="font-medium">
              確認影響：將套用至 {fileIds.length} 部影片
            </p>
            <ul className="mt-2 list-disc space-y-1 pl-5">
              {change_lines.map((line) => (
                <li key={line}>{line}</li>
              ))}
            </ul>
            <p className="mt-3 text-xs text-amber-800">
              寫入後會依 #77 標記為手動鎖定欄位 之後刮削不會覆蓋非空值
            </p>
          </div>
        )}

        {error && (
          <p
            className="mt-3 text-sm text-red-600"
            data-testid="batch-edit-error"
          >
            {error}
          </p>
        )}

        <div className="mt-5 flex flex-wrap justify-end gap-2">
          {step === "confirm" && (
            <button
              type="button"
              onClick={() => setStep("edit")}
              disabled={busy}
              className="rounded bg-gray-100 px-3 py-2 text-sm text-gray-700 hover:bg-gray-200 disabled:opacity-50"
              data-testid="batch-edit-back"
            >
              返回修改
            </button>
          )}
          <button
            type="button"
            onClick={onClose}
            disabled={busy}
            className="rounded bg-gray-100 px-3 py-2 text-sm text-gray-700 hover:bg-gray-200 disabled:opacity-50"
          >
            取消
          </button>
          {step === "edit" ? (
            <button
              type="button"
              onClick={go_confirm}
              disabled={busy}
              className="rounded bg-blue-600 px-3 py-2 text-sm text-white hover:bg-blue-700 disabled:bg-gray-400"
              data-testid="batch-edit-next"
            >
              下一步：確認影響筆數
            </button>
          ) : (
            <button
              type="button"
              onClick={() => void submit()}
              disabled={busy}
              className="rounded bg-blue-600 px-3 py-2 text-sm text-white hover:bg-blue-700 disabled:bg-gray-400"
              data-testid="batch-edit-submit"
            >
              {busy ? "寫入中..." : "確認套用"}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
