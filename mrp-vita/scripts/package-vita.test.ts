import { describe, expect, test } from "bun:test";
import { armDecoderFromElf, elfLoadHeadroom, thumbDecoderFromElf } from "./package-vita.ts";

function elf(gap=0x1000): Uint8Array {
  const bytes=new Uint8Array(512), view=new DataView(bytes.buffer);
  bytes.set([0x7f,0x45,0x4c,0x46,1,1,1]);
  view.setUint16(18,40,true); // EM_ARM
  view.setUint32(20,1,true);
  view.setUint32(28,52,true);
  view.setUint16(42,32,true);
  view.setUint16(44,2,true);
  for(const [i,vaddr] of [0x81000000,0x81000100+gap].entries()) {
    const offset=52+32*i;
    view.setUint32(offset,1,true); // PT_LOAD
    view.setUint32(offset+8,vaddr,true);
    view.setUint32(offset+20,0x100,true);
  }
  return bytes;
}

function mutateElf(offset:number,value:number,width:16|32=32) {
  const bytes=elf(), view=new DataView(bytes.buffer);
  if(width===16) view.setUint16(offset,value,true);
  else view.setUint32(offset,value,true);
  return bytes;
}

describe("ELF startup decoder identity",()=>{
  const marker=(decoder:string,name:string)=>`${decoder}_decoder=${name}; experiment=035`;
  for(const [decoder,parse] of [["thumb",thumbDecoderFromElf],["arm",armDecoderFromElf]] as const) {
    for(const name of ["lookup","scan"] as const) {
      test(`extracts ${decoder} ${name} from artifact bytes`,()=>{
        expect(parse(Buffer.from(`prefix\0${marker(decoder,name)}\0suffix`))).toBe(name);
        // Rust string literals need not end in NUL and may abut other data.
        expect(parse(Buffer.from(marker(decoder,name)))).toBe(name);
        expect(parse(Buffer.from(`${marker(decoder,name)}adjacent literal`))).toBe(name);
      });
    }
    for(const text of ["", `${decoder}_decoder=other; experiment=035`, `${decoder}_decoder=lookup_extra; experiment=035`,
        `${decoder}_decoder=lookup`, `${decoder}_decoder=scan\0`, `${decoder}_decoder=lookup; experiment=034`,
        `${decoder}_decoder=scan; experiment=03`, `${decoder}_decoder=lookup experiment=035`,
        `${marker(decoder,"lookup")} ${marker(decoder,"scan")}`, `${marker(decoder,"scan")}\0${marker(decoder,"scan")}`,
        `${marker(decoder,"lookup")}\0${decoder}_decoder=other`]) {
      test(`rejects missing, malformed or duplicate ${decoder} marker: ${JSON.stringify(text)}`,()=>{
        expect(()=>parse(Buffer.from(text))).toThrow();
      });
    }
    test(`${decoder} respects Uint8Array view bounds`,()=>{
      const before=`${marker(decoder,"scan")}\0`, inside=marker(decoder,"lookup");
      const bytes=Buffer.from(`${before}${inside}\0${marker(decoder,"scan")}`);
      expect(parse(bytes.subarray(before.length,before.length+inside.length))).toBe("lookup");
      expect(()=>parse(bytes.subarray(before.length,before.length+inside.length-1))).toThrow();
    });
  }
  for(const arm of ["lookup","scan"] as const) {
    for(const thumb of ["lookup","scan"] as const) {
      test(`independently derives ARM ${arm} and Thumb ${thumb} from the same artifact`,()=>{
        const bytes=Buffer.from(`${marker("thumb",thumb)}\0${marker("arm",arm)}`);
        expect(armDecoderFromElf(bytes)).toBe(arm);
        expect(thumbDecoderFromElf(bytes)).toBe(thumb);
      });
    }
  }
  test("one decoder marker cannot substitute for the other",()=>{
    expect(()=>armDecoderFromElf(Buffer.from(marker("thumb","lookup")))).toThrow("exactly one arm_decoder=");
    expect(()=>thumbDecoderFromElf(Buffer.from(marker("arm","lookup")))).toThrow("exactly one thumb_decoder=");
  });
});

describe("ELF32 PT_LOAD virtual-address headroom",()=>{
  test("accepts exact reserve and reports real addresses",()=>{
    expect(elfLoadHeadroom(elf())).toEqual({segment0End:0x81000100,nextLoadVaddr:0x81001100,gap:0x1000});
  });
  test("accepts larger alignment gap",()=>{
    expect(elfLoadHeadroom(elf(0x12345)).gap).toBe(0x12345);
  });
  test("uses memory size, not file size or physical address",()=>{
    expect(()=>elfLoadHeadroom(elf(0xfff))).toThrow("below required");
    // Both file sizes are zero, so using file size would incorrectly pass.
    expect(()=>elfLoadHeadroom(mutateElf(52+20,0x101))).toThrow("below required");
  });
  test("rejects overlapping or unordered loads",()=>{
    expect(()=>elfLoadHeadroom(elf(-1))).toThrow("overlapping");
  });
  test("rejects missing second load",()=>{
    expect(()=>elfLoadHeadroom(mutateElf(44,1,16))).toThrow("following PT_LOAD");
    expect(()=>elfLoadHeadroom(mutateElf(84,4))).toThrow("following PT_LOAD");
  });
  test("rejects short, non-ELF, ELF64 or big-endian headers",()=>{
    expect(()=>elfLoadHeadroom(new Uint8Array(12))).toThrow("header");
    for(const [offset,value] of [[0,0],[4,2],[5,2],[6,0]]) {
      const bytes=elf(); bytes[offset]=value;
      expect(()=>elfLoadHeadroom(bytes)).toThrow("header");
    }
  });
  test("rejects wrong architecture or version",()=>{
    expect(()=>elfLoadHeadroom(mutateElf(18,62,16))).toThrow("ARM ELF");
    expect(()=>elfLoadHeadroom(mutateElf(20,0))).toThrow("ARM ELF");
  });
  test("rejects truncated or malformed program-header table",()=>{
    for(const bytes of [mutateElf(28,500),mutateElf(28,0),mutateElf(42,16,16),mutateElf(44,0,16)]) {
      expect(()=>elfLoadHeadroom(bytes)).toThrow("program-header table");
    }
  });
  test("rejects invalid load file bounds and address overflow",()=>{
    for(const bytes of [mutateElf(52+16,0x101),mutateElf(52+4,1024),mutateElf(52+8,0xffffffff)]) {
      expect(()=>elfLoadHeadroom(bytes)).toThrow("PT_LOAD bounds");
    }
  });
  test("respects Uint8Array view bounds",()=>{
    const bytes=new Uint8Array(600);bytes.set(elf(),17);
    expect(elfLoadHeadroom(bytes.subarray(17,529)).gap).toBe(0x1000);
  });
});
