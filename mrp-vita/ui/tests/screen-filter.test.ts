import { describe, expect, test } from "bun:test";
import {
  canonicalScreenFilter,
  SCREEN_FILTER_OPTIONS,
  screenFilterLabel,
  stepScreenFilter,
} from "../src/screen-filter.ts";

describe("screen-filter", () => {
  test("matches official MopO APK 5-filter order and Chinese labels", () => {
    expect(SCREEN_FILTER_OPTIONS.map(o => o.value)).toEqual([
      "none",
      "hd",
      "lcd",
      "retro",
      "texture",
    ]);
    expect(SCREEN_FILTER_OPTIONS.map(o => o.label)).toEqual([
      "无",
      "高清",
      "液晶",
      "复古",
      "质感",
    ]);
  });

  test("normalizes canonical, Chinese, and legacy filter values", () => {
    expect(canonicalScreenFilter(undefined)).toBe("none");
    expect(canonicalScreenFilter(null)).toBe("none");
    expect(canonicalScreenFilter("")).toBe("none");
    expect(canonicalScreenFilter("linear")).toBe("none");
    expect(canonicalScreenFilter("point")).toBe("none");
    expect(canonicalScreenFilter("normal")).toBe("none");
    expect(canonicalScreenFilter("HD")).toBe("hd");
    expect(canonicalScreenFilter("高清")).toBe("hd");
    expect(canonicalScreenFilter("lcd")).toBe("lcd");
    expect(canonicalScreenFilter("lcd3x")).toBe("lcd");
    expect(canonicalScreenFilter("液晶")).toBe("lcd");
    expect(canonicalScreenFilter("retro")).toBe("retro");
    expect(canonicalScreenFilter("复古")).toBe("retro");
    expect(canonicalScreenFilter("texture")).toBe("texture");
    expect(canonicalScreenFilter("质感")).toBe("texture");
  });

  test("steps forward and backward with wrap-around", () => {
    expect(stepScreenFilter("none", 1)).toBe("hd");
    expect(stepScreenFilter("hd", 1)).toBe("lcd");
    expect(stepScreenFilter("lcd", 1)).toBe("retro");
    expect(stepScreenFilter("retro", 1)).toBe("texture");
    expect(stepScreenFilter("texture", 1)).toBe("none");

    expect(stepScreenFilter("none", -1)).toBe("texture");
    expect(stepScreenFilter("texture", -1)).toBe("retro");
    expect(stepScreenFilter("linear", 1)).toBe("hd");
    expect(stepScreenFilter("point", -1)).toBe("texture");
  });

  test("resolves localized display labels", () => {
    expect(screenFilterLabel("none")).toBe("无");
    expect(screenFilterLabel("linear")).toBe("无");
    expect(screenFilterLabel("hd")).toBe("高清");
    expect(screenFilterLabel("lcd3x")).toBe("液晶");
    expect(screenFilterLabel("retro")).toBe("复古");
    expect(screenFilterLabel("texture")).toBe("质感");
  });
});
