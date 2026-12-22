import { useState } from "react";
import { followName, searchFollowCandidates, unfollow } from "../api";
import type { Follow, FollowCandidate, NameKind } from "../types";

interface FollowButtonProps {
  kind: NameKind;
  name: string;
  follow?: Follow;
  onChanged: () => void;
}

const error_text = (err: unknown) =>
  err instanceof Error ? err.message : String(err);

export default function FollowButton({
  kind,
  name,
  follow,
  onChanged,
}: FollowButtonProps) {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [candidates, setCandidates] = useState<FollowCandidate[] | null>(null);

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
    setCandidates(null);
    if (saved.lastError) {
      setMessage(`已追蹤，但第一次檢查失敗：${saved.lastError}`);
    }
    onChanged();
  };

  const start = () =>
    run(async () => {
      const found = await searchFollowCandidates(kind, name);
      const same = found.filter(
        (c) => c.name.toLowerCase() === name.toLowerCase()
      );
      if (found.length === 0) {
        setMessage(`StashDB 找不到「${name}」`);
      } else if (found.length === 1 && same.length === 1) {
        await pick(same[0]);
      } else {
        setCandidates(found);
      }
    });

  return (
    <div className="inline-flex max-w-xs flex-col items-end gap-1 text-right">
      <button
        type="button"
        className="btn"
        disabled={busy}
        aria-label={follow ? `取消追蹤 ${name}` : `追蹤 ${name}`}
        title={follow ? undefined : `會把「${name}」傳到你設定的 StashDB 查詢`}
        onClick={() =>
          follow
            ? void run(async () => {
                await unfollow(follow.id);
                onChanged();
              })
            : void start()
        }
      >
        {busy ? "處理中…" : follow ? "取消追蹤" : "追蹤"}
      </button>
      {candidates && (
        <div
          role="group"
          aria-label={`選擇要追蹤的「${name}」`}
          className="w-full space-y-1 rounded-md border border-gray-200 bg-white p-2 text-left"
        >
          <p className="text-xs text-gray-600">選擇正確的對象：</p>
          {candidates.map((candidate) => (
            <button
              key={candidate.remoteId}
              type="button"
              disabled={busy}
              onClick={() => void run(() => pick(candidate))}
              className="block w-full rounded px-2 py-1 text-left text-sm text-gray-800 hover:bg-gray-100"
            >
              {candidate.name}
              {candidate.note && (
                <span className="block text-xs text-gray-500">
                  {candidate.note}
                </span>
              )}
            </button>
          ))}
          <button
            type="button"
            className="btn-link"
            onClick={() => setCandidates(null)}
          >
            取消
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
