import { useEffect, useState, type ReactNode } from "react";
import { countNewReleases, listSmartLists, queryLibraryPendingCounts } from "../api";
import type { LibraryPendingCounts, SmartList } from "../types";
import {
  library_condition_key,
  navigate_app_route,
  type AppRoute,
  type AppTab,
} from "../utils/appRoute";
import { on_library_changed } from "../utils/libraryChanged";
import {
  default_library_filter_draft,
  draft_to_pending_counts_query,
  empty_library_pending_counts,
  library_query_to_draft,
  type LibraryFilterDraft,
} from "../utils/libraryQuery";
import { read_theme, save_theme } from "../utils/theme";
import Icon, { type IconName } from "./Icon";

const browse_tabs: [AppTab, string, IconName][] = [
  ["actors", "演員", "user"],
  ["studios", "廠商", "building"],
  ["tags", "標籤", "tag"],
  ["folders", "資料夾", "folder"],
];

function NavItem({
  label,
  icon,
  active,
  count = 0,
  onClick,
}: {
  label: string;
  icon: ReactNode;
  active: boolean;
  count?: number;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      title={label}
      aria-current={active ? "page" : undefined}
      className={`flex w-full items-center justify-center gap-2.5 rounded-md px-2.5 py-1.5 text-sm md:justify-start ${
        active
          ? "bg-blue-100 font-medium text-blue-800"
          : "text-gray-700 hover:bg-gray-100"
      }`}
    >
      {icon}
      <span className="sr-only min-w-0 truncate md:not-sr-only">{label}</span>
      {count > 0 && (
        <span className="ml-auto hidden text-xs tabular-nums text-gray-600 md:inline">
          {count.toLocaleString()}
        </span>
      )}
    </button>
  );
}

function NavGroup({ title, children }: { title: string; children: ReactNode }) {
  return (
    <div className="space-y-0.5 border-t pt-2 md:border-0 md:pt-0">
      <h2 className="hidden px-2.5 pb-1 text-xs text-gray-500 md:block">
        {title}
      </h2>
      {children}
    </div>
  );
}

export default function Sidebar({ route }: { route: AppRoute }) {
  const [lists, setLists] = useState<SmartList[]>([]);
  const [counts, setCounts] = useState<LibraryPendingCounts>(
    empty_library_pending_counts
  );
  const [releases, setReleases] = useState(0);
  const [theme, setTheme] = useState(read_theme);
  const tab = route.kind === "tab" ? route.tab : null;

  useEffect(() => {
    let cancelled = false;
    const load = () => {
      listSmartLists()
        .then((next) => !cancelled && setLists(next))
        .catch((err) => console.error("Failed to load smart lists:", err));
      queryLibraryPendingCounts(
        draft_to_pending_counts_query(default_library_filter_draft())
      )
        .then((next) => !cancelled && setCounts(next))
        .catch((err) => console.error("Failed to load pending counts:", err));
      countNewReleases()
        .then((next) => !cancelled && setReleases(next))
        .catch((err) => console.error("Failed to count releases:", err));
    };
    load();
    const stop = on_library_changed(load);
    return () => {
      cancelled = true;
      stop();
    };
  }, [tab]);

  const go = (next: AppTab, library: LibraryFilterDraft = route.library) =>
    navigate_app_route({ kind: "tab", tab: next, library });

  const page_size = route.library.pageSize;
  const in_library = tab === "browser";
  const pending = in_library && route.library.pendingKind !== null;
  const current_key = library_condition_key(route.library);
  const opened_list = in_library
    ? lists.find(
        (list) =>
          library_condition_key(library_query_to_draft(list.query)) ===
          current_key
      )
    : undefined;

  const item = (
    name: AppTab,
    label: string,
    icon: IconName,
    count?: number
  ) => (
    <NavItem
      key={name}
      label={label}
      icon={<Icon name={icon} />}
      active={tab === name}
      count={count}
      onClick={() => go(name)}
    />
  );

  return (
    <aside className="flex w-14 shrink-0 flex-col gap-4 overflow-y-auto border-r bg-white p-2 md:w-52">
      <h1 className="sr-only px-2.5 pt-2 text-sm font-semibold text-gray-900 md:not-sr-only md:px-2.5 md:pt-2">
        Intelligent DAM
      </h1>
      <nav aria-label="主選單" className="flex flex-1 flex-col gap-4">
        <NavGroup title="瀏覽">
          <NavItem
            label="片庫"
            icon={<Icon name="film" />}
            active={in_library && !pending && !opened_list}
            onClick={() =>
              // From a list or the inbox this means "everything"
              go(
                "browser",
                pending || opened_list
                  ? default_library_filter_draft(page_size)
                  : route.library
              )
            }
          />
          {browse_tabs.map(([name, label, icon]) => item(name, label, icon))}
          {item("releases", "新作", "star", releases)}
          {item("taste", "口味", "heart")}
        </NavGroup>
        {lists.length > 0 && (
          <NavGroup title="智慧片單">
            {lists.map((list) => (
              <NavItem
                key={list.id}
                label={list.origin === "ai" ? `${list.name}（AI）` : list.name}
                icon={
                  <span
                    aria-hidden="true"
                    className="flex h-4 w-4 shrink-0 items-center justify-center text-xs"
                  >
                    {[...list.name][0]}
                  </span>
                }
                active={opened_list?.id === list.id}
                onClick={() =>
                  go("browser", library_query_to_draft(list.query, page_size))
                }
              />
            ))}
          </NavGroup>
        )}
        <NavGroup title="整理">
          <NavItem
            label="待處理"
            icon={<Icon name="inbox" />}
            active={pending && !opened_list}
            count={counts.all}
            onClick={() =>
              go("browser", {
                ...default_library_filter_draft(page_size),
                pendingKind: "all",
              })
            }
          />
          {item("duplicates", "重複檔", "copy", counts.suspectedDuplicate)}
          {item("health", "健康報告", "pulse")}
          {item("organize", "手動整理", "edit")}
        </NavGroup>
        <NavGroup title="系統">
          {item("errors", "錯誤日誌", "alert")}
          {item("settings", "設定", "settings")}
        </NavGroup>
      </nav>
      <NavItem
        label={theme === "dark" ? "切換淺色" : "切換深色"}
        icon={<Icon name="theme" />}
        active={false}
        onClick={() => {
          const next = theme === "dark" ? "light" : "dark";
          save_theme(next);
          setTheme(next);
        }}
      />
    </aside>
  );
}
