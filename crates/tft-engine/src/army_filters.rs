//! What is open to an army: the filters by the army that asks (TFTArmyDataTableFilterDefinition and its eleven
//! classes). An augment's requirements (augment_offers.rs), the gates of a trait's tiers (traits.rs) and any table row
//! ask them. Each class has its own test, and there are three ways to it:
//! - (A) as the filter of a pick, a row or an augment's entry: the pick's context must hold a live, unpooled army, else
//! NO, whatever the class: `row_filter`;
//! - (B) as the gate of a trait tier: no filter object: open; else its own test: `opens_tier`;
//! - (C) inside All, Any and Not: the inner filters are objects too, asked for their own test with the same army.

use crate::asc::{asc_of, attr_name, attr_on};
use crate::n;
use crate::natives_board::is_army;
use crate::py::*;
use crate::tables::context_army;
use crate::tags as T;
use crate::traits::{active_traits, find_trait_actor, level_of, tiers_in};
use crate::value::*;
use crate::world::World;

/// An army that is there: not marked for destruction, not back in the actor pool.
pub fn lives(army: &ObjRef) -> bool {
    is_army(army) && !crate::natives_more::pooled(army)
}

/// The filter object a field names, if it is there.
fn object(v: &Value) -> Option<&ObjRef> {
    v.as_obj().filter(|o| !o.is_garbage())
}

/// Way A, for every class of the family.
fn row_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, _data: &ObjRef) -> bool {
    match context_army(w, ctx) {
        Value::Obj(army) if lives(&army) => own_test(w, flt, Some(&army)),
        _ => false,
    }
}

/// Way B: may the army reach the trait tier this gate stands on.
pub fn opens_tier(w: &World, gate: &Value, army: Option<&ObjRef>) -> bool {
    object(gate).is_none_or(|f| own_test(w, f, army))
}

/// The class's own test. `army`: none, or one that has ended, is asked too (each class has its answer for it).
pub fn own_test(w: &World, f: &ObjRef, army: Option<&ObjRef>) -> bool {
    let live = army.filter(|a| lives(a));
    match f.cls.as_str() {
        // in list order, the first no ends it; an entry that is not there is a no; an empty list passes
        "TFTAllArmyDataTableFilter" => f.get_n(n!("Filters")).items().iter().all(|x| object(x).is_some_and(|x| own_test(w, x, army))),
        // in list order, the first yes ends it; an entry that is not there is passed over
        "TFTAnyArmyDataTableFilter" => f.get_n(n!("Filters")).items().iter().any(|x| object(x).is_some_and(|x| own_test(w, x, army))),
        // no inner filter counts as a yes, so the answer is no. (Duplicator Deal's inner check is true of every army:
        // that augment is never offered.)
        "TFTNotArmyDataTableFilter" => object(&f.get_n(n!("Filter"))).is_some_and(|x| !own_test(w, x, army)),
        "TFTArmyAttributeDataTableFilter" => live.is_some_and(|a| attribute_passes(&f.get_n(n!("AttributeFilter")), a)),
        // the army's trait actor of exactly this data, asked as the army is
        "TFTTraitAttributeDataTableFilter" => live
            .and_then(|a| find_trait_actor(&Value::Obj(a.clone()), &f.get_n(n!("TraitData"))))
            .filter(|t| !crate::natives_more::pooled(t))
            .is_some_and(|t| attribute_passes(&f.get_n(n!("AttributeFilter")), &t)),
        "TFTArmyHasTraitAtTierDataTableFilter" => {
            let Some(army) = live else { return true };
            let inside = |q: &Value| {
                let t = q.get(n!("TraitData"));
                let s = style(w, army, &t);
                object(&t).is_some() && q.get(n!("MinimumTier")).i() <= s && s <= q.get(n!("MaximumTier")).i()
            };
            f.get_n(n!("RequiredTraits")).items().iter().all(inside) && !f.get_n(n!("ExcludedTraits")).items().iter().any(inside)
        }
        // the query is asked of the army's own tags, their parents counted (Arcanist, Hitmaker and Ocean Song put
        // theirs there themselves, by GA_AddArmyTagAtNumUnitsFielded_C: at 3 units, or with an emblem in the army)
        "TFTArmyMatchesGameplayTagQueryDataTableFilter" => {
            let Some(army) = live else { return false };
            let q = f.get_n(n!("Query"));
            T::query_empty(&q) || asc_of(army).is_some_and(|s| T::query_matches(&q, &s.tags.all()))
        }
        // no active trait of the army may have the style, all the required tags (its own or their parents) and none of
        // the excluded ones (its own)
        "TFTArmyVerticalTraitDataTableFilter" => {
            let Some(army) = live else { return true };
            let least = f.get_n(n!("MinimumTierToBeVertical")).i();
            let (need, without) = (T::names(&f.get_n(n!("RequiredTags"))), T::names(&f.get_n(n!("ExcludedTags"))));
            !active_traits(&Value::Obj(army.clone())).iter().any(|a| {
                let Some(t) = crate::asc::actor_ext(a).and_then(|e| e.actor().unwrap().data.borrow().clone()) else { return false };
                let tags = T::names(&t.get_n(n!("TraitTags")));
                least <= style(w, army, &Value::Obj(t.clone())) && T::has_all(&tags, &need, false) && !T::has_any(&tags, &without, true)
            })
        }
        // the round now against (Stage, Round), stage first. 0: not that round; 1: only before it; 2: only after
        "TFTExcludeByCurrentRoundDataTableFilter" => {
            let named = (f.get_n(n!("Stage")).i(), f.get_n(n!("Round")).i());
            let now = (w.stage.get(), w.round.get());
            match f.get_n(n!("ExclusionMode")).i() {
                0 => now != named,
                1 => now < named,
                2 => now > named,
                _ => false,
            }
        }
        // the script's answer; no script: no. (The scripts hand the world on as a world context only.)
        "TFTScriptedArmyDataTableFilter" => {
            let script = f.get_n(n!("FilterScript"));
            let army = army.map_or(Value::None, |a| Value::Obj(a.clone()));
            object(&script).is_some_and(|s| w.call(s, "EvaluateArmyDataFilter", vec![st(&[("World", Value::Obj(w.subsystem(n!("World")))), ("Army", army)])]).truthy())
        }
        // the tier of the augment round after this one, among the enabled ones or their parents
        "TFTNextAugmentRoundTierDataTableFilter" => {
            let next = crate::augment_offers::next_round_tier(w);
            T::valid_name(next) && T::has(&T::names(&f.get_n(n!("EnabledTiers"))), next, false)
        }
        // an unknown class
        k => {
            w.count_missing(&format!("army filter {k}"));
            false
        }
    }
}

/// An attribute filter asked of an actor: no attribute named or no ability system: no; an attribute whose set the actor
/// lacks counts as 0.
fn attribute_passes(af: &Value, who: &ObjRef) -> bool {
    let attribute = af.get(n!("Attribute"));
    if attr_name(&attribute).is_none_or(|x| !T::valid_name(x)) {
        return false;
    }
    let Some(s) = asc_of(who) else { return false };
    let v = attr_on(&s, &attribute).map_or(0.0, |name| s.value(name));
    crate::natives_board::filter_passes(af.get(n!("Operation")).i(), v, af.get(n!("MinValue")).f(), af.get(n!("MaxValue")).f(), af.get(n!("EqualValue")).f())
}

/// The style of the trait's level in the army: the Prestige of the tier at the level; 0 without an actor of this trait
/// or at a level its tiers do not have.
fn style(w: &World, army: &ObjRef, trait_: &Value) -> i64 {
    let Value::Obj(t) = trait_ else { return 0 };
    let level = find_trait_actor(&Value::Obj(army.clone()), trait_).map_or(0, |a| level_of(&a) as i64);
    match usize::try_from(level - 1) {
        Ok(i) => tiers_in(w, t).get(i).map_or(0, |x| x.get(n!("Prestige")).i()),
        Err(_) => 0,
    }
}

/// The family's classes, for table rows and picks (tables.rs). The image describes only the classes some object is of, so
/// each is named, not the parent alone.
pub fn register(w: &World) {
    for cls in [
        "TFTArmyDataTableFilterDefinition",
        "TFTAllArmyDataTableFilter",
        "TFTAnyArmyDataTableFilter",
        "TFTNotArmyDataTableFilter",
        "TFTArmyAttributeDataTableFilter",
        "TFTTraitAttributeDataTableFilter",
        "TFTArmyHasTraitAtTierDataTableFilter",
        "TFTArmyMatchesGameplayTagQueryDataTableFilter",
        "TFTArmyVerticalTraitDataTableFilter",
        "TFTExcludeByCurrentRoundDataTableFilter",
        "TFTScriptedArmyDataTableFilter",
        "TFTNextAugmentRoundTierDataTableFilter",
    ] {
        crate::tables::add_filter(w, Name::new(cls), row_filter);
    }
}
