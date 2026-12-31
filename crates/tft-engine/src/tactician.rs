//! The players' tacticians: one actor a player, for the scripts that look for it (TFTTacticianSubsystem::FindTactician,
//! TFTArmyFunctionLibrary::GetTacticianForArmy): Bard's flights go to it when the bench is full and give his army
//! experience there, and a 3-star Teemo's timelines carry the enemy's in place of him.
//! It is held by its army alone: in no list of the army, no grid, no board's units and not among World::actors, so no
//! target rule, overlap or walk over the units meets it. It is a TFTActor with a tactician's data (a script asks whether
//! the data is one).
//! Its place is the marker of the arena its army stands on: at home the home marker, as the guest of a fight the
//! opponent marker. The markers are alike in all eight arenas.

use std::rc::Rc;

use crate::asc::{actor_ext, is_actor, ActorN};
use crate::n;
use crate::natives_board::is_army;
use crate::py::*;
use crate::value::*;
use crate::world::World;

/// The tactician of the army's player; none for a ghost army (it has no player).
pub fn of_army(w: &World, army: &ObjRef) -> Option<ObjRef> {
    if !is_army(army) || crate::natives_more::player_of(w, army).is_none() {
        return None;
    }
    let known = army.props().get(&n!("@tactician")).and_then(|v| v.as_obj().cloned());
    let t = known.unwrap_or_else(|| {
        let key = actor_ext(army).unwrap().actor().unwrap().key;
        let (obj, a) = ActorN::make(w, n!("TFTActor"), Name::new(&format!("Tactician@{key}")));
        *a.data.borrow_mut() = data(w);
        a.left.set(true);
        obj.set(n!("@army"), Value::Obj(army.clone()));
        obj.set_ext(Rc::new(a));
        army.set(n!("@tactician"), Value::Obj(obj.clone()));
        obj
    });
    stand(w, army, &t);
    Some(t)
}

/// A tactician's data (which one a player wears changes nothing in play): the image's first.
fn data(w: &World) -> Option<ObjRef> {
    let path = *w.image.memo("tactician data", || {
        w.image.raw_order.iter().find(|p| w.image.raw[*p]["class"].as_str() == Some("TFTTacticianData") && !p.as_str().contains(".Default__")).copied()
    });
    path.and_then(|p| w.image.object(p))
}

/// The arena's markers and its hex (0, 0), from the arena's middle
const HOME_MARKER: (f64, f64) = (-621.56, -812.23);
const OPPONENT_MARKER: (f64, f64) = (664.46, 832.14);
const FIRST_HEX: (f64, f64) = (-622.44, -578.98);
/// The height of both markers. It moves a missile to a tactician by a frame at most, never a fight.
pub const MARKER_Z: f64 = 70.0;

fn stand(w: &World, army: &ObjRef, t: &ObjRef) {
    let (ae, te) = (actor_ext(army).unwrap(), actor_ext(t).unwrap());
    let (a, t) = (ae.actor().unwrap(), te.actor().unwrap());
    t.team.set(a.team.get());
    if let Some(board) = a.board() {
        let hex = w.grid.position_for(board.arena.get(), (0, 0));
        let marker = if a.team.get() == 0 { HOME_MARKER } else { OPPONENT_MARKER };
        t.pos.set((hex.0 + marker.0 - FIRST_HEX.0, hex.1 + marker.1 - FIRST_HEX.1));
        *t.board.borrow_mut() = Some(Rc::downgrade(&board));
    }
}

pub fn is_tactician(o: &ObjRef) -> bool {
    is_actor(o) && o.name.as_str().starts_with("Tactician@")
}

fn answer(t: Option<ObjRef>) -> Value {
    t.map(Value::Obj).unwrap_or(Value::None)
}

pub fn register(w: &mut World) {
    // (Player)
    reg(w, &["TFTTacticianSubsystem::FindTactician"], |w, _, a| {
        answer(arg(a, 0).as_obj().and_then(|p| crate::natives_shop::army_from_obj(w, p)).and_then(|army| of_army(w, &army)))
    });
    // (Army): the army's player's
    reg(w, &["TFTArmyFunctionLibrary::GetTacticianForArmy"], |w, _, a| answer(arg(a, 0).as_obj().and_then(|army| of_army(w, army))));
    reg(w, &["TFTTacticianSubsystem::IsTactician"], |_, _, a| b(arg(a, 0).as_obj().is_some_and(is_tactician)));
}
