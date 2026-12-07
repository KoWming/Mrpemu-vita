import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import manifest from "../assets/control-icons/manifest.json";

const source = new URL("../assets/control-icons/", import.meta.url);
const runtime = new URL("../src/icons/", import.meta.url);

test("control source stays intact and full-resolution master uses true RGBA", async () => {
  const original = new Uint8Array(await Bun.file(new URL(manifest.source, source)).arrayBuffer());
  expect(createHash("sha256").update(original).digest("hex")).toBe(manifest.sourceSha256);
  const master = new DataView(await Bun.file(new URL("transparent-master.png", source)).arrayBuffer());
  expect([master.getUint32(16), master.getUint32(20)]).toEqual(manifest.sourceSize);
  expect(master.getUint8(25)).toBe(6); // PNG truecolor + alpha, not baked RGB checkerboard
});

test("current PocketJS MenuIcon references the generated 1x and native 2x assets", async () => {
  const menu = await Bun.file(new URL("../src/MenuIcon.tsx", import.meta.url)).text();
  const names = [...menu.matchAll(/src="icons\/([^"/]+)\.png"/g)].map(match => match[1]);
  const expected: string[] = [];
  for (const [name, spec] of Object.entries(manifest.icons)) {
    expect(await Bun.file(new URL(`fullres/${name}.png`, source)).exists()).toBe(true);
    if (!("canvas" in spec)) continue;
    expected.push(name);
    for (const density of [1, 2]) {
      const filename = `${name}${density === 2 ? "@2x" : ""}.png`;
      const png = new DataView(await Bun.file(new URL(filename, runtime)).arrayBuffer());
      expect([png.getUint32(16), png.getUint32(20)]).toEqual(spec.canvas.map(n => n * density));
      expect(png.getUint8(25)).toBe(6);
    }
  }
  expect([...new Set(names)].sort()).toEqual(expected.sort());
  expect(expected).toHaveLength(10);
  expect(Object.keys(manifest.icons)).toHaveLength(17);
});
