import { describe, expect, test } from "bun:test";
import { gallerySlotIndex, stepSelection, wrapSelection } from "../src/presentation.ts";

const leftSlots = [-1, -2, -3, -4];
const rightSlots = [1, 2, 3, 4];

describe("circular library gallery", () => {
  test("the first game shows the last games in descending order on its left", () => {
    expect(leftSlots.map(offset => gallerySlotIndex(0, offset, 1173)))
      .toEqual([1172, 1171, 1170, 1169]);
    expect(rightSlots.map(offset => gallerySlotIndex(0, offset, 1173)))
      .toEqual([1, 2, 3, 4]);
  });

  test("the last game shows the first games in ascending order on its right", () => {
    expect(rightSlots.map(offset => gallerySlotIndex(1172, offset, 1173)))
      .toEqual([0, 1, 2, 3]);
    expect(leftSlots.map(offset => gallerySlotIndex(1172, offset, 1173)))
      .toEqual([1171, 1170, 1169, 1168]);
  });

  test("middle cards keep their natural order", () => {
    expect([...leftSlots].reverse().concat(rightSlots)
      .map(offset => gallerySlotIndex(6, offset, 20)))
      .toEqual([2, 3, 4, 5, 7, 8, 9, 10]);
  });

  test("a two-game gallery has a neighbour on both sides", () => {
    expect(gallerySlotIndex(0, -1, 2)).toBe(1);
    expect(gallerySlotIndex(0, 1, 2)).toBe(1);
    expect(gallerySlotIndex(1, -1, 2)).toBe(0);
    expect(gallerySlotIndex(1, 1, 2)).toBe(0);
    expect(gallerySlotIndex(0, -2, 2)).toBeNull();
    expect(gallerySlotIndex(0, 2, 2)).toBeNull();
  });

  test("small and filtered lists remain circular without repeating the hero", () => {
    for (let count = 2; count <= 9; count++) {
      for (let current = 0; current < count; current++) {
        expect(gallerySlotIndex(current, -1, count)).toBe((current + count - 1) % count);
        expect(gallerySlotIndex(current, 1, count)).toBe((current + 1) % count);
        for (const offset of leftSlots.concat(rightSlots)) {
          const index = gallerySlotIndex(current, offset, count);
          if (Math.abs(offset) >= count) {
            expect(index).toBeNull();
          } else {
            expect(index).toBeGreaterThanOrEqual(0);
            expect(index).toBeLessThan(count);
            expect(index).not.toBe(current);
          }
        }
      }
    }
  });

  test("empty and single-game libraries do not invent side cards", () => {
    for (const count of [0, 1]) {
      for (const offset of leftSlots.concat([0], rightSlots)) {
        expect(gallerySlotIndex(0, offset, count)).toBeNull();
      }
      expect(wrapSelection(0, -5, count)).toBe(0);
    }
  });

  test("d-pad, quick-flip and multi-step swipes wrap in both directions", () => {
    expect(wrapSelection(0, -1, 1173)).toBe(1172);
    expect(wrapSelection(1172, 1, 1173)).toBe(0);
    expect(wrapSelection(0, -5, 1173)).toBe(1168);
    expect(wrapSelection(1172, 5, 1173)).toBe(4);
    expect(wrapSelection(0, -37, 3)).toBe(2);
    expect(wrapSelection(2, 37, 3)).toBe(0);
  });

  test("grid navigation retains its non-circular boundary behaviour", () => {
    expect(stepSelection(0, -1, 1173)).toBe(0);
    expect(stepSelection(1172, 1, 1173)).toBe(1172);
  });
});
