//! The program's memory allocator: small blocks (up to 1 KiB, alignment up to 16) come from per-thread free lists in
//! 64 size classes; the classes up to 128 bytes are carved out of 1 MiB chunks, the larger ones are blocks of their
//! own from the system allocator (CARVED); everything else goes to the system allocator. The engine makes and drops
//! millions of small objects a fight (values, maps, frames), and the system heap's own bookkeeping would cost much of
//! a fight's time. Where a block lives never changes what the engine computes: no result depends on an address (the
//! address-keyed maps all hold long-lived objects).
//!
//! A block freed on another thread joins that thread's list; memory of a carved class is kept for reuse, not
//! returned; free blocks of a system class past SHARED_CAP in the shared pool go back to the system. When a thread
//! ends, its free lists and the unused rest of its chunk go to a shared pool, which a thread whose own list of a
//! class is empty takes before carving new memory, so threads that come and go do not make the process grow.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

const CLASSES: usize = 64;
const STEP: usize = 16;
const MAX_SMALL: usize = CLASSES * STEP;
const CHUNK: usize = 1 << 20;
/// A thread keeps at most this many bytes of free blocks of one class; past it the whole list goes to the shared
/// pool, where every thread takes it before carving new memory (a block freed on another thread joins that thread's
/// list, so without this bound each thread could come to hold about the process's peak).
const KEEP: usize = 4 << 20;
/// The classes below this one (blocks up to 128 bytes) are carved out of chunks; the others (144 bytes to 1 KiB) are
/// blocks of their own taken from the system allocator, kept on the free lists for reuse and given back to the system
/// past SHARED_CAP. A carved block can never go back, so with every class carved the pool would hold each class's own
/// peak for the rest of the process. For the larger sizes the system heap's own header is a few percent; for the
/// small classes it would be a third and more, and they are most of the fights' blocks.
const CARVED: usize = 8;
/// The most bytes of free blocks of one system class the shared pool keeps (threads take KEEP-byte batches of it)
const SHARED_CAP: usize = 32 << 20;

pub struct PoolAlloc;

/// What a thread holds, in one place: each allocation and each free finds it once.
struct Mine {
    free: [Cell<*mut u8>; CLASSES],
    /// how many blocks stand on each free list
    len: [Cell<u32>; CLASSES],
    state: Cell<u8>,
}

/// The thread's exit guard is not registered yet.
const NEW: u8 = 0;
/// The guard is registered (or being registered: the registration may allocate).
const GUARDED: u8 = 1;
/// The guard has run: a block freed after it goes straight to the shared pool.
const EXITED: u8 = 2;

thread_local! {
    static MINE: Mine = const { Mine { free: [const { Cell::new(null_mut()) }; CLASSES], len: [const { Cell::new(0) }; CLASSES], state: Cell::new(NEW) } };
    static BUMP: Cell<(*mut u8, *mut u8)> = const { Cell::new((null_mut(), null_mut())) };
    static GUARD: ExitGuard = const { ExitGuard };
    /// chunks this thread took from the system
    static MY_CHUNKS: Cell<usize> = const { Cell::new(0) };
}

/// Chunks the calling thread has taken from the system.
pub fn chunks_this_thread() -> usize {
    MY_CHUNKS.try_with(|c| c.get()).unwrap_or(0)
}

/// The shared pool: per class, the batches of free blocks threads handed over (take_shared), under one spin lock.
static SHARED: [AtomicPtr<u8>; CLASSES] = [const { AtomicPtr::new(null_mut()) }; CLASSES];
/// the blocks in each shared list (changed under the lock)
static SHARED_N: [AtomicUsize; CLASSES] = [const { AtomicUsize::new(0) }; CLASSES];
static LOCK: AtomicBool = AtomicBool::new(false);
/// chunks taken from the system so far
pub static CHUNKS: AtomicUsize = AtomicUsize::new(0);
/// blocks of each system class given back to the system so far
pub static RETURNED: [AtomicUsize; CLASSES] = [const { AtomicUsize::new(0) }; CLASSES];

fn lock() {
    while LOCK.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        std::hint::spin_loop();
    }
}

fn unlock() {
    LOCK.store(false, Ordering::Release);
}

/// A batch of the shared pool of class c and how many blocks it has (null when there is none): one batch, so the other
/// threads find the rest there instead of carving new memory. No batch is longer than a thread's list may get (KEEP).
///
/// A batch is a list of free blocks as a thread keeps it (each one's first word: the next). Its first block's second word is
/// the next batch, its second block's second word the number of its blocks: neither giving one nor taking one walks it.
unsafe fn take_shared(c: usize) -> (*mut u8, u32) {
    if SHARED[c].load(Ordering::Relaxed).is_null() {
        return (null_mut(), 0);
    }
    lock();
    let head = SHARED[c].load(Ordering::Relaxed);
    let mut n = 0;
    if !head.is_null() {
        SHARED[c].store(*(head as *mut *mut u8).add(1), Ordering::Relaxed);
        let second = *(head as *mut *mut u8);
        n = if second.is_null() { 1 } else { *(second as *mut usize).add(1) };
        SHARED_N[c].fetch_sub(n, Ordering::Relaxed);
    }
    unlock();
    (head, n as u32)
}

/// The layout a block of system class c is taken from and given back to the system with (the whole class's size, so a
/// block serves every request of its class)
fn class_layout(c: usize) -> Layout {
    unsafe { Layout::from_size_align_unchecked((c + 1) * STEP, STEP) }
}

/// A thread's list of n blocks becomes a batch of the shared pool of class c. A system class's list goes back to the
/// system instead when the pool would pass SHARED_CAP.
unsafe fn give_shared(c: usize, head: *mut u8, n: usize) {
    if head.is_null() {
        return;
    }
    let second = *(head as *mut *mut u8);
    if !second.is_null() {
        *(second as *mut usize).add(1) = n;
    }
    lock();
    if c >= CARVED && (SHARED_N[c].load(Ordering::Relaxed) + n) * (c + 1) * STEP > SHARED_CAP {
        unlock();
        let mut p = head;
        while !p.is_null() {
            let next = *(p as *mut *mut u8);
            System.dealloc(p, class_layout(c));
            p = next;
        }
        RETURNED[c].fetch_add(n, Ordering::Relaxed);
        return;
    }
    *(head as *mut *mut u8).add(1) = SHARED[c].load(Ordering::Relaxed);
    SHARED[c].store(head, Ordering::Relaxed);
    SHARED_N[c].fetch_add(n, Ordering::Relaxed);
    unlock();
}

/// Bytes of free blocks of class c in the shared pool.
pub fn shared_bytes(c: usize) -> usize {
    SHARED_N[c].load(Ordering::Relaxed) * (c + 1) * STEP
}

struct ExitGuard;

/// The thread's exit guard, registered when the thread first takes memory (a new chunk or a shared list): its
/// registration may allocate, and the flag stops the recursion.
#[cold]
fn guard() {
    let _ = MINE.try_with(|m| {
        if m.state.get() == NEW {
            m.state.set(GUARDED);
            let _ = GUARD.try_with(|_| {});
        }
    });
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        unsafe {
            // the free lists
            let _ = MINE.try_with(|m| {
                m.state.set(EXITED);
                for (c, head) in m.free.iter().enumerate() {
                    give_shared(c, head.replace(null_mut()), m.len[c].replace(0) as usize);
                }
            });
            // the chunk's unused rest, cut into the largest carved blocks that fit (never a system class: those lists go
            // back to the system block by block). The whole-size blocks are linked into one list and handed on once (up
            // to 8,192 of them: one lock each was a long exit)
            let _ = BUMP.try_with(|b| {
                let (mut cur, end) = b.replace((null_mut(), null_mut()));
                let top = CARVED * STEP;
                let (mut list, mut n): (*mut u8, usize) = (null_mut(), 0);
                while !cur.is_null() && (end as usize) - (cur as usize) >= top {
                    *(cur as *mut *mut u8) = list;
                    list = cur;
                    n += 1;
                    cur = cur.add(top);
                }
                give_shared(CARVED - 1, list, n);
                while !cur.is_null() && (end as usize) - (cur as usize) >= STEP {
                    let c = ((end as usize) - (cur as usize)) / STEP - 1;
                    *(cur as *mut *mut u8) = null_mut();
                    give_shared(c, cur, 1);
                    cur = cur.add((c + 1) * STEP);
                }
            });
        }
    }
}

#[inline]
fn class_of(layout: &Layout) -> Option<usize> {
    let size = layout.size();
    if size == 0 || size > MAX_SMALL || layout.align() > STEP {
        None
    } else {
        Some((size + STEP - 1) / STEP - 1)
    }
}

unsafe fn carve(bytes: usize) -> *mut u8 {
    BUMP.with(|b| {
        let (mut cur, mut end) = b.get();
        if cur.is_null() || (end as usize) - (cur as usize) < bytes {
            // the guard's registration may allocate and carve itself: the chunk is read again after it
            guard();
            (cur, end) = b.get();
        }
        if cur.is_null() || (end as usize) - (cur as usize) < bytes {
            let chunk = System.alloc(Layout::from_size_align_unchecked(CHUNK, STEP));
            if chunk.is_null() {
                return null_mut();
            }
            CHUNKS.fetch_add(1, Ordering::Relaxed);
            let _ = MY_CHUNKS.try_with(|c| c.set(c.get() + 1));
            cur = chunk;
            end = chunk.add(CHUNK);
        }
        let out = cur;
        b.set((cur.add(bytes), end));
        out
    })
}

unsafe impl GlobalAlloc for PoolAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match class_of(&layout) {
            Some(c) => {
                let got = MINE.with(|m| {
                    let mut head = m.free[c].get();
                    let mut n = m.len[c].get();
                    if head.is_null() {
                        // the guard first (its registration may allocate from this very list), then the list is read
                        // again
                        guard();
                        (head, n) = (m.free[c].get(), m.len[c].get());
                        if head.is_null() {
                            (head, n) = take_shared(c);
                        }
                    }
                    if !head.is_null() {
                        m.free[c].set(*(head as *mut *mut u8));
                        m.len[c].set(n - 1);
                    }
                    head
                });
                if !got.is_null() {
                    got
                } else if c < CARVED {
                    carve((c + 1) * STEP)
                } else {
                    System.alloc(class_layout(c))
                }
            }
            None => System.alloc(layout),
        }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        match class_of(&layout) {
            Some(c) => {
                // a thread that only frees hands its lists on at its end too (its guard registered here); a block
                // freed after the guard has run goes straight to the shared pool
                MINE.with(|m| {
                    match m.state.get() {
                        GUARDED => {}
                        NEW => guard(),
                        _ => {
                            *(ptr as *mut *mut u8) = null_mut();
                            give_shared(c, ptr, 1);
                            return;
                        }
                    }
                    *(ptr as *mut *mut u8) = m.free[c].get();
                    m.free[c].set(ptr);
                    // (the list's own length)
                    let n = m.len[c].get() + 1;
                    if n as usize * (c + 1) * STEP > KEEP {
                        m.len[c].set(0);
                        give_shared(c, m.free[c].replace(null_mut()), n as usize);
                    } else {
                        m.len[c].set(n);
                    }
                })
            }
            None => System.dealloc(ptr, layout),
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        match class_of(&layout) {
            Some(_) => {
                let p = self.alloc(layout);
                if !p.is_null() {
                    std::ptr::write_bytes(p, 0, layout.size());
                }
                p
            }
            None => System.alloc_zeroed(layout),
        }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
        match (class_of(&layout), class_of(&new_layout)) {
            (None, None) => System.realloc(ptr, layout, new_size),
            (Some(a), Some(b)) if a == b => ptr,
            _ => {
                let p = self.alloc(new_layout);
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(ptr, p, layout.size().min(new_size));
                    self.dealloc(ptr, layout);
                }
                p
            }
        }
    }
}

// feature system-alloc: the system allocator instead, to look for memory faults (one elsewhere would corrupt the
// pool's free lists silently; under the system heap it shows where it happens)
#[cfg(not(feature = "system-alloc"))]
#[global_allocator]
static GLOBAL: PoolAlloc = PoolAlloc;

#[cfg(all(test, not(feature = "system-alloc")))]
mod tests {
    /// Threads made and ended one after another reuse the memory of the ended ones: 400 threads, each allocating ~4
    /// MiB of carved blocks (16 to 128 bytes: more than a chunk) and freeing them, take few new chunks between them.
    /// Counted per thread (other tests run side by side and take chunks too).
    #[test]
    fn ended_threads_hand_their_memory_on() {
        let work = || {
            let mut v: Vec<Vec<u8>> = Vec::new();
            for i in 0..60000usize {
                v.push(vec![i as u8; 16 + (i * 37) % 113]);
            }
            std::hint::black_box(&v);
            drop(v);
            super::chunks_this_thread()
        };
        // warm up: the shared pool holds memory of every class
        for _ in 0..8 {
            std::thread::spawn(work).join().unwrap();
        }
        let grew: usize = (0..400).map(|_| std::thread::spawn(work).join().unwrap()).sum();
        // the shared pool is shared with the other tests' threads, which take from it too; without the pool each
        // thread would take its whole ~4 MiB anew: 1,600 chunks and more, so half of that still shows the reuse
        assert!(grew < 800, "400 threads took {grew} new chunks");
        // a thread that only frees: blocks made here, freed there; its lists go to the pool at its end, so a thread
        // making as many again takes few new chunks
        let mut taken = 0;
        for _ in 0..100 {
            let mut v: Vec<Vec<u8>> = Vec::new();
            for i in 0..60000usize {
                v.push(vec![i as u8; 16 + (i * 37) % 113]);
            }
            std::thread::spawn(move || drop(v)).join().unwrap();
            taken += std::thread::spawn(work).join().unwrap();
        }
        assert!(taken < 200, "after 100 freeing-only threads, 100 makers took {taken} new chunks");
    }

    /// A system class's free blocks past the shared pool's cap go back to the system: 64 MiB of 512-byte blocks made
    /// here and freed on a thread that hands them on at its end: what does not fit under SHARED_CAP is returned
    /// (other tests may take some from the pool meanwhile, so the count asked is half of the rest).
    #[test]
    fn system_classes_go_back_past_the_cap() {
        let c = 512 / super::STEP - 1;
        assert!(c >= super::CARVED);
        let before = super::RETURNED[c].load(std::sync::atomic::Ordering::Relaxed);
        let n = (64 << 20) / 512;
        let v: Vec<Vec<u8>> = (0..n).map(|i| vec![i as u8; 512]).collect();
        std::thread::spawn(move || drop(v)).join().unwrap();
        let returned = super::RETURNED[c].load(std::sync::atomic::Ordering::Relaxed) - before;
        assert!(returned >= (n - super::SHARED_CAP / 512) / 2, "{returned} of {n} blocks returned");
    }
}
