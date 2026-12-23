import { useCallback, useEffect, useRef, useState } from "react";
import CategoryBrowser from "./components/CategoryBrowser";
import FileBrowser from "./components/FileBrowser";
import FileDetailPage from "./components/FileDetailPage";
import FolderBrowser from "./components/FolderBrowser";
import LinkNotices from "./components/LinkNotices";
import HealthPage from "./components/HealthPage";
import ManualOrganize from "./components/ManualOrganize";
import Settings from "./components/Settings";
import DuplicatesPage from "./components/DuplicatesPage";
import ErrorLogPanel from "./components/ErrorLogPanel";
import ReleasesPage from "./components/ReleasesPage";
import PlayWall from "./components/PlayWall";
import TastePage from "./components/TastePage";
import Sidebar from "./components/Sidebar";
import {
  format_app_route,
  load_remembered_library_draft,
  navigate_app_route,
  parse_app_route,
  remember_library_draft,
  type AppRoute,
} from "./utils/appRoute";
import type { LibraryFilterDraft } from "./utils/libraryQuery";

function read_route(): AppRoute {
  return parse_app_route(window.location.hash, load_remembered_library_draft());
}

function App() {
  const [route, setRoute] = useState<AppRoute>(() => read_route());
  const route_ref = useRef(route);
  route_ref.current = route;
  const main_ref = useRef<HTMLElement>(null);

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

  const closeWall = useCallback(() => {
    navigate_app_route({
      kind: "tab",
      tab: "browser",
      library: route_ref.current.library,
    });
  }, []);

  const page_key =
    route.kind === "file" ? `file/${route.fileId}` : route.tab;
  useEffect(() => {
    if (main_ref.current) main_ref.current.scrollTop = 0;
  }, [page_key]);

  return (
    <div className="flex h-screen bg-canvas">
      {/* The wall covers the window; keep Tab out of what is behind it */}
      {!(route.kind === "tab" && route.tab === "wall") && (
        <Sidebar route={route} />
      )}
      <LinkNotices />
      <main ref={main_ref} className="min-w-0 flex-1 overflow-y-auto p-4 md:p-6">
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
        {route.kind === "tab" && route.tab === "releases" && (
          <ReleasesPage onOpenFile={openFileDetail} />
        )}
        {route.kind === "tab" && route.tab === "taste" && (
          <TastePage onOpenFile={openFileDetail} />
        )}
        {route.kind === "tab" && route.tab === "wall" && (
          <PlayWall
            library={route.library}
            onClose={closeWall}
            onOpenFile={openFileDetail}
          />
        )}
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
