//! A small profiler for the engine (no outside tool needed): named sections, each with how often it ran, its time with
//! what it called (inclusive) and without (self). Off unless switched on; then every section costs two clock reads. For
//! finding where a fight's time goes.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Instant;

use crate::value::Name;

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    static STACK: RefCell<Vec<(Name, Instant, u64)>> = const { RefCell::new(Vec::new()) };
    static TABLE: RefCell<HashMap<Name, (u64, u64, u64)>> = RefCell::new(HashMap::new());
    static COUNTS: RefCell<HashMap<Name, u64>> = RefCell::new(HashMap::new());
}

/// Count an event (no time taken).
#[inline]
pub fn count(name: Name) {
    if on() {
        COUNTS.with(|c| *c.borrow_mut().entry(name).or_insert(0) += 1);
    }
}

pub fn counts() -> Vec<(Name, u64)> {
    let mut v: Vec<(Name, u64)> = COUNTS.with(|c| c.borrow().iter().map(|(k, v)| (*k, *v)).collect());
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v
}

/// Some thread switched the profiler on: asked first, for it costs less than a thread's own flag.
static ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_on(on: bool) {
    if on {
        ANY.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    ON.with(|c| c.set(on));
}

#[inline]
pub fn on() -> bool {
    ANY.load(std::sync::atomic::Ordering::Relaxed) && ON.with(|c| c.get())
}

pub struct Guard(bool);

/// A section begins; it ends when the guard goes.
#[inline]
pub fn enter(name: Name) -> Guard {
    if !on() {
        return Guard(false);
    }
    STACK.with(|s| s.borrow_mut().push((name, Instant::now(), 0)));
    Guard(true)
}

/// A section whose name is worked out only when the profiler is on.
#[inline]
pub fn enter_with(name: impl FnOnce() -> Name) -> Guard {
    if !on() {
        return Guard(false);
    }
    enter(name())
}

impl Drop for Guard {
    #[inline]
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            let Some((name, t0, child)) = s.pop() else { return };
            let el = t0.elapsed().as_nanos() as u64;
            if let Some(parent) = s.last_mut() {
                parent.2 += el;
            }
            TABLE.with(|t| {
                let mut t = t.borrow_mut();
                let e = t.entry(name).or_insert((0, 0, 0));
                e.0 += 1;
                e.1 += el;
                e.2 += el.saturating_sub(child);
            });
        });
    }
}

/// The sections by self time, the largest first: (name, count, inclusive ns, self ns).
pub fn table() -> Vec<(Name, u64, u64, u64)> {
    let mut v: Vec<(Name, u64, u64, u64)> = TABLE.with(|t| t.borrow().iter().map(|(k, v)| (*k, v.0, v.1, v.2)).collect());
    v.sort_by(|a, b| b.3.cmp(&a.3));
    v
}

pub fn clear() {
    TABLE.with(|t| t.borrow_mut().clear());
}

/// A diagnostic's environment variable, read once a process (None: not set). For the switches of the hot loops: asking
/// the system at each timers' pass, task's end and attribute's change is slow. A program that sets one itself does so
/// before the first world.
#[macro_export]
macro_rules! env_once {
    ($name:literal) => {{
        static VALUE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        VALUE.get_or_init(|| std::env::var($name).ok()).as_ref()
    }};
}
