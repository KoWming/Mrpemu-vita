import { describe, expect, test } from "bun:test";
import type { Game } from "../src/contract.ts";
import { canonicalGallerySort, sortCatalogGames } from "../src/gallery-sort.ts";
import { pinyinSortKey } from "../src/pinyin.ts";

function makeGame(id: string, title: string, fileName: string): Game {
  return {
    id,
    title,
    metadata: {
      appId: 1,
      version: 1,
      vendor: "test",
      description: "",
      fileName,
      fileSize: 1024,
    },
  };
}

const SAMPLE: Game[] = [
  makeGame("g1", "泡泡堂", "z_ppt.mrp"),
  makeGame("g2", "傲世奇侠传", "a_asqxz.mrp"),
  makeGame("g3", "白蛇Q传", "b_bsqz.mrp"),
  makeGame("g4", "白狐", "c_bh.mrp"),
  makeGame("g5", "3D超音速飞行", "d_opysfx.mrp"),
];

describe("gallery sort", () => {
  test("canonicalGallerySort validates known values and falls back to default", () => {
    expect(canonicalGallerySort(undefined)).toBe("default");
    expect(canonicalGallerySort("bogus")).toBe("default");
    expect(canonicalGallerySort("default")).toBe("default");
    expect(canonicalGallerySort("recent")).toBe("recent");
    expect(canonicalGallerySort("name_asc")).toBe("name_asc");
    expect(canonicalGallerySort("name_desc")).toBe("name_desc");
  });

  test("default sort preserves exact original order without copying", () => {
    const out = sortCatalogGames(SAMPLE, "default", ["b_bsqz.mrp"]);
    expect(out).toBe(SAMPLE);
  });

  test("recent sort places recently played games first in MRU order and keeps unplayed in default order", () => {
    const out = sortCatalogGames(SAMPLE, "recent", ["C_BH.MRP", "a_asqxz.mrp"]);
    expect(out.map(g => g.title)).toEqual([
      "白狐",
      "傲世奇侠传",
      "泡泡堂",
      "白蛇Q传",
      "3D超音速飞行",
    ]);
  });

  test("recent sort gracefully preserves default order when no play history exists", () => {
    const out = sortCatalogGames(SAMPLE, "recent", []);
    expect(out).toBe(SAMPLE);
  });

  test("name_asc and name_desc sort deterministically by pinyin key and reverse cleanly", () => {
    const precomputed = new Map(SAMPLE.map(g => [g.id, pinyinSortKey(g.title, g.metadata?.fileName)]));
    const asc = sortCatalogGames(SAMPLE, "name_asc", [], precomputed);
    expect(asc.map(g => g.title)).toEqual([
      "3D超音速飞行",
      "傲世奇侠传",
      "白狐",
      "白蛇Q传",
      "泡泡堂",
    ]);
    const desc = sortCatalogGames(SAMPLE, "name_desc", [], precomputed);
    expect(desc.map(g => g.title)).toEqual([
      "泡泡堂",
      "白蛇Q传",
      "白狐",
      "傲世奇侠传",
      "3D超音速飞行",
    ]);
  });
});
