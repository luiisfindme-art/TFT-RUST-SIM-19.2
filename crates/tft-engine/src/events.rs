//! The event stream: what happens in a fight, one event at a time (casts, effects, attribute changes, projectiles,
//! targets, moves).
//!
//! Emission is OFF by default and changes nothing: `on()` starts a thread's sink, `take()` ends it; every emission
//! point builds its event only inside `emit`'s closure, which runs only while a sink is on. A fight runs on one thread,
//! so the sink is thread-local.
//!
//! The emission points:
//! - cast: asc.rs AscN::try_activate (every try; its result)
//! - effect applied: asc.rs apply_spec (refused / instant / lasting, the instigator)
//! - effect removed: asc.rs remove_effect
//! - attribute: asc.rs AscN::recompute (current value)
//! - projectile: natives_tft.rs fire_at_opts (first fire; the flight's source stands for its owner)
//! - broadcast: natives_tft.rs ProjectileN::tell
//! - pool return: natives_tft.rs arrive / destroy (when the flight goes back to the pool or is taken away)
//! - target: asc.rs ActorN::set_target
//! - move request: world.rs request_rotation (its rotation-layer requests and steps are its moves)
//! - arrival: natives_tft.rs StepN::tick_task (a grid step's arrival)
use std::cell::RefCell;
use std::collections::HashMap;



pub const TARGET: u8 = 8;
pub const MOVE: u8 = 9;
pub const ARRIVE: u8 = 10;
pub const CAST: u8 = 11;
pub const APPLIED: u8 = 12;
pub const REMOVED: u8 = 13;
pub const ATTR: u8 = 14;
pub const SPAWN: u8 = 15;
pub const RETURN: u8 = 16;
pub const BROADCAST: u8 = 17;

/// The one class of every effect made at run time: such an effect has no class name of its own, so all of them share
/// this one, and what they do shows in the attribute changes they carry.
pub const RUNTIME_EFFECT: &str = "run-time effect";

/// A direct write: a value stored in an attribute without an update of its own (Health put back in range, resets at
/// combat start, units made again). Seen as a break: an attribute change whose old value differs from the unit's
/// previous new one of that attribute. `a` = the value written (the old).
pub const DIRECT: u8 = 20;

/// The direct write an attribute change shows, if any; `last` keeps each unit's last new value per attribute.
pub fn direct_write(last: &mut HashMap<(String, String), f64>, e: &Ev) -> Option<Ev> {
    if e.kind != ATTR {
        return None;
    }
    let key = (e.unit.clone(), e.class.clone());
    let prev = last.insert(key, e.b);
    match prev {
        Some(p) if (p - e.a).abs() > 1e-6 * p.abs().max(1.0) => {
            let mut d = e.clone();
            d.kind = DIRECT;
            d.b = 0.0;
            Some(d)
        }
        _ => None,
    }
}

/// A stream on the frame axis with its direct writes put in, each before the change that shows it. Only changes in the
/// fight's frames (0 on) are history: the setup (units.rs set_recorded) stores values without an update.
pub fn with_direct_writes(evs: Vec<Ev>) -> Vec<Ev> {
    let mut last = HashMap::new();
    let mut out = Vec::with_capacity(evs.len());
    for e in evs {
        if e.frame >= 0 {
            if let Some(d) = direct_write(&mut last, &e) {
                out.push(d);
            }
        }
        out.push(e);
    }
    out
}

/// effect applied outcomes (`a`)
pub const REFUSED: f64 = 0.0;
pub const INSTANT: f64 = 1.0;
pub const LASTING: f64 = 2.0;

/// One event. `frame`: the frame index (-1 before the first frame), set when a stream is put on the frame axis; `t`:
/// the engine's world time at emission (seconds after the fight's start once put on the axis).
#[derive(Clone, Debug)]
pub struct Ev {
    pub frame: i64,
    pub t: f64,
    pub unit: String,
    pub kind: u8,
    /// the ability / effect / attribute / projectile data / delegate / new target / move priority
    pub class: String,
    pub a: f64,
    pub b: f64,
    /// the instigator / old target / move's target
    pub other: String,
    /// emission order
    pub seq: u64,
    /// the part of the frame that made it: the engine's pass at emission (set_pass)
    pub pass: &'static str,
    /// what made it (a diagnostic; not compared): the innermost script function and timeline running at emission
    /// ("GA_X_C.Handler < CD_Y"), from the source stack (push_src)
    pub src: String,
}

impl PartialEq for Ev {
    fn eq(&self, o: &Ev) -> bool {
        self.frame == o.frame && self.t == o.t && self.unit == o.unit && self.kind == o.kind && self.class == o.class && self.a == o.a && self.b == o.b && self.other == o.other && self.seq == o.seq && self.pass == o.pass
    }
}

impl Ev {
    pub fn new(t: f64, unit: &str, kind: u8, class: &str, a: f64, b: f64, other: &str) -> Ev {
        // a target change names units (keys keep their numbers); every other class is a class or object name
        let class = if kind == TARGET {
            class.to_string()
        } else {
            let c = norm(class);
            // run-time effects: specs made from no class default object (units.rs, items.rs, asc.rs credit_totals name
            // them by their native class)
            if (kind == APPLIED || kind == REMOVED) && (c == "GameplayEffect" || c == "TFTGameplayEffect") {
                RUNTIME_EFFECT.to_string()
            } else {
                c
            }
        };
        Ev { frame: -1, t, unit: unit.to_string(), kind, class, a, b, other: other.to_string(), seq: 0, pass: "", src: String::new() }
    }
}

thread_local! {
    static SINK: RefCell<Option<Vec<Ev>>> = const { RefCell::new(None) };
    static PASS: std::cell::Cell<&'static str> = const { std::cell::Cell::new("outside") };
    static SRC: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// A script function or timeline starts running (the VM's run, a timeline's tick): events emitted until the matching
/// pop_src carry it (Ev::src). Only while the sink is on; returns whether it pushed.
pub fn push_src(f: impl FnOnce() -> String) -> bool {
    if !enabled() {
        return false;
    }
    let l = f();
    SRC.with(|s| s.borrow_mut().push(l));
    true
}

pub fn pop_src(pushed: bool) {
    if pushed {
        SRC.with(|s| {
            s.borrow_mut().pop();
        });
    }
}

/// The innermost script function and the innermost timeline on the source stack.
pub fn src_now() -> String {
    SRC.with(|s| {
        let s = s.borrow();
        let script = s.iter().rev().find(|x| !x.starts_with("CD_"));
        let chrono = s.iter().rev().find(|x| x.starts_with("CD_"));
        match (script, chrono) {
            (Some(a), Some(b)) => format!("{a} < {b}"),
            (Some(a), None) => a.clone(),
            (None, Some(b)) => b.clone(),
            (None, None) => String::new(),
        }
    })
}

/// The part of the frame the engine is in (World::tick, Board::step): every event emitted from now on carries it.
/// Returns the one before, so a caller can put it back.
pub fn set_pass(p: &'static str) -> &'static str {
    PASS.with(|c| c.replace(p))
}

/// The engine's passes in the order World::tick runs them (the combat update's trigger groups are "combat <group>"): a
/// pass's rank.
pub fn pass_rank(p: &str) -> u8 {
    match p {
        "movement" => 1,
        "pre physics" => 2,
        "tasks" => 3,
        "timelines" => 4,
        "projectiles" => 5,
        "newly spawned" => 6,
        "latent" => 7,
        "next tick" => 8,
        "timers" => 9,
        "merge" => 11,
        "end check" => 12,
        _ if p.starts_with("combat ") => 10,
        _ => 0,
    }
}

/// Is the pass the combat update's or after it?
pub fn in_update(p: &str) -> bool {
    pass_rank(p) >= 10
}

/// Start this thread's event sink (empty).
pub fn on() {
    ANY.store(true, std::sync::atomic::Ordering::Relaxed);
    SINK.with(|s| *s.borrow_mut() = Some(Vec::new()));
}

/// End this thread's sink and give its events.
pub fn take() -> Vec<Ev> {
    SINK.with(|s| s.borrow_mut().take()).unwrap_or_default()
}

/// Some thread has had a sink: asked first, for it costs less than a thread's own.
static ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
pub fn enabled() -> bool {
    ANY.load(std::sync::atomic::Ordering::Relaxed) && SINK.with(|s| s.borrow().is_some())
}

/// Note an event when the sink is on (the closure runs only then).
#[inline]
pub fn emit(f: impl FnOnce() -> Ev) {
    if !enabled() {
        return;
    }
    let e = f();
    SINK.with(|s| {
        if let Some(v) = s.borrow_mut().as_mut() {
            let mut e = e;
            e.seq = v.len() as u64;
            e.pass = PASS.with(|c| c.get());
            e.src = src_now();
            v.push(e);
        }
    });
}

/// The first effect applied since the sink held `mark` events: (instigator, effect class). A timer's run is named by it
/// (World::tick's timer pass).
pub fn first_applied_since(mark: u64) -> Option<(String, String)> {
    SINK.with(|s| s.borrow().as_ref().and_then(|v| v.iter().skip(mark as usize).find(|e| e.kind == APPLIED).map(|e| (e.other.clone(), e.class.clone()))))
}

/// A grid teleport's move request and its arrival (a completed step's snap to its hex, a grid reset): a move of no
/// duration arrives inside its own request, the arrival right after the request.
pub fn teleport(now: f64, unit: &str) {
    emit(|| Ev::new(now, unit, MOVE, "4", 0.0, 0.0, ""));
    emit(|| Ev::new(now, unit, ARRIVE, "move", 0.0, 0.0, ""));
}

/// An event whose result comes later (a cast, an effect applied): it takes its place in the order now; `close` writes
/// the result. None when the sink is off.
pub fn open(f: impl FnOnce() -> Ev) -> Option<usize> {
    if !enabled() {
        return None;
    }
    let e = f();
    SINK.with(|s| {
        s.borrow_mut().as_mut().map(|v| {
            let mut e = e;
            e.seq = v.len() as u64;
            e.pass = PASS.with(|c| c.get());
            e.src = src_now();
            v.push(e);
            v.len() - 1
        })
    })
}

/// The result of an opened event (`a`; `drop`: the event did not happen after all, it leaves the stream).
pub fn close(at: Option<usize>, a: f64, drop: bool) {
    let Some(i) = at else { return };
    SINK.with(|s| {
        if let Some(v) = s.borrow_mut().as_mut() {
            if let Some(e) = v.get_mut(i) {
                e.a = a;
                if drop {
                    e.kind = 0;
                }
            }
        }
    });
}

/// What an effect that a phase end puts out of force, and does not take off, goes by: this and the first attribute it moves.
pub const OUT_OF_FORCE: &str = "~";

/// The projectile event names under one spelling each
pub fn delegate_of(event: &str) -> &str {
    match event {
        "OnFired" | "OnFire" => "OnFire",
        "OnArrived" => "OnArrived",
        "OnStopped" => "OnStopped",
        "OnDestroy" | "OnDestroyed" => "OnDestroy",
        other => other,
    }
}


pub fn mark() -> u64 {
    SINK.with(|s| s.borrow().as_ref().map_or(0, |v| v.len() as u64))
}


/// A class or object name without its run-time parts: "Default__GE_X_C" -> "GE_X_C"; an object made at run time
/// ("TFTGameplayEffect_123456789", "Projectile-CD_X_123456789") -> without its number.
pub fn norm(s: &str) -> String {
    let s = s.strip_prefix("Default__").unwrap_or(s);
    match s.rsplit_once('_') {
        Some((head, num)) if num.len() >= 6 && num.bytes().all(|c| c.is_ascii_digit()) && !head.is_empty() => head.to_string(),
        _ => s.to_string(),
    }
}
