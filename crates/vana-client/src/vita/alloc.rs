//! The heap split in two (console runs 246-247): blocks of BIG and up (scene arrays, collision, the ground's lists,
//! whole files) come from a region of their own taken from newlib at the first allocation; everything smaller from
//! newlib as before. In one heap a few long-lived small blocks (item records, names, cache entries) made while a zone's
//! big arrays were in use land above them and, once the zone goes, split the free space: after a dozen heavy zones
//! the largest free block was 37-41 MiB with 18-30 MiB in use, and Ru'Hmet / Ve'Lugannon went without collision.
//! Each side falls back on the other when full, so the total is unchanged.

use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicUsize, Ordering};

/// Blocks this size and up go to the region.
pub const BIG: usize = 1 << 20;
/// The region's size (of newlib's 200 MiB): the big blocks peaked at ~101 MiB in use in run 247 (Al'Taieu), the rest at
/// ~25 MiB.
const REGION: usize = 140 << 20;
/// Allocation unit in the region (and each block's header room).
const UNIT: usize = 64;
const MAX_SEGS: usize = 1024;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut u8;
    fn memalign(align: usize, size: usize) -> *mut u8;
    fn realloc(p: *mut u8, size: usize) -> *mut u8;
    fn free(p: *mut u8);
    fn malloc_usable_size(p: *mut u8) -> usize;
    fn sceKernelDelayThread(usec: u32) -> i32;
    fn sceKernelGetThreadId() -> i32;
}

/// Threads whose big blocks go to newlib first (keep_in_newlib); 0 = free slot.
static NEWLIB_THREADS: [AtomicI32; 4] = [const { AtomicI32::new(0) }; 4];

/// The calling thread's big blocks go to newlib first (the region only when newlib has no room): for blocks whose
/// lifetimes don't follow the zone's (the audio loader's sound files).
pub fn keep_in_newlib() {
    let id = unsafe { sceKernelGetThreadId() };
    for s in &NEWLIB_THREADS {
        if s.compare_exchange(0, id, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            return;
        }
    }
}

fn wants_newlib() -> bool {
    if NEWLIB_THREADS[0].load(Ordering::Relaxed) == 0 {
        return false;
    }
    let id = unsafe { sceKernelGetThreadId() };
    NEWLIB_THREADS.iter().any(|s| s.load(Ordering::Relaxed) == id)
}

/// The region's free list: (offset, length) in units, sorted by offset, neighbours merged.
struct Region {
    base: usize,
    units: usize,
    segs: [(u32, u32); MAX_SEGS],
    n: usize,
    used: usize,
    blocks: usize,
}

static mut R: Region = Region { base: 0, units: 0, segs: [(0, 0); MAX_SEGS], n: 0, used: 0, blocks: 0 };
/// 0 not made, 1 being made, 2 made, 3 failed (all from newlib).
static STATE: AtomicU8 = AtomicU8::new(0);
static LOCK: AtomicBool = AtomicBool::new(false);
/// Blocks of BIG and up that went to newlib (region full), and small ones that went to the region (newlib full).
pub static SPILLED: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

fn lock() {
    let mut spins = 0u32;
    while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        spins += 1;
        if spins < 64 {
            std::hint::spin_loop();
        } else {
            // A holder of lower priority on this core runs only while we wait.
            unsafe { sceKernelDelayThread(20) };
        }
    }
}

fn unlock() {
    LOCK.store(false, Ordering::Release);
}

fn ready() -> bool {
    match STATE.load(Ordering::Acquire) {
        2 => true,
        3 => false,
        _ => {
            if STATE.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                let p = unsafe { memalign(UNIT, REGION) };
                if p.is_null() {
                    STATE.store(3, Ordering::Release);
                    return false;
                }
                unsafe {
                    let r = &mut *std::ptr::addr_of_mut!(R);
                    r.base = p as usize;
                    r.units = REGION / UNIT;
                    r.segs[0] = (0, r.units as u32);
                    r.n = 1;
                }
                STATE.store(2, Ordering::Release);
                true
            } else {
                while STATE.load(Ordering::Acquire) == 1 {
                    std::hint::spin_loop();
                }
                STATE.load(Ordering::Acquire) == 2
            }
        }
    }
}

fn in_region(p: *mut u8) -> bool {
    STATE.load(Ordering::Acquire) == 2 && {
        let r = unsafe { &*std::ptr::addr_of!(R) };
        (p as usize) >= r.base && (p as usize) < r.base + r.units * UNIT
    }
}

/// First fit; the block's (start unit, units) in the word pair before it.
unsafe fn region_alloc(l: Layout) -> *mut u8 {
    if !ready() {
        return std::ptr::null_mut();
    }
    let align = l.align().max(8);
    lock();
    let r = unsafe { &mut *std::ptr::addr_of_mut!(R) };
    let mut out = std::ptr::null_mut();
    for i in 0..r.n {
        let (off, len) = (r.segs[i].0 as usize, r.segs[i].1 as usize);
        let start = r.base + off * UNIT;
        let p = (start + 8).next_multiple_of(align);
        let end = (p + l.size()).next_multiple_of(UNIT);
        let units = (end - start) / UNIT;
        if units <= len {
            unsafe {
                *((p - 8) as *mut u32) = off as u32;
                *((p - 4) as *mut u32) = units as u32;
            }
            if units == len {
                r.segs.copy_within(i + 1..r.n, i);
                r.n -= 1;
            } else {
                r.segs[i] = ((off + units) as u32, (len - units) as u32);
            }
            r.used += units;
            r.blocks += 1;
            out = p as *mut u8;
            break;
        }
    }
    unlock();
    out
}

unsafe fn region_free(p: *mut u8) {
    lock();
    let r = unsafe { &mut *std::ptr::addr_of_mut!(R) };
    let (off, units) = unsafe { (*((p as usize - 8) as *const u32), *((p as usize - 4) as *const u32)) };
    r.used -= units as usize;
    r.blocks -= 1;
    give_back(r, off, units);
    unlock();
}

/// A block grown or shrunk where it is (the next piece free and big enough), as newlib's realloc often does; false:
/// moved by the caller.
unsafe fn region_resize(p: *mut u8, new: usize) -> bool {
    lock();
    let r = unsafe { &mut *std::ptr::addr_of_mut!(R) };
    let (off, units) = unsafe { (*((p as usize - 8) as *const u32), *((p as usize - 4) as *const u32)) };
    let start = r.base + off as usize * UNIT;
    let want = ((p as usize + new).next_multiple_of(UNIT) - start) / UNIT;
    let want = want as u32;
    let done = if want <= units {
        if want < units {
            give_back(r, off + want, units - want);
            r.used -= (units - want) as usize;
        }
        true
    } else {
        let i = r.segs[..r.n].partition_point(|s| s.0 < off + units);
        let need = want - units;
        if i < r.n && r.segs[i].0 == off + units && r.segs[i].1 >= need {
            if r.segs[i].1 == need {
                r.segs.copy_within(i + 1..r.n, i);
                r.n -= 1;
            } else {
                r.segs[i] = (r.segs[i].0 + need, r.segs[i].1 - need);
            }
            r.used += need as usize;
            true
        } else {
            false
        }
    };
    if done {
        unsafe { *((p as usize - 4) as *mut u32) = want };
    }
    unlock();
    done
}

/// Units back into the free list, merged with their neighbours.
fn give_back(r: &mut Region, off: u32, units: u32) {
    let i = r.segs[..r.n].partition_point(|s| s.0 < off);
    let joins_prev = i > 0 && r.segs[i - 1].0 + r.segs[i - 1].1 == off;
    let joins_next = i < r.n && off + units == r.segs[i].0;
    match (joins_prev, joins_next) {
        (true, true) => {
            r.segs[i - 1].1 += units + r.segs[i].1;
            r.segs.copy_within(i + 1..r.n, i);
            r.n -= 1;
        }
        (true, false) => r.segs[i - 1].1 += units,
        (false, true) => r.segs[i] = (off, units + r.segs[i].1),
        (false, false) if r.n < MAX_SEGS => {
            r.segs.copy_within(i..r.n, i + 1);
            r.segs[i] = (off, units);
            r.n += 1;
        }
        // No slot left to record it: those units stay taken.
        (false, false) => r.used += units as usize,
    }
}

unsafe fn small_alloc(l: Layout) -> *mut u8 {
    unsafe {
        if l.align() <= 8 && l.align() <= l.size() { malloc(l.size()) } else { memalign(l.align().max(8), l.size()) }
    }
}

/// The bytes a region block can hold (from its header).
unsafe fn region_usable(p: *mut u8) -> usize {
    let r = unsafe { &*std::ptr::addr_of!(R) };
    let (off, units) = unsafe { (*((p as usize - 8) as *const u32), *((p as usize - 4) as *const u32)) };
    r.base + (off + units) as usize * UNIT - p as usize
}

// C code's allocator: libarchive's malloc / calloc / realloc / free are renamed to these by vita/build.sh, so its big
// blocks (the RAR5 reader's 32 MiB windows) go to the region too; small ones stay newlib's. A block newlib made for it
// elsewhere (strdup) is freed by newlib.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vana_c_malloc(n: usize) -> *mut u8 {
    let _ = STATE.load(Ordering::Relaxed) == 2 || ready();
    unsafe {
        if n >= BIG && !wants_newlib() {
            let p = region_alloc(Layout::from_size_align_unchecked(n, 8));
            if !p.is_null() {
                return p;
            }
            SPILLED[0].fetch_add(1, Ordering::Relaxed);
        }
        malloc(n)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vana_c_calloc(count: usize, size: usize) -> *mut u8 {
    let Some(n) = count.checked_mul(size) else { return std::ptr::null_mut() };
    unsafe {
        let p = vana_c_malloc(n);
        if !p.is_null() {
            std::ptr::write_bytes(p, 0, n);
        }
        p
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vana_c_free(p: *mut u8) {
    if p.is_null() {
        return;
    }
    unsafe { if in_region(p) { region_free(p) } else { free(p) } }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn vana_c_realloc(p: *mut u8, n: usize) -> *mut u8 {
    unsafe {
        if p.is_null() {
            return vana_c_malloc(n);
        }
        if n == 0 {
            vana_c_free(p);
            return std::ptr::null_mut();
        }
        let (inside, old) = if in_region(p) { (true, region_usable(p)) } else { (false, malloc_usable_size(p)) };
        if inside && region_resize(p, n) {
            return p;
        }
        if !inside && n < BIG {
            return realloc(p, n);
        }
        let q = vana_c_malloc(n);
        if !q.is_null() {
            std::ptr::copy_nonoverlapping(p, q, old.min(n));
            vana_c_free(p);
        }
        q
    }
}

pub struct Split;

unsafe impl GlobalAlloc for Split {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        // The region is taken at the first allocation, so it sits low in newlib's heap, in one piece.
        let _ = STATE.load(Ordering::Relaxed) == 2 || ready();
        unsafe {
            if l.size() >= BIG && !wants_newlib() {
                let p = region_alloc(l);
                if !p.is_null() {
                    return p;
                }
                SPILLED[0].fetch_add(1, Ordering::Relaxed);
                small_alloc(l)
            } else {
                let p = small_alloc(l);
                if !p.is_null() {
                    return p;
                }
                SPILLED[1].fetch_add(1, Ordering::Relaxed);
                region_alloc(l)
            }
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, _l: Layout) {
        unsafe { if in_region(p) { region_free(p) } else { free(p) } }
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        unsafe {
            // Both sides small and in newlib: its own realloc (often in place).
            if new < BIG && l.size() < BIG && l.align() <= 8 && l.align() <= new && !in_region(p) {
                let q = realloc(p, new);
                if !q.is_null() {
                    return q;
                }
            }
            if new >= BIG && in_region(p) && region_resize(p, new) {
                return p;
            }
            let nl = Layout::from_size_align_unchecked(new, l.align());
            let q = self.alloc(nl);
            if !q.is_null() {
                std::ptr::copy_nonoverlapping(p, q, l.size().min(new));
                self.dealloc(p, l);
            }
            q
        }
    }
}

/// (region MiB, in use MiB, largest free MiB, free pieces, blocks), or None when there is no region.
pub fn region_stats() -> Option<(f64, f64, f64, usize, usize)> {
    if STATE.load(Ordering::Acquire) != 2 {
        return None;
    }
    lock();
    let r = unsafe { &*std::ptr::addr_of!(R) };
    let big = r.segs[..r.n].iter().map(|s| s.1).max().unwrap_or(0) as usize;
    let m = |u: usize| (u * UNIT) as f64 / 1048576.0;
    let out = (m(r.units), m(r.used), m(big), r.n, r.blocks);
    unlock();
    Some(out)
}

/// The region's free pieces of 1 MiB and up: (offset MiB, length MiB).
pub fn region_pieces() -> Vec<(f64, f64)> {
    if STATE.load(Ordering::Acquire) != 2 {
        return Vec::new();
    }
    let mut copy = [(0u32, 0u32); 32];
    let mut k = 0;
    lock();
    let r = unsafe { &*std::ptr::addr_of!(R) };
    for s in &r.segs[..r.n] {
        if s.1 as usize * UNIT >= 1 << 20 && k < copy.len() {
            copy[k] = *s;
            k += 1;
        }
    }
    unlock();
    let m = |u: u32| (u as usize * UNIT) as f64 / 1048576.0;
    copy[..k].iter().map(|s| (m(s.0), m(s.1))).collect()
}

/// newlib's largest free block now, MiB (to 1/16 MiB), probed with its own malloc (the global allocator would answer
/// from the region).
pub fn newlib_largest_mib() -> f64 {
    let (mut lo, mut hi) = (0usize, 200usize << 4);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        // black_box: a malloc freed at once is otherwise removed (and taken as a success) by the compiler.
        let p = std::hint::black_box(unsafe { malloc(mid << 16) });
        if p.is_null() {
            hi = mid - 1;
        } else {
            unsafe { free(p) };
            lo = mid;
        }
    }
    (lo << 16) as f64 / 1048576.0
}
