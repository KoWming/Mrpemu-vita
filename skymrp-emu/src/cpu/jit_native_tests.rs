//! TEST ONLY kernel seam: exercises the real Native wrapper, never ARM code.
use super::*;
use std::sync::Mutex;
#[derive(Default)]
struct State { fail: Option<&'static str>, calls: Vec<&'static str>, memory: Option<Vec<u32>>, opened: bool }
static STATE: Mutex<State> = Mutex::new(State { fail: None, calls: Vec::new(), memory: None, opened: false });
static SERIAL: Mutex<()> = Mutex::new(());
fn call(state: &mut State, name: &'static str) -> bool { state.calls.push(name); state.fail == Some(name) }
#[allow(non_snake_case)]
pub(super) unsafe fn sceKernelAllocMemBlockForVM(_: *const u8, size: u32) -> i32 {
    let mut state = STATE.lock().unwrap();
    if call(&mut state, "alloc") { return -1; }
    assert!(state.memory.is_none()); state.memory = Some(vec![0; size as usize / 4]); 42
}
#[allow(non_snake_case)]
pub(super) unsafe fn sceKernelGetMemBlockBase(_: i32, base: *mut *mut c_void) -> i32 {
    let mut state = STATE.lock().unwrap();
    if call(&mut state, "base") { return -2; }
    *base = state.memory.as_mut().unwrap().as_mut_ptr().cast(); 0
}
#[allow(non_snake_case)]
pub(super) unsafe fn sceKernelOpenVMDomain() -> i32 {
    let mut state = STATE.lock().unwrap();
    if call(&mut state, "open") { return -3; }
    assert!(!state.opened); state.opened = true; 0
}
#[allow(non_snake_case)]
pub(super) unsafe fn sceKernelSyncVMDomain(_: i32, base: *mut c_void, size: u32) -> i32 {
    let mut state = STATE.lock().unwrap();
    assert!(state.opened);
    let start = state.memory.as_ref().unwrap().as_ptr() as usize;
    assert!(base as usize >= start && base as usize + size as usize <= start + super::VM_SIZE);
    if call(&mut state, "sync") { -4 } else { 0 }
}
#[allow(non_snake_case)]
pub(super) unsafe fn sceKernelCloseVMDomain() -> i32 {
    let mut state = STATE.lock().unwrap(); assert!(state.opened);
    if call(&mut state, "close") { return -5; } state.opened = false; 0
}
#[allow(non_snake_case)]
pub(super) unsafe fn sceKernelFreeMemBlockForVM(_: i32) -> i32 {
    let mut state = STATE.lock().unwrap(); assert!(state.memory.is_some());
    if call(&mut state, "free") { return -6; } state.memory = None; 0
}
fn reset(fail: Option<&'static str>) {
    // Tests only, under SERIAL; production has no poison-reset API.
    *STATE.lock().unwrap() = State { fail, ..Default::default() };
    DOMAIN_OWNED.store(false, Ordering::Release);
}
#[test]
fn native_wrapper_lease_and_partial_allocation_cleanup() {
    let _serial = SERIAL.lock().unwrap();
    for (fail, calls) in [("alloc", vec!["alloc"]), ("base", vec!["alloc", "base", "free"]),
        ("open", vec!["alloc", "base", "open", "free"])] {
        reset(Some(fail)); assert!(Native::allocate().is_err());
        assert_eq!(STATE.lock().unwrap().calls, calls);
        assert!(!DOMAIN_OWNED.load(Ordering::Acquire));
    }
    reset(None);
    let vm = Native::allocate().unwrap();
    assert!(Native::allocate().is_err());
    assert_eq!(STATE.lock().unwrap().calls, ["alloc", "base", "open"]);
    vm.release().unwrap();
    Native::allocate().unwrap().release().unwrap();
    assert_eq!(STATE.lock().unwrap().calls, ["alloc", "base", "open", "close", "free"].repeat(2));
}
#[test]
fn native_wrapper_slot_publication_rewrite_sync_error_never_executes() {
    let _serial = SERIAL.lock().unwrap(); reset(None);
    let mut vm = Native::allocate().unwrap();
    let mut ctx = CpuContext::default(); let before = ctx;
    assert!(vm.execute(0, &mut ctx).is_err());
    for slot in [0, 1, CACHE_SLOTS - 1] {
        vm.install(slot, &[0xe280_0001, 0xe12f_ff1e]).unwrap();
        assert!(vm.published[slot]);
        // The seam explicitly returns error even for published valid entries.
        assert!(vm.execute(slot, &mut ctx).unwrap_err().contains("no native executor"));
        let words = unsafe { std::slice::from_raw_parts(vm.base.add(slot * SLOT_BYTES).cast::<u32>(), 2) };
        assert_eq!(words, [0xe280_0001, 0xe12f_ff1e]);
    }
    STATE.lock().unwrap().fail = Some("sync");
    assert!(vm.install(1, &[0xe280_0002, 0xe12f_ff1e]).is_err());
    assert!(!vm.published[1]); assert!(vm.published[0]); assert!(vm.published[CACHE_SLOTS - 1]);
    assert!(vm.execute(1, &mut ctx).is_err()); assert_eq!(ctx, before);
    assert!(vm.install(CACHE_SLOTS, &[0]).is_err());
    assert!(vm.install(0, &[0; SLOT_BYTES / 4 + 1]).is_err()); assert!(!vm.published[0]);
    vm.release().unwrap();
}
#[test]
fn native_wrapper_cleanup_failure_poison_blocks_new_owner_without_retry() {
    let _serial = SERIAL.lock().unwrap();
    for fail in ["close", "free"] {
        reset(None); let vm = Native::allocate().unwrap(); STATE.lock().unwrap().fail = Some(fail);
        assert!(vm.release().is_err()); assert!(Native::allocate().is_err());
        assert_eq!(STATE.lock().unwrap().calls, ["alloc", "base", "open", "close", "free"]);
        assert!(DOMAIN_OWNED.load(Ordering::Acquire));
    }
    reset(None);
    { let _vm = Native::allocate().unwrap(); }
    assert_eq!(STATE.lock().unwrap().calls, ["alloc", "base", "open", "close", "free"]);
    assert!(!DOMAIN_OWNED.load(Ordering::Acquire));
}
