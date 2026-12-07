export const LIST_VISIBLE_ROWS = 8;
export const LIST_ROW_HEIGHT = 22;
export const LIST_TRACK_HEIGHT = LIST_VISIBLE_ROWS * LIST_ROW_HEIGHT; // 176
export const LIST_TRACK_TOP_Y = 44; // 38 (card top) + 1 (border) + 5 (paddingT)
export const LIST_SWIPE_STEP_PX = 18;

export function maxListTop(total: number, pageSize = LIST_VISIBLE_ROWS): number {
  return Math.max(0, total - pageSize);
}

/** Keep `index` inside the visible `[top, top + pageSize - 1]` window. */
export function clampListWindow(
  index: number,
  top: number,
  total: number,
  pageSize = LIST_VISIBLE_ROWS,
): number {
  const maxTop = maxListTop(total, pageSize);
  if (maxTop <= 0) return 0;
  const clampedIdx = Math.max(0, Math.min(index, total - 1));
  let next = Math.max(0, Math.min(top, maxTop));
  if (clampedIdx < next) next = clampedIdx;
  else if (clampedIdx >= next + pageSize) next = clampedIdx - pageSize + 1;
  return Math.max(0, Math.min(next, maxTop));
}

/** Thumb length in logical px for a `trackHeight`-tall scrollbar. */
export function calcScrollThumb(
  trackHeight: number,
  total: number,
  pageSize = LIST_VISIBLE_ROWS,
  minThumb = 20,
): number {
  if (total <= pageSize) return trackHeight;
  return Math.max(minThumb, Math.min(trackHeight, Math.round((trackHeight * pageSize) / total)));
}

/** Thumb Y offset inside the scrollbar track. */
export function calcScrollOffset(
  trackHeight: number,
  thumbHeight: number,
  top: number,
  total: number,
  pageSize = LIST_VISIBLE_ROWS,
): number {
  const maxTop = maxListTop(total, pageSize);
  if (maxTop <= 0 || thumbHeight >= trackHeight) return 0;
  const clamped = Math.max(0, Math.min(top, maxTop));
  return Math.round(((trackHeight - thumbHeight) * clamped) / maxTop);
}

/**
 * Natural mobile scroll direction:
 * - Swipe UP (`accumulatedFdy < 0`) -> positive `steps` (scroll list DOWN toward later items)
 * - Swipe DOWN (`accumulatedFdy > 0`) -> negative `steps` (scroll list UP toward earlier items)
 */
export function scrollSwipeSteps(
  accumulatedFdy: number,
  rowPx = LIST_SWIPE_STEP_PX,
): { steps: number; remainder: number } {
  const steps = Math.trunc(-accumulatedFdy / rowPx);
  if (steps === 0) return { steps: 0, remainder: accumulatedFdy };
  return { steps, remainder: accumulatedFdy + steps * rowPx };
}

/**
 * Shift visible window by `delta` rows (`+` down, `-` up) while keeping the
 * selected row cleanly inside the visible viewport. When already pinned at the
 * top/bottom limit, still advances the selection toward the boundary item.
 */
export function shiftListWindow(
  top: number,
  index: number,
  delta: number,
  total: number,
  pageSize = LIST_VISIBLE_ROWS,
): { top: number; index: number } {
  if (total <= 0) return { top: 0, index: 0 };
  const maxTop = maxListTop(total, pageSize);
  const clampedTop = Math.max(0, Math.min(top, maxTop));
  const clampedIdx = Math.max(0, Math.min(index, total - 1));
  if (delta === 0) return { top: clampedTop, index: clampedIdx };

  const nextTop = Math.max(0, Math.min(clampedTop + delta, maxTop));
  const moved = nextTop - clampedTop;
  if (moved !== 0) {
    const rel = Math.max(0, Math.min(pageSize - 1, clampedIdx - clampedTop));
    const nextIdx = Math.max(0, Math.min(total - 1, nextTop + rel));
    return { top: nextTop, index: nextIdx };
  }
  const nextIdx = Math.max(0, Math.min(total - 1, clampedIdx + delta));
  return { top: nextTop, index: nextIdx };
}

/**
 * Map a touch Y coordinate on the right-side scrollbar track directly to a
 * proportional `(top, index)` position across the entire list.
 */
export function scrubListToY(
  y: number,
  trackTopY: number,
  trackHeight: number,
  thumbHeight: number,
  total: number,
  pageSize = LIST_VISIBLE_ROWS,
): { top: number; index: number } {
  if (total <= 0) return { top: 0, index: 0 };
  const maxTop = maxListTop(total, pageSize);
  if (maxTop <= 0) {
    const frac = Math.max(0, Math.min(1, (y - trackTopY) / Math.max(1, trackHeight)));
    const idx = Math.min(total - 1, Math.floor(frac * total));
    return { top: 0, index: idx };
  }
  const usable = Math.max(1, trackHeight - thumbHeight);
  const frac = Math.max(0, Math.min(1, (y - trackTopY - thumbHeight / 2) / usable));
  const top = Math.round(frac * maxTop);
  const rawIdx = Math.round(frac * (total - 1));
  const index = Math.max(top, Math.min(Math.min(total - 1, top + pageSize - 1), rawIdx));
  return { top, index };
}

export interface ListMomentum {
  kick(vy: number, total: number): void;
  step(): number;
  stop(): void;
  readonly active: boolean;
}

/**
 * Lightweight frame-stepped inertia for quick flicks on long lists.
 * Negative `vy` (flick UP) produces positive row steps (scroll DOWN);
 * positive `vy` (flick DOWN) produces negative row steps (scroll UP).
 */
export function createListMomentum(): ListMomentum {
  let velocity = 0;
  let carry = 0;
  return {
    kick(vy: number, total: number) {
      if (total <= 1 || Math.abs(vy) < 220) {
        velocity = 0;
        carry = 0;
        return;
      }
      const base = (-vy / 60) / 14;
      const boost = total > 80 ? Math.min(2.6, 1 + Math.max(0, Math.abs(vy) - 420) / 700) : 1;
      velocity = Math.max(-18, Math.min(18, base * boost));
      carry = 0;
    },
    step(): number {
      if (Math.abs(velocity) < 0.08) {
        velocity = 0;
        carry = 0;
        return 0;
      }
      carry += velocity;
      const whole = Math.trunc(carry);
      carry -= whole;
      velocity *= 0.90;
      return whole;
    },
    stop() {
      velocity = 0;
      carry = 0;
    },
    get active() {
      return Math.abs(velocity) >= 0.08;
    },
  };
}
