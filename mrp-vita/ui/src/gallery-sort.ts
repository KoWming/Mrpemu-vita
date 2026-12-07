import type { Game } from "./contract.ts";
import { pinyinSortKey } from "./pinyin.ts";

export type GallerySort = "default" | "recent" | "name_asc" | "name_desc";

export const GALLERY_SORT_OPTIONS: readonly { label: string; value: GallerySort }[] = [
  { label: "默认", value: "default" },
  { label: "最近游玩", value: "recent" },
  { label: "名称顺序", value: "name_asc" },
  { label: "名称逆序", value: "name_desc" },
];

export function canonicalGallerySort(raw?: string): GallerySort {
  switch (raw) {
    case "recent":
    case "name_asc":
    case "name_desc":
      return raw;
    default:
      return "default";
  }
}

export function gameRecentKey(game: Game): string {
  return (game.metadata?.fileName || game.id).trim().toLowerCase();
}

function compareAscii(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

export function sortCatalogGames(
  games: readonly Game[],
  sort: GallerySort,
  recentGames?: readonly string[],
  precomputedKeys?: ReadonlyMap<string, string>,
): Game[] {
  if (sort === "default" || games.length <= 1) {
    return games as Game[];
  }

  if (sort === "recent") {
    const rank = new Map<string, number>();
    if (recentGames) {
      for (let i = 0; i < recentGames.length; i++) {
        const key = recentGames[i].trim().toLowerCase();
        if (key && !rank.has(key)) rank.set(key, i);
      }
    }
    if (rank.size === 0) return games as Game[];
    const recentBucket: { game: Game; order: number }[] = [];
    const restBucket: Game[] = [];
    for (let i = 0; i < games.length; i++) {
      const g = games[i];
      const r = rank.get(gameRecentKey(g)) ?? rank.get(g.id.toLowerCase());
      if (r !== undefined) recentBucket.push({ game: g, order: r });
      else restBucket.push(g);
    }
    if (recentBucket.length === 0) return games as Game[];
    recentBucket.sort((a, b) => a.order - b.order);
    return recentBucket.map(item => item.game).concat(restBucket);
  }

  const dir = sort === "name_desc" ? -1 : 1;
  const decorated = games.map((game, idx) => ({
    game,
    idx,
    key: precomputedKeys?.get(game.id) ?? pinyinSortKey(game.title, game.metadata?.fileName || game.id),
  }));
  decorated.sort((a, b) => {
    const c = compareAscii(a.key, b.key);
    if (c !== 0) return c * dir;
    return (a.idx - b.idx) * dir;
  });
  return decorated.map(d => d.game);
}
