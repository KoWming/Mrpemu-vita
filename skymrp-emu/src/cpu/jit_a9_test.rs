//! Opt-in independent execution of emitted code and the real Vita dispatcher.
//! Set JIT_A9_LIBRARY (Unicorn 2 .so) and JIT_A9_DISPATCHER (assembled .text).
//! No dependency or executable-memory substitute is added to production builds.
use super::{CpuContext, JitBlock};
use crate::mem::LINEAR_MEMORY_SIZE;
use std::{cell::RefCell, collections::BTreeMap, ffi::{c_char, c_int, c_void, CString}, ptr};

#[derive(Default)]
struct WriteCapture { mem: *mut u8, original: BTreeMap<u32, u8> }
unsafe extern "C" fn capture_write(_: *mut c_void, _: c_int, address: u64, size: c_int, _: i64, data: *mut c_void) {
    let capture = unsafe { &mut *data.cast::<WriteCapture>() };
    for i in 0..size as u32 {
        let offset = (address - MEM) as u32 + i;
        let old = unsafe { *capture.mem.add(offset as usize) };
        capture.original.entry(offset).or_insert(old);
    }
}

const MEM: u64 = 0x1000_0000;
const CTX: u64 = 0x0800_0000;
const STACK: u64 = 0x0900_0000;
const CODE: u64 = 0x0400_0000;
const DISPATCH: u64 = 0x0500_0000;
const STOP: u64 = DISPATCH + 0x1000;
const CPSR: c_int = 3;
const LR: c_int = 10;
const PC: c_int = 11;
const SP: c_int = 12;
const R0: c_int = 66;

unsafe extern "C" {
    fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}
type Open = unsafe extern "C" fn(c_int, c_int, *mut *mut c_void) -> c_int;
type Close = unsafe extern "C" fn(*mut c_void) -> c_int;
type Map = unsafe extern "C" fn(*mut c_void, u64, usize, u32) -> c_int;
type MapPtr = unsafe extern "C" fn(*mut c_void, u64, usize, u32, *mut c_void) -> c_int;
type Unmap = unsafe extern "C" fn(*mut c_void, u64, usize) -> c_int;
type Write = unsafe extern "C" fn(*mut c_void, u64, *const c_void, usize) -> c_int;
type Read = unsafe extern "C" fn(*mut c_void, u64, *mut c_void, usize) -> c_int;
type Reg = unsafe extern "C" fn(*mut c_void, c_int, *const c_void) -> c_int;
type Emu = unsafe extern "C" fn(*mut c_void, u64, u64, u64, usize) -> c_int;
type Ctl = unsafe extern "C" fn(*mut c_void, u32, ...) -> c_int;
type Hook = unsafe extern "C" fn(*mut c_void, *mut usize, c_int, *const c_void, *mut c_void, u64, u64, ...) -> c_int;

struct A9 {
    lib: *mut c_void, uc: *mut c_void, close: Close, map_ptr: MapPtr,
    unmap: Unmap, write: Write, read: Read, reg_write: Reg, reg_read: Reg,
    emu: Emu, ctl: Ctl, mem_ptr: *mut u8, capture: Box<WriteCapture>,
}
fn check(rc: c_int, action: &str) -> Result<(), String> {
    if rc == 0 { Ok(()) } else { Err(format!("Unicorn {action} error {rc}")) }
}
unsafe fn symbol<T: Copy>(lib: *mut c_void, name: &str) -> T {
    let name = CString::new(name).unwrap();
    let sym = unsafe { dlsym(lib, name.as_ptr()) };
    assert!(!sym.is_null(), "missing Unicorn symbol {name:?}");
    assert_eq!(std::mem::size_of::<T>(), std::mem::size_of_val(&sym));
    unsafe { std::mem::transmute_copy(&sym) }
}
impl A9 {
    fn new() -> Result<Self, String> {
        let path = CString::new(std::env::var("JIT_A9_LIBRARY").map_err(|e| e.to_string())?).unwrap();
        let lib = unsafe { dlopen(path.as_ptr(), 2) };
        if lib.is_null() { return Err("cannot load JIT_A9_LIBRARY".into()); }
        unsafe {
            let open: Open = symbol(lib, "uc_open");
            let close = symbol(lib, "uc_close");
            let map: Map = symbol(lib, "uc_mem_map");
            let ctl: Ctl = symbol(lib, "uc_ctl");
            let mut uc = ptr::null_mut();
            check(open(1, 0, &mut uc), "open ARM")?;
            let mut a9 = Self { lib, uc, close, map_ptr: symbol(lib, "uc_mem_map_ptr"),
                unmap: symbol(lib, "uc_mem_unmap"), write: symbol(lib, "uc_mem_write"),
                read: symbol(lib, "uc_mem_read"), reg_write: symbol(lib, "uc_reg_write"),
                reg_read: symbol(lib, "uc_reg_read"), emu: symbol(lib, "uc_emu_start"), ctl,
                mem_ptr: ptr::null_mut(), capture: Box::default() };
            // Set the CPU model before hooks/maps initialize Unicorn's CPU.
            // UC_CTL_WRITE(CPU_MODEL, 1), UC_CPU_ARM_CORTEX_A9.
            check(ctl(uc, 0x4400_0007u32, 16 as c_int), "select Cortex-A9")?;
            let hook: Hook = symbol(lib, "uc_hook_add");
            let mut handle = 0usize;
            check(hook(uc, &mut handle, 2048, capture_write as *const c_void,
                (&mut *a9.capture as *mut WriteCapture).cast(), MEM, MEM + LINEAR_MEMORY_SIZE as u64 - 1), "add write hook")?;
            for (addr, size) in [(CTX, 4096), (STACK, 65536), (CODE, 4096), (DISPATCH, 8192)] {
                check(map(uc, addr, size, 7), "map")?;
            }
            let dispatcher = std::fs::read(std::env::var("JIT_A9_DISPATCHER").map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?;
            check((a9.write)(uc, DISPATCH, dispatcher.as_ptr().cast(), dispatcher.len()), "write dispatcher")?;
            Ok(a9)
        }
    }
    fn reg(&self, id: c_int, value: u32) -> Result<(), String> {
        check(unsafe { (self.reg_write)(self.uc, id, (&value as *const u32).cast()) }, "write register")
    }
    fn get(&self, id: c_int) -> Result<u32, String> {
        let mut value = 0u32;
        check(unsafe { (self.reg_read)(self.uc, id, (&mut value as *mut u32).cast()) }, "read register")?;
        Ok(value)
    }
    fn execute(&mut self, ctx: &mut CpuContext, block: &JitBlock, ptr: *mut u8, writes: &mut BTreeMap<u32, u8>) -> Result<u32, String> {
        if ptr.is_null() { return Err("A9 test requires TEST_MEM_BASE".into()); }
        unsafe {
            if self.mem_ptr != ptr {
                let mapped_size = (LINEAR_MEMORY_SIZE as usize) + crate::mem::CODE_LINE_FLAGS_BYTES;
                if !self.mem_ptr.is_null() { check((self.unmap)(self.uc, MEM, mapped_size), "unmap memory")?; }
                check((self.map_ptr)(self.uc, MEM, mapped_size, 7, ptr.cast()), "map guest RAM")?;
                self.mem_ptr = ptr;
            }
            let saved_base = ctx.mem_base;
            let mut input = *ctx;
            input.mem_base = MEM as u32;
            check((self.write)(self.uc, CTX, (&input as *const CpuContext).cast(), 88), "write context")?;
            check((self.write)(self.uc, CODE, block.native_words().as_ptr().cast(), block.native_words().len() * 4), "write code")?;
            check((self.ctl)(self.uc, 0x4800_0009u32, CODE, CODE + 4096), "invalidate native translation")?;
            // User mode ARM, with recognizable callee-saved values. The dispatcher
            // must restore these as well as SP and host NZCVQ after the guest block.
            self.reg(CPSR, 0x5800_0010)?;
            for i in 4..=12 { self.reg(R0 + i, 0xca11_0000 + i as u32)?; }
            self.reg(SP, (STACK + 65536 - 16) as u32)?;
            self.reg(LR, STOP as u32)?;
            self.reg(R0, CTX as u32)?;
            self.reg(R0 + 1, CODE as u32)?;
            self.reg(R0 + 2, 0)?;
            self.reg(R0 + 3, block.is_thumb() as u32)?;
            self.capture.mem = ptr;
            self.capture.original.clear();
            let rc = (self.emu)(self.uc, DISPATCH, STOP, 0, 2_000_000);
            // Preserve lockstep's overlay contract: collect native writes and put
            // RAM back before running the guest oracle against the same input.
            for (&offset, &old) in &self.capture.original {
                let byte = ptr.add(offset as usize);
                writes.insert(offset, *byte);
                *byte = old;
            }
            if rc != 0 || self.get(PC)? != STOP as u32 {
                return Err(format!("A9 native execution rc={rc} host_pc={:#x} guest_pc={:#x}", self.get(PC)?, ctx.regs[15]));
            }
            assert_eq!(self.get(SP)?, (STACK + 65536 - 16) as u32, "dispatcher host SP");
            for i in 4..=12 { assert_eq!(self.get(R0 + i)?, 0xca11_0000 + i as u32, "dispatcher host r{i}"); }
            assert_eq!(self.get(CPSR)? & 0xf800_0000, 0x5800_0000, "dispatcher host flags");
            check((self.read)(self.uc, CTX, (ctx as *mut CpuContext).cast(), 88), "read context")?;
            ctx.mem_base = saved_base;
            // Single-block dispatcher does not expose its internal r12 sentinel;
            // reconstruct only for scheduler assertions (not machine execution).
            Ok(if ((ctx.cpsr & 0x20) != 0) != block.is_thumb() { 1 } else { ctx.regs[15] })
        }
    }
}
impl Drop for A9 {
    fn drop(&mut self) { unsafe { (self.close)(self.uc); dlclose(self.lib); } }
}
thread_local! { static A9_INSTANCE: RefCell<Option<A9>> = const { RefCell::new(None) }; }
pub(super) fn enabled() -> bool {
    thread_local! { static ENABLED: bool = std::env::var_os("JIT_A9_LIBRARY").is_some(); }
    ENABLED.with(|e| *e)
}
pub(super) fn selected(pc: u32) -> bool {
    fn bound(name: &str, default: u32) -> u32 {
        std::env::var(name).ok().and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok()).unwrap_or(default)
    }
    thread_local! { static RANGE: (u32, u32) = (bound("JIT_A9_PC_START", 0), bound("JIT_A9_PC_END", u32::MAX)); }
    enabled() && RANGE.with(|&(start, end)| pc >= start && pc < end)
}
pub(super) fn execute(ctx: &mut CpuContext, block: &JitBlock, mem: *mut u8, writes: &mut BTreeMap<u32, u8>) -> Result<u32, String> {
    A9_INSTANCE.with(|cell| {
        let mut a9 = cell.borrow_mut();
        if a9.is_none() { *a9 = Some(A9::new()?); }
        a9.as_mut().unwrap().execute(ctx, block, mem, writes)
    })
}
