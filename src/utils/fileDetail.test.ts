import { describe, expect, it } from "vitest";
import type { FileDetail, Tag } from "../types";
import {
  display_title,
  file_detail_as_with_metadata,
  file_detail_tab_options,
  format_file_size,
  format_last_played_at,
  local_time,
  format_play_count,
  open_with_default_player_label,
  organize_batch_label,
  rating_clear_label,
  reveal_in_explorer_label,
  split_actor_and_tags,
} from "./fileDetail";

const sample_tags: Tag[] = [
  { id: 1, name: "Ada", category: "Actor" },
  { id: 2, name: "Outdoor", category: "Tag" },
  { id: 3, name: "Bea", category: "actor" },
];

const sample_detail: FileDetail = {
  file: {
    id: 5,
    path: "C:/videos/clip.mp4",
    size: 2048,
    created_at: "2024-01-01",
    phash: "abc",
    status: "ready",
  },
  metadata: {
    file_id: 5,
    title: "Clip Title",
    studio: "StudioZ",
    release_date: "2024-02-01",
    summary: "Hi",
    cover_image: null,
    sprite_sheet_path: null,
    source_type: null,
  },
  tags: sample_tags,
  sourceIds: [],
  organizedAt: "2024-03-01",
  lastOrganizeBatchId: 3,
  lastOrganizeBatchAt: "2024-03-01 10:00:00",
};

describe("fileDetail helpers", () => {
  it("splits actors from other tags", () => {
    expect(split_actor_and_tags(sample_tags)).toEqual({
      actors: [
        { id: 1, name: "Ada", category: "Actor" },
        { id: 3, name: "Bea", category: "actor" },
      ],
      otherTags: [{ id: 2, name: "Outdoor", category: "Tag" }],
    });
  });

  it("formats sizes and titles", () => {
    expect(format_file_size(512)).toBe("512 B");
    expect(format_file_size(2048)).toContain("KB");
    expect(display_title(sample_detail)).toBe("Clip Title");
    expect(
      display_title({
        ...sample_detail,
        metadata: null,
      })
    ).toBe("clip.mp4");
  });

  it("maps detail to FileWithMetadata and organize labels", () => {
    const item = file_detail_as_with_metadata(sample_detail);
    expect(item.file.id).toBe(5);
    expect(item.metadata?.title).toBe("Clip Title");
    expect(item.organizedAt).toBe("2024-03-01");
    expect(item.metadataMergePending).toBeUndefined();
    expect(item.scrapeChoicePending).toBeUndefined();
    expect(organize_batch_label(3, "2024-03-01")).toContain("#3");
    expect(organize_batch_label(null, null)).toBeNull();
  });

  it("exposes three detail tabs", () => {
    expect(file_detail_tab_options.map((t) => t.value)).toEqual([
      "overview",
      "file",
      "metadata",
    ]);
  });

  it("exposes open and reveal action labels (#133)", () => {
    expect(open_with_default_player_label).toContain("預設播放器");
    expect(reveal_in_explorer_label).toContain("檔案總管");
  });

  it("formats play stats and rating labels (#109)", () => {
    expect(format_play_count(undefined)).toBe("0");
    expect(format_play_count(7)).toBe("7");
    expect(format_last_played_at(null)).toBe("尚未觀看");
    const local = new Date(Date.UTC(2024, 0, 2, 3, 4, 5)).toLocaleString();
    expect(format_last_played_at("2024-01-02 03:04:05")).toBe(local);
    expect(organize_batch_label(3, "2024-01-02 03:04:05")).toContain(local);
    expect(local_time("not a time")).toBe("not a time");
    expect(rating_clear_label).toContain("清除");
  });
});
