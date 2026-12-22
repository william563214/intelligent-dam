import colors from "tailwindcss/colors";
import plugin from "tailwindcss/plugin";

/*
 * Components keep using plain Tailwind names (bg-white, text-gray-700…).
 * Tints, borders and text read CSS variables here, so both themes come from
 * this file. Solid fills (bg-blue-600…) are the same in both themes.
 */
const hues = [
  "gray", "slate", "red", "orange", "amber", "yellow", "green",
  "emerald", "teal", "sky", "blue", "violet", "pink",
];
const text_shades = [300, 400, 500, 600, 700, 800, 900];
const tint_shades = [50, 100, 200, 300, 400];
const dark_text = { 300: 700, 400: 500, 500: 400, 600: 400, 700: 300, 800: 200, 900: 100 };
const dark_tint = { 50: 950, 100: 900, 200: 800, 300: 700, 400: 600 };
const neutral_text = {
  300: "#4b5363", 400: "#8b93a1", 500: "#9aa3b2", 600: "#b3bac6",
  700: "#cfd4dc", 800: "#e1e4ea", 900: "#f2f4f7",
};
const neutral_tint = {
  50: "#1f232b", 100: "#272c36", 200: "#343a46", 300: "#434a58", 400: "#4b5260",
};

const channels = (hex) =>
  [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)).join(" ");
const use = (name) => `rgb(var(--${name}) / <alpha-value>)`;
const scale = (kind, shades) =>
  Object.fromEntries(
    hues.map((hue) => [
      hue,
      Object.fromEntries(shades.map((s) => [s, use(`${kind}-${hue}-${s}`)])),
    ])
  );

function theme_variables(dark) {
  const vars = {
    "--canvas": channels(dark ? "#0f1115" : "#f3f4f6"),
    "--surface": channels(dark ? "#181b21" : "#ffffff"),
  };
  for (const hue of hues) {
    const neutral = hue === "gray" || hue === "slate";
    for (const s of text_shades) {
      // gray-400 and gray-500 are below 4.5:1 on the light page, so both use 600
      const light = colors[hue][neutral && (s === 400 || s === 500) ? 600 : s];
      const night = neutral ? neutral_text[s] : colors[hue][dark_text[s]];
      vars[`--t-${hue}-${s}`] = channels(dark ? night : light);
    }
    for (const s of tint_shades) {
      const night = neutral ? neutral_tint[s] : colors[hue][dark_tint[s]];
      vars[`--s-${hue}-${s}`] = channels(dark ? night : colors[hue][s]);
    }
  }
  return vars;
}

/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{js,ts,jsx,tsx}"],
  theme: {
    extend: {
      backgroundColor: {
        ...scale("s", tint_shades),
        white: use("surface"),
        canvas: use("canvas"),
      },
      borderColor: { ...scale("s", tint_shades), DEFAULT: use("s-gray-200") },
      textColor: scale("t", text_shades),
    },
  },
  plugins: [
    plugin(({ addBase }) =>
      addBase({
        ":root": { colorScheme: "dark", ...theme_variables(true) },
        ":root[data-theme=light]": {
          colorScheme: "light",
          ...theme_variables(false),
        },
      })
    ),
  ],
};
