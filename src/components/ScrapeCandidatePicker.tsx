import type { ScrapeCandidate } from "../types";
import {
  candidate_source_badge,
  format_candidate_label,
  format_candidate_performers,
} from "../utils/scrapeCandidatePicker";

/** Minimal manual picker when scrape returns multiple hits (#103). */
export default function ScrapeCandidatePicker({
  candidates,
  busy = false,
  onSelect,
  onCancel,
}: {
  candidates: ScrapeCandidate[];
  busy?: boolean;
  onSelect: (candidate: ScrapeCandidate) => void;
  onCancel: () => void;
}) {
  return (
    <div className="rounded-lg border border-amber-200 bg-amber-50 p-3 space-y-3">
      <div className="flex items-start justify-between gap-2">
        <div>
          <h4 className="text-sm font-semibold text-amber-900">
            選擇刮削結果
          </h4>
          <p className="text-xs text-amber-800 mt-0.5">
            {candidates.length > 1
              ? "找到多筆匹配，請選一筆後寫入（只補空欄）。"
              : "只找到一筆，但番號與檔名不同，確認無誤再選用（只補空欄）。"}
          </p>
        </div>
        <button
          type="button"
          disabled={busy}
          onClick={onCancel}
          className="text-xs text-amber-900 underline disabled:opacity-50"
        >
          取消
        </button>
      </div>
      <ul className="space-y-2 max-h-64 overflow-y-auto">
        {candidates.map((candidate) => {
          const performers = format_candidate_performers(candidate);
          return (
            <li
              key={candidate.sourceId}
              className="flex gap-3 rounded-md bg-white border border-amber-100 p-2"
            >
              {candidate.thumbnailUrl ? (
                <img
                  src={candidate.thumbnailUrl}
                  alt=""
                  className="h-14 w-20 object-cover rounded bg-gray-100 shrink-0"
                />
              ) : (
                <div className="h-14 w-20 rounded bg-gray-100 shrink-0" />
              )}
              <div className="min-w-0 flex-1">
                <div className="flex items-center gap-2">
                  <span className="text-[10px] uppercase tracking-wide px-1.5 py-0.5 rounded bg-gray-100 text-gray-700">
                    {candidate_source_badge(candidate)}
                  </span>
                  <span className="text-sm font-medium text-gray-900 truncate">
                    {format_candidate_label(candidate)}
                  </span>
                </div>
                {performers ? (
                  <div className="text-xs text-gray-600 truncate mt-0.5">
                    {performers}
                  </div>
                ) : null}
                <div className="text-[11px] text-gray-400 truncate mt-0.5">
                  {candidate.sourceId}
                </div>
              </div>
              <button
                type="button"
                disabled={busy}
                onClick={() => onSelect(candidate)}
                className="btn shrink-0 self-center"
              >
                選用
              </button>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
