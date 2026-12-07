interface FrameTimer {
  id: number;
  framesLeft: number;
  repeatFrames: number;
  cb: () => void;
}

let nextId = 1;
const timers: FrameTimer[] = [];

export function scheduleTimer(cb: () => void, ms = 0, repeat = false): number {
  const id = nextId++;
  // Standard Vita frame rate is 60fps (~16.6ms per frame)
  const frames = Math.max(1, Math.round(ms / 16.6));
  timers.push({
    id,
    framesLeft: frames,
    repeatFrames: repeat ? frames : 0,
    cb,
  });
  return id;
}

export function cancelTimer(id: number): void {
  const idx = timers.findIndex(t => t.id === id);
  if (idx !== -1) {
    timers.splice(idx, 1);
  }
}

export function tickTimers(): void {
  if (timers.length === 0) return;
  const due: (() => void)[] = [];
  for (let i = timers.length - 1; i >= 0; i--) {
    const t = timers[i];
    t.framesLeft--;
    if (t.framesLeft <= 0) {
      due.push(t.cb);
      if (t.repeatFrames > 0) {
        t.framesLeft = t.repeatFrames;
      } else {
        timers.splice(i, 1);
      }
    }
  }
  for (let i = 0; i < due.length; i++) {
    try {
      due[i]();
    } catch {
      // Catch error to protect the engine
    }
  }
}

// Global polyfills for QuickJS environment
const g = globalThis as any;
if (typeof g.setTimeout !== "function") {
  g.setTimeout = (cb: () => void, ms = 0) => scheduleTimer(cb, ms, false);
}
if (typeof g.clearTimeout !== "function") {
  g.clearTimeout = (id: number) => cancelTimer(id);
}
if (typeof g.setInterval !== "function") {
  g.setInterval = (cb: () => void, ms = 0) => scheduleTimer(cb, ms, true);
}
if (typeof g.clearInterval !== "function") {
  g.clearInterval = (id: number) => cancelTimer(id);
}
