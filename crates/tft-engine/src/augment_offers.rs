//! Augment offers in a match: the tiers of the three augment rounds (one weighted row of
//! DT__AugmentTierDistribution), each player's offer at 2-1, 3-2 and 4-2 (3 slots, each one NORMAL pick out of the
//! set's augment table with the config's 8 filters, in the player's army world), one re-roll a slot, the pick, the
//! timeout (the last slot), the tag filters and the round's category counts; what the augments' scripts ask of the
//! augment subsystems (OverrideTier, GrantRandomAugmentOfTier, GetAugmentTierForCurrentRoundIndex, OnPreAugmentRoll,
//! GetAbilitiesOfClassForAllPlayers).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde_json::{json, Value as J};
use tft_match::frame::{Match, Round, Rules};
use tft_match::shop::AUGMENT_OFFERING;
use tft_rng::Rand;

use crate::asc::asc_of;
use crate::charms_match::EngineCharms;
use crate::fx::IndexMap;
use crate::image::Image;
use crate::n;
use crate::py::*;
use crate::tables::{army_context, data_tags, pick_from_table, ALL, NORMAL};
use crate::tags as T;
use crate::value::*;
use crate::world::World;

pub static CONFIG: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("BP_Config_Augment18_C"));
pub static TABLE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Shared/DataTables/DA_18_AugmentsTable.DA_18_AugmentsTable"));
pub const PICK_COMPONENT: &str = "TFTAugmentPickContext";
pub const ROUND: i64 = 0;
pub const GAME: i64 = 1;
const CATEGORY: &str = "Augment.Category";
const EARLY: &str = "Augment.RoundVariant.Early";
const MID: &str = "Augment.RoundVariant.Mid";
const LATE: &str = "Augment.RoundVariant.Late";

// ---------------------------------------------------------------------------------------------------- the data
/// BP_Config_Augment18_C's numbers, the two DataTables' rows (data/augment_tables_set19.json), the table.
pub struct Config {
    pub slots: usize,
    pub rerolls: i64,
    pub mid: (i64, i64),
    pub late: (i64, i64),
    pub timeout: f64,
    pub filters: Vec<Value>,
    pub table: Option<ObjRef>,
    pub tier_rows: Vec<(String, Vec<Name>, f64)>,
    pub curve_table: Name,
    pub categories: Vec<(Name, String)>,
    /// AugmentCategoryRequirementTable's rows: (Tag, the RequirementPerAugmentSelectionIndex curve's table and row);
    /// empty when the config has no such table
    pub requirements: Vec<(Name, Name, String)>,
}

pub fn config(image: &Rc<Image>) -> Rc<Config> {
    image.memo("augment offers config", || {
        let d = image.class_defaults(Name::new(*CONFIG));
        let get = |k: &str| d.get(&Name::new(k)).cloned().unwrap_or(Value::None);
        let num = |v: Value, default: i64| if v.is_none() { default } else { v.i() };
        let cut = get("RoundCutoffs");
        let sr = |k: &str| {
            let x = cut.get(Name::new(k));
            (x.get(n!("Stage")).i(), x.get(n!("Round")).i())
        };
        let path = tft_match::data_file("augment_tables");
        let raw: J = serde_json::from_str(&std::fs::read_to_string(path).expect("augment tables data")).unwrap();
        let tier_rows = raw["tier_distribution"]["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let tiers = r["tiers"].as_array().unwrap().iter().map(|t| Name::new(t.as_str().unwrap())).collect();
                (r["name"].as_str().unwrap().to_owned(), tiers, r["weight"].as_f64().unwrap())
            })
            .collect();
        let lim = &raw["category_limits"];
        let categories = lim["rows"].as_array().unwrap().iter().map(|r| (Name::new(r["tag"].as_str().unwrap()), r["curve_row"].as_str().unwrap().to_owned())).collect();
        let requirements = match get("AugmentCategoryRequirementTable") {
            Value::Soft(path) => image.object_str(path.as_str()).map_or_else(Vec::new, |t| match t.get_n(n!("@rows")) {
                Value::Struct(rows) => rows
                    .borrow()
                    .values()
                    .filter_map(|r| {
                        let c = r.get(n!("RequirementPerAugmentSelectionIndex"));
                        let table = c.get(n!("CurveTable")).as_obj().map(|o| o.path.unwrap_or(o.name))?;
                        Some((T::name_of(&r.get(n!("Tag"))), table, c.get(n!("RowName")).name()?.as_str().to_owned()))
                    })
                    .collect(),
                _ => Vec::new(),
            }),
            _ => Vec::new(),
        };
        Config {
            requirements,
            slots: num(get("NumAugmentChoiceSlots"), 3) as usize,
            rerolls: num(get("NumRerollsPerSlot"), 1),
            mid: sr("MidRoundStart"),
            late: sr("LateRoundStart"),
            timeout: match get("SelectionTimeoutSecs") {
                Value::None => 48.0,
                v => v.f(),
            },
            filters: get("DataFilters").items().into_iter().filter(|f| f.as_obj().is_some()).collect(),
            table: image.object_str(*TABLE),
            tier_rows,
            curve_table: Name::new(lim["curve_table"].as_str().unwrap()),
            categories,
        }
    })
}

/// The encounter's data (TFTEncounterData) by its short name.
fn encounter_data(image: &Rc<Image>, name: &str) -> Option<ObjRef> {
    let all = image.memo("encounter datas", || {
        let is = |p: &&Name| image.raw[*p]["class"].as_str() == Some("TFTEncounterData");
        image.raw_order.iter().filter(is).map(|p| (p.as_str().rsplit('.').next().unwrap(), *p)).collect::<Vec<_>>()
    });
    all.iter().find(|x| x.0 == name).and_then(|x| image.object(x.1))
}

/// The indexes of the rounds whose round asset opens an augment offer for every living player: those with a
/// TFTAugmentRoundModifier (DA_Round_Augment at 2-1, 3-2 and 4-2).
pub fn augment_rounds(rules: &Rules) -> Vec<u32> {
    let assets = &rules.raw["rounds"]["round_assets"];
    let mut out = Vec::new();
    for r in &rules.rounds {
        let a = assets.as_object().and_then(|o| o.iter().find(|(p, _)| p.rsplit('.').next() == Some(r.data.as_str())).map(|(_, v)| v.clone())).unwrap_or(J::Null);
        let has = a["modifiers"].as_array().map_or(false, |ms| ms.iter().any(|m| m["class"].as_str() == Some("TFTAugmentRoundModifier")));
        if has {
            out.push(r.index);
        }
    }
    out
}

/// The stage-round against the cutoffs of Mid and Late.
pub fn round_variant(cfg: &Config, stage: i64, number: i64) -> Name {
    if (stage, number) >= cfg.late {
        Name::new(LATE)
    } else if (stage, number) >= cfg.mid {
        Name::new(MID)
    } else {
        Name::new(EARLY)
    }
}

/// Tags that a player's offers must have or must not have: for how long, and for which slot.
#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    pub lifetime: i64,
    pub all_slots: bool,
    pub slot: i64,
    pub tags: Vec<Name>,
}

impl Instance {
    fn applies(&self, slot: i64) -> bool {
        self.all_slots || self.slot == slot
    }
    fn json(&self) -> J {
        json!([self.lifetime, self.all_slots, self.slot, self.tags.iter().map(|t| t.as_str()).collect::<Vec<_>>()])
    }
}

/// Tag filter data (Lifetime, Tags) added for every slot: to the instance of the same lifetime for every slot, or a
/// new one.
fn add_instances(to: &mut Vec<Instance>, entries: &Value) {
    for e in entries.items() {
        let lifetime = e.get(n!("Lifetime")).i();
        let tags = T::names(&e.get(n!("Tags")));
        match to.iter_mut().find(|x| x.lifetime == lifetime && x.all_slots && x.slot == 0) {
            Some(got) => {
                for t in tags {
                    if !got.tags.contains(&t) {
                        got.tags.push(t);
                    }
                }
            }
            None => {
                let mut unique = Vec::new();
                for t in tags {
                    if !unique.contains(&t) {
                        unique.push(t);
                    }
                }
                to.push(Instance { lifetime, all_slots: true, slot: 0, tags: unique });
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------- the state
/// A player's TFTAugmentPlayerSubsystem, and the augments its army holds.
#[derive(Default, Clone)]
pub struct PlayerAugments {
    /// re-rolls per slot: the config's (an encounter adds to it)
    pub rerolls_per_slot: i64,
    /// the open offer: (augment, re-rolls left) per slot
    pub offer: Vec<(Option<ObjRef>, i64)>,
    pub previously: Vec<ObjRef>,
    pub counts: IndexMap<Name, i64>,
    pub required: Vec<Instance>,
    pub excluded: Vec<Instance>,
    pub held: Vec<ObjRef>,
    /// the tier a script set for the player's next offer (None: the round's)
    pub tier_override: Option<Name>,
    /// the round variant set for the player's rolls (None: the round's)
    pub variant_override: Option<Name>,
    /// the tier the player's offer of the open augment round shows: its first augment's Tier; None before the round's
    /// offer
    pub shown_tier: Option<Name>,
    /// the offer waits for the player's open armory to end
    pub waiting: bool,
}

fn has(v: &[ObjRef], d: &ObjRef) -> bool {
    v.iter().any(|x| Rc::ptr_eq(x, d))
}

impl PlayerAugments {
    /// What a granted augment changes in the player's later offers: it is not offered again, and the tags it asks for and
    /// shuts out join the player's.
    pub fn note_held(&mut self, d: &ObjRef) {
        if !has(&self.previously, d) {
            self.previously.push(d.clone());
        }
        self.held.push(d.clone());
        add_instances(&mut self.required, &d.get_n(n!("RequiredTagsToAddOnGrant")));
        add_instances(&mut self.excluded, &d.get_n(n!("ExcludedTagsToAddOnGrant")));
        add_instances(&mut self.excluded, &d.get_n(n!("ExcludedTagsToAddOnShow")));
    }

    /// What ends with the choice: the tags of the round, the category counts, the tier's and the variant's overrides.
    pub fn forget_round(&mut self) {
        self.required.retain(|x| x.lifetime != ROUND);
        self.excluded.retain(|x| x.lifetime != ROUND);
        self.counts.clear();
        self.tier_override = None;
        self.variant_override = None;
    }

    pub fn state(&self) -> J {
        json!({
            "offer": self.offer.iter().map(|(d, n)| json!([d.as_ref().map(|d| d.name.as_str()), n])).collect::<Vec<_>>(),
            "previously": self.previously.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            "counts": self.counts.iter().map(|(k, v)| json!([k.as_str(), v])).collect::<Vec<_>>(),
            "required": self.required.iter().map(Instance::json).collect::<Vec<_>>(),
            "excluded": self.excluded.iter().map(Instance::json).collect::<Vec<_>>(),
            "held": self.held.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            "override": [self.tier_override.map(|t| t.as_str()), self.variant_override.map(|t| t.as_str())],
        })
    }
}

/// What the filters of one roll read: the player's augment state and the match's, as they stand.
pub struct PickView {
    pub slot: i64,
    pub army: ObjRef,
    pub index: i64,
    pub tier: Name,
    pub variant: Name,
    pub previously: Vec<ObjRef>,
    pub counts: IndexMap<Name, i64>,
    pub required: Vec<Instance>,
    pub excluded: Vec<Instance>,
    pub offer: Vec<Option<ObjRef>>,
    pub others: Vec<ObjRef>,
    /// what the other players hold and are shown
    pub rivals: Vec<ObjRef>,
    pub categories: Vec<(Name, String)>,
    pub curve_table: Name,
    /// the augments the player can still see this round: each rolled slot's re-rolls left, and re-rolls per slot + 1
    /// for each slot not rolled yet
    pub left: i64,
    pub requirements: Vec<(Name, Name, String)>,
}

/// The match's tiers by augment round and the index of the present one, as the offers module last told the world.
#[derive(Default)]
struct RoundTiers {
    tiers: RefCell<Vec<Name>>,
    index: Cell<i64>,
}

/// The tier of the augment round after the present one; the empty tag past the list's end.
pub(crate) fn next_round_tier(w: &World) -> Name {
    let r = w.part::<RoundTiers>("augment round tiers");
    let next = usize::try_from(r.index.get() + 1).ok().and_then(|i| r.tiers.borrow().get(i).copied());
    next.unwrap_or_else(T::none)
}

#[derive(Default)]
struct PickPart(RefCell<Option<Rc<PickView>>>);

/// The pick's augment component (none: every filter says no).
fn view_of(w: &World, ctx: &ObjRef) -> Option<Rc<PickView>> {
    let comp = n!("TFTAugmentPickContext");
    if ctx.get_n(n!("Components")).items().iter().any(|c| c.as_obj().map_or(false, |o| o.cls == comp)) {
        return w.part::<PickPart>("augment pick").0.borrow().clone();
    }
    None
}

fn is_augment(w: &World, data: &ObjRef) -> bool {
    w.image.is_a(data.cls, n!("TFTAugmentData"))
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Obj(x), Value::Obj(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------------- the filters
fn tier_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    is_augment(w, data) && T::name_of(&data.get_n(n!("Tier"))) == v.tier
}

fn round_variant_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    if !is_augment(w, data) {
        return false;
    }
    let own = T::names(&data.get_n(n!("RoundVariant")));
    if own.is_empty() {
        return true;
    }
    T::has(&own, v.variant, false)
}

fn previous_offering_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    is_augment(w, data) && !has(&v.previously, data)
}

fn required_tags_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    if !is_augment(w, data) {
        return false;
    }
    let tags = data_tags(data);
    for inst in &v.required {
        if inst.applies(v.slot) && !inst.tags.iter().all(|t| T::has(&tags, *t, false)) {
            return false;
        }
    }
    true
}

fn excluded_tags_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return true };
    if !is_augment(w, data) {
        return true;
    }
    let tags = data_tags(data);
    if T::names(&flt.get_n(n!("ExcludedTags"))).iter().any(|t| T::has(&tags, *t, false)) {
        return false;
    }
    for inst in &v.excluded {
        if inst.applies(v.slot) && inst.tags.iter().any(|t| T::has(&tags, *t, false)) {
            return false;
        }
    }
    true
}

/// TFTAugmentAssociatedTraitDataFilter: an augment of a trait is refused when an earlier slot of the player's own
/// offer shows one of the same trait, and, unless the filter exempts the trait or the augment, when any OTHER player
/// of the match, an eliminated one too, holds or is shown one that is not exempted itself. What the player holds does
/// not count.
fn associated_trait_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    if !is_augment(w, data) {
        return false;
    }
    let trait_ = data.get_n(n!("AssociatedTrait"));
    if trait_.is_none() {
        return true;
    }
    let of_trait = |d: &ObjRef| same(&d.get_n(n!("AssociatedTrait")), &trait_);
    if v.offer.iter().take(v.slot.max(0) as usize).flatten().any(of_trait) {
        return false;
    }
    if flt.get_n(n!("LobbyExclusiveExemptedTraits")).items().iter().any(|t| same(t, &trait_)) {
        return true;
    }
    let free: Vec<ObjRef> = flt.get_n(n!("LobbyExclusiveExemptedAugments")).items().iter().filter_map(|d| d.as_obj().cloned()).collect();
    has(&free, data) || !v.rivals.iter().any(|d| !has(&free, d) && of_trait(d))
}

fn category_limit_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    if !is_augment(w, data) {
        return false;
    }
    let tags = data_tags(data);
    for (tag, row) in &v.categories {
        if !T::has(&tags, *tag, false) {
            continue;
        }
        let limit = match w.image.curve(v.curve_table, row, v.index as f64) {
            Some(x) => (x as f32).floor() as i64,
            None => 0,
        };
        if limit <= v.counts.get(tag).copied().unwrap_or(0) {
            return false;
        }
    }
    true
}

/// TFTAugmentCategoryRequirementDataFilter: no requirement table: pass. For each row of the config's
/// AugmentCategoryRequirementTable, missing = floor(the row's curve at the augment round's index) - the round's count
/// of its Tag (the counts the category limit reads); a row with some missing adds them up and keeps its tag. When
/// anything is missing and the augments the player can still see this round (PickView::left) are that many or fewer,
/// only an augment holding one of those tags (its tags with their parents) passes. The present data has no filter of
/// this class: it is here for data that adds one.
fn category_requirement_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    if !is_augment(w, data) {
        return false;
    }
    if v.requirements.is_empty() {
        return true;
    }
    let mut missing = 0;
    let mut wanted = Vec::new();
    for (tag, table, row) in &v.requirements {
        let need = match w.image.curve(*table, row, v.index as f64) {
            Some(x) => (x as f32).floor() as i64,
            None => 0,
        };
        let short = need - v.counts.get(tag).copied().unwrap_or(0);
        if short > 0 {
            missing += short;
            wanted.push(*tag);
        }
    }
    if missing == 0 || v.left > missing {
        return true;
    }
    let tags = data_tags(data);
    wanted.iter().any(|t| T::has(&tags, *t, false))
}

fn exclusive_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    if !is_augment(w, data) {
        return false;
    }
    let co = T::names(&flt.get_n(n!("CoExclusiveAugmentTags")));
    for other in &v.others {
        if Rc::ptr_eq(other, data) {
            return false;
        }
        if !co.is_empty() {
            let ot = data_tags(other);
            if co.iter().any(|t| T::has(&ot, *t, false)) {
                return false;
            }
        }
    }
    true
}

/// The Requirements filter's context tags: the variant, and Augment.Filtering.EssentialFiltersOnly in an Early round
/// when it is the first augment round.
pub fn requirements_context(variant: Name, index: i64) -> Vec<Name> {
    let mut context = vec![variant];
    if variant == n!(EARLY) && index == 0 {
        context.push(n!("Augment.Filtering.EssentialFiltersOnly"));
    }
    context
}

fn requirements_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Some(v) = view_of(w, ctx) else { return false };
    if !is_augment(w, data) || !crate::army_filters::lives(&v.army) {
        return false;
    }
    // the context: the round's variant, and Augment.Filtering.EssentialFiltersOnly in the first augment round when
    // its variant is Early. Makeshift Armor, Verticality and others exclude that tag in their WhenToApply: in the
    // first round their army requirements do not apply.
    let context = requirements_context(v.variant, v.index);
    for d in data.get_n(n!("AugmentOfferingFilterDefinitions")).items() {
        let when = d.get(n!("WhenToApply"));
        let need = T::names(&when.get(n!("RequiredTags")));
        let without = T::names(&when.get(n!("ExcludedTags")));
        if !need.iter().all(|t| T::has(&context, *t, false)) || without.iter().any(|t| T::has(&context, *t, false)) {
            continue;
        }
        // the entry's filter object, asked as any table filter is, with the pick's context (which holds the army); an
        // entry without one refuses
        let f = d.get(n!("DataTableFilter"));
        if f.as_obj().is_none() || !crate::tables::asks(w, &f, ctx, data) {
            return false;
        }
    }
    true
}

/// The augment filters, among the table filters every world knows (tables.rs).
pub fn register(w: &mut World) {
    crate::tables::add_filter(w, n!("TFTAugmentTierDataFilter"), tier_filter);
    crate::tables::add_filter(w, n!("TFTAugmentRoundVariantDataFilter"), round_variant_filter);
    crate::tables::add_filter(w, n!("TFTAugmentPreviousOfferingDataFilter"), previous_offering_filter);
    crate::tables::add_filter(w, n!("TFTAugmentRequiredTagsDataFilter"), required_tags_filter);
    crate::tables::add_filter(w, n!("TFTAugmentExcludedTagsDataFilter"), excluded_tags_filter);
    crate::tables::add_filter(w, n!("TFTAugmentAssociatedTraitDataFilter"), associated_trait_filter);
    crate::tables::add_filter(w, n!("TFTAugmentCategoryLimitDataFilter"), category_limit_filter);
    crate::tables::add_filter(w, n!("TFTAugmentExclusiveDataFilter"), exclusive_filter);
    crate::tables::add_filter(w, n!("TFTAugmentRequirementsDataFilter"), requirements_filter);
    crate::tables::add_filter(w, n!("TFTAugmentCategoryRequirementDataFilter"), category_requirement_filter);
    crate::army_filters::register(w);
    // what the requirement scripts ask
    reg(w, &["TFTDataSubsystem::GetNameStringSafe"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) => Value::Str(o.name),
        _ => Value::str("None"),
    });
    // (up to the data's own LevelMax, 4 for a champion; no champion data: the largest number)
    reg(w, &["TFTChampionSubsystem::GetNumCopiesRequiredToReachStarLevel"], |w, _, a| {
        let Some(data) = arg(a, 0).as_obj().filter(|d| w.image.is_a(d.cls, n!("TFTChampionData"))).cloned() else { return int(i32::MAX as i64) };
        let raw = crate::units::raw_ability_props(w, &data.get_n(n!("AbilityComponent")));
        let most = crate::units::raw_attributes(&raw).into_iter().find(|x| x.0 == n!("LevelMax")).map_or(0, |x| x.1 as i64);
        let star = opt(a, 1, int(1)).i().min(most).max(1);
        int((data.get_n(n!("NumCopiesToStarUp")).i() as f32).powf(star as f32 - 1.0) as i64)
    });
    // what the augments' scripts ask of the augment subsystems
    reg(w, &["TFTAugmentPlayerSubsystem::GetAugmentPlayerSubsystem"], |w, _, a| match arg(a, 0) {
        Value::None => Value::None,
        v => {
            let army = v
                .as_obj()
                .and_then(|o| crate::natives_shop::army_from_obj(w, o))
                .or_else(|| crate::natives_shop::active_army(w));
            Value::Obj(augment_sub(w, army.as_ref()))
        }
    });
    reg(w, &["TFTAugmentPlayerSubsystem::OverrideTier"], |w, _, a| {
        w.part::<AugmentAsked>("augment asked").asked.borrow_mut().push(Asked::Override(T::name_of(&arg(a, 0))));
        Value::None
    });
    reg(w, &["TFTAugmentPlayerSubsystem::GrantRandomAugmentOfTier"], |w, _, a| {
        w.part::<AugmentAsked>("augment asked").asked.borrow_mut().push(Asked::Grant(T::name_of(&arg(a, 0)), T::name_of(&arg(a, 1))));
        Value::None
    });
    reg(w, &["TFTAugmentSubsystem::GetAugmentTierForCurrentRoundIndex"], |w, _, _| {
        T::tag_struct(w.part::<AugmentAsked>("augment asked").round_tier.get().unwrap_or_else(T::none))
    });
    // GetAbilitiesOfClassForAllPlayers (below GrantAugment): every player of the match in the player list's order,
    // the eliminated ones left out; of its army the first augment actor of the data; of its ability specs of the
    // class (or a child class) the instances.
    // GrantAugment(Army, AugmentData): that army's player gets the augment (served by the match's side:
    // MatchAugments::serve); no army or no augment data: nothing, and the script is told nothing. Pyramid Scheme.
    reg(w, &["TFTAugmentLibrary::GrantAugment"], |w, _, a| {
        if let (Value::Obj(army), Value::Obj(data)) = (arg(a, 0), arg(a, 1)) {
            if crate::natives_board::is_army(&army) && is_augment(w, &data) {
                w.part::<AugmentAsked>("augment asked").asked.borrow_mut().push(Asked::GrantData(army, data));
            }
        }
        Value::None
    });
    reg(w, &["TFTAugmentSubsystem::GetAbilitiesOfClassForAllPlayers"], |w, _, a| {
        let (Some(cls), Value::Obj(data)) = (arg(a, 0).class_name(), arg(a, 1)) else { return Value::new_list(Vec::new()) };
        let armies = crate::natives_shop::shop(w).map(|s| s.armies()).unwrap_or_default();
        // an eliminated player's army is skipped
        let out_of_it = |army: &ObjRef| crate::natives_gaps::player_out(w, crate::natives_more::player_of(w, army).as_ref());
        let mut outv = Vec::new();
        for army in armies.into_iter().filter(|a| !out_of_it(a)) {
            let actor = crate::augments::actors_of(&army).into_iter().find(|x| {
                let dd = x.ext_ref().and_then(|e| e.actor().unwrap().data.borrow().clone());
                dd.map_or(false, |d| Rc::ptr_eq(&crate::data_modifiers::asset(&d), &data))
            });
            let Some(s) = actor.as_ref().and_then(asc_of) else { continue };
            let specs: Vec<_> = s.specs.borrow().iter().cloned().collect();
            for sp in specs.iter() {
                if w.image.is_a(sp.cls, cls) {
                    outv.extend(sp.instances.borrow().iter().cloned().map(Value::Obj));
                }
            }
        }
        Value::new_list(outv)
    });
}

/// What a script asked of the player's augment subsystem (served by MatchAugments::serve, in order).
#[derive(Clone, Debug)]
pub enum Asked {
    /// OverrideTier(Tier)
    Override(Name),
    /// GrantRandomAugmentOfTier(Tier, RoundVariant)
    Grant(Name, Name),
    /// TFTAugmentLibrary::GrantAugment(army, augment), of any army
    GrantData(ObjRef, ObjRef),
}

/// The army world's side of the player's augment subsystem: what its scripts asked and the offers module has not
/// served yet, and the match's tier of the current augment round as the module last told it (before it sends
/// OnPreAugmentRoll).
/// Per-army TFTAugmentPlayerSubsystem in a shared match world (falls back to world singleton when no army is known).
pub fn augment_sub(w: &World, army: Option<&ObjRef>) -> ObjRef {
    if let Some(a) = army {
        if let Some(Value::Obj(sub)) = a.props().get(&n!("@augment_sub")).cloned() {
            return sub;
        }
        let cls = n!("TFTAugmentPlayerSubsystem");
        let sub = w.make_obj(cls, Name::new(&format!("TFTAugmentPlayerSubsystem_{}", w.handle())), w.image.class_defaults(cls), None);
        sub.set(n!("@army"), Value::Obj(a.clone()));
        a.set(n!("@augment_sub"), Value::Obj(sub.clone()));
        return sub;
    }
    w.subsystem(n!("TFTAugmentPlayerSubsystem"))
}

#[derive(Default)]
pub struct AugmentAsked {
    pub asked: RefCell<Vec<Asked>>,
    pub round_tier: Cell<Option<Name>>,
}

// ---------------------------------------------------------------------------------------------------- the match's side
/// The augment offers of a match. The players' armies are the charms' army worlds (EngineCharms).
pub struct MatchAugments {
    pub cfg: Rc<Config>,
    pub players: Vec<PlayerAugments>,
    /// which augment round it is, from 0
    pub index: i64,
    open_round: Option<Round>,
    /// what happened, in order
    pub log: Vec<J>,
    pub stats: IndexMap<String, i64>,
    rounds: Vec<u32>,
    pub row: Option<String>,
    pub tiers: Vec<Name>,
    /// filters added to every roll (an encounter's GlobalDataFiltersOnSpawn)
    pub extra_filters: Vec<Value>,
    /// false: no offers at all (augments are only granted)
    pub offers: bool,
    /// what the next rolls give, in order, in place of a roll; empty: the rolls are rolled
    pub handed: Vec<ObjRef>,
}

impl MatchAugments {
    /// The match's augments begin: the tiers' row is rolled (one rand(), weights in table order), from the match's
    /// own random stream.
    pub fn new(image: &Rc<Image>, rules: &Rules, rand: &mut dyn Rand, players: usize) -> MatchAugments {
        let cfg = config(image);
        let rows = &cfg.tier_rows;
        let total: i64 = rows.iter().map(|(_, _, w)| (*w as i64).max(0)).sum();
        let (mut row, mut tiers) = (None, Vec::new());
        if total > 0 {
            tft_rng::tape::say("augment tiers", String::new);
            let u = rand.frand();
            let mut roll = ((u * total as f32) as i64).min(total - 1) + 1;
            for (name, t, weight) in rows {
                roll -= *weight as i64;
                if roll <= 0 {
                    row = Some(name.clone());
                    tiers = t.clone();
                    break;
                }
            }
        }
        MatchAugments {
            cfg: cfg.clone(),
            players: vec![PlayerAugments { rerolls_per_slot: cfg.rerolls, ..PlayerAugments::default() }; players],
            extra_filters: Vec::new(),
            index: 0,
            open_round: None,
            log: Vec::new(),
            stats: IndexMap::default(),
            rounds: augment_rounds(rules),
            row,
            tiers,
            offers: true,
            handed: Vec::new(),
        }
    }

    // -- what the match's encounters change
    /// An augment round's tier, when the round is one of the match's augment rounds (else nothing).
    pub fn override_tier(&mut self, index: usize, tag: Name) {
        if index < self.tiers.len() {
            self.tiers[index] = tag;
        }
    }

    /// TFTAugmentPlayerSubsystem's re-rolls per slot += n, and every slot of the offer open now gets n more re-rolls
    /// too.
    pub fn add_rerolls(&mut self, p: usize, n: i64) {
        let me = &mut self.players[p];
        me.rerolls_per_slot += n;
        for inst in me.offer.iter_mut() {
            inst.1 += n;
        }
    }

    pub fn add_filters(&mut self, filters: Vec<Value>) {
        self.extra_filters.extend(filters.into_iter().filter(|f| f.as_obj().is_some()));
    }

    /// What the encounter drawn at 1-1 changes: the tiers, the re-rolls and its data's GlobalDataFiltersOnSpawn, each
    /// object of the list, whatever its class (Emblem Ensemble has two: tags, and TFTExcludeDataDataTableFilter with
    /// Urf's Grab Bag).
    pub fn encounter_drawn(&mut self, m: &Match, image: &Rc<Image>) {
        let Some(e) = m.encounters.as_ref() else { return };
        for (i, t) in e.augment_tiers.iter().enumerate() {
            if let Some(t) = t {
                self.override_tier(i, Name::new(t));
            }
        }
        for (&number, &n) in &e.augment_rerolls {
            self.add_rerolls(number as usize - 1, n);
        }
        let own = e.name.as_ref().and_then(|n| encounter_data(image, n)).map(|d| d.get_n(n!("GlobalDataFiltersOnSpawn")).items());
        if let Some(own) = own {
            self.add_filters(own);
        } else if !e.augment_excluded_tags.is_empty() {
            let cls = n!("TFTAugmentExcludedTagsDataFilter");
            let flt = Obj::new(cls, Name::new("EncounterExcludedTags"), Rc::new(Fields::default()), None, None);
            flt.set(n!("ExcludedTags"), T::container(e.augment_excluded_tags.iter().map(|t| Name::new(t))));
            self.add_filters(vec![Value::Obj(flt)]);
        }
    }

    /// The world learns the tiers and the index (next_round_tier).
    fn tell_tiers(&self, w: &World) {
        let r = w.part::<RoundTiers>("augment round tiers");
        *r.tiers.borrow_mut() = self.tiers.clone();
        r.index.set(self.index);
    }

    fn stat(&mut self, k: &str) {
        *self.stats.entry(k.to_owned()).or_insert(0) += 1;
    }

    /// The names of the augments the player's army holds (for its fights).
    pub fn held(&self, p: usize) -> Vec<Name> {
        self.players[p].held.iter().map(|d| d.name).collect()
    }

    pub fn is_open(&self, p: usize) -> bool {
        !self.players[p].offer.is_empty()
    }

    /// The tier of the augment round being played (or about to be).
    pub fn tier(&self) -> Name {
        self.tiers.get(self.index as usize).copied().unwrap_or_else(T::none)
    }

    /// The tier of the present augment round, the unset tier out of range.
    pub fn round_tier(&self) -> Name {
        if self.index >= 0 {
            self.tiers.get(self.index as usize).copied().unwrap_or_else(T::none)
        } else {
            T::none()
        }
    }

    pub fn is_augment_round(&self, r: &Round) -> bool {
        self.rounds.contains(&r.index)
    }

    /// An augment round starts: every living army's offer is rolled, in the match's order.
    pub fn round_begins(&mut self, m: &mut Match, r: &Round, charms: &EngineCharms) {
        if r.index == 0 {
            // at 1-1 the match's encounter (tft-match encounters.rs, drawn then) has its say first
            self.encounter_drawn(m, &charms.shared.image);
        }
        self.tell_tiers(&charms.shared.world);
        if !self.offers || !self.is_augment_round(r) {
            return;
        }
        self.open_round = Some(r.clone());
        for pl in self.players.iter_mut() {
            pl.shown_tier = None;
        }
        for p in m.alive() {
            self.open(m, p, r, charms);
        }
    }

    /// The timeout: an army still holding an offer gets its last slot, in any round; after an augment round the next
    /// one's index. An offer still waiting for an armory gives nothing now and is rolled later, with the next augment
    /// round's tier.
    pub fn planning_ended(&mut self, m: &mut Match, r: &Round, charms: &EngineCharms) {
        for p in m.alive() {
            if !self.players[p].offer.is_empty() {
                self.stat("timed out");
                let last = self.players[p].offer.len() - 1;
                self.select(m, p, last, charms);
            }
        }
        if self.open_round.as_ref().map(|x| x.index) == Some(r.index) {
            self.index += 1;
            self.open_round = None;
            self.tell_tiers(&charms.shared.world);
        }
    }

    /// The offers whose player's armory has ended since: each is rolled now, before any waiting armory opens. One
    /// that stays empty lets the waiting armories open.
    pub fn open_waiting(&mut self, m: &mut Match, charms: &EngineCharms) {
        if !self.players.iter().any(|x| x.waiting) {
            return;
        }
        let Some(ri) = m.round else { return };
        let r = m.rules.rounds[ri].clone();
        for p in m.alive() {
            if !self.players[p].waiting || charms.armory_active(p) {
                continue;
            }
            self.players[p].waiting = false;
            charms.armory_offer_waits(p, false);
            self.open(m, p, &r, charms);
            if self.players[p].offer.is_empty() {
                charms.armories_disable(m, p, 0);
            }
        }
    }

    fn open(&mut self, m: &mut Match, p: usize, r: &Round, charms: &EngineCharms) {
        // a player with an armory open: the offer waits for its end, with no roll
        if charms.armory_active(p) {
            self.players[p].waiting = true;
            charms.armory_offer_waits(p, true);
            return;
        }
        self.players[p].offer = vec![(None, self.players[p].rerolls_per_slot); self.cfg.slots];
        self.pre_roll(m, p, r, charms); // OnPreAugmentRoll to the army's scripts, before slot 0 is rolled
        for slot in 0..self.cfg.slots {
            let got = self.roll(m, p, slot, r, charms);
            if got.is_none() {
                // a roll that gives nothing empties the offer and ends it
                self.log.push(json!(["empty", p, slot]));
                self.players[p].offer.clear();
                m.players[p].shop.clear_disable_tag(AUGMENT_OFFERING);
                return;
            }
            self.show(p, slot, got);
        }
        // a player steered to a hero comp (tft-match shop.rs Steer): the first slot is drawn again until the comp's
        // augment comes, 300 draws at most: after that this offer cannot hold it (another tier, another round)
        if let Some(want) = m.players[p].shop.steer.as_ref().and_then(|s| s.augment).filter(|w| !self.held(p).contains(w)) {
            if !self.players[p].offer.iter().any(|(d, _)| d.as_ref().is_some_and(|d| d.name == want)) {
                if let Some(got) = (0..300).find_map(|_| self.roll(m, p, 0, r, charms).filter(|d| d.name == want)) {
                    self.show(p, 0, Some(got));
                }
            }
        }
        // the offer is made: the shop takes no command until the pick
        m.players[p].shop.set_disable_tag(AUGMENT_OFFERING);
        charms.armories_disable(m, p, 1); // no armory opens until the pick, taken back in select
    }

    /// One pick out of the augment table for the slot, in the army's world, with its random numbers.
    pub fn roll(&mut self, m: &mut Match, p: usize, slot: usize, r: &Round, charms: &EngineCharms) -> Option<ObjRef> {
        if !self.handed.is_empty() {
            return Some(self.handed.remove(0));
        }
        let got = self.pick(m, p, slot, r, charms, NORMAL).into_iter().next();
        if got.is_none() {
            self.stat("a slot with no augment");
        }
        got
    }

    /// Every augment the slot's roll could give now, each as likely as the others (no row of the table has a weight):
    /// the same pick with the strategy All, which draws nothing.
    pub fn could_give(&mut self, m: &mut Match, p: usize, slot: usize, r: &Round, charms: &EngineCharms) -> Vec<ObjRef> {
        self.pick(m, p, slot, r, charms, ALL)
    }

    fn pick(&mut self, m: &mut Match, p: usize, slot: usize, r: &Round, charms: &EngineCharms, strategy: i64) -> Vec<ObjRef> {
        self.tell_tiers(&charms.shared.world);
        let cfg = self.cfg.clone();
        let me = &self.players[p];
        // the player's own tier when it is set, else the match's tier of this augment round
        let tier = me.tier_override.unwrap_or_else(|| self.round_tier());
        let variant_override = me.variant_override;
        // every player of the match, those out of it too: their armies and what they held stand to its end
        let (mut others, mut rivals) = (Vec::new(), Vec::new());
        for (i, pl) in self.players.iter().enumerate() {
            let theirs: Vec<ObjRef> = pl.held.iter().cloned().chain(pl.offer.iter().filter_map(|(d, _)| d.clone())).collect();
            if i != p {
                rivals.extend(theirs.iter().cloned());
            }
            others.extend(theirs);
        }
        let (previously, counts, required, excluded) = (me.previously.clone(), me.counts.clone(), me.required.clone(), me.excluded.clone());
        let offer: Vec<Option<ObjRef>> = me.offer.iter().map(|(d, _)| d.clone()).collect();
        let left: i64 = (0..cfg.slots).map(|i| match me.offer.get(i) {
            Some((Some(_), n)) => *n,
            _ => me.rerolls_per_slot + 1,
        }).sum();
        let index = self.index;
        let mut filters = cfg.filters.clone();
        filters.extend(self.extra_filters.iter().cloned());
        charms.with_army(m, p, r, |w, army| {
            let comp_cls = n!("TFTAugmentPickContext");
            let comp = w.make_obj(comp_cls, Name::new(&format!("{PICK_COMPONENT}_{}", w.handle())), w.image.class_defaults(comp_cls), None);
            comp.set(n!("Army"), Value::Obj(army.clone()));
            comp.set(n!("SlotIndex"), int(slot as i64));
            let view = PickView {
                slot: slot as i64,
                army: army.clone(),
                index,
                tier,
                // the player's own variant when it is set, else the round's
                variant: variant_override.unwrap_or_else(|| round_variant(&cfg, r.stage as i64, r.number as i64)),
                previously,
                counts,
                required,
                excluded,
                offer,
                others,
                rivals,
                categories: cfg.categories.clone(),
                curve_table: cfg.curve_table,
                left,
                requirements: cfg.requirements.clone(),
            };
            let part = w.part::<PickPart>("augment pick");
            *part.0.borrow_mut() = Some(Rc::new(view));
            let ctx = army_context(w, &Value::Obj(army.clone()));
            let picked = match &cfg.table {
                Some(t) => pick_from_table(w, t, strategy, 1, filters, vec![Value::Obj(ctx), Value::Obj(comp)], Vec::new(), None),
                None => Vec::new(),
            };
            *part.0.borrow_mut() = None;
            picked.iter().filter_map(|x| x.as_obj().cloned()).filter(|d| is_augment(w, d)).collect()
        })
    }

    /// An augment shown in a slot: it is not offered again, its categories are counted, and the tags it shuts out are
    /// added.
    pub fn show(&mut self, p: usize, slot: usize, data: Option<ObjRef>) {
        self.log.push(json!(["show", p, slot, data.as_ref().map(|d| d.name.as_str())]));
        let me = &mut self.players[p];
        me.offer[slot].0 = data.clone();
        // the tier the player's offer shows: the first offered augment's Tier
        if let Some(t) = me.offer.iter().find_map(|(d, _)| d.as_ref().map(|d| crate::tags::name_of(&d.get_n(n!("Tier"))))) {
            me.shown_tier = Some(t);
        }
        let Some(data) = data else { return };
        if !has(&me.previously, &data) {
            me.previously.push(data.clone());
        }
        for t in data_tags(&data) {
            if T::matches(t, Name::new(CATEGORY)) {
                *me.counts.entry(t).or_insert(0) += 1;
            }
        }
        add_instances(&mut me.excluded, &data.get_n(n!("ExcludedTagsToAddOnShow")));
    }

    /// The slot rolled again when it has re-rolls left.
    pub fn reroll(&mut self, m: &mut Match, p: usize, slot: usize, charms: &EngineCharms) -> bool {
        // (the round now: an offer that waited for an armory may open in a round that is no augment round)
        let Some(r) = m.round.map(|ri| m.rules.rounds[ri].clone()) else { return false };
        if slot >= self.players[p].offer.len() || self.players[p].offer[slot].1 <= 0 {
            return false;
        }
        self.log.push(json!(["reroll", p, slot]));
        // a roll that gives nothing changes nothing
        let Some(got) = self.roll(m, p, slot, &r, charms) else { return false };
        self.show(p, slot, Some(got));
        self.players[p].offer[slot].1 -= 1;
        self.stat("re-rolls");
        true
    }

    /// The pick: the round's tag filters and counts go, the augment is granted, the offer is emptied.
    pub fn select(&mut self, m: &mut Match, p: usize, slot: usize, charms: &EngineCharms) -> bool {
        if slot >= self.players[p].offer.len() {
            return false;
        }
        let data = self.players[p].offer[slot].0.clone();
        self.players[p].forget_round();
        self.log.push(json!(["select", p, slot, data.as_ref().map(|d| d.name.as_str())]));
        if let Some(d) = &data {
            self.stat("picked");
            self.grant(m, p, d, charms);
        }
        self.players[p].offer.clear();
        m.players[p].shop.clear_disable_tag(AUGMENT_OFFERING);
        charms.armories_disable(m, p, -1); // the waiting armories may open again
        true
    }

    /// The augment granted and held by the army (its scripts run in the army's world). Also for an augment given
    /// without an offer.
    pub fn grant(&mut self, m: &mut Match, p: usize, d: &ObjRef, charms: &EngineCharms) {
        self.grant_inner(m, p, d, charms, false);
    }

    /// grant; nested: an augment granted while another's grant runs (GrantRandomAugmentOfTier): its actor joins the
    /// army world already as the match has it, and the outer grant serves, runs the world and takes what it hands out.
    fn grant_inner(&mut self, m: &mut Match, p: usize, d: &ObjRef, charms: &EngineCharms, nested: bool) {
        self.players[p].note_held(d);
        // the actor joins (charms_match.rs picked_add), what its scripts asked is served, the world runs and what it
        // hands out is taken (picked_run); a nested grant only adds the actor
        let Some(ri) = m.round else { return };
        let r = m.rules.rounds[ri].clone();
        if !charms.picked_add(m, p, &r, d, !nested) || nested {
            return;
        }
        self.serve(m, p, charms);
        charms.picked_run(m, p, &r);
    }

    /// OnPreAugmentRoll(player state, the augment round's index + 1), told before slot 0 is rolled; nothing is done
    /// for an army whose world has no listener.
    fn pre_roll(&mut self, m: &mut Match, p: usize, r: &Round, charms: &EngineCharms) {
        let listens = charms.players[p].0.aw.borrow().as_ref().map_or(false, |aw| {
            let sub = aw.army.props().get(&n!("@augment_sub")).and_then(|v| v.as_obj().cloned());
            sub.map_or(false, |s| !s.get_n(n!("OnPreAugmentRoll")).items().is_empty())
        });
        if !listens {
            return;
        }
        let tier = self.round_tier();
        let index = self.index;
        self.stat("OnPreAugmentRoll heard");
        charms.with_army(m, p, r, |w, army| {
            w.part::<AugmentAsked>("augment asked").round_tier.set(Some(tier));
            let sub = augment_sub(w, Some(army));
            let ps = crate::natives_more::player_of(w, army).map(Value::Obj).unwrap_or(Value::None);
            w.fire(&sub.get_n(n!("OnPreAugmentRoll")), &[ps, int(index + 1)]);
        });
        self.serve(m, p, charms);
    }

    /// What the army world's scripts asked of the player's augment subsystem, served in order.
    fn serve(&mut self, m: &mut Match, p: usize, charms: &EngineCharms) {
        loop {
            let next = {
                let aw = charms.players[p].0.aw.borrow().clone();
                let Some(aw) = aw else { return };
                let part = aw.world.part::<AugmentAsked>("augment asked");
                let mut todo = part.asked.borrow_mut();
                if todo.is_empty() {
                    None
                } else {
                    Some(todo.remove(0))
                }
            };
            match next {
                None => return,
                Some(Asked::Override(t)) => {
                    // the tier is set only when it is unset
                    if self.players[p].tier_override.is_none() {
                        self.players[p].tier_override = Some(t);
                        self.log.push(json!(["override tier", p, t.as_str()]));
                    } else {
                        self.stat("OverrideTier refused: the tier is already overridden");
                    }
                }
                Some(Asked::Grant(t, v)) => self.grant_random(m, p, t, v, charms),
                Some(Asked::GrantData(army, d)) => self.grant_to(m, &army, &d, Some(p), charms),
            }
        }
    }

    /// GrantAugment's grants asked since outside a pick (a script's, after a fight or as time passes): each to its
    /// army's player.
    pub fn serve_grants(&mut self, m: &mut Match, charms: &EngineCharms) {
        let part = charms.shared.world.part::<AugmentAsked>("augment asked");
        loop {
            let next = {
                let mut todo = part.asked.borrow_mut();
                let k = todo.iter().position(|x| matches!(x, Asked::GrantData(..)));
                k.map(|k| todo.remove(k))
            };
            let Some(Asked::GrantData(army, d)) = next else { return };
            self.grant_to(m, &army, &d, None, charms);
        }
    }

    /// `inside`: the player whose own grant is being made (its world is run and taken by that grant).
    fn grant_to(&mut self, m: &mut Match, army: &ObjRef, d: &ObjRef, inside: Option<usize>, charms: &EngineCharms) {
        let of = |p: &usize| charms.players[*p].0.aw.borrow().as_ref().is_some_and(|aw| Rc::ptr_eq(&aw.army, army));
        let Some(q) = (0..charms.players.len()).find(of) else { return };
        self.log.push(json!(["granted by a script", q, d.name.as_str()]));
        self.stat("granted by a script");
        self.grant_inner(m, q, d, charms, inside == Some(q));
    }

    /// TFTAugmentPlayerSubsystem::GrantRandomAugmentOfTier: the overrides set to (tier, variant), slot 0 rolled, the
    /// result granted and not shown, the overrides put back after the grant. A roll that gives nothing grants
    /// nothing.
    fn grant_random(&mut self, m: &mut Match, p: usize, tier: Name, variant: Name, charms: &EngineCharms) {
        let Some(ri) = m.round else { return };
        let r = m.rules.rounds[ri].clone();
        let keep = (self.players[p].tier_override, self.players[p].variant_override);
        self.players[p].tier_override = Some(tier);
        self.players[p].variant_override = Some(variant);
        let data = self.roll(m, p, 0, &r, charms);
        self.log.push(json!(["grant random", p, tier.as_str(), variant.as_str(), data.as_ref().map(|d| d.name.as_str())]));
        if let Some(d) = &data {
            self.stat("granted by GrantRandomAugmentOfTier");
            self.grant_inner(m, p, d, charms, true);
        }
        self.players[p].tier_override = keep.0;
        self.players[p].variant_override = keep.1;
    }

    pub fn state(&self) -> J {
        json!({
            "tiers": self.tiers.iter().map(|t| t.as_str()).collect::<Vec<_>>(),
            "row": self.row,
            "index": self.index,
            "players": self.players.iter().map(PlayerAugments::state).collect::<Vec<_>>(),
        })
    }
}

