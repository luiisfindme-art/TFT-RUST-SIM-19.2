//! The script function each native target rule class has: `<Class>::Apply(TargetData, the class's fields ...)`: the rule's work
//! on the caller's own target data, with no rule object made. The rules' own functions are the ones the objects use
//! (natives_board.rs register_rules, traits.rs, items.rs, natives_more.rs).
//!
//! - ADD: nothing unless the data's source is a live, unpooled actor. The bodies only add, at the end, each actor once; the
//!   engine's add functions first throw out what is not theirs (they were written for evaluate_rule's sheet), so they run on a
//!   sheet here too and the sheet's entries are added to the caller's. Two more arguments stand at the end,
//!   bReportDependencyExclusions and DependencyClasses: false and empty in every call of the image.
//! - REMOVE, PICK and SORT: the same test of the source, then on the caller's own list.
//! - Shuffle, SortByActorData and SortByAttribute do not test it: any source will do, a gone one or none.

use std::cell::RefCell;
use std::rc::Rc;

use crate::n;
use crate::natives_board::{add, made_rule, td_valid, Rules};
use crate::natives_gas::{target_data, TargetData};
use crate::py::{arg, reg};
use crate::value::*;
use crate::world::World;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Add,
    Change,
    Unguarded,
}

/// One Apply: the rule's fields taken from the arguments after TargetData, then the class's own function (never a script
/// subclass's).
fn apply_rule(w: &World, a: &[Value], kind: Kind, cls: Name, fields: &[&str]) {
    let Some(td) = target_data(&arg(a, 0)) else { return };
    if kind != Kind::Unguarded && !td_valid(&td.source) {
        return;
    }
    crate::vm::note_live("target rule", cls.as_str());
    let f = w.part::<Rules>("rules").0.borrow().get(&cls).copied();
    let Some(f) = f else {
        w.count_missing(&format!("target rule {cls}"));
        return;
    };
    let settings: Vec<(&str, Value)> = fields.iter().enumerate().map(|(i, k)| (*k, arg(a, i + 1))).collect();
    let r = made_rule(w, cls, &settings);
    if kind != Kind::Add {
        f(w, &td, &r);
        return;
    }
    // no script names a class here
    if !arg(a, fields.len() + 2).items().is_empty() {
        w.count_missing(&format!("{cls}::Apply with DependencyClasses"));
        return;
    }
    let sheet = Rc::new(TargetData { source: td.source.clone(), actors: RefCell::new(td.actors.borrow().clone()), locations: RefCell::new(Vec::new()) });
    f(w, &sheet, &r);
    let items = sheet.actors.borrow().clone();
    add(&td, &items);
}

/// Each class with its function's name and, in the order the function takes them, the class's fields its arguments fill (an
/// argument named otherwise than its field stands under the field's name).
macro_rules! applies {
    ($($kind:ident $cls:literal $fun:literal [$($f:literal),*])*) => {
        pub const APPLIES: &[(&str, &str, &[&str])] = &[$(($cls, $fun, &[$($f),*])),*];
        pub fn register(w: &mut World) {
            $(reg(w, &[concat!($cls, "::", $fun)], |w, _, a| {
                apply_rule(w, a, Kind::$kind, n!($cls), &[$($f),*]);
                Value::None
            });)*
        }
    };
}

applies! {
    Add "TFTAddActorsThatStartCombatInRowsTargetRule" "Apply" ["Rows", "bIncludeOutOfCombat"]
    Add "TFTAddAllAlliesTargetRule" "Apply" ["bIncludeSource", "bIncludeDead"]
    Add "TFTAddAllArmiesTargetRule" "Apply" []
    Add "TFTAddAllEnemiesTargetRule" "Apply" []
    Add "TFTAddAllHexesTargetRule" "Apply" ["bFallbackToArmyBoard"]
    Add "TFTAddAlliesIfSpecifiedChampionRule" "Apply" ["bIncludeSource", "bIncludeDead", "ChampDataAsset", "bUseBaseData"]
    Add "TFTAddAlliesWithoutTraitRule" "Apply" ["bIncludeSource", "bIncludeDead", "TraitData"]
    Add "TFTAddAlliesWithTraitRule" "Apply" ["bIncludeSource", "bIncludeDead", "TraitData"]
    Add "TFTAddAlliesWithTraitsOfSource" "Apply" ["bIncludeDead"]
    Add "TFTAddAlliesWithTraitWithinLevelBoundsRule" "Apply" ["bIncludeSource", "TraitData", "MinTraitLevel", "MaxTraitLevel"]
    Add "TFTAddAllUnitsInFacingConeTargetRule" "Apply" ["ConeLength", "ConeAngle", "ShowDebug"]
    Add "TFTAddAllUnitsInTargetConeTargetRule" "Apply" ["ConeLength", "ConeAngle", "ConeStartPoint", "ConeTargetLocation", "DebugDuration"]
    Add "TFTAddAllUnitsTargetRule" "Apply" ["bIncludeSource"]
    Add "TFTAddAllUnoccupiedHexesTargetRule" "Apply" ["bIncludeSourceActorHex"]
    Add "TFTAddArmyBoardUnitsTargetRule" "Apply" []
    Add "TFTAddBenchUnitsTargetRule" "Apply" []
    Add "TFTAddCarouselUnitsTargetRule" "Apply" []
    Add "TFTAddCurrentSavedTargetRule" "Apply" []
    Add "TFTAddDroppableUnoccupiedHexesTargetRule" "Apply" []
    Add "TFTAddEnemiesTargetingSourceTargetRule" "Apply" []
    Add "TFTAddHexesWithinHexRangeTargetRule" "Apply" ["MaxHexDistance", "LocationOverride", "bIncludeUnoccupied", "bIncludeOccupied", "bTreatSourceHexAsUnoccupied"]
    Add "TFTAddHexesWithMostEnemiesInLineThroughSourceSortedTargetRule" "Apply" ["bExtendsBehindSource", "LineLength", "LineWidth", "bMustIncludeAutoAttackTarget", "bOverrideStartingPosition", "StartingLocation", "bFarthestFirstOnTie", "bFallbackToArmyBoard", "EnemiesToIgnore"]
    Add "TFTAddMostEnemiesInLineThroughSourceSortedTargetRule" "ApplyMostEnemiesInLine" ["bExtendsBehindSource", "LineLength", "LineWidth", "bMustIncludeAutoAttackTarget", "bOverrideStartingPosition", "StartingLocation", "bFarthestFirstOnTie", "bFallbackToArmyBoard", "EnemiesToIgnore"]
    Add "TFTAddOwnArmyTargetRule" "Apply" []
    Add "TFTAddOwnTacticianTargetRule" "Apply" []
    Add "TFTAddSelfTargetRule" "Apply" []
    Add "TFTAddStrongestOfEachSkinTargetRule" "Apply" []
    Add "TFTAddStrongestUnitsTargetRule" "Apply" ["TraitRequirement", "MinLevelRequirement", "ActorDataRequired", "bIncludeSource", "TagsToIgnore", "ReturnNUnits", "bIncludeDead"]
    Add "TFTAutoAttackTargetRule" "Apply" ["bIgnoreExistingAATarget"]

    Change "TFTPickFirstNTargetRule" "Apply" ["NumToPick"]
    Change "TFTPickRandomNTargetRule" "Apply" ["NumToPick"]
    Change "TFTRemoveActorsByCoordsRule" "Apply" ["Coordinates", "RemovalMode"]
    Change "TFTRemoveAlliesWithTagTargetRule" "Apply" ["TagToCheck"]
    Change "TFTRemoveBenchUnitsTargetRule" "Apply" []
    Change "TFTRemoveEnemiesWithTagTargetRule" "Apply" ["TagToCheck"]
    Change "TFTRemoveIfAllyTargetRule" "Apply" []
    Change "TFTRemoveIfDistanceGreaterThanTargetRule" "Apply" ["LocationOverride", "Distance", "DebugDuration"]
    Change "TFTRemoveIfDistanceLessThanTargetRule" "Apply" ["LocationOverride", "Distance", "DebugDuration"]
    Change "TFTRemoveIfEnemyTargetRule" "Apply" []
    Change "TFTRemoveIfHasItemsTargetRule" "Apply" ["Requirements"]
    Change "TFTRemoveIfHasSpecificItemsTargetRule" "Apply" ["MatchItems", "MatchType"]
    Change "TFTRemoveIfHasTagTargetRule" "Apply" ["TagToRemove"]
    Change "TFTRemoveIfHasTraitTargetRule" "Apply" ["TraitData"]
    Change "TFTRemoveIfHexDistanceFromLocationGreaterThanTargetRule" "Apply" ["MaxHexDistance", "TargetLocation", "bFallbackToArmyBoard"]
    Change "TFTRemoveIfHexDistanceFromUnitGreaterThanTargetRule" "Apply" ["MaxHexDistance", "UseObjectLocation"]
    Change "TFTRemoveIfIsClassTargetRule" "Apply" ["ClassesToRemove"]
    Change "TFTRemoveIfMatchesTagQueryTargetRule" "Apply" ["TagQuery"]
    Change "TFTRemoveIfMatchesTagRequirements" "Apply" ["TagRequirements"]
    Change "TFTRemoveIfAttributeOutsideRange" "Apply" ["Attribute", "MinValue", "MaxValue", "bInclusive"]
    Change "TFTRemoveIfAttributeLessThan" "Apply" ["Attribute", "MaxValue", "bInclusive"]
    Change "TFTRemoveIfAttributeGreaterThan" "Apply" ["Attribute", "MinValue", "bInclusive"]
    Change "TFTRemoveIfAttributeNotEquals" "Apply" ["Attribute", "Value"]
    Change "TFTRemoveIfNotHasAnyTraitsTargetRule" "Apply" ["TraitData"]
    Change "TFTRemoveIfNotHasItemsTargetRule" "ApplyWithoutItems" ["Requirements"]
    Change "TFTRemoveIfNotHasSpecificItemsTargetRule" "ApplyWithoutSpecificItems" ["MatchItems", "MatchType"]
    Change "TFTRemoveIfNotHasTagTargetRule" "Apply" ["TagToCheck"]
    Change "TFTRemoveIfNotHasTraitTargetRule" "Apply" ["TraitData"]
    Change "TFTRemoveIfNotInArmy" "Apply" []
    Change "TFTRemoveIfNotInConeTargetRule" "Apply" ["Origin", "Direction", "Length", "Angle", "DebugDuration"]
    Change "TFTRemoveIfNotInGroupTargetRule" "Apply" ["MinGroupSize", "MaxGroupSize"]
    Change "TFTRemoveIfNotInRectangleTargetRule" "Apply" ["StartPoint", "Endpoint", "RectangleWidth", "DebugDuration", "ExtraLength"]
    Change "TFTRemoveIfNotInShopTiers" "Apply" ["ShopTierArray"]
    Change "TFTRemoveIfNotInTrapezoidTargetRule" "Apply" ["StartPoint", "EndPoint", "StartWidth", "EndWidth", "DebugDuration"]
    Change "TFTRemoveIfNotMatchesCostTargetRule" "Apply" ["Cost", "Currency"]
    Change "TFTRemoveIfNotSpecifiedChampionTargetRule" "Apply" ["ChampDataAsset", "bUseBaseData"]
    Change "TFTRemoveIfNotUniqueActorData" "Apply" []
    Change "TFTRemoveIfNotWithinAttackableRangeTargetRule" "Apply" ["DebugDuration"]
    Change "TFTRemoveIfOnSlotWithModifierTargetRule" "Apply" ["ModifierData"]
    Change "TFTRemoveIfSourceNotTargeted" "Apply" []
    Change "TFTRemoveInCombatActorTargetRule" "Apply" []
    Change "TFTRemoveMatchingActorDataTargetRule" "Apply" ["ActorDataArray"]
    Change "TFTRemoveNonFirstHalfSlotsTargetRule" "Apply" []
    Change "TFTRemoveNonmatchingActorDataTargetRule" "Apply" ["ActorDataArray"]
    Change "TFTRemoveOccupiedHexesTargetRule" "Apply" []
    Change "TFTRemoveSourceTargetRule" "Apply" []
    Change "TFTRemoveSpecifiedListTargetRule" "Apply" ["ActorsToRemove"]
    Change "TFTRemoveIfCostNotInRangeTargetRule" "Apply" ["CostRangeMinimum", "CostRangeMaximum"]

    Change "TFTSortByDamageDealtTargetRule" "Apply" ["bHighestFirst"]
    Change "TFTSortByDistanceFromClumpCenterTargetRule" "Apply" ["bUseHexLocation", "bFarthestFirst"]
    Change "TFTSortByDistanceTargetRule" "Apply" ["bFarthestFirst", "bUseHexLocation", "LocationOverride", "DebugDuration"]
    Change "TFTSortByFieldedTimeTargetRule" "Apply" ["bLatestFieldedFirst"]
    Change "TFTSortByPercentHealthTargetRule" "Apply" ["bHighestFirst"]
    Change "TFTSortByPercentManaTargetRule" "Apply" ["bHighestFirst"]
    Change "TFTSortByRemainingEffectDurationTargetRule" "Apply" ["GameplayEffect", "bHighestDurationsFirst", "bAggregateActiveEffectsDurations"]

    Unguarded "TFTShuffleTargetRule" "Apply" []
    Unguarded "TFTSortByActorDataTargetRule" "Apply" ["ActorDataArray"]
    Unguarded "TFTSortByAttributeTargetRule" "Apply" ["Attribute", "bHighestFirst"]
}
