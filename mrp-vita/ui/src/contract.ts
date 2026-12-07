/** Control-only QuickJS contract. Native pixels and key edges never cross this API. */
export const API_VERSION = 1 as const;
export const PHASES = ["idle", "loading", "running", "paused", "stopping", "error"] as const;
export type Phase = (typeof PHASES)[number];
export interface GameMetadata {
  appId: number | null;
  version: number | null;
  vendor: string;
  description: string;
  fileName: string;
  fileSize: number;
}
export interface Game { id: string; title: string; metadata?: GameMetadata | null }
export interface HostState { phase: Phase; gameId: string | null; error: string | null; catalogVersion?: number }
export type Command = { type: "start"; gameId: string } | { type: "pause" | "resume" | "stop" };

export interface StoreItem {
  id: string;
  title: string;
  vendor: string;
  filename: string;
  sizeText: string;
  screen: string;
  description: string;
  downloadUrl: string;
}

export interface StoreQueryResult {
  source: string;
  items: StoreItem[];
  total: number;
  page: number;
  pageSize: number;
  totalPages: number;
}

export interface EmulatorSettings {
  soundEnabled: boolean;
  soundVolume: number;
  audioPlayer: string;
  theme?: string; // "obsidian" | "ceramic" | "silky" (legacy "dark" | "light" | "retro" accepted)
  resolution: string;
  zoom: string;
  rotation: number;
  filter: string; // "linear" (双线性平滑) | "point" (邻近点采样)
  showFps: boolean;
  pureWings?: boolean;
  speed: string;
  heapSize: number;
  jit?: boolean;
  keypadSide: string;
  btnCross: number;
  btnCircle: number;
  btnSquare: number;
  btnTriangle: number;
  btnShoulders: string;
  gallerySort?: string; // "default" | "recent" | "name_asc" | "name_desc"
  recentGames?: string[]; // recently launched game fileNames (most recent first)
}

export interface MrpBridge {
  readonly apiVersion: typeof API_VERSION;
  listGames(): Game[];
  getState(): HostState;
  /** Enqueue work; return a control snapshot, NOT a completion acknowledgement. */
  command(command: Command): HostState;
  fetchStore?(opts: { source: string; search?: string; page?: number; pageSize?: number }): StoreQueryResult;
  downloadGame?(opts: { url: string; filename: string }): { ok: boolean; savedPath?: string; fileName?: string };
  deleteGame?(opts: { id: string }): { ok: boolean };
  renameGame?(opts: { id: string; newName: string }): { ok: boolean };
  getSettings?(): EmulatorSettings;
  saveSettings?(settings: EmulatorSettings): { ok: boolean };
  testAudio?(): { ok: boolean };
  getFps?(): number;
  getPureKeys?(): boolean;
  setPureKeys?(open: boolean): boolean;
  getWingPressMask?(): number;
  getSettingsVersion?(): number;
}

declare global { var mrp: MrpBridge | undefined; }

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
const nonempty = (value: unknown): value is string => typeof value === "string" && value.trim().length > 0;

export function parseGames(value: unknown): Game[] {
  if (!Array.isArray(value)) throw new Error("Invalid listGames response");
  const ids = new Set<string>();
  const len = value.length;
  for (let i = 0; i < len; i++) {
    const game = value[i];
    if (!record(game) || !nonempty(game.id) || !nonempty(game.title) || ids.has(game.id)) {
      throw new Error("Invalid or duplicate game descriptor");
    }
    ids.add(game.id);
    if (game.metadata !== undefined && game.metadata !== null) {
      const meta = game.metadata;
      const uint = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v) && v >= 0;
      if (!record(meta) || !(meta.appId === null || uint(meta.appId))
        || !(meta.version === null || uint(meta.version)) || !uint(meta.fileSize)
        || typeof meta.vendor !== "string" || typeof meta.description !== "string" || typeof meta.fileName !== "string") {
        throw new Error("Invalid game metadata");
      }
    }
  }
  return value as Game[];
}

export function parseState(value: unknown): HostState {
  if (!record(value) || !PHASES.includes(value.phase as Phase)
    || !(value.gameId === null || typeof value.gameId === "string")
    || !(value.error === null || typeof value.error === "string")) {
    throw new Error("Invalid getState/command response");
  }
  return {
    phase: value.phase as Phase,
    gameId: value.gameId as string | null,
    error: value.error as string | null,
    catalogVersion: typeof value.catalogVersion === "number" ? value.catalogVersion : undefined,
  };
}

/** Validate both presence and every reply; no implicit mock fallback. */
export function connect(candidate: unknown = globalThis.mrp): MrpBridge {
  if (!record(candidate)) throw new Error("Native mrp binding unavailable");
  if (candidate.apiVersion !== API_VERSION) throw new Error("Unsupported mrp apiVersion (expected 1)");
  if (typeof candidate.listGames !== "function" || typeof candidate.getState !== "function" || typeof candidate.command !== "function") {
    throw new Error("Incomplete native mrp binding");
  }
  const bridge = candidate as unknown as MrpBridge;
  return {
    apiVersion: API_VERSION,
    listGames: () => parseGames(bridge.listGames()),
    getState: () => parseState(bridge.getState()),
    command: command => parseState(bridge.command(command)),
    fetchStore: bridge.fetchStore ? opts => bridge.fetchStore!(opts) : undefined,
    downloadGame: bridge.downloadGame ? opts => bridge.downloadGame!(opts) : undefined,
    deleteGame: bridge.deleteGame ? opts => bridge.deleteGame!(opts) : undefined,
    renameGame: bridge.renameGame ? opts => bridge.renameGame!(opts) : undefined,
    getSettings: bridge.getSettings ? () => bridge.getSettings!() : undefined,
    saveSettings: bridge.saveSettings ? settings => bridge.saveSettings!(settings) : undefined,
    testAudio: bridge.testAudio ? () => bridge.testAudio!() : undefined,
    getFps: bridge.getFps ? () => bridge.getFps!() : undefined,
    getPureKeys: bridge.getPureKeys ? () => bridge.getPureKeys!() : undefined,
    setPureKeys: bridge.setPureKeys ? open => bridge.setPureKeys!(open) : undefined,
    getWingPressMask: bridge.getWingPressMask ? () => bridge.getWingPressMask!() : undefined,
  };
}
