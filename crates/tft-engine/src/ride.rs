//! A ride: one unit carried by another (Annie and her Tibbers): what its script asks of the engine, and a unit that
//! fights off its hex.
//!   - The combat list takes an army entry at OffGrid unless it holds Army.Actor.SkipOffGridCombatRegistration: moved
//!   off the grid a unit stays in its fight's list and acts in its own place in the walk; it stands on no hex, so
//!   nothing that walks the board's hexes sees it.
//!   - (TFTAttachedMovement) The carried one stands where its carrier stood at the last evaluate and faces its way: a
//!   unit move like any other (natives_tft.rs Glide, GlideKind::Attached).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::asc::{self, *};
use crate::board::py_hypot;
use crate::n;
use crate::natives_gas::{asc_v, handle_struct, idle_task, new_task};
use crate::py::*;
use crate::tags::{self as T, TagEvent, TagKind};
use crate::value::*;
use crate::world::{Board, World};

fn actor(o: &ObjRef) -> Option<ExtRef> {
    actor_ext(o)
}

macro_rules! act {
    ($e:expr) => {
        $e.actor().unwrap()
    };
}

fn flag(u: &ObjRef, key: Name) -> bool {
    u.props().get(&key).map_or(false, |v| v.truthy())
}

fn drop_prop(u: &ObjRef, key: Name) {
    u.props_mut().shift_remove(&key);
}

// ---------------------------------------------------------------- a unit off its hex in its fight
/// TFTArmy::AddActor(actor, OffGrid): true when the actor stays in its fight.
pub fn put_off_grid(w: &World, board: Option<Rc<Board>>, u: &ObjRef) -> bool {
    u.set(n!("@off_grid"), Value::Bool(true));
    let Some(board) = board else { return false };
    let e = actor(u).unwrap();
    let a = act!(e);
    // An actor spawned in the fight and put off the grid at once (the Crimson Raptor's minis) joins the fight's list
    // off the grid: it carries Combat.InCombat and Army.Location.OffGrid with no hex and rides its socket.
    // (a combat that is over and not taken apart enters it all the same)
    let new_here = board.listed()
        && !a.destroyed.get()
        && a.board().map_or(false, |b| Rc::ptr_eq(&b, &board))
        && !board.all_units().iter().any(|v| Rc::ptr_eq(v, u));
    if crate::env_once!("FC_JOINS").is_some() {
        eprintln!("JOINS {:.3} {} new {new_here} listed {} state {} left {} off {} destroyed {} in {} tag {}", w.now.get(), u.name, board.listed(), board.state.get(), a.left.get(), board.off_list(u), a.destroyed.get(), board.all_units().iter().any(|v| Rc::ptr_eq(v, u)), a.asc.tags.has(n!("Combat.InCombat")));
    }
    if new_here {
        a.left.set(false);
        a.list_index.set(board.units.borrow().len());
        board.units.borrow_mut().push(u.clone());
        board.joins(w, u); // inside the combat update it waits for the merge; else Combat.InCombat comes below
    }
    if a.left.get() || !a.board().map_or(false, |b| Rc::ptr_eq(&b, &board)) || !board.all_units().iter().any(|v| Rc::ptr_eq(v, u)) {
        return false;
    }
    a.set_coord(w, None);
    a.shown.set(None);
    // its army entry's slot: an entry made for it starts at slot 0; one it had keeps its slot, only the location is
    // written
    if new_here {
        a.home_slot.set(0);
    }
    // a unit that joined the list at planning's end (a summon) after the fight's makers took their own units into
    // combat carries Combat.InCombat from here
    // (one the combat had let go at its end, state 2, has its entry there still: nothing is done to it)
    if !board.off_list(u) && (new_here || board.state.get() != 2) && !a.asc.tags.has_exact(n!("Combat.InCombat")) {
        a.asc.tags.add(w, n!("Combat.InCombat"), 1);
        board.joined(w, u);
    }
    true
}

/// The actor goes to the board: no longer off the grid. (A ride on a holder is its timeline's move: it ends with the
/// timeline.)
pub fn back_on_grid(_w: &World, u: &ObjRef) {
    drop_prop(u, n!("@off_grid"));
}

/// A unit fighting off its hex.
pub fn fights_off_grid(u: &ObjRef) -> bool {
    let Some(e) = actor(u) else { return false };
    let a = act!(e);
    a.coord.get().is_none() && !a.left.get() && flag(u, n!("@off_grid"))
}

/// The auto-attack target rule for a source on no hex: (target, kept). It is the rule of a unit on a hex
/// (natives_tft.rs aa_rule_pick), which measures from the hex held before with no way searched, and compares the same
/// roots, heights and tilt with them, and the same candidates.
pub fn name_target_off_grid(w: &World, u: &ObjRef) -> (Option<ObjRef>, bool) {
    // a source on the combat's pending list has no combat and no grid for the search, and one off the grid stands on
    // none the old target could stand on too: nobody
    if actor(u).and_then(|e| act!(e).board()).is_none_or(|b| b.off_list(u)) {
        return (None, false);
    }
    let (target, reach) = crate::natives_tft::aa_rule_pick(w, u, false);
    (target, reach.is_none())
}

/// SetSavedActorTargetWithRules for a unit on no hex: the way is searched only from a slot, so the next node is (-1,
/// -1) and the distance -1 for every target; the rest is as for any unit: a changed target asks FaceTarget after the
/// store when it should be faced, none cancels the face move (whether the turn shows is the rotation layers' matter:
/// an attached rider's lies above).
pub fn pick_target_off_grid(w: &World, u: &ObjRef, face: bool) {
    u.set(n!("@by_rules"), Value::Bool(true));
    let (chosen, kept) = name_target_off_grid(w, u);
    let e = actor(u).unwrap();
    let a = act!(e);
    a.next_node.set(None);
    a.path_distance.set(-1);
    if kept {
        return;
    }
    if a.set_target(w, chosen.clone()) && face {
        crate::natives_tft::face_stored(w, u);
    }
}

// ---------------------------------------------------------------- what the ride manager's script asks
/// AbilityTask_WaitGameplayEffectApplied_Self, the form with queries, and
/// AbilityTask_WaitGameplayEffectApplied_Target (`to_target`: the effects the system applies, OnApplied(target, ...);
/// its four filters are tag requirements, `reqs`). The target data filter and the periodic effects are not followed:
/// every caller gives an empty filter and false.
pub struct WaitEffectApplied {
    base: TaskBase,
    listen: Option<Rc<AscN>>,
    queries: [Value; 4],
    to_target: bool,
    reqs: bool,
    once: bool,
    /// OnReceived only: any application while it tells is refused
    locked: Cell<bool>,
    /// the effect classes the stock task is telling of now; an application of one of them is refused, of another
    /// class told inside the telling
    telling: RefCell<Vec<Name>>,
    f: RefCell<Option<(Rc<AscN>, asc::HeardListener)>>,
    /// the delegate it calls: OnApplied, or OnReceived (TFTAbilityTask_WaitGameplayEffectReceivedWithAssetTags)
    event: Name,
}
crate::task_obj!(WaitEffectApplied, "WaitEffectApplied");

impl Task for WaitEffectApplied {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let Some(asc) = self.listen.clone() else { return };
        let me = Rc::downgrade(&self);
        let f: asc::HeardListener = Rc::new(move |w: &World, h: &Heard| {
            let Some(t) = me.upgrade() else { return };
            match h {
                Heard::Applied(spec, handle) if !t.to_target => t.heard(w, spec, None, *handle),
                Heard::AppliedTo(spec, target, handle) if t.to_target => t.heard(w, spec, Some(target), *handle),
                _ => {}
            }
        });
        asc.heard.borrow_mut().entry(self.kind()).or_default().push(f.clone());
        *self.f.borrow_mut() = Some((asc, f));
    }
    fn cleanup(&self, _w: &World) {
        if let Some((asc, f)) = self.f.borrow().as_ref() {
            crate::natives_gas::remove_heard(asc, self.kind(), f);
        }
    }
}

/// Unreal's tag requirements: every RequireTags tag, no IgnoreTags tag, the TagQuery if it has one.
pub fn requirements_met(r: &Value, owned: &[Name]) -> bool {
    let req = T::names(&r.get(n!("RequireTags")));
    let ign = T::names(&r.get(n!("IgnoreTags")));
    let q = r.get(n!("TagQuery"));
    T::has_all(owned, &req, false) && (ign.is_empty() || !T::has_any(owned, &ign, false)) && (T::query_empty(&q) || T::query_matches(&q, owned))
}

impl WaitEffectApplied {
    fn kind(&self) -> &'static str {
        if self.to_target {
            "applied_to"
        } else {
            "applied"
        }
    }
    fn passes(&self, i: usize, owned: impl FnOnce() -> Vec<Name>) -> bool {
        let q = &self.queries[i];
        if self.reqs {
            let empty = T::names(&q.get(n!("RequireTags"))).is_empty() && T::names(&q.get(n!("IgnoreTags"))).is_empty() && T::query_empty(&q.get(n!("TagQuery")));
            empty || requirements_met(q, &owned())
        } else {
            T::query_empty(q) || T::query_matches(q, &owned())
        }
    }
    fn heard(&self, w: &World, spec: &Rc<SpecN>, applied_to: Option<&Rc<AscN>>, handle: i64) {
        if self.base.ended.get() {
            return;
        }
        let Some(me) = self.listen.clone() else { return };
        let target = applied_to.cloned().unwrap_or(me);
        if !self.passes(0, || spec.source.as_ref().map(|s| s.tags.all()).unwrap_or_default()) {
            return;
        }
        if !self.passes(1, || target.tags.all()) {
            return;
        }
        if !self.passes(2, || {
            let mut owned = asset_tags(&spec.defn);
            owned.extend(spec.dynamic_tags.borrow().iter().copied());
            owned
        }) {
            return;
        }
        if !self.passes(3, || {
            let mut owned = granted_tags(&spec.defn);
            owned.extend(spec.dynamic_granted.borrow().iter().copied());
            owned
        }) {
            return;
        }
        let one_lock = self.event == n!("OnReceived");
        if if one_lock { self.locked.get() } else { self.telling.borrow().contains(&spec.cls) } {
            return;
        }
        // on the owner itself: OnApplied(Source, ...); on a target: OnApplied(Target, ...)
        let source = if applied_to.is_some() {
            Value::Obj(target.owner())
        } else {
            spec.source.as_ref().map(|s| Value::Obj(s.owner())).unwrap_or(Value::None)
        };
        if one_lock {
            self.locked.set(true);
        } else {
            self.telling.borrow_mut().push(spec.cls);
        }
        self.base.fire(w, self.event, &[source, Value::Ext(spec.a_copy()), handle_struct(handle)]);
        if one_lock {
            self.locked.set(false);
        } else {
            let mut l = self.telling.borrow_mut();
            if let Some(i) = l.iter().position(|c| *c == spec.cls) {
                l.remove(i);
            }
        }
        if self.once {
            task_end(w, self);
        }
    }
}

/// AbilityAsync_WaitGameplayTagCountChanged: it hears every step of the tag's count (tags.rs TagKind::AnyCount) and
/// tells TagCountChanged(the count of the tag and those under it).
pub struct TagCount {
    asc: Option<Rc<AscN>>,
    tag: Name,
    dead: Cell<bool>,
    f: RefCell<Option<TagEvent>>,
}
crate::ext_obj!(TagCount, "tag count");

fn tag_count_state(o: &ObjRef) -> Option<Rc<TagCount>> {
    o.n.borrow().as_ext().and_then(ext_as::<TagCount>)
}

/// BlueprintAsyncActionBase::Activate on a tag count action: true when it was one.
pub fn tag_count_activate(_w: &World, o: &ObjRef) -> bool {
    let Some(stt) = tag_count_state(o) else { return false };
    let Some(asc) = stt.asc.clone().filter(|_| T::valid_name(stt.tag)) else {
        stt.dead.set(true);
        return true;
    };
    let ow = Rc::downgrade(o);
    let s2 = Rc::downgrade(&stt);
    let f: TagEvent = Rc::new(move |w: &World, _tag: Name, count: i64| {
        let (Some(stt), Some(o)) = (s2.upgrade(), ow.upgrade()) else { return };
        if stt.dead.get() {
            return;
        }
        let list = o.get(n!("TagCountChanged")).unwrap_or(Value::None);
        w.fire(&list, &[int(count)]);
    });
    asc.tags.listen(stt.tag, TagKind::AnyCount, &f);
    *stt.f.borrow_mut() = Some(f);
    true
}

/// AbilityAsync::EndAction on a tag count action: true when it was one.
pub fn tag_count_end(o: &ObjRef) -> bool {
    let Some(stt) = tag_count_state(o) else { return false };
    stt.dead.set(true);
    if let (Some(f), Some(asc)) = (stt.f.borrow().as_ref(), stt.asc.as_ref()) {
        asc.tags.unlisten(stt.tag, TagKind::AnyCount, f);
    }
    true
}

/// AbilityTask_WaitGameplayTagCountChanged: it hears a tag's count on the external target's ability system, else on
/// the ability owner's. Every change of the count (the tag and what stands under it) is told while the ability may
/// hear its tasks, none at the activation.
pub struct WaitTagCount {
    base: TaskBase,
    asc: Option<Rc<AscN>>,
    tag: Name,
    f: RefCell<Option<TagEvent>>,
}
crate::task_obj!(WaitTagCount, "WaitTagCount");

impl Task for WaitTagCount {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let Some(asc) = self.asc.clone().filter(|_| T::valid_name(self.tag)) else { return };
        let me = Rc::downgrade(&self);
        let f: TagEvent = Rc::new(move |w: &World, _tag: Name, count: i64| {
            let Some(t) = me.upgrade() else { return };
            if crate::natives_tft::ability_hears(&t.base) {
                t.base.fire(w, n!("TagCountChanged"), &[int(count)]);
            }
        });
        asc.tags.listen(self.tag, TagKind::AnyCount, &f);
        *self.f.borrow_mut() = Some(f);
    }
    fn cleanup(&self, _w: &World) {
        if let (Some(f), Some(asc)) = (self.f.borrow().as_ref(), self.asc.as_ref()) {
            asc.tags.unlisten(self.tag, TagKind::AnyCount, f);
        }
    }
}

pub fn register(w: &mut World) {
    // When an actor is cloned its clone gets the effect too (the rider's mark): done where the clone is made
    // (natives_clone.rs clone_unit); nothing to do when the effect is applied.
    w.passive_components.borrow_mut().push(n!("TFTCloneWhenActorClonedEffectComponent"));
    // IsActorOffGrid is natives_board.rs's: the @off_grid flag put_off_grid sets is one of the places it reads
    // (natives_board::army_place)
    reg(w, &["TFTAbilityTask_WaitForDragHovered::WaitForDragHovered"], |w, _, a| idle_task(w, n!("TFTAbilityTask_WaitForDragHovered"), &arg(a, 0)));
    // A unit moved between the board, the bench and off the grid: army_events.rs (WaitForActorArmyLocationChanged).
    // FaceDirection(direction, duration): an owner holding Target.NeverFaceTarget does not turn; the direction is
    // flattened (Z 0) and normalised, a nearly zero one ignored; else a new rotation move of priority 3 replaces the
    // face move the unit keeps. It persists and holds the direction at once, while its weight grows over the
    // duration, so the unit turns from the layers below it to that direction in that time.
    reg(w, &["TFTTargetingComponent::FaceDirection"], |w, c, a| {
        let Some(u) = c.obj.as_ref().and_then(|o| o.outer()).filter(|o| is_actor(o)) else { return Value::None };
        let d = arg(a, 0);
        if !matches!(d, Value::Struct(_)) {
            return Value::None;
        }
        if asc::asc_of(&u).map_or(false, |s| s.tags.has(n!("Target.NeverFaceTarget"))) {
            return Value::None;
        }
        let num = |k: Name| match d.get(k) {
            Value::None => 0.0,
            v => v.f(),
        };
        let (x, y) = (num(n!("X")), num(n!("Y")));
        let nrm = py_hypot(x, y);
        if nrm.abs() <= 1e-4 {
            return Value::None;
        }
        let tt = opt(a, 1, fl(0.0)).f();
        let e = actor(&u).unwrap();
        let x_ = act!(e);
        let r = crate::world::RotRequest { prio: 3, mode: crate::world::RotMode::Teleport, to: y.atan2(x), turn: 0.0, dur: tt, blend_in: tt, blend_out: 0.0, persist: true, part: None, track: None };
        let id = crate::world::request_rotation(x_, w.now.get(), r, x_.face_move.get());
        x_.face_move.set(id);
        Value::None
    });
    // The rider's health bar keeps its summon's ability system. Nothing of the fight.
    reg(w, &["TFTCharacterSubsystem::SetSecondaryASC", "TFTCharacterSubsystem::RemoveSecondaryASC"], |_, _, _| Value::None);
    reg(w, &["AbilityTask_WaitGameplayEffectApplied_Self::WaitGameplayEffectAppliedToSelf_Query"], |w, _, a| {
        let ability = arg(a, 0);
        let external = arg(a, 7);
        let listen = if !external.is_none() {
            asc_v(&external)
        } else {
            ability.as_obj().and_then(ability_of).map(|ab| ab.asc())
        };
        let queries = [arg(a, 2), arg(a, 3), arg(a, 4), arg(a, 5)];
        let once = opt(a, 6, b(false)).truthy();
        let (o, _) = new_task(w, n!("AbilityTask_WaitGameplayEffectApplied_Self"), &ability, |base| WaitEffectApplied {
            base,
            listen,
            queries,
            to_target: false,
            reqs: false,
            once,
            locked: Cell::new(false),
            telling: RefCell::new(Vec::new()),
            f: RefCell::new(None),
            event: n!("OnApplied"),
        });
        Value::Obj(o)
    });
    // (ability, source filter, asset tag requirements, once, periodic): the owner's effects received. The source
    // filter is empty in every caller; the applied spec's asset tags (dynamic ones too) are tested against the
    // requirements, a re-entry is ignored, OnReceived(Source, SpecHandle, handle) is told, and the task ends when it
    // asks for one only. Callers: Yuumi's disc handler, Virtuoso's captivate handlers. The periodic flag is false in
    // every caller, so it is not built.
    reg(w, &["TFTAbilityTask_WaitGameplayEffectReceivedWithAssetTags::WaitGameplayEffectReceivedWithAssetTags"], |w, _, a| {
        let ability = arg(a, 0);
        let listen = ability.as_obj().and_then(ability_of).map(|ab| ab.asc());
        let queries = [Value::None, Value::None, arg(a, 2), Value::None];
        let once = opt(a, 3, b(false)).truthy();
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitGameplayEffectReceivedWithAssetTags"), &ability, |base| WaitEffectApplied {
            base,
            listen,
            queries,
            to_target: false,
            reqs: true,
            once,
            locked: Cell::new(false),
            telling: RefCell::new(Vec::new()),
            f: RefCell::new(None),
            event: n!("OnReceived"),
        });
        Value::Obj(o)
    });
    // (ability, target filter, source tag, target tag, asset tag and granted tag requirements, once, external owner,
    // periodic): Horizon Focus
    reg(w, &["AbilityTask_WaitGameplayEffectApplied_Target::WaitGameplayEffectAppliedToTarget"], |w, _, a| {
        let ability = arg(a, 0);
        let external = arg(a, 7);
        let listen = if !external.is_none() {
            asc_v(&external)
        } else {
            ability.as_obj().and_then(ability_of).map(|ab| ab.asc())
        };
        let queries = [arg(a, 2), arg(a, 3), arg(a, 4), arg(a, 5)];
        let once = opt(a, 6, b(false)).truthy();
        let (o, _) = new_task(w, n!("AbilityTask_WaitGameplayEffectApplied_Target"), &ability, |base| WaitEffectApplied {
            base,
            listen,
            queries,
            to_target: true,
            reqs: true,
            once,
            locked: Cell::new(false),
            telling: RefCell::new(Vec::new()),
            f: RefCell::new(None),
            event: n!("OnApplied"),
        });
        Value::Obj(o)
    });
    // (ability, tag, external target): Akali K/DA's tracker on every enemy and True Damage Akali's passive
    reg(w, &["AbilityTask_WaitGameplayTagCountChanged::WaitGameplayTagCountChange"], |w, _, a| {
        let ability = arg(a, 0);
        let own = || ability.as_obj().and_then(ability_of).map(|ab| ab.asc());
        // an external target without an ability system: the owner's is used
        let asc = asc_v(&arg(a, 2)).or_else(own);
        let tag = T::name_of(&arg(a, 1));
        let (o, _) = new_task(w, n!("AbilityTask_WaitGameplayTagCountChanged"), &ability, |base| WaitTagCount { base, asc, tag, f: RefCell::new(None) });
        Value::Obj(o)
    });
    reg(w, &["AbilityAsync_WaitGameplayTagCountChanged::WaitGameplayTagCountChangedOnActor"], |w, _, a| {
        let cls = n!("AbilityAsync_WaitGameplayTagCountChanged");
        let o = w.make_obj(cls, n!("WaitGameplayTagCountChanged"), w.image.class_defaults(cls), None);
        let stt = TagCount { asc: asc_v(&arg(a, 0)), tag: T::name_of(&arg(a, 1)), dead: Cell::new(false), f: RefCell::new(None) };
        *o.n.borrow_mut() = Value::Ext(Rc::new(stt));
        Value::Obj(o)
    });
}
