//! The army's events as tasks: a unit added to or taken off the board or the army, a champion starred up, a trait's
//! count changed, an actor's data pushed, items combined, equipped or taken off. Registered after shop_events
//! (natives.rs), so these are the engine's answers.
//!
//! A native delegate's listeners hear it in reverse order of binding, and one unbound while it is being sent does not
//! hear it. (A SCRIPT multicast goes the other way: broadcast_script.) An unbind compacts the list by moving its last
//! entry into the gap.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::asc::*;
use crate::n;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::value::*;
use crate::world::World;

thread_local! {
    /// each task fire counted, by "class.delegate"
    pub static FIRED: RefCell<crate::fx::IndexMap<String, i64>> = RefCell::new(Default::default());
}

// the delegates of the world's subsystems the tasks bind to
pub const ADDED_TO_ARMY: &str = "Army.Added";
pub const REMOVED_FROM_ARMY: &str = "Army.Removed";
pub const BOARD_CHANGED: &str = "Army.BoardChanged";
pub const PRE_STAR_UP: &str = "Champion.PreStarUp";
pub const STAR_UP: &str = "Champion.StarUp";
/// a trait's level changed (army, trait data, old level, new level): a SCRIPT multicast (broadcast_script)
pub const TRAIT_LEVEL: &str = "Trait.LevelChanged";
pub const TRAIT_COUNT: &str = "Trait.CountChanged";
/// a player clicked a trait's button (its trait actor); native: broadcast
pub const TRAIT_BUTTON: &str = "Trait.ButtonClicked";
pub const DATA_PUSHED: &str = "Actor.DataPushed";
pub const ITEM_COMBINED: &str = "Item.Combined";
pub const ITEM_EQUIPPED: &str = "Item.Equipped";
pub const ITEM_UNEQUIPPED: &str = "Item.Unequipped";
/// an army actor's location changed (army, actor, from, to), sent by the add-or-move and SwapActors
pub const LOCATION_CHANGED: &str = "Army.LocationChanged";
/// an actor set in a slot of a grid (grid, actor): sent by the grid's set-slot and swap after the slot's own occupied
/// delegate (natives_board.rs notify_slot_change)
pub const GRID_DROPPED: &str = "Grid.ActorDropped";
/// content a grant gave an army (army, granted actor, source, instigator)
pub const CONTENT_GRANTED: &str = "Army.ContentGranted";
pub const UNIT_EVENTS: [&str; 10] = [ADDED_TO_ARMY, REMOVED_FROM_ARMY, BOARD_CHANGED, PRE_STAR_UP, STAR_UP, TRAIT_LEVEL, TRAIT_COUNT, LOCATION_CHANGED, CONTENT_GRANTED, GRID_DROPPED];

const LISTEN_ON_OWNING_ARMY: i64 = 0;
const LISTEN_ON_ACTOR: i64 = 1;

// ---------------------------------------------------------------- the delegates
pub type Handler = Rc<dyn Fn(&World, &[Value])>;

#[derive(Default)]
pub struct Delegates {
    seq: Cell<u64>,
    /// each delegate's invocation list: (handle, the handler; None once unbound and not yet compacted)
    bound: RefCell<HashMap<&'static str, Vec<(u64, Option<Handler>)>>>,
    /// broadcasts running per delegate (Unreal's InvocationListLockCount)
    locked: RefCell<HashMap<&'static str, u32>>,
}

/// Unreal's CompactInvocationList: unbound entries go, each replaced by the list's LAST entry (RemoveAtSwap), so an
/// unbind reorders the list; not while the list is being broadcast.
pub fn compact<T>(l: &mut Vec<T>, dead: impl Fn(&T) -> bool) {
    let mut i = 0;
    while i < l.len() {
        if dead(&l[i]) {
            l.swap_remove(i);
        } else {
            i += 1;
        }
    }
}

fn delegates(w: &World) -> Rc<Delegates> {
    w.part::<Delegates>("army delegates")
}

/// Bind a handler to a delegate; the handle to unbind it with.
pub fn listen(w: &World, name: &'static str, f: Handler) -> u64 {
    let d = delegates(w);
    d.seq.set(d.seq.get() + 1);
    let h = d.seq.get();
    d.bound.borrow_mut().entry(name).or_default().push((h, Some(f)));
    h
}

pub fn unlisten(w: &World, name: &'static str, handle: u64) {
    let d = delegates(w);
    let locked = d.locked.borrow().get(name).copied().unwrap_or(0) > 0;
    let mut bound = d.bound.borrow_mut();
    if let Some(l) = bound.get_mut(name) {
        for b in l.iter_mut().filter(|b| b.0 == handle) {
            b.1 = None;
        }
        if !locked {
            compact(l, |b| b.1.is_none());
        }
    }
}

/// Send a delegate: the last bound first; how many heard it.
pub fn broadcast(w: &World, name: &'static str, args: &[Value]) -> usize {
    let d = delegates(w);
    // the list from its last entry to its first (those bound during the broadcast are past the start and not called),
    // an entry unbound meanwhile skipped; the list compacted after
    let len = match d.bound.borrow().get(name) {
        Some(l) if !l.is_empty() => l.len(),
        _ => return 0,
    };
    *d.locked.borrow_mut().entry(name).or_default() += 1;
    let mut n = 0;
    for i in (0..len).rev() {
        let f = d.bound.borrow().get(name).and_then(|l| l.get(i).and_then(|b| b.1.clone()));
        if let Some(f) = f {
            f(w, args);
            n += 1;
        }
    }
    let left = {
        let mut lk = d.locked.borrow_mut();
        let c = lk.entry(name).or_default();
        *c -= 1;
        *c
    };
    if left == 0 {
        if let Some(l) = d.bound.borrow_mut().get_mut(name) {
            compact(l, |b| b.1.is_none());
        }
    }
    n
}

/// Send a SCRIPT multicast (TMulticastScriptDelegate): over a copy of its list, the FIRST bound first; a listener taken
/// off meanwhile is still called (its task then passes nothing on: ArmyTask::send); how many heard it. The item
/// subsystem's equipped and unequipped events and the trait subsystem's level event are such; removing one puts the
/// last binding into its place, as compact does.
pub fn broadcast_script(w: &World, name: &'static str, args: &[Value]) -> usize {
    let list: Vec<Handler> = delegates(w).bound.borrow().get(name).map(|l| l.iter().filter_map(|b| b.1.clone()).collect()).unwrap_or_default();
    for f in &list {
        f(w, args);
    }
    list.len()
}

/// Something is bound to one of the delegates named (to any of them with none named).
pub fn listening(w: &World, names: &[&str]) -> bool {
    let d = delegates(w);
    let b = d.bound.borrow();
    b.iter().any(|(k, v)| v.iter().any(|x| x.1.is_some()) && (names.is_empty() || names.contains(k)))
}

/// Something is bound to the one delegate named (cheap: the hot paths ask it).
pub fn listening_to(w: &World, name: &str) -> bool {
    delegates(w).bound.borrow().get(name).is_some_and(|v| v.iter().any(|x| x.1.is_some()))
}

/// Who hangs on the list of an actor's game life's end (not its death in a fight), in the order bound: the tasks that watch
/// it (TFTCancellableAbilityTask: they cancel themselves there: ended, unbound), its army with its entry, the target
/// effects' registrations it owns or is the source of (the first one told takes them all away, so the one bound last
/// counts).
enum Bound {
    Task(Weak<dyn Task>),
    Army,
    Effects,
}

#[derive(Default)]
struct Watches(RefCell<crate::fx::HashMap<usize, Vec<Bound>>>);

fn bind(w: &World, who: &ObjRef, b: Bound) {
    w.part::<Watches>("watched actors").0.borrow_mut().entry(Rc::as_ptr(who) as usize).or_default().push(b);
}

/// An actor is made: nobody hangs on its end yet.
pub fn born(w: &World, who: &ObjRef) {
    w.part::<Watches>("watched actors").0.borrow_mut().remove(&(Rc::as_ptr(who) as usize));
}

/// Its army has an entry of it, or is about to (the entry comes right after the spawn): bound once, until it leaves.
pub fn army_binds(w: &World, who: &ObjRef) {
    let part = w.part::<Watches>("watched actors");
    let mut map = part.0.borrow_mut();
    let list = map.entry(Rc::as_ptr(who) as usize).or_default();
    if !list.iter().any(|b| matches!(b, Bound::Army)) {
        list.push(Bound::Army);
    }
}

/// The entry is gone.
pub fn army_unbinds(w: &World, who: &ObjRef) {
    if let Some(l) = w.part::<Watches>("watched actors").0.borrow_mut().get_mut(&(Rc::as_ptr(who) as usize)) {
        l.retain(|b| !matches!(b, Bound::Army));
    }
}

/// A target effect's registration has the actor for its owner or its source.
pub fn effects_bind(w: &World, who: &ObjRef) {
    let part = w.part::<Watches>("watched actors");
    let mut map = part.0.borrow_mut();
    let list = map.entry(Rc::as_ptr(who) as usize).or_default();
    list.retain(|b| !matches!(b, Bound::Effects));
    list.push(Bound::Effects);
}

/// The base's Activate of a task that watches an actor, before the task's own: it is bound to the actor's end. False: the
/// actor is gone already, and the task was cancelled at once, nothing bound, no event.
pub fn watch_or_cancel(w: &World, who: &Value, task: &Rc<dyn Task>) -> bool {
    match who.as_obj().filter(|_| valid(who)) {
        Some(o) => {
            bind(w, o, Bound::Task(Rc::downgrade(task)));
            true
        }
        None => {
            crate::asc::task_end(w, &**task);
            false
        }
    }
}

/// The task has ended: it watches nobody.
pub fn unwatch(w: &World, task: *const ()) {
    for l in w.part::<Watches>("watched actors").0.borrow_mut().values_mut() {
        l.retain(|b| !matches!(b, Bound::Task(t) if same_task(t, task)));
    }
}

fn same_task(x: &Weak<dyn Task>, t: *const ()) -> bool {
    x.as_ptr() as *const () == t
}

/// An actor's game life ends: its list is told, the last bound first. `army`: its army's turn.
pub fn end_told(w: &World, who: &ObjRef, army: &dyn Fn()) {
    let part = w.part::<Watches>("watched actors");
    let key = Rc::as_ptr(who) as usize;
    let list = part.0.borrow_mut().remove(&key).unwrap_or_default();
    let mut told = false;
    for b in list.iter().rev() {
        match b {
            Bound::Task(t) => {
                if let Some(t) = t.upgrade() {
                    crate::asc::task_end(w, &*t);
                }
            }
            Bound::Army => {
                army();
                told = true;
            }
            Bound::Effects => crate::target_effects::actor_gone(w, who),
        }
    }
    if !told {
        army();
    }
    part.0.borrow_mut().remove(&key);
}

/// The same for an actor of no army.
pub fn watched_gone(w: &World, who: &ObjRef) {
    end_told(w, who, &|| ());
}

// ---------------------------------------------------------------- helpers
pub fn valid(x: &Value) -> bool {
    match x {
        Value::Obj(o) => actor_ext(o).map_or(false, |e| !e.actor().unwrap().destroyed.get()),
        _ => false,
    }
}

/// GetActorArmy, a valid army or None.
fn army_of(w: &World, x: &Value) -> Value {
    let Value::Obj(o) = x else { return Value::None };
    if !is_actor(o) {
        return Value::None;
    }
    match crate::natives_board::army_of(w, o) {
        Some(a) if valid(&Value::Obj(a.clone())) => Value::Obj(a),
        _ => Value::None,
    }
}

fn is_ability(x: &Value) -> bool {
    x.as_obj().and_then(ability_of).is_some()
}

/// An actor's data.
pub fn actor_data(x: &Value) -> Value {
    match x {
        Value::Obj(o) => match actor_ext(o) {
            Some(e) => e.actor().unwrap().data.borrow().clone().map(|d| Value::Obj(crate::data_modifiers::asset(&d))).unwrap_or(Value::None),
            None => Value::None,
        },
        _ => Value::None,
    }
}

fn int_of(v: &Value) -> i64 {
    if v.truthy() {
        v.i()
    } else {
        0
    }
}

fn name_of(v: &Value) -> Option<Name> {
    v.as_obj().map(|o| o.name)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Board,
    Army,
    StarUp,
    TraitCount,
    TraitActivation,
    TraitButton,
    DataPushed,
    Combine,
    ItemMoved,
    Location,
    Dropped,
    Granted,
}

/// A task bound to some of the world's delegates while it lives.
pub struct ArmyTask {
    base: TaskBase,
    kind: Kind,
    actor: Value,
    army: Value,
    mode: i64,
    once: bool,
    trait_: Value,
    handles: RefCell<Vec<(&'static str, u64)>>,
}
crate::task_obj!(ArmyTask, "ArmyTask");

impl ArmyTask {
    /// The actor whose end cancels the task: the army, or the asked actor in the mode on one actor.
    fn watched(&self) -> Option<&Value> {
        match self.kind {
            Kind::ItemMoved | Kind::Combine => Some(&self.army),
            Kind::Board => Some(if self.mode == LISTEN_ON_ACTOR { &self.actor } else { &self.army }),
            _ => None,
        }
    }

    /// A handler passes an event on (only while the task has not ended).
    fn send(&self, w: &World, out: &str, args: &[Value]) {
        if !self.base.ended.get() {
            let cls = self.base.obj().cls;
            FIRED.with(|f| *f.borrow_mut().entry(format!("{}.{}", cls, out)).or_insert(0) += 1);
            self.base.fire(w, Name::new(out), args);
        }
    }

    fn bindings(&self) -> Vec<&'static str> {
        match self.kind {
            Kind::Board => vec![BOARD_CHANGED],
            Kind::Army => vec![ADDED_TO_ARMY, REMOVED_FROM_ARMY],
            Kind::StarUp => vec![PRE_STAR_UP, STAR_UP],
            Kind::TraitCount => vec![TRAIT_COUNT],
            Kind::TraitActivation => vec![TRAIT_LEVEL],
            Kind::TraitButton => vec![TRAIT_BUTTON],
            Kind::DataPushed => vec![DATA_PUSHED],
            Kind::Combine => vec![ITEM_COMBINED],
            Kind::ItemMoved => vec![ITEM_EQUIPPED, ITEM_UNEQUIPPED],
            Kind::Location => vec![LOCATION_CHANGED],
            Kind::Dropped => vec![GRID_DROPPED],
            Kind::Granted => vec![CONTENT_GRANTED],
        }
    }

    fn heard(&self, w: &World, delegate: &'static str, a: &[Value]) {
        match self.kind {
            Kind::Granted => {
                // no OptionalArmy, or the event's army -> OnContentGrantedToArmy(Army, GrantedActor, Source, Instigator),
                // when the task may broadcast
                if self.army.is_none() || is(&self.army, &arg(a, 0)) {
                    self.send(w, "OnContentGrantedToArmy", &[arg(a, 0), arg(a, 1), arg(a, 2), arg(a, 3)]);
                }
            }
            Kind::Dropped => {
                // the task's grid is the one sending; OnActorDropped(Actor) when the task may broadcast (the engine makes an
                // army's board anew at each change of it, the game keeps one: a drop by the task's army onto a board grid
                // counts as its deployed grid's)
                let unit_army = arg(a, 1).as_obj().and_then(|u| crate::natives_board::army_of(w, u)).map(Value::Obj).unwrap_or(Value::None);
                if is(&self.actor, &arg(a, 0)) || (!self.army.is_none() && is(&self.army, &unit_army)) {
                    self.send(w, "OnActorDropped", &[arg(a, 1)]);
                }
            }
            Kind::Location => {
                // Dropdown 0: the task's army is the event's, 1: its actor
                let hit = if self.mode == LISTEN_ON_ACTOR { is(&self.actor, &arg(a, 1)) } else { is(&self.army, &arg(a, 0)) };
                if hit {
                    self.send(w, "OnLocationChanged", &[arg(a, 0), arg(a, 1), arg(a, 2), arg(a, 3)]);
                }
            }
            Kind::Board => {
                let army = arg(a, 0);
                for (actor, out) in [(arg(a, 1), "OnAddedToBoard"), (arg(a, 3), "OnRemovedFromBoard")] {
                    if actor.is_none() {
                        continue;
                    }
                    if is(&self.army, &army) && self.mode == LISTEN_ON_OWNING_ARMY {
                        self.send(w, out, &[actor.clone()]);
                    }
                    if is(&self.actor, &actor) && self.mode == LISTEN_ON_ACTOR {
                        self.send(w, out, &[actor.clone()]);
                    }
                }
            }
            Kind::Army => {
                let out = if delegate == ADDED_TO_ARMY { "OnActorAddedToArmy" } else { "OnActorRemovedFromArmy" };
                let (army, actor) = (arg(a, 0), arg(a, 1));
                if is(&self.army, &army) && self.mode == LISTEN_ON_OWNING_ARMY {
                    self.send(w, out, &[army.clone(), actor.clone()]);
                }
                if is(&self.actor, &actor) && self.mode == LISTEN_ON_ACTOR {
                    self.send(w, out, &[army.clone(), actor.clone()]);
                }
            }
            Kind::StarUp => {
                let (army, stays) = (arg(a, 0), arg(a, 1));
                let (out, used) = if delegate == PRE_STAR_UP {
                    ("OnChampionPreStarUp", Value::new_list(arg(a, 2).items()))
                } else {
                    ("OnChampionStarUp", Value::new_list(Vec::new()))
                };
                if (is(&self.army, &army) && self.mode == LISTEN_ON_OWNING_ARMY) || (is(&self.actor, &stays) && self.mode == LISTEN_ON_ACTOR) {
                    self.send(w, out, &[army, stays, used]);
                }
            }
            Kind::TraitCount => {
                let change = arg(a, 0);
                if !self.army.is_none() && !is(&change.get(n!("Army")), &self.army) {
                    return;
                }
                if !self.trait_.is_none() && name_of(&change.get(n!("TraitData"))) != name_of(&self.trait_) {
                    return;
                }
                let copy = st(&[
                    ("Army", change.get(n!("Army"))),
                    ("TraitData", change.get(n!("TraitData"))),
                    ("OldCount", change.get(n!("OldCount"))),
                    ("NewCount", change.get(n!("NewCount"))),
                    ("OldLevel", change.get(n!("OldLevel"))),
                    ("NewLevel", change.get(n!("NewLevel"))),
                ]);
                self.send(w, "OnChange", &[copy]);
            }
            Kind::TraitActivation => {
                // only the task's army and trait; 0 -> above 0 OnActivate, above 0 -> 0 OnDeactivate, a change between two
                // levels above 0 nothing
                if !is(&self.army, &arg(a, 0)) || name_of(&arg(a, 1)) != name_of(&self.trait_) {
                    return;
                }
                match (arg(a, 2).i() > 0, arg(a, 3).i() > 0) {
                    (false, true) => self.send(w, "OnActivate", &[]),
                    (true, false) => self.send(w, "OnDeactivate", &[]),
                    _ => {}
                }
            }
            // every click is passed on, whatever army or trait it is of (the script tests them)
            Kind::TraitButton => self.send(w, "OnClicked", &[arg(a, 0)]),
            Kind::DataPushed => {
                let (actor, old) = (arg(a, 0), arg(a, 1));
                if !valid(&actor) || !valid(&self.army) {
                    return;
                }
                if self.mode == LISTEN_ON_OWNING_ARMY {
                    let Some(army) = self.army.as_obj() else { return };
                    let inside = crate::natives_board::army_entries(army).map_or(false, |l| l.iter().any(|(x, _, _)| is(&Value::Obj(x.clone()), &actor)));
                    if !inside {
                        return;
                    }
                } else if self.mode == LISTEN_ON_ACTOR && (!valid(&self.actor) || !is(&self.actor, &actor)) {
                    return;
                }
                let now = actor_data(&actor);
                self.send(w, "OnActorDataPushed", &[self.army.clone(), actor, old, now]);
            }
            Kind::Combine => {
                let (holder, made) = (arg(a, 0), arg(a, 1));
                if valid(&self.army) && is(&army_of(w, &made), &self.army) {
                    self.send(w, "OnItemCombined", &[holder, made]);
                }
            }
            Kind::ItemMoved => {
                // OnItemEquipped / OnItemUnequipped: the holder's owner and its army live and not pooled, that army the
                // task's, then the ability active (send: TaskBase::fire)
                let holder = arg(a, 0);
                let owner = holder.as_obj().and_then(|h| h.outer.borrow().clone()).map(Value::Obj).unwrap_or(Value::None);
                if valid(&owner) && valid(&self.army) && is(&army_of(w, &owner), &self.army) {
                    if delegate == ITEM_EQUIPPED {
                        self.send(w, "OnItemEquipped", &[holder, arg(a, 1), b(arg(a, 2).truthy())]);
                    } else {
                        self.send(w, "OnItemUnequipped", &[holder, arg(a, 1)]);
                    }
                }
            }
        }
    }
}

impl Task for ArmyTask {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        // the base's Activate first: the watched actor gone already: cancelled, nothing bound, no event
        if let Some(who) = self.watched() {
            let me: Rc<dyn Task> = self.clone();
            if !watch_or_cancel(w, who, &me) {
                return;
            }
        }
        match self.kind {
            Kind::TraitCount if !valid(&self.actor) => return,
            Kind::DataPushed if !valid(&self.actor) || (!valid(&self.army) && self.mode == LISTEN_ON_OWNING_ARMY) => {
                crate::asc::task_end(w, &*self);
                return;
            }
            _ => {}
        }
        let mut handles = Vec::new();
        for name in self.bindings() {
            let me = Rc::downgrade(&self);
            let f: Handler = Rc::new(move |w: &World, a: &[Value]| {
                if let Some(t) = me.upgrade() {
                    t.heard(w, name, a);
                }
            });
            handles.push((name, listen(w, name, f)));
        }
        *self.handles.borrow_mut() = handles;
        if self.kind == Kind::Board {
            // the board task's start: the actor's entry in its army's list, on the Board, told at once
            if let Some(army) = self.army.as_obj() {
                for (x, loc, _) in crate::natives_board::army_entries(army).unwrap_or_default() {
                    if is(&Value::Obj(x), &self.actor) {
                        if loc == crate::natives_board::BOARD && self.once && self.mode == LISTEN_ON_ACTOR {
                            self.send(w, "OnAddedToBoard", &[self.actor.clone()]);
                        }
                        break;
                    }
                }
            }
        }
    }
    fn cleanup(&self, w: &World) {
        if self.watched().is_some() {
            unwatch(w, self as *const ArmyTask as *const ());
        }
        let hs: Vec<(&'static str, u64)> = std::mem::take(&mut *self.handles.borrow_mut());
        for (name, h) in hs {
            unlisten(w, name, h);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn new(w: &World, kind: Kind, cls: &str, ability: &Value, actor: Value, army: Value, mode: i64, once: bool) -> (ObjRef, Rc<ArmyTask>) {
    new_task(w, Name::new(cls), ability, |base| ArmyTask { base, kind, actor, army, mode, once, trait_: Value::None, handles: RefCell::new(Vec::new()) })
}

/// A TFTTraitCountChange (the image's struct).
pub fn trait_count_change(army: &Value, trait_: &Value, old_count: i64, new_count: i64, old_level: i64, new_level: i64) -> Value {
    st(&[
        ("Army", army.clone()),
        ("TraitData", trait_.clone()),
        ("OldCount", int(old_count)),
        ("NewCount", int(new_count)),
        ("OldLevel", int(old_level)),
        ("NewLevel", int(new_level)),
    ])
}

pub fn register(w: &mut World) {
    // TFTAbilityTask_WaitForContentGrantedToArmy(OwningAbility, OptionalArmy)
    reg(w, &["TFTAbilityTask_WaitForContentGrantedToArmy::WaitForContentGrantedToArmy"], |w, _, a| {
        let ability = arg(a, 0);
        if !is_ability(&ability) {
            return Value::None;
        }
        let army = arg(a, 1).as_obj().filter(|o| valid(&Value::Obj((*o).clone()))).map(|o| Value::Obj(o.clone())).unwrap_or(Value::None);
        Value::Obj(new(w, Kind::Granted, "TFTAbilityTask_WaitForContentGrantedToArmy", &ability, Value::None, army, 0, false).0)
    });
    // TFTAbilityTask_WaitForActorDroppedOnGrid(OwningAbility, Grid): no task for an invalid grid
    reg(w, &["TFTAbilityTask_WaitForActorDroppedOnGrid::WaitForActorDroppedOnGrid"], |w, _, a| {
        let (ability, grid) = (arg(a, 0), arg(a, 1));
        // a grid (TFTGrid), not an actor
        let Some(g) = grid.as_obj().filter(|g| g.cls == n!("TFTGrid")).cloned() else { return Value::None };
        let army = g
            .ext::<crate::natives_board::GridN>()
            .and_then(|gn| gn.board.upgrade())
            .and_then(|b| crate::natives_board::army_of_board(w, &b))
            .or_else(|| g.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned()))
            // an army world's board names no army: the ability's own (the army's abilities start these tasks)
            .or_else(|| ability.as_obj().and_then(|ab| crate::natives_shop::army_from_obj(w, ab)))
            .map(Value::Obj)
            .unwrap_or(Value::None);
        Value::Obj(new(w, Kind::Dropped, "TFTAbilityTask_WaitForActorDroppedOnGrid", &ability, grid, army, 0, false).0)
    });
    // TFTAbilityTask_WaitForActorArmyLocationChanged(OwningAbility, Actor, Dropdown): OnLocationChanged(Army, Actor, From,
    // To) for the actor's army (Dropdown 0) or the actor (1). (The Sprykin's ride manager follows its rider so.)
    reg(w, &["TFTAbilityTask_WaitForActorArmyLocationChanged::WaitForActorArmyLocationChanged"], |w, _, a| {
        let (ability, actor) = (arg(a, 0), arg(a, 1));
        if !is_ability(&ability) || !valid(&actor) {
            return Value::None;
        }
        let army = army_of(w, &actor);
        Value::Obj(new(w, Kind::Location, "TFTAbilityTask_WaitForActorArmyLocationChanged", &ability, actor, army, int_of(&arg(a, 2)), false).0)
    });
    reg(w, &["TFTAbilityTask_WaitForActorAddRemoveFromBoard::WaitForArmyActorAddRemovedFromBoard"], |w, _, a| {
        let (ability, actor) = (arg(a, 0), arg(a, 1));
        if !is_ability(&ability) || !valid(&actor) {
            return Value::None;
        }
        let army = army_of(w, &actor);
        if army.is_none() {
            return Value::None;
        }
        Value::Obj(new(w, Kind::Board, "TFTAbilityTask_WaitForActorAddRemoveFromBoard", &ability, actor, army, int_of(&arg(a, 2)), arg(a, 3).truthy()).0)
    });
    reg(w, &["TFTAbilityTask_WaitForActorAddRemoveFromArmy::WaitForArmyActorAddRemovedFromArmy"], |w, _, a| {
        let (ability, actor) = (arg(a, 0), arg(a, 1));
        if !is_ability(&ability) || !valid(&actor) {
            return Value::None;
        }
        let army = army_of(w, &actor);
        if army.is_none() {
            return Value::None;
        }
        Value::Obj(new(w, Kind::Army, "TFTAbilityTask_WaitForActorAddRemoveFromArmy", &ability, actor, army, int_of(&arg(a, 2)), false).0)
    });
    reg(w, &["TFTAbilityTask_WaitForChampionStarUp::WaitForChampionStarUp"], |w, _, a| {
        let (ability, actor) = (arg(a, 0), arg(a, 1));
        if !valid(&actor) {
            return Value::None;
        }
        let army = army_of(w, &actor);
        Value::Obj(new(w, Kind::StarUp, "TFTAbilityTask_WaitForChampionStarUp", &ability, actor, army, int_of(&arg(a, 2)), false).0)
    });
    reg(w, &["TFTAbilityTask_WaitForTraitCountChange::WaitForTraitCountChange"], |w, _, a| {
        let ability = arg(a, 0);
        let Some(ab) = ability.as_obj().and_then(ability_of) else { return Value::None };
        let avatar = Value::Obj(ab.asc().owner());
        let army = match arg(a, 1) {
            Value::Obj(o) => Value::Obj(o),
            _ => Value::None,
        };
        // OptionalTrait filters only when it is a trait's data. The scripts give the trait's ACTOR, which is no asset, so
        // there is no filter: the task then tells every trait's change of the army, and the scripts look at
        // Change.TraitData or read the count anew (GA_KDA19_PrismaticQuestFieldMembers_C).
        let trait_ = match arg(a, 2) {
            Value::Obj(o) if !crate::asc::is_actor(&o) => Value::Obj(o),
            _ => Value::None,
        };
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForTraitCountChange"), &ability, |base| ArmyTask {
            base,
            kind: Kind::TraitCount,
            actor: avatar.clone(),
            army: army.clone(),
            mode: 0,
            once: false,
            trait_,
            handles: RefCell::new(Vec::new()),
        });
        o.set(n!("Actor"), avatar);
        o.set(n!("Army"), army);
        Value::Obj(o)
    });
    // WaitForTraitCountChangedForArmy(OwningAbility, Army): the count event of any trait of the given army
    reg(w, &["TFTAbilityTask_WaitForTraitCountChangedForArmy::WaitForTraitCountChangedForArmy"], |w, _, a| {
        let ability = arg(a, 0);
        let Some(ab) = ability.as_obj().and_then(ability_of) else { return Value::None };
        let avatar = Value::Obj(ab.asc().owner());
        let army = match arg(a, 1) {
            Value::Obj(o) if crate::natives_board::is_army(&o) => Value::Obj(o),
            _ => return Value::None,
        };
        Value::Obj(new(w, Kind::TraitCount, "TFTAbilityTask_WaitForTraitCountChangedForArmy", &ability, avatar, army, 0, false).0)
    });
    // WaitOnTraitActivation(OwningAbility, Trait): the army is the first one up the owner chain from the ability's avatar;
    // none: silent. Nothing is told at its start for a trait active already.
    reg(w, &["TFTAbilityTask_WaitForTraitActivation::WaitOnTraitActivation"], |w, _, a| {
        let ability = arg(a, 0);
        let Some(ab) = ability.as_obj().and_then(ability_of) else { return Value::None };
        let avatar = Value::Obj(ab.asc().owner());
        let (army, trait_) = (army_of(w, &avatar), arg(a, 1));
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForTraitActivation"), &ability, |base| ArmyTask {
            base,
            kind: Kind::TraitActivation,
            actor: avatar,
            army,
            mode: 0,
            once: false,
            trait_,
            handles: RefCell::new(Vec::new()),
        });
        Value::Obj(o)
    });
    // WaitForCustomTraitButtonClicked(OwningAbility)
    reg(w, &["TFTAbilityTask_WaitForCustomTraitButtonClicked::WaitForCustomTraitButtonClicked"], |w, _, a| {
        let ability = arg(a, 0);
        if !is_ability(&ability) {
            return Value::None;
        }
        Value::Obj(new(w, Kind::TraitButton, "TFTAbilityTask_WaitForCustomTraitButtonClicked", &ability, Value::None, Value::None, 0, false).0)
    });
    reg(w, &["TFTAbilityTask_WaitForActorDataPushedToArmyActor::WaitForActorDataPushedToArmyActor"], |w, _, a| {
        let (ability, actor) = (arg(a, 0), arg(a, 1));
        if !is_ability(&ability) || !valid(&actor) {
            return Value::None;
        }
        let army = army_of(w, &actor);
        if army.is_none() {
            return Value::None;
        }
        Value::Obj(new(w, Kind::DataPushed, "TFTAbilityTask_WaitForActorDataPushedToArmyActor", &ability, actor, army, int_of(&arg(a, 2)), false).0)
    });
    // (no task for a missing, dead or pooled army)
    reg(w, &["TFTAbilityTask_OnCombineItem::OnCombineItem"], |w, _, a| {
        let army = arg(a, 1);
        if !valid(&army) {
            return Value::None;
        }
        Value::Obj(new(w, Kind::Combine, "TFTAbilityTask_OnCombineItem", &arg(a, 0), Value::None, army, 0, false).0)
    });
    reg(w, &["TFTAbilityTask_OnItemMovedInArmy::WaitForItemMovedInArmy"], |w, _, a| {
        let army = match arg(a, 1) {
            Value::Obj(o) if crate::natives_board::is_army(&o) && valid(&Value::Obj(o.clone())) => Value::Obj(o),
            _ => return Value::None,
        };
        Value::Obj(new(w, Kind::ItemMoved, "TFTAbilityTask_OnItemMovedInArmy", &arg(a, 0), Value::None, army, 0, false).0)
    });
}
