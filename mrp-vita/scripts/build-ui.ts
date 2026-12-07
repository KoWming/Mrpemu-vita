import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { mkdirSync, readdirSync, readFileSync } from "node:fs";
import { bakeAtlases } from "../../pocketjs/framework/compiler/bake-font.ts";
import { pack, type PakBlob } from "../../pocketjs/framework/compiler/pak.ts";
import { validateAndResolveBuildPlan } from "../../pocketjs/framework/src/manifest/resolve.ts";
const root=resolve(dirname(fileURLToPath(import.meta.url)),"../..");
const project=resolve(root,"mrp-vita/ui");
const out=resolve(root,"mrp-vita/.pocket-build/ui");
const manifest=await Bun.file(resolve(project,"pocket.json")).json();
const result=validateAndResolveBuildPlan(manifest,{target:"vita"});
if(!result.ok) throw new Error(JSON.stringify(result.diagnostics));
mkdirSync(out,{recursive:true});
const plan=resolve(out,"vita.plan.json");
await Bun.write(plan,JSON.stringify(result.plan,null,2)+"\n");
const child=Bun.spawn([process.execPath,resolve(root,"pocketjs/tools/build.ts"),`--plan=${plan}`,`--project-root=${project}`,`--outdir=${out}`,"--strict-classes"],{cwd:resolve(root,"pocketjs"),stdout:"inherit",stderr:"inherit"});
const code=await child.exited;
if(code!==0) process.exit(code);
// Runtime dynamic game titles/descriptions/vendors render in text-xs (slot 0),
// which retains full GB2312 CJK coverage. text-2xs (slot 19) only renders ASCII
// and static UI labels (e.g. 已安装/已开启/已关闭/清空/清除索引), so bake slot 19
// with only the static UI source codepoints instead of duplicating 7,401 CJK glyphs.
// Unused large/bold slots (2, 7, 8, 20) remain ASCII-only.
const uiStaticCps=new Set<number>();
const srcDir=resolve(project,"src");
for(const entry of readdirSync(srcDir,{withFileTypes:true})) {
  if(!entry.isFile() || !/\.(ts|tsx)$/.test(entry.name) || entry.name==="pinyin.ts") continue;
  const text=readFileSync(resolve(srcDir,entry.name),"utf8");
  for(const ch of text) {
    const cp=ch.codePointAt(0)!;
    if(cp>=0x80 && cp!==0xfeff) uiStaticCps.add(cp);
  }
}
const fallbackTtf=resolve(project,"assets/DroidSansFallbackFull.ttf");
const pakPath=resolve(out,"mrp-vita-ui.pak");
const bytes=new Uint8Array(await Bun.file(pakPath).arrayBuffer());
const dv=new DataView(bytes.buffer);
const count=dv.getUint32(8,true), directory=dv.getUint32(12,true), names=dv.getUint32(16,true);
const asciiReplacements=await bakeAtlases({slots:[2,7,8,20],codepoints:[],rasterDensity:2});
const slot19Replacement=await bakeAtlases({slots:[19],codepoints:uiStaticCps,fallbackTtfs:[fallbackTtf],rasterDensity:2});
const replacements=[...asciiReplacements,...slot19Replacement];
const blobs:PakBlob[]=[];
for(let i=0;i<count;i++) {
  const at=directory+24*i;
  const offset=dv.getUint32(at+4,true), length=dv.getUint32(at+8,true);
  const nameOffset=names+dv.getUint32(at+12,true), nameLength=dv.getUint16(at+16,true);
  const key=new TextDecoder().decode(bytes.subarray(nameOffset,nameOffset+nameLength));
  const replacement=replacements.find(a=>key===`ui:font.${a.slot}`);
  blobs.push({key,dtype:bytes[at+18],data:replacement?.bytes??bytes.slice(offset,offset+length)});
}
await Bun.write(pakPath,pack(blobs));
console.log(`MRP UI: slot 0 retains full GB2312 CJK; slot 19 trimmed to ${slot19Replacement[0]?.glyphCount ?? 0} glyphs (${slot19Replacement[0]?.bytes.length ?? 0} B); header slots ASCII only.`);
