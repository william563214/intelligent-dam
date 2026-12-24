import { useEffect, useState } from "react";
import { getTasteProfile } from "../api";
import type { TasteKind, TasteName, TasteProfile } from "../types";
import { navigate_app_route } from "../utils/appRoute";
import { library_query_to_draft } from "../utils/libraryQuery";
import VideoCard from "./VideoCard";

const kinds: [TasteKind, string][] = [
  ["actor", "演員"],
  ["studio", "廠商"],
  ["tag", "標籤"],
];
const kind_labels = Object.fromEntries(kinds) as Record<TasteKind, string>;

function evidence(name: TasteName): string {
  return [
    name.played > 0 && `看過 ${name.played} 部`,
    name.averageRating != null &&
      `${name.rated} 部有評分，平均 ${name.averageRating.toFixed(1)} 星`,
  ]
    .filter(Boolean)
    .join("，");
}

export default function TastePage({
  onOpenFile,
}: {
  onOpenFile: (fileId: number) => void;
}) {
  const [profile, setProfile] = useState<TasteProfile | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getTasteProfile()
      .then(setProfile)
      .catch((err) =>
        setError(err instanceof Error ? err.message : String(err))
      );
  }, []);

  const enough = profile && profile.samples >= profile.required;

  return (
    <div className="space-y-6">
      <div>
        <h2 className="text-xl font-semibold text-gray-900">口味</h2>
        <p className="mt-1 text-sm text-gray-600">
          依你的評分與播放紀錄計算，資料只留在這台電腦。只計入從這個程式開啟的播放。
        </p>
      </div>
      {error && (
        <p role="alert" className="rounded bg-red-50 p-3 text-sm text-red-700">
          {error}
        </p>
      )}
      {!profile && !error && <p className="text-gray-500">載入中…</p>}
      {profile && !enough && (
        <p className="rounded border border-dashed border-gray-200 bg-white px-4 py-8 text-center text-sm text-gray-600">
          紀錄還不夠分析。至少要有 {profile.required}{" "}
          部評分或播放過的影片，目前有 {profile.samples} 部。
        </p>
      )}
      {profile && enough && (
        <>
          <section aria-labelledby="taste-names" className="space-y-3">
            <h3
              id="taste-names"
              className="text-base font-semibold text-gray-900"
            >
              偏好排行
            </h3>
            <div className="grid items-start gap-4 md:grid-cols-3">
              {kinds.map(([kind, label]) => {
                const names = profile.names.filter((n) => n.kind === kind);
                return (
                  <div key={kind} className="rounded-lg bg-white shadow">
                    <h4 className="border-b px-4 py-2 text-sm font-medium text-gray-700">
                      {label}
                    </h4>
                    {names.length === 0 && (
                      <p className="px-4 py-3 text-sm text-gray-500">
                        還看不出偏好
                      </p>
                    )}
                    <ol className="divide-y divide-gray-100">
                      {names.map((name) => (
                        <li key={name.name}>
                          <button
                            type="button"
                            title={`在片庫查看「${name.name}」`}
                            onClick={() =>
                              navigate_app_route({
                                kind: "tab",
                                tab: "browser",
                                library: library_query_to_draft(name.query),
                              })
                            }
                            className="block w-full px-4 py-2 text-left hover:bg-slate-50"
                          >
                            <span className="block break-words text-sm font-medium text-gray-900">
                              {name.name}
                            </span>
                            <span className="block text-xs text-gray-500">
                              {evidence(name)}
                            </span>
                          </button>
                        </li>
                      ))}
                    </ol>
                  </div>
                );
              })}
            </div>
          </section>
          <section aria-labelledby="taste-picks" className="space-y-3">
            <h3
              id="taste-picks"
              className="text-base font-semibold text-gray-900"
            >
              推薦還沒看的片
            </h3>
            {profile.picks.length === 0 ? (
              <p className="text-sm text-gray-600">
                片庫裡沒有符合偏好、又還沒看過的影片。
              </p>
            ) : (
              <ul className="grid grid-cols-[repeat(auto-fill,minmax(220px,1fr))] gap-4">
                {profile.picks.map(({ file, reasons }) => (
                  <li key={file.file.id} className="space-y-1">
                    <VideoCard
                      fileWithMetadata={file}
                      onOpen={() => onOpenFile(file.file.id)}
                    />
                    <p className="text-xs text-gray-600">
                      因為你喜歡：
                      {reasons
                        .map((r) => `${kind_labels[r.kind]} ${r.name}`)
                        .join("、")}
                    </p>
                  </li>
                ))}
              </ul>
            )}
          </section>
        </>
      )}
    </div>
  );
}
