import { expect, test } from "bun:test";
import manifest from "../pocket.json";

test("manifest matches stock Vita logical viewport and Solid entry", async () => {
  expect(manifest.app.viewport.fixed.logical).toEqual([480, 272]);
  expect(manifest.app.viewport.fixed.presentation).toBe("integer-fit");
  expect(manifest.app.framework).toBe("solid");
  expect(manifest.app.aot).toBe(false);
  expect(await Bun.file(new URL(`../${manifest.app.entry}`, import.meta.url)).exists()).toBe(true);
});
