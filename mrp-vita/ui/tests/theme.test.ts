import { describe, expect, test } from "bun:test";
import { canonicalThemeId, getTheme, PURE_WING_PALETTE } from "../src/theme.ts";

describe("matte material and running key palette", () => {
  for (const id of ["ceramic", "silky", "obsidian"] as const) {
    test(`${id} keeps the canvas and wings solid, with no highlight stops`, () => {
      const theme = getTheme(id);
      expect(theme.canvasFrom).toMatch(/^#[\da-f]{6}$/i);
      expect(theme.canvasTo).toBe(theme.canvasFrom);
      expect(theme.canvasVia).toBeUndefined();
      expect(theme.canvasViaPos).toBeUndefined();
      expect(theme.shellBg).toBe(theme.canvasFrom);
      expect(theme.headerBg).toBe(theme.shellBg);
      expect(theme.footerBg).toBe(theme.shellBg);
      expect(theme.wingBgTo).toBe(theme.wingBgFrom);
    });

    test(`${id} distinguishes a pressed key without changing its accent`, () => {
      const theme = getTheme(id);
      expect(theme.wingKeyActiveBg).not.toBe(theme.wingKeyBg);
      expect(theme.accent).toMatch(/^#[\da-f]{6}$/i);
      expect(theme.accent2).not.toBe(theme.accent);
    });
  }

  test("saved legacy theme names preserve the chosen palette", () => {
    for (const [legacy, id] of [["light", "ceramic"], ["retro", "silky"], ["dark", "obsidian"]] as const) {
      expect(canonicalThemeId(legacy)).toBe(id);
      expect(getTheme(legacy)).toBe(getTheme(id));
    }
    expect(getTheme(undefined)).toBe(getTheme("obsidian"));
  });

  test("pure wings remain black and have a distinct press state", () => {
    expect(PURE_WING_PALETTE.bg).toBe("#000000");
    expect(PURE_WING_PALETTE.keyActiveBg).not.toBe(PURE_WING_PALETTE.keyBg);
    expect(PURE_WING_PALETTE.keyActiveBorder).not.toBe(PURE_WING_PALETTE.keyBorder);
  });
});
