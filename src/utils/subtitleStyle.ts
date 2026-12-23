/** Subtitle look for the in-app player, kept on this computer (#84) */

export const subtitle_choices = {
  font: {
    label: "字型",
    options: {
      default: { label: "系統預設", css: "sans-serif" },
      sans: {
        label: "黑體",
        css: '"Microsoft JhengHei", "PingFang TC", sans-serif',
      },
      serif: { label: "明體", css: 'PMingLiU, "Songti TC", serif' },
      kai: { label: "楷體", css: 'DFKai-SB, "BiauKai", "Kaiti TC", serif' },
    },
  },
  size: {
    label: "字號",
    options: {
      small: { label: "小", css: "75%" },
      medium: { label: "中", css: "100%" },
      large: { label: "大", css: "135%" },
      huge: { label: "特大", css: "175%" },
    },
  },
  color: {
    label: "顏色",
    options: {
      white: { label: "白", css: "#ffffff" },
      yellow: { label: "黃", css: "#ffe45c" },
      cyan: { label: "青", css: "#8be9fd" },
      green: { label: "綠", css: "#9df59d" },
    },
  },
  background: {
    label: "背景",
    options: {
      dim: { label: "半透明", css: "rgba(0, 0, 0, 0.6)" },
      solid: { label: "黑底", css: "#000000" },
      none: { label: "無", css: "transparent" },
    },
  },
} as const;

export type SubtitleChoice = keyof typeof subtitle_choices;

export type SubtitlePrefs = Record<SubtitleChoice, string> & {
  enabled: boolean;
};

export const default_subtitle_prefs: SubtitlePrefs = {
  enabled: true,
  font: "default",
  size: "medium",
  color: "white",
  background: "dim",
};

const storage_key = "intelligent-dam.subtitles";

const option_css = (choice: SubtitleChoice, value: string) =>
  (subtitle_choices[choice].options as Record<string, { css: string }>)[value]
    ?.css;

export function parse_subtitle_prefs(text: string | null): SubtitlePrefs {
  const prefs = { ...default_subtitle_prefs };
  try {
    const stored = JSON.parse(text ?? "{}") as Partial<SubtitlePrefs> | null;
    prefs.enabled = stored?.enabled !== false;
    for (const choice of Object.keys(subtitle_choices) as SubtitleChoice[]) {
      const value = stored?.[choice];
      if (typeof value === "string" && option_css(choice, value)) {
        prefs[choice] = value;
      }
    }
  } catch {
    // Unreadable settings fall back to the defaults
  }
  return prefs;
}

export function load_subtitle_prefs(): SubtitlePrefs {
  try {
    return parse_subtitle_prefs(localStorage.getItem(storage_key));
  } catch {
    return { ...default_subtitle_prefs };
  }
}

export function save_subtitle_prefs(prefs: SubtitlePrefs): void {
  try {
    localStorage.setItem(storage_key, JSON.stringify(prefs));
  } catch (err) {
    console.error("Failed to save subtitle settings:", err);
  }
}

/** Built only from the fixed options above, never from stored text */
export function subtitle_css(prefs: SubtitlePrefs, selector: string): string {
  const css = (choice: SubtitleChoice) =>
    option_css(choice, prefs[choice]) ??
    option_css(choice, default_subtitle_prefs[choice]);
  return `${selector}::cue {
  font-family: ${css("font")};
  font-size: ${css("size")};
  color: ${css("color")};
  background-color: ${css("background")};
  text-shadow: 0 0 3px #000, 0 0 3px #000, 1px 1px 2px #000;
}`;
}
