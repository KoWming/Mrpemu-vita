import type { Command } from "./contract.ts";
import { DETAIL_ROWS, PAGE_SIZE } from "./presentation.ts";

// Host menu_buttons swaps physical Cross/Circle BEFORE PocketJS sees them.
// Keep guest/running mappings out of this menu-only state machine.
export const MENU_BUTTON = {
  select: 0x0001, start: 0x0008, up: 0x0010, right: 0x0020,
  down: 0x0040, left: 0x0080, l: 0x0100, r: 0x0200,
  triangle: 0x1000, confirm: 0x2000, cancel: 0x4000, square: 0x8000,
} as const;
export type MenuMode = "list" | "detail" | "help" | "instructions" | "stop" | "store" | "settings" | "mopo";
export interface MenuState { mode: MenuMode; offset: number; choice: number }
export const initialMenu = (): MenuState => ({ mode: "list", offset: 0, choice: 0 });
export interface MenuContext {
  phase: string; selected: number; count: number; detailCount: number; pending: boolean;
}
export interface MenuResult { menu: MenuState; selected?: number; command?: Command["type"] }

/** One semantic action per frame. Cancel wins chords and never starts/resumes. */
export function menuStep(menu: MenuState, buttons: number, context: MenuContext): MenuResult {
  const b = MENU_BUTTON;
  const out: MenuResult = { menu };
  if (context.phase === "running" || buttons === 0) return out;
  const set = (patch: Partial<MenuState>) => { out.menu = { ...menu, ...patch }; return out; };
  if (buttons & b.cancel) {
    if (menu.mode !== "list") return set({ mode: "list", choice: 0 });
    if (context.phase === "paused") return set({ mode: "stop", choice: 0 });
    return out;
  }
  if (menu.mode === "help" || menu.mode === "instructions" || menu.mode === "settings") {
    if (buttons & (b.triangle | b.select | b.confirm | b.start)) return set({ mode: "list", choice: 0 });
    return out;
  }
  if (menu.mode === "stop") {
    if (buttons & (b.left | b.up)) return set({ choice: 0 });
    if (buttons & (b.right | b.down)) return set({ choice: 1 });
    if (buttons & (b.confirm | b.start)) {
      if (menu.choice === 1) out.command = "stop";
      return set({ mode: "list", choice: 0 });
    }
    return out;
  }
  if (buttons & b.triangle) return set({ mode: "help" });
  if (buttons & b.select) return set({ mode: "settings" });
  if (menu.mode === "detail") {
    if (buttons & (b.square | b.left)) return set({ mode: "list" });
    const delta = buttons & b.up ? -1 : buttons & b.down ? 1 : buttons & b.l ? -DETAIL_ROWS : buttons & b.r ? DETAIL_ROWS : 0;
    // Cross/Start are deliberately inert in the scroll mode.
    return set({ offset: Math.max(0, Math.min(menu.offset + delta, Math.max(0, context.detailCount - DETAIL_ROWS))) });
  }
  if (context.phase === "paused") {
    if (buttons & (b.left | b.up)) return set({ choice: 0 });
    if (buttons & (b.right | b.down)) return set({ choice: 1 });
    if (buttons & b.start) { out.command = "resume"; return out; }
    if (buttons & b.confirm) {
      if (menu.choice === 1) return set({ mode: "stop", choice: 0 });
      out.command = "resume";
    }
    return out;
  }
  if (context.phase !== "idle" && context.phase !== "error") return out;
  if (buttons & (b.square | b.right)) return set({ mode: "detail" });
  if (context.pending) return out;
  const delta = buttons & b.up ? -1 : buttons & b.down ? 1 : buttons & b.l ? -PAGE_SIZE : buttons & b.r ? PAGE_SIZE : 0;
  if (delta && context.count) {
    out.selected = Math.max(0, Math.min(context.selected + delta, context.count - 1));
    return set({ offset: 0 });
  }
  if (buttons & (b.confirm | b.start) && context.count) out.command = "start";
  return out;
}

/** 60Hz host: initial edge, 350ms delay, then 83ms repeat. Actions never repeat. */
export function createMenuRepeater() {
  let previous = 0, held = 0;
  const directions = MENU_BUTTON.up | MENU_BUTTON.down | MENU_BUTTON.left | MENU_BUTTON.right;
  return (buttons: number) => {
    const pressed = buttons & ~previous;
    const dir = buttons & directions;
    held = dir && dir === (previous & directions) ? held + 1 : 0;
    previous = buttons;
    return pressed | (dir && held >= 21 && (held - 21) % 5 === 0 ? dir : 0);
  };
}
