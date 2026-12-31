//! Units in a player's planning world that the match must hear about: the units standing in the shop as actors, and the star
//! level a script gives a unit. Registered after shop_events (natives.rs), so these are the engine's answers.
//!
//! A unit standing in a shop slot holds ONE copy of the pool whatever Level a script gives it, and goes on holding one once it is
//! bought: a unit follows its Level only from the moment it comes into an army, and coming into one changes nothing by itself. A
//! charm in the shop has no Level: its data brings no level attributes (Baron's instruments: TFTDamageTrackingAttributes only).
//!
//! A re-made unit (RecreateActorWithData): a new actor is spawned from the data and the kept attributes' BASE values become its
//! bases. Then, in this order, the old one's items are put on it, the army moves the old one off the grid and adds the new one at
//! its place (charms_match.rs replace_in_army), and the shop pool lets the new one hold the copies of its data its Level stands
//! for (none if the old actor held none). Then the old actor is released and the army hears it leave. The match's unit stays the
//! same unit, with the new data.

use tft_match::shop::{Pool, Shop, ShopData, UnitId};

use crate::asc::*;
use crate::n;
use crate::natives_gas::asc_v;
use crate::py::*;
use crate::value::*;
use crate::world::World;

/// The match's unit gets the Level a script set on its actor: kept within 0 .. LevelMax; a unit of the army whose Level changed
/// then holds NumCopiesToStarUp ^ (Level - 1) copies of the pool, one in a shop slot goes on holding 1.
pub fn unit_level(shop: &mut Shop, data: &ShopData, pool: &mut Pool, id: UnitId, level: i64) {
    let army = &mut shop.army;
    if id >= army.units.len() {
        return;
    }
    let was = std::mem::replace(&mut army.units[id].level, level.clamp(0, army.level_max as i64) as u32);
    // the slot of a unit standing in the shop follows its Level: the price is the cost x the copies that Level needs, and a bulk
    // purchase takes only slots of level 1
    for s in shop.slots.iter_mut().filter(|s| s.actor == Some(id)) {
        s.level = army.units[id].level.max(1);
    }
    if army.holds(id) && army.units[id].level != was {
        holds_its_levels_copies(army, data, pool, id);
    }
}

/// The unit holds the copies of its data its Level stands for (the Level kept within 1 .. LevelMax).
fn holds_its_levels_copies(army: &mut tft_match::shop::Army, data: &ShopData, pool: &mut Pool, id: UnitId) {
    let copies = match data.row_of(army.units[id].data).and_then(|r| r.copies_to_star_up) {
        Some(n) if n != 0 => n,
        _ => 3,
    };
    let lvl = army.units[id].level.min(army.level_max).max(1);
    army.units[id].set_pool_count(pool, copies.pow(lvl - 1));
}

/// The shop of the actor's own player, else of the one in whose name the script runs (a shop slot's unit is of no army).
fn shop_of_actor(w: &World, actor: &Value) -> Option<std::rc::Rc<dyn crate::natives_shop::ShopBridge>> {
    let own = actor.as_obj().and_then(|o| crate::natives_board::army_of(w, o)).and_then(|a| crate::natives_shop::shop_of_army(w, &a));
    own.or_else(|| crate::natives_shop::shop(w))
}

// ---------------------------------------------------------------------------------------------------- natives
pub fn register(w: &mut World) {
    // the actor has an ability system with the Level attribute's set
    reg(w, &["TFTAbilitySubsystem::HasActorLevel"], |_, _, a| b(asc_v(&arg(a, 0)).map_or(false, |s| s.has_attr(n!("Level")))));
    // the Level's base; then the match's unit the actor stands for, if any (through the shop bridge)
    reg(w, &["TFTAbilitySubsystem::SetActorLevel"], |w, _, a| {
        let actor = arg(a, 0);
        let level = arg(a, 1);
        if let Some(s) = asc_v(&actor) {
            s.set_base(w, n!("Level"), level.f());
        }
        if let (Some(o), Some(sh)) = (actor.as_obj(), shop_of_actor(w, &actor)) {
            sh.set_unit_level(w, o, level.i());
        }
        Value::None
    });
    // an actor that stands for a unit of the army is made anew from the data (remake_unit, remake_actor)
    reg(w, &["TFTActorSubsystem::RecreateActorWithData"], |w, _, a| {
        let (data, actor, persist) = (arg(a, 0), arg(a, 1), arg(a, 2));
        let got = match (data.as_obj(), actor.as_obj(), shop_of_actor(w, &actor)) {
            (Some(d), Some(o), Some(sh)) if alive(o) && o.get(n!("@shop_unit")).is_none() => sh.recreate_unit(w, o, d, &persist),
            _ => None,
        };
        match got {
            Some(Ok(new)) => Value::Obj(new),
            Some(Err(why)) => {
                w.count_missing(why);
                Value::None
            }
            None => {
                w.count_missing("TFTActorSubsystem::RecreateActorWithData (an actor that is no unit of the army)");
                Value::None
            }
        }
    });
}

// ---------------------------------------------------------------------------------------------------- re-made units
/// The match's side of a re-made unit: None when the data is no unit of the shop; else the unit becomes the data's at the Level
/// kept and its new star level is given back. The old data's copies are the pool's again and it holds the new data's by its Level
/// (a unit that held none holds none).
pub fn remake_unit(shop: &mut Shop, data: &ShopData, pool: &mut Pool, id: UnitId, name: &str, level: Option<i64>) -> Option<u32> {
    let nm = tft_match::Name::new(name);
    data.row_of(nm)?;
    let level = level.unwrap_or(shop.army.units[id].level as i64);
    shop.army.units[id].data = nm;
    unit_level(shop, data, pool, id, level);
    holds_its_levels_copies(&mut shop.army, data, pool, id);
    Some(shop.army.units[id].level)
}

/// The attributes to persist that the old actor has, with their BASE values, in the list's order.
pub fn kept_attributes(old: &ObjRef, persist: &Value) -> Vec<(Name, f64)> {
    let mut kept = Vec::new();
    let Some(s) = asc_of(old) else { return kept };
    for attribute in persist.items() {
        if let Some(name) = attr_name(&attribute) {
            if s.has_attr(name) {
                kept.push((name, s.base(name)));
            }
        }
    }
    kept
}

/// The engine's side of a re-made unit: the new actor made from the data with the kept attributes, of the old one's army,
/// standing nowhere yet and with no item (Bridge::recreate_unit goes on).
pub fn remake_actor(w: &World, army: &ObjRef, old: &ObjRef, name: &str, level: u32, kept: &[(Name, f64)]) -> ObjRef {
    let new = crate::units::make_unit_of(w, army, name, (0, 0), level as i64, crate::charms_match::next_unit_id(w, crate::units::class_named(w, name)));
    // it stands with the old one's root rotation
    if let (Some(from), Some(to)) = (actor_ext(old), actor_ext(&new)) {
        let f = from.actor().unwrap().forward.get();
        crate::world::spawn_rotation(w, to.actor().unwrap(), f.1.atan2(f.0));
    }
    if let Some(s) = asc_of(&new) {
        for (n, v) in kept {
            if *n != n!("Level") && s.has_attr(*n) {
                s.set_base(w, *n, *v);
            }
        }
    }
    {
        let e = new.ext_ref().unwrap();
        let x = e.actor().unwrap();
        x.coord.set(None);
        x.left.set(true);
        *x.board.borrow_mut() = None;
    }
    crate::asc::set_army(w, &new, army);
    new
}

/// An actor of the world, not destroyed.
fn alive(o: &ObjRef) -> bool {
    o.ext_ref().map_or(false, |e| e.actor().map_or(false, |x| !x.destroyed.get()))
}
