//! Units, ability systems, abilities, gameplay effects and their components: actors, ability specs, abilities, effect
//! specs, active effects, damage, mana, shields, heals and deaths.

use std::cell::{Cell, RefCell};
use crate::fx::HashMap;
use std::rc::{Rc, Weak};

use crate::fx::IndexMap;

use crate::n;
use crate::tags::{self as T, TagCounts};
use crate::value::*;
use crate::world::{Board, Timer, World};

pub const INSTANT: i64 = 0;
pub const INFINITE: i64 = 1;
pub const HAS_DURATION: i64 = 2;
/// Unreal's evaluation channels: an attribute's modifiers are summed channel by channel, lowest first, each channel's
/// result the next one's base; a stored modifier keeps op + 16 x channel.
pub const CHANNEL_DEFAULT: i64 = 1;
pub const CHANNEL_LAST: i64 = 9;

pub fn mod_code(op: i64, channel: i64) -> i64 {
    op + 16 * channel
}

/// A stored modifier's operation and channel (mod_code), without the mark of one with tag requirements (ModDef::code).
pub fn mod_kind(code: i64) -> i64 {
    code & 0xffff
}

/// The evaluation channel a modifier of an effect's data names.
pub fn channel_of(m: &Value) -> i64 {
    match m.get(crate::n!("EvaluationChannelSettings")).get(crate::n!("Channel")) {
        Value::None => CHANNEL_DEFAULT,
        v => v.i(),
    }
}

pub fn pmin(a: f64, b: f64) -> f64 {
    if b < a {
        b
    } else {
        a
    }
}

pub fn pmax(a: f64, b: f64) -> f64 {
    if b > a {
        b
    } else {
        a
    }
}

/// A field by its key (None when missing).
pub fn fd(d: &Fields, key: Name) -> Value {
    d.get(&key).cloned().unwrap_or(Value::None)
}

/// A field as a number: the default only when the key is missing; None counts as 0.
pub fn fnum(d: &Fields, key: Name, default: f64) -> f64 {
    match d.get(&key) {
        None => default,
        Some(v) => v.f(),
    }
}

pub(crate) fn vnum(v: &Value, key: Name, default: f64) -> f64 {
    match v {
        Value::Struct(s) => match s.borrow().get(&key) {
            None => default,
            Some(x) => x.f(),
        },
        Value::Obj(o) => match o.get(key) {
            None => default,
            Some(x) => x.f(),
        },
        _ => default,
    }
}

/// The modifiers of an effect's definition.
pub fn modifiers(defn: &Fields) -> Vec<Value> {
    fd(defn, n!("Modifiers")).items()
}

/// The attribute a GameplayAttribute struct (or a field reference) names.
pub fn attr_name(a: &Value) -> Option<Name> {
    match a {
        Value::None => None,
        Value::Field(_, n) => Some(*n),
        Value::Struct(s) => {
            let s = s.borrow();
            if let Some(Value::Field(_, n)) = s.get(&n!("Attribute")) {
                return Some(*n);
            }
            match s.get(&n!("AttributeName")) {
                Some(Value::Str(n)) if !n.as_str().is_empty() => Some(*n),
                _ => None,
            }
        }
        Value::Str(n) => Some(*n),
        _ => None,
    }
}

/// The class of the attribute SET (UAttributeSet) a GameplayAttribute struct belongs to; none: it does not say.
pub fn attr_set(a: &Value) -> Option<Name> {
    let Value::Struct(s) = a else {
        return if let Value::Field(c, _) = a { Some(*c) } else { None };
    };
    let s = s.borrow();
    match (s.get(&n!("Attribute")), s.get(&n!("AttributeOwner"))) {
        (Some(Value::Field(c, _)), _) => Some(*c),
        (_, Some(o)) => o.class_name(),
        _ => None,
    }
}

/// attr_name of an attribute whose set the system has (AscN::holds_set).
pub fn attr_on(s: &AscN, a: &Value) -> Option<Name> {
    attr_name(a).filter(|_| s.holds_set(attr_set(a)))
}

// ====================================================================================================================
pub type TargetListener = Rc<dyn Fn(&World, Option<&ObjRef>)>;

/// A unit of a fight (a TFTCharacter) or anything else with an ability system: the engine's part of it.
pub struct ActorN {
    pub me: Weak<Obj>,
    pub asc: Rc<AscN>,
    pub board: RefCell<Option<Weak<Board>>>,
    pub team: Cell<i64>,
    pub coord: Cell<Option<(i32, i32)>>,
    /// the hex the unit held before its last change of hex; a unit taken off the grid keeps the hex it left
    pub prev_coord: Cell<Option<(i32, i32)>>,
    pub pos: Cell<(f64, f64)>,
    /// Height above ground (BOARD_Z) from vertical movement (knock-ups, leaps). Used by the 3-D flight distance of
    /// projectiles with a speed (ProjectileN::drop).
    pub pos_z: Cell<f64>,
    pub home_slot: Cell<i64>,
    pub actor_id: Cell<i64>,
    /// the ended combat whose list keeps this actor (Board::end_actors), until that combat is taken apart
    pub entry: RefCell<Option<std::rc::Weak<crate::world::Board>>>,
    /// what its actor still stood in as the pool gave it out again (Board::refused)
    pub old_entry: RefCell<Option<crate::world::OldEntry>>,
    /// its root's yaw as a way on the ground
    pub forward: Cell<(f64, f64, f64)>,
    /// its root's whole rotation while that has a pitch (capsule.rs); None: the yaw alone
    pub tilt: Cell<Option<crate::capsule::Quat>>,
    /// its capsule's rotation beside its root (None: none), and the way the capsule lies while its listener has it tilted
    pub capsule_turn: Cell<Option<crate::capsule::Quat>>,
    pub capsule_axis: Cell<Option<[f64; 3]>>,
    /// not used by the rotation layers (rot_layers); the timeline facing part resets it
    pub face_goal: Cell<Option<(f64, f64)>>,
    /// the movement component's rotation layers (world::RotLayer), in order: priority, then age
    pub rot_layers: RefCell<Vec<crate::world::RotLayer>>,
    /// the next layer's sequence number
    pub rot_seq: Cell<u64>,
    /// the last rotation evaluate had a layer (world::eval_rotation: a store emptied since then gives the identity)
    pub rot_live: Cell<bool>,
    /// its movement component holds a location layer (a step's or teleport's persisting move)
    pub loc_live: Cell<bool>,
    /// where its location layers have it while its root stays a hair beside it, and the height there (world::root_takes)
    pub rest: Cell<Option<((f64, f64), f64)>>,
    /// its root's rotation as last written (rotation.rs), with the forward and tilt it goes with: a forward set by hand since
    /// then stands for itself (ActorN::root_turn)
    pub turn: Cell<Option<(crate::rotation::Turn, (f64, f64, f64), Option<crate::capsule::Quat>)>>,
    /// its movement component is being updated: place and turn are written at its slot of the walk (World::hold_transforms)
    pub updating: Cell<bool>,
    /// where the move that ends now ends, when that place is given from outside (natives_tft::RecordedEnds)
    pub recorded_end: Cell<Option<((f64, f64), f64)>>,
    /// the targeting component's face-target move and the movement component's move a step replaces: layer ids, 0 for none
    pub face_move: Cell<u64>,
    pub step_move: Cell<u64>,
    /// the movement component's rotation handle: the spawn rotation's layer, the camera turn's or a script's SetRotation, each
    /// in place of the one before; 0 for none
    pub turn_handle: Cell<u64>,
    /// a timeline's facing part turning the unit (natives_tft module_facing): (yaw from, yaw to, in radians; start
    /// time, blend seconds); World::tick turns it linearly over the blend, the target turn waits meanwhile
    pub face_blend: Cell<Option<(f64, f64, f64, f64)>>,
    /// when the facing part's hold ends (its stop point, over the phases: chrono cross_span); World::tick lets go
    pub face_until: Cell<f64>,
    pub data: RefCell<Option<ObjRef>>,
    /// its world's match's data overrides (variation.rs)
    pub variation: Rc<crate::variation::Variation>,
    pub key: Name,
    pub target: RefCell<Option<ObjRef>>,
    /// the unit of another board it still holds from the round before, when that unit is not made: its name is told as the old
    /// target of its next one, and nothing else asks for it
    pub absent_target: Cell<Option<Name>>,
    pub target_round: Cell<i64>,
    /// enemies outside the fight still holding it as their target when the fight begins: counted by
    /// TFTNumberOfEnemiesTargetingMagnitude only while the fight is set up, then 0
    pub outside_targeters: Cell<i32>,
    pub next_node: Cell<Option<(i32, i32)>>,
    pub path_distance: Cell<i64>,
    /// no longer in its fight's list
    pub left: Cell<bool>,
    pub destroyed: Cell<bool>,
    pub star: Cell<i64>,
    pub target_listeners: RefCell<Vec<TargetListener>>,
    pub list_index: Cell<usize>,
    /// the hex its own grid component names (a frame behind a step)
    pub shown: Cell<Option<(i32, i32)>>,
}

impl ExtObj for ActorN {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "actor"
    }
    fn actor(&self) -> Option<&ActorN> {
        Some(self)
    }
}

impl ActorN {
    /// A character back in its pool stands at the world's origin, unturned: the end of its movement component writes the
    /// identity as its transform.
    pub(crate) fn at_the_origin(&self) {
        self.pos.set((0.0, 0.0));
        self.pos_z.set(-crate::natives_board::BOARD_Z);
        self.forward.set((1.0, 0.0, 0.0));
        self.tilt.set(None);
        self.turn.set(None);
        self.rest.set(None);
    }
    /// Its root's rotation as its last write left it.
    pub fn root_turn(&self) -> crate::rotation::Turn {
        let (f, tilt) = (self.forward.get(), self.tilt.get());
        match self.turn.get() {
            Some((t, of, with)) if of == f && with == tilt => t,
            _ => crate::rotation::Turn::at(tilt.map_or_else(|| [0.0, crate::bionic::atan2(f.1, f.0) * 57.29577951308232, 0.0], crate::rotation::rotator)),
        }
    }
    /// Its root's rotation.
    pub fn turned(&self) -> crate::capsule::Quat {
        self.tilt.get().unwrap_or_else(|| self.root_turn().q)
    }
    /// Its root's pitch and yaw in degrees, as a rotator has them.
    pub fn rotator(&self) -> (f64, f64) {
        let f = self.forward.get();
        (self.tilt.get().map_or(0.0, |q| crate::capsule::pitch(q).to_degrees()), f.1.atan2(f.0).to_degrees())
    }
    /// The parts of a new actor object: the object, its ability system. The caller wraps the ActorN in its own kind (or uses
    /// it as is) and sets it as the object's engine part.
    pub fn make(w: &World, cls: Name, key: Name) -> (ObjRef, ActorN) {
        let obj = w.make_obj(cls, key, w.image.class_defaults(cls), None);
        crate::army_events::born(w, &obj);
        let asc_obj = w.make_obj(n!("TFTAbilitySystemComponent"), n!("AbilitySystemComponent"), Rc::new(IndexMap::default()), Some(obj.clone()));
        let asc = AscN::new(&asc_obj, &obj);
        asc_obj.set_ext(asc.clone());
        // the actor's own field of that name is its ability system
        obj.set(n!("AbilitySystemComponent"), Value::Obj(asc_obj));
        let a = ActorN {
            me: Rc::downgrade(&obj),
            asc,
            board: RefCell::new(None),
            team: Cell::new(0),
            coord: Cell::new(None),
            prev_coord: Cell::new(None),
            pos: Cell::new((0.0, 0.0)),
            pos_z: Cell::new(0.0),
            home_slot: Cell::new(0),
            actor_id: Cell::new(0),
            entry: RefCell::new(None),
            old_entry: RefCell::new(None),
            forward: Cell::new((1.0, 0.0, 0.0)),
            tilt: Cell::new(None),
            capsule_turn: Cell::new(None),
            capsule_axis: Cell::new(None),
            face_goal: Cell::new(None),
            rot_layers: RefCell::new(Vec::new()),
            rot_seq: Cell::new(0),
            rot_live: Cell::new(false),
            loc_live: Cell::new(false),
            rest: Cell::new(None),
            turn: Cell::new(None),
            updating: Cell::new(false),
            recorded_end: Cell::new(None),
            face_move: Cell::new(0),
            step_move: Cell::new(0),
            turn_handle: Cell::new(0),
            face_blend: Cell::new(None),
            face_until: Cell::new(0.0),
            data: RefCell::new(None),
            variation: crate::variation::of(w),
            key,
            target: RefCell::new(None),
            absent_target: Cell::new(None),
            target_round: Cell::new(i64::MIN),
            outside_targeters: Cell::new(0),
            next_node: Cell::new(None),
            path_distance: Cell::new(-1),
            left: Cell::new(false),
            destroyed: Cell::new(false),
            star: Cell::new(1),
            target_listeners: RefCell::new(Vec::new()),
            list_index: Cell::new(0),
            shown: Cell::new(None),
        };
        (obj, a)
    }

    /// A plain actor.
    pub fn new(w: &World, cls: Name, key: Name) -> ObjRef {
        let (obj, a) = ActorN::make(w, cls, key);
        obj.set_ext(Rc::new(a));
        obj
    }

    pub fn obj(&self) -> ObjRef {
        self.me.upgrade().expect("the actor's object")
    }

    pub fn dead(&self) -> bool {
        self.asc.tags.has(n!("Damage.Status.Dead"))
    }

    pub fn board(&self) -> Option<Rc<Board>> {
        self.board.borrow().as_ref().and_then(|b| b.upgrade())
    }

    pub fn target(&self) -> Option<ObjRef> {
        self.target.borrow().clone()
    }

    /// Answers whether the store went on to tell: the caller faces the target then (FaceTarget, with its flag).
    pub fn set_target(&self, w: &World, target: Option<ObjRef>) -> bool {
        let _prof = crate::prof::enter(crate::n!("asc: set_target"));
        // When the round the target was saved in is not the current one, the round is stored and the old target is taken as
        // none, so it is not told: its TFTNumberOfEnemiesTargetingMagnitude (Gargoyle Stoneplate) keeps counting this unit
        // until the next change of a current targeter. When the target changed, the old and the new one are told.
        // Only a target there already and saved in this round ends it here; the same target saved in an earlier round, and a
        // clear with no target there, tell the own list (and the target's) and face like a change.
        let round = crate::natives_gas::round_index_now(w);
        let stale = self.target_round.get() != round;
        self.target_round.set(round);
        let absent = self.absent_target.take();
        let same = match (&*self.target.borrow(), &target) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => absent.is_none(),
            _ => false,
        };
        if same && !stale && target.is_some() {
            return false;
        }
        let old = self.target.replace(target.clone());
        // the event stream's target change (none for an equal one)
        if !same {
            crate::events::emit(|| {
                let key = |o: &Option<ObjRef>| o.as_ref().and_then(|x| x.ext_ref()).and_then(|e| e.actor().map(|a| a.key.as_str().to_string())).unwrap_or_default();
                let was = absent.map_or_else(|| key(&old), |n| n.as_str().to_string());
                crate::events::Ev::new(w.now.get(), self.key.as_str(), crate::events::TARGET, &key(&target), 0.0, 0.0, &was)
            });
        }
        // a multicast delegate: its broadcast walks the invocation list last-bound first
        let __held1: Vec<_> = self.target_listeners.borrow().clone();
        for f in __held1.into_iter().rev() {
            f(w, target.as_ref());
        }
        for who in [if stale { None } else { old }, target].into_iter().flatten() {
            targeters_changed(w, &who);
        }
        true
    }

    /// Update the actor's grid coordinate and notify the vacated and occupied grid slots.
    pub fn set_coord(&self, w: &World, new: Option<(i32, i32)>) {
        let old = self.coord.get();
        self.coord.set(new);
        if old != new {
            self.prev_coord.set(old);
            crate::natives_board::notify_slot_change(w, self.board().as_ref(), &self.obj(), old, new);
        }
    }
}

/// The actor part of an object, when it is an actor of any kind (Actor, Item, Army, Projectile).
pub fn actor_ext(o: &ObjRef) -> Option<ExtRef> {
    o.ext_ref().filter(|e| e.actor().is_some())
}

pub fn is_actor(o: &ObjRef) -> bool {
    actor_ext(o).is_some()
}

/// The ability system of an actor object, a grid slot, a grid, or an ASC object itself.
pub fn asc_of(o: &ObjRef) -> Option<Rc<AscN>> {
    let Some(e) = o.ext_ref() else { return crate::natives_board::grid_asc(o) };
    if let Some(a) = e.actor() {
        return Some(a.asc.clone());
    }
    if let Some(s) = ext_as::<crate::natives_board::SlotN>(&e) {
        return Some(s.asc.clone());
    }
    ext_as::<AscN>(&e)
}

/// Whose an effect's handle is (Unreal's GlobalActiveGameplayEffectHandles): any system's, a board's hex as well as a unit's.
#[derive(Default)]
struct EffectOwners {
    map: RefCell<HashMap<i64, Weak<AscN>>>,
    /// the size at which those gone are taken out
    full: Cell<usize>,
}

pub(crate) fn note_effect_owner(w: &World, handle: i64, s: &Rc<AscN>) {
    let known = w.part::<EffectOwners>("effect owners");
    let mut map = known.map.borrow_mut();
    if map.len() >= known.full.get().max(1024) {
        map.retain(|h, s| s.upgrade().is_some_and(|s| s.effects.borrow().contains_key(h)));
        known.full.set(map.len() * 2);
    }
    map.insert(handle, Rc::downgrade(s));
}

/// The system that holds the effect of that handle.
pub fn effect_owner(w: &World, handle: i64) -> Option<Rc<AscN>> {
    let s = w.part::<EffectOwners>("effect owners").map.borrow().get(&handle)?.upgrade()?;
    let holds = s.effects.borrow().contains_key(&handle);
    holds.then_some(s)
}

/// A world's end: the system lets go of what it holds. Its effects hold their target and source systems
/// (Eff.target, SpecN.source, a spec's watch list) and the systems hold their effects, so systems point at each
/// other in circles that clearing the world's objects does not undo: without this every effect, spec and listener of a
/// fight stays in memory. Nothing reads a system after its world has ended.
pub fn release_asc(a: &AscN) {
    let _effects = std::mem::take(&mut *a.effects.borrow_mut());
    // an effect's timers call back into the effect (Eff -> timers -> callback -> Eff): those circles too
    for e in _effects.values() {
        e.links.borrow_mut().clear();
        *e.tag_bind.borrow_mut() = None;
        *e.level_by_tag.borrow_mut() = None;
        for t in std::mem::take(&mut *e.timers.borrow_mut()) {
            t.f.borrow_mut().take();
        }
        if let Some(t) = e.ptimer.borrow_mut().take() {
            t.f.borrow_mut().take();
        }
    }
    let _mods = std::mem::take(&mut *a.mods.borrow_mut());
    let _dependents = std::mem::take(&mut *a.dependents.borrow_mut());
    let _specs = std::mem::take(&mut *a.specs.borrow_mut());
    let _index = std::mem::take(&mut *a.trig_index.borrow_mut());
    let _by_tag = a.tag_triggered.borrow_mut().take();
    let _events = a.event_listeners.clear();
    let _attrs = std::mem::take(&mut *a.attr_listeners.borrow_mut());
    let _any = std::mem::take(&mut *a.any_attr_listeners.borrow_mut());
    let _damage = (a.damage_listeners.deal.clear(), a.damage_listeners.take.clear());
    let _heard = std::mem::take(&mut *a.heard.borrow_mut());
    let _activate = std::mem::take(&mut *a.activate_listeners.borrow_mut());
    a.tags.clear_listeners();
    a.blocked.clear_listeners();
    let _ticking = std::mem::take(&mut *a.ticking.borrow_mut());
}

/// An actor leaves a match world for good (a fight's temporary actors, a sold unit): its system is let go of, as
/// World::drop does at the world's end, unless a live effect on one of the world's actors still reads it (its spec's
/// source, or a system whose attributes its size watches). Whether it was let go of.
pub fn release_gone(w: &World, gone: &ObjRef) -> bool {
    crate::charms_match::unit_returned(w, gone); // its actor is back in the pool
    let Some(a) = asc_of(gone) else { return false };
    // one of its own effects is being removed right now, and that is what ended it (Cloning's copy, used up in the star-up its tag's
    // going starts: natives_shop.rs watch_suppression): its lists are still walked, so it is left for the world's end
    if a.scope.get() > 0 {
        return false;
    }
    let actors: Vec<ObjRef> = w.actors.borrow().clone();
    for x in actors.iter().filter(|x| !Rc::ptr_eq(x, gone)) {
        let Some(s) = asc_of(x) else { continue };
        let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for e in effs {
            let spec: &Rc<SpecN> = &e.spec;
            if spec.source.as_ref().is_some_and(|src| Rc::ptr_eq(src, &a)) || e.links.borrow().iter().any(|l| Rc::ptr_eq(&l.sys, &a)) {
                return false;
            }
        }
    }
    release_asc(&a);
    // the object itself is NOT cleared: other parts keep plain references to a gone actor and read it after the fight (a
    // projectile's touched list, natives_tft ProjectileN::tick)
    true
}

/// Somebody began or stopped targeting the unit: effects with a TFTNumberOfEnemiesTargetingMagnitude are worked out again.
pub fn targeters_changed(w: &World, unit: &ObjRef) {
    let _prof = crate::prof::enter(crate::n!("asc: targeters_changed"));
    let Some(asc) = asc_of(unit) else { return };
    if !is_actor(unit) {
        return;
    }
    for eff in counting_effects(w, unit) {
        asc.world_update_effect(w, &eff);
    }
}

/// The unit's live effects with a TFTNumberOfEnemiesTargetingMagnitude modifier (their class's answer kept per class).
pub fn counting_effects(w: &World, unit: &ObjRef) -> Vec<Rc<Eff>> {
    let Some(asc) = asc_of(unit) else { return Vec::new() };
    let effs: Vec<Rc<Eff>> = asc.effects.borrow().values().cloned().collect();
    effs.into_iter()
        .filter(|eff| !eff.removed.get() && !eff.inhibited.get())
        .filter(|eff| {
            let cls = eff.spec.cls;
            let known = w.counts_targeters.borrow().get(&cls).copied();
            match known {
                Some(c) => c,
                None => {
                    let c = modifiers(&eff.spec.defn).iter().any(|m| {
                        let c = m.get(crate::n!("ModifierMagnitude")).get(crate::n!("CustomMagnitude")).get(crate::n!("CalculationClassMagnitude"));
                        match c.class_name() {
                            Some(n) => w.image.is_a(n, n!("TFTNumberOfEnemiesTargetingMagnitude")),
                            None => false,
                        }
                    });
                    w.counts_targeters.borrow_mut().insert(cls, c);
                    c
                }
            }
        })
        .collect()
}

// ====================================================================================================================
pub struct AbilitySpec {
    pub cls: Name,
    pub level: Cell<i64>,
    pub handle: i64,
    pub instances: RefCell<Vec<ObjRef>>,
    /// the object the class's own tests run on (never run itself)
    pub probe: RefCell<Option<ObjRef>>,
    pub params: IndexMap<Name, Value>,
    pub source: Option<ObjRef>,
    pub triggers: RefCell<Vec<Name>>,
    pub defaults: Rc<Fields>,
    pub active_count: Cell<i64>,
    pub stat: Rc<AbilityStatic>,
    /// Unreal's RemoveAfterActivation (K2_GiveAbilityAndActivateOnce): taken away when its run ends
    pub remove_after: Cell<bool>,
    /// the entry of an effect's GrantAbilityConfigs it was granted by: the config's own ability object, its RemovalPolicy
    /// (0 taken away with the effect's force, 1 after its run, 2 never: take_component_abilities)
    pub config: Option<ObjRef>,
    pub removal: i64,
    /// the caller numbers of the effect that gave it (SetByCallerTagMagnitudes): those of every effect it makes
    /// (AscN::make_spec)
    pub set_by_caller: RefCell<IndexMap<Name, f64>>,
}
crate::ext_obj!(AbilitySpec, "ability spec");

/// An ability given while the list is locked, or just being given: with the owned tags that start it, and whether it is to run once
/// (GiveAbilityAndActivateOnce).
struct LateGive {
    spec: Rc<AbilitySpec>,
    watch: Vec<(Name, i64)>,
    once: bool,
}

/// The effect that grants an ability, and the entry of its config list.
pub struct Grant<'a> {
    pub eff: &'a Rc<Eff>,
    pub config: Option<ObjRef>,
    pub removal: i64,
}

/// What an ability class's settings say, read once per class.
pub struct AbilityStatic {
    pub policy: i64,
    pub retrigger: bool,
    pub tags: Vec<Name>,
    pub blocked_by: Vec<Name>,
    pub required: Vec<Name>,
    pub source_blocked: Vec<Name>,
    pub source_required: Vec<Name>,
    pub cost: Option<Name>,
    pub cooldown_tags: Vec<Name>,
    pub owned: Vec<Name>,
    pub blocks: Vec<Name>,
    pub casting: Vec<Name>,
    pub cancels: Vec<Name>,
    pub can_script: bool,
}

impl AbilityStatic {
    pub fn of(w: &World, name: Name, d: &Fields) -> Rc<AbilityStatic> {
        if let Some(s) = w.statics.borrow().get(&name) {
            return s.clone();
        }
        let cost = fd(d, n!("CostGameplayEffectClass")).class_name();
        let cooldown = fd(d, n!("CooldownGameplayEffectClass")).class_name();
        let can_script = match w.image.find_function(name, n!("K2_CanActivateAbility")) {
            Some(f) => !f.native && f.raw_code.as_array().map_or(false, |a| !a.is_empty()),
            None => false,
        };
        let s = Rc::new(AbilityStatic {
            policy: fnum(d, n!("InstancingPolicy"), 0.0) as i64,
            retrigger: fd(d, n!("bRetriggerInstancedAbility")).truthy(),
            tags: T::names(&fd(d, n!("AbilityTags"))),
            blocked_by: T::names(&fd(d, n!("ActivationBlockedTags"))),
            required: T::names(&fd(d, n!("ActivationRequiredTags"))),
            source_blocked: T::names(&fd(d, n!("SourceBlockedTags"))),
            source_required: T::names(&fd(d, n!("SourceRequiredTags"))),
            cost,
            cooldown_tags: cooldown.map(|c| granted_tags(&w.image.class_defaults(c))).unwrap_or_default(),
            owned: T::names(&fd(d, n!("ActivationOwnedTags"))),
            blocks: T::names(&fd(d, n!("BlockAbilitiesWithTag"))),
            casting: T::names(&fd(d, n!("CastingOwnedTags"))),
            cancels: T::names(&fd(d, n!("CancelAbilitiesWithTag"))),
            can_script,
        });
        w.statics.borrow_mut().insert(name, s.clone());
        s
    }
}

/// One instance of an ability class: the engine's part of the object.
pub struct AbilityN {
    pub me: Weak<Obj>,
    pub asc: Weak<AscN>,
    pub spec: Rc<AbilitySpec>,
    pub active: Cell<bool>,
    pub tasks: RefCell<Vec<ObjRef>>,
    pub event: RefCell<Value>,
    pub ending: Cell<bool>,
    /// The end of the ability has begun: set as it starts, before the ability goes dormant; cleared as the next run begins.
    /// From then on the ability is over for who makes its tasks (natives_gas.rs ability_over)
    pub end_begun: Cell<bool>,
    pub casting: Cell<bool>,
    pub blocking: Cell<bool>,
    /// bIsDormant: see make_dormant
    pub dormant: Cell<bool>,
    /// the ability's scope lock while it applies an effect to a target list, and the ends asked meanwhile (true: a cancel):
    /// target_list_lock
    pub lock: Cell<i32>,
    pub after_lock: RefCell<Vec<bool>>,
    /// the level this run has noted: set_ability_level tells it of another one
    pub noted_level: Cell<i64>,
}
impl ExtObj for AbilityN {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "ability"
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        self.tasks.borrow().iter().for_each(|x| t.obj(x));
        t.value(&self.event.borrow());
    }
}

impl AbilityN {
    pub fn new(w: &World, asc: &Rc<AscN>, spec: &Rc<AbilitySpec>) -> ObjRef {
        let oname = Name::new(&format!("{}_{}", spec.cls, w.handle()));
        let obj = w.make_obj(spec.cls, oname, spec.defaults.clone(), Some(asc.owner()));
        for (k, v) in &spec.params {
            obj.set(*k, copy_value(v));
        }
        let a = AbilityN {
            me: Rc::downgrade(&obj),
            asc: Rc::downgrade(asc),
            spec: spec.clone(),
            active: Cell::new(false),
            tasks: RefCell::new(Vec::new()),
            event: RefCell::new(Value::None),
            ending: Cell::new(false),
            end_begun: Cell::new(false),
            casting: Cell::new(false),
            blocking: Cell::new(false),
            dormant: Cell::new(false),
            lock: Cell::new(0),
            after_lock: RefCell::new(Vec::new()),
            noted_level: Cell::new(spec.level.get()),
        };
        obj.set_ext(Rc::new(a));
        obj
    }

    pub fn asc(&self) -> Rc<AscN> {
        self.asc.upgrade().expect("the ability's system")
    }
}

pub fn ability_of(o: &ObjRef) -> Option<Rc<AbilityN>> {
    o.ext::<AbilityN>()
}

/// What every task an ability starts has: it lives until it ends or its ability does.
pub struct TaskBase {
    pub me: Weak<Obj>,
    pub ability: Option<ObjRef>,
    pub ticking: Cell<bool>,
    pub ended: Cell<bool>,
    pub ready: Cell<bool>,
    pub late: Cell<bool>,
    pub born: Cell<i64>,
    /// kept through its ability's dormancy (make_dormant)
    pub persist: Cell<bool>,
}

impl TaskBase {
    pub fn obj(&self) -> ObjRef {
        self.me.upgrade().expect("the task's object")
    }

    /// The ability system the task belongs to: its ability's.
    pub fn ability_asc(&self) -> Option<Rc<AscN>> {
        self.ability.as_ref().and_then(ability_of).map(|a| a.asc())
    }

    /// The unit the task's ability works for, by its key (an item's ability works for the item's holder), and the ability
    /// (Timer::setter).
    pub fn unit_and_ability(&self) -> Option<(Name, ObjRef)> {
        let s = self.ability_asc()?;
        let unit = match crate::items::item_of(&s.owner()) {
            Some(i) => actor_ext(&i.held_by()?).and_then(|e| e.actor().map(|a| a.key))?,
            None => s.owner_key(),
        };
        Some((unit, self.ability.clone()?))
    }

    /// Every task but two asks this before each word it tells: its ability, when kept per actor, is active; when made per run,
    /// it is not garbage.
    pub fn broadcasts(&self) -> bool {
        match self.ability.as_ref().and_then(|o| ability_of(o).map(|a| (o, a))) {
            Some((_, a)) if a.spec.stat.policy == 1 => a.active.get(),
            Some((o, _)) => !matches!(o.props().get(&n!("@destroyed")), Some(Value::Bool(true))),
            None => true,
        }
    }

    /// The task's delegate list of that name hears it (nothing once the task has ended, or while its ability is not active).
    pub fn fire(&self, w: &World, name: Name, args: &[Value]) {
        if self.broadcasts() {
            self.fire_unasked(w, name, args);
        }
    }

    /// `fire` of a task that asks its ability alone, ended itself or not: a repeat's end
    pub fn fire_ended_too(&self, w: &World, name: Name, args: &[Value]) {
        if self.broadcasts() {
            let list = self.obj().get(name).unwrap_or(Value::None);
            w.fire(&list, args);
        }
    }

    /// The word of a task that does not ask after its ability: a repeat's action, a plain gameplay task's wait
    /// (UGameplayTask_WaitDelay), an item moved in an army.
    pub fn fire_unasked(&self, w: &World, name: Name, args: &[Value]) {
        if !self.ended.get() {
            let list = self.obj().get(name).unwrap_or(Value::None);
            w.fire(&list, args);
        }
    }
}

/// A task's own behaviour.
pub trait Task {
    fn base(&self) -> &TaskBase;
    fn activate(self: Rc<Self>, _w: &World) {}
    fn cleanup(&self, _w: &World) {}
    fn tick_task(&self, _w: &World, _dt: f64) {}
    /// Its ability goes dormant (nothing for most tasks).
    fn on_dormant(&self, _w: &World) {}
    /// A wait that ends when so much of the combat phase has passed (WaitOnTimePassedInPhase, counted from its start).
    fn combat_time(&self) -> Option<f32> {
        None
    }
    /// A task that is a move of a unit's movement component (a grid step): that unit. Its tick is the move's update in the
    /// movement handler's walk (World::tick), not a task tick.
    fn mover(&self) -> Option<crate::value::Name> {
        None
    }
}

/// A task ends, once; it stops ticking, lets go of what it listens to and leaves its ability's list.
pub fn task_end(w: &World, t: &dyn Task) {
    let b = t.base();
    if b.ended.get() {
        return;
    }
    b.ended.set(true);
    b.ticking.set(false);
    // UGameplayTask::OnDestroy: MarkAsGarbage
    if let Some(o) = b.me.upgrade() {
        o.mark_garbage(w.collections.get());
    }
    // FC_TASKEND=TEXT (stderr, a diagnostic): each task ended whose ability's class holds TEXT, with the clock and
    // whether it persists through dormancy
    if let Some(k) = crate::env_once!("FC_TASKEND") {
        let an = b.ability.as_ref().map(|o| o.cls.as_str().to_string()).unwrap_or_default();
        if an.contains(k.as_str()) {
            eprintln!("TASKEND {:.6} {} persist {} {}", w.now.get(), an, b.persist.get(), std::backtrace::Backtrace::force_capture().to_string().lines().filter(|l| l.contains("tft_engine")).take(8).collect::<Vec<_>>().join(" | "));
        }
    }
    t.cleanup(w);
    if let Some(ab) = b.ability.as_ref().and_then(ability_of) {
        // the LAST ticking task takes the ended one's place, and the end of the last one switches the component's tick off
        // at once
        if let Some(sys) = ab.asc.upgrade() {
            let at = sys.ticking.borrow().iter().position(|x| std::ptr::eq(x.base(), b));
            if let Some(i) = at {
                sys.ticking.borrow_mut().swap_remove(i);
                if sys.ticking.borrow().is_empty() {
                    w.tick_place_free(&crate::world::TickKey::Asc(sys.clone()));
                }
            }
        }
        let me = b.me.as_ptr();
        ab.tasks.borrow_mut().retain(|x| !std::ptr::eq(Rc::as_ptr(x), me));
    }
}

// ====================================================================================================================
/// Where an effect's sizes come from besides its maker.
#[derive(Clone, Default)]
pub struct SpecContext {
    pub magnitude_class: Option<Name>,
    pub target: Option<Rc<AscN>>,
    /// the context's effect causer when it is not its instigator: the projectile an effect came from
    pub causer: Option<ObjRef>,
}

/// A gameplay effect about to be applied (Unreal's FGameplayEffectSpec).
pub struct SpecN {
    pub cls: Name,
    pub defn: Rc<Fields>,
    pub level: Cell<f64>,
    pub source: Option<Rc<AscN>>,
    pub ability: Option<ObjRef>,
    pub set_by_caller: RefCell<IndexMap<Name, f64>>,
    pub dynamic_tags: RefCell<Vec<Name>>,
    pub dynamic_granted: RefCell<Vec<Name>>,
    pub stacks: Cell<i64>,
    pub duration: Cell<Option<f64>>,
    pub context: RefCell<SpecContext>,
    /// what its definition says, worked out once (the definition never changes): the tag requirements
    /// (application, ongoing, removal) and the components
    pub known: Rc<SpecKnown>,
}
crate::ext_obj!(SpecN, "spec");

/// What a spec's definition says, worked out the first time it is asked for.
#[derive(Default)]
pub struct SpecKnown {
    reqs: [RefCell<Option<Rc<Requirements>>>; 3],
    comps: RefCell<Option<Rc<Vec<ObjRef>>>>,
    mods: RefCell<Option<Rc<Vec<ModDef>>>>,
    captures: RefCell<Option<Rc<Captures>>>,
    calcs: RefCell<Option<Rc<Vec<(CalcEvent, Name)>>>>,
}

/// An attribute an effect's definition captures without a snapshot (FGameplayEffectAttributeCaptureDefinition):
/// AttributeSource 0 the spec's source, 1 its target.
#[derive(Clone, PartialEq)]
pub struct Capture {
    pub name: Name,
    pub side: i64,
    pub set: Option<Name>,
}

/// What an effect follows: each modifier's captures, and all of them once each, the source's first, with those of its
/// components that follow attributes.
pub struct Captures {
    pub of_mod: Vec<Vec<Capture>>,
    pub all: Vec<Capture>,
}

/// The attributes a magnitude captures, each with its bSnapshot: an attribute-based one its backing attribute, a custom one
/// its class's RelevantAttributesToCapture.
fn capture_definitions(w: &World, m: &Value) -> Vec<(Capture, bool)> {
    let defs = match vnum(m, crate::n!("MagnitudeCalculationType"), 0.0) as i64 {
        1 => vec![m.get(crate::n!("AttributeBasedMagnitude")).get(crate::n!("BackingAttribute"))],
        2 => {
            let c = m.get(crate::n!("CustomMagnitude")).get(crate::n!("CalculationClassMagnitude")).class_name();
            match c.filter(|c| w.image.classes.contains_key(c)) {
                Some(c) => fd(&w.image.class_defaults(c), n!("RelevantAttributesToCapture")).items(),
                None => Vec::new(),
            }
        }
        _ => Vec::new(),
    };
    defs.iter()
        .filter_map(|d| {
            let what = d.get(crate::n!("AttributeToCapture"));
            let c = Capture { name: attr_name(&what)?, side: (vnum(d, crate::n!("AttributeSource"), 0.0) != 0.0) as i64, set: attr_set(&what) };
            Some((c, d.get(crate::n!("bSnapshot")).truthy()))
        })
        .collect()
}

/// Those an effect goes on following: the snapshots left out.
fn magnitude_captures(w: &World, m: &Value) -> Vec<Capture> {
    capture_definitions(w, m).into_iter().filter(|(_, snapshot)| !snapshot).map(|(c, _)| c).collect()
}

/// Whether every attribute the magnitude captures was found (capture_system). Without one the calculation FAILS: a
/// modifier's number is 0 (work_out), an entry of a component's list is passed over (combine).
fn can_calculate(w: &World, m: &Value, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> bool {
    capture_definitions(w, m).iter().all(|(c, _)| {
        let side = if c.side == 0 { spec.source.as_ref() } else { target };
        side.is_some_and(|s| capture_system(w, s, c.name, c.set).is_some())
    })
}

/// One registered capture of an active effect: the system it was found on (capture_system), kept until the effect
/// registers anew or goes.
pub struct Link {
    pub capture: Capture,
    pub sys: Rc<AscN>,
}

/// A modifier of an effect's definition (FGameplayModifierInfo).
pub struct ModDef {
    pub attr: Option<Name>,
    set: Option<Name>,
    pub op: i64,
    /// mod_code(op, channel); one with tag requirements has its place + 1 above bit 16 (counts)
    pub code: i64,
    pub magnitude: Value,
    tags: Option<ModTags>,
}

/// A modifier's SourceTags and TargetTags: the tags needed and the tags that must be absent.
struct ModTags {
    source: (Vec<Name>, Vec<Name>),
    target: (Vec<Name>, Vec<Name>),
}

impl ModDef {
    fn of(m: &Value, i: usize) -> ModDef {
        let req = |key: Name| {
            let r = m.get(key);
            (T::names(&r.get(crate::n!("RequireTags"))), T::names(&r.get(crate::n!("IgnoreTags"))))
        };
        let (source, target) = (req(crate::n!("SourceTags")), req(crate::n!("TargetTags")));
        let tagged = !(source.0.is_empty() && source.1.is_empty() && target.0.is_empty() && target.1.is_empty());
        let op = m.get(crate::n!("ModifierOp")).i();
        ModDef {
            attr: attr_name(&m.get(crate::n!("Attribute"))),
            set: attr_set(&m.get(crate::n!("Attribute"))),
            op,
            code: mod_code(op, channel_of(m)) + if tagged { (i as i64 + 1) << 16 } else { 0 },
            magnitude: m.get(crate::n!("ModifierMagnitude")),
            tags: tagged.then_some(ModTags { source, target }),
        }
    }

    /// The attribute it changes on this system: none when the system lacks its set (AscN::holds_set).
    fn on(&self, target: &AscN) -> Option<Name> {
        self.attr.filter(|_| target.holds_set(self.set))
    }
}

/// The source and the target of an effect whose magnitude reads a captured attribute: their tags decide which of the
/// attribute's modifiers count.
#[derive(Clone, Copy)]
pub struct EvalTags<'a> {
    pub source: Option<&'a Rc<AscN>>,
    pub target: Option<&'a Rc<AscN>>,
    /// the effect itself: its ability's tags count with the source's
    pub spec: Option<&'a SpecN>,
}

/// Whether a stored modifier counts in an evaluation: both its tag requirements met by the evaluation's source and target
/// tags. An attribute's current value is evaluated without tags: a modifier that only ignores tags counts there, one that
/// needs a tag never does.
fn counts(eff: &Rc<Eff>, code: i64, tags: Option<EvalTags>) -> bool {
    if code >> 16 == 0 {
        return true;
    }
    let mods = eff.spec.mods();
    let Some(t) = mods.get((code >> 16) as usize - 1).and_then(|m| m.tags.as_ref()) else { return true };
    t.met(tags.unwrap_or(EvalTags { source: None, target: None, spec: None }))
}

impl ModTags {
    fn met(&self, e: EvalTags) -> bool {
        let met = |r: &(Vec<Name>, Vec<Name>), who: Option<&Rc<AscN>>, more: &[Name]| {
            let has = |x: &Name| who.is_some_and(|a| a.tags.has(*x)) || T::has_any(more, &[*x], false);
            r.0.iter().all(has) && !r.1.iter().any(has)
        };
        let more = if self.source.0.is_empty() && self.source.1.is_empty() { Vec::new() } else { e.spec.map_or(Vec::new(), |s| s.source_spec_tags()) };
        met(&self.source, e.source, &more) && met(&self.target, e.target, &[])
    }
}

pub const REQ_APPLICATION: usize = 0;
pub const REQ_ONGOING: usize = 1;
pub const REQ_REMOVAL: usize = 2;

impl SpecN {
    /// The definition's tag requirements of one kind: application, ongoing or removal (REQ_*).
    pub fn requirements(&self, which: usize) -> Rc<Requirements> {
        if let Some(r) = self.known.reqs[which].borrow().as_ref() {
            return r.clone();
        }
        let key = [n!("ApplicationTagRequirements"), n!("OngoingTagRequirements"), n!("RemovalTagRequirements")][which];
        let r = Rc::new(tag_requirements(&self.defn, key));
        *self.known.reqs[which].borrow_mut() = Some(r.clone());
        r
    }

    /// The definition's modifiers, read once.
    pub fn mods(&self) -> Rc<Vec<ModDef>> {
        if let Some(m) = self.known.mods.borrow().as_ref() {
            return m.clone();
        }
        let m: Rc<Vec<ModDef>> = Rc::new(modifiers(&self.defn).iter().enumerate().map(|(i, m)| ModDef::of(m, i)).collect());
        *self.known.mods.borrow_mut() = Some(m.clone());
        m
    }

    /// The custom calculations of its modifiers that an event outside its system runs again (calc_event), each once.
    pub fn calcs(&self, w: &World) -> Rc<Vec<(CalcEvent, Name)>> {
        if let Some(c) = self.known.calcs.borrow().as_ref() {
            return c.clone();
        }
        let mut found: Vec<(CalcEvent, Name)> = Vec::new();
        for m in self.mods().iter().filter(|m| vnum(&m.magnitude, crate::n!("MagnitudeCalculationType"), 0.0) as i64 == 2) {
            let cls = m.magnitude.get(crate::n!("CustomMagnitude")).get(crate::n!("CalculationClassMagnitude")).class_name();
            if let Some((e, c)) = cls.and_then(|c| calc_event(w, c).map(|e| (e, c))) {
                if !found.contains(&(e, c)) {
                    found.push((e, c));
                }
            }
        }
        let found = Rc::new(found);
        *self.known.calcs.borrow_mut() = Some(found.clone());
        found
    }

    /// What the effect follows (Captures), read once.
    pub fn captures(&self, w: &World) -> Rc<Captures> {
        if let Some(c) = self.known.captures.borrow().as_ref() {
            return c.clone();
        }
        let of_mod: Vec<Vec<Capture>> = self.mods().iter().map(|m| magnitude_captures(w, &m.magnitude)).collect();
        let mut found: Vec<Capture> = of_mod.iter().flatten().cloned().collect();
        for comp in self.comps().iter() {
            if comp.cls == n!("TFTStoredHealthEffectComponent") {
                // (the attributes its stored health parts capture)
                found.extend(stored_health_parts(comp).items().iter().flat_map(|p| magnitude_captures(w, &p.get(crate::n!("Value")))));
            }
            if comp.cls == n!("TFTModifierEffectComponent") && comp.get_n(crate::n!("bUpdateOnAttributeChanged")).truthy() {
                let mut sizes = vec![comp.get_n(crate::n!("ModifierMagnitude"))];
                if comp.get_n(crate::n!("bChangeOverTimeForPeriodic")).truthy() {
                    sizes.push(comp.get_n(crate::n!("TargetMagnitude")));
                }
                for size in sizes {
                    let parts = first_list(&size);
                    if parts.truthy() {
                        found.extend(parts.items().iter().flat_map(|p| magnitude_captures(w, &p.get(crate::n!("Value")))));
                    } else {
                        found.extend(magnitude_captures(w, &size));
                    }
                }
            }
        }
        let mut all: Vec<Capture> = Vec::new();
        for side in [0, 1] {
            for c in found.iter().filter(|c| c.side == side) {
                if !all.contains(c) {
                    all.push(c.clone());
                }
            }
        }
        let c = Rc::new(Captures { of_mod, all });
        *self.known.captures.borrow_mut() = Some(c.clone());
        c
    }

    /// The definition's components, read once.
    pub fn comps(&self) -> Rc<Vec<ObjRef>> {
        if let Some(c) = self.known.comps.borrow().as_ref() {
            return c.clone();
        }
        let c = Rc::new(comps_of(&self.defn));
        *self.known.comps.borrow_mut() = Some(c.clone());
        c
    }
}

impl SpecN {
    pub fn new(w: &World, cls: Name, level: f64, source: Option<Rc<AscN>>, ability: Option<ObjRef>) -> Rc<SpecN> {
        let defn = w.image.class_defaults(cls);
        SpecN::with_defn(cls, defn, level, source, ability)
    }

    pub fn with_defn(cls: Name, defn: Rc<Fields>, level: f64, source: Option<Rc<AscN>>, ability: Option<ObjRef>) -> Rc<SpecN> {
        Rc::new(SpecN {
            cls,
            defn,
            level: Cell::new(level),
            source,
            ability,
            set_by_caller: RefCell::new(IndexMap::default()),
            dynamic_tags: RefCell::new(Vec::new()),
            dynamic_granted: RefCell::new(Vec::new()),
            stacks: Cell::new(1),
            duration: Cell::new(None),
            context: RefCell::new(SpecContext::default()),
            known: Rc::new(SpecKnown::default()),
        })
    }

    pub fn components(&self) -> Vec<ObjRef> {
        fd(&self.defn, n!("GEComponents")).items().into_iter().filter_map(|c| c.as_obj().cloned()).collect()
    }

    /// A copy of the spec with its own lists and maps.
    pub fn a_copy(&self) -> Rc<SpecN> {
        Rc::new(SpecN {
            cls: self.cls,
            defn: self.defn.clone(),
            level: Cell::new(self.level.get()),
            source: self.source.clone(),
            ability: self.ability.clone(),
            set_by_caller: RefCell::new(self.set_by_caller.borrow().clone()),
            dynamic_tags: RefCell::new(self.dynamic_tags.borrow().clone()),
            dynamic_granted: RefCell::new(self.dynamic_granted.borrow().clone()),
            stacks: Cell::new(self.stacks.get()),
            duration: Cell::new(self.duration.get()),
            context: RefCell::new(self.context.borrow().clone()),
            known: self.known.clone(),
        })
    }

    /// The tags among its captured source tags that are the spec's own: the effect's asset tags, and what its ability adds, the
    /// ability's own tags and those of its spec's source object. (Asked as they stand, like the source's own tags, EvalTags.)
    pub fn source_spec_tags(&self) -> Vec<Name> {
        let mut tags = asset_tags(&self.defn);
        let Some(a) = self.ability.as_ref().and_then(ability_of) else { return tags };
        tags.extend(a.spec.stat.tags.iter().copied());
        if let Some(s) = a.spec.source.as_ref().and_then(asc_of) {
            tags.extend(s.tags.all());
        }
        tags
    }

    /// The source object of its context: its ability's spec's, else (made with no ability) its source's actor
    /// (natives_gas.rs EffectContextGetSourceObject).
    pub fn source_object(&self) -> Option<ObjRef> {
        match &self.ability {
            Some(ab) => ability_of(ab).and_then(|x| x.spec.source.clone()),
            None => self.source.as_ref().map(|s| s.owner()),
        }
    }

    /// The effect causer of its context: the projectile it came from, else its source's actor.
    pub fn causer(&self) -> Option<ObjRef> {
        self.context.borrow().causer.clone().or_else(|| self.source.as_ref().map(|s| s.owner()))
    }

    pub fn sbc(&self, key: Name, default: f64) -> f64 {
        match self.set_by_caller.borrow().get(&key).copied() {
            Some(v) => v,
            None => {
                SBC_MISSES.with(|m| m.set(m.get() + 1));
                default
            }
        }
    }
}

thread_local! {
    /// SetByCaller lookups that found no value in the spec's map
    pub static SBC_MISSES: Cell<u64> = const { Cell::new(0) };
}

pub fn spec_of(v: &Value) -> Option<Rc<SpecN>> {
    v.as_ext().and_then(ext_as::<SpecN>)
}

/// An active effect's spec (FActiveGameplayEffect::Spec). A stacking application assigns the new spec over it whole, the
/// granted ability specs kept and the stack count set after: stack_onto. It reads as the spec it holds now (Deref to
/// Rc<SpecN>: `eff.spec.cls`, `&eff.spec`, `eff.spec.clone()` work as on an Rc<SpecN>). Every spec it held is kept for the
/// effect's life, so a borrow taken before an assignment stays valid (it reads the spec of its time); no spec object is
/// written by the assignment (the first applier's own spec keeps its fields).
pub struct EffSpec(RefCell<Vec<Rc<Rc<SpecN>>>>);

impl EffSpec {
    pub fn new(spec: Rc<SpecN>) -> EffSpec {
        EffSpec(RefCell::new(vec![Rc::new(spec)]))
    }

    /// The spec the active effect holds from now on.
    pub fn assign(&self, spec: Rc<SpecN>) {
        self.0.borrow_mut().push(Rc::new(spec));
    }
}

impl std::ops::Deref for EffSpec {
    type Target = Rc<SpecN>;
    fn deref(&self) -> &Rc<SpecN> {
        let p: *const Rc<SpecN> = &**self.0.borrow().last().expect("an active effect holds a spec");
        // SAFETY: p points into the allocation of an Rc<Rc<SpecN>> that the list holds until self is dropped (entries
        // are only pushed: never removed, replaced or written), and the inner Rc<SpecN> is never written after it is
        // made; the returned borrow cannot outlive self.
        unsafe { &*p }
    }
}

/// Why an effect is out of force: each active effect keeps a set of reasons. This one, GameplayEffect.Inhibit.Default,
/// is that of the verdict at the add, the ongoing tag requirements, damage riders and run-time modifier effects. They
/// share ONE reason: the last writer wins among them.
pub const INHIBIT_DEFAULT: u8 = 1;
/// GameplayEffect.Inhibit.Phase: TFTRestrictToPhaseGameplayEffectComponent
pub const INHIBIT_PHASE: u8 = 2;
/// GameplayEffect.Inhibit.Level: TFTLevelRestrictEffectComponent
pub const INHIBIT_LEVEL: u8 = 4;
/// GameplayEffect.Inhibit.Combat: TFTRestrictOnCombatStateEffectComponent
pub const INHIBIT_COMBAT: u8 = 8;

/// Where an effect's removal list holds its level restriction's callback, bound when the effect becomes the best of its
/// kind: bound during its own add it stands at its component's place; bound later, as the last entry of that time
/// (Eff::removal_binds).
#[derive(Clone, Copy, PartialEq)]
pub enum Watched {
    No,
    AtItsComponent,
    Later,
}

/// Hears an effect's stack count set: the new count, the old one.
pub type StackListener = Rc<dyn Fn(&World, &Rc<Eff>, i64, i64)>;

/// An active effect on a unit.
pub struct Eff {
    pub handle: i64,
    pub spec: EffSpec,
    pub target: Rc<AscN>,
    pub start: Cell<f64>,
    pub duration: Cell<f64>,
    pub period: Cell<f64>,
    pub stacks: Cell<i64>,
    pub timers: RefCell<Vec<Rc<Timer>>>,
    /// its modifiers as they stand on the target (attribute, code, magnitude times the stacks), one for each of the
    /// definition's, while it is in force (the code is -1 for one that could not be worked out)
    pub mods: RefCell<Vec<(Name, i64, f64)>>,
    /// each modifier's magnitude as last worked out, without the stacks: at the application, a change of level or spec, a moved
    /// capture, an event a calculation waits for. Coming into force reads these, it works none out
    sizes: RefCell<Vec<Option<f64>>>,
    pub tags: RefCell<Vec<Name>>,
    pub granted: RefCell<Vec<Rc<AbilitySpec>>>,
    pub inhibited: Cell<bool>,
    pub removed: Cell<bool>,
    pub shield: Cell<f64>,
    /// the run-time effects its TFTModifierEffectComponents made (component, run-time effect): modifier_component
    pub children: RefCell<Vec<(ObjRef, Rc<Eff>)>>,
    /// the parent of such a run-time effect
    pub parent: RefCell<Option<std::rc::Weak<Eff>>>,
    /// why it is out of force (INHIBIT_*): it is exactly while one of them holds it (inhibit)
    pub reasons: Cell<u8>,
    /// how many of its definition's components have been told it was added: they alone hear a change of its force
    pub bound: Cell<usize>,
    /// its add is through (apply_spec)
    pub settled: Cell<bool>,
    /// its period's timer
    pub ptimer: RefCell<Option<Rc<Timer>>>,
    /// its TFTTraitEffectComponent's (trait, contribution) as the trait subsystem keeps it by the effect's handle (items.rs
    /// trait_effect_component)
    pub trait_contribution: RefCell<Option<(ObjRef, i64)>>,
    /// its kind is judged again when it goes: it became the one in force (level_restrict binds that on its removal, once)
    pub watched: Cell<Watched>,
    /// the time its period timer had left as its removal began (level_restrict hands it to the next in force)
    pub handed: Cell<f64>,
    /// the tags of the shield it carries (shield_component)
    pub shield_tags: RefCell<Option<Vec<Name>>>,
    /// the listeners its phase component bound to the round's delegates (World::listen_phase), unbound at its removal
    pub phase_binds: RefCell<Vec<(Vec<i64>, Rc<dyn Fn(&World, i64, i64)>)>>,
    /// the timelines its TFTChronoEffectComponent plays on it while active (chrono_component_*)
    pub chronos: RefCell<Vec<Rc<crate::chrono::Player>>>,
    /// the grid slot modifiers its TFTGridSlotModifierEffectComponent added while active (army, modifier id)
    pub slot_modifiers: RefCell<Vec<(ObjRef, i64)>>,
    /// the listeners of its removal, in the order they bound (AbilityTask_WaitGameplayEffectRemoved binds here):
    /// remove_effect tells them, last bound first, with "removed before its time" (bPrematureRemoval: not the duration's end)
    pub removal_binds: RefCell<Vec<Rc<dyn Fn(&World, bool)>>>,
    /// who hears its stack count set, in bind order (stacks_told)
    pub stack_binds: RefCell<Vec<StackListener>>,
    level_by_tag: RefCell<Option<LevelByTag>>,
    /// what its tag requirements bound, and to which tags (bind_requirements)
    pub tag_bind: RefCell<Option<(T::TagEvent, Vec<Name>)>>,
    /// what its captures follow (register_captures)
    pub links: RefCell<Vec<Link>>,
}
crate::ext_obj!(Eff, "active effect");

impl Eff {
    pub fn new(handle: i64, spec: Rc<SpecN>, target: Rc<AscN>) -> Rc<Eff> {
        let stacks = spec.stacks.get();
        Rc::new(Eff {
            handle,
            spec: EffSpec::new(spec),
            target,
            start: Cell::new(0.0),
            duration: Cell::new(-1.0),
            period: Cell::new(0.0),
            stacks: Cell::new(stacks),
            timers: RefCell::new(Vec::new()),
            mods: RefCell::new(Vec::new()),
            sizes: RefCell::new(Vec::new()),
            tags: RefCell::new(Vec::new()),
            granted: RefCell::new(Vec::new()),
            inhibited: Cell::new(false),
            removed: Cell::new(false),
            shield: Cell::new(0.0),
            children: RefCell::new(Vec::new()),
            parent: RefCell::new(None),
            reasons: Cell::new(0),
            bound: Cell::new(0),
            settled: Cell::new(false),
            ptimer: RefCell::new(None),
            watched: Cell::new(Watched::No),
            handed: Cell::new(-1.0),
            shield_tags: RefCell::new(None),
            phase_binds: RefCell::new(Vec::new()),
            chronos: RefCell::new(Vec::new()),
            slot_modifiers: RefCell::new(Vec::new()),
            removal_binds: RefCell::new(Vec::new()),
            stack_binds: RefCell::new(Vec::new()),
            level_by_tag: RefCell::new(None),
            tag_bind: RefCell::new(None),
            links: RefCell::new(Vec::new()),
            trait_contribution: RefCell::new(None),
        })
    }

    fn ptimer(&self) -> Option<Rc<Timer>> {
        self.ptimer.borrow().clone()
    }

    /// Another of its kind on the target is in force (level_restrict).
    pub fn restricted(&self) -> bool {
        self.reasons.get() & INHIBIT_LEVEL != 0
    }
}

// ====================================================================================================================
/// What the ability system tells those who listen for heals and shields (AscN::heard).
pub enum Heard<'a> {
    /// stage, amount, what did not fit, the giver, the heal's tags
    Heal(Name, f64, f64, Option<&'a Rc<AscN>>, &'a [Name]),
    /// stage, amount, the giver, the shield's tags
    Shield(Name, f64, Option<&'a Rc<AscN>>, &'a [Name]),
    /// how a shield went, and its tags
    ShieldOff(ShieldEnd, &'a [Name]),
    /// an effect applied to the system, its active handle (-1: instant): OnGameplayEffectAppliedToSelf (ride.rs)
    Applied(&'a Rc<SpecN>, i64),
    /// an effect an immunity of the system refused, and the immunity: OnImmunityBlockGameplayEffect
    Blocked(&'a Rc<SpecN>, &'a Rc<Eff>),
    /// an effect this system applied to a target (itself too), the target, its active handle (-1: instant):
    /// OnGameplayEffectAppliedToTarget, told on the instigator after the target's own Applied (ride.rs WaitEffectApplied,
    /// _Target)
    AppliedTo(&'a Rc<SpecN>, &'a Rc<AscN>, i64),
}

/// The three lists of the damage attributes a shield's end is told on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ShieldEnd {
    /// its effect ran out
    Expired,
    /// its effect is gone, however it went
    Removed,
    /// damage has eaten it up
    Destroyed,
}

pub type EventListener = Rc<dyn Fn(&World, Name, &Value)>;
pub type AttrListener = Rc<dyn Fn(&World, Name, f64, f64)>;
pub type DamageListener = Rc<dyn Fn(&World, &'static str, Name, &StructRef)>;

/// A native multicast delegate's invocation list as Unreal's TMulticastDelegate keeps it: a broadcast calls the bound
/// entries from the LAST to the first and compacts after it when it met an unbound one; a removal unbinds and compacts at
/// once unless a broadcast runs; an addition first compacts with the threshold check, then appends; the compaction takes
/// unbound entries out by swapping the last one in and sets the threshold to max(2, 2 x what is left).
pub struct Multicast<F: Clone> {
    pub items: RefCell<Vec<Option<F>>>,
    lock: Cell<i64>,
    threshold: Cell<i64>,
}

impl<F: Clone> Default for Multicast<F> {
    fn default() -> Self {
        Multicast { items: RefCell::new(Vec::new()), lock: Cell::new(0), threshold: Cell::new(2) }
    }
}

impl<F: Clone> Multicast<F> {
    pub fn add(&self, f: F) {
        self.compact(true);
        self.items.borrow_mut().push(Some(f));
    }
    pub fn remove_by(&self, same: impl Fn(&F) -> bool) {
        let found = {
            let mut it = self.items.borrow_mut();
            match it.iter().position(|x| x.as_ref().map_or(false, |g| same(g))) {
                Some(p) => {
                    it[p] = None;
                    true
                }
                None => false,
            }
        };
        if found {
            self.compact(false);
        }
    }
    pub fn compact(&self, check: bool) {
        if self.lock.get() > 0 {
            return;
        }
        if check {
            let t = self.threshold.get() - 1;
            self.threshold.set(t);
            if t > self.items.borrow().len() as i64 {
                return;
            }
        }
        let mut it = self.items.borrow_mut();
        let mut i = 0;
        while i < it.len() {
            if it[i].is_none() {
                let last = it.pop().unwrap();
                if i < it.len() {
                    it[i] = last;
                }
            } else {
                i += 1;
            }
        }
        self.threshold.set(std::cmp::max(2, 2 * it.len() as i64));
    }
    /// Broadcast: each bound entry from the last to the first, `call` with it.
    pub fn broadcast(&self, call: impl Fn(&F)) {
        self.lock.set(self.lock.get() + 1);
        let mut unbound = false;
        let mut i = self.items.borrow().len() as i64 - 1;
        while i >= 0 {
            let f = self.items.borrow()[i as usize].clone();
            match f {
                None => unbound = true,
                Some(f) => call(&f),
            }
            i -= 1;
        }
        self.lock.set(self.lock.get() - 1);
        if unbound {
            self.compact(false);
        }
    }
    pub fn clear(&self) -> Vec<Option<F>> {
        std::mem::take(&mut *self.items.borrow_mut())
    }
    /// A copy of the delegate (its invocation list as it stands): what HandleGameplayEvent broadcasts.
    pub fn copied(&self) -> Multicast<F> {
        Multicast { items: RefCell::new(self.items.borrow().clone()), lock: Cell::new(0), threshold: Cell::new(self.threshold.get()) }
    }
    pub fn any_bound(&self) -> bool {
        self.items.borrow().iter().any(|x| x.is_some())
    }
}

/// The gameplay-event listeners of an ability system as Unreal's UAbilitySystemComponent keeps them:
/// GenericGameplayEventCallbacks (one multicast per exact tag) and GameplayEventTagContainerDelegates ((filter, multicast)
/// pairs in order of their first binding, a pair dropped once nothing is bound). TFTAbilityTask_WaitGameplayEvents binds
/// each of its tags as an exact tag; with no ability system or no tags it ends at once.
#[derive(Default)]
pub struct EventLists {
    pub exact: RefCell<crate::fx::HashMap<Name, Rc<Multicast<EventListener>>>>,
    pub containers: RefCell<Vec<(Name, Rc<Multicast<EventListener>>)>>,
}

impl EventLists {
    pub fn add(&self, tag: Name, exact: bool, f: EventListener) {
        if exact {
            let m = self.exact.borrow_mut().entry(tag).or_insert_with(|| Rc::new(Multicast::default())).clone();
            m.add(f);
            return;
        }
        let found = self.containers.borrow().iter().find(|p| p.0 == tag).map(|p| p.1.clone());
        let m = match found {
            Some(m) => m,
            None => {
                let m = Rc::new(Multicast::default());
                self.containers.borrow_mut().push((tag, m.clone()));
                m
            }
        };
        m.add(f);
    }
    pub fn remove(&self, tag: Name, exact: bool, f: &EventListener) {
        if exact {
            let m = self.exact.borrow_mut().entry(tag).or_insert_with(|| Rc::new(Multicast::default())).clone();
            m.remove_by(|g| Rc::ptr_eq(g, f));
            return;
        }
        let at = self.containers.borrow().iter().position(|p| p.0 == tag);
        if let Some(i) = at {
            let m = self.containers.borrow()[i].1.clone();
            m.remove_by(|g| Rc::ptr_eq(g, f));
            if !m.any_bound() {
                self.containers.borrow_mut().remove(i);
            }
        }
    }
    pub fn tell(&self, w: &World, tag: Name, payload: &Value) {
        let m = self.exact.borrow().get(&tag).map(|m| m.copied());
        if let Some(m) = m {
            m.broadcast(|f| f(w, tag, payload));
        }
        let pairs: Vec<(Name, Multicast<EventListener>)> = self.containers.borrow().iter().map(|p| (p.0, p.1.copied())).collect();
        for (want, m) in pairs {
            if T::matches(tag, want) {
                m.broadcast(|f| f(w, tag, payload));
            }
        }
    }
    pub fn clear(&self) {
        self.exact.borrow_mut().clear();
        self.containers.borrow_mut().clear();
    }
}

/// The damage event lists of one unit, the dealt side's and the taken side's: one multicast per stage and side.
/// WaitForDealDamage and WaitForTakeDamage bind all five stages of their side, WaitForTakedown the dealt PreCalculation
/// alone. So the five lists of a side do not stay alike: a takedown's wait that goes reorders the first one only (the last
/// entry fills its place), and each has a broadcast lock and a threshold of its own.
#[derive(Default)]
pub struct DamageLists {
    pub deal: StageLists,
    pub take: StageLists,
}

/// The listeners of a damage's five stages, PreCalculation, PreMitigation, PreApply, PostShield and PostApply: each a multicast of
/// its own. (Dodged is told to nobody.)
#[derive(Default)]
pub struct StageLists([Multicast<DamageListener>; 5]);

impl StageLists {
    fn at(&self, stage: Name) -> Option<&Multicast<DamageListener>> {
        let stages = [n!("PreCalculation"), n!("PreMitigation"), n!("PreApply"), n!("PostShield"), n!("PostApply")];
        stages.iter().position(|s| stage == *s).map(|i| &self.0[i])
    }
    /// One listener on all five.
    pub fn add(&self, f: DamageListener) {
        for l in &self.0 {
            l.add(f.clone());
        }
    }
    /// One listener on one stage's alone.
    pub fn add_at(&self, stage: Name, f: DamageListener) {
        if let Some(l) = self.at(stage) {
            l.add(f);
        }
    }
    /// It goes from every list that has it.
    pub fn remove_by(&self, same: impl Fn(&DamageListener) -> bool) {
        for l in &self.0 {
            l.remove_by(&same);
        }
    }
    pub fn broadcast(&self, stage: Name, call: impl Fn(&DamageListener)) {
        if let Some(l) = self.at(stage) {
            l.broadcast(call);
        }
    }
    /// The listeners `when` names stand by it, the earliest first, in the places they hold among themselves; the others stay.
    pub fn in_order(&self, when: &dyn Fn(&DamageListener) -> Option<f64>) {
        for l in &self.0 {
            let mut items = l.items.borrow_mut();
            let mut named: Vec<(usize, f64, DamageListener)> = items.iter().enumerate().filter_map(|(i, f)| f.as_ref().and_then(|f| Some((i, when(f)?, f.clone())))).collect();
            let places: Vec<usize> = named.iter().map(|x| x.0).collect();
            named.sort_by(|a, b| a.1.total_cmp(&b.1));
            for (i, x) in places.into_iter().zip(named) {
                items[i] = Some(x.2);
            }
        }
    }
    /// All five emptied, for put_back.
    pub fn clear(&self) -> [Vec<Option<DamageListener>>; 5] {
        std::array::from_fn(|i| self.0[i].clear())
    }
    pub fn put_back(&self, items: [Vec<Option<DamageListener>>; 5]) {
        for (l, items) in self.0.iter().zip(items) {
            for f in items.into_iter().flatten() {
                l.add(f);
            }
        }
    }
    /// How many listen to a stage.
    pub fn bound(&self, stage: Name) -> usize {
        self.at(stage).map_or(0, |l| l.items.borrow().iter().flatten().count())
    }
    pub fn any_bound(&self) -> bool {
        self.0.iter().any(|l| l.any_bound())
    }
}

impl DamageLists {
    pub fn side(&self, side: &str) -> &StageLists {
        if side == "take" {
            &self.take
        } else {
            &self.deal
        }
    }
}
pub type HeardListener = Rc<dyn Fn(&World, &Heard)>;
pub type ActivateListener = Rc<dyn Fn(&World, &ObjRef, bool)>;

pub struct AscN {
    pub me: Weak<Obj>,
    pub owner: Weak<Obj>,
    /// name: [base, current]
    pub attrs: RefCell<IndexMap<Name, [f64; 2]>>,
    /// the attribute sets it was made with (units.rs make_set, natives_board.rs new_army): holds_set
    sets: RefCell<Vec<Name>>,
    pub mods: RefCell<IndexMap<Name, Vec<(Option<Rc<Eff>>, i64, f64)>>>,
    pub tags: TagCounts,
    /// ability tags that may not start now
    pub blocked: TagCounts,
    /// the active effects in the order of the effect array, those pending removal left out
    pub effects: RefCell<IndexMap<i64, Rc<Eff>>>,
    /// the container's scope lock (scope_lock)
    scope: Cell<u32>,
    /// the places in the array of the effects removed under it, ascending (settle_places)
    holes: RefCell<Vec<usize>>,
    /// how many effects the array has room for (effect_array.rs), and how many of the last in `effects` wait outside it, full
    /// as it was, for the outermost lock to go (take_place)
    pub room: Cell<usize>,
    waiting: Cell<usize>,
    /// how many effects more than this one the array held as the fight began, when given from outside (array_rooms); they fill
    /// room
    unseen: Cell<isize>,
    pub specs: RefCell<Vec<Rc<AbilitySpec>>>,
    /// the abilities each event tag triggers, in the order they were given: a list of its own, a removal keeps its order
    trig_index: RefCell<HashMap<Name, Rc<Vec<Rc<AbilitySpec>>>>>,
    pub event_listeners: EventLists,
    pub attr_listeners: RefCell<HashMap<Name, Vec<AttrListener>>>,
    /// told of a change of any attribute (target effects' refresh kind 1: natives_tft ProjectileN::refresh)
    pub any_attr_listeners: RefCell<Vec<AttrListener>>,
    /// the effects, on anyone, whose captures without a snapshot follow an attribute of this system, by the attribute, in
    /// the order they registered (register_captures, tell_dependents)
    pub dependents: RefCell<HashMap<Name, Vec<Rc<Eff>>>>,
    /// the attributes an effect has captured: they have an aggregator, as those with a modifier have (has_aggregator)
    captured: RefCell<crate::fx::HashSet<Name>>,
    pub damage_listeners: DamageLists,
    /// listeners by kind: "heal", "shield" (incoming), "shield off"
    pub heard: RefCell<HashMap<&'static str, Vec<HeardListener>>>,
    pub activate_listeners: RefCell<Vec<ActivateListener>>,
    pub banked: Cell<f64>,
    pub resource: Cell<Name>,
    /// the specs an owned tag triggers (OwnedTagAdded 1, OwnedTagPresent 2), by tag (watch_tag)
    tag_triggered: RefCell<Option<HashMap<Name, Vec<(Rc<AbilitySpec>, i64)>>>>,
    /// the ability list's scope lock (lock_abilities), and the abilities given and taken meanwhile
    list_lock: Cell<i32>,
    late_gives: RefCell<Vec<LateGive>>,
    late_takes: RefCell<Vec<Rc<AbilitySpec>>>,
    /// the tasks that tick (natives_gas::add_task_ticker), one that ends giving its place to the last (task_end)
    pub ticking: RefCell<Vec<Rc<dyn Task>>>,
    /// the frame its tick was last handed out in (World::tick, World::tick_switch_on)
    pub handed: Cell<i64>,
}
crate::ext_obj!(AscN, "ability system");

/// The active effects' container is locked while this stands (FScopedActiveGameplayEffectLock): an effect removed
/// meanwhile is gone for every reader at once, but its place in the array stays open until the outermost lock goes. Who
/// holds it: a whole application on its target, a periodic execution, a check of a duration, a change of an effect's force,
/// a dependency or level update and a removal itself.
pub struct ScopeLock(Rc<AscN>);

/// The open place `p` of the array goes by RemoveAtSwap: the array's last entry, an effect or another open place, moves in. The
/// last `waiting` effects of the map are not in the array.
fn close_place(map: &mut IndexMap<i64, Rc<Eff>>, holes: &mut Vec<usize>, p: usize, waiting: usize) {
    let live = map.len() - waiting;
    if holes.last() == Some(&(live + holes.len() - 1)) {
        holes.pop(); // (the last entry is open itself: `p`, or one that now stands open at `p`)
        return;
    }
    let Ok(k) = holes.binary_search(&p) else { return };
    holes.remove(k);
    map.move_index(live - 1, p - k);
}

impl Drop for ScopeLock {
    fn drop(&mut self) {
        let left = self.0.scope.get() - 1;
        self.0.scope.set(left);
        if left == 0 && (self.0.waiting.get() > 0 || !self.0.holes.borrow().is_empty()) {
            self.0.settle_places(None);
        }
    }
}

impl AscN {
    #[must_use]
    pub fn scope_lock(self: &Rc<Self>) -> ScopeLock {
        self.scope.set(self.scope.get() + 1);
        ScopeLock(self.clone())
    }

    /// The array's length: the effects that stand in it and the places left open.
    fn array_len(&self) -> usize {
        self.filled(self.effects.borrow().len() - self.waiting.get() + self.holes.borrow().len())
    }

    /// The length that so many effects and open places here stand for.
    fn filled(&self, here: usize) -> usize {
        here.saturating_add_signed(self.unseen.get())
    }

    /// A new effect takes the array's next place while there is room, else it waits. Either way every lookup finds it at once,
    /// behind all others.
    pub(crate) fn take_place(&self, eff: &Rc<Eff>) {
        if self.waiting.get() > 0 || self.array_len() >= self.room.get() {
            self.waiting.set(self.waiting.get() + 1);
        }
        self.effects.borrow_mut().insert(eff.handle, eff.clone());
    }

    /// An effect leaves the list, its place in the array kept open: that place; none for one that waited for a place.
    fn open_place(&self, handle: i64) -> Option<usize> {
        let mut map = self.effects.borrow_mut();
        // FC_PLACES (stderr, a diagnostic): each effect that leaves, its place, and the array's length and room
        if crate::env_once!("FC_PLACES").is_some() {
            let (i, _, e) = map.get_full(&handle)?;
            eprintln!("PLACE {:?} {} at {i} of {} with {} open, {} waiting, room {}", self.owner_key().as_str(), e.spec.cls.as_str(), map.len(), self.holes.borrow().len(), self.waiting.get(), self.room.get());
        }
        let (mut at, _, _) = map.shift_remove_full(&handle)?;
        if at + self.waiting.get() > map.len() {
            self.waiting.set(self.waiting.get() - 1);
            return None;
        }
        let mut holes = self.holes.borrow_mut();
        let mut k = 0;
        while k < holes.len() && holes[k] <= at {
            at += 1;
            k += 1;
        }
        holes.insert(k, at);
        Some(at)
    }

    /// The open places are closed: `first` (the removal that held no lock before it, right after its listeners), then those
    /// that wait come in, then the others go from the last index to the first, each by a swap: the last effect moves in.
    fn settle_places(&self, first: Option<usize>) {
        let mut map = self.effects.borrow_mut();
        let mut holes = self.holes.borrow_mut();
        if let Some(p) = first {
            close_place(&mut map, &mut holes, p, self.waiting.get());
            let num = self.filled(map.len() - self.waiting.get() + holes.len());
            self.room.set(crate::effect_array::shrunk(num, self.room.get()));
        }
        if self.waiting.take() > 0 {
            while self.room.get() < self.filled(map.len() + holes.len()) {
                self.room.set(crate::effect_array::grown(self.room.get()));
            }
        }
        while let Some(p) = holes.last().copied() {
            close_place(&mut map, &mut holes, p, 0);
        }
    }

    pub fn new(asc_obj: &ObjRef, owner: &ObjRef) -> Rc<AscN> {
        let a = Rc::new(AscN {
            me: Rc::downgrade(asc_obj),
            owner: Rc::downgrade(owner),
            attrs: RefCell::new(IndexMap::default()),
            sets: RefCell::new(Vec::new()),
            mods: RefCell::new(IndexMap::default()),
            tags: TagCounts::default(),
            blocked: TagCounts::default(),
            effects: RefCell::new(IndexMap::default()),
            scope: Cell::new(0),
            holes: RefCell::new(Vec::new()),
            room: Cell::new(0),
            waiting: Cell::new(0),
            unseen: Cell::new(0),
            specs: RefCell::new(Vec::new()),
            trig_index: RefCell::new(HashMap::default()),
            event_listeners: EventLists::default(),
            attr_listeners: RefCell::new(HashMap::default()),
            any_attr_listeners: RefCell::new(Vec::new()),
            dependents: RefCell::new(HashMap::default()),
            captured: RefCell::new(Default::default()),
            damage_listeners: DamageLists::default(),
            heard: RefCell::new(HashMap::default()),
            activate_listeners: RefCell::new(Vec::new()),
            banked: Cell::new(0.0),
            resource: Cell::new(n!("Mana.ResourceType.Mana")),
            tag_triggered: RefCell::new(None),
            list_lock: Cell::new(0),
            late_gives: RefCell::new(Vec::new()),
            late_takes: RefCell::new(Vec::new()),
            ticking: RefCell::new(Vec::new()),
            handed: Cell::new(-1),
        });
        // the mana banked during a spell is paid out when Mana.Locked leaves the unit: this listener binds as the spell set
        // starts, before any effect does, and pays when the tag's count is 0
        let weak = Rc::downgrade(&a);
        let unlocked: T::TagEvent = Rc::new(move |w: &World, _t: Name, count: i64| {
            if let Some(a) = weak.upgrade().filter(|a| count == 0 && a.banked.get() > 0.0) {
                grant_banked_mana(w, &a);
            }
        });
        a.tags.listen(n!("Mana.Locked"), T::TagKind::NewOrRemoved, &unlocked);
        a
    }

    pub fn obj(&self) -> ObjRef {
        self.me.upgrade().expect("the system's object")
    }

    /// An ability with an owned-tag trigger is given: the tag's first such ability binds a listener to the tag's own
    /// new-or-removed list.
    fn watch_tag(self: &Rc<Self>, tag: Name, spec: &Rc<AbilitySpec>, source: i64) {
        let first = {
            let mut m = self.tag_triggered.borrow_mut();
            let l = m.get_or_insert_with(HashMap::default);
            let first = !l.contains_key(&tag);
            l.entry(tag).or_default().push((spec.clone(), source));
            first
        };
        if first {
            let weak = Rc::downgrade(self);
            let f: T::TagEvent = Rc::new(move |w: &World, t: Name, count: i64| {
                if let Some(a) = weak.upgrade() {
                    a.owned_tag_changed(w, t, count);
                }
            });
            self.tags.listen(tag, T::TagKind::NewOrRemoved, &f);
        }
    }

    /// A watched tag came or went: the abilities it triggers start or end.
    fn owned_tag_changed(self: &Rc<Self>, w: &World, tag: Name, count: i64) {
        let entries: Vec<(Rc<AbilitySpec>, i64)> = self.tag_triggered.borrow().as_ref().and_then(|m| m.get(&tag)).cloned().unwrap_or_default();
        self.lock_abilities();
        for (spec, source) in entries {
            if !self.has_spec(&spec) {
                continue;
            }
            if count > 0 {
                let owner = Value::Obj(self.owner());
                let payload = crate::py::st(&[("EventTag", T::tag_struct(tag)), ("EventMagnitude", Value::Float(count as f64)), ("Instigator", owner.clone()), ("Target", owner)]);
                self.try_activate(w, &spec, Some(payload));
            } else if source == 2 {
                let insts: Vec<ObjRef> = spec.instances.borrow().clone();
                for inst in insts {
                    if ability_of(&inst).map_or(false, |a| a.active.get()) {
                        self.end_ability(w, &inst, true);
                    }
                }
            }
        }
        self.unlock_abilities(w);
    }

    pub fn owner(&self) -> ObjRef {
        self.owner.upgrade().expect("the system's owner")
    }

    pub fn owner_key(&self) -> Name {
        self.owner().ext_ref().and_then(|e| e.actor().map(|a| a.key)).unwrap_or_else(|| self.owner().name)
    }

    pub fn owner_team(&self) -> i64 {
        self.owner().ext_ref().and_then(|e| e.actor().map(|a| a.team.get())).unwrap_or(0)
    }

    /// Every effect is looked at again: one that watches tags for its requirements, any other for the reasons that hold it (a
    /// fight's setup, whose phase is set quietly: phase_quiet).
    pub fn tags_changed(self: &Rc<Self>, w: &World) {
        let _prof = crate::prof::enter(crate::n!("asc: tags_changed"));
        let effs: Vec<Rc<Eff>> = self.effects.borrow().values().cloned().collect();
        for eff in effs {
            if watches_tags(&eff) {
                on_tag_changed(w, &eff);
            } else {
                set_inhibited(w, &eff, eff.reasons.get() != 0);
            }
        }
    }

    // ---------------------------------------------------------------- attributes
    /// The actor's data gives it this attribute set.
    pub fn add_set(&self, set: Name) {
        let mut sets = self.sets.borrow_mut();
        if !sets.contains(&set) {
            sets.push(set);
        }
    }

    /// Whether an attribute of this set is one of this system's: an attribute is its SET's, whatever its name. The attributes
    /// here are kept by name alone, and HealthMax, Health, HealthMin and Stack stand in two sets and more: an item on the item
    /// bench raises TFTDamageAttributes.HealthMax of its wearer, the army, whose own HealthMax is TFTArmyAttributes', the
    /// player's maximum health. A modifier or a capture of a set the system lacks finds nothing on it. (A system whose sets are
    /// not known, or an attribute that names none: by the name.)
    pub fn holds_set(&self, set: Option<Name>) -> bool {
        let sets = self.sets.borrow();
        set.is_none_or(|x| sets.is_empty() || sets.contains(&x))
    }

    /// The system's own set of this class: a data that lists none gives none.
    pub fn has_set(&self, set: Name) -> bool {
        self.sets.borrow().contains(&set)
    }

    pub fn has_attr(&self, name: Name) -> bool {
        self.attrs.borrow().contains_key(&name)
    }

    pub fn value(&self, name: Name) -> f64 {
        self.value_or(name, 0.0)
    }

    pub fn value_or(&self, name: Name, default: f64) -> f64 {
        self.attrs.borrow().get(&name).map(|a| a[1]).unwrap_or(default)
    }

    pub fn base(&self, name: Name) -> f64 {
        self.base_or(name, 0.0)
    }

    pub fn base_or(&self, name: Name, default: f64) -> f64 {
        self.attrs.borrow().get(&name).map(|a| a[0]).unwrap_or(default)
    }

    pub fn init_attr(&self, name: Name, base: f64, current: Option<f64>) {
        self.attrs.borrow_mut().insert(name, [f32r(base), f32r(current.unwrap_or(base))]);
    }

    /// The limits an attribute's set puts on a new current value.
    pub fn clamp(&self, name: Name, mut v: f64) -> f64 {
        if name == n!("Health") {
            // Health: a value of 1 or less becomes 1 when the owner has Damage.Status.Immortal or Team.WinningTeam; then at most
            // HealthMax, at least HealthMin. The CURRENT value is held in range here, the base keeps the raw value and is put
            // back in range after the change (changed). A killing blow's current value is 0, not below.
            if v <= 1.0 && (self.tags.has(n!("Damage.Status.Immortal")) || self.tags.has(n!("Team.WinningTeam"))) {
                v = 1.0;
            }
            return pmax(pmin(v, self.value_or(n!("HealthMax"), v)), self.value(n!("HealthMin")));
        }
        // the spell set: Mana in [0, ManaMax], SecondaryMana in [0, SecondaryManaMax] (the max's current value; min first,
        // then 0)
        for (v_name, top) in [(n!("Mana"), n!("ManaMax")), (n!("SecondaryMana"), n!("SecondaryManaMax"))] {
            if name == v_name && self.has_attr(top) {
                return pmax(pmin(v, self.value(top)), 0.0);
            }
        }
        // the army set: a fall of Gold to less than MinGoldSpendPrevention (0) is refused whole, the army keeps what it has
        // (Blind Box costs 5 gold: a player who holds 3 keeps them)
        if name == n!("Gold") && v < self.value(name) && v < self.value(n!("MinGoldSpendPrevention")) {
            return self.value(name);
        }
        // the level set: Level at most LevelMax, at least 0
        if name == n!("Level") {
            return pmax(pmin(v, self.value_or(n!("LevelMax"), v)), 0.0);
        }
        if DAMAGE_SET[..7].contains(&name.as_str()) {
            return pmax(v, 0.0);
        }
        if name == n!("AttackSpeed") {
            return pmax(v, f32r(0.01));
        }
        if name == n!("DodgeChance") {
            return pmax(pmin(v, 1.0), 0.0);
        }
        v
    }

    /// A value from its base and the modifiers on it. skip: handles left out.
    pub fn evaluate(&self, name: Name, base: f64, skip: Option<&[i64]>) -> f64 {
        self.evaluate_with(name, base, skip, None, None)
    }

    /// The same, the modifiers of the channels up to and including `last` alone (UE's
    /// FAggregator::EvaluateToChannel, used by an attribute-based magnitude of calculation type 3,
    /// AttributeMagnitudeEvaluatedUpToChannel, with its FinalChannel): the later channels left out, no clamp.
    pub fn evaluate_upto(&self, name: Name, base: f64, last: i64) -> f64 {
        self.evaluate_with(name, base, None, Some(last), None)
    }

    fn evaluate_with(&self, name: Name, base: f64, skip: Option<&[i64]>, last: Option<i64>, tags: Option<EvalTags>) -> f64 {
        let _prof = crate::prof::enter(crate::n!("asc: evaluate"));
        let mods = self.mods.borrow();
        let Some(mods) = mods.get(&name) else { return base };
        if mods.is_empty() {
            return base;
        }
        // the channels, lowest first (mod_code)
        let mut chans: u64 = 0;
        for (_e, code, _m) in mods.iter() {
            chans |= 1u64 << ((code >> 4) & 63);
        }
        let mut v = base;
        while chans != 0 {
            let ch = chans.trailing_zeros() as i64;
            chans &= chans - 1;
            if last.is_some_and(|l| ch > l) {
                break;
            }
            v = Self::evaluate_channel(mods, ch, v, skip, tags);
        }
        f32r(v)
    }

    /// The attribute as a magnitude that captured it reads it: worked out from its base and modifiers, NOT held to the limits
    /// its set puts on the current value (Armor, MagicResist ... at least 0, CritChance at most 1). Where no limit bites the
    /// current value is the same number, and it is taken. With `last`, up to that channel only.
    pub fn captured_value(&self, w: &World, name: Name, last: Option<i64>, tags: EvalTags) -> f64 {
        let raw = f32r(self.evaluate_with(name, self.base(name), None, last, Some(tags)));
        let tagged = self.mods.borrow().get(&name).is_some_and(|l| l.iter().any(|m| m.1 >> 16 != 0));
        // (inside an aggregator batch the aggregator has the new number, the current value the old one)
        let noted = w.agg_batch.get() > 0 && w.agg_noted.borrow().iter().any(|(s, n)| *n == name && std::ptr::eq(Rc::as_ptr(s), self));
        if last.is_some() || tagged || noted || f32r(self.clamp(name, raw)) != raw || (name == n!("CritChance") && raw > 1.0) {
            return raw;
        }
        self.value(name)
    }

    /// One channel: the first qualifying override (op 3) returns at once; else, in single precision, add = sum of op 0,
    /// mul = 1 + sum(m - 1) of op 1, div = 1 + sum(m - 1) of op 2 (|div| <= 1e-8 -> 1), compound = product of op 6, final =
    /// sum of op 7; v = final + compound * ((base + add) * mul / div); then v = max(v, the largest op 5), then min(v, the
    /// smallest op 4).
    fn evaluate_channel(mods: &[(Option<Rc<Eff>>, i64, f64)], ch: i64, base: f64, skip: Option<&[i64]>, tags: Option<EvalTags>) -> f64 {
        let (mut add, mut fin) = (0.0f64, 0.0f64);
        let (mut mul, mut div, mut compound) = (1.0f64, 1.0f64, 1.0f64);
        let mut over: Option<f64> = None;
        let (mut at_least, mut at_most): (Option<f64>, Option<f64>) = (None, None);
        for (eff, code, mag) in mods.iter() {
            if (*code >> 4) & 63 != ch {
                continue;
            }
            if let Some(e) = eff {
                if e.inhibited.get() || skip.map_or(false, |s| s.contains(&e.handle)) || !counts(e, *code, tags) {
                    continue;
                }
            }
            let mag = *mag;
            match *code & 15 {
                0 => add = f32r(add + mag),
                1 => mul = f32r(mul + f32r(mag - 1.0)),
                2 => div = f32r(div + f32r(mag - 1.0)),
                3 => {
                    if over.is_none() {
                        over = Some(mag)
                    }
                }
                4 => at_most = Some(match at_most {
                    None => mag,
                    Some(x) => pmin(x, mag),
                }),
                5 => at_least = Some(match at_least {
                    None => mag,
                    Some(x) => pmax(x, mag),
                }),
                6 => compound = f32r(compound * mag),
                7 => fin = f32r(fin + mag),
                _ => {}
            }
        }
        // the first qualifying override is the channel's value at once: no Minimum or Maximum on it
        if let Some(o) = over {
            return f32r(o);
        }
        if div.abs() <= 1e-8 {
            div = 1.0;
        }
        let mut v = f32r(f32r(f32r(f32r(f32r(base + add) * mul) / div) * compound) + fin);
        if let Some(l) = at_least {
            v = pmax(v, l);
        }
        if let Some(m) = at_most {
            v = pmin(v, m);
        }
        f32r(v)
    }

    /// The attribute has an aggregator: from the first modifier on it or its first capture by an effect, for good.
    fn has_aggregator(&self, name: Name) -> bool {
        self.mods.borrow().contains_key(&name) || self.captured.borrow().contains(&name)
    }

    fn note_captured(&self, name: Name) {
        if !self.captured.borrow().contains(&name) {
            self.captured.borrow_mut().insert(name);
        }
    }

    /// While an aggregator batch is open a changed attribute with an aggregator is only NOTED: it keeps its old current value
    /// and nobody is told until the batch closes. One without is written and told at once.
    fn batched(self: &Rc<Self>, w: &World, name: Name) -> bool {
        if w.agg_batch.get() == 0 || !self.has_aggregator(name) {
            return false;
        }
        let mut noted = w.agg_noted.borrow_mut();
        if !noted.iter().any(|(s, n)| *n == name && Rc::ptr_eq(s, self)) {
            noted.push((self.clone(), name));
        }
        true
    }

    pub fn recompute(self: &Rc<Self>, w: &World, name: Name) {
        let _prof = crate::prof::enter(crate::n!("asc: recompute"));
        if self.batched(w, name) {
            return;
        }
        let Some(a) = self.attrs.borrow().get(&name).copied() else { return };
        let raw = self.evaluate(name, a[0], None);
        let new = f32r(self.clamp(name, raw));
        // An equal value is heard too: only the ManaMax branch of the spell set's handler compares the old value with the new.
        // The setup of a fight (World::replay_setup) is a raw store: its equal writes stay quiet (an equal ManaStarting write
        // out of combat would set Mana again).
        if new != a[1] || !w.replay_setup.get() {
            let old = a[1];
            if let Some(x) = self.attrs.borrow_mut().get_mut(&name) {
                x[1] = new;
            }
            // the event stream's attribute change carries the value asked for, before the limits of its set: a winner's Health
            // 19.23 -> -34.62 while its current value is held at 1, Armor 0 -> -3 while the value stays 0
            let reported = f32r(raw);
            // FC_MODS=KEY:ATTR (stderr, a diagnostic): each change of that attribute on that unit (key substring), with
            // every modifier on it (the effect that holds it, its op and its magnitude) and the base
            if let Some(spec) = crate::env_once!("FC_MODS") {
                if let Some((k, at)) = spec.split_once(':') {
                    if name.as_str() == at && self.owner_key().as_str().contains(k) {
                        let mut mods: Vec<String> = Vec::new();
                        if let Some(l) = self.mods.borrow().get(&name) {
                            for (e, op, m) in l.iter() {
                                let cls = e.as_ref().map_or("?".to_string(), |e| e.spec.cls.as_str().to_string());
                                let inh = e.as_ref().is_some_and(|e| e.inhibited.get());
                                mods.push(format!("{cls}(op {op}, {m}{})", if inh { ", inhibited" } else { "" }));
                            }
                        }
                        eprintln!("MODS t={:.4} {} {} {} -> {} base {} [{}]", w.now.get(), self.owner_key(), at, old, new, a[0], mods.join(", "));
                    }
                }
            }
            crate::events::emit(|| crate::events::Ev::new(w.now.get(), self.owner_key().as_str(), crate::events::ATTR, name.as_str(), old, reported, ""));
            self.changed(w, name, old, new);
        }
    }

    pub fn set_base(self: &Rc<Self>, w: &World, name: Name, v: f64) {
        let _prof = crate::prof::enter(crate::n!("asc: set_base"));
        if !self.has_attr(name) {
            self.attrs.borrow_mut().insert(name, [0.0, 0.0]);
        }
        let has_mods = self.mods.borrow().get(&name).map_or(false, |m| !m.is_empty());
        // (the BASE of the damage set's attributes is stored raw, below 0 too, and only what is worked out from it is held in
        // range, in recompute)
        let b = if !has_mods && !DAMAGE_SET.contains(&name.as_str()) { f32r(self.clamp(name, v)) } else { f32r(v) };
        if let Some(x) = self.attrs.borrow_mut().get_mut(&name) {
            x[0] = b;
        }
        self.recompute(w, name);
    }

    /// What the spell set does after a change; each store writes the base. ManaMax lower: Mana to [0, the new max]; ManaMax
    /// higher while the unit is not Combat.InCombat: Mana to ManaStarting in [0, the new max]; ManaMax below 0: ManaMax to 0.
    /// ManaStarting changed out of combat: Mana to it in [0, ManaMax]. Mana changed with its base or new value above ManaMax:
    /// Mana to ManaMax. SecondaryManaMax changed: SecondaryMana to [0, it]. SecondaryMana raised under ManaSecondary.Locked:
    /// back to the old value; else above SecondaryManaMax (base or new): to SecondaryManaMax.
    fn spell_post_change(self: &Rc<Self>, w: &World, name: Name, old: f64, new: f64) {
        let in_range = |v: f64, hi: f64| pmax(pmin(v, hi), 0.0);
        let base = |n: Name| self.attrs.borrow().get(&n).map_or(0.0, |a| a[0]);
        let (mana, max) = (n!("Mana"), n!("ManaMax"));
        if name == max {
            if new < old {
                self.set_base(w, mana, in_range(self.value(mana), new));
            } else if new > old && !self.tags.has(n!("Combat.InCombat")) {
                self.set_base(w, mana, in_range(self.value(n!("ManaStarting")), new));
            }
            if new < 0.0 {
                self.set_base(w, max, 0.0);
            }
        } else if name == n!("ManaStarting") {
            if !self.tags.has(n!("Combat.InCombat")) && self.has_attr(mana) {
                self.set_base(w, mana, in_range(new, self.value(max)));
            }
        } else if name == mana {
            let top = self.value(max);
            if self.has_attr(max) && (top < base(mana) || top < new) {
                self.set_base(w, mana, top);
            }
        } else if name == n!("SecondaryManaMax") {
            self.set_base(w, n!("SecondaryMana"), in_range(self.value(n!("SecondaryMana")), new));
        } else if name == n!("SecondaryMana") {
            let top = self.value(n!("SecondaryManaMax"));
            if new > old && self.tags.has(n!("ManaSecondary.Locked")) {
                self.set_base(w, name, old);
            } else if self.has_attr(n!("SecondaryManaMax")) && (top < base(name) || top < new) {
                self.set_base(w, name, top);
            }
        }
    }

    /// What the level set does after a change, inside the store: LevelMax lowered below Level: Level's base to it, at least 0;
    /// then, when the value moved by more than 1e-8, the unit's initialisation effects take the level
    /// (units::init_effects_level). A change listener gives it to the champion's data abilities after that
    /// (units::data_abilities_level).
    fn level_post_change(self: &Rc<Self>, w: &World, name: Name, old: f64, new: f64) {
        let level = n!("Level");
        if name == n!("LevelMax") && new < self.value(level) {
            self.set_base(w, level, pmax(new, 0.0));
        }
        let now = self.value(name);
        if (old - now).abs() <= 1e-8 {
            return;
        }
        let owner = self.owner();
        crate::units::init_effects_level(w, &owner);
        // (a unit's own watches on its Level are listeners like the scripts': units::watch_level)
        if name == level && !owner.props().contains_key(&n!("@level watch")) {
            crate::units::data_abilities_level(w, &owner, now as i64);
            // the army's watch on each unit's Level, and on its own
            if crate::natives_board::is_army(&owner) {
                army_calcs(w, &owner, CalcEvent::ArmyLevel);
            } else if let Some(army) = crate::natives_board::army_of(w, &owner).filter(|_| self.has_attr(n!("HealthMax"))) {
                army_waits(w, &army);
                army_calcs(w, &army, CalcEvent::PlaceOrLevel);
            }
        }
    }

    /// An ability's level written: the system's "spec changed" list is told, and an instance that runs and has noted another
    /// level hears K2_OnAbilityLevelChanged(new level) at once (Demon Vision's idol, its ability swap, Heartsteel's bonus
    /// manager, Pentakill).
    pub fn set_ability_level(self: &Rc<Self>, w: &World, spec: &Rc<AbilitySpec>, level: i64) {
        spec.level.set(level);
        let insts: Vec<ObjRef> = spec.instances.borrow().clone();
        for inst in insts.into_iter().rev() {
            let Some(a) = ability_of(&inst) else { continue };
            if !a.active.get() || a.noted_level.get() == level {
                continue;
            }
            a.noted_level.set(level);
            if w.has_script(&inst, "K2_OnAbilityLevelChanged") {
                w.call(&inst, "K2_OnAbilityLevelChanged", vec![Value::Int(level)]);
            }
        }
    }

    fn changed(self: &Rc<Self>, w: &World, name: Name, old: f64, mut new: f64) {
        // CritChance: above 1, ExcessCritChance = the part over 1 and the value stored is 1; at 1 or less,
        // ExcessCritChance = 0 (both write the base). It runs inside the store, so the change listeners hear 1, not the
        // unclamped value. The event stream keeps the unclamped value and then the ExcessCritChance write (CritChance 1 -> 1.15,
        // ExcessCritChance 0 -> 0.15; a drop to 0.85, ExcessCritChance -> 0).
        if name == n!("CritChance") {
            if new > 1.0 {
                self.set_base(w, n!("ExcessCritChance"), new - 1.0);
                if let Some(x) = self.attrs.borrow_mut().get_mut(&name) {
                    x[1] = 1.0;
                }
                new = 1.0;
            } else {
                self.set_base(w, n!("ExcessCritChance"), 0.0);
            }
        }
        // HealthMax lower: Health to min(its value, the new max), at least HealthMin; HealthMax higher (Health above
        // 0): Health + the rise, at most the new max, at least HealthMin; HealthMin raised above Health: Health to it;
        // Health outside [HealthMin, HealthMax] (when HealthMin <= HealthMax): back to the nearer end. Each is a store
        // into Health (health_store), before this change's listeners hear it.
        let health = n!("Health");
        if self.has_attr(health) {
            if name == n!("HealthMax") {
                let (h, lo) = (self.value(health), self.value(n!("HealthMin")));
                if new - old < 0.0 {
                    self.health_store(w, pmax(pmin(new, h), lo));
                } else if h > 0.0 {
                    self.health_store(w, pmax(pmin(f32r(f32r(new - old) + h), new), lo));
                }
                army_health_told(w, self, CalcEvent::ArmyHealthMax);
            } else if name == n!("HealthMin") {
                if self.value(health) < new {
                    self.health_store(w, new);
                }
            } else if name == health {
                // Health's branch compares the BASE value with the range and puts it back: a nested update whose old value is the
                // current one, already in range. Then the Health handler (the death at current Health <= 0 on a unit without
                // Damage.Status.Dead), then the army's combined healths hear it; all of it inside the store. So the death comes
                // before this change's listeners (and, in a range store, before the nested change's listeners).
                let (lo, hi, base) = (self.value(n!("HealthMin")), self.value_or(n!("HealthMax"), new), self.base(health));
                if lo <= hi && (hi < base || base < lo) {
                    self.health_store(w, pmax(pmin(base, hi), lo));
                }
                self.health_handler(w);
                army_health_told(w, self, CalcEvent::ArmyHealth);
                // the attribute is told as it stands after its store: the in-range value above, or what the death's own work left (a
                // revive at the death)
                new = f32r(self.value(health));
            }
        }
        self.spell_post_change(w, name, old, new);
        if name == n!("Level") || name == n!("LevelMax") {
            self.level_post_change(w, name, old, new);
        }
        // A dirty broadcast nests in full while the aggregator's dirty count is below 11 (each level: evaluation and store
        // with its change listeners, then the dependents' magnitude updates); at 11 the value is evaluated and stored with no
        // change listeners and no dependents. Effects reading each other's attributes thus stop after 11 levels. The value is
        // stored before this point (set_base / the update).
        const MAX_DIRTY: u32 = 11;
        thread_local!(static BROADCASTING: RefCell<std::collections::HashMap<(usize, Name), u32>> = RefCell::new(Default::default()));
        let key = (Rc::as_ptr(self) as usize, name);
        let depth = BROADCASTING.with(|b| b.borrow().get(&key).copied().unwrap_or(0));
        if depth >= MAX_DIRTY {
            return;
        }
        BROADCASTING.with(|b| *b.borrow_mut().entry(key).or_insert(0) += 1);
        struct Done((usize, Name));
        impl Drop for Done {
            fn drop(&mut self) {
                BROADCASTING.with(|b| {
                    let mut m = b.borrow_mut();
                    if let Some(c) = m.get_mut(&self.0) {
                        *c -= 1;
                        if *c == 0 {
                            m.remove(&self.0);
                        }
                    }
                });
            }
        }
        let _done = Done(key);
        // the order inside one level: the attribute's change listeners first, then each dependent (the effects whose
        // magnitudes capture the attribute)
        self.change_listeners(w, name, old, new);
        self.tell_dependents(w, name);
    }

    /// The second half of a dirty broadcast: the dependents' list is taken out, each still active effect is told and put back
    /// AFTER its turn. So a broadcast of the same attribute from inside one finds only those already through: a ring of effects
    /// ends there.
    fn tell_dependents(self: &Rc<Self>, w: &World, name: Name) {
        let list = match self.dependents.borrow_mut().get_mut(&name) {
            Some(l) if !l.is_empty() => std::mem::take(l),
            _ => return,
        };
        for eff in list {
            if eff.removed.get() {
                continue;
            }
            // the stock dependency update, then each of the effect's own components: the parent in force or not
            capture_moved(w, &eff, self, name);
            components_attribute_changed(w, &eff);
            if !eff.removed.get() {
                self.dependents.borrow_mut().entry(name).or_default().push(eff);
            }
        }
    }

    /// The Health handler: Health as it is now (the range store may have put it back: Olaf's revive raises HealthMin to 1 before
    /// a lethal hit lands, GE_Olaf19_MinHealth_C) at 0 or below: the death.
    fn health_handler(self: &Rc<Self>, w: &World) {
        if self.value(n!("Health")) <= 0.0 {
            w.subsystem(n!("TFTDamageSubsystem"));
            die(w, &self.owner());
        }
    }

    /// A listener of an attribute goes: the last bound one fills its place.
    pub fn unlisten_attr(&self, name: Name, f: &AttrListener) {
        if let Some(l) = self.attr_listeners.borrow_mut().get_mut(&name) {
            if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, f)) {
                l.swap_remove(p);
            }
        }
    }

    /// An attribute change's listeners (Health's death test ran before them: health_handler), the last bound first.
    fn change_listeners(self: &Rc<Self>, w: &World, name: Name, old: f64, new: f64) {
        let ls: Vec<AttrListener> = self.attr_listeners.borrow().get(&name).cloned().unwrap_or_default();
        for f in ls.into_iter().rev() {
            f(w, name, old, new);
        }
        if !self.any_attr_listeners.borrow().is_empty() {
            let ls: Vec<AttrListener> = self.any_attr_listeners.borrow().clone();
            for f in ls {
                f(w, name, old, new);
            }
        }
    }

    /// A store into Health from the damage set's own handler: it writes the base only, then the update, whose old value is the
    /// current value as it stands: inside Health's own update (the range store) that is the value already put in range; after a
    /// HealthMax or HealthMin change it is Health as it was. The event stream tells the raw request.
    fn health_store(self: &Rc<Self>, w: &World, v: f64) {
        let health = n!("Health");
        let v = f32r(v);
        let before = self.value(health);
        if let Some(x) = self.attrs.borrow_mut().get_mut(&health) {
            x[0] = v;
        }
        if self.batched(w, health) {
            return;
        }
        let raw = self.evaluate(health, v, None);
        let cur = f32r(self.clamp(health, raw));
        if let Some(x) = self.attrs.borrow_mut().get_mut(&health) {
            x[1] = cur;
        }
        crate::events::emit(|| crate::events::Ev::new(w.now.get(), self.owner_key().as_str(), crate::events::ATTR, health.as_str(), before, f32r(raw), ""));
        self.changed(w, health, before, cur);
    }

    /// An effect's magnitudes worked out again, all of them, and, while it is in force, put on its target anew, each of its
    /// attributes: what a change of its level, a SetByCaller or an event a calculation waits for does (a stack count:
    /// stacks_told). An equal size moves the modifier and tells the attribute's listeners all the same: call it at the event,
    /// not to look.
    pub fn world_update_effect(self: &Rc<Self>, w: &World, eff: &Rc<Eff>) {
        let _prof = crate::prof::enter(crate::n!("asc: world_update_effect"));
        let _lock = eff.target.scope_lock();
        work_out(w, eff);
        put_anew(w, eff, &attributes_of(eff));
    }

    // ---------------------------------------------------------------- tags
    pub fn owned_tags(&self) -> Vec<Name> {
        self.tags.all()
    }

    // ---------------------------------------------------------------- events
    /// HandleGameplayEvent: abilities whose trigger is the tag (or a parent of it) start; listeners hear it.
    pub fn send_event(self: &Rc<Self>, w: &World, tag: Name, payload: Option<Value>) -> i64 {
        let _prof = crate::prof::enter(crate::n!("asc: send_event"));
        let payload = payload.unwrap_or_else(|| Value::new_struct(IndexMap::default()));
        let mut started = 0;
        if tag.as_str().starts_with("Combat.Event.LaunchAttack") {
            *w.launches.borrow_mut().entry(self.owner_key()).or_insert(0) += 1;
        }
        // the event's tag, then each parent tag in turn, and at each the abilities a trigger of exactly that tag was given
        // for, all of them before the next parent is looked up. An ability triggered by a tag AND its parent runs once for
        // each: one with the triggers Combat.Event.LaunchAttack and Combat.Event.LaunchAttack.SimulateTriggersOnly runs twice
        // on a simulated attack. Then the listeners of the EXACT tag, then those with a tag filter that is empty or that the
        // tag matches (EventLists::tell).
        let mut levels: Vec<Name> = Vec::new();
        let mut s = tag.as_str().to_string();
        loop {
            levels.push(Name::new(&s));
            match s.rfind('.') {
                Some(i) => s.truncate(i),
                None => break,
            }
        }
        self.lock_abilities();
        for level in &levels {
          // the handles triggered by exactly this tag, as the list stands now (the trigger index, as try_activate_by_tag)
          let runs: Vec<Rc<AbilitySpec>> = self.triggered_by(*level).iter().cloned().collect();
          for spec in runs {
            {
                // the ability gets a copy of the payload with EventTag = the event's own tag, at every parent level
                let mine = match payload.as_struct() {
                    Some(s) => {
                        let mut f = s.borrow().clone();
                        f.insert(n!("EventTag"), T::tag_struct(tag));
                        Value::new_struct(f)
                    }
                    None => payload.clone(),
                };
                if self.try_activate(w, &spec, Some(mine)) {
                    started += 1;
                }
            }
          }
        }
        self.event_listeners.tell(w, tag, &payload);
        self.unlock_abilities(w);
        started
    }

    // ---------------------------------------------------------------- abilities
    /// The ability list's scope lock (FScopedAbilityListLock). While it is held an ability given to this system waits, and so
    /// does one taken from it. The whole of a try to activate holds it (the script's own run too), a gameplay event with all
    /// its listeners, an owned tag's change, a cancel, and the giving and taking themselves. So when Vayne's own spell's start
    /// brings damage on her and her passive grants her the Tumble, she tumbles when the spell's activation is through.
    fn lock_abilities(&self) {
        self.list_lock.set(self.list_lock.get() + 1);
    }

    /// The lock let go: the last one off gives what waits, in its order, one given to run once with its try
    /// (GiveAbilityAndActivateOnce), then takes what waits.
    fn unlock_abilities(self: &Rc<Self>, w: &World) {
        self.list_lock.set(self.list_lock.get() - 1);
        if self.list_lock.get() != 0 || self.late_gives.borrow().is_empty() && self.late_takes.borrow().is_empty() {
            return;
        }
        let (gives, takes) = (std::mem::take(&mut *self.late_gives.borrow_mut()), std::mem::take(&mut *self.late_takes.borrow_mut()));
        for g in gives {
            let once = g.once.then(|| g.spec.clone());
            self.list_ability(w, g);
            if let Some(spec) = once {
                self.run_once(w, &spec);
            }
        }
        for spec in takes {
            self.remove_ability(w, &spec);
        }
    }

    /// GiveAbilityAndActivateOnce: given, tried, and gone when its run ends, or at once when it does not start; under the
    /// list's lock all of it waits.
    pub fn give_once(self: &Rc<Self>, w: &World, cls: Name, level: i64, params: Option<IndexMap<Name, Value>>, source: Option<ObjRef>) -> Option<Rc<AbilitySpec>> {
        let spec = self.give_ability(w, cls, level, params, source)?;
        if let Some(g) = self.late_gives.borrow_mut().iter_mut().find(|g| Rc::ptr_eq(&g.spec, &spec)) {
            g.once = true;
            return Some(spec);
        }
        self.run_once(w, &spec);
        Some(spec)
    }

    fn run_once(self: &Rc<Self>, w: &World, spec: &Rc<AbilitySpec>) {
        spec.remove_after.set(true);
        if !self.try_activate(w, spec, None) && spec.active_count.get() == 0 {
            self.remove_ability(w, spec);
        }
    }

    pub fn give_ability(self: &Rc<Self>, w: &World, cls: Name, level: i64, params: Option<IndexMap<Name, Value>>, source: Option<ObjRef>) -> Option<Rc<AbilitySpec>> {
        self.give_ability_from(w, cls, level, params, source, None)
    }

    pub fn give_ability_from(self: &Rc<Self>, w: &World, cls: Name, level: i64, params: Option<IndexMap<Name, Value>>, source: Option<ObjRef>, granting: Option<Grant>) -> Option<Rc<AbilitySpec>> {
        let _prof = crate::prof::enter(crate::n!("asc: give_ability"));
        if !w.image.classes.contains_key(&cls) {
            // (an ability that was not loaded is counted as missing)
            w.count_missing(&format!("ability class {cls}"));
            return None;
        }
        let mut params = params.unwrap_or_default();
        if !params.is_empty() {
            // a setting is named as its variable with spaces turned into underscores
            let types = w.image.prop_types(cls);
            let mut names: HashMap<String, Name> = HashMap::default();
            for n in types.keys() {
                names.insert(n.as_str().replace(' ', "_"), *n);
            }
            params = params.into_iter().map(|(k, v)| (names.get(k.as_str()).copied().unwrap_or(k), v)).collect();
        }
        let defaults = w.image.class_defaults(cls);
        let stat = AbilityStatic::of(w, cls, &defaults);
        let mut triggers = Vec::new();
        let mut watch: Vec<(Name, i64)> = Vec::new();
        // (an ability given as an object has its own: data_abilities.rs)
        for trig in params.get(&n!("AbilityTriggers")).cloned().unwrap_or_else(|| fd(&defaults, n!("AbilityTriggers"))).items() {
            let src = match trig.get(crate::n!("TriggerSource")) {
                Value::None => 0,
                v => v.i(),
            };
            if src == 0 && T::valid(&trig.get(crate::n!("TriggerTag"))) {
                triggers.push(T::name_of(&trig.get(crate::n!("TriggerTag"))));
            } else if (src == 1 || src == 2) && T::valid(&trig.get(crate::n!("TriggerTag"))) {
                watch.push((T::name_of(&trig.get(crate::n!("TriggerTag"))), src));
            }
        }
        let spec = Rc::new(AbilitySpec {
            cls,
            level: Cell::new(level),
            handle: w.handle(),
            instances: RefCell::new(Vec::new()),
            probe: RefCell::new(None),
            params,
            source,
            triggers: RefCell::new(triggers),
            defaults,
            active_count: Cell::new(0),
            stat,
            remove_after: Cell::new(false),
            config: granting.as_ref().and_then(|g| g.config.clone()),
            removal: granting.as_ref().map_or(0, |g| g.removal),
            set_by_caller: RefCell::new(granting.as_ref().map(|g| g.eff.spec.set_by_caller.borrow().clone()).unwrap_or_default()),
        });
        if let Some(Grant { eff, .. }) = granting {
            // the granted ability is linked to the effect that grants it before it is given, so GetGrantedByEffectContext()
            // inside K2_ActivateAbility finds that effect
            eff.granted.borrow_mut().push(spec.clone());
        }
        let give = LateGive { spec: spec.clone(), watch, once: false };
        if self.list_lock.get() > 0 {
            self.late_gives.borrow_mut().push(give);
        } else {
            self.list_ability(w, give);
        }
        Some(spec)
    }

    /// The giving itself, under the list's lock.
    fn list_ability(self: &Rc<Self>, w: &World, LateGive { spec, watch, .. }: LateGive) {
        self.lock_abilities();
        self.specs.borrow_mut().push(spec.clone());
        self.index_triggers(&spec);
        if fnum(&spec.defaults, n!("InstancingPolicy"), 0.0) as i64 == 1 {
            // an InstancedPerActor ability's one instance is made when it is given, so a script can reach it before its first
            // run: the Crimson Raptor's spell names the raptor to each mini's attack (GetAbilitiesOfClass) before the mini
            // first shoots
            let inst = AbilityN::new(w, self, &spec);
            spec.instances.borrow_mut().push(inst);
        }
        for (tag, src) in watch {
            self.watch_tag(tag, &spec, src);
        }
        // Abilities that activate when they are given: the triggers in order; the first whose tag is Ability.Event.Granted,
        // or an owned-tag trigger whose tag the unit holds already, makes ONE attempt with no event data
        let starts = fd(&spec.defaults, n!("AbilityTriggers")).items().iter().any(|trig| {
            let t = trig.get(crate::n!("TriggerTag"));
            T::valid(&t) && (T::name_of(&t) == n!("Ability.Event.Granted") || (matches!(trig.get(crate::n!("TriggerSource")).i(), 1 | 2) && self.tags.has(T::name_of(&t))))
        });
        if starts {
            self.try_activate(w, &spec, None);
        }
        self.unlock_abilities(w);
    }

    pub fn has_spec(&self, spec: &Rc<AbilitySpec>) -> bool {
        self.specs.borrow().iter().any(|s| Rc::ptr_eq(s, spec))
    }

    /// The abilities' order set anew (the same abilities): the event trigger lists follow it (they are in give order).
    pub fn set_spec_order(&self, order: Vec<Rc<AbilitySpec>>) {
        debug_assert_eq!(order.len(), self.specs.borrow().len());
        *self.specs.borrow_mut() = order;
        self.trig_index.borrow_mut().clear();
        let all: Vec<Rc<AbilitySpec>> = self.specs.borrow().clone();
        for spec in &all {
            self.index_triggers(spec);
        }
    }

    /// An ability is given: its handle goes to the end of each of its event tags' lists (once a tag).
    fn index_triggers(&self, spec: &Rc<AbilitySpec>) {
        let mut m = self.trig_index.borrow_mut();
        for t in spec.triggers.borrow().iter() {
            let l = Rc::make_mut(m.entry(*t).or_default());
            if !l.iter().any(|s| Rc::ptr_eq(s, spec)) {
                l.push(spec.clone());
            }
        }
    }

    /// ClearAbility: the ability is taken out of the trigger lists, which keep their order, THEN its running instances end (not
    /// cancelled); then the LAST ability of the system's list moves into its place (the order of a cancel by tags and of a
    /// script's search).
    pub fn remove_ability(self: &Rc<Self>, w: &World, spec: &Rc<AbilitySpec>) {
        // one that still waits to be given is never given; under the lock the taking waits (it can still be started till then)
        let waiting = self.late_gives.borrow().iter().position(|g| Rc::ptr_eq(&g.spec, spec));
        if let Some(i) = waiting {
            self.late_gives.borrow_mut().remove(i);
            return;
        }
        if !self.has_spec(spec) {
            return;
        }
        if self.list_lock.get() > 0 {
            let mut late = self.late_takes.borrow_mut();
            if !late.iter().any(|s| Rc::ptr_eq(s, spec)) {
                late.push(spec.clone());
            }
            return;
        }
        self.lock_abilities();
        for l in self.trig_index.borrow_mut().values_mut() {
            if l.iter().any(|s| Rc::ptr_eq(s, spec)) {
                Rc::make_mut(l).retain(|s| !Rc::ptr_eq(s, spec));
            }
        }
        if let Some(m) = self.tag_triggered.borrow_mut().as_mut() {
            for lst in m.values_mut() {
                lst.retain(|x| !Rc::ptr_eq(&x.0, spec));
            }
        }
        let insts: Vec<ObjRef> = spec.instances.borrow().clone();
        for inst in insts {
            if ability_of(&inst).map_or(false, |a| a.active.get()) {
                self.end_ability(w, &inst, false);
            }
        }
        let at = self.specs.borrow().iter().position(|s| Rc::ptr_eq(s, spec));
        if let Some(i) = at {
            self.specs.borrow_mut().swap_remove(i);
        }
        self.unlock_abilities(w);
    }

    /// CanActivateAbility, with the cost check and the Blueprint's own test.
    pub fn can_activate(self: &Rc<Self>, w: &World, spec: &Rc<AbilitySpec>, inst: Option<&ObjRef>) -> bool {
        let _prof = crate::prof::enter(crate::n!("asc: can_activate"));
        let st = &spec.stat;
        if st.policy != 2 && spec.active_count.get() > 0 && !st.retrigger {
            return false;
        }
        {
            let tags = self.tags.under.borrow();
            // an ability is blocked when one of its tags, or a parent of one, is among the EXPLICIT blocked tags: a blocked tag
            // blocks the abilities tagged with it or under it, not those above it
            let blocked = self.blocked.count.borrow();
            if st.tags.iter().any(|t| T::chain(*t).iter().any(|p| blocked.contains_key(p))) {
                return false;
            }
            if st.blocked_by.iter().any(|t| tags.contains_key(t)) {
                return false;
            }
            if st.required.iter().any(|t| !tags.contains_key(t)) {
                return false;
            }
            if st.source_blocked.iter().any(|t| tags.contains_key(t)) {
                return false;
            }
            if st.source_required.iter().any(|t| !tags.contains_key(t)) {
                return false;
            }
        }
        if let Some(cost) = st.cost {
            if !self.free_cast(spec) && !self.can_pay(w, cost, spec.level.get() as f64) {
                return false;
            }
        }
        if st.cooldown_tags.iter().any(|t| self.tags.under.borrow().contains_key(t)) {
            return false;
        }
        if st.can_script {
            let probe = match inst {
                Some(i) => i.clone(),
                None => self.probe(w, spec),
            };
            let mut info = IndexMap::default();
            info.insert(n!("OwnerActor"), Value::Obj(self.owner()));
            info.insert(n!("AvatarActor"), Value::Obj(self.owner()));
            info.insert(n!("AbilitySystemComponent"), Value::Obj(self.obj()));
            for k in ["PlayerController", "SkeletalMeshComponent", "AnimInstance", "MovementComponent"] {
                info.insert(Name::new(k), Value::None);
            }
            let mut h = IndexMap::default();
            h.insert(n!("Handle"), Value::Int(spec.handle));
            let ok = w.call(&probe, "K2_CanActivateAbility", vec![Value::new_struct(info), Value::new_struct(h), T::container(Vec::<Name>::new())]);
            if !ok.truthy() {
                return false;
            }
        }
        true
    }

    /// The object the class's own tests run on before an instance exists.
    fn probe(self: &Rc<Self>, w: &World, spec: &Rc<AbilitySpec>) -> ObjRef {
        if fnum(&spec.defaults, n!("InstancingPolicy"), 0.0) as i64 == 2 {
            if spec.probe.borrow().is_none() {
                let p = AbilityN::new(w, self, spec);
                *spec.probe.borrow_mut() = Some(p);
            }
            return spec.probe.borrow().clone().unwrap();
        }
        if let Some(i) = spec.instances.borrow().first() {
            return i.clone();
        }
        let inst = AbilityN::new(w, self, spec);
        spec.instances.borrow_mut().push(inst.clone());
        inst
    }

    /// An ability tagged Combat.Casting asks and pays no cost while its owner holds Ability.FreeCast.
    pub fn free_cast(&self, spec: &Rc<AbilitySpec>) -> bool {
        self.tags.has(n!("Ability.FreeCast")) && T::has(&spec.stat.tags, n!("Combat.Casting"), false)
    }

    /// CheckCost: no attribute may go below 0 by the cost's modifiers.
    pub fn can_pay(self: &Rc<Self>, w: &World, cost_cls: Name, level: f64) -> bool {
        let spec = SpecN::new(w, cost_cls, level, Some(self.clone()), None);
        for m in modifiers(&spec.defn) {
            let name = attr_name(&m.get(crate::n!("Attribute")));
            let mag = magnitude(w, &m.get(crate::n!("ModifierMagnitude")), &spec, Some(self));
            let (Some(name), Some(mag)) = (name, mag) else { continue };
            let op = match m.get(crate::n!("ModifierOp")) {
                Value::None => 0,
                v => v.i(),
            };
            if op == 0 && self.value(name) + mag < 0.0 {
                return false;
            }
        }
        true
    }

    /// A try to activate, with the event stream's cast and its result (events.rs) around it.
    pub fn try_activate(self: &Rc<Self>, w: &World, spec: &Rc<AbilitySpec>, payload: Option<Value>) -> bool {
        let at = crate::events::open(|| crate::events::Ev::new(w.now.get(), self.owner_key().as_str(), crate::events::CAST, spec.cls.as_str(), 0.0, 0.0, ""));
        self.lock_abilities();
        let ok = self.try_activate_inner(w, spec, payload);
        crate::events::close(at, ok as i64 as f64, false);
        self.unlock_abilities(w);
        ok
    }

    fn try_activate_inner(self: &Rc<Self>, w: &World, spec: &Rc<AbilitySpec>, payload: Option<Value>) -> bool {
        let _prof = crate::prof::enter(crate::n!("asc: try_activate"));
        crate::vm::note_live("ability", spec.cls.as_str());
        if !self.has_spec(spec) || (w.carrying.get() && crate::carry::has_run(w, self, spec.cls)) {
            return false;
        }
        let policy = fnum(&spec.defaults, n!("InstancingPolicy"), 0.0) as i64;
        let mut inst = None;
        if policy != 2 {
            inst = spec.instances.borrow().first().cloned();
        }
        if !self.can_activate(w, spec, inst.as_ref()) {
            return false;
        }
        if let Some(i) = inst.as_ref() {
            // a running one-instance ability that may be retriggered is ended first
            if policy != 2 && spec.stat.retrigger && ability_of(i).map_or(false, |a| a.active.get()) {
                self.end_ability(w, i, false);
            }
        }
        let inst = match inst {
            Some(i) => i,
            None => {
                if policy == 2 {
                    // made anew for every run (Unreal's InstancedPerExecution)
                    let i = AbilityN::new(w, self, spec);
                    spec.instances.borrow_mut().push(i.clone());
                    i
                } else {
                    self.probe(w, spec)
                }
            }
        };
        self.activate(w, &inst, payload);
        true
    }

    pub fn activate(self: &Rc<Self>, w: &World, inst: &ObjRef, payload: Option<Value>) {
        let _prof = crate::prof::enter(crate::n!("asc: activate"));
        let a = ability_of(inst).expect("an ability");
        let st = a.spec.stat.clone();
        // LocalTargetData is filled first
        local_target_data(w, inst);
        a.active.set(true);
        a.ending.set(false);
        a.end_begun.set(false);
        a.noted_level.set(a.spec.level.get());
        *a.event.borrow_mut() = payload.clone().unwrap_or(Value::None);
        // The order of an activation: the event data when given; ActivationOwnedTags; the activation listeners; block tags,
        // then cancels; the run counted; dormancy off, casting and its tags; then the script. So the activation listeners
        // (Ionic Spark's tracker, Illaoi's and Nunu's passives, Frontman's grow ...) hear a cast before its cancels, its count
        // and its casting tag.
        if let Some(p) = &payload {
            inst.set(n!("CurrentEventData"), p.clone());
        }
        for t in &st.owned {
            self.tags.add1(w, *t);
        }
        // a native multicast delegate: its bindings are called from the last bound to the first
        let __held2: Vec<_> = self.activate_listeners.borrow().clone();
        for f in __held2.into_iter().rev() {
            f(w, inst, payload.is_some());
        }
        for t in &st.blocks {
            self.blocked.add1(w, *t);
        }
        a.blocking.set(true);
        // The casting tag comes after the cancels: Graves's spell (CancelAbilitiesWithTag Combat.Attacking) adds
        // Combat.Casting and his passive's tag wait (GA_Graves19_Passive: attacking -> wait for Unlock, else dash) dashes in the
        // same frame, his attack cancelled first.
        if !st.cancels.is_empty() {
            self.cancel_with_tags(w, &st.cancels, Some(inst), None);
        }
        a.spec.active_count.set(a.spec.active_count.get() + 1);
        // a run that was made dormant (at its end, or at its unit's death) starts awake again, before the casting
        a.dormant.set(false);
        // every ability is "casting" from its start until it says FinishCasting or ends
        a.casting.set(true);
        for t in &st.casting {
            self.tags.add1(w, *t);
        }
        let key = self.owner_key();
        w.emit("ability", || serde_json::json!({"unit": key.as_str(), "ability": inst.cls.as_str(), "on": true}));
        // the trigger's data is kept in CurrentEventData only when it is given, before either entry (the copy itself is
        // above), and the ability's end empties the field (end_ability below): a start by tag (every frame) finds
        // the data of a run still going, or none. Draven's SetAttackTarget lives on this: 70% for a random enemy when the tag
        // is Combat.Event.Unlock (after each attack), not at every frame's Combat.Event.Target.
        match payload {
            Some(p) if w.has_script(inst, "K2_ActivateAbilityFromEvent") => {
                w.call(inst, "K2_ActivateAbilityFromEvent", vec![p]);
            }
            _ => {
                if w.has_script(inst, "K2_ActivateAbility") {
                    w.call(inst, "K2_ActivateAbility", vec![]);
                } else if w.has_script(inst, "K2_ActivateAbilityFromEvent") {
                    // an ability with only the event entry, started without event data, ends, cancelled
                    self.end_ability(w, inst, true);
                }
            }
        }
    }

    /// CancelAbilities(WithTags, WithoutTags, Ignore).
    pub fn cancel_with_tags(self: &Rc<Self>, w: &World, tag_names: &[Name], ignore: Option<&ObjRef>, without: Option<&[Name]>) {
        let _prof = crate::prof::enter(crate::n!("asc: cancel_with_tags"));
        self.lock_abilities();
        let specs: Vec<Rc<AbilitySpec>> = self.specs.borrow().clone();
        for spec in specs {
            let atags = T::names(&fd(&spec.defaults, n!("AbilityTags")));
            if !tag_names.is_empty() && (atags.is_empty() || !T::has_any(&atags, tag_names, false)) {
                continue;
            }
            if let Some(wo) = without {
                if tag_names.is_empty() && wo.is_empty() {
                    continue;
                }
                if !wo.is_empty() && T::has_any(&atags, wo, false) {
                    continue;
                }
            }
            let insts: Vec<ObjRef> = spec.instances.borrow().clone();
            for inst in insts {
                let active = ability_of(&inst).map_or(false, |a| a.active.get());
                if active && !ignore.map_or(false, |i| Rc::ptr_eq(i, &inst)) {
                    self.end_ability(w, &inst, true);
                }
            }
        }
        self.unlock_abilities(w);
    }

    /// An ability applies an effect to a target list (`list`) under its own lock (FScopedTargetListLock): what asked for its
    /// end meanwhile happens after the last target, in the order asked. The scope holds the ability list of the ability's own
    /// system as well (the ability is let go first, then the list): an ability the effect gives the caster itself is given and
    /// started after the last target, one it gives another unit at once. So Lulu's Whimsy on herself has its attack speed before
    /// GA_Lulu19_Whismy_C starts, on an ally after.
    pub fn target_list_lock(w: &World, inst: &ObjRef, list: impl FnOnce()) {
        let Some(a) = ability_of(inst) else { return list() };
        let its = a.asc();
        its.lock_abilities();
        a.lock.set(a.lock.get() + 1);
        list();
        a.lock.set(a.lock.get() - 1);
        if a.lock.get() == 0 {
            let waiting = std::mem::take(&mut *a.after_lock.borrow_mut());
            for cancelled in waiting {
                a.asc().end_ability(w, inst, cancelled);
            }
        }
        its.unlock_abilities(w);
    }

    pub fn end_ability(self: &Rc<Self>, w: &World, inst: &ObjRef, cancelled: bool) {
        let _prof = crate::prof::enter(crate::n!("asc: end_ability"));
        let a = ability_of(inst).expect("an ability");
        let st = a.spec.stat.clone();
        // Two things come first, whatever state the ability is in, and before the script's K2_OnEndAbility:
        // 1. an ability that is not dormant is made dormant with its tasks ended: every task is told (a timeline of
        //    behaviour 0 is stopped and tells "Stopped" once), the tasks not kept through dormancy are ended in the list's
        //    order, and the script's K2_OnDormant runs. So K2_OnDormant runs at EVERY end of a run, not only at a death.
        // 2. a casting ability finishes casting: CastingOwnedTags off, its block tags off.
        // A CANCEL while the ability applies an effect to its target list waits whole for the list's end; an END does the
        // two things now, and the rest waits.
        if cancelled && a.lock.get() > 0 {
            a.after_lock.borrow_mut().push(true);
            return;
        }
        a.end_begun.set(true);
        if !a.dormant.get() {
            make_dormant(w, inst);
        }
        if a.casting.get() {
            a.casting.set(false);
            self.tags.remove_all(w, &st.casting);
            if a.active.get() && a.blocking.get() {
                a.blocking.set(false);
                self.blocked.remove_all(w, &st.blocks);
            }
        }
        // The rest of the end, in order: K2_OnEndAbility, the object's timers and latent actions dropped, the ability no
        // longer active, the tasks that are left ended from the LAST to the first, ActivationOwnedTags off, the block tags off
        // when still blocking, the spec's count - 1, CurrentEventData emptied.
        if !a.active.get() || a.ending.get() {
            return;
        }
        if a.lock.get() > 0 {
            a.after_lock.borrow_mut().push(cancelled);
            return;
        }
        a.ending.set(true);
        if w.has_script(inst, "K2_OnEndAbility") {
            w.call(inst, "K2_OnEndAbility", vec![Value::Bool(cancelled)]);
            if !a.active.get() {
                return; // (ended inside its own event)
            }
        }
        crate::natives_kismet::drop_latent(w, inst);
        a.active.set(false);
        a.ending.set(false);
        let tasks: Vec<ObjRef> = a.tasks.borrow().clone();
        for task in tasks.into_iter().rev() {
            if let Some(t) = task.ext_ref().and_then(|e| e.as_task()) {
                task_end(w, &*t);
            }
        }
        a.tasks.borrow_mut().clear();
        self.tags.remove_all(w, &st.owned);
        if a.blocking.get() {
            a.blocking.set(false);
            self.blocked.remove_all(w, &st.blocks);
        }
        a.spec.active_count.set((a.spec.active_count.get() - 1).max(0));
        if a.spec.remove_after.get() && a.spec.active_count.get() == 0 {
            let spec = a.spec.clone();
            self.remove_ability(w, &spec);
        }
        let key = self.owner_key();
        w.emit("ability", || serde_json::json!({"unit": key.as_str(), "ability": inst.cls.as_str(), "on": false}));
        // at its very end the ability's CurrentEventData is emptied: the last event does not outlive the run it started
        inst.props_mut().shift_remove(&n!("CurrentEventData"));
        if fnum(&a.spec.defaults, n!("InstancingPolicy"), 0.0) as i64 == 2 {
            // an ability made for one run (policy 2) leaves the spec's list and is marked garbage: IsValid is false for it from
            // then on, and the dynamic delegates bound to it are skipped (Vm::fire_res), its async waits
            // (WaitForAttributeChanged) with them
            let mut l = a.spec.instances.borrow_mut();
            if let Some(p) = l.iter().position(|x| Rc::ptr_eq(x, inst)) {
                l.remove(p);
            }
            inst.set(n!("@destroyed"), Value::Bool(true));
            inst.mark_garbage(w.collections.get());
        }
    }

    /// The abilities a trigger tag starts, in the order they were given.
    fn triggered_by(&self, tag: Name) -> Rc<Vec<Rc<AbilitySpec>>> {
        thread_local! {
            static NONE: Rc<Vec<Rc<AbilitySpec>>> = Rc::new(Vec::new());
        }
        match self.trig_index.borrow().get(&tag) {
            Some(v) => v.clone(),
            None => NONE.with(|n| n.clone()),
        }
    }

    pub fn try_activate_by_tag(self: &Rc<Self>, w: &World, tag: Name, required: Option<Name>) -> bool {
        self.try_activate_gated(w, tag, required, self)
    }

    /// The walk over one system's abilities of a trigger tag: the required tag is asked before EACH ability and its absence
    /// stops the whole call (false: the actors it owns are not reached either); a system with no ability for the tag asks
    /// nothing (true). `gate`: whose tag is asked: the system's own; for an item its holder's, which is the same (an item holds
    /// Combat.InCombat exactly while its holder does).
    pub fn try_activate_gated(self: &Rc<Self>, w: &World, tag: Name, required: Option<Name>, gate: &Rc<AscN>) -> bool {
        let _prof = crate::prof::enter(crate::n!("asc: try_activate_by_tag"));
        // only the abilities this tag triggers, as the list stands now (a spec's triggers never change)
        let specs = self.triggered_by(tag);
        for spec in specs.iter() {
            if let Some(r) = required {
                if !gate.tags.has(r) {
                    return false;
                }
            }
            // (a cast under way is a run counted: activate counts it before it sets the casting)
            let casting = spec.active_count.get() > 0 && spec.instances.borrow().iter().any(|i| ability_of(i).map_or(false, |a| a.active.get() && a.casting.get()));
            if casting {
                continue;
            }
            self.try_activate(w, &spec, None);
        }
        true
    }

    // ---------------------------------------------------------------- effects
    /// A spec for an effect of this system's. One an ability makes starts from the ability spec's caller numbers: what the
    /// effect that gave the ability had.
    pub fn make_spec(self: &Rc<Self>, w: &World, cls: Name, level: f64, ability: Option<ObjRef>) -> Rc<SpecN> {
        let numbers = ability.as_ref().and_then(ability_of).filter(|a| !a.spec.set_by_caller.borrow().is_empty()).map(|a| a.spec.set_by_caller.borrow().clone());
        let spec = SpecN::new(w, cls, level, Some(self.clone()), ability);
        if let Some(numbers) = numbers {
            *spec.set_by_caller.borrow_mut() = numbers;
        }
        spec
    }

    pub fn apply_to_self(self: &Rc<Self>, w: &World, cls: Name, level: f64, stacks: i64, ability: Option<ObjRef>) -> i64 {
        let spec = self.make_spec(w, cls, level, ability);
        spec.stacks.set(stacks);
        apply_spec(w, &spec, Some(self))
    }

    pub fn remove_effect(self: &Rc<Self>, w: &World, handle: i64, stacks: i64) -> bool {
        let _prof = crate::prof::enter(crate::n!("asc: remove_effect"));
        let Some(eff) = self.effects.borrow().get(&handle).cloned() else { return false };
        if 0 < stacks && stacks < eff.stacks.get() {
            let old = eff.stacks.get();
            eff.stacks.set(old - stacks);
            stacks_told(w, &eff, old);
            return true;
        }
        remove_effect(w, &eff, false);
        true
    }

    /// The listeners of a kind as the list is told: last bound first.
    fn heard_list(&self, kind: &'static str) -> Vec<HeardListener> {
        self.heard.borrow().get(kind).map(|l| l.iter().rev().cloned().collect()).unwrap_or_default()
    }
}

// ====================================================================================================================
// an effect's modifiers on its target

/// Every modifier's magnitude, kept with the effect: one that cannot be worked out counts 0.
fn work_out(w: &World, eff: &Rc<Eff>) {
    let spec = eff.spec.clone();
    let sizes = spec.mods().iter().map(|m| m.on(&eff.target).map(|_| magnitude(w, &m.magnitude, &spec, Some(&eff.target)).unwrap_or(0.0))).collect();
    *eff.sizes.borrow_mut() = sizes;
}

/// A modifier's magnitude as it stands on the target: times the stacks when the definition factors them in.
fn stacked_size(eff: &Eff, i: usize, op: i64) -> Option<f64> {
    let x = eff.sizes.borrow().get(i).copied().flatten()?;
    Some(if eff.stacks.get() != 1 && factors_stacks(&eff.spec.defn) { stacked_magnitude(x, eff.stacks.get(), op) } else { f32r(x) })
}

/// The attributes an effect modifies, each once, in the definition's order.
fn attributes_of(eff: &Eff) -> Vec<Name> {
    T::unique(eff.spec.mods().iter().filter_map(|m| m.on(&eff.target)))
}

/// An effect's modifiers of one attribute are taken out by swaps: each hole is filled by the LAST modifier of the same
/// channel and operation.
fn take_mods(list: &mut Vec<(Option<Rc<Eff>>, i64, f64)>, eff: &Rc<Eff>) {
    let mut i = 0;
    while i < list.len() {
        if !list[i].0.as_ref().is_some_and(|e| Rc::ptr_eq(e, eff)) {
            i += 1;
            continue;
        }
        let kind = mod_kind(list[i].1);
        let j = list.iter().rposition(|m| mod_kind(m.1) == kind).unwrap_or(i);
        list[i] = list[j].clone();
        list.remove(j);
    }
}

/// Orders the summands of an attribute so that they give `cur` to the last bit. The same summands added up in single floats
/// in another order can differ there, and every refresh of an effect puts it at the end. The one effect, else the two, are
/// looked for whose going to the end gives that value; none does: the order stays. Several orders can give the same value.
pub fn sum_as_recorded(s: &Rc<AscN>, name: Name, base: f64, cur: f64) -> bool {
    let same = || s.evaluate(name, base, None) as f32 == cur as f32;
    if same() {
        return true;
    }
    let Some(own) = s.mods.borrow().get(&name).cloned() else { return false };
    let mut effs: Vec<Rc<Eff>> = Vec::new();
    for e in own.iter().filter_map(|m| m.0.as_ref()) {
        if !effs.iter().any(|x| Rc::ptr_eq(x, e)) {
            effs.push(e.clone());
        }
    }
    let try_last = |last: &[&Rc<Eff>]| {
        let mut list = own.clone();
        for e in last {
            let its: Vec<_> = list.iter().filter(|m| m.0.as_ref().is_some_and(|x| Rc::ptr_eq(x, e))).cloned().collect();
            take_mods(&mut list, e);
            list.extend(its);
        }
        s.mods.borrow_mut().insert(name, list);
        same()
    };
    let one = effs.iter().any(|a| try_last(&[a]));
    if one || effs.iter().any(|a| effs.iter().any(|b| !Rc::ptr_eq(a, b) && try_last(&[a, b]))) {
        return true;
    }
    s.mods.borrow_mut().insert(name, own);
    false
}

/// The effect's modifiers of one attribute are taken out and put back at the END, in the definition's order, with the
/// sizes as they are now. Nothing (false) out of force or for a periodic effect, whose modifiers act at its executions.
fn place_anew(eff: &Rc<Eff>, name: Name) -> bool {
    if eff.inhibited.get() || eff.removed.get() || eff.period.get() > 0.0 || eff.mods.borrow().is_empty() {
        return false;
    }
    let mut all = eff.target.mods.borrow_mut();
    let list = all.entry(name).or_default();
    take_mods(list, eff);
    for (i, m) in eff.spec.mods().iter().enumerate().filter(|(_, m)| m.on(&eff.target) == Some(name)) {
        let size = stacked_size(eff, i, m.op);
        if let Some(x) = size {
            list.push((Some(eff.clone()), m.code, x));
        }
        if let Some(kept) = eff.mods.borrow_mut().get_mut(i) {
            *kept = (name, size.map_or(-1, |_| m.code), size.unwrap_or(0.0));
        }
    }
    true
}

/// These attributes one after the other: the effect's modifiers anew, then the attribute is told.
fn put_anew(w: &World, eff: &Rc<Eff>, attrs: &[Name]) {
    for name in attrs {
        if place_anew(eff, *name) {
            eff.target.recompute(w, *name);
        }
    }
}

/// A captured attribute of `sys` moved: the modifiers whose magnitude follows THAT attribute are worked out again, in force
/// or not; in force, their attributes' modifiers are put on anew: the effect's other attributes are left alone.
fn capture_moved(w: &World, eff: &Rc<Eff>, sys: &Rc<AscN>, name: Name) {
    let _lock = eff.target.scope_lock();
    let spec = eff.spec.clone();
    let captures = spec.captures(w);
    let follows = |c: &Capture| c.name == name && eff.links.borrow().iter().any(|l| l.capture == *c && Rc::ptr_eq(&l.sys, sys));
    let mut attrs: Vec<Name> = Vec::new();
    for (i, m) in spec.mods().iter().enumerate() {
        let Some(attr) = m.on(&eff.target).filter(|_| captures.of_mod[i].iter().any(follows)) else { continue };
        let size = magnitude(w, &m.magnitude, &spec, Some(&eff.target)).unwrap_or(0.0);
        if let Some(kept) = eff.sizes.borrow_mut().get_mut(i) {
            *kept = Some(size);
        }
        if !attrs.contains(&attr) {
            attrs.push(attr);
        }
    }
    put_anew(w, eff, &attrs);
}

/// An effect worked out anew and put on its target without its change being told on the attributes `quiet` names (a fight's
/// setup, which holds given numbers for them: units::set_recorded).
pub fn refresh_quiet(w: &World, eff: &Rc<Eff>, quiet: &dyn Fn(Name) -> bool) {
    work_out(w, eff);
    for name in attributes_of(eff) {
        if place_anew(eff, name) && !quiet(name) {
            eff.target.recompute(w, name);
        }
    }
}

// ====================================================================================================================
// effects: magnitudes, application, the components that do the work
/// A curve table row (FCurveTableRowHandle) at x; None without one.
pub fn curve_at(w: &World, curve: &Value, x: f64) -> Option<f64> {
    if !curve.truthy() {
        return None;
    }
    let table = curve.get(crate::n!("CurveTable"));
    let row = curve.get(crate::n!("RowName"));
    let row_ok = match &row {
        Value::None => false,
        Value::Str(s) => s.as_str() != "None",
        _ => true,
    };
    if table.is_none() || !row_ok {
        return None;
    }
    let tname = match &table {
        Value::Obj(o) => o.path?,
        Value::Str(s) => *s,
        _ => return None,
    };
    let rname = match &row {
        Value::Str(s) => s.as_str(),
        _ => return None,
    };
    w.image.curve(tname, rname, x)
}

/// A ScalableFloat: its value, times its curve row at the level when it names one.
pub fn scalable(w: &World, sf: &Value, level: f64) -> f64 {
    if !sf.truthy() {
        return 0.0;
    }
    let mut v = vnum(sf, crate::n!("Value"), 0.0);
    if let Some(c) = curve_at(w, &sf.get(crate::n!("Curve")), level) {
        v = f32r(v * c);
    }
    v
}

/// An active effect's non-snapshot captures are registered (the old ones taken off first): each attribute it follows tells
/// it when it changes (AscN::tell_dependents). At every application, a stacking one included, in force or not; from the
/// definition, whatever its magnitudes have read so far.
pub fn register_captures(w: &World, eff: &Rc<Eff>) {
    unregister_captures(eff);
    let spec = eff.spec.clone();
    for c in &spec.captures(w).all {
        let side = if c.side == 0 { spec.source.as_ref() } else { Some(&eff.target) };
        let Some(sys) = side.and_then(|s| capture_system(w, s, c.name, c.set)) else { continue };
        sys.note_captured(c.name);
        sys.dependents.borrow_mut().entry(c.name).or_default().push(eff.clone());
        eff.links.borrow_mut().push(Link { capture: c.clone(), sys });
    }
}

fn unregister_captures(eff: &Rc<Eff>) {
    for l in std::mem::take(&mut *eff.links.borrow_mut()) {
        if let Some(d) = l.sys.dependents.borrow_mut().get_mut(&l.capture.name) {
            d.retain(|e| !Rc::ptr_eq(e, eff));
        }
    }
}

/// A unit gets its army (`@army`, the engine's Owner). Another one than before tells that the owner changed, and the
/// effects re-capture.
pub fn set_army(w: &World, u: &ObjRef, army: &ObjRef) {
    let own = u.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned());
    let was = own.or_else(|| actor_ext(u).and_then(|e| e.actor().and_then(|a| a.board().and_then(|b| b.armies.borrow().get(&a.team.get()).cloned()))));
    u.set(n!("@army"), Value::Obj(army.clone()));
    crate::army_events::army_binds(w, u);
    if !was.is_some_and(|x| Rc::ptr_eq(&x, army)) {
        if let Some(s) = asc_of(u) {
            recapture(w, &s);
        }
    }
}

/// Each active effect, in the container's order inside its lock, gives up its captures and takes them again (from the new
/// army), and its modifiers are put on anew, each effect in an aggregator batch of its own; then the same on the systems of
/// the actors attached (the items). The numbers are NOT worked out here (what the spec keeps is put on): an effect that
/// reads the army shows the new one's number at that attribute's next change.
fn recapture(w: &World, s: &Rc<AscN>) {
    {
        let _lock = s.scope_lock();
        let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for eff in effs.iter().filter(|e| !e.removed.get()) {
            unregister_captures(eff);
            batch_open(w);
            put_anew(w, eff, &attributes_of(eff));
            batch_close(w);
            if !eff.removed.get() {
                register_captures(w, eff);
            }
        }
    }
    for item in s.owner().props().get(&n!("@items")).cloned().unwrap_or(Value::None).items() {
        if let Some(x) = item.as_obj().and_then(asc_of) {
            recapture(w, &x);
        }
    }
}

/// In a fight set up from given units these and their items are made before their armies: an effect that captures a number of
/// the army (the Gambler's Blade its Gold) found none and counted it 0. Now that it stands there, the captures that missed
/// are taken and those effects worked out, the items' first: their numbers feed their holder's.
pub fn take_missed_captures(w: &World, s: &Rc<AscN>) {
    for item in s.owner().props().get(&n!("@items")).cloned().unwrap_or(Value::None).items() {
        if let Some(x) = item.as_obj().and_then(asc_of) {
            take_missed_captures(w, &x);
        }
    }
    let effs: Vec<Rc<Eff>> = s.effects.borrow().values().filter(|e| !e.removed.get()).cloned().collect();
    for eff in effs {
        let had = eff.links.borrow().len();
        if had < eff.spec.captures(w).all.len() {
            register_captures(w, &eff);
            if eff.links.borrow().len() > had {
                refresh_quiet(w, &eff, &|_| false);
            }
        }
    }
}

/// The actor that owns this one: an item's holder, a projectile's actor (its play's), a unit's, trait's or augment's army;
/// none for an army, a slot or an actor of no army.
fn owner_of(w: &World, o: &ObjRef) -> Option<ObjRef> {
    if let Some(h) = o.ext_ref().and_then(|e| e.holder()) {
        return Some(h);
    }
    if let Some(p) = crate::natives_tft::projectile_of(&Value::Obj(o.clone())) {
        return p.owner();
    }
    crate::natives_board::army_of(w, o).filter(|a| !Rc::ptr_eq(a, o))
}

/// The system an attribute is captured from: this one when it has the attribute (its set: AscN::holds_set); else its owner
/// actors one after the other, up to the first with a system, which answers by the same rule (an item, then its holder, then
/// the holder's army). A missing or pooled owner ends the walk: no capture.
pub fn capture_system(w: &World, sys: &Rc<AscN>, name: Name, set: Option<Name>) -> Option<Rc<AscN>> {
    let mut s = sys.clone();
    for _ in 0..16 {
        if s.holds_set(set) && s.has_attr(name) {
            return Some(s);
        }
        let mut o = s.owner();
        s = loop {
            o = owner_of(w, &o).filter(|x| !crate::natives_more::pooled(x))?;
            if let Some(x) = asc_of(&o) {
                break x;
            }
        };
    }
    None
}

/// One captured attribute of an effect's spec, as a magnitude reads it: `def` is its capture definition (the
/// attribute, AttributeSource: 0 the spec's source, else its target; bSnapshot), `calc` the
/// EAttributeBasedFloatCalculationType: 0 the magnitude, 1 the base, 2 the bonus (magnitude less base), 3 the magnitude
/// evaluated up to channel `last` (GE_Jhin19_ASToADConverter_C captures attack speed through channel 1 while its own
/// override pins it to 1.0). None: nothing captured.
pub fn captured_attribute(w: &World, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>, def: &Value, calc: i64, last: i64) -> Option<f64> {
    let what = def.get(crate::n!("AttributeToCapture"));
    let name = attr_name(&what)?;
    let side = if vnum(def, crate::n!("AttributeSource"), 0.0) as i64 == 0 { spec.source.as_ref() } else { target };
    let from = capture_system(w, side?, name, attr_set(&what))?;
    from.note_captured(name);
    let tags = EvalTags { source: spec.source.as_ref(), target, spec: Some(spec) };
    let x = match calc {
        0 => from.captured_value(w, name, None, tags),
        1 => from.base(name),
        3 => from.captured_value(w, name, Some(last), tags),
        _ => from.captured_value(w, name, None, tags) - from.base(name),
    };
    Some(x)
}

/// A modifier's magnitude; None when it cannot be worked out.
pub fn magnitude(w: &World, m: &Value, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> Option<f64> {
    magnitude_or(w, m, spec, target, 0.0)
}

/// An effect's duration from its data: a set-by-caller duration whose value was never set is 1 s (Big Gnar's knock-up and
/// the stun it carries).
pub fn duration_magnitude(w: &World, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> Option<f64> {
    magnitude_or(w, &fd(&spec.defn, n!("DurationMagnitude")), spec, target, 1.0)
}

/// How long a timed effect lasts from an application on (a new effect and a stacking one alike): the spec's duration; with
/// StackDurationRefreshPolicy 2 what was `left` of the old one is added (none left: 0); a sum at or below 0 is 0.1; one
/// over the definition's MaxDurationMagnitude, when that is above 0, is cut to it. A duration that is not above 0 stays as
/// it is.
fn lasts(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>, left: f64) -> f64 {
    let d = spec.duration.get().or_else(|| duration_magnitude(w, spec, Some(target))).unwrap_or(0.0);
    if !(d > 0.0) {
        return d;
    }
    let sum = if left > 0.0 { f32r(left + d) } else { d };
    if sum <= 0.0 {
        return 0.1;
    }
    let max = magnitude_or(w, &fd(&spec.defn, n!("MaxDurationMagnitude")), spec, Some(target), 0.0).unwrap_or(0.0);
    if max > 0.0 && max < sum { max } else { sum }
}

/// magnitude, with sbc_default for a set-by-caller value never set.
pub fn magnitude_or(w: &World, m: &Value, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>, sbc_default: f64) -> Option<f64> {
    let _prof = crate::prof::enter(crate::n!("asc: magnitude"));
    let kind = vnum(m, crate::n!("MagnitudeCalculationType"), 0.0) as i64;
    if (kind == 1 || kind == 2) && !can_calculate(w, m, spec, target) {
        return None;
    }
    match kind {
        0 => Some(scalable(w, &m.get(crate::n!("ScalableFloatMagnitude")), spec.level.get())),
        1 => {
            let a = m.get(crate::n!("AttributeBasedMagnitude"));
            let cap = a.get(crate::n!("BackingAttribute"));
            let calc = vnum(&a, crate::n!("AttributeCalculationType"), 0.0) as i64;
            let last = vnum(&a, crate::n!("FinalChannel"), CHANNEL_DEFAULT as f64) as i64;
            let mut x = captured_attribute(w, spec, target, &cap, calc, last).unwrap_or(0.0);
            if let Some(c) = curve_at(w, &a.get(crate::n!("AttributeCurve")), x) {
                x = c;
            }
            let coef = scalable(w, &a.get(crate::n!("Coefficient")), spec.level.get());
            let pre = scalable(w, &a.get(crate::n!("PreMultiplyAdditiveValue")), spec.level.get());
            let post = scalable(w, &a.get(crate::n!("PostMultiplyAdditiveValue")), spec.level.get());
            Some(f32r(f32r(coef * f32r(pre + x)) + post))
        }
        2 => {
            let c = m.get(crate::n!("CustomMagnitude"));
            let cls = c.get(crate::n!("CalculationClassMagnitude"));
            let base = custom_magnitude(w, &cls, spec, target)?;
            let coef = scalable(w, &c.get(crate::n!("Coefficient")), spec.level.get());
            let pre = scalable(w, &c.get(crate::n!("PreMultiplyAdditiveValue")), spec.level.get());
            let post = scalable(w, &c.get(crate::n!("PostMultiplyAdditiveValue")), spec.level.get());
            let mut v = f32r(f32r(coef * f32r(pre + base)) + post);
            if let Some(r) = curve_at(w, &c.get(crate::n!("FinalLookupCurve")), v) {
                v = r;
            }
            Some(v)
        }
        3 => {
            let sb = m.get(crate::n!("SetByCallerMagnitude"));
            let mut key = T::name_of(&sb.get(crate::n!("DataTag")));
            if key == T::none() {
                key = match sb.get(crate::n!("DataName")) {
                    Value::Str(s) if !s.as_str().is_empty() => s,
                    _ => T::none(),
                };
            }
            Some(spec.sbc(key, sbc_default))
        }
        _ => Some(0.0),
    }
}

pub fn custom_magnitude(w: &World, cls: &Value, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> Option<f64> {
    let _prof = crate::prof::enter(crate::n!("asc: custom_magnitude"));
    let Some(name) = cls.class_name() else { return Some(0.0) };
    crate::vm::note_live("magnitude", name.as_str());
    let mut f = w.custom_magnitudes.borrow().get(&name).copied();
    // a Blueprint class that implements CalculateBaseMagnitude runs its script, not its native parent's calculation
    // (MMC_BattleOfTheBands_C over TFTNumActiveTraitsOnArmyMagnitude)
    let own_script = f.is_none()
        && w.image.classes.contains_key(&name)
        && w.image.find_function(name, n!("CalculateBaseMagnitude")).is_some()
        && w.image.cdo(name).is_some_and(|cdo| w.has_script(&cdo, "CalculateBaseMagnitude"));
    if f.is_none() && !own_script && w.image.classes.contains_key(&name) {
        // a Blueprint class that only sets a native one's settings
        let cm = w.custom_magnitudes.borrow();
        f = w.image.chain(name).iter().find_map(|c| cm.get(c).copied());
    }
    if let Some(f) = f {
        spec.context.borrow_mut().magnitude_class = Some(name);
        return f(w, spec, target);
    }
    // a Blueprint calculation class: CalculateBaseMagnitude(Spec) on its default object
    if w.image.classes.contains_key(&name) && w.image.find_function(name, n!("CalculateBaseMagnitude")).is_some() {
        if let Some(cdo) = w.image.cdo(name) {
            if w.has_script(&cdo, "CalculateBaseMagnitude") {
                spec.context.borrow_mut().target = target.cloned();
                let v = w.call(&cdo, "CalculateBaseMagnitude", vec![Value::Ext(spec.clone())]);
                return v.num();
            }
        }
    }
    w.count_missing(&format!("magnitude {name}"));
    Some(0.0)
}

fn stage_magnitude(w: &World, _spec: &Rc<SpecN>, _t: Option<&Rc<AscN>>) -> Option<f64> {
    Some(w.stage.get() as f64)
}

/// TFTArmyLevelMagnitude: the Level of the army of the actor the spec's context names, which is the TARGET (an application
/// sets the context's actor to the system that receives it). 0 when it or its army is pooled. Bodyguard Training's
/// PlayerLevelBonus.
fn army_level_magnitude(w: &World, spec: &Rc<SpecN>, t: Option<&Rc<AscN>>) -> Option<f64> {
    let who = match t {
        Some(t) => t.owner(),
        None => match spec.source.as_ref() {
            Some(s) => s.owner(),
            None => return Some(0.0),
        },
    };
    if crate::natives_more::pooled(&who) {
        return Some(0.0);
    }
    Some(crate::natives_board::army_of(w, &who).filter(|a| !crate::natives_more::pooled(a)).map_or(0.0, |a| crate::natives_more::army_level(&a) as f64))
}

/// The combined health of an army: the unit the effect's context names, as army_level_magnitude's; it or its army gone,
/// pooled or missing: 0. The living units (bIncludeDead 0) by "add all allies" from that unit (`own`) or from its army: the
/// source first, then the grid's occupants in slot order; an army on no grid gives its Board entries. Each adds its number
/// in single floats, no clamp; the army actor has no health of a unit.
fn army_health_sum(w: &World, spec: &Rc<SpecN>, t: Option<&Rc<AscN>>, own: bool, number: &dyn Fn(&AscN) -> f64) -> Option<f64> {
    let Some(who) = t.or(spec.source.as_ref()).map(|s| s.owner()) else { return Some(0.0) };
    if crate::natives_more::pooled(&who) {
        return Some(0.0);
    }
    let Some(army) = crate::natives_board::army_of(w, &who).filter(|a| !crate::natives_more::pooled(a)) else { return Some(0.0) };
    let units: Vec<ObjRef> = if actor_ext(&army).is_some_and(|e| e.actor().unwrap().board().is_some()) {
        let from = if own { who } else { army.clone() };
        let rule = crate::natives_board::made_rule(w, n!("TFTAddAllAlliesTargetRule"), &[("bIncludeSource", Value::Bool(true))]);
        let data = crate::natives_gas::TargetData::new(Value::Obj(from), Vec::new(), Vec::new());
        crate::natives_gas::targets_of(&crate::natives_board::evaluate_rule(w, &data, &Value::Obj(rule))).iter().filter_map(|x| x.as_obj().cloned()).collect()
    } else {
        crate::natives_board::army_entries(&army).unwrap_or_default().into_iter().filter(|e| e.1 == crate::natives_board::BOARD).map(|e| e.0).collect()
    };
    let mine = |u: &ObjRef| !crate::natives_board::is_army(u) && !crate::natives_more::pooled(u) && crate::natives_board::army_of(w, u).is_some_and(|a| Rc::ptr_eq(&a, &army));
    Some(units.iter().filter(|u| mine(u)).filter_map(asc_of).fold(0.0, |sum, s| f32r(sum + number(&s))))
}

fn army_health(w: &World, spec: &Rc<SpecN>, t: Option<&Rc<AscN>>) -> Option<f64> {
    army_health_sum(w, spec, t, true, &|s| f32r(s.value(n!("Health"))))
}

fn army_health_max(w: &World, spec: &Rc<SpecN>, t: Option<&Rc<AscN>>) -> Option<f64> {
    army_health_sum(w, spec, t, false, &|s| f32r(s.value(n!("HealthMax"))))
}

fn army_missing_health(w: &World, spec: &Rc<SpecN>, t: Option<&Rc<AscN>>) -> Option<f64> {
    army_health_sum(w, spec, t, false, &|s| f32r(f32r(s.value(n!("HealthMax"))) - f32r(s.value(n!("Health")))))
}

fn source_missing_health(_w: &World, spec: &Rc<SpecN>, _t: Option<&Rc<AscN>>) -> Option<f64> {
    Some(match &spec.source {
        Some(s) => f32r(s.value(n!("HealthMax")) - s.value(n!("Health"))),
        None => 0.0,
    })
}

fn target_missing_health(_w: &World, _spec: &Rc<SpecN>, t: Option<&Rc<AscN>>) -> Option<f64> {
    Some(match t {
        Some(t) => f32r(t.value(n!("HealthMax")) - t.value(n!("Health"))),
        None => 0.0,
    })
}

/// TFTTimePassedInOvertimeMagnitude: the seconds of overtime passed, cut to a whole number, so the magnitude steps once a
/// second.
fn overtime_magnitude(w: &World, _spec: &Rc<SpecN>, _t: Option<&Rc<AscN>>) -> Option<f64> {
    Some(overtime_seconds(w))
}

/// The whole seconds of overtime passed, 0 outside it.
pub fn overtime_seconds(w: &World) -> f64 {
    if w.overtime.get() {
        (w.now.get() - (w.phase_start.get() + w.phase_length)).trunc()
    } else {
        0.0
    }
}

/// The parts of a damage / mana / heal calculation combined by their operation.
pub fn combine(w: &World, parts: &Value, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> f64 {
    // a calculation's entries are folded in order from 0: each entry's magnitude (one that fails is skipped) applied by
    // its Operation in single precision: 0 and 7 add, 1 and 6 multiply, 2 divide (a divisor within 1e-8 of 0 leaves it), 3
    // overrides, 4 keeps the smaller, 5 the larger. Not the attribute aggregator, whose multipliers are summed as biases:
    // Gragas's regen tick is ((1 + 0) x HealthCalc1) x HealTickRate.
    let _prof = crate::prof::enter(crate::n!("asc: combine"));
    let mut acc = 0.0f64;
    for p in parts.items() {
        let Some(mag) = magnitude(w, &p.get(crate::n!("Value")), spec, target) else { continue };
        let mag = f32r(mag);
        acc = match vnum(&p, crate::n!("Operation"), 0.0) as i64 {
            0 | 7 => f32r(acc + mag),
            1 | 6 => f32r(acc * mag),
            2 => {
                if mag.abs() > 1e-8 {
                    f32r(acc / mag)
                } else {
                    acc
                }
            }
            3 => mag,
            4 => {
                if acc < mag {
                    acc
                } else {
                    mag
                }
            }
            5 => {
                if mag < acc {
                    acc
                } else {
                    mag
                }
            }
            _ => acc,
        };
    }
    acc
}

pub fn comps_of(defn: &Fields) -> Vec<ObjRef> {
    fd(defn, n!("GEComponents")).items().into_iter().filter_map(|c| c.as_obj().cloned()).collect()
}

/// The tags an effect gives its target while it is on (UE: TargetTagsGameplayEffectComponent).
pub fn granted_tags(defn: &Fields) -> Vec<Name> {
    let mut out = Vec::new();
    for comp in comps_of(defn) {
        if comp.cls == n!("TargetTagsGameplayEffectComponent") {
            out.extend(T::names(&comp.get_n(crate::n!("InheritableGrantedTagsContainer")).get(crate::n!("CombinedTags"))));
        }
    }
    out.extend(T::names(&fd(defn, n!("InheritableOwnedTagsContainer")).get(crate::n!("CombinedTags"))));
    T::unique(out)
}

pub fn asset_tags(defn: &Fields) -> Vec<Name> {
    let mut out = T::names(&fd(defn, n!("InheritableGameplayEffectTags")).get(crate::n!("CombinedTags")));
    for comp in comps_of(defn) {
        if comp.cls == n!("AssetTagsGameplayEffectComponent") {
            out.extend(T::names(&comp.get_n(crate::n!("InheritableAssetTags")).get(crate::n!("CombinedTags"))));
        }
    }
    T::unique(out)
}

/// Unreal's UImmunityGameplayEffectComponent (items.rs immunity_applied keeps the unit's effects that carry one): while
/// such an effect is on and not inhibited, an effect one of its ImmunityQueries matches is not applied, asked before
/// the effect's own checks (no chance roll); the target's OnImmunityBlockGameplayEffect hears of it, with the effect
/// refused and the immunity (the last bound first).
fn immune(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>) -> bool {
    let owner = target.owner();
    let Some(list) = owner.props().get(&n!("@immunity")).cloned() else { return false };
    let mut handles: Vec<i64> = list.items().iter().map(|x| x.i()).collect();
    let mut hit = None;
    let mut i = 0;
    while i < handles.len() {
        let eff = target.effects.borrow().get(&handles[i]).cloned();
        let eff = match eff {
            Some(e) if !e.removed.get() => e,
            _ => {
                handles.remove(i);
                continue;
            }
        };
        i += 1;
        if eff.inhibited.get() {
            continue;
        }
        if immunity_matches(&eff.spec, spec) {
            hit = Some(eff);
            break;
        }
    }
    owner.set(n!("@immunity"), Value::new_list(handles.into_iter().map(Value::Int).collect()));
    if let Some(eff) = &hit {
        for f in target.heard_list("immunity block") {
            f(w, &Heard::Blocked(spec, eff));
        }
    }
    hit.is_some()
}

/// The test of one immunity query (FGameplayEffectQuery): every part that is not empty must fit; one with no part at all
/// matches nothing. OwningTagQuery: the effect's asset and granted tags; EffectTagQuery: its asset tags;
/// SourceAggregateTagQuery: its source's own tags with the spec's (source_spec_tags); SourceTagQuery: the spec's alone;
/// ModifyingAttribute: one of its modifiers changes it; EffectSource: its context's source object; EffectDefinition:
/// exactly this effect.
fn query_fits(q: &Value, spec: &Rc<SpecN>) -> bool {
    let tags = |key: Name| Some(q.get(key)).filter(|x| !T::query_empty(x));
    let (owning, tagged) = (tags(n!("OwningTagQuery")), tags(n!("EffectTagQuery")));
    let (aggregate, source) = (tags(n!("SourceAggregateTagQuery")), tags(n!("SourceTagQuery")));
    let attribute = attr_name(&q.get(n!("ModifyingAttribute"))).filter(|a| !a.as_str().is_empty());
    let object = q.get(n!("EffectSource")).as_obj().cloned();
    let definition = q.get(n!("EffectDefinition")).class_name();
    if owning.is_none() && tagged.is_none() && aggregate.is_none() && source.is_none() && attribute.is_none() && object.is_none() && definition.is_none() {
        return false;
    }
    let asset = || [asset_tags(&spec.defn), spec.dynamic_tags.borrow().clone()].concat();
    let granted = || [granted_tags(&spec.defn), spec.dynamic_granted.borrow().clone()].concat();
    let own = || spec.source.as_ref().map_or(Vec::new(), |s| s.tags.all());
    owning.is_none_or(|x| T::query_matches(&x, &[granted(), asset()].concat()))
        && tagged.is_none_or(|x| T::query_matches(&x, &asset()))
        && aggregate.is_none_or(|x| T::query_matches(&x, &[own(), spec.source_spec_tags()].concat()))
        && source.is_none_or(|x| T::query_matches(&x, &spec.source_spec_tags()))
        && attribute.is_none_or(|a| spec.mods().iter().any(|m| m.attr == Some(a) && m.set == attr_set(&q.get(n!("ModifyingAttribute")))))
        && object.is_none_or(|o| spec.source_object().is_some_and(|s| Rc::ptr_eq(&s, &o)))
        && definition.is_none_or(|d| spec.cls == d)
}

fn immunity_matches(holder: &Rc<SpecN>, spec: &Rc<SpecN>) -> bool {
    for comp in holder.components() {
        if comp.cls != n!("ImmunityGameplayEffectComponent") {
            continue;
        }
        if comp.get_n(crate::n!("ImmunityQueries")).items().iter().any(|q| query_fits(q, spec)) {
            return true;
        }
    }
    false
}

pub fn can_apply(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>) -> bool {
    refusal(w, spec, target).is_none()
}

/// The test that refuses an application (can_apply's tests in their order), or None when it may apply.
pub fn refusal(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>) -> Option<&'static str> {
    let _prof = crate::prof::enter(crate::n!("asc: can_apply"));
    let guarded = target.owner().props().contains_key(&n!("@immunity"));
    if guarded && immune(w, spec, target) {
        return Some("immunity component");
    }
    let defn = &spec.defn;
    let req = spec.requirements(REQ_APPLICATION);
    if !req.met(&target.tags) {
        return Some("application tag requirements");
    }
    // AN EFFECT THAT WOULD BE REMOVED AT ONCE IS NOT APPLIED: ApplicationTagRequirements not met -> refused; then, when
    // RemovalTagRequirements is not empty, refused when they ARE met. So Braum's GE_Braum19_Knockup_C (removal requires
    // Buff.CCImmune, no application requirement) is refused on a CC-immune unit: no stun, no knock-up. Also reached:
    // GE_RenataGlasc19_ToxinDamage_C / GE_Lillia19_HeroAugment_DoTDamage_C / GE_Graves19_AttackSpeedBuff_C on a target with
    // Damage.Status.Dead, GE_Artifact_Hullcrusher_Buff_C without ItemTags.Hullcrusher.Equipped, the three GE_Manager19_*
    // with ...HasAugmentBuff, GE_Heartsteel19_Emblem_BiasEffect_C without ...Heartsteel.Selected.
    let rem = spec.requirements(REQ_REMOVAL);
    if !rem.is_empty() && rem.met(&target.tags) {
        return Some("removal tag requirements met");
    }
    let ch = fd(defn, n!("ChanceToApplyToTarget"));
    // from 1 on no draw is made; below it one, and it applies when the draw is the chance or less
    let chance = if ch.truthy() { scalable(w, &ch, spec.level.get()) as f32 } else { 1.0 };
    if chance < 1.0 {
        w.note_draw("ChanceToApplyToTarget");
        if w.frand32() > chance {
            return Some("chance to apply");
        }
    }
    for comp in spec.components() {
        if comp.cls == n!("CustomCanApplyGameplayEffectComponent") && !custom_requirements_allow(w, &comp, spec, target) {
            return Some("CustomCanApplyGameplayEffectComponent: a requirement said no");
        }
        if comp.cls == n!("TFTStackGameplayEffectInstancesEffectComponent") && !stack_instances_allow(w, &comp, spec, target) {
            return Some("TFTStackGameplayEffectInstancesEffectComponent limit");
        }
        // the phase restriction asks its verdict (the phase, TimeIntoPhase into it) of an INSTANT effect only (the heals of
        // Edge of Night, Wit's End, Hextech Gunblade, Blighting Jewel's mana ...); a lasting one is put on out of force
        if comp.cls == n!("TFTRestrictToPhaseGameplayEffectComponent")
            && fnum(defn, n!("DurationPolicy"), INSTANT as f64) as i64 == INSTANT
            && !phase_verdict(w, &comp, spec)
        {
            return Some("TFTRestrictToPhaseGameplayEffectComponent: an instant effect outside its phases");
        }
        // of an INSTANT effect only as well
        if comp.cls == n!("TFTRestrictOnCombatStateEffectComponent")
            && fnum(defn, n!("DurationPolicy"), INSTANT as f64) as i64 == INSTANT
            && !combat_state_allows(w, &comp, target)
        {
            return Some("TFTRestrictOnCombatStateEffectComponent gate");
        }
    }
    None
}

/// The component's ApplicationRequirements, each class in the list's order: its default object's
/// CanApplyGameplayEffect(the definition, the spec, the target) when its script has one, else yes; the first no refuses, an
/// empty entry is passed over.
fn custom_requirements_allow(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) -> bool {
    comp.get_n(n!("ApplicationRequirements")).items().iter().filter_map(|c| c.class_name()).all(|c| match w.image.cdo(c) {
        Some(o) if w.has_script(&o, "CanApplyGameplayEffect") => {
            let definition = w.image.cdo(spec.cls).map_or(Value::None, Value::Obj);
            w.call(&o, "CanApplyGameplayEffect", vec![definition, Value::Ext(spec.clone()), Value::Obj(target.obj())]).truthy()
        }
        _ => true,
    })
}

/// The definition's Executions, after its modifiers and before its components: an entry's class runs its Execute (the native
/// one does nothing) and the modifiers it gave are put on; its conditional effects go on when it has no class or its class
/// asked for them, each whose RequiredSourceTags the source holds, at this effect's level, all of them after the last entry.
/// (An output's two flags, a stack count it has handled and a cue it has played, have no reader here.)
fn executions(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>) {
    let mut children = Vec::new();
    for e in fd(&spec.defn, n!("Executions")).items() {
        let class = e.get(n!("CalculationClass")).class_name();
        let mut conditional = class.is_none();
        if let Some(o) = class.and_then(|c| w.image.cdo(c)).filter(|o| w.has_script(o, "Execute")) {
            let out = Value::new_struct(IndexMap::default());
            let _ = spec.context.borrow_mut().target.replace(target.clone());
            let params = Value::new_struct([(n!("@spec"), Value::Ext(spec.clone())), (n!("@target"), Value::Obj(target.obj()))].into_iter().collect());
            w.call(&o, "Execute", vec![params, out.clone()]);
            for m in out.get(n!("OutputModifiers")).items() {
                let Some(name) = attr_on(target, &m.get(n!("Attribute"))) else { continue };
                put_on_base(w, target, name, m.get(n!("ModifierOp")).i(), m.get(n!("Magnitude")).f());
            }
            conditional = out.get(n!("bTriggerConditionalGameplayEffects")).truthy();
        }
        if conditional {
            for c in e.get(n!("ConditionalGameplayEffects")).items() {
                let (need, class) = (T::names(&c.get(n!("RequiredSourceTags"))), c.get(n!("EffectClass")).class_name());
                if let Some(class) = class.filter(|_| need.is_empty() || spec.source.as_ref().is_some_and(|s| s.tags.has_all(&need))) {
                    children.push(SpecN::new(w, class, spec.level.get(), spec.source.clone(), spec.ability.clone()));
                }
            }
        }
    }
    for c in children {
        apply_spec(w, &c, Some(target));
    }
}

/// What an application does (apply_spec_inner's order): refused (with the test that refused it), executed at once, a new
/// active effect, or onto the active effect of its kind (stacking).
pub enum Outcome {
    Refused(&'static str),
    Instant,
    New,
    Onto(Rc<Eff>),
    /// onto an active effect at its StackLimitCount whose definition denies the overflow: refused after its
    /// OverflowEffects
    Denied(Rc<Eff>),
}

pub fn decide(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>) -> Outcome {
    if let Some(why) = refusal(w, spec, target) {
        return Outcome::Refused(why);
    }
    let policy = fnum(&spec.defn, n!("DurationPolicy"), INSTANT as f64) as i64;
    if policy != INSTANT && fnum(&spec.defn, n!("StackingType"), 0.0) as i64 != 0 {
        if let Some(old) = find_stackable(spec, target) {
            return if overflow_denied(&old) { Outcome::Denied(old) } else { Outcome::Onto(old) };
        }
    }
    if policy == INSTANT {
        Outcome::Instant
    } else {
        Outcome::New
    }
}

/// An active effect at its StackLimitCount whose definition sets bDenyOverflowApplication (stack_onto's refusal).
pub fn overflow_denied(eff: &Rc<Eff>) -> bool {
    let defn = &eff.spec.defn;
    eff.stacks.get() == fnum(defn, n!("StackLimitCount"), 0.0) as i64 && fd(defn, n!("bDenyOverflowApplication")).truthy()
}

/// The system's owner in the actor list of a fight that is running and not taken out of it (a dead unit has left it). None:
/// the owner is no actor.
fn in_fight_list(target: &Rc<AscN>) -> Option<bool> {
    let me = target.owner();
    let (board, left) = actor_ext(&me).and_then(|e| e.actor().map(|a| (a.board(), a.left.get())))?;
    Some(!left && board.is_some_and(|b| b.state.get() == 1 && b.units.borrow().iter().any(|u| Rc::ptr_eq(u, &me))))
}

/// The TEAM of the system's owner is one of a running combat's (the team of the army the owner belongs to, an item's through
/// its holder). So a dead unit, one on the bench and one off the board of a side that fights are in combat too. A combat is
/// over for this test when its update marks it so (Board::finish_end), not at the death that decides it.
fn team_fights(w: &World, target: &Rc<AscN>) -> bool {
    let Some(army) = crate::natives_board::army_of(w, &target.owner()) else { return false };
    let running = |b: &Rc<Board>| b.state.get() == 1 || b.state.get() == 2 && !b.ended.get();
    w.boards.borrow().iter().any(|b| running(b) && b.armies.borrow().values().any(|a| Rc::ptr_eq(a, &army)))
}

/// TFTRestrictOnCombatStateEffectComponent: the holder's team fights (team_fights) against GateMode: 0 only in combat, 1
/// only out of it, other: always. An instant effect is refused by it (refusal); a lasting one goes on, held out of force by
/// a reason of its own, asked again at every combat's start and end (combat_told).
fn combat_state_allows(w: &World, comp: &ObjRef, target: &Rc<AscN>) -> bool {
    let fighting = team_fights(w, target);
    match comp.get_n(n!("GateMode")).i() {
        0 => fighting,
        1 => !fighting,
        _ => true,
    }
}

/// The effects in the world that listen to the start and the end of combats, in the order they were bound.
#[derive(Default)]
struct CombatWatchers(RefCell<Vec<Weak<Eff>>>, Cell<bool>);

impl CombatWatchers {
    /// Entries that are gone leave: from the front on each hole takes the list's last entry (a native multicast: close_holes). While
    /// the list is being told (`.1`) that waits until it is told.
    fn close(&self) {
        let mut l = self.0.borrow_mut();
        let mut i = 0;
        while !self.1.get() && i < l.len() {
            if l[i].upgrade().is_some_and(|e| !e.removed.get()) {
                i += 1;
            } else {
                l.swap_remove(i);
            }
        }
    }
}

fn combat_component(eff: &Rc<Eff>) -> Option<ObjRef> {
    eff.spec.comps().iter().find(|c| c.cls == n!("TFTRestrictOnCombatStateEffectComponent")).cloned()
}

/// The effects that go with a fight's end, in the order they are told, take the order given from outside when there is one
/// (PhaseEnds; a match has none). One list serves all boards, and an entry that goes lets the last one into its place, so the
/// boards that ended before order this one's, and a world of one board has none of them.
fn stripped_by_record(w: &World, told: &mut [Rc<Eff>]) {
    let now = w.part::<crate::world::TickOrder>("tick order").cur.get();
    let ends = w.part::<crate::world::PhaseEnds>("phase ends");
    let ends = ends.0.borrow();
    let rows: Vec<&(i64, Name, Name, usize)> = ends.iter().filter(|x| x.0 == now).collect();
    let row = |e: &Rc<Eff>| rows.iter().position(|x| x.1 == e.target.owner_key() && x.2 == e.spec.cls);
    let mut named: Vec<(usize, usize, Rc<Eff>)> = told.iter().enumerate().filter_map(|(i, e)| Some((i, row(e)?, e.clone()))).collect();
    let places: Vec<usize> = named.iter().map(|x| x.0).collect();
    named.sort_by_key(|x| x.1);
    for (i, x) in places.into_iter().zip(named) {
        told[i] = x.2;
    }
}

/// A combat has started or ended (told to every effect with the component, whoever holds it, the last bound first): the gate
/// is asked again; at an end an effect with bStripAfterCombat whose holder's team is in no combat that still runs goes with
/// all its stacks instead; a holder without a team keeps it, held out of force.
pub fn combat_told(w: &World, end: bool) {
    let watchers = w.part::<CombatWatchers>("combat watchers");
    let mut list: Vec<Rc<Eff>> = watchers.0.borrow().iter().rev().filter_map(|e| e.upgrade()).collect();
    watchers.1.set(true);
    if end {
        stripped_by_record(w, &mut list);
    }
    for eff in list.iter().filter(|e| !e.removed.get()) {
        let Some(comp) = combat_component(eff) else { continue };
        let has_team = || crate::natives_board::army_of(w, &eff.target.owner()).is_some();
        if end && comp.get_n(n!("bStripAfterCombat")).truthy() && has_team() && !team_fights(w, &eff.target) {
            remove_effect(w, eff, false);
        } else {
            inhibit(w, eff, INHIBIT_COMBAT, !combat_state_allows(w, &comp, &eff.target));
        }
    }
    watchers.1.set(false);
    watchers.close();
}

/// TFTStackGameplayEffectInstancesEffectComponent's test of an application: with a StackingType and a HasDuration effect,
/// the target's active effects of the same definition are counted: all of them (2, AggregateByTarget) or those whose context
/// gives the same source as the new spec (1, AggregateBySource); at or above the StackingLimit (a scalable float at the
/// oldest one's level, + 0.5, floored) the new one is refused and, without bDenyOverflowApplication, the oldest is
/// refreshed.
fn stack_instances_allow(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) -> bool {
    let kind = comp.get_n(crate::n!("StackingType")).i();
    if kind == 0 || fnum(&spec.defn, n!("DurationPolicy"), INSTANT as f64) as i64 != HAS_DURATION {
        return true;
    }
    let same_source = |e: &Rc<Eff>| match (&e.spec.source, &spec.source) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    let same: Vec<Rc<Eff>> = target.effects.borrow().values().filter(|e| e.spec.cls == spec.cls && !e.removed.get() && (kind == 2 || same_source(e))).cloned().collect();
    if same.is_empty() {
        return true;
    }
    let mut oldest = same[0].clone();
    for e in &same[1..] {
        if e.start.get() < oldest.start.get() {
            oldest = e.clone();
        }
    }
    let limit = (f32r(scalable(w, &comp.get_n(crate::n!("StackingLimit")), oldest.spec.level.get())) + 0.5).floor() as i64;
    if limit > same.len() as i64 {
        return true;
    }
    if !comp.get_n(crate::n!("bDenyOverflowApplication")).truthy() {
        oldest.start.set(w.now.get());
        let has_timer = !oldest.timers.borrow().is_empty();
        if has_timer && oldest.duration.get() > 0.0 {
            oldest.timers.borrow()[0].dead.set(true);
            let o2 = oldest.clone();
            let t = arm_duration(w, &o2, oldest.duration.get());
            oldest.timers.borrow_mut()[0] = t;
        }
    }
    false
}

/// The effect components that act at EVERY application, a stacking one included. The others act when a new active effect is
/// added.
const ON_APPLIED: [&str; 4] = [
    "RemoveOtherGameplayEffectComponent",
    "AdditionalEffectsGameplayEffectComponent",
    "TFTModifierEffectComponent",
    "CancelAbilityTagsGameplayEffectComponent",
];

/// The components whose work hangs on the effect's force: force_heard.
const ON_FORCE: [&str; 3] = ["TFTAbilitiesEffectComponent", "AbilitiesGameplayEffectComponent", "TFTDataModifierEffectComponent"];

/// One component is told of a new active effect, which is still out of force: whether it lets the effect be active.
fn component_added(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: &Rc<Eff>) -> bool {
    let cls = comp.cls;
    if cls == n!("TFTShieldEffectComponent") {
        return shield_component(w, comp, spec, target, eff);
    }
    if cls == n!("TFTStoredHealthEffectComponent") {
        // a target without the damage set stores nothing and its effect does not come into force
        if !target.has_set(n!("TFTDamageAttributes")) {
            return false;
        }
        store_health(w, comp, eff);
        return true;
    }
    if cls == n!("TargetTagRequirementsGameplayEffectComponent") {
        bind_requirements(eff);
        return ongoing_met(eff);
    }
    if cls == n!("TFTLevelRestrictEffectComponent") {
        level_restrict(w, eff, false, -1.0);
        return true;
    }
    if cls == n!("TFTRestrictOnCombatStateEffectComponent") {
        w.part::<CombatWatchers>("combat watchers").0.borrow_mut().push(Rc::downgrade(eff));
        inhibit(w, eff, INHIBIT_COMBAT, !combat_state_allows(w, comp, target));
        return true;
    }
    if !ON_APPLIED.contains(&cls.as_str()) && !ON_FORCE.contains(&cls.as_str()) {
        on_applied(w, comp, spec, target, Some(eff));
    }
    true
}


/// Apply an effect to an ability system; the handle of the active effect, or -1 when it was instant or refused. The event
/// stream's effect applied (events.rs) is opened before the work, closed with its outcome (refused, instant, lasting).
pub fn apply_spec(w: &World, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> i64 {
    let Some(target) = target else { return -1 };
    let _lock = target.scope_lock();
    let at = crate::events::open(|| {
        let inst = spec.source.as_ref().map(|s| s.owner_key());
        crate::events::Ev::new(w.now.get(), target.owner_key().as_str(), crate::events::APPLIED, spec.cls.as_str(), crate::events::REFUSED, 0.0, inst.as_ref().map_or("", |n| n.as_str()))
    });
    let mut outcome = crate::events::REFUSED;
    let h = apply_spec_inner(w, spec, target, &mut outcome);
    crate::events::close(at, outcome, false);
    h
}

fn apply_spec_inner(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>, outcome: &mut f64) -> i64 {
    let _prof = crate::prof::enter(crate::n!("asc: apply_spec"));
    crate::vm::note_live("effect", spec.cls.as_str());
    crate::vm::note_live("ability system", "TFTAbilitySystemComponent");
    for c in spec.comps().iter() {
        crate::vm::note_live("effect component", c.cls.as_str());
    }
    let defn = spec.defn.clone();
    let policy = fnum(&defn, n!("DurationPolicy"), INSTANT as f64) as i64;
    match decide(w, spec, target) {
        Outcome::Refused(_) => return -1,
        // an overflow the definition denies returns no effect, and the application's handle is invalid: refused
        // (GE_ArmorSunder_Chrono_C: StackLimitCount 1, bDenyOverflowApplication)
        Outcome::Onto(old) | Outcome::Denied(old) => {
            let h = stack_onto(w, &old, spec);
            *outcome = if h >= 0 { crate::events::LASTING } else { crate::events::REFUSED };
            // a stacking application goes on like a new effect from here: the definition's components hear it, then the target's
            // "applied to self" listeners and the source's "applied to target" ones, with the stack's handle. The spec told is
            // the new one (its stack count is the application's, not the stack's).
            if h >= 0 {
                // for a stacking application as for a new one, only the components of ON_APPLIED act; the others act when a new
                // active effect is added. Yasuo's GE_ResetSpellStack_CombatOnly (infinite, stacking) takes his stacks off at every
                // cast, not only the first.
                for comp in spec.components() {
                    if ON_APPLIED.contains(&comp.cls.as_str()) {
                        on_applied(w, &comp, spec, target, Some(&old));
                    }
                }
                for f in target.heard_list("applied") {
                    f(w, &Heard::Applied(spec, h)); // OnGameplayEffectAppliedToSelf (ride.rs)
                }
                tell_applied_to(w, spec, target, h);
            }
            return h;
        }
        Outcome::Instant | Outcome::New => {}
    }
    if w.logging() {
        let (u, e, s) = (target.owner_key(), spec.cls, spec.source.as_ref().map(|s| s.owner_key()));
        w.emit("effect", || serde_json::json!({"unit": u.as_str(), "effect": e.as_str(), "source": s.map(|x| x.as_str())}));
    }
    if policy == INSTANT {
        *outcome = crate::events::INSTANT;
        execute(w, spec, target);
        for comp in spec.components() {
            on_applied(w, &comp, spec, target, None);
        }
        // the target's "applied to self" listeners first, then the source's "applied to target" ones
        for f in target.heard_list("applied") {
            f(w, &Heard::Applied(spec, -1)); // OnGameplayEffectAppliedToSelf (ride.rs)
        }
        tell_applied_to(w, spec, target, -1);
        return -1;
    }
    *outcome = crate::events::LASTING;
    // the active effect has a copy of the spec: another target of the same application, or a number a script writes into
    // its handle later, does not reach it
    let eff = Eff::new(w.handle(), spec.a_copy(), target.clone());
    let spec: &Rc<SpecN> = &eff.spec;
    eff.start.set(w.now.get());
    if policy == HAS_DURATION {
        eff.duration.set(lasts(w, spec, target, 0.0));
    }
    eff.period.set(scalable(w, &fd(&defn, n!("Period")), spec.level.get()));
    work_out(w, &eff); // (before it is added)
    target.take_place(&eff);
    w.bind_overtime(target, &eff);
    note_effect_owner(w, eff.handle, target);
    register_captures(w, &eff);
    register_calcs(w, &eff);
    // the order: timers, components told, then into force if nothing keeps it out
    eff.inhibited.set(true);
    if policy == HAS_DURATION && eff.duration.get() > 0.0 {
        let e2 = eff.clone();
        let t = arm_duration(w, &e2, eff.duration.get());
        eff.timers.borrow_mut().push(t);
    }
    if eff.period.get() > 0.0 {
        let on_app = match defn.get(&n!("bExecutePeriodicEffectOnApplication")) {
            None => true,
            Some(v) => v.truthy(),
        };
        if on_app {
            let e2 = eff.clone();
            let t = w.set_timer_for_next_tick(Box::new(move |w: &World| periodic(w, &e2)));
            // named as its period timer (owner, effect class): World::pop_tied places tied runs by name
            *t.key.borrow_mut() = Some((eff.target.owner_key(), eff.spec.cls));
            // (and by its number: two hits in one frame give Ekko two rewinds, both run on the next pass)
            t.rank.set(eff.handle);
        }
        set_period_timer(w, &eff, eff.period.get());
    }
    // the effect starts out of force with no reason; every component is told of it in the definition's order, all of them
    // even after a false; then the default reason is set or cleared by "not all true", which puts it in force when nothing
    // else holds it
    let comps = spec.comps();
    let mut active = true;
    for (i, comp) in comps.iter().enumerate() {
        active &= component_added(w, comp, spec, target, &eff);
        eff.bound.set(i + 1);
    }
    if !comps.iter().any(|c| c.cls == n!("TargetTagRequirementsGameplayEffectComponent")) {
        // (requirements that stand in the definition alone)
        bind_requirements(&eff);
        active &= ongoing_met(&eff);
    }
    inhibit(w, &eff, INHIBIT_DEFAULT, !active);
    eff.settled.set(true);
    // the components that act at every application, as for a stacking one
    for comp in comps.iter() {
        if ON_APPLIED.contains(&comp.cls.as_str()) {
            on_applied(w, comp, spec, target, Some(&eff));
        }
    }
    // the target's listeners, then the source's
    for f in target.heard_list("applied") {
        f(w, &Heard::Applied(spec, eff.handle)); // OnGameplayEffectAppliedToSelf (ride.rs)
    }
    tell_applied_to(w, spec, target, eff.handle);
    eff.handle
}

/// OnGameplayEffectAppliedToTarget on the spec's instigator (its source system).
fn tell_applied_to(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>, handle: i64) {
    if let Some(src) = spec.source.as_ref() {
        for f in src.heard_list("applied_to") {
            f(w, &Heard::AppliedTo(spec, target, handle));
        }
    }
}

// ---- stacking
/// The target's effect of the same class (by source: from the same giver) that an application stacks onto.
pub fn find_stackable(spec: &Rc<SpecN>, target: &Rc<AscN>) -> Option<Rc<Eff>> {
    let by_target = fnum(&spec.defn, n!("StackingType"), 0.0) as i64 == 2;
    for eff in target.effects.borrow().values() {
        if eff.spec.cls == spec.cls
            && !eff.removed.get()
            && (by_target || matches!((&spec.source, &eff.spec.source), (Some(a), Some(b)) if Rc::ptr_eq(a, b)))
        {
            return Some(eff.clone());
        }
    }
    None
}

/// A modifier's magnitude times its stacks: set, min and max (3, 4, 5) ignore the stacks; else bias + (number - bias) x
/// stacks in single floats, the bias 1 for the multiply and the divide (1, 2) and 0 for the others; "multiply compound" (6)
/// is raised to the power of its stacks. A negative count is 0.
pub fn stacked_magnitude(mag: f64, stacks: i64, op: i64) -> f64 {
    let op = op & 15;
    if op == 3 || op == 4 || op == 5 {
        return f32r(mag);
    }
    let n = stacks.max(0) as f32;
    if op == 6 {
        return (mag as f32).powf(n) as f64;
    }
    let bias = if op == 1 || op == 2 { 1.0 } else { 0.0 };
    f32r(f32r(f32r(mag - bias) * n as f64) + bias)
}

/// An application onto an effect of the same kind already there.
pub fn stack_onto(w: &World, eff: &Rc<Eff>, spec: &Rc<SpecN>) -> i64 {
    let defn = eff.spec.defn.clone();
    let target = eff.target.clone();
    let limit = fnum(&defn, n!("StackLimitCount"), 0.0) as i64;
    // (at the limit, or an application that would pass it; only the first of the two can be refused, the second is cut down
    // to the limit)
    if eff.stacks.get() == limit || (limit > 0 && eff.stacks.get() + spec.stacks.get() > limit) {
        let denied = eff.stacks.get() == limit && overflow_denied(eff);
        for cls in fd(&defn, n!("OverflowEffects")).items() {
            if let Some(c) = cls.class_name() {
                let child = SpecN::new(w, c, spec.level.get(), spec.source.clone(), spec.ability.clone());
                *child.set_by_caller.borrow_mut() = spec.set_by_caller.borrow().clone();
                apply_spec(w, &child, Some(&target));
            }
        }
        if denied {
            if fd(&defn, n!("bClearStackOnOverflow")).truthy() {
                remove_effect(w, eff, false);
            }
            return -1;
        }
    }
    if w.logging() {
        let (u, e, s) = (target.owner_key(), spec.cls, spec.source.as_ref().map(|s| s.owner_key()));
        w.emit("effect", || serde_json::json!({"unit": u.as_str(), "effect": e.as_str(), "source": s.map(|x| x.as_str())}));
    }
    let old_n = eff.stacks.get();
    let mut new_n = old_n + spec.stacks.get();
    if limit > 0 {
        new_n = new_n.min(limit);
    }
    // the new spec takes the place of the active effect's whole (definition, context: the instigator and source, level,
    // SetByCaller maps, captured attributes and tags, dynamic tags, duration ...), only the granted abilities are kept
    // (eff.granted), then the stack count is set: an AggregateByTarget stack re-applied by another unit credits and
    // captures from that one from now on. Its captures are registered with it, whatever the count.
    // (a copy: what a script writes into its handle afterwards is not this effect's)
    eff.spec.assign(spec.a_copy());
    eff.stacks.set(new_n);
    register_captures(w, eff);
    work_out(w, eff); // (the new spec's numbers; at an unchanged count what stands on the target stays)
    // StackDurationRefreshPolicy: 1 (never refresh) takes the new spec's duration and leaves the start and the timer, whose
    // check then asks the new length; 2 (extend) adds what was left; 0 and 2 begin anew now
    let refresh = fnum(&defn, n!("StackDurationRefreshPolicy"), 0.0) as i64;
    let timed = fnum(&defn, n!("DurationPolicy"), INSTANT as f64) as i64 == HAS_DURATION && !eff.timers.borrow().is_empty() && eff.duration.get() > 0.0;
    if refresh == 1 {
        if timed {
            eff.duration.set(lasts(w, &eff.spec, &target, 0.0));
        }
    } else {
        let left = if refresh == 2 && timed { f32r(eff.duration.get() - f32r(f32r(w.now.get()) - f32r(eff.start.get()))) } else { 0.0 };
        eff.start.set(w.now.get());
        if timed {
            eff.duration.set(lasts(w, &eff.spec, &target, left));
            let old = eff.timers.borrow()[0].clone();
            old.dead.set(true);
            if eff.duration.get() > 0.0 {
                let e2 = eff.clone();
                let t = arm_duration(w, &e2, eff.duration.get());
                eff.timers.borrow_mut()[0] = t;
            }
        }
    }
    if eff.period.get() > 0.0 && fnum(&defn, n!("StackPeriodResetPolicy"), 0.0) as i64 == 0 {
        let on_app = match defn.get(&n!("bExecutePeriodicEffectOnApplication")) {
            None => true,
            Some(v) => v.truthy(),
        };
        if on_app {
            let e2 = eff.clone();
            let t = w.set_timer_for_next_tick(Box::new(move |w: &World| periodic(w, &e2)));
            // (named as at the first application)
            *t.key.borrow_mut() = Some((eff.target.owner_key(), eff.spec.cls));
            t.rank.set(eff.handle);
        }
        set_period_timer(w, eff, eff.period.get());
    }
    if !eff.removed.get() {
        stacks_told(w, eff, old_n);
    }
    // (the definition's components hear of the application after this too: apply_spec_inner's ON_APPLIED step)
    eff.handle
}

/// The attributes of TFTDamageAttributes that are held in range (AscN::clamp); the first seven at 0 or more.
const DAMAGE_SET: [&str; 10] = [
    "Armor", "MagicResist", "AbilityPower", "AttackDamage", "BasicAttackDamage", "ArmorMultiplier", "MagicResistMultiplier", "AttackSpeed", "DodgeChance", "Health",
];

/// An effect carried over (carry.rs) has the magnitudes the match's worked out, some of them long ago (a snapshot, a number
/// of a stage gone by), until something has them worked out again.
pub fn take_sizes(w: &World, from: &Eff, to: &Rc<Eff>) {
    if to.removed.get() || from.sizes.borrow().len() != to.sizes.borrow().len() || *from.sizes.borrow() == *to.sizes.borrow() {
        return;
    }
    let _lock = to.target.scope_lock();
    *to.sizes.borrow_mut() = from.sizes.borrow().clone();
    put_anew(w, to, &attributes_of(to));
}

/// The unit was made `seconds` earlier than it was: of its effects those whose period runs on out of force (PeriodicInhibitionPolicy 0) stand
/// where they would then.
pub fn aged(w: &World, u: &ObjRef, seconds: f64) {
    let Some(s) = asc_of(u) else { return };
    let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
    for e in effs.iter().filter(|e| e.period.get() > 0.0 && !e.removed.get() && fd(&e.spec.defn, n!("PeriodicInhibitionPolicy")).i() == 0) {
        let (period, left) = (e.period.get(), w.timer_left(e.ptimer().as_ref()));
        if left >= 0.0 {
            let left = (left - seconds).rem_euclid(period);
            set_period_timer(w, e, if left < 1e-6 { period } else { left });
        }
    }
}

/// ... and its period stands where the match's does once `ahead` seconds have passed here (the arrival of a fight outside).
pub fn take_period(w: &World, there: &World, from: &Eff, to: &Rc<Eff>, ahead: f64) {
    let (period, Some(t)) = (to.period.get(), from.ptimer()) else { return };
    if period <= 0.0 || to.removed.get() || t.dead.get() || t.pending.get() {
        return;
    }
    let left = (t.time.get() - there.timer_clock.get() + ahead).rem_euclid(period);
    set_period_timer(w, to, if left < 1e-6 { period } else { left });
}

pub fn set_stacks(w: &World, eff: &Rc<Eff>, n: i64) {
    let old = eff.stacks.replace(n);
    stacks_told(w, eff, old);
}

/// An effect's stack count was set, at a stacking application (an unchanged count too), stacks taken off or one expired:
/// with another count its modifiers are put on anew, the numbers it keeps times the new count (none is worked out); then
/// its own stack list is told handle, new count, old count, the last bound first: the tasks (Eff::stack_binds), then the
/// components from the last to the first.
fn stacks_told(w: &World, eff: &Rc<Eff>, old: i64) {
    let new = eff.stacks.get();
    if new != old {
        let _lock = eff.target.scope_lock();
        put_anew(w, eff, &attributes_of(eff));
    }
    let binds: Vec<StackListener> = eff.stack_binds.borrow().clone();
    for f in binds.iter().rev() {
        f(w, eff, new, old);
    }
    for comp in eff.spec.comps().iter().take(eff.bound.get()).rev() {
        if eff.removed.get() {
            return;
        }
        if comp.cls == n!("TFTChronoEffectComponent") {
            // (it plays at an unchanged count too)
            if comp.get_n(n!("bPlayOnStackCountChange")).truthy() {
                chrono_component_play(w, comp, n!("ChronoDef"), &eff.spec, &eff.target, true);
            }
        } else if comp.cls == n!("TFTModifierEffectComponent") && new != old {
            restack_component(w, comp, eff);
        }
    }
}

/// A parent's stack count changed: a TFTModifierEffectComponent works only when the definition factors in its stack count:
/// the component's magnitudes again from the parent's spec, times the stacks (at least 1), written to the run-time effect it
/// already made (start = now = the new start, no interpolation); it makes none. Without the flag the run-time effect keeps
/// its magnitude.
pub fn restack_components(w: &World, eff: &Rc<Eff>) {
    for comp in eff.spec.comps().iter().filter(|c| c.cls == n!("TFTModifierEffectComponent")) {
        restack_component(w, comp, eff);
    }
}

fn restack_component(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    if eff.removed.get() || eff.children.borrow().is_empty() || !factors_stacks(&eff.spec.defn) {
        return;
    }
    if let Some((from, to)) = modifier_component_sizes(w, comp, &eff.spec, &eff.target, eff.stacks.get()) {
        modifier_child_update(w, comp, eff, from, from, to);
    }
}

/// bFactorInStackCount of an effect's definition (true when it is not set).
fn factors_stacks(defn: &Fields) -> bool {
    match defn.get(&n!("bFactorInStackCount")) {
        None => true,
        Some(v) => v.truthy(),
    }
}

/// A captured attribute of a parent changed (AscN::tell_dependents): only a component with bUpdateOnAttributeChanged works:
/// its magnitudes again from the parent's spec (times the stacks when the definition factors them in), the "now" magnitude
/// interpolated for a timed periodic parent with bChangeOverTimeForPeriodic, written only when one of the three differs
/// from the run-time effect's; to EVERY run-time effect of the parent, whichever component made it.
pub fn components_attribute_changed(w: &World, eff: &Rc<Eff>) {
    if eff.removed.get() {
        return;
    }
    for comp in eff.spec.comps().iter() {
        if comp.cls == n!("TFTStoredHealthEffectComponent") {
            take_stored_health(w, eff);
            store_health(w, comp, eff);
            continue;
        }
        if eff.children.borrow().is_empty() || comp.cls != n!("TFTModifierEffectComponent") || !comp.get_n(crate::n!("bUpdateOnAttributeChanged")).truthy() {
            continue;
        }
        let Some((from, to)) = modifier_component_sizes(w, comp, &eff.spec, &eff.target, eff.stacks.get()) else { continue };
        let now = match to {
            Some(to) if modifier_changes_over_time(eff) => f32r(to + f32r(f32r(time_left_fraction(w, eff)) * f32r(from - to))),
            _ => from,
        };
        // (this one writes only when one of the numbers is another)
        let [k_now, k_from, k_to] = rt_keys();
        let children: Vec<Rc<Eff>> = eff.children.borrow().iter().map(|x| x.1.clone()).collect();
        for child in children.iter().filter(|c| !c.removed.get()) {
            let is = |k: Name, x: f64| child.spec.sbc(k, 0.0) == f32r(x);
            if !(is(k_now, now) && is(k_from, from) && to.map_or(true, |t| is(k_to, t))) {
                modifier_child_set(w, child, now, from, to);
            }
        }
    }
}

/// An effect's tag requirements of one kind (FGameplayTagRequirements): the tags needed, the tags that must be absent, the
/// TagQuery that must hold (none when it is empty). Effects with a query, all Ongoing: GE_AdaptiveHelm_TankFighter and its
/// Radiant (any of Role.Tank, Role.Fighter), GE_Heartsteel19_Emblem_BiasEffect (any of the two chosen).
#[derive(Default)]
pub struct Requirements(pub Vec<Name>, pub Vec<Name>, pub Vec<Value>);

impl Requirements {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty() && self.1.is_empty() && self.2.is_empty()
    }
    pub fn met(&self, tags: &T::TagCounts) -> bool {
        (self.0.is_empty() || tags.has_all(&self.0)) && !(!self.1.is_empty() && tags.has_any(&self.1)) && (self.2.is_empty() || self.2.iter().all(|q| T::query_matches(q, &tags.all())))
    }
    /// The tags it asks about, in the order the component binds them: the absent, the needed, the query's.
    pub fn asked(&self) -> impl Iterator<Item = Name> + '_ {
        self.1.iter().chain(self.0.iter()).copied().chain(self.2.iter().flat_map(T::query_tags))
    }
}

/// An effect's requirement of one kind.
pub fn tag_requirements(defn: &Fields, key: Name) -> Requirements {
    let mut need = Vec::new();
    let mut without = Vec::new();
    let mut queries = Vec::new();
    let mut sources = vec![fd(defn, key)];
    for comp in comps_of(defn) {
        if comp.cls == n!("TargetTagRequirementsGameplayEffectComponent") {
            sources.push(comp.get(key).unwrap_or(Value::None));
        }
    }
    for r in sources {
        need.extend(T::names(&r.get(crate::n!("RequireTags"))));
        without.extend(T::names(&r.get(crate::n!("IgnoreTags"))));
        let q = r.get(crate::n!("TagQuery"));
        if !T::query_empty(&q) {
            queries.push(q);
        }
    }
    Requirements(T::unique(need), T::unique(without), queries)
}

/// The PriorityMode of an effect's TFTLevelRestrictEffectComponent (0 on if highest level, 1 if lowest), or None.
pub fn level_restricted(defn: &Fields) -> Option<i64> {
    for comp in comps_of(defn) {
        if comp.cls == n!("TFTLevelRestrictEffectComponent") {
            return Some(comp.get_n(crate::n!("PriorityMode")).i());
        }
    }
    None
}

/// One reason to keep an effect out of force is set or taken off: the effect is out of force exactly while at least one
/// holds it; only a change of that answer runs the switch (set_inhibited).
pub fn inhibit(w: &World, eff: &Rc<Eff>, reason: u8, want: bool) {
    if eff.removed.get() {
        return;
    }
    let r = eff.reasons.get();
    let r = if want { r | reason } else { r & !reason };
    eff.reasons.set(r);
    set_inhibited(w, eff, r != 0);
}

/// The switch: an effect goes out of force or comes back.
pub fn set_inhibited(w: &World, eff: &Rc<Eff>, want: bool) {
    if want == eff.inhibited.get() || eff.removed.get() {
        return;
    }
    eff.inhibited.set(want);
    let _lock = eff.target.scope_lock();
    // all of this lies in one aggregator batch: the modifiers, the period timer, the tags and block tags (turn_on,
    // turn_off), then the effect's inhibition list (its components); only as the batch closes do the attributes change
    // and their listeners hear it
    batch_open(w);
    if want {
        turn_off(w, eff);
    } else {
        turn_on(w, eff);
    }
    force_heard(w, eff, want);
    batch_close(w);
}

/// An aggregator batch opens (FScopedAggregatorOnDirtyBatch). They nest: an effect put on by a listener inside one joins it,
/// and so does every other change of an attribute with an aggregator, on any system.
fn batch_open(w: &World) {
    w.agg_batch.set(w.agg_batch.get() + 1);
}

/// It closes: the outermost one tells each noted attribute once, in the order they were first noted.
fn batch_close(w: &World) {
    let left = w.agg_batch.get() - 1;
    w.agg_batch.set(left);
    if left == 0 {
        let noted = std::mem::take(&mut *w.agg_noted.borrow_mut());
        for (sys, name) in noted {
            sys.recompute(w, name);
        }
    }
}

/// The components bound so far hear that their effect goes out of force or comes back, last bound first.
fn force_heard(w: &World, eff: &Rc<Eff>, out: bool) {
    let comps = eff.spec.comps();
    for comp in comps.iter().take(eff.bound.get()).rev() {
        if eff.removed.get() {
            return;
        }
        let cls = comp.cls;
        if cls == n!("TFTChronoEffectComponent") {
            chrono_component_inhibition(w, comp, eff, out);
        } else if cls == n!("TFTGridSlotModifierEffectComponent") {
            slot_modifier_component_inhibition(w, eff, out);
        } else if cls == n!("TFTAbilitiesEffectComponent") || cls == n!("AbilitiesGameplayEffectComponent") {
            let viewing = match w.phase_view.borrow_mut().as_mut() {
                Some(l) => {
                    if !l.iter().any(|e| Rc::ptr_eq(e, eff)) {
                        l.push(eff.clone());
                    }
                    true
                }
                None => false,
            };
            if !viewing {
                abilities_component_inhibition(w, comp, eff, out);
            }
        } else if cls == n!("TFTDataModifierEffectComponent") {
            // the data modifier comes off out of force and goes on again in force
            if out {
                on_removed(w, comp, eff);
            } else {
                on_applied(w, comp, &eff.spec, &eff.target, Some(eff));
            }
        } else if cls == n!("TFTTargetEffectEffectComponent") {
            if out {
                crate::target_effects::effect_out_of_force(w, eff);
            } else {
                crate::target_effects::effect_in_force(w, comp, eff);
            }
        } else if cls == n!("TFTModifierEffectComponent") {
            // each run-time effect the component made for this parent takes the parent's state
            let kids: Vec<Rc<Eff>> = eff.children.borrow().iter().filter(|(c, _)| Rc::ptr_eq(c, comp)).map(|(_, c)| c.clone()).collect();
            for child in kids {
                inhibit(w, &child, INHIBIT_DEFAULT, out);
            }
        }
    }
}

/// The effect's period timer set anew: the first tick after `first`, then every period.
pub fn set_period_timer(w: &World, eff: &Rc<Eff>, first: f64) {
    if let Some(old) = eff.ptimer() {
        old.dead.set(true);
        eff.timers.borrow_mut().retain(|t| !Rc::ptr_eq(t, &old));
    }
    let e2 = eff.clone();
    let t = w.set_period_timer(first, Box::new(move |w: &World| periodic(w, &e2)), eff.period.get());
    if let Some(u) = crate::env_once!("PTIMER_DEBUG") {
        if eff.target.owner_key().as_str().ends_with(u.as_str()) {
            eprintln!("PTIMER set {} {} first {} expire {:.9} pending {} clock {:.9} now {:.6}", eff.target.owner_key().as_str(), eff.spec.cls.as_str(), first, t.time.get(), t.pending.get(), w.timer_clock.get(), w.now.get());
        }
    }
    // its (owner, effect class) for the order of tied timers (World::pop_tied)
    *t.key.borrow_mut() = Some((eff.target.owner_key(), eff.spec.cls));
    t.rank.set(eff.handle);
    *eff.ptimer.borrow_mut() = Some(t.clone());
    eff.timers.borrow_mut().push(t);
}

/// TFTLevelRestrictEffectComponent: of the effects of one class on a target ONE is in force.
pub fn level_restrict(w: &World, eff: &Rc<Eff>, removing: bool, handed: f64) {
    let _prof = crate::prof::enter(crate::n!("asc: level_restrict"));
    let mode = level_restricted(&eff.spec.defn);
    let target = eff.target.clone();
    let same: Vec<Rc<Eff>> = target.effects.borrow().values().filter(|o| o.spec.cls == eff.spec.cls && !o.removed.get()).cloned().collect();
    let cur: Option<Rc<Eff>> = if removing {
        if !eff.restricted() {
            Some(eff.clone())
        } else {
            same.iter().find(|o| !o.restricted()).cloned()
        }
    } else {
        same.iter().find(|o| !Rc::ptr_eq(o, eff) && !o.restricted()).cloned()
    };
    // (single floats, duration - (now - start). Two that end in one frame are equal there, and the one in force stays: a
    // wound of 5 s and one of 3 s put on 2 s later)
    let left_of = |o: &Rc<Eff>| if o.duration.get() < 0.0 { -1.0 } else { (o.duration.get() as f32 - (w.now.get() as f32 - o.start.get() as f32)) as f64 };
    let mut best: Option<Rc<Eff>> = None;
    let mut best_left = -1.0;
    let mut period_left = -1.0;
    let mut best_level = match mode {
        Some(0) => -1.0,
        Some(1) => 1e9,
        _ => 0.0,
    };
    if let Some(c) = &cur {
        if !(removing && Rc::ptr_eq(c, eff)) {
            best = Some(c.clone());
            best_level = c.spec.level.get();
            best_left = left_of(c);
        }
        period_left = if Rc::ptr_eq(c, eff) { handed } else { w.timer_left(c.ptimer().as_ref()) };
    }
    for o in &same {
        let level = o.spec.level.get();
        let better = if mode == Some(0) { level > best_level } else { mode == Some(1) && level < best_level };
        let left = left_of(o);
        if better || (left > best_left && level == best_level) {
            if removing && Rc::ptr_eq(o, eff) {
                continue;
            }
            best = Some(o.clone());
            best_level = level;
            best_left = left;
        }
    }
    let keep_out = |o: &Rc<Eff>| inhibit(w, o, INHIBIT_LEVEL, true);
    let Some(best) = best else { return };
    let best_is_cur = cur.as_ref().map_or(false, |c| Rc::ptr_eq(c, &best));
    if !best_is_cur {
        if best.watched.get() == Watched::No {
            if Rc::ptr_eq(&best, eff) && !eff.settled.get() {
                best.watched.set(Watched::AtItsComponent);
            } else {
                best.watched.set(Watched::Later);
                let weak = Rc::downgrade(&best);
                best.removal_binds.borrow_mut().push(Rc::new(move |w: &World, _early: bool| {
                    if let Some(e) = weak.upgrade() {
                        level_restrict(w, &e, true, e.handed.get());
                    }
                }));
            }
        }
        // the new best loses the LEVEL reason alone: one that its tags or the phase hold too stays out of force. An effect
        // being added has no reason yet, so it goes in force at once, and the add's verdict puts it out again: a debuff added
        // to a unit out of combat (its TargetTagRequirements: Combat.InCombat) is in force for that moment: its tags are
        // granted and their watchers told. So an Armor Sunder on a dead unit still reaches Vladimir's shred watcher
        // (GA_Vladimir19_Passive "EnemyShredded").
        inhibit(w, &best, INHIBIT_LEVEL, false);
        let pt = best.ptimer();
        if period_left > 0.0
            && best.period.get() > 0.0
            && !best.removed.get()
            && pt.as_ref().map_or(false, |t| !t.dead.get())
            && fd(&best.spec.defn, n!("PeriodicInhibitionPolicy")).i() == 1
        {
            set_period_timer(w, &best, period_left);
        }
        if let Some(c) = &cur {
            keep_out(c);
        }
    }
    if !removing && !Rc::ptr_eq(eff, &best) {
        keep_out(eff);
    }
}

/// An effect is held or let go by hand (a damage's rider): the default reason, whatever set it before (a release puts the
/// effect in force also when its own ongoing tag requirement is unmet).
pub fn hold_effect(w: &World, eff: &Rc<Eff>, held: bool) {
    inhibit(w, eff, INHIBIT_DEFAULT, held);
}

/// TFTRestrictToPhaseGameplayEffectComponent's own test: the round's phase among its ActivePhases, and its TimeIntoPhase
/// reached.
fn phase_verdict(w: &World, comp: &ObjRef, spec: &Rc<SpecN>) -> bool {
    let phase = w.phase.get();
    (0..64).contains(&phase) && (comp.get_n(n!("ActivePhases")).i() >> phase) & 1 != 0 && phase_time_left(w, comp, spec) <= 0.0
}

/// The phase reason as the round's phase leaves it, with nothing told (a fight's setup, a match's restore:
/// World::set_phase_quiet); the switch follows with AscN::tags_changed.
pub fn phase_quiet(w: &World, eff: &Rc<Eff>) {
    for comp in eff.spec.comps().iter().filter(|c| c.cls == n!("TFTRestrictToPhaseGameplayEffectComponent")) {
        let on = phase_verdict(w, comp, &eff.spec);
        let r = eff.reasons.get();
        eff.reasons.set(if on { r & !INHIBIT_PHASE } else { r | INHIBIT_PHASE });
        if !on {
            phase_wait(w, comp, eff);
        }
    }
}

/// The phase "none": LastPhaseBeforeUnapply's default
const PHASE_NONE: i64 = 14;

/// The seconds left until the round has been in its phase for a phase component's TimeIntoPhase (a scalable float at the
/// effect's level), 0 when it has.
fn phase_time_left(w: &World, comp: &ObjRef, spec: &Rc<SpecN>) -> f64 {
    let tip = comp.get_n(n!("TimeIntoPhase"));
    let wait = if tip.truthy() { scalable(w, &tip, spec.level.get()) } else { 0.0 };
    let left = w.phase_start.get() + wait - w.now.get();
    if wait <= 0.0 || left <= 1e-9 {
        0.0
    } else {
        left
    }
}

/// The wait for TimeIntoPhase in an active phase: a timer for the time left, which asks the verdict again and lifts the
/// phase reason. It goes with the effect.
fn phase_wait(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    let phase = w.phase.get();
    let left = phase_time_left(w, comp, &eff.spec);
    if !(0..64).contains(&phase) || (comp.get_n(n!("ActivePhases")).i() >> phase) & 1 == 0 || left <= 0.0 {
        return;
    }
    let (weak, comp) = (Rc::downgrade(eff), comp.clone());
    let t = w.set_timer(
        left,
        Box::new(move |w: &World| {
            if let Some(e) = weak.upgrade() {
                if !e.removed.get() && phase_verdict(w, &comp, &e.spec) {
                    inhibit(w, &e, INHIBIT_PHASE, false);
                }
            }
        }),
        0.0,
    );
    // its name for the order of tied timers (World::pop_tied): the first number it changes (the twelve units of Ascension
    // come into force at one instant)
    let first = eff.spec.defn.get(&n!("Modifiers")).map(|m| m.items()).unwrap_or_default().first().and_then(|m| m.get(n!("Attribute")).get(n!("AttributeName")).name());
    let what = first.map_or(n!("in force"), |a| Name::new(&format!("{}{}", crate::world::ATTRIBUTE_RUN, a.as_str())));
    *t.key.borrow_mut() = Some((eff.target.owner_key(), what));
    eff.timers.borrow_mut().push(t);
}

/// What an effect in force moves first, and how much, when the phase just entered puts it out of force and does not take it off
/// (phase_told, `left` the old phase): the first attribute of its modifiers and its size on it. None for the others.
pub fn put_out_of_force(w: &World, eff: &Eff, left: i64) -> Option<(Name, f64)> {
    let comps = eff.spec.comps();
    let comp = comps.iter().find(|c| c.cls == n!("TFTRestrictToPhaseGameplayEffectComponent"))?;
    let last = comp.get(n!("LastPhaseBeforeUnapply")).map_or(PHASE_NONE, |v| v.i());
    if eff.inhibited.get() || left >= last || phase_verdict(w, comp, &eff.spec) {
        return None;
    }
    let (i, attr) = eff.spec.mods().iter().enumerate().find_map(|(i, m)| Some((i, m.on(&eff.target)?)))?;
    Some((attr, stacked_size(eff, i, eff.spec.mods()[i].op).unwrap_or(0.0).abs()))
}

/// The phase component is told the phase LEFT: in force while its verdict holds; else held by the phase reason, and gone
/// when the phase left is LastPhaseBeforeUnapply or a later one.
fn phase_told(w: &World, comp: &ObjRef, eff: &Rc<Eff>, left: i64) {
    if eff.removed.get() {
        return;
    }
    if phase_verdict(w, comp, &eff.spec) {
        inhibit(w, eff, INHIBIT_PHASE, false);
        return;
    }
    inhibit(w, eff, INHIBIT_PHASE, true);
    let last = comp.get(n!("LastPhaseBeforeUnapply")).map_or(PHASE_NONE, |v| v.i());
    if left == PHASE_NONE || left < last {
        phase_wait(w, comp, eff);
    } else {
        remove_effect(w, eff, false);
    }
}

/// A TFTRestrictToPhaseGameplayEffectComponent is added: the effect listens to each active phase being entered (the verdict
/// for the new phase) and to each active phase being left, to LastPhaseBeforeUnapply being left and, when
/// LastPhaseBeforeUnapply is not after it, to the phase it is added in (only when the new phase is not active). The round's
/// change tells each list last bound first (old state, new state; World::set_phase).
/// Both hand on the OLD state. When the verdict fails and the phase LEFT is not None and is LastPhaseBeforeUnapply or a
/// later one, the effect goes with all its stacks. So LastPhaseBeforeUnapply is the last phase the effect lives through:
/// Titan's Resolve's stacks (active 9 to 12, last 12) go as 12 is left, whatever comes next.
fn restrict_phase_applied(w: &World, comp: &ObjRef, _spec: &Rc<SpecN>, _target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let Some(eff) = eff else { return };
    let active = comp.get_n(n!("ActivePhases")).i();
    let last = comp.get(n!("LastPhaseBeforeUnapply")).map_or(PHASE_NONE, |v| v.i());
    let on = move |p: i64| (0..64).contains(&p) && (active >> p) & 1 != 0;
    let (weak, held) = (Rc::downgrade(eff), comp.clone());
    let entered: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, old: i64, _new: i64| {
        if let Some(e) = weak.upgrade() {
            phase_told(w, &held, &e, old);
        }
    });
    let (weak, held) = (Rc::downgrade(eff), comp.clone());
    let exited: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, old: i64, new: i64| {
        if let Some(e) = weak.upgrade().filter(|_| !on(new)) {
            phase_told(w, &held, &e, old);
        }
    });
    let mut exits: Vec<i64> = (0..64).filter(|&p| on(p)).collect();
    if last != PHASE_NONE && !exits.contains(&last) {
        exits.push(last);
    }
    let now = w.phase.get();
    if last <= now && now != PHASE_NONE && !exits.contains(&now) {
        exits.push(now);
    }
    let enters: Vec<i64> = (0..64).filter(|&p| on(p)).map(|p| crate::world::DELEGATE_PHASE_ENTERED + p).collect();
    let exits: Vec<i64> = exits.into_iter().map(|p| crate::world::DELEGATE_PHASE_EXITED + p).collect();
    enters.iter().for_each(|&d| w.listen_phase(d, &entered));
    exits.iter().for_each(|&d| w.listen_phase(d, &exited));
    eff.phase_binds.borrow_mut().extend([(enters, entered), (exits, exited)]);
    if !phase_verdict(w, comp, &eff.spec) {
        phase_wait(w, comp, eff);
        inhibit(w, eff, INHIBIT_PHASE, true);
    }
}

/// The two phase components' bindings go with the effect.
fn phase_binds_removed(w: &World, _comp: &ObjRef, eff: &Rc<Eff>) {
    let binds: Vec<_> = eff.phase_binds.borrow_mut().drain(..).collect();
    for (on, f) in binds {
        w.unlisten_phases(&on, &f);
    }
}

/// The phases of a TFTUnapplyOnPhaseChangeGameplayEffectComponent for an image whose sets are empty: (effect,
/// UnapplyWhenEntering, UnapplyWhenLeaving).
const UNAPPLY_PHASES_191: [(&str, &[i64], &[i64]); 10] = [
    ("GE_GuinsoosRageblade_StackingAS_C", &[], &[12]),
    ("GE_Artifact_LichBane_ProcVFX_C", &[], &[12]),
    ("GE_BaronsLair_C", &[], &[12]),
    ("GE_KDA19_4StarLevelUp_C", &[], &[12]),
    ("GE_OvertimeBuffCCImmune_C", &[], &[9]),
    ("GE_Mundo19_3StarActiveSpell_C", &[], &[9]),
    ("GE_Artifact_EternalPact_Shield_C", &[], &[9]),
    ("GE_Artifact_EternalPact_AllyDeath_C", &[], &[9]),
    ("GE_Mundo19_GrantHitByBriefcaseTag_C", &[12], &[]),
    ("GE_Mundo19_Give3StarSpellGA_C", &[8], &[]),
];

/// A TFTUnapplyOnPhaseChangeGameplayEffectComponent is added: the effect listens to each phase of UnapplyWhenEntering being
/// entered and to each phase of UnapplyWhenLeaving being left. Told, it does its work only while the effect is in force: the
/// effect goes out of force for the plain reason, which nothing lifts again, and with bRemoveOnUnapply it is removed with
/// all its stacks. An effect out of force at that moment stays, stacks and all. Unbound at the removal.
fn unapply_on_phase_change_applied(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, _target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let Some(eff) = eff else { return };
    let phases = |key: Name| -> Vec<i64> { comp.get_n(key).items().iter().map(|p| p.i()).collect() };
    let (mut entering, mut leaving) = (phases(n!("UnapplyWhenEntering")), phases(n!("UnapplyWhenLeaving")));
    if entering.is_empty() && leaving.is_empty() {
        if let Some((_, e, l)) = UNAPPLY_PHASES_191.iter().find(|x| x.0 == spec.cls.as_str()) {
            (entering, leaving) = (e.to_vec(), l.to_vec());
        }
    }
    let remove = comp.get_n(n!("bRemoveOnUnapply")).truthy();
    let weak = Rc::downgrade(eff);
    let told: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, _old: i64, _new: i64| {
        let Some(e) = weak.upgrade() else { return };
        if e.removed.get() || e.inhibited.get() {
            return;
        }
        hold_effect(w, &e, true);
        if remove {
            remove_effect(w, &e, false);
        }
    });
    let on: Vec<i64> = entering.into_iter().map(|p| crate::world::DELEGATE_PHASE_ENTERED + p).chain(leaving.into_iter().map(|p| crate::world::DELEGATE_PHASE_EXITED + p)).collect();
    on.iter().for_each(|&d| w.listen_phase(d, &told));
    eff.phase_binds.borrow_mut().push((on, told));
}

/// Whether the effect belongs out of force as things stand: a run-time effect of a TFTModifierEffectComponent with its
/// parent; else one of its reasons, the default one worked out from its ongoing requirements when it has any.
pub fn inhibited_now(_w: &World, eff: &Rc<Eff>) -> bool {
    if let Some(p) = eff.parent.borrow().as_ref().and_then(|p| p.upgrade()) {
        return p.inhibited.get() || p.removed.get();
    }
    let others = eff.reasons.get() & !INHIBIT_DEFAULT != 0;
    others || !ongoing_met(eff) || (!watches_tags(eff) && eff.reasons.get() != 0)
}

/// The target holds what the effect's OngoingTagRequirements ask.
fn ongoing_met(eff: &Rc<Eff>) -> bool {
    eff.spec.requirements(REQ_ONGOING).met(&eff.target.tags)
}

/// The effect has ongoing or removal requirements: its TargetTagRequirements component watches their tags.
fn watches_tags(eff: &Rc<Eff>) -> bool {
    [REQ_ONGOING, REQ_REMOVAL].iter().any(|&which| !eff.spec.requirements(which).is_empty())
}

/// The effect listens to a new-or-removed event for each tag of its Ongoing and Removal requirements and is looked at again
/// when one fires (on_tag_changed): a change of any other tag looks at nothing. An Armor Sunder added to a dead unit
/// (Ongoing: Combat.InCombat) is in force while it is added (level restriction), and its Debuff.Sunder reaches Vladimir's
/// shred watcher before the add ends it.
fn bind_requirements(eff: &Rc<Eff>) {
    let mut tags: Vec<Name> = Vec::new();
    for which in [REQ_ONGOING, REQ_REMOVAL] {
        for t in eff.spec.requirements(which).asked() {
            if !tags.contains(&t) {
                tags.push(t);
            }
        }
    }
    if tags.is_empty() || eff.tag_bind.borrow().is_some() {
        return;
    }
    let weak = Rc::downgrade(eff);
    let f: T::TagEvent = Rc::new(move |w: &World, _t: Name, _count: i64| {
        if let Some(e) = weak.upgrade() {
            on_tag_changed(w, &e);
        }
    });
    for t in &tags {
        eff.target.tags.listen(*t, T::TagKind::NewOrRemoved, &f);
    }
    *eff.tag_bind.borrow_mut() = Some((f, tags));
}

fn unbind_requirements(eff: &Eff) {
    if let Some((f, tags)) = eff.tag_bind.borrow_mut().take() {
        for t in tags {
            eff.target.tags.unlisten(t, T::TagKind::NewOrRemoved, &f);
        }
    }
}

/// A watched tag changed: the effect goes when its removal requirements are met; else the default reason is written at
/// every change of a watched tag, an ongoing or a removal one, by its ongoing requirements (it lifts what the add's verdict
/// or a rider set, too).
fn on_tag_changed(w: &World, eff: &Rc<Eff>) {
    if eff.removed.get() {
        return;
    }
    if removal_met(eff) {
        remove_effect(w, eff, false);
    } else {
        inhibit(w, eff, INHIBIT_DEFAULT, !ongoing_met(eff));
    }
}

pub fn removal_met(eff: &Rc<Eff>) -> bool {
    let req = eff.spec.requirements(REQ_REMOVAL);
    !req.is_empty() && req.met(&eff.target.tags)
}

pub fn periodic(w: &World, eff: &Rc<Eff>) {
    let _prof = crate::prof::enter(crate::n!("asc: periodic"));
    if eff.removed.get() || eff.inhibited.get() {
        return;
    }
    let _lock = eff.target.scope_lock();
    execute_stacked(w, &eff.spec, &eff.target, eff.stacks.get());
    chrono_component_periodic(w, eff);
    if eff.shield_tags.borrow().is_some() && !eff.removed.get() {
        shield_falloff(w, eff);
    }
    if !eff.children.borrow().is_empty() && !eff.removed.get() {
        modifier_component_periodic(w, eff);
    }
    for comp in eff.spec.comps().iter().filter(|c| c.cls == n!("TFTTargetEffectEffectComponent")) {
        if !eff.removed.get() {
            crate::target_effects::effect_period(w, comp, eff);
        }
    }
}

/// An active effect's modifiers and tags go onto its target.
pub fn turn_on(w: &World, eff: &Rc<Eff>) {
    let _prof = crate::prof::enter(crate::n!("asc: turn_on"));
    let spec = eff.spec.clone();
    let target = eff.target.clone();
    if eff.period.get() <= 0.0 {
        for (i, m) in spec.mods().iter().enumerate() {
            let (Some(name), Some(size)) = (m.on(&target), stacked_size(eff, i, m.op)) else {
                eff.mods.borrow_mut().push((m.attr.unwrap_or_else(|| crate::n!("")), -1, 0.0));
                continue;
            };
            if !target.has_attr(name) {
                target.attrs.borrow_mut().insert(name, [0.0, 0.0]);
            }
            target.mods.borrow_mut().entry(name).or_default().push((Some(eff.clone()), m.code, size));
            eff.mods.borrow_mut().push((name, m.code, size));
            target.recompute(w, name); // (noted: set_inhibited's batch)
        }
    } else {
        // a periodic effect's timer by its PeriodicInhibitionPolicy: 1 set anew, 2 with an execution at the next tick; 0 it
        // ran on
        let policy = fd(&spec.defn, n!("PeriodicInhibitionPolicy")).i();
        if policy == 1 || policy == 2 {
            if policy == 2 {
                let e2 = eff.clone();
                let t = w.set_timer_for_next_tick(Box::new(move |w: &World| periodic(w, &e2)));
                // (named as its period timer, as the on-application execution)
                *t.key.borrow_mut() = Some((eff.target.owner_key(), eff.spec.cls));
                t.rank.set(eff.handle);
            }
            set_period_timer(w, eff, eff.period.get());
        }
    }
    let mut tags = granted_tags(&spec.defn);
    tags.extend(spec.dynamic_granted.borrow().iter().copied());
    *eff.tags.borrow_mut() = tags.clone();
    for t in tags {
        target.tags.add1(w, t);
    }
    // the ability tags it blocks, after the granted tags (blocked_ability_tags)
    for t in blocked_ability_tags(&spec) {
        target.blocked.add1(w, t);
    }
}

pub fn turn_off(w: &World, eff: &Rc<Eff>) {
    let _prof = crate::prof::enter(crate::n!("asc: turn_off"));
    let target = eff.target.clone();
    // each modifier's attribute in the definition's order, told at once where no batch is open: at the removal of an
    // effect in force, an attribute with two modifiers twice
    if !std::mem::take(&mut *eff.mods.borrow_mut()).is_empty() {
        for name in eff.spec.mods().iter().filter_map(|m| m.on(&target)) {
            if let Some(list) = target.mods.borrow_mut().get_mut(&name) {
                take_mods(list, eff);
            }
            target.recompute(w, name);
        }
    }
    let tags: Vec<Name> = std::mem::take(&mut *eff.tags.borrow_mut());
    target.tags.remove_all(w, &tags);
    // the ability tags it blocked, after the granted tags (blocked_ability_tags)
    target.blocked.remove_all(w, &blocked_ability_tags(&eff.spec));
}

/// A duration effect's timer: it only asks (check_duration). The test is in FLOATS: the world clock cast to float, the
/// effect's start (the world time at its (re)start) and duration; it expires when start + duration < now or
/// |now - duration - start| <= 0.0001. Then its definition's StackExpirationPolicy: 0 ClearEntireStack (the last periodic
/// tick, then gone); 1 RemoveSingleStackAndRefreshDuration (one stack off, the last periodic tick only when it was the last
/// stack, the start refreshed); 2 RefreshDuration (refreshed only). Not expired, or refreshed: the timer is set again for
/// (start + duration) - now, in floats. Late in a match (the clock over 1,000 s) the float test can say "not yet" in the
/// frame the timer fires, and the effect lasts another frame or more.
/// Its name for the order of tied timers (World::pop_tied): (the target, the class + "!expire"). Timers due at the same
/// time run in the timer heap's order, which holds the whole lobby's timers (every board's).
pub fn arm_duration(w: &World, eff: &Rc<Eff>, after: f64) -> Rc<crate::world::Timer> {
    let e2 = eff.clone();
    let t = w.set_timer(after, Box::new(move |w: &World| check_duration(w, &e2)), 0.0);
    *t.key.borrow_mut() = Some((eff.target.owner_key(), Name::new(&format!("{}{}", eff.spec.cls.as_str(), crate::world::EXPIRE_SUFFIX))));
    // its effect, to pair it with that effect's own period timer when the two are due together (World::pop_tied)
    t.rank.set(eff.handle);
    t
}

/// How often the duration check ran, answered "expired" and answered "not yet" (all threads).
pub static DURATION_CHECKS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

pub fn check_duration(w: &World, eff: &Rc<Eff>) {
    if eff.removed.get() {
        return;
    }
    let dur = eff.duration.get() as f32;
    if !(dur > 0.0) {
        return;
    }
    let _lock = eff.target.scope_lock();
    let current = w.now.get() as f32;
    let start = eff.start.get() as f32;
    let expired = dur + start < current || ((current - dur) - start).abs() <= 0.0001f32;
    // a timer calls this, not a script: it is noted by hand
    crate::vm::note_live("code", "FActiveGameplayEffectsContainer::CheckDuration");
    DURATION_CHECKS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    DURATION_CHECKS[if expired { 1 } else { 2 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    w.part::<crate::world::TickOrder>("tick order").not_over.set(!expired);
    if expired {
        let policy = fnum(&eff.spec.defn, n!("StackExpirationPolicy"), 0.0) as i64;
        // when the effect goes (policy 0, ClearEntireStack; policy 1, RemoveSingleStackAndRefreshDuration, with one stack
        // left) and it has a period timer with at most 0.0001 s left, and the effect is not inhibited: its period runs once
        // more here, before the removal and before the period timer would; then the period timer is cleared.
        // GE_Mundo19_ActiveHealPerSecond_C (period 1 s, duration 5 s) so runs and goes in one run, before
        // GE_Mundo19_ActiveSpell_C's expiry.
        if policy == 0 || (policy == 1 && eff.stacks.get() <= 1) {
            if let Some(pt) = eff.ptimer().filter(|t| !t.dead.get()) {
                if (w.timer_left(Some(&pt)) as f32) <= 0.0001f32 && !eff.inhibited.get() {
                    periodic(w, eff);
                    if eff.removed.get() {
                        return;
                    }
                }
                pt.dead.set(true);
            }
        }
        match policy {
            1 => {
                if eff.stacks.get() <= 1 {
                    remove_effect(w, eff, true);
                    return;
                }
                let old = eff.stacks.get();
                eff.stacks.set(old - 1);
                stacks_told(w, eff, old);
                eff.start.set(w.now.get());
            }
            2 => eff.start.set(w.now.get()),
            _ => {
                remove_effect(w, eff, true);
                return;
            }
        }
    }
    // set again for the rest (a rate <= 0 would clear Unreal's timer: never here, the rest is over 1e-4 or a refresh's
    // whole duration)
    let rest = (dur + eff.start.get() as f32) - current;
    if rest > 0.0 {
        let t = arm_duration(w, eff, rest as f64);
        let mut ts = eff.timers.borrow_mut();
        if ts.is_empty() {
            ts.push(t);
        } else {
            ts[0] = t;
        }
    }
}

/// Another level than the effect's: its magnitudes worked out again and written; then each ability it granted takes the
/// level too.
pub fn set_effect_level(w: &World, eff: &Rc<Eff>, level: i64) {
    if eff.removed.get() {
        return;
    }
    if eff.spec.level.get() != level as f64 {
        eff.spec.level.set(level as f64);
        eff.target.world_update_effect(w, eff);
    }
    let granted: Vec<Rc<AbilitySpec>> = eff.granted.borrow().clone();
    for ab in granted {
        if ab.level.get() != level {
            eff.target.set_ability_level(w, &ab, level);
        }
    }
}

/// An active effect goes.
pub fn remove_effect(w: &World, eff: &Rc<Eff>, expired: bool) {
    if eff.removed.get() {
        return;
    }
    if let Some(pt) = eff.ptimer() {
        if !pt.dead.get() {
            if expired {
                if w.timer_left(Some(&pt)) <= 1e-4 && !eff.inhibited.get() {
                    periodic(w, eff);
                    if eff.removed.get() {
                        return;
                    }
                }
            } else {
                eff.handed.set(w.timer_left(Some(&pt)));
            }
        }
    }
    eff.removed.set(true);
    // the event stream's effect removed
    crate::events::emit(|| crate::events::Ev::new(w.now.get(), eff.target.owner_key().as_str(), crate::events::REMOVED, eff.spec.cls.as_str(), 0.0, 0.0, ""));
    for t in eff.timers.borrow().iter() {
        t.dead.set(true);
    }
    unregister_captures(eff);
    unregister_calcs(w, eff);
    let target = eff.target.clone();
    // with the container not locked before it the effect leaves the array by a swap after its listeners: the last effect
    // takes its place, which is the order every later walk of the container sees (the shields' list, queries). Under a lock
    // its place stays, passed over by every lookup, until the outermost release (ScopeLock). Here it is out of the list at
    // once, its place kept (open_place).
    let alone = target.scope.get() == 0;
    let lock = target.scope_lock();
    let place = target.open_place(eff.handle);
    if !eff.inhibited.get() {
        turn_off(w, eff);
    }
    // the effect's modifiers and tags go (skipped when inhibited), then its own list of removal listeners is
    // told from its last entry to its first; its place in the array is closed only after that.
    // AbilityTask_WaitGameplayEffectRemoved binds to this list (natives_gas.rs WaitEffectRemoved), so its OnRemoved runs
    // here, inside the removal, in the frame of the removal. An entry unbound while the list is told is not called (the
    // task has ended: its fire is mute). The components bound to the same list at the effect's add, in the definition's
    // order: so a task, bound later, hears first, and among the components the LAST of the definition does its work first,
    // the shield, the granted abilities and the level restriction each at its own place.
    let binds: Vec<Rc<dyn Fn(&World, bool)>> = std::mem::take(&mut *eff.removal_binds.borrow_mut());
    for f in binds.iter().rev() {
        f(w, !expired);
    }
    let comps = eff.spec.comps();
    for comp in comps.iter().take(eff.bound.get()).rev() {
        component_gone(w, comp, eff, expired);
    }
    unbind_requirements(eff); // (requirements that stand in the definition alone)
    if alone && place.is_some() {
        target.settle_places(place);
    }
    drop(lock);
    if w.logging() {
        let (u, e) = (target.owner_key(), eff.spec.cls);
        w.emit("effect_off", || serde_json::json!({"unit": u.as_str(), "effect": e.as_str()}));
    }
}

/// Every removal by tags or a query: inside one lock from the newest effect to the oldest, those that `fit` when their turn
/// comes lose `stacks` (-1: all). How many fitted.
pub fn remove_matching(w: &World, asc: &Rc<AscN>, stacks: i64, fits: &dyn Fn(&Rc<Eff>) -> bool) -> i64 {
    let _lock = asc.scope_lock();
    let effs: Vec<Rc<Eff>> = asc.effects.borrow().values().rev().cloned().collect();
    let mut n = 0;
    for eff in effs {
        if !eff.removed.get() && fits(&eff) {
            asc.remove_effect(w, eff.handle, stacks);
            n += 1;
        }
    }
    n
}

/// An "asset tags" query's tags of an active effect: the definition's asset tags and the spec's own.
pub fn all_asset_tags(eff: &Eff) -> Vec<Name> {
    let mut t = asset_tags(&eff.spec.defn);
    t.extend(eff.spec.dynamic_tags.borrow().iter().copied());
    t
}

/// A "granted tags" query's tags (wider than its name): the asset tags and the granted ones, the definition's and the spec's
/// own.
pub fn all_tags(eff: &Eff) -> Vec<Name> {
    let mut t = all_asset_tags(eff);
    t.extend(granted_tags(&eff.spec.defn));
    t.extend(eff.spec.dynamic_granted.borrow().iter().copied());
    t
}

/// One component's work at its effect's removal.
fn component_gone(w: &World, comp: &ObjRef, eff: &Rc<Eff>, expired: bool) {
    let target = &eff.target;
    let cls = comp.cls;
    if cls == n!("TFTShieldEffectComponent") {
        // (a refused shield bound nothing: shield_component. What is left of it comes off the attribute, whatever that leaves:
        // nothing keeps it at 0 or more, and after several shields the single floats' rounding stays in it, 0.00195 or
        // -0.00012, into the next fights)
        if eff.shield_tags.borrow().is_none() {
            return;
        }
        if eff.shield.get() != 0.0 {
            target.set_base(w, n!("Shield"), f32r(target.base(n!("Shield")) - eff.shield.get()));
            eff.shield.set(0.0);
        }
        // (one that ran out is told so first; both with the shield's ShieldingTags alone)
        let tags = T::names(&comp.get_n(n!("ShieldApplication")).get(n!("ShieldingTags")));
        if expired {
            tell_w(w, target, "shield off", &Heard::ShieldOff(ShieldEnd::Expired, &tags));
        }
        tell_w(w, target, "shield off", &Heard::ShieldOff(ShieldEnd::Removed, &tags));
    } else if cls == n!("TFTRestrictOnCombatStateEffectComponent") {
        w.part::<CombatWatchers>("combat watchers").close(); // (its binding goes with the effect)
    } else if cls == n!("TFTStoredHealthEffectComponent") {
        take_stored_health(w, eff);
    } else if cls == n!("TFTAbilitiesEffectComponent") || cls == n!("AbilitiesGameplayEffectComponent") {
        take_component_abilities(w, eff);
    } else if cls == n!("TargetTagRequirementsGameplayEffectComponent") {
        unbind_requirements(eff);
    } else if cls == n!("TFTSetLevelToTagCountEffectComponent") {
        unbind_level_by_tag(eff);
    } else if cls == n!("AdditionalEffectsGameplayEffectComponent") {
        additional_effects_at_end(w, comp, eff, expired);
    } else if cls == n!("TFTTargetEffectEffectComponent") {
        crate::target_effects::effect_out_of_force(w, eff);
    } else if cls == n!("TFTLevelRestrictEffectComponent") {
        if eff.watched.get() == Watched::AtItsComponent {
            level_restrict(w, eff, true, eff.handed.get());
        }
    } else {
        on_removed(w, comp, eff);
    }
}

/// An effect's instant work: its modifiers change base values, its components act.
pub fn execute(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>) {
    execute_stacked(w, spec, target, spec.stacks.get());
}

/// ... a modifier counts once for each of the `stacks` the effect is applied with when its definition factors them in, as a
/// lasting one's does (stacked_size). High Rolling's Stack goes up by the gold it pays.
fn execute_stacked(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>, stacks: i64) {
    let _prof = crate::prof::enter(crate::n!("asc: execute"));
    // every modifier's number is worked out before the first is put on (one that can not be is 0), then each in turn, when
    // the effect's source and target tags meet its SourceTags and TargetTags
    let mods = spec.mods();
    let sizes: Vec<f64> = mods.iter().map(|m| magnitude(w, &m.magnitude, spec, Some(target)).unwrap_or(0.0)).collect();
    for (m, mag) in mods.iter().zip(sizes) {
        let Some(name) = m.on(target) else { continue };
        if !m.tags.as_ref().is_none_or(|t| t.met(EvalTags { source: spec.source.as_ref(), target: Some(target), spec: Some(spec) })) {
            continue;
        }
        let mag = if stacks != 1 && factors_stacks(&spec.defn) { stacked_magnitude(mag, stacks, m.op) } else { mag };
        put_on_base(w, target, name, m.op, mag);
    }
    executions(w, spec, target);
    for comp in spec.components() {
        let f = w.execute.borrow().get(&comp.cls).copied();
        if let Some(f) = f {
            f(w, &comp, spec, target);
        }
    }
}

/// One executed modifier on an attribute's base value.
fn put_on_base(w: &World, target: &Rc<AscN>, name: Name, op: i64, mag: f64) {
    let base = target.base(name);
    let mut new = match op {
        0 | 7 => base + mag,
        1 | 6 => base * mag,
        2 => {
            if mag != 0.0 {
                base / mag
            } else {
                base
            }
        }
        3 => mag,
        4 => pmin(base, mag),
        5 => pmax(base, mag),
        _ => base,
    };
    if name == n!("Mana") {
        new = pmin(pmax(new, 0.0), target.value_or(n!("ManaMax"), new));
    }
    target.set_base(w, name, f32r(new));
}

pub fn on_applied(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let _prof = crate::prof::enter(crate::n!("asc: on_applied"));
    let f = w.applied.borrow().get(&comp.cls).copied();
    if let Some(f) = f {
        f(w, comp, spec, target, eff);
    } else if !w.execute.borrow().contains_key(&comp.cls) && !w.passive_components.borrow().contains(&comp.cls) {
        w.count_missing(&format!("effect component {}", comp.cls));
    }
}

pub fn on_removed(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    let _prof = crate::prof::enter(crate::n!("asc: on_removed"));
    let f = w.removed.borrow().get(&comp.cls).copied();
    if let Some(f) = f {
        f(w, comp, eff);
    }
}

/// A total spread over an effect's ticks (damage step 1): 1 / (ticks), or 1.
fn split_of(w: &World, comp_flag: bool, spec: &Rc<SpecN>, target: &Rc<AscN>) -> f64 {
    if !comp_flag {
        return 1.0;
    }
    if fnum(&spec.defn, n!("DurationPolicy"), INSTANT as f64) as i64 != HAS_DURATION {
        // a duration is 0 for an instant effect and -1 for an infinite one, and only one above 0 is split: Karma's tether
        // tick (instant, with a period of 0.25 and a duration magnitude of 1.5) deals its damage whole
        return 1.0;
    }
    let period = scalable(w, &fd(&spec.defn, n!("Period")), spec.level.get());
    // the spec's duration is its policy's: instant 0, infinite -1, only a timed effect asks its magnitude
    let policy = fnum(&spec.defn, n!("DurationPolicy"), INSTANT as f64) as i64;
    let duration = match spec.duration.get() {
        Some(d) => d,
        None if policy == HAS_DURATION => duration_magnitude(w, spec, Some(target)).unwrap_or(0.0),
        None => {
            if policy == INSTANT {
                0.0
            } else {
                -1.0
            }
        }
    };
    if period > 0.0 && duration > 0.0 {
        let on_app = match spec.defn.get(&n!("bExecutePeriodicEffectOnApplication")) {
            None => true,
            Some(v) => v.truthy(),
        };
        // duration / period in single precision, cut to a whole number: 0.5f / 0.1f is 5.0 (4.99999992 in doubles, cut to 4).
        // GE_Briar19_Heal (0.5 s, period 0.1, on application): 6 ticks of HealthCalc1 / 6.
        let ticks = ((duration as f32) / (period as f32)).trunc() as f64;
        return f32r(1.0 / (ticks + if on_app { 1.0 } else { 0.0 }));
    }
    1.0
}

/// The kinds of the damage code's dice (each draw's low 24 bits / 16777215 held against a chance): a damage crit, a dodge,
/// a heal crit, a shield crit.
pub const DRAW_DAMAGE_CRIT: u64 = 0;
pub const DRAW_DODGE: u64 = 1;
pub const DRAW_HEAL_CRIT: u64 = 2;
pub const DRAW_SHIELD_CRIT: u64 = 3;
/// TFTPickRandomNTargetRule's draw, keyed by the first candidate
pub const DRAW_PICK: u64 = 4;

/// One of the damage code's draws for a unit: when draws are given from outside, the unit's next one of the kind
/// (natives_kismet DrawScript), else the world's.
pub fn draw_of(w: &World, who: &Rc<AscN>, kind: u64) -> f32 {
    let script = w.part::<crate::natives_kismet::DrawScript>("draw script");
    let mut m = script.0.borrow_mut();
    let key = (who.owner_key(), kind);
    // a given queue (or, when all draws are given, any queue: an empty one is a missing draw, draw_audit.rs)
    if w.draw_strict.get() || m.contains_key(&key) {
        if let Some(d) = crate::draw_audit::take(w, "draw", key, m.get_mut(&key).map(|(l, u)| (&*l, u))) {
            // FE_DRAWS=1: each draw taken (stderr)
            static SHOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *SHOW.get_or_init(|| std::env::var("FE_DRAWS").is_ok()) {
                eprintln!("draw {:.3} {} kind {kind} = {}", w.now.get(), who.owner_key(), d);
            }
            return (d & 0xFF_FFFF) as f32 / 16_777_215.0f32;
        }
    }
    drop(m);
    tft_rng::tape::say("damage", || format!("{} kind {kind}", who.owner_key()));
    w.frand32()
}

/// An attacker with Omnivamp heals itself from the damage left after mitigation.
fn omnivamp(w: &World, source: &Rc<AscN>, post: f64) {
    // the native TFTOmnivampGameplayEffect (one heal, magnitude = the damage x the captured Omnivamp; tags
    // Heal.Specifier.Omnivamp, Heal.Source.Unit) is applied to the source itself at level 1, whatever its state; the heal's
    // own test asks for combat and life. The heal's credit effect comes inside.
    let mut d = IndexMap::default();
    d.insert(n!("DurationPolicy"), Value::Int(INSTANT));
    let spec = SpecN::with_defn(n!("TFTOmnivampGameplayEffect"), Rc::new(d), 1.0, Some(source.clone()), None);
    let s2 = source.clone();
    apply_native_instant(w, &spec, source, &|w: &World| {
        if !s2.tags.has(n!("Combat.InCombat")) || s2.tags.has(n!("Damage.Status.Dead")) {
            return;
        }
        let s3 = s2.clone();
        heal_step(
            w,
            Some(&s2),
            &s2,
            &move || f32r(f32r(s3.value(n!("Omnivamp"))) * post),
            vec![n!("Heal.Specifier.Omnivamp"), n!("Heal.Source.Unit")],
            0,
            n!("Omnivamp"),
        );
    });
}

/// An instant native effect whose execution the engine does in Rust (`run`): applied as apply_spec applies an instant
/// effect (its event bracket, the test of can_apply, then the execution, OnGameplayEffectAppliedToSelf on the target
/// and OnGameplayEffectAppliedToTarget on the source).
pub fn apply_native_instant(w: &World, spec: &Rc<SpecN>, target: &Rc<AscN>, run: &dyn Fn(&World)) {
    let at = crate::events::open(|| {
        let inst = spec.source.as_ref().map(|s| s.owner_key());
        crate::events::Ev::new(w.now.get(), target.owner_key().as_str(), crate::events::APPLIED, spec.cls.as_str(), crate::events::REFUSED, 0.0, inst.as_ref().map_or("", |n| n.as_str()))
    });
    let mut outcome = crate::events::REFUSED;
    if can_apply(w, spec, target) {
        outcome = crate::events::INSTANT;
        run(w);
        // the target's listeners, then the source's
        for f in target.heard_list("applied") {
            f(w, &Heard::Applied(spec, -1));
        }
        tell_applied_to(w, spec, target, -1);
    }
    crate::events::close(at, outcome, false);
}

/// A damage being worked out is a struct the scripts see: Damage, Tags, PreCritDamage, PreMitigatedDamage,
/// PostMitigatedDamage, PostApplyDamage, SourceASC, TargetASC, the multipliers, and the engine's own `spec` and `riders`
/// (effects registered to it).
pub fn inst_get(inst: &StructRef, key: Name) -> Value {
    inst.borrow().get(&key).cloned().unwrap_or(Value::None)
}

pub fn inst_set(inst: &StructRef, key: Name, v: Value) {
    inst.borrow_mut().insert(key, v);
}

/// The ability system a damage's SourceASC / TargetASC names.
pub fn inst_asc(inst: &StructRef, key: Name) -> Option<Rc<AscN>> {
    match inst_get(inst, key) {
        Value::Obj(o) => asc_of(&o),
        _ => None,
    }
}

fn riders_of(inst: &StructRef) -> Vec<Rc<Eff>> {
    inst_get(inst, n!("riders")).items().iter().filter_map(|v| v.as_ext().and_then(ext_as::<Eff>)).collect()
}

/// One damage application as the damage code worked it out: its nesting depth (1: the outermost damage), PreCritDamage,
/// PreMitigatedDamage, PostMitigatedDamage, PostApplyDamage (after the PreApply listeners, before shields), crit, dodged.
#[derive(Clone, Debug, Default)]
pub struct DamageSeen {
    pub depth: u32,
    pub pre_crit: f64,
    pub pre_mitigated: f64,
    pub post_mitigated: f64,
    pub applied: f64,
    pub crit: bool,
    pub dodged: bool,
}

thread_local! {
    /// Off (None) by default: damage_component writes nothing.
    pub static DAMAGE_PROBE: RefCell<Option<Vec<DamageSeen>>> = const { RefCell::new(None) };
    static DAMAGE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn probe(inst: &StructRef, dodged: bool) {
    DAMAGE_PROBE.with(|p| {
        if let Some(v) = p.borrow_mut().as_mut() {
            let g = |k: &str| inst_get(inst, Name::new(k)).f();
            v.push(DamageSeen {
                depth: DAMAGE_DEPTH.with(|d| d.get()),
                pre_crit: g("PreCritDamage"),
                pre_mitigated: g("PreMitigatedDamage"),
                post_mitigated: g("PostMitigatedDamage"),
                applied: g("PostApplyDamage"),
                crit: inst_get(inst, n!("WasCrit")).truthy(),
                dodged,
            });
        }
    });
}

/// TFTDamageEffectComponent's execution.
fn damage_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) {
    DAMAGE_DEPTH.with(|d| d.set(d.get() + 1));
    damage_component_inner(w, comp, spec, target);
    DAMAGE_DEPTH.with(|d| d.set(d.get() - 1));
}

fn damage_component_inner(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) {
    let source = spec.source.clone();
    if !comp.get_n(crate::n!("bAllowDamageOutOfCombat")).truthy() && !target.tags.has(n!("Combat.InCombat")) {
        return;
    }
    // without a source system or a source army (none for a pooled actor) nothing is dealt
    match &source {
        Some(s) if !crate::natives_more::pooled(&s.owner()) && crate::natives_board::army_of(w, &s.owner()).is_some() => {}
        _ => return,
    }
    if target.tags.has(n!("Combat.Status.InvulnerableToEnemies")) {
        if let Some(s) = &source {
            if s.owner_team() != target.owner_team() {
                return;
            }
        }
    }
    let split = split_of(w, comp.get_n(crate::n!("bDoTotalDamageOverDuration")).truthy(), spec, target);
    for app in comp.get_n(crate::n!("DamageApplications")).items() {
        let mut tags = T::names(&app.get(crate::n!("DamageTags")));
        tags.push(T::name_of(&app.get(crate::n!("DamageSource"))));
        tags.push(T::name_of(&app.get(crate::n!("DamageType"))));
        tags.push(T::name_of(&app.get(crate::n!("DamageCritCondition"))));
        let armor_mult = match &source {
            Some(s) if s.has_attr(n!("ArmorMultiplier")) => s.value_or(n!("ArmorMultiplier"), 1.0),
            _ => 1.0,
        };
        let mr_mult = match &source {
            Some(s) if s.has_attr(n!("MagicResistMultiplier")) => s.value_or(n!("MagicResistMultiplier"), 1.0),
            _ => 1.0,
        };
        let on_hit = spec.sbc(n!("Damage.SetByCaller.OnHitEffectivenessMultiplier"), 1.0);
        let mut f = IndexMap::default();
        f.insert(n!("Damage"), Value::Float(0.0));
        // the application's own tags alone: the spec's run-time asset tags are asked once, for PassInCritResult
        f.insert(n!("Tags"), T::container(tags.clone()));
        f.insert(n!("PreCritDamage"), Value::Float(0.0));
        f.insert(n!("PreMitigatedDamage"), Value::Float(0.0));
        f.insert(n!("PostMitigatedDamage"), Value::Float(0.0));
        f.insert(n!("PostApplyDamage"), Value::Float(0.0));
        f.insert(n!("SourceASC"), source.as_ref().map_or(Value::None, |s| Value::Obj(s.obj())));
        f.insert(n!("TargetASC"), Value::Obj(target.obj()));
        f.insert(n!("ArmorMultiplier"), Value::Float(armor_mult));
        f.insert(n!("MagicResistMultiplier"), Value::Float(mr_mult));
        f.insert(n!("OnHitEffectivenessMultiplier"), Value::Float(on_hit));
        f.insert(n!("spec"), Value::Ext(spec.clone()));
        f.insert(n!("riders"), Value::new_list(Vec::new()));
        let inst: StructRef = Rc::new(RefCell::new(f));
        if T::has(&tags, n!("Damage.Specifiers.CanBeDodged"), false) && draw_of(w, target, DRAW_DODGE) < (target.value(n!("DodgeChance")) as f32) {
            tags.push(n!("Damage.Result.WasDodged"));
            let mut t = T::names(&inst_get(&inst, n!("Tags")));
            t.push(n!("Damage.Result.WasDodged"));
            inst_set(&inst, n!("Tags"), T::container(t));
            notify(w, n!("Dodged"), &inst, None);
            probe(&inst, true);
            continue;
        }
        damage_steps(w, &app, spec, target, source.as_ref(), &inst, &mut tags, split, on_hit, armor_mult, mr_mult);
        probe(&inst, false);
        // held once more, then every effect registered to this damage goes
        ride(w, &inst, true);
        for eff in riders_of(&inst) {
            remove_effect(w, &eff, false);
        }
        inst_set(&inst, n!("riders"), Value::new_list(Vec::new()));
    }
}

/// The effects registered to a damage are all held or all let go.
pub fn ride(w: &World, inst: &StructRef, held: bool) {
    let _prof = crate::prof::enter(crate::n!("asc: ride"));
    for eff in riders_of(inst) {
        hold_effect(w, &eff, held);
    }
}

#[allow(clippy::too_many_arguments)]
fn damage_steps(
    w: &World,
    app: &Value,
    spec: &Rc<SpecN>,
    target: &Rc<AscN>,
    source: Option<&Rc<AscN>>,
    inst: &StructRef,
    tags: &mut Vec<Name>,
    split: f64,
    on_hit: f64,
    armor_mult: f64,
    mr_mult: f64,
) {
    let has = |tags: &Vec<Name>, t: Name| T::has(tags, t, false);
    let dmg_now = |inst: &StructRef| inst_get(inst, n!("Damage")).f();
    notify(w, n!("PreCalculation"), inst, None);
    ride(w, inst, false);
    let mut dmg = combine(w, &app.get(crate::n!("DamageCalculation")), spec, Some(target));
    if has(tags, n!("Damage.Specifiers.OnHitDamage")) {
        dmg = f32r(dmg * on_hit);
    }
    dmg = f32r(dmg * split);
    let mut crit = false;
    let cond = T::name_of(&app.get(crate::n!("DamageCritCondition")));
    if cond == n!("Damage.CritCondition.Always") {
        crit = true;
    } else if cond == n!("Damage.CritCondition.RollAlways") {
        crit = match source {
            Some(s) => draw_of(w, s, DRAW_DAMAGE_CRIT) < s.value(n!("CritChance")) as f32,
            None => false,
        };
    } else if cond == n!("Damage.CritCondition.RollIfCanSpellCrit") {
        if let Some(s) = source {
            if s.tags.has(n!("Damage.Status.InherentSpellCrit")) || s.tags.has(n!("Damage.Status.CanSpellCrit")) {
                crit = draw_of(w, s, DRAW_DAMAGE_CRIT) < s.value(n!("CritChance")) as f32;
            }
        }
    } else if cond == n!("Damage.CritCondition.PassInCritResult") {
        crit = spec.dynamic_tags.borrow().contains(&n!("Damage.CritCondition.PassInCritResult"));
    }
    if crit {
        tags.push(n!("Damage.Result.WasCrit"));
        let mut t = T::names(&inst_get(inst, n!("Tags")));
        t.push(n!("Damage.Result.WasCrit"));
        inst_set(inst, n!("Tags"), T::container(t));
    }
    inst_set(inst, n!("PreCritDamage"), Value::Float(dmg));
    ride(w, inst, true);
    ride(w, inst, false);
    if crit {
        inst_set(inst, n!("WasCrit"), Value::Bool(true));
        dmg = f32r(dmg * f32r(source.map_or(1.0, |s| s.value_or(n!("CritDamage"), 1.0))));
    }
    if has(tags, n!("Damage.Source.Unit")) {
        if let Some(s) = source {
            dmg = f32r(dmg * f32r(s.value_or(n!("OutgoingDamageMultiplier"), 1.0)));
        }
    }
    inst_set(inst, n!("Damage"), Value::Float(dmg));
    inst_set(inst, n!("PreMitigatedDamage"), Value::Float(dmg));
    ride(w, inst, true);
    notify(w, n!("PreMitigation"), inst, None);
    ride(w, inst, false);
    dmg = dmg_now(inst);
    let (physical, magic, tru) = (has(tags, n!("Damage.Type.Physical")), has(tags, n!("Damage.Type.Magic")), has(tags, n!("Damage.Type.True")));
    let resist = if physical {
        f32r(armor_mult * target.value(n!("Armor")))
    } else if magic {
        f32r(mr_mult * target.value(n!("MagicResist")))
    } else {
        0.0
    };
    dmg = f32r(f32r(dmg * 100.0) / f32r(resist + 100.0));
    let m = target.value_or(n!("IncomingDamageMultiplier"), 1.0);
    if !(m < 1.0 && tru) {
        dmg = f32r(dmg * m);
    }
    if !tru {
        dmg = pmax(f32r(dmg - target.value(n!("FlatDamageBlock"))), 0.0);
    }
    inst_set(inst, n!("Damage"), Value::Float(dmg));
    inst_set(inst, n!("PostMitigatedDamage"), Value::Float(dmg));
    ride(w, inst, true);
    notify(w, n!("PreApply"), inst, None);
    ride(w, inst, false);
    dmg = dmg_now(inst);
    if !(dmg > f32r(0.0001)) {
        // a damage of nothing still fires its last two events and still credits its source (its totals are written unchanged):
        // only the Health change waits on the damage being above the threshold
        notify(w, n!("PostShield"), inst, None);
        inst_set(inst, n!("PostApplyDamage"), Value::Float(dmg));
        ride(w, inst, true);
        notify(w, n!("PostApply"), inst, Some(dmg));
        ride(w, inst, false);
        if let Some(s) = source {
            credit_damage(w, s, target, physical, magic, dmg);
        }
        return;
    }
    let track = if physical {
        Some(n!("PhysicalDamageMitigatedThisCombat"))
    } else if magic {
        Some(n!("MagicDamageMitigatedThisCombat"))
    } else {
        None
    };
    if let Some(track) = track {
        let pre = inst_get(inst, n!("PreMitigatedDamage")).f();
        target.set_base(w, track, f32r(target.base(track) + f32r(pre - dmg)));
    }
    if let Some(s) = source {
        if s.value_or(n!("Omnivamp"), 0.0) > 0.0001 && !has(tags, n!("Damage.Specifiers.DoNotApplyOmnivamp")) {
            omnivamp(w, s, dmg);
        }
    }
    let mut rest = dmg;
    let now = w.now.get();
    // every active effect with a shield component, so a shield whose amount is 0 is in it too; its turn takes
    // min(Shield.Magnitude, damage) and removes the effect when the magnitude left is below the threshold (Celestial
    // Blessing's zero GE_CelestialBlessing_HealShields_C go at the next hit)
    let mut shields: Vec<Rc<Eff>> = target.effects.borrow().values().filter(|e| !e.removed.get() && e.spec.comps().iter().any(|c| c.cls == n!("TFTShieldEffectComponent"))).cloned().collect();
    // the shields in the container's order, sorted by Unreal's IntroSort (ue_sort) with "a before b" when a's time left is
    // below b's, the time left in floats: duration - (now - start), an infinite one -1; then each takes damage in turn
    // while 0.0001 or more is left
    let nowf = now as f32;
    let key = |e: &Rc<Eff>| if e.duration.get() > 0.0 { e.duration.get() as f32 - (nowf - e.start.get() as f32) } else { -1.0f32 };
    crate::natives_board::ue_sort(&mut shields, |a, b| key(a) < key(b));
    for e in shields {
        if rest < f32r(0.0001) {
            break;
        }
        // (one that an earlier one's end took off is passed over)
        if e.removed.get() {
            continue;
        }
        let take = pmin(f32r(e.shield.get()), rest);
        e.shield.set(f32r(e.shield.get() - take));
        e.spec.set_by_caller.borrow_mut().insert(n!("Shield.Magnitude"), e.shield.get());
        target.set_base(w, n!("Shield"), f32r(target.base(n!("Shield")) - take));
        target.set_base(w, n!("DamageMitigatedByShieldsThisCombat"), f32r(target.base(n!("DamageMitigatedByShieldsThisCombat")) + take));
        rest = f32r(rest - take);
        // (what is left, under 0.0001, comes off with the effect; then, when the shield has tags, it is told as eaten up, with
        // its source and crit condition among them)
        if e.shield.get() < f32r(0.0001) {
            remove_effect(w, &e, false);
            let tags = e.spec.comps().iter().find(|c| c.cls == n!("TFTShieldEffectComponent")).map_or(Vec::new(), |c| shield_tags_of(&c.get_n(n!("ShieldApplication"))));
            if !tags.is_empty() {
                tell_w(w, target, "shield off", &Heard::ShieldOff(ShieldEnd::Destroyed, &tags));
            }
        }
    }
    inst_set(inst, n!("Damage"), Value::Float(rest));
    notify(w, n!("PostShield"), inst, None);
    if w.logging() {
        let (u, s, e) = (target.owner_key(), source.map(|s| s.owner_key()), spec.cls);
        w.emit("hit", || serde_json::json!({"unit": u.as_str(), "source": s.map(|x| x.as_str()), "damage": dmg, "crit": crit, "effect": e.as_str()}));
    }
    if rest > f32r(0.0001) {
        let health = target.value(n!("Health"));
        if has(tags, n!("Damage.Specifiers.NonLethal")) {
            rest = pmin(rest, pmax(f32r(health - 1.0), 0.0));
        }
        let owner = target.owner();
        owner.set(n!("LastDamagingActor"), source.map_or(Value::None, |s| Value::Obj(s.owner())));
        if let Some(s) = source {
            let key = s.owner_key();
            let hurt = owner.props().get(&n!("@hurt_by")).cloned();
            match hurt {
                Some(Value::List(l)) => {
                    if !l.borrow().iter().any(|x| matches!(x, Value::Str(k) if *k == key)) {
                        l.borrow_mut().push(Value::Str(key));
                    }
                }
                _ => owner.set(n!("@hurt_by"), Value::new_list(vec![Value::Str(key)])),
            }
        }
        target.set_base(w, n!("Health"), f32r(health - rest));
    }
    inst_set(inst, n!("PostApplyDamage"), Value::Float(dmg));
    ride(w, inst, true);
    notify(w, n!("PostApply"), inst, Some(dmg));
    ride(w, inst, false);
    // after a damage above 1 its riders are held and let go once more: the attributes they move are told twice (Evelynn's
    // GE_Evelynn19_MRIgnore)
    if dmg > 1.0 {
        ride(w, inst, true);
        ride(w, inst, false);
    }
    // the fight totals after the Health change and the PostApply events: credit_totals, then the armies'
    if let Some(s) = source {
        credit_damage(w, s, target, physical, magic, dmg);
    }
}

/// A damage's credit: the source's run-time effect adding the damage to its type's and its total DamageDealtThisCombat
/// (credit_totals), then the armies' DamageDealt / DamageTaken.
fn credit_damage(w: &World, s: &Rc<AscN>, target: &Rc<AscN>, physical: bool, magic: bool, dmg: f64) {
    let second = if physical {
        n!("PhysicalDamageDealtThisCombat")
    } else if magic {
        n!("MagicDamageDealtThisCombat")
    } else {
        n!("TrueDamageDealtThisCombat")
    };
    let tracked = credited_asc(w, s);
    credit_totals(w, &tracked, &[(second, dmg), (n!("TotalDamageDealtThisCombat"), dmg)]);
    // the armies: the source's (the context's instigator's, whoever that is) DamageDealtThisCombat only when it is not the
    // target's army, then the target's DamageTakenThisCombat always; each is written for a damage of 0 too
    let army = |a: &Rc<AscN>| crate::natives_board::army_of(w, &a.owner()).filter(|x| !crate::natives_more::pooled(x));
    let (src, tgt) = (army(s), army(target));
    let add = |army: &ObjRef, name: Name| {
        if let Some(x) = asc_of(army).filter(|x| x.has_attr(name)) {
            x.set_base(w, name, f32r(x.base(name) + dmg));
        }
    };
    if let Some(a) = src.as_ref().filter(|a| !tgt.as_ref().is_some_and(|b| Rc::ptr_eq(a, b))) {
        add(a, n!("DamageDealtThisCombat"));
    }
    if let Some(b) = &tgt {
        add(b, n!("DamageTakenThisCombat"));
    }
}

/// The damage events both sides can listen to. An event names a damage: the instance's own at that stage, or `named`.
pub fn notify(w: &World, stage: Name, inst: &StructRef, named: Option<f64>) {
    let _prof = crate::prof::enter(crate::n!("asc: notify"));
    let d = match named {
        Some(x) => Value::Float(x),
        None => inst_get(inst, n!("Damage")),
    };
    inst_set(inst, n!("Named"), d);
    let sides: [(Option<Rc<AscN>>, &'static str); 2] = [(inst_asc(inst, n!("SourceASC")), "deal"), (inst_asc(inst, n!("TargetASC")), "take")];
    for (asc, side) in sides {
        let Some(asc) = asc else { continue };
        asc.damage_listeners.side(side).broadcast(stage, |f| f(w, side, stage, inst)); // the source's list, then the target's
    }
}

/// TFTManaEffectComponent's execution. First, unless bAllowOutOfCombat: an actor target that is not in combat (in a running
/// fight's list, with Combat.InCombat on its system) gets nothing. Mana is written even when the add is 0 (a locked unit's
/// attack writes Mana 0 -> 0), and the unchanged write is heard (AscN::recompute).
fn mana_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) {
    if !comp.get_n(crate::n!("bAllowOutOfCombat")).truthy() && in_fight_list(target).is_some_and(|f| !f || !target.tags.has(n!("Combat.InCombat"))) {
        return;
    }
    let app = comp.get_n(crate::n!("ManaApplication"));
    let resource = T::name_of(&app.get(crate::n!("ManaResourceType")));
    let tr = target.resource.get();
    if resource != T::none() && !T::matches(tr, resource) && tr != resource {
        return;
    }
    if tr == n!("Mana.ResourceType.None") {
        return;
    }
    let mut amount = combine(w, &app.get(crate::n!("ManaCalculation")), spec, Some(target));
    amount = f32r(amount * split_of(w, comp.get_n(crate::n!("bDoTotalManaOverDuration")).truthy(), spec, target));
    let mut tags = T::names(&app.get(crate::n!("ManaTags")));
    tags.push(T::name_of(&app.get(crate::n!("ManaSource"))));
    if !T::has(&tags, n!("Mana.Specifiers.DoNotApplyMultiplier"), false) {
        amount = f32r(amount * target.value_or(n!("IncomingManaMultiplier"), 1.0));
    }
    let (mana, top) = (target.value(n!("Mana")), target.value(n!("ManaMax")));
    let add = pmin(pmax(amount, -mana), top - mana);
    let overflow = if amount > 0.0 { pmax(f32r(amount - add), 0.0) } else { 0.0 };
    let behaviour = T::name_of(&app.get(crate::n!("ManaOverflowBehavior")));
    let (candidate, added);
    if target.tags.has(n!("Mana.Locked")) && add > 0.0 {
        candidate = add;
        added = 0.0;
    } else {
        candidate = overflow;
        added = add;
    }
    // written even when it adds nothing (a locked unit's attack writes Mana 0 -> 0), and heard (recompute)
    target.set_base(w, n!("Mana"), f32r(mana + added));
    if behaviour == n!("Mana.OverflowBehavior.AlwaysBank")
        || (behaviour == n!("Mana.OverflowBehavior.BankIfOverflow") && f32r(mana + added) == top && mana < top)
    {
        target.banked.set(f32r(target.banked.get() + candidate));
    }
}

/// The banked mana is paid out: what fits under the bar is paid, the rest stays banked: pay = ManaMax - Mana (float) if that
/// is less than the bank, else the bank; Mana += pay; bank -= pay.
pub fn grant_banked_mana(w: &World, asc: &Rc<AscN>) {
    let room = f32r(asc.value(n!("ManaMax")) - asc.value(n!("Mana")));
    let bank = asc.banked.get();
    let pay = if room < bank { room } else { bank };
    asc.set_base(w, n!("Mana"), f32r(asc.value(n!("Mana")) + pay));
    asc.banked.set(f32r(asc.banked.get() - pay));
}

pub fn small() -> f64 {
    let _prof = crate::prof::enter(crate::n!("asc: small"));
    f32r(0.0001)
}

fn tell_w(w: &World, asc: &Rc<AscN>, kind: &'static str, h: &Heard) {
    for f in asc.heard_list(kind) {
        f(w, h);
    }
}

/// The roll both steps make: under the giver's crit chance the size is multiplied by the giver's crit damage.
fn crit_roll(w: &World, source: Option<&Rc<AscN>>, kind: u64) -> Option<f64> {
    let chance = source.map_or(0.0, |s| s.value(n!("CritChance")));
    let draw = match source {
        Some(s) => draw_of(w, s, kind) as f64,
        None => w.frand(),
    };
    if draw < chance {
        return Some(source.map_or(1.0, |s| s.value(n!("CritDamage"))));
    }
    None
}

/// Whose totals of the fight (damage dealt, shield given, health healed) an effect's giver adds to: the giver's, and
/// for an item its holder's (Bramble Vest's damage and Sterak's Gage's shield raise the holder's totals).
fn credited_asc(w: &World, a: &Rc<AscN>) -> Rc<AscN> {
    asc_of(&crate::natives_more::attributed(w, &a.owner())).unwrap_or_else(|| a.clone())
}

/// The fight totals' credit: a new instant effect with one modifier per total (the attribute, op Add, the amount), applied
/// to the credited unit's own ability system, which is its instigator too. The modifiers run in order (the damage: the typed
/// total first, then Total).
pub fn credit_totals(w: &World, credited: &Rc<AscN>, totals: &[(Name, f64)]) {
    let mods: Vec<Value> = totals
        .iter()
        .map(|(name, x)| {
            let mut sf = IndexMap::default();
            sf.insert(n!("Value"), Value::Float(*x));
            let mut mag = IndexMap::default();
            mag.insert(n!("MagnitudeCalculationType"), Value::Int(0));
            mag.insert(n!("ScalableFloatMagnitude"), Value::new_struct(sf));
            let mut m = IndexMap::default();
            m.insert(n!("Attribute"), Value::Str(*name));
            m.insert(n!("ModifierOp"), Value::Int(0));
            m.insert(n!("ModifierMagnitude"), Value::new_struct(mag));
            Value::new_struct(m)
        })
        .collect();
    let mut d = IndexMap::default();
    d.insert(n!("DurationPolicy"), Value::Int(INSTANT));
    d.insert(n!("Modifiers"), Value::new_list(mods));
    let spec = SpecN::with_defn(n!("TFTGameplayEffect"), Rc::new(d), 1.0, Some(credited.clone()), None);
    apply_spec(w, &spec, Some(credited));
}

/// What a unit is credited (health healed, shield given) its army is credited too, in the army's own TFTArmyAttributes
/// (HealthHealedThisCombat, ShieldGainedThisCombat): counters traits can listen to. Units only (not a trait's or an army's
/// own effects).
fn credit_army(w: &World, unit: &Rc<AscN>, name: Name, amount: f64) {
    if !(amount > 0.0) {
        return;
    }
    let owner = unit.owner();
    if owner.cls != n!("TFTCharacter") {
        return;
    }
    let Some(army) = crate::natives_board::army_of(w, &owner) else { return };
    let Some(x) = asc_of(&army) else { return };
    if !x.has_attr(name) {
        return;
    }
    // a heal and a shield credit the army through a run-time effect as they credit the unit (credit_totals), a shield only
    // above 1.0; a damage sets the armies' attributes itself (credit_damage)
    if name == n!("HealthHealedThisCombat") {
        credit_totals(w, &x, &[(name, amount)]);
    } else if amount > 1.0 {
        credit_totals(w, &x, &[(name, amount)]);
    }
}

/// A shield's tags as it is given and as it is eaten up: ShieldingTags, its ShieldSource and its ShieldCritCondition.
fn shield_tags_of(app: &Value) -> Vec<Name> {
    let mut tags = T::names(&app.get(crate::n!("ShieldingTags")));
    for t in [T::name_of(&app.get(crate::n!("ShieldSource"))), T::name_of(&app.get(crate::n!("ShieldCritCondition")))] {
        if !t.as_str().is_empty() && t != T::none() {
            tags.push(t);
        }
    }
    tags
}

/// TFTShieldEffectComponent, when its effect is added to a unit. It runs while the effect is still out of force, so the
/// shield stands before the effect's tags (Mana.Locked) do. Out of combat, without a source or with an amount below 0.0001
/// it answers false and binds nothing: no magnitude, no PostApply, no credit, nothing at the removal, and the whole effect
/// (tags, modifiers, abilities, timeline) stays out of force for the default reason. It is still a shield of 0 to the
/// damage's shield turn, which takes it off at the next hit.
fn shield_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: &Rc<Eff>) -> bool {
    if !target.tags.has(n!("Combat.InCombat")) {
        return false;
    }
    let Some(source) = spec.source.clone() else { return false };
    let app = comp.get_n(crate::n!("ShieldApplication"));
    let mut tags = shield_tags_of(&app);
    tell_w(w, target, "shield", &Heard::Shield(n!("PreCalculation"), 0.0, Some(&source), &tags));
    let mut amount = combine(w, &app.get(crate::n!("ShieldCalculation")), spec, Some(target));
    let always = T::has(&tags, n!("Shield.CritCondition.Always"), false);
    let rolls = T::has(&tags, n!("Shield.CritCondition.RollAlways"), false)
        || (T::has(&tags, n!("Shield.CritCondition.RollIfCanSpellCrit"), false) && source.tags.has(n!("Damage.Status.CanSpellCrit")))
        || source.tags.has(n!("Shield.AllShieldsCanCrit"));
    let mult = if always {
        Some(source.value(n!("CritDamage")))
    } else if rolls {
        crit_roll(w, Some(&source), DRAW_SHIELD_CRIT)
    } else {
        None
    };
    if let Some(m) = mult {
        amount = f32r(amount * m);
        tags.push(n!("Shield.Result.WasCrit"));
    }
    tell_w(w, target, "shield", &Heard::Shield(n!("PreMultipliers"), amount, Some(&source), &tags));
    if !comp.get_n(crate::n!("bSkipMultipliers")).truthy() {
        amount = f32r(f32r(amount * source.value_or(n!("OutgoingShieldMultiplier"), 1.0)) * target.value_or(n!("IncomingShieldMultiplier"), 1.0));
    }
    tell_w(w, target, "shield", &Heard::Shield(n!("PreApply"), amount, Some(&source), &tags));
    if !(amount >= small()) {
        return false;
    }
    spec.set_by_caller.borrow_mut().insert(n!("Shield.Magnitude"), amount);
    if fnum(&spec.defn, n!("DurationPolicy"), INSTANT as f64) as i64 == HAS_DURATION
        && eff.period.get() > 0.0
        && app.get(crate::n!("bDecayOverDurationForPeriodicEffect")).truthy()
    {
        let steps = f32r(f32r(eff.duration.get() / eff.period.get()) + f32r(0.5)).trunc() as i64;
        spec.set_by_caller.borrow_mut().insert(n!("Shield.Magnitude.Falloff"), if steps != 0 { f32r(amount / steps as f64) } else { 0.0 });
    }
    eff.shield.set(amount);
    *eff.shield_tags.borrow_mut() = Some(tags.clone());
    target.set_base(w, n!("Shield"), f32r(target.base(n!("Shield")) + amount));
    tell_w(w, target, "shield", &Heard::Shield(n!("PostApply"), amount, Some(&source), &tags));
    let credited = if comp.get_n(crate::n!("Attribution")).i() == 1 { credited_asc(w, target) } else { credited_asc(w, &source) };
    credit_totals(w, &credited, &[(n!("ShieldGivenThisCombat"), amount)]);
    credit_army(w, &credited, n!("ShieldGainedThisCombat"), amount);
    true
}

/// TFTStoredHealthEffectComponent: its calculations' sum (folded as a damage's are, combine) is kept in the effect's
/// SetByCaller magnitudes and added to the holder's StoredHealth, when it has that attribute. Each change of an attribute the
/// sum reads takes the kept number off and puts the new one on, two changes of StoredHealth, and the effect's end takes it
/// off. Ekko's GE_Ekko19_StoreDamage_old_C, his Stack, has it. A stack change, a time change or a change of its force does
/// nothing.
fn store_health(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    let sum = combine(w, &stored_health_parts(comp), &eff.spec, Some(&eff.target));
    eff.spec.set_by_caller.borrow_mut().insert(n!("StoredHealth"), sum);
    add_stored_health(w, &eff.target, sum);
}

fn take_stored_health(w: &World, eff: &Rc<Eff>) {
    add_stored_health(w, &eff.target, -f32r(eff.spec.sbc(n!("StoredHealth"), 0.0)));
}

fn add_stored_health(w: &World, target: &Rc<AscN>, x: f64) {
    let name = n!("StoredHealth");
    if target.has_attr(name) {
        target.set_base(w, name, f32r(target.base(name) + x));
    }
}

fn stored_health_parts(comp: &ObjRef) -> Value {
    comp.get_n(crate::n!("StoredHealthApplication")).get(crate::n!("StoredHealthCalculation"))
}

/// TFTShieldEffectComponent at its effect's period: a decaying shield loses its step.
fn shield_falloff(w: &World, eff: &Rc<Eff>) {
    let spec = eff.spec.clone();
    let target = eff.target.clone();
    let app = spec.components().into_iter().find(|c| c.cls == n!("TFTShieldEffectComponent")).map(|c| c.get_n(crate::n!("ShieldApplication")));
    let Some(app) = app else { return };
    if !app.get(crate::n!("bDecayOverDurationForPeriodicEffect")).truthy()
        || eff.period.get() <= 0.0
        || fnum(&spec.defn, n!("DurationPolicy"), INSTANT as f64) as i64 != HAS_DURATION
    {
        return;
    }
    let left = if eff.duration.get() < 0.0 { -1.0 } else { eff.duration.get() - (w.now.get() - eff.start.get()) };
    if !(left < eff.duration.get()) {
        return;
    }
    let step = pmin(f32r(eff.shield.get()), f32r(spec.sbc(n!("Shield.Magnitude.Falloff"), 0.0)));
    target.set_base(w, n!("Shield"), f32r(target.base(n!("Shield")) - step));
    eff.shield.set(f32r(eff.shield.get() - step));
    spec.set_by_caller.borrow_mut().insert(n!("Shield.Magnitude"), eff.shield.get());
    if eff.shield.get() < small() {
        remove_effect(w, eff, false);
    }
}

/// One heal.
pub fn heal_step(w: &World, source: Option<&Rc<AscN>>, target: &Rc<AscN>, size: &dyn Fn() -> f64, mut tags: Vec<Name>, attribution: i64, effect: Name) {
    let _prof = crate::prof::enter(crate::n!("asc: heal_step"));
    tell_w(w, target, "heal", &Heard::Heal(n!("PreCalculation"), 0.0, 0.0, source, &tags));
    let mut amount = f32r(size());
    if let Some(s) = source {
        if s.tags.has(n!("Heal.AllHealsCanCrit")) {
            if let Some(m) = crit_roll(w, Some(s), DRAW_HEAL_CRIT) {
                amount = f32r(amount * m);
                tags.push(n!("Damage.Result.WasCrit"));
            }
        }
    }
    tell_w(w, target, "heal", &Heard::Heal(n!("PreMultipliers"), amount, 0.0, source, &tags));
    if let Some(s) = source {
        amount = f32r(amount * s.value_or(n!("OutgoingHealMultiplier"), 1.0));
    }
    amount = f32r(amount * target.value_or(n!("IncomingHealMultiplier"), 1.0));
    if !(amount > 0.0) {
        amount = 0.0;
    }
    tell_w(w, target, "heal", &Heard::Heal(n!("PreApply"), amount, 0.0, source, &tags));
    let room = f32r(target.value(n!("HealthMax")) - target.value(n!("Health")));
    let healed = if amount <= room { amount } else { room };
    if target.has_attr(n!("Health")) {
        target.set_base(w, n!("Health"), f32r(target.base(n!("Health")) + healed));
    }
    tell_w(w, target, "heal", &Heard::Heal(n!("PostApply"), healed, f32r(amount - healed), source, &tags));
    if healed > small() {
        // (the target too goes through the attribution map)
        let credited = if attribution == 1 { Some(credited_asc(w, target)) } else { source.map(|s| credited_asc(w, s)) };
        if let Some(c) = credited {
            credit_totals(w, &c, &[(n!("HealthHealedThisCombat"), healed)]);
            credit_army(w, &c, n!("HealthHealedThisCombat"), healed);
        }
    }
    if w.logging() {
        let (u, s) = (target.owner_key(), source.map(|s| s.owner_key()));
        w.emit("heal", || serde_json::json!({"unit": u.as_str(), "source": s.map(|x| x.as_str()), "amount": healed, "effect": effect.as_str()}));
    }
}

/// TFTHealEffectComponent's execution.
fn heal_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) {
    if !(comp.get_n(crate::n!("bAllowHealOutOfCombat")).truthy() || target.tags.has(n!("Combat.InCombat"))) || target.tags.has(n!("Damage.Status.Dead")) {
        return;
    }
    let Some(source) = spec.source.clone() else { return };
    let split = split_of(w, comp.get_n(crate::n!("bDoTotalHealOverDuration")).truthy(), spec, target);
    for app in comp.get_n(crate::n!("HealApplications")).items() {
        let mut tags = T::names(&app.get(crate::n!("HealingTags")));
        let src = T::name_of(&app.get(crate::n!("HealSource")));
        if !src.as_str().is_empty() && src != T::none() {
            tags.push(src);
        }
        let (s2, t2, a2) = (spec.clone(), target.clone(), app.clone());
        let size = move || f32r(combine(w, &a2.get(crate::n!("HealCalculation")), &s2, Some(&t2)) * split);
        heal_step(w, Some(&source), target, &size, tags, comp.get_n(crate::n!("Attribution")).i(), spec.cls);
    }
}

/// A fight's setup looks at the fight phase (fight_play::setup): inhibition changes move numbers and tags only.
pub fn begin_phase_view(w: &World) {
    *w.phase_view.borrow_mut() = Some(Vec::new());
}

/// The look ends: each effect whose inhibition changed meanwhile has the abilities of its final state (granted when in
/// force, none when inhibited); one back where it began is left as it was, so no ability ran in the look.
pub fn end_phase_view(w: &World) {
    let Some(list) = w.phase_view.borrow_mut().take() else { return };
    for eff in list {
        if eff.removed.get() {
            continue;
        }
        let has = !eff.granted.borrow().is_empty();
        if eff.inhibited.get() == has {
            for comp in eff.spec.comps().iter().filter(|c| c.cls == n!("TFTAbilitiesEffectComponent") || c.cls == n!("AbilitiesGameplayEffectComponent")) {
                abilities_component_inhibition(w, comp, &eff, eff.inhibited.get());
            }
        }
    }
}

/// Abilities an effect gives while it is in force: on an inhibition change of a live effect they are removed when it is
/// inhibited and given when the inhibition lifts; so an inhibited effect gives nothing at its application.
/// GE_Qiyana19_ApplyPassive (combat only, off while Combat.Casting) gives her color roulette: no color in planning, a color
/// at the combat's start, none during casts.
fn abilities_component_inhibition(w: &World, comp: &ObjRef, eff: &Rc<Eff>, inhibited: bool) {
    if inhibited {
        take_component_abilities(w, eff);
    } else {
        give_component_abilities(w, comp, &eff.spec, &eff.target, eff);
    }
}

/// The abilities an effect granted are taken back, at its inhibition and at its removal, each by its config's
/// RemovalPolicy: 0 at once; 1 a running one after its run, an idle one at once (Fishbones, Cooking Pot, the Salvager); 2 it
/// stays for good (Heavenscale's item opening).
fn take_component_abilities(w: &World, eff: &Rc<Eff>) {
    let granted: Vec<Rc<AbilitySpec>> = eff.granted.borrow().clone();
    for spec in granted {
        match spec.removal {
            0 => eff.target.remove_ability(w, &spec),
            1 if spec.active_count.get() > 0 => spec.remove_after.set(true),
            1 => eff.target.remove_ability(w, &spec),
            _ => {}
        }
    }
    eff.granted.borrow_mut().retain(|s| eff.target.has_spec(s));
}

fn give_component_abilities(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: &Rc<Eff>) {
    let mut cfgs = comp.get_n(crate::n!("GrantAbilityConfigs"));
    if !cfgs.truthy() {
        cfgs = comp.get_n(crate::n!("GrantedAbilities"));
    }
    if !cfgs.truthy() {
        cfgs = comp.get_n(crate::n!("Abilities"));
    }
    // an entry whose ability the system still has from this very effect is passed over (the config's ability OBJECT is
    // compared; the list as it was before the loop)
    let still: Vec<Rc<AbilitySpec>> = eff.granted.borrow().iter().filter(|s| target.has_spec(s)).cloned().collect();
    for cfg in cfgs.items() {
        let own = if matches!(cfg, Value::Struct(_)) { cfg.get(crate::n!("Ability")) } else { cfg.clone() };
        let own = own.as_obj().cloned();
        if own.as_ref().is_some_and(|o| still.iter().any(|s| s.config.as_ref().is_some_and(|c| Rc::ptr_eq(c, o)))) {
            continue;
        }
        let mut cls = if matches!(cfg, Value::Struct(_)) { cfg.get(crate::n!("Ability")) } else { cfg.clone() };
        let mut params = Value::None;
        if let Value::Obj(o) = &cls {
            if w.image.classes.contains_key(&o.cls) && w.image.is_a(o.cls, n!("GameplayAbility")) {
                // an ability object as a pattern: its own settings
                let d = o.defaults();
                params = Value::new_struct((*d).clone());
                cls = Value::Class(o.cls);
            } else {
                // a TFTGameplayAbilityRef
                params = o.get_n(crate::n!("Parameters"));
                cls = o.get_n(crate::n!("Ability"));
            }
        }
        let nm = match &cls {
            Value::Class(c) => Some(*c),
            Value::Obj(o) => o.path.map(|p| Name::new(p.as_str().rsplit('.').next().unwrap_or(""))),
            Value::Soft(p) => Some(Name::new(p.as_str().rsplit('.').next().unwrap_or(""))),
            _ => None,
        };
        if let Some(nm) = nm.filter(|n| !n.as_str().is_empty()) {
            // the ability's source object is the effect context's source object (for an effect an ability made: that
            // ability spec's own), else the context's instigator actor
            let giver = spec.ability.as_ref().and_then(ability_of).and_then(|x| x.spec.source.clone()).or_else(|| spec.source.as_ref().map(|s| s.owner()));
            // the config's LevelScalableFloat at the effect's level, or the effect's own level with bGrantAtGameplayEffectLevel.
            // GE_CelestialBlessingIII_C gives GA_CelestialBlessing_C at 3 (LevelScalableFloat 3.0), which picks its shield cap by
            // level (Shield Max Rows [level - 1]: 1000).
            let lsf = if matches!(cfg, Value::Struct(_)) { cfg.get(crate::n!("LevelScalableFloat")) } else { Value::None };
            let lv = if lsf.truthy() && !cfg.get(crate::n!("bGrantAtGameplayEffectLevel")).truthy() {
                scalable(w, &lsf, spec.level.get()) as i64
            } else {
                spec.level.get() as i64
            };
            let removal = if matches!(cfg, Value::Struct(_)) { cfg.get(crate::n!("RemovalPolicy")).i() } else { 0 };
            let _ = target.give_ability_from(w, nm, lv, Some(resolve_params(w, &params)), giver, Some(Grant { eff, config: own, removal }));
        }
    }
}

/// AdditionalEffectsGameplayEffectComponent at every application: the children whose RequiredSourceTags the source's own
/// tags hold (parents count; none needed: always) are all MADE first, in list order, at the parent's level and context; with
/// bOnApplicationCopyDataFromOriginalSpec they take the parent's SetByCaller values, never its duration. Then all are
/// APPLIED in that order.
fn additional_effects_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, _eff: Option<&Rc<Eff>>) {
    let copies = comp.get_n(crate::n!("bOnApplicationCopyDataFromOriginalSpec")).truthy();
    let mut made = Vec::new();
    for cfg in comp.get_n(crate::n!("OnApplicationGameplayEffects")).items() {
        let Some(cls) = cfg.get(crate::n!("EffectClass")).class_name() else { continue };
        let need = T::names(&cfg.get(crate::n!("RequiredSourceTags")));
        if !(need.is_empty() || spec.source.as_ref().is_some_and(|s| s.tags.has_all(&need))) {
            continue;
        }
        made.push(additional_effect(w, cls, spec, copies));
    }
    for child in made {
        apply_spec(w, &child, Some(target));
    }
}

fn additional_effect(w: &World, cls: Name, spec: &Rc<SpecN>, copies: bool) -> Rc<SpecN> {
    let child = SpecN::new(w, cls, spec.level.get(), spec.source.clone(), spec.ability.clone());
    if copies {
        *child.set_by_caller.borrow_mut() = spec.set_by_caller.borrow().clone();
    }
    child
}

/// Its effects for the parent's end: the list OnCompletePrematurely, or OnCompleteNormal when the duration ran out, then
/// OnCompleteAlways, each in its order, made with the parent's SetByCaller values and applied one after the other to the
/// system that held it. The lists are read before the first is applied.
fn additional_effects_at_end(w: &World, comp: &ObjRef, eff: &Rc<Eff>, expired: bool) {
    let first = if expired { crate::n!("OnCompleteNormal") } else { crate::n!("OnCompletePrematurely") };
    let ends: Vec<Name> = [first, crate::n!("OnCompleteAlways")].into_iter().flat_map(|l| comp.get_n(l).items()).filter_map(|c| c.class_name()).collect();
    let (spec, target) = ((*eff.spec).clone(), eff.target.clone());
    for cls in ends {
        apply_spec(w, &additional_effect(w, cls, &spec, true), Some(&target));
    }
}

/// The ability tags an effect blocks while it is in force: its BlockAbilityTagsGameplayEffectComponents' tags. They are
/// blocked after the granted tags are given and unblocked after those are taken, so the blocks follow the effect's
/// inhibition with its granted tags (turn_on / turn_off).
fn blocked_ability_tags(spec: &SpecN) -> Vec<Name> {
    let mut out = Vec::new();
    for comp in spec.comps().iter() {
        if comp.cls == crate::n!("BlockAbilityTagsGameplayEffectComponent") {
            out.extend(T::names(&comp.get_n(crate::n!("InheritableBlockedAbilityTagsContainer")).get(crate::n!("CombinedTags"))));
        }
    }
    out
}

fn first_list(mag: &Value) -> Value {
    let c = mag.get(crate::n!("Calculation"));
    if c.truthy() {
        return c;
    }
    let p = mag.get(crate::n!("Parts"));
    if p.truthy() {
        return p;
    }
    if let Value::Struct(s) = mag {
        if let Some(v) = s.borrow().values().find(|v| matches!(v, Value::List(_))) {
            return v.clone();
        }
    }
    Value::new_list(Vec::new())
}

/// The size of a TFTModifierEffectComponent's modifier for one stack.
fn modifier_component_value(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) -> Option<f64> {
    let mag = comp.get_n(crate::n!("ModifierMagnitude"));
    let parts = first_list(&mag);
    if parts.truthy() {
        Some(combine(w, &parts, spec, Some(target)))
    } else {
        magnitude(w, &mag, spec, Some(target))
    }
}

/// The SetByCaller keys of a TFTModifierEffectComponent's run-time effect: the modifier's magnitude now, the start
/// magnitude, the target magnitude.
fn rt_keys() -> [Name; 3] {
    [crate::n!("TFTModifierEffectComponent.Now"), crate::n!("TFTModifierEffectComponent.Start"), crate::n!("TFTModifierEffectComponent.Target")]
}

/// A TFTModifierEffectComponent's magnitudes from a spec (ModifierMagnitude, and TargetMagnitude when
/// bChangeOverTimeForPeriodic), each times `stacks` (at least 1) when the definition factors in its stack count.
fn modifier_component_sizes(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, stacks: i64) -> Option<(f64, Option<f64>)> {
    let from = modifier_component_value(w, comp, spec, target)?;
    let to = if comp.get_n(crate::n!("bChangeOverTimeForPeriodic")).truthy() {
        let goal = comp.get_n(crate::n!("TargetMagnitude"));
        let gparts = first_list(&goal);
        Some(if gparts.truthy() { combine(w, &gparts, spec, Some(target)) } else { magnitude(w, &goal, spec, Some(target)).unwrap_or(0.0) })
    } else {
        None
    };
    let raw = comp.get_n(crate::n!("Operation")).i();
    if factors_stacks(&spec.defn) {
        let n = stacks.max(1);
        Some((stacked_magnitude(from, n, raw), to.map(|t| stacked_magnitude(t, n, raw))))
    } else {
        Some((f32r(from), to.map(f32r)))
    }
}

/// A timed periodic parent (DurationPolicy HasDuration, Period above 0): the components' change over time applies.
fn modifier_changes_over_time(eff: &Rc<Eff>) -> bool {
    fnum(&eff.spec.defn, n!("DurationPolicy"), INSTANT as f64) as i64 == HAS_DURATION && eff.period.get() > 0.0
}

/// The share of a parent's duration still to run: duration - (now - start), over the spec's duration; for an endless one -1
/// over its -1, so the whole. The world's time and the start are single floats each before they are subtracted, so late in a
/// match a hair of the time is left at the last period.
fn time_left_fraction(w: &World, eff: &Rc<Eff>) -> f64 {
    let d = eff.duration.get();
    if d <= 0.0 {
        return 1.0;
    }
    let left = f32r(d - f32r(f32r(w.now.get()) - f32r(eff.start.get())));
    f32r(left / d)
}

/// Writes a run-time effect's three magnitudes and works its modifier out again.
fn modifier_child_set(w: &World, child: &Rc<Eff>, now: f64, from: f64, to: Option<f64>) {
    let [k_now, k_from, k_to] = rt_keys();
    {
        let mut sbc = child.spec.set_by_caller.borrow_mut();
        sbc.insert(k_now, f32r(now));
        sbc.insert(k_from, f32r(from));
        if let Some(to) = to {
            sbc.insert(k_to, f32r(to));
        }
    }
    if !child.removed.get() {
        child.target.world_update_effect(w, child);
    }
}

/// The run-time effect this component made for `parent`, still there.
fn modifier_child(comp: &ObjRef, parent: &Rc<Eff>) -> Option<Rc<Eff>> {
    parent.children.borrow().iter().find(|(c, e)| Rc::ptr_eq(c, comp) && !e.removed.get()).map(|(_, e)| e.clone())
}

/// The magnitudes written to it when it is found, the same ones too: a stacking application writes them twice, at the
/// count's change and at the application, and the attribute is told twice (each stack of GE_Yuumi19_MRShred_C is two changes
/// of MagicResist).
fn modifier_child_update(w: &World, comp: &ObjRef, parent: &Rc<Eff>, now: f64, from: f64, to: Option<f64>) -> bool {
    let Some(child) = modifier_child(comp, parent) else { return false };
    modifier_child_set(w, &child, now, from, to);
    true
}

/// TFTModifierEffectComponent at every application. Its calculations' captures join the spec's; its magnitudes
/// (modifier_component_sizes) go to the run-time effect it made already for this parent, else it makes one: a new effect
/// that is instant under an instant parent and infinite otherwise, with one modifier built from the component (Attribute,
/// Operation, EvaluationChannel) whose magnitude is the SetByCaller "now", the three SetByCallers written (now = start), its
/// context made by the parent's instigator system; the instigator applies it to the target, then it takes the parent's
/// inhibition. The parent's removal removes it, its inhibition follows, its stack changes and captured attribute changes
/// write it again, its periodic executions move it towards the target magnitude.
/// (The component's Source / TargetTags requirements are left out here: they are empty in the data.)
fn modifier_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let Some(name) = attr_name(&comp.get_n(crate::n!("Attribute"))) else { return };
    let stacks = eff.map_or(spec.stacks.get(), |e| e.stacks.get());
    let Some((from, to)) = modifier_component_sizes(w, comp, spec, target, stacks) else { return };
    if let Some(eff) = eff {
        if modifier_child_update(w, comp, eff, from, from, to) {
            return;
        }
    }
    let Some(source) = spec.source.clone() else { return };
    let channel = match comp.get_n(crate::n!("EvaluationChannel")) {
        Value::None => CHANNEL_DEFAULT,
        v => v.i(),
    };
    let [k_now, k_from, k_to] = rt_keys();
    let mut sb = IndexMap::default();
    sb.insert(n!("DataName"), Value::Str(k_now));
    let mut mag = IndexMap::default();
    mag.insert(n!("MagnitudeCalculationType"), Value::Int(3));
    mag.insert(n!("SetByCallerMagnitude"), Value::new_struct(sb));
    let mut ch = IndexMap::default();
    ch.insert(n!("Channel"), Value::Int(channel));
    let mut m = IndexMap::default();
    m.insert(n!("Attribute"), Value::Str(name));
    m.insert(n!("ModifierOp"), Value::Int(comp.get_n(crate::n!("Operation")).i()));
    m.insert(n!("EvaluationChannelSettings"), Value::new_struct(ch));
    m.insert(n!("ModifierMagnitude"), Value::new_struct(mag));
    let mut d = IndexMap::default();
    d.insert(n!("DurationPolicy"), Value::Int(if eff.is_some() { INFINITE } else { INSTANT }));
    d.insert(n!("Modifiers"), Value::new_list(vec![Value::new_struct(m)]));
    let child = SpecN::with_defn(n!("TFTGameplayEffect"), Rc::new(d), 1.0, Some(source), None);
    {
        let mut sbc = child.set_by_caller.borrow_mut();
        sbc.insert(k_now, from);
        sbc.insert(k_from, from);
        if let Some(to) = to {
            sbc.insert(k_to, to);
        }
    }
    let h = apply_spec(w, &child, Some(target));
    let Some(eff) = eff else { return };
    let Some(made) = target.effects.borrow().get(&h).cloned() else { return };
    eff.children.borrow_mut().push((comp.clone(), made.clone()));
    *made.parent.borrow_mut() = Some(Rc::downgrade(eff));
    if !made.removed.get() {
        inhibit(w, &made, INHIBIT_DEFAULT, eff.inhibited.get() || eff.removed.get());
    }
}

/// The parent's removal: every run-time effect made for it is removed.
fn modifier_component_removed(w: &World, _comp: &ObjRef, eff: &Rc<Eff>) {
    let kids: Vec<Rc<Eff>> = eff.children.borrow_mut().drain(..).map(|(_, c)| c).collect();
    for child in kids {
        if !child.removed.get() {
            remove_effect(w, &child, false);
        }
    }
}

/// A parent's periodic execution: with bChangeOverTimeForPeriodic and a timed parent, each run-time effect's "now" magnitude
/// = target + (start - target) x (time left / duration), from its own SetByCallers. Each component that changes over time
/// goes over all the parent's run-time effects, whichever component made them.
fn modifier_component_periodic(w: &World, eff: &Rc<Eff>) {
    if !modifier_changes_over_time(eff) {
        return;
    }
    let frac = time_left_fraction(w, eff);
    let [k_now, k_from, k_to] = rt_keys();
    let changing = eff.spec.comps().iter().filter(|c| c.cls == n!("TFTModifierEffectComponent") && c.get_n(crate::n!("bChangeOverTimeForPeriodic")).truthy()).count();
    let kids: Vec<(ObjRef, Rc<Eff>)> = eff.children.borrow().clone();
    for (_, child) in (0..changing).flat_map(|_| kids.iter()) {
        if child.removed.get() {
            continue;
        }
        let (from, to) = {
            let sbc = child.spec.set_by_caller.borrow();
            (sbc.get(&k_from).copied().unwrap_or(0.0), sbc.get(&k_to).copied().unwrap_or(0.0))
        };
        let now = f32r(to + f32r(f32r(from - to) * frac));
        // (an equal number too)
        child.spec.set_by_caller.borrow_mut().insert(k_now, now);
        child.target.world_update_effect(w, child);
    }
}

/// What a TFTSetLevelToTagCountEffectComponent bound: its tag and that listener, the Level listener and its systems.
struct LevelByTag {
    tag: Name,
    counted: T::TagEvent,
    level: AttrListener,
    systems: Vec<Weak<AscN>>,
}

/// TFTSetLevelToTagCountEffectComponent: the effect's level is how many of a tag its target holds (the tags under it
/// counted), at the add, at every change of that count, and again whenever the Level attribute of the context's source or of
/// the target moved (a level refresh of the unit's effects wrote the unit's level over it). GE_SpellCrit_BonusCritDamage_C,
/// on every champion from its making: +0.1 CritDamage for each source of Damage.Status.CanSpellCrit after the first.
fn level_to_tag_count_component(w: &World, comp: &ObjRef, _spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let Some(eff) = eff else { return };
    let tag = T::name_of(&comp.get_n(crate::n!("TagToCount")));
    set_effect_level(w, eff, target.tags.total(tag));
    if eff.level_by_tag.borrow().is_some() {
        return;
    }
    let weak = Rc::downgrade(eff);
    let counted: T::TagEvent = Rc::new(move |w: &World, _t: Name, count: i64| {
        if let Some(e) = weak.upgrade() {
            set_effect_level(w, &e, count);
        }
    });
    target.tags.listen(tag, T::TagKind::AnyCount, &counted);
    let weak = Rc::downgrade(eff);
    let level: AttrListener = Rc::new(move |w: &World, _n: Name, _o: f64, _x: f64| {
        if let Some(e) = weak.upgrade() {
            set_effect_level(w, &e, e.target.tags.total(tag));
        }
    });
    let mut systems: Vec<Weak<AscN>> = Vec::new();
    for s in eff.spec.source.iter().chain([target]) {
        if !systems.iter().any(|x| std::ptr::eq(x.as_ptr(), Rc::as_ptr(s))) {
            s.attr_listeners.borrow_mut().entry(n!("Level")).or_default().push(level.clone());
            systems.push(Rc::downgrade(s));
        }
    }
    *eff.level_by_tag.borrow_mut() = Some(LevelByTag { tag, counted, level, systems });
}

/// Its bindings go with the effect.
fn unbind_level_by_tag(eff: &Eff) {
    let Some(b) = eff.level_by_tag.borrow_mut().take() else { return };
    eff.target.tags.unlisten(b.tag, T::TagKind::AnyCount, &b.counted);
    for s in b.systems.iter().filter_map(|s| s.upgrade()) {
        s.unlisten_attr(n!("Level"), &b.level);
    }
}

fn cancel_with_tag_component(w: &World, comp: &ObjRef, _spec: &Rc<SpecN>, target: &Rc<AscN>, _eff: Option<&Rc<Eff>>) {
    target.cancel_with_tags(w, &T::names(&comp.get_n(crate::n!("HasAnyTags"))), None, None);
}

/// CancelAbilityTagsGameplayEffectComponent.
fn cancel_ability_tags(w: &World, comp: &ObjRef, target: &Rc<AscN>) {
    let with_tags = T::names(&comp.get_n(crate::n!("InheritableCancelAbilitiesWithTagsContainer")).get(crate::n!("CombinedTags")));
    let without = T::names(&comp.get_n(crate::n!("InheritableCancelAbilitiesWithoutTagsContainer")).get(crate::n!("CombinedTags")));
    if !with_tags.is_empty() || !without.is_empty() {
        target.cancel_with_tags(w, &with_tags, None, Some(&without));
    }
}

fn cancel_ability_tags_applied(w: &World, comp: &ObjRef, _spec: &Rc<SpecN>, target: &Rc<AscN>, _eff: Option<&Rc<Eff>>) {
    if comp.get_n(crate::n!("ComponentMode")).i() == 0 {
        cancel_ability_tags(w, comp, target);
    }
}

fn cancel_ability_tags_execute(w: &World, comp: &ObjRef, _spec: &Rc<SpecN>, target: &Rc<AscN>) {
    if comp.get_n(crate::n!("ComponentMode")).i() == 1 {
        cancel_ability_tags(w, comp, target);
    }
}

/// Whether an active effect matches a gameplay effect query.
pub fn effect_query_matches(w: &World, q: &Value, eff: &Rc<Eff>) -> bool {
    let _prof = crate::prof::enter(crate::n!("asc: effect_query_matches"));
    let custom = q.get(crate::n!("CustomMatchDelegate_BP"));
    if let Value::Delegate(Some(_), f) = &custom {
        if f.as_str() != "None" {
            w.count_missing("effect query with a custom test");
            return false;
        }
    }
    let spec = &eff.spec;
    let defn = &spec.defn;
    let otq = q.get(crate::n!("OwningTagQuery"));
    if !T::query_empty(&otq) {
        // (its asset tags and those it grants)
        if !T::query_matches(&otq, &all_tags(eff)) {
            return false;
        }
    }
    let mut own = asset_tags(defn);
    own.extend(spec.dynamic_tags.borrow().iter().copied());
    let etq = q.get(crate::n!("EffectTagQuery"));
    if !T::query_empty(&etq) && !T::query_matches(&etq, &own) {
        return false;
    }
    let mut made = own.clone();
    if let Some(ab) = spec.ability.as_ref().and_then(ability_of) {
        made.extend(T::names(&fd(&ab.spec.defaults, n!("AbilityTags"))));
    }
    let stq = q.get(crate::n!("SourceTagQuery"));
    if !T::query_empty(&stq) && !T::query_matches(&stq, &made) {
        return false;
    }
    let satq = q.get(crate::n!("SourceAggregateTagQuery"));
    if !T::query_empty(&satq) {
        let mut all = made.clone();
        if let Some(s) = &spec.source {
            all.extend(s.tags.all());
        }
        if !T::query_matches(&satq, &all) {
            return false;
        }
    }
    let ma = q.get(crate::n!("ModifyingAttribute"));
    let wanted = if ma.truthy() { attr_name(&ma) } else { None };
    if let Some(wanted) = wanted {
        if !modifiers(defn).iter().any(|m| attr_name(&m.get(crate::n!("Attribute"))) == Some(wanted)) {
            return false;
        }
    }
    if let Value::Obj(source) = q.get(crate::n!("EffectSource")) {
        // (the context's source object, not its instigator)
        if !spec.source_object().is_some_and(|s| Rc::ptr_eq(&s, &source)) {
            return false;
        }
    } else if !q.get(crate::n!("EffectSource")).is_none() {
        return false;
    }
    if let Some(other) = q.get(crate::n!("EffectDefinition")).class_name() {
        if spec.cls != other {
            return false;
        }
    }
    true
}

/// RemoveOtherGameplayEffectComponent: the target's active effects that match one of its queries go, all but those of the
/// component's own definition (collected first).
fn remove_other_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, _eff: Option<&Rc<Eff>>) {
    for q in comp.get_n(crate::n!("RemoveGameplayEffectQueries")).items() {
        if !matches!(q, Value::Struct(_)) {
            continue;
        }
        // a query that names only a modified attribute asks something too (GE_TwistedFate19_3Star5Cost_Damage_C takes off
        // whatever modifies HealthMin)
        let asks_object = q.get(crate::n!("EffectDefinition")).truthy() || q.get(crate::n!("EffectSource")).truthy() || attr_name(&q.get(crate::n!("ModifyingAttribute"))).is_some();
        let all_empty = ["OwningTagQuery", "EffectTagQuery", "SourceTagQuery", "SourceAggregateTagQuery"].iter().all(|k| T::query_empty(&q.field(k)));
        if !asks_object && all_empty {
            continue; // a query that asks nothing takes nothing off
        }
        remove_matching(w, target, -1, &|old: &Rc<Eff>| old.spec.cls != spec.cls && effect_query_matches(w, &q, old));
    }
}

/// The settings a data's ability reference (TFTGameplayAbilityRef) lays over the ability's class: those its
/// ParameterOverrides name, and nothing without one. The image holds the overrides as ids without names; where a reference
/// has some, its other parameters are the class's own values.
pub fn reference_params(w: &World, reference: &Value) -> IndexMap<Name, Value> {
    match reference.get(n!("ParameterOverrides")) {
        Value::List(l) if l.borrow().is_empty() => IndexMap::default(),
        _ => resolve_params(w, &reference.get(n!("Parameters"))),
    }
}

/// An ability's settings from its unit's data: assets named but not loaded are looked up in the image. A soft object or
/// soft class is loaded into the object or class property, and an array is taken element by element, so a soft value inside
/// an array is loaded too (Lee Sin's unlock quest: RequiredChampions [DA_Xayah19]).
pub fn resolve_params(w: &World, params: &Value) -> IndexMap<Name, Value> {
    fn load(w: &World, v: Value) -> Value {
        match &v {
            Value::Soft(path) => match w.image.object(*path) {
                Some(o) => Value::Obj(o),
                None => {
                    let last = path.as_str().rsplit('.').next().unwrap_or("");
                    if last.ends_with("_C") {
                        Value::Class(Name::new(last))
                    } else {
                        Value::None
                    }
                }
            },
            Value::List(l) if l.borrow().iter().any(|x| matches!(x, Value::Soft(_) | Value::List(_))) => {
                let items: Vec<Value> = l.borrow().iter().cloned().map(|x| load(w, x)).collect();
                Value::new_list(items)
            }
            _ => v,
        }
    }
    let mut out = IndexMap::default();
    let items: Vec<(Name, Value)> = match params {
        Value::Struct(s) => s.borrow().iter().map(|(k, v)| (*k, v.clone())).collect(),
        Value::Map(m) => m.borrow().iter().map(|(k, v)| (thaw(k).name().unwrap_or_else(|| crate::n!("")), v.clone())).collect(),
        _ => Vec::new(),
    };
    for (k, v) in items {
        out.insert(k, load(w, v));
    }
    out
}

/// An ability's LocalTargetData as its start makes it: a target data whose source is the ability's avatar, or, for an
/// ability started by GrantAndTryActivateAbility, a copy of the target data handed over (@grant_target_data); then each of
/// its TargetingRules applied to it in order.
pub fn local_target_data(w: &World, inst: &ObjRef) {
    let Some(a) = ability_of(inst) else { return };
    let u = a.asc().owner();
    let mut td = match inst.props().get(&n!("@grant_target_data")).cloned() {
        Some(v) if crate::natives_gas::target_data(&v).is_some() => v,
        _ => crate::natives_gas::TargetData::new(Value::Obj(u), Vec::new(), Vec::new()),
    };
    let rules = a.spec.defaults.get(&n!("TargetingRules")).map(|v| v.items()).unwrap_or_default();
    for r in rules.iter().filter(|r| !r.is_none()) {
        td = crate::natives_board::evaluate_rule(w, &td, r);
    }
    inst.set(n!("@local_target_data"), td);
}

// ====================================================================================================================
/// MakeDormant, once (bIsDormant). Every task the ability runs is told (a timeline's task keeps on or not by its
/// AbilityDormantBehavior; other tasks do nothing); then those not kept through dormancy are ended. Kept are a projectile,
/// or a wait on a projectile or a timeline's one, made with bCancelOnDormant false, a timeline whose behaviour keeps it, and
/// what SetTaskPersistsThroughDormant named. Last the ability hears K2_OnDormant. The ability itself is NOT ended: what it
/// kept runs on (a dying tree's stun missile lands).
pub fn make_dormant(w: &World, inst: &ObjRef) {
    let Some(a) = ability_of(inst) else { return };
    if a.dormant.get() {
        return;
    }
    a.dormant.set(true);
    // the list is walked as it stands (its count is read again at every step): a task a hook adds is told and collected in
    // the same walk. When Vi dies, her slam's stopped timeline starts the next slam, which stops at once too: both land in
    // that frame, and the spell is over.
    let mut gone: Vec<Rc<dyn Task>> = Vec::new();
    let mut i = 0;
    loop {
        let Some(task) = a.tasks.borrow().get(i).cloned() else { break };
        i += 1;
        if let Some(t) = task.ext_ref().and_then(|e| e.as_task()) {
            if t.base().ended.get() {
                continue;
            }
            t.on_dormant(w);
            if !t.base().persist.get() {
                gone.push(t);
            }
        }
    }
    for t in gone {
        task_end(w, &*t);
    }
    if w.has_script(inst, "K2_OnDormant") {
        w.call(inst, "K2_OnDormant", vec![]);
    }
}

/// What a death does to the unit's abilities, for the unit and then each actor attached to it (its items): every instance
/// of every ability triggered by a tag of the combat's trigger groups (Passive, CastSpell, PostSpell, Target, Move, Attack;
/// the abilities of a tag in their list's order) is made dormant; then those same abilities that list Combat.Event.Death in
/// their AbilityDeactivationTriggers are cancelled, and after them those that list Combat.Event.RemovedFromCombat. No other
/// ability is touched.
pub fn death_abilities(w: &World, unit: &ObjRef) {
    combat_abilities_off(w, unit, true);
}

/// The combat abilities of an actor made dormant at its combat's end (the walk of a death, without its events): world.rs
/// Board::end_actors.
pub fn combat_dormant(w: &World, unit: &ObjRef) {
    combat_abilities_off(w, unit, false);
}

fn combat_abilities_off(w: &World, unit: &ObjRef, died: bool) {
    let mut holders: Vec<Rc<AscN>> = Vec::new();
    if let Some(s) = asc_of(unit) {
        holders.push(s);
    }
    let items = unit.props().get(&n!("@items")).cloned();
    if let Some(Value::List(items)) = items {
        let list = items.borrow().clone();
        for item in list {
            if let Value::Obj(item) = item {
                if let Some(is) = asc_of(&item) {
                    holders.push(is);
                }
            }
        }
    }
    let tags: Vec<Name> = w.config.groups.iter().flat_map(|g| g.tags.iter().copied()).collect();
    for h in &holders {
        for tag in &tags {
            let specs: Vec<Rc<AbilitySpec>> = h.specs.borrow().clone();
            for spec in specs {
                if spec.triggers.borrow().contains(tag) {
                    let insts: Vec<ObjRef> = spec.instances.borrow().clone();
                    for inst in insts {
                        make_dormant(w, &inst);
                    }
                }
            }
        }
    }
    if !died {
        return;
    }
    for event in [n!("Combat.Event.Death"), n!("Combat.Event.RemovedFromCombat")] {
        for h in &holders {
            for tag in &tags {
                let specs: Vec<Rc<AbilitySpec>> = h.specs.borrow().clone();
                for spec in specs {
                    if !spec.triggers.borrow().contains(tag) {
                        continue;
                    }
                    let off = fd(&spec.defaults, n!("AbilityDeactivationTriggers"));
                    let listed = match &off {
                        Value::List(l) => l.borrow().iter().any(|d| T::name_of(&d.get(n!("TriggerTag"))) == event),
                        _ => false,
                    };
                    if listed {
                        let insts: Vec<ObjRef> = spec.instances.borrow().clone();
                        for inst in insts {
                            if ability_of(&inst).map_or(false, |x| x.active.get()) {
                                h.end_ability(w, &inst, true);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// A phase is entered: what a fight left running, passives and dormant abilities with their projectiles, goes on through
/// phases 10 and 11 and is CANCELLED as phase 12 (CombatDeparture) begins: every ability triggered by a tag of the six
/// trigger groups, of each army's actors in the army's order and of the items each holds. Phases 13, 14 and 0 to 8 do it
/// again and cancel the celebrations of the actors themselves.
fn combat_phase_entered(w: &World, phase: i64) {
    let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| crate::natives_board::is_army(o)).cloned().collect();
    let mut held: Vec<ObjRef> = Vec::new();
    for army in &armies {
        if let Some(Value::List(l)) = army.props().get(&n!("@actors")).cloned() {
            held.extend(l.borrow().iter().filter_map(|e| e.items().first().and_then(|x| x.as_obj().cloned())));
        }
    }
    for u in held.iter().filter(|u| !crate::natives_more::pooled(u)) {
        cancel_combat_abilities(w, u);
    }
    if phase != 12 {
        for s in held.iter().filter(|u| !crate::natives_more::pooled(u)).filter_map(asc_of) {
            cancel_triggered(w, &s, n!("Combat.Celebrating"));
        }
    }
}

/// Every running ability a tag triggers is cancelled.
fn cancel_triggered(w: &World, s: &Rc<AscN>, tag: Name) {
    let specs: Vec<Rc<AbilitySpec>> = s.triggered_by(tag).iter().cloned().collect();
    for spec in specs {
        let insts: Vec<ObjRef> = spec.instances.borrow().clone();
        for inst in insts {
            if ability_of(&inst).is_some_and(|a| a.active.get()) {
                s.end_ability(w, &inst, true);
            }
        }
    }
}

/// An actor's combat abilities and its items' cancelled: those a tag of the six trigger groups starts, whatever started
/// them.
pub fn cancel_combat_abilities(w: &World, u: &ObjRef) {
    let tags: Vec<Name> = w.config.groups.iter().flat_map(|g| g.tags.iter().copied()).collect();
    let mut systems: Vec<Rc<AscN>> = asc_of(u).into_iter().collect();
    if let Some(items) = u.props().get(&n!("@items")).cloned() {
        systems.extend(items.items().iter().filter_map(|i| i.as_obj().and_then(asc_of)));
    }
    for s in &systems {
        for tag in &tags {
            cancel_triggered(w, s, *tag);
        }
    }
}

/// The combat's phase listener is bound as the game begins, after the trait subsystem's (so it hears before).
pub fn register_combat_phases(w: &World) {
    for phase in (0..=8).chain(12..=14) {
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(|w: &World, _old: i64, new: i64| combat_phase_entered(w, new));
        w.listen_phase(crate::world::DELEGATE_PHASE_ENTERED + phase, &f);
    }
}

/// The event that makes a custom magnitude calculation work out its number again. The effects that use the calculation
/// listen to it. The army is that of the effect's HOLDER, not of its source. TFTUpdateOnSourceArmyRefreshOrUnitDeath:
/// Bodyguard's GE_Bodyguard19_NonBodyguardDefenses (MMC_Bodyguard19_HasBodyguardAlive: 1 while an allied Bodyguard lives,
/// else 0) updates at its holder's army's refresh (World::refresh_army), at its deploy and at each death in that army
/// (asc::die). The other calculations have their events the same way.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CalcEvent {
    /// the army: a refresh, a deploy, a death
    ArmyOrDeath,
    /// the army, told once at the army subsystem's tick after a refresh or a changed item
    ArmyItems,
    /// the army: a unit's place or Level
    PlaceOrLevel,
    /// the army: its Level
    ArmyLevel,
    /// the army: a refresh, the Health of one of its units
    ArmyHealth,
    /// the army: a refresh, the HealthMax of one of its units
    ArmyHealthMax,
    /// the items of the holder CaptureSource names: 1 the target, 0 the instigator, else the target
    HeldItems,
    /// a trait's level changed in any army
    TraitLevels,
}

/// The event that runs a custom calculation again: its class's or the nearest native parent's. The stage, the round and
/// the overtime have theirs elsewhere (World::refresh_overtime_effects), the enemies targeting a unit too.
fn calc_event(w: &World, cls: Name) -> Option<CalcEvent> {
    const EVENTS: [(&str, CalcEvent); 11] = [
        ("TFTUpdateOnSourceArmyRefreshOrUnitDeath", CalcEvent::ArmyOrDeath),
        ("TFTUpdateOnArmyRefreshOrItemDependencyChangedMagnitudeBase", CalcEvent::ArmyItems),
        ("TFTUpdateOnArmyActorLocationOrLevelChangedMagnitudeBase", CalcEvent::PlaceOrLevel),
        ("TFTArmyLevelMagnitude", CalcEvent::ArmyLevel),
        ("TFTSourceArmyCombinedHealthMagnitude", CalcEvent::ArmyHealth),
        ("TFTSourceArmyCombinedMissingHealthMagnitude", CalcEvent::ArmyHealth),
        ("TFTSourceArmyCombinedHealthMaxMagnitude", CalcEvent::ArmyHealthMax),
        ("TFTUpdateOnHeldItemsChangedMagnitudeBase", CalcEvent::HeldItems),
        ("TFTNumActiveTraitsOnArmyMagnitude", CalcEvent::TraitLevels),
        ("TFTNumActiveTraitsOnActorMagnitude", CalcEvent::TraitLevels),
        ("TFTNumTraitsAtTierOnArmyMagnitude", CalcEvent::TraitLevels),
    ];
    if !w.image.classes.contains_key(&cls) {
        return None;
    }
    EVENTS.iter().find(|(c, _)| w.image.is_a_str(cls, c)).map(|(_, e)| *e)
}

/// A system's binding of one calculation class to its event, and its effects that use it (the first such effect binds, the
/// last one gone unbinds).
struct CalcBind {
    event: CalcEvent,
    /// the army whose event it is
    army: Weak<crate::value::Obj>,
    cls: Name,
    sys: Weak<AscN>,
    effs: Vec<Weak<Eff>>,
}

/// The bindings of a world in the order they were made, and the armies whose items event waits for the tick.
#[derive(Default)]
pub struct Calcs {
    bound: RefCell<Vec<CalcBind>>,
    waiting: RefCell<Vec<ObjRef>>,
}

fn register_calcs(w: &World, eff: &Rc<Eff>) {
    let calcs = eff.spec.calcs(w);
    if calcs.is_empty() {
        return;
    }
    let part = w.part::<Calcs>("calcs");
    let mut bound = part.bound.borrow_mut();
    close_holes(&mut bound, |b| b.sys.strong_count() == 0);
    let army = crate::natives_board::army_of(w, &eff.target.owner()).map_or(Weak::new(), |a| Rc::downgrade(&a));
    for (event, cls) in calcs.iter() {
        match bound.iter_mut().find(|b| b.cls == *cls && std::ptr::eq(b.sys.as_ptr(), Rc::as_ptr(&eff.target))) {
            Some(b) => b.effs.push(Rc::downgrade(eff)),
            None => bound.push(CalcBind { event: *event, army: army.clone(), cls: *cls, sys: Rc::downgrade(&eff.target), effs: vec![Rc::downgrade(eff)] }),
        }
    }
}

/// The units of a fight set up from given data are bound to their army's event in the order of `units` (the first bound
/// first). Those it does not name keep their places before them. The last bound hears first: when the last Bodyguard dies,
/// those who came last lose their 15 Armor and Magic Resist first.
pub fn bound_in_order(w: &World, units: &[Name]) {
    let part = w.part::<Calcs>("calcs");
    let mut bound = part.bound.borrow_mut();
    let place = |b: &CalcBind| b.sys.upgrade().and_then(|s| units.iter().position(|u| *u == s.owner_key())).filter(|_| b.event == CalcEvent::ArmyOrDeath);
    let slots: Vec<usize> = (0..bound.len()).filter(|i| place(&bound[*i]).is_some()).collect();
    let mut named: Vec<CalcBind> = Vec::new();
    for i in slots.iter().rev() {
        named.push(bound.remove(*i));
    }
    named.sort_by_key(|b| place(b));
    for (i, b) in slots.into_iter().zip(named) {
        bound.insert(i, b);
    }
}

/// The units of a fight set up from given data get the room their effect arrays had as the fight began (`rooms`: unit, its
/// array's length then, its room). The set-up may hold fewer effects than the array had: those count too, for the room grows
/// by its own size.
pub fn array_rooms(w: &World, rooms: impl Iterator<Item = (Name, usize, usize)>) {
    let units: Vec<Rc<AscN>> = w.boards.borrow().iter().flat_map(|b| b.all_units()).filter_map(|u| asc_of(&u)).collect();
    for (unit, len, room) in rooms {
        for s in units.iter().filter(|s| s.owner_key() == unit) {
            s.unseen.set(len as isize - s.array_len() as isize);
            s.room.set(room);
            if crate::env_once!("FC_PLACES").is_some() {
                eprintln!("ROOM {} holds {} of {}; given {len} of {room}", unit.as_str(), s.array_len(), s.room.get());
            }
        }
    }
}

fn unregister_calcs(w: &World, eff: &Rc<Eff>) {
    if eff.spec.calcs(w).is_empty() {
        return;
    }
    let part = w.part::<Calcs>("calcs");
    let mut bound = part.bound.borrow_mut();
    for b in bound.iter_mut() {
        b.effs.retain(|e| !std::ptr::eq(e.as_ptr(), Rc::as_ptr(eff)));
    }
    close_holes(&mut bound, |b| b.effs.is_empty());
}

/// Bindings that are gone leave their event's list, a native multicast: from the front on, each hole takes the list's last
/// entry. So when a champion bound fourth of eight is sold in the planning, the last one stands fourth from then on.
fn close_holes(bound: &mut Vec<CalcBind>, gone: impl Fn(&CalcBind) -> bool) {
    let mut i = 0;
    while i < bound.len() {
        if !gone(&bound[i]) {
            i += 1;
            continue;
        }
        let (event, army) = (bound[i].event, bound[i].army.clone());
        let last = (i..bound.len()).rev().find(|j| bound[*j].event == event && bound[*j].army.ptr_eq(&army)).unwrap_or(i);
        bound.swap(i, last);
        bound.remove(last);
    }
}

/// An event is told: the systems bound to it that `hears` it, the last bound first, each work out its effects that use the
/// class (the container walked in its order under its lock; every number of the effect, then all its modifiers put on anew).
fn calcs_refresh(w: &World, event: CalcEvent, hears: &dyn Fn(Name, &Rc<Eff>) -> bool) {
    let part = w.part::<Calcs>("calcs");
    let told: Vec<(Name, Rc<AscN>, Vec<Rc<Eff>>)> =
        part.bound.borrow().iter().rev().filter(|b| b.event == event).filter_map(|b| Some((b.cls, b.sys.upgrade()?, b.effs.iter().filter_map(|e| e.upgrade()).collect()))).collect();
    for (cls, sys, users) in told {
        if !users.first().is_some_and(|e| hears(cls, e)) {
            continue;
        }
        let _lock = sys.scope_lock();
        let effs: Vec<Rc<Eff>> = sys.effects.borrow().values().filter(|e| users.iter().any(|u| Rc::ptr_eq(u, e))).cloned().collect();
        for eff in effs {
            if !eff.removed.get() {
                sys.world_update_effect(w, &eff);
            }
        }
    }
}

/// The effects whose holder is of this army.
pub(crate) fn army_calcs(w: &World, army: &ObjRef, event: CalcEvent) {
    calcs_refresh(w, event, &|_, e| crate::natives_board::army_of(w, &e.target.owner()).is_some_and(|a| Rc::ptr_eq(&a, army)));
}

/// The events of an army's refresh: it waits for the tick's items event, then its places and Levels, its healths, and its
/// own refresh are told. Every change of a unit's place refreshes its army.
pub fn army_calcs_refresh_of(w: &World, army: &ObjRef) {
    army_waits(w, army);
    army_calcs(w, army, CalcEvent::PlaceOrLevel);
    army_calcs(w, army, CalcEvent::ArmyHealth);
    army_calcs(w, army, CalcEvent::ArmyHealthMax);
    army_or_death_told(w, army);
}

/// A unit's Health or HealthMax moved: its army's own event (inside the store), when somebody hears it.
fn army_health_told(w: &World, unit: &AscN, event: CalcEvent) {
    if !w.part::<Calcs>("calcs").bound.borrow().iter().any(|b| b.event == event) {
        return;
    }
    if let Some(army) = crate::natives_board::army_of(w, &unit.owner()).filter(|a| !crate::natives_more::pooled(a)) {
        army_calcs(w, &army, event);
    }
}

/// The army's refresh-or-death event alone: at a death in it and at the end of its deploy.
pub fn army_or_death_told(w: &World, army: &ObjRef) {
    army_calcs(w, army, CalcEvent::ArmyOrDeath);
}

/// The army waits for its items event: a refresh, a unit's Level, an item equipped, unequipped or changed.
pub fn army_waits(w: &World, army: &ObjRef) {
    let part = w.part::<Calcs>("calcs");
    let mut waiting = part.waiting.borrow_mut();
    if !waiting.iter().any(|a| Rc::ptr_eq(a, army)) {
        waiting.push(army.clone());
    }
}

/// The army subsystem's tick, after the frame's timers and before the combat update: the waiting list is taken whole and
/// each army tells its items event once.
pub fn waiting_armies_told(w: &World) {
    let waiting = std::mem::take(&mut *w.part::<Calcs>("calcs").waiting.borrow_mut());
    for army in waiting.iter().filter(|a| !crate::natives_more::pooled(a)) {
        army_calcs(w, army, CalcEvent::ArmyItems);
    }
}

/// An item came to a holder, left it or changed: the holder's own event, then its army waits.
pub fn held_items_changed(w: &World, holder: &ObjRef) {
    calcs_refresh(w, CalcEvent::HeldItems, &|cls, e| {
        let side = fd(&w.image.class_defaults(cls), n!("CaptureSource"));
        let instigator = if side.is_none() || side.i() != 0 { None } else { e.spec.source.as_ref().map(|s| s.owner()) };
        Rc::ptr_eq(&instigator.unwrap_or_else(|| e.target.owner()), holder)
    });
    if let Some(army) = crate::natives_board::army_of(w, holder) {
        army_waits(w, &army);
    }
}

/// A trait's level changed in some army: every army's counts of active traits.
pub fn trait_levels_changed(w: &World) {
    calcs_refresh(w, CalcEvent::TraitLevels, &|_, _| true);
}

/// The units whose death is told to the combat before the targeting component, when that order is given from outside
/// (events::combat_told_first). The list is told first bound first, but an entry whose object is gone leaves it as the next
/// one is bound, and the LAST one takes its place: [gone, targeting] and the combat's bind make [combat, targeting]. A
/// match has no such listener that goes: the target goes first.
#[derive(Default)]
struct CombatToldFirst(RefCell<Vec<Name>>);

pub fn note_combat_told_first(w: &World, units: Vec<Name>) {
    *w.part::<CombatToldFirst>("combat told first").0.borrow_mut() = units;
}

/// A unit whose health reached 0: it gets Damage.Status.Dead, leaves its hex and the fight's list at once. Five steps, in
/// this order: (1) the pre-death listeners (the dying actor and its killer), (2) Damage.Status.Dead, (3) the unit's
/// targeting component (no target, no face move), then the combat (the Death trigger, the dormancy, out of the fight and off
/// its hex), (4) the death listeners (WaitForActorDeath and its kinds, WaitForKill, WaitForTakedown), (5) the dying actor's
/// army's own event (army_or_death_told). So a pre-death listener sees a unit that is not Dead yet, and a death listener one
/// that is out of the fight, off its hex and without a target. No pre-death listener kills the unit again.
pub fn die(w: &World, unit: &ObjRef) {
    let _prof = crate::prof::enter(crate::n!("asc: die"));
    let Some(e) = actor_ext(unit) else { return };
    let a = e.actor().unwrap();
    let asc = a.asc.clone();
    if asc.tags.has(n!("Damage.Status.Dead")) {
        return;
    }
    let killer = unit.props().get(&n!("LastDamagingActor")).cloned().unwrap_or(Value::None);
    let before: Vec<_> = w.pre_death_listeners.borrow().clone();
    for t in before {
        t.pre_heard(w, unit, &killer);
    }
    if asc.tags.has(n!("Damage.Status.Dead")) {
        return;
    }
    asc.tags.add1(w, n!("Damage.Status.Dead"));
    // the unit's targeting component bound its listener as the unit's life began, the combat its own as the unit joined the
    // fight, and the list is told first bound first: so the target goes before the Death trigger and the rest. FaceTarget
    // with no target cancels the face move. (Who hears of it may have given the unit a target again.)
    let key = a.key;
    let target_off = || {
        a.set_target(w, None);
        crate::natives_tft::face_stored(w, unit);
    };
    let combat_first = w.part::<CombatToldFirst>("combat told first").0.borrow().contains(&key);
    if !combat_first {
        target_off();
    }
    w.emit("death", || serde_json::json!({"unit": key.as_str()}));
    let mut p = IndexMap::default();
    p.insert(n!("Target"), Value::Obj(unit.clone()));
    p.insert(n!("Instigator"), unit.props().get(&n!("LastDamagingActor")).cloned().unwrap_or(Value::None));
    asc.send_event(w, n!("Combat.Event.Death"), Some(Value::new_struct(p)));
    death_abilities(w, unit);
    // Combat.InCombat comes off (Combat.ActiveLastCombat goes on; nothing reads it). The damage component refuses a target
    // without it, so a missile landing on the dead does nothing.
    if asc.tags.has_exact(n!("Combat.InCombat")) {
        asc.tags.remove1(w, n!("Combat.InCombat"));
    }
    // the dead unit's hex is freed in the fight
    a.set_coord(w, None);
    a.left.set(true);
    // ... and at its end the removals step: the deciding death marks the winners before its other listeners hear it (what
    // one of them puts into the fight joins after the mark)
    if let Some(b) = a.board() {
        b.on_death(w, unit);
    }
    if combat_first {
        target_off();
    }
    // step 4: the death listeners, after the unit left the fight (the list as it is now: a task the steps above ended
    // has unbound)
    let __held3 = w.deaths_heard();
    for t in __held3 {
        t.heard(w, unit, &killer);
    }
    // step 5: the army's TFTUpdateOnSourceArmyRefreshOrUnitDeath effects (CalcEvent::ArmyOrDeath), and only these: the
    // army is not refreshed (the last Bodyguard dies: his allies' +15 Armor and MagicResist go right after his target is
    // cleared)
    if let Some(army) = crate::natives_board::army_of(w, unit) {
        army_or_death_told(w, &army);
    }
}

/// The registries of this part: custom magnitudes and effect components.
pub fn register(w: &mut World) {
    {
        let mut cm = w.custom_magnitudes.borrow_mut();
        cm.insert(n!("TFTTimePassedInOvertimeMagnitude"), overtime_magnitude);
        cm.insert(n!("TFTStageMagnitude"), stage_magnitude);
        cm.insert(n!("TFTArmyLevelMagnitude"), army_level_magnitude);
        cm.insert(n!("TFTSourceArmyCombinedHealthMagnitude"), army_health);
        cm.insert(n!("TFTSourceArmyCombinedHealthMaxMagnitude"), army_health_max);
        cm.insert(n!("TFTSourceArmyCombinedMissingHealthMagnitude"), army_missing_health);
        cm.insert(n!("TFTSourceMissingHealthMagnitude"), source_missing_health);
        cm.insert(n!("TFTTargetMissingHealthMagnitude"), target_missing_health);
    }
    {
        let mut ex = w.execute.borrow_mut();
        ex.insert(n!("TFTDamageEffectComponent"), damage_component);
        ex.insert(n!("TFTManaEffectComponent"), mana_component);
        ex.insert(n!("TFTHealEffectComponent"), heal_component);
        ex.insert(n!("CancelAbilityTagsGameplayEffectComponent"), cancel_ability_tags_execute);
    }
    {
        let mut ap = w.applied.borrow_mut();
        ap.insert(n!("AdditionalEffectsGameplayEffectComponent"), additional_effects_component);
        ap.insert(n!("TFTModifierEffectComponent"), modifier_component);
        ap.insert(n!("TFTCancelAbilitiesWithTagEffectComponent"), cancel_with_tag_component);
        ap.insert(n!("TFTSetLevelToTagCountEffectComponent"), level_to_tag_count_component);
        ap.insert(n!("RemoveOtherGameplayEffectComponent"), remove_other_component);
        ap.insert(n!("CancelAbilityTagsGameplayEffectComponent"), cancel_ability_tags_applied);
        ap.insert(n!("TFTChronoEffectComponent"), chrono_component_applied);
        ap.insert(n!("TFTGridSlotModifierEffectComponent"), slot_modifier_component_applied);
        ap.insert(n!("TFTRestrictToPhaseGameplayEffectComponent"), restrict_phase_applied);
        ap.insert(n!("TFTUnapplyOnPhaseChangeGameplayEffectComponent"), unapply_on_phase_change_applied);
    }
    w.removed.borrow_mut().insert(n!("TFTRestrictToPhaseGameplayEffectComponent"), phase_binds_removed);
    w.removed.borrow_mut().insert(n!("TFTUnapplyOnPhaseChangeGameplayEffectComponent"), phase_binds_removed);
    w.removed.borrow_mut().insert(n!("TFTChronoEffectComponent"), chrono_component_removed);
    w.removed.borrow_mut().insert(n!("TFTModifierEffectComponent"), modifier_component_removed);
    w.removed.borrow_mut().insert(n!("TFTGridSlotModifierEffectComponent"), slot_modifier_component_removed);
    let mut pc = w.passive_components.borrow_mut();
    for c in [
        "TargetTagsGameplayEffectComponent",
        "AssetTagsGameplayEffectComponent",
        "TargetTagRequirementsGameplayEffectComponent",
        "TFTRestrictToPhaseGameplayEffectComponent",
        "TFTLevelRestrictEffectComponent",
        "TFTShieldEffectComponent", // (component_added)
        "TFTAbilitiesEffectComponent", // (force_heard)
        "TFTTargetEffectEffectComponent", // (force_heard; target_effects.rs)
        "AbilitiesGameplayEffectComponent",
        "TFTStackGameplayEffectInstancesEffectComponent",
        "TFTPersistThroughDataPushEffectComponent", // (units.rs init_off)
        "TFTRestrictOnCombatStateEffectComponent", // (component_added, combat_told; an instant effect's test is in can_apply)
        "CustomCanApplyGameplayEffectComponent", // its test is in can_apply
        "BlockAbilityTagsGameplayEffectComponent", // its blocks follow the effect's force: turn_on / turn_off
        "TFTStoredHealthEffectComponent", // (component_added, components_attribute_changed, component_gone)
        // acts at a star-up only (combinable.rs merges the used copies' effects into the staying unit's); at an application
        // it does nothing
        "TFTCombinableEffectComponent",
    ] {
        pc.push(Name::new(c));
    }
}

// ====================================================================================================================
/// TFTChronoEffectComponent plays timelines on its owner through the timeline subsystem.
///   executed: an instant effect, or a periodic execution with bPlayOnPeriodicExecute: ChronoDef plays.
///   added, with bPlayWhileInhibited (and not periodic): plays now, one per active effect.
///   inhibition changes, not bPlayWhileInhibited: inhibited -> its timelines stop; uninhibited (and not periodic) -> plays.
///   removed: its timelines stop, then OnRemovedChronoDef plays.
///   stack count changed, with bPlayOnStackCountChange: plays.
/// Actors: 1 the effect's target, 2 the context's effect causer when it lives and is not pooled, else (and 0) the
/// instigator. Source: 1 the chrono target, 2 the causer (else the owner), 0 the owner. The causer is the projectile the
/// effect came from (SpecContext::causer).
fn chrono_actor(which: i64, spec: &Rc<SpecN>, target: &Rc<AscN>) -> Value {
    let causer = || spec.causer().filter(|c| !crate::natives_more::pooled(c));
    match which {
        1 => Value::Obj(target.owner()),
        2 if causer().is_some() => causer().map_or(Value::None, Value::Obj),
        _ => spec.source.as_ref().map(|s| Value::Obj(s.owner())).unwrap_or(Value::None),
    }
}

/// `capped`: at an execution and at a stack change the timeline has a duration of 30 s, its maximum (it stops when more than
/// that has passed since its first update); when added, uninhibited or removed it has none. The component binds no callback
/// and keeps no handle: nothing restarts it.
fn chrono_component_play(w: &World, comp: &ObjRef, key: Name, spec: &Rc<SpecN>, target: &Rc<AscN>, capped: bool) -> Option<Rc<crate::chrono::Player>> {
    let cd = match comp.get_n(key) {
        Value::Obj(o) => o,
        _ => return None,
    };
    let owner = chrono_actor(comp.get_n(n!("ChronoOwner")).i(), spec, target);
    let Value::Obj(o) = &owner else { return None };
    if crate::natives_more::pooled(o) {
        return None;
    }
    let tgt = chrono_actor(comp.get_n(n!("ChronoTarget")).i(), spec, target);
    let src = match comp.get_n(n!("ChronoSource")).i() {
        1 => tgt.clone(),
        2 => spec.causer().filter(|c| !crate::natives_more::pooled(c)).map_or(owner.clone(), Value::Obj),
        _ => owner.clone(),
    };
    let p = crate::natives_tft::subsystem_play(w, &cd, owner, src, tgt, 1.0, 0.0, None).1;
    if capped {
        p.max_duration.set(Some(30.0));
    }
    Some(p)
}

/// One set of timelines per active effect.
fn chrono_component_start(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    if eff.chronos.borrow().iter().any(|p| p.playing.get()) {
        return;
    }
    if let Some(p) = chrono_component_play(w, comp, n!("ChronoDef"), &eff.spec, &eff.target, false) {
        eff.chronos.borrow_mut().push(p);
    }
}

/// Each of the effect's timelines gets its end time now (it ends at its next update).
fn chrono_component_stop(eff: &Rc<Eff>) {
    for p in std::mem::take(&mut *eff.chronos.borrow_mut()) {
        if p.playing.get() {
            p.stop_requested.set(true);
        }
    }
}

fn chrono_components(spec: &Rc<SpecN>) -> Vec<ObjRef> {
    spec.components().into_iter().filter(|c| c.cls == n!("TFTChronoEffectComponent")).collect()
}

fn chrono_component_applied(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    match eff {
        None => {
            chrono_component_play(w, comp, n!("ChronoDef"), spec, target, true);
        }
        Some(e) => {
            if comp.get_n(n!("bPlayOnPeriodicExecute")).truthy() {
                return;
            }
            // with bPlayWhileInhibited now; else when it comes into force (chrono_component_inhibition)
            if comp.get_n(n!("bPlayWhileInhibited")).truthy() {
                chrono_component_start(w, comp, e);
            }
        }
    }
}

fn chrono_component_inhibition(w: &World, comp: &ObjRef, eff: &Rc<Eff>, inhibited: bool) {
    if comp.get_n(n!("bPlayWhileInhibited")).truthy() {
        return;
    }
    if inhibited {
        chrono_component_stop(eff);
    } else if !comp.get_n(n!("bPlayOnPeriodicExecute")).truthy() {
        chrono_component_start(w, comp, eff);
    }
}

fn chrono_component_removed(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    chrono_component_stop(eff);
    chrono_component_play(w, comp, n!("OnRemovedChronoDef"), &eff.spec, &eff.target, false);
}

fn chrono_component_periodic(w: &World, eff: &Rc<Eff>) {
    for comp in chrono_components(&eff.spec) {
        if comp.get_n(n!("bPlayOnPeriodicExecute")).truthy() {
            chrono_component_play(w, &comp, n!("ChronoDef"), &eff.spec, &eff.target, true);
        }
    }
}

/// TFTGridSlotModifierEffectComponent: its owner must be a TFTGridSlot; adds GridSlotModifierData at the slot on the
/// source's army with the source actor, toggles activation on inhibition, and removes it on removal.
fn slot_modifier_component_applied(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let Some(e) = eff else { return };
    let owner = target.owner();
    let Some(slot) = crate::natives_board::slot_of(&owner) else { return };
    let Some(data) = comp.get_n(n!("GridSlotModifierData")).as_obj().cloned() else { return };
    let Some(source) = spec.source.as_ref().map(|s| s.owner()) else { return };
    let Some(army) = crate::natives_board::army_of(w, &source) else { return };
    let id = crate::natives_board::add_slot_modifier(w, &army, crate::natives_board::army_frame(&army, slot.coord), &data, Value::Obj(source));
    if e.inhibited.get() {
        crate::natives_board::set_slot_modifier_active(w, &army, id, false);
    }
    e.slot_modifiers.borrow_mut().push((army, id));
}

fn slot_modifier_component_inhibition(w: &World, eff: &Rc<Eff>, inhibited: bool) {
    let mods = eff.slot_modifiers.borrow().clone();
    for (army, id) in mods {
        crate::natives_board::set_slot_modifier_active(w, &army, id, !inhibited);
    }
}

fn slot_modifier_component_removed(w: &World, _comp: &ObjRef, eff: &Rc<Eff>) {
    let mods = std::mem::take(&mut *eff.slot_modifiers.borrow_mut());
    for (army, id) in mods {
        crate::natives_board::remove_slot_modifier(w, &army, id);
    }
}
