export type AppTheme = "dark" | "light";

const theme_storage_key = "idam.theme";

export function read_theme(): AppTheme {
  try {
    return localStorage.getItem(theme_storage_key) === "light"
      ? "light"
      : "dark";
  } catch {
    return "dark";
  }
}

export function apply_theme(theme: AppTheme): void {
  document.documentElement.dataset.theme = theme;
}

export function save_theme(theme: AppTheme): void {
  apply_theme(theme);
  try {
    localStorage.setItem(theme_storage_key, theme);
  } catch {
    // Storage may be blocked; the choice then lasts until restart
  }
}
