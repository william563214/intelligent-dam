/** True when path is absolute on Unix or Windows (drive / UNC) (#126 S1) */
export function is_absolute_path(path: string): boolean {
  const trimmed = path.trim();
  if (!trimmed) {
    return false;
  }
  if (trimmed.startsWith("/")) {
    return true;
  }
  if (/^[a-zA-Z]:[\\/]/.test(trimmed)) {
    return true;
  }
  if (trimmed.startsWith("\\\\") || trimmed.startsWith("//")) {
    return true;
  }
  return false;
}

/** Human-readable reject reason or null when all organize paths are absolute */
export function organize_paths_absolute_error(
  organizeOutputRoot: string,
  organizeExcludePaths: string[]
): string | null {
  const root = organizeOutputRoot.trim();
  if (root && !is_absolute_path(root)) {
    return "整理輸出根目錄必須是絕對路徑（例如 /media/library 或 H:/Library 或 UNC \\\\server\\share）";
  }
  for (const path of organizeExcludePaths) {
    const trimmed = path.trim();
    if (trimmed && !is_absolute_path(trimmed)) {
      return `整理排除路徑必須是絕對路徑: ${trimmed}`;
    }
  }
  return null;
}
