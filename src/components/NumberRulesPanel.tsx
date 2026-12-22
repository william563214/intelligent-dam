import { useEffect, useState } from "react";
import { testNumberRules } from "../api";
import type { NumberRule, NumberRuleTest } from "../types";

interface NumberRulesPanelProps {
  rules: NumberRule[];
  onChange: (rules: NumberRule[]) => void;
}

const input_class =
  "w-full rounded-md border border-gray-300 px-3 py-1.5 font-mono text-sm";

export default function NumberRulesPanel({
  rules,
  onChange,
}: NumberRulesPanelProps) {
  const [fileName, setFileName] = useState("");
  const [result, setResult] = useState<NumberRuleTest | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    const timer = setTimeout(() => {
      testNumberRules(rules, fileName)
        .then((next) => {
          if (cancelled) return;
          setResult(next);
          setError(null);
        })
        .catch((err) => {
          if (!cancelled) setError(String(err));
        });
    }, 200);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [rules, fileName]);

  const update = (index: number, patch: Partial<NumberRule>) =>
    onChange(rules.map((r, i) => (i === index ? { ...r, ...patch } : r)));

  const move_up = (index: number) => {
    const next = [...rules];
    [next[index - 1], next[index]] = [next[index], next[index - 1]];
    onChange(next);
  };

  return (
    <div className="space-y-3">
      <h3 className="text-base font-semibold text-gray-900">番號規則</h3>
      <p className="text-xs text-gray-500">
        刮削與輸出模板的 number
        共用這些規則。自訂規則由上往下比對，都不符合時使用內建規則（一般番號、FC2、HEYZO、數字開頭番號）。
      </p>

      {rules.map((rule, index) => {
        const rule_error = result?.errors[index];
        return (
          <div
            key={index}
            className="space-y-1 rounded-md border border-gray-200 p-3"
          >
            <div className="flex flex-wrap items-end gap-2">
              <label className="min-w-[12rem] flex-[2] text-xs text-gray-600">
                第 {index + 1} 條：正則
                <input
                  type="text"
                  value={rule.pattern}
                  onChange={(e) => update(index, { pattern: e.target.value })}
                  placeholder="(T28)[-_]?(\d{3})"
                  aria-invalid={Boolean(rule_error)}
                  className={input_class}
                />
              </label>
              <label className="min-w-[8rem] flex-1 text-xs text-gray-600">
                輸出格式
                <input
                  type="text"
                  value={rule.format}
                  onChange={(e) => update(index, { format: e.target.value })}
                  placeholder="留空＝整段符合的文字"
                  className={input_class}
                />
              </label>
              <button
                type="button"
                className="btn"
                disabled={index === 0}
                onClick={() => move_up(index)}
              >
                上移
              </button>
              <button
                type="button"
                className="btn text-red-700"
                onClick={() => onChange(rules.filter((_, i) => i !== index))}
              >
                移除
              </button>
            </div>
            {rule_error && (
              <p role="alert" className="text-xs text-red-700">
                {rule_error}，修正前無法儲存設定
              </p>
            )}
          </div>
        );
      })}

      <button
        type="button"
        className="btn"
        onClick={() => onChange([...rules, { pattern: "", format: "" }])}
      >
        新增規則
      </button>

      <label className="block text-sm text-gray-700">
        用檔名測試
        <input
          type="text"
          value={fileName}
          onChange={(e) => setFileName(e.target.value)}
          placeholder="例如 FC2-PPV-1234567.mp4"
          className={`mt-1 ${input_class}`}
        />
      </label>
      <p aria-live="polite" className="text-sm text-gray-700">
        {error ? (
          <span className="text-red-700">測試失敗：{error}</span>
        ) : fileName.trim() && result ? (
          result.number ? (
            <>
              辨識為 <strong>{result.number}</strong>（{result.rule}）
            </>
          ) : (
            "沒有辨識到番號，輸出模板會改用檔名"
          )
        ) : null}
      </p>
      <p className="text-xs text-gray-500">
        儲存後，之後的刮削與整理才會使用新規則。輸出模板含 number
        時，既有影片再次整理可能得到不同路徑。
      </p>
    </div>
  );
}
