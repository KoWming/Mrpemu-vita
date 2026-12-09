/** Official MopO APK (`libMrpoid_V2034`) 5-mode display filter helper. */

export type ScreenFilterId = "none" | "hd" | "lcd" | "retro" | "texture";

export const SCREEN_FILTER_OPTIONS: readonly { label: string; value: ScreenFilterId }[] = [
  { label: "无", value: "none" },
  { label: "高清", value: "hd" },
  { label: "液晶", value: "lcd" },
  { label: "复古", value: "retro" },
  { label: "质感", value: "texture" },
] as const;

/** Normalize canonical and legacy (`"linear"` / `"point"` / `"normal"` / `"lcd3x"`) filter values. */
export function canonicalScreenFilter(raw?: string | null): ScreenFilterId {
  switch ((raw ?? "").trim().toLowerCase()) {
    case "hd":
    case "高清":
      return "hd";
    case "lcd":
    case "lcd3x":
    case "液晶":
      return "lcd";
    case "retro":
    case "复古":
      return "retro";
    case "texture":
    case "质感":
      return "texture";
    default:
      return "none";
  }
}

export function stepScreenFilter(current: string | undefined | null, dir: number): ScreenFilterId {
  const cur = canonicalScreenFilter(current);
  const idx = SCREEN_FILTER_OPTIONS.findIndex(o => o.value === cur);
  const len = SCREEN_FILTER_OPTIONS.length;
  return SCREEN_FILTER_OPTIONS[((idx >= 0 ? idx : 0) + dir + len) % len].value;
}

export function screenFilterLabel(raw?: string | null): string {
  const id = canonicalScreenFilter(raw);
  return SCREEN_FILTER_OPTIONS.find(o => o.value === id)?.label ?? "无";
}
