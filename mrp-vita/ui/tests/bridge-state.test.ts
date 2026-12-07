import { describe, expect, test } from "bun:test";
import { connect, parseGames, parseState, PHASES, type Command, type HostState, type MrpBridge } from "../src/contract.ts";
import { canCommand, createController } from "../src/state.ts";

const idle = (): HostState => ({ phase: "idle", gameId: null, error: null });
/** Explicit test-only fake: never imported by application code. */
function fixture() {
  let host = idle();
  const commands: Command[] = [];
  const binding: MrpBridge = {
    apiVersion: 1,
    listGames: () => [{ id: "demo.mrp", title: "Demo" }, { id: "other.mrp", title: "Other" }],
    getState: () => host,
    command(command) { commands.push(command); return host; },
  };
  return { binding, commands, setHost: (value: HostState) => { host = value; } };
}

describe("native bridge contract", () => {
  test("missing binding never invents games or a running state", () => {
    const controller = createController(() => undefined);
    const state = controller.refresh();
    expect(state.available).toBe(false);
    expect(state.games).toEqual([]);
    expect(state.host).toBeNull();
    expect(state.problem).toContain("unavailable");
    expect(canCommand(state, { type: "start", gameId: "demo.mrp" })).toBe(false);
  });
  test("rejects incompatible version and incomplete methods", () => {
    expect(() => connect({ ...fixture().binding, apiVersion: 2 })).toThrow("apiVersion");
    expect(() => connect({ apiVersion: 1 })).toThrow("Incomplete");
  });
  test("validates every reply and preserves binding method receiver", () => {
    const source = { ...fixture().binding, marker: "bound", listGames() {
      return [{ id: this.marker, title: "Bound" }];
    } };
    const bridge = connect(source);
    expect(bridge.listGames()[0]?.id).toBe("bound");
    source.getState = () => ({ phase: "bad" }) as unknown as HostState;
    expect(() => bridge.getState()).toThrow("Invalid");
    source.command = () => Promise.resolve(idle()) as unknown as HostState;
    expect(() => bridge.command({ type: "stop" })).toThrow("Invalid");
  });
  test("accepts all six protocol phases without inventing semantic restrictions", () => {
    for (const phase of PHASES) expect(parseState({ phase, gameId: null, error: null }).phase).toBe(phase);
    expect(parseState({ phase: "error", gameId: "", error: "" }).error).toBe("");
  });
  test("rejects malformed states, catalogs and duplicate IDs", () => {
    for (const value of [null, {}, { phase: "running", gameId: 3, error: null },
      { phase: "idle", gameId: null, error: 3 }]) expect(() => parseState(value)).toThrow();
    expect(() => parseGames([{ id: "a", title: "A" }, { id: "a", title: "B" }])).toThrow();
    expect(() => parseGames([{ id: "a" }])).toThrow();
    expect(() => parseGames(Promise.resolve([]))).toThrow();
  });
});

describe("queued controls and native state", () => {
  test("start only queues; later native observations drive loading and running", () => {
    const f = fixture();
    const c = createController(() => f.binding);
    expect(c.refresh().selectedId).toBe("demo.mrp");
    const command: Command = { type: "start", gameId: "demo.mrp" };
    expect(c.send(command).host?.phase).toBe("idle");
    expect(c.snapshot().pending).toEqual(command);
    c.send(command);
    expect(f.commands).toHaveLength(1);
    expect(c.refresh().pending).toEqual(command);
    f.setHost({ phase: "loading", gameId: "demo.mrp", error: null });
    expect(c.refresh().pending).toEqual(command);
    f.setHost({ phase: "running", gameId: "other.mrp", error: null });
    expect(c.refresh().pending).toEqual(command);
    f.setHost({ phase: "running", gameId: "demo.mrp", error: null });
    expect(c.refresh().pending).toBeNull();
  });
  test("command reply is not completion even if it already says running", () => {
    const f = fixture();
    const c = createController(() => f.binding);
    c.refresh();
    f.setHost({ phase: "running", gameId: "demo.mrp", error: null });
    expect(c.send({ type: "start", gameId: "demo.mrp" }).pending?.type).toBe("start");
    expect(c.refresh().pending).toBeNull();
  });
  test("a short-lived game can return to idle before the next UI poll", () => {
    const f = fixture(); const c = createController(() => f.binding); c.refresh();
    f.setHost({ phase: "loading", gameId: "demo.mrp", error: null });
    c.send({ type: "start", gameId: "demo.mrp" });
    f.setHost(idle());
    expect(c.refresh().pending).toBeNull();
  });
  test("pause, resume and stop wait for observed states", () => {
    const f = fixture();
    const c = createController(() => f.binding);
    f.setHost({ phase: "running", gameId: "demo.mrp", error: null }); c.refresh();
    expect(c.send({ type: "pause" }).host?.phase).toBe("running");
    f.setHost({ phase: "paused", gameId: "demo.mrp", error: null });
    expect(c.refresh().pending).toBeNull();
    expect(c.send({ type: "resume" }).host?.phase).toBe("paused");
    f.setHost({ phase: "running", gameId: "demo.mrp", error: null }); c.refresh();
    c.send({ type: "stop" });
    f.setHost({ phase: "stopping", gameId: "demo.mrp", error: null });
    expect(c.refresh().pending?.type).toBe("stop");
    f.setHost(idle()); expect(c.refresh().pending).toBeNull();
    expect(f.commands.map(command => command.type)).toEqual(["pause", "resume", "stop"]);
  });
  test("stop can follow a pending start; invalid actions never reach host", () => {
    const f = fixture(); const c = createController(() => f.binding); c.refresh();
    c.send({ type: "pause" }); c.send({ type: "resume" }); c.send({ type: "stop" });
    c.send({ type: "start", gameId: "unknown" }); expect(f.commands).toEqual([]);
    c.send({ type: "start", gameId: "demo.mrp" }); c.send({ type: "stop" }); c.send({ type: "stop" });
    expect(f.commands.map(command => command.type)).toEqual(["start", "stop"]);
  });
  test("native error settles pending and preserves host error", () => {
    const f = fixture(); const c = createController(() => f.binding); c.refresh();
    c.send({ type: "start", gameId: "demo.mrp" });
    f.setHost({ phase: "error", gameId: "demo.mrp", error: "File not found" });
    const state = c.refresh(); expect(state.pending).toBeNull();
    expect(state.host?.error).toBe("File not found"); expect(state.available).toBe(true);
  });
  test("throws and binding loss disable controls; refresh can reconnect", () => {
    const f = fixture(); let binding: unknown = f.binding;
    const c = createController(() => binding); c.refresh();
    f.binding.command = () => { throw new Error("Queue full"); };
    expect(c.send({ type: "start", gameId: "demo.mrp" }).problem).toBe("Queue full");
    expect(c.snapshot().available).toBe(false);
    binding = undefined; expect(c.refresh().available).toBe(false);
    binding = fixture().binding; expect(c.refresh().available).toBe(true);
  });
  test("600 stable frames read the catalog once while observing every host state", () => {
    const f = fixture(); let catalogs = 0, polls = 0;
    const list = f.binding.listGames, get = f.binding.getState;
    f.binding.listGames = () => { catalogs++; return list(); };
    f.binding.getState = () => { polls++; return { ...get() }; };
    f.setHost({ phase: "running", gameId: "demo.mrp", error: null });
    const c = createController(() => f.binding); const first = c.refresh();
    for (let i = 0; i < 600; i++) expect(c.refresh()).toBe(first);
    expect(catalogs).toBe(1); expect(polls).toBe(601);
    f.setHost({ phase: "paused", gameId: "demo.mrp", error: null });
    const paused = c.refresh();
    expect(paused).not.toBe(first); expect(paused.games).toBe(first.games);
    expect(paused.host?.phase).toBe("paused"); expect(catalogs).toBe(1);
    expect(c.refresh()).toBe(paused);
  });
  test("catalog invalidates on binding replacement, failure and explicit reload", () => {
    const f = fixture(); let binding = f.binding, calls = 0;
    const list = f.binding.listGames;
    f.binding.listGames = () => { calls++; return list(); };
    const c = createController(() => binding); c.refresh(); c.refresh();
    expect(calls).toBe(1);
    c.refresh(true); expect(calls).toBe(2);
    const get = f.binding.getState;
    f.binding.getState = () => { throw new Error("lost"); };
    expect(c.refresh().available).toBe(false);
    f.binding.getState = get;
    expect(c.refresh().available).toBe(true); expect(calls).toBe(3);
    binding = { ...f.binding, listGames: () => [{ id: "new", title: "New" }] };
    expect(c.refresh().selectedId).toBe("new");
    expect(c.snapshot().games).toEqual([{ id: "new", title: "New" }]);
  });
  test("explicit catalog reload still validates malformed data", () => {
    const f = fixture(); const c = createController(() => f.binding); c.refresh();
    f.binding.listGames = () => [{ id: "bad" }] as any;
    expect(c.refresh().available).toBe(true);
    expect(c.refresh(true).available).toBe(false);
    f.binding.listGames = () => [];
    expect(c.refresh().games).toEqual([]);
    expect(c.snapshot().selectedId).toBeNull();
  });
  test("catalog refresh preserves valid selection and removes stale selection", () => {
    const f = fixture(); const c = createController(() => f.binding); c.refresh();
    c.select("other.mrp"); expect(c.refresh().selectedId).toBe("other.mrp");
    c.select("unknown"); expect(c.snapshot().selectedId).toBe("other.mrp");
    f.binding.listGames = () => []; expect(c.refresh(true).selectedId).toBeNull();
  });
});
