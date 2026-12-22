import { useCallback, useEffect, useRef, useState } from "react";
import CategoryBrowser from "./components/CategoryBrowser";
import FileBrowser from "./components/FileBrowser";
import FileDetailPage from "./components/FileDetailPage";
import FolderBrowser from "./components/FolderBrowser";
import HealthPage from "./components/HealthPage";
import ManualOrganize from "./components/ManualOrganize";
import Settings from "./components/Settings";
import DuplicatesPage from "./components/DuplicatesPage";
import ErrorLogPanel from "./components/ErrorLogPanel";
import {
  format_app_route,
  load_remembered_library_draft,
  navigate_app_route,
  parse_app_route,
  remember_library_draft,
  type AppRoute,
  type AppTab,
} from "./utils/appRoute";
import type { LibraryFilterDraft } from "./utils/libraryQuery";

function read_route(): AppRoute {
  return parse_app_route(window.location.hash, load_remembered_library_draft());
}

function App() {
  const [route, setRoute] = useState<AppRoute>(() => read_route());
  const route_ref = useRef(route);
  route_ref.current = route;

  useEffect(() => {
    const onHash = () => setRoute(read_route());
    window.addEventListener("hashchange", onHash);
    if (!window.location.hash) {
      navigate_app_route(
        {
          kind: "tab",
          tab: "browser",
          library: load_remembered_library_draft(),
        },
        true
      );
    }
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  useEffect(() => {
    remember_library_draft(route.library);
  }, [route.library]);

  const activeTab: AppTab =
    route.kind === "tab" ? route.tab : "browser";

  const goTab = (tab: AppTab) => {
    navigate_app_route({
      kind: "tab",
      tab,
      library: route_ref.current.library,
    });
  };

  const onLibraryChange = useCallback((library: LibraryFilterDraft) => {
    remember_library_draft(library);
    const current = route_ref.current;
    if (current.kind === "tab" && current.tab === "browser") {
      navigate_app_route(
        {
          kind: "tab",
          tab: "browser",
          library,
        },
        true
      );
      setRoute((prev) =>
        prev.kind === "tab" && prev.tab === "browser"
          ? { ...prev, library }
          : prev
      );
    } else {
      setRoute((prev) => ({ ...prev, library }));
    }
  }, []);

  const openFileDetail = useCallback((fileId: number) => {
    navigate_app_route({
      kind: "file",
      fileId,
      detailTab: "overview",
      library: route_ref.current.library,
    });
  }, []);

  const tab_class = (tab: AppTab) =>
    `py-4 px-1 border-b-2 font-medium text-sm ${
      activeTab === tab && route.kind === "tab"
        ? "border-blue-500 text-blue-600"
        : "border-transparent text-gray-500 hover:text-gray-700 hover:border-gray-300"
    }`;

  return (
    <div className="min-h-screen bg-gray-100">
      <header className="bg-white shadow">
        <div className="max-w-7xl mx-auto py-6 px-4 sm:px-6 lg:px-8">
          <h1 className="text-3xl font-bold text-gray-900">Intelligent DAM</h1>
        </div>
      </header>
      <nav className="bg-white border-b">
        <div className="max-w-7xl mx-auto px-4 sm:px-6 lg:px-8">
          <div className="flex flex-wrap space-x-8">
            <button
              type="button"
              onClick={() => goTab("browser")}
              className={tab_class("browser")}
            >
              檔案瀏覽器
            </button>
            <button
              type="button"
              onClick={() => goTab("tags")}
              className={tab_class("tags")}
            >
              標籤
            </button>
            <button
              type="button"
              onClick={() => goTab("studios")}
              className={tab_class("studios")}
            >
              廠商
            </button>
            <button
              type="button"
              onClick={() => goTab("actors")}
              className={tab_class("actors")}
            >
              演員
            </button>
            <button
              type="button"
              onClick={() => goTab("folders")}
              className={tab_class("folders")}
            >
              資料夾
            </button>
            <button
              type="button"
              onClick={() => goTab("duplicates")}
              className={tab_class("duplicates")}
            >
              重複檔
            </button>
            <button
              type="button"
              onClick={() => goTab("health")}
              className={tab_class("health")}
            >
              健康報告
            </button>
            <button
              type="button"
              onClick={() => goTab("organize")}
              className={tab_class("organize")}
            >
              手動整理
            </button>
            <button
              type="button"
              onClick={() => goTab("errors")}
              className={tab_class("errors")}
            >
              錯誤日誌
            </button>
            <button
              type="button"
              onClick={() => goTab("settings")}
              className={tab_class("settings")}
            >
              設定
            </button>
          </div>
        </div>
      </nav>
      <main className="max-w-7xl mx-auto py-6 sm:px-6 lg:px-8">
        {route.kind === "file" && (
          <FileDetailPage
            fileId={route.fileId}
            detailTab={route.detailTab}
            library={route.library}
          />
        )}
        {route.kind === "tab" && route.tab === "browser" && (
          <FileBrowser
            library={route.library}
            onLibraryChange={onLibraryChange}
            onOpenFile={openFileDetail}
          />
        )}
        {route.kind === "tab" && route.tab === "tags" && (
          <CategoryBrowser kind="tags" library={route.library} />
        )}
        {route.kind === "tab" && route.tab === "studios" && (
          <CategoryBrowser kind="studios" library={route.library} />
        )}
        {route.kind === "tab" && route.tab === "actors" && (
          <CategoryBrowser kind="actors" library={route.library} />
        )}
        {route.kind === "tab" && route.tab === "folders" && (
          <FolderBrowser library={route.library} />
        )}
        {route.kind === "tab" && route.tab === "duplicates" && (
          <DuplicatesPage onOpenFile={openFileDetail} />
        )}
        {route.kind === "tab" && route.tab === "health" && <HealthPage />}
        {route.kind === "tab" && route.tab === "organize" && (
          <ManualOrganize />
        )}
        {route.kind === "tab" && route.tab === "errors" && <ErrorLogPanel />}
        {route.kind === "tab" && route.tab === "settings" && <Settings />}
      </main>
      {/* Keep route serializable for debugging / tests without cluttering UI */}
      <span className="hidden" data-route={format_app_route(route)} />
    </div>
  );
}

export default App;
