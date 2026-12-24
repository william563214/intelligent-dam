import { useState } from "react";
import {
  chooseSubtitle,
  downloadOnlineSubtitle,
  findOnlineSubtitles,
} from "../api";
import type { OnlineSubtitle, Subtitle } from "../types";
import {
  subtitle_choices,
  type SubtitleChoice,
  type SubtitlePrefs,
} from "../utils/subtitleStyle";

const button_class =
  "w-full rounded bg-neutral-700 px-2 py-1 enabled:hover:bg-neutral-600 disabled:opacity-60";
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
  /** A file of this name is now next to the video */
  onSaved: (name: string) => void;
  onError: (message: string | null) => void;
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
  onSaved,
  onError,
  onClose,
}: SubtitlePanelProps) {
  const [busy, setBusy] = useState(false);
  const [online, setOnline] = useState<OnlineSubtitle[] | null>(null);
  const [online_error, setOnlineError] = useState<string | null>(null);
  const listed =
    current && !names.includes(current) ? [...names, current] : names;

  const run = async (
    show_error: (message: string | null) => void,
    work: () => Promise<void>
  ) => {
    setBusy(true);
    show_error(null);
    try {
      await work();
    } catch (err) {
      show_error(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const choose = () =>
    run(onError, async () => {
      const subtitle = await chooseSubtitle(fileId);
      if (subtitle) onChosen(subtitle);
    });
  const find_online = () =>
    run(setOnlineError, async () =>
      setOnline(await findOnlineSubtitles(fileId))
    );
  const download = (page: string) =>
    run(setOnlineError, async () => {
      onSaved(await downloadOnlineSubtitle(fileId, page));
      setOnline(null);
    });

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
        disabled={busy}
        onClick={() => void choose()}
        className={button_class}
      >
        選擇其他字幕檔…
      </button>
      <button
        type="button"
        disabled={busy}
        onClick={() => void find_online()}
        className={button_class}
      >
        線上找字幕（SubtitleCat）
      </button>
      {online && (
        <div className="space-y-1">
          <p role="status" className="text-neutral-300">
            {online.length > 0
              ? "可能為機器翻譯。選一份，中文版會存在影片旁。"
              : "SubtitleCat 沒有這個番號的字幕。"}
          </p>
          {online.map((found) => (
            <button
              key={found.page}
              type="button"
              disabled={busy}
              onClick={() => void download(found.page)}
              className={`${button_class} break-words text-left`}
            >
              {found.title}
              {found.original && `（譯自 ${found.original}）`}
            </button>
          ))}
        </div>
      )}
      {[error, online_error].map(
        (message, i) =>
          message && (
            <p key={i} role="alert" className="text-[#fca5a5]">
              {message}
            </p>
          )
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
