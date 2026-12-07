import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { lstatSync, mkdirSync } from "node:fs";
import { pack, type PakBlob } from "../../pocketjs/framework/compiler/pak.ts";
import { vitaPackVpkArguments } from "../../pocketjs/tools/vita-package.ts";

// Read the startup identity from the linked artifact, never from a requested
// feature/environment value that may not describe this particular ELF.
function decoderFromElf(bytes: Uint8Array, decoder: "arm" | "thumb"): "lookup" | "scan" {
  const data=Buffer.from(bytes.buffer,bytes.byteOffset,bytes.byteLength);
  const prefix=Buffer.from(`${decoder}_decoder=`);
  const start=data.indexOf(prefix);
  if(start<0 || data.indexOf(prefix,start+prefix.length)>=0) {
    throw new Error(`ELF must contain exactly one ${decoder}_decoder= marker`);
  }
  // Rust string literals need not be NUL-terminated. Require the explicit
  // experiment delimiter, rather than accepting a truncated or stale marker.
  const suffix="; experiment=035";
  const value=data.subarray(start+prefix.length,start+prefix.length+6+suffix.length).toString("latin1");
  for(const name of ["lookup","scan"] as const) {
    if(value.startsWith(name+suffix)) return name;
  }
  throw new Error(`ELF ${decoder}_decoder marker must identify lookup or scan with ${suffix}`);
}

export function thumbDecoderFromElf(bytes: Uint8Array): "lookup" | "scan" {
  return decoderFromElf(bytes,"thumb");
}

export function armDecoderFromElf(bytes: Uint8Array): "lookup" | "scan" {
  return decoderFromElf(bytes,"arm");
}

// vita-elf-create appends SCE metadata to load segment 0. Check its real
// virtual-address headroom against the next load, not the on-disk file gap.
// 0x1000 is our reserve policy, not a universal SCE module-info size.
export function elfLoadHeadroom(bytes: Uint8Array) {
  const fail=(message:string):never=>{throw new Error(`ELF headroom: ${message}`);};
  if(bytes.length<52 || bytes[0]!==0x7f || bytes[1]!==0x45 || bytes[2]!==0x4c || bytes[3]!==0x46
      || bytes[4]!==1 || bytes[5]!==1 || bytes[6]!==1) fail("expected ELF32 little-endian header");
  const view=new DataView(bytes.buffer,bytes.byteOffset,bytes.byteLength);
  if(view.getUint16(18,true)!==40 || view.getUint32(20,true)!==1) fail("expected ARM ELF version 1");
  const phoff=view.getUint32(28,true), phentsize=view.getUint16(42,true), phnum=view.getUint16(44,true);
  if(phentsize<32 || phnum===0 || phoff<52 || phoff+phentsize*phnum>bytes.length) fail("invalid program-header table");
  const loads:{vaddr:number;memsz:number}[]=[];
  for(let i=0;i<phnum;i++) {
    const offset=phoff+i*phentsize;
    if(view.getUint32(offset,true)!==1) continue; // PT_LOAD only
    const fileOffset=view.getUint32(offset+4,true), vaddr=view.getUint32(offset+8,true);
    const filesz=view.getUint32(offset+16,true), memsz=view.getUint32(offset+20,true);
    if(filesz>memsz || fileOffset+filesz>bytes.length || vaddr+memsz>0x100000000) fail("invalid PT_LOAD bounds");
    loads.push({vaddr,memsz});
  }
  if(loads.length<2) fail("need segment 0 and a following PT_LOAD");
  // Reject unusual ordering/overlap rather than checking the wrong segment.
  for(let i=1;i<loads.length;i++) {
    if(loads[i].vaddr<loads[i-1].vaddr+loads[i-1].memsz) fail("unordered or overlapping PT_LOAD segments");
  }
  const segment0End=loads[0].vaddr+loads[0].memsz, nextLoadVaddr=loads[1].vaddr;
  const gap=nextLoadVaddr-segment0End;
  if(gap<0x1000) fail(`next-load virtual-address gap 0x${gap.toString(16)} is below required 0x1000`);
  return {segment0End,nextLoadVaddr,gap};
}

async function main() {
  const root=resolve(dirname(fileURLToPath(import.meta.url)),"../..");
  const out=resolve(root,"mrp-vita/.pocket-build/vita");
  const sdk=process.env.VITASDK ?? `${process.env.HOME}/vitasdk`;
  const target=process.env.CARGO_TARGET_DIR ?? "/tmp/mrp-vita-native-target";
  const profile=process.env.MRP_BUILD_PROFILE??"release";
  if(!["release","dev"].includes(profile)) throw new Error("MRP_BUILD_PROFILE must be release or dev");
  const rawVer=(process.env.MRP_APP_VER ?? await Bun.file(resolve(root,"VERSION")).text()).trim().replace(/^v/i,"");
  if(!/^\d{2}\.\d{2}$/.test(rawVer)) throw new Error(`Invalid PS Vita APP_VER '${rawVer}' (expected XX.YY, e.g. 01.20)`);
  const appVer=rawVer;
  const customOutput=process.env.MRP_VPK_OUTPUT;
  if(customOutput!==undefined && !customOutput.trim()) throw new Error("MRP_VPK_OUTPUT must not be empty");
  const output=resolve(root,customOutput??`mrp-vita/dist/Mrpemu-vita-v${appVer}.vpk`);
  if(!output.endsWith(".vpk")) throw new Error("MRP_VPK_OUTPUT must have a .vpk extension");
  // Explicit A/B destinations must be new, including no dangling symlinks.
  // The default development destination retains its existing overwrite behavior.
  if(customOutput!==undefined && lstatSync(output,{throwIfNoEntry:false})) {
    throw new Error(`Refusing to overwrite existing MRP_VPK_OUTPUT: ${output}`);
  }
  const elf=resolve(target,`armv7-sony-vita-newlibeabihf/${profile==="dev"?"debug":"release"}/mrp-vita-native.elf`);
  // Validate the original ELF before any conversion or intermediate writes.
  const elfBytes=new Uint8Array(await Bun.file(elf).arrayBuffer());
  const expectedIdentity=profile==="release"?"profile=release opt=3":"profile=debug opt=1";
  if(!Buffer.from(elfBytes).includes(Buffer.from(expectedIdentity))) throw new Error(`ELF profile identity missing: ${expectedIdentity}`);
  const thumb_decoder=thumbDecoderFromElf(elfBytes);
  const arm_decoder=armDecoderFromElf(elfBytes);
  const headroom=elfLoadHeadroom(elfBytes);
  if(!Buffer.from(elfBytes).includes(Buffer.from("arm_jit=restricted-alu-v1; default=off; switch=jit.enable; profile=interpreter-only"))) throw new Error("ELF restricted JIT identity missing");
  console.log(`ELF arm_decoder=${arm_decoder}; thumb_decoder=${thumb_decoder}; PT_LOAD segment 0 end=0x${headroom.segment0End.toString(16)}, next vaddr=0x${headroom.nextLoadVaddr.toString(16)}, gap=0x${headroom.gap.toString(16)} (required >=0x1000)`);
  const assets=resolve(out,"assets");
  mkdirSync(out,{recursive:true});
  async function run(args:string[],env?:Record<string,string|undefined>) {
    console.log(args.join(" "));
    const p=Bun.spawn(args,{cwd:root,stdout:"inherit",stderr:"inherit",env:env??process.env});
    if(await p.exited!==0) throw new Error(`Command failed: ${args[0]}`);
  }
  await run(["python3",resolve(root,"mrp-vita/scripts/livearea.py"),assets]);
  const ui=resolve(root,"mrp-vita/.pocket-build/ui");
  const uiJsBytes=new Uint8Array(await Bun.file(resolve(ui,"mrp-vita-ui.js")).arrayBuffer());
  await Bun.write(resolve(assets,"ui.js"),uiJsBytes);
  // Deflate-compress `ui:font.*` coverage atlases inside the Vita ui.pak so
  // `app0:ui.pak` drops from ~8+ MB raw coverage to ~1.5 MB on Vita ux0: flash
  // while leaving the uncompressed `.pocket-build/ui/mrp-vita-ui.pak` intact
  // for WASM / check-ui-fonts.py validation.
  const rawPak=new Uint8Array(await Bun.file(resolve(ui,"mrp-vita-ui.pak")).arrayBuffer());
  const pakDv=new DataView(rawPak.buffer);
  const pakCount=pakDv.getUint32(8,true), pakDir=pakDv.getUint32(12,true), pakNames=pakDv.getUint32(16,true);
  const packedBlobs:PakBlob[]=[];
  const dec=new TextDecoder();
  for(let i=0;i<pakCount;i++) {
    const at=pakDir+24*i;
    const off=pakDv.getUint32(at+4,true), len=pakDv.getUint32(at+8,true);
    const nameOff=pakNames+pakDv.getUint32(at+12,true), nameLen=pakDv.getUint16(at+16,true);
    const key=dec.decode(rawPak.subarray(nameOff,nameOff+nameLen));
    let data=rawPak.slice(off,off+len);
    if(key.startsWith("ui:font.") && data.length>8) {
      const deflated=Bun.deflateSync(data,{level:6});
      if(deflated.length+8<data.length) {
        const wrapped=new Uint8Array(8+deflated.length);
        wrapped[0]=0x44; wrapped[1]=0x43; wrapped[2]=0x46; wrapped[3]=0x5a; // 'DCFZ'
        new DataView(wrapped.buffer).setUint32(4,data.length,true);
        wrapped.set(deflated,8);
        data=wrapped;
      }
    }
    packedBlobs.push({key,dtype:rawPak[at+18],data});
  }
  await Bun.write(resolve(assets,"ui.pak"),pack(packedBlobs));
  // Precompile the bundle with the exact QuickJS revision the device links. The
  // host-side bridge cache is separate from the Vita target; a stale image can
  // never ship because the example read-back verifies its own output.
  await run(["cargo","run","--quiet","--manifest-path",resolve(root,"mrp-vita/bridge/Cargo.toml"),"--example","build_bytecode","--",resolve(ui,"mrp-vita-ui.js"),resolve(ui,"mrp-vita-ui.qbc")],
    {...process.env,CARGO_TARGET_DIR:resolve(root,".work-data/legacy-tmp/mrp-vita-check-target")});
  const uiQbcBytes=new Uint8Array(await Bun.file(resolve(ui,"mrp-vita-ui.qbc")).arrayBuffer());
  await Bun.write(resolve(assets,"ui.qbc"),uiQbcBytes);
  await Bun.write(resolve(assets,"cacert.pem"),Bun.file(resolve(root,"mrp-vita/data/cacert.pem")));
  await Bun.write(resolve(assets,"gddhy_list.json.gz"),Bun.file(resolve(root,"mrp-vita/data/gddhy_list.json.gz")));
  await Bun.write(resolve(assets,"flymrp_list.json.gz"),Bun.file(resolve(root,"mrp-vita/data/flymrp_list.json.gz")));
  await Bun.write(resolve(assets,"vmrp_data.txt.gz"),Bun.file(resolve(root,"mrp-vita/data/vmrp_data.txt.gz")));
  // Keep primary source/font notices with the development artifact. This is not
  // a substitute for a full static-dependency release license audit.
  for(const [source,dest] of [["skymrp-emu/LICENSE","MPL-2.0.txt"],["pocketjs/LICENSE","PocketJS.txt"],["pocketjs/assets/fonts/LICENSE.txt","Inter-OFL.txt"],["mrp-vita/vendor/lua-src/LICENSE","Lua.txt"],["skymrp-emu/vendor/lunify/LICENSE.md","Lunify.txt"],["mrp-vita/ui/assets/Droid-Copyright.txt","Droid-Copyright.txt"],["mrp-vita/ui/assets/Droid-Apache-2.0.txt","Droid-Apache-2.0.txt"],["skymrp-emu/vendor/arm32_cpu/LICENSE","arm32_cpu-MIT.txt"]]) {
    await Bun.write(resolve(assets,`licenses/${dest}`),Bun.file(resolve(root,source)));
  }
  await Bun.write(resolve(assets,"licenses/README.txt"),"Development build; not a public release. Core and host: MPL-2.0; PocketJS runtime: see PocketJS.txt; baked Inter glyphs: see Inter-OFL.txt; baked Droid fallback glyphs: see Droid-Copyright.txt and Droid-Apache-2.0.txt. No Pocket3D, commercial MRP, or guest font resources bundled. Full dependency license audit remains required for a public release. Corresponding modified sources are in the accompanying Mrpemu-vita workspace.\n");
  await Bun.write(resolve(assets,"build-info.json"),JSON.stringify({profile,optimization:profile==="release"?3:1,thumb_decoder,arm_decoder,elf_sha256:new Bun.CryptoHasher("sha256").update(elfBytes).digest("hex"),ui_js_sha256:new Bun.CryptoHasher("sha256").update(uiJsBytes).digest("hex"),ui_qbc_sha256:new Bun.CryptoHasher("sha256").update(uiQbcBytes).digest("hex"),performance_metrics:true,buffered_diagnostics:true,cached_ui_catalog:true,ui_bytecode:true,tls_ca_bundle:true,execution_profile:"opt-in-wall-time",vendored_arm32_cpu:true,arm_jit:"restricted-alu-v1",jit_default:false,jit_switch:"jit.enable"},null,2)+"\n");
  // Conversion consumes the original symbol table including Vita main stack size.
  await run([`${sdk}/bin/vita-elf-create`,elf,resolve(out,"mrp-vita.velf")]);
  await run([`${sdk}/bin/vita-make-fself`,"-s","-c",resolve(out,"mrp-vita.velf"),resolve(out,"eboot.bin")]);
  await run([`${sdk}/bin/vita-mksfoex`,"-s","TITLE_ID=MRPVITA01","-s",`APP_VER=${appVer}`,"Mrpemu",resolve(out,"param.sfo")]);
  mkdirSync(dirname(output),{recursive:true});
  // The upstream resolver validates indexed PNG dimensions/CRCs and LiveArea XML.
  await run([`${sdk}/bin/vita-pack-vpk`,...vitaPackVpkArguments({sfo:resolve(out,"param.sfo"),eboot:resolve(out,"eboot.bin"),output,applicationAssets:assets})]);
  console.log(`Development VPK (not device-tested): ${output}`);
}

// Importing the pure helpers for focused tests must not start packaging.
if(import.meta.main) await main();
