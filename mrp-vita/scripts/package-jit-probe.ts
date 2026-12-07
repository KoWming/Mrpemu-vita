import {resolve,dirname} from "node:path";
import {fileURLToPath} from "node:url";
import {mkdirSync,lstatSync} from "node:fs";
import {elfLoadHeadroom} from "./package-vita.ts";
import {vitaPackVpkArguments} from "../../pocketjs/tools/vita-package.ts";

const root=resolve(dirname(fileURLToPath(import.meta.url)),"../..");
const sdk=process.env.VITASDK??`${process.env.HOME}/vitasdk`;
const target=process.env.CARGO_TARGET_DIR??"/tmp/mrp-jit-probe-vita";
const out=resolve(root,"mrp-vita/.pocket-build/jit-probe-01");
const output=resolve(root,"mrp-vita/dist/mrp-jit-probe-01.vpk");
if(lstatSync(output,{throwIfNoEntry:false}))throw new Error(`Refusing overwrite: ${output}`);
const elf=resolve(target,"armv7-sony-vita-newlibeabihf/release/mrp-jit-probe.elf");
const bytes=new Uint8Array(await Bun.file(elf).arrayBuffer());
if(!Buffer.from(bytes).includes(Buffer.from("MRP-JIT-PROBE-01; safe-self; game-jit=disabled")))throw new Error("probe identity absent");
const headroom=elfLoadHeadroom(bytes);
mkdirSync(out,{recursive:true});
const assets=resolve(out,"assets");
async function run(args:string[]){const p=Bun.spawn(args,{cwd:root,stdout:"inherit",stderr:"inherit"});if(await p.exited!==0)throw new Error(`failed: ${args[0]}`);}
await run(["python3",resolve(root,"mrp-vita/scripts/livearea.py"),assets]);
const info={probe:"01",title_id:"MRPJIT001",app_ver:"00.01",game_jit:false,self_authid:"0x2F00000000000002",device_tested:false,elf_sha256:new Bun.CryptoHasher("sha256").update(bytes).digest("hex"),headroom};
await Bun.write(resolve(assets,"build-info.json"),JSON.stringify(info,null,2)+"\n");
for(const [src,name] of [["skymrp-emu/LICENSE","MPL-2.0.txt"],["skymrp-emu/vendor/arm32_cpu/LICENSE","arm32_cpu-MIT.txt"]])await Bun.write(resolve(assets,"licenses",name),Bun.file(resolve(root,src)));
await run([`${sdk}/bin/vita-elf-create`,elf,resolve(out,"probe.velf")]);
await run([`${sdk}/bin/vita-make-fself`,"-s","-c",resolve(out,"probe.velf"),resolve(out,"eboot.bin")]);
await run([`${sdk}/bin/vita-mksfoex`,"-s","TITLE_ID=MRPJIT001","-s","APP_VER=00.01","MRP JIT Probe 01",resolve(out,"param.sfo")]);
mkdirSync(dirname(output),{recursive:true});
await run([`${sdk}/bin/vita-pack-vpk`,...vitaPackVpkArguments({sfo:resolve(out,"param.sfo"),eboot:resolve(out,"eboot.bin"),output,applicationAssets:assets})]);
console.log(output);
