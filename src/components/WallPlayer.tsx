import { useEffect, useRef, useState } from "react";
import { openWithDefaultPlayer, preparePlayback, recordPlay } from "../api";
import type { WallItem } from "../types";
import { next_part_index, version_labels } from "../utils/playWall";
import { path_to_asset_url } from "../utils/spritePreview";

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
  const video_ref = useRef<HTMLVideoElement>(null);
  const close_ref = useRef<HTMLButtonElement>(null);
  const start_at = useRef(0);
  const counted = useRef(new Set<number>());
  const version = item.versions[index];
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

  const switch_to = (next: number) => {
    // Another version of the same part goes on from the same moment
    start_at.current =
      item.versions[next].part === version.part
        ? (video_ref.current?.currentTime ?? 0)
        : 0;
    setIndex(next);
  };

  const count_play = () => {
    if (counted.current.has(version.fileId)) return;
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
            className="h-full w-full"
            onLoadedMetadata={(e) => {
              const video = e.currentTarget;
              if (start_at.current > 0 && start_at.current < video.duration) {
                video.currentTime = start_at.current;
              }
              start_at.current = 0;
            }}
            onTimeUpdate={(e) => {
              if (e.currentTarget.currentTime >= counted_seconds) count_play();
            }}
            onEnded={() => {
              count_play();
              const next = next_part_index(item.versions, index);
              if (next >= 0) switch_to(next);
            }}
            onError={() =>
              setError("這個格式無法在程式內播放，請改用預設播放器。")
            }
          />
        )}
        {error && (
          <p
            role="alert"
            className="absolute inset-0 flex items-center justify-center p-6 text-center text-sm"
          >
            {error}
          </p>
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
                i === index ? "bg-blue-600" : "bg-white/15 hover:bg-white/25"
              }`}
            >
              {label}
            </button>
          ))}
        <button
          type="button"
          onClick={() => {
            video_ref.current?.pause();
            openWithDefaultPlayer(version.fileId).catch((err) =>
              setError(error_text(err))
            );
          }}
          className="rounded bg-white/15 px-2 py-1 text-xs hover:bg-white/25"
        >
          預設播放器
        </button>
        <button
          type="button"
          onClick={() => onOpenFile(version.fileId)}
          className="rounded bg-white/15 px-2 py-1 text-xs hover:bg-white/25"
        >
          詳細資料
        </button>
        <button
          ref={close_ref}
          type="button"
          onClick={onClose}
          className="rounded bg-white/15 px-2 py-1 text-xs hover:bg-white/25"
        >
          關閉
        </button>
      </div>
    </div>
  );
}
