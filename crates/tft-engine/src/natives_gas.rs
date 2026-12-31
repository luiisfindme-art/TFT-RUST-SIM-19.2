//! The ability system's functions the scripts call: Unreal's GameplayAbility / AbilitySystem library and tasks, and the game's
//! own TFTGameplayAbility on top.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::fx::IndexMap;

use crate::asc::{self, *};
use crate::n;
use crate::py::*;
use crate::tags::{self as T, TagEvent, TagKind};
use crate::value::*;
use crate::vm::Ctx;
use crate::world::{DeathListener, Ticker, World};

// ---------------------------------------------------------------- what a script holds in its variables
/// The game's target data (a handle the scripts pass around): who looks, and the actors / places found.
pub struct TargetData {
    pub source: Value,
    pub actors: RefCell<Vec<Value>>,
    pub locations: RefCell<Vec<Value>>,
}
crate::ext_obj!(TargetData, "target data");

impl TargetData {
    pub fn new(source: Value, actors: Vec<Value>, locations: Vec<Value>) -> Value {
        Value::Ext(Rc::new(TargetData { source, actors: RefCell::new(actors), locations: RefCell::new(locations) }))
    }
}

pub fn target_data(v: &Value) -> Option<Rc<TargetData>> {
    v.as_ext().and_then(ext_as::<TargetData>)
}

/// ExtObj for a task kind: it is a task.
#[macro_export]
macro_rules! task_obj {
    ($t:ty, $n:expr) => {
        impl $crate::value::ExtObj for $t {
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
            fn into_any(self: std::rc::Rc<Self>) -> std::rc::Rc<dyn std::any::Any> {
                self
            }
            fn type_name(&self) -> &'static str {
                $n
            }
            fn as_task(self: std::rc::Rc<Self>) -> Option<std::rc::Rc<dyn $crate::asc::Task>> {
                Some(self)
            }
        }
    };
}

/// A new task object of a class for an ability: named with a fresh handle, its Ability field set. It joins its ability's list
/// when its start has returned (start_task).
pub fn new_task<T: Task + ExtObj + 'static>(w: &World, cls: Name, ability: &Value, make: impl FnOnce(TaskBase) -> T) -> (ObjRef, Rc<T>) {
    crate::vm::note_live("ability task", cls.as_str());
    let oname = Name::new(&format!("{}_{}", cls, w.handle()));
    let ab = ability.as_obj().cloned();
    let obj = w.make_obj(cls, oname, w.image.class_defaults(cls), ab.clone());
    obj.set(n!("Ability"), ability.clone());
    let base = TaskBase {
        me: Rc::downgrade(&obj),
        ability: ab.clone(),
        ticking: Cell::new(false),
        ended: Cell::new(false),
        ready: Cell::new(false),
        late: Cell::new(false),
        born: Cell::new(0),
        persist: Cell::new(false),
    };
    let t = Rc::new(make(base));
    obj.set_ext(t.clone());
    (obj, t)
}

/// GameplayTask::ReadyForActivation: the task's start runs first; only when it has not ended by then does it go to the end of
/// its ability's list. So a task its own start makes the script start stands before it, and a task whose start ends the ability
/// is not ended with it: it joins the ended ability's list. One never made ready is in no list.
pub fn start_task(w: &World, t: &Rc<dyn Task>) {
    let base = t.base();
    if base.ready.get() || base.ended.get() {
        return;
    }
    base.ready.set(true);
    t.clone().activate(w);
    if !base.ended.get() {
        if let Some(a) = base.ability.as_ref().and_then(ability_of) {
            a.tasks.borrow_mut().push(base.obj());
        }
    }
}

pub fn task_of(v: &Value) -> Option<Rc<dyn Task>> {
    v.as_obj().and_then(|o| o.ext_ref()).and_then(|e| e.as_task())
}

/// A ticking task as the world's ticker.
pub struct TaskTicker(pub Rc<dyn Task>);
impl Ticker for TaskTicker {
    fn ticking(&self) -> bool {
        self.0.base().ticking.get()
    }
    fn late(&self) -> bool {
        self.0.base().late.get()
    }
    fn born(&self) -> i64 {
        self.0.base().born.get()
    }
    fn tick(&self, w: &World, dt: f64) {
        self.0.tick_task(w, dt)
    }
    fn label(&self) -> String {
        format!("Task:{}", self.0.base().obj().cls.as_str())
    }
    fn mover(&self) -> Option<Name> {
        self.0.mover()
    }
}

/// A task that ticks: it goes to the end of its ability system's list of ticking tasks, and the first one switches the system's
/// tick on (World::tick_switch_on). A move of a unit (Task::mover: a step, a roam) is updated in the movement handler's walk
/// instead: a ticker of the world.
pub fn add_task_ticker(w: &World, t: Rc<dyn Task>, late: bool) {
    let b = t.base();
    b.ticking.set(true);
    if late {
        b.late.set(true);
        b.born.set(w.frame.get());
    } else if t.mover().is_none() {
        if let Some(asc) = b.ability_asc() {
            let first = asc.ticking.borrow().is_empty();
            let wait = t.combat_time().filter(|x| *x > 0.0).zip(b.ability.as_ref().map(|a| a.cls));
            asc.ticking.borrow_mut().push(t.clone());
            if first {
                w.tick_switch_on(&asc);
            }
            if let Some((at, ability)) = wait {
                w.wait_told(asc.owner_key(), at as f64, ability);
            }
            return;
        }
    }
    w.add_ticker(Rc::new(TaskTicker(t)));
}

/// The component's tick: its ticking tasks in order, walked in a copy: one ended earlier in the walk does not tick, one added
/// in it waits for the next frame.
pub fn tick_tasks(w: &World, asc: &Rc<AscN>, dt: f64) {
    let list: Vec<Rc<dyn Task>> = asc.ticking.borrow().clone();
    for t in list {
        if t.base().ticking.get() && !t.base().ended.get() {
            t.tick_task(w, dt);
        }
    }
}

/// The Ability the native is called on.
pub fn ability_c(c: &Ctx) -> Option<(ObjRef, Rc<AbilityN>)> {
    let o = c.obj.as_ref()?;
    ability_of(o).map(|a| (o.clone(), a))
}

/// asc_of for a script's value: an ability system, an actor's, an ability's.
pub fn asc_v(v: &Value) -> Option<Rc<AscN>> {
    let o = v.as_obj()?;
    if let Some(a) = asc::asc_of(o) {
        return Some(a);
    }
    ability_of(o).map(|a| a.asc())
}

/// The system a damage, heal or shield task is made for: the asked actor's, else the ability's own, and only one that holds the
/// set TFTDamageAttributes, whose lists the task would bind. A trait's, an item's, an augment's and an army's holds none, and
/// the script gets nothing.
fn damage_system(ability: &Value, asked: &Value) -> Option<Rc<AscN>> {
    asc_v(if asked.truthy() { asked } else { ability }).filter(|s| s.has_set(n!("TFTDamageAttributes")))
}

/// The ability asking for a task is not running, is ending or its end has begun: it gets none. Whether it is dormant is not
/// asked: a dead caster's still gets its tasks.
pub fn ability_over(ability: &Value) -> bool {
    ability.as_obj().and_then(ability_of).is_some_and(|a| !a.active.get() || a.ending.get() || a.end_begun.get())
}

/// The ability is ending or its end has begun, whether it runs or not.
pub fn ability_ends(ability: &Value) -> bool {
    ability.as_obj().and_then(ability_of).is_some_and(|a| a.ending.get() || a.end_begun.get())
}

/// The actor a task watches: the asked one, else the one the ability's system belongs to (the owning actor).
fn asked_or_owner(ability: &Value, asked: &Value) -> Value {
    if asked.truthy() {
        return asked.clone();
    }
    ability.as_obj().and_then(ability_of).map_or(Value::None, |a| Value::Obj(a.asc().owner()))
}

pub fn handle_struct(h: i64) -> Value {
    st(&[("Handle", int(h)), ("bPassedFiltersAndWasExecuted", b(h != -1))])
}

pub fn handle_of(h: &Value) -> i64 {
    match h {
        Value::Struct(s) => s.borrow().get(&n!("Handle")).map(|x| x.i()).unwrap_or(-1),
        Value::Int(i) => *i,
        _ => -1,
    }
}

/// Everything target data holds (units, and hexes for the rules that look for places).
pub fn targets_of(data: &Value) -> Vec<Value> {
    if let Some(td) = target_data(data) {
        return td.actors.borrow().iter().filter(|t| matches!(t, Value::Obj(_))).cloned().collect();
    }
    if let Value::Obj(o) = data {
        if is_actor(o) {
            return vec![data.clone()];
        }
    }
    Vec::new()
}

/// The entries of a target data an effect goes to: every actor with an ability system (one without is passed over), a board's
/// hex as well as a unit (Akali's painted hexes, GE_AkaliKDA19_TaggedHex_C).
pub fn takers_in(data: &Value) -> Vec<ObjRef> {
    targets_of(data).into_iter().filter_map(|t| t.as_obj().cloned()).filter(|o| asc::asc_of(o).is_some()).collect()
}

fn ucls(v: &Value) -> Option<Name> {
    v.class_name()
}

fn none_if(v: Value) -> Option<Value> {
    if v.is_none() {
        None
    } else {
        Some(v)
    }
}

fn remove_with_granted_tags(w: &World, asc: &Rc<AscN>, tag_names: &[Name], stacks: i64) {
    asc::remove_matching(w, asc, stacks, &|e: &Rc<Eff>| T::has_any(&asc::all_tags(e), tag_names, false));
}

pub fn effect_of(w: &World, handle: &Value) -> Option<Rc<Eff>> {
    let h = handle_of(handle);
    let e = asc::effect_owner(w, h)?.effects.borrow().get(&h).cloned();
    e
}

fn handles_of(w: &World, asc: Option<&Rc<AscN>>, cls_name: Option<Name>, test: Option<&dyn Fn(&Rc<Eff>) -> bool>) -> Value {
    let mut out = Vec::new();
    if let Some(asc) = asc {
        let effs: Vec<(i64, Rc<Eff>)> = asc.effects.borrow().iter().map(|(h, e)| (*h, e.clone())).collect();
        for (h, eff) in effs {
            if let Some(c) = cls_name {
                if !w.image.is_a(eff.spec.cls, c) {
                    continue;
                }
            }
            if let Some(t) = test {
                if !t(&eff) {
                    continue;
                }
            }
            out.push(handle_struct(h));
        }
    }
    Value::new_list(out)
}

// ---------------------------------------------------------------- tasks that wait
pub struct WaitEvent {
    base: TaskBase,
    tag_names: Vec<Name>,
    exact: bool,
    once: bool,
    target: Option<Rc<AscN>>,
    /// the task ends with the actor the script named, if it named one
    watched: Option<Value>,
    entry: RefCell<Vec<(Rc<AscN>, Name, asc::EventListener)>>,
}
crate::task_obj!(WaitEvent, "WaitEvent");

impl Task for WaitEvent {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        if let Some(who) = &self.watched {
            let me: Rc<dyn Task> = self.clone();
            if !crate::army_events::watch_or_cancel(w, who, &me) {
                return;
            }
        }
        let asc = self.target.clone().or_else(|| self.base.ability_asc());
        // the TFT task with no ability system or no tags cancels itself at once; Unreal's own binds nothing and waits
        let tft = self.base.obj().cls == n!("TFTAbilityTask_WaitGameplayEvents");
        let Some(asc) = asc.filter(|_| !(tft && self.tag_names.is_empty())) else {
            if tft {
                task_end(w, &*self);
            }
            return;
        };
        for (i, name) in self.tag_names.iter().enumerate() {
            let me = Rc::downgrade(&self);
            let f: asc::EventListener = Rc::new(move |w: &World, tag: Name, payload: &Value| {
                if let Some(t) = me.upgrade() {
                    t.heard(w, tag, payload, i);
                }
            });
            asc.event_listeners.add(*name, self.exact, f.clone());
            self.entry.borrow_mut().push((asc.clone(), *name, f));
        }
    }
    fn cleanup(&self, w: &World) {
        if self.watched.is_some() {
            crate::army_events::unwatch(w, self as *const WaitEvent as *const ());
        }
        for (asc, name, f) in self.entry.borrow().iter() {
            asc.event_listeners.remove(*name, self.exact, f);
        }
    }
}

impl WaitEvent {
    /// A copy of the payload with EventTag = the tag heard goes out with the index of the binding that heard it (each tag of
    /// the list is its own binding), then the task ends if it fires once.
    fn heard(&self, w: &World, tag: Name, payload: &Value, index: usize) {
        if self.base.ended.get() {
            return;
        }
        let mine = match payload.as_struct() {
            Some(s) => {
                let mut f = s.borrow().clone();
                f.insert(n!("EventTag"), T::tag_struct(tag));
                Value::new_struct(f)
            }
            None => payload.clone(),
        };
        if self.base.obj().cls == n!("TFTAbilityTask_WaitGameplayEvents") {
            self.base.fire(w, n!("EventReceived"), &[mine, int(index as i64)]);
        } else {
            self.base.fire(w, n!("EventReceived"), &[mine]);
        }
        if self.once {
            task_end(w, self);
        }
    }
}

pub struct WaitDelay {
    base: TaskBase,
    delay: f64,
    timer: RefCell<Option<Rc<crate::world::Timer>>>,
}
crate::task_obj!(WaitDelay, "WaitDelay");

impl Task for WaitDelay {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me = Rc::downgrade(&self);
        // a time of 0 or less is a timer for the next tick
        if self.delay <= 0.0 {
            w.set_timer_for_next_tick(Box::new(move |w: &World| {
                if let Some(t) = me.upgrade() {
                    t.finish(w);
                }
            }));
            return;
        }
        let t = w.set_timer(
            self.delay,
            Box::new(move |w: &World| {
                if let Some(t) = me.upgrade() {
                    t.finish(w);
                }
            }),
            0.0,
        );
        *t.setter.borrow_mut() = self.base.unit_and_ability();
        *self.timer.borrow_mut() = Some(t);
    }
    fn cleanup(&self, _w: &World) {
        if let Some(t) = self.timer.borrow().as_ref() {
            t.dead.set(true);
        }
    }
}

impl WaitDelay {
    /// The time is up. The plain gameplay task has no ability to ask after, the ability task asks (TaskBase::fire).
    fn finish(&self, w: &World) {
        if self.base.ended.get() {
            return;
        }
        if self.base.obj().cls == n!("GameplayTask_WaitDelay") {
            self.base.fire_unasked(w, n!("OnFinish"), &[]);
        } else {
            self.base.fire(w, n!("OnFinish"), &[]);
        }
        task_end(w, self);
    }
}

/// TFTAbilityTask_WaitForTakeDamage / WaitForDealDamage. In every damage, heal and shield task a required tag is met by the
/// event's tags or their parents, an excluded tag stops the event only when it is itself among the event's tags (excluding a
/// parent leaves its children through).
pub struct WaitDamage {
    base: TaskBase,
    side: &'static str,
    required: Vec<Name>,
    excluded: Vec<Name>,
    target: Option<Rc<AscN>>,
    /// the actor whose end is the deal task's (none for the take task)
    watched: Value,
    pub current: RefCell<Option<StructRef>>,
    f: RefCell<Option<(Rc<AscN>, asc::DamageListener)>>,
}
crate::task_obj!(WaitDamage, "WaitDamage");

/// The waits for a damage bound while a given fight is set up (fight_play damage_history_order).
#[derive(Default)]
pub struct DamageWaits(pub RefCell<Vec<std::rc::Weak<WaitDamage>>>);

impl WaitDamage {
    /// What it listens with while it is bound: the unit's system, its listener, and the ability it serves.
    pub fn bound(&self) -> Option<(Rc<AscN>, asc::DamageListener, Rc<asc::AbilityN>)> {
        let (sys, f) = self.f.borrow().clone().filter(|_| !self.base.ended.get())?;
        Some((sys, f, self.base.ability.as_ref().and_then(asc::ability_of)?))
    }
}

impl Task for WaitDamage {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        if self.watched.truthy() {
            let me: Rc<dyn Task> = self.clone();
            if !crate::army_events::watch_or_cancel(w, &self.watched, &me) {
                return;
            }
        }
        // no ability system (no damage component): the task ends at once
        let Some(asc) = self.target.clone().or_else(|| self.base.ability_asc()) else {
            task_end(w, &*self);
            return;
        };
        *self.current.borrow_mut() = None;
        let me = Rc::downgrade(&self);
        let f: asc::DamageListener = Rc::new(move |w: &World, side: &'static str, stage: Name, inst: &StructRef| {
            let Some(t) = me.upgrade() else { return };
            if side != t.side || t.base.ended.get() || stage == n!("Dodged") {
                return;
            }
            let tag_names = T::names(&inst_get(inst, n!("Tags")));
            if !t.required.is_empty() && !T::has_all(&tag_names, &t.required, false) {
                return;
            }
            if T::has_any(&tag_names, &t.excluded, true) {
                return;
            }
            // the damage being worked is saved and put back after the words, so a rider asked for after a nested damage of the
            // same unit still rides the outer one
            let outer = t.current.replace(Some(inst.clone()));
            let other = if t.side == "take" { inst_get(inst, n!("SourceASC")) } else { inst_get(inst, n!("TargetASC")) };
            let named = match inst.borrow().get(&n!("Named")) {
                Some(v) => v.clone(),
                None => inst_get(inst, n!("Damage")),
            };
            t.base.fire(w, stage, &[fl(f32r(named.f())), other, inst_get(inst, n!("Tags"))]);
            *t.current.borrow_mut() = outer;
        });
        asc.damage_listeners.side(self.side).add(f.clone());
        if w.replay_setup.get() {
            w.part::<DamageWaits>("damage waits").0.borrow_mut().push(Rc::downgrade(&self));
        }
        *self.f.borrow_mut() = Some((asc, f));
    }
    fn cleanup(&self, w: &World) {
        if self.watched.truthy() {
            crate::army_events::unwatch(w, self as *const WaitDamage as *const ());
        }
        if let Some((asc, f)) = self.f.borrow().as_ref() {
            asc.damage_listeners.side(self.side).remove_by(|g| Rc::ptr_eq(g, f));
        }
    }
}

/// TFTAbilityTask_WaitForAllyDealDamage: listens to "deal" damage stages on the army's board actors and fires (SourceActor,
/// Damage, TargetASC, DamageTags). The army is the one given, else the owning actor's (none: the task ends); each of its actors
/// on the board is bound, and so are the army's board changes: an actor put on the board is bound, one taken off unbound. Used
/// by GA_19_Prodigy_AllyHeal_C.
pub struct WaitAllyDealDamage {
    base: TaskBase,
    required: Vec<Name>,
    excluded: Vec<Name>,
    army: Option<ObjRef>,
    fs: RefCell<Vec<(ObjRef, Rc<AscN>, asc::DamageListener)>>,
    board_handle: Cell<Option<u64>>,
}

impl WaitAllyDealDamage {
    /// an actor's deal damage heard (once per actor)
    fn bind(self: &Rc<Self>, ally: &ObjRef) {
        if self.fs.borrow().iter().any(|(a, _, _)| Rc::ptr_eq(a, ally)) {
            return;
        }
        let Some(asc) = asc_of(ally) else { return };
        let me = Rc::downgrade(self);
        let src_actor = ally.clone();
        let f: asc::DamageListener = Rc::new(move |w: &World, side: &'static str, stage: Name, inst: &StructRef| {
            let Some(t) = me.upgrade() else { return };
            if side != "deal" || t.base.ended.get() || stage == n!("Dodged") {
                return;
            }
            let tag_names = T::names(&inst_get(inst, n!("Tags")));
            if !t.required.is_empty() && !T::has_all(&tag_names, &t.required, false) {
                return;
            }
            if T::has_any(&tag_names, &t.excluded, true) {
                return;
            }
            let named = match inst.borrow().get(&n!("Named")) {
                Some(v) => v.clone(),
                None => inst_get(inst, n!("Damage")),
            };
            t.base.fire(w, stage, &[Value::Obj(src_actor.clone()), fl(f32r(named.f())), inst_get(inst, n!("TargetASC")), inst_get(inst, n!("Tags"))]);
        });
        asc.damage_listeners.side("deal").add(f.clone());
        self.fs.borrow_mut().push((ally.clone(), asc, f));
    }

    /// an actor taken off the board is heard no more
    fn unbind(&self, ally: &ObjRef) {
        let mut fs = self.fs.borrow_mut();
        if let Some(i) = fs.iter().position(|(a, _, _)| Rc::ptr_eq(a, ally)) {
            let (_, asc, f) = fs.remove(i);
            asc.damage_listeners.side("deal").remove_by(|g| Rc::ptr_eq(g, &f));
        }
    }
}
crate::task_obj!(WaitAllyDealDamage, "WaitAllyDealDamage");

impl Task for WaitAllyDealDamage {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        // the army given, else the owning actor's
        let army = self.army.clone().filter(|a| crate::natives_board::is_army(a)).or_else(|| {
            let owner = self.base.ability_asc().map(|a| a.owner())?;
            if crate::natives_board::is_army(&owner) {
                Some(owner)
            } else {
                crate::natives_board::army_of(w, &owner)
            }
        });
        let Some(army) = army else {
            task_end(w, &*self);
            return;
        };
        // the army's actors on the board (natives_board::army_place: the army's list in a planning world, its team's units
        // standing on the board in a fight's)
        let on_board: Vec<ObjRef> = match crate::natives_board::army_entries(&army) {
            Some(own) => own.into_iter().filter(|(_, loc, _)| *loc == crate::natives_board::BOARD).map(|(o, _, _)| o).collect(),
            None => board_of(&army)
                .map(|b| b.units.borrow().iter().filter(|u| crate::natives_board::army_place(&army, u) == crate::natives_board::BOARD).cloned().collect())
                .unwrap_or_default(),
        };
        for ally in &on_board {
            self.bind(ally);
        }
        // the board's changes, this army only
        let me = Rc::downgrade(&self);
        let army_k = army.clone();
        let h = crate::army_events::listen(
            w,
            crate::army_events::BOARD_CHANGED,
            Rc::new(move |_w: &World, a: &[Value]| {
                let Some(t) = me.upgrade() else { return };
                if t.base.ended.get() || !a.first().and_then(|x| x.as_obj()).is_some_and(|x| Rc::ptr_eq(x, &army_k)) {
                    return;
                }
                if let Some(added) = a.get(1).and_then(|x| x.as_obj()) {
                    t.bind(added);
                }
                if let Some(removed) = a.get(3).and_then(|x| x.as_obj()) {
                    t.unbind(removed);
                }
            }),
        );
        self.board_handle.set(Some(h));
    }
    fn cleanup(&self, w: &World) {
        for (_, asc, f) in self.fs.borrow().iter() {
            asc.damage_listeners.side("deal").remove_by(|g| Rc::ptr_eq(g, f));
        }
        self.fs.borrow_mut().clear();
        if let Some(h) = self.board_handle.take() {
            crate::army_events::unlisten(w, crate::army_events::BOARD_CHANGED, h);
        }
    }
}

/// A listener leaves its list: the last one fills its place.
pub fn leave_list<T>(l: &mut Vec<T>, is: impl Fn(&T) -> bool) {
    if let Some(p) = l.iter().position(is) {
        l.swap_remove(p);
    }
}

/// A listener of a unit's heals, shields or applied effects goes (leave_list).
pub fn remove_heard(asc: &Rc<AscN>, kind: &'static str, f: &asc::HeardListener) {
    let mut h = asc.heard.borrow_mut();
    if let Some(l) = h.get_mut(kind) {
        if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, f)) {
            l.swap_remove(p);
        }
    }
}

/// TFTAbilityTask_WaitForIncomingHeal / WaitForIncomingShield.
pub struct WaitStages {
    base: TaskBase,
    kind: &'static str,
    required: Vec<Name>,
    excluded: Vec<Name>,
    target: Option<Rc<AscN>>,
    f: RefCell<Option<(Rc<AscN>, asc::HeardListener)>>,
}
crate::task_obj!(WaitStages, "WaitStages");

impl Task for WaitStages {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let Some(asc) = self.target.clone().or_else(|| self.base.ability_asc()) else { return };
        let me = Rc::downgrade(&self);
        let f: asc::HeardListener = Rc::new(move |w: &World, h: &Heard| {
            let Some(t) = me.upgrade() else { return };
            let (stage, nums, source, tags): (Name, Vec<f64>, Option<&Rc<AscN>>, &[Name]) = match h {
                Heard::Heal(st, a, o, s, tags) => (*st, vec![*a, *o], *s, tags),
                Heard::Shield(st, a, s, tags) => (*st, vec![*a], *s, tags),
                Heard::ShieldOff(..) | Heard::Applied(..) | Heard::AppliedTo(..) | Heard::Blocked(..) => return,
            };
            if t.base.ended.get() || (!t.required.is_empty() && !T::has_all(tags, &t.required, false)) {
                return;
            }
            if T::has_any(tags, &t.excluded, true) {
                return;
            }
            let mut args: Vec<Value> = nums.into_iter().map(|x| fl(f32r(x))).collect();
            args.push(source.map_or(Value::None, |s| Value::Obj(s.obj())));
            args.push(T::container(tags.to_vec()));
            t.base.fire(w, stage, &args);
        });
        asc.heard.borrow_mut().entry(self.kind).or_default().push(f.clone());
        *self.f.borrow_mut() = Some((asc, f));
    }
    fn cleanup(&self, _w: &World) {
        if let Some((asc, f)) = self.f.borrow().as_ref() {
            remove_heard(asc, self.kind, f);
        }
    }
}

/// TFTAbilityTask_WaitForShieldRemoved.
pub struct WaitShieldOff {
    base: TaskBase,
    required: Vec<Name>,
    excluded: Vec<Name>,
    target: Option<Rc<AscN>>,
    f: RefCell<Option<(Rc<AscN>, asc::HeardListener)>>,
}
crate::task_obj!(WaitShieldOff, "WaitShieldOff");

impl Task for WaitShieldOff {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let Some(asc) = self.target.clone().or_else(|| self.base.ability_asc()) else { return };
        let me = Rc::downgrade(&self);
        let f: asc::HeardListener = Rc::new(move |w: &World, h: &Heard| {
            let Some(t) = me.upgrade() else { return };
            let Heard::ShieldOff(end, tags) = h else { return };
            if t.base.ended.get() || (!t.required.is_empty() && !T::has_all(tags, &t.required, false)) {
                return;
            }
            if T::has_any(tags, &t.excluded, true) {
                return;
            }
            // (each of the three lists has its own word)
            let word = match end {
                asc::ShieldEnd::Expired => n!("OnShieldExpired"),
                asc::ShieldEnd::Removed => n!("OnShieldRemoved"),
                asc::ShieldEnd::Destroyed => n!("OnShieldDestroyed"),
            };
            t.base.fire(w, word, &[]);
        });
        asc.heard.borrow_mut().entry("shield off").or_default().push(f.clone());
        *self.f.borrow_mut() = Some((asc, f));
    }
    fn cleanup(&self, _w: &World) {
        if let Some((asc, f)) = self.f.borrow().as_ref() {
            remove_heard(asc, "shield off", f);
        }
    }
}

/// TFTAbilityTask_WaitOnTimePassedInPhase(Time, Phase, bTriggerAfterTime, bTriggerTimeFromEnd): a TICKING task (no timer). At
/// its start and at every tick it tests the condition: not fired yet, the phase now is Phase, and either max(now - the phase's
/// start, 0) >= Time, or from the end max(the phase's end - now, 0) <= Time. Met: it has fired, and OnTrigger goes out (at the
/// start only with bTriggerAfterTime). A tick in another phase clears that, so it fires again at the phase's next entry (every
/// round); the task does not end by itself.
pub struct WaitTimeInPhase {
    base: TaskBase,
    time: f32,
    phase: i64,
    from_end: bool,
    after: bool,
    fired: Cell<bool>,
}
crate::task_obj!(WaitTimeInPhase, "WaitTimeInPhase");

impl WaitTimeInPhase {
    /// Does its condition hold now?
    fn met(&self, w: &World) -> bool {
        if self.fired.get() || w.phase.get() != self.phase {
            return false;
        }
        let now = w.now.get();
        if self.from_end {
            (w.phase_end.get() - now).max(0.0) <= self.time as f64
        } else {
            self.time <= (now - w.phase_start.get()).max(0.0) as f32
        }
    }
}

impl Task for WaitTimeInPhase {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        if crate::env_once!("FE_WAITS").is_some() {
            eprintln!("WAIT phase {} time {} now phase {} setup {} ability {:?}", self.phase, self.time, w.phase.get(), w.replay_setup.get(), self.base.ability.as_ref().map(|a| a.cls));
        }
        // A given fight's setup stands in for the planning: a wait on a phase before the fight fired in that planning, and what
        // it did is already in the fight's armies, so it is not registered in the setup (fired again it would star up the same
        // units once more: Moonlight Ritual's). TFT_SETUP_WAITS=on: fire them all the same. Only a charm's (its owner a
        // TFTCharm): what an augment did in the planning is not all in the given armies.
        let charm = self.base.ability.as_ref().and_then(asc::ability_of).is_some_and(|ab| ab.asc().owner().cls == n!("TFTCharm"));
        if charm && w.replay_setup.get() && self.phase < crate::world::PHASE_COMBAT && std::env::var("TFT_SETUP_WAITS").map_or(true, |v| v != "on") {
            return;
        }
        // the condition at once; met: fired, and OnTrigger only with bTriggerAfterTime. Then the task ticks.
        if self.met(w) {
            self.fired.set(true);
            if self.after {
                self.base.fire(w, n!("OnTrigger"), &[]);
            }
        }
        add_task_ticker(w, self.clone(), false);
    }
    fn combat_time(&self) -> Option<f32> {
        (self.phase == crate::world::PHASE_COMBAT && !self.from_end).then_some(self.time)
    }
    /// Fires when the condition is met; another phase than its own makes it ready to fire again.
    fn tick_task(&self, w: &World, _dt: f64) {
        if self.base.ended.get() {
            self.base.ticking.set(false);
            return;
        }
        if self.met(w) {
            self.fired.set(true);
            self.base.fire(w, n!("OnTrigger"), &[]);
        } else if w.phase.get() != self.phase {
            self.fired.set(false);
        }
    }
}

/// TFTAbilityTask_WaitOnOvertime: the fight phase running past its length, and that extra time ending.
pub struct WaitOvertime {
    base: TaskBase,
}
crate::task_obj!(WaitOvertime, "WaitOvertime");

impl Task for WaitOvertime {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me = Rc::downgrade(&self);
        let f: Rc<dyn Fn(&World, bool)> = Rc::new(move |w: &World, started: bool| {
            if let Some(t) = me.upgrade() {
                if !t.base.ended.get() {
                    t.base.fire(w, if started { n!("OnOvertimeStart") } else { n!("OnOvertimeEnd") }, &[]);
                }
            }
        });
        // (its end does not unbind: world.rs ScriptMulticast)
        w.overtime_listeners.add(w, self.base.obj(), f);
    }
}

#[derive(Default)]
pub struct Pvp(pub Cell<Option<bool>>);

// ---------------------------------------------------------------------------------------------- the round
// The delegates are told in the order phase exited, round exited, stage exited, stage entered, round entered, phase entered,
// the change delegate, and each delegate's listeners the last bound first: so does World::set_phase (each task binds the
// delegates it names: World::listen_phase).

/// The round's data name the world is told.
#[derive(Default)]
pub struct RoundData(pub Cell<Option<Name>>);

/// What a listener keeps of the round it heard last.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct RoundKey {
    pub stage: i64,
    pub number: i64,
    pub pvp: bool,
    pub data: Option<Name>,
    pub index: i64,
}

pub fn round_key(w: &World) -> RoundKey {
    RoundKey {
        stage: w.stage.get(),
        number: w.round.get(),
        pvp: w.part::<Pvp>("pvp").0.get().unwrap_or(true),
        data: w.part::<RoundData>("round data").0.get(),
        index: round_index_now(w),
    }
}

/// tables.rs current_round_index, with the round list read once for the image (a fight's world asks at every phase).
pub fn round_index_now(w: &World) -> i64 {
    match w.part::<crate::tables::RoundIndex>("round index").0.get() {
        Some(i) => i,
        None => round_rows(w).index.get(&(w.stage.get(), w.round.get())).copied().unwrap_or(-1),
    }
}

#[derive(Default)]
struct RoundDatas(RefCell<crate::fx::HashMap<Name, Name>>);

/// A round's data (TFTRoundData: DA_Round_Combat ...) by its name.
pub fn round_data_object(w: &World, name: Option<Name>) -> Option<ObjRef> {
    let name = name?;
    let idx = w.image.memo("round data index", || {
        let mut m = crate::fx::HashMap::default();
        for p in &w.image.raw_order {
            if w.image.raw[p]["class"].as_str() == Some("TFTRoundData") {
                m.insert(Name::new(p.as_str().rsplit('.').next().unwrap_or("")), *p);
            }
        }
        RoundDatas(RefCell::new(m))
    });
    let path = idx.0.borrow().get(&name).copied()?;
    w.image.object(path)
}

/// A TFTRound as the scripts get it.
pub fn round_struct(w: &World, phase: i64, k: &RoundKey) -> Value {
    let data = round_data_object(w, k.data).map(Value::Obj).unwrap_or(Value::None);
    st(&[
        ("Data", data),
        ("RoundNumber", int(k.number)),
        ("RoundIndex", int(k.index)),
        ("StageNumber", int(k.stage)),
        ("State", int(1)),
        ("Phase", int(phase)),
        ("bIsMatchmadeRound", b(k.pvp)),
    ])
}

fn round_type_and_matchmade(w: &World, rnd: &Value) -> (i64, bool) {
    let (data, mm) = match rnd {
        Value::Struct(s) => {
            let s = s.borrow();
            (s.get(&n!("Data")).cloned(), s.get(&n!("bIsMatchmadeRound")).map(|v| v.truthy()))
        }
        _ => (None, None),
    };
    let kind = match data {
        Some(Value::Obj(o)) => o.get_n(n!("Type")).i(),
        // a world is a fight's round unless it is told otherwise
        _ => w.part::<crate::natives_board::RoundType>("round type").0.get().unwrap_or(3),
    };
    (kind, mm.unwrap_or_else(|| w.part::<Pvp>("pvp").0.get().unwrap_or(true)))
}

/// The army a round's data names (its ArmyComponent's ArmyData: the monsters of a PvE round) carries Army.Type.PVE
/// in its ArmyTypeTags. None: a round struct without its data; Some(None): the round names no army (DA_Round_Combat,
/// DA_Round_Augment).
fn round_army_is_pve(w: &World, rnd: &Value) -> Option<Option<bool>> {
    let Value::Struct(st) = rnd else { return None };
    let data = st.borrow().get(&n!("Data")).cloned()?;
    let Value::Obj(d) = data else { return None };
    let Some(army) = crate::tables::loaded(w, &d.get_n(n!("ArmyComponent")).get(n!("ArmyData"))) else { return Some(None) };
    let tags = army.get_n(n!("ArmyTypeTags"));
    Some(Some(T::names(&tags).iter().any(|t| t.as_str() == "Army.Type.PVE")))
}

/// A combat round's data (Type 3); matchmade, yes; else the round's army unless it carries Army.Type.PVE (its tags or their
/// parents), and yes with no army. Every army the image's combat rounds name (the intro, Krugs, Raptors, Wolves, Dragon armies)
/// carries it. A round struct handed out without its data (a world not told it) is taken to be of the world's own round's type.
pub fn round_is_pvp(w: &World, rnd: &Value) -> bool {
    let (kind, matchmade) = round_type_and_matchmade(w, rnd);
    kind == 3
        && (matchmade
            || match round_army_is_pve(w, rnd) {
                Some(army) => !army.unwrap_or(false),
                None => false, // no data: the world's own round, not matchmade
            })
}

/// The twin of round_is_pvp: a combat round that is not matchmade and whose army carries Army.Type.PVE; no army: no.
pub fn round_is_pve(w: &World, rnd: &Value) -> bool {
    let (kind, matchmade) = round_type_and_matchmade(w, rnd);
    kind == 3
        && !matchmade
        && match round_army_is_pve(w, rnd) {
            Some(army) => army.unwrap_or(false),
            None => true, // no data: the world's own round, not matchmade
        }
}

fn brief(rnd: Option<&Value>) -> serde_json::Value {
    match rnd {
        Some(Value::Struct(s)) => {
            let s = s.borrow();
            let g = |k: &str| s.get(&Name::new(k)).cloned().unwrap_or(Value::None);
            let data = match g("Data") {
                Value::Obj(o) => serde_json::json!(o.name.as_str()),
                _ => serde_json::Value::Null,
            };
            serde_json::json!([g("StageNumber").i(), g("RoundNumber").i(), g("RoundIndex").i(), g("Phase").i(), g("bIsMatchmadeRound").truthy(), data])
        }
        _ => serde_json::Value::Null,
    }
}

/// What a round task sends, written to the world's log when it has one.
pub fn told(w: &World, base: &TaskBase, pin: &str, prev: Option<&Value>, cur: Option<&Value>) {
    if base.ended.get() {
        return;
    }
    w.emit("round event", || {
        let (task, id) = match base.me.upgrade() {
            Some(o) => (serde_json::json!(o.cls.as_str()), serde_json::json!(o.name.as_str())),
            None => (serde_json::Value::Null, serde_json::Value::Null),
        };
        let ability = base.ability.as_ref().map(|a| serde_json::json!(a.cls.as_str())).unwrap_or(serde_json::Value::Null);
        serde_json::json!({"task": task, "id": id, "pin": pin, "ability": ability, "prev": brief(prev), "cur": brief(cur)})
    });
}

/// TFTAbilityTask_WaitForStageRoundPhase: the round's phase changing: (the round before, now). OnStageChanged, OnRoundChanged,
/// OnPhaseChanged; the previous round is the one the task last heard.
pub struct WaitPhaseChange {
    base: TaskBase,
    listen: RefCell<Option<Rc<dyn Fn(&World, i64, i64)>>>,
    heard: Cell<RoundKey>,
}
crate::task_obj!(WaitPhaseChange, "WaitPhaseChange");

impl Task for WaitPhaseChange {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me = Rc::downgrade(&self);
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, old: i64, new: i64| {
            let Some(t) = me.upgrade() else { return };
            if !t.base.ended.get() {
                let (before, now) = (t.heard.get(), round_key(w));
                let prev = round_struct(w, old, &before);
                let cur = round_struct(w, new, &now);
                t.heard.set(now);
                if before.stage != now.stage {
                    told(w, &t.base, "OnStageChanged", Some(&prev), Some(&cur));
                    t.base.fire(w, n!("OnStageChanged"), &[prev.clone(), cur.clone()]);
                }
                if before.stage != now.stage || before.number != now.number {
                    told(w, &t.base, "OnRoundChanged", Some(&prev), Some(&cur));
                    t.base.fire(w, n!("OnRoundChanged"), &[prev.clone(), cur.clone()]);
                }
                if old != new {
                    told(w, &t.base, "OnPhaseChanged", Some(&prev), Some(&cur));
                    t.base.fire(w, n!("OnPhaseChanged"), &[prev, cur]);
                }
            }
        });
        self.heard.set(round_key(w));
        w.listen_phase(crate::world::DELEGATE_CHANGE, &f);
        *self.listen.borrow_mut() = Some(f);
    }
    fn cleanup(&self, w: &World) {
        if let Some(f) = self.listen.borrow().as_ref() {
            w.unlisten_phase(f);
        }
    }
}

/// TFTAbilityTask_WaitForRoundTransition. With an avatar that is gone the task ends; so it does when nothing can be bound.
pub struct WaitRoundTransition {
    base: TaskBase,
    mode: i64,
    phases: Vec<i64>,
    if_already: bool,
    once: bool,
    listen: RefCell<Option<Rc<dyn Fn(&World, i64, i64)>>>,
    heard: Cell<RoundKey>,
}
crate::task_obj!(WaitRoundTransition, "WaitRoundTransition");

impl WaitRoundTransition {
    fn trigger(&self, w: &World, prev: Value, cur: Value) {
        told(w, &self.base, "Triggered", Some(&prev), Some(&cur));
        self.base.fire(w, n!("Triggered"), &[prev, cur]);
        if self.once {
            task_end(w, self);
        }
    }
}

impl Task for WaitRoundTransition {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let pooled = match self.base.ability_asc() {
            Some(a) => actor_ext(&a.owner()).map_or(false, |e| e.actor().unwrap().destroyed.get()),
            None => true,
        };
        if pooled {
            task_end(w, &*self);
            return;
        }
        let me = Rc::downgrade(&self);
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, old: i64, new: i64| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() {
                return;
            }
            let (before, now) = (t.heard.get(), round_key(w));
            t.heard.set(now);
            let (round_differs, stage_differs) = (before.index != now.index, before.stage != now.stage);
            let hit = match t.mode {
                0 => now.index != -1 && (round_differs || old != new) && t.phases.contains(&new),
                1 => before.index != -1 && (round_differs || old != new) && t.phases.contains(&old),
                2 => now.index != -1 && round_differs,
                3 => before.index != -1 && round_differs,
                4 => now.stage != -1 && stage_differs,
                _ => before.stage != -1 && stage_differs,
            };
            if hit {
                let prev = round_struct(w, old, &before);
                let cur = round_struct(w, new, &now);
                t.trigger(w, prev, cur);
            }
        });
        self.heard.set(round_key(w));
        // mode 0: each named phase's ENTERED delegate, 1: EXITED, 2..5 round entered / exited, stage entered / exited
        use crate::world::*;
        match self.mode {
            0 => self.phases.iter().for_each(|p| w.listen_phase(DELEGATE_PHASE_ENTERED + p, &f)),
            1 => self.phases.iter().for_each(|p| w.listen_phase(DELEGATE_PHASE_EXITED + p, &f)),
            2 => w.listen_phase(DELEGATE_ROUND_ENTERED, &f),
            3 => w.listen_phase(DELEGATE_ROUND_EXITED, &f),
            4 => w.listen_phase(DELEGATE_STAGE_ENTERED, &f),
            _ => w.listen_phase(DELEGATE_STAGE_EXITED, &f),
        }
        *self.listen.borrow_mut() = Some(f);
        let k = self.heard.get();
        if self.mode == 0 && self.if_already && k.index != -1 && self.phases.contains(&w.phase.get()) {
            // Previous and Current are the same round here (both are set before a change is told)
            let p = w.phase.get();
            self.trigger(w, round_struct(w, p, &k), round_struct(w, p, &k));
        }
    }
    fn cleanup(&self, w: &World) {
        if let Some(f) = self.listen.borrow().as_ref() {
            w.unlisten_phase(f);
        }
    }
}

/// The task of the wait functions registered below (`mode`: see WaitRoundTransition::activate); none for a bad phase.
fn round_transition(w: &World, ability: &Value, mode: i64, phases: Vec<i64>, if_already: bool, once: bool) -> Value {
    if ability.is_none() || (mode < 2 && (phases.is_empty() || phases.iter().any(|&p| p > 13))) {
        return Value::None;
    }
    let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForRoundTransition"), ability, |base| WaitRoundTransition {
        base,
        mode,
        phases,
        if_already,
        once,
        listen: RefCell::new(None),
        heard: Cell::new(RoundKey::default()),
    });
    Value::Obj(o)
}

fn phase_list(v: &Value) -> Vec<i64> {
    match v {
        Value::List(l) => l.borrow().iter().map(|x| x.i()).collect(),
        _ => Vec::new(),
    }
}

#[derive(Default)]
struct RoundRows {
    data: Vec<Name>,
    index: crate::fx::HashMap<(i64, i64), i64>,
}

/// The match's rounds in order. No stage modifier inserts a round: Scuttle Party's ten only replace a round's data, same index
/// and Type.
fn round_rows(w: &World) -> Rc<RoundRows> {
    w.image.memo("round rows", || {
        let path = tft_match::data_file("rules");
        let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).expect("rules data")).unwrap();
        let all = d["rounds"]["expanded"]["rounds"].as_array().unwrap();
        let mut rows: Vec<(i64, Name)> = all.iter().map(|r| (r["index"].as_i64().unwrap(), Name::new(r["data"].as_str().unwrap_or("")))).collect();
        rows.sort_by_key(|r| r.0);
        let mut index = crate::fx::HashMap::default();
        for r in all {
            index.insert((r["stage"].as_i64().unwrap(), r["round"].as_i64().unwrap()), r["index"].as_i64().unwrap());
        }
        RoundRows { data: rows.into_iter().map(|r| r.1).collect(), index }
    })
}

/// The match config's BasePlayerDamagePerStage, by stage number (the rules data's player_damage.base_per_stage).
fn base_damage_per_stage(w: &World) -> Rc<Vec<i64>> {
    w.image.memo("base damage per stage", || {
        let path = tft_match::data_file("rules");
        let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).expect("rules data")).unwrap();
        d["player_damage"]["base_per_stage"]["value"].as_array().map(|a| a.iter().map(|x| x.as_i64().unwrap_or(0)).collect()).unwrap_or_default()
    })
}

/// The match's rounds by index: (stage, round, data, matchmade) (the rules data's rounds.expanded).
fn round_list(w: &World) -> Rc<Vec<(i64, i64, Name, bool)>> {
    w.image.memo("round list", || {
        let path = tft_match::data_file("rules");
        let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).expect("rules data")).unwrap();
        let mut v: Vec<(i64, i64, i64, Name, bool)> = d["rounds"]["expanded"]["rounds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["index"].as_i64().unwrap(), r["stage"].as_i64().unwrap(), r["round"].as_i64().unwrap(), Name::new(r["data"].as_str().unwrap_or("")), r["matchmade"].as_bool().unwrap_or(false)))
            .collect();
        v.sort_by_key(|x| x.0);
        v.into_iter().map(|x| (x.1, x.2, x.3, x.4)).collect()
    })
}

/// The round before the world's (a TFTRound), none for the first: the finished round's entry in the list: State Complete (2),
/// Phase Done (13).
fn previous_round(w: &World) -> Option<Value> {
    let i = round_index_now(w);
    if i < 1 {
        return None;
    }
    round_entry(w, i - 1)
}

/// The list's entry of a round (a TFTRound): a finished one State 2 and Phase 13, the current one as it stands, one to
/// come 0 and 0.
fn round_entry(w: &World, i: i64) -> Option<Value> {
    let l = round_list(w);
    let (stage, number, data, matchmade) = l.get(usize::try_from(i).ok()?).cloned()?;
    let now = round_index_now(w);
    let (state, phase) = if i < now { (2, 13) } else if i == now { (1, w.phase.get()) } else { (0, 0) };
    let r = round_struct(w, phase, &RoundKey { stage, number, pvp: matchmade, data: Some(data), index: i });
    set_field(&r, "State", int(state));
    Some(r)
}

fn register_rounds(w: &mut World) {
    // TFTRoundSubsystem::GetPreviousRound(Out) -> ValidRound 0 / InvalidRound 1, GetIsPreviousRoundPVECombat / PVPCombat: the
    // round before the current one in the match's list, typed as round_is_pve / round_is_pvp type the current. (Component
    // Quest, the delayed grants, Golden Egg, Golden Road.)
    reg(w, &["TFTRoundSubsystem::GetPreviousRound"], |w, _, a| match previous_round(w) {
        Some(r) => {
            out(a, 0, r);
            int(0)
        }
        None => int(1),
    });
    reg(w, &["TFTRoundSubsystem::GetIsPreviousRoundPVECombat"], |w, _, _| b(previous_round(w).map_or(false, |r| round_is_pve(w, &r))));
    reg(w, &["TFTRoundSubsystem::GetIsPreviousRoundPVPCombat"], |w, _, _| b(previous_round(w).map_or(false, |r| round_is_pvp(w, &r))));
    // GetStageAndRoundNumberFromRoundIndex: the entry's stage and round, -1 for both outside the list;
    // GetRoundObjectFromRoundIndex: the entry's copy, the FIRST round's outside it. Bonus Gift asks both of each orb's round.
    reg(w, &["TFTRoundSubsystem::GetStageAndRoundNumberFromRoundIndex"], |w, _, a| {
        let at = usize::try_from(arg(a, 0).i()).ok().and_then(|i| round_list(w).get(i).map(|r| (r.0, r.1)));
        let (stage, round) = at.unwrap_or((-1, -1));
        st(&[("Stage", int(stage)), ("Round", int(round))])
    });
    reg(w, &["TFTRoundSubsystem::GetRoundObjectFromRoundIndex"], |w, _, a| round_entry(w, arg(a, 0).i()).or_else(|| round_entry(w, 0)).unwrap_or(Value::None));
    // TFTMathSubsystem::CompareWithComparator(A, B, Comparator) (ETFTComparator: Equals, NotEquals, Greater, GreaterOrEqual,
    // Less, LessOrEqual).
    reg(w, &["TFTMathSubsystem::CompareWithComparator"], |_, _, a| {
        let (x, y) = (arg(a, 0).f() as f32, arg(a, 1).f() as f32);
        b(match arg(a, 2).i() {
            0 => (x - y).abs() <= 1e-8,
            1 => (x - y).abs() > 1e-8,
            2 => x > y,
            3 => x >= y,
            4 => x < y,
            5 => x <= y,
            _ => false,
        })
    });
    // the sums of an array (32 bits, wrapping; 64; doubles)
    reg(w, &["TFTMathSubsystem::GetArraySum"], |_, _, a| int(arg(a, 0).items().iter().fold(0i32, |s, x| s.wrapping_add(x.i() as i32)) as i64));
    reg(w, &["TFTMathSubsystem::GetArraySum64"], |_, _, a| int(arg(a, 0).items().iter().fold(0i64, |s, x| s.wrapping_add(x.i()))));
    reg(w, &["TFTMathSubsystem::GetArraySumFloat"], |_, _, a| fl(arg(a, 0).items().iter().fold(0.0, |s, x| s + x.f())));
    // is a point (a vector from the start of a line along a unit direction) on it: along it between the two lengths, beside it
    // by no more than the width; both as floats (IsInLine: from -length to length; IsInLineSegment)
    fn in_line(p: &Value, dir: &Value, from: f64, to: f64, wide: f64) -> bool {
        let ([px, py], [dx, dy]) = ([p.get(n!("X")).f(), p.get(n!("Y")).f()], [dir.get(n!("X")).f(), dir.get(n!("Y")).f()]);
        let along = (px * dx + py * dy) as f32;
        from as f32 <= along && along <= to as f32 && ((px * dy - py * dx) as f32).abs() <= wide as f32
    }
    reg(w, &["TFTMathSubsystem::IsInLine"], |_, _, a| b(in_line(&arg(a, 0), &arg(a, 1), -arg(a, 2).f(), arg(a, 2).f(), arg(a, 3).f())));
    reg(w, &["TFTMathSubsystem::IsInLineSegment"], |_, _, a| b(in_line(&arg(a, 0), &arg(a, 1), arg(a, 2).f(), arg(a, 3).f(), arg(a, 4).f())));
    // TFTMatchGameMode::GetBaseArmyDamage: the current stage's entry of the match config's BasePlayerDamagePerStage.
    reg(w, &["TFTMatchGameMode::GetBaseArmyDamage"], |w, _, _| {
        let t = base_damage_per_stage(w);
        int(t.get(w.stage.get().max(0) as usize).copied().unwrap_or(0))
    });
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForPhaseEntered"], |w, _, a| {
        round_transition(w, &arg(a, 0), 0, vec![opt(a, 1, int(0)).i()], opt(a, 2, b(false)).truthy(), opt(a, 3, b(false)).truthy())
    });
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForAnyPhaseEntered"], |w, _, a| {
        round_transition(w, &arg(a, 0), 0, phase_list(&arg(a, 1)), opt(a, 2, b(false)).truthy(), opt(a, 3, b(false)).truthy())
    });
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForPhaseExited"], |w, _, a| {
        round_transition(w, &arg(a, 0), 1, vec![opt(a, 1, int(0)).i()], false, opt(a, 2, b(false)).truthy())
    });
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForAnyPhaseExited"], |w, _, a| {
        round_transition(w, &arg(a, 0), 1, phase_list(&arg(a, 1)), false, opt(a, 2, b(false)).truthy())
    });
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForRoundEntered"], |w, _, a| round_transition(w, &arg(a, 0), 2, Vec::new(), false, opt(a, 1, b(false)).truthy()));
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForRoundExited"], |w, _, a| round_transition(w, &arg(a, 0), 3, Vec::new(), false, opt(a, 1, b(false)).truthy()));
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForStageEntered"], |w, _, a| round_transition(w, &arg(a, 0), 4, Vec::new(), false, opt(a, 1, b(false)).truthy()));
    reg(w, &["TFTAbilityTask_WaitForRoundTransition::WaitForStageExited"], |w, _, a| round_transition(w, &arg(a, 0), 5, Vec::new(), false, opt(a, 1, b(false)).truthy()));
    // the round subsystem's getters
    reg(w, &["TFTRoundSubsystem::GetCurrent", "TFTRoundSubsystem::GetPrevious"], |w, _, _| round_struct(w, w.phase.get(), &round_key(w)));
    reg(w, &["TFTRoundSubsystem::GetCurrentRoundNumber"], |w, _, _| int(w.round.get()));
    reg(w, &["TFTRoundSubsystem::IsPlanningPhase"], |w, _, _| b((5..=6).contains(&w.phase.get())));
    reg(w, &["TFTRoundSubsystem::IsCombatPhase"], |w, _, _| b((8..=12).contains(&w.phase.get())));
    // IsArrivalPhase: the phase is DraftArrival 1, PlanningArrival 4 or CombatArrival 8 (ETFTPhaseType).
    // GA_Alistar19_UniqueTrait_Tracker_C.UpdateHPTracker updates its tracked health in combat only in CombatArrival.
    reg(w, &["TFTRoundSubsystem::IsArrivalPhase"], |w, _, _| b(matches!(w.phase.get(), 1 | 4 | 8)));
    reg(w, &["TFTRoundSubsystem::GetNextRoundIndexSafe"], |w, _, _| {
        let index = round_index_now(w);
        int(if index >= -1 && round_rows(w).data.len() as i64 > index + 1 { index + 1 } else { index })
    });
    reg(w, &["TFTRoundSubsystem::GetNextRoundType"], |w, _, _| {
        let (index, rows) = (round_index_now(w), round_rows(w));
        if index < -1 || rows.data.len() as i64 <= index + 1 {
            return int(0);
        }
        int(round_data_object(w, Some(rows.data[(index + 1) as usize])).map_or(0, |d| d.get_n(n!("Type")).i()))
    });
    reg(w, &["TFTRoundSubsystem::GetIsRoundPVECombat"], |w, _, a| b(round_is_pve(w, &arg(a, 0))));
    // UAbilitySystemComponent::RemoveActiveGameplayEffectBySourceEffect(GameplayEffect, InstigatorASC, StacksToRemove)
    reg(w, &["AbilitySystemComponent::RemoveActiveGameplayEffectBySourceEffect"], |w, c, a| {
        let Some(s) = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))) else { return Value::None };
        let Some(cls) = arg(a, 0).class_name() else { return Value::None };
        if !w.image.is_a(cls, n!("GameplayEffect")) {
            return Value::None;
        }
        let inst = arg(a, 1);
        let who = if inst.is_none() { None } else { asc_v(&inst) };
        let stacks = match opt(a, 2, int(-1)) {
            Value::None => -1,
            v => v.i(),
        };
        let list: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for e in list.iter().rev() {
            if e.removed.get() || !s.effects.borrow().contains_key(&e.handle) || e.spec.cls != cls {
                continue;
            }
            if let Some(who) = &who {
                if !e.spec.source.as_ref().map_or(false, |x| Rc::ptr_eq(x, who)) {
                    continue;
                }
            }
            s.remove_effect(w, e.handle, stacks);
        }
        Value::None
    });
}

/// A task that waits for something a bare fight never brings (a new round, a purchase ...).
pub struct Idle {
    base: TaskBase,
}
crate::task_obj!(Idle, "Idle");
impl Task for Idle {
    fn base(&self) -> &TaskBase {
        &self.base
    }
}

pub fn idle_task(w: &World, cls: Name, ability: &Value) -> Value {
    let (o, _) = new_task(w, cls, ability, |base| Idle { base });
    Value::Obj(o)
}

fn remove_death_listener(w: &World, me: *const ()) {
    w.unbind_death_listener(me);
}

/// The three listeners for a death: OnPreDeath, then OnDeath. The test asks for the task's army (the one given, else its
/// ability system's actor's): any (the dead's army or the killer's fights where the task's army does), Ally (the dead's army
/// fights there and the dead is of the task's side), Enemy (it fights there and is not). Every kind tells OnPreDeath too
/// (GA_IonicSpark19_WaveOfFans_C and GA_Pentakill19_PrismaticQuest_SubquestAbility_C act on an enemy's pre-death). Both are
/// told in phase 9 alone: a death before or after the combat phase (a PvE unit executed at the end, the ceremony) tells
/// nothing.
pub struct WaitDeath {
    base: TaskBase,
    kind: &'static str,
    mine: Option<ObjRef>,
    me: RefCell<Weak<WaitDeath>>,
}
crate::task_obj!(WaitDeath, "WaitDeath");

impl Task for WaitDeath {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        *self.me.borrow_mut() = Rc::downgrade(&self);
        w.pre_death_listeners.borrow_mut().push(self.clone());
        w.death_listeners.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        w.unbind_pre_death_listener(self as *const WaitDeath as *const ());
        remove_death_listener(w, self as *const WaitDeath as *const ());
    }
}

fn board_of(o: &ObjRef) -> Option<Rc<crate::world::Board>> {
    actor_ext(o).and_then(|e| e.actor().and_then(|a| a.board()))
}

impl WaitDeath {
    /// the class's test of a death, the same for the pre-death and the death broadcast
    fn passes(&self, dead: &ObjRef, killer: &Value) -> bool {
        let me = match &self.mine {
            Some(m) => m.clone(),
            None => match self.base.ability_asc() {
                Some(a) => a.owner(),
                None => return false,
            },
        };
        let Some(board) = board_of(&me) else { return false };
        let here = board_of(dead).map_or(false, |b| Rc::ptr_eq(&b, &board));
        if self.kind == "own" {
            return here || killer.as_obj().and_then(board_of).map_or(false, |b| Rc::ptr_eq(&b, &board));
        }
        let team = |o: &ObjRef| actor_ext(o).and_then(|e| e.actor().map(|a| a.team.get())).unwrap_or(0);
        here && (team(dead) == team(&me)) == (self.kind == "ally")
    }
}

impl DeathListener for WaitDeath {
    fn works_for(&self) -> Option<(Name, ObjRef)> {
        self.base.unit_and_ability()
    }
    fn pre_heard(&self, w: &World, dead: &ObjRef, killer: &Value) {
        if !self.base.ended.get() && self.passes(dead, killer) && w.phase.get() == crate::world::PHASE_COMBAT {
            self.base.fire(w, n!("OnPreDeath"), &[Value::Obj(dead.clone()), killer.clone()]);
        }
    }
    fn heard(&self, w: &World, dead: &ObjRef, killer: &Value) {
        if !self.base.ended.get() && self.passes(dead, killer) && w.phase.get() == crate::world::PHASE_COMBAT {
            self.base.fire(w, n!("OnDeath"), &[Value::Obj(dead.clone()), killer.clone()]);
        }
    }
}

/// TFTAbilityTask_WaitForTakedown. It ends with the credited actor (a unit sold or made again gets no takedown for what it hit
/// before); its hits are noted only on a system with damage attributes, the deaths are heard always.
pub struct WaitTakedown {
    base: TaskBase,
    credit: Option<Rc<AscN>>,
    watched: Value,
    window: f64,
    seen: RefCell<IndexMap<usize, (ObjRef, f64)>>,
    f: RefCell<Option<(Rc<AscN>, asc::DamageListener)>>,
}
crate::task_obj!(WaitTakedown, "WaitTakedown");

impl Task for WaitTakedown {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me: Rc<dyn Task> = self.clone();
        if !crate::army_events::watch_or_cancel(w, &self.watched, &me) {
            return;
        }
        let Some(asc) = self.credit.clone() else { return };
        self.seen.borrow_mut().clear();
        let me = Rc::downgrade(&self);
        let f: asc::DamageListener = Rc::new(move |w: &World, side: &'static str, stage: Name, inst: &StructRef| {
            let Some(t) = me.upgrade() else { return };
            if side != "deal" || stage != n!("PreCalculation") || t.base.ended.get() {
                return;
            }
            let target = inst_asc(inst, n!("TargetASC")).map(|a| a.owner());
            let Some(target) = target else { return };
            let Some(e) = actor_ext(&target) else { return };
            if e.actor().unwrap().destroyed.get() {
                return;
            }
            let now = w.now.get();
            t.seen.borrow_mut().retain(|_, (_, tm)| !(now - *tm > t.window));
            t.seen.borrow_mut().insert(Rc::as_ptr(&target) as usize, (target.clone(), now));
        });
        if asc.has_set(n!("TFTDamageAttributes")) {
            asc.damage_listeners.deal.add_at(n!("PreCalculation"), f.clone());
            *self.f.borrow_mut() = Some((asc, f));
        }
        w.death_listeners.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        crate::army_events::unwatch(w, self as *const WaitTakedown as *const ());
        remove_death_listener(w, self as *const WaitTakedown as *const ());
        if let Some((asc, f)) = self.f.borrow().as_ref() {
            asc.damage_listeners.deal.remove_by(|g| Rc::ptr_eq(g, f));
        }
    }
}

impl DeathListener for WaitTakedown {
    fn works_for(&self) -> Option<(Name, ObjRef)> {
        self.base.unit_and_ability()
    }
    fn heard(&self, w: &World, dead: &ObjRef, killer: &Value) {
        if self.base.ended.get() {
            return;
        }
        // the death of an ally of the credited unit (its credit argument, else its ability's), or of that unit itself, is no
        // takedown
        let mine = self.credit.clone().or_else(|| self.base.ability_asc());
        let team = actor_ext(dead).map(|e| e.actor().unwrap().team.get());
        if mine.is_some_and(|m| actor_ext(&m.owner()).is_some() && Some(m.owner_team()) == team) {
            return;
        }
        let note = self.seen.borrow().get(&(Rc::as_ptr(dead) as usize)).map(|x| x.1);
        if let Some(t) = note {
            if w.now.get() - t <= self.window {
                self.base.fire(w, n!("OnTakedown"), &[Value::Obj(dead.clone()), killer.clone()]);
            }
        }
    }
}

pub struct WaitTag {
    base: TaskBase,
    tag: Name,
    added: bool,
    once: bool,
    target: Option<Rc<AscN>>,
    /// the TFT variant's Added(Target) argument (the external target; None: Unreal's, no argument)
    payload: Option<Value>,
    /// the task ends with the actor the script named, if it named one
    watched: Option<Value>,
    f: RefCell<Option<(Rc<AscN>, TagEvent)>>,
}
crate::task_obj!(WaitTag, "WaitTag");

impl Task for WaitTag {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        if let Some(who) = &self.watched {
            let me: Rc<dyn Task> = self.clone();
            if !crate::army_events::watch_or_cancel(w, who, &me) {
                return;
            }
        }
        let Some(asc) = self.target.clone().or_else(|| self.base.ability_asc()) else { return };
        if asc.tags.has(self.tag) == self.added {
            self.base.fire(w, if self.added { n!("Added") } else { n!("Removed") }, self.payload.as_slice());
            if self.once {
                task_end(w, &*self);
                return;
            }
        }
        let me = Rc::downgrade(&self);
        let f: TagEvent = Rc::new(move |w: &World, _tag: Name, count: i64| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() || (count > 0) != t.added {
                return;
            }
            t.base.fire(w, if t.added { n!("Added") } else { n!("Removed") }, t.payload.as_slice());
            if t.once {
                task_end(w, &*t);
            }
        });
        asc.tags.listen(self.tag, TagKind::NewOrRemoved, &f);
        *self.f.borrow_mut() = Some((asc, f));
    }
    fn cleanup(&self, w: &World) {
        if self.watched.is_some() {
            crate::army_events::unwatch(w, self as *const WaitTag as *const ());
        }
        if let Some((asc, f)) = self.f.borrow().as_ref() {
            asc.tags.unlisten(self.tag, TagKind::NewOrRemoved, f);
        }
    }
}

fn remove_attr_listener(asc: &Rc<AscN>, name: Name, f: &asc::AttrListener) {
    asc.unlisten_attr(name, f);
}

/// AbilityTask_WaitAttributeChange (with TriggerOnce it ends after telling).
pub struct WaitAttribute {
    base: TaskBase,
    attr: Option<Name>,
    target: Option<Rc<AscN>>,
    f: RefCell<Option<(Rc<AscN>, asc::AttrListener)>>,
    once: bool,
}
crate::task_obj!(WaitAttribute, "WaitAttribute");

impl Task for WaitAttribute {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let Some(asc) = self.target.clone().or_else(|| self.base.ability_asc()) else { return };
        let me = Rc::downgrade(&self);
        let f: asc::AttrListener = Rc::new(move |w: &World, _n: Name, _o: f64, _new: f64| {
            if let Some(t) = me.upgrade() {
                if !t.base.ended.get() {
                    t.base.fire(w, n!("OnChange"), &[]);
                    if t.once {
                        task_end(w, &*t);
                    }
                }
            }
        });
        let key = self.attr.unwrap_or_else(|| crate::n!(""));
        asc.attr_listeners.borrow_mut().entry(key).or_default().push(f.clone());
        *self.f.borrow_mut() = Some((asc, f));
    }
    fn cleanup(&self, _w: &World) {
        if let Some((asc, f)) = self.f.borrow().as_ref() {
            remove_attr_listener(asc, self.attr.unwrap_or_else(|| crate::n!("")), f);
        }
    }
}

/// The attribute a wait listens to: one of a set its ability system lacks changes nowhere (AscN::holds_set).
fn attr_waited(target: &Option<Rc<AscN>>, ability: &Value, a: &Value) -> Option<Name> {
    match target.clone().or_else(|| ability.as_obj().and_then(ability_of).map(|x| x.asc())) {
        Some(s) => asc::attr_on(&s, a),
        None => attr_name(a),
    }
}

/// AbilityTask_Repeat: the action now, then a looping timer of the interval that keeps its beat (the world's periodic timer;
/// none for an interval of 0 or less); after the last action OnFinished(-1).
pub struct Repeat {
    base: TaskBase,
    interval: f64,
    total: i64,
    done: Cell<i64>,
    timer: RefCell<Option<Rc<crate::world::Timer>>>,
}
crate::task_obj!(Repeat, "Repeat");

impl Repeat {
    fn act(self: &Rc<Self>, w: &World) {
        if self.base.ended.get() {
            return;
        }
        let n = self.done.get();
        // FC_TASKEND=TEXT also shows each action of a repeat task of such an ability (stderr, a diagnostic)
        if let Some(k) = crate::env_once!("FC_TASKEND") {
            let an = self.base.ability.as_ref().map(|o| o.cls.as_str().to_string()).unwrap_or_default();
            if an.contains(k.as_str()) {
                eprintln!("REPEAT {:.6} {} action {} of {}", w.now.get(), an, n, self.total);
            }
        }
        // an action asks nothing after the ability; only the end's word does
        self.base.fire_unasked(w, n!("OnPerformAction"), &[int(n)]);
        // nothing asks whether the action ended the task: the count goes up and the last one's OnFinished is told while the
        // ability is active
        self.done.set(self.done.get() + 1);
        if self.done.get() >= self.total {
            self.base.fire_ended_too(w, n!("OnFinished"), &[int(-1)]);
            task_end(w, &**self);
        }
    }
}

impl Task for Repeat {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        self.done.set(0);
        *self.timer.borrow_mut() = None;
        if self.done.get() >= self.total {
            self.base.fire(w, n!("OnFinished"), &[int(-1)]);
            task_end(w, &*self);
            return;
        }
        self.act(w);
        if !self.base.ended.get() && self.done.get() < self.total && self.interval > 0.0 {
            let me = Rc::downgrade(&self);
            let t = w.set_timer(
                self.interval,
                Box::new(move |w: &World| {
                    if let Some(t) = me.upgrade() {
                        t.act(w);
                    }
                }),
                self.interval,
            );
            // (its first run has no name yet: World::pop_tied)
            *t.setter.borrow_mut() = self.base.unit_and_ability();
            *self.timer.borrow_mut() = Some(t);
        }
    }
    fn cleanup(&self, _w: &World) {
        if let Some(t) = self.timer.borrow().as_ref() {
            t.dead.set(true);
        }
    }
}

/// An attribute (or a ratio of two) crossing a value: the first answer at the start never ends the task; one attribute tests
/// each new value at once; the ratio notes the new values and tests numerator / denominator in single precision on a timer of
/// 0.001 s.
pub struct WaitThreshold {
    base: TaskBase,
    num: Option<Name>,
    den: Option<Name>,
    comparison: i64,
    value: f64,
    once: bool,
    target: Option<Rc<AscN>>,
    matched: Cell<bool>,
    fns: RefCell<Vec<(Rc<AscN>, Name, asc::AttrListener)>>,
    last: Cell<(f64, f64)>,
    timer: RefCell<Option<Rc<crate::world::Timer>>>,
}
crate::task_obj!(WaitThreshold, "WaitThreshold");

fn named(n: Option<Name>) -> Option<Name> {
    n.filter(|x| !x.as_str().is_empty())
}

impl WaitThreshold {
    fn asc(&self) -> Option<Rc<AscN>> {
        self.target.clone().or_else(|| self.base.ability_asc())
    }

    fn num_value(&self, asc: &Rc<AscN>) -> f64 {
        asc.value(self.num.unwrap_or_else(|| crate::n!("")))
    }

    /// EWaitAttributeChangeComparison: None, GreaterThan, LessThan, GreaterThanOrEqualTo, LessThanOrEqualTo,
    /// NotEqualTo, ExactlyEqualTo; anything else passes.
    fn passes(&self, x: f64) -> bool {
        let v = self.value;
        match self.comparison {
            0 => true,
            1 => x > v,
            2 => x < v,
            3 => x >= v,
            4 => x <= v,
            5 => x != v,
            6 => x == v,
            _ => true,
        }
    }

    /// A denominator of 0 keeps the last result; else the ratio in single precision is tested.
    fn ratio_passes(&self) -> bool {
        let (num, den) = self.last.get();
        if den == 0.0 {
            self.matched.get()
        } else {
            self.passes(f32r(num / den))
        }
    }

    fn ratio(&self) -> f64 {
        let (num, den) = self.last.get();
        if den != 0.0 {
            f32r(num / den)
        } else {
            0.0
        }
    }

    fn ratio_check(self: &Rc<Self>, w: &World) {
        *self.timer.borrow_mut() = None;
        if self.base.ended.get() {
            return;
        }
        // (every change of the two is told, so what the task remembers is what they are now; setting up a given fight writes
        // numbers without a word (units::set_recorded), so they are read again here)
        if let (Some(asc), Some(den)) = (self.asc(), named(self.den)) {
            self.last.set((self.num_value(&asc), asc.value(den)));
        }
        let now = self.ratio_passes();
        if now != self.matched.get() {
            self.matched.set(now);
            self.base.fire(w, n!("OnChange"), &[b(now), fl(self.ratio())]);
            if self.once {
                task_end(w, &**self);
            }
        }
    }
}

impl Task for WaitThreshold {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let Some(asc) = self.asc() else { return };
        self.fns.borrow_mut().clear();
        self.matched.set(false);
        *self.timer.borrow_mut() = None;
        if let Some(den) = named(self.den) {
            self.last.set((self.num_value(&asc), asc.value(den)));
            self.matched.set(self.ratio_passes());
            self.base.fire(w, n!("OnChange"), &[b(self.matched.get()), fl(self.ratio())]);
            if self.base.ended.get() {
                return;
            }
            for (i, name) in [self.num, Some(den)].into_iter().enumerate() {
                let Some(name) = named(name) else { continue };
                let me = Rc::downgrade(&self);
                let f: asc::AttrListener = Rc::new(move |w: &World, _n: Name, _o: f64, new: f64| {
                    let Some(t) = me.upgrade() else { return };
                    if t.base.ended.get() {
                        return;
                    }
                    let (mut num, mut den) = t.last.get();
                    if i == 0 {
                        num = new;
                    } else {
                        den = new;
                    }
                    t.last.set((num, den));
                    if t.timer.borrow().is_none() {
                        let me2 = Rc::downgrade(&t);
                        let tm = w.set_timer(
                            0.001,
                            Box::new(move |w: &World| {
                                if let Some(t) = me2.upgrade() {
                                    t.ratio_check(w);
                                }
                            }),
                            0.0,
                        );
                        // (several units' are due at one instant: World::pop_tied orders them)
                        *tm.setter.borrow_mut() = t.base.unit_and_ability();
                        *t.timer.borrow_mut() = Some(tm);
                    }
                });
                asc.attr_listeners.borrow_mut().entry(name).or_default().push(f.clone());
                self.fns.borrow_mut().push((asc.clone(), name, f));
            }
            return;
        }
        let x = self.num_value(&asc);
        self.matched.set(self.passes(x));
        self.base.fire(w, n!("OnChange"), &[b(self.matched.get()), fl(x)]);
        if self.base.ended.get() {
            return;
        }
        let me = Rc::downgrade(&self);
        let f: asc::AttrListener = Rc::new(move |w: &World, _n: Name, _o: f64, new: f64| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() {
                return;
            }
            let now = t.passes(new);
            if now != t.matched.get() {
                t.matched.set(now);
                t.base.fire(w, n!("OnChange"), &[b(now), fl(new)]);
                if t.once {
                    task_end(w, &*t);
                }
            }
        });
        if let Some(name) = named(self.num) {
            asc.attr_listeners.borrow_mut().entry(name).or_default().push(f.clone());
            self.fns.borrow_mut().push((asc.clone(), name, f));
        }
    }
    fn cleanup(&self, _w: &World) {
        if let Some(t) = self.timer.borrow().as_ref() {
            t.dead.set(true);
        }
        for (asc, name, f) in self.fns.borrow().iter() {
            remove_attr_listener(asc, *name, f);
        }
    }
}

pub struct WaitEffectRemoved {
    base: TaskBase,
    handle: i64,
    /// the effect it bound to and its listener in that effect's removal list (taken out when the task ends first)
    bound: RefCell<Option<(Weak<Eff>, Rc<dyn Fn(&World, bool)>)>>,
}
crate::task_obj!(WaitEffectRemoved, "WaitEffectRemoved");

impl WaitEffectRemoved {
    /// OnRemoved hears the removal's info, then the task ends.
    fn removed(&self, w: &World, info: Value) {
        self.base.fire(w, n!("OnRemoved"), &[info]);
        task_end(w, self);
    }
}

/// TFTAbilityTask_WaitForGameplayEffectClassStackChange: each active effect of the class on the actor, those there at the
/// activation in the container's order, later each one applied, is bound once to its stack list; its count set while the
/// ability is active tells OnChange(handle, new count, old count, the instigator of the effect's context). The first
/// application of an effect tells nothing. GA_Swiftstriker19_DeathByAThousandCuts_C pays by it.
pub struct WaitStackChange {
    base: TaskBase,
    asc: Rc<AscN>,
    cls: Name,
    bound: RefCell<Vec<(Weak<Eff>, asc::StackListener)>>,
    applied: RefCell<Option<asc::HeardListener>>,
}
crate::task_obj!(WaitStackChange, "WaitStackChange");

impl WaitStackChange {
    fn bind(self: &Rc<Self>, w: &World, eff: &Rc<Eff>) {
        if !w.image.is_a(eff.spec.cls, self.cls) || self.bound.borrow().iter().any(|(e, _)| std::ptr::eq(e.as_ptr(), Rc::as_ptr(eff))) {
            return;
        }
        let me = Rc::downgrade(self);
        let f: asc::StackListener = Rc::new(move |w: &World, eff: &Rc<Eff>, new: i64, old: i64| {
            if let Some(t) = me.upgrade() {
                let source = eff.spec.source.as_ref().map_or(Value::None, |s| Value::Obj(s.owner()));
                t.base.fire(w, n!("OnChange"), &[handle_struct(eff.handle), int(new), int(old), source]);
            }
        });
        eff.stack_binds.borrow_mut().push(f.clone());
        self.bound.borrow_mut().push((Rc::downgrade(eff), f));
    }
}

impl Task for WaitStackChange {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let there: Vec<Rc<Eff>> = self.asc.effects.borrow().values().cloned().collect();
        for eff in &there {
            self.bind(w, eff);
        }
        let me = Rc::downgrade(&self);
        let f: asc::HeardListener = Rc::new(move |w: &World, h: &asc::Heard| {
            if let (Some(t), asc::Heard::Applied(_, handle)) = (me.upgrade(), h) {
                let eff = t.asc.effects.borrow().get(handle).cloned();
                if let Some(eff) = eff {
                    t.bind(w, &eff);
                }
            }
        });
        self.asc.heard.borrow_mut().entry("applied").or_default().push(f.clone());
        *self.applied.borrow_mut() = Some(f);
    }
    /// Every binding taken off.
    fn cleanup(&self, _w: &World) {
        for (eff, f) in self.bound.borrow_mut().drain(..) {
            if let Some(eff) = eff.upgrade() {
                let mut l = eff.stack_binds.borrow_mut();
                if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, &f)) {
                    l.swap_remove(p);
                }
            }
        }
        if let (Some(f), Some(l)) = (self.applied.borrow_mut().take(), self.asc.heard.borrow_mut().get_mut("applied")) {
            if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, &f)) {
                l.swap_remove(p);
            }
        }
    }
}

/// FGameplayEffectRemovalInfo: bPrematureRemoval, StackCount (the effect's count before the removal) and EffectContext (the
/// effect spec's own context). Of the scripts only GA_Yuumi19_EnemyDiscHandler_C reads a member: the context, for the disc's
/// source.
fn removal_info(eff: &Rc<Eff>, premature: bool) -> Value {
    st(&[("bPrematureRemoval", b(premature)), ("StackCount", int(eff.stacks.get())), ("EffectContext", st(&[("@ctx", Value::Ext(eff.spec.clone()))]))])
}

impl Task for WaitEffectRemoved {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    /// A handle of -1 tells InvalidHandle an empty info and ends the task. Else the task binds to the active effect's own
    /// removal list, which the removal tells from inside (asc::remove_effect); an effect that is not active any more leaves
    /// nothing to bind to: OnRemoved hears an empty info at once and the task ends.
    fn activate(self: Rc<Self>, w: &World) {
        if self.handle == -1 {
            self.base.fire(w, n!("InvalidHandle"), &[Value::new_struct(IndexMap::default())]);
            task_end(w, &*self);
            return;
        }
        match effect_of(w, &Value::Int(self.handle)) {
            Some(eff) if !eff.removed.get() => {
                let (me, of) = (Rc::downgrade(&self), Rc::downgrade(&eff));
                let f: Rc<dyn Fn(&World, bool)> = Rc::new(move |w: &World, premature: bool| {
                    if let (Some(t), Some(eff)) = (me.upgrade(), of.upgrade()) {
                        t.removed(w, removal_info(&eff, premature));
                    }
                });
                eff.removal_binds.borrow_mut().push(f.clone());
                *self.bound.borrow_mut() = Some((Rc::downgrade(&eff), f));
            }
            _ => self.removed(w, Value::new_struct(IndexMap::default())),
        }
    }
    /// The task's entry leaves the effect's removal list.
    fn cleanup(&self, _w: &World) {
        if let Some((eff, f)) = self.bound.borrow_mut().take() {
            if let Some(eff) = eff.upgrade() {
                eff.removal_binds.borrow_mut().retain(|x| !Rc::ptr_eq(x, &f));
            }
        }
    }
}

/// AbilityAsync_WaitGameplayTagAdded / Removed and AbilityAsync_WaitAttributeChanged: an object with no ability behind it; its
/// state is its `n`.
pub struct AsyncState {
    pub asc: Option<Rc<AscN>>,
    pub tag: Name,
    pub added: bool,
    pub once: bool,
    pub on: bool,
    pub f: RefCell<Option<TagEvent>>,
    pub dead: Cell<bool>,
}
crate::ext_obj!(AsyncState, "async state");

fn async_state(o: &ObjRef) -> Option<Rc<AsyncState>> {
    o.n.borrow().as_ext().and_then(ext_as::<AsyncState>)
}

/// AbilityAsync_WaitGameplayEvent (Unreal's own: WaitGameplayEventToActor(TargetActor, EventTag, OnlyTriggerOnce,
/// OnlyMatchExact); Activate binds the target's event (exact or with its children), each event broadcasts
/// EventReceived(Payload with EventTag the tag heard), OnlyTriggerOnce ends it; EndAction unbinds). Krug's passive:
/// the living Krugs heal when one dies (GA_Minion_Krug19_CombatPassive).
pub struct AsyncEvent {
    pub asc: Option<Rc<AscN>>,
    pub tag: Name,
    pub once: bool,
    pub exact: bool,
    pub f: RefCell<Option<asc::EventListener>>,
    pub dead: Cell<bool>,
}
crate::ext_obj!(AsyncEvent, "async gameplay event");

fn async_event(o: &ObjRef) -> Option<Rc<AsyncEvent>> {
    o.n.borrow().as_ext().and_then(ext_as::<AsyncEvent>)
}

fn async_event_activate(o: &ObjRef) -> bool {
    let Some(stt) = async_event(o) else { return false };
    let Some(asc) = stt.asc.clone() else { return true };
    let (ow, s2) = (Rc::downgrade(o), Rc::downgrade(&stt));
    let f: asc::EventListener = Rc::new(move |w: &World, tag: Name, payload: &Value| {
        let (Some(stt), Some(o)) = (s2.upgrade(), ow.upgrade()) else { return };
        if stt.dead.get() {
            return;
        }
        let mine = match payload.as_struct() {
            Some(s) => {
                let mut f = s.borrow().clone();
                f.insert(n!("EventTag"), T::tag_struct(tag));
                Value::new_struct(f)
            }
            None => payload.clone(),
        };
        let list = o.get(n!("EventReceived")).unwrap_or(Value::None);
        w.fire(&list, &[mine]);
        if stt.once {
            stt.dead.set(true);
        }
    });
    asc.event_listeners.add(stt.tag, stt.exact, f.clone());
    *stt.f.borrow_mut() = Some(f);
    true
}

fn async_event_end(o: &ObjRef) -> bool {
    let Some(stt) = async_event(o) else { return false };
    stt.dead.set(true);
    if let (Some(f), Some(asc)) = (stt.f.borrow().as_ref(), stt.asc.as_ref()) {
        asc.event_listeners.remove(stt.tag, stt.exact, f);
    }
    true
}

// ---------------------------------------------------------------- registration
pub fn register(w: &mut World) {
    reg(w, &["GameplayTask::ReadyForActivation"], |w, c, _| {
        if let Some(t) = c.obj.as_ref().and_then(|o| o.ext_ref()).and_then(|e| e.as_task()) {
            start_task(w, &t);
        }
        Value::None
    });
    reg(w, &["GameplayTask::EndTask"], |w, c, _| {
        if let Some(t) = c.obj.as_ref().and_then(|o| o.ext_ref()).and_then(|e| e.as_task()) {
            task_end(w, &*t);
        }
        Value::None
    });
    reg(w, &["TFTAbilitySubsystem::EndTaskIfValid"], |w, _, a| {
        if let Some(t) = task_of(&arg(a, 0)) {
            task_end(w, &*t);
        }
        Value::None
    });
    // the task's ability keeps it through dormancy or not; one no longer kept whose ability is already dormant is ended at
    // once.
    reg(w, &["TFTAbilitySubsystem::SetTaskPersistsThroughDormant"], |w, _, a| {
        if let Some(t) = task_of(&arg(a, 0)) {
            if let Some(ab) = t.base().ability.as_ref().and_then(ability_of) {
                t.base().persist.set(opt(a, 1, b(false)).truthy());
                if !t.base().persist.get() && ab.dormant.get() {
                    task_end(w, &*t);
                }
            }
        }
        Value::None
    });
    // K2_OnDormant's own body is empty; a script override calling its parent (Azir's spell, the Elder Dragon's, Manazane) gets
    // nothing from it.
    reg(w, &["TFTGameplayAbility::K2_OnDormant"], |_, _, _| Value::None);
    // TFTGameplayAbility::ClearSelfOnOwner: the owner's ability system clears this ability's own spec. Lillia's damage tracker
    // takes itself off so.
    reg(w, &["TFTGameplayAbility::ClearSelfOnOwner"], |w, c, _| {
        if let Some(inst) = c.obj.clone() {
            if let Some(ab) = ability_of(&inst) {
                let asc = ab.asc();
                let spec = ab.spec.clone();
                asc.remove_ability(w, &spec);
            }
        }
        Value::None
    });
    reg(w, &["TFTGameplayAbility::MakeDormant"], |w, c, _| {
        if let Some((o, _)) = ability_c(c) {
            asc::make_dormant(w, &o);
        }
        Value::None
    });
    reg(w, &["TFTGameplayAbility::IsDormant"], |_, c, _| Value::Bool(ability_c(c).map_or(false, |(_, x)| x.dormant.get())));

    // ---------------------------------------------------------------- GameplayAbility
    reg(w, &["GameplayAbility::GetOwningActorFromActorInfo", "GameplayAbility::GetAvatarActorFromActorInfo"], |_, c, _| match ability_c(c) {
        Some((_, a)) => Value::Obj(a.asc().owner()),
        None => Value::None,
    });
    // GameplayAbility::GetActorInfo (the ability's FGameplayAbilityActorInfo): its owner and avatar (an ability has one actor
    // for both here, as above) and its ability system; the presentation parts none.
    // BPFL_TFTGameplayAbility_Helper_C::GetPlayerArmy reads OwnerActor.
    reg(w, &["GameplayAbility::GetActorInfo"], |_, c, _| match ability_c(c) {
        Some((_, a)) => {
            let actor = Value::Obj(a.asc().owner());
            st(&[("OwnerActor", actor.clone()), ("AvatarActor", actor), ("PlayerController", Value::None), ("AbilitySystemComponent", Value::Obj(a.asc().obj()))])
        }
        None => st(&[("OwnerActor", Value::None), ("AvatarActor", Value::None), ("PlayerController", Value::None), ("AbilitySystemComponent", Value::None)]),
    });
    reg(w, &["GameplayAbility::GetAbilitySystemComponentFromActorInfo"], |_, c, _| match ability_c(c) {
        Some((_, a)) => Value::Obj(a.asc().obj()),
        None => Value::None,
    });
    reg(w, &["GameplayAbility::GetAbilityLevel"], |_, c, _| match ability_c(c) {
        Some((_, a)) => int(a.spec.level.get()),
        None => int(1),
    });
    reg(w, &["GameplayAbility::GetCurrentSourceObject"], |_, c, _| match ability_c(c) {
        Some((_, a)) => a.spec.source.clone().map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    });
    // IsActive: the ability instance is active (Baron Nashor's 3-star bonus instruments test it)
    reg(w, &["TFTGameplayAbility::IsActive", "GameplayAbility::IsActive"], |_, c, _| b(c.obj.as_ref().and_then(crate::asc::ability_of).is_some_and(|x| x.active.get())));
    reg(w, &["GameplayAbility::K2_EndAbility"], |w, c, _| {
        if let Some((o, a)) = ability_c(c) {
            a.asc().end_ability(w, &o, false);
        }
        Value::None
    });
    reg(w, &["GameplayAbility::K2_CancelAbility"], |w, c, _| {
        if let Some((o, a)) = ability_c(c) {
            a.asc().end_ability(w, &o, true);
        }
        Value::None
    });
    reg(w, &["GameplayAbility::K2_CommitAbility"], |w, c, _| {
        let Some((o, a)) = ability_c(c) else { return b(false) };
        let d = &a.spec.defaults;
        let lv = a.spec.level.get() as f64;
        let free = a.asc().free_cast(&a.spec);
        if let Some(cost) = ucls(&fd(d, n!("CostGameplayEffectClass"))).filter(|_| !free) {
            if !a.asc().can_pay(w, cost, lv) {
                return b(false);
            }
            a.asc().apply_to_self(w, cost, lv, 1, Some(o.clone()));
        }
        if let Some(cd) = ucls(&fd(d, n!("CooldownGameplayEffectClass"))) {
            a.asc().apply_to_self(w, cd, lv, 1, Some(o.clone()));
        }
        b(true)
    });
    reg(w, &["GameplayAbility::K2_CommitAbilityCost"], |w, c, _| {
        let Some((o, a)) = ability_c(c) else { return b(true) };
        let lv = a.spec.level.get() as f64;
        let free = a.asc().free_cast(&a.spec);
        if let Some(cost) = ucls(&fd(&a.spec.defaults, n!("CostGameplayEffectClass"))).filter(|_| !free) {
            if !a.asc().can_pay(w, cost, lv) {
                return b(false);
            }
            a.asc().apply_to_self(w, cost, lv, 1, Some(o));
        }
        b(true)
    });
    reg(w, &["GameplayAbility::K2_CheckAbilityCost"], |w, c, _| {
        let Some((_, a)) = ability_c(c) else { return b(true) };
        match ucls(&fd(&a.spec.defaults, n!("CostGameplayEffectClass"))) {
            Some(_) if a.asc().free_cast(&a.spec) => b(true),
            Some(cost) => b(a.asc().can_pay(w, cost, a.spec.level.get() as f64)),
            None => b(true),
        }
    });
    reg(w, &["GameplayAbility::SendGameplayEvent"], |w, c, a| {
        if let Some((_, ab)) = ability_c(c) {
            ab.asc().send_event(w, T::name_of(&arg(a, 0)), none_if(arg(a, 1)));
        }
        Value::None
    });
    reg(w, &["GameplayAbility::MakeOutgoingGameplayEffectSpec"], |w, c, a| {
        let Some((o, ab)) = ability_c(c) else { return Value::None };
        let Some(cls) = ucls(&arg(a, 0)) else { return Value::None };
        Value::Ext(ab.asc().make_spec(w, cls, opt(a, 1, fl(1.0)).f(), Some(o)))
    });
    reg(w, &["AbilitySystemComponent::MakeOutgoingSpec"], |w, c, a| {
        let asc = c.obj.as_ref().and_then(|o| asc_v(&Value::Obj(o.clone())));
        match (asc, ucls(&arg(a, 0))) {
            (Some(s), Some(cls)) => Value::Ext(s.make_spec(w, cls, opt(a, 1, fl(1.0)).f(), None)),
            _ => Value::None,
        }
    });
    reg(w, &["GameplayAbility::K2_ApplyGameplayEffectSpecToTarget"], |w, c, a| {
        let mut out = Vec::new();
        if let (Some((o, _)), Some(spec)) = (ability_c(c), spec_of(&arg(a, 0))) {
            AscN::target_list_lock(w, &o, || {
                for t in takers_in(&arg(a, 1)) {
                    out.push(handle_struct(apply_spec(w, &spec, asc::asc_of(&t).as_ref())));
                }
            });
        }
        Value::new_list(out)
    });
    reg(w, &["GameplayAbility::K2_ApplyGameplayEffectSpecToOwner"], |w, c, a| match (ability_c(c), spec_of(&arg(a, 0))) {
        (Some((_, ab)), Some(spec)) => handle_struct(apply_spec(w, &spec, Some(&ab.asc()))),
        _ => handle_struct(-1),
    });
    reg(w, &["GameplayAbility::BP_ApplyGameplayEffectToOwner"], |w, c, a| {
        let (Some((o, ab)), Some(cls)) = (ability_c(c), ucls(&arg(a, 0))) else { return handle_struct(-1) };
        handle_struct(ab.asc().apply_to_self(w, cls, opt(a, 1, int(1)).f(), opt(a, 2, int(1)).i(), Some(o)))
    });
    reg(w, &["GameplayAbility::BP_ApplyGameplayEffectToTarget"], |w, c, a| {
        let mut out = Vec::new();
        if let (Some((o, ab)), Some(cls)) = (ability_c(c), ucls(&arg(a, 1))) {
            AscN::target_list_lock(w, &o, || {
                for t in takers_in(&arg(a, 0)) {
                    let spec = ab.asc().make_spec(w, cls, opt(a, 2, int(1)).f(), Some(o.clone()));
                    spec.stacks.set(opt(a, 3, int(1)).i());
                    out.push(handle_struct(apply_spec(w, &spec, asc::asc_of(&t).as_ref())));
                }
            });
        }
        Value::new_list(out)
    });
    reg(w, &["GameplayAbility::BP_RemoveGameplayEffectFromOwnerWithHandle"], |w, c, a| {
        if let Some((_, ab)) = ability_c(c) {
            ab.asc().remove_effect(w, handle_of(&arg(a, 0)), opt(a, 1, int(-1)).i());
        }
        Value::None
    });
    reg(w, &["GameplayAbility::BP_RemoveGameplayEffectFromOwnerWithGrantedTags"], |w, c, a| {
        if let Some((_, ab)) = ability_c(c) {
            remove_with_granted_tags(w, &ab.asc(), &T::names(&arg(a, 0)), opt(a, 1, int(-1)).i());
        }
        Value::None
    });
    reg(w, &["GameplayAbility::BP_RemoveGameplayEffectFromOwnerWithAssetTags"], |w, c, a| {
        if let Some((_, ab)) = ability_c(c) {
            let want = T::names(&arg(a, 0));
            asc::remove_matching(w, &ab.asc(), opt(a, 1, int(-1)).i(), &|e: &Rc<Eff>| T::has_any(&asc::all_asset_tags(e), &want, false));
        }
        Value::None
    });

    // ---------------------------------------------------------------- the game's own ability class
    reg(w, &["TFTGameplayAbility::FinishCasting"], |w, c, _| {
        let Some((o, a)) = ability_c(c) else { return Value::None };
        let asc = a.asc();
        if a.casting.get() {
            a.casting.set(false);
            asc.tags.remove_all(w, &a.spec.stat.casting);
        }
        if a.blocking.get() {
            a.blocking.set(false);
            asc.blocked.remove_all(w, &a.spec.stat.blocks);
        }
        let key = asc.owner_key();
        w.emit("cast_end", || serde_json::json!({"unit": key.as_str(), "ability": o.cls.as_str()}));
        // banked mana is not paid here: it is paid when Mana.Locked leaves the unit (asc.rs grant_banked_mana)
        Value::None
    });
    reg(w, &["TFTGameplayAbility::CreateTargetDataFromOwningActor"], |_, c, _| match ability_c(c) {
        Some((_, a)) => TargetData::new(Value::Obj(a.asc().owner()), Vec::new(), Vec::new()),
        None => TargetData::new(Value::None, Vec::new(), Vec::new()),
    });
    // The ability's local target data: filled at every activation (asc::local_target_data); this reads it.
    reg(w, &["TFTGameplayAbility::GetTargetData"], |_, c, _| {
        let Some((inst, a)) = ability_c(c) else { return TargetData::new(Value::None, Vec::new(), Vec::new()) };
        let held = inst.props().get(&n!("@local_target_data")).cloned();
        match held {
            Some(td) if !td.is_none() => td,
            _ => TargetData::new(Value::Obj(a.asc().owner()), Vec::new(), Vec::new()),
        }
    });
    reg(w, &["TFTGameplayAbility::ReevaluateAbilityTargetData"], |w, c, _| {
        if let Some((inst, _)) = ability_c(c) {
            crate::asc::local_target_data(w, &inst);
        }
        Value::None
    });
    // FindAbilityOwnerWithClass(Class): up from the ability's own unit; TFTActorSubsystem::FindOwnerWithClass(Actor, Class),
    // static: up from the actor named
    fn owner_with_class(w: &World, mut obj: Option<ObjRef>, want: Option<Name>) -> Value {
        let mut seen = 0;
        while let Some(o) = obj {
            if seen >= 8 {
                break;
            }
            if want.map_or(true, |wn| w.image.is_a(o.cls, wn)) {
                return Value::Obj(o);
            }
            seen += 1;
            // (the actor's Owner: a unit's is its army, on the bench and as it leaves a board too)
            obj = o.outer().or_else(|| crate::natives_board::army_of(w, &o).filter(|a| !Rc::ptr_eq(a, &o)));
        }
        Value::None
    }
    reg(w, &["TFTGameplayAbility::FindAbilityOwnerWithClass"], |w, c, a| {
        let start = ability_c(c).map(|(_, ab)| ab.asc().owner());
        let want = match arg(a, 0) {
            Value::Class(n) => Some(n),
            _ => None,
        };
        owner_with_class(w, start, want)
    });
    reg(w, &["TFTActorSubsystem::FindOwnerWithClass"], |w, _, a| {
        let start = arg(a, 0).as_obj().cloned();
        let want = match arg(a, 1) {
            Value::Class(n) => Some(n),
            _ => None,
        };
        owner_with_class(w, start, want)
    });

    // ---------------------------------------------------------------- AbilitySystemBlueprintLibrary / component
    reg(w, &["AbilitySystemBlueprintLibrary::GetAbilitySystemComponent"], |_, _, a| asc_v(&arg(a, 0)).map(|s| Value::Obj(s.obj())).unwrap_or(Value::None));
    fn float_attr(a: &[Value], who: &Value, attr: &Value, found_at: usize, base: bool) -> Value {
        let asc = asc_v(who);
        let name = asc.as_ref().and_then(|s| asc::attr_on(s, attr));
        // a set counts only while its actor is not back in the pool: else 0, not found
        let ok = matches!((&asc, name), (Some(s), Some(n)) if s.has_attr(n) && !crate::natives_more::pooled(&s.owner()));
        out(a, found_at, b(ok));
        if ok {
            let s = asc.unwrap();
            fl(if base { s.base(name.unwrap()) } else { s.value(name.unwrap()) })
        } else {
            fl(0.0)
        }
    }
    reg(w, &["AbilitySystemBlueprintLibrary::GetFloatAttribute", "AbilitySystemBlueprintLibrary::GetFloatAttributeFromAbilitySystemComponent"], |_, _, a| {
        float_attr(a, &arg(a, 0), &arg(a, 1), 2, false)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::GetFloatAttributeBase"], |_, _, a| float_attr(a, &arg(a, 0), &arg(a, 1), 2, true));
    reg(w, &["AbilitySystemComponent::GetGameplayAttributeValue"], |_, c, a| {
        let who = c.obj.clone().map(Value::Obj).unwrap_or(Value::None);
        float_attr(a, &who, &arg(a, 0), 1, false)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::AssignTagSetByCallerMagnitude"], |_, _, a| {
        if let Some(spec) = spec_of(&arg(a, 0)) {
            spec.set_by_caller.borrow_mut().insert(T::name_of(&arg(a, 1)), f32r(arg(a, 2).f()));
        }
        arg(a, 0)
    });
    // UAbilitySystemComponent::UpdateActiveGameplayEffectSetByCallerMagnitude(ActiveHandle, SetByCallerTag, NewValue): the
    // active effect's spec gets the tag's value (a float), its modifier magnitudes worked out again and the attributes they
    // feed updated (world_update_effect, as SetActiveGameplayEffectLevel in traits.rs)
    reg(w, &["AbilitySystemComponent::UpdateActiveGameplayEffectSetByCallerMagnitude"], |w, c, a| {
        let Some(s) = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))) else { return Value::None };
        let eff = s.effects.borrow().get(&handle_of(&arg(a, 0))).cloned();
        if let Some(eff) = eff.filter(|e| !e.removed.get()) {
            eff.spec.set_by_caller.borrow_mut().insert(T::name_of(&arg(a, 1)), f32r(arg(a, 2).f()));
            s.world_update_effect(w, &eff);
        }
        Value::None
    });
    // every actor of a fight has authority
    reg(w, &["Actor::HasAuthority"], |_, _, _| b(true));
    reg(w, &["AbilitySystemBlueprintLibrary::AssignSetByCallerMagnitude"], |_, _, a| {
        if let Some(spec) = spec_of(&arg(a, 0)) {
            spec.set_by_caller.borrow_mut().insert(Name::new(&pstr(&arg(a, 1))), f32r(arg(a, 2).f()));
        }
        arg(a, 0)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::SetStackCount"], |_, _, a| {
        if let Some(spec) = spec_of(&arg(a, 0)) {
            spec.stacks.set(arg(a, 1).i());
        }
        arg(a, 0)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::SetDuration"], |_, _, a| {
        if let Some(spec) = spec_of(&arg(a, 0)) {
            spec.duration.set(Some(arg(a, 1).f()));
        }
        arg(a, 0)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::AddGrantedTags", "AbilitySystemBlueprintLibrary::AddAssetTags"], |_, _, a| {
        if let Some(spec) = spec_of(&arg(a, 0)) {
            add_dynamic(&spec, &T::names(&arg(a, 1)));
        }
        arg(a, 0)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::SendGameplayEventToActor"], |w, _, a| {
        if let Some(s) = asc_v(&arg(a, 0)) {
            s.send_event(w, T::name_of(&arg(a, 1)), none_if(arg(a, 2)));
        }
        Value::None
    });
    reg(w, &["AbilitySystemBlueprintLibrary::AddLooseGameplayTags"], |w, _, a| {
        let s = asc_v(&arg(a, 0));
        if let Some(s) = &s {
            for t in T::names(&arg(a, 1)) {
                s.tags.add1(w, t);
            }
        }
        b(s.is_some())
    });
    reg(w, &["AbilitySystemBlueprintLibrary::RemoveLooseGameplayTags"], |w, _, a| {
        let s = asc_v(&arg(a, 0));
        if let Some(s) = &s {
            s.tags.remove_all(w, &T::names(&arg(a, 1)));
        }
        b(s.is_some())
    });
    reg(w, &["AbilitySystemBlueprintLibrary::GetAllActorsFromTargetData"], |_, _, a| Value::new_list(targets_of(&arg(a, 0))));
    reg(w, &["AbilitySystemComponent::BP_ApplyGameplayEffectToSelf"], |w, c, a| {
        let asc = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        match (asc, ucls(&arg(a, 0))) {
            (Some(s), Some(cls)) => handle_struct(s.apply_to_self(w, cls, opt(a, 1, fl(1.0)).f(), 1, None)),
            _ => handle_struct(-1),
        }
    });
    reg(w, &["AbilitySystemComponent::BP_ApplyGameplayEffectToTarget"], |w, c, a| {
        let asc = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        match (asc, asc_v(&arg(a, 1)), ucls(&arg(a, 0))) {
            (Some(s), Some(t), Some(cls)) => {
                let spec = s.make_spec(w, cls, opt(a, 2, fl(1.0)).f(), None);
                handle_struct(apply_spec(w, &spec, Some(&t)))
            }
            _ => handle_struct(-1),
        }
    });
    reg(w, &["AbilitySystemComponent::BP_ApplyGameplayEffectSpecToSelf"], |w, c, a| {
        let asc = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        match (asc, spec_of(&arg(a, 0))) {
            (Some(s), Some(spec)) => handle_struct(apply_spec(w, &spec, Some(&s))),
            _ => handle_struct(-1),
        }
    });
    reg(w, &["AbilitySystemComponent::BP_ApplyGameplayEffectSpecToTarget"], |w, _, a| match (asc_v(&arg(a, 1)), spec_of(&arg(a, 0))) {
        (Some(t), Some(spec)) => handle_struct(apply_spec(w, &spec, Some(&t))),
        _ => handle_struct(-1),
    });
    reg(w, &["AbilitySystemComponent::RemoveActiveGameplayEffect"], |w, c, a| {
        let asc = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        match asc {
            Some(s) => b(s.remove_effect(w, handle_of(&arg(a, 0)), opt(a, 1, int(-1)).i())),
            None => b(false),
        }
    });
    reg(w, &["TFTAbilitySubsystem::RemoveActiveGameplayEffect"], |w, _, a| {
        let h = handle_of(&arg(a, 0));
        b(asc::effect_owner(w, h).is_some_and(|s| s.remove_effect(w, h, opt(a, 1, int(-1)).i())))
    });
    reg(w, &["TFTAbilityLibrary::GetOwningAbilitySystemComponentForActiveGameplayEffect"], |w, _, a| {
        let h = handle_of(&arg(a, 0));
        if h <= 0 {
            return Value::None;
        }
        asc::effect_owner(w, h).map_or(Value::None, |s| Value::Obj(s.obj()))
    });
    // (a handle is valid also when its effect has ended)
    reg(w, &["TFTAbilitySubsystem::IsHandleValid"], |_, _, a| b(handle_of(&arg(a, 0)) > 0));
    reg(w, &["TFTAbilitySubsystem::GetCurveTableRowHandleFromOptional"], |_, _, a| {
        let handle = arg(a, 0).get(crate::n!("RowHandle"));
        let (table, row) = (handle.get(crate::n!("CurveTable")), handle.get(crate::n!("RowName")));
        let row_ok = match &row {
            Value::None => false,
            Value::Str(s) => s.as_str() != "None" && !s.as_str().is_empty(),
            _ => true,
        };
        let found = !table.is_none() && row_ok;
        let v = if found { st(&[("CurveTable", table), ("RowName", row)]) } else { st(&[("CurveTable", Value::None), ("RowName", s("None"))]) };
        out(a, 1, v);
        int(if found { 0 } else { 1 })
    });
    reg(w, &["TFTAbilitySubsystem::ApplyGameplayEffectToTarget"], |w, _, a| {
        let (Some(src), Some(cls)) = (asc_v(&arg(a, 0)), ucls(&arg(a, 2))) else { return Value::new_list(Vec::new()) };
        let mut mags = arg(a, 3);
        if let Value::Place(p) = &mags {
            mags = p.get();
        }
        let level = opt(a, 4, int(1)).f();
        let stacks = opt(a, 5, int(1)).i();
        let mut out = Vec::new();
        for t in targets_of(&arg(a, 1)) {
            let Some(tgt) = asc_v(&t) else { continue };
            let spec = src.make_spec(w, cls, level, None);
            spec.stacks.set(if stacks != 0 { stacks } else { 1 });
            if let Value::Map(m) = &mags {
                for (k, v) in m.borrow().iter() {
                    spec.set_by_caller.borrow_mut().insert(T::name_of(&thaw(k)), f32r(v.f()));
                }
            }
            out.push(handle_struct(apply_spec(w, &spec, Some(&tgt))));
        }
        Value::new_list(out)
    });
    // ApplyGameplayEffectToTargetFromProjectile(Source, Projectile, TargetData, EffectClass, SetByCallerMagnitudes, Level,
    // Stacks): ApplyGameplayEffectToTarget above with the projectile between: with no ability system of the source an empty
    // list; a valid projectile that is not a pooled one becomes the context's effect causer; the spec from the source with the
    // SetByCaller tag magnitudes and the stack count; one apply per target data entry, each handle appended. Callers:
    // GA_Sona19_Spell_C (the wave's GE_Sona19_AllySpellEffect_C shield and GE_Sona19_EnemySpellEffect_C damage),
    // GA_Alune19_Spell_C (the Heartsteel damage effect on a missile's target).
    reg(w, &["TFTAbilitySubsystem::ApplyGameplayEffectToTargetFromProjectile"], |w, _, a| {
        let (Some(src), Some(cls)) = (asc_v(&arg(a, 0)), ucls(&arg(a, 3))) else { return Value::new_list(Vec::new()) };
        let mut mags = arg(a, 4);
        if let Value::Place(p) = &mags {
            mags = p.get();
        }
        let level = opt(a, 5, int(1)).f();
        let stacks = opt(a, 6, int(1)).i();
        let mut out = Vec::new();
        for t in targets_of(&arg(a, 2)) {
            let Some(tgt) = asc_v(&t) else { continue };
            let spec = src.make_spec(w, cls, level, None);
            spec.context.borrow_mut().causer = arg(a, 1).as_obj().filter(|p| !crate::natives_more::pooled(p)).cloned();
            spec.stacks.set(if stacks != 0 { stacks } else { 1 });
            if let Value::Map(m) = &mags {
                for (k, v) in m.borrow().iter() {
                    spec.set_by_caller.borrow_mut().insert(T::name_of(&thaw(k)), f32r(v.f()));
                }
            }
            out.push(handle_struct(apply_spec(w, &spec, Some(&tgt))));
        }
        Value::new_list(out)
    });
    reg(w, &["GameplayTagAssetInterface::HasMatchingGameplayTag"], |_, c, a| {
        b(c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))).map_or(false, |s| s.tags.has(T::name_of(&arg(a, 0)))))
    });
    reg(w, &["GameplayTagAssetInterface::HasAnyMatchingGameplayTags"], |_, c, a| {
        b(c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))).map_or(false, |s| s.tags.has_any(&T::names(&arg(a, 0)))))
    });
    reg(w, &["GameplayTagAssetInterface::HasAllMatchingGameplayTags"], |_, c, a| {
        b(c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))).map_or(false, |s| s.tags.has_all(&T::names(&arg(a, 0)))))
    });
    reg(w, &["TFTAbilityLibrary::ActorHasGameplayTag"], |_, _, a| b(asc_v(&arg(a, 0)).map_or(false, |s| s.tags.has(T::name_of(&arg(a, 1))))));
    reg(w, &["TFTAbilityLibrary::AddDynamicEffectTags"], |_, _, a| {
        if let Some(spec) = spec_of(&arg(a, 0)) {
            add_dynamic(&spec, &T::names(&arg(a, 1)));
        }
        Value::None
    });

    // ---------------------------------------------------------------- gameplay tag library
    reg(w, &["BlueprintGameplayTagLibrary::MakeGameplayTagContainerFromTag"], |_, _, a| T::container([T::name_of(&arg(a, 0))]));
    reg(w, &["BlueprintGameplayTagLibrary::MakeGameplayTagContainerFromArray"], |_, _, a| T::container(T::names(&arg(a, 0))));
    reg(w, &["BlueprintGameplayTagLibrary::MakeLiteralGameplayTag", "BlueprintGameplayTagLibrary::MakeLiteralGameplayTagContainer"], |_, _, a| arg(a, 0));
    reg(w, &["BlueprintGameplayTagLibrary::AddGameplayTag"], |w, _, a| {
        let (cont, tag) = (arg(a, 0), arg(a, 1));
        let name = T::name_of(&tag);
        if T::valid(&tag) && !T::names(&cont).contains(&name) {
            let Value::Struct(s) = &cont else { return w.raise("AddGameplayTag on nothing") };
            let l = s.borrow().get(&n!("GameplayTags")).cloned();
            match l {
                Some(Value::List(l)) => l.borrow_mut().push(T::tag_struct(name)),
                _ => {
                    s.borrow_mut().insert(n!("GameplayTags"), Value::new_list(vec![T::tag_struct(name)]));
                }
            }
        }
        Value::None
    });
    reg(w, &["BlueprintGameplayTagLibrary::RemoveGameplayTag"], |w, _, a| {
        let (cont, tag) = (arg(a, 0), arg(a, 1));
        let name = T::name_of(&tag);
        let Value::Struct(s) = &cont else { return w.raise("RemoveGameplayTag on nothing") };
        let tags = s.borrow().get(&n!("GameplayTags")).cloned().unwrap_or(Value::None).items();
        let keep: Vec<Value> = tags.iter().filter(|t| T::name_of(t) != name).cloned().collect();
        let changed = keep.len() != tags.len();
        s.borrow_mut().insert(n!("GameplayTags"), Value::new_list(keep));
        b(changed)
    });
    reg(w, &["BlueprintGameplayTagLibrary::AppendGameplayTagContainers"], |w, _, a| {
        let (x, y) = (arg(a, 0), arg(a, 1));
        let have = T::names(&x);
        for t in T::names(&y) {
            if !have.contains(&t) {
                let Value::Struct(s) = &x else { return w.raise("AppendGameplayTagContainers on nothing") };
                let l = s.borrow().get(&n!("GameplayTags")).cloned();
                match l {
                    Some(Value::List(l)) => l.borrow_mut().push(T::tag_struct(t)),
                    _ => {
                        s.borrow_mut().insert(n!("GameplayTags"), Value::new_list(vec![T::tag_struct(t)]));
                    }
                }
            }
        }
        Value::None
    });
    // Unreal's FGameplayTagContainer::Filter: the container's tags that match any of the other's (MatchesAny: the tag
    // or a parent of it there; bExactMatch: the tag itself). Powerful Relics.
    reg(w, &["BlueprintGameplayTagLibrary::Filter"], |_, _, a| {
        let (mine, other, exact) = (T::names(&arg(a, 0)), T::names(&arg(a, 1)), arg(a, 2).truthy());
        T::container(mine.into_iter().filter(|t| other.iter().any(|o| T::has(&[*t], *o, exact))).collect::<Vec<Name>>())
    });
    reg(w, &["BlueprintGameplayTagLibrary::HasTag"], |_, _, a| b(T::has(&T::names(&arg(a, 0)), T::name_of(&arg(a, 1)), opt(a, 2, b(false)).truthy())));
    reg(w, &["BlueprintGameplayTagLibrary::HasAnyTags"], |_, _, a| b(T::has_any(&T::names(&arg(a, 0)), &T::names(&arg(a, 1)), opt(a, 2, b(false)).truthy())));
    reg(w, &["BlueprintGameplayTagLibrary::HasAllTags"], |_, _, a| b(T::has_all(&T::names(&arg(a, 0)), &T::names(&arg(a, 1)), opt(a, 2, b(false)).truthy())));
    reg(w, &["BlueprintGameplayTagLibrary::MatchesTag"], |_, _, a| {
        let (x, y) = (T::name_of(&arg(a, 0)), T::name_of(&arg(a, 1)));
        b(if opt(a, 2, b(false)).truthy() { x == y } else { T::matches(x, y) })
    });
    reg(w, &["BlueprintGameplayTagLibrary::MatchesAnyTags"], |_, _, a| {
        let (tag, others) = (arg(a, 0), T::names(&arg(a, 1)));
        if !T::valid(&tag) {
            return b(false);
        }
        let name = T::name_of(&tag);
        b(if opt(a, 2, b(false)).truthy() { others.contains(&name) } else { others.iter().any(|o| T::matches(name, *o)) })
    });
    reg(w, &["AbilitySystemBlueprintLibrary::EqualEqual_GameplayAttributeGameplayAttribute"], |_, _, a| b(attr_name(&arg(a, 0)) == attr_name(&arg(a, 1))));
    reg(w, &["AbilitySystemBlueprintLibrary::NotEqual_GameplayAttributeGameplayAttribute"], |_, _, a| b(attr_name(&arg(a, 0)) != attr_name(&arg(a, 1))));
    reg(w, &["BlueprintGameplayTagLibrary::EqualEqual_GameplayTag"], |_, _, a| b(T::name_of(&arg(a, 0)) == T::name_of(&arg(a, 1))));
    reg(w, &["BlueprintGameplayTagLibrary::NotEqual_GameplayTag", "BlueprintGameplayTagLibrary::NotEqual_TagTag"], |_, _, a| {
        b(T::name_of(&arg(a, 0)) != T::name_of(&arg(a, 1)))
    });
    reg(w, &["BlueprintGameplayTagLibrary::IsGameplayTagValid"], |_, _, a| b(T::valid(&arg(a, 0))));
    reg(w, &["BlueprintGameplayTagLibrary::GetTagName"], |_, _, a| Value::Str(T::name_of(&arg(a, 0))));
    reg(w, &["BlueprintGameplayTagLibrary::GetNumGameplayTagsInContainer"], |_, _, a| int(T::names(&arg(a, 0)).len() as i64));
    reg(w, &["BlueprintGameplayTagLibrary::IsTagQueryEmpty"], |_, _, a| b(!arg(a, 0).get(crate::n!("QueryTokenStream")).truthy()));
    reg(w, &["BlueprintGameplayTagLibrary::BreakGameplayTagContainer"], |_, _, a| {
        out(a, 1, Value::new_list(T::names(&arg(a, 0)).into_iter().map(T::tag_struct).collect()));
        Value::None
    });

    // ---------------------------------------------------------------- tasks
    reg(w, &["AbilityTask_WaitGameplayEvent::WaitGameplayEvent"], |w, _, a| {
        let (o, _) = new_task(w, n!("AbilityTask_WaitGameplayEvent"), &arg(a, 0), |base| WaitEvent {
            base,
            watched: None,
            tag_names: vec![T::name_of(&arg(a, 1))],
            exact: opt(a, 4, b(true)).truthy(),
            once: opt(a, 3, b(false)).truthy(),
            target: asc_v(&arg(a, 2)),
            entry: RefCell::new(Vec::new()),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitGameplayEvents::WaitGameplayEvents"], |w, _, a| {
        // no task for an ability that is over, nor for no tags, a tag that is none or one named twice (T::names leaves an unset
        // tag out)
        let tags = T::names(&arg(a, 1));
        if ability_over(&arg(a, 0)) || tags.is_empty() || tags.len() < arg(a, 1).items().len() || tags.iter().enumerate().any(|(i, t)| tags[..i].contains(t)) {
            return Value::None;
        }
        // (an asked actor that is gone is no other: the ability's own system)
        let asked = Some(arg(a, 2)).filter(crate::army_events::valid);
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitGameplayEvents"), &arg(a, 0), |base| WaitEvent {
            base,
            watched: asked.clone(),
            tag_names: T::names(&arg(a, 1)),
            exact: true,
            once: opt(a, 3, b(false)).truthy(),
            target: asked.as_ref().and_then(asc_v),
            entry: RefCell::new(Vec::new()),
        });
        Value::Obj(o)
    });
    reg(w, &["AbilityTask_WaitDelay::WaitDelay"], |w, _, a| {
        let (o, _) = new_task(w, n!("AbilityTask_WaitDelay"), &arg(a, 0), |base| WaitDelay { base, delay: arg(a, 1).f(), timer: RefCell::new(None) });
        Value::Obj(o)
    });
    // GameplayTask_WaitDelay::TaskWaitDelay(TaskOwner, Time, Priority), static: Unreal's plain gameplay task, OnFinish after
    // Time as AbilityTask_WaitDelay (its owner here the ability, the script's ObjToInterfaceCast of self). Soul Awakening's
    // first second waits by it.
    reg(w, &["GameplayTask_WaitDelay::TaskWaitDelay"], |w, _, a| {
        let (o, _) = new_task(w, n!("GameplayTask_WaitDelay"), &arg(a, 0), |base| WaitDelay { base, delay: arg(a, 1).f(), timer: RefCell::new(None) });
        Value::Obj(o)
    });
    fn stages(w: &World, a: &[Value], cls: Name, kind: &'static str) -> Value {
        let Some(system) = damage_system(&arg(a, 0), &arg(a, 1)) else { return Value::None };
        let (o, _) = new_task(w, cls, &arg(a, 0), |base| WaitStages {
            base,
            kind,
            required: T::names(&arg(a, 2)),
            excluded: T::names(&arg(a, 3)),
            target: Some(system),
            f: RefCell::new(None),
        });
        Value::Obj(o)
    }
    reg(w, &["TFTAbilityTask_WaitForIncomingHeal::WaitForIncomingHeal"], |w, _, a| stages(w, a, n!("TFTAbilityTask_WaitForIncomingHeal"), "heal"));
    reg(w, &["TFTAbilityTask_WaitForIncomingShield::WaitForIncomingShield"], |w, _, a| stages(w, a, n!("TFTAbilityTask_WaitForIncomingShield"), "shield"));
    reg(w, &["TFTAbilityTask_WaitForShieldRemoved::WaitForShieldRemoved"], |w, _, a| {
        let Some(system) = damage_system(&arg(a, 0), &arg(a, 1)) else { return Value::None };
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForShieldRemoved"), &arg(a, 0), |base| WaitShieldOff {
            base,
            required: T::names(&arg(a, 2)),
            excluded: T::names(&arg(a, 3)),
            target: Some(system),
            f: RefCell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForTakeDamage::GetActiveDamageInstance", "TFTAbilityTask_WaitForDealDamage::GetActiveDamageInstance"], |_, c, a| {
        let cur = c.obj.as_ref().and_then(|o| o.ext::<WaitDamage>()).and_then(|t| t.current.borrow().clone());
        match cur {
            Some(inst) => {
                out(a, 0, Value::Struct(inst));
                int(0)
            }
            None => int(1),
        }
    });
    reg(w, &["TFTAbilityTask_WaitOnTimePassedInPhase::WaitOnTimePassedInPhase"], |w, _, a| {
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitOnTimePassedInPhase"), &arg(a, 0), |base| WaitTimeInPhase {
            base,
            time: arg(a, 1).f() as f32,
            phase: arg(a, 2).i(),
            from_end: opt(a, 4, b(false)).truthy(),
            after: opt(a, 3, b(true)).truthy(),
            fired: Cell::new(false),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitOnOvertime::WaitOnOvertime"], |w, _, a| {
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitOnOvertime"), &arg(a, 0), |base| WaitOvertime { base });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForStageRoundPhase::WaitForStageRoundPhaseChange"], |w, _, a| {
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForStageRoundPhase"), &arg(a, 0), |base| WaitPhaseChange { base, listen: RefCell::new(None), heard: Cell::new(RoundKey::default()) });
        Value::Obj(o)
    });
    register_rounds(w);
    reg(w, &["TFTAbilityTask_WaitForRoundResult::WaitForRoundResult"], |w, _, a| idle_task(w, n!("TFTAbilityTask_WaitForRoundResult"), &arg(a, 0)));
    reg(w, &["TFTAbilityTask_WaitForUnitPurchased::WaitForUnitPurchased"], |w, _, a| idle_task(w, n!("TFTAbilityTask_WaitForUnitPurchased"), &arg(a, 0)));
    reg(w, &["TFTAbilityTask_OnItemEquipped::WaitForItemEquippedToActor"], |w, _, a| idle_task(w, n!("TFTAbilityTask_OnItemEquipped"), &arg(a, 0)));
    reg(w, &["TFTAbilityTask_WaitForChampionStarUp::WaitForChampionStarUp"], |w, _, a| idle_task(w, n!("TFTAbilityTask_WaitForChampionStarUp"), &arg(a, 0)));
    reg(w, &["TFTAbilityTask_WaitForActorAddRemoveFromBoard::WaitForArmyActorAddRemovedFromBoard"], |w, _, a| {
        idle_task(w, n!("TFTAbilityTask_WaitForActorAddRemoveFromBoard"), &arg(a, 0))
    });
    reg(w, &["TFTAbilityTask_WaitForActorAddRemoveFromArmy::WaitForArmyActorAddRemovedFromArmy"], |w, _, a| {
        idle_task(w, n!("TFTAbilityTask_WaitForActorAddRemoveFromArmy"), &arg(a, 0))
    });
    reg(w, &["TFTAbilityTask_WaitForTraitCountChange::WaitForTraitCountChange"], |w, _, a| idle_task(w, n!("TFTAbilityTask_WaitForTraitCountChange"), &arg(a, 0)));
    fn wait_death(w: &World, a: &[Value], kind: &'static str, cls: Name) -> Value {
        // the named player's army: here any actor that stands for it and knows its board and team
        let mine = arg(a, 1).as_obj().filter(|p| board_of(p).is_some()).cloned();
        let (o, _) = new_task(w, cls, &arg(a, 0), |base| WaitDeath { base, kind, mine, me: RefCell::new(Weak::new()) });
        Value::Obj(o)
    }
    reg(w, &["TFTAbilityTask_WaitForActorDeath::WaitForActorDeath"], |w, _, a| wait_death(w, a, "own", n!("TFTAbilityTask_WaitForActorDeath")));
    reg(w, &["TFTAbilityTask_WaitForAllyActorDeath::WaitForAllyActorDeath"], |w, _, a| wait_death(w, a, "ally", n!("TFTAbilityTask_WaitForAllyActorDeath")));
    reg(w, &["TFTAbilityTask_WaitForEnemyActorDeath::WaitForEnemyActorDeath"], |w, _, a| wait_death(w, a, "enemy", n!("TFTAbilityTask_WaitForEnemyActorDeath")));
    reg(w, &["TFTAbilityTask_WaitForTakedown::WaitForTakedown"], |w, _, a| {
        // an ended ability, a credited actor that is gone or one without a system: no task
        let (ability, asked) = (arg(a, 0), arg(a, 2));
        if ability_over(&ability) || (asked.truthy() && !crate::army_events::valid(&asked)) {
            return Value::None;
        }
        let Some(credit) = asc_v(if asked.truthy() { &asked } else { &ability }) else { return Value::None };
        let window = match opt(a, 1, fl(0.0)) {
            Value::None => 0.0,
            v => v.f(),
        };
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForTakedown"), &ability, |base| WaitTakedown {
            base,
            credit: Some(credit),
            watched: asked_or_owner(&ability, &asked),
            window,
            seen: RefCell::new(IndexMap::default()),
            f: RefCell::new(None),
        });
        Value::Obj(o)
    });
    fn wait_tag(w: &World, a: &[Value], cls: Name, added: bool) -> Value {
        // the TFT task: an asked actor that is gone is no other, one that is there is watched. Unreal's own watches nobody
        let tft = cls == n!("TFTAbilityTask_WaitGameplayTagAdded");
        if tft && ability_over(&arg(a, 0)) {
            return Value::None;
        }
        let watched = Some(arg(a, 2)).filter(|x| tft && crate::army_events::valid(x));
        let (o, _) = new_task(w, cls, &arg(a, 0), |base| WaitTag {
            base,
            tag: T::name_of(&arg(a, 1)),
            added,
            once: opt(a, 3, b(false)).truthy(),
            target: if tft { watched.as_ref().and_then(asc_v) } else { asc_v(&arg(a, 2)) },
            payload: tft.then(|| arg(a, 2)),
            watched,
            f: RefCell::new(None),
        });
        Value::Obj(o)
    }
    reg(w, &["AbilityTask_WaitGameplayTagAdded::WaitGameplayTagAdd"], |w, _, a| wait_tag(w, a, n!("AbilityTask_WaitGameplayTagAdded"), true));
    // TFTAbilityTask_WaitGameplayTagAdded::WaitGameplayTagAddTFT(OwningAbility, Tag, OptionalExternalTarget, OnlyTriggerOnce):
    // Unreal's WaitGameplayTagAdded on a TFT actor's ability system (the tag already held: Added at once; else when its count
    // becomes 1); Added passes the target: Added(Target).
    reg(w, &["TFTAbilityTask_WaitGameplayTagAdded::WaitGameplayTagAddTFT"], |w, _, a| wait_tag(w, a, n!("TFTAbilityTask_WaitGameplayTagAdded"), true));
    reg(w, &["AbilityTask_WaitGameplayTagRemoved::WaitGameplayTagRemove"], |w, _, a| wait_tag(w, a, n!("AbilityTask_WaitGameplayTagRemoved"), false));
    reg(w, &["AbilityTask_WaitAttributeChange::WaitForAttributeChange"], |w, _, a| {
        let (o, _) = new_task(w, n!("AbilityTask_WaitAttributeChange"), &arg(a, 0), |base| WaitAttribute {
            base,
            attr: attr_waited(&asc_v(&arg(a, 5)), &arg(a, 0), &arg(a, 1)),
            target: asc_v(&arg(a, 5)),
            f: RefCell::new(None),
            once: opt(a, 4, b(true)).truthy(),
        });
        Value::Obj(o)
    });
    fn wait_damage(w: &World, a: &[Value], cls: Name, side: &'static str) -> Value {
        let (ability, asked) = (arg(a, 0), arg(a, 3));
        // (the deal task's asked actor must be there still; the take task does not ask that and watches nobody)
        let deal = side == "deal";
        if ability_over(&ability) || (deal && asked.truthy() && !crate::army_events::valid(&asked)) {
            return Value::None;
        }
        let Some(system) = damage_system(&ability, &asked) else { return Value::None };
        let (o, _) = new_task(w, cls, &ability, |base| WaitDamage {
            base,
            side,
            required: T::names(&arg(a, 1)),
            excluded: T::names(&arg(a, 2)),
            target: Some(system),
            watched: if deal { asked_or_owner(&ability, &asked) } else { Value::None },
            current: RefCell::new(None),
            f: RefCell::new(None),
        });
        Value::Obj(o)
    }
    reg(w, &["TFTAbilityTask_WaitForTakeDamage::WaitForTakeDamage"], |w, _, a| wait_damage(w, a, n!("TFTAbilityTask_WaitForTakeDamage"), "take"));
    // GA_19_Prodigy_AllyHeal_C listens to ally spell damage by it
    reg(w, &["TFTAbilityTask_WaitForAllyDealDamage::WaitForAllyDealDamage"], |w, _, a| {
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForAllyDealDamage"), &arg(a, 0), |base| WaitAllyDealDamage {
            base,
            required: T::names(&arg(a, 1)),
            excluded: T::names(&arg(a, 2)),
            army: arg(a, 3).as_obj().cloned(),
            fs: RefCell::new(Vec::new()),
            board_handle: Cell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForDealDamage::WaitForDealDamage"], |w, _, a| wait_damage(w, a, n!("TFTAbilityTask_WaitForDealDamage"), "deal"));
    reg(w, &["AbilityTask_Repeat::RepeatAction"], |w, _, a| {
        let (o, _) = new_task(w, n!("AbilityTask_Repeat"), &arg(a, 0), |base| Repeat {
            base,
            interval: arg(a, 1).f(),
            total: arg(a, 2).i(),
            done: Cell::new(0),
            timer: RefCell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["AbilityTask_WaitAttributeChangeThreshold::WaitForAttributeChangeThreshold"], |w, _, a| {
        let (o, _) = new_task(w, n!("AbilityTask_WaitAttributeChangeThreshold"), &arg(a, 0), |base| WaitThreshold {
            base,
            num: attr_waited(&asc_v(&arg(a, 5)), &arg(a, 0), &arg(a, 1)),
            den: None,
            comparison: arg(a, 2).i(),
            value: arg(a, 3).f(),
            once: opt(a, 4, b(false)).truthy(),
            target: asc_v(&arg(a, 5)),
            matched: Cell::new(false),
            fns: RefCell::new(Vec::new()),
            last: Cell::new((0.0, 0.0)),
            timer: RefCell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["AbilityTask_WaitAttributeChangeRatioThreshold::WaitForAttributeChangeRatioThreshold"], |w, _, a| {
        let (o, _) = new_task(w, n!("AbilityTask_WaitAttributeChangeRatioThreshold"), &arg(a, 0), |base| WaitThreshold {
            base,
            num: attr_waited(&asc_v(&arg(a, 6)), &arg(a, 0), &arg(a, 1)),
            // (one of a set the system lacks reads 0 and never changes)
            den: attr_waited(&asc_v(&arg(a, 6)), &arg(a, 0), &arg(a, 2)).or_else(|| attr_name(&arg(a, 2)).map(|_| n!("@no such set"))),
            comparison: arg(a, 3).i(),
            value: arg(a, 4).f(),
            once: opt(a, 5, b(false)).truthy(),
            target: asc_v(&arg(a, 6)),
            matched: Cell::new(false),
            fns: RefCell::new(Vec::new()),
            last: Cell::new((0.0, 0.0)),
            timer: RefCell::new(None),
        });
        Value::Obj(o)
    });
    // (it wants a TFT actor: none without one)
    reg(w, &["TFTAbilityTask_WaitForGameplayEffectClassStackChange::WaitForGameplayEffectClassStackChange"], |w, _, a| {
        let (Some(asc), Some(cls)) = (asc_v(&arg(a, 1)), arg(a, 2).class_name()) else { return Value::None };
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForGameplayEffectClassStackChange"), &arg(a, 0), |base| WaitStackChange {
            base,
            asc,
            cls,
            bound: RefCell::new(Vec::new()),
            applied: RefCell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["AbilityTask_WaitGameplayEffectRemoved::WaitForGameplayEffectRemoved"], |w, _, a| {
        let (o, _) = new_task(w, n!("AbilityTask_WaitGameplayEffectRemoved"), &arg(a, 0), |base| WaitEffectRemoved { base, handle: handle_of(&arg(a, 1)), bound: RefCell::new(None) });
        Value::Obj(o)
    });
    reg(
        w,
        &[
            "TFTAbilityTask_WaitForCombatResolved::WaitForCombatResolved",
            "TFTAbilityTask_WaitForAbilityActivateOnTarget::WaitForAbilityActivateOnTarget",
            "TFTAbilityTask_OnReinforcementArmyTravelEvent::OnReinforcementArmyTravelEvent",
        ],
        |w, c, a| idle_task(w, c.name, &arg(a, 0)),
    );
    reg(
        w,
        &["AbilityAsync_WaitGameplayTagAdded::WaitGameplayTagAddToActor", "AbilityAsync_WaitGameplayTagRemoved::WaitGameplayTagRemoveFromActor"],
        |w, c, a| {
            let added = c.name.as_str().contains("Added") || c.name.as_str().contains("Add");
            let cls = if added { n!("AbilityAsync_WaitGameplayTagAdded") } else { n!("AbilityAsync_WaitGameplayTagRemoved") };
            let o = w.make_obj(cls, cls, w.image.class_defaults(cls), None);
            let stt = AsyncState {
                asc: asc_v(&arg(a, 0)),
                tag: T::name_of(&arg(a, 1)),
                added,
                once: opt(a, 2, b(false)).truthy(),
                on: true,
                f: RefCell::new(None),
                dead: Cell::new(false),
            };
            *o.n.borrow_mut() = Value::Ext(Rc::new(stt));
            Value::Obj(o)
        },
    );
    reg(w, &["BlueprintAsyncActionBase::Activate"], |w, c, _| {
        let Some(o) = c.obj.clone() else { return Value::None };
        if crate::ride::tag_count_activate(w, &o) {
            return Value::None; // an action of its own kind (ride.rs: the tag count)
        }
        if async_event_activate(&o) {
            return Value::None;
        }
        if crate::augments_rest::custom_filter_activate(w, &o) {
            return Value::None; // CreateCustomDataTableFilter's action (augments_rest.rs)
        }
        let Some(stt) = async_state(&o) else { return Value::None };
        let Some(asc) = stt.asc.clone() else { return Value::None };
        let ow = Rc::downgrade(&o);
        let tell = move |w: &World, o: &ObjRef, added: bool| {
            let list = o.get(if added { n!("Added") } else { n!("Removed") }).unwrap_or(Value::None);
            w.fire(&list, &[]);
        };
        let s2 = Rc::downgrade(&stt);
        let f: TagEvent = Rc::new(move |w: &World, _tag: Name, count: i64| {
            let (Some(stt), Some(o)) = (s2.upgrade(), ow.upgrade()) else { return };
            // the count it waits for exactly, 1 or 0: a tag that comes twice in one step is not told
            if stt.dead.get() || count != if stt.added { 1 } else { 0 } {
                return;
            }
            tell(w, &o, stt.added);
            if stt.once {
                stt.dead.set(true);
            }
        });
        asc.tags.listen(stt.tag, TagKind::NewOrRemoved, &f);
        *stt.f.borrow_mut() = Some(f);
        if asc.tags.has(stt.tag) == stt.added {
            let list = o.get(if stt.added { n!("Added") } else { n!("Removed") }).unwrap_or(Value::None);
            w.fire(&list, &[]);
            if stt.once {
                stt.dead.set(true);
            }
        }
        Value::None
    });
    reg(w, &["AbilityAsync::EndAction"], |_, c, _| {
        let Some(o) = c.obj.clone() else { return Value::None };
        if crate::ride::tag_count_end(&o) {
            return Value::None; // an action of its own kind (ride.rs: the tag count)
        }
        if async_event_end(&o) {
            return Value::None;
        }
        if let Some(stt) = async_state(&o) {
            stt.dead.set(true);
            if let (Some(f), Some(asc)) = (stt.f.borrow().as_ref(), stt.asc.as_ref()) {
                asc.tags.unlisten(stt.tag, TagKind::NewOrRemoved, f);
            }
        }
        Value::None
    });
    reg(w, &["AbilityAsync_WaitGameplayEvent::WaitGameplayEventToActor"], |w, _, a| {
        let cls = n!("AbilityAsync_WaitGameplayEvent");
        let o = w.make_obj(cls, cls, w.image.class_defaults(cls), None);
        let stt = AsyncEvent { asc: asc_v(&arg(a, 0)), tag: T::name_of(&arg(a, 1)), once: opt(a, 2, b(false)).truthy(), exact: opt(a, 3, b(true)).truthy(), f: RefCell::new(None), dead: Cell::new(false) };
        *o.n.borrow_mut() = Value::Ext(Rc::new(stt));
        Value::Obj(o)
    });
    reg(w, &["AbilityAsync_WaitAttributeChanged::WaitForAttributeChanged"], |w, _, a| {
        let cls = n!("AbilityAsync_WaitAttributeChanged");
        let o = w.make_obj(cls, n!("WaitAttributeChanged"), w.image.class_defaults(cls), None);
        let asc = asc_v(&arg(a, 0));
        let name = asc.as_ref().and_then(|s| asc::attr_on(s, &arg(a, 1)));
        let once = opt(a, 2, b(false)).truthy();
        let stt = Rc::new(AsyncState { asc: None, tag: crate::n!(""), added: false, once, on: true, f: RefCell::new(None), dead: Cell::new(false) });
        *o.n.borrow_mut() = Value::Ext(stt.clone());
        if let (Some(asc), Some(name)) = (asc, name) {
            if !name.as_str().is_empty() {
                let ow = Rc::downgrade(&o);
                let s2 = Rc::downgrade(&stt);
                let attribute = arg(a, 1);
                let f: asc::AttrListener = Rc::new(move |w: &World, _n: Name, old: f64, new: f64| {
                    let (Some(stt), Some(o)) = (s2.upgrade(), ow.upgrade()) else { return };
                    if !stt.dead.get() && stt.on {
                        let list = o.get(n!("Changed")).unwrap_or(Value::None);
                        w.fire(&list, &[attribute.clone(), fl(new), fl(old)]);
                        if stt.once {
                            stt.dead.set(true);
                        }
                    }
                });
                asc.attr_listeners.borrow_mut().entry(name).or_default().push(f);
            }
        }
        Value::Obj(o)
    });

    // ---------------------------------------------------------------- effect queries and more
    reg(w, &["TFTAbilityLibrary::GetActiveGameplayEffectHandleOnActor"], |w, _, a| handles_of(w, asc_v(&arg(a, 0)).as_ref(), ucls(&arg(a, 1)), None));
    reg(w, &["TFTAbilitySubsystem::GetActiveGameplayEffectHandlesOfEffectClass"], |w, _, a| handles_of(w, asc_v(&arg(a, 0)).as_ref(), ucls(&arg(a, 1)), None));
    reg(w, &["TFTAbilitySubsystem::HasActiveGameplayEffectOfClassFromActor"], |_, _, a| {
        let (asc, src) = (asc_v(&arg(a, 0)), asc_v(&arg(a, 1)));
        let (Some(asc), Some(cls)) = (asc, ucls(&arg(a, 2))) else { return b(false) };
        let any = asc.effects.borrow().values().any(|e| {
            e.spec.cls == cls
                && match &src {
                    None => true,
                    Some(s) => e.spec.source.as_ref().map_or(false, |x| Rc::ptr_eq(x, s)),
                }
        });
        b(any)
    });
    reg(w, &["TFTAbilitySubsystem::CancelAbilitiesWithTag"], |w, _, a| {
        let asc = asc_v(&arg(a, 0));
        let names = T::names(&arg(a, 1));
        let Some(asc) = asc else { return Value::None };
        let destroyed = actor_ext(&asc.owner()).map_or(false, |e| e.actor().unwrap().destroyed.get());
        if names.is_empty() || destroyed {
            return Value::None;
        }
        asc.cancel_with_tags(w, &names, None, None);
        Value::None
    });
    reg(w, &["TFTWorldSubsystem::GetGameTime"], |w, _, _| fl(w.now.get()));
    reg(w, &["TFTToastPlayerSubsystem::QueueToast"], |_, _, _| Value::None);
    reg(w, &["AbilitySystemComponent::GetActiveEffects"], |w, c, a| {
        let asc = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        let q = match arg(a, 0) {
            v @ Value::Struct(_) => v,
            _ => Value::new_struct(IndexMap::default()),
        };
        handles_of(w, asc.as_ref(), None, Some(&|eff: &Rc<Eff>| !eff.removed.get() && effect_query_matches(w, &q, eff)))
    });
    reg(w, &["BlueprintGameplayTagLibrary::MakeGameplayTagQuery_MatchAnyTags"], |_, _, a| T::make_query(1, T::names(&arg(a, 0))));
    reg(w, &["BlueprintGameplayTagLibrary::MakeGameplayTagQuery_MatchAllTags"], |_, _, a| T::make_query(2, T::names(&arg(a, 0))));
    reg(w, &["BlueprintGameplayTagLibrary::MakeGameplayTagQuery_MatchNoTags"], |_, _, a| T::make_query(3, T::names(&arg(a, 0))));
    reg(w, &["BlueprintGameplayTagLibrary::MakeGameplayTagQuery"], |_, _, a| arg(a, 0));
    reg(w, &["BlueprintGameplayTagLibrary::DoesContainerMatchTagQuery"], |_, _, a| b(T::query_matches(&arg(a, 1), &T::names(&arg(a, 0)))));
    // Valid is the number alone (not -1), for ever; Active also asks that the handle's system still holds the effect, not
    // marked removed. Hullcrusher and Small Squad keep the handle of the bonus they took off and put it on again when it is not
    // active any more.
    reg(w, &["AbilitySystemBlueprintLibrary::IsActiveGameplayEffectHandleValid"], |_, _, a| b(handle_of(&arg(a, 0)) != -1));
    reg(w, &["AbilitySystemBlueprintLibrary::IsActiveGameplayEffectHandleActive"], |w, _, a| {
        b(handle_of(&arg(a, 0)) != -1 && effect_of(w, &arg(a, 0)).is_some_and(|e| !e.removed.get()))
    });
    // the active effect's definition (its class's default object) and the ability system it is on (Thief's Gloves,
    // Horizon Focus, the Sprykin ride)
    reg(w, &["AbilitySystemBlueprintLibrary::GetGameplayEffectFromActiveEffectHandle"], |w, _, a| {
        effect_of(w, &arg(a, 0)).and_then(|e| w.image.cdo(e.spec.cls)).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::GetAbilitySystemComponentFromActiveGameplayEffectHandle"], |w, _, a| {
        effect_of(w, &arg(a, 0)).map(|e| Value::Obj(e.target.obj())).unwrap_or(Value::None)
    });
    // UAbilitySystemComponent::GetGameplayEffectCount(SourceGameplayEffect, OptionalInstigatorFilterComponent,
    // bEnforceOnGoingCheck): the stacks of the active effects of exactly that class, from that instigator when one is
    // named, the inhibited ones left out when bEnforceOnGoingCheck. (Celestial Blessing, Money Hungry.)
    reg(w, &["AbilitySystemComponent::GetGameplayEffectCount"], |_, c, a| {
        let Some(s) = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))) else { return int(0) };
        let Some(cls) = arg(a, 0).class_name() else { return int(0) };
        let filter = arg(a, 1).as_obj().cloned().and_then(|o| asc_v(&Value::Obj(o)));
        let ongoing = arg(a, 2).truthy();
        let n: i64 = s
            .effects
            .borrow()
            .values()
            .filter(|e| !e.removed.get() && e.spec.cls == cls && !(ongoing && e.inhibited.get()))
            .filter(|e| filter.as_ref().map_or(true, |f| e.spec.source.as_ref().map_or(false, |x| Rc::ptr_eq(x, f))))
            .map(|e| e.stacks.get())
            .sum();
        int(n)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::GetActiveGameplayEffectStackCount"], |w, _, a| int(effect_of(w, &arg(a, 0)).map_or(0, |e| e.stacks.get())));
    // the spec's duration, -1 for an infinite effect; the time left in single precision, not held at 0
    fn spec_duration(e: &Rc<Eff>) -> f64 {
        if fnum(&e.spec.defn, n!("DurationPolicy"), 0.0) as i64 == INFINITE {
            -1.0
        } else {
            f32r(e.duration.get())
        }
    }
    reg(w, &["AbilitySystemBlueprintLibrary::GetActiveGameplayEffectTotalDuration"], |w, _, a| fl(effect_of(w, &arg(a, 0)).map_or(0.0, |e| spec_duration(&e))));
    reg(w, &["AbilitySystemBlueprintLibrary::GetActiveGameplayEffectRemainingDuration"], |w, _, a| {
        fl(match effect_of(w, &arg(a, 1)) {
            None => 0.0,
            Some(e) => {
                let d = spec_duration(&e);
                if d == -1.0 {
                    -1.0
                } else {
                    f32r(d - f32r(f32r(w.now.get()) - f32r(e.start.get())))
                }
            }
        })
    });
    reg(w, &["AbilitySystemBlueprintLibrary::TargetDataHasActor"], |_, _, a| b(targets_of(&arg(a, 0)).len() as i64 > opt(a, 1, int(0)).i()));
    // The context of the active effect that granted the ability.
    reg(w, &["GameplayAbility::GetGrantedByEffectContext"], |_, c, _| {
        if let Some((_, ab)) = ability_c(c) {
            let s = ab.asc();
            let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
            for e in effs {
                if !e.removed.get() && e.granted.borrow().iter().any(|g| Rc::ptr_eq(g, &ab.spec)) {
                    return st(&[("@ctx", Value::Ext(e.spec.clone()))]);
                }
            }
        }
        st(&[("@ctx", Value::None), ("@source", Value::None)])
    });
    reg(w, &["TFTAbilityLibrary::GetEffectContext", "AbilitySystemComponent::MakeEffectContext"], |_, c, a| {
        let spec = arg(a, 0);
        if spec_of(&spec).is_some() {
            return st(&[("@ctx", spec)]);
        }
        let source = match ability_c(c) {
            Some((_, ab)) => Value::Obj(ab.asc().owner()),
            None => match c.obj.as_ref().and_then(|o| o.ext::<AscN>()) {
                Some(s) => Value::Obj(s.owner()),
                None => Value::None,
            },
        };
        st(&[("@ctx", Value::None), ("@source", source)])
    });
    reg(
        w,
        &[
            "AbilitySystemBlueprintLibrary::EffectContextGetInstigatorActor",
            "AbilitySystemBlueprintLibrary::EffectContextGetOriginalInstigatorActor",
        ],
        |_, _, a| {
            let ctx = arg(a, 0);
            if !matches!(ctx, Value::Struct(_)) {
                return Value::None;
            }
            if let Some(spec) = spec_of(&ctx.get(crate::n!("@ctx"))) {
                if let Some(s) = &spec.source {
                    return Value::Obj(s.owner());
                }
            }
            ctx.get(crate::n!("@source"))
        },
    );
    // (the projectile an effect came from, else its instigator's actor)
    reg(w, &["AbilitySystemBlueprintLibrary::EffectContextGetEffectCauser"], |_, _, a| {
        let ctx = arg(a, 0);
        if !matches!(ctx, Value::Struct(_)) {
            return Value::None;
        }
        spec_of(&ctx.get(crate::n!("@ctx"))).and_then(|s| s.causer()).map_or_else(|| ctx.get(crate::n!("@source")), Value::Obj)
    });
    // AbilitySystemBlueprintLibrary::EffectContextSetOrigin / EffectContextGetOrigin: a context's origin, the zero vector
    // without one. GA_Trickshot19_BounceComputer_C keeps the bounce count in the X of the event's context.
    reg(w, &["AbilitySystemBlueprintLibrary::EffectContextSetOrigin"], |_, _, a| {
        let ctx = arg(a, 0);
        if matches!(ctx, Value::Struct(_)) {
            crate::py::set_field(&ctx, "@origin", arg(a, 1));
        }
        Value::None
    });
    reg(w, &["AbilitySystemBlueprintLibrary::EffectContextGetOrigin"], |_, _, a| match arg(a, 0).get(crate::n!("@origin")) {
        Value::Struct(o) => Value::Struct(o),
        _ => crate::vm::xyz(0.0, 0.0, 0.0),
    });
    // The source object: an effect made with no ability has its source's actor; one an ability makes has the ability SPEC's
    // SourceObject, never the ability itself (GA_Yuumi19_EnemyDiscHandler_C casts it to an actor).
    reg(w, &["AbilitySystemBlueprintLibrary::EffectContextGetSourceObject"], |_, _, a| {
        match spec_of(&arg(a, 0).get(crate::n!("@ctx"))) {
            Some(spec) => spec.source_object().map_or(Value::None, Value::Obj),
            None => Value::None,
        }
    });
    // TFTGameplayModMagnitudeCalculation::GetOptionalSetByCallerMagnitudeByTag(Spec, Tag): the spec's SetByCaller value of the
    // tag, else 0.
    reg(w, &["TFTGameplayModMagnitudeCalculation::GetOptionalSetByCallerMagnitudeByTag"], |_, _, a| {
        let Some(spec) = spec_of(&arg(a, 0)) else { return fl(0.0) };
        fl(spec.sbc(T::name_of(&arg(a, 1)), 0.0))
    });
    // UGameplayModMagnitudeCalculation::K2_GetCapturedAttributeMagnitude: the first of the class's RelevantAttributesToCapture
    // for the attribute, read from its AttributeSource (0 the spec's source, 1 its target); 0 with none. The capture stays
    // linked, so the effect is evaluated again when the attribute changes (MMC_SteadfastHeart_Base captures the target's Health
    // and HealthMax so).
    reg(w, &["GameplayModMagnitudeCalculation::K2_GetCapturedAttributeMagnitude"], |w, c, a| {
        let Some(name) = attr_name(&arg(a, 1)).filter(|n| !n.as_str().is_empty()) else { return fl(0.0) };
        let Some(spec) = spec_of(&arg(a, 0)) else { return fl(0.0) };
        let tgt = spec.context.borrow().target.clone();
        let defs = c.obj.as_ref().and_then(|o| o.get(n!("RelevantAttributesToCapture"))).unwrap_or(Value::None);
        let Some(def) = defs.items().into_iter().find(|d| attr_name(&d.get(n!("AttributeToCapture"))) == Some(name)) else {
            return fl(0.0);
        };
        fl(crate::asc::captured_attribute(w, &spec, tgt.as_ref(), &def, 0, 0).unwrap_or(0.0))
    });
    // TFTDamageSubsystem::GetCapturedCalculationHealthPercent(Calculation, EffectSpec, CaptureSource): no valid calculation ->
    // 0; the captured HealthMax of that source, 0 -> 0; else the captured Health / HealthMax, as a float. Only an attribute the
    // calculation's RelevantAttributesToCapture names from that same source counts; no such entry: 0. The live value stands for
    // the captured one: no calculation of the data takes a snapshot capture and no modifier has tag requirements.
    reg(w, &["TFTDamageSubsystem::GetCapturedCalculationHealthPercent"], |w, _, a| {
        let Value::Obj(calc) = arg(a, 0) else { return fl(0.0) };
        let Some(spec) = spec_of(&arg(a, 1)) else { return fl(0.0) };
        let source = arg(a, 2).i();
        let tgt = spec.context.borrow().target.clone();
        let defs = calc.get(n!("RelevantAttributesToCapture")).unwrap_or(Value::None);
        let captured = |name: Name| -> f64 {
            let Some(def) = defs.items().into_iter().find(|d| attr_name(&d.get(n!("AttributeToCapture"))) == Some(name) && d.get(n!("AttributeSource")).i() == source) else {
                return 0.0;
            };
            crate::asc::captured_attribute(w, &spec, tgt.as_ref(), &def, 0, 0).unwrap_or(0.0)
        };
        let max = captured(n!("HealthMax")) as f32;
        if max == 0.0 {
            return fl(0.0);
        }
        fl((captured(n!("Health")) as f32 / max) as f64)
    });
    reg(w, &["GameplayModMagnitudeCalculation::GetSourceAggregatedTags","GameplayModMagnitudeCalculation::GetSourceActorTags"], |_, _, a| {
        match spec_of(&arg(a, 0)).and_then(|s| s.source.clone()) {
            Some(src) => T::container(src.tags.all()),
            None => T::container(Vec::<Name>::new()),
        }
    });
    reg(w, &["GameplayModMagnitudeCalculation::GetTargetAggregatedTags", "GameplayModMagnitudeCalculation::GetTargetActorTags"], |_, _, a| {
        match spec_of(&arg(a, 0)).and_then(|s| s.context.borrow().target.clone()) {
            Some(t) => T::container(t.tags.all()),
            None => T::container(Vec::<Name>::new()),
        }
    });
    reg(w, &["TFTAbilityLibrary::GrantAndTryActivateAbility"], |w, _, a| {
        let ability = arg(a, 0);
        let (Some(asc), Some(ab)) = (asc_v(&arg(a, 2)), ability.as_obj()) else { return Value::None };
        // the level is stored as given (0 stays 0)
        let lv = opt(a, 1, int(1)).i();
        // The pattern's own fields over its defaults: the ability given has the fields of the object itself, not only its
        // class's. The scripts spawn the pattern and write its fields before passing it (GA_GrantDataAsLootWithRoundDelay:
        // SpawnObject(GA_GrantDataAsLoot_C), its Data To Grant, LootOrb, ...; GA_GrantDataToBenchWithRoundDelay the same).
        let mut params: IndexMap<Name, Value> = (*ab.defaults()).clone();
        for (k, v) in ab.props().iter() {
            params.insert(*k, v.clone());
        }
        let td = arg(a, 4);
        if target_data(&td).is_some() {
            params.insert(n!("@grant_target_data"), td);
        }
        // every such spec is marked "activate once" and "remove after activation", whatever the last parameter
        // (RemoveAfterActivation) says: it goes when its run ends, and at once when it does not start. Asked while the owner's
        // ability list is locked it waits (AscN::give_once)
        asc.give_once(w, ab.cls, lv, Some(params), arg(a, 3).as_obj().cloned());
        Value::None
    });
    reg(
        w,
        &["TFTAbilityTask_WaitForTakeDamage::RegisterGameplayEffectToActiveDamage", "TFTAbilityTask_WaitForDealDamage::RegisterGameplayEffectToActiveDamage"],
        |w, c, a| {
            let cur = c.obj.as_ref().and_then(|o| o.ext::<WaitDamage>()).and_then(|t| t.current.borrow().clone());
            let Some(inst) = cur else { return Value::None };
            let Some(spec) = spec_of(&arg(a, 0)) else { return Value::None };
            if !inst.borrow().contains_key(&n!("riders")) {
                return Value::None;
            }
            let defn = &spec.defn;
            if fnum(defn, n!("DurationPolicy"), 0.0) as i64 != 1 || scalable(w, &fd(defn, n!("Period")), spec.level.get()) > 0.0 {
                return Value::None;
            }
            let target = opt(a, 1, int(0)).i();
            let who = if target == 0 { inst_asc(&inst, n!("SourceASC")) } else { inst_asc(&inst, n!("TargetASC")) };
            let Some(who) = who else { return Value::None };
            let h = apply_spec(w, &spec, Some(&who));
            let eff = who.effects.borrow().get(&h).cloned();
            if let Some(eff) = eff {
                hold_effect(w, &eff, true);
                if let Value::List(l) = inst_get(&inst, n!("riders")) {
                    l.borrow_mut().push(Value::Ext(eff));
                }
            }
            Value::None
        },
    );
}

fn add_dynamic(spec: &Rc<SpecN>, names: &[Name]) {
    let mut d = spec.dynamic_tags.borrow_mut();
    for t in names {
        if !d.contains(t) {
            d.push(*t);
        }
    }
}
