//! What the scripts print into the texts of augments, traits and items while a match runs (the game's "dynamic tooltip data"): the
//! champion Luxury Subscription gives, the trait We Stick Together drew. No rule of play reads it; a player does.
//!
//! Augments and traits keep, per army, a list of (what the text belongs to, then key -> the data it prints and which part of the data:
//! 0 its name, 1 its description); items keep theirs by the item's actor. A key printed again is overwritten, else it comes to the end.
//! An army that is dead or back in the pool has no list: nothing is kept. A ghost gets none of it.
//! Every player sees it: the text that opens over an augment or a trait asks the list of THAT actor's army, whoever looks, so an
//! opponent's prints as one's own does.

use crate::augments::army_v;
use crate::charms_match::ArmyWorld;
use crate::items::items_of;
use crate::n;
use crate::value::*;
use crate::py::{arg, reg};
use crate::vm::Ctx;
use crate::world::World;

/// Where it is kept: on the army (augments and traits), on the item's actor.
const KEPT: &str = "@printed";

/// One thing a text prints.
#[derive(Clone, Debug, PartialEq)]
pub struct Printed {
    /// the augment, trait or item whose text it is
    pub by: Name,
    /// the place in the text (a gameplay tag; a trait's plain text: its name)
    pub key: Name,
    /// the data whose name (part 0) or description (part 1) stands there; of a plain text: the text itself (part TEXT)
    pub data: Vec<Name>,
    pub part: i64,
}

/// Printed::part of a plain text (SetDynamicTooltipString).
pub const TEXT: i64 = -1;

fn name(v: &Value) -> Name {
    match v {
        Value::Obj(o) => crate::data_modifiers::asset(o).name,
        Value::Str(s) => *s,
        _ => n!("None"),
    }
}

/// `on`: the army or the item actor that keeps it.
fn print(on: &ObjRef, by: Name, key: Name, data: Vec<Value>, part: i64) {
    let kept = n!(KEPT);
    let have = on.props().get(&kept).cloned();
    let list = match have {
        Some(Value::List(l)) => l,
        _ => {
            let new = Value::new_list(Vec::new());
            on.set(kept, new.clone());
            let Value::List(l) = new else { unreachable!() };
            l
        }
    };
    let row = Value::new_list(vec![Value::Str(by), Value::Str(key), Value::Int(part), Value::new_list(data.iter().map(|d| Value::Str(name(d))).collect())]);
    let at = list.borrow().iter().position(|r| is_at(r, by, key));
    match at {
        Some(i) => list.borrow_mut()[i] = row,
        None => list.borrow_mut().push(row),
    }
}

fn is_at(row: &Value, by: Name, key: Name) -> bool {
    let r = row.items();
    name(&r[0]) == by && name(&r[1]) == key
}

fn rows(on: &ObjRef, out: &mut Vec<Printed>) {
    let kept = on.props().get(&n!(KEPT)).cloned().unwrap_or(Value::None);
    out.extend(kept.items().iter().map(|r| {
        let r = r.items();
        Printed { by: name(&r[0]), key: name(&r[1]), part: r[2].i(), data: r[3].items().iter().map(name).collect() }
    }));
}

/// All that the texts of a player's augments, traits and items print now: the army's in the order they were first printed, then its units'
/// items (board, bench). It is the same for its own player and for an opponent who looks (the header).
pub fn printed_of(aw: &ArmyWorld) -> Vec<Printed> {
    let mut out = Vec::new();
    rows(&aw.army, &mut out);
    for (_, u) in aw.units.borrow().iter() {
        items_of(&Value::Obj(u.clone())).iter().for_each(|i| rows(i, &mut out));
    }
    out
}

/// A fight outside the match (carry.rs): the armies' texts go with them.
pub fn carry(from: &ObjRef, to: &ObjRef) {
    if let Some(Value::List(l)) = from.props().get(&n!(KEPT)).cloned() {
        to.set(n!(KEPT), Value::new_list(l.borrow().clone())); // (the rows are never changed in place)
    }
}

/// (Army, AugmentData or TraitData, Key, Data, DataComponentType); ...Array: Data is a list.
fn on_army(w: &World, _: &Ctx, a: &[Value]) -> Value {
    if let (Some(army), Value::Obj(_)) = (army_v(w, &arg(a, 0)), arg(a, 1)) {
        let data = match arg(a, 3) {
            Value::List(l) => l.borrow().clone(),
            one => vec![one],
        };
        print(&army, name(&arg(a, 1)), crate::tags::name_of(&arg(a, 2)), data, arg(a, 4).i());
    }
    Value::None
}

pub fn register(w: &mut World) {
    reg(w, &["TFTAugmentSubsystem::SetDynamicTooltipData", "TFTTraitSubsystem::SetDynamicTooltipData", "TFTTraitSubsystem::SetDynamicTooltipDataArray"], on_army);
    reg(w, &["TFTTraitSubsystem::SetDynamicTooltipString"], |w, _, a| {
        if let (Some(army), Value::Obj(t)) = (army_v(w, &arg(a, 0)), arg(a, 1)) {
            print(&army, name(&Value::Obj(t)), name(&arg(a, 2)), vec![arg(a, 3)], TEXT);
        }
        Value::None
    });
    // (Army, AugmentData, Key)
    reg(w, &["TFTAugmentSubsystem::ClearDynamicTooltipData"], |w, _, a| {
        let kept = army_v(w, &arg(a, 0)).and_then(|army| army.props().get(&n!(KEPT)).cloned());
        if let Some(Value::List(l)) = kept {
            let (by, key) = (name(&arg(a, 1)), crate::tags::name_of(&arg(a, 2)));
            l.borrow_mut().retain(|r| !is_at(r, by, key));
        }
        Value::None
    });
    // (Army, Item, Key, Data, DataComponentType): the army is asked for being there alone
    reg(w, &["TFTItemSubsystem::SetDynamicTooltipData"], |w, _, a| {
        let item = arg(a, 1).as_obj().filter(|o| crate::items::item_of(o).is_some_and(|i| !i.a.destroyed.get())).cloned();
        if let (Some(_), Some(item)) = (army_v(w, &arg(a, 0)), item) {
            let by = crate::items::item_of(&item).and_then(|i| i.a.data.borrow().as_ref().map(|d| crate::data_modifiers::asset(d).name)).unwrap_or(n!("None"));
            print(&item, by, crate::tags::name_of(&arg(a, 2)), vec![arg(a, 3)], arg(a, 4).i());
        }
        Value::None
    });
    // the names of a list in one text (Dr. Mundo's champions under contract, the one caller): the data's names, not the words
    // the player reads
    reg(w, &["TFTTooltipSubsystem::JoinListText"], |_, _, a| Value::str(&arg(a, 0).items().iter().map(|n| name(n).as_str().to_owned()).collect::<Vec<_>>().join(", ")));
    // a trait's own picture in its text: no script of 19.2 calls it
    reg(w, &["TFTTraitSubsystem::SetDynamicTooltipDescriptionIcon"], |_, _, _| Value::None);
}

impl crate::env::Env {
    /// What the texts of player `q`'s augments, traits and items print now, for whoever looks (printed_of); a board given from outside
    /// (set_fight_board) prints nothing.
    pub fn printed(&self, q: usize) -> Vec<Printed> {
        self.army_shown(q).filter(|_| self.fight_board(q).is_none()).map_or_else(Vec::new, |aw| printed_of(&aw))
    }
}
