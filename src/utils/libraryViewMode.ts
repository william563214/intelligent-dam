/** Library browser layout modes (#102) */
export type LibraryViewMode = "grid" | "list" | "wall";

export const library_view_modes: readonly LibraryViewMode[] = [
  "grid",
  "list",
  "wall",
] as const;

export const default_library_view_mode: LibraryViewMode = "grid";

export const library_view_mode_storage_key = "intelligent-dam.libraryViewMode";

export const library_view_mode_options: {
  value: LibraryViewMode;
  label: string;
  aria_label: string;
}[] = [
  { value: "grid", label: "卡片", aria_label: "卡片格狀檢視" },
  { value: "list", label: "列表", aria_label: "列表檢視" },
  { value: "wall", label: "封面牆", aria_label: "封面牆檢視" },
];

export function is_library_view_mode(value: unknown): value is LibraryViewMode {
  return (
    value === "grid" || value === "list" || value === "wall"
  );
}

/** Parse a stored value falling back to grid for invalid input */
export function parse_library_view_mode(
  value: string | null | undefined
): LibraryViewMode {
  if (is_library_view_mode(value)) {
    return value;
  }
  return default_library_view_mode;
}

/** Read view mode from localStorage with safe fallback */
export function read_library_view_mode(
  storage: Pick<Storage, "getItem"> | null | undefined = typeof localStorage !==
  "undefined"
    ? localStorage
    : null
): LibraryViewMode {
  if (!storage) {
    return default_library_view_mode;
  }
  try {
    return parse_library_view_mode(storage.getItem(library_view_mode_storage_key));
  } catch {
    return default_library_view_mode;
  }
}

/** Persist view mode ignoring storage failures */
export function write_library_view_mode(
  mode: LibraryViewMode,
  storage: Pick<Storage, "setItem"> | null | undefined = typeof localStorage !==
  "undefined"
    ? localStorage
    : null
): void {
  if (!storage || !is_library_view_mode(mode)) {
    return;
  }
  try {
    storage.setItem(library_view_mode_storage_key, mode);
  } catch {
    // Ignore quota / private mode failures
  }
}
