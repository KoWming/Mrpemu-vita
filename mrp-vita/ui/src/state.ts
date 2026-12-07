import { connect, type Command, type Game, type HostState, type MrpBridge } from "./contract.ts";

export interface UiState {
  available: boolean;
  games: Game[];
  selectedId: string | null;
  host: HostState | null;
  pending: Command | null;
  problem: string | null;
}

export const initialState = (): UiState => ({
  available: false, games: [], selectedId: null, host: null, pending: null, problem: null,
});

const gameIdCache = new WeakMap<readonly Game[], { length: number; ids: Set<string> }>();

function buildGameIdSet(games: readonly Game[]): Set<string> {
  const ids = new Set<string>();
  for (let i = 0; i < games.length; i++) ids.add(games[i].id);
  gameIdCache.set(games, { length: games.length, ids });
  return ids;
}

function hasGameId(games: readonly Game[], gameId: string): boolean {
  const len = games.length;
  if (len === 0) return false;
  const cached = gameIdCache.get(games);
  if (cached && cached.length === len) return cached.ids.has(gameId);
  return buildGameIdSet(games).has(gameId);
}

export function canCommand(state: UiState, command: Command): boolean {
  if (!state.available || !state.host) return false;
  // Stop remains an escape hatch while another command is queued.
  if (state.pending && (command.type !== "stop" || state.pending.type === "stop")) return false;
  const phase = state.host.phase;
  switch (command.type) {
    case "start": return (phase === "idle" || phase === "error") && hasGameId(state.games, command.gameId);
    case "pause": return phase === "running";
    case "resume": return phase === "paused";
    case "stop": return (state.pending !== null || phase !== "idle") && phase !== "stopping";
  }
}

function observed(command: Command, host: HostState, previous: HostState | null): boolean {
  if (host.phase === "error") return true;
  switch (command.type) {
    case "start": return (host.gameId === command.gameId && (host.phase === "running" || host.phase === "paused"))
      || (previous?.phase === "loading" && previous.gameId === command.gameId && host.phase === "idle");
    case "pause": return host.phase === "paused" || host.phase === "idle";
    case "resume": return host.phase === "running" || host.phase === "idle";
    case "stop": return host.phase === "idle";
  }
}

/** Pure TS controller. No Solid, timers, browser globals, or implicit mock. */
export function createController(resolveBinding: () => unknown = () => globalThis.mrp) {
  let state = initialState();
  let bridge: MrpBridge | null = null;
  let binding: unknown;
  let gameIds = new Set<string>();
  // Native API v1 catalogs are immutable for a SessionManager lifetime. Read
  // once per connection, or explicitly on a future rescan action; never at 60Hz.
  const fail = (error: unknown) => {
    bridge = null;
    state = { ...state, available: false, host: null, pending: null,
      problem: error instanceof Error ? error.message : String(error) };
    return state;
  };
  return {
    snapshot: () => state,
    refresh(refreshCatalog = false): UiState {
      try {
        const candidate = resolveBinding();
        const reconnect = !bridge || candidate !== binding;
        if (reconnect) { bridge = connect(candidate); binding = candidate; }
        const connected = bridge!;
        const observedHost = connected.getState();
        const catalogChanged = state.host !== null && observedHost.catalogVersion !== undefined && observedHost.catalogVersion !== state.host.catalogVersion;
        const reload = reconnect || refreshCatalog || catalogChanged;
        const games = reload ? connected.listGames() : state.games;
        if (reload) gameIds = buildGameIdSet(games);
        const host = state.host && observedHost.phase === state.host.phase
          && observedHost.gameId === state.host.gameId && observedHost.error === state.host.error
          && observedHost.catalogVersion === state.host.catalogVersion
          ? state.host : observedHost;
        const selectedId = reload
          ? (state.selectedId !== null && gameIds.has(state.selectedId)) ? state.selectedId : games[0]?.id ?? null
          : state.selectedId;
        const pending = state.pending && !observed(state.pending, host, state.host) ? state.pending : null;
        // Stable snapshots let Solid skip updates without serializing the full
        // catalog and metadata. Small native state is still polled every frame.
        if (!state.available || games !== state.games || host !== state.host
          || selectedId !== state.selectedId || pending !== state.pending || state.problem !== null) {
          state = { ...state, available: true, games, host, problem: null, selectedId, pending };
        }
        return state;
      } catch (error) { return fail(error); }
    },
    select(gameId: string): UiState {
      if (gameId !== state.selectedId && gameIds.has(gameId)) state = { ...state, selectedId: gameId };
      return state;
    },
    send(command: Command): UiState {
      if (!bridge || !canCommand(state, command)) return state;
      try {
        // This snapshot is authoritative, but it is NOT a completion receipt.
        // Only a subsequent refresh can settle the pending indicator.
        const host = bridge.command(command);
        state = { ...state, host, pending: command, problem: null };
        return state;
      } catch (error) { return fail(error); }
    },
  };
}
