//! Clones: TFTActorLibrary::MakeActorCloningContext / AddCloningContextParams, TFTActor::CloneActor and TFTArmy::AddActorClone.
//!
//! AddActorClone(Actor, Location, Lifetime, Slot, CloningContext):
//!   1. an invalid or destroyed actor: None.
//!   2. the clone is an actor of the source's current data (its data stack's top), owned by the army; then the clone operations
//!      on it.
//!   3. the clone operations: the attributes: one instant effect overriding every attribute of the clone's attribute sets with
//!      the source's value, but those in the context's ExcludedAttributes; the ability levels: each ability spec tagged
//!      Ability.AddedFromActorData takes the actor's level; the loose tag Actor.Clone once; the relation linked (the clone's
//!      CloneSource, the source's Clones); with bCloneItems set, each of the source's items cloned and equipped on the clone;
//!      with bAutoBroadcast the source's cloned event.
//!   4. GE_Clone applied to the clone by its own ability system at level 1.
//!   5. the army takes it: Slot >= 0 and the location's grid holds that slot: onto it; else, a Bench location or an army
//!      already deploying: not added; else to a free place.
//!
//! The clone's army entry keeps its Lifetime; the army ends EndOfRound and CombatOnly actors at its phase changes
//! (natives_more.rs army_lifetimes). A clone made in a fight's own world goes with that world.

use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_board::is_army;
use crate::py::*;
use crate::value::*;
use crate::world::World;

/// ETFTArmyLocation
const BOARD: i64 = 1;

fn alive(o: &ObjRef) -> bool {
    actor_ext(o).map_or(false, |e| !e.actor().unwrap().destroyed.get())
}

/// The clones a fight set up from given armies has on its board from the start and no script has asked for yet (fight_play setup).
#[derive(Default)]
pub struct RecordedClones(pub std::cell::RefCell<Vec<ObjRef>>);

/// The army's given clone of a unit of this data, handed out once; None when it has no more.
fn recorded_clone(w: &World, army: &ObjRef, source: &ObjRef) -> Option<ObjRef> {
    let data = |u: &ObjRef| actor_ext(u).and_then(|e| e.actor().unwrap().data.borrow().clone()).map(|d| crate::data_modifiers::asset(&d).name);
    let part = w.part::<RecordedClones>("recorded clones");
    let mut left = part.0.borrow_mut();
    let k = left.iter().position(|u| data(u) == data(source) && crate::natives_board::army_of(w, u).is_some_and(|a| Rc::ptr_eq(&a, army)))?;
    let clone = left.remove(k);
    link(source, &clone);
    Some(clone)
}

/// The context's first params struct of a kind, told by its field (the structs here carry no type name):
/// the items' has bCloneItems, the attributes' ExcludedAttributes.
fn params(ctx: &Value, field: Name) -> Option<Value> {
    ctx.get(n!("ContextParams")).items().into_iter().find(|p| p.as_struct().map_or(false, |s| s.borrow().contains_key(&field)))
}

/// The clone operations on any actor with nothing excluded (an army, an augment's actor, a trait's, an item's): the base
/// values, ability levels, Actor.Clone and the link.
pub fn clone_values(w: &World, source: &ObjRef, clone: &ObjRef) {
    clone_operations(w, source, clone, &[]);
}

/// The clone operations on a new actor that apply to any actor: the attributes, the ability levels, the
/// loose tag, the relation. `excluded`: the attributes not copied.
fn clone_operations(w: &World, source: &ObjRef, clone: &ObjRef, excluded: &[Name]) {
    let (Some(from), Some(to)) = (asc_of(source), asc_of(clone)) else { return };
    // one instant effect, an Override of each attribute of the clone's sets with the source's BASE value (the source has no
    // such set: 0). What the source's running effects add is not the clone's; the effects that follow a clone bring it
    // themselves (follow_clone)
    let names: Vec<Name> = to.attrs.borrow().keys().copied().collect();
    for nm in names {
        if excluded.contains(&nm) {
            continue;
        }
        let v = if from.has_attr(nm) { from.base(nm) } else { 0.0 };
        to.set_base(w, nm, v);
    }
    // the specs tagged Ability.AddedFromActorData take the actor's level
    if to.has_attr(n!("Level")) {
        let level = to.value(n!("Level")) as i64;
        let specs: Vec<_> = to.specs.borrow().clone();
        for spec in specs {
            if spec.stat.tags.contains(&n!("Ability.AddedFromActorData")) && spec.level.get() != level {
                to.set_ability_level(w, &spec, level);
            }
        }
    }
    to.tags.add1(w, n!("Actor.Clone"));
    link(source, clone);
}

/// The clone's CloneSource and the source's Clones.
fn link(source: &ObjRef, clone: &ObjRef) {
    clone.set(n!("CloneSource"), Value::Obj(source.clone()));
    match source.get_n(n!("Clones")) {
        Value::List(l) => l.borrow_mut().push(Value::Obj(clone.clone())),
        _ => source.set(n!("Clones"), Value::new_list(vec![Value::Obj(clone.clone())])),
    }
}

/// CloneActor for a unit: the new unit, or None. The clone is spawned from the source's data stack top, the asset: a data
/// modifier on the source (data_modifiers.rs, its copy) is not the clone's data. `army`: the spawn's Owner, before its data
/// starts: the clone's scripts find it as they start.
pub fn clone_unit(w: &World, source: &ObjRef, ctx: &Value, army: Option<&ObjRef>) -> Option<ObjRef> {
    let e = actor_ext(source)?;
    let x = e.actor().unwrap();
    let data = crate::data_modifiers::asset(&x.data.borrow().clone()?);
    let clone = crate::natives_more::spawn_owned(w, &Value::Obj(data), Some((x.pos.get(), x.pos_z.get())), x.star.get(), &|u| {
        if let Some(a) = army {
            u.set(n!("@army"), Value::Obj(a.clone()));
        }
    })?;
    if ctx.get(n!("bCopyActorDataStack")).truthy() {
        // (no script of the data sets it)
        w.count_missing("TFTArmy::AddActorClone (bCopyActorDataStack)");
    }
    let excluded: Vec<Name> = params(ctx, n!("ExcludedAttributes")).map_or(Vec::new(), |p| p.get(n!("ExcludedAttributes")).items().iter().filter_map(attr_name).collect());
    clone_operations(w, source, &clone, &excluded);
    // the items, cloned one by one
    let ghost = army.is_some_and(|a| a.props().get(&n!("@ghost")).is_some_and(|v| v.truthy()));
    let mut left: Vec<ObjRef> = Vec::new();
    if params(ctx, n!("bCloneItems")).map_or(false, |p| p.get(n!("bCloneItems")).truthy()) {
        for item in crate::items::items_of(&Value::Obj(source.clone())) {
            if !alive(&item) {
                continue;
            }
            let Some(d) = actor_ext(&item).and_then(|ie| ie.actor().unwrap().data.borrow().clone()) else { continue };
            // the item's clone is put on by TryEquipItem, with every test of it. The tags an effect lent it with
            // (Item.Equippable.IgnoreItemCapacity) are not the clone's: a copy of the pair Thief's Gloves lent finds no room
            // beside the gloves (they take three places), whose own clone lends its source's pair itself (GA_ThiefsGloves_C).
            let (made, _) = crate::items::spawn_item(w, &d, &clone);
            clone_operations(w, &item, &made, &[]);
            if crate::items::try_equip(w, &made, &clone) != crate::items::EQUIPPED {
                left.push(made);
            }
        }
    }
    // (a ghost army's are tried once more when the unit stands in it: ghost_items; any other clone's go)
    if ghost {
        clone.set(n!("@not equipped"), Value::new_list(left.into_iter().map(Value::Obj).collect()));
    } else {
        left.iter().for_each(|i| crate::items::unequip(w, i));
    }
    // bAutoBroadcast: the source's cloned event follows at once (a ghost army's units are cloned with it off and told
    // after the ghost is deployed: engine_match.rs create_ghost_army)
    if ctx.get(n!("bAutoBroadcast")).truthy() {
        follow_clone(w, source, &clone);
    }
    Some(clone)
}

/// The copies a ghost's unit could not take as it was made, tried once more now that it stands in its army; what fails again is destroyed.
pub fn ghost_items(w: &World, clone: &ObjRef) {
    let left = clone.props().get(&n!("@not equipped")).cloned().unwrap_or(Value::None).items();
    clone.set(n!("@not equipped"), Value::None);
    for i in left.iter().filter_map(|v| v.as_obj()) {
        if crate::items::try_equip(w, i, clone) != crate::items::EQUIPPED {
            crate::items::unequip(w, i);
        }
    }
}

/// CloneActor for an item: a new item of the TOP data of the source's stack (what a push put there: the stack
/// itself is not copied), then the clone operations on it. Its player is the source's until a script sets another.
fn clone_item(w: &World, source: &ObjRef) -> Option<ObjRef> {
    let e = actor_ext(source)?;
    let data = e.actor().unwrap().data.borrow().clone()?;
    let owner = e.holder().filter(|o| alive(o)).or_else(|| source.outer.borrow().clone().filter(|o| alive(o)))?;
    let (item, _) = crate::items::spawn_item(w, &data, &owner);
    clone_values(w, source, &item);
    Some(item)
}

/// The source's cloned event. What hears it: each active effect of the source with a TFTCloneWhenActorClonedEffectComponent
/// (Pentakill's Gathering Storm, Heart of Steel, the Sprykin rider's mark): an effect of the same class at its level, made by
/// the clone's ability system with the effect's instigator, or that instigator's own clone standing in the clone's army (the
/// first of its clones), the STACK COUNT copied, then the set-by-caller magnitudes, and applied to the clone; an instigator
/// that is gone or back in its pool: no copy at all. The last bound hears it first: the effects in reverse order of coming.
pub fn follow_clone(w: &World, source: &ObjRef, clone: &ObjRef) {
    if !alive(source) || !alive(clone) {
        return;
    }
    let (Some(from), Some(to)) = (asc_of(source), asc_of(clone)) else { return };
    let marked: Vec<Rc<Eff>> = from
        .effects
        .borrow()
        .values()
        .filter(|e| !e.removed.get() && comps_of(&e.spec.defn).iter().any(|c| w.image.is_a(c.cls, n!("TFTCloneWhenActorClonedEffectComponent"))))
        .cloned()
        .collect();
    let army = crate::natives_board::army_of(w, clone);
    for e in marked.iter().rev() {
        if e.removed.get() {
            continue;
        }
        let Some(by) = e.spec.source.as_ref().and_then(|s| s.owner.upgrade()).filter(|o| alive(o)) else { continue };
        let mut inst = e.spec.source.clone();
        if let Some(army) = army.as_ref() {
            for c in by.get_n(n!("Clones")).items() {
                if let Some(c) = c.as_obj().filter(|o| alive(o)) {
                    if crate::natives_board::army_of(w, c).map_or(false, |a| Rc::ptr_eq(&a, army)) {
                        inst = asc_of(c);
                        break;
                    }
                }
            }
        }
        let spec = SpecN::new(w, e.spec.cls, e.spec.level.get(), inst, None);
        spec.stacks.set(e.stacks.get());
        *spec.set_by_caller.borrow_mut() = e.spec.set_by_caller.borrow().clone();
        apply_spec(w, &spec, Some(&to));
    }
}

pub fn register(w: &mut World) {
    // MakeActorCloningContext(bAutoBroadcast): no actors, bAutoBroadcast as asked, no data stack copy, no params, no results.
    reg(w, &["TFTActorLibrary::MakeActorCloningContext"], |_, _, a| {
        st(&[
            ("SourceActor", Value::None),
            ("CloneActor", Value::None),
            ("CloneOwner", Value::None),
            ("bAutoBroadcast", b(opt(a, 0, b(false)).truthy())),
            ("bCopyActorDataStack", b(false)),
            ("ContextParams", Value::new_list(Vec::new())),
            ("ContextResults", Value::new_list(Vec::new())),
        ])
    });
    // AddCloningContextParams(CloningContext, Params): a params struct appended to ContextParams; the context returned. No
    // params: unchanged.
    reg(w, &["TFTActorLibrary::AddCloningContextParams"], |_, _, a| {
        let ctx = match arg(a, 0) {
            Value::Struct(s) => Value::new_struct(s.borrow().clone()),
            _ => return Value::None,
        };
        if let Value::Struct(p) = arg(a, 1) {
            let mut list = ctx.get(n!("ContextParams")).items();
            list.push(Value::new_struct(p.borrow().clone()));
            ctx.as_struct().unwrap().borrow_mut().insert(n!("ContextParams"), Value::new_list(list));
        }
        ctx
    });
    // TFTActor::CloneActor(CloningContext) (GA_Rakan19_UniqueTrait_SpawnClones_C copies Rakan's items for his clones): the
    // clone, on nobody and in no army; the script gives it its player and its holder (TryEquipItem).
    reg(w, &["TFTActor::CloneActor"], |w, c, a| {
        let Some(source) = c.obj.clone().filter(|o| alive(o) && !crate::natives_more::pooled(o)) else { return Value::None };
        // (the clones of a fight set up from given armies wear theirs already)
        if w.replay_setup.get() {
            return Value::None;
        }
        let ctx = match arg(a, 0) {
            Value::Struct(s) => Value::new_struct(s.borrow().clone()),
            _ => Value::new_struct(Default::default()),
        };
        let made = if crate::items::item_of(&source).is_some() {
            clone_item(w, &source)
        } else if source.cls == n!("TFTCharacter") {
            clone_unit(w, &source, &ctx, None)
        } else {
            w.count_missing("TFTActor::CloneActor (neither a unit nor an item)");
            None
        };
        made.map_or(Value::None, Value::Obj)
    });
    reg(w, &["TFTArmy::AddActorClone"], |w, c, a| {
        let Some(army) = c.obj.clone().filter(|o| is_army(o)) else { return Value::None };
        let Some(source) = arg(a, 0).as_obj().filter(|o| alive(o)).cloned() else { return Value::None };
        if w.replay_setup.get() {
            return recorded_clone(w, &army, &source).map_or(Value::None, Value::Obj);
        }
        let (location, lifetime, slot) = (opt(a, 1, int(0)).i(), opt(a, 2, int(0)).i(), opt(a, 3, int(-1)).i());
        let ctx = match arg(a, 4) {
            Value::Struct(s) => Value::new_struct(s.borrow().clone()),
            _ => Value::new_struct(Default::default()),
        };
        let Some(clone) = clone_unit(w, &source, &ctx, Some(&army)) else { return Value::None };
        if let Some(s) = asc_of(&clone) {
            s.apply_to_self(w, n!("GE_Clone_C"), 1.0, 1, None);
        }
        let cols = w.grid.cols as i64;
        let coord = if slot >= 0 { Some((slot.div_euclid(cols) as i32, slot.rem_euclid(cols) as i32)) } else { None };
        let world_army = crate::natives_board::army_entries(&army).is_some();
        let added = crate::natives_more::add_to_army_as(w, &Value::Obj(army.clone()), &Value::Obj(clone.clone()), location, coord, lifetime);
        if added != 0 {
            // (an army that does not take it is its owner no more)
            clone.props_mut().shift_remove(&n!("@army"));
        }
        if added == 0 && world_army {
            // the army's world of a match player: the match's army takes the clone as a unit (charms_match.rs)
            let items = params(&ctx, n!("bCloneItems")).map_or(false, |p| p.get(n!("bCloneItems")).truthy());
            crate::natives_more::tell_match(w, &Value::Obj(army.clone()), &Value::Obj(clone.clone()), 0, location, if location == BOARD { -1 } else { slot }, Some((&source, items)));
            // the entry's lifetime (natives_more.rs set_lifetime; its end: army_lifetimes)
            crate::natives_more::set_lifetime(&army, &clone, lifetime);
        }
        Value::Obj(clone)
    });
}
