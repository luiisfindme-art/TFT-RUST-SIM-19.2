//! A prop that turns an item into another one after some rounds: the TFTItemConverterComponent on the prop's actor holds what
//! is converted into what and for how long, and only tells it: it counts nothing and makes nothing (the prop's ability scripts
//! do both). The ability task TFTAbilityTask_WaitForItemConversionCancelled hears the player's cancel. No blueprint of 19.2 has
//! the component and no script calls any of this: it stands ready for a set that does. The player's button is the env's
//! CANCEL_CONVERSION (env.rs), legal while EngineCharms::conversion_to_cancel names a prop (never with 19.2's data).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use crate::asc::*;
use crate::n;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::value::*;
use crate::vm::Ctx;
use crate::world::World;

/// A fresh component of a prop's actor: no source item, no target data, the duration -1: "not told yet", not 0 rounds. One an
/// actor.
pub fn converter_component(w: &World, prop: &ObjRef) -> ObjRef {
    if let Some(Value::Obj(c)) = prop.props().get(&n!("@item_converter")).cloned() {
        return c;
    }
    let mut d = Fields::default();
    d.insert(n!("SourceItemHandle"), Value::None);
    d.insert(n!("TargetItemData"), Value::None);
    d.insert(n!("ConversionDuration"), Value::Int(-1));
    let c = w.make_obj(n!("TFTItemConverterComponent"), n!("ItemConverterComponent"), Rc::new(d), Some(prop.clone()));
    prop.set(n!("@item_converter"), Value::Obj(c.clone()));
    c
}

/// The actor's converter: one it was given, or that its blueprint class lists among its components.
pub fn converter_of(w: &World, prop: &ObjRef) -> Option<ObjRef> {
    if let Some(Value::Obj(c)) = prop.props().get(&n!("@item_converter")).cloned() {
        return Some(c);
    }
    let classes = w.image.memo("classes with an item converter", || {
        let raw = w.image.raw_order.iter().filter(|p| w.image.raw[*p]["class"].as_str() == Some("TFTItemConverterComponent"));
        raw.filter_map(|p| w.image.raw[p]["outer"].as_str().map(|o| Name::new(o.rsplit(['.', ':']).next().unwrap_or("").trim_start_matches("Default__")))).collect::<Vec<Name>>()
    });
    classes.contains(&prop.cls).then(|| converter_component(w, prop))
}

/// Each write tells its list at once, whatever stood there before: a script's delegate of the component, with the component and
/// the new value.
fn write(w: &World, c: &Ctx, key: Name, v: Value, told: Value, list: Name) {
    let Some(o) = c.obj.clone() else { return };
    o.set(key, v);
    w.fire(&o.get(list).unwrap_or(Value::None), &[Value::Obj(o.clone()), told]);
}

fn live(v: &Value) -> Option<&ObjRef> {
    v.as_obj().filter(|o| is_actor(o) && !crate::natives_more::pooled(o))
}

/// The one place a player has for a waiting task, by the player.
#[derive(Default)]
struct Places(RefCell<Vec<(ObjRef, Weak<WaitCancelled>)>>);

/// TFTAbilityTask_WaitForItemConversionCancelled.
pub struct WaitCancelled {
    base: TaskBase,
    actor: Option<ObjRef>,
}
crate::task_obj!(WaitCancelled, "WaitForItemConversionCancelled");

impl WaitCancelled {
    fn player(&self, w: &World) -> Option<ObjRef> {
        let actor = self.actor.as_ref().filter(|a| !crate::natives_more::pooled(a))?;
        crate::natives_more::player_of(w, actor)
    }
}

impl Task for WaitCancelled {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    /// The avatar's player has one place: this task takes it from whoever held it.
    fn activate(self: Rc<Self>, w: &World) {
        if let Some(p) = self.player(w) {
            let part = w.part::<Places>("item conversion cancels");
            let mut places = part.0.borrow_mut();
            places.retain(|x| !Rc::ptr_eq(&x.0, &p));
            places.push((p, Rc::downgrade(&self)));
        }
    }
    /// The end empties the place, whoever holds it by now.
    fn cleanup(&self, w: &World) {
        if let Some(p) = self.player(w) {
            w.part::<Places>("item conversion cancels").0.borrow_mut().retain(|x| !Rc::ptr_eq(&x.0, &p));
        }
    }
}

fn waiting(w: &World, player: &ObjRef) -> Option<Rc<WaitCancelled>> {
    let place = w.part::<Places>("item conversion cancels").0.borrow().iter().find(|x| Rc::ptr_eq(&x.0, player)).map(|x| x.1.clone());
    place?.upgrade()
}

/// Whether an ability of the player's waits for the cancel now.
pub fn waited_for(w: &World, player: &ObjRef) -> bool {
    waiting(w, player).is_some()
}

/// The player's cancel: the waiting task hears it, its ability active, with no word of which prop it was. False: nobody waits.
pub fn cancel_conversion(w: &World, player: &ObjRef) -> bool {
    match waiting(w, player) {
        Some(t) => {
            t.base.fire(w, n!("OnCancelled"), &[]);
            true
        }
        None => false,
    }
}

/// A prop among these actors whose conversion the player can cancel now: a source item in it, and an ability that waits.
pub fn cancellable(w: &World, player: &ObjRef, actors: &[ObjRef]) -> Option<ObjRef> {
    waiting(w, player)?;
    actors.iter().find(|a| converter_of(w, a).is_some_and(|c| live(&c.get_n(n!("SourceItemHandle"))).is_some())).cloned()
}

pub fn register(w: &mut World) {
    // told the item's DATA, none for one that is missing, garbage or pooled
    reg(w, &["TFTItemConverterComponent::SetSourceItem"], |w, c, a| {
        let item = arg(a, 0);
        let data = live(&item).map_or(Value::None, |_| crate::army_events::actor_data(&item));
        write(w, c, n!("SourceItemHandle"), item, data, n!("OnSourceItemUpdated"));
        Value::None
    });
    reg(w, &["TFTItemConverterComponent::SetTargetItemData"], |w, c, a| {
        write(w, c, n!("TargetItemData"), arg(a, 0), arg(a, 0), n!("OnTargetItemUpdated"));
        Value::None
    });
    reg(w, &["TFTItemConverterComponent::SetConversionDuration"], |w, c, a| {
        let rounds = int(arg(a, 0).i());
        write(w, c, n!("ConversionDuration"), rounds.clone(), rounds, n!("OnDurationUpdated"));
        Value::None
    });
    // no task for an ability that is none or over (ability_over); its Actor is the ability's avatar
    reg(w, &["TFTAbilityTask_WaitForItemConversionCancelled::WaitForItemConversionCancelled"], |w, _, a| {
        let ability = arg(a, 0);
        let Some(ab) = ability.as_obj().and_then(ability_of).filter(|_| !crate::natives_gas::ability_over(&ability)) else { return Value::None };
        let actor = Some(ab.asc().owner());
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForItemConversionCancelled"), &ability, |base| WaitCancelled { base, actor });
        Value::Obj(o)
    });
}
