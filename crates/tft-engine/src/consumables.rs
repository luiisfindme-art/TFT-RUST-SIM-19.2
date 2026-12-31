//! Consumables: the items a player uses up on a unit: the Magnetic Remover, the Reforger, the Champion Duplicator and
//! the Lesser Champion Duplicator. An item is a consumable when its ItemTags hold Item.Equippable.Consumable; the
//! item's EquipConditions say which units take it, its ability does the rest: written here for these four, the
//! scripts for every other (Kind::Script: the boosters, the chests, the Masterwork Upgrade, Ionic Spark's,
//! Heartsteel's selectors ...; charms_match.rs use_item). The Golden Remover (DA_Consumable_GoldenItemRemover) is
//! used like the Remover and is not used up (Info::reusable): an item with the exact tag Item.Equippable.Reusable
//! stays where it is on the item bench. Its army effect (GE_GoldenRemover_Army_C: Removers become Reforgers) works
//! from there by its own script (items.rs hold_item). The match's side: match_loot.rs (use), env.rs (actions).

use std::cell::RefCell;
use std::rc::Rc;

use crate::fx::HashMap;
use crate::items::{find_item, item_tags};
use crate::n;
use crate::py::st;
use crate::tables::{pick_from_table, NORMAL};
use crate::tags as T;
use crate::value::*;
use crate::world::World;

pub static ITEM_TABLE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Shared/DataTables/DA_18_ItemsTable.DA_18_ItemsTable"));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Remover,
    Reforger,
    Duplicator,
    /// every other one: its scripts and effects do it (TryEquipItem on the unit's actor)
    Script,
    /// one with a target rule the engine does not know: held, not used
    Held,
}

/// One target rule of an equip condition, as it acts on the one unit the condition tests (the rules the
/// consumables' data use; any other class makes the consumable Held).
#[derive(Clone, Debug)]
pub enum Rule {
    /// TR_Remove_ALLUnitsIfPhaseIs_C: every target out when the round's current phase is in PhasesToBlock
    BlockPhases(Vec<i64>),
    /// TFTAddBenchUnitsTargetRule: the source army's bench units in
    AddBench,
    /// TFTRemoveSourceTargetRule: the source (the unit itself) out
    RemoveSource,
    /// TR_Add_RemoverableAllies_C: outside a Carousel round and outside phases 7..=12 every ally with the source;
    /// then the bench units; then out every unit with Combat.InCombat and every unit with no item meeting
    /// RemoverTagRequirements (TFTRemoveIfNotHasItemsTargetRule). A data with the single list EquipTargetingRules
    /// reads as RemoveSource then this.
    AddRemovableAllies { require: Vec<Name>, ignore: Vec<Name> },
    /// TFTRemoveIfNotHasItemsTargetRule: out a unit with no item meeting Requirements (empty: any item)
    RemoveIfNotHasItems { require: Vec<Name>, ignore: Vec<Name> },
    /// TFTRemoveIfNotInShopTiers: out unless the unit data's shop tier is in ShopTierArray; TR_Add_ChampionsInTier_C
    /// ("Shop Tier Array") reads the same
    RemoveIfNotInShopTiers(Vec<i64>),
    /// TFTRemoveIfHasTagTargetRule: out a unit owning TagToRemove.
    RemoveIfHasTag(Name),
    /// TFTRemoveIfNotHasTraitTargetRule: out a unit without the trait (its data's or one given to it)
    RemoveIfNotHasTrait(ObjRef),
    /// TFTRemoveBenchUnitsTargetRule
    RemoveBench,
    /// TFTRemoveMatchingActorDataTargetRule: out a unit of one of these datas
    RemoveMatchingData(Vec<Name>),
    /// TFTRemoveIfMatchesTagRequirements: out a unit whose tags meet them
    RemoveIfMatchesTags(Value),
}

/// What the engine knows of a consumable: its kind and its equip conditions.
#[derive(Clone, Debug)]
pub struct Info {
    pub kind: Kind,
    /// TFTItemData.EquipConditions[].TargetRules (or the one list EquipTargetingRules)
    pub conditions: Vec<Vec<Rule>>,
    pub data: ObjRef,
    /// not used up (the exact tag Item.Equippable.Reusable: the Golden Remover)
    pub reusable: bool,
}

/// The unit a consumable is tried on, and the moment.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub items: &'a [Name],
    pub data: Name,
    pub on_bench: bool,
    /// the round's planning (ETFTPhaseType Planning, 5); else its fight (Combat, 9). A Carousel round (ETFTRoundType
    /// 1) takes no consumable action: the match offers only the carousel pick there (env.rs legal).
    pub planning: bool,
    /// the unit's actor in its army's world (its tags and the traits given to it); none: no army world
    pub actor: Option<&'a ObjRef>,
}

#[derive(Default)]
struct Known(RefCell<HashMap<Name, Option<Rc<Info>>>>);

fn class_name(v: &Value) -> Option<Name> {
    match v {
        Value::Soft(p) => Some(Name::new(p.as_str().rsplit('.').next().unwrap_or(""))),
        Value::Class(c) => Some(*c),
        _ => None,
    }
}

/// The consumable an item name is, or None for an item that is no consumable.
pub fn info(w: &World, name: Name) -> Option<Rc<Info>> {
    let known = w.image.memo("consumables", Known::default);
    if let Some(x) = known.0.borrow().get(&name) {
        return x.clone();
    }
    let x = make_info(w, name).map(Rc::new);
    known.0.borrow_mut().insert(name, x.clone());
    x
}

fn make_info(w: &World, name: Name) -> Option<Info> {
    let data = find_item(w, &Value::Str(name))?;
    let tags = item_tags(Some(&data));
    let reusable = tags.contains(&n!("Item.Equippable.Reusable")); // the exact tag
    if !(T::has(&tags, n!("Item.Equippable.Consumable"), false) || reusable) {
        return None;
    }
    let ability = crate::data_abilities::of(w, &data).first().map(|a| a.class);
    let mut kind = match ability.map(|a| a.as_str().to_owned()).as_deref() {
        Some("GA_Consumable_ItemRemover_C") => Kind::Remover,
        Some("GA_Reforger_C") => Kind::Reforger,
        Some("GA_Consumable_ChampionDuplicator_C") => Kind::Duplicator,
        Some("GA_Consumable_GoldenItemRemover_C") => Kind::Remover,
        _ => Kind::Script,
    };
    let objs = |v: Value| -> Vec<ObjRef> { v.items().into_iter().filter_map(|r| r.as_obj().cloned()).collect() };
    let reqs = |r: &ObjRef, key: Name| {
        let req = r.get_n(key);
        (T::names(&req.get(n!("RequireTags"))), T::names(&req.get(n!("IgnoreTags"))))
    };
    let ints = |v: Value| v.items().iter().map(|x| x.i()).collect::<Vec<i64>>();
    // EquipConditions, or the one list EquipTargetingRules (its rules start from a cleared set)
    let mut lists: Vec<(Vec<ObjRef>, bool)> = data.get_n(n!("EquipConditions")).items().into_iter().map(|c| (objs(c.get(n!("TargetRules"))), false)).collect();
    let old = objs(data.get_n(n!("EquipTargetingRules")));
    if !old.is_empty() {
        lists.push((old, true));
    }
    let mut known = true;
    let mut conditions = Vec::new();
    for (rules, cleared) in lists {
        let mut cond = Vec::new();
        for r in &rules {
            let c = r.cls.as_str();
            match c {
                "TR_Remove_ALLUnitsIfPhaseIs_C" => cond.push(Rule::BlockPhases(ints(r.get_n(n!("PhasesToBlock"))))),
                "TFTAddBenchUnitsTargetRule" => cond.push(Rule::AddBench),
                "TFTRemoveSourceTargetRule" => cond.push(Rule::RemoveSource),
                "TR_Add_RemoverableAllies_C" => {
                    let (require, ignore) = reqs(r, n!("RemoverTagRequirements"));
                    if cleared {
                        cond.push(Rule::RemoveSource);
                    }
                    cond.push(Rule::AddRemovableAllies { require, ignore });
                }
                "TFTRemoveIfNotHasItemsTargetRule" => {
                    let (require, ignore) = reqs(r, n!("Requirements"));
                    cond.push(Rule::RemoveIfNotHasItems { require, ignore });
                }
                "TFTRemoveIfNotInShopTiers" => cond.push(Rule::RemoveIfNotInShopTiers(ints(r.get_n(n!("ShopTierArray"))))),
                "TR_Add_ChampionsInTier_C" => cond.push(Rule::RemoveIfNotInShopTiers(ints(r.get_n(n!("Shop Tier Array"))))),
                "TFTRemoveIfHasTagTargetRule" => match r.get_n(n!("TagToRemove")).get(n!("TagName")) {
                    Value::Str(t) => cond.push(Rule::RemoveIfHasTag(t)),
                    _ => known = false,
                },
                "TFTRemoveIfNotHasTraitTargetRule" => match r.get_n(n!("TraitData")) {
                    Value::Obj(t) => cond.push(Rule::RemoveIfNotHasTrait(t)),
                    _ => known = false,
                },
                "TFTRemoveBenchUnitsTargetRule" => cond.push(Rule::RemoveBench),
                "TFTRemoveMatchingActorDataTargetRule" => {
                    cond.push(Rule::RemoveMatchingData(r.get_n(n!("ActorDataArray")).items().iter().filter_map(|d| match d {
                        Value::Obj(o) => Some(o.name),
                        d => class_name(d),
                    }).collect()));
                }
                "TFTRemoveIfMatchesTagRequirements" => cond.push(Rule::RemoveIfMatchesTags(r.get_n(n!("TagRequirements")))),
                _ => known = false,
            }
        }
        conditions.push(cond);
    }
    if !known {
        kind = Kind::Held; // a target rule the engine does not know: not usable
    }
    Some(Info { kind, conditions, data, reusable })
}

/// Does one equip condition take the unit: a target set made with the unit, the source the unit; each rule in order;
/// passed when the unit is still in the set?
fn condition_takes(w: &World, rules: &[Rule], t: &Target) -> bool {
    let phase = if t.planning { 5 } else { 9 };
    let tags: Vec<Name> = t.actor.and_then(crate::asc::asc_of).map_or_else(Vec::new, |s| s.owned_tags());
    let removable = |require: &[Name], ignore: &[Name]| t.items.iter().any(|x| meets(&tags_of(w, *x), require, ignore));
    let mut taken = true;
    for r in rules {
        match r {
            Rule::BlockPhases(ps) => taken &= !ps.contains(&phase),
            Rule::AddBench => taken |= t.on_bench,
            Rule::RemoveSource => taken = false,
            Rule::AddRemovableAllies { require, ignore } => {
                // allies (with the source) only outside phases 7..=12, the bench always; no unit of the planning
                // owns Combat.InCombat, a board unit in the fight does (it is not added then)
                taken |= !(7..=12).contains(&phase) || t.on_bench;
                taken &= removable(require, ignore);
            }
            Rule::RemoveIfNotHasItems { require, ignore } => taken &= removable(require, ignore),
            Rule::RemoveIfNotInShopTiers(tiers) => taken &= shop_tier(w, t.data).map_or(false, |x| tiers.contains(&x)),
            Rule::RemoveIfHasTag(tag) => taken &= !T::has(&tags, *tag, false),
            Rule::RemoveIfNotHasTrait(x) => {
                taken &= match t.actor {
                    Some(a) => crate::traits::has_trait(w, &Value::Obj(a.clone()), &Value::Obj(x.clone())),
                    None => crate::units::find_data(w, t.data.as_str()).is_some_and(|d| {
                        d.get_n(n!("TraitComponent")).get(n!("ContributionEntries")).items().iter().any(|e| e.get(n!("TraitData")).as_obj().is_some_and(|y| y.name == x.name))
                    }),
                }
            }
            Rule::RemoveBench => taken &= !t.on_bench,
            Rule::RemoveMatchingData(l) => taken &= !l.contains(&t.data),
            Rule::RemoveIfMatchesTags(req) => taken &= !crate::ride::requirements_met(req, &tags),
        }
    }
    taken
}

/// FGameplayTagRequirements: all of require (a child tag counts), none of ignore.
pub fn meets(tags: &[Name], require: &[Name], ignore: &[Name]) -> bool {
    require.iter().all(|t| T::has(tags, *t, false)) && !ignore.iter().any(|t| T::has(tags, *t, false))
}

pub fn tags_of(w: &World, name: Name) -> Vec<Name> {
    item_tags(find_item(w, &Value::Str(name)).as_ref())
}

/// A champion's shop tier (its data's ShopComponent.ShopTier).
pub fn shop_tier(w: &World, unit_data: Name) -> Option<i64> {
    let d = crate::units::find_data(w, unit_data.as_str())?;
    match d.get_n(n!("ShopComponent")) {
        Value::Obj(shop) => Some(match shop.get_n(n!("ShopTier")) {
            v if v.truthy() => v.i(),
            _ => 0,
        }),
        _ => None,
    }
}

/// Does the item's equip check take this unit of the player's (every EquipConditions entry must take it)?
pub fn can_target_at(w: &World, name: Name, t: &Target) -> bool {
    let Some(c) = info(w, name) else { return false };
    c.kind != Kind::Held && c.conditions.iter().all(|cond| condition_takes(w, cond, t))
}

/// can_target_at for a board unit in the planning.
pub fn can_target(w: &World, name: Name, unit_items: &[Name], unit_data: Name) -> bool {
    can_target_at(w, name, &Target { items: unit_items, data: unit_data, on_bench: false, planning: true, actor: None })
}

/// The Remover: (the items that stay on the unit, those moved to the army's item bench, in order).
pub fn remove(w: &World, unit_items: &[Name]) -> (Vec<Name>, Vec<Name>) {
    let (mut stay, mut off) = (Vec::new(), Vec::new());
    let ignore = [n!("Item.Equippable.CantRemove"), n!("Item.Equippable.Consumable")];
    for &x in unit_items {
        if meets(&tags_of(w, x), &[], &ignore) {
            off.push(x);
        } else {
            stay.push(x);
        }
    }
    (stay, off)
}

/// The items config (TFTItemConfig) whose ReforgeRules and ReforgeIgnoreTagRequirements the reforge reads. The class
/// goes by the set's name.
pub static ITEM_CONFIG: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("BP_Config_Items18_C"));

fn item_config(w: &World, key: &str) -> Value {
    w.image.class_defaults(Name::new(*ITEM_CONFIG)).get(&Name::new(key)).cloned().unwrap_or(Value::None)
}

/// An FGameplayTagRequirements with nothing in it (no RequireTags, IgnoreTags or TagQuery).
fn requirements_empty(r: &Value) -> bool {
    T::names(&r.get(n!("RequireTags"))).is_empty() && T::names(&r.get(n!("IgnoreTags"))).is_empty() && T::query_empty(&r.get(n!("TagQuery")))
}

/// Can the item be reforged: its item data does not own Item.Equippable.CantReforge (the item's owned tags are its
/// data's ItemTags) and, unless the config's ReforgeIgnoreTagRequirements are empty, does not meet them.
pub fn reforgeable(w: &World, x: Name) -> bool {
    let tags = tags_of(w, x);
    if T::has(&tags, n!("Item.Equippable.CantReforge"), true) {
        return false;
    }
    let ign = item_config(w, "ReforgeIgnoreTagRequirements");
    requirements_empty(&ign) || !crate::ride::requirements_met(&ign, &tags)
}

/// The reforge history of one army: per ReforgeRules entry, the item datas last given or taken.
pub type ReforgeHistory = Vec<Vec<Name>>;

/// Reforges one item: the config's ReforgeRules sorted for the item: a rule whose CategoryRequirements are not empty
/// is "matching" when the item's ItemTags meet them, else "not matching". The new item: one NORMAL pick (count 1,
/// data class TFTItemData) from the items table with one TFTItemTagRequirementsDataTableFilter (an item data meeting
/// every matching rule and none of the others), no context component, excluding the old item and, with the history,
/// every item in each matching rule's history. None picked: nothing changes. Picked: the old item is destroyed and
/// the new one granted to the army; with the history, for each matching rule with HistoryLength L > 0: the old data
/// and then the new one taken out of its history and put at its end, then only its last L kept.
pub fn reforge_item(w: &World, x: Name, history: Option<&mut ReforgeHistory>) -> Option<Name> {
    let prev = find_item(w, &Value::Str(x))?;
    let tags = item_tags(Some(&prev));
    let rules = item_config(w, "ReforgeRules").items();
    let (mut matching, mut others): (Vec<(usize, Value)>, Vec<Value>) = (Vec::new(), Vec::new());
    for (i, r) in rules.iter().enumerate() {
        let req = r.get(n!("CategoryRequirements"));
        if requirements_empty(&req) {
            continue;
        }
        if crate::ride::requirements_met(&req, &tags) {
            matching.push((i, req));
        } else {
            others.push(req);
        }
    }
    let mut exclude: Vec<Value> = vec![Value::Obj(prev.clone())];
    if let Some(h) = history.as_ref() {
        for (i, _) in &matching {
            for nm in h.get(*i).cloned().unwrap_or_default() {
                if let Some(d) = find_item(w, &Value::Str(nm)) {
                    if !exclude.iter().any(|e| e.as_obj().map_or(false, |o| Rc::ptr_eq(o, &d))) {
                        exclude.push(Value::Obj(d));
                    }
                }
            }
        }
    }
    let cf = n!("TFTCustomDataTableFilter");
    let custom = w.make_obj(cf, Name::new(&format!("TFTItemTagRequirementsDataTableFilter_{}", w.handle())), w.image.class_defaults(cf), None);
    custom.set(n!("bDefaultEvaluationResult"), Value::Bool(false));
    *custom.n.borrow_mut() = st(&[("reforge", st(&[("matching", Value::new_list(matching.iter().map(|m| m.1.clone()).collect())), ("others", Value::new_list(others))]))]);
    let table = w.image.object_str(*ITEM_TABLE)?;
    let picked = pick_from_table(w, &table, NORMAL, 1, vec![Value::Obj(custom)], Vec::new(), exclude, Some(n!("TFTItemData")));
    let new = match picked.first() {
        Some(Value::Obj(o)) if w.image.is_a(o.cls, n!("TFTItemData")) => o.name,
        _ => return None,
    };
    if let Some(h) = history {
        for (i, _) in &matching {
            let len = rules[*i].get(n!("HistoryLength")).i();
            if len <= 0 {
                continue;
            }
            if h.len() <= *i {
                h.resize(*i + 1, Vec::new());
            }
            let list = &mut h[*i];
            for nm in [x, new] {
                list.retain(|y| *y != nm);
                list.push(nm);
            }
            let extra = list.len() as i64 - len;
            if extra > 0 {
                list.drain(0..extra as usize);
            }
        }
    }
    Some(new)
}

/// The "reforge tags" an item shares with a list (its tags among `require`, without Craftable when Emblem is among
/// them, with SpatOrPan when the item has exactly that tag): a reading of a reforge's kind, not a game rule.
pub fn reforge_tags(tags: &[Name], require: &[Name]) -> Vec<Name> {
    let mut out: Vec<Name> = require.iter().copied().filter(|t| T::has(tags, *t, false)).collect();
    if T::has(&out, n!("Item.Equippable.Item.Emblem"), false) {
        out.retain(|t| *t != n!("Item.Equippable.Item.Craftable"));
    }
    let sp = n!("Item.Equippable.Item.Component.SpatOrPan");
    if T::has(tags, sp, true) && !out.contains(&sp) {
        out.push(sp);
    }
    out
}

/// The ReforgeRules an item meets (their places in the config), None for an item that cannot be reforged: what a
/// reforge keeps of the item's kind (reforge_item's "matching" rules).
pub fn reforge_category(w: &World, x: Name) -> Option<Vec<usize>> {
    // an item with no data is no item: nothing reforges it
    find_item(w, &Value::Str(x))?;
    if !reforgeable(w, x) {
        return None;
    }
    let tags = tags_of(w, x);
    Some(
        item_config(w, "ReforgeRules")
            .items()
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                let req = r.get(n!("CategoryRequirements"));
                !requirements_empty(&req) && crate::ride::requirements_met(&req, &tags)
            })
            .map(|(i, _)| i)
            .collect(),
    )
}

/// The TFTItemTagRequirementsDataTableFilter of a reforge: a row whose data is a TFTItemData meeting every "matching"
/// requirement and none of the "others".
pub fn reforge_row(w: &World, rule: &Value, data: &ObjRef, _default: bool) -> bool {
    if !w.image.is_a(data.cls, n!("TFTItemData")) {
        return false;
    }
    let tags = item_tags(Some(data));
    rule.get(n!("matching")).items().iter().all(|r| crate::ride::requirements_met(r, &tags))
        && !rule.get(n!("others")).items().iter().any(|r| crate::ride::requirements_met(r, &tags))
}

/// A reforge of all a unit's items (GA_Reforger_C, with the reforge history): each of the unit's items in order:
/// reforgeable -> reforge_item (a new item to the army's bench; none picked: the item stays on the unit); not
/// reforgeable -> moved to the army's bench. (The items that stay on the unit, the items put on the army's bench in
/// the order it happened.)
pub fn reforge(w: &World, unit_items: &[Name], history: &mut ReforgeHistory) -> (Vec<Name>, Vec<Name>) {
    let (mut stay, mut to_bench) = (Vec::new(), Vec::new());
    for &x in unit_items {
        if !reforgeable(w, x) {
            to_bench.push(x);
            continue;
        }
        match reforge_item(w, x, Some(history)) {
            Some(new) => to_bench.push(new),
            None => stay.push(x),
        }
    }
    (stay, to_bench)
}

pub fn duplicator_tiers(w: &World, name: Name) -> Vec<i64> {
    match info(w, name) {
        Some(c) if c.kind == Kind::Duplicator => c
            .conditions
            .iter()
            .flatten()
            .find_map(|r| match r {
                Rule::RemoveIfNotInShopTiers(t) => Some(t.clone()),
                _ => None,
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

