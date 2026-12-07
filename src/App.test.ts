import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi, beforeEach } from "vitest";
import {
  format_app_route,
  parse_app_route,
} from "./utils/appRoute";
import { default_library_filter_draft } from "./utils/libraryQuery";

vi.mock("./components/FileBrowser", () => ({
  default: () => createElement("div", null, "FileBrowserMock"),
}));
vi.mock("./components/FileDetailPage", () => ({
  default: (props: { fileId: number }) =>
    createElement("div", null, `FileDetailMock:${props.fileId}`),
}));
vi.mock("./components/ManualOrganize", () => ({
  default: () => createElement("div", null, "OrganizeMock"),
}));
vi.mock("./components/Settings", () => ({
  default: () => createElement("div", null, "SettingsMock"),
}));
vi.mock("./components/ErrorLogPanel", () => ({
  default: () => createElement("div", null, "ErrorsMock"),
}));

describe("App hash routing", () => {
  beforeEach(() => {
    window.location.hash = "";
  });

  it("parses browser and detail routes used by App", () => {
    expect(parse_app_route("#/").kind).toBe("tab");
    expect(parse_app_route("#/files/3").kind).toBe("file");
    expect(
      format_app_route({
        kind: "tab",
        tab: "organize",
        library: default_library_filter_draft(),
      })
    ).toBe("#/organize");
  });

  it("renders detail route content from the hash", async () => {
    window.location.hash = "#/files/21";
    const { default: App } = await import("./App");
    const html = renderToStaticMarkup(createElement(App));
    expect(html).toContain("FileDetailMock:21");
    expect(html).toContain("Intelligent DAM");
  });

  it("renders library tab by default", async () => {
    window.location.hash = "#/";
    const { default: App } = await import("./App");
    const html = renderToStaticMarkup(createElement(App));
    expect(html).toContain("FileBrowserMock");
  });
});
