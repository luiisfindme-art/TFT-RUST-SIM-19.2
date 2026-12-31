//! Loot made by scripts: a grant that packages data in a loot orb (GrantDataToRecipient / GrantContentToArmy with
//! Destination Loot, or of a TFTLootData), the orb's own rewards (TFTLoot::AddReward), the loot spawned for an army
//! (SpawnLootForArmy, SpawnLootForArmyWithPlacement). Each such loot is written down in the world's grants as a
//! struct {what: "loot", t, army, data: the TFTLootData, rewards: a list, source, loot: the TFTLoot}; `rewards` is the
//! same list as the loot's AddedRewards. Every loot a script makes has bTrackSystemRewards false.
//!
//! Loot may always be handed out and every placement resolves (the engine has no arena); a loot of an army without a
//! player (a ghost's) stays among the world's grants, as each player takes its own army's only; every data granted with
//! Destination Loot is packaged the same way; a TFTLoot stands nowhere (it has no place, only what new_loot gives it).
//!
//! Registered after natives_shop (natives.rs): GrantDataToRecipient and GrantContentToArmy are answered here.

use crate::fx::IndexMap;
use crate::n;
use crate::natives_board::ArmyN;
use crate::natives_shop::Grants;
use crate::py::*;
use crate::tables::{current_round_index, loaded};
use crate::value::*;
use crate::world::World;

/// ETFTGrantContentDeliveryDestination::Loot
pub const LOOT: i64 = 3;

fn loot_data_of(w: &World, v: &Value) -> Option<ObjRef> {
    loaded(w, v).filter(|d| w.image.is_a(d.cls, n!("TFTLootData")))
}

/// The world's loots, counted (the TFTLoot's name).
#[derive(Default)]
pub struct LootsMade(pub std::cell::Cell<usize>);

/// A TFTLoot as it drops: what it holds, the round it is of (RoundIndexGranted: the round it DROPS in, however late it is
/// opened), and, being a TFTActor, an ability system with its data's effects, in their order at level 1 (a mushroom of
/// Bundle o' Shrooms has the tag Augment.Variant.BonusGift.IgnoreLoot by one) and its data's own tags.
/// It is one of its army's active loots until it is collected with nothing left in it (loot_events.rs collected).
pub fn new_loot(w: &World, army: Value, loot_data: &ObjRef, rewards: Value, source: Value, track: bool) -> ObjRef {
    let cls = n!("TFTLoot");
    let made = w.part::<LootsMade>("loots made");
    let k = made.0.get();
    made.0.set(k + 1);
    let loot = w.make_obj(cls, Name::new(&format!("TFTLoot_{k}")), w.image.class_defaults(cls), None);
    loot.set(n!("AddedRewards"), rewards);
    loot.set(n!("bTrackSystemRewards"), b(track));
    loot.set(n!("bCanConvertToCurrency"), b(loot_data.get_n(n!("bConvertToCurrency")).truthy()));
    loot.set(n!("RoundIndexGranted"), int(current_round_index(w)));
    loot.set(n!("OriginalSource"), source);
    *loot.n.borrow_mut() = st(&[("data", Value::Obj(loot_data.clone())), ("army", army.clone())]);
    let system = w.make_obj(n!("TFTAbilitySystemComponent"), n!("AbilitySystemComponent"), std::rc::Rc::new(IndexMap::default()), Some(loot.clone()));
    let s = crate::asc::AscN::new(&system, &loot);
    system.set_ext(s.clone());
    loot.set(n!("AbilitySystemComponent"), Value::Obj(system));
    loot.set_ext(s.clone());
    for c in loot_data.get_n(n!("AbilityComponent")).get(n!("Effects")).items() {
        if let Some(c) = c.class_name() {
            s.apply_to_self(w, c, 1.0, 1, None);
        }
    }
    // (the data's own tags as loose ones, Loot.Type and the like)
    for t in crate::loot::data_tags_of(loot_data) {
        s.tags.add1(w, t);
    }
    crate::loot_events::dropped(w, &army, &loot);
    loot
}

/// A TFTLoot of the loot data with the reward (if any) in it, written down as a "loot" grant (bTrackSystemRewards false).
pub fn spawn_loot(w: &World, army: Value, loot_data: &ObjRef, reward: Option<ObjRef>, source: Value) -> ObjRef {
    let rewards = Value::new_list(reward.into_iter().map(Value::Obj).collect());
    let loot = new_loot(w, army.clone(), loot_data, rewards.clone(), source.clone(), false);
    let g = st(&[
        ("what", s("loot")),
        ("t", fl(w.now.get())),
        ("army", army),
        ("data", Value::Obj(loot_data.clone())),
        ("rewards", rewards),
        ("source", source),
        ("loot", Value::Obj(loot.clone())),
    ]);
    w.part::<Grants>("grants").0.borrow_mut().push(g);
    loot
}

enum Packaged {
    No,
    Fail,
    Loot(ObjRef, Option<ObjRef>),
}

/// Where a granted data goes when a loot is made of it.
fn packaged(w: &World, data: &Value, delivery: &Value) -> Packaged {
    let Some(d) = loaded(w, data) else { return Packaged::No };
    if w.image.is_a(d.cls, n!("TFTLootData")) {
        return Packaged::Loot(d, None); // the loot data spawned as it is
    }
    if !matches!(delivery, Value::Struct(_)) || delivery.get(n!("Destination")).i() != LOOT {
        return Packaged::No;
    }
    match loot_data_of(w, &delivery.get(n!("LootData"))) {
        Some(orb) => Packaged::Loot(orb, Some(d)),
        None => Packaged::Fail, // the delivery's LootData is no loot data
    }
}

fn result(code: i64, actor: Value) -> Value {
    st(&[("Result", int(code)), ("CreatedActor", actor)])
}

/// The grant's answer when it makes a loot, or None when it goes the usual way.
fn grant_as_loot(w: &World, army: &Value, data: &Value, delivery: &Value, source: &Value, fail: i64) -> Option<Value> {
    match packaged(w, data, delivery) {
        Packaged::No => None,
        _ if army.is_none() => Some(result(1, Value::None)), // no recipient: InvalidActor
        Packaged::Fail => Some(result(fail, Value::None)),
        Packaged::Loot(orb, reward) => Some(result(0, Value::Obj(spawn_loot(w, army.clone(), &orb, reward, source.clone())))),
    }
}

/// GA_Encounter_SummonBoardVistorAtRounds_C GrantLoot for one picked data (charms_match.rs encounter_loot): DA_GoldCoin is
/// counted and spawned one coin each: a gold grant of 1 a coin, each a loot of its own that stands in no line
/// (charms_match.rs coins_come); anything else SpawnLootForArmyWithPlacement(it, DeliveryParamsLootData = the ability's
/// Orbvariant): the orb holding it, or the data itself when it is a loot; with no orb a non-loot data is refused.
pub fn encounter_loot(w: &World, army: &ObjRef, data: &ObjRef, orb: Option<&ObjRef>) {
    if data.name == n!("DA_GoldCoin") {
        note(w, "gold", &[("army", Value::Obj(army.clone())), ("amount", fl(1.0)), ("timing", int(0)), ("single", Value::Bool(true))]);
        return;
    }
    match orb.filter(|o| w.image.is_a(o.cls, n!("TFTLootData"))) {
        Some(o) => {
            spawn_loot(w, Value::Obj(army.clone()), o, Some(data.clone()), Value::None);
        }
        None if w.image.is_a(data.cls, n!("TFTLootData")) => {
            spawn_loot(w, Value::Obj(army.clone()), data, None, Value::None);
        }
        // with no LootData, a DataToGrant that is not itself a TFTLootData is refused, nothing spawned. (Every visitor of Set
        // 19 has an Orbvariant.)
        None => w.count_missing("SpawnLootForArmyWithPlacement: a non-loot data with no LootData (refused, as the game)"),
    }
}

fn note(w: &World, what: &str, more: &[(&str, Value)]) {
    let mut f: Vec<(&str, Value)> = vec![("what", s(what)), ("t", fl(w.now.get()))];
    f.extend(more.iter().cloned());
    w.part::<Grants>("grants").0.borrow_mut().push(st(&f));
}

fn struct_or_none(v: Value) -> Value {
    if matches!(v, Value::Struct(_)) {
        v
    } else {
        Value::None
    }
}

fn is_loot(o: &ObjRef) -> bool {
    o.cls == n!("TFTLoot")
}

/// TFTItemBuiltFromComponentsDataTableFilter: an item whose recipes, all counted together, hold every component the filter
/// names at least as often.
fn built_from_components(w: &World, flt: &ObjRef, _ctx: &ObjRef, data: &ObjRef) -> bool {
    if !w.image.is_a(data.cls, n!("TFTItemData")) {
        return false;
    }
    let need: Vec<ObjRef> = flt.get_n(n!("Components")).items().iter().filter_map(|c| loaded(w, c)).collect();
    let have: Vec<ObjRef> = data
        .get_n(n!("CreationRecipes"))
        .items()
        .iter()
        .flat_map(|r| [r.get(n!("Component1")), r.get(n!("Component2"))])
        .filter_map(|c| loaded(w, &c))
        .collect();
    let count = |list: &[ObjRef], x: &ObjRef| list.iter().filter(|y| std::rc::Rc::ptr_eq(x, y)).count();
    need.iter().all(|x| count(&have, x) >= count(&need, x))
}

/// TFTArmySubsystem::GrantContentToArmy: the result struct {Result, CreatedActor}.
fn grant_content(w: &World, army: Value, data: Value, delivery: Value, source: Value) -> Value {
    if let Some(r) = grant_as_loot(w, &army, &data, &delivery, &source, 10) {
        return r;
    }
    // a champion data for a match player's army is granted there and then: when the script's next statement runs the unit
    // stands in its place, its events told, and it is the answer (the Tower's, Armor Stand's, Omelas' and Dummify's
    // dummies, the eggs, Cloning ...). Nothing is noted for the match to take. A single fight's set-up has no shop in
    // reach and goes on below.
    if let (Some(ar), Some(d)) = (army.as_obj().filter(|o| o.ext::<ArmyN>().is_some()), loaded(w, &data)) {
        let field = |k: Name| if delivery.is_none() { 0 } else { delivery.get(k).i() };
        let done = crate::natives_shop::shop_of_army(w, ar).and_then(|s| s.grant_now(w, ar, &d, 1, field(n!("Destination")), field(n!("FallbackPolicy")), &source));
        if let Some((code, unit)) = done {
            return result(code, unit.map(Value::Obj).unwrap_or(Value::None));
        }
    }
    // While a fight is set up from given units (World::replay_setup), fight_play runs the pick-time activation of
    // fight-side augments again (augments::add_augment_part(..., Part::Fight)). A unit that activation grants is already in
    // the army: returning it as CreatedActor lets the augment bind its combat-time listeners to it (e.g. GA_Omelas_C:
    // applies GE_Omelas_DummyStats_C so GA_Omelas_RedirectDamage_C finds the dummy by Augment.Variant.Omelas.Dummy, and
    // binds WaitForTakeDamage on Spawned Dummy for GE_Omelas_SourceFixes_C). Army-only unit-spawning augments (like
    // GA_TheTower_Augment, whose AssignToGridPosition would re-place the dummy) are in ARMY_CLASSES and do not run again in
    // Part::Fight.
    let made = if w.replay_setup.get() {
        army.as_obj().and_then(|a| crate::natives_more::army_unit_of_data(w, a, &data))
    } else {
        None
    };
    note(w, "content", &[("army", army), ("data", data), ("delivery", delivery), ("source", source)]);
    result(0, made.map(Value::Obj).unwrap_or(Value::None))
}

pub fn register(w: &mut World) {
    crate::tables::add_filter(w, n!("TFTItemBuiltFromComponentsDataTableFilter"), built_from_components);
    reg(w, &["TFTGrantSubsystem::GrantDataToRecipient"], |w, _, a| {
        let (recipient, data, source) = (arg(a, 0), arg(a, 1), arg(a, 2));
        let delivery = struct_or_none(arg(a, 3));
        let item = loaded(w, &data).map_or(false, |d| w.image.is_a(d.cls, n!("TFTItemData")));
        if let Some(r) = grant_as_loot(w, &recipient, &data, &delivery, &source, if item { 7 } else { 10 }) {
            return r;
        }
        note(w, "data", &[("army", recipient), ("data", data), ("delivery", delivery), ("source", source)]);
        result(0, Value::None)
    });
    // TFTLootSubsystem::VacuumLoot(Loot): the orb flies to its player's tactician by a timeline and is picked up there; what
    // it holds stays the same. Nothing to do here: its one caller is Bundle o' Shrooms, at the exit of phase 5, for
    // mushrooms still lying, and a mushroom collects itself (its data's ReturnBehavior is Collect), so the match has opened
    // it already (match_loot.rs collects_itself). An orb called so would go on lying.
    reg(w, &["TFTLootSubsystem::VacuumLoot"], |_, _, _| Value::None);
    reg(w, &["TFTArmySubsystem::GrantContentToArmy"], |w, _, a| grant_content(w, arg(a, 0), arg(a, 1), struct_or_none(arg(a, 2)), arg(a, 3)));
    // TFTChampionSubsystem::GrantChampionToArmy(Army, ChampionData): the same grant with a fixed delivery: Destination
    // Default (the bench, for a unit that may stand there), any slot, FallbackPolicy Overflow, one copy, no orb, no source;
    // the answer is the unit (none when it was refused). Double Trouble gives its three copies so; the encounters' and the
    // first champions' calls are tft-match's (encounters.rs grant_champion).
    reg(w, &["TFTChampionSubsystem::GrantChampionToArmy"], |w, _, a| {
        let delivery = st(&[("Destination", int(0)), ("SlotIndex", int(-1)), ("FallbackPolicy", int(2)), ("LootData", Value::None), ("CopiesAvailable", int(1))]);
        grant_content(w, arg(a, 0), arg(a, 1), delivery, Value::None).get(n!("CreatedActor"))
    });
    // a valid data appended to AddedRewards
    reg(w, &["TFTLoot::AddReward"], |w, c, a| {
        if let (Some(loot), Some(d)) = (c.obj.as_ref().filter(|o| is_loot(o)), loaded(w, &arg(a, 0))) {
            if let Some(l) = loot.get_n(n!("AddedRewards")).as_list() {
                l.borrow_mut().push(Value::Obj(d));
            }
        }
        Value::None
    });
    // the loot's data
    reg(w, &["TFTLoot::GetLootData"], |_, c, _| match c.obj.as_ref().filter(|o| is_loot(o)) {
        Some(loot) => loot.n.borrow().get(n!("data")),
        None => Value::None,
    });
    reg(w, &["TFTLootBlueprintFunctionLibrary::SpawnLootForArmy"], |w, _, a| {
        let army = arg(a, 0);
        let is_army = army.as_obj().map_or(false, |o| o.ext::<ArmyN>().is_some());
        match loot_data_of(w, &arg(a, 1)) {
            Some(d) if is_army => Value::Obj(spawn_loot(w, army, &d, None, Value::None)),
            _ => Value::None,
        }
    });
    // GetExpectedGoldValueFromLootTable(PickParams): no table: 0; else the table's weights (tables::probabilities) and, over
    // the TFTLootData among them, the sum of share x EquivalentGoldValue, as a float. Collab's cashout (GA_Collab19_C
    // TryCashout) reads it.
    reg(w, &["TFTLootSubsystem::GetExpectedGoldValueFromLootTable"], |w, _, a| {
        let p = arg(a, 0);
        let Value::Obj(table) = p.get(n!("Table")) else { return fl(0.0) };
        let ctx = crate::tables::make_context(w, &table, crate::tables::NORMAL, 1, p.get(n!("DataFilters")).items(), p.get(n!("ContextComponents")).items(), p.get(n!("ExcludeResults")).items());
        let mut shares = Vec::new();
        crate::tables::probabilities(w, &ctx, 1.0, &mut shares);
        let ev: f64 = shares.iter().filter(|(d, _)| w.image.is_a(d.cls, n!("TFTLootData"))).map(|(d, s)| s * d.get_n(n!("EquivalentGoldValue")).i() as f64).sum();
        fl(ev as f32 as f64)
    });
    // SpawnAndDistributeLoot(LootData, StartLocation, bTrackSystemRewards, Source, GrantContext) -> the loot. The army is
    // that of the loot subsystem itself: its player's (natives_shop::player_sub, its @army); Source is only stored on the
    // loot. Collab's cashouts, Twisted Fate's hands and Renegade's High Rolling (Source None) use it. A loot subsystem
    // object without a player (a one-army world) serves the active army.
    reg(w, &["TFTLootSubsystem::SpawnAndDistributeLoot"], |w, c, a| {
        let Some(orb) = loaded(w, &arg(a, 0)).filter(|d| w.image.is_a(d.cls, n!("TFTLootData"))) else { return Value::None };
        let source = arg(a, 3);
        let army = c.obj.as_ref().and_then(|o| o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())).or_else(|| crate::natives_shop::active_army(w));
        match army {
            Some(army) => Value::Obj(spawn_loot(w, Value::Obj(army), &orb, None, source)),
            None => Value::None,
        }
    });
    reg(w, &["TFTLootSubsystem::SpawnLootForArmyWithPlacement"], |w, c, a| {
        let (data, mode, loot_data) = (arg(a, 0), opt(a, 2, int(0)), arg(a, 5));
        let (orb, reward) = match (loaded(w, &loot_data), loaded(w, &data)) {
            (None, Some(d)) if w.image.is_a(d.cls, n!("TFTLootData")) => (d, None),
            (None, _) => return Value::None,
            (Some(o), Some(d)) if !std::rc::Rc::ptr_eq(&o, &d) && w.image.is_a(o.cls, n!("TFTLootData")) => (o, Some(d)),
            _ => return Value::None,
        };
        if !matches!(mode.i(), 0 | 1) {
            return Value::None;
        }
        // the army the scripts call it for: their own player's loot subsystem (@army), as SpawnAndDistributeLoot; else the
        // active army
        let army = c.obj.as_ref().and_then(|o| o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())).or_else(|| crate::natives_shop::active_army(w));
        match army {
            Some(army) => Value::Obj(spawn_loot(w, Value::Obj(army), &orb, reward, Value::None)),
            None => Value::None,
        }
    });
}
