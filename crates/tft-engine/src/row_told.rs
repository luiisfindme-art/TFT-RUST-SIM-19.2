//! What a fight's row says of a side as the fight begins, read from the actors that fight. The same for the match's own
//! fights, for those outside it and for one asked about in the planning (Env::told). A key left out = not told, never a
//! guess; what a key cannot leave out (a mark, a quest not begun) is named in "home_untold".

use serde_json::{json, Value as J};
use tft_match::frame::Match;

use crate::asc::asc_of;
use crate::carry::stack;
use crate::n;
use crate::value::*;
use crate::world::World;

/// The version these lines are of ("row").
pub const ROW: u32 = 4;

/// The names "home_untold" can hold, in a fixed order. "quests": how the prismatic quests stand (a null beside a trait
/// is then no "none begun"); "favourite": Heartsteel's; "star": who has Dr. Mundo's contract; "collab": which champions
/// the match drew; "charms": Baron Nashor's instruments held; "stack": the units' own counters.
pub const UNTOLD: [&str; 6] = ["quests", "favourite", "star", "collab", "charms", "stack"];

/// The numbers of "more", per unit (its own Stack: Viego's swords, Kennen's and Illaoi's).
pub const MORE: [&str; 6] = ["OutgoingDamageMultiplier", "IncomingHealMultiplier", "IncomingShieldMultiplier", "ManaPerSecond", "ManaPerAttack", "Stack"];

/// A unit's marks: a clone 1, Heartsteel's first favourite 2, its second 4, Dr. Mundo's star 8, one of the match's
/// Collab champions 32 (16 is not used here). `chosen`: whom Heartsteel takes by itself as the fight begins
/// (will_choose).
fn marks(u: &ObjRef, clone: bool, chosen: &[Option<ObjRef>; 2]) -> u32 {
    let tags = [(favourites()[0], 2), (favourites()[1], 4), (n!("Set19.Trait.RecordMogul.IsStar"), 8)];
    let is = |k: usize| chosen[k].as_ref().is_some_and(|x| std::rc::Rc::ptr_eq(x, u));
    let collab = crate::traits::contributions(u).values().any(|(t, n)| *n > 0 && t.name == n!("DA_Collab19"));
    clone as u32 | asc_of(u).map_or(0, |s| tags.iter().filter(|t| s.tags.has(t.0)).map(|t| t.1).sum()) | (is(0) as u32) << 1 | (is(1) as u32) << 2 | (collab as u32) << 5
}

fn favourites() -> [Name; 2] {
    [n!("Set19.Trait.Heartsteel.Selected.Selected1"), n!("Set19.Trait.Heartsteel.Selected.Selected2")]
}

/// Whom Heartsteel will make its favourites as the fights begin, where the player has chosen none:
/// GA_Heartsteel19_BonusManager_C waits for phase 9's first moment and then, with NumBiases (CT_Heartsteel19 by the
/// trait's level) of 1 or more, runs AutoSelectBias for the first, with 2 for both: nobody on the board carries the tag
/// -> the first of TR_Add_StrongestUnits_C among the Heartsteel champions that carry neither. The rule itself is asked,
/// nothing is put on anybody. So the favourite of the fight is told before it, the same in a row and in a question.
fn will_choose(w: &World, army: &ObjRef) -> [Option<ObjRef>; 2] {
    let mut out = [None, None];
    let Some(a) = crate::traits::kept_of(w, army).and_then(|k| k.actors.borrow().get(&n!("DA_Heartsteel19")).cloned()) else { return out };
    let level = asc_of(&a).map_or(0.0, |s| s.value(n!("Level")));
    let table = Name::new("/Set_19/Traits/Heartsteel/Trait/CT_Heartsteel19.CT_Heartsteel19");
    let biases = if level > 0.0 { w.image.curve(table, "NumBiases", level).unwrap_or(0.0) } else { 0.0 };
    let Some(t) = a.ext_ref().and_then(|e| e.actor().and_then(|x| x.data.borrow().clone())).map(|d| crate::data_modifiers::asset(&d)) else { return out };
    let pick = |class: &str, settings: &[(&str, Value)]| -> Vec<ObjRef> {
        let rule = crate::natives_board::made_rule(w, Name::new(class), settings);
        crate::traits::picked_by(w, army, &Value::Obj(rule))
    };
    let tag = |k: usize| crate::py::st(&[("TagName", Value::Str(favourites()[k]))]);
    let open: Vec<usize> = (0..2).filter(|&k| biases >= (k + 1) as f64 && pick("TR_Add_WithTag_C", &[("TagToCheck", tag(k)), ("IncludeEnemies", Value::Bool(false))]).is_empty()).collect();
    if open.is_empty() {
        return out;
    }
    let strongest = pick("TR_Add_StrongestUnits_C", &[("TraitRequirement", Value::Obj(t)), ("TagsToIgnore", Value::new_list(vec![tag(0), tag(1)])), ("ReturnNUnits", Value::Int(2))]);
    for (k, u) in open.into_iter().zip(strongest) {
        out[k] = Some(u);
    }
    out
}

/// The traits of an army: [trait data, TraitCount, Level in force, its prismatic quest (1 done, 0 not, null none begun), [[1 to 9, number], ..]]
/// for every trait actor with a count, a level or a number that is not 0.
fn traits(w: &World, army: &ObjRef) -> Option<(Vec<J>, Option<u8>)> {
    let kept = crate::traits::kept_of(w, army)?;
    let (mut out, mut side) = (Vec::new(), None);
    for (name, a) in kept.actors.borrow().iter() {
        let Some(s) = asc_of(a) else { continue };
        let (count, level) = (a.get_n(n!("TraitCount")).i(), s.value_or(n!("Level"), 0.0) as i64);
        let numbers: Vec<J> = crate::traits::TRAIT_NUMBERS.iter().enumerate().filter_map(|(i, k)| Some((i + 1, s.value_or(Name::new(k), 0.0))).filter(|x| x.1 != 0.0)).map(|(i, v)| json!([i, v])).collect();
        if name.as_str() == "DA_TrueDamage19" {
            side = Some(if crate::shown::stands_on_win_side(&s) { 1 } else { 2 });
        }
        if count != 0 || level != 0 || !numbers.is_empty() {
            out.push(json!([name.as_str(), count, level, crate::traits::prismatic_state(army, *name).map(|d| d as u8), numbers]));
        }
    }
    Some((out, side))
}

/// Side `key` ("home" or "away") of player p into the row: `units` the actors that stand for his board, in the order of `board`
/// (engine_match.rs board_told). Nothing is told when the two lists are not the same units.
pub fn side(w: &World, m: &Match, key: &str, p: usize, board: &J, units: &[ObjRef], rec: &mut J) {
    let Some(rows) = board.as_array().filter(|r| r.len() == units.len() && !r.is_empty()) else { return };
    let a = &m.players[p].shop.army;
    let clones: Vec<bool> = a.board_listed().iter().filter(|&&u| a.units[u].coord.is_some()).map(|&u| a.units[u].clone).collect();
    let army = crate::natives_board::army_of(w, &units[0]);
    let chosen = army.as_ref().map_or([None, None], |a| will_choose(w, a));
    let mut told = Vec::new();
    for (i, (r, u)) in rows.iter().zip(units).enumerate() {
        let of = stack(u);
        // (a ghost's unit is made of its source's present data alone: Seraphine or Sona in her form has no other under
        // it. She is known by her source, and told as he is)
        let is_row = |d: &Name| d.as_str() == r[0].as_str().unwrap_or("");
        let base = crate::natives_more::base_data(u).map(|d| d.name);
        let base = base.filter(is_row).or_else(|| u.get_n(n!("CloneSource")).as_obj().and_then(crate::natives_more::base_data).map(|d| d.name).filter(is_row)).or(base);
        let (Some(top), Some(s)) = (of.last().map(|x| x.0.name), asc_of(u)) else { return };
        if !base.is_some_and(|b| is_row(&b)) && !is_row(&top) {
            return; // (another unit: the lists went apart)
        }
        let items: Vec<J> = crate::items::items_of(&Value::Obj(u.clone())).iter().filter_map(|i| i.ext_ref()?.actor()?.data.borrow().as_ref().map(|d| json!(crate::data_modifiers::asset(d).name.as_str()))).collect();
        let clone = clones.len() == rows.len() && clones[i];
        told.push(json!([top.as_str(), s.value_or(n!("Level"), 1.0) as i64, r[2], r[3], items, marks(u, clone, &chosen), base.filter(|b| *b != top).map(|b| b.as_str().to_owned())]));
    }
    rec[key] = J::Array(told);
    rec[format!("{key}_level")] = json!(m.players[p].shop.level);
    if let Some((t, side)) = army.and_then(|a| traits(w, &a)) {
        rec[format!("{key}_traits")] = J::Array(t);
        if let Some(s) = side {
            rec[format!("{key}_true_damage")] = json!(s);
        }
    }
    if let Some(c) = crate::staged::cards_told(units.iter()) {
        rec[format!("{key}_shop")] = json!(c);
    }
}

/// What is of the match, not of a side.
pub fn of_match(m: &Match, rec: &mut J) {
    rec["row"] = json!(ROW);
    rec["encounter"] = json!(m.encounters.as_ref().and_then(|e| e.name.clone()));
    rec["variation"] = json!(m.variation.iter().map(|x| x.as_str()).collect::<Vec<_>>());
}
