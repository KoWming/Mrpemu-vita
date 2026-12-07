import { describe, expect, test } from "bun:test";
import { createMenuRepeater, initialMenu, MENU_BUTTON as b, menuStep, type MenuContext, type MenuState } from "../src/menu-input.ts";
import { detailLines, DETAIL_ROWS, formatFileSize, gallerySlotIndex, listWindow, pageWindow, scrollOffset, scrollThumb, stepSelection, wrapSelection, wrapText } from "../src/presentation.ts";
import { parseGames, type GameMetadata } from "../src/contract.ts";
import { createController } from "../src/state.ts";

const ctx: MenuContext = { phase: "idle", selected: 0, count: 20, detailCount: 40, pending: false };
const step = (buttons: number, menu: MenuState = initialMenu(), context = ctx) => menuStep(menu, buttons, context);
const metadata: GameMetadata = { appId: 42, version: 9, vendor: "供应商", description: "真实描述", fileName: "original.mrp", fileSize: 12345 };

describe("menu input contract after native physical Cross/Circle swap", () => {
  test("physical Cross uses menu CIRCLE; Start also starts, Circle cancels", () => {
    expect(b.confirm).toBe(0x2000); expect(b.cancel).toBe(0x4000);
    expect(step(b.confirm).command).toBe("start");
    expect(step(b.start).command).toBe("start");
    expect(step(b.cancel).command).toBeUndefined();
    expect(step(b.cancel | b.confirm).command).toBeUndefined();
    expect(step(b.confirm, initialMenu(), { ...ctx, count: 0 }).command).toBeUndefined();
    expect(step(b.confirm, initialMenu(), { ...ctx, pending: true }).command).toBeUndefined();
  });
  test("up/down move one item, shoulders move seven, never launch", () => {
    expect(step(b.down).selected).toBe(1); expect(step(b.up).selected).toBe(0);
    expect(step(b.r).selected).toBe(7);
    expect(step(b.l, initialMenu(), { ...ctx, selected: 10 }).selected).toBe(3);
    expect(step(b.r, initialMenu(), { ...ctx, selected: 18 }).selected).toBe(19);
    expect(step(b.down).command).toBeUndefined();
    expect(listWindow(6, 0, 20)).toBe(0); expect(listWindow(7, 0, 20)).toBe(1);
    expect(listWindow(6, 7, 20)).toBe(6); expect(listWindow(19, 1, 20)).toBe(13);
    expect(pageWindow(0, 1, 20)).toBe(7);
    expect(pageWindow(0, 1, 13)).toBe(6);
    expect(pageWindow(7, -1, 20)).toBe(0);
    expect(pageWindow(0, -1, 20)).toBe(0);
  });
  test("hold repeat has initial edge, delay, repeat; action and L/R never repeat", () => {
    const repeat = createMenuRepeater();
    const frames = Array.from({ length: 32 }, () => repeat(b.down));
    expect(frames.map((value, i) => value ? i : -1).filter(i => i >= 0)).toEqual([0, 21, 26, 31]);
    repeat(0); expect(repeat(b.down)).toBe(b.down);
    for (const action of [b.confirm, b.start, b.square, b.select, b.triangle, b.l, b.r]) {
      repeat(0); expect(repeat(action)).toBe(action);
      for (let i = 0; i < 40; i++) expect(repeat(action)).toBe(0);
    }
  });
  test("detail directions scroll all lines, returning does not launch", () => {
    const detail = step(b.square).menu;
    expect(detail.mode).toBe("detail"); expect(step(b.right).menu.mode).toBe("detail");
    expect(step(b.down, detail).menu.offset).toBe(1);
    expect(step(b.r, detail).menu.offset).toBe(DETAIL_ROWS);
    expect(step(b.up, detail).menu.offset).toBe(0);
    expect(step(b.down, { ...detail, offset: 32 }).menu.offset).toBe(32);
    for (const key of [b.confirm, b.start]) expect(step(key, detail).command).toBeUndefined();
    for (const key of [b.cancel, b.square, b.left]) {
      expect(step(key, detail).menu.mode).toBe("list");
      expect(step(key, detail).command).toBeUndefined();
    }
  });
  test("Triangle help and Select settings are separate and safe", () => {
    expect(step(b.triangle).menu.mode).toBe("help");
    expect(step(b.select).menu.mode).toBe("settings");
    for (const mode of ["help", "settings"] as const) {
      for (const key of [b.cancel, b.confirm, b.start, b.select, b.triangle]) {
        const result = step(key, { ...initialMenu(), mode });
        expect(result.menu.mode).toBe("list"); expect(result.command).toBeUndefined();
      }
    }
  });
  test("paused defaults resume; stop defaults cancel and requires explicit selection", () => {
    const paused = { ...ctx, phase: "paused" };
    expect(step(b.confirm, initialMenu(), paused).command).toBe("resume");
    const choice = step(b.right, initialMenu(), paused).menu;
    expect(choice.choice).toBe(1);
    expect(step(b.start, choice, paused).command).toBe("resume");
    const stop = step(b.confirm, choice, paused).menu;
    expect(stop).toMatchObject({ mode: "stop", choice: 0 });
    expect(step(b.confirm, stop, paused).command).toBeUndefined();
    expect(step(b.cancel, stop, paused).command).toBeUndefined();
    const confirm = step(b.right, stop, paused).menu;
    expect(step(b.confirm, confirm, paused).command).toBe("stop");
    expect(step(b.cancel | b.confirm, confirm, paused).command).toBeUndefined();
    expect(step(b.cancel, initialMenu(), paused).menu.mode).toBe("stop");
  });
  test("running never dispatches any menu action; busy phases cannot start", () => {
    for (const key of Object.values(b)) {
      expect(step(key, initialMenu(), { ...ctx, phase: "running" })).toEqual({ menu: initialMenu() });
      for (const phase of ["loading", "stopping", "disconnected"]) {
        expect(step(key, initialMenu(), { ...ctx, phase }).command).toBeUndefined();
      }
    }
  });
});

describe("metadata parsing, identity, and complete readable details", () => {
  test("accept missing and null metadata and preserve each metadata field", () => {
    expect(parseGames([{ id: "a", title: "真实标题" }])).toEqual([{ id: "a", title: "真实标题" }]);
    expect(parseGames([{ id: "a", title: "标题", metadata: null }])[0].metadata).toBeNull();
    expect(parseGames([{ id: "a", title: "标题", metadata }])[0].metadata).toEqual(metadata);
    expect(parseGames([{ id: "a", title: "标题", metadata: { ...metadata, appId: null, version: null } }])[0].metadata?.appId).toBeNull();
    for (const patch of [{ appId: "42" }, { version: -1 }, { fileSize: NaN }, { fileSize: 1.5 }, { vendor: null }, { description: 3 }, { fileName: [] }]) {
      expect(() => parseGames([{ id: "a", title: "标题", metadata: { ...metadata, ...patch } }])).toThrow("metadata");
    }
  });
  test("metadata-only changes invalidate retained catalog identity", () => {
    let meta = { ...metadata };
    const binding = { apiVersion: 1, listGames: () => [{ id: "a", title: "标题", metadata: meta }],
      getState: () => ({ phase: "idle", gameId: null, error: null }), command: () => ({ phase: "idle", gameId: null, error: null }) };
    const c = createController(() => binding);
    let games = c.refresh().games; expect(c.refresh().games).toBe(games);
    for (const field of ["appId", "version", "vendor", "description", "fileName", "fileSize"] as const) {
      meta = { ...meta, [field]: typeof meta[field] === "number" ? Number(meta[field]) + 1 : String(meta[field]) + "更新" };
      expect(c.refresh(true).games).not.toBe(games); games = c.snapshot().games;
      expect(games[0].metadata?.[field]).toBe(meta[field]);
      expect(c.refresh().games).toBe(games);
    }
  });
  test("long metadata wraps without truncation and exposes all required fields", () => {
    const description = "这是很长的真实描述ABC".repeat(30);
    expect(wrapText(description).join("")).toBe(description);
    const lines = detailLines({ id: "a", title: "应用真实名称", metadata: { ...metadata, description } });
    const all = lines.join("");
    for (const value of ["应用名称：应用真实名称", "AppID：42", "版本：9", "供应商：供应商", description, "原始文件名：original.mrp", "文件大小：12.1 KB"]) expect(all).toContain(value);
    expect(lines.length).toBeGreaterThan(DETAIL_ROWS);
    expect(all).not.toContain("..");
    expect(detailLines({ id: "legacy.mrp", title: "旧应用" }).join("")).toContain("原始文件名：legacy.mrp");
  });
  test("touch drag steps the selection like the d-pad and clamps at both ends", () => {
    expect(stepSelection(0, 1, 13)).toBe(1);
    expect(stepSelection(0, -1, 13)).toBe(0);
    expect(stepSelection(12, 1, 13)).toBe(12);
    expect(stepSelection(5, -9, 13)).toBe(0);
    expect(stepSelection(0, 0, 0)).toBe(0);
    // Five rows from the top keeps the first window; five more push it down.
    let selected = stepSelection(0, 5, 13);
    expect(listWindow(selected, 0, 13)).toBe(0);
    selected = stepSelection(selected, 5, 13);
    expect(selected).toBe(10);
    expect(listWindow(selected, 0, 13)).toBe(4);
  });
  test("scrollbar thumb length and offset track the visible window", () => {
    expect(scrollThumb(186, 7)).toBe(186);
    expect(scrollOffset(186, 186, 0, 7)).toBe(0);
    expect(scrollThumb(186, 13)).toBe(100);
    expect(scrollOffset(186, 100, 0, 13)).toBe(0);
    expect(scrollOffset(186, 100, 3, 13)).toBe(43);
    expect(scrollOffset(186, 100, 6, 13)).toBe(86);
    // A very long list never collapses the thumb below a usable size.
    expect(scrollThumb(186, 400)).toBe(18);
    expect(scrollOffset(186, 18, 393, 400)).toBe(168);
    // Offset stays inside the track even when the window is stale.
    expect(scrollOffset(186, 100, 99, 13)).toBe(86);
  });
  test("file size renders as KB with one decimal and no Chinese byte unit", () => {
    expect(formatFileSize(0)).toBe("0.0 KB");
    expect(formatFileSize(1024)).toBe("1.0 KB");
    expect(formatFileSize(12345)).toBe("12.1 KB");
    expect(formatFileSize(295540)).toBe("288.6 KB");
    expect(formatFileSize(4194304)).toBe("4096.0 KB");
    const line = detailLines({ id: "a", title: "t", metadata: { ...metadata, fileSize: 295540 } });
    expect(line).toContain("文件大小：288.6 KB");
    expect(line.join("")).not.toContain("字节");
  });
  test("ring gallery wraps both sides and keeps small lists free of repeated hero cards", () => {
    // Wrap selection
    expect(wrapSelection(0, -1, 1173)).toBe(1172);
    expect(wrapSelection(0, -5, 1173)).toBe(1168);
    expect(wrapSelection(1172, 1, 1173)).toBe(0);
    expect(wrapSelection(1170, 5, 1173)).toBe(2);
    expect(wrapSelection(0, -1, 0)).toBe(0);

    // Large library at first game (index 0): left slots descend from last game
    const offsets = [-4, -3, -2, -1, 1, 2, 3, 4];
    expect(offsets.map(o => gallerySlotIndex(0, o, 1173))).toEqual([1169, 1170, 1171, 1172, 1, 2, 3, 4]);
    // At last game (index 1172): right slots wrap back to 0, 1, 2, 3
    expect(offsets.map(o => gallerySlotIndex(1172, o, 1173))).toEqual([1168, 1169, 1170, 1171, 0, 1, 2, 3]);

    // Each side can preview every other game once. Short rings share neighbours
    // across the two sides instead of leaving the left side empty.
    for (let count = 1; count <= 10; count++) {
      const resolved = offsets.map(o => gallerySlotIndex(0, o, count)).filter((v): v is number => v !== null);
      expect(resolved.length).toBe(2 * Math.min(4, count - 1));
      expect(resolved).not.toContain(0);
      for (const side of [offsets.slice(0, 4), offsets.slice(4)]) {
        const indices = side.map(o => gallerySlotIndex(0, o, count)).filter((v): v is number => v !== null);
        expect(new Set(indices).size).toBe(indices.length);
      }
    }
    expect(offsets.map(o => gallerySlotIndex(0, o, 1))).toEqual([null, null, null, null, null, null, null, null]);
    expect(offsets.map(o => gallerySlotIndex(0, o, 3))).toEqual([null, null, 1, 2, 1, 2, null, null]);
  });
});
