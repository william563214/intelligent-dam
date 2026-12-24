import { useState } from "react";
import { chooseSubtitle } from "../api";
import type { Subtitle } from "../types";
import {
  subtitle_choices,
  type SubtitleChoice,
  type SubtitlePrefs,
} from "../utils/subtitleStyle";

const field_class =
  "w-full rounded border border-white/25 bg-neutral-800 px-2 py-1 text-white";

interface SubtitlePanelProps {
  fileId: number;
  names: string[];
  current: string | null;
  error: string | null;
  prefs: SubtitlePrefs;
  onPrefs: (prefs: SubtitlePrefs) => void;
  /** null turns subtitles off */
  onSelect: (name: string | null) => void;
  onChosen: (subtitle: Subtitle) => void;
  onError: (message: string) => void;
  onClose: () => void;
}

export default function SubtitlePanel({
  fileId,
  names,
  current,
  error,
  prefs,
  onPrefs,
  onSelect,
  onChosen,
  onError,
  onClose,
}: SubtitlePanelProps) {
  const [choosing, setChoosing] = useState(false);
  const listed =
    current && !names.includes(current) ? [...names, current] : names;

  const choose = async () => {
    setChoosing(true);
    try {
      const subtitle = await chooseSubtitle(fileId);
      if (subtitle) onChosen(subtitle);
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    } finally {
      setChoosing(false);
    }
  };

  return (
    <div
      id="subtitle-panel"
      role="group"
      aria-label="字幕設定"
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.stopPropagation();
        onClose();
      }}
      className="absolute right-2 top-2 max-h-[calc(100%-1rem)] w-64 space-y-2 overflow-y-auto rounded-md bg-neutral-900/95 p-3 text-xs ring-1 ring-white/20"
    >
      <label className="block space-y-1">
        <span>字幕檔</span>
        <select
          value={current ?? ""}
          onChange={(e) => onSelect(e.target.value || null)}
          className={field_class}
        >
          <option value="">不顯示</option>
          {listed.map((name) => (
            <option key={name} value={name}>
              {name}
            </option>
          ))}
        </select>
      </label>
      {names.length === 0 && !current && (
        <p className="text-neutral-300">影片旁沒有同名的字幕檔。</p>
      )}
      <button
        type="button"
        disabled={choosing}
        onClick={() => void choose()}
        className="w-full rounded bg-neutral-700 px-2 py-1 enabled:hover:bg-neutral-600 disabled:opacity-60"
      >
        選擇其他字幕檔…
      </button>
      {error && (
        <p role="alert" className="text-[#fca5a5]">
          {error}
        </p>
      )}
      <div className="grid grid-cols-2 gap-2">
        {(Object.keys(subtitle_choices) as SubtitleChoice[]).map((choice) => (
          <label key={choice} className="block space-y-1">
            <span>{subtitle_choices[choice].label}</span>
            <select
              value={prefs[choice]}
              onChange={(e) => onPrefs({ ...prefs, [choice]: e.target.value })}
              className={field_class}
            >
              {Object.entries(subtitle_choices[choice].options).map(
                ([value, option]) => (
                  <option key={value} value={value}>
                    {option.label}
                  </option>
                )
              )}
            </select>
          </label>
        ))}
      </div>
    </div>
  );
}
