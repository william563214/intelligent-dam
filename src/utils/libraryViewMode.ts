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

function default_storage_get(): Pick<Storage, "getItem"> | null {
  try {
    if (typeof localStorage === "undefined") {
      return null;
    }
    return localStorage;
  } catch {
    return null;
  }
}

function default_storage_set(): Pick<Storage, "setItem"> | null {
  try {
    if (typeof localStorage === "undefined") {
      return null;
    }
    return localStorage;
  } catch {
    return null;
  }
}

/**
 * Read a personal view-mode override from localStorage
 * Returns null when missing so callers can fall back to settings
 */
export function peek_library_view_mode(
  storage?: Pick<Storage, "getItem"> | null
): LibraryViewMode | null {
  try {
    const store = storage !== undefined ? storage : default_storage_get();
    if (!store) {
      return null;
    }
    const raw = store.getItem(library_view_mode_storage_key);
    if (raw == null || raw === "") {
      return null;
    }
    if (is_library_view_mode(raw)) {
      return raw;
    }
    return null;
  } catch {
    return null;
  }
}

/** Read view mode from localStorage with safe fallback */
export function read_library_view_mode(
  storage?: Pick<Storage, "getItem"> | null,
  fallback: LibraryViewMode = default_library_view_mode
): LibraryViewMode {
  try {
    const peeked = peek_library_view_mode(storage);
    if (peeked) {
      return peeked;
    }
    return is_library_view_mode(fallback)
      ? fallback
      : default_library_view_mode;
  } catch {
    return is_library_view_mode(fallback)
      ? fallback
      : default_library_view_mode;
  }
}

/** Resolve personal override then settings default then grid */
export function resolve_library_view_mode(
  settingsDefault?: string | null,
  storage?: Pick<Storage, "getItem"> | null
): LibraryViewMode {
  const peeked = peek_library_view_mode(storage);
  if (peeked) {
    return peeked;
  }
  return parse_library_view_mode(settingsDefault);
}

/** Persist view mode ignoring storage failures */
export function write_library_view_mode(
  mode: LibraryViewMode,
  storage?: Pick<Storage, "setItem"> | null
): void {
  if (!is_library_view_mode(mode)) {
    return;
  }
  try {
    const store = storage !== undefined ? storage : default_storage_set();
    if (!store) {
      return;
    }
    store.setItem(library_view_mode_storage_key, mode);
  } catch {
    // Ignore quota / private mode / SecurityError failures
  }
}
