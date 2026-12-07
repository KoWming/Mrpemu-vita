/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
mod allocator;

use crate::mem::allocator::VMAllocator;
pub use allocator::{HeapAllocator, VMAllocError};

pub type GuestUSize = u32;

pub type GuestISize = i32;

/// [std::mem::size_of], but returning a [GuestUSize].
pub const fn guest_size_of<T: Sized>() -> GuestUSize {
    assert!(std::mem::size_of::<T>() <= u32::MAX as usize);
    std::mem::size_of::<T>() as u32
}

type VAddr = GuestUSize;

#[repr(transparent)]
pub struct Ptr<T, const MUT: bool>(VAddr, std::marker::PhantomData<T>);

impl<T, const MUT: bool> Clone for Ptr<T, MUT> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T, const MUT: bool> Copy for Ptr<T, MUT> {}

impl<T, const MUT: bool> PartialEq for Ptr<T, MUT> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T, const MUT: bool> Eq for Ptr<T, MUT> {}
impl<T, const MUT: bool> std::hash::Hash for Ptr<T, MUT> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

/// Constant guest pointer type (like Rust's `*const T`).
pub type ConstPtr<T> = Ptr<T, false>;
/// Mutable guest pointer type (like Rust's `*mut T`).
pub type MutPtr<T> = Ptr<T, true>;

#[allow(dead_code)]
/// Constant guest pointer-to-void type (like C's `const void *`)
pub type ConstVoidPtr = ConstPtr<std::ffi::c_void>;
/// Mutable guest pointer-to-void type (like C's `void *`)
pub type MutVoidPtr = MutPtr<std::ffi::c_void>;

impl<T, const MUT: bool> Ptr<T, MUT> {
    pub const fn null() -> Self {
        Ptr(0, std::marker::PhantomData)
    }

    pub fn to_bits(self) -> VAddr {
        self.0
    }
    pub fn from_bits(bits: VAddr) -> Self {
        Ptr(bits, std::marker::PhantomData)
    }

    pub fn cast<U>(self) -> Ptr<U, MUT> {
        Ptr::<U, MUT>::from_bits(self.to_bits())
    }

    pub fn cast_void(self) -> Ptr<std::ffi::c_void, MUT> {
        self.cast()
    }

    pub fn is_null(self) -> bool {
        self.to_bits() == 0
    }
}

impl<T> ConstPtr<T> {
    pub fn cast_mut(self) -> MutPtr<T> {
        Ptr::from_bits(self.to_bits())
    }
}

impl<T> MutPtr<T> {
    pub fn cast_const(self) -> ConstPtr<T> {
        Ptr::from_bits(self.to_bits())
    }
}

impl<T, const MUT: bool> Default for Ptr<T, MUT> {
    fn default() -> Self {
        Self::null()
    }
}

impl<T, const MUT: bool> std::fmt::Debug for Ptr<T, MUT> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#x}", self.to_bits())
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub struct GuestVar<T> {
    ptr: MutPtr<T>,
}

impl<T> Clone for GuestVar<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for GuestVar<T> {}

impl<T> Default for GuestVar<T> {
    fn default() -> Self {
        Self {
            ptr: MutPtr::null(),
        }
    }
}

impl<T> GuestVar<T> {
    pub fn new(mem: &mut Memory, value: T) -> Self
    where
        T: SafeWrite,
    {
        Self {
            ptr: mem.alloc_and_write(value),
        }
    }

    pub fn ptr(&self) -> MutPtr<T> {
        self.ptr
    }

    pub fn to_bits(&self) -> GuestUSize {
        self.ptr().to_bits()
    }

    pub fn get(&self, mem: &Memory) -> T
    where
        T: SafeRead,
    {
        mem.read(self.ptr)
    }

    pub fn set(&self, mem: &mut Memory, value: T)
    where
        T: SafeWrite,
    {
        mem.write(self.ptr, value);
    }

    pub fn update(&self, mem: &mut Memory, update: impl FnOnce(T) -> T) -> T
    where
        T: Copy + SafeRead + SafeWrite,
    {
        let old = self.get(mem);
        self.set(mem, update(old));
        old
    }
}

// C-like pointer arithmetic
impl<T, const MUT: bool> std::ops::Add<GuestUSize> for Ptr<T, MUT> {
    type Output = Self;

    fn add(self, other: GuestUSize) -> Self {
        let size: GuestUSize = std::mem::size_of::<T>().try_into().unwrap();
        Self::from_bits(
            self.to_bits()
                .checked_add(other.checked_mul(size).unwrap())
                .unwrap(),
        )
    }
}

impl<T, const MUT: bool> std::ops::Sub<GuestUSize> for Ptr<T, MUT> {
    type Output = Self;
    fn sub(self, other: GuestUSize) -> Self {
        let size: GuestUSize = std::mem::size_of::<T>().try_into().unwrap();
        Self::from_bits(
            self.to_bits()
                .checked_sub(other.checked_mul(size).unwrap())
                .unwrap(),
        )
    }
}

impl<T, const MUT: bool> std::ops::AddAssign<GuestUSize> for Ptr<T, MUT> {
    fn add_assign(&mut self, rhs: GuestUSize) {
        *self = *self + rhs;
    }
}

pub unsafe trait SafeRead: Sized {}
unsafe impl SafeRead for i8 {}
unsafe impl SafeRead for u8 {}
unsafe impl SafeRead for i16 {}
unsafe impl SafeRead for u16 {}
unsafe impl SafeRead for i32 {}
unsafe impl SafeRead for u32 {}
unsafe impl SafeRead for i64 {}
unsafe impl SafeRead for u64 {}
unsafe impl SafeRead for f32 {}
unsafe impl SafeRead for f64 {}
unsafe impl<T, const MUT: bool> SafeRead for Ptr<T, MUT> {}

pub trait SafeWrite: Sized {}
impl<T: SafeRead> SafeWrite for T {}

pub const LINEAR_MEMORY_SIZE: GuestUSize = 24 * 1024 * 1024;
/// Size of the trailing 1-byte-per-32B-line JIT code flag table (768 KiB = 192 pages,
/// matching `CodeCoverageBitmap` L2 granularity so `.text`/`.data`/heap co-page writes
/// never false-trigger JIT SMC or `code_epoch` invalidation).
pub const CODE_LINE_FLAGS_BYTES: usize = (LINEAR_MEMORY_SIZE / CODE_LINE_SIZE) as usize;
/// Number of non-zero SMC buckets encoded directly into `code_line_flags` (`1..=128`).
pub const SMC_BUCKET_COUNT: usize = 128;

#[inline(always)]
pub const fn smc_bucket_for_line(line: usize) -> u8 {
    ((line & (SMC_BUCKET_COUNT - 1)) + 1) as u8
}

#[repr(C)]
struct LinearMemoryBlock {
    ram: [u8; LINEAR_MEMORY_SIZE as usize],
    /// Byte `l` is 1 iff guest 32-byte line `l` (`[l*32 .. l*32+32)`) currently holds
    /// compiled JIT code. Placed immediately after guest RAM at `[mem_base + LINEAR_MEMORY_SIZE + line]`
    /// so JIT-compiled native stores perform a fast 32-byte-granularity SMC check.
    code_line_flags: [u8; CODE_LINE_FLAGS_BYTES],
}
type Bytes = LinearMemoryBlock;

/// A guest-memory block parked by a finished session for the next one to reuse.
///
/// Starting a second game in the same process used to ask the host heap for a
/// brand new 24 MiB zeroed block. By then the UI had already fragmented the
/// (96-128 MiB) newlib heap, so a late large `alloc_zeroed` could fail outright
/// and abort guest startup. Keeping the exact block makes session restarts
/// allocation-free and, more importantly, keeps the 24 MiB reservation at a
/// fixed address for the whole process lifetime.
struct ParkedBlock(*mut Bytes);
// The pointer is a plain allocation: only the single `Memory` that currently
// owns it dereferences it, and the mutex below serialises the hand-off.
unsafe impl Send for ParkedBlock {}

static PARKED: std::sync::Mutex<Option<ParkedBlock>> = std::sync::Mutex::new(None);

pub const PAGE_SIZE: GuestUSize = 4096;
const CODE_PAGE_COUNT: usize = (LINEAR_MEMORY_SIZE / PAGE_SIZE) as usize;
const CODE_PAGE_WORDS: usize = CODE_PAGE_COUNT.div_ceil(64);
const CODE_LINE_SHIFT: u32 = 5; // 32 bytes per bit (separates adjacent 8B-aligned MrHeap chunks)
const CODE_LINE_SIZE: GuestUSize = 1 << CODE_LINE_SHIFT;
const CODE_LINE_COUNT: usize = (LINEAR_MEMORY_SIZE / CODE_LINE_SIZE) as usize;
const CODE_LINE_WORDS: usize = CODE_LINE_COUNT.div_ceil(64);

const _: () = {
    assert!(LINEAR_MEMORY_SIZE % PAGE_SIZE == 0);
    assert!(PAGE_SIZE / CODE_LINE_SIZE == 128);
    assert!(CODE_LINE_WORDS == CODE_PAGE_COUNT * 2);
};

#[inline(always)]
fn bitmap_any_in_range(words: &[u64], start_bit: usize, end_bit_incl: usize) -> bool {
    let sw = start_bit >> 6;
    let ew = end_bit_incl >> 6;
    let sm = !0u64 << (start_bit & 63);
    let em = !0u64 >> (63 - (end_bit_incl & 63));
    if sw == ew {
        return (words[sw] & sm & em) != 0;
    }
    if (words[sw] & sm) != 0 {
        return true;
    }
    let mut w = sw + 1;
    while w < ew {
        if words[w] != 0 {
            return true;
        }
        w += 1;
    }
    (words[ew] & em) != 0
}

#[inline(always)]
fn bitmap_set_range(words: &mut [u64], start_bit: usize, end_bit_incl: usize) {
    let sw = start_bit >> 6;
    let ew = end_bit_incl >> 6;
    let sm = !0u64 << (start_bit & 63);
    let em = !0u64 >> (63 - (end_bit_incl & 63));
    if sw == ew {
        words[sw] |= sm & em;
        return;
    }
    words[sw] |= sm;
    let mut w = sw + 1;
    while w < ew {
        words[w] = !0u64;
        w += 1;
    }
    words[ew] |= em;
}

/// Two-level guest code coverage bitmap:
/// - L1 (`l1_pages`, 768 B inline): 4 KiB page summary, L1-cache-resident so normal data writes
///   exit in one load without polluting L2 cache.
/// - L2 (`l2_lines`, 96 KiB lazy heap box): 32-byte line bitmap so data sharing a 4 KiB page
///   with a non-page-aligned `.ext` module never false-triggers JIT invalidation or `code_epoch`.
pub(crate) struct CodeCoverageBitmap {
    l1_pages: [u64; CODE_PAGE_WORDS],
    l2_lines: Option<Box<[u64]>>,
}

impl CodeCoverageBitmap {
    pub(crate) const fn new() -> Self {
        Self {
            l1_pages: [0u64; CODE_PAGE_WORDS],
            l2_lines: None,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.l1_pages.fill(0);
        if let Some(lines) = self.l2_lines.as_deref_mut() {
            lines.fill(0);
        }
    }

    #[inline(always)]
    pub(crate) fn has_code_in_range(&self, addr: u32, len: u32) -> bool {
        if len == 0 || addr >= LINEAR_MEMORY_SIZE {
            return false;
        }
        let Some(lines) = self.l2_lines.as_deref() else {
            return false;
        };
        let end_incl = addr.saturating_add(len - 1).min(LINEAR_MEMORY_SIZE - 1);
        let start_page = (addr >> 12) as usize;
        let end_page = (end_incl >> 12) as usize;
        if start_page == end_page {
            if (self.l1_pages[start_page >> 6] & (1u64 << (start_page & 63))) == 0 {
                return false;
            }
            let start_line = (addr >> CODE_LINE_SHIFT) as usize;
            let end_line = (end_incl >> CODE_LINE_SHIFT) as usize;
            return bitmap_any_in_range(lines, start_line, end_line);
        }
        if !bitmap_any_in_range(&self.l1_pages, start_page, end_page) {
            return false;
        }
        let start_line = (addr >> CODE_LINE_SHIFT) as usize;
        let end_line = (end_incl >> CODE_LINE_SHIFT) as usize;
        bitmap_any_in_range(lines, start_line, end_line)
    }

    #[inline]
    pub(crate) fn mark_range(&mut self, addr: u32, len: u32) {
        if len == 0 || addr >= LINEAR_MEMORY_SIZE {
            return;
        }
        let end_incl = addr.saturating_add(len - 1).min(LINEAR_MEMORY_SIZE - 1);
        let start_page = (addr >> 12) as usize;
        let end_page = (end_incl >> 12) as usize;
        bitmap_set_range(&mut self.l1_pages, start_page, end_page);
        let lines = self
            .l2_lines
            .get_or_insert_with(|| vec![0u64; CODE_LINE_WORDS].into_boxed_slice());
        let start_line = (addr >> CODE_LINE_SHIFT) as usize;
        let end_line = (end_incl >> CODE_LINE_SHIFT) as usize;
        bitmap_set_range(lines, start_line, end_line);
    }

    pub(crate) fn clear_pages_range(&mut self, first_page: usize, last_page: usize) {
        if first_page >= CODE_PAGE_COUNT || first_page > last_page {
            return;
        }
        let last = last_page.min(CODE_PAGE_COUNT - 1);
        for p in first_page..=last {
            self.l1_pages[p >> 6] &= !(1u64 << (p & 63));
        }
        if let Some(lines) = self.l2_lines.as_deref_mut() {
            for p in first_page..=last {
                lines[p * 2] = 0;
                lines[p * 2 + 1] = 0;
            }
        }
    }

    pub(crate) fn clear_line(&mut self, line: usize) {
        if line >= CODE_LINE_COUNT {
            return;
        }
        if let Some(lines) = self.l2_lines.as_deref_mut() {
            lines[line >> 6] &= !(1u64 << (line & 63));
            let page = line >> 7;
            if lines[page * 2] == 0 && lines[page * 2 + 1] == 0 {
                self.l1_pages[page >> 6] &= !(1u64 << (page & 63));
            }
        }
    }
}

pub struct Memory {
    bytes: *mut Bytes,
    park_on_drop: bool,
    heap_allocator: Option<HeapAllocator>,
    vm_allocator: VMAllocator,
    /// Two-level (4 KiB L1 + 32 B L2) bitmap tracking guest ranges with compiled JIT code.
    code_coverage: CodeCoverageBitmap,
    /// Monotonic non-zero epoch bumped whenever any write touches a marked 32-byte code line.
    code_epoch: u32,
}

impl Drop for Memory {
    fn drop(&mut self) {
        // Park exactly one block so the next session reuses it. Transient instances
        // (e.g. JIT self-check) or concurrently live second `Memory` instances free directly.
        let bytes = self.bytes;
        let mut parked = false;
        if self.park_on_drop {
            let mut slot = match PARKED.lock() {
                Ok(slot) => slot,
                Err(poisoned) => poisoned.into_inner(),
            };
            if slot.is_none() {
                *slot = Some(ParkedBlock(bytes));
                parked = true;
            }
            drop(slot);
        }
        if !parked {
            let layout = std::alloc::Layout::new::<Bytes>();
            unsafe {
                std::alloc::dealloc(bytes as *mut _, layout);
            }
        }
    }
}

impl Memory {
    pub const NULL_PAGE_SIZE: VAddr = 0x1000;
    pub const STACK_SIZE: GuestUSize = 1024 * 1024;
    pub const STACK_HIGH_END: VAddr = LINEAR_MEMORY_SIZE;
    pub const STACK_LOW_END: VAddr = Self::STACK_HIGH_END - Self::STACK_SIZE;

    /// Reuses the block parked by the previous session, else allocates one.
    ///
    /// Reuse wipes the whole block first: a fresh guest must not observe the
    /// previous game's linear memory.
    fn take_or_allocate() -> *mut Bytes {
        let layout = std::alloc::Layout::new::<Bytes>();
        let mut slot = match PARKED.lock() {
            Ok(slot) => slot,
            Err(poisoned) => poisoned.into_inner(),
        };
        let parked = slot.take();
        drop(slot);
        if let Some(ParkedBlock(ptr)) = parked {
            unsafe {
                std::ptr::write_bytes(ptr, 0, 1);
            }
            return ptr;
        }
        let bytes = unsafe { std::alloc::alloc_zeroed(layout) as *mut Bytes };
        if !bytes.is_null() {
            return bytes;
        }
        log!(
            "fatal: could not allocate {} MiB of guest linear memory; retrying once",
            LINEAR_MEMORY_SIZE / (1024 * 1024)
        );
        // A single retry keeps transient fragmentation from aborting the app.
        let retry = unsafe { std::alloc::alloc_zeroed(layout) as *mut Bytes };
        // Never construct a reference from a failed host allocation. The hosted
        // unwind boundary reports this as startup failure on supported builds.
        assert!(!retry.is_null(), "Could not allocate guest linear memory");
        retry
    }

    pub fn new() -> Memory {
        let bytes = Self::take_or_allocate();
        let vm_allocator = VMAllocator::new(0, Self::STACK_LOW_END);
        Memory {
            bytes,
            park_on_drop: true,
            vm_allocator,
            heap_allocator: None,
            code_coverage: CodeCoverageBitmap::new(),
            code_epoch: 1,
        }
    }

    /// Fallible standalone guest memory buffer that frees directly on drop instead
    /// of parking a second 24 MiB block in `PARKED` (used as fallback by JIT self-check).
    #[allow(dead_code)]
    pub(crate) fn try_new_transient() -> Option<Memory> {
        let layout = std::alloc::Layout::new::<Bytes>();
        let bytes = unsafe { std::alloc::alloc_zeroed(layout) as *mut Bytes };
        if bytes.is_null() {
            return None;
        }
        let vm_allocator = VMAllocator::new(0, Self::STACK_LOW_END);
        Some(Memory {
            bytes,
            park_on_drop: false,
            vm_allocator,
            heap_allocator: None,
            code_coverage: CodeCoverageBitmap::new(),
            code_epoch: 1,
        })
    }

    #[inline(always)]
    fn code_line_flags_mut(&mut self) -> &mut [u8; CODE_LINE_FLAGS_BYTES] {
        unsafe { &mut *std::ptr::addr_of_mut!((*self.bytes).code_line_flags) }
    }

    #[allow(dead_code)]
    pub(crate) fn reset_code_tracking(&mut self) {
        self.code_coverage.clear();
        self.code_line_flags_mut().fill(0);
        self.code_epoch = 1;
    }

    /// Returns `true` if any 32-byte line intersecting `[addr, addr + len)` holds compiled JIT code.
    #[inline(always)]
    pub fn has_code_in_range(&self, addr: u32, len: u32) -> bool {
        self.code_coverage.has_code_in_range(addr, len)
    }

    #[inline(always)]
    pub fn code_epoch(&self) -> u32 {
        self.code_epoch
    }

    #[inline(always)]
    pub fn bump_code_epoch(&mut self) {
        self.code_epoch = self.code_epoch.wrapping_add(1);
        if self.code_epoch == 0 {
            self.code_epoch = 1;
        }
    }

    /// Mark every 32-byte line intersecting `[addr, addr + len)` as containing JIT code,
    /// storing its non-zero bucket id (`1..=SMC_BUCKET_COUNT`) for O(1) SMC lookup.
    #[inline]
    pub fn mark_code_range(&mut self, addr: u32, len: u32) {
        self.code_coverage.mark_range(addr, len);
        if len > 0 && addr < LINEAR_MEMORY_SIZE {
            let end_incl = addr.saturating_add(len - 1).min(LINEAR_MEMORY_SIZE - 1);
            let first_line = (addr >> CODE_LINE_SHIFT) as usize;
            let last_line = (end_incl >> CODE_LINE_SHIFT) as usize;
            let flags = self.code_line_flags_mut();
            for line in first_line..=last_line {
                flags[line] = smc_bucket_for_line(line);
            }
        }
    }

    /// Clear all code-page marks (e.g. when the JIT cache is flushed) and advance epoch.
    #[allow(dead_code)]
    pub fn clear_code_pages(&mut self) {
        self.code_coverage.clear();
        self.code_line_flags_mut().fill(0);
        self.bump_code_epoch();
    }

    /// Clear code coverage marks on 4 KiB pages `[first_page..=last_page]` before re-marking
    /// surviving JIT blocks on those pages (used after unloading/evicting `.ext` blocks).
    pub(crate) fn clear_code_coverage_pages(&mut self, first_page: usize, last_page: usize) {
        self.code_coverage.clear_pages_range(first_page, last_page);
        if first_page < CODE_PAGE_COUNT && first_page <= last_page {
            let last = last_page.min(CODE_PAGE_COUNT - 1);
            let lines_per_page = (PAGE_SIZE / CODE_LINE_SIZE) as usize;
            let first_line = first_page * lines_per_page;
            let end_line = (last + 1) * lines_per_page;
            self.code_line_flags_mut()[first_line..end_line].fill(0);
        }
    }

    pub(crate) fn clear_code_line(&mut self, line: usize) {
        if line < CODE_LINE_FLAGS_BYTES {
            self.code_coverage.clear_line(line);
            self.code_line_flags_mut()[line] = 0;
        }
    }

    /// Record a guest-memory write to `[addr, addr + len)`. Only advances `code_epoch`
    /// if the range intersects at least one 32-byte line holding compiled JIT code.
    #[inline(always)]
    pub fn note_write(&mut self, addr: u32, len: u32) {
        if self.code_coverage.has_code_in_range(addr, len) {
            self.bump_code_epoch();
        }
    }

    pub fn create_heap(&mut self, size: GuestUSize) -> HeapAllocator {
        HeapAllocator::new(&mut self.vm_allocator, size)
    }

    pub fn destroy_heap(&mut self, heap: HeapAllocator) {
        for chunk in heap.into_vm_chunks() {
            self.vm_free(Ptr::from_bits(chunk.base), chunk.size.get());
        }
    }

    fn bytes_mut(&mut self) -> &mut [u8; LINEAR_MEMORY_SIZE as usize] {
        unsafe { &mut (*self.bytes).ram }
    }

    #[inline(always)]
    pub fn as_ptr(&self) -> *const u8 {
        self.bytes as *const u8
    }

    /// Raw mutable pointer for internal data-only writers (framebuffer blits / JIT mem_base)
    /// that either never modify executable code or report writes via `note_write`.
    #[inline(always)]
    pub(crate) fn raw_data_ptr_mut(&mut self) -> *mut u8 {
        self.bytes as *mut u8
    }

    #[inline(always)]
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        // Conservative invalidation: external raw pointer writes bypass `note_write`.
        self.bump_code_epoch();
        self.bytes as *mut u8
    }

    #[cold]
    pub(crate) fn bounds_check_fail(at: u32, size: u32) -> ! {
        panic!(
            "Guest memory access out of bounds at {:#x} ({:#x} bytes)",
            at, size
        )
    }

    #[inline(always)]
    pub fn bytes_at<const MUT: bool>(&self, ptr: Ptr<u8, MUT>, count: GuestUSize) -> &[u8] {
        let addr = ptr.to_bits();
        if addr.checked_add(count).is_some_and(|end| end <= LINEAR_MEMORY_SIZE) {
            unsafe { std::slice::from_raw_parts(self.as_ptr().add(addr as usize), count as usize) }
        } else {
            Self::bounds_check_fail(addr, count)
        }
    }
    #[inline(always)]
    pub fn bytes_at_mut(&mut self, ptr: MutPtr<u8>, count: GuestUSize) -> &mut [u8] {
        let addr = ptr.to_bits();
        if addr.checked_add(count).is_some_and(|end| end <= LINEAR_MEMORY_SIZE) {
            self.note_write(addr, count);
            unsafe { std::slice::from_raw_parts_mut(self.raw_data_ptr_mut().add(addr as usize), count as usize) }
        } else {
            Self::bounds_check_fail(addr, count)
        }
    }

    pub fn alloc(&mut self, size: GuestUSize) -> MutVoidPtr {
        self.alloc_in_heap(None, size)
    }

    /// Try to allocate `size` bytes in `heap`, returning `None` on OOM instead of aborting.
    pub fn try_alloc_in_heap(
        &mut self,
        heap: Option<&mut HeapAllocator>,
        size: GuestUSize,
    ) -> Option<MutVoidPtr> {
        let (vm, heap) = self.allocators_mut(heap);
        let alloc = heap.alloc(vm, size)?;
        let ptr = Ptr::from_bits(alloc.base);
        log_dbg!("Allocated {:?} ({:#x} bytes)", ptr, size);
        Some(ptr)
    }

    /// Allocate `size` bytes in `heap`.
    pub fn alloc_in_heap(
        &mut self,
        heap: Option<&mut HeapAllocator>,
        size: GuestUSize,
    ) -> MutVoidPtr {
        match self.try_alloc_in_heap(heap, size) {
            Some(ptr) => ptr,
            None => {
                panic!("Could not find large enough chunk to allocate {size:#x} bytes")
            }
        }
    }

    /// Get size of allocation at `ptr` in the default heap.
    pub fn malloc_size(&mut self, ptr: ConstVoidPtr) -> GuestUSize {
        self.malloc_size_in_heap(None, ptr)
    }

    /// Get size of allocation at `ptr` in `heap`.
    pub fn malloc_size_in_heap(
        &mut self,
        heap: Option<&mut HeapAllocator>,
        ptr: ConstVoidPtr,
    ) -> GuestUSize {
        let (_, heap) = self.allocators_mut(heap);
        heap.find_allocated_size(ptr.to_bits())
    }

    /// Resize allocation at `old_ptr` to `size` bytes in the default heap.
    pub fn realloc(&mut self, old_ptr: MutVoidPtr, size: GuestUSize) -> MutVoidPtr {
        self.realloc_in_heap(None, old_ptr, size)
    }

    /// Resize allocation at `old_ptr` to `size` bytes in `heap`.
    pub fn realloc_in_heap(
        &mut self,
        mut heap: Option<&mut HeapAllocator>,
        old_ptr: MutVoidPtr,
        size: GuestUSize,
    ) -> MutVoidPtr {
        if old_ptr.is_null() {
            return self.try_alloc_in_heap(heap, size).unwrap_or_else(MutVoidPtr::null);
        }
        let old_size = {
            let (_, h) = self.allocators_mut(heap.as_deref_mut());
            match h.try_find_allocated_size(old_ptr.to_bits()) {
                Some(s) => s,
                None => {
                    log!("realloc_in_heap: unknown allocation {:#x}", old_ptr.to_bits());
                    return MutVoidPtr::null();
                }
            }
        };
        if old_size >= size {
            return old_ptr;
        }
        let Some(new_ptr) = self.try_alloc_in_heap(heap.as_deref_mut(), size) else {
            log!("realloc_in_heap: OOM allocating {size:#x} bytes");
            return MutVoidPtr::null();
        };
        self.memmove(new_ptr, old_ptr.cast_const(), old_size);
        self.free_in_heap(heap, old_ptr);
        new_ptr
    }

    /// Allocate `size` bytes using the virtual memory allocator.
    /// All allocations are page aligned, page sized and zeroed.
    pub fn vm_alloc(
        &mut self,
        address: Option<VAddr>,
        size: GuestUSize,
    ) -> Result<MutVoidPtr, VMAllocError> {
        let allocation = self.vm_allocator.allocate(address, size)?;

        let ptr = Ptr::from_bits(allocation.base);

        // VM allocations are always 0 initialized.
        // TODO: Can this be done with vm_advise/equivalents
        self.bytes_at_mut(ptr.cast(), allocation.size.get()).fill(0);

        Ok(ptr)
    }

    /// Free allocations made with non vm prefixed `alloc` methods on
    /// this type in the default heap.
    pub fn free(&mut self, ptr: MutVoidPtr) {
        self.free_in_heap(None, ptr);
    }

    /// Free an allocation made with one of the `alloc` methods in `heap`.
    pub fn free_in_heap(&mut self, heap: Option<&mut HeapAllocator>, ptr: MutVoidPtr) {
        let (vm, heap) = self.allocators_mut(heap);
        let size = heap.free(vm, ptr.to_bits());

        if size > HeapAllocator::HEAP_ALLOCATION_THRESHOLD {
            // VM allocations are always 0 initialized.
            // TODO: Can this be done with vm_advise/equivalents
            self.bytes_at_mut(ptr.cast(), size).fill(0);
        }

        log_dbg!("Freed {:?} ({:#x} bytes)", ptr, size);
    }

    /// Free an allocation made with `vm_alloc` or `reserve`. All allocations
    /// within the provided range are freed.
    pub fn vm_free(&mut self, ptr: MutVoidPtr, size: GuestUSize) {
        let freed = self.vm_allocator.deallocate(ptr.to_bits(), size);
        // VM allocations are always 0 initialized.
        // TODO: Can this be done with vm_advise/equivalents
        self.bytes_at_mut(Ptr::from_bits(freed.base), freed.size.get())
            .fill(0);
    }

    pub fn calloc(&mut self, size: GuestUSize) -> MutVoidPtr {
        let ptr = self.alloc(size);
        self.bytes_at_mut(ptr.cast(), size).fill(0);
        ptr
    }

    #[inline(always)]
    pub fn read<T, const MUT: bool>(&self, ptr: Ptr<T, MUT>) -> T
    where
        T: SafeRead,
    {
        let size = std::mem::size_of::<T>() as u32;
        let addr = ptr.to_bits();
        if addr.checked_add(size).is_some_and(|end| end <= LINEAR_MEMORY_SIZE) {
            unsafe {
                (self.as_ptr().add(addr as usize) as *const T).read_unaligned()
            }
        } else {
            Self::bounds_check_fail(addr, size)
        }
    }

    #[inline(always)]
    pub fn write<T>(&mut self, ptr: MutPtr<T>, value: T)
    where
        T: SafeWrite,
    {
        let size = std::mem::size_of::<T>() as u32;
        assert!(size > 0);
        let addr = ptr.to_bits();
        if addr.checked_add(size).is_some_and(|end| end <= LINEAR_MEMORY_SIZE) {
            self.note_write(addr, size);
            unsafe {
                (self.raw_data_ptr_mut().add(addr as usize) as *mut T).write_unaligned(value)
            }
        } else {
            Self::bounds_check_fail(addr, size)
        }
    }

    /// C-style `memmove`.
    pub fn memmove(&mut self, dest: MutVoidPtr, src: ConstVoidPtr, size: GuestUSize) {
        let src_u32 = src.to_bits();
        let dest_u32 = dest.to_bits();
        let src_idx = src_u32 as usize;
        let dest_idx = dest_u32 as usize;
        let len = size as usize;
        self.note_write(dest_u32, size);
        self.bytes_mut()
            .copy_within(src_idx..src_idx.checked_add(len).unwrap(), dest_idx)
    }

    pub fn alloc_and_write<T>(&mut self, value: T) -> MutPtr<T>
    where
        T: SafeWrite,
    {
        let size = std::mem::size_of::<T>().try_into().unwrap();
        let ptr = self.alloc(size).cast();
        self.write(ptr, value);
        ptr
    }

    pub fn alloc_and_write_cstr(&mut self, str_bytes: &[u8]) -> MutPtr<u8> {
        let len = str_bytes.len().try_into().unwrap();
        let ptr = self.alloc(len + 1).cast();
        self.bytes_at_mut(ptr, len).copy_from_slice(str_bytes);
        self.write(ptr + len, b'\0');
        ptr
    }

    /// Get a C string (null terminated) as a slice.
    pub fn cstr_at<const MUT: bool>(&self, ptr: Ptr<u8, MUT>) -> &[u8] {
        let mut len = 0;
        while self.read(ptr + len) != b'\0' {
            len += 1;
        }
        self.bytes_at(ptr, len)
    }

    /// Get a C string (null-terminated) as a string slice, if it is valid
    /// UTF-8, otherwise returning a byte slice. The null terminator is not
    /// included in the slice.
    pub fn cstr_at_utf8<const MUT: bool>(&self, ptr: Ptr<u8, MUT>) -> Result<&str, &[u8]> {
        let bytes = self.cstr_at(ptr);
        std::str::from_utf8(bytes).map_err(|_| bytes)
    }

    pub fn wstr_len_bytes_at<const MUT: bool>(&self, ptr: Ptr<u8, MUT>) -> GuestUSize {
        let mut len = 0;
        while ((u16::from(self.read::<u8, MUT>(ptr + len)) << 8)
            | u16::from(self.read::<u8, MUT>(ptr + len + 1)))
            != 0
        {
            len += 2;
        }
        len
    }

    pub fn reserve(&mut self, base: VAddr, size: GuestUSize) {
        self.vm_allocator.allocate(Some(base), size).unwrap();
    }

    /// Returns a mutable references to the vm allocator and either the
    /// provided heap or the default heap if no heap is provided.
    fn allocators_mut<'a>(
        &'a mut self,
        heap: Option<&'a mut HeapAllocator>,
    ) -> (&'a mut VMAllocator, &'a mut HeapAllocator) {
        let vm = &mut self.vm_allocator;
        let heap = heap.unwrap_or_else(|| {
            self.heap_allocator
                .get_or_insert_with(|| HeapAllocator::new(vm, HeapAllocator::HEAP_CHUNK_SIZE))
        });

        (vm, heap)
    }
}
