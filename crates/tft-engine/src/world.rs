//! The engine layer under the game's scripts: the clock, the frame, timers, the one random generator, the subsystems the
//! scripts ask for, and one fight's board. The ability systems, effects and damage are in asc.rs.
//!
//! A fight can be played alone from a "case": given start data, which may also name the order of things that a single board
//! cannot know (what the other seven boards of a match did). Where a case names an order it is followed; a match has none of
//! it.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use crate::fx::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use tft_rng::Rand;

use crate::asc::{self, ActorN, AscN, Eff, SpecN};
use crate::board::{BoardData, Pt};
use crate::image::Image;
use crate::tags as T;
use crate::told_order::{orders, Mover, ToldOrder, Turn};
use crate::value::*;
use crate::vm::{NativeFn, VmState};

/// planning's end: a fight is set up in it
pub const PHASE_DEPARTURE: i64 = 7;
pub const PHASE_ARRIVAL: i64 = 8;

/// The largest difference (ns) between the engine's own arrival end and the case's, and how many arrivals took the case's.
pub static ARRIVAL_END_DIFF: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static ARRIVAL_END_DIFF_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const PHASE_COMBAT: i64 = 9;
pub const PHASE_CEREMONY: i64 = 10;

/// A native multicast delegate as Unreal runs it: a broadcast walks the invocation list from its last entry, an entry unbound
/// meanwhile is skipped, one bound meanwhile is not called; an unbind outside a broadcast, or the broadcast's end, compacts the
/// list by moving its LAST entry into each gap.
pub struct Multicast<F: ?Sized> {
    list: RefCell<Vec<Option<Rc<F>>>>,
    lock: Cell<u32>,
}

impl<F: ?Sized> Default for Multicast<F> {
    fn default() -> Self {
        Multicast { list: RefCell::new(Vec::new()), lock: Cell::new(0) }
    }
}

impl<F: ?Sized> Multicast<F> {
    pub fn len(&self) -> usize {
        self.list.borrow().len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn add(&self, f: &Rc<F>) {
        self.list.borrow_mut().push(Some(f.clone()));
    }
    pub fn remove(&self, f: &Rc<F>) {
        let mut l = self.list.borrow_mut();
        for x in l.iter_mut() {
            if x.as_ref().map_or(false, |g| Rc::ptr_eq(g, f)) {
                *x = None;
            }
        }
        if self.lock.get() == 0 {
            crate::army_events::compact(&mut l, |x| x.is_none());
        }
    }
    pub fn broadcast(&self, mut call: impl FnMut(&Rc<F>)) {
        let len = self.list.borrow().len();
        self.lock.set(self.lock.get() + 1);
        for i in (0..len).rev() {
            let f = self.list.borrow().get(i).cloned().flatten();
            if let Some(f) = f {
                call(&f);
            }
        }
        self.lock.set(self.lock.get() - 1);
        if self.lock.get() == 0 {
            crate::army_events::compact(&mut self.list.borrow_mut(), |x| x.is_none());
        }
    }
}

/// The round subsystem's overtime list (start and end are bound and swept alike): a script-bindable multicast, told first bound
/// first over a copy, an ended task's entry silent; after each broadcast and at each add the entries whose task the garbage
/// collector has taken go, the LAST one moving into each hole. Ended tasks do not unbind, so entries of earlier fights can
/// stand there still.
/// The entries still alive keep the order they came in, whenever the collector runs: a fight's are all added in one frame, as
/// phase 9 gives each army its ability, and an add sweeps before it appends. That order is the round's (RoundEntries).
#[derive(Default)]
pub struct ScriptMulticast(RefCell<Vec<(ObjRef, Rc<dyn Fn(&World, bool)>)>>);

impl ScriptMulticast {
    pub fn add(&self, w: &World, task: ObjRef, f: Rc<dyn Fn(&World, bool)>) {
        self.sweep(w);
        self.0.borrow_mut().push((task, f));
    }
    pub fn broadcast(&self, w: &World, started: bool) {
        let list = self.0.borrow().clone();
        for (task, f) in list {
            if !task.is_garbage() {
                f(w, started);
            }
        }
        self.sweep(w);
    }
    fn sweep(&self, w: &World) {
        let runs = w.collections.get();
        let mut l = self.0.borrow_mut();
        let mut i = 0;
        while i < l.len() {
            if l[i].0.is_collected(runs) {
                l.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }
}

/// The players' armies in the order of the round's entries: the best standing first, as the standings are when the round
/// begins. The phases' abilities are given in this order, so the better one of a pair hears of the overtime first.
#[derive(Default)]
pub struct RoundEntries(pub RefCell<Vec<ObjRef>>);

/// The team of a case's fight whose army the overtime's start is told first (the case's "overtime_first").
#[derive(Default)]
pub struct OvertimeFirst(pub Cell<Option<i64>>);

/// The effects that end in a case's fight, in the case's order: (the case's frame, the unit, the effect's class, and of the
/// unit's instances of that class that go in the frame the how manieth by its handle, from 0). World::order_phase_exit.
#[derive(Default)]
pub struct PhaseEnds(pub RefCell<Vec<(i64, Name, Name, usize)>>);

/// The effects applied in each frame with a death in a case's fight, in the case's order: by the case's frame, (the unit, the
/// effect's class). World::deaths_heard.
#[derive(Default)]
pub struct DeathRows(pub RefCell<HashMap<i64, Vec<(Name, Name)>>>);

/// A case's fight whose end does not end the round's combat phase: other boards fight on. World::combats_all_over.
#[derive(Default)]
pub struct OthersFight(pub Cell<bool>);

/// The round subsystem's delegates (World::listen_phase): a phase's EXITED / ENTERED delegate is the base plus the
/// phase.
pub const DELEGATE_ROUND_EXITED: i64 = 1;
pub const DELEGATE_STAGE_EXITED: i64 = 2;
pub const DELEGATE_STAGE_ENTERED: i64 = 3;
pub const DELEGATE_ROUND_ENTERED: i64 = 4;
pub const DELEGATE_CHANGE: i64 = 5;
/// The frame, float(1/30) s, which the clock (a double) adds up. A hair over 1/30 (1.2e-9 s), so a phase or a wait of N frames
/// is over in the Nth frame at any clock; the double 1/30 ends some 1e-13 s to either side of it.
pub const FRAME: f64 = (1.0f32 / 30.0) as f64;
pub const DELEGATE_PHASE_EXITED: i64 = 100;
pub const DELEGATE_PHASE_ENTERED: i64 = 200;

/// A constant name, interned once.
#[macro_export]
macro_rules! n {
    ($s:expr) => {{
        static N: std::sync::OnceLock<$crate::value::Name> = std::sync::OnceLock::new();
        *N.get_or_init(|| $crate::value::Name::new($s))
    }};
}

pub type Callback0 = Box<dyn FnMut(&World)>;

/// A timer's "cleared" flag. It remembers which clear it was (of all the clears made on this thread): the pending set's
/// freed places are taken again last freed first (World::new_timer).
#[derive(Default)]
pub struct ClearMark(Cell<u64>);

impl ClearMark {
    pub fn get(&self) -> bool {
        self.0.get() != 0
    }
    pub fn set(&self, cleared: bool) {
        thread_local!(static CLEARS: Cell<u64> = const { Cell::new(0) });
        if !cleared {
            self.0.set(0);
        } else if self.0.get() == 0 {
            CLEARS.with(|c| {
                c.set(c.get() + 1);
                self.0.set(c.get());
            });
        }
    }
}

pub struct Timer {
    pub time: Cell<f64>,
    pub f: RefCell<Option<Callback0>>,
    pub period: Cell<f64>,
    pub dead: ClearMark,
    /// bMaxOncePerFrame (K2_SetTimerDelegate's argument): a looping timer that fell behind runs once in a tick, its expiry
    /// still moving by every period missed
    pub once: Cell<bool>,
    /// the object a script's timer calls (its delegate's): once that is destroyed the delegate is no longer bound, so the timer
    /// runs nothing more and a looping one is not armed again
    pub object: RefCell<Weak<Obj>>,
    /// the frame it was set in
    pub born: Cell<i64>,
    /// a periodic effect's tick (asc.rs set_period_timer)
    pub periodic: Cell<bool>,
    /// in the timer manager's pending set (set before its tick this frame): `time` is then the delay, not a time
    pub pending: Cell<bool>,
    /// a periodic effect's (its target's owner, the effect's class): a tie with other due timers is broken by the case's order
    /// of the periodic executions (TickOrder)
    pub key: RefCell<Option<(Name, Name)>>,
    /// a periodic effect's tick: its effect's handle (grows with the application), against the case's effect numbers when two
    /// tied timers share a name (World::pop_tied)
    pub rank: Cell<i64>,
    /// what its last run did first (the first effect applied: target, class), its name for the case's tie order when it has no
    /// key (an ability task's timer)
    pub label: RefCell<Option<(Name, Name)>>,
    /// a delay's or a repeating task's: the unit whose ability waits and the ability (TaskBase::unit_and_ability), for the
    /// case's tie order before its first run has given it a name (World::pop_tied)
    pub setter: RefCell<Option<(Name, ObjRef)>>,
    /// a tick that runs on from planning in a case's fight (fight_play, the ManaPerSecond ticks): its expiry is known only to
    /// lie between two times, from the frames the case has its runs in; how far they are from `time` (at most 0 and at least 0;
    /// an exact expiry: both 0). Its place among the timers of that stretch is the case's
    pub loose: Cell<(f64, f64)>,
}

/// The tie-order name of an effect's duration end (asc::arm_duration's timer; a case names a timer run whose first act is an
/// effect's removal the same way): (the target, the effect's class + this). Apart from the effect's own period timer, named
/// (target, class).
pub const EXPIRE_SUFFIX: &str = "!expire";

/// The tie-order name of a timer that brings an effect into force some time into its phase (asc::phase_wait), and of a case's
/// timer run whose first act is a change of an attribute: (the unit, this + the attribute's name).
pub const ATTRIBUTE_RUN: &str = "attribute ";

/// The case's order of the fight's periodic executions by its frame, and the frame the fight is in (fight_play::run sets it
/// before each step). Empty for a match and for a case without that order.
#[derive(Default)]
pub struct TickOrder {
    pub by_frame: RefCell<HashMap<i64, Vec<(Name, Name, Cell<bool>)>>>,
    /// the timer popped last was placed by a run of the case, which is taken with it
    pub placed: Cell<bool>,
    /// ... and that run's place in its frame's list
    pub placed_at: Cell<usize>,
    /// the last duration check answered "not over yet" (asc::check_duration)
    pub not_over: Cell<bool>,
    /// beside by_frame, each run's effect number where the case gives one (it grows with the effects' application, so it tells
    /// apart the runs of two effects of one name on one unit), else 0
    pub ids: RefCell<HashMap<i64, Vec<i64>>>,
    /// beside by_frame, whom each run's first effect went to, where the run bears its giver's name; else ""
    pub targets: RefCell<HashMap<i64, Vec<Name>>>,

    /// the teams whose army refreshes at the start of a frame (the case's "army_refreshes": an actor made for it from outside
    /// the fight), by frame; taken out as they run
    pub refreshes: RefCell<HashMap<i64, Vec<i64>>>,
    /// effects applied from outside the fight at the start of a frame (the case's "foreign_effects": an augment of a player not
    /// in the fight reaching its units), by frame: (target key, effect class, level); taken out as made
    pub foreign: RefCell<HashMap<i64, Vec<(Name, Name, f64)>>>,

    /// casts on other boards that an augment of this one hears, by frame (carried.rs casts_elsewhere): its team, the caster's
    /// ManaMax, behind this board's update of the frame or before it
    pub casts: RefCell<HashMap<i64, Vec<(i64, f64, bool)>>>,

    /// the case's projectile spawns by frame ("proj_spawns"): (owner, the projectile's number in the case, taken), in their
    /// order; a projectile takes its owner's next untaken one at its spawn (ProjectileN::rec_id)
    pub spawns: RefCell<HashMap<i64, Vec<(Name, u64, Cell<bool>)>>>,
    /// the case's projectile begin overlaps by frame ("overlap_order"): (the projectile's owner, the actor it began to overlap,
    /// taken), in their order
    pub overlaps: RefCell<HashMap<i64, Vec<(Name, Name, Cell<bool>)>>>,
    /// the case's pairs "end, then begin" of one actor on one projectile inside one frame, by frame ("overlap_flickers"): (the
    /// projectile's number, the actor); used only under FC_FLICKER (ProjectileN::take_flickers)
    pub flickers: RefCell<HashMap<i64, Vec<(u64, Name)>>>,
    /// the begin and end overlaps of each of the case's projectile numbers, in their order ("overlap_events"): (frame, the
    /// actor, begin); ProjectileN::game_order rebuilds the list from them
    pub ovl: RefCell<HashMap<u64, Vec<(i64, Name, bool)>>>,
    /// the begins among them by frame: (the projectile's number, the actor, taken), in their order
    pub meets: RefCell<HashMap<i64, Vec<(u64, Name, Cell<bool>)>>>,
    /// the ends among them by frame: (the projectile's number, the actor), in their order
    pub partings: RefCell<HashMap<i64, Vec<(u64, Name)>>>,
    /// begins of the engine's flights that have no row there (touches_not_recorded)
    pub unmet: RefCell<Vec<Unmet>>,
    pub cur: Cell<i64>,
    /// the name of each of the case's projectile numbers ("proj_names"), and the movement handler's list as it changed in the
    /// case ("move_lists", cut to the fight's units and projectiles): (frame index, owners)
    pub proj_names: RefCell<HashMap<u64, Name>>,
    pub move_lists: RefCell<Vec<(i64, Vec<Name>)>>,
    /// the order the fight's ability systems act in, as it changed in the case ("system_order"): (the frame it holds after,
    /// owners)
    pub system_order: RefCell<Vec<(i64, Vec<Name>)>>,
    /// the case's name each projectile took (by its engine key), for the order of later joins
    pub rec_names: RefCell<HashMap<Name, Name>>,
    /// by frame, whose turns the case's rows may show, in the walk's order ("walk_rows")
    pub turns: RefCell<HashMap<i64, Vec<Turn>>>,
    /// what the case's lists and arrivals say of who stands before whom in the movement list
    pub told: RefCell<ToldOrder>,
    /// by name, who holds its slot: which life of the actor
    pub slot_of: RefCell<HashMap<Name, Mover>>,
    /// by frame, a flight and an actor that crossed in the walk, and whether the flight's turn came first (told_order::crossed)
    pub crossed: RefCell<HashMap<i64, Vec<(u64, Name, bool)>>>,
}

/// A touch of a flight that the case does not have in that frame.
#[derive(Clone)]
pub struct Unmet {
    pub frame: i64,
    pub flight: u64,
    pub unit: Name,
    /// whose flight it is, and its projectile
    pub by: Name,
    pub what: Name,
    /// how deep the unit stood in it, in units of length (0: grazed on the way, or not in it at the step's end)
    pub depth: f64,
}

impl TickOrder {
    /// The order of the begin overlaps one overlap update of a projectile of `owner` found together (`keys`: the actors, in the
    /// board's order): the positions of `keys` in the order they are told. Unreal begins a component's new overlaps in the
    /// order its physics overlap query returned them (UPrimitiveComponent::UpdateOverlaps). Asked only where no way decides the
    /// order (a fire, a turn, a unit's own move, exact ties); without a case the order is the one the physics tree is walked in
    /// (overlap_tree). A case with overlap rows gives the frame's begins of that owner in its order, each actor its owner's
    /// next untaken row (an update with one begin takes its row too, so a later update of the same owner does not take it);
    /// actors without a row keep the board's order after them. None: no row of that owner this frame.
    pub fn order_begins(&self, owner: Name, keys: &[Name]) -> Option<Vec<usize>> {
        let all = self.overlaps.borrow();
        let list = all.get(&self.cur.get())?;
        if !list.iter().any(|x| x.0 == owner) {
            return None;
        }
        let mut ranked: Vec<(usize, usize)> = keys
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let j = list.iter().position(|x| x.0 == owner && x.1 == *k && !x.2.get());
                if let Some(j) = j {
                    list[j].2.set(true);
                }
                (j.unwrap_or(usize::MAX), i)
            })
            .collect();
        ranked.sort();
        Some(ranked.into_iter().map(|x| x.1).collect())
    }

    /// order_begins for a flight the case knows by its number: its own rows alone. By the owner's rows several flights of one
    /// owner that meet the same units in one frame would take each other's (Graves's five pellets each reach two units at once,
    /// and each hits the first it is told of). None: no row of that flight for any of them; then no other flight's row speaks
    /// for it either.
    pub fn order_begins_of(&self, flight: u64, keys: &[Name]) -> Option<Vec<usize>> {
        let all = self.meets.borrow();
        let list = all.get(&self.cur.get()).filter(|_| flight != 0)?;
        let place = |k: &Name| list.iter().position(|x| x.0 == flight && x.1 == *k && !x.2.get()).unwrap_or(usize::MAX);
        let mut ranked: Vec<(usize, usize)> = keys.iter().enumerate().map(|(i, k)| (place(k), i)).collect();
        ranked.sort();
        ranked.first().filter(|x| x.0 != usize::MAX)?;
        Some(ranked.into_iter().map(|x| x.1).collect())
    }

    /// The order of the flights (their numbers in the case) that ONE overlap update of a unit's own move begins together: the
    /// positions of `flights` in the order they are told. As in order_begins it is the physics query's order; each flight
    /// stands at its first begin of this unit in the frame not yet told (flight_met); one without a row keeps its place after
    /// them. The order counts: a hit that lowers Magic Resist changes what the next one does.
    pub fn order_met(&self, unit: Name, flights: &[u64]) -> Vec<usize> {
        let all = self.meets.borrow();
        let list = all.get(&self.cur.get()).map(Vec::as_slice).unwrap_or_default();
        let mut order: Vec<usize> = (0..flights.len()).collect();
        order.sort_by_key(|&i| list.iter().position(|x| x.0 == flights[i] && x.1 == unit && !x.2.get()).unwrap_or(usize::MAX));
        order
    }

    /// The flights (their numbers in the case) whose overlaps with a unit end as its collision goes off, in the order they are
    /// told. The unit's list has each end's hole filled by its last entry, areas of other boards and of earlier rounds among
    /// them, which one board alone lacks, so the frame's rows of the case stand in its places. A flight without a row keeps its
    /// own. The order counts where a unit in two Evenshroud areas dies: the sunder held out of force goes first, so it never
    /// steps in for the other.
    pub fn order_left(&self, unit: Name, flights: &mut [(u64, Name)]) {
        let all = self.partings.borrow();
        let list = all.get(&self.cur.get()).map(Vec::as_slice).unwrap_or_default();
        let row = |f: u64| list.iter().position(|x| f != 0 && x.0 == f && x.1 == unit);
        let mut known: Vec<(usize, usize)> = flights.iter().enumerate().filter_map(|(i, x)| Some((row(x.0)?, i))).collect();
        let places: Vec<usize> = known.iter().map(|x| x.1).collect();
        known.sort();
        let told: Vec<(u64, Name)> = known.iter().map(|x| flights[x.1]).collect();
        for (i, x) in places.into_iter().zip(told) {
            flights[i] = x;
        }
    }

    /// This flight's begin of this unit is told: its row is taken. false: the case tells of begins, but has no row of it left
    /// in this frame.
    pub fn flight_met(&self, flight: u64, unit: Name) -> bool {
        let meets = self.meets.borrow();
        if let Some(x) = meets.get(&self.cur.get()).and_then(|l| l.iter().find(|x| x.0 == flight && x.1 == unit && !x.2.get())) {
            x.2.set(true);
            return true;
        }
        meets.is_empty()
    }

    /// The touches of flights known by their number that the case does not have in their frame, each with the frame nearest to
    /// it in which the case has that flight begin that unit, if that is within 3 frames (a number can stand for many flights in
    /// a fight). The third: since when the case has the unit inside at that moment (the engine's flight left it and came back).
    pub fn touches_not_recorded(&self) -> Vec<(Unmet, Option<i64>, Option<i64>)> {
        let rows = self.ovl.borrow();
        let inside = |x: &Unmet| rows.get(&x.flight)?.iter().filter(|r| r.1 == x.unit && r.0 <= x.frame).last().filter(|r| r.2).map(|r| r.0);
        let near = |x: &Unmet| rows.get(&x.flight)?.iter().filter(|r| r.2 && r.1 == x.unit && (r.0 - x.frame).abs() <= 3).map(|r| r.0).min_by_key(|f| (f - x.frame).abs());
        self.unmet.borrow().iter().map(|x| (x.clone(), near(x), inside(x))).collect()
    }
}
crate::ext_obj!(Timer, "timer");

impl Timer {
    /// Its script object is destroyed: the delegate is not bound any more.
    fn unbound(&self) -> bool {
        self.object.borrow().upgrade().is_some_and(|o| matches!(o.props().get(&n!("@destroyed")), Some(Value::Bool(true))))
    }
}

/// The timer manager, as Unreal's FTimerManager: its own clock (+= the frame's delta as a float, at its tick), a binary heap of
/// active timers compared on their expiry time only (TArray's HeapPush / HeapPop: timers due together come out in the heap's
/// own order), and a pending set: timers set while the manager has not ticked this frame (in the tick groups, the latent pass,
/// inside timer callbacks) join the heap after its firing loop, their delay added to its clock then.
fn heap_up(v: &mut [Rc<Timer>], mut i: usize) {
    while i > 0 {
        let p = (i - 1) / 2;
        if v[p].time.get() <= v[i].time.get() {
            break;
        }
        v.swap(p, i);
        i = p;
    }
}
fn heap_down(v: &mut [Rc<Timer>], mut i: usize) {
    let n = v.len();
    loop {
        let l = 2 * i + 1;
        if l >= n {
            break;
        }
        let r = l + 1;
        let c = if r < n && v[r].time.get() <= v[l].time.get() { r } else { l };
        if v[i].time.get() <= v[c].time.get() {
            break;
        }
        v.swap(i, c);
        i = c;
    }
}

/// Who holds a place in the world's set of switched-on tick functions (World::tick_places): an ability system with
/// ticking tasks, or a projectile (by its key).
#[derive(Clone)]
pub enum TickKey {
    Asc(Rc<crate::asc::AscN>),
    Flight(Name),
    /// a function of the world, the mode or the tick subsystem that never leaves the set (World::tick_places_of_a_match)
    Fixed,
}

/// Whose ability system keeps its place in a match's set from the start (World::tick_keep): an army's own, its trait's of this
/// data, or its first unit's.
enum Kept {
    Army(ObjRef),
    Trait(ObjRef, Name),
    FirstUnit(ObjRef),
}

impl PartialEq for TickKey {
    fn eq(&self, o: &TickKey) -> bool {
        match (self, o) {
            (TickKey::Asc(a), TickKey::Asc(b)) => Rc::ptr_eq(a, b),
            (TickKey::Flight(a), TickKey::Flight(b)) => a == b,
            _ => false,
        }
    }
}

/// What runs every frame of its own accord (tasks that tick, projectiles, timelines).
pub trait Ticker {
    fn ticking(&self) -> bool;
    fn late(&self) -> bool {
        false
    }
    fn born(&self) -> i64 {
        0
    }
    /// the frame it was started in during the timeline pass, else -1 (a timeline: World::tick holds one whose owner's component
    /// was not in the Chrono list at the pass start)
    fn pass_born(&self) -> i64 {
        -1
    }
    /// the unit whose timeline component holds it (a timeline: its source actor), for the pass order
    fn owner(&self) -> Option<Name> {
        None
    }
    /// what it is, for debug prints (a timeline: its ChronoDef)
    fn label(&self) -> String {
        String::new()
    }
    /// its state for a diagnostic print (FC_PROJ: a projectile's place, radius and overlaps)
    fn debug(&self) -> String {
        String::new()
    }
    /// A move of a unit's TFTMovementComponent (a grid step, a timeline's movement part): that unit. It is updated
    /// in the movement handler's walk (TG_PrePhysics, World::move_slots), not in the tasks pass.
    fn mover(&self) -> Option<Name> {
        None
    }
    /// A projectile: its flight is a move of its own movement component (updated in the movement handler's walk, reading the
    /// places actors had before the walk), its arrival test its actor tick (TG_PrePhysics), after the handler (World::tick).
    fn pre_physics(&self) -> bool {
        false
    }
    /// A pre_physics ticker's own tick function in the set of switched-on ones (TickKey::Flight)
    fn tick_key(&self) -> Option<Name> {
        None
    }
    /// A pre_physics ticker's actor tick, after the movement handler (its `tick` is its flight's move update, in the
    /// handler's walk)
    fn actor_tick(&self, _w: &World) {}
    /// a timeline: its owner's timeline component ends (World::timelines_end)
    fn component_ends(&self, _w: &World) {}

    fn tick(&self, w: &World, dt: f64);
}

/// A projectile's collision while it is on (query only from its fire, off at its stop): it is tested when its flight's evaluate
/// moves it and when a unit's evaluate moves that unit (World::tick's ActorTransforms walk, World::unit_placed).
pub trait OverlapShape {
    /// its slot in the ActorTransforms walk: its shape and root move, its overlaps are told, a move that is over lands
    fn evaluated(&self, w: &World);
    /// does its shape, where it stands, meet the unit where that stands now (what the unit's own query finds)
    fn meets(&self, w: &World, unit: &ObjRef) -> bool;
    /// a unit stands somewhere else now: does it leave this shape, where it stands
    fn unit_ends(&self, w: &World, unit: &ObjRef);
    /// ... or come into it
    fn unit_begins(&self, w: &World, unit: &ObjRef);
    /// it is out of the world (back in its pool): it leaves the movement list
    fn gone(&self) -> bool;
    /// in a case's fight: the number of the case's projectile it plays (ProjectileN::rec_id), 0 for none
    fn record_id(&self) -> u64 {
        0
    }
    /// the unit's collision was switched off (SetActorEnableCollision(false)): an overlap with it ends now
    fn collision_off(&self, _w: &World, _unit: &ObjRef) {}
}

/// What one overlap update ends and what it begins, each in the order it is told (Unreal's
/// UPrimitiveComponent::UpdateOverlapsImpl): `old` is the component's list, `new` what the fresh query found. `old` is walked
/// from its front while `new` holds anything: an entry found again leaves both lists by RemoveAtSwap (the last entry moves into
/// its place) and the same place is looked at again. What is left of `old` is ended, in the order that leaves it (with [1
/// stays, 2 leaves, 3 leaves]: 3, 2), then what is left of `new` is begun.
pub fn overlap_diff<T: PartialEq>(mut old: Vec<T>, mut new: Vec<T>) -> (Vec<T>, Vec<T>) {
    let mut i = 0;
    while i < old.len() && !new.is_empty() {
        match new.iter().position(|x| *x == old[i]) {
            Some(j) => {
                new.swap_remove(j);
                old.swap_remove(i);
            }
            None => i += 1,
        }
    }
    (old, new)
}

impl World {
    /// A unit's collision switched off (TFTActorSubsystem::ActorCollisionDisable, GA_Death_C): every flight overlapping it ends
    /// that overlap at once. As with Unreal's AActor::SetActorEnableCollision, the unit's root then updates its overlaps with
    /// its query collision off, which ends every overlap it holds, and the other side's end event fires inside the call. The
    /// flights end in the order of the unit capsule's own overlap list (World::unit_overlap_begin / _end: appended at a begin,
    /// the last entry into the hole at an end).
    /// The order matters to scripts that keep the flight in a shared temporary variable: a killing bandage of Amumu's that is
    /// told its end here is the one the arrival's stun asks for its target.
    pub fn collision_off(&self, unit: &ObjRef) {
        // it stays off (nothing begins on the unit any more), and one waiting to have it back waits no longer
        unit.set(n!("@no_collision"), Value::Bool(true));
        self.part::<CollisionWaits>("collision waits").0.borrow_mut().retain(|u| !Rc::ptr_eq(u, unit));
        // with the query collision off the component ends the overlaps it holds walking a copy of its OverlappingComponents
        // forwards; that list gets each begin appended and each end swap-removed. The order decides which flight's
        // OnEndOverlap is told last: a script's shared temporary holds that one (GA_Xayah19_Spell destroys the last-ended
        // feather). The flights not in the list (none should be) are told after it, in the registry's order.
        let listed: Vec<Name> = self.part::<UnitOverlaps>("unit overlaps").0.borrow().get(&(Rc::as_ptr(unit) as usize)).cloned().unwrap_or_default();
        let shapes: Vec<(Name, Rc<dyn OverlapShape>)> = self.overlap_shapes.borrow().iter().filter_map(|(k, s)| s.upgrade().map(|s| (*k, s))).collect();
        let address = |k: &Name| shapes.iter().find(|x| x.0 == *k).map_or(0, |x| x.1.record_id());
        let mut left: Vec<(u64, Name)> = listed.iter().map(|k| (address(k), *k)).collect();
        if let Some(key) = asc::actor_ext(unit).and_then(|e| e.actor().map(|a| a.key)) {
            self.part::<TickOrder>("tick order").order_left(key, &mut left);
        }
        let listed: Vec<Name> = left.into_iter().map(|x| x.1).collect();
        for k in &listed {
            if let Some((_, s)) = shapes.iter().find(|(kk, _)| kk == k) {
                s.collision_off(self, unit);
            }
        }
        for (k, s) in &shapes {
            if !listed.contains(k) {
                s.collision_off(self, unit);
            }
        }
    }

    /// TFTActorSubsystem::ActorCollisionEnable: an actor there and not pooled waits for its collision until the actor
    /// subsystem's next tick (collisions_back). No script of 19.2 calls it on one that lives.
    pub fn collision_on(&self, unit: &ObjRef) {
        let waits = self.part::<CollisionWaits>("collision waits");
        let mut waits = waits.0.borrow_mut();
        if !crate::natives_more::pooled(unit) && !waits.iter().any(|u| Rc::ptr_eq(u, unit)) {
            waits.push(unit.clone());
        }
    }

    /// The actor subsystem's tick, after the timers and before the round's and the combats': the waiting list is taken whole,
    /// and each on it still there has its collision on again, its overlaps beginning where it stands.
    fn collisions_back(&self) {
        let waits: Vec<ObjRef> = std::mem::take(&mut *self.part::<CollisionWaits>("collision waits").0.borrow_mut());
        for u in waits.iter().filter(|u| !crate::natives_more::pooled(u)) {
            if u.props_mut().shift_remove(&n!("@no_collision")).is_some() {
                if let Some(k) = asc::actor_ext(u).and_then(|e| e.actor().map(|a| a.key)) {
                    self.overlap_place.borrow_mut().remove(&k);
                }
                self.unit_placed(u);
            }
        }
    }

    /// A flight began overlapping a unit: the unit's capsule appends it (UnitOverlaps).
    pub fn unit_overlap_begin(&self, unit: &ObjRef, flight: Name) {
        let p = self.part::<UnitOverlaps>("unit overlaps");
        let mut m = p.0.borrow_mut();
        let l = m.entry(Rc::as_ptr(unit) as usize).or_default();
        if !l.contains(&flight) {
            l.push(flight);
        }
    }

    /// A unit of a case has these flights on its capsule's list in the case's order ("standing_areas"), before any the case
    /// does not name.
    pub fn unit_overlaps_in_order(&self, unit: &ObjRef, flights: &[Name]) {
        let p = self.part::<UnitOverlaps>("unit overlaps");
        let mut m = p.0.borrow_mut();
        if let Some(l) = m.get_mut(&(Rc::as_ptr(unit) as usize)) {
            l.sort_by_key(|k| flights.iter().position(|x| x == k).unwrap_or(usize::MAX));
        }
    }

    /// A flight's overlap with a unit ended: swap-removed from the unit's list (Unreal's RemoveAtSwap).
    pub fn unit_overlap_end(&self, unit: &ObjRef, flight: Name) {
        let p = self.part::<UnitOverlaps>("unit overlaps");
        let mut m = p.0.borrow_mut();
        if let Some(l) = m.get_mut(&(Rc::as_ptr(unit) as usize)) {
            if let Some(i) = l.iter().position(|x| *x == flight) {
                l.swap_remove(i);
            }
        }
    }
}

/// The phase-9 listeners that set the "this combat" counters back, by the ability system they belong to
/// (World::reset_at_combat; taken off by World::prune_made once their system is gone).
#[derive(Default)]
struct CombatCounters(RefCell<Vec<(Weak<AscN>, Rc<dyn Fn(&World, i64, i64)>)>>);

/// No army has it yet (World::stands_loose).
pub fn is_loose(u: &ObjRef) -> bool {
    u.props().get(&n!("@loose")).is_some_and(|v| v.truthy())
}

/// The actors whose collision comes back at the actor subsystem's next tick (World::collision_on).
#[derive(Default)]
struct CollisionWaits(RefCell<Vec<ObjRef>>);

/// Each unit's capsule's overlapping flights in Unreal's OverlappingComponents order (by the unit's address).
#[derive(Default)]
pub struct UnitOverlaps(pub RefCell<std::collections::HashMap<usize, Vec<Name>>>);

/// A unit's root: its place, its height above the board, the way it faces.
#[derive(Clone, Copy, PartialEq)]
struct Root {
    pos: (f64, f64),
    z: f64,
    forward: (f64, f64, f64),
    tilt: Option<crate::capsule::Quat>,
    /// its rotation to the last bit; an evaluate's, not yet written: the quaternion alone counts
    turn: crate::rotation::Turn,
}

/// Unreal's KINDA_SMALL_NUMBER, a float: for a place in its unit, for a rotation in degrees
const ROOT_STEP: f64 = 1e-4f32 as f64;

/// Is this place another one than the present for a root's setter?
pub(crate) fn moved_from(new: [f64; 3], old: [f64; 3]) -> bool {
    new.iter().zip(old).any(|(a, b)| (a - b).abs() > ROOT_STEP)
}

/// ... and are these angles (pitch, yaw, roll in radians) others, the short way round?
pub(crate) fn turned_from(new: [f64; 3], old: [f64; 3]) -> bool {
    new.iter().zip(old).any(|(a, b)| wrap_angle((a - b) % std::f64::consts::TAU).abs().to_degrees() > ROOT_STEP)
}

impl Root {
    fn of(a: &ActorN) -> Root {
        Root { pos: a.pos.get(), z: a.pos_z.get(), forward: a.forward.get(), tilt: a.tilt.get(), turn: a.root_turn() }
    }
    fn put(&self, a: &ActorN) {
        a.pos.set(self.pos);
        a.pos_z.set(self.z);
        a.forward.set(self.forward);
        a.tilt.set(self.tilt);
        a.turn.set(Some((self.turn, self.forward, self.tilt)));
    }
    /// The turn the write makes of an evaluate that wants `q`, when that is one angle of the rotator more than ROOT_STEP off.
    fn turned(&self, q: crate::capsule::Quat) -> Option<crate::rotation::Turn> {
        let (a, flat) = (self.turn.q, |q: crate::capsule::Quat| q[0] == 0.0 && q[1] == 0.0);
        if a == q {
            return None; // (the root's cache knows that one, and its angles)
        }
        // (two yaws less than 9e-7 apart: the angles need not be worked out)
        if flat(a) && flat(q) && (a[2] * q[2] + a[3] * q[3]).abs() > 1.0 - 1e-13 {
            return None;
        }
        let t = crate::rotation::Turn::written(q);
        crate::rotation::apart(t.at, self.turn.at, ROOT_STEP).then_some(t)
    }
}

/// A height in the world's numbers: lifts above the board go in and one comes out, `f` has heights. The board lies at 8.1, so a
/// leap can end at 8.100000000000001 and stay there, and who stands at that very height is nearer than who stands at 8.1. (8.1
/// comes off a height and goes on again without a loss.)
pub fn in_world<const N: usize>(lifts: [f64; N], f: impl FnOnce([f64; N]) -> f64) -> f64 {
    let board = crate::natives_board::BOARD_Z;
    f(lifts.map(|z| board + z)) - board
}

/// A place and a lift moved by the way to another (chrono::moved_by_difference).
pub fn moved(from: ((f64, f64), f64), to: ((f64, f64), f64)) -> ((f64, f64), f64) {
    let [x, y, _] = crate::chrono::moved_by_difference([from.0 .0, from.0 .1, 0.0], [to.0 .0, to.0 .1, 0.0]);
    ((x, y), in_world([from.1, to.1], |[a, b]| a + (b - a)))
}

/// What a unit's root takes of an evaluate that wants it at `to`, as Unreal's SetActorTransform does it (which moves by the way
/// from where it stands): nothing while no axis of the place is more than 1e-4 off and no angle more than 1e-4 degrees; else
/// the place, and the rotation when that is what differs. So a unit whose leap ended a last bit beside its hex stays there
/// through the teleport onto the hex, until it turns; that bit can decide who is nearer.
fn root_takes(a: &ActorN, old: &Root, to: &Root) -> Root {
    let stays = (to.pos, to.z) == (old.pos, old.z);
    let near = |p: &((f64, f64), f64)| (p.0 .0 - old.pos.0).abs() <= ROOT_STEP && (p.0 .1 - old.pos.1).abs() <= ROOT_STEP && (p.1 - old.z).abs() <= ROOT_STEP;
    // (no new place in this evaluate: the layers' last one, which the root did not take)
    let want = a.rest.take().filter(|r| stays && near(r)).unwrap_or((to.pos, to.z));
    let ((x, y), z) = moved((old.pos, old.z), want);
    let same = |r: &((f64, f64), f64)| (r.0 .0 - x).abs() < 1e-8 && (r.0 .1 - y).abs() < 1e-8 && (r.1 - z).abs() < 1e-8;
    let ((x, y), z) = a.recorded_end.take().filter(same).unwrap_or(((x, y), z));
    let turned = old.turned(to.turn.q);
    let mut new = *old;
    if turned.is_some() || !near(&((x, y), z)) {
        (new.pos, new.z) = ((x, y), z);
    } else if want != (old.pos, old.z) {
        a.rest.set(Some(want));
    }
    if let Some(t) = turned {
        (new.forward, new.tilt, new.turn) = (forward_of_turn(t.q), (!crate::capsule::is_flat(t.q)).then_some(t.q), t);
    }
    new
}

/// The way a unit turned so faces on the board: its forward, a tilted one's way along the ground.
fn forward_of_turn(q: crate::capsule::Quat) -> (f64, f64, f64) {
    if crate::capsule::is_flat(q) {
        return crate::rotation::forward(q);
    }
    let y = crate::capsule::yaw(q);
    (y.cos(), y.sin(), 0.0)
}

/// An evaluate of the unit's location layers has it at `pos`, `z` above the board (root_takes). In the walk's updates the place is
/// only worked out; it is written at the unit's slot.
pub(crate) fn root_place(a: &ActorN, pos: (f64, f64), z: f64) {
    a.rest.set(None);
    if a.updating.get() {
        a.pos.set(pos);
        a.pos_z.set(z);
        return;
    }
    let old = Root::of(a);
    root_takes(a, &old, &Root { pos, z, ..old }).put(a);
}

/// The same of its rotation layers.
fn root_turn(a: &ActorN, q: crate::capsule::Quat) {
    let old = Root::of(a);
    let to = Root { forward: forward_of_turn(q), tilt: (!crate::capsule::is_flat(q)).then_some(q), turn: crate::rotation::Turn { q, at: old.turn.at }, ..old };
    if a.updating.get() { to } else { root_takes(a, &old, &to) }.put(a);
}

/// A unit's transform at a moment (World::hold_transforms).
pub(crate) struct Transform {
    unit: ObjRef,
    key: Name,
    pos: (f64, f64),
    pos_z: f64,
    forward: (f64, f64, f64),
    tilt: Option<crate::capsule::Quat>,
    turn: crate::rotation::Turn,
}

impl Transform {
    pub(crate) fn of(u: &ObjRef) -> Option<Transform> {
        let e = asc::actor_ext(u)?;
        let a = e.actor()?;
        Some(Transform { unit: u.clone(), key: a.key, pos: a.pos.get(), pos_z: a.pos_z.get(), forward: a.forward.get(), tilt: a.tilt.get(), turn: a.root_turn() })
    }
    fn root(&self) -> Root {
        Root { pos: self.pos, z: self.pos_z, forward: self.forward, tilt: self.tilt, turn: self.turn }
    }
    /// This unit's with another root.
    fn with(self, r: Root) -> Transform {
        Transform { pos: r.pos, pos_z: r.z, forward: r.forward, tilt: r.tilt, turn: r.turn, ..self }
    }
    fn same(&self, o: &Transform) -> bool {
        self.pos == o.pos && self.pos_z == o.pos_z && self.forward == o.forward && self.tilt == o.tilt
    }
    /// This transform over `old`, which stands: what was written meanwhile (a teleport, a new turn) stays.
    fn put_over(&self, old: &Transform) {
        let Some(e) = asc::actor_ext(&self.unit) else { return };
        let a = e.actor().unwrap();
        if a.pos.get() == old.pos {
            a.pos.set(self.pos);
        }
        if a.pos_z.get() == old.pos_z {
            a.pos_z.set(self.pos_z);
        }
        if a.forward.get() == old.forward && a.tilt.get() == old.tilt {
            a.forward.set(self.forward);
            a.tilt.set(self.tilt);
            a.turn.set(Some((self.turn, self.forward, self.tilt)));
        }
    }
    fn put(&self) {
        if let Some(e) = asc::actor_ext(&self.unit) {
            let a = e.actor().unwrap();
            a.pos.set(self.pos);
            a.pos_z.set(self.pos_z);
            a.forward.set(self.forward);
            a.tilt.set(self.tilt);
            a.turn.set(Some((self.turn, self.forward, self.tilt)));
        }
    }
}

/// The waiting list of the armies to refresh and whether a call is working it off (World::refresh_army).
#[derive(Default)]
struct ArmyRefreshes {
    waiting: RefCell<Vec<ObjRef>>,
    working: Cell<bool>,
}

/// A task waiting for a death (World::death_listeners).
pub trait DeathListener {
    fn heard(&self, w: &World, unit: &ObjRef, killer: &Value);
    /// The pre-death broadcast ("OnActorPreDeath", World::pre_death_listeners): heard before the dying unit gets
    /// Damage.Status.Dead. Only WaitForActorDeath and its kinds bind it.
    fn pre_heard(&self, _w: &World, _unit: &ObjRef, _killer: &Value) {}
    /// the unit it works for and its ability (TaskBase::unit_and_ability)
    fn works_for(&self) -> Option<(Name, ObjRef)> {
        None
    }
}

pub type MagnitudeFn = fn(&World, &Rc<SpecN>, Option<&Rc<AscN>>) -> Option<f64>;
pub type ExecuteFn = fn(&World, &ObjRef, &Rc<SpecN>, &Rc<AscN>);
pub type AppliedFn = fn(&World, &ObjRef, &Rc<SpecN>, &Rc<AscN>, Option<&Rc<Eff>>);
pub type RemovedFn = fn(&World, &ObjRef, &Rc<Eff>);

pub struct Group {
    pub tags: Vec<Name>,
    pub delays: Vec<Value>,
}

pub struct Config {
    pub groups: Vec<Group>,
    pub buffers: Vec<Value>,
}

pub struct World {
    pub image: Rc<Image>,
    pub vm: VmState,
    pub rand: RefCell<Box<dyn Rand>>,
    /// the fight's own number: a case's seed, or made of an engine match's stage, round and players (fight_play setup,
    /// engine_match)
    pub tie_salt: Cell<u64>,
    /// The log of the draws made with no given value (off when None): note_draw's kind (the native and its caller's class) with
    /// the army active at the draw (charms_match.rs in_ctx: the player whose call made it; None in a call for no one player).
    pub draws_seen: RefCell<Option<Vec<(Option<ObjRef>, String)>>>,
    /// TFT_TIE_FIXED=1: a periodic effect's tick keeps the order set at equal times
    pub tie_fixed: bool,
    /// The Chrono handler's list: one slot per unit whose timeline component is registered, (unit, removed-during-the-pass).
    /// The timeline pass walks it in slot order. A unit registers when a timeline of its starts (first free slot, else at the
    /// end) and leaves after its own update finds no timeline left (during the pass the slot is only marked and freed at the
    /// next pass's start).
    pub chrono_slots: RefCell<Vec<(Option<Name>, bool)>>,
    /// The Movement handler's list (TG_PrePhysics): one slot per movement component, (its actor, removed while the group is
    /// walked). A component joins at its begin play (the first free slot, else the end), whether or not it ever moves: a unit
    /// when it is made (units.rs build_unit), a projectile at its spawn; and leaves only as it is destroyed or given back to
    /// its pool (freed at once, or only marked while its group is walked). A standing or dead unit keeps its place: who steps,
    /// lands and is hit first in a frame follows the order the actors were made in.
    pub move_slots: RefCell<Vec<(Option<Name>, bool)>>,
    /// the movement handler's walk is running (World::tick)
    pub in_movement: Cell<bool>,
    /// the moves' completion events of this frame, delivered after every unit's update (the ActorTransforms group's evaluate),
    /// by unit in the order the walk listed them
    pub move_events: RefCell<Vec<(Name, Box<dyn FnOnce(&World)>)>>,
    /// the projectiles whose flight's move is in the movement handler's list, by key (OverlapShape), in the order they were
    /// registered. Which area a unit enters first when it enters several at once is up to its physics query, which is not
    /// followed here for flights (overlap_tree); this order is fixed, so that every run is the same.
    pub overlap_shapes: RefCell<crate::fx::IndexMap<Name, std::rc::Weak<dyn OverlapShape>>>,
    /// where each unit's capsule stood when it was last tested against the flights' shapes, by key (World::unit_placed)
    pub overlap_place: RefCell<HashMap<Name, (f64, f64, f64)>>,
    /// the movement handler's walk: the listed movers' places as their last evaluate left them (before this frame's
    /// updates), by key: a move following an actor reads its target there (World::walk_place)
    pub walk_old: RefCell<HashMap<Name, (f64, f64)>>,
    /// every board unit's facing before this frame's rotation updates (turn_units): what the frame's moves read of a
    /// target's facing (World::walk_forward)
    pub frame_fwd: RefCell<HashMap<Name, (f64, f64, f64)>>,
    /// the moves of this frame are being updated: no evaluate has written yet (walk_forward, walk_tilt)
    moves_updating: Cell<bool>,
    /// ... and the whole rotation of those whose root was tilted then
    frame_tilt: RefCell<HashMap<Name, crate::capsule::Quat>>,
    /// the units' transforms the walk has not written yet: (as the last evaluate left it, as this frame's update made it)
    /// (hold_transforms)
    held_transforms: RefCell<HashMap<Name, (Transform, Transform)>>,
    /// A case's Chrono list as it changed (world time, owners in order; fight_play use_record_tick_order). The list is the
    /// whole world's: units of the other boards take and free slots one board alone never sees, so where a case has the list
    /// the pass takes its order from it, the engine's own units not in it after, in slot order.
    pub chrono_record: RefCell<Vec<(f64, Vec<Name>)>>,
    /// A case's spawns (fight_play use_record_spawns): (data, the actor's key in the case, taken), in the order they were
    /// placed. An actor spawned during the fight (natives_more::spawn) takes the next untaken key of its data, so the case's
    /// lists keyed by its actors (the Chrono list above) place it.
    pub spawn_keys: RefCell<Vec<(Name, Name, bool)>>,
    /// The actor id of each of the case's spawns by its key: the target rule's last tie key (board::compare_main: the higher id
    /// wins); a spawn the case does not name takes the world's next
    pub spawn_ids: RefCell<HashMap<Name, i64>>,
    /// the unit whose timelines the pass is updating (FE_DEFER prints)
    pub chrono_cur: Cell<Option<Name>>,
    /// the unit whose timelines are updating went back to its pool (timelines_end)
    chrono_gone: Cell<bool>,
    /// TFTChronoSubsystem::PlayChrono's timelines by handle Id (natives_tft), for StopChrono / IsChronoActive
    pub chrono_handles: RefCell<HashMap<i64, Rc<crate::chrono::Player>>>,
    /// the last handle Id given out (natives_tft chrono_handle): Ids are never reused once their instance is gone
    pub chrono_next: Cell<i64>,
    /// What hears an army's refresh (told as refresh_army works off its waiting list): (the army, the handler; false = drop
    /// it). The target subsystem refreshes the registrations owned by the army or one of its units.
    pub army_refresh: RefCell<Vec<(ObjRef, Rc<dyn Fn(&World) -> bool>)>>,
    /// a case's setup (fight_play setup, until the board begins): the planning it stands in for already happened
    pub replay_setup: Cell<bool>,
    /// the players' controllers live in this world (each asks every new unit's camera turn). On for the engine's own matches;
    /// off for a fight played from a case
    pub player_controllers: Cell<bool>,
    /// the event stream's length (events::mark) when a board's fight phase began (Board::begin, before the change to it): the
    /// frame-0 boundary. The phase changes in the fight's start frame, before the combat starts; None outside a fight's start
    pub begin_mark: Cell<Option<u64>>,
    pub now: Cell<f64>,
    pub dt: Cell<f64>,
    pub frame: Cell<i64>,
    /// the frame's pre-Chrono tickers (`TG_PrePhysics`: flights, steps) are running: a timeline started here joins this frame's
    /// Chrono run list (built after `TG_PrePhysics`)
    pub before_timelines: Cell<bool>,
    /// the frame's timeline pass is running (tick): a timeline started now joins it (chrono.rs Player::start)
    pub in_timelines: Cell<bool>,
    pub in_timers: Cell<bool>,
    pub timers_done: Cell<bool>,
    /// every draw must be a given one (draw_audit.rs): one made by the world's own generator is flagged and stops the fight
    pub draw_strict: Cell<bool>,
    /// draws made by the world's own generator (World::rand, rand_raw): the draw counters (draw_audit::counts)
    pub own_draws: Cell<u64>,
    pub running: RefCell<Option<Rc<Timer>>>,
    pub phase: Cell<i64>,
    pub phase_start: Cell<f64>,
    /// The current phase's EndTime: its start plus the phase's Duration in the phases asset.
    pub phase_end: Cell<f64>,
    /// a case's arrival end ("arrival_end"): set_phase uses it for the arrival in place of its own now + duration, and counts
    /// how far its own was (ARRIVAL_END_DIFF)
    pub recorded_arrival_end: Cell<Option<f64>>,
    /// Duration of each ETFTPhaseType in DA_Phases_Combat (the combat round's phases asset).
    pub phase_durations: RefCell<HashMap<i64, f64>>,
    /// The round subsystem's delegates and who is bound to each, in binding order: (delegate, listener). See
    /// set_phase for the delegates and their order.
    pub phase_listeners: RefCell<HashMap<i64, Rc<Multicast<dyn Fn(&World, i64, i64)>>>>,
    /// Post-phase hooks run at the end of `World::set_phase` after entry delegates and tag updates complete.
    pub(crate) post_phase: RefCell<Vec<Rc<dyn Fn(&World, i64, i64)>>>,
    /// the round subsystem's tick stands before the combat update among the tickables, else after it; the places follow the
    /// registration and never change. Set by who drives the fights: engine_match.rs EngineFight::first_update_in_start_frame,
    /// fight_play.rs for a case.
    pub round_tick_first: Cell<bool>,
    pub overtime: Cell<bool>,
    /// OnOvertimeStart / OnOvertimeEnd: the tasks bind both at once, so one list stands for both.
    pub overtime_listeners: ScriptMulticast,
    overtime_effect: RefCell<HashMap<Name, bool>>,
    /// the units bound to the time passed in overtime (bind_overtime), in the order they bound
    overtime_bound: RefCell<Vec<std::rc::Weak<asc::AscN>>>,
    /// whether an effect class has a magnitude that follows the stage or the round (refresh_stage_effects)
    stage_effect: RefCell<HashMap<Name, bool>>,
    /// how many aggregator batches are open (one counter for the whole world), and the attributes noted meanwhile, in order
    /// (asc.rs batch_open, AscN::recompute)
    pub agg_batch: Cell<u32>,
    pub agg_noted: RefCell<Vec<(Rc<AscN>, Name)>>,
    pub counts_targeters: RefCell<HashMap<Name, bool>>,
    pub stage: Cell<i64>,
    pub round: Cell<i64>,
    pub subsystems: RefCell<crate::fx::IndexMap<Name, ObjRef>>,
    pub boards: RefCell<Vec<Rc<Board>>>,
    pub actors: RefCell<Vec<ObjRef>>,
    /// the timer manager's active heap (heap_up / heap_down), its pending set and its clock (InternalTime)
    timers: RefCell<Vec<Rc<Timer>>>,
    pending_timers: RefCell<Vec<Rc<Timer>>>,
    pub timer_clock: Cell<f64>,
    /// the scripts' latent actions, waiting for the end of a frame (latent.rs)
    pub latents: RefCell<crate::latent::Latents>,
    pub tickers: RefCell<Vec<Rc<dyn Ticker>>>,
    /// Tick functions added while the tick groups run: Unreal's RunTickGroup releases the "newly spawned" group after the group
    /// that added them, again while more appear (up to 101 times). The engine runs them after the timeline pass, in the order
    /// added.
    pub newly_spawned: RefCell<Vec<Box<dyn FnOnce(&World)>>>,
    /// Tick functions added outside the tick groups (latent pass, timers, the combat update, setup): their first tick is in
    /// their own group (a projectile: TG_PrePhysics) of the next frame; the engine runs them after the movement handler's
    /// groups, before the projectiles' arrival tests (the tick subsystem's functions stand on lower places of the world's set
    /// than any flight's: tick_places_of_a_match).
    pub next_pre_physics: RefCell<Vec<Box<dyn FnOnce(&World)>>>,
    /// true while the tick groups run (the movement, tasks and timeline passes and the newly spawned pass after them)
    pub in_tick_groups: Cell<bool>,
    /// tick functions switched on after the frame's tick groups (by a latent action, a timer, the round's tick or the combat
    /// update): their first tick comes at the frame's very end (TG_LastDemotable), in the order they were switched on, again
    /// while more come (World::first_tick, run_late_group)
    pub late_group: RefCell<Vec<Box<dyn FnOnce(&World)>>>,
    /// a frame is running (World::tick, start_frame_update)
    pub in_frame: Cell<bool>,
    /// The set of switched-on tick functions: an array with holes, walked in the order of its places; `tick_free` its freed
    /// places, the last one freed taken first.
    pub tick_places: RefCell<Vec<Option<TickKey>>>,
    pub tick_free: RefCell<Vec<usize>>,
    /// what a case says of the waits for a later time of the fight (fight_play use_first_ticks)
    pub waits_told: RefCell<Option<crate::told_order::WaitsTold>>,
    /// where the Chrono pass stands in a match's set: an ability system on a lower place ticks before the timelines. None for a
    /// case's fight, whose set is not known: there the armies' systems tick before them, all others after.
    tick_chrono: Cell<Option<usize>>,
    /// the places of the systems that stand in the set from the match's start (World::tick_keep), until they switch on
    tick_kept: RefCell<Vec<(Kept, usize)>>,
    /// ability systems switched on in this frame's TG_PrePhysics: they tick at the end of TG_DuringPhysics
    tick_on_now: RefCell<Vec<Rc<crate::asc::AscN>>>,
    /// The handler of the tick subsystem's projectile group: World::handle_projectiles
    projectiles_handler: Cell<Option<fn(&World)>>,
    /// TG_DuringPhysics has begun (the armies' ability systems, the Chrono pass, the units')
    in_during: Cell<bool>,
    /// the combat subsystem is inside its update: every board's walk, removals, merge and end. An actor that joins a fight then
    /// waits for the merge (Board::joins)
    pub in_combat_update: Cell<bool>,
    /// how many times the garbage collector has run (Obj::is_collected), and the time since its last run (a float). It runs at
    /// the end of the world's tick once more than 75 s have gone by. Its clock starts at 0 with the match's world: the world's
    /// start counts as a run
    pub collections: Cell<u32>,
    /// the match's actors are being carried over to this world's (carry.rs): it is asked before an ability starts
    pub carrying: Cell<bool>,
    pub since_collection: Cell<f32>,
    pub seq: Cell<u64>,
    pub grid: BoardData,
    pub slots: Vec<Pt>,
    pub log: RefCell<Option<Box<dyn Fn(serde_json::Value)>>>,
    /// a case's setup looking at the fight phase for the case's numbers (fight_play::setup): the effects whose inhibition
    /// changed meanwhile; their abilities are reconciled when the view ends (asc::end_phase_view)
    pub phase_view: RefCell<Option<Vec<Rc<asc::Eff>>>>,
    pub death_listeners: RefCell<Vec<Rc<dyn DeathListener>>>,
    /// the "OnActorPreDeath" list: its own bind order and swap unbind, apart from the death list's (a task binds and unbinds
    /// both)
    pub pre_death_listeners: RefCell<Vec<Rc<dyn DeathListener>>>,
    pub launches: RefCell<HashMap<Name, i64>>,
    pub config: Config,
    pub phase_length: f64,
    pub overtime_length: f64,
    pub arrival_length: f64,
    /// a case's start of the fight on the world's clock and on the timers' (Board::begin_back)
    pub recorded_start: Cell<(Option<f64>, Option<f64>)>,
    pub statics: RefCell<HashMap<Name, Rc<asc::AbilityStatic>>>,
    pub custom_magnitudes: RefCell<HashMap<Name, MagnitudeFn>>,
    pub execute: RefCell<HashMap<Name, ExecuteFn>>,
    pub applied: RefCell<HashMap<Name, AppliedFn>>,
    pub removed: RefCell<HashMap<Name, RemovedFn>>,
    pub passive_components: RefCell<Vec<Name>>,
    /// state the engine's other parts keep in the world, by owner
    pub parts: RefCell<HashMap<&'static str, Rc<dyn Any>>>,
    /// every object made for this world: let go of at its end (they refer to each other in circles)
    made: RefCell<Vec<Weak<Obj>>>,
    /// this world's mark on its objects (Obj::world), another in every world of the process
    number: u32,
}

impl Drop for World {
    fn drop(&mut self) {
        let made = std::mem::take(&mut *self.made.borrow_mut());
        for w in made {
            if let Some(o) = w.upgrade() {
                // an ability system first: its effects and specs refer to other systems in circles
                if let Some(a) = crate::asc::asc_of(&o) {
                    crate::asc::release_asc(&a);
                }
                o.clear();
            }
        }
        for t in self.timers.borrow().iter().chain(self.pending_timers.borrow().iter()) {
            t.f.borrow_mut().take();
        }
        self.timers.borrow_mut().clear();
        self.pending_timers.borrow_mut().clear();
        // the pending delays too: each holds a timer whose callback refers back into the world's objects
        self.latents.borrow_mut().clear();
        self.tickers.borrow_mut().clear();
        self.tick_places.borrow_mut().clear();
        self.tick_on_now.borrow_mut().clear();
        self.move_events.borrow_mut().clear();
        self.overlap_shapes.borrow_mut().clear();
        self.boards.borrow_mut().clear();
        self.actors.borrow_mut().clear();
        self.post_phase.borrow_mut().clear();
        self.subsystems.borrow_mut().clear();
    }
}

impl World {
    /// How much the world holds, in one line.
    pub fn holds(&self) -> String {
        let actors = self.actors.borrow();
        let systems: Vec<Rc<AscN>> = actors.iter().filter_map(crate::asc::asc_of).collect();
        let specs: usize = systems.iter().map(|s| s.specs.borrow().len()).sum();
        let instances: usize = systems.iter().flat_map(|s| s.specs.borrow().iter().map(|x| x.instances.borrow().len()).collect::<Vec<_>>()).sum();
        let effects: usize = systems.iter().map(|s| s.effects.borrow().len()).sum();
        let made = self.made.borrow();
        let phases: usize = self.phase_listeners.borrow().values().map(|l| l.len()).sum();
        format!(
            "actors {} (characters {}), abilities {specs} with {instances} instances, effects {effects}, timers {}, tickers {}, ticking places {}, move places {}, phase listeners {phases}, objects alive {} of {}",
            actors.len(),
            actors.iter().filter(|a| a.cls == n!("TFTCharacter")).count(),
            self.timers.borrow().len(),
            self.tickers.borrow().len(),
            self.tick_places.borrow().iter().flatten().count(),
            self.move_slots.borrow().len(),
            made.iter().filter(|x| x.strong_count() > 0).count(),
            made.len()
        )
    }

    /// What the world's objects are, by class, the most first; then the abilities with the most instances, active or not, and
    /// the timers by who set them.
    pub fn census(&self) -> String {
        fn top(m: std::collections::HashMap<String, usize>, k: usize) -> String {
            let mut l: Vec<(String, usize)> = m.into_iter().collect();
            l.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            l.into_iter().take(k).map(|(c, n)| format!("\n    {n} {c}")).collect()
        }
        let (mut objects, mut held, mut runs): (std::collections::HashMap<String, usize>, std::collections::HashMap<String, usize>, std::collections::HashMap<String, usize>) = Default::default();
        for o in self.made.borrow().iter().filter_map(|x| x.upgrade()) {
            let marks = format!("{}{}", if o.is_garbage() { " garbage" } else { "" }, if o.outer.borrow().as_ref().is_some_and(|x| x.is_garbage()) { " of garbage" } else { "" });
            *objects.entry(format!("{}{marks}", o.cls)).or_default() += 1;
            // (the one counted here is one of them)
            let what = if o.cls == n!("TFTCharacter") { format!(" {}", o.name.as_str().chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect::<String>()) } else { String::new() };
            *held.entry(format!("{}{what}{marks} held by {}", o.cls, Rc::strong_count(&o) - 1)).or_default() += 1;
        }
        for s in self.actors.borrow().iter().filter_map(crate::asc::asc_of) {
            for x in s.specs.borrow().iter() {
                let (all, on) = (x.instances.borrow().len(), x.instances.borrow().iter().filter(|i| crate::asc::ability_of(i).is_some_and(|a| a.active.get())).count());
                *runs.entry(format!("{} policy {} active", x.cls, x.stat.policy)).or_default() += on;
                *runs.entry(format!("{} policy {} ended", x.cls, x.stat.policy)).or_default() += all - on;
            }
        }
        format!("  objects{}\n  held{}\n  instances{}", top(objects, 25), top(held, 25), top(runs, 25))
    }

    /// The objects made for this world that are still there, in the order they were made.
    pub fn made_alive(&self) -> Vec<ObjRef> {
        self.made.borrow().iter().filter_map(|x| x.upgrade()).collect()
    }

    /// The objects made for this world that are already gone dropped from its list (in a match world the list would otherwise
    /// grow by every object of every round). How many are left.
    pub fn prune_made(&self) -> usize {
        // the combat counters' listeners of the systems gone (reset_at_combat)
        let counters = self.part::<CombatCounters>("combat counters");
        let gone: Vec<_> = counters.0.borrow().iter().filter(|x| x.0.strong_count() == 0).map(|x| x.1.clone()).collect();
        counters.0.borrow_mut().retain(|x| x.0.strong_count() > 0);
        // (each hangs on that one list alone: reset_at_combat)
        gone.iter().for_each(|f| self.unlisten_phases(&[DELEGATE_PHASE_ENTERED + PHASE_COMBAT], f));
        let mut m = self.made.borrow_mut();
        m.retain(|x| x.strong_count() > 0);
        m.len()
    }

    /// An attribute set's "this combat" counters go back to 0 at the entry of every combat phase. The set binds the round
    /// subsystem's phase-9 ENTERED list when it is made, last bound first as every listener of that list; each counter by
    /// SetNumericAttributeBase, in the order of `names`.
    pub fn reset_at_combat(&self, s: &Rc<AscN>, names: Vec<Name>) {
        let weak = Rc::downgrade(s);
        let me = weak.clone();
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, _old: i64, _new: i64| {
            let Some(s) = weak.upgrade() else { return };
            for nm in &names {
                if s.has_attr(*nm) {
                    s.set_base(w, *nm, 0.0);
                }
            }
        });
        self.listen_phase(DELEGATE_PHASE_ENTERED + PHASE_COMBAT, &f);
        self.part::<CombatCounters>("combat counters").0.borrow_mut().push((me, f));
    }

    /// The full reset of a system tells each of its attribute sets between its abilities' end and its effects': the counters
    /// hear no fight begin any more.
    pub fn counters_end(&self, s: &Rc<AscN>) {
        let counters = self.part::<CombatCounters>("combat counters");
        let mut gone = Vec::new();
        counters.0.borrow_mut().retain(|x| {
            let mine = x.0.as_ptr() == Rc::as_ptr(s);
            if mine {
                gone.push(x.1.clone());
            }
            !mine
        });
        gone.iter().for_each(|f| self.unlisten_phases(&[DELEGATE_PHASE_ENTERED + PHASE_COMBAT], f));
    }

    pub fn new(image: Rc<Image>, rand: Box<dyn Rand>, strict: bool) -> World {
        let config = combat_config(&image);
        let (phase_length, overtime_length, arrival_length) = fight_phase(&image);
        let grid = BoardData::load_default();
        let slots = grid.slots();
        let mut w = World {
            image: image.clone(),
            vm: VmState::new(strict),
            rand: RefCell::new(rand),
            tie_salt: Cell::new(0),
            draws_seen: RefCell::new(None),
            tie_fixed: std::env::var("TFT_TIE_FIXED").map_or(false, |v| v == "1"),
            chrono_slots: RefCell::new(Vec::new()),
            move_slots: RefCell::new(Vec::new()),
            in_movement: Cell::new(false),
            move_events: RefCell::new(Vec::new()),
            overlap_shapes: RefCell::new(crate::fx::IndexMap::default()),
            overlap_place: RefCell::new(HashMap::default()),
            walk_old: RefCell::new(HashMap::default()),
            frame_fwd: RefCell::new(HashMap::default()),
            moves_updating: Cell::new(false),
            frame_tilt: RefCell::new(HashMap::default()),
            held_transforms: RefCell::new(HashMap::default()),
            chrono_record: RefCell::new(Vec::new()),
            spawn_keys: RefCell::new(Vec::new()),
            spawn_ids: RefCell::new(HashMap::default()),
            chrono_cur: Cell::new(None),
            chrono_gone: Cell::new(false),
            chrono_handles: RefCell::new(HashMap::default()),
            chrono_next: Cell::new(0),
            army_refresh: RefCell::new(Vec::new()),
            replay_setup: Cell::new(false),
            player_controllers: Cell::new(false),
            begin_mark: Cell::new(None),
            now: Cell::new(0.0),
            dt: Cell::new(0.0),
            frame: Cell::new(0),
            before_timelines: Cell::new(false),
            in_timelines: Cell::new(false),
            in_timers: Cell::new(false),
            timers_done: Cell::new(true),
            draw_strict: Cell::new(false),
            own_draws: Cell::new(0),
            running: RefCell::new(None),
            phase: Cell::new(PHASE_DEPARTURE),
            phase_start: Cell::new(0.0),
            phase_end: Cell::new(30.0),
            recorded_arrival_end: Cell::new(None),
            phase_durations: RefCell::new(phase_durations(&image)),
            phase_listeners: RefCell::new(HashMap::default()),
            post_phase: RefCell::new(Vec::new()),
            round_tick_first: Cell::new(false),
            overtime: Cell::new(false),
            overtime_listeners: ScriptMulticast::default(),
            overtime_effect: RefCell::new(HashMap::default()),
            overtime_bound: RefCell::new(Vec::new()),
            stage_effect: RefCell::new(HashMap::default()),
            agg_batch: Cell::new(0),
            agg_noted: RefCell::new(Vec::new()),
            counts_targeters: RefCell::new(HashMap::default()),
            stage: Cell::new(1),
            round: Cell::new(1),
            subsystems: RefCell::new(crate::fx::IndexMap::default()),
            boards: RefCell::new(Vec::new()),
            actors: RefCell::new(Vec::new()),
            timers: RefCell::new(Vec::new()),
            pending_timers: RefCell::new(Vec::new()),
            timer_clock: Cell::new(0.0),
            latents: RefCell::default(),
            tickers: RefCell::new(Vec::new()),
            newly_spawned: RefCell::new(Vec::new()),
            next_pre_physics: RefCell::new(Vec::new()),
            in_tick_groups: Cell::new(false),
            late_group: RefCell::new(Vec::new()),
            in_frame: Cell::new(false),
            tick_places: RefCell::new(Vec::new()),
            tick_free: RefCell::new(Vec::new()),
            waits_told: RefCell::new(None),
            tick_chrono: Cell::new(None),
            tick_kept: RefCell::new(Vec::new()),
            tick_on_now: RefCell::new(Vec::new()),
            projectiles_handler: Cell::new(None),
            in_during: Cell::new(false),
            in_combat_update: Cell::new(false),
            collections: Cell::new(0),
            carrying: Cell::new(false),
            since_collection: Cell::new(0.0),
            seq: Cell::new(0),
            grid,
            slots,
            log: RefCell::new(None),
            phase_view: RefCell::new(None),
            death_listeners: RefCell::new(Vec::new()),
            pre_death_listeners: RefCell::new(Vec::new()),
            launches: RefCell::new(HashMap::default()),
            config,
            phase_length,
            overtime_length,
            arrival_length,
            recorded_start: Cell::new((None, None)),
            statics: RefCell::new(HashMap::default()),
            custom_magnitudes: RefCell::new(HashMap::default()),
            execute: RefCell::new(HashMap::default()),
            applied: RefCell::new(HashMap::default()),
            removed: RefCell::new(HashMap::default()),
            passive_components: RefCell::new(Vec::new()),
            parts: RefCell::new(HashMap::default()),
            made: RefCell::new(Vec::new()),
            number: {
                static WORLDS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
                WORLDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
        };
        asc::register(&mut w);
        crate::natives::register_all(&mut w);
        w
    }

    pub fn register_native(&mut self, names: &[&str], f: NativeFn) {
        for n in names {
            self.vm.natives.insert(Name::new(n), f);
        }
    }

    /// A part's own state kept in the world, made on first use.
    pub fn part<T: 'static + Default>(&self, key: &'static str) -> Rc<T> {
        if let Some(p) = self.parts.borrow().get(key) {
            if let Ok(t) = p.clone().downcast::<T>() {
                return t;
            }
        }
        let t: Rc<T> = Rc::new(T::default());
        self.parts.borrow_mut().insert(key, t.clone());
        t
    }

    pub fn centre(&self, c: Pt) -> (f64, f64) {
        self.grid.position(c)
    }

    /// The arena a place lies in: a match's world holds the eight side by side, arena n's hex (0, 0) at (39377.56 + 40000 (n -
    /// 1), -578.98). In the board's own frame (BoardData::world_frame off): the grid's.
    pub fn arena_at(&self, p: (f64, f64)) -> usize {
        if !self.grid.world_frame.get() {
            return self.grid.arena.get();
        }
        let n = ((p.0 - 39377.56) / 40000.0).round() as i64 + 1;
        n.clamp(1, self.grid.arena_slots.len().max(1) as i64) as usize
    }

    /// The board of the arena this place lies in: the one that fights there, else the last one made (a fight's in its arrival,
    /// over the home board).
    pub fn board_at(&self, p: (f64, f64)) -> Option<Rc<Board>> {
        let arena = self.arena_at(p);
        let boards = self.boards.borrow();
        let here = || boards.iter().rev().filter(|b| b.arena.get() == arena);
        here().find(|b| b.state.get() == 1).or_else(|| here().next()).cloned()
    }

    pub fn centre_for(&self, board: Option<&Rc<Board>>, c: Pt) -> (f64, f64) {
        match board {
            Some(b) => self.grid.position_for(b.arena.get(), c),
            None => self.grid.position(c),
        }
    }

    // ---- objects
    /// Keep track of an object made for this world (it is let go of at the world's end).
    pub fn track(&self, o: &ObjRef) {
        o.world.set(self.number);
        self.made.borrow_mut().push(Rc::downgrade(o));
    }


    /// The live object of this world with this name, if any (tests and diagnostics).
    pub fn made_named(&self, name: &str) -> Option<ObjRef> {
        self.made.borrow().iter().filter_map(|x| x.upgrade()).find(|o| o.name.as_str() == name)
    }

    /// Whether an object was made for this world.
    pub fn owns(&self, o: &ObjRef) -> bool {
        // its mark: a walk of the list of all that was made would be slow
        o.world.get() == self.number
    }

    /// A new object of a class, with the class's default values behind it (image.new).
    pub fn new_obj(&self, cls: Name, oname: Name, outer: Option<ObjRef>) -> ObjRef {
        let o = self.image.new_obj(cls, oname, outer);
        self.track(&o);
        o
    }

    /// An object over given defaults (UObject(cls, name, defaults, outer)).
    pub fn make_obj(&self, cls: Name, oname: Name, defaults: Rc<Fields>, outer: Option<ObjRef>) -> ObjRef {
        let o = Obj::new(cls, oname, defaults, outer, None);
        self.track(&o);
        o
    }

    pub fn subsystem(&self, cls: Name) -> ObjRef {
        if let Some(s) = self.subsystems.borrow().get(&cls) {
            return s.clone();
        }
        let s = self.make_obj(cls, cls, self.image.class_defaults(cls), None);
        self.subsystems.borrow_mut().insert(cls, s.clone());
        s
    }

    pub fn handle(&self) -> i64 {
        self.seq.set(self.seq.get() + 1);
        self.seq.get() as i64
    }

    pub fn logging(&self) -> bool {
        self.log.borrow().is_some()
    }

    /// An event for the log, when one is kept: {"t": now, "e": kind, ...what}.
    pub fn emit(&self, kind: &str, what: impl FnOnce() -> serde_json::Value) {
        if let Some(log) = self.log.borrow().as_ref() {
            let _g = crate::prof::enter(n!("emit"));
            let mut m = serde_json::Map::new();
            m.insert("t".into(), serde_json::json!(self.now.get()));
            m.insert("e".into(), serde_json::json!(kind));
            if let serde_json::Value::Object(o) = what() {
                for (k, v) in o {
                    m.insert(k, v);
                }
            }
            log(serde_json::Value::Object(m));
        }
    }

    /// The round goes to another phase: effects limited to phases follow, tasks that wait for it hear it.
    pub fn set_phase(&self, phase: i64) {
        let _prof = crate::prof::enter(crate::n!("world: set_phase"));
        let old = self.phase.get();
        if phase == old {
            return;
        }
        self.phase.set(phase);
        self.phase_start.set(self.now.get());
        // the round's own phases asset (its data's PhasesComponent, told by the match: World::set_round_phases;
        // DA_Phases_Combat until then); 30 s for a phase it has not
        let own = self.now.get() + self.phase_durations.borrow().get(&phase).copied().unwrap_or(30.0);
        match self.recorded_arrival_end.get().filter(|_| phase == PHASE_ARRIVAL) {
            Some(e) => {
                // the case's end is a start state, not a rule; how far the engine's own was is kept, to be looked at when it
                // is more than rounding
                let d = ((own - e).abs() * 1e9) as u64;
                ARRIVAL_END_DIFF.fetch_max(d, std::sync::atomic::Ordering::Relaxed);
                ARRIVAL_END_DIFF_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.phase_end.set(e);
            }
            None => self.phase_end.set(own),
        }
        // The delegates in this order, each a native multicast delegate told LAST BOUND FIRST: phase EXITED (the old phase's),
        // round exited, stage exited, stage entered, round entered, phase ENTERED (the new phase's), the change delegate. Each
        // listener tests its own round and stage (the engine tells no round change without a phase change). Before them all
        // the overtime's end, when the phase left was in overtime.
        if self.overtime.replace(false) {
            self.overtime_listeners.broadcast(self, false);
        }
        if old == PHASE_COMBAT {
            self.order_phase_exit();
        }
        // the effects limited to phases go inside these lists, each in its own listener's turn (asc.rs restrict_phase_applied,
        // unapply_on_phase_change_applied).
        for slot in [DELEGATE_PHASE_EXITED + old, DELEGATE_ROUND_EXITED, DELEGATE_STAGE_EXITED, DELEGATE_STAGE_ENTERED,
            DELEGATE_ROUND_ENTERED, DELEGATE_PHASE_ENTERED + phase, DELEGATE_CHANGE]
        {
            let d = self.phase_listeners.borrow().get(&slot).cloned();
            if let Some(d) = d {
                d.broadcast(|f| f(self, old, phase));
            }
            // every unit empties its mana bank as the fight phase is left (bound at the unit's start of life, so after the
            // effects of that list, whose end may still pay it out: a unit keeps its actor through a match, and one fight's
            // bank must not be paid at the first unlock of the next)
            if slot == DELEGATE_PHASE_EXITED + PHASE_COMBAT {
                for a in self.actors.borrow().iter() {
                    if let Some(s) = asc::asc_of(a) {
                        s.banked.set(0.0);
                    }
                }
            }
            // the army subsystem (the round events, then each army's actors of a lifetime that ends here go, natives_more.rs
            // army_lifetimes) is bound to the ENTERED list of every phase near its front, so it hears near that list's end
            // (last bound first) and before the change delegate, on which the scripts' waits hang
            if slot == DELEGATE_PHASE_ENTERED + phase {
                crate::natives_more::army_phase_entered(self, old, phase);
            }
        }
        if old == PHASE_COMBAT {
            self.end_all_combats();
        }
        let post: Vec<_> = self.post_phase.borrow().clone();
        for f in post {
            f(self, old, phase);
        }
        self.refresh_stage_effects();
    }

    /// The game mode's exit work of phase 9, called from the change delegate: every combat not resolved yet is ended, board by
    /// board, once the phase's exited and entered lists, the scripts' waits on the change and the armies have heard the change,
    /// so all of them still see its actors in combat; then each combat is taken apart (Board::tear_down).
    fn end_all_combats(&self) {
        let boards: Vec<Rc<Board>> = self.boards.borrow().iter().filter(|b| b.state.get() != 0).cloned().collect();
        for b in boards {
            b.force_resolve(self);
            b.finish_end(self);
            b.tear_down(self);
        }
    }

    /// The round subsystem's tick: the phase's end is asked, max(0, end - now) == 0 in doubles; reached, the phase's overtime
    /// runs once (the end moves by its length, then the overtime's start is told), else the next phase comes; asked again while
    /// the phase now running is over too. Then the "time passed" broadcast of every tick: TFTTimePassedInOvertimeMagnitude's
    /// effects are worked out again (the magnitude is 0 outside overtime). The world's clock ends the combat phase only: the
    /// other phases of a match are ended by its driver (frame.rs, charms_match.rs phase_all).
    fn round_step(&self) {
        while self.phase.get() == PHASE_COMBAT && (self.phase_end.get() - self.now.get()).max(0.0) == 0.0 {
            if self.overtime_length > 0.0 && !self.overtime.get() {
                self.phase_end.set(self.phase_end.get() + self.overtime_length);
                self.overtime.set(true);
                self.overtime_listeners.broadcast(self, true);
            } else {
                self.set_phase(PHASE_CEREMONY);
            }
        }
        if self.phase.get() == PHASE_COMBAT && self.overtime.get() && !self.combats_all_over() {
            self.refresh_overtime_effects();
        }
    }

    /// Every combat of the round is over: the game mode asks the round machine to go on, and its tick leaves the combat phase
    /// at once: no overtime step comes in that frame, even one due just then. A case of one board says whether the others fight
    /// on (OthersFight).
    fn combats_all_over(&self) -> bool {
        let boards = self.boards.borrow();
        !self.part::<OthersFight>("others fight").0.get() && !boards.is_empty() && boards.iter().all(|b| b.state.get() == 2)
    }

    /// The numbers that follow the stage or the round index (TFTStageMagnitude, TFTRoundIndexMagnitude,
    /// TFTNextRoundIndexMagnitude) are worked out again at the very end of a phase change, after the change's whole chain, by
    /// each ability system holding such an effect: every Fighter's attack speed (GE_Role_Fighter_Stats), the calculations of
    /// Wit's End and the Aegises. At every phase change, moved or not: working an effect out anew also puts its modifiers at
    /// the end of their attributes' lists and tells the attributes.
    fn refresh_stage_effects(&self) {
        let (stage, index, next) = (n!("TFTStageMagnitude"), n!("TFTRoundIndexMagnitude"), n!("TFTNextRoundIndexMagnitude"));
        let follows = |defn: &Fields| {
            asc::modifiers(defn).iter().any(|m| {
                let c = m.get(n!("ModifierMagnitude")).get(n!("CustomMagnitude")).get(n!("CalculationClassMagnitude")).class_name();
                c == Some(stage) || c == Some(index) || c == Some(next)
            })
        };
        // (a class's answer is kept; a data's own modifiers all go by the class GameplayEffect: asked each time)
        let by_data = n!("GameplayEffect");
        let held: Vec<_> = self.actors.borrow().clone();
        for a in held {
            let Some(s) = asc::asc_of(&a) else { continue };
            let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
            for eff in effs {
                // an effect out of force works its numbers out anew when it comes back (asc.rs turn_on)
                if eff.inhibited.get() || eff.removed.get() {
                    continue;
                }
                let cls = eff.spec.cls;
                let known = self.stage_effect.borrow().get(&cls).copied();
                let yes = match known {
                    Some(yes) => yes,
                    None => {
                        let yes = follows(&eff.spec.defn);
                        if cls != by_data {
                            self.stage_effect.borrow_mut().insert(cls, yes);
                        }
                        yes
                    }
                };
                if yes {
                    s.world_update_effect(self, &eff);
                }
            }
        }
    }

    /// The round's phase set with no change told (a case's setup, a match's restore): each phase component's verdict is the new
    /// phase's, as its delegates would have left it.
    pub fn set_phase_quiet(&self, phase: i64) {
        self.phase.set(phase);
        let held: Vec<_> = self.actors.borrow().clone();
        for a in held {
            if let Some(s) = asc::asc_of(&a) {
                let effs: Vec<Rc<asc::Eff>> = s.effects.borrow().values().cloned().collect();
                for e in effs {
                    asc::phase_quiet(self, &e);
                }
            }
        }
    }

    /// The end of a case's fight as the combat phase is left: the effects that end with it go in the case's order. The round
    /// subsystem has ONE list of listeners for the whole world, and an entry that goes lets the last one into its place: what
    /// the other seven boards' effects did all fight long orders this board's, and one board alone has none of it. A match has
    /// the whole list and is not touched (no PhaseEnds). Told last to first: the entries the case names take each other's
    /// places, the rest stand where they are. Handles grow with each application: of a unit's several instances of one class
    /// each takes the place of its own rank (five of K/DA's mana reductions on one unit, each of its own size). One that is
    /// only put out of force goes by the attribute it moves and its size (events::leaving, asc::put_out_of_force).
    fn order_phase_exit(&self) {
        let ends = self.part::<PhaseEnds>("phase ends");
        let now = self.part::<TickOrder>("tick order").cur.get();
        let rows: Vec<((Name, Name), usize)> = ends.0.borrow().iter().filter(|x| x.0 == now).map(|x| ((x.1, x.2), x.3)).collect();
        let Some(d) = self.phase_listeners.borrow().get(&(DELEGATE_PHASE_EXITED + PHASE_COMBAT)).cloned().filter(|_| !rows.is_empty()) else { return };
        let mut whose: HashMap<*const (), ((Name, Name), (f64, i64))> = HashMap::default();
        for u in self.actors.borrow().iter() {
            let Some(s) = asc::asc_of(u) else { continue };
            for e in s.effects.borrow().values() {
                let (what, size) = match asc::put_out_of_force(self, e, PHASE_COMBAT) {
                    Some((attr, size)) => (Name::new(&format!("{}{}", crate::events::OUT_OF_FORCE, attr.as_str())), size),
                    None => (e.spec.cls, 0.0),
                };
                for (_, f) in e.phase_binds.borrow().iter() {
                    whose.insert(Rc::as_ptr(f) as *const (), ((s.owner_key(), what), (size, e.handle)));
                }
            }
        }
        let mut list = d.list.borrow_mut();
        // each unit's instances of a class in the order of their handles, where as many go in the case
        let mut handles: HashMap<(Name, Name), Vec<(f64, i64)>> = HashMap::default();
        for f in list.iter().flatten() {
            if let Some((who, h)) = whose.get(&(Rc::as_ptr(f) as *const ())) {
                handles.entry(*who).or_default().push(*h);
            }
        }
        handles.retain(|who, l| {
            l.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            l.len() == rows.iter().filter(|r| r.0 == *who).count()
        });
        let mut taken = vec![false; rows.len()];
        let mut found: Vec<(usize, usize)> = Vec::new();
        for i in (0..list.len()).rev() {
            let Some((who, h)) = list[i].as_ref().and_then(|f| whose.get(&(Rc::as_ptr(f) as *const ()))) else { continue };
            let nth = handles.get(who).and_then(|l| l.iter().position(|x| x == h));
            // (the fight's own rows of an attribute look the same: only where as many stand here)
            if nth.is_none() && who.1.as_str().starts_with(crate::events::OUT_OF_FORCE) {
                continue;
            }
            if let Some(r) = (0..rows.len()).find(|&r| !taken[r] && rows[r].0 == *who && nth.is_none_or(|n| rows[r].1 == n)) {
                taken[r] = true;
                found.push((i, r));
            }
        }
        if crate::env_once!("FC_TIE_DEBUG").is_some() {
            eprintln!("PHASEEND f{now} rows {:?} listeners {:?} found {found:?}", rows, list.iter().map(|x| x.as_ref().and_then(|f| whose.get(&(Rc::as_ptr(f) as *const ())))).collect::<Vec<_>>());
        }
        let places: Vec<usize> = found.iter().map(|x| x.0).collect();
        found.sort_by_key(|x| x.1);
        let told: Vec<_> = found.iter().map(|x| list[x.0].clone()).collect();
        for (i, f) in places.into_iter().zip(told) {
            list[i] = f;
        }
    }

    /// A listener bound to one of the round subsystem's delegates (DELEGATE_*).
    pub fn listen_phase(&self, slot: i64, f: &Rc<dyn Fn(&World, i64, i64)>) {
        self.phase_listeners.borrow_mut().entry(slot).or_default().add(f);
    }

    /// The listener unbound from the delegates it was bound to.
    pub fn unlisten_phases(&self, slots: &[i64], f: &Rc<dyn Fn(&World, i64, i64)>) {
        for d in slots {
            let list = self.phase_listeners.borrow().get(d).cloned();
            if let Some(l) = list {
                l.remove(f);
            }
        }
    }

    /// The listener unbound from every delegate.
    pub fn unlisten_phase(&self, f: &Rc<dyn Fn(&World, i64, i64)>) {
        let all: Vec<_> = self.phase_listeners.borrow().values().cloned().collect();
        for d in all {
            d.remove(f);
        }
    }

    // ---- random numbers
    /// The world's own draw. In a fight whose draws are all given (draw_strict) none may be made here: one that is gets flagged
    /// with its site (draw_audit.rs; the Rust caller: these functions pass #[track_caller] through), and the fight stops.
    #[track_caller]
    pub fn rand(&self) -> u32 {
        if self.draw_strict.get() {
            let at = std::panic::Location::caller();
            crate::draw_audit::world_draw(self, format!("{}:{}", at.file(), at.line()));
        }
        self.own_draws.set(self.own_draws.get() + 1);
        let at = std::panic::Location::caller();
        tft_rng::tape::say_if_silent(|| format!("{}:{}", at.file(), at.line()));
        self.rand.borrow_mut().rand()
    }

    /// The world's generator without the audit: a flagged draw's stand-in value (the fight stops at that frame).
    pub fn rand_raw(&self) -> u32 {
        self.own_draws.set(self.own_draws.get() + 1);
        self.rand.borrow_mut().rand()
    }

    /// Names the draw to come. FE_RANDS=1 prints it (stderr: the world, the kind). On a tape: the draw is that site's
    /// (tft_rng::tape), its caller's class behind it.
    pub fn note_draw(&self, kind: &str) {
        if tft_rng::tape::on() {
            let (site, who) = kind.split_once(' ').unwrap_or((kind, ""));
            let site = match site {
                "ChanceToApplyToTarget" => "ChanceToApply",
                "TFTPickRandomNTargetRule" => "damage",
                "K2_SetTimerDelegate" => "timer",
                x => x,
            };
            tft_rng::tape::say(site, || who.rsplit(' ').next().unwrap_or("").to_owned());
        }
        static SHOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *SHOW.get_or_init(|| std::env::var("FE_RANDS").is_ok()) {
            eprintln!("RAND {} {kind}", self.tie_salt.get());
        }
        if self.draws_seen.borrow().is_some() {
            let army = crate::natives_shop::active_army(self);
            if let Some(v) = self.draws_seen.borrow_mut().as_mut() {
                v.push((army, kind.to_string()));
            }
        }
    }

    #[track_caller]
    pub fn frand32(&self) -> f32 {
        (self.rand() & 0xFF_FFFF) as f32 / 16_777_215.0f32
    }

    #[track_caller]
    pub fn frand(&self) -> f64 {
        self.frand32() as f64
    }

    /// Unreal's FMath::RandHelper: a whole number in 0 .. n-1.
    #[track_caller]
    pub fn rand_helper(&self, n: i64) -> i64 {
        if n <= 0 {
            return 0;
        }
        (((self.frand32() * n as f32) as f64).trunc() as i64).min(n - 1)
    }

    #[track_caller]
    pub fn rand_range(&self, lo: i64, hi: i64) -> i64 {
        lo + self.rand_helper(hi - lo + 1)
    }

    // ---- time
    pub fn set_timer(&self, delay: f64, f: Callback0, period: f64) -> Rc<Timer> {
        self.new_timer(delay, f, period, false)
    }

    /// FTimerManager::SetTimerForNextTick (a WaitDelay of 0 or less, a periodic effect's execution on application): a one-shot
    /// timer straight into the active heap (never the pending set) with its expiry the manager's clock now. Set before this
    /// frame's timer pass it is due in it (the clock moves past it first): the earliest due, ties in the heap's own order; set
    /// in the pass's callbacks or after it (the combat update), it is due in the next frame's pass.
    pub fn set_timer_for_next_tick(&self, f: Box<dyn FnOnce(&World)>) -> Rc<Timer> {
        let mut once = Some(f);
        let t = Rc::new(Timer {
            time: Cell::new(self.timer_clock.get()),
            f: RefCell::new(Some(Box::new(move |w: &World| {
                if let Some(f) = once.take() {
                    f(w)
                }
            }))),
            period: Cell::new(0.0),
            dead: ClearMark::default(),
            once: Cell::new(false),
            object: RefCell::new(Weak::new()),
            born: Cell::new(self.frame.get()),
            periodic: Cell::new(false),
            pending: Cell::new(false),
            key: RefCell::new(None),
            label: RefCell::new(None),
            setter: RefCell::new(None),
            rank: Cell::new(0),
            loose: Cell::default(),
        });
        self.push_timer(&t);
        t
    }

    /// A periodic effect's tick timer (asc.rs set_period_timer): a timer like any other (the heap orders it).
    pub fn set_period_timer(&self, delay: f64, f: Callback0, period: f64) -> Rc<Timer> {
        self.new_timer(delay, f, period, true)
    }

    fn new_timer(&self, delay: f64, f: Callback0, period: f64, periodic: bool) -> Rc<Timer> {
        let _prof = crate::prof::enter(crate::n!("world: set_timer"));
        // Unreal's rates and delays are floats; a timer set after the manager's tick this frame goes straight into
        // the heap at clock + delay, one set before it waits in the pending set
        let delay = delay.max(0.0) as f32 as f64;
        let ticked = self.timers_done.get();
        let t = Rc::new(Timer {
            time: Cell::new(if ticked { self.timer_clock.get() + delay } else { delay }),
            f: RefCell::new(Some(f)),
            period: Cell::new(period),
            dead: ClearMark::default(),
            once: Cell::new(false),
            object: RefCell::new(Weak::new()),
            born: Cell::new(self.frame.get()),
            periodic: Cell::new(periodic),
            pending: Cell::new(!ticked),
            key: RefCell::new(None),
            label: RefCell::new(None),
            setter: RefCell::new(None),
            rank: Cell::new(0),
            loose: Cell::default(),
        });
        if ticked {
            self.push_timer(&t);
        } else {
            // the pending timers stand in a sparse set: a timer cleared while it waits leaves its place, and the next one set
            // takes the place freed last, else a new one at the end. The places' order is the order they join the heap in,
            // which decides timers due at the same time
            let mut set = self.pending_timers.borrow_mut();
            match set.iter().enumerate().filter(|(_, x)| x.dead.get()).max_by_key(|(_, x)| x.dead.0.get()).map(|(i, _)| i) {
                Some(i) => {
                    let old = std::mem::replace(&mut set[i], t.clone());
                    drop(set);
                    old.f.borrow_mut().take();
                }
                None => set.push(t.clone()),
            }
        }
        t
    }

    /// A looping timer straight into the active heap at an absolute timer-manager time (its expiry), not a delay: a phase
    /// carried into a case's fight (fight_play: the mana tick's expiry)
    pub fn set_timer_abs(&self, at: f64, f: Callback0, period: f64) -> Rc<Timer> {
        let t = Rc::new(Timer {
            time: Cell::new(at),
            f: RefCell::new(Some(f)),
            period: Cell::new(period),
            dead: ClearMark::default(),
            once: Cell::new(false),
            object: RefCell::new(Weak::new()),
            born: Cell::new(self.frame.get()),
            periodic: Cell::new(true),
            pending: Cell::new(false),
            key: RefCell::new(None),
            label: RefCell::new(None),
            setter: RefCell::new(None),
            rank: Cell::new(0),
            loose: Cell::default(),
        });
        self.push_timer(&t);
        t
    }

    /// A timer into the active heap at its time (HeapPush).
    fn push_timer(&self, t: &Rc<Timer>) {
        self.seq.set(self.seq.get() + 1);
        let mut v = self.timers.borrow_mut();
        v.push(t.clone());
        let n = v.len() - 1;
        heap_up(&mut v, n);
    }

    /// The heap's root taken off (HeapPop: the last moved to the root, sifted down).
    fn pop_timer(&self) -> Option<Rc<Timer>> {
        let mut v = self.timers.borrow_mut();
        if v.is_empty() {
            return None;
        }
        let top = v.swap_remove(0);
        heap_down(&mut v, 0);
        Some(top)
    }

    /// The heap's next timer, an exact tie broken by the case (TickOrder): among the live periodic timers due at the root's
    /// very time, the one whose (owner, effect) comes first among the case's executions of the frame not yet matched; with no
    /// such order, or no candidate named in it, the heap's own root (HeapPop).
    fn pop_tied(&self, top: &Rc<Timer>) -> Rc<Timer> {
        self.part::<TickOrder>("tick order").placed.set(false);
        let pick = (|| {
            let order = self.part::<TickOrder>("tick order");
            let by = order.by_frame.borrow();
            let list = by.get(&order.cur.get())?;
            let ids = order.ids.borrow();
            let ids = ids.get(&order.cur.get());
            // tied: due, and possibly before every other due one: at the very same time as the first, or an expiry known only
            // to lie in a stretch (`loose`) that this time is in
            let clock = self.timer_clock.get();
            let due = |t: &Rc<Timer>| !t.dead.get() && t.time.get() < clock;
            let at = {
                let v = self.timers.borrow();
                v.iter().filter(|t| due(t)).map(|t| t.time.get() + t.loose.get().1).min_by(f64::total_cmp).unwrap_or(top.time.get())
            };
            let level = |t: &Rc<Timer>| (due(t) || Rc::ptr_eq(t, top)) && t.time.get() + t.loose.get().0 <= at;
            // an effect's duration end tied with its own period timer. The heap gives the end first: its run executes the due
            // period itself, then clears the period timer, so the end's run is named as the period's (a run is named by its
            // first act: the period's execution), and the period timer is no candidate. The heap gives the period first: two
            // runs, each of its own name (`apart`). (Paired by the effect: both timers carry its handle as their rank, asc
            // set_period_timer / arm_duration)
            let tied_keys: Vec<((Name, Name), i64)> = {
                let v = self.timers.borrow();
                v.iter().filter(|t| level(t) && t.rank.get() != 0).filter_map(|t| t.key.borrow().clone().map(|k| (k, t.rank.get()))).collect()
            };
            let expire_of = |k: &(Name, Name)| (k.0, Name::new(&format!("{}{}", k.1.as_str(), EXPIRE_SUFFIX)));
            // `apart`: the case has this effect's end as a run of its own: by the effects' numbers when each timer of the
            // period due in this pass has its run, else when there are as many such ends as effects of the name that end now.
            // It matters where another effect is due at the same instant: Sunfire falling due as the last burn ends finds
            // nobody unburned between the burn's last period and its end.
            // `numbers`: the case's number of each effect of this name with a timer due in this pass (its period's or its
            // end's), by its handle: as many as the case has effects of the name with a run not taken yet, in the same order
            // (both grow with the application). Of the periods alone there are fewer runs than effects, where the held-back
            // ones do nothing.
            let numbers = |period: &(Name, Name)| -> Option<Vec<(i64, i64)>> {
                let end = expire_of(period);
                let clock = self.timer_clock.get();
                let v = self.timers.borrow();
                let of = |k: &(Name, Name)| k == period || *k == end;
                let mut due: Vec<i64> = v.iter().filter(|t| !t.dead.get() && t.time.get() < clock && t.key.borrow().as_ref().is_some_and(of)).map(|t| t.rank.get()).collect();
                let mut theirs: Vec<i64> = list.iter().enumerate().filter(|(_, (u, c, used))| !used.get() && of(&(*u, *c))).map(|(p, _)| ids.and_then(|x| x.get(p)).copied().unwrap_or(0)).collect();
                for l in [&mut due, &mut theirs] {
                    l.sort();
                    l.dedup();
                }
                (due.len() == theirs.len() && due.first() != Some(&0) && theirs.first() != Some(&0)).then(|| due.into_iter().zip(theirs).collect())
            };
            let number = |rank: i64, period: &(Name, Name)| numbers(period).and_then(|l| l.iter().find(|x| x.0 == rank).map(|x| x.1));
            let base_of = |k: &(Name, Name)| (k.0, k.1.as_str().strip_suffix(EXPIRE_SUFFIX).map_or(k.1, Name::new));
            let apart = |rank: i64, period: &(Name, Name)| -> bool {
                let runs = |k: &(Name, Name), taken: bool| -> Vec<i64> {
                    let of = list.iter().enumerate().filter(|(_, (u, c, used))| *u == k.0 && *c == k.1 && (taken || !used.get()));
                    of.map(|(p, _)| ids.and_then(|x| x.get(p)).copied().unwrap_or(0)).collect()
                };
                let ends = runs(&expire_of(period), true);
                if ends.is_empty() {
                    return false;
                }
                if let Some(n) = number(rank, period) {
                    return ends.contains(&n);
                }
                let mut periods = runs(period, false);
                let clock = self.timer_clock.get();
                let v = self.timers.borrow();
                let mut due: Vec<i64> = v.iter().filter(|t| !t.dead.get() && t.time.get() < clock && t.key.borrow().as_ref() == Some(period)).map(|t| t.rank.get()).collect();
                if due.len() == periods.len() && periods.iter().chain(&ends).all(|x| *x != 0) {
                    due.sort();
                    periods.sort();
                    if let Some(i) = due.iter().position(|r| *r == rank) {
                        return ends.contains(&periods[i]);
                    }
                }
                ends.len() >= tied_keys.iter().filter(|x| x.0 == expire_of(period)).count()
            };
            let ident = |t: &Rc<Timer>| {
                let k = t.key.borrow().clone();
                if let Some((o, c)) = &k {
                    if let Some(base) = c.as_str().strip_suffix(EXPIRE_SUFFIX) {
                        let period = (*o, Name::new(base));
                        // (its period runs inside it when 1e-4 s or less of it is left by the frame's clock, tied or behind: asc::check_duration)
                        let clock = self.timer_clock.get();
                        let inside = || {
                            let own = |p: &Rc<Timer>| !p.dead.get() && p.rank.get() == t.rank.get() && p.key.borrow().as_ref() == Some(&period);
                            self.timers.borrow().iter().any(|p| own(p) && p.time.get() - clock <= 1e-4)
                        };
                        if t.rank.get() != 0 && (tied_keys.contains(&(period, t.rank.get())) || inside()) && !apart(t.rank.get(), &period) {
                            return Some(period);
                        }
                    }
                }
                k.or_else(|| t.label.borrow().clone())
            };
            let shadowed = |t: &Rc<Timer>| {
                t.rank.get() != 0
                    && t.key.borrow().as_ref().is_some_and(|k| !k.1.as_str().ends_with(EXPIRE_SUFFIX) && tied_keys.contains(&(expire_of(k), t.rank.get())) && !apart(t.rank.get(), k))
            };
            let first_of = |k: &(Name, Name)| list.iter().position(|(u, c, used)| !used.get() && *u == k.0 && *c == k.1);
            let v = self.timers.borrow();
            // two tied timers of one name (Ekko's two rewind heals from two hits): matched to the frame's untaken runs of that
            // name by rank, the effect's handle against the case's effect number (both grow with the application); else each
            // takes the name's first untaken run
            let place = |i: usize, k: &(Name, Name)| -> Option<usize> {
                let p0 = first_of(k)?;
                if let Some(n) = Some(v[i].rank.get()).filter(|r| *r != 0).and_then(|r| number(r, &base_of(k))) {
                    // none: the case has no run of this timer: the effect's end cleared it, or it did nothing
                    return (0..list.len()).find(|&p| !list[p].2.get() && list[p].0 == k.0 && list[p].1 == k.1 && ids.and_then(|x| x.get(p)) == Some(&n));
                }
                let same: Vec<&Rc<Timer>> = v.iter().filter(|t| level(t) && !shadowed(t) && ident(t).as_ref() == Some(k)).collect();
                let Some(ids) = ids else { return Some(p0) };
                if same.len() < 2 || same.iter().any(|t| t.rank.get() == 0) {
                    return Some(p0);
                }
                let mut runs: Vec<(i64, usize)> = list.iter().enumerate().filter(|(_, (u, c, used))| !used.get() && *u == k.0 && *c == k.1).map(|(p, _)| (ids.get(p).copied().unwrap_or(0), p)).collect();
                if runs.len() < same.len() || runs.iter().any(|x| x.0 == 0) {
                    return Some(p0);
                }
                runs.sort();
                // the frame's untaken runs of the name are those of ALL its timers still due in this pass, the tied ones and
                // the later ones: when each has its run, a tied timer takes the run of its place by rank among them all.
                // FC_TIE_TIED_ONLY (a diagnostic): among the tied ones only
                let clock = self.timer_clock.get();
                let due: Vec<i64> = v.iter().filter(|t| !t.dead.get() && t.time.get() < clock && !shadowed(t) && ident(t).as_ref() == Some(k)).map(|t| t.rank.get()).collect();
                let all_due = due.len() == runs.len() && due.iter().all(|r| *r != 0) && crate::env_once!("FC_TIE_TIED_ONLY").is_none();
                let mut ranks: Vec<i64> = if all_due { due } else { same.iter().map(|t| t.rank.get()).collect() };
                ranks.sort();
                let r = ranks.iter().position(|x| *x == v[i].rank.get())?;
                Some(runs[r].1)
            };
            // the tied timers, each placed by the case's runs of the frame (its name's first run not yet taken); one the case
            // cannot place (no name yet: its runs so far applied nothing, or it never ran; or no run of its name this frame)
            // is unplaced
            // A repeat that makes a unit at each run bears the last one's name, and the case has its run by the next one's
            // first number (GE_InitialAttr_0_ and its data), a unit that is not there yet (a 3-star Rell's horses)
            let makes_one = |t: &Rc<Timer>| -> Option<usize> {
                let (last, _) = t.label.borrow().clone().filter(|_| t.key.borrow().is_none())?;
                let there = self.actors.borrow();
                let of = |who: Name| there.iter().find(|a| crate::asc::actor_ext(a).and_then(|e| e.actor().map(|x| x.key)) == Some(who));
                let unit = crate::asc::actor_ext(of(last)?)?;
                let data = unit.actor()?.data.borrow().as_ref().map(|d| d.name)?;
                // (a data that has its numbers from its parent's begins under the parent's name: DA_Rell19_3StarHorse, DA_Rell19)
                let begins = |c: &Name| c.as_str().strip_prefix("GE_InitialAttr_0_").and_then(|x| data.as_str().strip_prefix(x)).is_some_and(|rest| rest.is_empty() || rest.starts_with('_'));
                list.iter().position(|(u, c, used)| !used.get() && begins(c) && of(*u).is_none())
            };
            let tied: Vec<(usize, Option<usize>)> =
                v.iter().enumerate().filter(|(_, t)| level(t) && !shadowed(t)).map(|(i, t)| (i, ident(t).and_then(|k| place(i, &k)).or_else(|| makes_one(t)))).collect();
            let named: Vec<(Name, Name)> =
                v.iter().filter(|t| level(t)).filter_map(|t| ident(t)).collect();
            // a tied delay that has no name yet, its task's first run: it stands at the first untaken run that no name of the
            // timers due now explains and that applied an effect ITS ABILITY'S SCRIPT NAMES (the run itself marks what it
            // applied, tick_timers), or that the ability was given in a variable (Spirit Visage's HealGE). A run bears the
            // name of who gave its first effect: the ability's own unit, trait or augment, or a trait or augment of its side
            // (GA_IonicSpark19_LightUpTheSky_C, an augment's, gives its damage as the trait's; GA_Manager19_StatGain_C, a
            // unit's, its numbers as the trait's: then the run that went to that unit). An item's effect given by the item
            // itself bears its target's ("effect@TFTItem_N"): the holder, or another unit of this fight that neither has a
            // tied delay of that ability itself nor an ability of its own that names the effect.
            let waiting = |i: usize| -> Option<usize> {
                // an effect that comes into force and changes no number (asc::phase_wait, the overtime's immunity): all its run does is take
                // other effects off its unit, so it stands at the first such end there that no timer due now is named for
                if let Some((unit, _)) = v[i].key.borrow().as_ref().filter(|k| k.1 == n!("in force")) {
                    return list.iter().position(|(u, c, used)| !used.get() && u == unit && c.as_str().ends_with(EXPIRE_SUFFIX) && !named.iter().any(|k| k.0 == *u && k.1 == *c));
                }
                let (unit, ability) = v[i].setter.borrow().clone()?;
                let named_by = |a: &ObjRef, c: Name| self.image.named_classes(a.cls).contains(&c) || a.props().values().any(|x| x.class_name() == Some(c));
                let effect = |c: &Name| c.as_str().split_once("@TFTItem_").map_or(*c, |x| Name::new(x.0));
                let open = |(u, c, used): &(Name, Name, Cell<bool>)| !used.get() && named_by(&ability, effect(c)) && !named.iter().any(|k| k.0 == *u && k.1 == *c);
                let units: Vec<ObjRef> = self.boards.borrow().iter().flat_map(|b| b.all_units()).collect();
                let hit = |u: &Name, c: &Name| {
                    let Some(s) = units.iter().filter_map(asc::asc_of).find(|s| s.owner_key() == *u) else { return false };
                    let same = tied.iter().any(|x| x.1.is_none() && v[x.0].setter.borrow().as_ref().is_some_and(|(o, a)| *o == *u && a.cls == ability.cls));
                    let names = s.specs.borrow().iter().any(|x| x.instances.borrow().iter().any(|a| named_by(a, effect(c))));
                    !same && !names
                };
                // the side of a trait or an augment ("DA_X@1"), and of a unit
                let holder = |n: &Name| n.as_str().strip_prefix("DA_").and_then(|x| x.rsplit_once('@')).and_then(|x| x.1.parse::<i64>().ok());
                let of = |n: &Name| units.iter().find(|u| asc::asc_of(u).is_some_and(|s| s.owner_key() == *n));
                let team = holder(&unit).or_else(|| of(&unit).and_then(|u| actor(u).actor().map(|a| a.team.get())));
                let theirs = |u: &Name| *u == unit || (team.is_some() && holder(u) == team);
                // a trait's or an augment's ability that gives its effect in the name of a unit of its side, which has no
                // ability of its own that names it (GA_Annie19_HeroAugment_Manager_C, the augment's, puts Annie on Tibbers as
                // Annie)
                let through = |x: &(Name, Name, Cell<bool>)| {
                    holder(&unit).is_some()
                        && of(&x.0).is_some_and(|u| {
                            let own = asc::asc_of(u).is_some_and(|s| s.specs.borrow().iter().any(|p| p.instances.borrow().iter().any(|a| named_by(a, effect(&x.1)))));
                            !own && actor(u).actor().map(|a| a.team.get()) == team
                        })
                };
                // ... and one that only takes an effect off its own unit: the case has that run under the removal's name, as
                // an end's (no end of that effect is due itself): two Jhins' attacks let go again at one instant
                // (GE_Jhin19_BlockAttackTemporarily_C)
                let lets_off = |(u, c, used): &(Name, Name, Cell<bool>)| {
                    !used.get()
                        && *u == unit
                        && c.as_str().strip_suffix(EXPIRE_SUFFIX).is_some_and(|e| self.image.named_classes(ability.cls).contains(&Name::new(e)))
                        && !v.iter().any(|t| due(t) && t.key.borrow().as_ref().is_some_and(|k| k.0 == *u && k.1 == *c))
                };
                let fits = |x: &(Name, Name, Cell<bool>)| lets_off(x) || open(x) && (theirs(&x.0) || through(x) || (x.1.as_str().contains("@TFTItem_") && hit(&x.0, &x.1)));
                let targets = order.targets.borrow();
                let went_to = |p: usize| targets.get(&order.cur.get()).and_then(|t| t.get(p)).copied();
                (0..list.len()).find(|&p| went_to(p) == Some(unit) && fits(&list[p])).or_else(|| list.iter().position(fits))
            };
            let delays: Vec<(usize, usize)> = tied.iter().filter(|x| x.1.is_none()).filter_map(|x| Some((x.0, waiting(x.0)?))).collect();
            let placed = tied.iter().filter_map(|&(i, p)| p.map(|p| (i, p))).min_by_key(|x| x.1);
            // (FC_TIE_DEBUG=@FRAME: the tied delays without a name, each with the run it stands at)
            if let Some(u) = crate::env_once!("FC_TIE_DEBUG").filter(|u| u.split(',').any(|x| x.strip_prefix('@').and_then(|f| f.parse().ok()) == Some(order.cur.get()))) {
                let nameless: Vec<String> = tied
                    .iter()
                    .filter(|x| x.1.is_none())
                    .map(|x| {
                        let by = v[x.0].setter.borrow().as_ref().map(|(who, a)| format!("{who} {}", a.cls));
                        format!("{by:?} due {:.9} at {:?}", v[x.0].time.get(), delays.iter().find(|d| d.0 == x.0).map(|d| d.1))
                    })
                    .collect();
                if !nameless.is_empty() {
                    eprintln!("TIEN {u} nameless {nameless:?} placed {placed:?} runs {:?}", list.iter().map(|x| format!("{}|{}{}", x.0, x.1, if x.2.get() { "*" } else { "" })).collect::<Vec<_>>());
                }
            }
            if let Some(&(i, p)) = delays.iter().min_by_key(|x| (x.1, x.0)) {
                if placed.map_or(true, |x| p < x.1) {
                    return Some(i);
                }
            }
            let Some((bi, bp)) = placed else {
                // No tied timer placed by the frame's runs: Unreal's heap order decides (the root is popped), over the timers
                // of every board, which one board alone does not hold. A tied timer whose name the case does not run in this
                // frame did not run first: it goes after the tied timers the case says nothing against. (GA_DrMundo19_Spell's
                // looping Handle Trigger Area and its WaitDelay(Duration 5) whose end clears that timer fall due at the very
                // same expiry.) A match has all the timers and the heap decides
                let absent = |i: usize| ident(&v[i]).is_some_and(|k| first_of(&k).is_none());
                // One ability's delays on several units that only take an effect off, which is no run of the case: they stand
                // by the removals it has of what that ability's script names (two Jhins that shoot in one frame have their
                // attacks let go again in one frame)
                let ends = self.part::<PhaseEnds>("phase ends");
                let ends = ends.0.borrow();
                let lets_go = |i: usize| -> Option<(Name, usize)> {
                    let (unit, ability) = v[i].setter.borrow().clone()?;
                    let named = self.image.named_classes(ability.cls);
                    ends.iter().position(|x| x.0 == order.cur.get() && x.1 == unit && named.contains(&x.2)).map(|p| (ability.cls, p))
                };
                if tied.len() > 1 && tied.iter().all(|x| ident(&v[x.0]).is_none()) {
                    let known: Vec<(usize, Option<(Name, usize)>)> = tied.iter().map(|x| (x.0, lets_go(x.0))).collect();
                    if let Some((_, Some((cls, _)))) = known.first() {
                        if known.iter().all(|x| x.1.is_some_and(|y| y.0 == *cls)) {
                            return known.iter().min_by_key(|x| (x.1.map(|y| y.1), x.0)).map(|x| x.0);
                        }
                    }
                }
                if tied.iter().any(|x| x.0 == 0) && absent(0) {
                    return tied.iter().map(|x| x.0).filter(|&i| !absent(i)).min_by(|a, b| v[*a].time.get().total_cmp(&v[*b].time.get()).then(a.cmp(b)));
                }
                return None;
            };
            // the case runs a due timer before the placed one that is not tied yet, because one of these must be over before
            // it: that one goes first, so that the next look finds the two tied
            let waits = |(u, c, used): &(Name, Name, Cell<bool>)| !used.get() && v.iter().any(|t| due(t) && !level(t) && ident(t).is_some_and(|k| k.0 == *u && k.1 == *c));
            if list[..bp].iter().any(waits) {
                let latest = |i: usize| v[i].time.get() + v[i].loose.get().1;
                let &(i, p) = tied.iter().min_by(|a, b| latest(a.0).total_cmp(&latest(b.0)))?;
                if let Some(p) = p {
                    list[p].2.set(true);
                    order.placed.set(true);
                }
                return Some(i);
            }
            // an unplaced tied timer goes first when the case shows an earlier run, not yet taken, that no live timer's name
            // accounts for: the run of a timer that cannot be named yet (Spirit Visage's first heal, its timer unnamed until
            // it runs); the first of them in the heap's order
            // not one whose own number has no run: it is known, and the case does not run it first
            let silent = |i: usize| v[i].rank.get() != 0 && ident(&v[i]).is_some_and(|k| first_of(&k).is_some());
            let unplaced: Vec<usize> = tied.iter().filter(|x| x.1.is_none() && !silent(x.0) && !delays.iter().any(|d| d.0 == x.0)).map(|x| x.0).collect();
            // `named`: the names of the timers due now only: a looping tick of one of Draven's three rifts, unnamed while its
            // runs had applied nothing, is a "GE_Draven19_SpellSecondaryDamage_C" run though the other rifts' timers, not due
            // now, carry that name.
            // A run of a unit this fight does not hold, a bench unit's mana tick, cannot be a tied timer's. A run bears the
            // name of who gave its first effect: a unit of the fight, a dead one too, or a trait or an augment, "DA_X@1".
            let ours: Vec<Name> = self.boards.borrow().iter().flat_map(|b| b.all_units()).filter_map(|u| actor(&u).actor().map(|a| a.key)).collect();
            let held = |u: &Name| ours.contains(u) || u.as_str().strip_prefix("DA_").and_then(|x| x.rsplit_once('@')).is_some_and(|x| x.1.parse::<i64>().is_ok());
            // (a run known only by the number it changed is no sign of one)
            let unknown = |u: &Name, c: &Name| !c.as_str().starts_with(ATTRIBUTE_RUN) && held(u) && !named.iter().any(|k| k.0 == *u && k.1 == *c);
            let unknown_before = list[..bp].iter().any(|(u, c, used)| !used.get() && unknown(u, c));
            if !unplaced.is_empty() && unknown_before {
                if crate::env_once!("FC_TIE_DEBUG").is_some() {
                    let unk: Vec<String> = list[..bp].iter().filter(|(u, c, used)| !used.get() && held(u) && !named.iter().any(|k| k.0 == *u && k.1 == *c)).map(|x| format!("{}|{}", x.0.as_str(), x.1.as_str())).collect();
                    eprintln!("TIEU f{} unplaced first; unknown before {:?}", order.cur.get(), unk);
                }
                return Some(*unplaced.iter().min().unwrap());
            }
            if let Some(u) = crate::env_once!("FC_TIE_DEBUG") {
                let id = |t: &Rc<Timer>| ident(t).map(|k| format!("{}|{}", k.0.as_str(), k.1.as_str())).unwrap_or_default();
                // each with its effect's handle, each run with the case's effect number: what pairs two of one name
                let names: Vec<String> = tied.iter().map(|x| format!("{} #{}", id(&v[x.0]), v[x.0].rank.get())).collect();
                let number = |p: usize| ids.and_then(|x| x.get(p)).copied().unwrap_or(0);
                // names, a frame or both, several with a comma: "UNIT@499,@81"; the whole run list a line: never for every
                // unit of a fight
                let wanted = u.split(',').any(|u| {
                    let (u, at_frame) = u.split_once('@').unwrap_or((u, ""));
                    (at_frame.is_empty() || at_frame.parse() == Ok(order.cur.get())) && names.iter().any(|x| x.contains(u))
                });
                if wanted {
                    eprintln!("TIE f{} pick {} #{} tied {:?} list {:?}", order.cur.get(), id(&v[bi]), v[bi].rank.get(), names, list.iter().enumerate().map(|(p, x)| format!("{}|{} #{}{}", x.0.as_str(), x.1.as_str(), number(p), if x.2.get() { "*" } else { "" })).collect::<Vec<_>>());
                }
            }
            list[bp].2.set(true);
            order.placed.set(true);
            order.placed_at.set(bp);
            order.not_over.set(false);
            Some(bi)
        })();
        match pick {
            Some(i) if i > 0 => {
                let mut v = self.timers.borrow_mut();
                let t = v.swap_remove(i);
                if i < v.len() {
                    heap_down(&mut v, i);
                    heap_up(&mut v, i);
                }
                t
            }
            _ => self.pop_timer().unwrap(),
        }
    }

    /// When the first live timer or latent action is due (None: none waits).
    pub fn next_timer_due(&self) -> Option<f64> {
        let now = self.now.get();
        let latent = self.next_latent_due();
        // on the world's clock: the timer clock's expiry less its lag behind the world
        let lag = now - self.timer_clock.get();
        let pend = self.pending_timers.borrow().iter().filter(|t| !t.dead.get()).map(|t| now + t.time.get()).fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a: f64| a.min(x))));
        let act = self.timers.borrow().iter().filter(|t| !t.dead.get()).map(|t| t.time.get() + lag).fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a: f64| a.min(x))));
        let timer = match (pend, act) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match (latent, timer) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Unreal's FTimerManager::GetTimerRemaining.
    pub fn timer_left(&self, t: Option<&Rc<Timer>>) -> f64 {
        let Some(t) = t else { return -1.0 };
        if t.dead.get() {
            return -1.0;
        }
        if let Some(r) = self.running.borrow().as_ref() {
            if Rc::ptr_eq(r, t) {
                return 0.0;
            }
        }
        // GetTimerRemaining: a pending timer's delay; an active one's expiry less the manager's clock
        if t.pending.get() {
            return t.time.get();
        }
        t.time.get() - self.timer_clock.get()
    }

    /// The time of a face-target turn (ActorN::face_goal), whatever the angle.
    /// Turns are rotation layers of the unit's movement component (RotLayer): a face-target turn is a request of priority 3
    /// (eased over its Duration 0.15, BlendOut 0.15, persisting, following its target); a step one of priority 4
    /// (RotationBlendIn 0.15, BlendOut 0.15, persisting, cancelled when the step arrives); a timeline's facing part one of
    /// priority 9; each starts at its request's time and is blended in order of priority, then age.
    pub const TURN_TIME: f64 = 0.15;

    fn turn_units(&self, _dt: f64) {
        let now = self.now.get();
        let boards = self.boards.borrow();
        for b in boards.iter() {
            if b.state.get() != 1 {
                continue;
            }
            for u in b.units.borrow().iter() {
                let Some(e) = crate::asc::actor_ext(u) else { continue };
                let Some(a) = e.actor() else { continue };
                if !a.rot_layers.borrow().is_empty() || a.rot_live.get() {
                    eval_rotation(a, now);
                }
                frame_rotation_identity(a, now);
                if let Some((from, to, t0, blend)) = a.face_blend.get() {
                    let frac = if blend > 0.0 { ((now - t0) / blend).clamp(0.0, 1.0) } else { 1.0 };
                    let y = if frac >= 1.0 { to } else { from + (to - from) * frac };
                    a.forward.set((y.cos(), y.sin(), 0.0));
                    if frac >= 1.0 {
                        a.face_blend.set(None);
                    }
                }
            }
        }
        // Actors outside the boards' unit lists turn too: the movement handler evaluates every actor's rotation layers, not
        // only the board's units (Jhin's violins, DA_Jhin19_Violin, face the target through CD_Jhin19_ViolinFacing). The order
        // of these updates shows nowhere: none reads another's new facing, and each is written at its own slot
        // (hold_transforms).
        let listed: std::collections::HashSet<*const crate::value::Obj> = boards.iter().filter(|b| b.state.get() == 1).flat_map(|b| b.units.borrow().iter().map(|u| Rc::as_ptr(u)).collect::<Vec<_>>()).collect();
        let others: Vec<ObjRef> = self.actors.borrow().iter().filter(|u| !listed.contains(&Rc::as_ptr(u))).cloned().collect();
        for u in others {
            let Some(e) = crate::asc::actor_ext(&u) else { continue };
            let Some(a) = e.actor() else { continue };
            if !a.rot_layers.borrow().is_empty() || a.rot_live.get() {
                eval_rotation(a, now);
            }
            frame_rotation_identity(a, now);
        }
    }

    /// The first tick of a tick function switched on in the middle of a frame still comes in that frame (in the later of its
    /// own group and the next one that takes any): inside the tick groups after them (newly_spawned), after them at the frame's
    /// end (late_group). Outside a frame: in the next one's own group (next_pre_physics; a projectile's is TG_PrePhysics).
    pub fn first_tick(&self, step: Box<dyn FnOnce(&World)>) {
        let list = if self.in_tick_groups.get() {
            &self.newly_spawned
        } else if self.in_frame.get() {
            &self.late_group
        } else {
            &self.next_pre_physics
        };
        list.borrow_mut().push(step);
    }

    /// The frame's last group and what it adds (released at most 101 times; what is left then is dropped).
    fn run_late_group(&self) {
        let before = crate::events::set_pass("newly spawned");
        for _ in 0..102 {
            let list = std::mem::take(&mut *self.late_group.borrow_mut());
            if list.is_empty() {
                break;
            }
            for f in list {
                f(self);
            }
        }
        self.late_group.borrow_mut().clear();
        crate::events::set_pass(before);
    }

    /// The combat update of the fights' start frame, where the round's tick stands before it (the combat started in the same
    /// frame's round tick; this frame's movement, timelines and timers are behind it), then the frame's end.
    pub fn start_frame_update(&self, boards: &[Rc<Board>]) {
        self.in_frame.set(true);
        self.in_combat_update.set(true); // what joins inside the update waits for the merge
        self.combats_update(boards);
        self.in_combat_update.set(false);
        self.run_late_group();
        self.in_frame.set(false);
    }

    /// The combat subsystem's update of its combats: the walk round all of them, then the ends are told, for each combat that
    /// ended in it, in its order.
    fn combats_update(&self, boards: &[Rc<Board>]) {
        crate::carried::hear_elsewhere(self, false);
        for b in boards {
            b.step(self);
        }
        crate::carried::hear_elsewhere(self, true);
        for _ in boards.iter().filter(|b| b.strip_due.take()) {
            asc::combat_told(self, true);
        }
    }

    pub fn tick(&self, dt: f64) {
        let pass = self.tick_to_combats(dt);
        self.tick_rest(pass, dt);
    }

    /// The frame up to the end of the combat subsystem's update, where the combats that ended in it are told (after all boards
    /// have been walked): the match tells them between the two parts. Gives the event pass the frame began in, for tick_rest.
    pub fn tick_to_combats(&self, dt: f64) -> &'static str {
        self.in_frame.set(true);
        self.dt.set(dt);
        self.now.set(self.now.get() + dt);
        self.frame.set(self.frame.get() + 1);
        // the timer manager has not ticked in this frame yet, for what runs before the movement too (a case's army refreshes):
        // a timer set now waits as pending and counts from this frame's clock
        self.timers_done.set(false);
        if self.phase.get() == PHASE_COMBAT {
            // the classes a fight frame runs on, noted as used
            for c in ["TFTTickSubsystem", "TFTMovementSubsystem", "TFTCombatSubsystem", "TFTMovementComponent", "TFTTargetingComponent"] {
                crate::vm::note_live("frame runtime", c);
            }
            // an actor made for a fighting army from outside the fight (another player's shop or loot: the case's
            // "army_refreshes") pushes its data, and the army refreshes at once, first in the frame
            let order = self.part::<TickOrder>("tick order");
            let teams = order.refreshes.borrow_mut().remove(&order.cur.get());
            if let Some(teams) = teams {
                let before = crate::events::set_pass("army refresh");
                // from a case: its one board
                let boards: Vec<Rc<Board>> = self.boards.borrow().clone();
                for (t, b) in teams.into_iter().flat_map(|t| boards.iter().map(move |b| (t, b))) {
                    self.army_refreshed_at(b, t);
                }
                crate::events::set_pass(before);
            }
        }
        // the part of the frame each event comes from (events::set_pass)
        let pass_before = crate::events::set_pass("movement");
        // The frame's start hands out the switched-on tick functions in the order of their places. In TG_DuringPhysics the
        // armies' ability systems come before the Chrono pass, the units', traits' and items' after it: the armies are made
        // before the tick subsystem's functions, the others later (tick_places_of_a_match). Whoever takes a place an army gave
        // back ticks before the timelines too. The set of a case's fight is taken by kind.
        self.tick_keep_ends();
        self.places_by_record();
        let on: Vec<(usize, Rc<crate::asc::AscN>)> = self.tick_places.borrow().iter().enumerate().filter_map(|(i, k)| if let Some(TickKey::Asc(a)) = k { Some((i, a.clone())) } else { None }).collect();
        for (_, a) in &on {
            a.handed.set(self.frame.get());
        }
        let chrono = self.tick_chrono.get();
        let (early, late): (Vec<_>, Vec<_>) = on.into_iter().partition(|(i, a)| chrono.map_or_else(|| crate::natives_board::is_army(&a.owner()), |c| *i < c));
        let (army_systems, unit_systems): (Vec<_>, Vec<_>) = (early.into_iter().map(|x| x.1).collect(), late.into_iter().map(|x| x.1).collect());
        self.in_tick_groups.set(true);
        // the facings as the last evaluate left them, before this frame's rotation layers are evaluated: an actor's transform
        // (place and rotation) is written only in the ActorTransforms evaluate, so a move following a target reads its facing
        // of the last frame. Every unit of the world, those off the boards' lists too (Jhin's violins)
        let before: Vec<Transform> = self.actors.borrow().iter().filter(|u| u.cls == n!("TFTCharacter")).filter_map(Transform::of).collect();
        *self.frame_fwd.borrow_mut() = before.iter().map(|t| (t.key, t.forward)).collect();
        *self.frame_tilt.borrow_mut() = before.iter().filter_map(|t| Some((t.key, t.tilt?))).collect();
        for t in &before {
            actor(&t.unit).actor().unwrap().updating.set(true);
        }
        self.moves_updating.set(true);
        self.turn_units(dt);
        let _gt = crate::prof::enter(n!("tick: tickers"));
        self.before_timelines.set(true);
        let tickers: Vec<Rc<dyn Ticker>> = self.tickers.borrow().clone();
        // TG_PrePhysics: the movement handler, the registered components in slot order (the count as the walk begins), each
        // updating its moves (in request order) and listed once; then the ActorTransforms group: each listed component's
        // evaluate in listed order writes the actor's place (SetActorTransform) and hands its queued events to the moves'
        // delegates (a step's snap to its hex, OnMovementComplete). A move that follows an actor reads that actor's place in
        // its update, written by the last evaluate: a homing flight reads its target's place of the last frame. The engine
        // writes a unit's place in its update, so the flights are updated first (they read the places of the last frame); a
        // unit's timeline move following another unit reads its target's place from before the walk (World::walk_place).
        crate::events::set_pass("movement");
        // The flights' updates: each reads the places the last evaluates left (a flight's own update leaves its result for
        // its evaluate: ProjectileN::next), so their order among themselves and against the units' does not matter.
        for o in &tickers {
            if o.pre_physics() && o.ticking() && !o.late() {
                o.tick(self, dt);
            }
        }
        let mut by_mover: HashMap<Name, Vec<usize>> = HashMap::default();
        for (i, o) in tickers.iter().enumerate() {
            if let Some(k) = o.mover() {
                by_mover.entry(k).or_default().push(i);
            }
        }
        let walk: Vec<Option<Name>> = self.move_slots.borrow().iter().map(|x| if x.1 { None } else { x.0 }).collect();
        // the listed movers' places before the walk: an actor's place is written only in the ActorTransforms evaluate, so a
        // move following an actor reads its place of the last frame (World::walk_place). Every unit is listed
        *self.walk_old.borrow_mut() = before.iter().map(|t| (t.key, t.pos)).collect();
        self.in_movement.set(true);
        let mut listed: Vec<Name> = Vec::new();
        for k in walk.into_iter().flatten() {
            let Some(idxs) = by_mover.get(&k) else {
                listed.push(k);
                continue;
            };
            for &i in idxs {
                let o = &tickers[i];
                if o.ticking() && !o.late() {
                    o.tick(self, dt);
                }
            }
            listed.push(k);
        }
        self.in_movement.set(false);
        // marked slots (left while the walk ran) are freed now the walk is over
        for x in self.move_slots.borrow_mut().iter_mut() {
            if x.1 {
                *x = (None, false);
            }
        }
        // a mover without a place: none is expected, as every mover registers; updated after the walk so that nothing stands
        // still by mistake
        for o in tickers.iter().filter(|o| o.mover().is_some_and(|k| !listed.contains(&k))) {
            if o.ticking() && !o.late() {
                o.tick(self, dt);
            }
        }
        // The ActorTransforms walk takes the components in the movement walk's order; each one's evaluate moves its actor,
        // tells its overlaps and then its queued move events (a unit's step or dash its task or part, a flight that has
        // arrived its state machine: OnArrived, OnStopped and OnDestroy with all the scripts hang on them), and only then
        // comes the next. So whoever is listed later still stands at its place (and facing) of the last frame: the units' new
        // ones, written by their updates above, are taken back until their slot.
        crate::events::set_pass("actor transforms");
        self.moves_updating.set(false);
        self.hold_transforms(before, &listed);
        self.walk_as_recorded(&mut listed);
        // the fights' units, for the overlap update that each one's write runs (unit_placed), and those no army has
        // (stands_loose): the write asks for no army. Teemo's rod, carried into an area, is met in the frame it comes there,
        // not when the area next moves
        let seats: Vec<(Name, ObjRef)> = self
            .boards
            .borrow()
            .iter()
            .flat_map(|b| b.units.borrow().iter().chain(b.loose.borrow().iter().filter(|u| !crate::natives_more::pooled(u))).filter_map(|u| actor(u).actor().map(|a| (a.key, u.clone()))).collect::<Vec<_>>())
            .collect();
        let seat_of: HashMap<Name, usize> = seats.iter().enumerate().map(|(i, s)| (s.0, i)).collect();
        for k in &listed {
            self.write_transform(*k);
            // the evaluate writes the actor's place (SetActorTransform, no sweep) before it hands over the move events:
            // Unreal's overlap update runs in that write
            let shape = self.overlap_shapes.borrow().get(k).and_then(|s| s.upgrade());
            if let Some(s) = shape {
                s.evaluated(self);
                if s.gone() {
                    self.shape_off(*k);
                    self.move_unregister(*k);
                }
                continue;
            }
            if let Some(&i) = seat_of.get(k) {
                self.unit_placed(&seats[i].1);
            }
            self.tell_move_events(*k);
        }
        for s in seats.iter().filter(|s| !listed.contains(&s.0)) {
            self.unit_placed(&s.1);
        }
        // events of a unit without a place: none expected (they are told in the listed component's own evaluate); told last so
        // that none is lost
        let lost = std::mem::take(&mut *self.move_events.borrow_mut());
        for (_, f) in lost {
            f(self);
        }
        // The actors' own TG_PrePhysics ticks, after the tick subsystem's walks: the first steps of flights fired outside the
        // last frame's tick groups or fired again in this frame's walk, then the state machine of the others
        // (ProjectileN::actor_step: a Linger's end, the return to the pool). A flight in the air only polls its move there:
        // every landing has been told in the walk.
        crate::events::set_pass("pre physics");
        let first: Vec<Box<dyn FnOnce(&World)>> = std::mem::take(&mut *self.next_pre_physics.borrow_mut());
        for f in first {
            f(self);
        }
        // in the set's order (one without a place, none expected, last)
        let mut flights: Vec<(usize, &Rc<dyn Ticker>)> = {
            let places = self.tick_places.borrow();
            let at: HashMap<Name, usize> = places.iter().enumerate().filter_map(|(i, k)| if let Some(TickKey::Flight(n)) = k { Some((*n, i)) } else { None }).collect();
            tickers.iter().filter(|o| o.pre_physics()).map(|o| (o.tick_key().and_then(|k| at.get(&k).copied()).unwrap_or(usize::MAX), o)).collect()
        };
        flights.sort_by_key(|x| x.0);
        for (_, o) in flights {
            if o.ticking() && !o.late() {
                o.actor_tick(self);
            }
        }
        // TG_DuringPhysics: the armies' ability systems (their ticking tasks), the Chrono pass, the units' (see `on` above). A
        // chrono retarget asked by a wait (OnTargetInvalid -> SetTargetActor) so reaches its flight at the next frame's Chrono
        // pass, after the flight's own arrival in TG_PrePhysics: Yunara's orb lands on its dead target.
        crate::events::set_pass("tasks");
        self.in_during.set(true);
        for a in &army_systems {
            crate::natives_gas::tick_tasks(self, a, dt);
        }
        self.before_timelines.set(false);
        // The timeline pass: the tick subsystem's Chrono handler. The run list is the Chrono slots as the pass begins (slots
        // removed in the last pass freed first); unit by unit in slot order, each unit's timeline component is updated: every
        // timeline of the unit in start order, then again those started on it during this update, up to 20 more times. A
        // timeline started on another unit plays in this pass only if that unit is in the run list after the one updating;
        // else from the next frame. A unit with no timeline left after its update leaves the list. One started outside the
        // pass (the units' walk, timers) first plays at the next frame at age 0 (born < frame). Movement (TG_PrePhysics) is
        // before; the timers and the combat update (Board::step) after (Unreal's tickable objects).
        drop(tickers);
        // The pass begins by freeing the slots marked in the last one, whether or not any timeline is left to play: a frame
        // with no timeline still frees them.
        for x in self.chrono_slots.borrow_mut().iter_mut() {
            if x.1 {
                *x = (None, false);
            }
        }
        crate::events::set_pass("timelines");
        if !self.tickers.borrow().is_empty() {
        self.in_timelines.set(true);
        let frame = self.frame.get();
        // owners the case's last list lacks (their component left it, or joined since): a timeline started on one during this
        // pass waits for the next frame
        let mut outside: Vec<Name> = Vec::new();
        let run: Vec<Name> = {
            let s = self.chrono_slots.borrow();
            let own: Vec<Name> = s.iter().filter_map(|x| x.0).collect();
            let rec = self.chrono_record.borrow();
            let now = self.now.get();
            match rec.iter().filter(|(t, _)| *t < now - 1e-6).last().or(rec.first()) {
                Some((_, l)) => {
                    let mut run: Vec<Name> = Vec::new();
                    for k in l.iter() {
                        if !run.contains(k) {
                            run.push(*k);
                        }
                    }
                    // an owner the case's last list lacks (its component joined since, in the first free slot) goes where its
                    // own slot is: after the nearest owner before it in the own list that the run holds, else first (a list
                    // the case has in part: who is not in it stands behind all it shows)
                    let told = self.part::<crate::told_order::TimelinesTold>("timelines told");
                    // The case's next list, when it holds the joiner, shows the slot it took: after the nearest owner before
                    // it there that the run holds (the slot a component takes is kept until it leaves).
                    let next: Option<&Vec<Name>> = rec.iter().find(|(t, _)| *t >= now - 1e-6).map(|(_, l)| l);
                    for (i, k) in own.iter().enumerate() {
                        if run.contains(k) {
                            continue;
                        }
                        let by_next = next.and_then(|nl| {
                            let j = nl.iter().position(|x| x == k)?;
                            Some(nl[..j].iter().rev().find_map(|p| run.iter().position(|r| r == p)).map_or(0, |p| p + 1))
                        });
                        let at = by_next.or_else(|| told.cut.get().then_some(run.len())).unwrap_or_else(|| own[..i].iter().rev().find_map(|p| run.iter().position(|r| r == p)).map_or(0, |p| p + 1));
                        run.insert(at, *k);
                        outside.push(*k);
                    }
                    told.arrange(&mut run, &outside, self.part::<TickOrder>("tick order").cur.get());
                    run
                }
                None => own,
            }
        };
        // BISECT_CREATION_ORDER=1 (a diagnostic): the pass in creation order instead of slot order.
        static BISECT_CO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let bisect_co = *BISECT_CO.get_or_init(|| std::env::var("BISECT_CREATION_ORDER").is_ok());
        let run = if bisect_co { Vec::new() } else { run };
        let n0 = self.tickers.borrow().len();
        let mut owners: Vec<Option<Name>> = Vec::with_capacity(n0);
        let mut by_owner: HashMap<Name, Vec<usize>> = HashMap::default();
        // owners whose component already holds a live timeline at the start of the pass (in the Chrono list before the pass
        // begins, even where the case's last list is older)
        let mut active_before: std::collections::HashSet<Name> = std::collections::HashSet::default();
        {
            let t = self.tickers.borrow();
            for (i, o) in t.iter().enumerate() {
                let own = if o.late() { o.owner() } else { None };
                owners.push(own);
                if let Some(k) = own {
                    by_owner.entry(k).or_default().push(i);
                    if o.ticking() && o.born() < frame {
                        active_before.insert(k);
                    }
                }
            }
        }
        let mut ran: Vec<*const ()> = Vec::new();
        // FE_RUN=T1,T2 (stderr): the run list at world times T1..T2
        static RUNW: std::sync::OnceLock<Option<(f64, f64)>> = std::sync::OnceLock::new();
        if let Some((t1, t2)) = *RUNW.get_or_init(|| std::env::var("FE_RUN").ok().and_then(|v| v.split_once(',').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap())))) {
            if self.now.get() >= t1 && self.now.get() <= t2 {
                eprintln!("RUN {:.3} {}", self.now.get(), run.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(" "));
            }
        }
        static DEFER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let defer = *DEFER.get_or_init(|| std::env::var("FE_DEFER").is_ok());
        for k in &run {
            self.chrono_cur.set(Some(*k));
            let mut from = n0;
            for round in 0..21 {
                let items: Vec<Rc<dyn Ticker>> = {
                    let t = self.tickers.borrow();
                    let mut v: Vec<Rc<dyn Ticker>> = Vec::new();
                    if round == 0 {
                        if let Some(idxs) = by_owner.get(k) {
                            v.extend(idxs.iter().map(|&i| t[i].clone()));
                        }
                    }
                    if from < t.len() {
                        v.extend(t[from..].iter().filter(|o| o.late() && o.owner() == Some(*k)).cloned());
                        from = t.len();
                    }
                    v
                };
                if items.is_empty() {
                    break;
                }
                for o in items {
                    if defer {
                        ran.push(Rc::as_ptr(&o) as *const ());
                    }
                    // the pass walks the handler's list with its count read once at the start: a component that joins during
                    // the pass is not in this pass, so its new timeline first plays on the next frame. A component that
                    // ALREADY held a live timeline at the start of the pass (`active_before`) was in the list even when the
                    // case's last list is older, and its own loop ticks new instances added to it in the same frame (Yone,
                    // running CD_Yone19_CastAnim_Part1, starts CD_Yone19_SpellMissile in it).
                    let joined_now = o.pass_born() == frame && !active_before.contains(k) && outside.contains(k);
                    if o.ticking() && o.born() < frame && !joined_now {
                        o.tick(self, dt);
                    }
                }
            }
            // (its owner went to the pool in this very update)
            if self.chrono_gone.replace(false) {
                self.end_timelines(*k);
            }
            // the end of a component's update: with no instance left, pending or active, it leaves the list (the slot marked
            // now, freed as the next pass begins) and comes back in the first free slot when a timeline starts on it again.
            // What holds a unit is any live timeline: the dead's CD_Death, a 2- or 3-star's star-up in its phase "Loop", the
            // area triggers, an effect's; a standing 1-star without one is out. With a case's lists the pass takes its order
            // from them: its own slots are kept.
            if self.chrono_record.borrow().is_empty() {
                let live = {
                    let t = self.tickers.borrow();
                    let own = by_owner.get(k).into_iter().flatten().map(|&i| &t[i]);
                    let live = own.chain(t[n0..].iter().filter(|o| o.late() && o.owner() == Some(*k))).any(|o| o.ticking());
                    live
                };
                if !live {
                    self.chrono_unregister(*k);
                }
            }
        }
        self.chrono_cur.set(None);
        // FE_DEFER=1 (stderr): timelines started in this pass on a unit already updated, which wait for the next frame
        if defer {
            let t = self.tickers.borrow();
            for o in t[n0.min(t.len())..].iter().filter(|o| o.late() && o.ticking() && !ran.contains(&(Rc::as_ptr(o) as *const ()))) {
                if let Some(k) = o.owner() {
                    eprintln!("DEFER {:.3} frame {} owner {} {}", self.now.get(), frame, k.as_str(), if run.contains(&k) { "(passed)" } else { "(not in the list)" });
                }
            }
        }
        // a timeline with neither source nor owner: every play here has an owner; after the units, in start order, should one
        // come
        let mut i = 0;
        loop {
            let o = {
                let t = self.tickers.borrow();
                if i >= t.len() {
                    break;
                }
                t[i].clone()
            };
            let own = if bisect_co { None } else if i < n0 { owners[i] } else if o.late() { o.owner() } else { None };
            i += 1;
            if own.is_none() && o.ticking() && o.late() && o.born() < frame {
                if defer {
                    eprintln!("OWNERLESS {:.3} {}", self.now.get(), o.label());
                }
                o.tick(self, dt);
            }
        }
        self.in_timelines.set(false);
        }
        // the group after Chrono in the same tick function (the flights without an actor)
        if let Some(f) = self.projectiles_handler.get() {
            crate::events::set_pass("projectiles");
            f(self);
        }
        crate::events::set_pass("tasks");
        for a in &unit_systems {
            crate::natives_gas::tick_tasks(self, a, dt);
        }
        // the systems switched on in TG_PrePhysics, in the order they were
        let on_now: Vec<Rc<crate::asc::AscN>> = std::mem::take(&mut *self.tick_on_now.borrow_mut());
        for a in &on_now {
            crate::natives_gas::tick_tasks(self, a, dt);
        }
        {
            // what ticks here and is no task of an ability system (natives_board PendingTeleport)
            let tickers: Vec<Rc<dyn Ticker>> = self.tickers.borrow().clone();
            for o in &tickers {
                if o.ticking() && !o.late() && o.mover().is_none() && !o.pre_physics() {
                    o.tick(self, dt);
                }
            }
        }
        drop(_gt);
        // the newly spawned group (Unreal's RunTickGroup: released again while it has tasks, at most 101 times): tick
        // functions added during the groups above take their first tick here, in the order added
        crate::events::set_pass("newly spawned");
        for _ in 0..101 {
            let fresh: Vec<Box<dyn FnOnce(&World)>> = std::mem::take(&mut *self.newly_spawned.borrow_mut());
            if fresh.is_empty() {
                break;
            }
            for f in fresh {
                f(self);
            }
        }
        self.in_tick_groups.set(false);
        self.in_during.set(false);
        // Unreal's UWorld::Tick: the tick groups PrePhysics .. PostPhysics (movement, timelines, tasks: above), then the
        // latent pass, then the timer manager, then the tickable objects (the combat update: Board::step), then PostUpdateWork
        // and LastDemotable.
        crate::events::set_pass("latent");
        self.process_latents(dt);
        let _gn = crate::prof::enter(n!("tick: timers"));
        self.in_timers.set(true);
        // (SetTimerForNextTick's timers are in the heap: set_timer_for_next_tick)
        crate::events::set_pass("timers");
        // the manager's clock moves by the frame's delta (a float); a timer is due when its expiry is below it
        self.timer_clock.set(self.timer_clock.get() + dt as f32 as f64);
        let clock = self.timer_clock.get();
        if let Some(u) = crate::env_once!("PTIMER_DEBUG") {
            let order = self.part::<TickOrder>("tick order");
            let runs: Vec<String> = order.by_frame.borrow().get(&order.cur.get()).map(|l| l.iter().filter(|x| x.0.as_str().ends_with(u.as_str())).map(|x| x.1.as_str().to_string()).collect()).unwrap_or_default();
            eprintln!("PTIMER pass frame {} clock {:.9} now {:.6} case runs {:?}", order.cur.get(), clock, self.now.get(), runs);
        }
        loop {
            let top = self.timers.borrow().first().cloned();
            let Some(top) = top else { break };
            if top.dead.get() {
                self.pop_timer();
                top.f.borrow_mut().take(); // never runs again: its callback may hold what holds the timer
                continue;
            }
            if clock <= top.time.get() {
                if let Some(u) = crate::env_once!("PTIMER_DEBUG") {
                    for t in self.timers.borrow().iter().filter(|t| !t.dead.get() && t.time.get() - clock < 0.002) {
                        if let Some((o, c)) = t.key.borrow().clone() {
                            if (o.as_str().ends_with(u.as_str()) || c.as_str().contains(u.as_str())) {
                                eprintln!("PTIMER near {} {} expire {:.9} clock {:.9} now {:.6}", o.as_str(), c.as_str(), t.time.get(), clock, self.now.get());
                            }
                        }
                    }
                }
                break;
            }
            let t = self.pop_tied(&top);
            let placed = self.part::<TickOrder>("tick order").placed.get();
            if let Some(u) = crate::env_once!("PTIMER_DEBUG") {
                if let Some((o, c)) = t.key.borrow().clone() {
                    if (o.as_str().ends_with(u.as_str()) || c.as_str().contains(u.as_str())) {
                        eprintln!("PTIMER fire {} {} expire {:.9} clock {:.9} now {:.6}", o.as_str(), c.as_str(), t.time.get(), clock, self.now.get());
                    }
                } else if u == "*" {
                    eprintln!("PTIMER fire (no key) period {:.4} expire {:.9} clock {:.9} now {:.6}", t.period.get(), t.time.get(), clock, self.now.get());
                }
            }
            // a looping timer behind runs every missed call in a row (CallCount), then moves on by rate x count
            let period = t.period.get();
            let calls = if period > 0.0 { (((clock - t.time.get()) / period) as i64 + 1).max(1) } else { 1 };
            *self.running.borrow_mut() = Some(t.clone());
            let _p = crate::prof::enter(n!("tick: timer fn"));
            let f = t.f.borrow_mut().take();
            if let Some(mut f) = f {
                let mark = crate::events::mark();
                // the event's source: the timer's name (its owner's class and function, or an effect's timer)
                let pushed = crate::events::push_src(|| t.key.borrow().as_ref().map_or("timer".to_string(), |k| format!("timer {}", k.1.as_str())));
                for i in 0..calls {
                    if t.dead.get() || t.unbound() || (i > 0 && t.once.get()) {
                        break;
                    }
                    f(self);
                }
                crate::events::pop_src(pushed);
                // A duration end that finds its effect not over yet (0.2 s in single floats, checked a hair early) did nothing
                // and is set again: the case's run it was placed by is another timer's, the effect's own period's (Bard's
                // wave, period and duration 0.2 s, on three units)
                {
                    let order = self.part::<TickOrder>("tick order");
                    if placed && order.not_over.replace(false) && t.key.borrow().as_ref().is_some_and(|k| k.1.as_str().ends_with(EXPIRE_SUFFIX)) {
                        if let Some(row) = order.by_frame.borrow().get(&order.cur.get()).and_then(|l| l.get(order.placed_at.get())) {
                            row.2.set(false);
                        }
                    }
                }
                // a duration end's timer, named for its removal, still marks the case's run of what it applied first, as
                // before it had a name: the case names such a run by that
                if t.key.borrow().as_ref().map_or(true, |k| k.1.as_str().ends_with(EXPIRE_SUFFIX)) {
                    if let Some((u, c)) = crate::events::first_applied_since(mark) {
                        let k = (Name::new(&u), Name::new(&c));
                        // its run is the case's run of that name this frame, unless pop_tied placed it by one already: two
                        // Spirit Visages of one unit are two runs, and the first must not take both
                        let order = self.part::<TickOrder>("tick order");
                        if let Some(list) = order.by_frame.borrow().get(&order.cur.get()).filter(|_| !placed) {
                            if let Some(e) = list.iter().find(|x| !x.2.get() && x.0 == k.0 && x.1 == k.1) {
                                e.2.set(true);
                            }
                        }
                        *t.label.borrow_mut() = Some(k);
                    }
                }
                let mut slot = t.f.borrow_mut();
                // kept only if it runs again (periodic, alive): a fired one-shot timer's callback holds what holds the timer
                // (an effect and its duration timer) and would keep both in memory for good
                if slot.is_none() && period > 0.0 && !t.dead.get() && !t.unbound() {
                    *slot = Some(f);
                }
            }
            *self.running.borrow_mut() = None;
            if period > 0.0 && !t.dead.get() && !t.unbound() {
                t.time.set(t.time.get() + (period as f32 * calls as f32) as f64);
                self.push_timer(&t);
            }
        }
        // effects from outside the fight (the case's "foreign_effects"): the outside augment's ability runs on its own timer
        // (GA_Corrosion_C's WaitDelay of its Period), so its applications come in the frame's timer pass; its place among the
        // pass's other due timers is not known, so it comes last.
        {
            let order = self.part::<TickOrder>("tick order");
            let made = order.foreign.borrow_mut().remove(&order.cur.get());
            for (key, cls, level) in made.into_iter().flatten() {
                let units: Vec<ObjRef> = self.boards.borrow().iter().flat_map(|b| b.all_units()).collect();
                let unit = units.into_iter().find(|u| crate::asc::actor_ext(u).and_then(|e| e.actor().map(|a| a.key == key)).unwrap_or(false));
                if let (Some(u), true) = (unit, self.image.classes.contains_key(&cls)) {
                    if let Some(s) = crate::asc::asc_of(&u) {
                        s.apply_to_self(self, cls, level, 1, None);
                    }
                }
            }
        }
        self.in_timers.set(false);
        self.timers_done.set(true);
        // the pending set joins the heap, each delay added to the clock (in the order set)
        let pend: Vec<Rc<Timer>> = std::mem::take(&mut *self.pending_timers.borrow_mut());
        for t in pend {
            if t.dead.get() {
                t.f.borrow_mut().take();
                continue;
            }
            t.pending.set(false);
            t.time.set(t.time.get() + clock);
            self.push_timer(&t);
        }
        self.collisions_back(); // (the actor subsystem's tick)
        // The tickable objects, in the array's order, the same all match: the round subsystem's tick (round_step) before or
        // after the combat subsystem's update (round_tick_first). GA_CombatOvertime applies GE_OvertimeBuff (and its CC-immune
        // one) once, at the overtime's start.
        if self.round_tick_first.get() {
            self.round_step();
        }
        crate::natives_more::end_the_waiting(self); // (the actor subsystem's tick, before the army's)
        crate::asc::waiting_armies_told(self); // (the army subsystem's tick, before the combat's)
        crate::natives_shop::settle_queued(self); // (the champion subsystem's, after the army's and before the combat's)
        // (every combat begun and not taken apart yet, the ones that are over too: Board::step)
        let active_boards: Vec<Rc<Board>> = self.boards.borrow().iter().filter(|b| b.listed()).cloned().collect();
        self.in_combat_update.set(true);
        self.combats_update(&active_boards);
        self.in_combat_update.set(false);
        pass_before
    }

    /// The rest of the frame (tick_to_combats).
    pub fn tick_rest(&self, pass_before: &'static str, dt: f64) {
        if !self.round_tick_first.get() {
            self.round_step();
        }
        self.run_late_group();
        self.in_frame.set(false);
        crate::events::set_pass(pass_before);
        self.tickers.borrow_mut().retain(|o| o.ticking());
        self.tick_collector(dt);
    }

    /// The garbage collector's clock (World::collections), at each frame's end.
    pub(crate) fn tick_collector(&self, dt: f64) {
        self.since_collection.set((dt + self.since_collection.get() as f64) as f32);
        if self.since_collection.get() > 75.0 {
            self.since_collection.set(0.0);
            self.collections.set(self.collections.get() + 1);
        }
    }

    /// The tick subsystem has a projectile group after Chrono in the same tick function of TG_DuringPhysics: what is handed
    /// over here runs once a frame, right after the timelines and before the units' ability systems. A second handler for the
    /// group is refused.
    pub fn handle_projectiles(&self, f: fn(&World)) {
        if self.projectiles_handler.get().is_none() {
            self.projectiles_handler.set(Some(f));
        }
    }

    pub fn add_ticker(&self, o: Rc<dyn Ticker>) {
        self.tickers.borrow_mut().push(o);
    }

    /// A tick function is switched on: the place that was freed last, else a new one at the end. Nothing when it is on already.
    pub fn tick_place_take(&self, k: TickKey) {
        if self.tick_places.borrow().iter().flatten().any(|x| *x == k) {
            return;
        }
        if let TickKey::Asc(a) = &k {
            if let Some(i) = self.tick_kept_of(&a.owner()) {
                let (_, place) = self.tick_kept.borrow_mut().swap_remove(i);
                self.tick_places.borrow_mut()[place] = Some(k);
                return;
            }
        }
        // FC_TICKS: who takes and frees which place, to stderr
        if crate::env_once!("FC_TICKS").is_some() {
            if let TickKey::Asc(a) = &k {
                eprintln!("TICKS f{} {:.4} on {} place {:?} of {}", self.frame.get(), self.now.get(), a.owner_key(), self.tick_free.borrow().last(), self.tick_places.borrow().len());
            }
        }
        match self.tick_free.borrow_mut().pop() {
            Some(i) => self.tick_places.borrow_mut()[i] = Some(k),
            None => self.tick_places.borrow_mut().push(Some(k)),
        }
        // FC_TICK_FIRST=UNIT,UNIT (a diagnostic): these in this order whenever one is switched on: whose place is the lower is
        // the match's history (every board's systems and flights share the freed places)
        if let Some(l) = crate::env_once!("FC_TICK_FIRST") {
            use crate::told_order::{Mover, ToldOrder};
            let mut told = ToldOrder::default();
            told.tell(&l.split(',').map(|k| Mover::Unit(Name::new(k.trim()))).collect::<Vec<_>>());
            self.arrange_systems(&told);
        }
    }

    /// The set as a match's start leaves it. Places 0 to 22 the world and the mode, 23 to 30 the eight armies' ability systems
    /// (the army made first at 30), 34 to 40 the tick subsystem's seven functions (36: TG_DuringPhysics, the Chrono pass), 41
    /// to 56 others that never leave. From 57 on one row of 423: every ability system the match's start makes starts switched
    /// on (seven, the eight first units, then army after army its 50 traits and its augment prop), ticks once in the order of
    /// the places, finds nothing and gives its place back, so the row lies free, the highest place on top: what is switched on
    /// after that takes it from the end backwards. The few free places below lie under the whole row. Who keeps its place from
    /// the start: tick_keep. For a match's world; the set of a case's fight is not known and begins empty.
    pub fn tick_places_of_a_match(&self) {
        const ROW: std::ops::Range<usize> = 57..480;
        let under = [54, 52, 50, 48, 46, 44, 42, 31, 7];
        *self.tick_free.borrow_mut() = under.into_iter().chain(ROW).collect();
        *self.tick_places.borrow_mut() = (0..ROW.end).map(|i| if ROW.contains(&i) || under.contains(&i) { None } else { Some(TickKey::Fixed) }).collect();
        self.tick_chrono.set(Some(36));
    }

    /// Who stands in a match's set from the start and never gives the place back: the army's own system (places 30 down to 23:
    /// the first army's is the last of them, while its trait and its first unit come first), its Heartsteel trait (83 + 51 for
    /// each army before it) and its first unit (64 to 71): each has a ticking task before the first frame's tick groups run.
    /// The armies in the order they are made, `k` from 0.
    pub fn tick_keep(&self, army: &ObjRef, k: usize) {
        if self.tick_chrono.get().is_none() || k >= 8 {
            return;
        }
        let mine = [(Kept::Army(army.clone()), 30 - k), (Kept::Trait(army.clone(), n!("DA_Heartsteel19")), 83 + 51 * k), (Kept::FirstUnit(army.clone()), 64 + k)];
        self.tick_free.borrow_mut().retain(|i| mine.iter().all(|m| m.1 != *i));
        self.tick_kept.borrow_mut().extend(mine);
    }

    /// The places kept for who never took one go back into the row once the match's first round is over: such a system gave its
    /// own back in the first frame like all the others (a first unit without a ticking task).
    fn tick_keep_ends(&self) {
        if self.tick_kept.borrow().is_empty() || (self.stage.get(), self.round.get()) == (1, 1) {
            return;
        }
        let mut free = self.tick_free.borrow_mut();
        for (_, place) in self.tick_kept.take() {
            let at = free.iter().position(|i| *i >= 57 && *i > place).unwrap_or(free.len());
            free.insert(at, place);
        }
    }

    /// The kept place of the system of this actor, by its number in tick_kept.
    fn tick_kept_of(&self, o: &ObjRef) -> Option<usize> {
        let kept = self.tick_kept.borrow();
        if kept.is_empty() {
            return None;
        }
        let data = asc::actor_ext(o).and_then(|e| e.actor().and_then(|a| a.data.borrow().as_ref().map(|d| d.name)));
        let army = crate::natives_board::army_of(self, o);
        let of = |x: &ObjRef| army.as_ref().is_some_and(|a| Rc::ptr_eq(a, x));
        kept.iter().position(|(k, _)| match k {
            Kept::Army(x) => Rc::ptr_eq(x, o),
            Kept::Trait(x, t) => o.cls == n!("TFTTrait") && data == Some(*t) && of(x),
            Kept::FirstUnit(x) => (self.stage.get(), self.round.get()) == (1, 1) && self.image.is_a(o.cls, n!("TFTCharacter")) && (of(x) || army.is_none() && crate::natives_shop::active_army(self).is_some_and(|a| Rc::ptr_eq(&a, x))),
        })
    }

    /// A wait for a later time of the combat has started in a case's fight: its ability system is on until it ends, and the
    /// case shows whose ends come first.
    pub fn wait_told(&self, unit: Name, at: f64, ability: Name) {
        use crate::told_order::{Mover, ToldOrder};
        let mut all = self.waits_told.borrow_mut();
        let Some(all) = all.as_mut() else { return };
        all.waits.push((unit, at, ability));
        for i in 0..all.rows.len() {
            if (all.rows[i].0 - at).abs() >= 0.1 {
                continue;
            }
            let mut told = ToldOrder::default();
            told.tell(&all.line(i, |ab, e| self.image.named_classes(ab).contains(&e)));
            self.arrange_systems(&told);
        }
    }

    /// The switched-on ability systems take the places they have in the order told by a case. In a match's set only those after
    /// the Chrono pass: the armies hold theirs before it from the match's start to its end (tick_keep), and a unit given one
    /// would tick before the timelines.
    pub fn arrange_systems(&self, told: &crate::told_order::ToldOrder) {
        let from = self.tick_chrono.get().map_or(0, |c| c + 1);
        if let Some(places) = self.tick_places.borrow_mut().get_mut(from..) {
            crate::told_order::arrange_places(places, told, |k| if let TickKey::Asc(a) = k { Some(crate::told_order::Mover::Unit(a.owner_key())) } else { None });
        }
    }

    /// The switched-on systems take the places they have in the order the case shows for this frame (TickOrder system_order:
    /// what stood after the frame before). Who has none there keeps its own.
    fn places_by_record(&self) {
        use crate::told_order::{Mover, ToldOrder};
        let order = self.part::<TickOrder>("tick order");
        let lists = order.system_order.borrow();
        let Some((_, l)) = lists.iter().rev().find(|x| x.0 < order.cur.get()) else { return };
        let mut told = ToldOrder::default();
        told.tell(&l.iter().map(|k| Mover::Unit(*k)).collect::<Vec<_>>());
        self.arrange_systems(&told);
    }

    /// A tick function is switched off: its place is free at once.
    pub fn tick_place_free(&self, k: &TickKey) {
        let at = self.tick_places.borrow().iter().position(|x| x.as_ref() == Some(k));
        if let Some(i) = at {
            if let (true, TickKey::Asc(a)) = (crate::env_once!("FC_TICKS").is_some(), k) {
                eprintln!("TICKS f{} {:.4} off {} place {i}", self.frame.get(), self.now.get(), a.owner_key());
            }
            self.tick_places.borrow_mut()[i] = None;
            self.tick_free.borrow_mut().push(i);
        }
    }

    /// An ability system's first ticking task switches its tick on (natives_gas::add_task_ticker). Inside a frame that has not
    /// handed it out yet it also gets its turn of this frame: switched on in TG_PrePhysics, after TG_DuringPhysics' own;
    /// switched on in TG_DuringPhysics, after that group, in one list with the projectiles' first steps.
    pub fn tick_switch_on(&self, a: &Rc<crate::asc::AscN>) {
        self.tick_place_take(TickKey::Asc(a.clone()));
        if !self.in_frame.get() || a.handed.get() == self.frame.get() {
            return;
        }
        a.handed.set(self.frame.get());
        if self.in_tick_groups.get() && !self.in_during.get() {
            self.tick_on_now.borrow_mut().push(a.clone());
        } else {
            // in TG_DuringPhysics: behind that group; after the tick groups: at the frame's very end (first_tick)
            let a = a.clone();
            self.first_tick(Box::new(move |w: &World| {
                let before = crate::events::set_pass("tasks");
                crate::natives_gas::tick_tasks(w, &a, w.dt.get());
                crate::events::set_pass(before);
            }));
        }
    }

    /// Nothing runs every frame of its own accord: no ticker, no flight without an actor, no ability system with ticking tasks.
    pub fn nothing_ticks(&self) -> bool {
        self.tickers.borrow().is_empty() && crate::flights::flights(self).none() && !self.tick_places.borrow().iter().flatten().any(|k| matches!(k, TickKey::Asc(_)))
    }

    /// add_ticker unless it is listed still (a move that ticks again after it stopped)
    pub fn ensure_ticker(&self, o: Rc<dyn Ticker>) {
        let p = Rc::as_ptr(&o) as *const ();
        if !self.tickers.borrow().iter().any(|x| Rc::as_ptr(x) as *const () == p) {
            self.tickers.borrow_mut().push(o);
        }
    }

    /// A death listener unbinds (its task ends). WaitForActorDeath / Ally / Enemy, WaitForKill and WaitForTakedown all bind the
    /// damage subsystem's one multicast "OnActorDeath", so they share one list in bind order, as World::death_listeners has it.
    /// Their unbind is the script multicast's Remove: the entry found is replaced by the LAST entry and the count drops
    /// (RemoveAtSwap), so the list's order changes.
    pub fn unbind_death_listener(&self, me: *const ()) {
        let mut l = self.death_listeners.borrow_mut();
        if let Some(p) = l.iter().position(|g| Rc::as_ptr(g) as *const () == me) {
            l.swap_remove(p);
        }
    }

    /// Who hears a death, in the list's order. There is ONE such list for the whole match, and an entry that goes lets the last
    /// one into its place: the binds and ends on all eight boards order it, and one board alone has none of the others'. In a
    /// case's fight the listeners that show in the case's rows of the frame (an effect their script names, on the unit they
    /// work for) take each other's places in the rows' order; the rest stand where they are. A match has the whole list and no
    /// DeathRows.
    pub fn deaths_heard(&self) -> Vec<Rc<dyn DeathListener>> {
        let mut list: Vec<Rc<dyn DeathListener>> = self.death_listeners.borrow().clone();
        let rows = self.part::<DeathRows>("death rows");
        let rows = rows.0.borrow();
        let Some(rows) = rows.get(&self.part::<TickOrder>("tick order").cur.get()) else { return list };
        let place = |l: &Rc<dyn DeathListener>| {
            let (unit, ability) = l.works_for()?;
            let named = self.effects_named(ability.cls);
            // (an item hands its ability the effect as a setting: Seeker's Armguard's TakedownEffect)
            let given: Vec<Name> = ability.props().iter().filter_map(|(_, v)| v.class_name()).collect();
            rows.iter().position(|(u, c)| *u == unit && (named.contains(c) || given.contains(c)))
        };
        let shown: Vec<(usize, usize)> = list.iter().enumerate().filter_map(|(i, l)| Some((i, place(l)?))).collect();
        let mut told = shown.clone();
        told.sort_by_key(|x| x.1);
        let moved: Vec<Rc<dyn DeathListener>> = told.iter().map(|x| list[x.0].clone()).collect();
        for ((i, _), l) in shown.into_iter().zip(moved) {
            list[i] = l;
        }
        list
    }

    /// The effect classes a script's functions and defaults name.
    fn effects_named(&self, cls: Name) -> Rc<HashSet<Name>> {
        let known = self.image.memo("effects named by a script", || RefCell::new(HashMap::<Name, Rc<HashSet<Name>>>::default()));
        if let Some(l) = known.borrow().get(&cls) {
            return l.clone();
        }
        fn look(j: &serde_json::Value, out: &mut HashSet<Name>) {
            match j {
                serde_json::Value::String(s) => {
                    let s = s.rsplit(['/', '.']).next().unwrap_or("");
                    if s.starts_with("GE_") && s.ends_with("_C") {
                        out.insert(Name::new(s));
                    }
                }
                serde_json::Value::Array(l) => l.iter().for_each(|x| look(x, out)),
                serde_json::Value::Object(o) => o.values().for_each(|x| look(x, out)),
                _ => {}
            }
        }
        let mut out = HashSet::default();
        if let Some(c) = self.image.classes.get(&cls) {
            c.funcs.values().for_each(|f| look(&f.raw_code, &mut out));
        }
        let own = format!(".Default__{}", cls.as_str());
        self.image.raw_order.iter().filter(|p| p.as_str().ends_with(&own)).for_each(|p| look(&self.image.raw[p]["props"], &mut out));
        let out = Rc::new(out);
        known.borrow_mut().insert(cls, out.clone());
        out
    }

    /// The pre-death list's unbind: the same script multicast Remove (RemoveAtSwap).
    pub fn unbind_pre_death_listener(&self, me: *const ()) {
        let mut l = self.pre_death_listeners.borrow_mut();
        if let Some(p) = l.iter().position(|g| Rc::as_ptr(g) as *const () == me) {
            l.swap_remove(p);
        }
    }

    /// The army of one side of one board refreshes (in the match's one world every army at home is team 0).
    pub fn army_refreshed_at(&self, board: &Rc<Board>, team: i64) {
        let army = board.armies.borrow().get(&team).cloned();
        if let Some(army) = army {
            self.refresh_army(&army);
        }
    }

    /// The army an actor belongs to refreshes, when it has one (an item's is its holder's).
    pub fn army_refreshed_of(&self, u: &ObjRef) {
        // taken out first: the refresh writes the actor's own fields, an `if let` would hold them borrowed all through it
        let own = u.props().get(&n!("@army")).cloned();
        if let Some(Value::Obj(army)) = own {
            return self.refresh_army(&army);
        }
        if u.cls == n!("TFTItem") {
            let holder = u.outer.borrow().clone();
            if let Some(h) = holder.filter(|h| asc::actor_ext(h).is_some()) {
                return self.army_refreshed_of(&h);
            }
        }
        let at = asc::actor_ext(u).and_then(|e| e.actor().and_then(|a| a.board().map(|b| (b, a.team.get()))));
        if let Some((b, team)) = at {
            self.army_refreshed_at(&b, team);
        }
    }

    /// The army joins the waiting list (once); while a refresh runs, whichever army's, that is all, else the list is worked off
    /// at once: taken whole, each live army tells its own events (the army magnitudes), then the subsystem's refresh event (the
    /// target effects, then the other listeners); what was added meanwhile makes the next round, at most 100 rounds. What
    /// starts one: a change of an army location, a unit out of the army, a deploy, an extract, an actor's new top data; not a
    /// step in a fight, nor a unit leaving the grid or the combat.
    pub fn refresh_army(&self, army: &ObjRef) {
        let gone = |a: &ObjRef| asc::actor_ext(a).map_or(true, |e| e.actor().map_or(true, |x| x.destroyed.get()));
        if gone(army) {
            return;
        }
        let q = self.part::<ArmyRefreshes>("army refreshes");
        if !q.waiting.borrow().iter().any(|a| Rc::ptr_eq(a, army)) {
            q.waiting.borrow_mut().push(army.clone());
        }
        if q.working.replace(true) {
            return;
        }
        for _ in 0..100 {
            let list = std::mem::take(&mut *q.waiting.borrow_mut());
            if list.is_empty() {
                break;
            }
            for a in list {
                if gone(&a) {
                    continue;
                }
                crate::asc::army_calcs_refresh_of(self, &a);
                crate::target_effects::refresh_army(self, &a);
                self.army_refresh_hooks(&a);
            }
        }
        q.waiting.borrow_mut().clear();
        q.working.set(false);
    }

    /// The other listeners of the army subsystem's refresh event (World::army_refresh).
    fn army_refresh_hooks(&self, army: &ObjRef) {
        let hooks: Vec<(ObjRef, Rc<dyn Fn(&World) -> bool>)> = self.army_refresh.borrow().clone();
        let mut dropped: Vec<*const ()> = Vec::new();
        for (a, f) in hooks {
            if Rc::ptr_eq(&a, army) && !f(self) {
                dropped.push(Rc::as_ptr(&f) as *const ());
            }
        }
        if !dropped.is_empty() {
            self.army_refresh.borrow_mut().retain(|(_, f)| !dropped.contains(&(Rc::as_ptr(f) as *const ())));
        }
    }

    /// An actor goes to its pool: its timeline component ends: it leaves the Chrono list and every timeline it holds is
    /// destroyed there and then, in the order started, nothing holding any; while its own timelines are updating that waits for
    /// the end of its turn.
    pub fn timelines_end(&self, k: Name) {
        if self.chrono_cur.get() == Some(k) {
            self.chrono_gone.set(true);
            return;
        }
        self.end_timelines(k);
        self.chrono_unregister(k);
    }

    fn end_timelines(&self, k: Name) {
        let own: Vec<Rc<dyn Ticker>> = self.tickers.borrow().iter().filter(|t| t.late() && t.owner() == Some(k)).cloned().collect();
        for t in own {
            t.component_ends(self);
        }
    }

    /// A unit's timeline component joins the Chrono list (a timeline of its started): the first free slot, else at the end; a
    /// slot removed during this pass is not free yet. Nothing if already in.
    pub fn chrono_register(&self, k: Name) {
        let mut s = self.chrono_slots.borrow_mut();
        if s.iter().any(|x| x.0 == Some(k) && !x.1) {
            return;
        }
        match s.iter_mut().find(|x| x.0.is_none()) {
            Some(x) => *x = (Some(k), false),
            None => s.push((Some(k), false)),
        }
    }

    /// An actor's movement component joins the movement handler's list at its begin play (asked again at a move request),
    /// unless it holds a slot: the first free one, else the end. A projectile's joins at its first request instead
    /// (ProjectileN::first_step). In a fight whose case holds the world's list, where the case has it (move_register_named).
    pub fn move_register(&self, k: Name) {
        self.write_transform(k);
        if !self.part::<TickOrder>("tick order").move_lists.borrow().is_empty() {
            return self.move_register_named(k, k);
        }
        let mut s = self.move_slots.borrow_mut();
        if s.iter().any(|x| x.0 == Some(k) && !x.1) {
            return;
        }
        match s.iter_mut().find(|x| x.0.is_none()) {
            Some(x) => *x = (Some(k), false),
            None => s.push((Some(k), false)),
        }
    }

    /// The movement list put in the order `first` gives (the actors it names, then the rest as they stand): copies of units
    /// that stand in another world's list take their originals' order (engine_match.rs).
    pub fn move_order(&self, first: &[Name]) {
        let mut s = self.move_slots.borrow_mut();
        s.sort_by_key(|x| x.0.and_then(|k| first.iter().position(|f| *f == k)).unwrap_or(first.len()));
    }

    /// An actor made in the middle of a fight stands in the world with its capsule on, at its spawn place, before a script
    /// gives it to an army: the flights there hold it from then on and begin no second time when it has joined. None does
    /// anything to it there: their rules ask the grid's units. So the engine's flight takes it into its list and tells nobody
    /// (ProjectileN::touch).
    pub fn stands_loose(&self, u: &ObjRef) {
        let Some(at) = asc::actor_ext(u).and_then(|e| e.actor().map(|a| a.pos.get())) else { return };
        let here = self.boards.borrow().iter().find(|b| b.state.get() == 1 && b.arena.get() == self.arena_at(at)).cloned();
        if let Some(b) = here {
            u.set(n!("@loose"), Value::Bool(true));
            b.loose.borrow_mut().push(u.clone());
            self.unit_placed(u);
        }
    }

    /// A unit stands somewhere else now: its evaluate moved it (a step, a dash, a timeline's part, a teleport, in the walk or
    /// in a request's own call). Its capsule moves with its root, no sweep: Unreal's overlap update (overlap_diff on the
    /// capsule's own list, UnitOverlaps) ends what it no longer meets, then begins what it meets now, in a case's order, else
    /// the flights' registration order (overlap_shapes; TickOrder::order_met).
    /// Nothing for a place already tested: an unchanged transform moves and tests nothing. In the movement walk the places are
    /// updates only.
    pub fn unit_placed(&self, u: &ObjRef) {
        if self.in_movement.get() {
            return;
        }
        if self.overlap_shapes.borrow().is_empty() {
            self.overlap_place.borrow_mut().clear();
            return;
        }
        let (key, at, left) = {
            let e = actor(u);
            let Some(a) = e.actor() else { return };
            (a.key, (a.pos.get().0, a.pos.get().1, a.pos_z.get()), a.left.get())
        };
        if self.overlap_place.borrow_mut().insert(key, at) == Some(at) || (left && !is_loose(u)) {
            return;
        }
        let held: Vec<Name> = self.part::<UnitOverlaps>("unit overlaps").0.borrow().get(&(Rc::as_ptr(u) as usize)).cloned().unwrap_or_default();
        let shapes: Vec<(Name, Rc<dyn OverlapShape>)> = self.overlap_shapes.borrow().iter().filter_map(|(k, s)| s.upgrade().map(|s| (*k, s))).collect();
        let found: Vec<Name> = shapes.iter().filter(|(_, s)| s.meets(self, u)).map(|x| x.0).collect();
        let (ends, begins) = overlap_diff(held, found);
        let of = |k: &Name| shapes.iter().find(|x| x.0 == *k).map(|x| &x.1);
        for s in ends.iter().filter_map(of) {
            s.unit_ends(self, u);
        }
        let begins: Vec<&Rc<dyn OverlapShape>> = begins.iter().filter_map(of).collect();
        let ids: Vec<u64> = begins.iter().map(|s| s.record_id()).collect();
        for i in self.part::<TickOrder>("tick order").order_met(key, &ids) {
            begins[i].unit_begins(self, u);
        }
    }

    /// A flight's collision is off (its stop, its end): no evaluate and no unit's move tests it any more.
    pub fn shape_off(&self, k: Name) {
        self.overlap_shapes.borrow_mut().shift_remove(&k);
    }

    /// A followed actor's place for a move updated in the movement handler's walk: while the walk runs, a listed mover stands
    /// where its last evaluate left it (places are written only in the evaluate), whatever its own update in this walk did.
    pub fn walk_place(&self, k: Name, now: (f64, f64)) -> (f64, f64) {
        if self.in_movement.get() {
            if let Some(p) = self.walk_old.borrow().get(&k) {
                return *p;
            }
        }
        now
    }

    /// A target's tilt read by a move: in the frame's updates as its last evaluate left it (the roots are written in the
    /// evaluate alone), afterwards as it stands. Rakan's feathers beside a unit pulled straight down take their place from its
    /// tilted root for one frame more than its new turn says.
    pub fn walk_tilt(&self, k: Name, now: Option<crate::capsule::Quat>) -> Option<crate::capsule::Quat> {
        if self.moves_updating.get() && self.frame_fwd.borrow().contains_key(&k) {
            return self.frame_tilt.borrow().get(&k).copied();
        }
        now
    }

    /// A target's facing read by a move: in the frame's updates as its last evaluate left it (frame_fwd), afterwards, in a
    /// request's own update, as it stands. K/DA Akali's skateboard has its box made after her evaluate has turned her; its
    /// first step in the same frame lays it along her new facing, not the one she began the frame with.
    pub fn walk_forward(&self, k: Name, now: (f64, f64, f64)) -> (f64, f64, f64) {
        if self.moves_updating.get() {
            if let Some(f) = self.frame_fwd.borrow().get(&k) {
                return *f;
            }
        }
        now
    }


    /// A flight's collision is on (its fire): a unit's move tests it, and its slot in the transform walk once it is on the
    /// movement list (its first step: move_register or move_register_named).
    pub fn overlap_register(&self, k: Name, s: std::rc::Weak<dyn OverlapShape>) {
        self.overlap_shapes.borrow_mut().insert(k, s);
    }

    /// The movement list's join of an actor the case knows by the name `rec`: a unit made during the fight has the case's own
    /// key, a projectile its number's name (TickOrder proj_names). The new entry takes the world list's FIRST FREE slot, which
    /// depends on every board's movers; the case's list (TickOrder move_lists) shows where that slot lies among this fight's
    /// units, so the projectile is put before the first of this fight's listed movers that the case lists after it (else last).
    pub fn move_register_named(&self, k: Name, rec: Name) {
        self.move_named(k, rec)
    }

    /// A mover already in the list turns out to be the case's `rec`: it stands where the case has that one.
    pub fn move_renamed(&self, k: Name, rec: Name) {
        let was = self.move_slots.borrow().len();
        self.move_slots.borrow_mut().retain(|x| x.0 != Some(k) || x.1);
        if self.move_slots.borrow().len() < was {
            self.move_named(k, rec);
        }
    }

    fn move_named(&self, k: Name, rec: Name) {
        let order = self.part::<TickOrder>("tick order");
        let cur = order.cur.get();
        let lists = order.move_lists.borrow();
        let list = lists.iter().find(|(f, l)| *f >= cur && l.contains(&rec));
        // (the actor of that name has been given out again since: its last life's slot went with it)
        let me = self.mover_of(&order.told.borrow(), cur, k);
        if order.slot_of.borrow_mut().insert(k, me).is_some_and(|was| was != me) {
            for x in self.move_slots.borrow_mut().iter_mut().filter(|x| x.0 == Some(k)) {
                *x = (None, false);
            }
        }
        let already = self.move_slots.borrow().iter().any(|x| x.0 == Some(k) && !x.1);
        // FC_MOVEPLACE (stderr, a diagnostic): each named join, the case's list found and the place taken
        if crate::env_once!("FC_MOVEPLACE").is_some() {
            eprintln!("MOVEPLACE f{} {} as {} list {:?}", cur, k, rec, list.map(|(f, l)| (f, l.iter().position(|x| *x == rec), l.len())));
        }
        match list {
            Some((_, l)) if !already => {
                order.rec_names.borrow_mut().insert(k, rec);
                let at = l.iter().position(|x| *x == rec).unwrap();
                let names = order.rec_names.borrow();
                let mut s2 = self.move_slots.borrow_mut();
                // the first listed mover the case puts after this one
                let pos = s2.iter().position(|x| {
                    let Some(key) = x.0 else { return false };
                    if x.1 {
                        return false;
                    }
                    let rn = names.get(&key).copied().unwrap_or(key);
                    l.iter().position(|y| *y == rn).is_some_and(|i| i > at)
                });
                match pos {
                    Some(p) => s2.insert(p, (Some(k), false)),
                    None => s2.push((Some(k), false)),
                }
            }
            // A projectile no later list of the case names (a short flight): it takes the world list's first free slot, and
            // the latest list at or before this frame shows where that slot lies (the case's lists hold the whole world's, a
            // free slot as ""): before the first of this fight's movers listed after the hole, else last; a list with no hole
            // appends at its end. The engine's own list holds only this fight's movers, so its holes are not the world's:
            // another board's mover takes a freed slot. The case's list may be older than this frame: its first hole is taken
            // all the same.
            _ if !already => {
                let prev = lists.iter().rev().find(|(f, _)| *f <= cur).or(lists.first());
                let names = order.rec_names.borrow();
                let mut s2 = self.move_slots.borrow_mut();
                let hole = prev.and_then(|(_, l)| l.iter().position(|x| x.as_str().is_empty()).map(|h| (l, h)));
                let pos = hole.and_then(|(l, h)| {
                    s2.iter().position(|x| {
                        let Some(key) = x.0 else { return false };
                        if x.1 {
                            return false;
                        }
                        let rn = names.get(&key).copied().unwrap_or(key);
                        l.iter().position(|y| *y == rn).is_some_and(|i| i > h)
                    })
                });
                match pos {
                    Some(p) => s2.insert(p, (Some(k), false)),
                    None => s2.push((Some(k), false)),
                }
            }
            _ => {}
        }
    }

    /// Who this mover is in the case: a flight by its number, else a unit.
    fn mover_of(&self, told: &ToldOrder, frame: i64, k: Name) -> Mover {
        let id = self.overlap_shapes.borrow().get(&k).and_then(|s| s.upgrade()).map_or(0, |s| s.record_id());
        if id == 0 { told.unit(k, frame) } else { told.flight(id, frame) }
    }

    /// The walk of a case's fight takes its movers in the order the case shows for the frame, and the list keeps it
    /// (ToldOrder). What the case's lists and the arrivals of all frames say is known from the start (fight_play); here come
    /// the touches of this frame: a flight that begins to overlap an actor who does not change its place in this walk came to
    /// it in its own turn, and one touched at its old place has its turn behind that row, at its new one before it.
    fn walk_as_recorded(&self, listed: &mut [Name]) {
        let order = self.part::<TickOrder>("tick order");
        let cur = order.cur.get();
        if order.told.borrow().is_empty() && !order.turns.borrow().contains_key(&cur) {
            return;
        }
        let who: Vec<Mover> = listed.iter().map(|k| self.mover_of(&order.told.borrow(), cur, *k)).collect();
        let walks = |id: u64| who.iter().copied().find(|m| matches!(m, Mover::Flight(x, _) if *x == id));
        // (a turn alone brings nobody onto a flight: it is the place that counts)
        let moves = |u: &Name| self.held_transforms.borrow().get(u).is_some_and(|(old, new)| old.pos != new.pos || old.pos_z != new.pos_z);
        for (id, u, flight_first) in order.crossed.borrow().get(&cur).into_iter().flatten() {
            if let Some(f) = walks(*id).filter(|_| moves(u) && listed.contains(u)) {
                let u = order.told.borrow().unit(*u, cur);
                order.told.borrow_mut().tell(&if *flight_first { [f, u] } else { [u, f] });
            }
        }
        if let Some(turns) = order.turns.borrow().get(&cur) {
            let units: HashMap<Name, Mover> = listed.iter().copied().zip(who.iter().copied()).collect();
            // one that does not walk may be another board's, or nobody this fight has: whether it moved is not known
            for met in [false, true] {
                let whose = |t: &Turn| match t {
                    Turn::Arrived(id) => walks(*id),
                    Turn::Met(id, begun) => walks(*id).filter(|_| met || begun.iter().any(|u| listed.contains(u) && !moves(u))),
                    Turn::Unit(u) => units.get(u).copied(),
                    Turn::Ahead(_) | Turn::Behind(_) => None,
                };
                for x in orders(turns, whose, walks) {
                    order.told.borrow_mut().tell(&x);
                }
            }
        }
        let told = order.told.borrow();
        // how sure a place is: one the case's list names, a unit's, a flight's
        let named = order.rec_names.borrow();
        let lists = order.move_lists.borrow();
        let list = lists.iter().find(|l| l.0 >= cur).map(|l| &l.1);
        let sure = |k: &Name, m: &Mover| match m {
            _ if named.contains_key(k) => 2,
            Mover::Unit(_) | Mover::Again(..) => if list.is_some_and(|l| l.contains(k)) { 2 } else { 1 },
            Mover::Flight(..) => 0,
        };
        let new = told.arrange(listed.iter().copied().zip(who).collect(), |x| Some(x.1), |x| sure(&x.0, &x.1));
        for (at, x) in listed.iter_mut().zip(new) {
            *at = x.0;
        }
        let mut slots = self.move_slots.borrow_mut();
        let old: Vec<_> = slots.drain(..).map(|s| (s, s.0.filter(|_| !s.1).map(|k| self.mover_of(&told, cur, k)))).collect();
        slots.extend(told.arrange(old, |x| x.1, |x| x.0.0.zip(x.1).map_or(0, |(k, m)| sure(&k, &m))).into_iter().map(|x| x.0));
    }

    /// Every movement component is first UPDATED, then the ActorTransforms walk WRITES the transforms one component at a time
    /// in the same slot order, each write followed at once by that component's move events. The engine's updates write a unit's
    /// place, height and facing themselves; what they changed is taken back here and written at the unit's own slot
    /// (write_transform), so a script run from an earlier component's event reads the last frame's transform of every component
    /// that stands later in the walk, whatever it asks.
    fn hold_transforms(&self, before: Vec<Transform>, listed: &[Name]) {
        let listed: std::collections::HashSet<Name> = listed.iter().copied().collect();
        let mut held = self.held_transforms.borrow_mut();
        held.clear();
        for old in before {
            let Some(new) = Transform::of(&old.unit) else { continue };
            let e = actor(&old.unit);
            let a = e.actor().unwrap();
            a.updating.set(false);
            if new.same(&old) {
                old.put(); // (a turn worked out anew that comes to the same)
                continue;
            }
            let took = root_takes(a, &old.root(), &new.root());
            old.put();
            if took == old.root() {
                continue;
            }
            if listed.contains(&old.key) {
                held.insert(old.key, (old, new.with(took)));
            } else {
                took.put(a);
            }
        }
    }

    /// A component's evaluate writes its transform: at its slot in the walk, or when a move is asked of it before (a request
    /// updates and evaluates at once: move_register). What was written over meanwhile (a teleport, a new turn) stays.
    fn write_transform(&self, k: Name) {
        let held = self.held_transforms.borrow_mut().remove(&k);
        let Some((old, new)) = held else { return };
        self.capsule_told(&old, &new);
        new.put_over(&old);
    }

    /// A teleport asked for on the unit's own handle (SetLocation, a hex, StopMove) takes the place of the move there and is
    /// updated and evaluated in the call: what the old move's update of this frame left for the unit's slot in the walk is
    /// never written, though the teleport's place be the one it stands at. (Nunu, stunned in a roam by a unit listed earlier,
    /// stays where the last frame left him.)
    pub(crate) fn held_replaced(&self, u: &ObjRef) {
        let Some(e) = asc::actor_ext(u) else { return };
        let Some(a) = e.actor() else { return };
        let held = self.held_transforms.borrow_mut().remove(&a.key);
        if held.is_some() {
            eval_rotation(a, self.now.get());
        }
    }

    /// A unit's evaluate inside a call (a move asked for or cancelled): `old` is its transform before, the new one is in
    /// place. Its capsule's listener first (capsule_told), then its overlaps where it stands now (unit_placed).
    pub(crate) fn unit_evaluated(&self, u: &ObjRef, old: Option<Transform>) {
        // (one write for both: a place a hair off goes along with the turn, whichever half was worked out first)
        if let (Some(old), Some(a)) = (&old, asc::actor_ext(u).as_ref().and_then(|e| e.actor())) {
            if !a.updating.get() && a.root_turn() != old.turn {
                if let Some(to) = a.rest.take() {
                    let (p, z) = moved((a.pos.get(), a.pos_z.get()), to);
                    a.pos.set(p);
                    a.pos_z.set(z);
                }
            }
        }
        if let (Some(old), Some(new)) = (old, Transform::of(u)) {
            if !self.in_movement.get() && Self::capsule_listens(&old, &new) {
                old.put();
                self.capsule_told(&old, &new);
                new.put_over(&old);
            }
        }
        self.unit_placed(u);
    }

    fn capsule_listens(old: &Transform, new: &Transform) -> bool {
        old.tilt.is_some() || new.tilt.is_some() || asc::actor_ext(&old.unit).and_then(|e| e.actor().map(|a| a.capsule_turn.get().is_some())).unwrap_or(false)
    }

    /// A character's capsule is told its root's new rotation before the root moves (capsule.rs): `old` is in place. While its
    /// rotation beside the root is the new one's and the root still turned the old way it lies tilted; the flights it meets so
    /// begin, and what it leaves ends, at the old place.
    fn capsule_told(&self, old: &Transform, new: &Transform) {
        use crate::capsule::{beside, is_flat, mul, of, same, up, FLAT};
        if !Self::capsule_listens(old, new) {
            return;
        }
        let Some(e) = asc::actor_ext(&old.unit) else { return };
        let Some(a) = e.actor() else { return };
        let turn = |t: &Transform| t.tilt.unwrap_or_else(|| of(t.forward.1.atan2(t.forward.0), 0.0));
        let want = beside(turn(new));
        if same(a.capsule_turn.get().unwrap_or(FLAT), want) {
            return;
        }
        a.capsule_turn.set((!is_flat(want)).then_some(want));
        a.capsule_axis.set(Some(up(mul(turn(old), want))));
        self.overlap_place.borrow_mut().remove(&old.key);
        self.unit_placed(&old.unit);
        a.capsule_axis.set(None);
        // (the update after it, the capsule upright again, tests even where the place is the same)
        self.overlap_place.borrow_mut().remove(&old.key);
    }

    /// It leaves the movement handler's list: while the walk runs the slot is marked (freed when the walk ends), else freed at
    /// once.
    pub fn move_unregister(&self, k: Name) {
        let walking = self.in_movement.get();
        let mut s = self.move_slots.borrow_mut();
        if let Some(x) = s.iter_mut().find(|x| x.0 == Some(k) && !x.1) {
            if walking {
                x.1 = true;
            } else {
                *x = (None, false);
            }
        }
    }

    /// A move's event for its delegates (completed or cancelled): in the movement handler's walk it waits for the unit's
    /// evaluate in the ActorTransforms group; a move updated outside the walk (a request's own update and evaluate) hands it
    /// over at once.
    pub fn move_event(&self, k: Name, f: Box<dyn FnOnce(&World)>) {
        if self.in_movement.get() {
            self.move_events.borrow_mut().push((k, f));
        } else {
            f(self);
        }
    }

    /// A move's event waits in its component's queue until an evaluate of the component is over.
    pub fn queue_move_event(&self, k: Name, f: Box<dyn FnOnce(&World)>) {
        self.move_events.borrow_mut().push((k, f));
    }

    /// The end of every evaluate of a component, the walk's and one inside a request or a cancel alike: the queue is taken
    /// whole, then told. So a move asked of the unit while its write runs (a touch there gives it to the script) hands out what
    /// waited for the end of that write: a unit whose teleport home puts it under a flight that kills it has that teleport's
    /// end told by GA_Death's own SetLocation, while it still has a hex.
    pub fn tell_move_events(&self, k: Name) {
        if self.in_movement.get() {
            return; // (the walk's updates; its evaluates come after)
        }
        let told: Vec<_> = {
            let mut q = self.move_events.borrow_mut();
            if !q.iter().any(|x| x.0 == k) {
                return;
            }
            let (his, rest) = q.drain(..).partition(|x| x.0 == k);
            *q = rest;
            his
        };
        for (_, f) in told {
            f(self);
        }
    }

    /// It leaves (no timeline left): during the pass the slot is marked and freed as the next pass begins, else freed at once.
    pub fn chrono_unregister(&self, k: Name) {
        let pass = self.in_timelines.get();
        let mut s = self.chrono_slots.borrow_mut();
        if let Some(x) = s.iter_mut().find(|x| x.0 == Some(k) && !x.1) {
            if pass {
                x.1 = true;
            } else {
                *x = (None, false);
            }
        }
    }

    /// Effects whose size follows the time passed in overtime are worked out again (every frame: round_step).
    fn refresh_overtime_effects(&self) {
        // the event the calculation waits for: its whole seconds moved. An update tells the attribute's listeners also at an
        // equal size
        let seconds = asc::overtime_seconds(self) as i64;
        if self.part::<Cell<i64>>("overtime seconds told").replace(seconds) == seconds {
            return;
        }
        // a multicast's walk: the last bound first, those bound meanwhile not told; a gap takes the last entry
        let bound = self.overtime_bound.borrow().clone();
        for s in bound.iter().rev().filter_map(|s| s.upgrade()) {
            let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
            for eff in effs {
                if !eff.inhibited.get() && !eff.removed.get() && self.follows_overtime(&eff) {
                    s.world_update_effect(self, &eff);
                }
            }
        }
        crate::army_events::compact(&mut self.overtime_bound.borrow_mut(), |s| s.strong_count() == 0);
    }

    /// Whether one of the effect's sizes is TFTTimePassedInOvertimeMagnitude's.
    fn follows_overtime(&self, eff: &Eff) -> bool {
        let cls = eff.spec.cls;
        if let Some(f) = self.overtime_effect.borrow().get(&cls) {
            return *f;
        }
        let f = asc::modifiers(&eff.spec.defn).iter().any(|m| {
            m.get(crate::n!("ModifierMagnitude")).get(crate::n!("CustomMagnitude")).get(crate::n!("CalculationClassMagnitude")).class_name()
                == Some(n!("TFTTimePassedInOvertimeMagnitude"))
        });
        self.overtime_effect.borrow_mut().insert(cls, f);
        f
    }

    /// An effect container binds itself to a magnitude class's "work me out again" event once, at its first effect of that
    /// class, and nothing takes the binding off again; told, it walks its effects in their order. The units go in the reverse
    /// of the order the buff reached them in.
    pub fn bind_overtime(&self, s: &Rc<asc::AscN>, eff: &Eff) {
        if self.follows_overtime(eff) && !self.overtime_bound.borrow().iter().any(|x| std::ptr::eq(x.as_ptr(), Rc::as_ptr(s))) {
            self.overtime_bound.borrow_mut().push(Rc::downgrade(s));
        }
    }

    /// The abilities every army is given when a phase starts: those of the round's own phases asset for that phase (its
    /// ArmyAbilityRefs), then the round config's (PhaseArmyAbilitiesList) (grant_combat_abilities). An augment round's asset
    /// (DA_Phases_AugmentSelect) names GA_CombatOvertime for the combat phase itself, and the config names it for every round:
    /// its armies get it twice, and in overtime both buffs twice. A phase the round's asset has no entry for gives nothing at
    /// all, the config's neither. In 19.2 only the carousel's and the encounter's assets lack phases, 9 among them, the one
    /// phase the config names, and those rounds never come to it.
    pub fn army_abilities(&self, phase: i64) -> Vec<Value> {
        // (a round's data by its name, or its whole path in a match)
        let round = self.part::<crate::natives_gas::RoundData>("round data").0.get().map(|d| Name::new(d.as_str().rsplit('.').next().unwrap_or("")));
        // the round's data and the round configs' defaults alone decide it: worked out once for every world
        let known = self.image.memo("army abilities", || RefCell::new(HashMap::<(i64, Option<Name>), Vec<Value>>::default()));
        if let Some(v) = known.borrow().get(&(phase, round)) {
            return v.clone();
        }
        let phases = self.round_phases(round);
        let out = match phases.as_ref().map(|p| p.borrow().iter().find(|(k, _)| crate::value::thaw(k).i() == phase).map(|x| x.1.clone())) {
            Some(None) => Vec::new(),
            of_phase => {
                let refs = of_phase.flatten().map_or(Vec::new(), |v| v.get(n!("ArmyAbilityRefs")).items());
                refs.into_iter().filter(|r| !r.is_none()).chain(self.army_abilities_from_data(phase)).collect()
            }
        };
        known.borrow_mut().insert((phase, round), out.clone());
        out
    }

    /// The round's own phases asset, by phase (none: no round is known, or its data names none).
    fn round_phases(&self, round: Option<Name>) -> Option<crate::value::MapRef> {
        let data = crate::natives_gas::round_data_object(self, round)?;
        let Value::Soft(path) = data.get_n(n!("PhasesComponent")).get(n!("Phases")) else { return None };
        let Value::Map(phases) = self.image.object(path)?.get_n(n!("Phases")) else { return None };
        Some(phases)
    }

    /// The round config is the game mode's (TFTGameModeData Config, DA_Mode_Standard19: BP_Config_Rounds19_C). The data has the
    /// two sandbox modes' as well, which must not count: GA_CombatOvertime would be given three times. A set without its mode's
    /// data: every round config there is.
    fn army_abilities_from_data(&self, phase: i64) -> Vec<Value> {
        let mut out = Vec::new();
        let set = tft_match::set_number();
        let mode = self.image.object_str(&format!("/Set_{set}/Modes/DA_Mode_Standard{set}.DA_Mode_Standard{set}"));
        let configs: Vec<Name> = mode.iter().flat_map(|m| m.get_n(n!("Config")).items()).filter_map(|c| c.class_name()).collect();
        for name in &self.image.class_order {
            let c = &self.image.classes[name];
            if !c.native && self.image.chain(*name).contains(&n!("TFTRoundConfig")) && (configs.is_empty() || configs.contains(name)) {
                let d = self.image.class_defaults(*name);
                if let Some(Value::List(l)) = d.get(&n!("PhaseArmyAbilitiesList")) {
                    for e in l.borrow().iter() {
                        let ph = match e.get(crate::n!("Phase")) {
                            Value::None => -1,
                            v => v.i(),
                        };
                        if ph == phase {
                            if let Value::List(refs) = e.get(crate::n!("ArmyAbilityRefs")) {
                                out.extend(refs.borrow().iter().filter(|r| !r.is_none()).cloned());
                            }
                        }
                    }
                }
            }
        }
        out
    }

    pub fn actor_n(&self, o: &ObjRef) -> Option<Rc<dyn ExtObj>> {
        o.ext_ref().filter(|e| e.actor().is_some())
    }
}

fn combat_config(image: &Image) -> Config {
    let d = image.class_defaults(n!("BP_Config_Combat_C"));
    let mut groups = Vec::new();
    if let Some(Value::List(l)) = d.get(&n!("CombatAbilityTriggerGroups")) {
        for g in l.borrow().iter() {
            let delays = match g.get(crate::n!("CombatStartDelaySecondsByRange")) {
                Value::List(x) => x.borrow().clone(),
                _ => Vec::new(),
            };
            groups.push(Group { tags: T::names(&g.get(crate::n!("CombatAbilityTriggers"))), delays });
        }
    }
    let buffers = match d.get(&n!("AttackRangeHexBufferPerRange")) {
        Some(Value::List(x)) => x.borrow().clone(),
        _ => Vec::new(),
    };
    Config { groups, buffers }
}

/// The fight phase's length and its overtime, and the arrival before it, from the round's phase data.
fn fight_phase(image: &Image) -> (f64, f64, f64) {
    let raw = image.raw.get(&crate::value::Name::new(tft_match::set_name("/Set_18/Rounds/Phases/DA_Phases_Combat.DA_Phases_Combat")));
    let mut out = (30.0, 15.0);
    let mut arrival = 3.0;
    if let Some(m) = raw.and_then(|r| r.get("props")).and_then(|p| p.get("Phases")).and_then(|p| p.get("@map")).and_then(|m| m.as_array()) {
        for kv in m {
            let k = kv[0].as_i64().or_else(|| kv[0].as_str().and_then(|s| s.parse().ok())).unwrap_or(-1);
            let v = &kv[1];
            if k == PHASE_COMBAT {
                out = (v.get("Duration").and_then(|x| x.as_f64()).unwrap_or(30.0), v.get("OvertimeDuration").and_then(|x| x.as_f64()).unwrap_or(15.0));
            } else if k == PHASE_ARRIVAL {
                arrival = v.get("Duration").and_then(|x| x.as_f64()).unwrap_or(3.0);
            }
        }
    }
    (out.0, out.1, arrival)
}

/// Every phase's Duration in DA_Phases_Combat.
fn phase_durations(image: &Image) -> HashMap<i64, f64> {
    phase_durations_at(image, crate::value::Name::new(tft_match::set_name("/Set_18/Rounds/Phases/DA_Phases_Combat.DA_Phases_Combat")))
}

impl World {
    /// The round's phases asset (TFTRoundData's PhasesComponent.Phases: DA_Phases_Combat, _Minions1-3,
    /// _AugmentSelect, _Encounter, _Carousel): its phases' Durations give each phase's end (GetRemainingTime). The
    /// planning lasts 50 s in an augment round, 5 / 15 / 20 s in the minion rounds, 30 s in a combat round.
    pub fn set_round_phases(&self, path: crate::value::Name) {
        let d = phase_durations_at(&self.image, path);
        if !d.is_empty() {
            *self.phase_durations.borrow_mut() = d;
        }
    }
}

/// Every phase's Duration in a phases asset.
fn phase_durations_at(image: &Image, path: crate::value::Name) -> HashMap<i64, f64> {
    let mut out = HashMap::default();
    let raw = image.raw.get(&path);
    if let Some(m) = raw.and_then(|r| r.get("props")).and_then(|p| p.get("Phases")).and_then(|p| p.get("@map")).and_then(|m| m.as_array()) {
        for kv in m {
            let k = kv[0].as_i64().or_else(|| kv[0].as_str().and_then(|s| s.parse().ok())).unwrap_or(-1);
            if let Some(d) = kv[1].get("Duration").and_then(|x| x.as_f64()) {
                out.insert(k, d);
            }
        }
    }
    out
}

// ====================================================================================================================
/// One fight: the units in list order, the walk.
pub struct Board {
    pub units: RefCell<Vec<ObjRef>>,
    /// The benched units of the fight's players (a case's "bench"): actors on their bench slots, outside the fight (no hex, not
    /// in `units`, no ability, not in combat). Flights overlap them and their scripts' OnOverlap runs (Xayah's feather that
    /// begins an overlap on a benched unit finds its target invalid and re-aims then).
    pub bench: RefCell<Vec<ObjRef>>,
    /// A fight of a match: the benched units of its armies as they are (live_bench), looked up once a frame: (the frame's time, they)
    pub benches: RefCell<Option<(f64, Vec<ObjRef>)>>,
    /// Actors made in the middle of the fight that no army has yet (World::stands_loose)
    pub loose: RefCell<Vec<ObjRef>>,
    pub start: Cell<f64>,
    /// 0 not begun, 1 fighting, 2 over
    pub state: Cell<i64>,
    pub winner: Cell<Option<i64>>,
    /// taken apart (tear_down): out of the combat subsystem's list, so no update, mark or join reaches it
    pub taken_apart: Cell<bool>,
    /// the armies of the fight's two sides, made on first use (natives_board.army_of)
    pub armies: RefCell<crate::fx::IndexMap<i64, ObjRef>>,
    /// the grid object the scripts hold (natives_board.grid_of)
    pub grid_object: RefCell<Option<ObjRef>>,
    pub augment_actors: RefCell<crate::fx::IndexMap<i64, Vec<ObjRef>>>,
    pub charm_actors: RefCell<crate::fx::IndexMap<i64, Vec<ObjRef>>>,
    /// the augments each side holds (augment objects), by team
    pub augments: RefCell<crate::fx::IndexMap<i64, Vec<Value>>>,
    /// each side's trait objects, by the trait data (traits.setup_traits)
    pub traits: RefCell<crate::fx::IndexMap<i64, crate::fx::IndexMap<usize, ObjRef>>>,
    /// the teams that are no player's (a round's minions and monsters)
    pub neutral: RefCell<Vec<i64>>,
    /// units added while the fight runs, not yet in its combat list (the grid's pending list); they stand in `units` (their
    /// hex) but the walk and the end check skip them until the merge at the end of the combat update (see step)
    pub pending: RefCell<Vec<ObjRef>>,
    /// the pending list as the merge took it whole, less those that have joined already (merge_pending)
    merging: RefCell<Vec<ObjRef>>,
    /// what left the combat inside the combat update, taken off its list at that update's removals step (on_death)
    flagged: RefCell<Vec<ObjRef>>,
    /// which arena (1..=8, or 0 for the default grid) this board sits on
    pub arena: Cell<usize>,
    /// the team on this board that is a ghost copy (Some(1)), if any
    pub ghost_team: Cell<Option<i64>>,
    /// the combat's end for its actors is done (finish_end: end_actors, then the combat's end is told)
    pub ended: Cell<bool>,
    /// it ended in this combat update: asc::combat_told runs once the update has been round all combats
    strip_due: Cell<bool>,
    /// the physics scene's tree over this board, as a query last asked for it (overlap_tree)
    pub query_tree: RefCell<Option<crate::overlap_tree::Kept>>,
    /// the board's number in its world, never given again (BoardsMade): what is kept for a board is kept by it, not by
    /// its address, which a later board can take once this one is freed (natives_board GetDeployedBench)
    pub number: u64,
}

/// The entry of an older combat of the round that an actor's pool gives it out again with (Board::refused).
#[derive(Clone)]
pub enum OldEntry {
    Combat(std::rc::Weak<Board>),
    /// a case holds one board of the round: it says so itself
    Recorded,
}

/// How many boards the world made (Board::number)
#[derive(Default)]
pub struct BoardsMade(pub Cell<u64>);

fn actor(u: &ObjRef) -> Rc<dyn ExtObj> {
    u.ext_ref().expect("an actor")
}

impl Board {
    pub fn new(w: &World, units: &[ObjRef], begin: bool) -> Rc<Board> {
        let team = |u: &ObjRef| actor(u).actor().unwrap().team.get();
        let mut list: Vec<ObjRef> = units.iter().filter(|u| team(u) == 0).cloned().collect();
        list.extend(units.iter().filter(|u| team(u) == 1).cloned());
        let b = Rc::new(Board {
            units: RefCell::new(list),
            bench: RefCell::new(Vec::new()),
            benches: RefCell::new(None),
            loose: RefCell::new(Vec::new()),
            start: Cell::new(w.now.get()),
            state: Cell::new(0),
            winner: Cell::new(None),
            taken_apart: Cell::new(false),
            armies: RefCell::new(crate::fx::IndexMap::default()),
            grid_object: RefCell::new(None),
            augment_actors: RefCell::new(crate::fx::IndexMap::default()),
            charm_actors: RefCell::new(crate::fx::IndexMap::default()),
            augments: RefCell::new(crate::fx::IndexMap::default()),
            traits: RefCell::new(crate::fx::IndexMap::default()),
            neutral: RefCell::new(Vec::new()),
            pending: RefCell::new(Vec::new()),
            merging: RefCell::new(Vec::new()),
            flagged: RefCell::new(Vec::new()),
            arena: Cell::new(w.grid.arena.get()),
            ghost_team: Cell::new(None),
            ended: Cell::new(false),
            strip_due: Cell::new(false),
            query_tree: RefCell::new(None),
            number: {
                let n = w.part::<BoardsMade>("boards made");
                n.0.set(n.0.get() + 1);
                n.0.get()
            },
        });
        for (i, u) in b.all_units().iter().enumerate() {
            let e = actor(u);
            let a = e.actor().unwrap();
            *a.board.borrow_mut() = Some(Rc::downgrade(&b));
            a.list_index.set(i);
        }
        w.boards.borrow_mut().push(b.clone());
        if begin {
            b.begin(w, true);
        }
        b
    }

    /// The phase before the fight (CombatArrival): units stand on the board, marked as in combat; nothing fights.
    pub fn arrive(&self, w: &World, seconds: Option<f64>, step: f64) {
        if self.state.get() != 0 || (w.phase.get() != PHASE_DEPARTURE && w.phase.get() != PHASE_ARRIVAL) {
            return;
        }
        w.set_phase(PHASE_ARRIVAL);
        let frames = crate::py_round(seconds.unwrap_or(w.arrival_length) / step) as i64;
        for _ in 0..frames {
            w.tick(step);
        }
    }

    pub fn centre(&self, w: &World, c: Pt) -> (f64, f64) {
        w.grid.position_for(self.arena.get(), c)
    }

    /// The fight starts: the arrival first, then the fight phase, and every army is given the phase's army abilities.
    pub fn begin(&self, w: &World, arrive: bool) {
        self.begin_back(w, arrive, 0.0);
    }

    /// `begin`, with the combat phase's start (the phase change, the army abilities, the effects the phase uninhibits) at the
    /// clock `back` seconds before the arrival's end, the board's start (its frames' origin) still at the arrival's end. A case
    /// that starts after the combat's first frame (fight_play::setup) puts that frame's work at its own clock, so the timers it
    /// sets run from there.
    pub fn begin_back(&self, w: &World, arrive: bool, back: f64) {
        if arrive {
            self.arrive(w, None, 1.0 / 30.0);
            // the arrival's frames added up end 1e-11 s beside the start they were counted back from; from here on the clock
            // is the given one, to the last bit (its frames are 0.03333333507180214 s each). A step only takes differences of
            // it, but a timeline's move has a float start time
            let (now, timers) = w.recorded_start.take();
            for (clock, at) in [(&w.now, now), (&w.timer_clock, timers)] {
                if let Some(at) = at.filter(|t| (t - clock.get()).abs() < 1e-6) {
                    clock.set(at);
                }
            }
        } else {
            w.set_phase(PHASE_ARRIVAL);
        }
        let now0 = w.now.get();
        if back > 0.0 {
            w.now.set(now0 - back);
            w.timer_clock.set(w.timer_clock.get() - back);
        }
        self.state.set(1);
        w.overtime.set(false);
        w.begin_mark.set(Some(crate::events::mark()));
        w.set_phase(PHASE_COMBAT);
        asc::combat_told(w, false); // (the combat's start tells it, in the phase's change)
        self.grant_combat_abilities(w);
        if back > 0.0 {
            w.now.set(now0);
            w.timer_clock.set(w.timer_clock.get() + back);
        }
        self.start.set(now0);
    }

    /// Start multiple arenas together in one world: one arrival phase, one combat phase transition, and combat army abilities
    /// granted to every arena's teams.
    pub fn begin_many(w: &World, boards: &[Rc<Board>], arrive: bool) {
        if boards.is_empty() {
            return;
        }
        if arrive {
            boards[0].arrive(w, None, 1.0 / 30.0);
        } else {
            w.set_phase(PHASE_ARRIVAL);
        }
        let now = w.now.get();
        for b in boards {
            b.start.set(now);
            b.state.set(1);
        }
        w.overtime.set(false);
        w.begin_mark.set(Some(crate::events::mark()));
        w.set_phase(PHASE_COMBAT);
        for _ in boards {
            asc::combat_told(w, false); // (the combat's start tells it, a grid at a time)
        }
        // each player's army gets the phase's abilities in the order of the round's entries, whatever board it fights on
        let entries = w.part::<RoundEntries>("round entries").0.borrow().clone();
        let mut sides: Vec<(usize, &Rc<Board>, i64)> = Vec::new();
        for b in boards {
            for team in b.teams() {
                let army = b.armies.borrow().get(&team).cloned();
                let at = army.and_then(|a| entries.iter().position(|e| Rc::ptr_eq(e, &a))).unwrap_or(usize::MAX);
                sides.push((at, b, team));
            }
        }
        sides.sort_by_key(|s| s.0);
        // a case's fight inside a match: the order it tells
        if let Some(t) = w.part::<OvertimeFirst>("overtime first").0.get() {
            sides.sort_by_key(|s| s.2 != t);
        }
        for (_, b, team) in sides {
            b.grant_to(w, team);
        }
    }

    /// The round config's army abilities for the fight phase (PhaseArmyAbilitiesList: GA_CombatOvertime), given to the players'
    /// own armies only: for each entry of the round's player list THAT PLAYER'S army gets, at level 1, the phase data's
    /// ArmyAbilityRefs and the round config's PhaseArmyAbilitiesList entry of the new phase. A minions' army and a ghost army
    /// are no player's own army: they get none, and their units take no GE_OvertimeBuff (GA_CombatOvertime buffs only its
    /// army's allies). The phase data's own refs for phase 9 are empty but in DA_Phases_AugmentSelect (World::army_abilities);
    /// its phase-8 grant of the same ability ends at the change to phase 9 (GA_CombatOvertime's OnPhaseChanged ->
    /// K2_EndAbility), so the engine, which starts at phase 9, makes only the phase-9 grant.
    fn grant_combat_abilities(&self, w: &World) {
        let mut teams = self.teams();
        if let Some(t) = w.part::<OvertimeFirst>("overtime first").0.get() {
            teams.sort_by_key(|x| *x != t);
        }
        for team in teams {
            self.grant_to(w, team);
        }
    }

    /// The sides that have units here.
    fn teams(&self) -> Vec<i64> {
        let mut teams: Vec<i64> = self.all_units().iter().map(|u| actor(u).actor().unwrap().team.get()).collect();
        teams.sort();
        teams.dedup();
        teams
    }

    fn grant_to(&self, w: &World, team: i64) {
        let refs = w.army_abilities(PHASE_COMBAT);
        {
            let Some(first) = self.all_units().iter().find(|u| actor(u).actor().unwrap().team.get() == team).cloned() else { return };
            let army = crate::natives_board::army_of(w, &first);
            let Some(army) = army else { return };
            let ghost = army.props().get(&n!("@ghost")).is_some_and(|v| v.truthy());
            if ghost || self.neutral.borrow().contains(&team) {
                return;
            }
            let army_asc = asc::asc_of(&army).unwrap();
            for r in &refs {
                let cls = r.get(crate::n!("Ability"));
                let nm = match &cls {
                    Value::Class(c) => Some(*c),
                    Value::Obj(o) => o.path.map(|p| Name::new(p.as_str().rsplit('.').next().unwrap_or(""))),
                    Value::Soft(p) => Some(Name::new(p.as_str().rsplit('.').next().unwrap_or(""))),
                    _ => None,
                };
                if let Some(nm) = nm {
                    if nm.as_str().is_empty() {
                        continue;
                    }
                    let params = asc::reference_params(w, &r);
                    let spec = army_asc.give_ability(w, nm, 1, Some(params), None);
                    if let Some(spec) = spec {
                        if spec.active_count.get() == 0 {
                            army_asc.try_activate(w, &spec, None);
                        }
                    }
                }
            }
        }
    }

    /// The fight phase ended with the fight still going: the end handling without the celebration. Then the end is told, and
    /// who hears it asks the winner anew (Combat.DoNotResolveCombat is not asked): the one team whose units still block the end
    /// has won, two teams or nobody: a draw. One side alone stands here when the last enemy falls in the timers, timelines or
    /// flights of the phase's last frame (the round's tick comes before the combat update's end check), or while 3-star Twisted
    /// Fate's cards hold the combat open.
    pub fn force_resolve(&self, w: &World) {
        if self.state.get() != 1 {
            return;
        }
        self.state.set(2);
        self.winner.set(None);
        self.ended.set(true);
        self.end_actors(w, false);
        let teams = self.open_teams();
        self.winner.set(if let [one] = teams[..] { Some(one) } else { None });
        let winner = self.winner.get();
        w.emit("over", || serde_json::json!({"winner": winner, "timeout": true}));
        asc::combat_told(w, true);
    }

    /// The combat's end for its actors: each actor still in the combat's list, in list order, all of one actor's steps before
    /// the next: its combat abilities go dormant (asc::combat_dormant), it loses one count of the loose tags Combat.InCombat
    /// and Combat.Reinforcement when it holds them and gains one of Combat.ActiveLastCombat, then, with `natural` (the end
    /// check's end, not the phase's), its abilities triggered by Combat.Celebrating start when its team won or nobody did (a
    /// draw: every actor still listed celebrates). An actor that goes in one of its own steps gets none of the later ones. Then
    /// each actor the combat no longer lists (the dead): dormant, Combat.Reinforcement off. GA_Celebration_C applies
    /// GE_IsCelebrating only when its unit no longer holds Combat.InCombat: the tags come first. Nothing restores Health or
    /// Mana and no effect is stripped by tag there. The combat still counts as a running one through all of it: its state is
    /// set to 2 after these steps, and an ability that ends in them can give its unit a target and turn it there (True Damage
    /// Akali turns to her last victim).
    fn end_actors(&self, w: &World, natural: bool) {
        self.state.set(1);
        let gone = |u: &ObjRef| actor(u).actor().map_or(true, |a| a.destroyed.get());
        let winner = self.winner.get();
        // those that still wait to join lose their listeners as well, and the look-up reads their list too
        for u in self.pending.borrow().iter().chain(self.merging.borrow().iter()) {
            let e = actor(u);
            let a = e.actor().unwrap();
            *a.entry.borrow_mut() = a.board.borrow().clone();
        }
        for u in self.alive().into_iter().filter(|u| !self.off_list(u)) {
            let e = actor(&u);
            let a = e.actor().unwrap();
            // its two listeners go first: nothing takes it off this list any more, Board::refused
            *a.entry.borrow_mut() = a.board.borrow().clone();
            let s = asc::asc_of(&u).unwrap();
            if a.left.get() || gone(&u) {
                continue; // it left in another actor's step
            }
            asc::combat_dormant(w, &u);
            for t in [n!("Combat.InCombat"), n!("Combat.Reinforcement")] {
                if !gone(&u) && s.tags.has_exact(t) {
                    s.tags.remove1(w, t);
                }
            }
            if !gone(&u) {
                s.tags.add1(w, n!("Combat.ActiveLastCombat"));
            }
            if natural && !gone(&u) && winner.map_or(true, |t| a.team.get() == t) {
                s.try_activate_by_tag(w, n!("Combat.Celebrating"), None);
            }
        }
        for u in self.all_units().into_iter().filter(|u| actor(u).actor().unwrap().left.get() && !gone(u)) {
            asc::combat_dormant(w, &u);
            let Some(s) = asc::asc_of(&u) else { continue };
            if !gone(&u) && s.tags.has_exact(n!("Combat.Reinforcement")) {
                s.tags.remove1(w, n!("Combat.Reinforcement"));
            }
        }
        self.state.set(2);
    }

    /// The fight taken apart at the combat phase's exit: every unit is removed from the fight and Team.WinningTeam taken off
    /// each unit of the fight's teams (the one loose count it was given, only when held). The combat is out of the subsystem's
    /// list then.
    pub fn tear_down(&self, w: &World) {
        self.taken_apart.set(true);
        for u in self.all_units() {
            let Some(s) = asc::asc_of(&u) else { continue };
            if s.tags.has_exact(n!("Team.WinningTeam")) {
                s.tags.remove1(w, n!("Team.WinningTeam"));
            }
        }
    }

    /// In the combat subsystem's list: begun, and not taken apart yet; one that is over (state 2) still is.
    pub fn listed(&self) -> bool {
        self.state.get() != 0 && !self.taken_apart.get()
    }

    fn open_teams(&self) -> Vec<i64> {
        let mut teams: Vec<i64> = Vec::new();
        for u in self.alive().into_iter().filter(|u| !self.off_list(u)) {
            let s = asc::asc_of(&u).unwrap();
            if !s.tags.has(n!("Combat.DoesNotBlockCombatResolution")) {
                let t = actor(&u).actor().unwrap().team.get();
                if !teams.contains(&t) {
                    teams.push(t);
                }
            }
        }
        teams
    }

    pub fn alive(&self) -> Vec<ObjRef> {
        self.units.borrow().iter().filter(|u| !actor(u).actor().unwrap().left.get()).cloned().collect()
    }

    /// What a flight can overlap: the fight's units still in it, the benched units (Board::bench), then those no army has yet.
    pub fn overlap_candidates(&self, w: &World) -> Vec<ObjRef> {
        let mut v = self.alive();
        v.extend(self.bench.borrow().iter().cloned());
        self.live_bench(w, &mut v);
        v.extend(self.loose.borrow().iter().filter(|u| !crate::natives_more::pooled(u)).cloned());
        v
    }

    /// This fight looks at its armies' benches (engine_match.rs deploy: a match's).
    pub fn with_benches(&self) {
        *self.benches.borrow_mut() = Some((f64::NAN, Vec::new()));
    }

    /// The units on both armies' benches, the home bench first, slot by slot: whoever is bought, sold or merged while the fight
    /// runs comes and goes with the army's list. (A case's stand in `bench`, in the same order.)
    fn live_bench(&self, w: &World, into: &mut Vec<ObjRef>) {
        let mut kept = self.benches.borrow_mut();
        let Some((at, list)) = kept.as_mut() else { return };
        let now = w.now.get();
        if *at != now {
            let armies = self.armies.borrow();
            list.clear();
            for team in [0i64, 1] {
                let Some(army) = armies.get(&team) else { continue };
                let mut of: Vec<(i64, ObjRef)> = crate::natives_board::army_entries(army)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|(u, loc, _)| *loc == crate::natives_board::BENCH && u.cls == n!("TFTCharacter"))
                    .map(|(u, _, k)| (k, u))
                    .collect();
                of.sort_by_key(|x| x.0);
                list.extend(of.into_iter().map(|x| x.1));
            }
            *at = now;
        }
        into.extend(list.iter().filter(|u| !crate::natives_more::pooled(u)).cloned());
    }

    /// An army has it now, or it is gone (World::stands_loose).
    pub fn taken(&self, u: &ObjRef) {
        if u.props_mut().shift_remove(&n!("@loose")).is_some() {
            self.loose.borrow_mut().retain(|x| !Rc::ptr_eq(x, u));
        }
    }

    /// The fight's whole list (the fallen too), as it stands.
    pub fn all_units(&self) -> Vec<ObjRef> {
        self.units.borrow().clone()
    }

    /// The walk's order, sorted anew for every group (a stable sort).
    pub fn order(&self, w: &World) -> Vec<ObjRef> {
        let _prof = crate::prof::enter(crate::n!("world: order"));
        let cols = w.grid.cols as i64;
        let mut v: Vec<(f64, i64, i64, i64, ObjRef)> = self
            .alive()
            .into_iter()
            .filter(|u| !self.off_list(u))
            .map(|u| {
                let e = actor(&u);
                let a = e.actor().unwrap();
                let s = asc::asc_of(&u).unwrap();
                let hs = a.home_slot.get();
                (s.value(n!("AttackRange")), -hs.div_euclid(cols), -hs, -(a.list_index.get() as i64), u.clone())
            })
            .collect();
        v.sort_by(|x, y| {
            x.0.partial_cmp(&y.0).unwrap_or(Ordering::Equal).then(x.1.cmp(&y.1)).then(x.2.cmp(&y.2)).then(x.3.cmp(&y.3))
        });
        v.into_iter().map(|x| x.4).collect()
    }

    /// The walk: for every trigger group, every unit in order is asked to start the abilities triggered by the group's tags.
    pub fn step(&self, w: &World) {
        let _prof = crate::prof::enter(crate::n!("world: step"));
        // the update walks a board, then does its removals, then its end check, then its end: a combat decided earlier in this
        // frame (the last death in a timer, a projectile or a timeline) is still walked before its end, so a unit whose mana
        // is full can still cast in that frame, before its GA_Celebration.
        let walking = |b: &Board| b.state.get() == 1;
        if !walking(self) {
            self.finish_end(w);
            // a combat that is over stays in the update until it is taken apart, without the walk: the removals, with the
            // winners' mark for one that joined since, and the merge (the state is asked for the walk and the end check alone)
            if self.listed() {
                let pass_before = crate::events::set_pass("merge");
                self.removals(w);
                self.merge_pending(w);
                crate::events::set_pass(pass_before);
            }
            return;
        }
        // the walk's paths and reaches are asked of this board's own hexes (board.rs position)
        if self.arena.get() >= 1 {
            w.grid.arena.set(self.arena.get());
        }
        const GROUP: [&str; 10] = ["combat 0", "combat 1", "combat 2", "combat 3", "combat 4", "combat 5", "combat 6", "combat 7", "combat 8", "combat 9"];
        let pass_before = crate::events::set_pass("combat riders");

        for (gi, group) in w.config.groups.iter().enumerate() {
            if !walking(self) {
                break;
            }
            crate::events::set_pass(GROUP[gi.min(9)]);
            for u in self.order(w) {
                let e = actor(&u);
                if e.actor().unwrap().left.get() {
                    continue;
                }
                let s = asc::asc_of(&u).unwrap();
                // a group with start delays (Move's, 0 and 0) leaves a unit with an attack range out until its delay, the one
                // of its range (from 1 on, the last for all beyond), is over (the start kept as a float)
                if !group.delays.is_empty() && s.has_attr(n!("AttackRange")) {
                    let at = (s.value(n!("AttackRange")) as f32 - 1.0).min((group.delays.len() - 1) as f32).max(0.0) as usize;
                    let delay = group.delays[at].f() as f32;
                    if delay > 0.0 && self.start.get() as f32 + delay > w.now.get() as f32 {
                        continue;
                    }
                }
                // tag by tag the unit, then each actor it owns (its items, in the order they came to it), all with
                // Combat.InCombat required before each ability; a unit that lost it at its own abilities stops the call before
                // its items
                for tag in &group.tags {
                    let required = Some(n!("Combat.InCombat"));
                    if !s.try_activate_by_tag(w, *tag, required) {
                        continue;
                    }
                    let items = u.props().get(&n!("@items")).cloned();
                    if let Some(Value::List(items)) = items {
                        let list = items.borrow().clone();
                        for item in list {
                            if let Some(is) = item.as_obj().and_then(asc::asc_of) {
                                is.try_activate_gated(w, *tag, required, &s);
                            }
                        }
                    }
                }
            }
        }
        crate::events::set_pass("merge");
        self.removals(w);
        self.merge_pending(w);
        crate::events::set_pass("end check");
        self.check_over(w);
        self.finish_end(w);
        crate::events::set_pass(pass_before);
    }

    /// AddActorToCombat for an actor just put in the fight's list: inside the combat update (that alone is asked, not the
    /// combat's state) it goes on the grid's pending list until this update's merge (true); at any other moment (timers,
    /// timelines, latent actions, abilities started outside the walk) it joins at once (the caller gives it Combat.InCombat in
    /// the same call) and is walked in this frame.
    pub fn joins(&self, w: &World, u: &ObjRef) -> bool {
        let waits = self.listed() && w.in_combat_update.get() && !Board::refused(u);
        if waits {
            self.pending.borrow_mut().push(u.clone());
        }
        waits
    }

    /// AddActorToCombat looks the actor up in the lists of ALL the combats first and, when one has it, does nothing: no entry,
    /// no pending place, no Combat.InCombat. A combat that ends takes its two listeners off everyone still listed, the one for
    /// an actor that leaves play among them, so one that goes back to its pool after that stays listed until the round's
    /// combats are taken apart. Its pool gives the actor given back last out first, on any board: that unit stands on its hex,
    /// but the walk passes it over, it looks for no target, is nobody's and takes no damage. (One that died, or that a script
    /// took out (RemoveActorFromCombat), stands in the combat's list of those gone alone: it is taken in.)
    pub fn refused(u: &ObjRef) -> bool {
        match &*actor(u).actor().unwrap().old_entry.borrow() {
            None => false,
            Some(OldEntry::Recorded) => true,
            Some(OldEntry::Combat(b)) => b.upgrade().is_some_and(|b| b.listed()),
        }
    }

    /// It stands in `units` but not in the combat's list: it waits (`pending`) or was refused.
    pub fn off_list(&self, u: &ObjRef) -> bool {
        self.is_pending(u) || Board::refused(u)
    }

    /// Is the unit waiting to join the combat list (see `pending`)?
    pub fn is_pending(&self, u: &ObjRef) -> bool {
        self.pending.borrow().iter().chain(self.merging.borrow().iter()).any(|x| Rc::ptr_eq(x, u))
    }

    /// The merge at the end of the combat update (per board: the walk, the removals, the merge, then the end check): the
    /// pending actors join the combat list in the order they came, each getting its in-combat tag. The update comes after the
    /// tick groups and the timers. A pending actor that died or was destroyed meanwhile was taken off the lists. The list is
    /// copied and emptied first, so what joins the pending list during the merge waits for the next update's.
    pub fn merge_pending(&self, w: &World) {
        *self.merging.borrow_mut() = std::mem::take(&mut *self.pending.borrow_mut());
        loop {
            let next = {
                let mut l = self.merging.borrow_mut();
                if l.is_empty() { None } else { Some(l.remove(0)) }
            };
            let Some(u) = next else { break };
            let e = actor(&u);
            let a = e.actor().unwrap();
            if a.destroyed.get() || a.left.get() {
                continue;
            }
            if a.coord.get().is_some() {
                crate::units::enter_combat(w, &u);
            } else if !a.asc.tags.has_exact(n!("Combat.InCombat")) {
                a.asc.tags.add(w, n!("Combat.InCombat"), 1);
            }
            self.joined(w, &u);
        }
    }

    /// The last steps of the join, once the joining unit holds Combat.InCombat: it loses Team.WinningTeam and, while the combat
    /// runs, when no one team has won with it in the list (two teams of living entries that block the combat's end, or none at
    /// all), every actor of the combat loses the mark, the removed ones too. Combat.DoNotResolveCombat is not asked here.
    pub fn joined(&self, w: &World, u: &ObjRef) {
        Board::unmark(w, u);
        if self.state.get() != 1 || self.open_teams().len() == 1 {
            return;
        }
        for v in self.all_units() {
            Board::unmark(w, &v);
        }
    }

    /// One count of the loose tag Team.WinningTeam off an actor that is there.
    fn unmark(w: &World, u: &ObjRef) {
        if actor(u).actor().unwrap().destroyed.get() {
            return;
        }
        if let Some(s) = asc::asc_of(u).filter(|s| s.tags.has_exact(n!("Team.WinningTeam"))) {
            s.tags.remove1(w, n!("Team.WinningTeam"));
        }
    }

    /// One unit asked through all groups at once, with no required tag; as in the walk, tag by tag the unit, then the items it
    /// owns.
    pub fn tick_actor(w: &World, u: &ObjRef) {
        let _prof = crate::prof::enter(crate::n!("world: tick_actor"));
        let s = asc::asc_of(u).unwrap();
        for group in &w.config.groups {
            for tag in &group.tags {
                s.try_activate_by_tag(w, *tag, None);
                let items = u.props().get(&n!("@items")).cloned();
                let list = if let Some(Value::List(l)) = &items { l.borrow().clone() } else { Vec::new() };
                for is in list.iter().filter_map(|i| i.as_obj().and_then(asc::asc_of)) {
                    is.try_activate_by_tag(w, *tag, None);
                }
            }
        }
    }

    /// The end check's first question: while the board's grid holds Combat.DoNotResolveCombat (3-star Twisted Fate's cards put
    /// it there for 10 s each) the combat is not over and has no winner, whoever is left.
    pub fn held_open(&self) -> bool {
        let grid = self.grid_object.borrow().clone();
        grid.and_then(|g| asc::asc_of(&g)).is_some_and(|s| s.tags.has(n!("Combat.DoNotResolveCombat")))
    }

    /// A unit has left the combat (dead or taken out: RemoveActorFromCombat). Outside the combat update (timers, tasks,
    /// timelines, flights) the removals step runs at once, so the last death marks the winners inside itself; a death that a
    /// unit causes in the walk waits for the update's own removals step, after all groups of the board. The combat runs on
    /// until the end check either way (Board::step).
    pub fn on_death(&self, w: &World, unit: &ObjRef) {
        if !self.listed() {
            return;
        }
        self.flagged.borrow_mut().push(unit.clone());
        if !w.in_combat_update.get() {
            self.removals(w);
        }
    }

    /// The removals step: each unit that left loses Team.WinningTeam; then, with or without one, the end check, and when it
    /// passes the winners are marked: each living entry of the winning team that blocks the combat's end and does not hold the
    /// mark yet.
    fn removals(&self, w: &World) {
        let gone: Vec<ObjRef> = std::mem::take(&mut *self.flagged.borrow_mut());
        // one that is back in the combat by now has its flag cleared
        for u in gone.iter().filter(|u| actor(u).actor().unwrap().left.get()) {
            Board::unmark(w, u);
        }
        if !self.listed() || self.held_open() {
            return;
        }
        let teams = self.open_teams();
        let [winner] = teams[..] else { return };
        for u in self.alive().into_iter().filter(|u| !self.off_list(u) && actor(u).actor().unwrap().team.get() == winner) {
            // (asked again at each: a mark's listener may have changed the combat)
            let s = asc::asc_of(&u).unwrap();
            if self.open_teams() != [winner] || actor(&u).actor().unwrap().left.get() || s.tags.has(n!("Combat.DoesNotBlockCombatResolution")) || s.tags.has(n!("Team.WinningTeam")) {
                continue;
            }
            s.tags.add1(w, n!("Team.WinningTeam"));
        }
    }

    pub fn check_over(&self, w: &World) {
        let _prof = crate::prof::enter(crate::n!("world: check_over"));
        if self.state.get() != 1 || self.held_open() {
            return;
        }
        let teams = self.open_teams();
        if teams.len() >= 2 {
            return;
        }
        self.state.set(2);
        // at most one team is left here
        self.winner.set(teams.first().copied()); // (marked by the removals step just before: a unit merged after it is not)
        let winner = self.winner.get();
        w.emit("over", || serde_json::json!({"winner": winner}));
    }

    /// The combat's end for its actors, once (end_actors, then asc::combat_told), in the combat update after the walk, the
    /// removals and the end check, so what the frame's damage did after the deciding death (a killer's heal on that damage)
    /// still counts with the actors in combat. The engine's end check marks the board over at the death itself (check_over from
    /// on_death); its tags wait for this. The winners then carry Combat.ActiveLastCombat and Team.WinningTeam and no
    /// Combat.InCombat.
    pub fn finish_end(&self, w: &World) {
        if self.state.get() != 2 || self.ended.get() {
            return;
        }
        self.ended.set(true);
        // the actors' steps, the celebrations among them; the bStripAfterCombat removals follow. Phase-limited combat effects
        // (Thresh's LowerMaxHealth/GainMaxHealth, Virtuoso's Captivate/ApplyTickDA, OvertimeBuff/_CCImmune) are not stripped
        // here: all carry TFTRestrictToPhaseGameplayEffectComponent (ActivePhases 512, LastPhaseBeforeUnapply 9) and remain on
        // boards that finish early until the round leaves phase 9 (handled in fight_play::run when the board ends the combat
        // phase).
        self.end_actors(w, true);
        if w.in_combat_update.get() {
            self.strip_due.set(true);
        } else {
            asc::combat_told(w, true);
        }
    }
}

// ---------------------------------------------------------------------------------------------- rotation layers
/// How a move makes its rotation and when it has arrived.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RotMode {
    /// A step: Slerp(the start rotation, the way of the move, the time since its start / RotationBlendIn (`turn`)); arrived
    /// when its place is reached.
    Step,
    /// the same on a way of 1e-4 or less along x and y: it turns nobody along the board, but the 3-D way that is left is
    /// written as long as any part of it is over 1e-4: a unit in the air that is stepped onto its own hex points straight down,
    /// and its capsule lies flat for the moment of the call. With no height either the move keeps the identity its set-up gave
    /// it, yaw 0.
    StepNowhere { way: [f64; 3] },
    /// A face-target turn: the way from the unit to the target point (a nearly zero one: the rotation stays); with `ease`
    /// Slerp(the start rotation, that way, the time fraction of the Duration; a Duration of 0: fraction 0), else that way at
    /// once. It arrives ONLY when the move has no target actor (none, destroyed, or back in its pool). With a target actor it
    /// stays Moving and reads the actor's place in every update: the layer follows its target until the move is cancelled or
    /// replaced.
    Face { ease: bool },
    /// A teleport: the target rotation at once; arrived at once when the move persists.
    Teleport,
    /// A timeline movement part that affects rotation (bAffectsRotation): its move's own update writes the rotation
    /// (natives_tft.rs Glide::turn) and its arrival; the layer only carries it. `stays`: the move keeps its place
    /// (bPersistLocation). An arrived move that persists any of its three sides stays arrived, and with its rotation not
    /// persisting that layer keeps the weight its arrival's update gave it, 0, until the move is cancelled; it blends nothing
    /// out. Alone in its store it still is the root's rotation (the evaluate takes the first layer whole): a ghoul that has
    /// landed keeps its facing until its timeline ends, then yaw 0.
    Glide { stays: bool },
}

/// One rotation layer of a unit's movement component. A move that affects rotation keeps a layer in the component's rotation
/// store (sorted by its priority, then by its sequence); the evaluate takes the first layer's rotation whole and slerps each
/// later one in by its weight. Yaw only (the board is flat).
#[derive(Clone, Debug)]
pub struct RotLayer {
    pub id: u64,
    /// the request's Priority (a face-target turn 3, a step 4, a timeline's facing part 9)
    pub prio: u8,
    pub seq: u64,
    pub mode: RotMode,
    /// the rotation the move started from (the unit's own at the request)
    pub from: f64,
    /// the mode's goal (a face-target layer with a target actor: read again in every update)
    pub to: f64,
    /// RotMode::Step: RotationBlendIn
    pub turn: f64,
    pub start: f64,
    /// EndTime (start + Duration; a cancel puts it at the cancel's time)
    pub end: f64,
    pub blend_in: f64,
    pub blend_out: f64,
    /// bPersistRotation: the layer keeps its weight after its end, until it is cancelled
    pub persist: bool,
    /// the move's state: 1 Moving, 2 BlendOut (arrived; persisting), 3 Complete (blending out), 4 gone
    pub state: u8,
    /// the rotation the mode's update wrote last; an arrived or cancelled move keeps it
    pub out: f64,
    /// `out` and `from` whole, to the last bit (rotation.rs)
    pub out_q: crate::capsule::Quat,
    pub from_q: crate::capsule::Quat,
    /// the weight written last
    pub w: f64,
    /// a timeline facing part's move: the part (its player, itself) keeps the handle and cancels it (natives_tft.rs
    /// module_facing, release_facing)
    pub part: Option<(usize, usize)>,
    /// the target actor of a face-target move
    pub track: Option<std::rc::Weak<crate::value::Obj>>,
    /// a face-target move whose target actor is not a unit: a timeline's place (its TFTChronoActor) or a grid slot
    pub point: Option<FacePoint>,
}

/// The target of a timeline facing part that is not a unit: a place of the timeline's own or a grid slot. The move has a target
/// actor all the same, so it never arrives (RotMode::Face) and follows its place; the timeline's place moves after
/// SetTargetLocation (Player::tell_location), and goes with its timeline.
#[derive(Clone, Debug)]
pub enum FacePoint {
    /// a grid slot's place
    Fixed((f64, f64)),
    /// the timeline's own place: the player's while the player lives
    Place(std::rc::Weak<crate::chrono::Player>),
    /// a point beside an actor, turned with it (a facing part's own Position): Annie on her way onto Tibbers looks 100 ahead of
    /// him
    Beside(std::rc::Weak<crate::value::Obj>, (f64, f64)),
}

impl FacePoint {
    pub fn at(&self) -> Option<(f64, f64)> {
        match self {
            FacePoint::Fixed(p) => Some(*p),
            FacePoint::Place(p) => p.upgrade().and_then(|pl| pl.location.get()),
            FacePoint::Beside(o, by) => o.upgrade().and_then(|o| {
                let e = crate::asc::actor_ext(&o)?;
                let a = e.actor().filter(|a| !a.destroyed.get())?;
                let (p, f) = (a.pos.get(), a.forward.get());
                Some((p.0 + f.0 * by.0 - f.1 * by.1, p.1 + f.1 * by.0 + f.0 * by.1))
            }),
        }
    }
}

/// A move request's rotation side: Priority, Duration, BlendIn, BlendOut, bPersistRotation, the actor to face.
pub struct RotRequest<'a> {
    pub prio: u8,
    pub mode: RotMode,
    pub to: f64,
    pub turn: f64,
    pub dur: f64,
    pub blend_in: f64,
    pub blend_out: f64,
    pub persist: bool,
    pub part: Option<(usize, usize)>,
    pub track: Option<&'a ObjRef>,
}

fn wrap_angle(d: f64) -> f64 {
    let mut d = d;
    while d > std::f64::consts::PI {
        d -= 2.0 * std::f64::consts::PI;
    }
    while d <= -std::f64::consts::PI {
        d += 2.0 * std::f64::consts::PI;
    }
    d
}

impl RotLayer {
    /// The rotation its mode's update writes.
    fn write(&mut self, q: crate::capsule::Quat) {
        self.out_q = q;
        self.out = crate::capsule::yaw(q);
    }

    /// The part `share` of the way from the rotation it started from to its goal, a yaw alone.
    fn turn_toward(&mut self, share: f64) {
        self.write(crate::rotation::turned(share.clamp(0.0, 1.0), self.from_q, crate::rotation::of(self.to, 0.0)));
    }

    /// The raw time fraction, before the easing.
    fn t(&self, now: f64) -> f64 {
        let dur = self.end - self.start;
        if dur.abs() > 1e-8 {
            (now - self.start) / dur
        } else if now >= self.end {
            1.0
        } else {
            0.0
        }
    }

    /// The layer's weight, as every state step writes it: 1 before its end or when it persists, else 0; blending out (state 3):
    /// 1 - clamp((t - 1) / (BlendOut / Duration), 0, 1), and with no measurable Duration (<= 1e-4: a move cancelled the moment
    /// it was asked for) or no BlendOut: 1 before its end, 0 from it; blending in (t < BlendIn / Duration): t / (BlendIn /
    /// Duration). In floats.
    fn weight(&self, now: f64) -> f64 {
        let t = self.t(now) as f32;
        let dur = self.end - self.start;
        let mut w: f32 = if t < 1.0 || self.persist { 1.0 } else { 0.0 };
        if self.state == 3 {
            let k = if dur.abs() > 1e-4 { (self.blend_out / dur + 1.0) as f32 } else { 1.0 };
            let d = k - 1.0;
            let x = if d.abs() <= 1e-8 {
                if t < k {
                    0.0
                } else {
                    1.0
                }
            } else {
                (t - 1.0) / d
            };
            w = 1.0 - x.clamp(0.0, 1.0);
        }
        let f = if dur.abs() > 1e-4 { (self.blend_in / dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
        if t < f {
            w = if self.blend_in.abs() > 1e-8 { (t / f).clamp(0.0, 1.0) } else { 1.0 };
        }
        w as f64
    }
}

/// A move that turns the unit: its layer goes into the store (sorted by priority, then age) and the unit's rotation is
/// evaluated; then `replace` (the handle the request came with) is cancelled, not at once, and the rotation evaluated again.
/// The new layer's id.
pub fn request_rotation(a: &crate::asc::ActorN, now: f64, r: RotRequest, replace: u64) -> u64 {
    request_rotation_from(a, now, now, r, replace, None)
}

/// request_rotation with the move's own StartTime (`start`) and place target. A timeline's part asks its move with StartTime =
/// (double)((float)now - (float)age), while a cancel sets the end to now, the full double clock: cancelled in the update that
/// asked it, the move's Duration is a rounding error of either sign, and one below -1e-4 with no BlendIn never ends
/// (RotLayer::weight): the layer stays with its unit for the rest of the match.
pub fn request_rotation_from(a: &crate::asc::ActorN, now: f64, start: f64, r: RotRequest, replace: u64, point: Option<FacePoint>) -> u64 {
    // rotation-layer requests are written as the event stream's move requests, by priority and the actor it follows
    crate::events::emit(|| {
        let track = r.track.and_then(|o| o.ext_ref()).and_then(|e| e.actor().map(|x| x.key.as_str().to_string())).unwrap_or_default();
        crate::events::Ev::new(now, a.key.as_str(), crate::events::MOVE, &r.prio.to_string(), 0.0, 0.0, &track)
    });
    add_rotation_point(a, now, start, r, replace, point)
}

/// The rotation layer of a move whose request the caller has already told: as request_rotation, with no second move event.
pub fn add_rotation(a: &crate::asc::ActorN, now: f64, r: RotRequest, replace: u64) -> u64 {
    add_rotation_point(a, now, now, r, replace, None)
}

/// request_rotation for a face-target move whose target is a place (a timeline's own) or a slot.
pub fn request_rotation_point(a: &crate::asc::ActorN, now: f64, r: RotRequest, replace: u64, point: FacePoint) -> u64 {
    request_rotation_from(a, now, now, r, replace, Some(point))
}

fn add_rotation_point(a: &crate::asc::ActorN, now: f64, start: f64, r: RotRequest, replace: u64, point: Option<FacePoint>) -> u64 {
    let f = a.forward.get();
    let seq = a.rot_seq.get() + 1;
    a.rot_seq.set(seq);
    let from = f.1.atan2(f.0);
    let layer = RotLayer {
        id: seq,
        prio: r.prio,
        seq,
        mode: r.mode,
        from,
        from_q: a.root_turn().q,
        to: r.to,
        turn: r.turn,
        start,
        end: start + r.dur,
        blend_in: r.blend_in,
        blend_out: r.blend_out,
        persist: r.persist,
        state: 1,
        // a new move's rotation is the identity until its mode's update writes one
        out: 0.0,
        out_q: crate::capsule::FLAT,
        w: 0.0,
        part: r.part,
        track: r.track.map(std::rc::Rc::downgrade),
        point,
    };
    {
        let mut l = a.rot_layers.borrow_mut();
        l.push(layer);
        l.sort_by_key(|x| (x.prio, x.seq));
    }
    eval_rotation(a, now);
    if replace != 0 {
        cancel_rotation(a, now, replace, false);
    }
    seq
}

/// add_rotation with the move's own StartTime (a timeline's movement part).
pub fn add_rotation_from(a: &crate::asc::ActorN, now: f64, start: f64, r: RotRequest) -> u64 {
    add_rotation_point(a, now, start, r, 0, None)
}

/// A turn that is there at once and stays (a teleport with Duration, BlendIn and BlendOut 0, persisting) in place of the layer
/// `replace`, which goes at once (no BlendOut, nothing blending in over it). The new layer's id.
fn still_layer(a: &crate::asc::ActorN, now: f64, prio: u8, yaw: f64, replace: u64) -> u64 {
    let seq = a.rot_seq.get() + 1;
    a.rot_seq.set(seq);
    {
        let mut l = a.rot_layers.borrow_mut();
        l.retain(|x| replace == 0 || x.id != replace);
        let q = crate::rotation::quaternion([0.0, yaw.to_degrees(), 0.0]);
        l.push(RotLayer { id: seq, prio, seq, mode: RotMode::Teleport, from: yaw, from_q: q, to: yaw, turn: 0.0, start: now, end: now, blend_in: 0.0, blend_out: 0.0, persist: true, state: 2, out: yaw, out_q: q, w: 1.0, part: None, track: None, point: None });
        l.sort_by_key(|x| (x.prio, x.seq));
    }
    eval_rotation(a, now);
    seq
}

/// A layer in the movement component's rotation handle, in place of the one there: a script's SetRotation (priority 1), the
/// spawn rotation's (the same), the camera turn's (priority 2).
pub fn turn_layer(a: &crate::asc::ActorN, now: f64, prio: u8, yaw: f64) {
    a.turn_handle.set(still_layer(a, now, prio, yaw, a.turn_handle.get()));
}

/// The rotation half of SetLocationAndRotation: one move of priority 4 for both halves, persisting, no blends, in the main
/// handle (the steps'), whose old move is cancelled at once.
pub fn main_turn_layer(a: &crate::asc::ActorN, now: f64, yaw: f64) {
    a.step_move.set(still_layer(a, now, 4, yaw, a.step_move.get()));
}

/// An actor's life starts with the yaw of its spawn transform (a script's Rotation, 0 for nearly all; nothing turns a unit that
/// is made or added later). A yaw other than 0 is a persisting layer of priority 1, so a turn that fades comes back to it.
/// Where players' controllers live each asks one camera turn for a new unit (rotation only, persisting, priority 2, no blends,
/// the same handle), which finds no view and writes the yaw it started from every frame: the lowest layer, there until the
/// actor goes. A data tagged Actor.DisableClientCameraFacing gets none.
pub fn spawn_rotation(w: &World, a: &crate::asc::ActorN, yaw: f64) {
    a.forward.set((yaw.cos(), yaw.sin(), 0.0));
    let now = w.now.get();
    if w.player_controllers.get() && !a.asc.tags.has(n!("Actor.DisableClientCameraFacing")) {
        turn_layer(a, now, 2, yaw);
    } else if yaw != 0.0 {
        turn_layer(a, now, 1, yaw);
    }
}

/// At phase 8's entry every unit that stands on a fight's grid is turned to yaw 45 (home) or -135 (away): a persisting teleport
/// move of priority 3 on the face handle, no BlendOut; its 0.5 s BlendIn ends long before the fight. It stays until the unit's
/// next face move: whoever is turned by a layer above it (hero Annie's run to Tibbers before the fight) comes back to it. A
/// case's fight has the case's layers or none, there the way alone is set.
pub fn face_the_fight(w: &World, u: &ObjRef) {
    turned_to_the_fight(w, u, true);
}

fn turned_to_the_fight(w: &World, u: &ObjRef, layer: bool) {
    let Some(e) = crate::asc::actor_ext(u) else { return };
    let Some(a) = e.actor() else { return };
    let home = a.team.get() == 0;
    stand_arrived(a, home);
    if layer {
        a.face_move.set(still_layer(a, w.now.get(), 3, arrival_yaw(home), a.face_move.get()));
    }
}

/// The way of that turn: along (1, 1) on the board's own side, its negative on the visitors'.
fn arrival_yaw(home: bool) -> f64 {
    let s = if home { 1.0 } else { -1.0 };
    crate::bionic::atan2(s, s)
}

/// The root as that turn leaves it: its rotation through the layers' fold and the root's write, a last bit beside 45 and -135
/// degrees. A unit's next turn starts from the root's quaternion as it stands, so the bit goes on into the first face turn,
/// which lies under every step until the target changes.
pub fn stand_arrived(a: &crate::asc::ActorN, home: bool) {
    let turn = crate::rotation::Turn::written(crate::rotation::normalised(crate::rotation::of(arrival_yaw(home), 0.0)));
    Root { forward: forward_of_turn(turn.q), tilt: None, turn, ..Root::of(a) }.put(a);
}

/// face_the_fight for the units a fight's set-up put on its grid beside those fielded: they stand there when both armies are
/// turned. What stands off the grid (an augment prop, Ionic Spark's fans) is not turned.
pub fn face_the_rest(w: &World, board: &Rc<Board>, fielded: &[ObjRef]) {
    for u in board.alive() {
        let on_grid = crate::asc::actor_ext(&u).and_then(|e| e.actor().map(|a| a.coord.get().is_some())).unwrap_or(false);
        if on_grid && !fielded.iter().any(|x| Rc::ptr_eq(x, &u)) {
            turned_to_the_fight(w, &u, w.player_controllers.get());
        }
    }
}

/// The BlendOut of a layer a case has at a fight's start (the case names none), from who asks for a layer of that priority. 1
/// and 2, the turn handle's SetRotation, spawn rotation and camera turn: 0. 3, the face handle: the turn of the combat's
/// arrival (yaw 45 at home and -135 away, exactly) 0, else a face-target turn's 0.15 s. 4, the main handle: a step's 0.15 s; a
/// roam's, a StopMove's or a SetLocationAndRotation's would be 0 and can not be told from a step's here. 9, a timeline's facing
/// part: 0, and never asked for: the part let go of a layer that is still there when a fight starts, so nobody cancels it.
fn seeded_blend_out(prio: u8, yaw: f64) -> f64 {
    let arrival = [45.0, -135.0].iter().any(|y| (yaw - y).abs() < 1e-3);
    match prio {
        3 if !arrival => World::TURN_TIME,
        4 => World::TURN_TIME,
        _ => 0.0,
    }
}

/// The rotation layers a unit of a case holds at its fight's start (priority, sequence, yaw in degrees, weight): each arrived
/// and persisting (state 2) at its yaw and weight. A move's layer leaves the store only at the move's end step, so a persisting
/// move from an earlier round still counts. The case names no owner, so a priority-3 layer is taken as the face move (replaced
/// at the next turn) and a priority-4 layer as the step move; other layers stay until cancelled. BlendOut: seeded_blend_out.
pub fn seed_rotation(a: &crate::asc::ActorN, now: f64, layers: &[(u8, u64, f64, f64)]) {
    let mut top = 0u64;
    {
        let mut l = a.rot_layers.borrow_mut();
        for &(prio, seq, yaw, wt) in layers {
            let (y, q) = (yaw.to_radians(), crate::rotation::quaternion([0.0, yaw, 0.0]));
            l.push(RotLayer { id: seq, prio, seq, mode: RotMode::Teleport, from: y, from_q: q, to: y, turn: 0.0, start: now, end: now, blend_in: 0.0, blend_out: seeded_blend_out(prio, yaw), persist: true, state: 2, out: y, out_q: q, w: wt, part: None, track: None, point: None });
            top = top.max(seq);
            match prio {
                3 => a.face_move.set(seq),
                4 => a.step_move.set(seq),
                _ => {}
            }
        }
        l.sort_by_key(|x| (x.prio, x.seq));
    }
    a.rot_seq.set(a.rot_seq.get().max(top));
    if !layers.is_empty() {
        eval_rotation(a, now);
    }
}
/// A running move's own step writes its rotation (a roaming move's: the facing the velocity's way): the layer's way set, no new
/// request. False when the layer is gone.
pub fn steer_rotation(a: &crate::asc::ActorN, now: f64, id: u64, to: f64, pitch: f64) -> bool {
    let found = {
        let mut l = a.rot_layers.borrow_mut();
        match l.iter_mut().find(|x| x.id == id && x.state < 3) {
            Some(x) => {
                x.to = to;
                x.write(crate::rotation::of(to, pitch));
                true
            }
            None => false,
        }
    };
    if found {
        eval_rotation(a, now);
    }
    found
}

/// Cancels a move: a live layer (state < 4) goes to Complete with its end now (one already there: nothing); `immediate`: gone
/// at once. The unit's rotation is evaluated at once.
pub fn cancel_rotation(a: &crate::asc::ActorN, now: f64, id: u64, immediate: bool) {
    {
        let mut l = a.rot_layers.borrow_mut();
        if let Some(x) = l.iter_mut().find(|x| x.id == id && x.state < 4) {
            if immediate {
                x.state = 4;
            } else if x.state < 3 {
                x.state = 3;
                x.end = now;
            }
        }
        l.retain(|x| x.state < 4);
    }
    eval_rotation(a, now);
}

/// SetLocation's own way with the turns of the moves before it: the main handle's move (the step, arrived or not) is cancelled,
/// and every move of its priority, 4, that is blending out by then goes at once, its layer with it: what lies below shows
/// whole. A Jax who dies a frame after his step's end shows his way to his target at once from under the step's.
pub fn retire_steps(a: &crate::asc::ActorN, now: f64) {
    let id = a.step_move.replace(0);
    {
        let mut l = a.rot_layers.borrow_mut();
        if let Some(x) = l.iter_mut().find(|x| x.id == id && x.state < 3) {
            x.state = 3;
            x.end = now;
        }
        l.retain(|x| !(x.prio == 4 && x.state == 3 && x.blend_out > 0.0));
    }
    eval_rotation(a, now);
}

/// The component's update and evaluate. Each layer's state step: Moving (the mode's update; arrived -> BlendOut), BlendOut (not
/// persisting -> Complete, its end as it is; else it keeps the rotation written last), Complete (gone when its weight is down
/// to 0). Then the rotation: the first layer's whole, each later one slerped in by its weight. No layer: the unit keeps its
/// way.
pub fn eval_rotation(a: &crate::asc::ActorN, now: f64) {
    // no script function stands for this: noted as used here
    crate::vm::note_live("code", "TFTMovementSubsystem instance update");
    let mut l = a.rot_layers.borrow_mut();
    // one layer at rest, the lowest one (turn_layer: every unit of a match has it): it is the unit's yaw
    if let [x] = l.as_slice() {
        if x.id == a.turn_handle.get() && x.state == 2 {
            a.rot_live.set(true);
            root_turn(a, x.out_q); // (folded with itself and normalised it stays within the write's step of that)
            return;
        }
    }
    let here = a.pos.get();
    for x in l.iter_mut() {
        if x.state == 1 {
            let arrived = match x.mode {
                RotMode::Step => {
                    // at the move's own time, which stands still from its end on: a step shorter than its turn stops turning
                    // as it arrives, not at that frame's end
                    let f = if x.turn > 0.0 { (now.min(x.end) - x.start) / x.turn as f32 as f64 } else { 1.0 };
                    x.turn_toward(f);
                    x.t(now) >= 0.99999999
                }
                RotMode::Face { ease } => {
                    // the move follows its target actor and arrives when that actor is none, destroyed or pooled
                    // (natives_more::pooled)
                    let there = x.track.as_ref().and_then(|t| t.upgrade()).and_then(|t| crate::asc::actor_ext(&t).and_then(|e| e.actor().filter(|ta| !ta.destroyed.get()).map(|ta| ta.pos.get())));
                    // a place or slot target actor (FacePoint) is a target actor too: followed, never arrived
                    let there = match &x.point {
                        Some(p @ FacePoint::Beside(..)) => p.at(),
                        p => there.or_else(|| p.as_ref().and_then(|p| p.at())),
                    };
                    // a way of 1e-4 or less on every axis (Z ignored) writes nothing to the move's rotation, which is the goal
                    // then; a new move's rotation is the identity, so a turn toward a unit standing on the turner's own spot
                    // is yaw 0 at once
                    let mut wrote = true;
                    if let Some(p) = there {
                        let d = (p.0 - here.0, p.1 - here.1);
                        if d.0.abs() > 1e-4 || d.1.abs() > 1e-4 {
                            x.to = crate::bionic::atan2(d.1, d.0);
                        } else {
                            x.to = x.out;
                            wrote = false;
                        }
                    }
                    if wrote {
                        // the time fraction, clamped to 0..1; when the two times are within 1e-8, 1 once now has reached the
                        // end, else 0: a facing part whose BlendOut is its whole window (CD_Jhin19_ViolinFacing: 0.2 s,
                        // BlendOut 0.2) asks a move with no duration, which turns at once to the target
                        let dur = x.end - x.start;
                        let pct = if dur.abs() > 1e-8 { ((now - x.start) / dur).clamp(0.0, 1.0) } else if now < x.end { 0.0 } else { 1.0 };
                        if ease {
                            x.turn_toward(pct);
                        } else {
                            x.write(crate::rotation::of(x.to, 0.0));
                        }
                    }
                    there.is_none()
                }
                RotMode::StepNowhere { way: [dx, dy, dz] } => {
                    let t = x.t(now);
                    if [dx, dy, dz].iter().any(|v| (v * (1.0 - t)).abs() > 9.999999747378752e-5) {
                        x.write(crate::rotation::of(crate::bionic::atan2(dy, dx), crate::bionic::atan2(dz, (dx * dx + dy * dy).sqrt())));
                    }
                    t >= 0.99999999
                }
                RotMode::Teleport => {
                    x.write(crate::rotation::quaternion([0.0, x.to.to_degrees(), 0.0]));
                    x.persist
                }
                RotMode::Glide { .. } => false,
            };
            if arrived {
                x.state = 2;
            }
        }
        if x.state == 2 && !x.persist && x.mode != (RotMode::Glide { stays: true }) {
            x.state = 3;
        }
        // (a timeline's facing part that does not persist lets its move go by its timeline's time: chrono.rs
        // Player::facing_let_go)
    }
    // Complete with no blend-out: kept, at the weight written last, only while another live layer of a priority at
    // least its own (a newer one when equal) is still blending in; with a blend-out: gone when its weight is down to 0
    let snapshot: Vec<(u64, u8, u64, f64, f64, u8)> = l.iter().map(|x| (x.id, x.prio, x.seq, x.start, x.blend_in, x.state)).collect();
    for x in l.iter_mut() {
        if x.state != 3 {
            // (an arrived move's turn that does not persist keeps the weight of its arrival: set_glide_rotation)
            if x.state != 2 || x.persist {
                x.w = x.weight(now);
            }
            continue;
        }
        if x.blend_out <= 0.0 {
            let shielded = snapshot.iter().any(|(id, p, s, st, bi, state)| *id != x.id && *state < 4 && (*p > x.prio || (*p == x.prio && *s > x.seq)) && now < st + bi);
            if !shielded {
                x.state = 4;
            }
        } else {
            x.w = x.weight(now);
            if x.w <= 0.0 {
                x.state = 4;
            }
        }
    }
    let had = !l.is_empty() || a.rot_live.get();
    l.retain(|x| x.state < 4);
    if l.is_empty() {
        // the root's own rotation is kept only when both the location store and the rotation store are empty; with a live
        // location layer the rotation is built from the rotation store, which starts from the identity: an empty store gives
        // yaw 0. (A dead unit whose place persists turns to yaw 0 when CD_Death's facing part ends.)
        // The location store: ActorN::loc_live (set by a step's, a teleport's or a persisting timeline move).
        // The identity is written by the frame's evaluate (turn_units, the ActorTransforms pass: frame_rotation_identity), not
        // by an evaluate inside a request or a cancel: a request later in the same frame fills the store again (the Ghoul's
        // spawn-ceremony facing ends as its first face turn is asked, which starts from the old facing)
        if had {
            a.rot_live.set(true);
        }
        rot_trace(a, now, "empty: the way kept (until the frame's evaluate)", &l);
        return;
    }
    a.rot_live.set(true);
    // from the first layer on, the first over itself
    root_turn(a, l.iter().fold(l[0].out_q, |q, x| crate::rotation::normalised(crate::rotation::slerp(x.w, q, x.out_q))));
    rot_trace(a, now, "blend", &l);
}

/// A request or a cancel of any move of the unit updates all of them, its turns too, where the root still stands (the update
/// first, then the evaluate that moves the root). To be called before a move's place is written. True Damage Akali's last
/// strike, let go, puts her on her own hex for the moment, and her next timeline teleports her onto her target: her turn toward
/// him is worked out from the hex in that request, as on his spot there is no way to turn along any more.
pub fn turns_in_call(w: &World, u: &ObjRef) {
    if let Some(e) = crate::asc::actor_ext(u) {
        if let Some(a) = e.actor() {
            eval_rotation(a, w.now.get());
        }
    }
}

/// The frame's evaluate of an emptied rotation store (see eval_rotation): the identity, yaw 0. A timeline part's cancelled move
/// evaluates so in the cancel's call: a ghoul's leap let go as its timeline ends has yaw 0 and tilts its capsule in the
/// timelines' pass of that very frame. (Projectiles keep their root's own rotation.)
pub(crate) fn frame_rotation_identity(a: &crate::asc::ActorN, now: f64) {
    if a.rot_layers.borrow().is_empty() && a.rot_live.get() {
        a.rot_live.set(false);
        root_turn(a, crate::capsule::FLAT);
        rot_trace(a, now, "empty: identity (the frame's evaluate)", &[]);
    }
}
/// FC_ROT=TEXT (a diagnostic): each rotation evaluate of a unit whose key holds TEXT, its layers and result (stderr); each
/// quaternion (Z and W) with all its digits, for a pick at a right angle hangs on the last ones
fn rot_trace(a: &crate::asc::ActorN, now: f64, what: &str, l: &[RotLayer]) {
    static ROT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(k) = ROT.get_or_init(|| std::env::var("FC_ROT").ok()).as_ref() else { return };
    if !a.key.as_str().contains(k.as_str()) {
        return;
    }
    let f = a.forward.get();
    let d = |r: f64| r.to_degrees();
    let ls: Vec<String> = l.iter().map(|x| format!("p{} s{} {:?} {:.1}->{:.1} out {:.1} w {} from {:e} {:e} q {:e} {:e}", x.prio, x.state, x.mode, d(x.from), d(x.to), d(x.out), x.w, x.from_q[2], x.from_q[3], x.out_q[2], x.out_q[3])).collect();
    let root = a.root_turn();
    eprintln!("ROT {:.6} {} {} yaw {:.1} at {:e} q {:e} {:e} [{}]", now, a.key.as_str(), what, d(f.1.atan2(f.0)), root.at[1], root.q[2], root.q[3], ls.join("; "));
}

/// Two yaws in degrees are no more than `step` degrees apart.
pub(crate) fn same_turn(a: f64, b: f64, step: f64) -> bool {
    wrap_angle((a - b).to_radians()).to_degrees().abs() <= step
}

/// Two yaws are the same way.
pub fn same_yaw(a: f64, b: f64) -> bool {
    wrap_angle(a - b).abs() < 1e-9
}

/// A move's own update set its times (a speed-based one's end follows its target): its turn's weight is taken from the same
/// StartTime and EndTime.
pub fn glide_span(a: &crate::asc::ActorN, id: u64, start: f64, end: f64) {
    if let Some(x) = a.rot_layers.borrow_mut().iter_mut().find(|x| x.id == id && x.state == 1) {
        x.start = start;
        x.end = end;
    }
}

/// A move's own update wrote its rotation (RotMode::Glide), a yaw, and the whole of it when it is tilted: the layer's output,
/// and its arrival. The unit's rotation is evaluated at once. The moving step writes the weight, 1 while its time (a float) is
/// below 1, else 0 where the rotation does not persist; the arrived step no longer writes it then. So a glide that arrives at
/// its end leaves the turn to the layers below it, and a teleport that keeps its place, which arrives in its first update,
/// holds the unit at its own rotation until it is cancelled: Aurora faces 0 in every one of her blinks.
/// `way`: none, the update wrote no rotation.
pub fn set_glide_rotation(a: &crate::asc::ActorN, now: f64, id: u64, way: Option<crate::capsule::Quat>, arrived: bool) {
    {
        let mut l = a.rot_layers.borrow_mut();
        let Some(x) = l.iter_mut().find(|x| x.id == id && x.state < 4) else { return };
        if let Some(q) = way {
            x.write(q);
            x.to = x.out;
        }
        if arrived && x.state == 1 {
            x.w = if (x.t(now) as f32) < 1.0 || x.persist { x.weight(now) } else { 0.0 };
            x.state = 2;
        }
    }
    eval_rotation(a, now);
}
