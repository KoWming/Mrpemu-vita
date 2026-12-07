import { describe, expect, test } from "bun:test";
import {
  calcScrollOffset,
  calcScrollThumb,
  clampListWindow,
  createListMomentum,
  LIST_TRACK_HEIGHT,
  LIST_TRACK_TOP_Y,
  scrubListToY,
  scrollSwipeSteps,
  shiftListWindow,
} from "../src/list-scroll.ts";

describe("list scrollbar and natural swipe scroll", () => {
  test("swipe UP (fdy < 0) scrolls list DOWN (+steps), swipe DOWN (fdy > 0) scrolls list UP (-steps)", () => {
    const up = scrollSwipeSteps(-40, 18);
    expect(up.steps).toBe(2);
    expect(up.remainder).toBe(-4);

    const down = scrollSwipeSteps(40, 18);
    expect(down.steps).toBe(-2);
    expect(down.remainder).toBe(4);

    const small = scrollSwipeSteps(-10, 18);
    expect(small.steps).toBe(0);
    expect(small.remainder).toBe(-10);
  });

  test("shiftListWindow scrolls visible window immediately and preserves slot", () => {
    expect(shiftListWindow(0, 0, 3, 1173, 8)).toEqual({ top: 3, index: 3 });
    expect(shiftListWindow(3, 5, 4, 1173, 8)).toEqual({ top: 7, index: 9 });
    expect(shiftListWindow(7, 9, -4, 1173, 8)).toEqual({ top: 3, index: 5 });
    // At bottom limit, swipe UP can still advance selection to the last row
    expect(shiftListWindow(1165, 1165, 3, 1173, 8)).toEqual({ top: 1165, index: 1168 });
    expect(shiftListWindow(1165, 1170, 10, 1173, 8)).toEqual({ top: 1165, index: 1172 });
    // Short list never shifts top, still moves selection
    expect(shiftListWindow(0, 0, 2, 5, 8)).toEqual({ top: 0, index: 2 });
  });

  test("scrollbar thumb size and offset stay bounded for small and 1173-item lists", () => {
    expect(calcScrollThumb(LIST_TRACK_HEIGHT, 5, 8)).toBe(LIST_TRACK_HEIGHT);
    expect(calcScrollOffset(LIST_TRACK_HEIGHT, LIST_TRACK_HEIGHT, 0, 5, 8)).toBe(0);

    const thumbBig = calcScrollThumb(LIST_TRACK_HEIGHT, 1173, 8);
    expect(thumbBig).toBe(20); // minimum grab-friendly thumb
    expect(calcScrollOffset(LIST_TRACK_HEIGHT, thumbBig, 0, 1173, 8)).toBe(0);
    expect(calcScrollOffset(LIST_TRACK_HEIGHT, thumbBig, 1165, 1173, 8)).toBe(LIST_TRACK_HEIGHT - thumbBig);
  });

  test("scrubListToY maps top/middle/bottom of track across the full 1173-game library", () => {
    const thumb = calcScrollThumb(LIST_TRACK_HEIGHT, 1173, 8);
    const atTop = scrubListToY(LIST_TRACK_TOP_Y, LIST_TRACK_TOP_Y, LIST_TRACK_HEIGHT, thumb, 1173, 8);
    expect(atTop).toEqual({ top: 0, index: 0 });

    const atMid = scrubListToY(LIST_TRACK_TOP_Y + LIST_TRACK_HEIGHT / 2, LIST_TRACK_TOP_Y, LIST_TRACK_HEIGHT, thumb, 1173, 8);
    expect(atMid.top).toBeGreaterThan(550);
    expect(atMid.top).toBeLessThan(620);
    expect(atMid.index).toBeGreaterThanOrEqual(atMid.top);
    expect(atMid.index).toBeLessThanOrEqual(atMid.top + 7);

    const atBottom = scrubListToY(LIST_TRACK_TOP_Y + LIST_TRACK_HEIGHT, LIST_TRACK_TOP_Y, LIST_TRACK_HEIGHT, thumb, 1173, 8);
    expect(atBottom).toEqual({ top: 1165, index: 1172 });
  });

  test("clampListWindow keeps D-pad selection visible", () => {
    expect(clampListWindow(0, 0, 100, 8)).toBe(0);
    expect(clampListWindow(7, 0, 100, 8)).toBe(0);
    expect(clampListWindow(8, 0, 100, 8)).toBe(1);
    expect(clampListWindow(2, 5, 100, 8)).toBe(2);
    expect(clampListWindow(99, 10, 100, 8)).toBe(92);
  });

  test("momentum coasts smoothly in natural direction on fast flick and ignores slow drag", () => {
    const m = createListMomentum();
    m.kick(-120, 1173); // slow drag: no inertia
    expect(m.active).toBe(false);
    expect(m.step()).toBe(0);

    // Fast flick UP (vy < 0) -> positive steps (scroll DOWN)
    m.kick(-900, 1173);
    expect(m.active).toBe(true);
    let totalMoved = 0;
    for (let i = 0; i < 60 && m.active; i++) {
      totalMoved += m.step();
    }
    expect(totalMoved).toBeGreaterThan(10);
    expect(m.active).toBe(false);

    // Fast flick DOWN (vy > 0) -> negative steps (scroll UP)
    m.kick(900, 1173);
    let totalBack = 0;
    for (let i = 0; i < 60 && m.active; i++) {
      totalBack += m.step();
    }
    expect(totalBack).toBeLessThan(-10);
  });
});
