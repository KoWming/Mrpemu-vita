use mrp_jit_probe::cases::{self, Case, ProbeContext};
use crate::vm::{Vm, MIB};
use std::{fs::{File, OpenOptions}, io::Write, time::{Duration, Instant}};
use vita2d_sys as gfx;
use vitasdk_sys as sdk;

const ROOT: &str = "ux0:data/mrp-jit-probe";
const ID: &str = "MRP-JIT-PROBE-01; safe-self; game-jit=disabled";
core::arch::global_asm!(include_str!("trampoline.S"), options(raw));
extern "C" { fn probe_checked(ctx: *mut ProbeContext, code: *const u8, report: *mut u32); }

struct Journal { file: File, start: Instant, passed: usize, failed: usize }
impl Journal {
    fn line(&mut self, text: &str) -> Result<(), String> {
        writeln!(self.file, "[{}ms] {text}", self.start.elapsed().as_millis()).map_err(|e|e.to_string())?;
        // No userspace buffering: every BEGIN is written before entering native code.
        self.file.flush().map_err(|e|e.to_string())
    }
    fn checkpoint(&mut self, text: &str) -> Result<(), String> {
        self.line(text)?;
        self.file.sync_all().map_err(|e|format!("log sync: {e}"))
    }
    fn check(&mut self, name: &str, pass: bool, detail: &str) -> Result<(), String> {
        if pass { self.passed += 1; } else { self.failed += 1; }
        self.line(&format!("{} {name} {detail}", if pass {"PASS"} else {"FAIL"}))
    }
}

#[repr(C)]
struct GuardedContext { before: [u32; 4], ctx: ProbeContext, after: [u32; 4] }
#[repr(C)]
struct Report { before: [u32; 4], data: [u32; 14], after: [u32; 4] }
const GUARD: [u32; 4] = [0xfeed0001,0xabcd1234,0x89abcdef,0xdeadbeef];

fn execute(case: &Case, entry: *const u8) -> Result<ProbeContext, String> {
    if case.words.is_empty() || case.words.len() > cases::MAX_WORDS || !case.words.iter().copied().all(cases::allowed_word) {
        return Err("unsafe case rejected before native entry".into());
    }
    let mut state = GuardedContext { before: GUARD, ctx: case.initial, after: GUARD };
    let mut report = Report { before: GUARD, data: [0;14], after: GUARD };
    unsafe { probe_checked(&mut state.ctx, entry, report.data.as_mut_ptr()); }
    if state.before != GUARD || state.after != GUARD || report.before != GUARD || report.after != GUARD {
        return Err("context/report guard corruption".into());
    }
    if report.data[0] != report.data[1] || report.data[0] & 7 != 0 || report.data[2..10] != [0x44,0x55,0x66,0x77,0x88,0x99,0xaa,0xbb] || report.data[10] & cases::FLAGS_MASK != 0xa8000000 || report.data[11..14] != [0x5a,0xa5,0] {
        return Err(format!("host ABI canary mismatch report={:08x?}",report.data));
    }
    // Metadata advancement is explicitly host bookkeeping, not native PC execution.
    state.ctx.regs[15] = state.ctx.regs[15].checked_add(case.words.len() as u32 * 4).ok_or("PC overflow")?;
    Ok(state.ctx)
}

fn image(words: &[u32]) -> Result<Vec<u32>, String> {
    if words.is_empty() || words.len()>cases::MAX_WORDS || !words.iter().copied().all(cases::allowed_word) { return Err("invalid image".into()); }
    let mut out = words.to_vec(); out.push(0xe12fff1e); Ok(out)
}

fn suite(j: &mut Journal, screen: &mut Screen) -> Result<(), String> {
    j.checkpoint(&format!("BEGIN {ID}"))?;
    j.line(&format!("build_info={}",std::fs::read_to_string("app0:build-info.json").map_err(|e|e.to_string())?.replace('\n'," ")))?;
    j.line(&format!("clock arm={} bus={} gpu={} (unchanged)", unsafe{sdk::scePowerGetArmClockFrequency()},unsafe{sdk::scePowerGetBusClockFrequency()},unsafe{sdk::scePowerGetGpuClockFrequency()}))?;
    let all = cases::cases();
    j.line(&format!("matrix cases={} oracle=vendored-arm32_cpu allowed=r0-r9-ALU flags=NZCVQ",all.len()))?;
    // Evaluate every oracle before allocating executable memory, fail closed on bad fixtures.
    let expected: Vec<_> = all.iter().map(cases::expected).collect::<Result<_,_>>()?;
    j.check("oracle_preflight", true, &format!("{} states",expected.len()))?;
    let rejected=cases::rejection_words();
    let validator_ok=rejected.iter().all(|w|!cases::allowed_word(*w));
    j.check("unsafe_encoding_rejection", validator_ok, &format!("{} words",rejected.len()))?;
    if !validator_ok {return Err("validator self-test failed; no native execution permitted".into());}
    j.line("SKIP deliberate NX execution, invalid native pointers, arbitrary guest memory/SVC, full ARM/Thumb JIT: not safe capability probes")?;

    // Multiple sizes and repeated allocation/free before any native execution.
    for size in [MIB,2*MIB,4*MIB] {
        j.checkpoint(&format!("BEGIN vm_allocate size={size}"))?;
        let mut vm=Vm::allocate(size)?;
        j.check("vm_allocate",true,&vm.identity())?;
        j.check("vm_open",true,"Open API success before writes; no hardware W^X assertion")?;
        j.check("wrapper_bounds", vm.write(size-2,&[0]).is_err() && vm.write(size,&[0]).is_err() && vm.write(usize::MAX,&[0]).is_err(),"invalid requests rejected without native API")?;
        vm.write(size-4,&[0xe12fff1e])?;
        vm.publish(size-4,4)?;
        j.check("vm_publish",true,"Sync API success")?;
        j.check("wrapper_publication_guard",vm.write(0,&[0]).is_err(),"software state guard, NOT hardware W^X")?;
        vm.release()?;
        j.check("vm_free",true,&format!("size={size}"))?;
    }

    // Real execution and rewrite at same address, page boundary and last page.
    j.checkpoint("BEGIN cache_rewrite_and_execution")?;
    let mut vm=Vm::allocate(MIB)?;
    let seed=all[0].initial;
    for offset in [0usize,4092,MIB-8] {
        for value in [1u32,42,255,7,1] {
            screen.show("JIT probe: cache / execution checks", &format!("offset={offset} value={value}"));
            let case=Case {name:format!("rewrite-{offset}-{value}"), words:vec![0xe3a00000|value], initial:seed};
            vm.begin_rewrite(); vm.write(offset,&image(&case.words)?)?; vm.publish(offset,8)?;
            j.checkpoint(&format!("BEGIN execute {} {}",case.name,vm.identity()))?;
            let got=execute(&case,vm.entry(offset)?)?;
            let want=cases::expected(&case)?;
            j.check(&case.name,got==want,&format!("r0={} expected={value} abi=checked",got.regs[0]))?;
            if got!=want { return Err("cache rewrite/smoke mismatch; skip native matrix".into()); }
        }
    }
    // Known Thumb16 leaf, not arbitrary translation: movs r0,#42; bx lr.
    vm.begin_rewrite(); vm.write(0,&[0x4770_202a])?; vm.publish(0,4)?;
    j.checkpoint("BEGIN thumb16_entry_return constant leaf")?;
    let f: unsafe extern "C" fn()->u32 = unsafe{std::mem::transmute((vm.entry(0)? as usize | 1) as *const u8)};
    let value=unsafe{f()};
    j.check("thumb16_entry_return",value==42,&format!("result={value}; not Thumb translator validation"))?;
    if value!=42 {return Err("Thumb leaf mismatch; native matrix skipped".into());}
    vm.release()?;
    j.check("smoke_vm_free",true,"")?;

    let mut words=Vec::new(); let mut offsets=Vec::with_capacity(all.len());
    for c in &all { offsets.push(words.len()*4); words.extend(image(&c.words)?); }
    let size=(words.len()*4+MIB-1)&!(MIB-1);
    j.checkpoint(&format!("BEGIN publish_matrix bytes={} allocation={size}",words.len()*4))?;
    let mut vm=Vm::allocate(size)?;
    vm.begin_rewrite(); vm.write(0,&words)?; vm.publish(0,words.len()*4)?;
    let mut digest=0u64;
    for (visit,i) in (0..all.len()).chain((0..all.len()).rev()).enumerate() {
        let c=&all[i];
        if visit%128==0 { screen.show("JIT probe: ARM differential matrix",&format!("{} / {}   failures={}",i,all.len(),j.failed)); j.checkpoint(&format!("CHECKPOINT matrix index={i}"))?; }
        j.checkpoint(&format!("BEGIN visit={visit} case={i} {}",c.name))?;
        let got=execute(c,vm.entry(offsets[i])?)?;
        let ok=got==expected[i];
        digest=digest.rotate_left(1)^cases::fingerprint(&got);
        j.check(&format!("case={i} {}",c.name),ok,if ok {"state+ABI"} else {"DIFFERENTIAL_MISMATCH"})?;
        if !ok { j.line(&format!("DETAIL words={:08x?} initial={:?} actual={got:?} expected={:?}",c.words,c.initial,expected[i]))?; }
    }
    vm.release()?;
    j.check("matrix_vm_free",true, &format!("digest={digest:016x}"))?;
    // Reallocate after the entire suite; no stale pointer retained.
    for cycle in 0..8 { let vm=Vm::allocate(MIB)?; vm.release()?; j.check("reallocate_free",true,&format!("cycle={cycle}"))?; }
    j.line("SKIP speed benchmark: durable per-case logging and canaries invalidate throughput comparison")?;
    Ok(())
}

struct Screen { font: *mut gfx::vita2d_pvf, initialized: bool }
impl Screen {
    fn new()->Self { unsafe { let rc=gfx::vita2d_init(); let font=if rc>=0 {gfx::vita2d_load_default_pvf()}else{std::ptr::null_mut()}; Self{font,initialized:rc>=0} } }
    fn show(&mut self,title:&str,detail:&str) {
        if !self.initialized {return;}
        unsafe {
            gfx::vita2d_start_drawing(); gfx::vita2d_clear_screen();
            if !self.font.is_null() {
                for (y,text) in [(90,"MRP JIT Probe 01 - isolated diagnostics"),(145,title),(200,detail),(300,"Log: ux0:data/mrp-jit-probe/last-probe.log"),(350,"Game JIT remains disabled. No MRP files are opened."),(400,"Wait for COMPLETE / FAILED, then close via system UI.")] {
                    let s=std::ffi::CString::new(text).unwrap(); gfx::vita2d_pvf_draw_text(self.font,30,y,0xffffffff,1.0,s.as_ptr());
                }
            }
            gfx::vita2d_end_drawing(); gfx::vita2d_swap_buffers();
        }
    }
}

pub fn main() {
    let mut screen=Screen::new();
    screen.show("Starting single-run diagnostic suite", "No interaction required");
    let result=(||->Result<(usize,usize),String>{
        std::fs::create_dir_all(ROOT).map_err(|e|e.to_string())?;
        let path=format!("{ROOT}/last-probe.log");
        // Preserve earlier run without renaming/deleting any file.
        match std::fs::read(&path) {
            Ok(bytes)=>{
                let mut archived=false;
                for n in 0..1000 {
                    let archive=format!("{ROOT}/previous-{n:03}.log");
                    match OpenOptions::new().write(true).create_new(true).open(archive) {
                        Ok(mut f)=>{f.write_all(&bytes).map_err(|e|e.to_string())?; f.sync_all().map_err(|e|e.to_string())?; archived=true; break},
                        Err(e) if e.kind()==std::io::ErrorKind::AlreadyExists=>continue,
                        Err(e)=>return Err(e.to_string())
                    }
                }
                if !archived {return Err("archive slots exhausted; old log preserved".into());}
            },
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>(),
            Err(e)=>return Err(e.to_string())
        }
        File::create(&path).map_err(|e|e.to_string())?;
        let file=OpenOptions::new().append(true).open(&path).map_err(|e|e.to_string())?;
        std::panic::set_hook(Box::new(|info|{if let Ok(mut f)=OpenOptions::new().create(true).append(true).open("ux0:data/mrp-jit-probe/panic.log") { let _=writeln!(f,"{ID} {info}"); let _=f.sync_all(); }}));
        let mut j=Journal{file,start:Instant::now(),passed:0,failed:0};
        if let Err(e)=suite(&mut j,&mut screen) { j.failed+=1; j.checkpoint(&format!("FAIL suite_abort {e}; dependent stages NOT TESTED"))?; }
        j.checkpoint(&format!("COMPLETE passed={} failed={} native_jit_game_enabled=false",j.passed,j.failed))?;
        Ok((j.passed,j.failed))
    })();
    loop {
        match &result {Ok((pass,fail))=>screen.show(if *fail==0 {"COMPLETE - all executed checks passed"}else{"COMPLETE - failures; please send log"},&format!("PASS={pass} FAIL={fail}; share last-probe.log")),Err(e)=>screen.show("FAILED - logging/startup error",e)};
        std::thread::sleep(Duration::from_millis(100));
    }
}
