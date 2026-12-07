import { describe, expect, test } from "bun:test";
import { initialState, createController } from "../src/state.ts";
import { fitText, HELP_ROWS, isRunning, layout, PAGE_SIZE, phaseNames, problemText, statusText } from "../src/presentation.ts";
import { PHASES, type HostState } from "../src/contract.ts";

describe("Chinese presentation contract", () => {
  test("all bridge phases and pending commands have Chinese labels", () => {
    for (const phase of PHASES) expect(phaseNames[phase]).toMatch(/[\u4e00-\u9fff]/);
    for (const type of ["pause", "resume", "stop"] as const) {
      expect(statusText({ ...initialState(), available: true, pending: { type } })).toContain("请稍候");
    }
    expect(problemText({ ...initialState(), problem: "Native mrp binding unavailable" })).toContain("未连接");
  });
  test("queued pause cannot hide running panels before native phase changes", () => {
    let host: HostState = { phase: "running", gameId: "a", error: null };
    const c = createController(() => ({ apiVersion: 1, listGames: () => [{ id: "a", title: "游戏" }], getState: () => host, command: () => host }));
    c.refresh(); c.send({ type: "pause" });
    expect(isRunning(c.snapshot())).toBe(true);
    expect(c.snapshot().pending?.type).toBe("pause");
    host = { ...host, phase: "paused" };
    expect(isRunning(c.refresh())).toBe(false);
    expect(c.snapshot().pending).toBeNull();
  });
  test("unchanged catalog descriptors retain row identity after refresh and selection", () => {
    let title = "游戏";
    const binding = { apiVersion: 1,
      listGames: () => [{ id: "a", title }, { id: "b", title: "另一个" }],
      getState: () => ({ phase: "idle", gameId: null, error: null }), command: () => ({ phase: "idle", gameId: null, error: null }) };
    const c = createController(() => binding);
    const first = c.refresh().games;
    expect(c.refresh().games).toBe(first);
    c.select("b"); expect(c.refresh().games).toBe(first);
    title = "更新"; expect(c.refresh(true).games).not.toBe(first);
    expect(c.snapshot().games[0].title).toBe("更新");
  });
  test("mixed-width native labels stay one line and fit their budget", () => {
    expect(fitText("短标题", 20)).toBe("短标题");
    expect(fitText("游戏名称测试超长标题", 10)).toBe("游戏名称..");
    expect(fitText("a\nb\tc", 20)).toBe("a b c");
    expect(PAGE_SIZE).toBe(7);
  });
  test("shared native keys leave the 408x544 guest at exact half scale", () => {
    expect(layout.game).toEqual({ x: 138, y: 0, width: 204, height: 272 });
    expect(layout.menu).toEqual({ x: 8, y: 8, width: 122, height: 26 });
    for (const key of layout.controls) {
      expect(key.x + key.width <= 138 || key.x >= 342).toBe(true);
      expect(key.y + key.height <= 272).toBe(true);
    }
    expect(HELP_ROWS).toContainEqual(["L / R", "数字 1 / 数字 3"]);
    expect(HELP_ROWS).toContainEqual(["三角 / Start", "数字 5 / 井号 #"]);
  });
  test("running UI has no callbacks or focus targets and old preview is absent", async () => {
    const source = await Bun.file(new URL("../src/App.tsx", import.meta.url)).text();
    const running = source.slice(source.indexOf("function RunningPanel"), source.indexOf("export default function"));
    expect(running).not.toContain("onPress");
    expect(running).not.toContain("focusable");
    expect(source).not.toContain("KeypadPreview");
    expect(source).toContain("onFrame(buttons =>");
    expect(source).toContain("focusNode(null)");
    expect(source).toContain("if (frameButtons === 0)");
    expect(source).not.toContain(">上页<");
    expect(source).not.toContain(">下页<");
    expect(source.includes("Mrpemu") || source.includes("Mrpemu-vita")).toBe(true);
  });
});
