/**
 * Mrpemu-vita · UI V34 三套纯净材质设计令牌系统
 * 对应 mrp-vita/dist/ui-v34.html 的 ceramic / silky / obsidian 与纯净黑边侧翼
 */

export type ThemeId = "ceramic" | "silky" | "obsidian";

export interface ThemeColors {
  id: ThemeId;
  mode: "dark" | "light" | "retro";
  isDark: boolean;

  // V34 核心材质令牌
  canvasFrom: string;
  canvasVia?: string;
  canvasViaPos?: number;
  canvasTo: string;
  cardBg: string;
  cardSide1: string;
  cardSide2: string;
  cardSide3: string;
  cardFocusBg: string;
  cardBorder: string;
  wellBg: string;
  hairline: string;
  ink: string;
  ink2: string;
  ink3: string;
  accent: string;
  accent2: string;
  accentSoft: string;
  accentTileBg: string;
  accentGlow: string;
  ok: string;
  btnBg: string;
  overlay: string;

  // 运行侧翼令牌
  wingBgFrom: string;
  wingBgTo: string;
  wingKeyBg: string;
  wingKeyActiveBg: string;
  wingKeyBorder: string;
  wingWell: string;

  // 兼容旧属性别名
  shellBg: string;
  headerBg: string;
  footerBg: string;
  divider: string;
  cardInnerRow: string;
  cardInnerRowAlt: string;
  cardInnerRowSelected: string;
  cardInnerRowBorder: string;
  settingRowSelectedBg: string;
  btnBorder: string;
  btnSelectedBg: string;
  btnSelectedBorder: string;
  tabBg: string;
  tabBorder: string;
  tabSelectedBg: string;
  tabSelectedBorder: string;
  pillBg: string;
  pillBorder: string;
  pillActiveBg: string;
  pillActiveBorder: string;
  scrollTrack: string;
  scrollThumb: string;
  badgeBg: string;
  badgeBorder: string;
  modalBg: string;
  modalBorder: string;
  modalOverlayBg: string;
}

export const CERAMIC_THEME: ThemeColors = {
  id: "ceramic",
  mode: "light",
  isDark: false,

  canvasFrom: "#f2f1ec",
  canvasTo: "#f2f1ec",
  cardBg: "#f8f7f3",
  cardSide1: "#f3f2ed",
  cardSide2: "#ecebe5",
  cardSide3: "#e7e6df",
  cardFocusBg: "#fcfbf8",
  cardBorder: "#1c191717",
  wellBg: "#1c19170e",
  hairline: "#1c191713",
  ink: "#1c1917",
  ink2: "#57534e",
  ink3: "#969089",
  accent: "#d93829",
  accent2: "#c02c1e",
  accentSoft: "#d9382914",
  accentTileBg: "#fae8e6",
  accentGlow: "#d9382921",
  ok: "#15803d",
  btnBg: "#ffffff",
  overlay: "#18161457",

  wingBgFrom: "#ecebe5",
  wingBgTo: "#ecebe5",
  wingKeyBg: "#ffffff",
  wingKeyActiveBg: "#f8e2df",
  wingKeyBorder: "#1c19171a",
  wingWell: "#1c19170d",

  shellBg: "#f2f1ec",
  headerBg: "#f2f1ec",
  footerBg: "#f2f1ec",
  divider: "#1c191713",
  cardInnerRow: "#f3f2ed",
  cardInnerRowAlt: "#00000000",
  cardInnerRowSelected: "#d9382914",
  cardInnerRowBorder: "#1c191717",
  settingRowSelectedBg: "#d9382914",
  btnBorder: "#1c191717",
  btnSelectedBg: "#d93829",
  btnSelectedBorder: "#d93829",
  tabBg: "#1c19170e",
  tabBorder: "#1c191717",
  tabSelectedBg: "#ffffff",
  tabSelectedBorder: "#1c191717",
  pillBg: "#1c19170e",
  pillBorder: "#1c191717",
  pillActiveBg: "#ffffff",
  pillActiveBorder: "#1c191717",
  scrollTrack: "#1c19170e",
  scrollThumb: "#969089",
  badgeBg: "#ffffff",
  badgeBorder: "#1c191717",
  modalBg: "#fcfbf8",
  modalBorder: "#1c191717",
  modalOverlayBg: "#18161457",
};

export const SILKY_THEME: ThemeColors = {
  id: "silky",
  mode: "retro",
  isDark: false,

  canvasFrom: "#e8eef5",
  canvasTo: "#e8eef5",
  cardBg: "#f8fbff",
  cardSide1: "#f3f7fc",
  cardSide2: "#edf3fa",
  cardSide3: "#e4ecf5",
  cardFocusBg: "#ffffff",
  cardBorder: "#1e3a5f1f",
  wellBg: "#1e3a5f12",
  hairline: "#1e3a5f16",
  ink: "#101e30",
  ink2: "#475e78",
  ink3: "#72869f",
  accent: "#1d63dc",
  accent2: "#154fb8",
  accentSoft: "#1d63dc16",
  accentTileBg: "#e5eefc",
  accentGlow: "#1d63dc26",
  ok: "#0d9488",
  btnBg: "#ffffff",
  overlay: "#0c16265c",

  wingBgFrom: "#e4ebf4",
  wingBgTo: "#e4ebf4",
  wingKeyBg: "#ffffff",
  wingKeyActiveBg: "#dbe7fa",
  wingKeyBorder: "#0f1c2e1a",
  wingWell: "#0f1c2e0e",

  shellBg: "#e8eef5",
  headerBg: "#e8eef5",
  footerBg: "#e8eef5",
  divider: "#1e3a5f16",
  cardInnerRow: "#f3f7fc",
  cardInnerRowAlt: "#00000000",
  cardInnerRowSelected: "#1d63dc16",
  cardInnerRowBorder: "#1e3a5f1f",
  settingRowSelectedBg: "#1d63dc16",
  btnBorder: "#1e3a5f1f",
  btnSelectedBg: "#1d63dc",
  btnSelectedBorder: "#1d63dc",
  tabBg: "#1e3a5f12",
  tabBorder: "#1e3a5f1f",
  tabSelectedBg: "#ffffff",
  tabSelectedBorder: "#1e3a5f1f",
  pillBg: "#1e3a5f12",
  pillBorder: "#1e3a5f1f",
  pillActiveBg: "#ffffff",
  pillActiveBorder: "#1e3a5f1f",
  scrollTrack: "#1e3a5f12",
  scrollThumb: "#72869f",
  badgeBg: "#ffffff",
  badgeBorder: "#1e3a5f1f",
  modalBg: "#ffffff",
  modalBorder: "#1e3a5f1f",
  modalOverlayBg: "#0c16265c",
};

export const OBSIDIAN_THEME: ThemeColors = {
  id: "obsidian",
  mode: "dark",
  isDark: true,

  canvasFrom: "#111318",
  canvasTo: "#111318",
  cardBg: "#1a1d24",
  cardSide1: "#181b22",
  cardSide2: "#15181e",
  cardSide3: "#12151a",
  cardFocusBg: "#21252e",
  cardBorder: "#ffffff1c",
  wellBg: "#ffffff12",
  hairline: "#ffffff16",
  ink: "#f4f5f7",
  ink2: "#b0b4be",
  ink3: "#828794",
  accent: "#ef5343",
  accent2: "#d63d2e",
  accentSoft: "#ef534324",
  accentTileBg: "#3a2629",
  accentGlow: "#ef534338",
  ok: "#34d399",
  btnBg: "#252932",
  overlay: "#000000a8",

  wingBgFrom: "#111318",
  wingBgTo: "#111318",
  wingKeyBg: "#1e222b",
  wingKeyActiveBg: "#362123",
  wingKeyBorder: "#ffffff1c",
  wingWell: "#ffffff0c",

  shellBg: "#111318",
  headerBg: "#111318",
  footerBg: "#111318",
  divider: "#ffffff16",
  cardInnerRow: "#21252e",
  cardInnerRowAlt: "#00000000",
  cardInnerRowSelected: "#ef534324",
  cardInnerRowBorder: "#ffffff1c",
  settingRowSelectedBg: "#ef534324",
  btnBorder: "#ffffff1c",
  btnSelectedBg: "#ef5343",
  btnSelectedBorder: "#ef5343",
  tabBg: "#ffffff12",
  tabBorder: "#ffffff1c",
  tabSelectedBg: "#ef5343",
  tabSelectedBorder: "#ef5343",
  pillBg: "#ffffff12",
  pillBorder: "#ffffff1c",
  pillActiveBg: "#ef5343",
  pillActiveBorder: "#ef5343",
  scrollTrack: "#ffffff12",
  scrollThumb: "#828794",
  badgeBg: "#252932",
  badgeBorder: "#ffffff1c",
  modalBg: "#21252e",
  modalBorder: "#ffffff1c",
  modalOverlayBg: "#000000a8",
};

export const PURE_WING_PALETTE = {
  bg: "#000000",
  hairline: "#ffffff14",
  ink: "#c6c6ce",
  muted: "#767680",
  menuInk: "#9c9ca6",
  fpsInk: "#72727c",
  keyBg: "#111114",
  keyActiveBg: "#282830",
  keyBorder: "#27272d",
  keyActiveBorder: "#686878",
  keyActiveInk: "#ffffff",
  wellBg: "#08080a",
  wellBorder: "#1c1c21",
  okBg: "#26262e",
  okActiveBg: "#3e3e4c",
  okBorder: "#3c3c46",
  okActiveBorder: "#7a7a8c",
  okText: "#f4f4f5",
  actionBorder: "#202026",
  actionActiveBg: "#1c1c22",
  actionActiveBorder: "#525260",
  actionText: "#7d7d87",
  actionActiveText: "#e6e6ee",
} as const;

export const DARK_THEME = OBSIDIAN_THEME;
export const LIGHT_THEME = CERAMIC_THEME;
export const RETRO_THEME = SILKY_THEME;

export function canonicalThemeId(themeName?: string): ThemeId {
  if (themeName === "ceramic" || themeName === "light") return "ceramic";
  if (themeName === "silky" || themeName === "retro") return "silky";
  return "obsidian";
}

export function getTheme(themeName?: string): ThemeColors {
  const id = canonicalThemeId(themeName);
  if (id === "ceramic") return CERAMIC_THEME;
  if (id === "silky") return SILKY_THEME;
  return OBSIDIAN_THEME;
}
