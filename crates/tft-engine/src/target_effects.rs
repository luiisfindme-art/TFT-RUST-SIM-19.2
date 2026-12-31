//! Target effects: an effect that follows a rule (the TFTTargetSubsystem): whom it stands on is looked up again when something
//! its registration names changes.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::fx::IndexMap;

use crate::asc::{self, *};
use crate::n;
use crate::natives_board::army_of;
use crate::natives_gas::{target_data, TargetData};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::world::{Board, World};

pub struct TargetEffect {
    pub id: i64,
    pub owner: Value,
    pub source: ObjRef,
    pub rules: Vec<Value>,
    pub spec: Rc<SpecN>,
    pub level_type: i64,
    pub effect_level: Value,
    pub events: i64,
    pub no_auto: bool,
    pub rule: Value,
    /// [target actor, active effect handle]
    pub on: RefCell<Vec<(ObjRef, i64)>>,
}

impl TargetEffect {
    /// Whether the actor is its owner (its source).
    fn of(&self, who: &ObjRef, owner: bool) -> bool {
        if owner {
            self.owner.as_obj().is_some_and(|o| Rc::ptr_eq(o, who))
        } else {
            Rc::ptr_eq(&self.source, who)
        }
    }
}

#[derive(Default)]
pub struct Book {
    pub effects: RefCell<IndexMap<i64, Rc<TargetEffect>>>,
    pub ids: Cell<i64>,
    /// a fight's trait registrations (register_trait): dropped with their fight, clear_fight_regs
    pub fight_regs: RefCell<Vec<i64>>,
    /// one of those is being made (its first application comes before its id is in the list)
    making_fight_reg: Cell<bool>,
    /// the operation queue (push_op)
    queue: RefCell<std::collections::VecDeque<Op>>,
    /// the refreshes this run has done: each at most once a run
    done: RefCell<Vec<Op>>,
    /// the owners and sources whose end is heard (actor_gone)
    ends: RefCell<std::collections::HashSet<usize>>,
    /// the registration each active effect with a TFTTargetEffectEffectComponent holds, by the effect's handle
    by_effect: RefCell<std::collections::HashMap<i64, i64>>,
    /// the queue is being run
    pub draining: Cell<bool>,
}

/// An operation of the queue ({kind, id, object}): 0 first application, 1 refresh, 4 removal by a registration's id; 2 refresh
/// and 5 removal of all an actor OWNS, 3 and 6 of all it is the SOURCE of.
#[derive(Clone)]
struct Op {
    kind: u8,
    id: i64,
    who: Option<ObjRef>,
}

impl Op {
    /// The same refresh (kinds 1 to 3 only).
    fn same(&self, o: &Op) -> bool {
        self.kind == o.kind
            && match self.kind {
                1 => self.id == o.id,
                2 | 3 => matches!((&self.who, &o.who), (Some(a), Some(b)) if Rc::ptr_eq(a, b)),
                _ => false,
            }
    }
}

/// A push runs the queue at once, unless it is running already: then the operation waits its turn in that same run, after those
/// before it. A refresh (kinds 1 to 3) that waits already, or that this run has done already, is not queued. A run does a
/// limited number of operations; the rest are dropped.
fn push(w: &World, op: Op) {
    let bk = book(w);
    if !((1..=3).contains(&op.kind) && (bk.queue.borrow().iter().any(|x| x.same(&op)) || bk.done.borrow().iter().any(|x| x.same(&op)))) {
        bk.queue.borrow_mut().push_back(op);
    }
    if bk.draining.get() {
        return;
    }
    bk.done.borrow_mut().clear();
    bk.draining.set(true);
    let mut left = 0x401;
    loop {
        if bk.queue.borrow().is_empty() {
            break;
        }
        left -= 1;
        if left == 0 {
            w.count_missing("target effect queue exceeded processing limit");
            bk.queue.borrow_mut().clear();
            break;
        }
        let Some(op) = bk.queue.borrow_mut().pop_front() else { break };
        match (op.kind, &op.who) {
            (0, _) => apply_now(w, op.id),
            (1, _) => refresh_now(w, op.id),
            (4, _) => remove_now(w, op.id),
            (2 | 3, Some(who)) if first_time(&bk, &op) => refresh_of(w, who, op.kind == 2),
            (5 | 6, Some(who)) => remove_of(w, who, op.kind == 5),
            _ => {}
        }
    }
    bk.done.borrow_mut().clear();
    bk.draining.set(false);
}

fn push_op(w: &World, kind: u8, id: i64) {
    push(w, Op { kind, id, who: None });
}

/// Whether this run does the refresh for the first time (it is noted).
fn first_time(bk: &Book, op: &Op) -> bool {
    if bk.done.borrow().iter().any(|x| x.same(op)) {
        return false;
    }
    bk.done.borrow_mut().push(op.clone());
    true
}

/// Kinds 2 and 3: the registrations are picked first; each whose owner and source stand is refreshed here, as kind 1
/// (what they ask for meanwhile waits); a removal is queued at the end for each of the others.
fn refresh_of(w: &World, who: &ObjRef, owner: bool) {
    let bk = book(w);
    let ids: Vec<i64> = bk.effects.borrow().iter().filter(|(_, te)| te.of(who, owner)).map(|(i, _)| *i).collect();
    let mut over = Vec::new();
    for i in ids {
        let Some(te) = bk.effects.borrow().get(&i).cloned() else { continue };
        if gone(&te.owner) || gone(&Value::Obj(te.source.clone())) {
            over.push(i);
        } else {
            refresh_now(w, i);
        }
    }
    for i in over {
        push_op(w, 4, i);
    }
}

/// Kinds 5 and 6: every registration the actor owns (is the source of), and in passing every one whose owner (source) is
/// gone, leaves the list, the last one moving into its place each time; then all their effects go.
fn remove_of(w: &World, who: &ObjRef, owner: bool) {
    let bk = book(w);
    let mut out: Vec<Rc<TargetEffect>> = Vec::new();
    {
        let mut l = bk.effects.borrow_mut();
        let mut i = 0;
        while i < l.len() {
            let (_, te) = l.get_index(i).unwrap();
            let side = if owner { te.owner.clone() } else { Value::Obj(te.source.clone()) };
            if te.of(who, owner) || gone(&side) {
                out.push(l.swap_remove_index(i).unwrap().1);
            } else {
                i += 1;
            }
        }
    }
    for te in out {
        strip(w, &te);
    }
}

/// An actor's end (it goes back to the pool; heard for the owner and the source of each registration): the registrations it
/// owns go (kind 5), then those it is the source of (kind 6).
pub fn actor_gone(w: &World, who: &ObjRef) {
    if !book(w).ends.borrow_mut().remove(&(Rc::as_ptr(who) as usize)) {
        return;
    }
    push(w, Op { kind: 5, id: 0, who: Some(who.clone()) });
    push(w, Op { kind: 6, id: 0, who: Some(who.clone()) });
}

fn book(w: &World) -> Rc<Book> {
    w.part::<Book>("target effects")
}

fn gone(a: &Value) -> bool {
    let Some(o) = a.as_obj() else { return true };
    if crate::natives_board::slot_of(o).is_some() {
        return false;
    }
    match actor_ext(o) {
        Some(e) => e.actor().unwrap().destroyed.get(),
        None => true,
    }
}

/// The level a registration's effect gets: its source's Level (`level_type` 0), else the effect level given, scaled by it.
fn level_of(w: &World, source: &ObjRef, level_type: i64, effect_level: &Value) -> f64 {
    let s = asc::asc_of(source).unwrap();
    let lvl = if s.has_attr(n!("Level")) { s.value_or(n!("Level"), 0.0) } else { 0.0 };
    if level_type == 0 {
        lvl
    } else {
        scalable(w, effect_level, lvl)
    }
}

fn targets_of(w: &World, te: &TargetEffect) -> Vec<ObjRef> {
    let mut data = TargetData::new(Value::Obj(te.source.clone()), Vec::new(), Vec::new());
    // an away trait (team 1: an army at home is team 0) set up new for one fight (register_trait), before combat: its rules
    // look rows up on its own board (natives_board::OwnRows), as in a planning phase. A match's own armies keep their
    // planning's registrations: a visitor whose count comes only after it moved (phase 7) looks on the host's board, where its
    // rows are 4 to 7. A refresh in combat (an army refresh when a unit takes a slot) looks on the host's board
    let bk = book(w);
    let for_one_fight = bk.making_fight_reg.get() || bk.fight_regs.borrow().contains(&te.id);
    let away_trait = for_one_fight && w.phase.get() < crate::world::PHASE_COMBAT && actor_ext(&te.source).is_some_and(|e| {
        let x = e.actor().unwrap();
        x.team.get() == 1 && x.data.borrow().as_ref().is_some_and(|d| w.image.is_a(d.cls, crate::n!("TFTTraitData")))
    }) && army_of(w, &te.source).is_some_and(|a| !a.props().get(&crate::n!("@ghost")).is_some_and(|v| v.truthy()));
    // ... but not a ghost army (the copy an odd player out fights: it copies attributes, data abilities and items, not
    // effects): it had no planning on a board of its own, so its rules look on the fight's board, where it stands mirrored
    // (rows 4-7).
    let own_rows = w.part::<crate::natives_board::OwnRows>("own rows");
    let was = own_rows.0.replace(away_trait || own_rows.0.get());
    for r in &te.rules {
        data = crate::natives_board::evaluate_rule(w, &data, r);
    }
    own_rows.0.set(was);
    let mut out: Vec<ObjRef> = Vec::new();
    for x in target_data(&data).map(|d| d.actors.borrow().clone()).unwrap_or_default() {
        if let Some(o) = x.as_obj().filter(|o| is_actor(o) || crate::natives_board::slot_of(o).is_some()) {
            if !out.iter().any(|y| Rc::ptr_eq(y, o)) {
                out.push(o.clone());
            }
        }
    }
    out
}

/// The units that hold an effect before a fight set up from given armies, by side and effect (note_standing_picks).
#[derive(Default)]
struct StandingPicks(RefCell<std::collections::HashMap<(i64, Name), Vec<ObjRef>>>);

/// The order in which the units of such a fight got each lasting effect (note_standing_order), by effect and unit key.
#[derive(Default)]
struct StandingOrder(RefCell<std::collections::HashMap<Name, Vec<Name>>>);

/// The given order of an effect's holders: the set-up puts it on them in that order, so that the registration's list stands so.
pub fn note_standing_order(w: &World, by: impl Iterator<Item = (Name, Vec<Name>)>) {
    *w.part::<StandingOrder>("standing order").0.borrow_mut() = by.collect();
}

/// A registration keeps whom it picked until its next refresh (its army's or its level's); a pick made on the board of another
/// moment stands in the fight. The set-up of a fight from given armies registers everything at once and would pick on the board
/// as it is now, so the holders are given too.
pub fn note_standing_picks(w: &World, held: Vec<(i64, Name, ObjRef)>) {
    let mut by = std::collections::HashMap::<(i64, Name), Vec<ObjRef>>::new();
    for (team, e, u) in held {
        by.entry((team, e)).or_default().push(u);
    }
    *w.part::<StandingPicks>("standing picks").0.borrow_mut() = by;
}

/// Whether the refresh rule lets nothing look again once the planning is over (allowed: phases 5 and 6 of Choreographer's row
/// effects, never of Heavenscale's).
fn settled_in_planning(w: &World, te: &TargetEffect) -> bool {
    let Value::Obj(r) = &te.rule else { return false };
    w.image.is_a(r.cls, n!("TFTDisableTargetEffectRefreshRule"))
        || r.cls == n!("TFTAllowOnlyInPhaseTargetEffectRefreshRule") && r.get_n(crate::n!("Phases")).i() >> crate::world::PHASE_DEPARTURE == 0
}

/// The set-up's pick of a registration made before the fight: the given holders of its effect on the side of the units picked
/// (an effect for the enemies stands on theirs, where both sides may have its giver), when they are as many as the rules picked
/// now and not the same ones; a unit both name keeps its place in the order. Each change is noted (fight_play SetupNotes,
/// "PICK"). Where nothing looks again after the planning, the units that hold a lasting effect are the given ones whatever the
/// rules say now, none of them too: when the trait's count was reached is not known here.
fn standing(w: &World, te: &TargetEffect, picked: Vec<ObjRef>) -> Vec<ObjRef> {
    if !w.replay_setup.get() {
        return picked;
    }
    let part = w.part::<StandingPicks>("standing picks");
    let by = part.0.borrow();
    let cls = te.spec.cls;
    let team = |o: &ObjRef| actor_ext(o).map_or(-1, |e| e.actor().map_or(-1, |a| a.team.get()));
    let has = |l: &[ObjRef], x: &ObjRef| l.iter().any(|y| Rc::ptr_eq(x, y));
    let lasts = fnum(&te.spec.defn, n!("DurationPolicy"), asc::INSTANT as f64) as i64 == asc::INFINITE;
    let mut out = picked.clone();
    if lasts && cls.as_str().ends_with("_C") && settled_in_planning(w, te) {
        let mut sides: Vec<i64> = picked.iter().map(&team).collect();
        if sides.is_empty() {
            sides.push(team(&te.source));
        }
        sides.sort();
        sides.dedup();
        for s in sides {
            let held = by.get(&(s, cls)).cloned().unwrap_or_default();
            // (a target with no given effects, a hex say, stays as the rules picked it)
            let recorded = |p: &ObjRef| by.iter().any(|(k, l)| k.0 == s && has(l, p));
            out.retain(|p| team(p) != s || has(&held, p) || !recorded(p));
            let more: Vec<ObjRef> = held.into_iter().filter(|h| !has(&out, h)).collect();
            out.extend(more);
        }
    } else {
        let mut sides: Vec<i64> = picked.iter().map(&team).collect();
        sides.sort();
        sides.dedup();
        for s in sides {
            let mine = || picked.iter().filter(|p| team(p) == s);
            let Some(held) = by.get(&(s, cls)).filter(|h| h.len() == mine().count()) else { continue };
            let mut other = held.iter().filter(|h| !has(&picked, h));
            for p in out.iter_mut().filter(|p| team(p) == s && !has(held, p)) {
                if let Some(o) = other.next() {
                    *p = o.clone();
                }
            }
        }
    }
    let key = |o: &ObjRef| actor_ext(o).and_then(|e| e.actor().map(|a| a.key.to_string())).unwrap_or_default();
    let notes = w.part::<crate::fight_play::SetupNotes>("setup notes");
    for p in picked.iter().filter(|p| !has(&out, p)) {
        notes.0.borrow_mut().push(format!("PICK {} {cls}: the rules pick it now, the case does not show it on the unit: left out", key(p)));
    }
    for p in out.iter().filter(|p| !has(&picked, p)) {
        notes.0.borrow_mut().push(format!("PICK {} {cls}: the rules do not pick it now, the case shows it on the unit: given", key(p)));
    }
    if let Some(order) = w.part::<StandingOrder>("standing order").0.borrow().get(&cls) {
        // (one not named in the order keeps its place among such, before the others)
        out.sort_by_key(|u| actor_ext(u).and_then(|e| order.iter().position(|k| *k == e.actor().unwrap().key)).map_or(0, |i| i + 1));
    }
    out
}

fn put_on(w: &World, te: &TargetEffect, picked: &[ObjRef]) {
    for target in picked {
        if te.on.borrow().iter().any(|(t, _)| Rc::ptr_eq(t, target)) {
            continue;
        }
        let Some(s) = asc::asc_of(target) else { continue };
        let h = apply_spec(w, &te.spec.a_copy(), Some(&s));
        let eff = s.effects.borrow().get(&h).cloned();
        if let Some(eff) = eff {
            // raising an effect's level sets it on every ability granted by that effect. The set-up of a given fight applies a
            // trait tier effect directly at its final level (> 1), skipping the 1 -> ... -> lv planning transitions
            let lv = eff.spec.level.get().trunc() as i64;
            if w.replay_setup.get() && te.level_type == 0 && lv > 1 && te.source.cls == crate::n!("TFTTrait") {
                for ab in eff.granted.borrow().iter() {
                    ab.level.set(lv);
                }
            }
            te.on.borrow_mut().push((target.clone(), h));
        }
    }
}

/// A new registration, then the first application (operation 0). 0: not registered.
#[allow(clippy::too_many_arguments)]
pub fn register(w: &World, owner: &Value, source: &Value, rules: &Value, spec: Option<Rc<SpecN>>, level_type: i64, effect_level: Value, events: i64, no_auto: bool, rule: Value) -> i64 {
    if gone(owner) || gone(source) {
        return 0;
    }
    let Some(spec) = spec else { return 0 };
    let bk = book(w);
    bk.ids.set(bk.ids.get() + 1);
    let te = Rc::new(TargetEffect {
        id: bk.ids.get(),
        owner: owner.clone(),
        source: source.as_obj().unwrap().clone(),
        rules: rules.items(),
        spec,
        level_type,
        effect_level,
        events,
        no_auto,
        rule,
        on: RefCell::new(Vec::new()),
    });
    bk.effects.borrow_mut().insert(te.id, te.clone());
    for o in [te.owner.as_obj(), Some(&te.source)].into_iter().flatten() {
        bk.ends.borrow_mut().insert(Rc::as_ptr(o) as usize);
        crate::army_events::effects_bind(w, o);
    }
    hook_level(&te);
    push_op(w, 0, te.id);
    te.id
}

/// Refresh kind 1, the source's level: the source of a new registration is listened to once for a change of its attribute
/// "Level": every registration the actor owns, then every one it is the source of, that names kind 1 and refreshes by itself,
/// looks again (operation 1).
fn hook_level(te: &TargetEffect) {
    let o = te.source.clone();
    if o.props().get(&n!("@te level hook")).map_or(false, |v| v.truthy()) {
        return;
    }
    let Some(s) = asc::asc_of(&o) else { return };
    o.set(n!("@te level hook"), b(true));
    let me = Rc::downgrade(&o);
    s.attr_listeners.borrow_mut().entry(n!("Level")).or_default().push(Rc::new(move |w: &World, _n: Name, old: f64, new: f64| {
        if old == new {
            return;
        }
        let Some(o) = me.upgrade() else { return };
        let is = |v: &Value| v.as_obj().map_or(false, |x| Rc::ptr_eq(x, &o));
        let bk = book(w);
        let by = |f: &dyn Fn(&TargetEffect) -> bool| -> Vec<i64> { bk.effects.borrow().iter().filter(|(_, te)| !te.no_auto && te.events & 1 != 0 && f(te)).map(|(i, _)| *i).collect() };
        let owned = by(&|te: &TargetEffect| is(&te.owner));
        let sourced = by(&|te: &TargetEffect| Rc::ptr_eq(&te.source, &o));
        for i in owned.into_iter().chain(sourced) {
            refresh(w, i);
        }
    }));
}

/// Operation 0: the rules pick the targets; one already holding the effect is skipped, a new one gets it.
fn apply_now(w: &World, ident: i64) {
    let Some(te) = book(w).effects.borrow().get(&ident).cloned() else { return };
    let picked = standing(w, &te, targets_of(w, &te));
    put_on(w, &te, &picked);
}

/// The registration's refresh rule: none allows; TFTDisableTargetEffectRefreshRule never (Heavenscale's tier effect stays with
/// whom it met first); TFTAllowOnlyInPhaseTargetEffectRefreshRule in one of its Phases, MinTimeIntoPhase or more into it (the
/// time into the phase, never below 0, cast to a float).
fn allowed(w: &World, te: &TargetEffect) -> bool {
    let Value::Obj(r) = &te.rule else { return true };
    if w.image.is_a(r.cls, n!("TFTDisableTargetEffectRefreshRule")) {
        return false;
    }
    if r.cls == n!("TFTAllowOnlyInPhaseTargetEffectRefreshRule") {
        let into = f32r(pmax(w.now.get() - w.phase_start.get(), 0.0));
        return (r.get_n(crate::n!("Phases")).i() >> w.phase.get()) & 1 != 0 && r.get_n(crate::n!("MinTimeIntoPhase")).f() <= into;
    }
    true
}

/// The registrations of a fight set up from given armies stand in a given order, which the set-up, giving a trait its units all
/// at once, cannot know. `place`: a registration's place among its owner's, by its source and its effect (carried.rs
/// registration_order). The registrations of one owner, an army's of all its traits, change places among themselves; one
/// without a given place stays where it is. Once, at the set-up's end.
pub fn put_in_order(w: &World, place: &dyn Fn(Name, Name) -> Option<u64>) {
    let bk = book(w);
    let mut l = bk.effects.borrow_mut();
    let mut all: Vec<(i64, Rc<TargetEffect>)> = l.drain(..).collect();
    let mut by_owner: IndexMap<Name, Vec<(u64, usize)>> = IndexMap::default();
    for (i, (_, te)) in all.iter().enumerate() {
        if let (Some(o), Some(p)) = (te.owner.as_obj(), place(te.source.name, te.spec.cls)) {
            by_owner.entry(o.name).or_default().push((p, i));
        }
    }
    for places in by_owner.values() {
        let mut sorted = places.clone();
        sorted.sort();
        let moved: Vec<_> = sorted.iter().map(|x| all[x.1].clone()).collect();
        // (the slots as they were met, from the first to the last)
        for ((_, slot), te) in places.iter().zip(moved) {
            all[*slot] = te;
        }
    }
    l.extend(all);
}

/// The list as it stands: (owner, source, effect).
pub fn rows(w: &World) -> Vec<(Name, Name, Name)> {
    book(w).effects.borrow().values().map(|te| (te.owner.as_obj().map_or(n!("none"), |o| o.name), te.source.name, te.spec.cls)).collect()
}

/// The registrations there are, by source and effect.
pub fn registered(w: &World) -> crate::fx::HashSet<(Name, Name)> {
    book(w).effects.borrow().values().map(|te| (te.source.name, te.spec.cls)).collect()
}

/// A registration stands on these of `among` and on no others of them (carry.rs: as it stands in the match, where a rule may have
/// picked them by what is over by now: Hitmaker's by the damage of the last fight).
pub fn stand_as(w: &World, ident: i64, targets: &[ObjRef], among: &dyn Fn(&ObjRef) -> bool) {
    let Some(te) = book(w).effects.borrow().get(&ident).cloned() else { return };
    let has = |l: &[ObjRef], o: &ObjRef| l.iter().any(|x| Rc::ptr_eq(x, o));
    let gone: Vec<(ObjRef, i64)> = te.on.borrow().iter().filter(|(t, _)| among(t) && !has(targets, t)).cloned().collect();
    te.on.borrow_mut().retain(|(t, _)| !gone.iter().any(|g| Rc::ptr_eq(&g.0, t)));
    for (t, h) in gone {
        let eff = asc::asc_of(&t).and_then(|s| s.effects.borrow().get(&h).cloned());
        if let Some(eff) = eff {
            remove_effect(w, &eff, false);
        }
    }
    // (one that another registration's stood on together is gone with that: Legion of Threes')
    let lives = |t: &ObjRef, h: i64| asc::asc_of(t).is_some_and(|s| s.effects.borrow().get(&h).is_some_and(|e| !e.removed.get()));
    te.on.borrow_mut().retain(|(t, h)| !among(t) || lives(t, *h));
    put_on(w, &te, targets);
}

/// The active effects the registrations of this world stand by.
pub fn all_on(w: &World) -> std::collections::HashSet<i64> {
    book(w).effects.borrow().values().flat_map(|te| te.on.borrow().iter().map(|x| x.1).collect::<Vec<_>>()).collect()
}

/// The registrations of a source, in their order.
pub fn by_source(w: &World, source: &ObjRef) -> Vec<Rc<TargetEffect>> {
    book(w).effects.borrow().values().filter(|te| Rc::ptr_eq(&te.source, source)).cloned().collect()
}

/// Operation 1 queued (push).
pub fn refresh(w: &World, ident: i64) {
    push_op(w, 1, ident);
}

/// Operation 1: only for a registration that refreshes by itself, whose effect is not instant and whose refresh rule allows it;
/// an instant target effect lands only on operation 0 (the first application), never on a refresh. At most once a run.
fn refresh_now(w: &World, ident: i64) {
    if !first_time(&book(w), &Op { kind: 1, id: ident, who: None }) {
        return;
    }
    let Some(te) = book(w).effects.borrow().get(&ident).cloned() else { return };
    if te.no_auto || fnum(&te.spec.defn, n!("DurationPolicy"), asc::INSTANT as f64) as i64 == asc::INSTANT || !allowed(w, &te) {
        return;
    }
    if gone(&te.owner) || gone(&Value::Obj(te.source.clone())) {
        // (an actor whose end told nobody, actor_gone)
        remove_now(w, ident);
        return;
    }
    let level = level_of(w, &te.source, te.level_type, &te.effect_level);
    te.spec.level.set(level);
    let picked = standing(w, &te, targets_of(w, &te));
    let mut kept = Vec::new();
    let on: Vec<(ObjRef, i64)> = te.on.borrow().clone();
    for (target, h) in on {
        let eff = if gone(&Value::Obj(target.clone())) { None } else { asc::asc_of(&target).and_then(|s| s.effects.borrow().get(&h).cloned()) };
        let Some(eff) = eff else { continue };
        if picked.iter().any(|p| Rc::ptr_eq(p, &target)) {
            let whole = level.trunc();
            asc::set_effect_level(w, &eff, whole as i64);
            kept.push((target, h));
        } else {
            remove_effect(w, &eff, false);
        }
    }
    *te.on.borrow_mut() = kept;
    put_on(w, &te, &picked);
}

/// Operation 2 (refresh_of) for an actor: every registration it OWNS looks again, or goes when its owner or source is gone (for
/// an item's champion after the item's effects go on: at every equip, and when an item's data is pushed or popped).
pub fn refresh_owned(w: &World, actor: &ObjRef) {
    push(w, Op { kind: 2, id: 0, who: Some(actor.clone()) });
}

/// Every registration that looks again by itself and names one of the kinds, whoever owns it, in the list's order. Kinds 16
/// (the combat begins) and 32 (the planning begins): told as phases 9 and 5 are entered (register_natives).
pub fn refresh_all(w: &World, kinds: i64) {
    let ids: Vec<i64> = book(w).effects.borrow().iter().filter(|(_, te)| !te.no_auto && te.events & kinds & 0xff != 0).map(|(i, _)| *i).collect();
    for i in ids {
        refresh(w, i);
    }
}

/// Operation 4 queued (push).
pub fn remove(w: &World, ident: i64) {
    push_op(w, 4, ident);
}

/// Remove all active fight trait registrations and strip their effects before tearing down combat boards.
pub(crate) fn clear_fight_regs(w: &World) {
    let bk = book(w);
    let ids = std::mem::take(&mut *bk.fight_regs.borrow_mut());
    for id in ids {
        remove(w, id);
    }
}

/// Operation 4: the registration goes, the last one of the list moving into its place (the order of every later walk), and its
/// effect from everyone who carries it.
fn remove_now(w: &World, ident: i64) {
    let Some(te) = book(w).effects.borrow_mut().swap_remove(&ident) else { return };
    strip(w, &te);
}

fn strip(w: &World, te: &TargetEffect) {
    let on: Vec<(ObjRef, i64)> = te.on.borrow().clone();
    for (target, h) in on {
        let eff = asc::asc_of(&target).and_then(|s| s.effects.borrow().get(&h).cloned());
        if let Some(eff) = eff {
            remove_effect(w, &eff, false);
        }
    }
    te.on.borrow_mut().clear();
}

fn spec_for(w: &World, source: &Value, cls: &Value, level_type: i64, effect_level: &Value, sbc: &Value) -> Option<Rc<SpecN>> {
    let cls = cls.class_name()?;
    if gone(source) {
        return None;
    }
    let src = source.as_obj().unwrap();
    let level = level_of(w, src, level_type, effect_level);
    let spec = SpecN::new(w, cls, level, asc::asc_of(src), None);
    for s in sbc.items() {
        let t = s.get(crate::n!("Tag"));
        let tag = T::name_of(&if t.truthy() { t } else { s.get(crate::n!("DataTag")) });
        if tag != T::none() {
            let v = s.get(crate::n!("Value"));
            let v = if v.truthy() { v } else { s.get(crate::n!("Magnitude")) };
            spec.set_by_caller.borrow_mut().insert(tag, scalable(w, &v, level));
        }
    }
    Some(spec)
}

fn num_or(v: &Value, key: &str, default: i64) -> i64 {
    match v.field(key) {
        Value::None => default,
        x => x.i(),
    }
}

/// One of the game's TFTTargetEffectData (a trait's, an augment's, a script's own list).
pub fn register_data(w: &World, owner: &Value, source: &Value, te: &Value) -> i64 {
    if gone(source) {
        return 0;
    }
    let lt = num_or(te, "LevelType", 0);
    let spec = spec_for(w, source, &te.get(crate::n!("Effect")), lt, &te.get(crate::n!("EffectLevel")), &te.get(crate::n!("SetByCallerData")));
    register(
        w,
        owner,
        source,
        &te.get(crate::n!("TargetRules")),
        spec,
        lt,
        te.get(crate::n!("EffectLevel")),
        num_or(te, "AutomaticRefreshEvents", 3),
        te.get(crate::n!("bDoNotAutoRefreshTargets")).truthy(),
        te.get(crate::n!("RefreshRule")),
    )
}

/// TFTTargetLibrary::RegisterTargetEffect: a script's registration of an effect class with its own rules.
pub fn register_effect(w: &World, owner: &Value, source: &Value, rules: &Value, effect: &Value) -> i64 {
    if gone(owner) || gone(source) {
        return 0;
    }
    let lt = if asc::asc_of(source.as_obj().unwrap()).unwrap().has_attr(n!("Level")) { 0 } else { 1 };
    let spec = spec_for(w, source, effect, lt, &Value::None, &Value::None);
    register(w, owner, source, rules, spec, lt, Value::None, 3, false, Value::None)
}

/// The units a registration's effect stands on.
pub fn stands_on(w: &World, ident: i64) -> Vec<ObjRef> {
    book(w).effects.borrow().get(&ident).map_or(Vec::new(), |te| te.on.borrow().iter().map(|x| x.0.clone()).collect())
}

/// TFTTargetEffectEffectComponent: its effect registers a target effect while it is in force (a new effect too): the OWNER is
/// the receiving system's actor when OwnerSelection is 1, else the context's instigator, the SOURCE likewise by
/// SourceSelection, both live and unpooled (register); one registration a handle. GE_RnB19_Mel_C gives every enemy the redirect
/// ability so, GE_Encounter_CheaperLevels_C the encounter's.
pub fn effect_in_force(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    if book(w).by_effect.borrow().contains_key(&eff.handle) {
        return;
    }
    let pick = |key: Name| match comp.get_n(key).i() {
        1 => Value::Obj(eff.target.owner()),
        _ => eff.spec.source.as_ref().map_or(Value::None, |s| Value::Obj(s.owner())),
    };
    let (owner, source) = (pick(n!("OwnerSelection")), pick(n!("SourceSelection")));
    let id = register_data(w, &owner, &source, &comp.get_n(n!("TargetEffectData")));
    if id != 0 {
        book(w).by_effect.borrow_mut().insert(eff.handle, id);
    }
}

/// Out of force, or removed: the registration goes with every effect it applied.
pub fn effect_out_of_force(w: &World, eff: &Eff) {
    let id = book(w).by_effect.borrow_mut().remove(&eff.handle);
    if let Some(id) = id {
        remove(w, id);
    }
}

/// A periodic execution: with bRefreshOnPeriodicExecution the registration looks again.
pub fn effect_period(w: &World, comp: &ObjRef, eff: &Eff) {
    let id = book(w).by_effect.borrow().get(&eff.handle).copied();
    if let Some(id) = id.filter(|_| comp.get_n(n!("bRefreshOnPeriodicExecution")).truthy()) {
        refresh(w, id);
    }
}

/// A fight's trait effect (a tier's TargetEffectsForTier, the trait's innate list: traits.rs setup_traits) as a registration,
/// with OWNER the army and SOURCE the trait. Every trait effect of the image names refresh kinds 3: kind 1, the trait's Level;
/// kind 2, the army's refresh (refresh_army). Its rules (TFTAddAlliesWithTraitsOfSource) gather the army grid's occupants (a
/// dead unit holds no slot), so a dead unit loses these effects at its army's next refresh and keeps them until then. Leaving
/// the grid or the combat refreshes nothing.
pub fn register_trait(w: &World, trait_actor: &ObjRef, te: &Value) -> i64 {
    let a = Value::Obj(trait_actor.clone());
    let owner = army_of(w, trait_actor).map(Value::Obj).unwrap_or_else(|| a.clone());
    let bk = book(w);
    let was = bk.making_fight_reg.replace(true);
    let id = register_data(w, &owner, &a, te);
    bk.making_fight_reg.set(was);
    if id != 0 {
        bk.fight_regs.borrow_mut().push(id);
    }
    id
}

/// Refresh kind 2, for the refreshed army: every registration whose OWNER is that army itself (never one its units own), that
/// names kind 2 and refreshes by itself, looks again (operation 1), in the list's order; then the same for each other army on
/// the same board that is not an ally. So a unit that joins a board mid-fight takes the enemy's effects that target enemies
/// (TFTAddAllEnemiesTargetRule). The list is a plain array: a new one goes to the end, one that goes lets the last into its
/// place (remove_now). Its order as a fight begins is the match's history, which the set-up of a given fight puts in once
/// (put_in_order); from there on it follows from the fight alone.
pub fn refresh_army(w: &World, army: &ObjRef) {
    let owned = |army: &ObjRef| {
        let ids: Vec<i64> = book(w).effects.borrow().iter().filter(|(_, te)| !te.no_auto && te.events & 2 != 0 && te.of(army, true)).map(|(i, _)| *i).collect();
        for i in ids {
            refresh(w, i);
        }
    };
    owned(army);
    if w.part::<crate::natives_board::AtHome>("at home").0.get().is_some() {
        return; // (no enemy stands there)
    }
    if crate::env_once!("FC_NO_ENEMY_REFRESH").is_some() {
        return; // (a switch for tests)
    }
    let board = actor_ext(army).and_then(|e| e.actor().unwrap().board());
    let foes: Vec<ObjRef> = board.map(|b| b.armies.borrow().values().filter(|a| !Rc::ptr_eq(a, army)).cloned().collect()).unwrap_or_default();
    for foe in foes {
        owned(&foe);
    }
}

fn handle(ident: i64) -> Value {
    st(&[("TargetEffectId", int(ident))])
}

fn ident_of(h: &Value) -> i64 {
    match h {
        Value::Struct(_) => h.get(crate::n!("TargetEffectId")).i(),
        Value::Int(i) => *i,
        _ => 0,
    }
}

/// the loaded set's player army data (DA_DefaultPlayerArmy_19 for Set 19)
pub static PLAYER_ARMY: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("DA_DefaultPlayerArmy_18"));
/// The player army data's abilities that act in a fight, given to the armies of a fight set up without a match (the data lists
/// 15). GA_Illaoi19_Army_TrackInterest_C answers Illaoi's spell: GA_Illaoi19_Spell sends Set19.Unit.Illaoi.LearnMaxGold to its
/// army and heals only on the answer (GE_Illaoi19_Heal: HealthCalc1, AP x APHeal, x 1.0). The tracker's
/// InterestAquiredWhileIllaoiIsFielded, which only picks her gold look, starts at 0 there. FE_ARMY_SKIP=CLASS,... leaves those
/// out (a diagnostic). The fight-time managers of other units are given too (Akali's true-damage passive, Sona's forms, Baron
/// Nashor's army ability and instruments, Smeech's emblem manager); the planning ones (game feel, game over, VO, unlocks,
/// Seraphine's loot, Bard's items, Taliyah's component tracker, Twisted Fate's shop) are not: such a fight has no planning.
/// GA_Smeech19_EmblemRequirementManager_C acts in fights too: on Set19.Unit.Smeech.Event.EmblemRequirementChanged (sent to the
/// army by GA_Smeech19_Passive's Increment Requirement) with a magnitude above its NewRequirement it stores it and applies
/// GE_Smeech19_ForceUpdateBeatReq (GenericCalc3 := NewRequirement) to every Smeech. NewRequirement comes from the match; where
/// it is not given it is the class default 0.
pub const ARMY_ABILITIES: [&str; 7] = [
    "GA_TagStrongestOfEachUniqueUnit_C",
    "GA_Illaoi19_Army_TrackInterest_C",
    "GA_Akali_TrueDamage19_PassiveManager_C",
    "GA_Sona19_FormManager_C",
    "GA_BaronNashor19_ArmyAbility_C",
    "GA_BaronNashor19_InstrumentManager_C",
    "GA_Smeech19_EmblemRequirementManager_C",
];

/// The player army data's abilities (its AbilityComponent's AbilitiesNewer, parameters resolved), given to a planning army,
/// which holds them all through the match: DA_DefaultPlayerArmy_19 lists 15, each triggered by Ability.Event.Granted
/// (GA_19_UnlockManager, Twisted Fate's shop tracker, Baron's instrument manager and army ability, Sona's forms, Taliyah's
/// component tracker, Bard's items, Akali's passive manager, Smeech's emblems, Seraphine's transform and loot, Illaoi's
/// interest tracker, the strongest-unit tags, game feel, game over, VO). Given at the army's making: in the data's order, level
/// 1, the army as their source.
pub fn give_army_data_abilities(w: &World, army: &ObjRef) {
    let Some(data) = player_army_data(w) else { return };
    let Some(s) = asc::asc_of(army) else { return };
    // the whole list is given here, once: the marks keep setup_army_tags and setup_armies (a fight's armies) from giving seven
    // of them a second time
    army.set(n!("@army tags"), b(true));
    army.set(n!("@army abilities"), b(true));
    for ab in crate::data_abilities::of(w, &data) {
        ab.give(w, &s, 1, Some(army.clone()));
    }
}

/// The loaded set's player army data object.
pub fn player_army_data(w: &World) -> Option<ObjRef> {
    let path = *w.image.memo("player army path", || {
        let suffix = format!(".{}", *PLAYER_ARMY);
        w.image.raw_order.iter().find(|p| p.as_str().ends_with(&suffix)).copied()
    });
    path.and_then(|p| w.image.object(p))
}

/// Does the player army data grant an ability of this class (its AbilityComponent's AbilitiesNewer)?
pub fn army_data_grants(w: &World, class: Name) -> bool {
    player_army_data(w).is_some_and(|d| crate::data_abilities::of(w, &d).iter().any(|a| a.class == class))
}

/// The army abilities given before a fight's traits are set up (setup_army_tags, from traits::setup_traits).
/// GA_TagStrongestOfEachUniqueUnit_C only registers its AddTagToStrongestOfEachSkin target effects
/// (TFTTargetLibrary::RegisterTargetEffects, owner and source the army): GE_StrongestOfSkinTag_C gives the tag
/// Strongest.OfSkin. An army holds the ability from the match's start, so that registration is older than any trait tier's and
/// its tag is on the units when a tier's rules look. Four unique traits pick their unit by that tag
/// (TR_Add_StrongestOfSpecificSkin_C: TFTAddAlliesIfSpecifiedChampionRule, then TFTRemoveIfNotHasTagTargetRule
/// Strongest.OfSkin): DA_Janna19_UniqueTrait (GE_Janna19_UniqueTrait_ApplyGA_C grants GA_Janna19_UniqueTrait_SpawnTornado, the
/// combat-start tornado and GE_Janna19_StopAttackingMovingCasting), DA_Gwen19_UniqueTrait, DA_TwistedFate19_UniqueTrait,
/// DA_DrMundo19_UniqueTrait. Given after the traits, the tiers' first look (operation 0) would find no tagged unit, and no
/// refresh would come.
pub const ARMY_ABILITIES_FIRST: [&str; 1] = ["GA_TagStrongestOfEachUniqueUnit_C"];

/// What a player's army itself does in a fight, of the abilities its data lists.
pub fn setup_armies(w: &World, board: &Rc<Board>) {
    give_army_abilities(w, board, false);
}

/// The army abilities of ARMY_ABILITIES_FIRST, given before the traits (traits::setup_traits).
pub fn setup_army_tags(w: &World, board: &Rc<Board>) {
    give_army_abilities(w, board, true);
}

fn give_army_abilities(w: &World, board: &Rc<Board>, first_group: bool) {
    let path = *w.image.memo("player army path", || {
        let suffix = format!(".{}", *PLAYER_ARMY);
        w.image.raw_order.iter().find(|p| p.as_str().ends_with(&suffix)).copied()
    });
    let data = path.and_then(|p| w.image.object(p));
    let given = data.map(|d| crate::data_abilities::of(w, &d)).unwrap_or_default();
    let neutral = board.neutral.borrow().clone();
    let units = board.all_units();
    let team_of = |u: &ObjRef| actor_ext(u).map_or(0, |e| e.actor().unwrap().team.get());
    let mut teams: Vec<i64> = units.iter().map(team_of).collect();
    teams.sort();
    teams.dedup();
    for team in teams {
        let first = units.iter().find(|u| team_of(u) == team).unwrap().clone();
        let Some(army) = army_of(w, &first) else { continue };
        // a team with no player is neutral (minions), but a ghost army (the copy an odd player out fights) is a clone of a
        // player's army: a clone takes its data's abilities, so the copy holds the player army's (the copy's Illaoi asks its
        // army for its interest, Set19.Unit.Illaoi.LearnMaxGold, before she heals)
        let ghost = army.props().get(&n!("@ghost")).is_some_and(|v| v.truthy());
        if neutral.contains(&team) && !ghost {
            continue;
        }
        // the first ones (setup_army_tags) and the rest (setup_armies) each once an army
        let flag = if first_group { n!("@army tags") } else { n!("@army abilities") };
        if army.props().get(&flag).map_or(false, |v| v.truthy()) {
            continue;
        }
        army.set(flag, b(true));
        let s = asc::asc_of(&army).unwrap();
        let wanted = |x: &str| ARMY_ABILITIES.contains(&x) && ARMY_ABILITIES_FIRST.contains(&x) == first_group;
        for ab in given.iter().filter(|ab| wanted(ab.class.as_str()) && !std::env::var("FE_ARMY_SKIP").is_ok_and(|v| v.split(',').any(|k| k == ab.class.as_str()))) {
            if let Some(spec) = ab.give(w, &s, 1, Some(army.clone())) {
                if spec.active_count.get() == 0 {
                    s.try_activate(w, &spec, None);
                }
            }
        }
    }
}

pub fn register_natives(w: &mut World) {
    asc::register_combat_phases(w); // (bound after the trait subsystem's)
    // the phase events (refresh_all), bound before any effect's: told after them
    for (phase, kinds) in [(crate::world::PHASE_COMBAT, 0x10), (5, 0x20)] {
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, _old: i64, _new: i64| refresh_all(w, kinds));
        w.listen_phase(crate::world::DELEGATE_PHASE_ENTERED + phase, &f);
    }
    reg(w, &["TFTTargetLibrary::RegisterTargetEffect"], |w, _, a| {
        handle(register_effect(w, &arg(a, 0), &arg(a, 1), &arg(a, 2), &arg(a, 3)))
    });
    reg(w, &["TFTTargetLibrary::RegisterTargetEffectWithSpec"], |w, _, a| {
        let (owner, source) = (arg(a, 0), arg(a, 1));
        let spec = spec_of(&arg(a, 3));
        if gone(&owner) || gone(&source) || spec.is_none() {
            return handle(0);
        }
        // LevelType 1 with an EffectLevel of 0: the spec's own level at first, 0 from a refresh on
        handle(register(w, &owner, &source, &arg(a, 2), spec, 1, Value::None, 3, false, Value::None))
    });
    reg(w, &["TFTTargetLibrary::RegisterTargetEffects"], |w, _, a| {
        let (owner, source) = (arg(a, 0), arg(a, 1));
        Value::new_list(arg(a, 2).items().iter().filter(|te| matches!(te, Value::Struct(_))).map(|te| handle(register_data(w, &owner, &source, te))).collect())
    });
    reg(w, &["TFTTargetSubsystem::RegisterTargetEffect"], |w, _, a| {
        let p = arg(a, 0);
        let p = if matches!(p, Value::Struct(_)) { p } else { Value::new_struct(IndexMap::default()) };
        handle(register(
            w,
            &p.get(crate::n!("Owner")),
            &p.get(crate::n!("Source")),
            &p.get(crate::n!("TargetRules")),
            spec_of(&p.get(crate::n!("SpecHandle"))),
            num_or(&p, "LevelType", 1),
            p.get(crate::n!("EffectLevel")),
            num_or(&p, "AutomaticRefreshEvents", 3),
            p.get(crate::n!("bDoNotAutoRefreshTargets")).truthy(),
            p.get(crate::n!("RefreshRule")),
        ))
    });
    reg(w, &["TFTTargetLibrary::RemoveTargetEffect", "TFTTargetSubsystem::RemoveTargetEffectByHandle"], |w, _, a| {
        remove(w, ident_of(&arg(a, 0)));
        Value::None
    });
    reg(w, &["TFTTargetSubsystem::IsTargetEffectHandleValid"], |w, _, a| b(book(w).effects.borrow().contains_key(&ident_of(&arg(a, 0)))));
}
