import type { Command, Game, Phase } from "./contract.ts";
import type { UiState } from "./state.ts";
import layout from "./interaction-layout.json";

export { layout };
export const PAGE_SIZE = 7;
export const DETAIL_ROWS = 8;

/** Font 0 uses 6px Latin / 12px CJK cells at text-xs. Never discard metadata. */
export function wrapText(value: string, units = 37): string[] {
  const lines: string[] = [];
  for (const paragraph of value.replace(/\r/g, "").replace(/\t/g, " ").split("\n")) {
    let line = "", used = 0;
    for (const char of paragraph) {
      const width = char.charCodeAt(0) > 127 ? 2 : 1;
      if (used + width > units && line) { lines.push(line); line = ""; used = 0; }
      line += char; used += width;
    }
    lines.push(line);
  }
  return lines;
}
/** Native reports bytes; the detail pane shows KB (1024 bytes) with one decimal. */
export function formatFileSize(bytes: number): string {
  return `${(bytes / 1024).toFixed(1)} KB`;
}
export function detailLines(game: Game | undefined): string[] {
  if (!game) return ["选择左侧游戏查看详情"];
  const m = game.metadata;
  return [
    "应用名称：" + game.title,
    "AppID：" + (m?.appId ?? "未知"),
    "版本：" + (m?.version ?? "未知"),
    "供应商：" + (m?.vendor || "未提供"),
    "描述：" + (m?.description || "未提供"),
    "原始文件名：" + (m?.fileName || game.id),
    "文件大小：" + (m ? formatFileSize(m.fileSize) : "未知"),
  ].flatMap(line => wrapText(line));
}
export function selectedIndex(state: UiState): number {
  return state.games.findIndex(game => game.id === state.selectedId);
}
/** Scroll a single row at the boundary; L/R jumps by seven selected entries. */
export function pageWindow(top: number, direction: -1 | 1, count: number): number {
  return Math.max(0, Math.min(top + direction * PAGE_SIZE, Math.max(0, count - PAGE_SIZE)));
}
export function listWindow(index: number, top: number, count: number): number {
  const next = index < top ? index : index >= top + PAGE_SIZE ? index - PAGE_SIZE + 1 : top;
  return Math.max(0, Math.min(next, Math.max(0, count - PAGE_SIZE)));
}
/** Touch-drag step in rows: the drag moves the selection exactly like the
 *  d-pad, and [`listWindow`] keeps the window over it. */
export function stepSelection(selected: number, delta: number, count: number): number {
  if (count <= 0) return 0;
  return Math.max(0, Math.min(selected + delta, count - 1));
}
/** Circular index stepping for the ring gallery carousel. */
export function wrapSelection(selected: number, delta: number, count: number): number {
  if (count <= 0) return 0;
  return (((selected + delta) % count) + count) % count;
}
/** Both sides follow the same ring: left counts backwards, right forwards.
 *  Short lists may share neighbours across the two sides, but never repeat the
 *  selected hero or cycle through the same game twice on either side. */
export function gallerySlotIndex(current: number, offset: number, count: number): number | null {
  if (count <= 1 || offset === 0 || Math.abs(offset) >= count) return null;
  return wrapSelection(current, offset, count);
}
/** Thumb length for a `track`-tall scrollbar; a short list fills the track. */
export function scrollThumb(track: number, count: number): number {
  if (count <= PAGE_SIZE) return track;
  return Math.max(18, Math.round((track * PAGE_SIZE) / count));
}
/** Thumb offset from the track origin; 0 when everything is visible. */
export function scrollOffset(track: number, thumb: number, top: number, count: number): number {
  const max = count - PAGE_SIZE;
  if (max <= 0) return 0;
  return Math.round(((track - thumb) * Math.max(0, Math.min(top, max))) / max);
}
export const phaseNames: Record<Phase, string> = {
  idle: "准备就绪", loading: "正在启动", running: "游戏运行中", paused: "游戏已暂停", stopping: "正在返回列表", error: "运行遇到问题",
};
const commands: Record<Command["type"], string> = {
  start: "正在请求启动", pause: "正在请求暂停", resume: "正在请求继续", stop: "正在请求返回列表",
};
/** Native phase alone owns running mode, including a queued pause. */
export const isRunning = (state: UiState) => state.host?.phase === "running";
export function statusText(state: UiState): string {
  if (!state.available) return "未连接到模拟器";
  if (state.pending) return commands[state.pending.type] + "，请稍候";
  return state.host ? phaseNames[state.host.phase] : "等待状态";
}
/** Mixed-width clipping prevents long native names from overflowing a fixed row. */
export function fitText(value: string, units: number): string {
  const clean = value.replace(/[\r\n\t]/g, " ");
  let used = 0, result = "";
  for (const char of clean) {
    const next = char.charCodeAt(0) > 127 ? 2 : 1;
    if (used + next > units - 2) return result + "..";
    used += next; result += char;
  }
  return clean;
}
export function problemText(state: UiState): string {
  const error = state.problem ?? state.host?.error;
  if (!error) return "";
  const known: Record<string, string> = {
    "Native mrp binding unavailable": "模拟器接口未连接，请检查安装后刷新状态。",
    "Unsupported mrp apiVersion (expected 1)": "模拟器接口版本不兼容，请更新安装包。",
    "Incomplete native mrp binding": "模拟器接口不完整，请重新安装。",
    "Invalid listGames response": "游戏列表读取失败，请刷新状态。",
    "Invalid or duplicate game descriptor": "游戏列表数据异常，请检查游戏文件。",
    "Invalid getState/command response": "模拟器状态异常，请刷新状态。",
  };
  return known[error] ?? "模拟器报告错误：" + error;
}
export const HELP_ROWS = [
  ["方向键", "MRP 方向"], ["X", "确认"], ["方块 / 圆圈", "左软键 / 右软键"],
  ["三角 / Start", "数字 5 / 井号 #"], ["L / R", "数字 1 / 数字 3"], ["Select", "暂停并打开菜单"],
] as const;
