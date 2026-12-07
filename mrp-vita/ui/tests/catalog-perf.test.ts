import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { canCommand, createController } from "../src/state.ts";
import { getInitialLetter } from "../src/pinyin.ts";
import { gallerySlotIndex } from "../src/presentation.ts";
import type { Command, Game, HostState } from "../src/contract.ts";

// Bun's default package condition resolves "solid-js" to dist/server.js (SSR no-op).
// Load the client reactive runtime explicitly so createMemo/indexArray execute reactively.
const solidClientPath = resolve(import.meta.dir, "../node_modules/solid-js/dist/solid.js");
const solid = (await import(solidClientPath)) as typeof import("solid-js");

function makeCatalog(count: number): Game[] {
  const prefixes = ["泡泡堂", "俄罗斯方块", "仙剑奇侠传", "超级玛丽", "斗地主", "贪吃蛇", "三国志", "中国象棋", "雷电", "冒险岛", "Alpha", "Zelda"];
  return Array.from({ length: count }, (_, i) => ({
    id: `game-${String(i).padStart(4, "0")}.mrp`,
    title: `${prefixes[i % prefixes.length]} ${i + 1}`,
    metadata: {
      appId: 100000 + i,
      version: 1,
      fileName: `game-${String(i).padStart(4, "0")}.mrp`,
      vendor: `厂商${(i % 10) + 1}`,
      description: `第 ${i + 1} 款测试游戏描述`,
      fileSize: 65536 + (i % 64) * 2048,
    },
  }));
}

describe("1,200-game catalog selection and fine-grained reactivity regression", () => {
  test("state.ts select and canCommand stay O(1) and preserve games reference across 1,200 games", () => {
    const games = makeCatalog(1200);
    let host: HostState = { phase: "idle", gameId: null, error: null, catalogVersion: 1 };
    const sent: Command[] = [];
    const controller = createController(() => ({
      apiVersion: 1,
      listGames: () => games,
      getState: () => host,
      command: (cmd: Command) => {
        sent.push(cmd);
        return host;
      },
    }));

    const initial = controller.refresh();
    const gamesRef = initial.games;
    expect(gamesRef.length).toBe(1200);
    expect(initial.selectedId).toBe(games[0].id);

    // Selecting already-selected ID or unknown ID returns the exact same snapshot reference.
    expect(controller.select(games[0].id)).toBe(initial);
    expect(controller.select("does-not-exist.mrp")).toBe(initial);
    expect(canCommand(initial, { type: "start", gameId: "does-not-exist.mrp" })).toBe(false);
    expect(canCommand(initial, { type: "start", gameId: games[1199].id })).toBe(true);

    const t0 = performance.now();
    let snap = initial;
    for (let i = 1; i < games.length; i++) {
      snap = controller.select(games[i].id);
      expect(snap.games).toBe(gamesRef);
      expect(snap.selectedId).toBe(games[i].id);
      expect(canCommand(snap, { type: "start", gameId: games[i].id })).toBe(true);
    }
    const elapsedMs = performance.now() - t0;
    expect(elapsedMs).toBeLessThan(200);

    // Enqueueing start keeps the exact same games array reference.
    const started = controller.send({ type: "start", gameId: games[1199].id });
    expect(started.games).toBe(gamesRef);
    expect(started.pending).toEqual({ type: "start", gameId: games[1199].id });
    expect(sent).toEqual([{ type: "start", gameId: games[1199].id }]);
  });

  test("games memo isolates catalog indexing and gallery/grid slots reuse nodes across 1,200 moves", () => {
    const games1 = makeCatalog(1200);
    let host: HostState = { phase: "idle", gameId: null, error: null, catalogVersion: 1 };
    let catalog = games1;
    const controller = createController(() => ({
      apiVersion: 1,
      listGames: () => catalog,
      getState: () => host,
      command: () => host,
    }));

    let indexRuns = 0;
    let filterRuns = 0;
    let lookupRuns = 0;
    let galleryCardMounts = 0;
    let gridRowMounts = 0;

    solid.createRoot(dispose => {
      const [state, setState] = solid.createSignal(controller.refresh());
      const [letterFilter, setLetterFilter] = solid.createSignal<string | null>(null);

      const games = solid.createMemo(() => state().games);
      const selectedId = solid.createMemo(() => state().selectedId);

      const indexedCatalog = solid.createMemo(() => {
        indexRuns++;
        const list = games();
        const letters = new Map<string, string>();
        const byId = new Map<string, Game>();
        const byLetter = new Map<string, Game[]>();
        for (let i = 0; i < list.length; i++) {
          const g = list[i];
          const l = getInitialLetter(g.title, g.metadata?.fileName || g.id);
          letters.set(g.id, l);
          byId.set(g.id, g);
          let bucket = byLetter.get(l);
          if (!bucket) {
            bucket = [];
            byLetter.set(l, bucket);
          }
          bucket.push(g);
        }
        return { letters, byId, byLetter };
      });

      const filteredGames = solid.createMemo(() => {
        filterRuns++;
        const list = games();
        const f = letterFilter();
        if (!f) return list;
        const matched = indexedCatalog().byLetter.get(f);
        return matched && matched.length ? matched : list;
      });

      const filteredLookup = solid.createMemo(() => {
        lookupRuns++;
        const idxById = new Map<string, number>();
        const list = filteredGames();
        for (let i = 0; i < list.length; i++) idxById.set(list[i].id, i);
        return idxById;
      });

      const index = solid.createMemo(() => {
        const list = filteredGames();
        if (!list.length) return -1;
        const id = selectedId();
        const found = id ? filteredLookup().get(id) : undefined;
        return found !== undefined ? found : 0;
      });
      const cur = solid.createMemo(() => Math.max(0, index()));

      // Mirror GalleryView's 8 fixed side slots + 1 hero slot keyed by slot rather than game identity
      const sideOffsets = [-4, 4, -3, 3, -2, 2, -1, 1] as const;
      const gallerySlots = sideOffsets.map(off => {
        const target = solid.createMemo(() => gallerySlotIndex(cur(), off, filteredGames().length));
        const item = solid.createMemo(() => {
          const idx = target();
          return idx !== null ? filteredGames()[idx] : undefined;
        });
        const mounted = solid.createMemo(() => Boolean(item()));
        return solid.createMemo(() => {
          if (!mounted()) return null;
          galleryCardMounts++;
          return () => item()?.title ?? "";
        });
      });

      // Mirror GridView's 8-row page keyed by slot index via indexArray (<Index>)
      const PAGE_SIZE = 8;
      const pageItems = solid.createMemo(() => {
        const page = Math.floor(cur() / PAGE_SIZE);
        return filteredGames().slice(page * PAGE_SIZE, page * PAGE_SIZE + PAGE_SIZE);
      });
      const gridRows = solid.indexArray(pageItems, item => {
        gridRowMounts++;
        return () => item().title;
      });

      // Prime all memos and slots
      expect(index()).toBe(0);
      expect(gallerySlots.map(s => s()?.())).toHaveLength(8);
      expect(gridRows().map(r => r())).toHaveLength(8);
      expect(indexRuns).toBe(1);
      expect(filterRuns).toBe(1);
      expect(lookupRuns).toBe(1);
      expect(galleryCardMounts).toBe(8);
      expect(gridRowMounts).toBe(8);

      // Move selection across all 1,200 games: ZERO catalog re-indexing and ZERO card/row remounts
      for (let i = 1; i < games1.length; i++) {
        setState(controller.select(games1[i].id));
        expect(index()).toBe(i);
        expect(gallerySlots[6]()?.()).toBe(games1[i - 1].title);
        expect(gridRows()[i % PAGE_SIZE]()).toBe(games1[i].title);
      }
      expect(indexRuns).toBe(1);
      expect(filterRuns).toBe(1);
      expect(lookupRuns).toBe(1);
      expect(galleryCardMounts).toBe(8);
      expect(gridRowMounts).toBe(8);

      // Enqueueing start + phase transition to loading: STILL zero re-indexing or remounts
      setState(controller.send({ type: "start", gameId: games1[1199].id }));
      host = { phase: "loading", gameId: games1[1199].id, error: null, catalogVersion: 1 };
      setState(controller.refresh());
      expect(indexRuns).toBe(1);
      expect(filterRuns).toBe(1);
      expect(lookupRuns).toBe(1);
      expect(galleryCardMounts).toBe(8);
      expect(gridRowMounts).toBe(8);

      // Applying an A-Z filter updates filtered views without re-indexing the full catalog
      setLetterFilter("A");
      expect(filteredGames().length).toBeGreaterThan(0);
      expect(filteredGames().length).toBeLessThan(1200);
      expect(indexRuns).toBe(1);
      expect(filterRuns).toBe(2);
      expect(lookupRuns).toBe(2);

      // Explicit catalog reload triggers re-index once
      catalog = makeCatalog(1201);
      host = { phase: "idle", gameId: null, error: null, catalogVersion: 2 };
      setState(controller.refresh());
      expect(index()).toBeGreaterThanOrEqual(0);
      expect(indexRuns).toBe(2);

      dispose();
    });
  });

  test("App.tsx splits games memo and renders GalleryView/GridView as fine-grained components", () => {
    const source = readFileSync(resolve(import.meta.dir, "../src/App.tsx"), "utf8");
    expect(source).toContain("const games = createMemo(() => state().games);");
    expect(source).toMatch(/<Show\s+when=\{libView\(\) === "gallery"\}/);
    expect(source).toContain("function GalleryView(");
    expect(source).toContain("function GridView(");
    expect(source).not.toContain("renderGallery()");
    expect(source).not.toContain("renderGrid()");
    expect(source).toContain("<Index each={pageItems()}>");
    expect(source).toContain("createEffect(on(phase,");
  });
});
