import { useState } from "react";
import { followName, searchFollowCandidates, unfollow } from "../api";
import { ask } from "../utils/ask";
import type { Follow, FollowCandidate, NameKind } from "../types";

export const source_names = { stashdb: "StashDB", theporndb: "ThePornDB" };

interface FollowButtonProps {
  kind: NameKind;
  name: string;
  /** One for each source the name is followed on */
  follows?: Follow[];
  onChanged: () => void;
}

const error_text = (err: unknown) =>
  err instanceof Error ? err.message : String(err);

export default function FollowButton({
  kind,
  name,
  follows = [],
  onChanged,
}: FollowButtonProps) {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [candidates, setCandidates] = useState<FollowCandidate[]>([]);
  const followed = follows.length > 0;

  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    setMessage(null);
    try {
      await work();
    } catch (err) {
      setMessage(error_text(err));
    } finally {
      setBusy(false);
    }
  };

  const pick = async (candidate: FollowCandidate) => {
    const saved = await followName(kind, name, candidate);
    setCandidates((left) => left.filter((c) => c.source !== candidate.source));
    if (saved.lastError) {
      setMessage(`已追蹤，但第一次檢查失敗：${saved.lastError}`);
    }
    onChanged();
  };

  const start = () =>
    run(async () => {
      const { found, problems } = await searchFollowCandidates(kind, name);
      if (problems.length > 0) {
        setMessage(problems.join("；"));
      } else if (found.length === 0) {
        setMessage(`找不到「${name}」`);
      }
      // Only a single exact match on a source is certain
      const certain = found.filter(
        (c) =>
          c.name.toLowerCase() === name.toLowerCase() &&
          found.filter((other) => other.source === c.source).length === 1
      );
      setCandidates(found.filter((c) => !certain.includes(c)));
      for (const candidate of certain) await pick(candidate);
    });

  const stop = async () => {
    const sources =
      follows.length > 1 ? `\n${follows.length} 個來源的追蹤會一起取消。` : "";
    if (
      !(await ask(
        `取消追蹤「${name}」？${sources}\n只屬於它的新作會移除，想要清單保留。`
      ))
    ) {
      return;
    }
    await run(async () => {
      setCandidates([]);
      for (const follow of follows) await unfollow(follow.id);
      onChanged();
    });
  };

  return (
    <div className="inline-flex max-w-xs flex-col items-end gap-1 text-right">
      <button
        type="button"
        className="btn"
        disabled={busy}
        aria-label={followed ? `取消追蹤 ${name}` : `追蹤 ${name}`}
        title={
          followed
            ? undefined
            : `會把「${name}」傳到你設定的 StashDB 與 ThePornDB 查詢`
        }
        onClick={() => void (followed ? stop() : start())}
      >
        {busy ? "處理中…" : followed ? "取消追蹤" : "追蹤"}
      </button>
      {candidates.length > 0 && (
        <div
          role="group"
          aria-label={`選擇要追蹤的「${name}」`}
          className="w-full space-y-1 rounded-md border border-gray-200 bg-white p-2 text-left"
        >
          <p className="text-xs text-gray-600">
            選擇正確的對象，每個來源可選一個：
          </p>
          {candidates.map((candidate) => (
            <button
              key={`${candidate.source}-${candidate.remoteId}`}
              type="button"
              disabled={busy}
              onClick={() => void run(() => pick(candidate))}
              className="block w-full rounded px-2 py-1 text-left text-sm text-gray-800 hover:bg-gray-100"
            >
              {candidate.name}
              <span className="block text-xs text-gray-500">
                {[source_names[candidate.source], candidate.note]
                  .filter(Boolean)
                  .join("・")}
              </span>
            </button>
          ))}
          <button
            type="button"
            className="btn-link"
            onClick={() => setCandidates([])}
          >
            {followed ? "不加入其他來源" : "取消"}
          </button>
        </div>
      )}
      {message && (
        <p role="alert" className="text-xs text-red-700">
          {message}
        </p>
      )}
    </div>
  );
}
