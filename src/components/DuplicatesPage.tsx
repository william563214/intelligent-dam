import { useCallback, useEffect, useState } from "react";
import {
  getDuplicateReport,
  reclaimDuplicate,
  reclaimLeftover,
  resolveSuspectedDuplicate,
} from "../api";
import type {
  DuplicateLeftover,
  DuplicatePair,
  DuplicateReport,
  DuplicateSide,
} from "../types";
import { ask } from "../utils/ask";
import { format_file_size } from "../utils/fileDetail";
import { path_to_asset_url } from "../utils/spritePreview";
import {
  format_duration_seconds,
  resolution_label,
} from "../utils/videoCardMedia";

interface DuplicatesPageProps {
  onOpenFile: (fileId: number) => void;
}

function Cover({ path }: { path: string | null }) {
  const [src, setSrc] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    setSrc(null);
    if (path) {
      path_to_asset_url(path)
        .then((url) => live && setSrc(url))
        .catch(() => undefined);
    }
    return () => {
      live = false;
    };
  }, [path]);
  return src ? (
    <img
      src={src}
      alt=""
      className="h-40 w-full rounded bg-gray-100 object-contain"
    />
  ) : (
    <div className="flex h-40 items-center justify-center rounded bg-gray-100 text-xs text-gray-400">
      無封面
    </div>
  );
}

function side_rows(side: DuplicateSide): [string, string][] {
  const { file, disk } = side;
  const dimensions =
    file.width && file.height ? ` (${file.width}×${file.height})` : "";
  return [
    [
      "解析度",
      (resolution_label(file.width, file.height) ?? "未知") + dimensions,
    ],
    ["編碼", file.video_codec ?? "未知"],
    ["片長", format_duration_seconds(file.duration) ?? "未知"],
    ["大小", disk ? format_file_size(disk.size) : "檔案不在磁碟上"],
    ["評分", file.rating ? `${file.rating} 星` : "未評分"],
    ["播放", `${file.play_count ?? 0} 次`],
    ["標籤", `${side.tagCount} 個`],
  ];
}

export default function DuplicatesPage({ onOpenFile }: DuplicatesPageProps) {
  const [report, setReport] = useState<DuplicateReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      setReport(await getDuplicateReport());
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const run = async (work: () => Promise<unknown>, done: string) => {
    setBusy(true);
    setError(null);
    setMessage(null);
    try {
      await work();
      setMessage(done);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      await load();
      setBusy(false);
    }
  };

  const keep = async (kept: DuplicateSide, removed: DuplicateSide) => {
    const keep_seen = kept.disk;
    const remove_seen = removed.disk;
    if (!keep_seen || !remove_seen) return;
    const ok = await ask(
      `要移到資源回收筒：\n${removed.file.path}\n（${format_file_size(remove_seen.size)}）\n\n` +
        `保留：\n${kept.file.path}\n（${format_file_size(keep_seen.size)}）\n\n` +
        "評分、播放紀錄與標籤會併入保留的影片。"
    );
    if (!ok) return;
    void run(
      () =>
        reclaimDuplicate(kept.file.id, keep_seen, removed.file.id, remove_seen),
      `已將 ${removed.file.path} 移到資源回收筒；清空回收筒後才會真正釋出 ${format_file_size(remove_seen.size)}`
    );
  };

  const recycle = async (item: DuplicateLeftover) => {
    const seen = item.disk;
    if (!seen) return;
    const ok = await ask(
      `要移到資源回收筒：\n${item.path}\n（${format_file_size(seen.size)}）\n\n保留：\n${item.keeperPath}`
    );
    if (!ok) return;
    void run(
      () => reclaimLeftover(item.tombstoneId, seen),
      `已將 ${item.path} 移到資源回收筒`
    );
  };

  const render_side = (
    pair: DuplicatePair,
    side: DuplicateSide,
    other: DuplicateSide
  ) => (
    <div className="min-w-0 space-y-2 rounded border border-gray-200 p-3">
      <Cover path={side.coverImage} />
      <button
        type="button"
        onClick={() => onOpenFile(side.file.id)}
        className="block max-w-full truncate text-left font-medium text-blue-600 hover:text-blue-800"
      >
        {side.title || side.file.path.split(/[/\\]/).pop()}
      </button>
      <p className="break-all text-xs text-gray-500">{side.file.path}</p>
      <dl className="grid grid-cols-[4rem_1fr] gap-y-1 text-sm">
        {side_rows(side).map(([name, value]) => (
          <div key={name} className="contents">
            <dt className="text-gray-500">{name}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      <button
        type="button"
        disabled={busy || !side.disk || !other.disk}
        onClick={() => void keep(side, other)}
        className={
          side.file.id === pair.recommendedKeepId ? "btn-primary" : "btn"
        }
      >
        保留這個，移除另一個
      </button>
      {side.file.id === pair.recommendedKeepId && (
        <span className="ml-2 text-sm text-green-700">建議保留</span>
      )}
    </div>
  );

  const leftover_size = (report?.leftovers ?? []).reduce(
    (sum, item) => sum + (item.disk?.size ?? 0),
    0
  );

  return (
    <div className="space-y-6">
      <div className="flex items-center justify-between">
        <h2 className="text-xl font-semibold text-gray-900">重複檔</h2>
        <button
          type="button"
          disabled={busy}
          onClick={() => void load()}
          className="btn"
        >
          重新整理
        </button>
      </div>
      {message && (
        <p
          role="status"
          className="break-all rounded bg-green-50 p-3 text-sm text-green-800"
        >
          {message}
        </p>
      )}
      {error && (
        <p
          role="alert"
          className="break-all rounded bg-red-50 p-3 text-sm text-red-700"
        >
          {error}
        </p>
      )}
      {!report && !error && <p className="text-gray-500">載入中…</p>}
      {report && (
        <>
          <section className="space-y-4">
            <h3 className="font-medium text-gray-900">
              待比較（{report.pairs.length}）
            </h3>
            {report.pairs.length === 0 && (
              <p className="text-sm text-gray-500">目前沒有疑似重複的影片</p>
            )}
            {report.pairs.map((pair) => (
              <div
                key={pair.suspect.file.id}
                className="space-y-3 rounded-lg bg-white p-4 shadow"
              >
                <div className="grid gap-4 md:grid-cols-2">
                  {render_side(pair, pair.keeper, pair.suspect)}
                  {render_side(pair, pair.suspect, pair.keeper)}
                </div>
                <div className="flex items-center gap-3 text-sm text-gray-600">
                  <span>
                    {pair.distance === 0
                      ? "畫面特徵相同"
                      : `畫面特徵相近（差異 ${pair.distance}／64）`}
                  </span>
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() =>
                      void run(
                        () =>
                          resolveSuspectedDuplicate(
                            pair.suspect.file.id,
                            "ignore"
                          ),
                        "已標示為不是重複，兩個檔案都保留"
                      )
                    }
                    className="underline disabled:opacity-50"
                  >
                    不是重複，兩個都留
                  </button>
                </div>
              </div>
            ))}
          </section>
          <section className="space-y-3">
            <h3 className="font-medium text-gray-900">
              已移出片庫但仍占空間（{report.leftovers.length} 個，
              {format_file_size(leftover_size)}）
            </h3>
            {report.leftovers.length === 0 && (
              <p className="text-sm text-gray-500">沒有殘留的重複檔</p>
            )}
            {report.leftovers.map((item) => (
              <div
                key={item.tombstoneId}
                className="flex items-center gap-4 rounded-lg bg-white p-3 text-sm shadow"
              >
                <div className="min-w-0 flex-1">
                  <p className="break-all">{item.path}</p>
                  <p className="break-all text-xs text-gray-500">
                    {item.keeperPath && `保留檔：${item.keeperPath}`}
                  </p>
                  {item.blocked && (
                    <p className="text-xs text-amber-700">{item.blocked}</p>
                  )}
                </div>
                <span>{item.disk && format_file_size(item.disk.size)}</span>
                <button
                  type="button"
                  disabled={busy || !!item.blocked}
                  onClick={() => void recycle(item)}
                  className="btn shrink-0"
                >
                  移到資源回收筒
                </button>
              </div>
            ))}
          </section>
        </>
      )}
    </div>
  );
}
