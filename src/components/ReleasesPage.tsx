import { useCallback, useEffect, useRef, useState } from "react";
import {
  addWantedNumber,
  checkFollows,
  followFeed,
  listFollows,
  listReleases,
  setReleaseStatus,
  unfollow,
} from "../api";
import type { Follow, Release, ReleaseStatus } from "../types";
import { source_names } from "./FollowButton";
import {
  notify_library_changed,
  on_library_changed,
} from "../utils/libraryChanged";
import { safe_external_href } from "../utils/appRoute";
import { ask } from "../utils/ask";
import BrowserAddHelp from "./BrowserAddHelp";

type View = "new" | "wanted" | "follows";

const views: [View, string][] = [
  ["new", "新作"],
  ["wanted", "想要"],
  ["follows", "追蹤中"],
];

const empty_texts: Record<View, string> = {
  new: "目前沒有新作。追蹤演員、廠商或 RSS 網址後，之後出現的作品會列在這裡。",
  wanted: "想要清單是空的。可從新作加入，或在上方輸入番號。",
  follows:
    "還沒有追蹤對象。請到演員或廠商頁按「追蹤」，或在上方加入 RSS 網址。",
};

const error_text = (err: unknown) =>
  err instanceof Error ? err.message : String(err);

export default function ReleasesPage({
  onOpenFile,
}: {
  onOpenFile: (fileId: number) => void;
}) {
  const [view, setView] = useState<View>("new");
  const [releases, setReleases] = useState<Release[]>([]);
  const [follows, setFollows] = useState<Follow[]>([]);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [number, setNumber] = useState("");
  const [feed_url, setFeedUrl] = useState("");
  const [message, setMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const request = useRef(0);

  const load = useCallback(async (next: View) => {
    const id = ++request.current;
    try {
      const [items, names] = await Promise.all([
        next === "follows" ? [] : listReleases(next),
        listFollows(),
      ]);
      if (id !== request.current) return;
      setReleases(items);
      setFollows(names);
    } catch (err) {
      if (id === request.current) setError(error_text(err));
    } finally {
      if (id === request.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    setLoading(true);
    setReleases([]);
    void load(view);
  }, [view, load]);

  // A browser link can add to the list while this page is open
  useEffect(() => on_library_changed(() => void load(view)), [view, load]);

  const run = async (work: () => Promise<string | null>) => {
    setBusy(true);
    setError(null);
    setMessage(null);
    try {
      setMessage(await work());
    } catch (err) {
      setError(error_text(err));
    } finally {
      await load(view);
      setBusy(false);
      notify_library_changed();
    }
  };

  const mark = (ids: number[], status: ReleaseStatus) =>
    run(async () => {
      await setReleaseStatus(ids, status);
      return null;
    });

  const failed = follows.filter((f) => f.lastError).length;
  const empty = view === "follows" ? !follows.length : !releases.length;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="text-xl font-semibold text-gray-900">新作</h2>
        <button
          type="button"
          className="btn-primary"
          disabled={busy || follows.length === 0}
          onClick={() =>
            void run(async () => {
              const result = await checkFollows();
              return `已檢查 ${result.checked} 個追蹤對象，新增 ${result.added} 部${
                result.failed ? `；${result.failed} 個失敗` : ""
              }`;
            })
          }
        >
          {busy ? "處理中…" : "立即檢查"}
        </button>
      </div>

      <div className="flex flex-wrap gap-4 border-b">
        {views.map(([name, label]) => (
          <button
            key={name}
            type="button"
            aria-pressed={view === name}
            onClick={() => setView(name)}
            className={`-mb-px border-b-2 px-1 py-2 text-sm font-medium ${
              view === name
                ? "border-blue-500 text-blue-700"
                : "border-transparent text-gray-600 hover:text-gray-800"
            }`}
          >
            {label}
          </button>
        ))}
      </div>

      {error && (
        <p role="alert" className="rounded bg-red-50 p-3 text-sm text-red-700">
          {error}
        </p>
      )}
      {message && (
        <p role="status" className="text-sm text-gray-700">
          {message}
        </p>
      )}
      {view !== "follows" && failed > 0 && (
        <p className="text-sm text-amber-800">
          {failed} 個追蹤對象上次檢查失敗，原因列在「追蹤中」。
        </p>
      )}

      {view === "wanted" && (
        <form
          className="flex flex-wrap gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void run(async () => {
              const added = await addWantedNumber(number);
              setNumber("");
              return `已加入 ${added}`;
            });
          }}
        >
          <input
            type="text"
            value={number}
            onChange={(e) => setNumber(e.target.value)}
            aria-label="要加入想要清單的番號"
            placeholder="輸入番號，例如 ABC-123"
            className="min-w-[12rem] rounded-md border border-gray-300 px-3 py-1.5 text-sm"
          />
          <button
            type="submit"
            className="btn"
            disabled={busy || !number.trim()}
          >
            加入想要
          </button>
        </form>
      )}
      {view === "wanted" && <BrowserAddHelp />}

      {view === "follows" && (
        <form
          className="flex flex-wrap gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void run(async () => {
              const added = await followFeed(feed_url);
              setFeedUrl("");
              return `已加入「${added.name}」，之後出現的作品會列在新作`;
            });
          }}
        >
          <input
            type="text"
            inputMode="url"
            value={feed_url}
            onChange={(e) => setFeedUrl(e.target.value)}
            aria-label="要追蹤的 RSS 或 Atom 網址"
            placeholder="RSS 或 Atom 網址，例如 https://example.com/rss"
            className="min-w-[16rem] flex-1 rounded-md border border-gray-300 px-3 py-1.5 text-sm"
          />
          <button
            type="submit"
            className="btn"
            disabled={busy || !feed_url.trim()}
          >
            加入網址
          </button>
        </form>
      )}

      {view === "new" && releases.length > 1 && (
        <button
          type="button"
          className="btn"
          disabled={busy}
          onClick={async () => {
            if (await ask(`略過目前列出的 ${releases.length} 部新作？`)) {
              void mark(
                releases.map((r) => r.id),
                "ignored"
              );
            }
          }}
        >
          全部略過
        </button>
      )}

      {loading ? (
        <p className="text-sm text-gray-500">載入中…</p>
      ) : empty ? (
        <p className="rounded border border-dashed border-gray-200 bg-white px-4 py-8 text-center text-sm text-gray-600">
          {empty_texts[view]}
        </p>
      ) : view === "follows" ? (
        <ul className="divide-y divide-gray-100 rounded-lg bg-white shadow">
          {follows.map((follow) => (
            <li
              key={follow.id}
              className="flex flex-wrap items-center gap-3 px-4 py-3 text-sm"
            >
              <div className="min-w-[10rem] flex-1">
                <p className="font-medium text-gray-900">
                  {follow.name}
                  <span className="ml-2 text-xs font-normal text-gray-500">
                    {follow.source === "feed"
                      ? "RSS"
                      : [
                          follow.kind === "actor" ? "演員" : "廠商",
                          source_names[follow.source],
                          follow.remoteName !== follow.name &&
                            follow.remoteName,
                        ]
                          .filter(Boolean)
                          .join("・")}
                  </span>
                </p>
                {follow.source === "feed" && (
                  <p className="break-all text-xs text-gray-500">
                    {follow.remoteId}
                  </p>
                )}
                {follow.lastError ? (
                  <p className="text-xs text-red-700">
                    檢查失敗：{follow.lastError}
                  </p>
                ) : (
                  <p className="text-xs text-gray-500">
                    上次檢查：
                    {follow.lastCheckedAt
                      ? new Date(
                          `${follow.lastCheckedAt.replace(" ", "T")}Z`
                        ).toLocaleString()
                      : "尚未檢查"}
                  </p>
                )}
              </div>
              <button
                type="button"
                className="btn"
                disabled={busy}
                aria-label={`取消追蹤 ${follow.name}`}
                onClick={async () => {
                  if (
                    await ask(
                      `取消追蹤「${follow.name}」？\n只屬於它的新作會移除，想要清單保留。`
                    )
                  ) {
                    void run(async () => {
                      await unfollow(follow.id);
                      return null;
                    });
                  }
                }}
              >
                取消追蹤
              </button>
            </li>
          ))}
        </ul>
      ) : (
        <ul className="divide-y divide-gray-100 rounded-lg bg-white shadow">
          {releases.map((release) => {
            const label = release.number ?? release.title ?? "未命名";
            const owned = release.ownedFileId;
            return (
              <li
                key={release.id}
                className="flex flex-wrap items-center gap-3 px-4 py-3 text-sm"
              >
                <div className="min-w-[12rem] flex-1">
                  <p className="text-gray-900">
                    {release.number && (
                      <strong className="mr-2">{release.number}</strong>
                    )}
                    {release.title}
                  </p>
                  <p className="text-xs text-gray-500">
                    {[
                      release.releaseDate,
                      release.studio,
                      release.followed.length > 0 &&
                        `追蹤：${release.followed.join("、")}`,
                    ]
                      .filter(Boolean)
                      .join("・")}
                  </p>
                </div>
                {owned != null && (
                  <button
                    type="button"
                    className="rounded bg-emerald-100 px-2 py-0.5 text-xs text-emerald-800 hover:underline"
                    aria-label={`已入庫，開啟 ${label}`}
                    onClick={() => onOpenFile(owned)}
                  >
                    已入庫
                  </button>
                )}
                {release.links.map(({ name, url }) => {
                  const href = safe_external_href(url);
                  return (
                    href && (
                      <a
                        key={url}
                        href={href}
                        target="_blank"
                        rel="noreferrer"
                        className="btn-link"
                        aria-label={`在 ${name} 查看 ${label}`}
                      >
                        {name}
                      </a>
                    )
                  );
                })}
                {view === "new" && (
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    aria-label={`想要 ${label}`}
                    onClick={() => void mark([release.id], "wanted")}
                  >
                    想要
                  </button>
                )}
                <button
                  type="button"
                  className="btn"
                  disabled={busy}
                  aria-label={`${view === "new" ? "略過" : "移除"} ${label}`}
                  onClick={() => void mark([release.id], "ignored")}
                >
                  {view === "new" ? "略過" : "移除"}
                </button>
              </li>
            );
          })}
        </ul>
      )}

      <p className="text-xs text-gray-500">
        檢查時會把追蹤對象的 ID 傳到它的來源（StashDB 或 ThePornDB），並讀取你加入的
        RSS 網址。這裡只列出與記錄作品，不會下載影片。
      </p>
    </div>
  );
}
