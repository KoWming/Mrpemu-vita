import { describe, expect, test } from "bun:test";
import { getTheme } from "../src/theme.ts";

const source = await Bun.file(new URL("../src/App.tsx", import.meta.url)).text();
const running = source.slice(source.indexOf("function RunningPanel"), source.indexOf("export default function"));

describe("native-owned running wing presentation contract", () => {
  test("pressed mask stays presentation-only for keys and touch-only actions", () => {
    expect(running).toContain("props.pressedMask ?? 0");
    expect(running).toContain("bgColor: keyBg(k.key)");
    expect(running).toContain("borderColor: keyBorder(k.key)");
    expect(running).toContain("k.y + (isDown(k.key) ? 1 : 0)");
    for (const bit of ["WING_BIT_NAV_FOOT", "WING_BIT_NUM_FOOT", "WING_BIT_MENU"]) {
      expect(running).toContain(`isDown(${bit})`);
    }
    expect(running).not.toContain("onPress");
    expect(running).not.toContain("focusable");
    expect(source).toContain("mrp.getWingPressMask()");
    expect(source).toContain("pressedMask={wingPressMask()}");
  });

  test("key 5 locator follows selected theme accent rather than the pure-wing palette", () => {
    // Source contract, not a device-rendering claim: the same marker is nested
    // in the shared T9 key loop for normal, reversed, and expanded pure wings.
    const marker = running.match(/<Show when=\{k\.main === "5"\}>([\s\S]*?)<\/Show>/)?.[1];
    expect(marker).toBeDefined();
    expect(marker).toContain("bgColor: th().accent");
    expect(marker).not.toContain("PURE_WING_PALETTE");
    expect(marker).not.toContain("isDown");
    expect(running).toContain("getTheme(props.theme)");
    expect(running).toContain("insetL: k.x + numShift()");
    expect(running).toContain("const showKeys = () => !pure() || Boolean(props.pureKeys)");
    const colors = ["ceramic", "silky", "obsidian"].map(name => getTheme(name).accent);
    for (const color of colors) expect(color).toMatch(/^#[0-9a-f]{6}$/i);
    expect(new Set(colors).size).toBe(3);
  });
});
