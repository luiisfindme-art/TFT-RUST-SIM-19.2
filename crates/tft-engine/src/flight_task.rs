//! TFTAbilityTask_FireChronoProjectiles: the ability task that throws the flights without an actor (flights.rs) from
//! the projectile parts of a timeline it never plays. Mel's missiles come from FireChronoProjectiles, Xayah's feathers
//! from FireChronoProjectileFromLocation.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::asc::{actor_ext, asc_of, is_actor, task_end, Task, TaskBase};
use crate::chrono::program;
use crate::flights::{ahead, flights, root, there, turn_of, turned, v3, Handle, Hears, Mode, Params, Told, V3};
use crate::n;
use crate::natives_board::{evaluate_rule, new_td};
use crate::natives_gas::{add_task_ticker, new_task, targets_of};
use crate::natives_tft::{combat_targetable, soft, Turn};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::world::World;

const ZERO: V3 = [0.0; 3];

/// A shot from a place (FireChronoProjectileFromLocation).
struct FromPlace {
    at: V3,
    turn: Turn,
    /// where a shot at nobody goes (TargetLocation, TargetRotation)
    to: V3,
    to_turn: Turn,
    at_nobody: bool,
}

/// A flight of the task in the air.
#[derive(Clone)]
struct Entry {
    h: Handle,
    target: Option<ObjRef>,
    /// where its target stood when it was last there
    place: V3,
    index: i32,
    /// how often it was given a new target
    turns: i32,
    follows: bool,
    /// told: OnProjectileTargetInvalid was told; kept: no new target is searched
    told: bool,
    kept: bool,
    in_combat: bool,
}

pub struct FireFlights {
    base: TaskBase,
    me: RefCell<Weak<FireFlights>>,
    cd: Option<ObjRef>,
    first: Vec<ObjRef>,
    rules: Vec<Value>,
    touch_rules: Vec<Value>,
    tags: Vec<Name>,
    num: i32,
    interval: f32,
    at_once: bool,
    /// bStopFiringWhenNoValidTargets
    stop: bool,
    from: Option<FromPlace>,
    /// bEnableOverlap, bOnlyOverlapTargetActor, bDestroyOnOverlap
    touches: bool,
    only_target: bool,
    ends_on_touch: bool,
    /// the timeline's projectile parts it fires
    parts: RefCell<Vec<ObjRef>>,
    entries: RefCell<Vec<Entry>>,
    fired: Cell<i32>,
    next: Cell<usize>,
    countdown: Cell<f32>,
    /// done: nothing more is fired; completed: OnCompleted was told
    done: Cell<bool>,
    completed: Cell<bool>,
}
crate::task_obj!(FireFlights, "FireFlights");

fn in_combat(o: &ObjRef) -> bool {
    // (an actor without actor data counts as in combat)
    actor_ext(o).as_ref().and_then(|e| e.actor()).is_none_or(|a| a.asc.tags.has(n!("Combat.InCombat")))
}

/// A quaternion's yaw and pitch.
fn turn_of_quat(q: &Value) -> Turn {
    let (x, y, z, w) = (getf(q, "X", 0.0), getf(q, "Y", 0.0), getf(q, "Z", 0.0), getf(q, "W", 1.0));
    if [x, y, z] == ZERO {
        return Turn::WORLD;
    }
    Turn::along(1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y))
}

/// A tag requirement asked of a list of tags: every RequireTags, no IgnoreTags, parents counted, and its TagQuery when
/// it has one.
fn meets(req: &Value, tags: &[Name]) -> bool {
    let query = req.get(n!("TagQuery"));
    T::has_all(tags, &T::names(&req.get(n!("RequireTags"))), false) && !T::has_any(tags, &T::names(&req.get(n!("IgnoreTags"))), false) && (T::query_empty(&query) || T::query_matches(&query, tags))
}

/// The window of a part whose mode is not speed-based: StopTime - PlayTime of the part object when above 0; else, for
/// the anchor type 0, its own length; else worked out from the def's phases; else what the params say.
fn window(cd: &ObjRef, part: &ObjRef, own: f32) -> f32 {
    let num = |k: Name| part.get_n(k).f() as f32;
    let l = num(n!("StopTime")) - num(n!("PlayTime"));
    if l > 0.0 {
        return l;
    }
    // (a projectile part's own length is 0.1 s for every one)
    if part.get_n(n!("AnchorType")).i() == 0 {
        return 0.1;
    }
    let defs = cd.get_n(n!("DefaultPhaseFlow")).get(n!("PhaseFlowDefinitions")).items();
    let phases = defs.first().map(|d| d.get(n!("PhaseFlow")).items()).unwrap_or_default();
    if phases.is_empty() {
        return own;
    }
    let prog = program(cd);
    let (mut starts, mut lengths, mut at) = (Vec::new(), Vec::new(), 0.0f32);
    for p in &phases {
        let l = match p.get(n!("Phase")) {
            Value::Str(name) => prog.phase_len(&name) as f32,
            _ => 0.2,
        }
        .max(0.0);
        starts.push(at);
        lengths.push(l);
        at += l;
    }
    starts.push(at);
    let point = |k: Name| -> Option<f32> {
        let v = part.get_n(k);
        let i = usize::try_from(v.get(n!("MarkerIndex")).i()).ok().filter(|i| *i < starts.len())?;
        let off = v.get(n!("RelativeOffset")).f() as f32;
        Some(starts[i] + if v.get(n!("AnchorType")).i() == 1 { off * lengths.get(i)? } else { off })
    };
    match (point(n!("PlayPoint")), point(n!("StopPoint"))) {
        (Some(a), Some(b)) if b - a > 0.0 => b - a,
        _ => own,
    }
}

impl FireFlights {
    /// Its source: the avatar while it is there.
    fn source(&self) -> Option<ObjRef> {
        self.base.ability_asc().map(|a| a.owner()).filter(there)
    }

    /// A valid target: there; the source itself always; a unit when it can be targeted in combat (which does not ask
    /// whether the source lives); any other without UntargetableByEnemies.
    fn valid(&self, source: Option<&ObjRef>, target: Option<&ObjRef>) -> bool {
        let Some(t) = target.filter(|t| there(t)) else { return false };
        if source.is_some_and(|s| Rc::ptr_eq(s, t)) {
            return true;
        }
        if is_actor(t) {
            return source.is_some_and(|s| combat_targetable(s, t));
        }
        !asc_of(t).is_some_and(|a| a.tags.has(n!("Combat.Status.UntargetableByEnemies")))
    }

    /// The search: the first valid one of the initial targets from the first on, else of what the FizzleRetargetRules
    /// find from the source.
    fn search(&self, w: &World, source: Option<&ObjRef>) -> Option<ObjRef> {
        let s = source.filter(|s| there(s))?;
        if let Some(t) = self.first.iter().find(|t| self.valid(Some(s), Some(t))) {
            return Some(t.clone());
        }
        if self.rules.is_empty() {
            return None;
        }
        self.by_rules(w, s, &self.rules).into_iter().filter_map(|t| t.as_obj().cloned()).find(|t| self.valid(Some(s), Some(t)))
    }

    /// What rules find on target data made from the source.
    fn by_rules(&self, w: &World, source: &ObjRef, rules: &[Value]) -> Vec<Value> {
        let data = new_td(Value::Obj(source.clone()));
        for r in rules {
            evaluate_rule(w, &data, r);
        }
        targets_of(&data)
    }

    /// Whom the next shot goes to: the running index goes round the initial targets once.
    fn next_target(&self, w: &World, source: Option<&ObjRef>) -> Option<ObjRef> {
        let n = self.first.len();
        let round = |ok: &dyn Fn(&ObjRef) -> bool| {
            let k = (0..n).map(|j| (self.next.get() + j) % n).find(|k| ok(&self.first[*k]))?;
            self.next.set((k + 1) % n);
            Some(self.first[k].clone())
        };
        if let Some(t) = round(&|t| self.valid(source, Some(t))) {
            return Some(t);
        }
        if let Some(t) = self.search(w, source) {
            return Some(t);
        }
        if self.stop { None } else { round(&|t| there(t) && in_combat(t)) }
    }

    /// A list of conditions of the timeline: a tag condition asks the task's ChronoTags, an actor-tag condition the
    /// source (references 1, 10) or the target (2) by its own tags, a source's also by the ChronoTags with them; every
    /// other kind is passed over as fulfilled. The first answer that is not the wanted one drops the part.
    fn conditions(&self, conds: &[(ObjRef, bool)], source: Option<&ObjRef>, target: Option<&ObjRef>) -> bool {
        conds.iter().all(|(c, want)| {
            let got = if c.cls == n!("TFTChronoTagCondition") {
                let q = c.get_n(n!("TagCondition"));
                let need = T::names(&q.get(n!("RequiredTags")));
                match q.get(n!("MatchType")).i() {
                    0 => T::has_all(&self.tags, &need, false),
                    1 => T::has_any(&self.tags, &need, false),
                    _ => false,
                }
            } else if c.cls == n!("TFTChronoActorTagCondition") {
                let of_source = matches!(c.get_n(n!("Reference")).i(), 1 | 10);
                let who = if of_source { source } else if c.get_n(n!("Reference")).i() == 2 { target } else { return !*want };
                let req = c.get_n(n!("TagCondition"));
                match who.filter(|a| there(a)).and_then(asc_of) {
                    None => of_source && meets(&req, &self.tags),
                    Some(a) => {
                        let mut tags = a.tags.all();
                        meets(&req, &tags) || of_source && !self.tags.is_empty() && {
                            tags.extend(self.tags.iter().copied());
                            meets(&req, &tags)
                        }
                    }
                }
            } else {
                return true;
            };
            got == *want
        })
    }

    /// The timeline's parts it fires, in the def's tree order (each group's modules, then its children): the projectile
    /// parts that are not muted, whose conditions and whose groups' conditions hold; whether the server plays a part
    /// (bShouldPlayOnServer) is not asked here.
    fn gather(&self, w: &World) {
        let Some(cd) = &self.cd else { return };
        let source = self.source();
        let k = self.next.get();
        let target = self.next_target(w, source.as_ref());
        self.next.set(k);
        let hold = |c: &[(ObjRef, bool)]| self.conditions(c, source.as_ref(), target.as_ref());
        *self.parts.borrow_mut() = program(cd)
            .shots
            .iter()
            .filter(|(m, chain)| hold(&m.conds) && chain.iter().all(|g| !g.muted && hold(&g.conditions)))
            .map(|(m, _)| m.obj.clone())
            .collect();
    }

    /// One shot.
    fn shot(&self, w: &World) {
        let n = self.parts.borrow().len();
        let source = self.source();
        let (Some(source), true) = (source, n > 0 && !self.done.get() && self.fired.get() < self.num) else {
            self.done.set(true);
            return;
        };
        let at_nobody = self.from.as_ref().is_some_and(|f| f.at_nobody);
        let target = if at_nobody { None } else { self.next_target(w, Some(&source)) };
        if !at_nobody && target.is_none() && self.stop {
            self.done.set(true); // the shot is not counted
            return;
        }
        let index = self.fired.get();
        let part = self.parts.borrow()[index as usize % n].clone();
        let own = part.get_n(n!("ProjectileData"));
        // a side's place in the part: its Position and whether that is in the world's axes
        let side = |k: Name| {
            let s = part.get_n(k);
            (v3(&s.get(n!("Position"))), s.get(n!("PositionSpace")).i() == 1)
        };
        let mut p = Params {
            data: soft(w, &own.get(n!("ProjectileDataAsset"))).as_obj().cloned(),
            owner: Some(source.clone()),
            source: Some(source.clone()),
            from: v3(&own.get(n!("SourceLocation"))),
            from_turn: turn_of_quat(&own.get(n!("SourceRotation"))),
            source_offset: v3(&own.get(n!("SourceOffset"))),
            target_offset: v3(&own.get(n!("TargetOffset"))),
            track_source: part.get_n(n!("bTrackSourceActor")).truthy(),
            target: None,
            to: ZERO,
            life: match own.get(n!("LifeSpan")) {
                Value::None => 30.0,
                v => v.f() as f32,
            },
            touches: self.touches,
            own,
        };
        let (at, by_world) = side(n!("Source"));
        match &self.from {
            Some(f) => {
                p.source = None;
                p.track_source = false;
                p.source_offset = ZERO;
                p.from_turn = f.turn;
                p.from = std::array::from_fn(|i| f.at[i] + if by_world { at[i] } else { turned(f.turn, at)[i] });
            }
            None if p.source_offset == ZERO && at != ZERO => {
                if by_world {
                    let (r, t) = root(&source);
                    p.from = std::array::from_fn(|i| r[i] + at[i]);
                    p.from_turn = t;
                } else {
                    p.source_offset = at;
                }
            }
            None => {}
        }
        let (at, by_world) = side(n!("Target"));
        let by_world = by_world && p.target_offset == ZERO && at != ZERO;
        if p.target_offset == ZERO && !by_world {
            p.target_offset = at;
        }
        if let (Some(m), Some(cd)) = (p.mode(w).as_ref().and_then(Mode::of), &self.cd) {
            if !m.by_speed() {
                p.life = window(cd, &part, p.life);
            }
        }
        let follow = part.get_n(n!("bFollowTargetActor")).truthy();
        match (&target, &self.from) {
            (Some(t), _) => {
                let (r, turn) = root(t);
                if follow {
                    if by_world {
                        // into the target's own axes
                        p.target_offset = [at[0] * turn.x + at[1] * turn.y, at[1] * turn.x - at[0] * turn.y, at[2]];
                    }
                    p.target = Some(t.clone());
                    p.to = r;
                } else {
                    // it goes to where its target stands at this moment
                    let asset = || p.data.as_ref().map_or(ZERO, |d| v3(&d.get_n(n!("TargetOffset"))));
                    let off = if by_world { at } else { turned(turn, if p.target_offset == ZERO { asset() } else { p.target_offset }) };
                    p.to = std::array::from_fn(|i| r[i] + off[i]);
                }
            }
            (None, Some(f)) if f.at_nobody => {
                p.target_offset = ZERO;
                p.to = std::array::from_fn(|i| f.to[i] + if side(n!("Target")).1 { at[i] } else { turned(f.to_turn, at)[i] });
            }
            _ => {
                // a fixed point 300 ahead of the source
                let (r, t) = root(&source);
                p.to = std::array::from_fn(|i| r[i] + ahead(t)[i] * 300.0);
            }
        }
        let me: Rc<dyn Hears> = self.me.borrow().upgrade().expect("the task");
        let h = flights(w).spawn(w, &p, Rc::downgrade(&me));
        self.fired.set(index + 1);
        if self.num <= index + 1 {
            self.done.set(true);
        }
        if !h.named() {
            return; // (the shot is counted all the same)
        }
        self.entries.borrow_mut().push(Entry {
            h,
            place: target.as_ref().map_or(p.to, |t| root(t).0),
            index,
            turns: 0,
            follows: follow && target.is_some(),
            told: false,
            kept: false,
            in_combat: target.as_ref().is_some_and(in_combat),
            target: target.clone(),
        });
        let (place, forward) = match &self.from {
            Some(_) => (p.from, ahead(p.from_turn)),
            None => {
                let (r, t) = root(&source);
                (r, ahead(t))
            }
        };
        self.tell(w, n!("OnProjectileFired"), index, &Told { handle: h, actor: target, place, forward });
    }

    fn tell(&self, w: &World, event: Name, index: i32, t: &Told) {
        self.base.fire(w, event, &[int(index as i64), t.value()]);
    }

    /// Done firing and no flight left: OnCompleted once and the task ends.
    fn complete(&self, w: &World) {
        if self.completed.get() || !self.done.get() || !self.entries.borrow().is_empty() {
            return;
        }
        self.completed.set(true);
        self.tell(w, n!("OnCompleted"), self.fired.get(), &Told::nothing());
        task_end(w, self);
    }

    fn entry(&self, h: Handle) -> Option<Entry> {
        self.entries.borrow().iter().find(|e| e.h == h).cloned()
    }

    fn change(&self, h: Handle, f: impl FnOnce(&mut Entry)) {
        if let Some(e) = self.entries.borrow_mut().iter_mut().find(|e| e.h == h) {
            f(e);
        }
    }

    /// The flights' targets, each tick: the entries of flights that are gone leave (the last one takes the place), then
    /// those that follow an actor are looked at from the last to the first.
    fn check_targets(&self, w: &World) {
        if self.entries.borrow().is_empty() {
            return;
        }
        let Some(source) = self.source() else { return };
        let all = flights(w);
        let mut look: Vec<Handle> = Vec::new();
        let n = self.entries.borrow().len(); // (not in the loop: its borrow would last as long)
        for i in (0..n).rev() {
            let (h, follows) = {
                let e = &self.entries.borrow()[i];
                (e.h, e.follows)
            };
            if all.find(h).is_none() {
                self.entries.borrow_mut().swap_remove(i);
            } else if follows {
                look.push(h);
            }
        }
        for h in look {
            let (Some(e), Some(f)) = (self.entry(h).filter(|e| e.follows), all.find(h)) else { continue };
            self.note_place(&e);
            if self.valid(Some(&source), e.target.as_ref()) {
                self.change(h, |e| (e.told, e.kept, e.in_combat) = (false, false, true));
            } else {
                self.invalid(w, h, Some(&source), e.target.as_ref(), f.told().forward);
            }
        }
    }

    /// The last known place of an entry's target is kept while the actor is there.
    fn note_place(&self, e: &Entry) {
        if let Some(t) = e.target.as_ref().filter(|t| there(t)) {
            let at = root(t).0;
            self.change(e.h, |e| e.place = at);
        }
    }

    /// A flight's target is not valid.
    fn invalid(&self, w: &World, h: Handle, source: Option<&ObjRef>, target: Option<&ObjRef>, forward: V3) {
        let Some(mut e) = self.entry(h).filter(|e| e.follows) else { return };
        let now = target.is_some_and(|t| there(t) && in_combat(t));
        self.change(h, |x| {
            if x.in_combat && !now {
                (x.told, x.kept) = (false, false);
            }
            x.in_combat = now;
            e = x.clone();
        });
        if self.base.obj().get_n(n!("OnProjectileTargetInvalid")).truthy() && !e.told {
            self.change(h, |e| e.told = true);
            // (a target back in its pool reads as none)
            let actor = target.filter(|t| there(t)).cloned();
            let place = target.filter(|t| there(t)).map_or(e.place, |t| root(t).0);
            self.tell(w, n!("OnProjectileTargetInvalid"), e.index, &Told { handle: h, actor, place, forward });
            // the listener turned the flight itself, or it is gone
            if self.entry(h).is_none_or(|x| x.turns != e.turns) {
                return;
            }
        }
        if self.entry(h).is_some_and(|e| !e.kept) {
            if let Some(t) = self.search(w, source) {
                retarget_by_handle(w, h, &t);
            }
        }
    }

    /// Whether a touched actor counts when others than the target do: there, and found by the OverlapTargetRules from
    /// the source when there are any.
    fn accepts(&self, w: &World, source: Option<&ObjRef>, u: &ObjRef) -> bool {
        there(u) && (self.touch_rules.is_empty() || source.filter(|s| there(s)).is_some_and(|s| self.by_rules(w, s, &self.touch_rules).iter().any(|x| x.as_obj().is_some_and(|x| Rc::ptr_eq(x, u)))))
    }
}

impl Hears for FireFlights {
    /// The flight is about to arrive.
    fn target_check(&self, w: &World, t: &Told) {
        let Some(e) = self.entry(t.handle).filter(|e| e.follows) else { return };
        let source = self.source();
        self.note_place(&e);
        if !self.valid(source.as_ref(), e.target.as_ref()) {
            self.invalid(w, t.handle, source.as_ref(), e.target.as_ref(), t.forward);
        }
    }

    fn arrived(&self, w: &World, t: &Told) {
        let index = self.entry(t.handle).map_or(-1, |e| e.index);
        self.tell(w, n!("OnProjectileArrived"), index, t);
    }

    fn destroyed(&self, w: &World, t: &Told) {
        let at = self.entries.borrow().iter().rposition(|e| e.h == t.handle);
        if let Some(i) = at {
            self.entries.borrow_mut().swap_remove(i);
        }
        self.complete(w);
    }

    /// An invalid choice is neither told nor searched again until it changes its combat state.
    fn retargeted(&self, _w: &World, t: &Told) {
        let actor = t.actor.clone().filter(there);
        let bad = actor.is_some() && !self.valid(self.source().as_ref(), actor.as_ref());
        let fights = actor.as_ref().is_some_and(in_combat);
        self.change(t.handle, |e| {
            e.follows = actor.is_some();
            e.target = actor;
            e.place = t.place;
            (e.told, e.kept, e.in_combat) = (bad, bad, fights);
            e.turns += 1;
        });
    }

    fn touched(&self, w: &World, t: &Told) {
        let Some(e) = self.entry(t.handle) else { return };
        let Some(u) = &t.actor else { return };
        let source = self.source();
        if self.only_target {
            let Some(target) = e.target.as_ref().filter(|x| there(x) && Rc::ptr_eq(x, u)) else { return };
            if !self.valid(source.as_ref(), Some(target)) {
                self.note_place(&e);
                self.invalid(w, t.handle, source.as_ref(), Some(target), t.forward);
                return;
            }
        } else if !self.accepts(w, source.as_ref(), u) {
            return;
        }
        self.tell(w, n!("OnProjectileOverlap"), e.index, t);
        if self.ends_on_touch {
            flights(w).destroy(w, t.handle, true);
        }
    }
}

impl Task for FireFlights {
    fn base(&self) -> &TaskBase {
        &self.base
    }

    fn activate(self: Rc<Self>, w: &World) {
        *self.me.borrow_mut() = Rc::downgrade(&self);
        if self.base.ability_asc().is_none() {
            task_end(w, &*self);
            return;
        }
        self.gather(w);
        if self.parts.borrow().is_empty() || self.num < 1 {
            self.done.set(true);
        } else {
            if self.at_once {
                self.shot(w);
            }
            if !self.done.get() {
                self.countdown.set(self.interval);
            }
        }
        self.complete(w);
        if !self.base.ended.get() {
            add_task_ticker(w, self.clone(), false);
        }
    }

    /// The ability system's tick: after this frame's flight pass, so a shot fired here moves from the next one on.
    fn tick_task(&self, w: &World, dt: f64) {
        if self.completed.get() {
            return;
        }
        self.check_targets(w);
        if !self.done.get() {
            self.countdown.set(self.countdown.get() - dt as f32);
            while !self.done.get() && self.fired.get() < self.num && (self.interval <= 0.0 || self.countdown.get() <= 0.0) {
                self.shot(w);
                if self.interval > 0.0 {
                    self.countdown.set(self.interval + self.countdown.get());
                }
            }
        }
        self.complete(w);
    }

    /// Its flights fly on, but nobody hears them any more and they touch nothing.
    fn cleanup(&self, w: &World) {
        self.done.set(true);
        self.completed.set(true);
        let all = flights(w);
        for e in std::mem::take(&mut *self.entries.borrow_mut()) {
            all.unbind(e.h);
        }
    }
}

/// RetargetProjectileByHandle: false for the empty handle and an actor that is not there; else the flight goes on to
/// the actor's root.
fn retarget_by_handle(w: &World, h: Handle, t: &ObjRef) -> bool {
    h.named() && there(t) && flights(w).retarget(w, h, root(t).0, Some(t))
}

/// The task's making: none for an ability that is over (natives_gas ability_over); a dormant one is not.
fn make(w: &World, ability: &Value, cancel_on_dormant: bool, build: impl FnOnce(TaskBase) -> FireFlights) -> Value {
    if crate::natives_gas::ability_over(ability) {
        return Value::None;
    }
    let (o, t) = new_task(w, n!("TFTAbilityTask_FireChronoProjectiles"), ability, build);
    t.base.persist.set(!cancel_on_dormant);
    Value::Obj(o)
}

fn rules_of(v: &Value) -> Vec<Value> {
    v.items().into_iter().filter(|r| matches!(r, Value::Obj(o) if there(o))).collect()
}

pub fn register(w: &mut World) {
    // FireChronoProjectiles(OwningAbility, ProjectileChronoDef, InitialTargets, FizzleRetargetRules, ChronoTags, NumProjectiles,
    // IntervalSeconds, bFireImmediately, bStopFiringWhenNoValidTargets, bCancelOnDormant). A dead unit that still stands there
    // is kept as an initial target: only the choice of a target judges it.
    reg(w, &["TFTAbilityTask_FireChronoProjectiles::FireChronoProjectiles"], |w, _, a| {
        make(w, &arg(a, 0), opt(a, 9, b(false)).truthy(), |base| FireFlights {
            base,
            me: RefCell::new(Weak::new()),
            cd: soft(w, &arg(a, 1)).as_obj().cloned(),
            first: arg(a, 2).items().iter().filter_map(|t| t.as_obj().cloned()).filter(there).collect(),
            rules: rules_of(&arg(a, 3)),
            touch_rules: Vec::new(),
            tags: T::names(&arg(a, 4)),
            num: (opt(a, 5, int(1)).i() as i32).max(0),
            interval: (arg(a, 6).f() as f32).max(0.0),
            at_once: opt(a, 7, b(true)).truthy(),
            stop: opt(a, 8, b(true)).truthy(),
            from: None,
            touches: false,
            only_target: false,
            ends_on_touch: false,
            parts: RefCell::new(Vec::new()),
            entries: RefCell::new(Vec::new()),
            fired: Cell::new(0),
            next: Cell::new(0),
            countdown: Cell::new(0.0),
            done: Cell::new(false),
            completed: Cell::new(false),
        })
    });
    // FireChronoProjectileFromLocation(OwningAbility, ProjectileChronoDef, SourceLocation, SourceRotation, TargetActor,
    // TargetLocation, TargetRotation, FizzleRetargetRules, OverlapTargetRules, ChronoTags, bEnableOverlap,
    // bOnlyOverlapTargetActor, bDestroyOnOverlap, bCancelOnDormant): one shot, as the task begins; with an actor that
    // is there it must be a valid target (else no shot), without one the shot goes to TargetLocation and follows nobody
    reg(w, &["TFTAbilityTask_FireChronoProjectiles::FireChronoProjectileFromLocation"], |w, _, a| {
        let target = arg(a, 4).as_obj().cloned().filter(there);
        make(w, &arg(a, 0), arg(a, 13).truthy(), |base| FireFlights {
            base,
            me: RefCell::new(Weak::new()),
            cd: soft(w, &arg(a, 1)).as_obj().cloned(),
            from: Some(FromPlace { at: v3(&arg(a, 2)), turn: turn_of(&arg(a, 3)), to: v3(&arg(a, 5)), to_turn: turn_of(&arg(a, 6)), at_nobody: target.is_none() }),
            stop: target.is_some(),
            first: target.into_iter().collect(),
            rules: rules_of(&arg(a, 7)),
            touch_rules: rules_of(&arg(a, 8)),
            tags: T::names(&arg(a, 9)),
            num: 1,
            interval: 0.0,
            at_once: true,
            touches: arg(a, 10).truthy(),
            only_target: arg(a, 11).truthy(),
            ends_on_touch: arg(a, 12).truthy(),
            parts: RefCell::new(Vec::new()),
            entries: RefCell::new(Vec::new()),
            fired: Cell::new(0),
            next: Cell::new(0),
            countdown: Cell::new(0.0),
            done: Cell::new(false),
            completed: Cell::new(false),
        })
    });
    reg(w, &["TFTAbilityTask_FireChronoProjectiles::DestroyProjectileByHandle"], |w, _, a| {
        let h = Handle::of(&arg(a, 0));
        b(h.named() && flights(w).destroy(w, h, true))
    });
    reg(w, &["TFTAbilityTask_FireChronoProjectiles::RetargetProjectileByHandle"], |w, _, a| {
        let Value::Obj(t) = arg(a, 1) else { return b(false) };
        b(retarget_by_handle(w, Handle::of(&arg(a, 0)), &t))
    });
}
