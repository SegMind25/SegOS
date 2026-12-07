//! Kernel heap: `Box`, `Vec`, `String` and friends.
//!
//! Requests up to 4 KiB come from size classes: one list of free objects
//! per class, refilled 64 KiB at a time, so they cost no search however
//! fragmented the heap is. Larger ones use a first-fit allocator over a
//! list of free blocks kept in address order, so neighbours merge back
//! together on free. The heap lives in a fixed virtual window, starts at
//! 4 MiB and grows by mapping more pages when an allocation does not fit.

use crate::sync::SpinLock;
use core::alloc::{GlobalAlloc, Layout};
use core::ptr::null_mut;

pub const HEAP_START: u64 = 0xffff_c000_0000_0000;
const HEAP_MAX: u64 = 1 << 30; // 1 GiB window
const INITIAL: u64 = 4 << 20;
const GROW_STEP: u64 = 4 << 20;
/// Every block is a multiple of this, so a free block can hold its header.
const UNIT: usize = 16;

/// Object sizes of the classes. An object's address is a multiple of the
/// largest power of two dividing its size, as chunks are page-aligned.
const CLASSES: [usize; 28] = [
    16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024,
    1280, 1536, 1792, 2048, 2560, 3072, 3584, 4096,
];
/// How much a class takes from the block list when it runs out.
const CHUNK: usize = 64 << 10;

/// Header written into each free block.
struct FreeBlock {
    size: usize,
    next: *mut FreeBlock,
}

struct Heap {
    /// Free blocks sorted by address.
    head: *mut FreeBlock,
    /// Free objects of each class (their `next` is used, not `size`).
    class: [*mut FreeBlock; CLASSES.len()],
    /// Bytes of the window that are mapped.
    size: usize,
    used: usize,
}

unsafe impl Send for Heap {}

impl Heap {
    const fn empty() -> Self {
        Self {
            head: null_mut(),
            class: [null_mut(); CLASSES.len()],
            size: 0,
            used: 0,
        }
    }

    fn block_size(layout: Layout) -> usize {
        layout.size().max(1).next_multiple_of(UNIT)
    }

    /// The class serving `layout`, if one fits it with its alignment.
    fn class_of(layout: Layout) -> Option<usize> {
        let size = layout.size().max(1);
        CLASSES
            .iter()
            .position(|&c| c >= size && c % layout.align() == 0)
    }

    /// Bytes `layout` takes from the heap (what `used` counts).
    fn taken(layout: Layout) -> usize {
        Self::class_of(layout).map_or_else(|| Self::block_size(layout), |i| CLASSES[i])
    }

    fn alloc_class(&mut self, i: usize) -> *mut u8 {
        let mut obj = self.class[i];
        if obj.is_null() {
            let chunk = self.alloc_block(CHUNK, super::PAGE_SIZE as usize);
            if chunk.is_null() {
                return null_mut();
            }
            // Thread the chunk's objects into the list, lowest first.
            let n = CHUNK / CLASSES[i];
            for k in (0..n).rev() {
                let o = (chunk as usize + k * CLASSES[i]) as *mut FreeBlock;
                unsafe { (*o).next = self.class[i] };
                self.class[i] = o;
            }
            obj = self.class[i];
        }
        self.class[i] = unsafe { (*obj).next };
        self.used += CLASSES[i];
        obj as *mut u8
    }

    /// Adds `[addr, addr + size)` to the free list, merging with neighbours.
    unsafe fn free_range(&mut self, addr: usize, size: usize) {
        unsafe {
            let mut prev: *mut FreeBlock = null_mut();
            let mut cur = self.head;
            while !cur.is_null() && (cur as usize) < addr {
                prev = cur;
                cur = (*cur).next;
            }
            let block = addr as *mut FreeBlock;
            block.write(FreeBlock { size, next: cur });
            if !cur.is_null() && addr + size == cur as usize {
                (*block).size += (*cur).size;
                (*block).next = (*cur).next;
            }
            if prev.is_null() {
                self.head = block;
            } else if prev as usize + (*prev).size == addr {
                (*prev).size += (*block).size;
                (*prev).next = (*block).next;
            } else {
                (*prev).next = block;
            }
        }
    }

    fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if let Some(i) = Self::class_of(layout) {
            return self.alloc_class(i);
        }
        let size = Self::block_size(layout);
        let p = self.alloc_block(size, layout.align().max(UNIT));
        if !p.is_null() {
            self.used += size;
        }
        p
    }

    fn free(&mut self, ptr: *mut u8, layout: Layout) {
        self.used -= Self::taken(layout);
        match Self::class_of(layout) {
            Some(i) => {
                let o = ptr as *mut FreeBlock;
                unsafe { (*o).next = self.class[i] };
                self.class[i] = o;
            }
            None => unsafe { self.free_range(ptr as usize, Self::block_size(layout)) },
        }
    }

    /// First fit of `size` bytes at `align` from the block list.
    fn alloc_block(&mut self, size: usize, align: usize) -> *mut u8 {
        unsafe {
            let mut prev: *mut FreeBlock = null_mut();
            let mut cur = self.head;
            while !cur.is_null() {
                let start = cur as usize;
                let end = start + (*cur).size;
                let aligned = start.next_multiple_of(align);
                if aligned + size <= end {
                    let next = (*cur).next;
                    // Unlink, then give back what is left on either side.
                    if prev.is_null() {
                        self.head = next;
                    } else {
                        (*prev).next = next;
                    }
                    if aligned > start {
                        self.free_range(start, aligned - start);
                    }
                    if aligned + size < end {
                        self.free_range(aligned + size, end - (aligned + size));
                    }
                    return aligned as *mut u8;
                }
                prev = cur;
                cur = (*cur).next;
            }
        }
        null_mut()
    }

    /// Maps `bytes` more of the window and frees them into the list.
    fn grow(&mut self, bytes: u64) -> bool {
        let bytes = bytes.next_multiple_of(super::PAGE_SIZE);
        let start = HEAP_START + self.size as u64;
        if self.size as u64 + bytes > HEAP_MAX
            || super::paging::map_new(start, bytes / super::PAGE_SIZE).is_err()
        {
            return false;
        }
        self.size += bytes as usize;
        unsafe { self.free_range(start as usize, bytes as usize) };
        true
    }
}

struct KernelHeap(SpinLock<Heap>);

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap(SpinLock::new(Heap::empty()));

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut heap = self.0.lock();
        loop {
            let ptr = heap.alloc(layout);
            if !ptr.is_null() {
                return ptr;
            }
            let need = (Heap::taken(layout).max(CHUNK) + layout.align()) as u64;
            if !heap.grow(GROW_STEP.max(need)) {
                return null_mut();
            }
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.0.lock().free(ptr, layout);
    }
}

pub fn init() {
    assert!(ALLOCATOR.0.lock().grow(INITIAL), "heap: cannot map");
    crate::info!("heap: {} KiB at {HEAP_START:#x}", INITIAL / 1024);
}

/// (bytes in use, bytes mapped)
pub fn stats() -> (usize, usize) {
    let heap = ALLOCATOR.0.lock();
    (heap.used, heap.size)
}
