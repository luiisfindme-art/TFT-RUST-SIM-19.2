//! Data modifiers (Set 19): a data source's components standing in for an actor's own data components while the modifier lasts
//! (hero augments' ability overrides, forms such as K'Sante's All Out, tooltip overrides).
//!
//! An effect with a TFTDataModifierEffectComponent adds one modifier to its target and takes it away when it is removed. The
//! filter's tags are turned into component classes through the registry (data_component_tags_setN.json in the data folder). The
//! source's components taken: with no filter, those of a class the actor's data also has; with one, those of a registered
//! class. None taken: no modifier.
//!
//! The engine's actor reads its data parts as the named fields of its data object, so the actor's data becomes a copy of its
//! own data with the taken components put in place of the same class's (later modifiers over earlier ones); a component of a
//! class the data lacks is added to its Components. Removing rebuilds the copy from the rest. The listeners of each component
//! class that changed are told (rebuild).
//!
//! AddDataModifierGlobal keeps its modifier on the actors that stand on the data now; no 19.2 script calls it.

use std::collections::HashMap;
use std::rc::Rc;

use crate::asc::actor_ext;
use crate::n;
use crate::py::*;
use crate::value::*;
use crate::world::World;

/// The registry: tag -> component class (data_component_tags_setN.json in the data folder)
fn registry() -> &'static HashMap<String, String> {
    static R: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        let p = tft_match::data_file("data_component_tags");
        let j: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap();
        j["tags"].as_array().unwrap().iter().filter_map(|t| Some((t["tag"].as_str()?.to_owned(), t["class"].as_str()?.to_owned()))).collect()
    })
}

#[derive(Default)]
struct Book {
    next: i64,
    /// actor (pointer; the entry holds the actor, so the address is not reused while it stands) -> (the actor, its modifiers in
    /// order: (id, components)). The modifiers apply to whatever data is the top of the actor's stack: a push or pop keeps them
    /// (units.rs push_data / pop_data take `effective`), and an add or remove rebuilds from the current top.
    actors: HashMap<usize, (ObjRef, Vec<(i64, Vec<ObjRef>)>)>,
}

#[derive(Default)]
pub struct Modifiers(std::cell::RefCell<Book>);

fn book(w: &World) -> Rc<Modifiers> {
    w.part::<Modifiers>("data modifiers")
}

fn components(d: &ObjRef) -> Vec<ObjRef> {
    d.get_n(n!("Components")).items().into_iter().filter_map(|c| c.as_obj().cloned()).collect()
}

/// The source's components the modifier takes.
fn taken(w: &World, own: &ObjRef, source: &ObjRef, tags: &[Name]) -> Vec<ObjRef> {
    let reg = registry();
    let classes: Vec<Name> = tags.iter().filter_map(|t| reg.get(t.as_str())).map(|c| Name::new(c)).collect();
    let own_classes: Vec<Name> = components(own).iter().map(|c| c.cls).collect();
    components(source)
        .into_iter()
        .filter(|c| {
            if tags.is_empty() {
                own_classes.iter().any(|k| w.image.is_a(c.cls, *k))
            } else {
                classes.iter().any(|k| w.image.is_a(c.cls, *k))
            }
        })
        .collect()
}

/// The data an actor stands on with `top` the top of its stack: top with the actor's modifiers' components in place
/// (top itself when it has none).
pub fn effective(w: &World, actor: &ObjRef, top: &ObjRef) -> ObjRef {
    let top = asset(top);
    let b = book(w);
    let book = b.0.borrow();
    match book.actors.get(&(Rc::as_ptr(actor) as usize)) {
        Some((_, mods)) if !mods.is_empty() => modified(w, &top, mods),
        _ => top,
    }
}

/// The actor's data rebuilt from the top of its stack (the asset behind its data) and its modifiers, and the listeners of the
/// component classes that changed told, in the order of the source's components (`moved`: those the modifier brought or took
/// away): Ability and Calc each the whole re-initialisation (both: twice), ActorRole the role's swap alone (Yone's form of
/// magic: his abilities, numbers and running attack are untouched), GameplayTags those tags. (A Trait component would recount
/// its army's traits, but no modifier brings one; the rest are pictures and texts, or read when next asked.)
fn rebuild(w: &World, actor: &ObjRef, moved: &[ObjRef]) {
    let Some(e) = actor_ext(actor) else { return };
    let Some(a) = e.actor() else { return };
    let Some(old) = a.data.borrow().clone() else { return };
    let new = effective(w, actor, &old);
    *a.data.borrow_mut() = Some(new.clone());
    for c in moved {
        let holds = |f: &str| {
            let (x, y) = (old.get_n(Name::new(f)), new.get_n(Name::new(f)));
            !same(&x, &y) && [x, y].iter().any(|v| v.as_obj().is_some_and(|o| Rc::ptr_eq(o, c)))
        };
        if holds("AbilityComponent") || holds("CalcComponent") {
            crate::units::reinit_top(w, actor, &new);
        } else if holds("RoleDataComponent") {
            crate::units::swap_role(w, actor, &new);
        } else if holds("GameplayTagsComponent") {
            crate::units::swap_data_tags(w, actor, &new);
        }
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a.as_obj(), b.as_obj()) {
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

/// A copy of the actor's own data with its modifiers' components in place.
fn modified(w: &World, own: &ObjRef, mods: &[(i64, Vec<ObjRef>)]) -> ObjRef {
    let copy = w.make_obj(own.cls, own.name, own.defaults(), own.outer());
    for (k, v) in own.props().iter() {
        copy.set(*k, v.clone());
    }
    copy.set(n!("@data_asset"), Value::Obj(asset(own)));
    let mut comps = components(own);
    for (_, list) in mods {
        for c in list {
            // the named field holding a component of that class, and the Components entry
            let fields: Vec<Name> = copy
                .props()
                .iter()
                .chain(own.defaults().iter())
                .filter(|(_, v)| v.as_obj().map_or(false, |o| w.image.is_a(o.cls, c.cls) || w.image.is_a(c.cls, o.cls)))
                .map(|(k, _)| *k)
                .collect();
            for f in fields {
                if f != n!("Components") {
                    copy.set(f, Value::Obj(c.clone()));
                }
            }
            match comps.iter().position(|o| w.image.is_a(o.cls, c.cls) || w.image.is_a(c.cls, o.cls)) {
                Some(i) => comps[i] = c.clone(),
                None => comps.push(c.clone()),
            }
        }
    }
    copy.set(n!("Components"), Value::new_list(comps.into_iter().map(Value::Obj).collect()));
    copy
}

/// Adds a modifier to an actor: its id, None when it took nothing.
pub fn add(w: &World, actor: &ObjRef, source: &ObjRef, tags: &[Name]) -> Option<i64> {
    let e = actor_ext(actor)?;
    let a = e.actor()?;
    let key = Rc::as_ptr(actor) as usize;
    let b = book(w);
    let own = asset(&a.data.borrow().clone()?);
    let list = taken(w, &own, source, tags);
    if list.is_empty() {
        return None;
    }
    let id = {
        let mut book = b.0.borrow_mut();
        book.next += 1;
        let id = book.next;
        book.actors.entry(key).or_insert_with(|| (actor.clone(), Vec::new())).1.push((id, list.clone()));
        id
    };
    rebuild(w, actor, &list);
    Some(id)
}

/// RemoveDataModifier: whether it was there.
pub fn remove(w: &World, id: i64) -> bool {
    let b = book(w);
    let actor = {
        let mut book = b.0.borrow_mut();
        let mut found = None;
        for (_, (actor, mods)) in book.actors.iter_mut() {
            if let Some(k) = mods.iter().position(|(i, _)| *i == id) {
                found = Some((actor.clone(), mods.remove(k).1));
                break;
            }
        }
        found
    };
    match actor {
        Some((a, list)) => {
            rebuild(w, &a, &list);
            true
        }
        None => false,
    }
}

fn handle(w: &World, ids: Vec<i64>) -> Value {
    let _ = w;
    st(&[("Ids", Value::new_list(ids.into_iter().map(Value::Int).collect())), ("Owner", Value::None)])
}

fn handle_ids(v: &Value) -> Vec<i64> {
    v.get(n!("Ids")).items().into_iter().map(|x| x.i()).collect()
}

fn filter_tags(v: &Value) -> Vec<Name> {
    crate::tags::names(v)
}

/// TFTDataModifierEffectComponent added to an effect: the modifier on the effect's target, kept by the effect.
fn component_applied(w: &World, comp: &ObjRef, _spec: &Rc<crate::asc::SpecN>, target: &Rc<crate::asc::AscN>, eff: Option<&Rc<crate::asc::Eff>>) {
    let Some(source) = comp.get_n(n!("DataSource")).as_obj().cloned() else { return };
    let tags = filter_tags(&comp.get_n(n!("ComponentTagFilter")));
    let owner = target.owner();
    if let Some(id) = add(w, &owner, &source, &tags) {
        if let Some(e) = eff {
            w.part::<EffectModifiers>("effect data modifiers").0.borrow_mut().insert(Rc::as_ptr(e) as usize, (Rc::downgrade(e), id));
        }
    }
}

/// The modifier each effect keeps, by the effect's address with a weak hold on it: an entry whose effect is gone is not
/// taken for a new effect at the same address.
#[derive(Default)]
pub struct EffectModifiers(std::cell::RefCell<HashMap<usize, (std::rc::Weak<crate::asc::Eff>, i64)>>);

/// Removed with its effect.
fn component_removed(w: &World, _comp: &ObjRef, eff: &Rc<crate::asc::Eff>) {
    let got = w.part::<EffectModifiers>("effect data modifiers").0.borrow_mut().remove(&(Rc::as_ptr(eff) as usize));
    if let Some((held, id)) = got {
        if held.upgrade().is_some_and(|h| Rc::ptr_eq(&h, eff)) {
            remove(w, id);
        }
    }
}

pub fn register(w: &mut World) {
    w.applied.borrow_mut().insert(n!("TFTDataModifierEffectComponent"), component_applied);
    w.removed.borrow_mut().insert(n!("TFTDataModifierEffectComponent"), component_removed);
    reg(w, &["TFTDataSubsystem::AddDataModifierToActor"], |w, _, a| {
        let (Some(actor), Some(source)) = (arg(a, 0).as_obj().cloned(), arg(a, 1).as_obj().cloned()) else { return handle(w, Vec::new()) };
        let ids = add(w, &actor, &source, &filter_tags(&arg(a, 2))).into_iter().collect();
        handle(w, ids)
    });
    reg(w, &["TFTDataSubsystem::AddDataModifierGlobal"], |w, _, a| {
        let (Some(target), Some(source)) = (arg(a, 0).as_obj().cloned(), arg(a, 1).as_obj().cloned()) else { return handle(w, Vec::new()) };
        let tags = filter_tags(&arg(a, 2));
        let actors: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| actor_ext(o).map_or(false, |e| e.actor().and_then(|x| x.data.borrow().clone()).map_or(false, |d| d.name == target.name))).cloned().collect();
        let ids = actors.iter().filter_map(|o| add(w, o, &source, &tags)).collect();
        handle(w, ids)
    });
    reg(w, &["TFTDataSubsystem::RemoveDataModifier"], |w, _, a| {
        let mut any = false;
        for id in handle_ids(&arg(a, 0)) {
            any |= remove(w, id);
        }
        b(any)
    });
}

/// The data asset behind an actor's data: the engine's modified copy (above) stands for the asset itself. What is compared or
/// handed to a script as the actor's data is the asset: GetActorData / GetCharacterData,
/// TFTRemoveIfNotSpecifiedChampionTargetRule. With the copy compared, a search for a champion by its data would miss one that
/// has a modifier (Annie with her hero augment, GA_Annie19_HeroAugment_Manager).
pub fn asset(d: &ObjRef) -> ObjRef {
    match d.props().get(&n!("@data_asset")) {
        Some(Value::Obj(o)) => o.clone(),
        _ => d.clone(),
    }
}
