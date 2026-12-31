//! A player's action on his commander (Commander actor, ActionTag). The data has no TFTCommanderData, so no player has a
//! commander and the env has no action for it.

use std::rc::Rc;

use crate::asc::asc_of;
use crate::n;
use crate::value::{Name, ObjRef, Value};
use crate::world::World;

/// The player presses the action `tag` on the commander: the commander's abilities bound to exactly that tag start, with no
/// payload and none of its children's. In this order it is refused when the actor is missing or pooled, its data is no
/// TFTCommanderData, the player is pooled, or the commander is another player's. False: refused.
pub fn commander_action(w: &World, player: &ObjRef, commander: &ObjRef, tag: Name) -> bool {
    if !crate::asc::is_actor(commander) || crate::natives_more::pooled(commander) {
        return false;
    }
    let data = crate::army_events::actor_data(&Value::Obj(commander.clone()));
    if !data.as_obj().is_some_and(|d| w.image.is_a(d.cls, n!("TFTCommanderData"))) {
        return false;
    }
    if crate::natives_more::pooled(player) || !crate::natives_more::player_of(w, commander).is_some_and(|p| Rc::ptr_eq(&p, player)) {
        return false;
    }
    if let Some(s) = asc_of(commander) {
        s.try_activate_by_tag(w, tag, None);
    }
    true
}
