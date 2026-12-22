import { useEffect, useState } from "react";
import { queryCodecDistribution } from "../api";
import {
  codec_bucket_none,
  codec_bucket_probe_failed,
  codec_bucket_unprobed,
} from "../types";
import {
  count_advanced_filters,
  default_advanced_filters,
  library_health_options,
  library_resolution_options,
  type AdvancedFilterDraft,
} from "../utils/libraryQuery";

const minute = 60;
const gigabyte = 1024 ** 3;
const non_codec_buckets = [
  codec_bucket_none,
  codec_bucket_probe_failed,
  codec_bucket_unprobed,
];
const field_class = "rounded border border-gray-300 px-2 py-1.5 text-sm";

/** Commits on blur or Enter so typing does not query on every key */
function NumberField({
  label,
  unit,
  value,
  scale = 1,
  onCommit,
}: {
  label: string;
  unit: string;
  value: number | null;
  scale?: number;
  onCommit: (value: number | null) => void;
}) {
  const shown = value == null ? "" : String(Number((value / scale).toFixed(2)));
  const [text, setText] = useState(shown);
  useEffect(() => setText(shown), [shown]);

  const commit = () => {
    if (text === shown) return;
    const parsed = Number(text);
    if (text.trim() === "") onCommit(null);
    else if (Number.isFinite(parsed) && parsed >= 0) {
      onCommit(Math.round(parsed * scale));
    } else setText(shown);
  };

  return (
    <label className="flex items-center gap-1 text-sm text-gray-600">
      {label}
      <input
        type="number"
        min={0}
        step="any"
        value={text}
        aria-label={`${label}（${unit}）`}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
        }}
        className={`${field_class} w-20`}
      />
      {unit}
    </label>
  );
}

interface AdvancedFiltersProps {
  filter: AdvancedFilterDraft;
  onChange: (patch: Partial<AdvancedFilterDraft>) => void;
}

export default function AdvancedFilters({
  filter,
  onChange,
}: AdvancedFiltersProps) {
  const active = count_advanced_filters(filter);
  const [open, setOpen] = useState(active > 0);
  const [codecs, setCodecs] = useState<string[]>([]);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    void (async () => {
      try {
        const dist = await queryCodecDistribution();
        if (cancelled) return;
        setCodecs(
          dist.videoCodecs
            .map((row) => row.name)
            .filter((name) => !non_codec_buckets.includes(name))
        );
      } catch (err) {
        console.error("Failed to load codecs:", err);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [open]);

  const resolution = library_resolution_options.find(
    (opt) =>
      opt.minLongSide === filter.minLongSide &&
      opt.maxLongSide === filter.maxLongSide
  );
  const rating = filter.unrated ? "none" : String(filter.minRating ?? "");

  return (
    <div className="space-y-2">
      <div className="flex items-center gap-3 text-sm">
        <button
          type="button"
          aria-expanded={open}
          onClick={() => setOpen((prev) => !prev)}
          className="text-blue-700 hover:underline"
        >
          {open ? "收合進階篩選" : "進階篩選"}
          {active > 0 ? `（已套用 ${active} 項）` : ""}
        </button>
        {active > 0 && (
          <button
            type="button"
            onClick={() => onChange(default_advanced_filters())}
            className="text-gray-600 underline"
          >
            清除進階篩選
          </button>
        )}
      </div>
      {open && (
        <div className="flex flex-wrap items-center gap-2">
          <select
            aria-label="評分"
            value={rating}
            onChange={(e) => {
              const value = e.target.value;
              onChange({
                unrated: value === "none",
                minRating:
                  value === "" || value === "none" ? null : Number(value),
              });
            }}
            className={field_class}
          >
            <option value="">評分不限</option>
            {[5, 4, 3, 2, 1].map((stars) => (
              <option key={stars} value={stars}>
                {stars === 5 ? "5 星" : `${stars} 星以上`}
              </option>
            ))}
            <option value="none">未評分</option>
          </select>
          <select
            aria-label="解析度"
            value={resolution?.value ?? "custom"}
            onChange={(e) => {
              const picked = library_resolution_options.find(
                (opt) => opt.value === e.target.value
              );
              if (picked) {
                onChange({
                  minLongSide: picked.minLongSide,
                  maxLongSide: picked.maxLongSide,
                });
              }
            }}
            className={field_class}
          >
            {library_resolution_options.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
            {!resolution && <option value="custom">自訂解析度</option>}
          </select>
          <select
            aria-label="編碼"
            value={filter.videoCodec}
            onChange={(e) => onChange({ videoCodec: e.target.value })}
            className={field_class}
          >
            <option value="">編碼不限</option>
            {codecs.map((codec) => (
              <option key={codec} value={codec}>
                {codec}
              </option>
            ))}
            {filter.videoCodec && !codecs.includes(filter.videoCodec) && (
              <option value={filter.videoCodec}>{filter.videoCodec}</option>
            )}
          </select>
          <select
            aria-label="觀看紀錄"
            value={filter.played}
            onChange={(e) =>
              onChange({
                played: e.target.value as AdvancedFilterDraft["played"],
              })
            }
            className={field_class}
          >
            <option value="">觀看不限</option>
            <option value="no">沒看過</option>
            <option value="yes">看過</option>
          </select>
          <select
            aria-label="收藏問題"
            value={filter.health}
            onChange={(e) =>
              onChange({
                health: e.target.value as AdvancedFilterDraft["health"],
              })
            }
            className={field_class}
          >
            <option value="">收藏問題不限</option>
            {library_health_options.map((opt) => (
              <option key={opt.value} value={opt.value}>
                {opt.label}
              </option>
            ))}
          </select>
          <NumberField
            label="至少未看"
            unit="天"
            value={filter.notPlayedDays}
            onCommit={(notPlayedDays) => onChange({ notPlayedDays })}
          />
          <NumberField
            label="片長至少"
            unit="分"
            scale={minute}
            value={filter.minDuration}
            onCommit={(minDuration) => onChange({ minDuration })}
          />
          <NumberField
            label="片長最多"
            unit="分"
            scale={minute}
            value={filter.maxDuration}
            onCommit={(maxDuration) => onChange({ maxDuration })}
          />
          <NumberField
            label="大小至少"
            unit="GB"
            scale={gigabyte}
            value={filter.minSize}
            onCommit={(minSize) => onChange({ minSize })}
          />
          <NumberField
            label="大小最多"
            unit="GB"
            scale={gigabyte}
            value={filter.maxSize}
            onCommit={(maxSize) => onChange({ maxSize })}
          />
        </div>
      )}
    </div>
  );
}
