//! Single-threaded Vita VM lifecycle, following established PCSX-ReARMed usage:
//! allocate MiB-granular VM block -> get base -> Open once -> write -> Sync ->
//! execute/rewrite/Sync -> Close once -> FreeMemBlockForVM.
//! Open/Close are process-wide; this standalone process owns only one VM at a time.
//! `published` is a software state guard, NOT a claim about hardware W^X.
use std::{ffi::c_void, ptr};
#[cfg(not(test))]
use std::{io::Write, fs::OpenOptions};
#[cfg(not(test))]
use vitasdk_sys as sdk;
#[cfg(not(test))]
extern "C" { fn sceKernelFreeMemBlockForVM(uid: i32) -> i32; }
#[cfg(test)]
use mock as sdk;
#[cfg(test)]
use mock::sceKernelFreeMemBlockForVM;
pub const MIB: usize = 1024 * 1024;

#[cfg(test)]
fn event(_: &str) {}

#[cfg(not(test))]
fn event(text: &str) {
    // Also used by Drop on early-return paths; main journal is append-only too.
    if let Ok(mut f) = OpenOptions::new().append(true).open("ux0:data/mrp-jit-probe/last-probe.log") {
        let _=writeln!(f,"VM {text}"); let _=f.sync_all();
    }
}
fn result(name: &str, rc: i32) -> Result<(),String> {
    event(&format!("{name} rc=0x{:08x}",rc as u32));
    if rc<0 {Err(format!("{name} rc=0x{:08x}",rc as u32))}else{Ok(())}
}

pub struct Vm { uid: i32, base: *mut u8, size: usize, opened: bool, published: Option<std::ops::Range<usize>> }
impl Vm {
    pub fn allocate(size: usize) -> Result<Self, String> {
        if size == 0 || size > 16*MIB || size % MIB != 0 { return Err(format!("invalid VM MiB size {size}")); }
        event(&format!("BEGIN AllocMemBlockForVM size={size}"));
        let uid = unsafe { sdk::sceKernelAllocMemBlockForVM(b"MRPProbe\0".as_ptr().cast(), size as u32) };
        result("AllocMemBlockForVM",uid)?;
        let mut vm=Self{uid,base:ptr::null_mut(),size,opened:false,published:None};
        let mut base: *mut c_void=ptr::null_mut();
        event(&format!("BEGIN GetMemBlockBase uid={uid}"));
        result("GetMemBlockBase",unsafe{sdk::sceKernelGetMemBlockBase(uid,&mut base)})?;
        if base.is_null() || base as usize & 3 != 0 { return Err(format!("invalid VM base {base:p}")); }
        vm.base=base.cast();
        event(&format!("BEGIN OpenVMDomain uid={uid}"));
        result("OpenVMDomain",unsafe{sdk::sceKernelOpenVMDomain()})?;
        vm.opened=true;
        Ok(vm)
    }
    pub fn identity(&self)->String {format!("uid={} base={:p} size={}",self.uid,self.base,self.size)}
    /// Invalidate software publication before patching; no native execution is
    /// in flight. This does not toggle kernel domain permissions.
    pub fn begin_rewrite(&mut self) {self.published=None;}
    pub fn write(&mut self,offset:usize,words:&[u32])->Result<(),String>{
        if self.published.is_some(){return Err("refuse write without begin_rewrite".into());}
        let end=words.len().checked_mul(4).and_then(|n|n.checked_add(offset)).ok_or("image length overflow")?;
        if words.is_empty() || offset&3!=0 || end>self.size{return Err("unaligned/out-of-range VM write".into());}
        event(&format!("BEGIN write uid={} offset={offset} bytes={}",self.uid,end-offset));
        unsafe{ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(),self.base.add(offset),end-offset);}
        event(&format!("BEGIN readback uid={} offset={offset} bytes={}",self.uid,end-offset));
        // Readback catches data corruption before exposing an entry.
        let readback=unsafe{std::slice::from_raw_parts(self.base.add(offset).cast::<u32>(),words.len())};
        if readback!=words{return Err("VM write/readback mismatch".into());}
        event(&format!("END write/readback uid={} offset={offset}",self.uid));
        Ok(())
    }
    pub fn publish(&mut self,offset:usize,size:usize)->Result<(),String>{
        self.published=None;
        let end=offset.checked_add(size).filter(|end|*end<=self.size).ok_or("invalid sync range")?;
        if size==0 || offset&3!=0 || size&3!=0{return Err("unaligned/empty sync range".into());}
        event(&format!("BEGIN SyncVMDomain uid={} offset={offset} bytes={size}",self.uid));
        result("SyncVMDomain",unsafe{sdk::sceKernelSyncVMDomain(self.uid,self.base.add(offset).cast(),size as u32)})?;
        self.published=Some(offset..end);Ok(())
    }
    pub fn entry(&self,offset:usize)->Result<*const u8,String>{
        if offset&3!=0 || !self.published.as_ref().is_some_and(|range|range.contains(&offset)) {return Err("invalid entry/state".into());}
        Ok(unsafe{self.base.add(offset)})
    }
    fn cleanup(&mut self)->Result<(),String>{
        self.published=None;
        let close=if self.opened {
            self.opened=false;
            event(&format!("BEGIN CloseVMDomain uid={}",self.uid));
            result("CloseVMDomain",unsafe{sdk::sceKernelCloseVMDomain()})
        }else{Ok(())};
        let free=if self.uid>=0 {
            let uid=self.uid;self.uid=-1;
            event(&format!("BEGIN FreeMemBlockForVM uid={uid}"));
            result("FreeMemBlockForVM",unsafe{sceKernelFreeMemBlockForVM(uid)})
        }else{Ok(())};
        match (close,free) {(Ok(()),Ok(()))=>Ok(()),(a,b)=>Err(format!("cleanup close={a:?} free={b:?}"))}
    }
    pub fn release(mut self)->Result<(),String>{self.cleanup()}
}
impl Drop for Vm {
    fn drop(&mut self){if self.uid>=0 {if let Err(e)=self.cleanup(){event(&format!("FAIL cleanup {e}"));}}}
}

// Host tests substitute only kernel calls. The actual wrapper above, pointer
// copies, range checks, publication state, and Drop paths run unchanged.
#[cfg(test)]
#[allow(non_snake_case)]
mod mock {
    use super::c_void;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct State {
        pub fail: Option<&'static str>,
        pub bad_base: u8, // 1=null, 2=misaligned
        pub calls: Vec<&'static str>,
        pub memory: Option<Vec<u32>>,
        pub domain_open: bool,
        pub sync_ranges: Vec<(usize, usize)>,
    }
    pub static STATE: Mutex<State> = Mutex::new(State {
        fail: None, bad_base: 0, calls: Vec::new(), memory: None,
        domain_open: false, sync_ranges: Vec::new(),
    });
    pub static SERIAL: Mutex<()> = Mutex::new(());
    const UID: i32 = 42;
    fn call(state: &mut State, name: &'static str) -> bool {
        state.calls.push(name);
        state.fail == Some(name)
    }
    pub unsafe fn sceKernelAllocMemBlockForVM(_: *const i8, size: u32) -> i32 {
        let mut state = STATE.lock().unwrap();
        if call(&mut state, "alloc") { return -1; }
        assert!(state.memory.is_none());
        state.memory = Some(vec![0; size as usize / 4]);
        UID
    }
    pub unsafe fn sceKernelGetMemBlockBase(uid: i32, base: *mut *mut c_void) -> i32 {
        let mut state = STATE.lock().unwrap();
        assert_eq!(uid, UID);
        if call(&mut state, "base") { return -2; }
        let ptr = state.memory.as_mut().unwrap().as_mut_ptr().cast::<u8>();
        *base = match state.bad_base {
            1 => std::ptr::null_mut(),
            2 => ptr.add(1).cast(),
            _ => ptr.cast(),
        };
        0
    }
    pub unsafe fn sceKernelOpenVMDomain() -> i32 {
        let mut state = STATE.lock().unwrap();
        if call(&mut state, "open") { return -3; }
        assert!(!state.domain_open);
        state.domain_open = true;
        0
    }
    pub unsafe fn sceKernelSyncVMDomain(uid: i32, base: *mut c_void, size: u32) -> i32 {
        let mut state = STATE.lock().unwrap();
        assert_eq!(uid, UID);
        assert!(state.domain_open);
        let memory = state.memory.as_ref().unwrap();
        let offset = (base as usize).checked_sub(memory.as_ptr() as usize).unwrap();
        assert!(offset + size as usize <= memory.len() * 4);
        state.sync_ranges.push((offset, size as usize));
        if call(&mut state, "sync") { -4 } else { 0 }
    }
    pub unsafe fn sceKernelCloseVMDomain() -> i32 {
        let mut state = STATE.lock().unwrap();
        assert!(state.domain_open);
        if call(&mut state, "close") { return -5; }
        state.domain_open = false;
        0
    }
    pub unsafe fn sceKernelFreeMemBlockForVM(uid: i32) -> i32 {
        let mut state = STATE.lock().unwrap();
        assert_eq!(uid, UID);
        assert!(state.memory.is_some(), "double free");
        if call(&mut state, "free") { return -6; }
        state.memory = None;
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reset(fail: Option<&'static str>) {
        *mock::STATE.lock().unwrap() = mock::State { fail, ..Default::default() };
    }
    fn calls() -> Vec<&'static str> { mock::STATE.lock().unwrap().calls.clone() }

    #[test]
    fn allocation_failures_cleanup_only_owned_resources() {
        let _serial = mock::SERIAL.lock().unwrap();
        for (failure, expected) in [
            ("alloc", vec!["alloc"]),
            ("base", vec!["alloc", "base", "free"]),
            ("open", vec!["alloc", "base", "open", "free"]),
        ] {
            reset(Some(failure));
            assert!(Vm::allocate(MIB).is_err());
            assert_eq!(calls(), expected);
            assert!(mock::STATE.lock().unwrap().memory.is_none());
        }
        for bad_base in [1, 2] {
            reset(None);
            mock::STATE.lock().unwrap().bad_base = bad_base;
            assert!(Vm::allocate(MIB).is_err());
            assert_eq!(calls(), ["alloc", "base", "free"]);
        }
    }

    #[test]
    fn invalid_allocation_sizes_never_call_kernel() {
        let _serial = mock::SERIAL.lock().unwrap();
        reset(None);
        for size in [0, 1, MIB - 1, MIB + 4, 17 * MIB, usize::MAX] {
            assert!(Vm::allocate(size).is_err());
        }
        assert!(calls().is_empty());
    }

    #[test]
    fn bounds_publication_and_rewrite_use_actual_memory() {
        let _serial = mock::SERIAL.lock().unwrap();
        reset(None);
        let mut vm = Vm::allocate(MIB).unwrap();
        assert!(vm.identity().contains("uid=42"));
        assert!(vm.entry(0).is_err());
        for (offset, words) in [(0, &[][..]), (1, &[1][..]), (MIB, &[1][..]),
            (MIB - 4, &[1, 2][..]), (usize::MAX, &[1][..])] {
            assert!(vm.write(offset, words).is_err());
        }
        for (offset, size) in [(0, 0), (1, 4), (0, 2), (MIB, 4), (usize::MAX, 4)] {
            assert!(vm.publish(offset, size).is_err());
            assert!(vm.entry(0).is_err());
        }
        assert_eq!(calls(), ["alloc", "base", "open"]);
        let words = [0xe3a0_002a, 0xe12f_ff1e];
        vm.write(MIB - 8, &words).unwrap();
        vm.publish(MIB - 8, 8).unwrap();
        let entry = vm.entry(MIB - 8).unwrap();
        assert_eq!(unsafe { std::slice::from_raw_parts(entry.cast::<u32>(), 2) }, words);
        assert!(vm.entry(MIB - 4).is_ok());
        for offset in [0, MIB - 9, MIB - 7, MIB, usize::MAX] { assert!(vm.entry(offset).is_err()); }
        assert!(vm.write(0, &[1]).is_err());
        vm.begin_rewrite();
        assert!(vm.entry(MIB - 8).is_err());
        vm.write(MIB - 8, &[0xe3a0_0007, 0xe12f_ff1e]).unwrap();
        vm.publish(MIB - 8, 8).unwrap();
        assert_eq!(unsafe { *vm.entry(MIB - 8).unwrap().cast::<u32>() }, 0xe3a0_0007);
        assert_eq!(mock::STATE.lock().unwrap().sync_ranges, [(MIB - 8, 8), (MIB - 8, 8)]);
        vm.release().unwrap();
        assert_eq!(calls(), ["alloc", "base", "open", "sync", "sync", "close", "free"]);
        assert!(mock::STATE.lock().unwrap().memory.is_none());
    }

    #[test]
    fn sync_failure_revokes_old_publication_and_allows_retry() {
        let _serial = mock::SERIAL.lock().unwrap();
        reset(None);
        let mut vm = Vm::allocate(MIB).unwrap();
        vm.write(0, &[0xe12f_ff1e]).unwrap();
        vm.publish(0, 4).unwrap();
        assert!(vm.entry(0).is_ok());
        mock::STATE.lock().unwrap().fail = Some("sync");
        assert!(vm.publish(0, 4).is_err());
        assert!(vm.entry(0).is_err());
        vm.write(0, &[0xe12f_ff1e]).unwrap();
        mock::STATE.lock().unwrap().fail = None;
        vm.publish(0, 4).unwrap();
        assert!(vm.entry(0).is_ok());
        // Even a rejected publication clears previous executable exposure.
        assert!(vm.publish(usize::MAX, 4).is_err());
        assert!(vm.entry(0).is_err());
        drop(vm);
        assert_eq!(calls(), ["alloc", "base", "open", "sync", "sync", "sync", "close", "free"]);
    }

    #[test]
    fn explicit_release_errors_do_not_retry_or_double_free() {
        let _serial = mock::SERIAL.lock().unwrap();
        for failure in ["close", "free"] {
            reset(None);
            let vm = Vm::allocate(MIB).unwrap();
            mock::STATE.lock().unwrap().fail = Some(failure);
            assert!(vm.release().is_err());
            assert_eq!(calls(), ["alloc", "base", "open", "close", "free"]);
            // Failure is reported, not silently treated as successful cleanup:
            // kernel resource survival is possible; Drop must not retry it.
            let state = mock::STATE.lock().unwrap();
            assert_eq!(state.domain_open, failure == "close");
            assert_eq!(state.memory.is_some(), failure == "free");
        }
        reset(None);
    }

    #[test]
    fn drop_and_reallocation_close_and_free_once_each() {
        let _serial = mock::SERIAL.lock().unwrap();
        reset(None);
        for _ in 0..3 { drop(Vm::allocate(MIB).unwrap()); }
        assert_eq!(calls(), ["alloc", "base", "open", "close", "free"].repeat(3));
        let state = mock::STATE.lock().unwrap();
        assert!(!state.domain_open && state.memory.is_none());
    }
}
