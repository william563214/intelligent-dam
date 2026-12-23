import { useEffect, useRef, useState } from "react";
import {
  listSubtitles,
  loadSubtitle,
  openWithDefaultPlayer,
  preparePlayback,
  recordPlay,
} from "../api";
import type { Subtitle, WallItem } from "../types";
import { next_part_index, version_labels } from "../utils/playWall";
import { path_to_asset_url } from "../utils/spritePreview";
import {
  load_subtitle_prefs,
  save_subtitle_prefs,
  subtitle_css,
  type SubtitlePrefs,
} from "../utils/subtitleStyle";
import SubtitlePanel from "./SubtitlePanel";

/** Shorter previews do not count as watched */
const counted_seconds = 10;

const error_text = (err: unknown) =>
  err instanceof Error ? err.message : String(err);

interface WallPlayerProps {
  item: WallItem;
  box: { left: number; top: number; width: number };
  onClose: () => void;
  onOpenFile: (fileId: number) => void;
}

export default function WallPlayer({
  item,
  box,
  onClose,
  onOpenFile,
}: WallPlayerProps) {
  const [index, setIndex] = useState(0);
  const [url, setUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [names, setNames] = useState<string[]>([]);
  const [subtitle, setSubtitle] = useState<Subtitle | null>(null);
  const [subtitleError, setSubtitleError] = useState<string | null>(null);
  const [trackUrl, setTrackUrl] = useState<string | null>(null);
  const [prefs, setPrefs] = useState(load_subtitle_prefs);
  const [panelOpen, setPanelOpen] = useState(false);
  const subtitle_request = useRef(0);
  const video_ref = useRef<HTMLVideoElement>(null);
  const subtitle_button = useRef<HTMLButtonElement>(null);
  const close_ref = useRef<HTMLButtonElement>(null);
  const start_at = useRef(0);
  const counted = useRef(new Set<number>());
  const version = item.versions[index];
  const shown_id = useRef(version.fileId);
  shown_id.current = version.fileId;
  /** Drop what arrives for a part that is no longer the one playing */
  const for_this_part =
    <T,>(take: (value: T) => void) =>
    (value: T) => {
      if (shown_id.current === version.fileId) take(value);
    };
  const labels = version_labels(item.versions);

  useEffect(() => close_ref.current?.focus({ preventScroll: true }), []);

  useEffect(() => {
    let cancelled = false;
    setUrl(null);
    setError(null);
    preparePlayback(version.fileId)
      .then(path_to_asset_url)
      .then((next) => {
        if (!cancelled) setUrl(next);
      })
      .catch((err) => {
        if (!cancelled) setError(error_text(err));
      });
    return () => {
      cancelled = true;
    };
  }, [version.fileId]);

  const show_subtitle = async (name: string) => {
    const request = ++subtitle_request.current;
    setSubtitleError(null);
    try {
      const loaded = await loadSubtitle(version.fileId, name);
      if (request === subtitle_request.current) setSubtitle(loaded);
    } catch (err) {
      if (request === subtitle_request.current)
        setSubtitleError(error_text(err));
    }
  };

  // Subtitles never hold up the video: a failure only shows in their panel
  useEffect(() => {
    const request = ++subtitle_request.current;
    setNames([]);
    setSubtitle(null);
    setSubtitleError(null);
    listSubtitles(version.fileId)
      .then((found) => {
        if (request !== subtitle_request.current) return;
        setNames(found);
        if (prefs.enabled && found.length > 0) void show_subtitle(found[0]);
      })
      .catch((err) => {
        if (request === subtitle_request.current)
          setSubtitleError(error_text(err));
      });
    return () => {
      subtitle_request.current++;
    };
    // Only another file looks for subtitles again, not a changed setting
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [version.fileId]);

  useEffect(() => {
    if (!subtitle) {
      setTrackUrl(null);
      return;
    }
    const next = URL.createObjectURL(
      new Blob([subtitle.vtt], { type: "text/vtt" })
    );
    setTrackUrl(next);
    return () => URL.revokeObjectURL(next);
  }, [subtitle]);

  const change_prefs = (next: SubtitlePrefs) => {
    setPrefs(next);
    save_subtitle_prefs(next);
  };

  const select_subtitle = (name: string | null) => {
    change_prefs({ ...prefs, enabled: name != null });
    if (name != null) {
      if (name !== subtitle?.name) void show_subtitle(name);
      return;
    }
    subtitle_request.current++;
    setSubtitle(null);
    setSubtitleError(null);
  };

  const switch_to = (next: number) => {
    // Another version of the same part goes on from the same moment
    start_at.current =
      item.versions[next].part === version.part
        ? (video_ref.current?.currentTime ?? 0)
        : 0;
    setIndex(next);
  };

  /** Counts what was really played: jumping ahead or to the end is not watching */
  const count_play = ({ played, duration }: HTMLVideoElement) => {
    if (counted.current.has(version.fileId)) return;
    let watched = 0;
    for (let i = 0; i < played.length; i++) {
      watched += played.end(i) - played.start(i);
    }
    if (watched < Math.min(counted_seconds, duration * 0.9)) return;
    counted.current.add(version.fileId);
    recordPlay(version.fileId).catch((err) =>
      console.error("Failed to record play:", err)
    );
  };

  return (
    <div
      role="group"
      aria-label={`播放 ${item.title}`}
      className="absolute z-10 overflow-hidden rounded-lg bg-neutral-900 text-white shadow-2xl ring-1 ring-white/20"
      style={box}
    >
      <div className="relative aspect-video bg-black">
        {url && !error && (
          <video
            key={url}
            ref={video_ref}
            src={url}
            controls
            autoPlay
            className="wall-video h-full w-full"
            onLoadedMetadata={(e) => {
              const video = e.currentTarget;
              if (start_at.current > 0 && start_at.current < video.duration) {
                video.currentTime = start_at.current;
              }
              start_at.current = 0;
            }}
            onTimeUpdate={(e) => count_play(e.currentTarget)}
            onEnded={(e) => {
              count_play(e.currentTarget);
              const next = next_part_index(item.versions, index);
              if (next >= 0) switch_to(next);
            }}
            onError={() =>
              setError("這個格式無法在程式內播放，請改用預設播放器。")
            }
          >
            {trackUrl && (
              <track
                key={trackUrl}
                kind="subtitles"
                label={subtitle?.name}
                src={trackUrl}
                default
                ref={(el) => {
                  // `default` alone is ignored once the video has started
                  if (el?.track) el.track.mode = "showing";
                }}
              />
            )}
          </video>
        )}
        <style>{subtitle_css(prefs, ".wall-video")}</style>
        {error && (
          <p
            role="alert"
            className="absolute inset-0 flex items-center justify-center p-6 text-center text-sm"
          >
            {error}
          </p>
        )}
        {panelOpen && (
          <SubtitlePanel
            key={version.fileId}
            fileId={version.fileId}
            names={names}
            current={subtitle?.name ?? null}
            error={subtitleError}
            prefs={prefs}
            onPrefs={change_prefs}
            onSelect={select_subtitle}
            onChosen={for_this_part((chosen) => {
              subtitle_request.current++;
              change_prefs({ ...prefs, enabled: true });
              setSubtitleError(null);
              setSubtitle(chosen);
            })}
            onSaved={for_this_part((name) => {
              setNames((prev) => [...prev, name]);
              select_subtitle(name);
            })}
            onError={for_this_part(setSubtitleError)}
            onClose={() => {
              setPanelOpen(false);
              subtitle_button.current?.focus();
            }}
          />
        )}
      </div>
      <div className="flex max-h-24 flex-wrap items-center gap-2 overflow-y-auto px-3 py-2 text-sm">
        <p className="min-w-[8rem] flex-1 truncate" title={item.title}>
          {item.number && <strong className="mr-2">{item.number}</strong>}
          {item.title}
        </p>
        {item.versions.length > 1 &&
          labels.map((label, i) => (
            <button
              key={item.versions[i].fileId}
              type="button"
              aria-pressed={i === index}
              title={item.versions[i].fileName}
              onClick={() => i !== index && switch_to(i)}
              className={`max-w-[12rem] truncate rounded px-2 py-1 text-xs ${
                i === index
                  ? "bg-blue-600"
                  : "bg-neutral-700 hover:bg-neutral-600"
              }`}
            >
              {label}
            </button>
          ))}
        <button
          ref={subtitle_button}
          type="button"
          aria-expanded={panelOpen}
          aria-controls="subtitle-panel"
          onClick={() => setPanelOpen((open) => !open)}
          className="rounded bg-neutral-700 px-2 py-1 text-xs hover:bg-neutral-600"
        >
          字幕{subtitleError ? "（讀取失敗）" : ""}
        </button>
        <button
          type="button"
          onClick={() => {
            video_ref.current?.pause();
            openWithDefaultPlayer(version.fileId).catch((err) =>
              setError(error_text(err))
            );
          }}
          className="rounded bg-neutral-700 px-2 py-1 text-xs hover:bg-neutral-600"
        >
          預設播放器
        </button>
        <button
          type="button"
          onClick={() => onOpenFile(version.fileId)}
          className="rounded bg-neutral-700 px-2 py-1 text-xs hover:bg-neutral-600"
        >
          詳細資料
        </button>
        <button
          ref={close_ref}
          type="button"
          onClick={onClose}
          className="rounded bg-neutral-700 px-2 py-1 text-xs hover:bg-neutral-600"
        >
          關閉
        </button>
      </div>
    </div>
  );
}
