//! Teamfight Tactics' shop: 32-bit floats in the tier draw and the prices, doubles in the table pick.
//!
//! Each player's [`Army`] owns an arena of unit actors (shop slots point into it as well); the shared [`Pool`], the random
//! numbers and the listeners are passed in per call through [`ShopEnv`]. A listener is a [`ShopHooks`]; its methods run at the
//! points where the game tells its own listeners.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde_json::Value;
use tft_rng::Rand;

use crate::curve::Curve;
use crate::names::Name;
use crate::uesort::ue_sort;

// ETFTDataTablePickStrategy
pub const NORMAL: u8 = 0;
pub const ALL: u8 = 1;
pub const UNIQUE: u8 = 2;
pub const REPEAT: u8 = 3;

pub const SCOUTING: &str = "Shop.Disable.Temporary.Scouting";
pub const FULL_ROUND: &str = "Shop.Disable.FullRound";
/// an augment is on offer (put on when the offer is rolled, off at the choice), an armory is open (off when it is closed, chosen
/// or taken whole). With either the shop takes no command of the player: no re-roll, experience, purchase or sale. The free roll
/// at the planning's start asks only for FullRound.
pub const AUGMENT_OFFERING: &str = "Shop.Disable.Temporary.AugmentOffering";
pub const ARMORY_OFFERING: &str = "Shop.Disable.Temporary.ArmoryOffering";
/// a round whose data holds TFTDisableShopRoundModifier (Intro1 1-2, the carousels, 1-1, Scuttle1): the shop takes no command all
/// round
pub const ROUND_MODIFIER: &str = "Shop.Disable.FullRound.RoundModifier";
pub const BUY_XP_DISABLED: &str = "Shop.BuyXP.Disable";

// ETFTShopSlotCostModifierMode
pub const COST_OVERRIDE: u8 = 0;
pub const COST_ADD: u8 = 1;
pub const COST_MULTIPLY: u8 = 2;
// ETFTShopLifetime: how long an entry of a slot's lists stays
pub const LIFETIME_GAME: u8 = 0;
pub const LIFETIME_ROUND: u8 = 1;
pub const LIFETIME_ROLL: u8 = 2;
// the kinds of the shop's re-roll effect (its LEVEL rounded half up; 0: without end)
pub const REROLL_ROUND_FREE: u8 = 1;
pub const REROLL_ROUND_PRICED: u8 = 2;
pub const REROLL_FREE: u8 = 3;
pub const REROLL_PRICED: u8 = 4;
/// what SetDisableTag accepts
pub const DISABLE_ROOTS: [&str; 2] = [FULL_ROUND, "Shop.Disable.Temporary"];
/// what SetRerollDisableTag accepts
pub const REROLL_DISABLE: &str = "Shop.Reroll.Disable";

// what a purchase answers
pub const BOUGHT: i32 = 0;
pub const NO_SUCH_SLOT: i32 = 1;
pub const SLOT_BLOCKED: i32 = 2;
pub const SLOT_EMPTY: i32 = 3;
pub const CANNOT_AFFORD: i32 = 4;
pub const BENCH_FULL: i32 = 5;
pub const NOT_NOW: i32 = 8;
pub const PAYMENT_FAILED: i32 = 9;
pub const NOTHING_GRANTED: i32 = 10;
pub const PARTLY_GRANTED: i32 = 11;

pub fn default_data_path() -> std::path::PathBuf {
    crate::data_file("shop")
}

// ------------------------------------------------------------------------------------------------- the data
#[derive(Clone, Debug)]
pub enum Filter {
    /// TFTShopTierDataTableFilter
    Tier { restrict: Vec<i64> },
    /// TFTArmyActorLevelDataTableFilter, the shop's default filter
    ArmyActorLevel { required: Vec<u32>, excluded: Vec<u32>, use_base_data: bool },
    /// TFTIncludeDataDataTableFilter: a row passes only when its data is in the list (an empty list passes nothing). The list is
    /// the script's live object (AddDataToInclude appends, ClearIncludedData empties it), shared by every slot it was handed to,
    /// so it is held here by reference.
    Include(std::sync::Arc<std::sync::Mutex<Vec<Name>>>),
    /// TFTUnlockDataTableFilter: the row's champion is unlocked for the pick's army's player (a champion that is not unlockable
    /// is always unlocked). The engine's unlock system (tft-engine unlocks.rs) fills Army.unlocked and sets Army.unlocks_on. With
    /// no army in the pick every unlockable champion is refused.
    Unlock,
    /// DF_BaronNashor19_EnsembleFilter_C, on Baron Nashor's five instruments: the army may be offered the row now
    /// (Army::open_rows, which the engine works out: unlocks.rs ensemble_rows) and the shop holds none of it
    /// (GetAllActorDataFromShop, as the slots stand while the shop is being filled)
    Ensemble,
    /// a filter that lets every row through: TFTRegisteredChampionDataFilter
    Pass(String),
}

/// A context object a script hands a shop slot (AddContextObjectToShopSlot). The fill puts each in the pick's context list, in
/// place of the list's first object of the same class.
#[derive(Clone, Debug, PartialEq)]
pub enum SlotContext {
    /// a TFTShopContext: its ShopTier stands for the slot's rolled tier (the shop's own context leaves the list)
    Shop { tier: u32 },
    /// a TFTShopLevelOffsetContext (AddShopLevelOffsetToShopSlot): its LevelOffset is the tier roll's level offset (the list's
    /// last such context)
    LevelOffset(i64),
}

impl Filter {
    pub fn from_json(f: &Value) -> Filter {
        let ints = |k: &str| -> Vec<i64> {
            f.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default()
        };
        match f.get("class").and_then(Value::as_str).unwrap_or("") {
            "TFTShopTierDataTableFilter" => Filter::Tier { restrict: ints("RestrictToTiers") },
            "TFTUnlockDataTableFilter" => Filter::Unlock,
            "DF_BaronNashor19_EnsembleFilter_C" => Filter::Ensemble,
            "TFTArmyActorLevelDataTableFilter" => Filter::ArmyActorLevel {
                required: ints("RequiredActorLevels").into_iter().map(|x| x as u32).collect(),
                excluded: ints("ExcludedActorLevels").into_iter().map(|x| x as u32).collect(),
                use_base_data: f.get("bUseActorBaseData").and_then(Value::as_bool).unwrap_or(true),
            },
            other => Filter::Pass(other.to_owned()),
        }
    }

    fn passes(&self, ctx: &PickContext, row: &Row) -> bool {
        match self {
            Filter::Tier { restrict } => {
                let first = restrict.is_empty() || row.tier.map_or(false, |t| restrict.contains(&t));
                let second = match &ctx.shop_context {
                    None => true,
                    Some(s) => row.tier.map_or(false, |t| t == s.tier as i64),
                };
                first && second
            }
            Filter::ArmyActorLevel { required, excluded, .. } => {
                let (Some(army), Some(data)) = (ctx.army, row.data) else { return true };
                let held = army.levels_of(data);
                if held.iter().any(|l| excluded.contains(l)) {
                    return false;
                }
                required.is_empty() || held.iter().all(|l| required.contains(l))
            }
            Filter::Include(list) => {
                let Some(d) = row.data else { return false };
                list.lock().map_or(false, |l| l.contains(&d))
            }
            Filter::Unlock => match (ctx.army, row.data) {
                // IsActorUnlocked: a data that is not unlockable is unlocked; else its progress entry's flag. Army.unlockable
                // holds the entries' datas, so a data without an entry passes too.
                (Some(army), Some(d)) if army.unlocks_on => !army.unlockable.contains(&d) || army.unlocked.contains(&d),
                // no army in the context: TFTUnlockDataTableFilter refuses every data whose unlock component is unlockable,
                // whoever has unlocked it
                (None, Some(d)) => !data_unlockable(d),
                _ => true,
            },
            Filter::Ensemble => match (ctx.army, row.data) {
                (Some(army), Some(d)) => army.open_rows.contains(&d) && !ctx.in_shop.contains(&d),
                _ => false,
            },
            Filter::Pass(_) => true,
        }
    }
}

/// The datas the unlock system makes unlockable (a TFTUnlockDataComponent with bIsUnlockable, the unlocks enabled), noted by the
/// engine when it starts a player's unlocks (tft-engine unlocks.rs start): the unlock filter with no army in its context refuses
/// them. A data property: the same for every player of the process's data.
static DATA_UNLOCKABLE: std::sync::RwLock<std::collections::BTreeSet<Name>> = std::sync::RwLock::new(std::collections::BTreeSet::new());

pub fn note_data_unlockable(d: Name) {
    DATA_UNLOCKABLE.write().unwrap_or_else(|e| e.into_inner()).insert(d);
}

pub fn data_unlockable(d: Name) -> bool {
    DATA_UNLOCKABLE.read().unwrap_or_else(|e| e.into_inner()).contains(&d)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeightClass {
    Pool,    // TFTShopPoolTableWeightCalculation
    Default, // TFTDefaultWeightCalculation
    Other,
}

/// A row of a data table.
#[derive(Clone, Debug)]
pub struct Row {
    pub data: Option<Name>,
    /// a TFTCharmData's row (Baron Nashor's instruments): what it puts in a slot is a charm, not a unit
    pub charm: bool,
    pub tier: Option<i64>,
    pub weight_class: Option<WeightClass>,
    pub start: f64,
    pub disabled: bool,
    pub pick_count: i64,
    pub filters: Vec<Filter>,
    pub table_filters: Vec<Filter>,
    pub cost_curve: Option<String>,
    pub cost_value: f64,
    pub copies_to_star_up: Option<i64>,
    /// the row's weight calculation's WeightModifiers, in order (TFTShopPoolTableWeightCalculation GetWeight: each one takes the
    /// weight after the pool count)
    pub modifiers: Vec<WeightModifier>,
}


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeightModifier {
    /// TFTUnlockSkipUnlockWeightModifier
    UnlockSkip,
    /// TFTUnlockNoncontestedOddsWeightModifier
    UnlockNoncontested,
}

/// The unlock config's weight settings (BP_Config_Unlocks19: TFTUnlockConfig SkipWeightConfig, ThreeStarWeightReduction), in the
/// game's floats.
#[derive(Clone, Debug, Default)]
pub struct UnlockWeights {
    pub floor: f32,
    pub base: f32,
    pub decay: f32,
    pub min_tier: i64,
    /// players who unlocked the champion -> (MaxUnitsLeftInPoolBeforeReduction, ReductionPerUnit, MinReduction)
    pub reduction: HashMap<i64, (i64, f32, f32)>,
}

pub struct ShopData {
    pub rows: Vec<Row>,
    pub odds: [Curve; 5],
    pub exp_per_level: Curve,
    pub unit_cost: HashMap<String, Curve>,
    pub reroll_cooldown: f64,
    pub luck_threshold: f64,
    pub luck_threshold_overrides: HashMap<Name, f64>,
    /// the threshold by the unit's cost tier (TierThresholdConstants)
    pub luck_tier_thresholds: HashMap<i64, f64>,
    /// what a unit's score loses when it shows up: the flat way's switch and amount (TFTShopWeightedLuckProtection) and the
    /// console value that goes before the amount (below 0: not set)
    pub luck_flat_reduction: bool,
    pub luck_appearance_reduction: f64,
    pub luck_appearance_setting: f64,
    pub luck_on: bool,
    pub luck_threshold_setting: f64,
    pub default_filters: Vec<Filter>,
    pub slots: usize,
    pub bench_capacity: usize,
    pub merge_delay: f64,
    pub star_max: u32,
    pub attributes: HashMap<String, f64>,
    /// the unlock config's weight settings (None: the data names none)
    pub unlock_weights: Option<UnlockWeights>,
    row_index: HashMap<Name, usize>,
}

impl ShopData {
    pub fn load_default() -> ShopData {
        ShopData::load(&default_data_path())
    }

    pub fn load(path: &Path) -> ShopData {
        let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let d: Value = serde_json::from_str(&text).expect("shop json");
        ShopData::from_json(&d)
    }

    pub fn from_json(d: &Value) -> ShopData {
        let mut rows = Vec::new();
        fn add(rows: &mut Vec<Row>, table: &Value, inherited: &[Filter], follow: bool) {
            let mut table_filters: Vec<Filter> = inherited.to_vec();
            table_filters.extend(table["filters"].as_array().unwrap().iter().map(Filter::from_json));
            for r in table["rows"].as_array().unwrap() {
                let w = r.get("weight").filter(|w| !w.is_null());
                let wclass = w.and_then(|w| w.get("class")).and_then(Value::as_str).map(|c| match c {
                    "TFTShopPoolTableWeightCalculation" => WeightClass::Pool,
                    "TFTDefaultWeightCalculation" => WeightClass::Default,
                    _ => WeightClass::Other,
                });
                let start = w
                    .and_then(|w| w.get("StartingPoolCount").or_else(|| w.get("Weight")))
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                let cost = r.get("cost").filter(|c| !c.is_null());
                rows.push(Row {
                    data: r["data"].as_str().map(Name::new),
                    charm: r.get("class").and_then(Value::as_str) == Some("TFTCharmData"),
                    tier: r.get("tier").and_then(Value::as_i64),
                    weight_class: wclass,
                    start,
                    disabled: w.and_then(|w| w.get("bDisabled")).and_then(Value::as_bool).unwrap_or(false),
                    pick_count: r["pick_count"].as_i64().unwrap_or(1),
                    filters: r["filters"].as_array().unwrap().iter().map(Filter::from_json).collect(),
                    table_filters: table_filters.clone(),
                    cost_curve: cost.and_then(|c| c.get("curve")).and_then(Value::as_str).map(str::to_owned),
                    cost_value: cost.and_then(|c| c.get("value")).and_then(Value::as_f64).unwrap_or(1.0),
                    copies_to_star_up: r.get("copies_to_star_up").and_then(Value::as_i64),
                    modifiers: w
                        .and_then(|w| w.get("modifiers"))
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|m| match m.as_str() {
                                    Some("TFTUnlockSkipUnlockWeightModifier") => Some(WeightModifier::UnlockSkip),
                                    Some("TFTUnlockNoncontestedOddsWeightModifier") => Some(WeightModifier::UnlockNoncontested),
                                    _ => None,
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                });
            }
            if follow {
                for inc in table["includes"].as_array().unwrap() {
                    add(rows, inc, &table_filters, false);
                }
            }
        }
        add(&mut rows, &d["table"], &[], true);
        // a file whose rows ask for the unlock config's factors must hold it (left out they would weigh 1, unseen)
        let asks = rows.iter().any(|r| !r.modifiers.is_empty());
        assert!(!asks || d["unlock_config"].is_object(), "the shop file's rows ask for the unlock weights and it has no unlock_config");
        let odds_rows = &d["odds"]["rows"];
        let names = ["OneCostOdds", "TwoCostOdds", "ThreeCostOdds", "FourCostOdds", "FiveCostOdds"];
        let odds = names.map(|n| Curve::from_json(&odds_rows[n]));
        let luck = &d["config"]["luck_protection"];
        let mut row_index = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            if let Some(n) = r.data {
                row_index.entry(n).or_insert(i);
            }
        }
        let star_max = d["army"]["star_level_max_seen_on_units"]
            .as_array()
            .and_then(|a| a.iter().filter_map(Value::as_i64).max())
            .unwrap_or(4) as u32;
        ShopData {
            rows,
            odds,
            exp_per_level: Curve::from_json(&d["exp_per_level"]["rows"]["ExpBreakpoints"]),
            unit_cost: d["unit_cost"]["rows"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), Curve::from_json(v)))
                .collect(),
            reroll_cooldown: d["config"]["reroll_cooldown_secs"].as_f64().unwrap(),
            luck_threshold: luck["threshold"].as_f64().unwrap(),
            luck_threshold_overrides: luck["threshold_overrides"]
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (Name::new(k), v.as_f64().unwrap())).collect())
                .unwrap_or_default(),
            // (a file may have none of these four: one threshold then, and a shown unit's score to 0)
            luck_tier_thresholds: luck["tier_thresholds"]
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (k.parse().expect("a cost tier"), v.as_f64().unwrap())).collect())
                .unwrap_or_default(),
            luck_flat_reduction: luck["flat_reduction"].as_bool().unwrap_or(false),
            luck_appearance_reduction: luck["appearance_reduction"].as_f64().unwrap_or(0.0),
            luck_appearance_setting: luck["appearance_setting_override"].as_f64().unwrap_or(-1.0),
            luck_on: luck["switch_on"].as_bool().unwrap_or(false) && !luck["struct"].is_null(),
            luck_threshold_setting: luck["threshold_setting_override"].as_f64().unwrap(),
            default_filters: d["config"]["default_filters"].as_array().unwrap().iter().map(Filter::from_json).collect(),
            slots: d["config"]["shop_slots"].as_u64().unwrap() as usize,
            bench_capacity: d["army"]["bench_capacity"].as_f64().unwrap() as usize,
            merge_delay: d["army"]["merged_champion_destroy_delay_secs"].as_f64().unwrap(),
            star_max,
            attributes: d["observed_army_attributes"]
                .as_object()
                .unwrap()
                .iter()
                .filter_map(|(k, v)| v.get("current").and_then(Value::as_f64).map(|c| (k.clone(), c)))
                .collect(),
            unlock_weights: d.get("unlock_config").filter(|u| !u.is_null()).map(|u| {
                let s = &u["SkipWeightConfig"];
                let t = &u["ThreeStarWeightReduction"];
                UnlockWeights {
                    floor: s["WeightMultiplierFloor"].as_f64().unwrap_or(0.0) as f32,
                    base: s["BaseWeightMultiplier"].as_f64().unwrap_or(1.0) as f32,
                    decay: s["WeightMultiplierDecayPerSkip"].as_f64().unwrap_or(0.0) as f32,
                    min_tier: t["MinTier"].as_i64().unwrap_or(i64::MAX),
                    reduction: t["PlayerUnlockedToWeightReduction"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|e| {
                                    let k = e[0].as_i64()?;
                                    let v = &e[1];
                                    Some((k, (v["MaxUnitsLeftInPoolBeforeReduction"].as_i64()?, v["ReductionPerUnit"].as_f64()? as f32, v["MinReduction"].as_f64()? as f32)))
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                }
            }),
            row_index,
        }
    }

    pub fn row_of(&self, unit: Name) -> Option<&Row> {
        self.row_index.get(&unit).map(|&i| &self.rows[i])
    }

    fn copies_to_star_up(&self, unit: Name) -> i64 {
        match self.row_of(unit).and_then(|r| r.copies_to_star_up) {
            Some(n) if n != 0 => n,
            _ => 3,
        }
    }
}

// ---------------------------------------------------------------------------------------------------- the pool
/// The shared pool (TFTShopPoolSubsystem): per unit, the change against the table's starting count.
#[derive(Clone, Debug, Default)]
pub struct Pool {
    pub start: HashMap<Name, i64>,
    pub delta: HashMap<Name, i64>,
}

impl Pool {
    pub fn new(data: &ShopData) -> Pool {
        let start = data
            .rows
            .iter()
            .filter(|r| r.weight_class == Some(WeightClass::Pool))
            .filter_map(|r| r.data.map(|d| (d, r.start as i64)))
            .collect();
        Pool { start, delta: HashMap::new() }
    }

    pub fn add_delta(&mut self, unit: Name, delta: i64) {
        *self.delta.entry(unit).or_insert(0) += delta;
    }

    pub fn count(&self, unit: Name) -> i64 {
        self.start.get(&unit).copied().unwrap_or(0) + self.delta.get(&unit).copied().unwrap_or(0)
    }
}

/// One unit actor (or a charm for sale: `is_charm`).
#[derive(Clone, Debug)]
pub struct Unit {
    pub data: Name,
    pub level: u32,
    pub pool_unit: Option<Name>,
    pub pool_count: i64,
    pub coord: Option<(i32, i32)>,
    /// its bench spot while it is on the bench (Army::bench_add)
    pub bench_slot: Option<u32>,
    pub is_charm: bool,
    /// the items it holds (at most MAX_ITEMS), item data names as the engine's find_item takes them
    pub items: Vec<Name>,
    /// its actor's TeamSizeContribution as the engine read it (None: its data's; Rules::unit_contribution)
    pub team_size: Option<i64>,
    /// a clone (TFTArmy::AddActorClone, natives_clone.rs): its actor holds GE_Clone (/Set_Shared/Clone/GE_Clone), whose granted
    /// tags make it Champion.IsIneligibleForStarUp (no star-up), Shop.CannotBeSold, DragDrop.Draggable.BoardOnly and
    /// DragDrop.Droppable.BlockItemDrops; it holds no copies of the pool
    pub clone: bool,
    /// its actor has no TFTShopPoolComponent, so it holds no copies of the pool whatever its star level (set_pool_count). A
    /// granted unit, one of the army's set-up and a shop slot's have the component, with a count of 1; an actor made anew
    /// (RecreateActorWithData) has it only when the old one did. An actor a script spawns and adds itself (SpawnActorFromData,
    /// TFTArmy::AddActor) and a clone (CloneActor) have none.
    pub no_pool: bool,
    /// its actor holds Champion.IsIneligibleForStarUp from its data's GameplayTagsComponent (Ionic Spark's fans,
    /// DA_IonicSpark19_FanBase*): no star-up candidate wherever it stands. A clone's tag comes from GE_Clone (`clone`).
    pub no_star_up: bool,
    /// its actor's own LevelMax (TFTLevelAttributes; the engine's charms_match.rs refresh_star_up_flags copies it): a unit at it
    /// is no star-up candidate, Duplicator Deal's 2-stars among them. None: no actor yet.
    pub level_max: Option<u32>,
    /// the tags its actor holds beside its data's own (Rules::cannot_be_sold, board_only; the engine's charms_match.rs
    /// refresh_star_up_flags copies them; a clone has all three from GE_Clone): Shop.CannotBeSold (No Scout No Pivot's fielded
    /// units, Cloning's, Bard's ...)
    pub no_sell: bool,
    /// DragDrop.Draggable.BoardOnly: the player may not drag it to the bench (No Scout No Pivot)
    pub board_only: bool,
    /// DragDrop.Draggable.Disabled: the player may not move it at all (GE_DisableDragging: Expedition, Pandora's Bench)
    pub no_drag: bool,
    /// DragDrop.Droppable.BlockItemDrops: it takes no item from the player
    pub no_items: bool,
    /// the data its actor stands in now when a script pushed one over its own (Sona's form, GA_Sona19_SwapForm_C: pushed, not as
    /// its new base): an item's equip rules ask the actor for its traits, so this one's (TFTRemoveIfHasTrait). The engine's
    /// charms_match.rs refresh_star_up_flags copies it.
    pub form: Option<Name>,
    /// its place in the army's one list (an entry is made at the END when the unit joins the army; moves and swaps rewrite the
    /// entry's place, a removal keeps the others' order): the army's count of joinings when it joined (Army::joins)
    pub joined: u64,
    /// the instant it came onto the board in (Army::onto_board): the units of one number above 0 have one board time (the
    /// planning's end, the champions of one grant); 0: it came alone (Army::board_times)
    pub came_with: u32,
}

impl Unit {
    /// The data whose traits it has now (`form`).
    pub fn present_data(&self) -> Name {
        self.form.unwrap_or(self.data)
    }

    pub fn new(data: Name) -> Unit {
        Unit { data, level: 1, pool_unit: None, pool_count: 0, coord: None, bench_slot: None, is_charm: false, items: Vec::new(), team_size: None, clone: false, no_pool: false, no_star_up: false, no_sell: false, board_only: false, no_drag: false, no_items: false, form: None, level_max: None, joined: 0, came_with: 0 }
    }

    /// sets how many copies of the pool the unit holds; does nothing for one without a TFTShopPoolComponent (`no_pool`)
    pub fn set_pool_count(&mut self, pool: &mut Pool, count: i64) {
        if self.no_pool {
            return;
        }
        if let Some(pu) = self.pool_unit {
            if self.pool_count != 0 {
                pool.add_delta(pu, self.pool_count);
            }
        }
        self.pool_unit = Some(self.data);
        self.pool_count = count;
        if count != 0 {
            pool.add_delta(self.data, -count);
        }
    }
}

pub type UnitId = usize;

// ---------------------------------------------------------------------------------------------- the table pick
#[derive(Clone, Copy, Debug, Default)]
pub struct ShopContext {
    pub tier: u32,
    pub player_initiated: bool,
}

/// TFTDataTableContext
pub struct PickContext<'a> {
    pub rows: &'a [Row],
    pub filters: &'a [Filter],
    pub pool: Option<&'a Pool>,
    pub army: Option<&'a Army>,
    pub shop_context: Option<ShopContext>,
    pub strategy: u8,
    pub count: i64,
    pub exclude: Vec<Name>,
    pub picked: Vec<Name>,
    /// the player's shop skip counts (Shop::skipped) and the unlock config's weight settings: the unlock weight modifiers
    /// (row_weight)
    pub skipped: Option<&'a HashMap<Name, i64>>,
    pub unlock_weights: Option<&'a UnlockWeights>,
    /// the datas standing in the shop's slots now (Filter::Ensemble)
    pub in_shop: Vec<Name>,
}

impl<'a> PickContext<'a> {
    pub fn new(rows: &'a [Row], filters: &'a [Filter]) -> Self {
        PickContext {
            rows,
            filters,
            pool: None,
            army: None,
            shop_context: None,
            strategy: NORMAL,
            count: 1,
            exclude: Vec::new(),
            picked: Vec::new(),
            skipped: None,
            unlock_weights: None,
            in_shop: Vec::new(),
        }
    }
}

/// A weight modifier on the weight so far. Both act only with the pick's army and only on a champion the unlock system makes
/// unlockable (IsActorDataUnlockable).
/// - TFTUnlockSkipUnlockWeightModifier: when the army holds no champion of the data, the weight times max(Floor, Base - Decay *
///   (max(skips, 1) - 1)), skips the shop's count for the data (each refresh adds one per slot that held it).
/// - TFTUnlockNoncontestedOddsWeightModifier: when the data's tier is MinTier or more and the players who unlocked it have an
///   entry, the weight times max(MinReduction, 1 - ReductionPerUnit * max(MaxUnitsLeft - left in the pool, 0)); left = the pool's
///   count (starting count + its change), the pick's own draws not in it.
fn modified(ctx: &PickContext, row: &Row, d: Name, weight: f64) -> f64 {
    let (Some(army), Some(u)) = (ctx.army, ctx.unlock_weights) else { return weight };
    let skips = ctx.skipped.and_then(|s| s.get(&d).copied()).unwrap_or(0);
    let delta = ctx.pool.map_or(0, |p| p.delta.get(&d).copied().unwrap_or(0));
    unlock_modified(&row.modifiers, u, row.tier, row.start, army.unlockable.contains(&d), army.owned(d), skips, army.unlock_players.get(&d).copied().unwrap_or(0), delta, weight)
}

/// The unlock weight modifiers (`modified`) on their inputs: the match's shop and the engine's script table picks
/// (tft-engine tables.rs) share it.
#[allow(clippy::too_many_arguments)]
pub fn unlock_modified(mods: &[WeightModifier], u: &UnlockWeights, tier: Option<i64>, start: f64, unlockable: bool, owned: usize, skips: i64, players: i64, pool_delta: i64, mut weight: f64) -> f64 {
    if !unlockable {
        return weight;
    }
    for m in mods {
        match m {
            WeightModifier::UnlockSkip => {
                if owned < 1 {
                    let f = u.floor.max(u.base - u.decay * (skips.max(1) - 1) as f32);
                    weight *= f as f64;
                }
            }
            WeightModifier::UnlockNoncontested => {
                if tier.unwrap_or(0) >= u.min_tier {
                    if let Some(&(max_left, per, min)) = u.reduction.get(&players) {
                        let left = start as i64 + pool_delta;
                        let f = min.max(1.0 - per * (max_left - left).max(0) as f32);
                        weight *= f as f64;
                    }
                }
            }
        }
    }
    weight
}

/// Whether one row passes the pick's filters.
pub fn row_passes(ctx: &PickContext, row: &Row) -> bool {
    let Some(d) = row.data else { return false };
    if ctx.exclude.contains(&d) {
        return false;
    }
    ctx.filters.iter().all(|f| f.passes(ctx, row))
        && row.filters.iter().all(|f| f.passes(ctx, row))
        && row.table_filters.iter().all(|f| f.passes(ctx, row))
}

/// A row's weight, with the shop table's two weight classes.
pub fn row_weight(ctx: &PickContext, row: &Row) -> f64 {
    match row.weight_class {
        None => 1.0,
        Some(WeightClass::Pool) => {
            if row.disabled {
                return 0.0;
            }
            let mut count = row.start as i64;
            if let Some(pool) = ctx.pool {
                let d = row.data.unwrap();
                count += pool.delta.get(&d).copied().unwrap_or(0);
                count -= ctx.picked.iter().filter(|&&p| p == d).count() as i64;
                if ctx.strategy != REPEAT {
                    return if count > 0 { modified(ctx, row, d, count as f64) } else { 0.0 };
                }
                let n = ctx.count;
                if count < n {
                    return 0.0;
                }
                let (mut product, mut k) = (count, count);
                for _ in 0..(n - 1).max(0) {
                    k -= 1;
                    product *= k;
                }
                return modified(ctx, row, d, product as f64);
            }
            count as f64
        }
        Some(_) => row.start, // TFTDefaultWeightCalculation: its Weight
    }
}

pub fn candidates(ctx: &PickContext) -> Vec<usize> {
    (0..ctx.rows.len()).filter(|&i| row_passes(ctx, &ctx.rows[i])).collect()
}

/// The pick. Normal and Unique draw `count` times, All takes every row that passes, Repeat draws once and gives the row `count`
/// times its own number.
pub fn pick(ctx: &mut PickContext, rand: &mut dyn Rand) -> Vec<Name> {
    let rounds = if ctx.strategy == ALL || ctx.strategy == REPEAT { 1 } else { ctx.count };
    for _ in 0..rounds.max(0) {
        let cand = candidates(ctx);
        let chosen: Vec<usize> = if ctx.strategy == ALL {
            cand
        } else {
            let mut cumulative = Vec::with_capacity(cand.len());
            let mut total = 0.0f64;
            for &i in &cand {
                total += row_weight(ctx, &ctx.rows[i]);
                cumulative.push(total);
            }
            let mut chosen = Vec::new();
            if !cand.is_empty() && total > 0.0 {
                tft_rng::tape::say("table pick", String::new);
                let x = total * rand.frand() as f64 + 0.0;
                let last = cand.len() - 1;
                for (k, &c) in cumulative.iter().enumerate() {
                    if k == last || x <= c {
                        chosen.push(cand[k]);
                        break;
                    }
                }
            }
            chosen
        };
        for i in chosen {
            let row = &ctx.rows[i];
            let n = row.pick_count * if ctx.strategy == REPEAT { ctx.count } else { 1 };
            let d = row.data.unwrap();
            for _ in 0..n.max(0) {
                ctx.picked.push(d);
            }
            if ctx.strategy == UNIQUE {
                ctx.exclude.push(d);
            }
        }
    }
    ctx.picked.clone()
}

/// For every row that passes, its unit and weight / total.
pub fn pick_probabilities(ctx: &PickContext) -> Vec<(Name, f64)> {
    let cand = candidates(ctx);
    let weights: Vec<f64> = cand.iter().map(|&i| row_weight(ctx, &ctx.rows[i])).collect();
    let mut total = 0.0;
    for w in &weights {
        total += w;
    }
    cand.iter()
        .zip(weights)
        .map(|(&i, w)| (ctx.rows[i].data.unwrap(), if total > 0.0 { w / total } else { 0.0 }))
        .collect()
}

// -------------------------------------------------------------------------------------------- luck protection
#[derive(Clone, Debug)]
struct Pending {
    slot: usize,
    unit: Option<Name>,
    chances: Vec<(Name, f64)>,
    forced: bool,
}

/// TFTShopWeightedLuckProtection, one per player.
#[derive(Clone, Debug, Default)]
pub struct LuckProtection {
    pub ev: Vec<(Name, f64)>,
    pub forced_this_roll: Vec<Name>,
    pending: Vec<Pending>,
}

impl LuckProtection {
    /// The console value when it is set; the unit's own (ThresholdConstantOverrides) at 0 or above; its cost tier's
    /// (TierThresholdConstants; the tier is its shop data's ShopTier, 0 none) at 0 or above; the constant.
    pub fn threshold(data: &ShopData, unit: Name) -> f64 {
        if data.luck_threshold_setting >= 0.0 {
            return data.luck_threshold_setting as f32 as f64;
        }
        if let Some(&v) = data.luck_threshold_overrides.get(&unit) {
            if v >= 0.0 {
                return v as f32 as f64;
            }
        }
        let tier = data.row_of(unit).and_then(|r| r.tier).unwrap_or(0);
        if let Some(&v) = data.luck_tier_thresholds.get(&tier).filter(|&&v| tier != 0 && v >= 0.0) {
            return v as f32 as f64;
        }
        data.luck_threshold as f32 as f64
    }

    /// The score of a unit that stands in a slot when the slot is settled. With the switch off, or for a unit with a threshold of
    /// its own (an override at 0 or above), 0; else the score less a fixed amount (the console value when it is set, else the
    /// config's, at least 0; a float), not below 0.
    pub fn after_shown(data: &ShopData, unit: Name, score: f64) -> f64 {
        if !data.luck_flat_reduction || data.luck_threshold_overrides.get(&unit).is_some_and(|&v| v >= 0.0) {
            return 0.0;
        }
        let set = data.luck_appearance_setting as f32;
        let r = if set >= 0.0 { set } else { (data.luck_appearance_reduction as f32).max(0.0) };
        (score - r as f64).max(0.0)
    }
}

// ---------------------------------------------------------------------------------------------------- the army
/// A player's army as far as the shop deals with it. Owns the arena of this player's unit actors: `units[id]`; the bench, board
/// and off-grid lists hold ids.
#[derive(Clone, Debug)]
pub struct Army {
    pub units: Vec<Unit>,
    /// the item data's rules (Recipes::may_hold) for the items a star-up moves; None: three items a unit
    pub item_rules: Option<std::sync::Arc<Recipes>>,
    /// in the order of their spots
    pub bench: Vec<UnitId>,
    /// in the order they last came onto the board (the latest is the first over the team size); the army's own order is listed /
    /// board_listed
    pub board: Vec<UnitId>,
    pub off_grid: Vec<UnitId>,
    /// the instant units come onto the board in now (Unit::came_with): the world's time in the game. Another number whenever that
    /// time has gone on: every act of the player is an instant of its own (next_instant), what one frame of the match's scripts
    /// puts there comes in one (instant_of)
    pub instant: u32,
    /// the world's time that instant stands for; None: an act of its own
    instant_at: Option<f64>,
    /// units that joined so far (Unit::joined)
    pub joinings: u64,
    /// a unit or an anvil left the army from the bench and the units over the team size have not yet been offered its
    /// place (Match::overflow_to_bench)
    pub bench_left: bool,
    pub bench_capacity: usize,
    pub level_max: u32,
    pub merge_delay: f64,
    /// the round is in its planning phase (5): a board unit is a star-up candidate (can_merge; Match::army_phase)
    pub planning: bool,
    /// the round is not in phase 3 or 4: a bench or off-grid unit is a star-up candidate (can_merge; Match::army_phase)
    pub bench_merge: bool,
    pub leaving: Vec<(f64, UnitId)>,
    pub now: f64,
    copies: HashMap<Name, i64>,
    /// the player's items not on a unit (the item bench)
    pub item_bench: Vec<Name>,
    /// the bench items a grant gave (the grant subsystem's GrantContent: loot, payloads), until the army world has
    /// made their actors and told them (the engine's army_items.rs take_bench: OnContentGranted)
    pub items_granted: Vec<Name>,
    /// the anvils the player holds (TFTArmoryKey actors: DA_AnvilComponent ...), in the order given; each takes a bench spot (its
    /// TFTArmyActorDataComponent.RestrictedArmyLocations is 1 = Board: bench or off the grid) and is opened by selling it (the
    /// engine's armory.rs). Kept apart from `units`: an anvil is no champion (no star-up, no pool, no fight, no traits). An
    /// encounter's anvils come from encounters.rs, the loot's and the armories' from the engine.
    pub armory_keys: Vec<Name>,
    /// each anvil's bench spot, in armory_keys' order: an anvil is an actor of the army like a unit (AddActor with no slot
    /// named): the lowest spot no unit and no other anvil holds, kept until it is opened. None: one put off the grid. (add_anvil,
    /// remove_anvil)
    pub anvil_slots: Vec<Option<u32>>,
    /// and the army's count of joinings when it joined (as Unit::joined: its entry's place in the army's one list)
    pub anvil_joined: Vec<u64>,
    /// the units a grant put into the army (a purchase, an encounter's, the carousel's, a loot's champion: put_in), until the
    /// engine's world has made their actors and told the scripts (tft-engine charms_match.rs tell_granted)
    pub granted: Vec<UnitId>,
    /// the star-ups made and not yet told to the army's engine world (tft-engine charms_match.rs units_changed takes them): (the
    /// unit that stayed, the units used up, its new star level), in the order they were made
    pub star_ups_done: Vec<(UnitId, Vec<UnitId>, u32)>,
    /// how many items the star-ups used up so far: a component of a used unit met one on the unit that stays (merge_items), two
    /// items into one; one more when neither the unit that stays nor the used one may hold what they made. A count for the
    /// checks: the army holds that many items less with no Equip.
    pub merge_combines: u64,
    /// items the match itself gave (an encounter: the 5-cost's item, the emblems). A count for the checks.
    pub items_by_match: u64,
    /// the army's reforge history (the item subsystem's, one per army: tft-engine consumables::ReforgeHistory): per
    /// ReforgeRules entry, the item datas last given or taken
    pub reforge_history: Vec<Vec<Name>>,
    /// the unlockable champions this player has unlocked (the engine's unlock system, tft-engine unlocks.rs)
    pub unlocked: std::collections::BTreeSet<Name>,
    /// the unlock system runs for this army: TFTUnlockDataTableFilter holds back the champions not unlocked
    pub unlocks_on: bool,
    /// the rows with a filter of the army's own that would let it have them now (Filter::Ensemble; the engine's
    /// unlocks.rs ensemble_rows)
    pub open_rows: std::collections::BTreeSet<Name>,
    /// `open_rows` as they were when the shop's last roll filled its slots: the chances of that roll were taken with them, and
    /// what it showed may have closed them since (Malzahar's instruments)
    pub rolled_rows: std::collections::BTreeSet<Name>,
    /// the shop table's charm rows (Row::charm)
    pub charm_rows: std::collections::BTreeSet<Name>,
    /// the champions the unlock system makes unlockable (IsActorDataUnlockable; the engine's unlocks.rs sync_army): the unlock
    /// weight modifiers act on these only
    pub unlockable: std::collections::BTreeSet<Name>,
    /// how many players of the match unlocked each champion (the engine's unlocks.rs sync_army):
    /// TFTUnlockNoncontestedOddsWeightModifier reads it
    pub unlock_players: HashMap<Name, i64>,
}

/// What stands on a bench spot (Army::bench_spot).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchSpot {
    Free,
    Unit(UnitId),
    Anvil,
}

impl Army {
    pub fn new(data: &ShopData) -> Army {
        Army {
            units: Vec::new(),
            item_rules: None,
            bench: Vec::new(),
            board: Vec::new(),
            off_grid: Vec::new(),
            instant: 0,
            instant_at: None,
            joinings: 0,
            bench_left: false,
            bench_capacity: data.bench_capacity,
            level_max: data.star_max,
            merge_delay: data.merge_delay,
            planning: true,
            bench_merge: true,
            leaving: Vec::new(),
            now: 0.0,
            copies: data.rows.iter().filter_map(|r| r.data.map(|d| (d, data.copies_to_star_up(d)))).collect(),
            item_bench: Vec::new(),
            items_granted: Vec::new(),
            armory_keys: Vec::new(),
            anvil_slots: Vec::new(),
            anvil_joined: Vec::new(),
            granted: Vec::new(),
            star_ups_done: Vec::new(),
            merge_combines: 0,

            items_by_match: 0,
            reforge_history: Vec::new(),
            unlocked: std::collections::BTreeSet::new(),
            unlocks_on: false,
            open_rows: std::collections::BTreeSet::new(),
            rolled_rows: std::collections::BTreeSet::new(),
            charm_rows: data.rows.iter().filter(|r| r.charm).filter_map(|r| r.data).collect(),
            unlockable: std::collections::BTreeSet::new(),
            unlock_players: HashMap::new(),
        }
    }

    /// The army's champions of this data (every actor of the army's list whose data it is).
    pub fn owned(&self, d: Name) -> usize {
        self.board.iter().chain(self.bench.iter()).chain(self.off_grid.iter()).filter(|&&id| self.units[id].data == d).count()
    }

    /// Bench spots left for units: the bench's capacity less the anvils that stand there.
    pub fn bench_room(&self) -> usize {
        self.bench_capacity.saturating_sub(self.anvil_slots.iter().flatten().count())
    }

    /// The lowest bench spot no entry holds, a unit's or an anvil's.
    fn free_bench_slot(&self) -> u32 {
        (0u32..).find(|s| !self.bench_slot_held(*s)).unwrap()
    }

    fn bench_slot_held(&self, s: u32) -> bool {
        self.anvil_slots.contains(&Some(s)) || self.bench.iter().any(|&u| self.units[u].bench_slot == Some(s))
    }

    /// An anvil granted: onto the bench's lowest free spot, or off the grid.
    pub fn add_anvil(&mut self, key: Name, on_bench: bool) {
        let slot = on_bench.then(|| self.free_bench_slot());
        self.armory_keys.push(key);
        self.anvil_slots.push(slot);
        self.joinings += 1;
        self.anvil_joined.push(self.joinings);
    }

    /// An anvil a script puts on the bench (AddActor, Bench): on the spot it asks for when that is free, else on the lowest free
    /// one; the spot, or None on a full bench.
    pub fn add_anvil_at(&mut self, key: Name, spot: Option<u32>) -> Option<u32> {
        if self.bench.len() >= self.bench_room() {
            return None;
        }
        let free = spot.filter(|&s| (s as usize) < self.bench_capacity && !self.bench_slot_held(s));
        self.add_anvil(key, true);
        let last = self.anvil_slots.last_mut().unwrap();
        *last = free.or(*last);
        *last
    }

    /// The anvils, each with its bench spot and how many of the army's units joined before it.
    pub fn anvils(&self) -> Vec<(Name, Option<u32>, usize)> {
        let units = self.listed();
        (0..self.armory_keys.len()).map(|k| (self.armory_keys[k], self.anvil_slots[k], units.iter().filter(|&&u| self.units[u].joined < self.anvil_joined[k]).count())).collect()
    }

    /// The k-th anvil leaves (opened): its spot is free again.
    pub fn remove_anvil(&mut self, k: usize) -> Name {
        self.anvil_slots.remove(k);
        self.anvil_joined.remove(k);
        self.armory_keys.remove(k)
    }

    /// The anvils are these (a given state): one held before keeps its spot.
    pub fn set_anvils(&mut self, keys: &[Name]) {
        let (names, slots, joined) = (std::mem::take(&mut self.armory_keys), std::mem::take(&mut self.anvil_slots), std::mem::take(&mut self.anvil_joined));
        let mut old: Vec<(Name, Option<u32>, u64)> = names.into_iter().zip(slots).zip(joined).map(|((n, s), j)| (n, s, j)).collect();
        for &k in keys {
            match old.iter().position(|o| o.0 == k && o.1.is_some_and(|s| !self.bench_slot_held(s))) {
                Some(i) => {
                    let (_, slot, joined) = old.remove(i);
                    self.armory_keys.push(k);
                    self.anvil_slots.push(slot);
                    self.anvil_joined.push(joined);
                }
                None => self.add_anvil(k, true),
            }
        }
    }

    /// A new actor in this army's arena (not yet placed anywhere). Every unit but a shop slot's is made as it joins; a
    /// bought one joins when the army takes it (take).
    pub fn spawn(&mut self, unit: Unit) -> UnitId {
        self.units.push(unit);
        let id = self.units.len() - 1;
        self.joins(id);
        id
    }

    /// The unit joins the army now: its entry stands at the list's end.
    pub fn joins(&mut self, id: UnitId) {
        self.joinings += 1;
        self.units[id].joined = self.joinings;
    }

    /// What its items add to the army's MaxTeamSizeBonus (Recipes::team_size): those every unit of the army holds, on the bench
    /// too, and those on the item bench. A diagnostic only: the army's engine world holds the items, and their effects
    /// (tft-engine items.rs equip) are in the MaxTeamSizeBonus the match takes back, which the frame's team size reads (frame.rs
    /// team_size).
    pub fn items_team_size(&self) -> f64 {
        let Some(r) = &self.item_rules else { return 0.0 };
        if r.team_size.is_empty() {
            return 0.0;
        }
        let mut v: f64 = self.item_bench.iter().filter_map(|it| r.team_size.get(it)).sum();
        for u in self.listed() {
            for it in &self.units[u].items {
                if let Some(b) = r.team_size.get(it) {
                    v += b;
                }
            }
        }
        v
    }

    /// The army's units in its list's order: the order they joined it, wherever they stand.
    pub fn listed(&self) -> Vec<UnitId> {
        let mut v = Vec::with_capacity(self.board.len() + self.bench.len() + self.off_grid.len());
        v.extend_from_slice(&self.board);
        v.extend_from_slice(&self.bench);
        v.extend_from_slice(&self.off_grid);
        v.sort_by_key(|&u| self.units[u].joined);
        v
    }

    /// The board's units in the army list's order (GetBoardActors; the order they join a fight in).
    pub fn board_listed(&self) -> Vec<UnitId> {
        let mut v = self.board.clone();
        v.sort_by_key(|&u| self.units[u].joined);
        v
    }

    /// Time has gone on: what comes onto the board from here on came later than what stands there.
    pub fn next_instant(&mut self) {
        self.instant += 1;
        self.instant_at = None;
    }

    /// The instant of this time of the match's world: the one before when no time has passed since.
    pub fn instant_of(&mut self, time: f64) {
        if self.instant_at != Some(time) {
            self.instant += 1;
            self.instant_at = Some(time);
        }
    }

    /// A unit comes onto the board now (its board time is the world's time).
    pub fn onto_board(&mut self, id: UnitId) {
        self.units[id].came_with = self.instant;
        self.board.push(id);
    }

    /// The board's units by the time they came onto it: `board` is in that order, and units that came in one instant
    /// (Unit::came_with) have the place of the first of them.
    pub fn board_times(&self) -> std::collections::HashMap<UnitId, usize> {
        let mut out = std::collections::HashMap::new();
        let mut first: Option<(u32, usize)> = None;
        for (i, &u) in self.board.iter().enumerate() {
            let with = self.units[u].came_with;
            let at = match first {
                Some((w, f)) if with != 0 && w == with => f,
                _ => i,
            };
            first = Some((with, at));
            out.insert(u, at);
        }
        out
    }

    /// Two units of the army trade places (TFTArmy::SwapActors): hex or bench spot. Their entries keep their place in the list;
    /// the one that comes onto the board from elsewhere gets the board time of now.
    pub fn swap_places(&mut self, a: UnitId, b: UnitId) {
        if a == b || !self.holds(a) || !self.holds(b) {
            return;
        }
        let (on_a, on_b) = (self.board.contains(&a), self.board.contains(&b));
        for list in [&mut self.board, &mut self.bench, &mut self.off_grid] {
            for u in list.iter_mut() {
                *u = if *u == a { b } else if *u == b { a } else { *u };
            }
        }
        let (ca, cb) = (self.units[a].coord, self.units[b].coord);
        self.units[a].coord = cb;
        self.units[b].coord = ca;
        let (sa, sb) = (self.units[a].bench_slot, self.units[b].bench_slot);
        self.units[a].bench_slot = sb;
        self.units[b].bench_slot = sa;
        if on_a != on_b {
            let up = if on_a { b } else { a };
            self.board.retain(|&u| u != up);
            self.next_instant();
            self.onto_board(up);
        } else if on_a {
            // both on the board: each keeps its own board time
            let (i, j) = (self.board.iter().position(|&u| u == a).unwrap(), self.board.iter().position(|&u| u == b).unwrap());
            self.board.swap(i, j);
        }
        for (u, was_on) in [(a, on_a), (b, on_b)] {
            if was_on && self.bench.contains(&u) {
                self.left_board_for_bench(u);
            }
        }
    }

    pub fn holds(&self, id: UnitId) -> bool {
        self.board.contains(&id) || self.bench.contains(&id) || self.off_grid.contains(&id)
    }

    pub fn levels_of(&self, unit: Name) -> Vec<u32> {
        self.listed().into_iter().filter(|&i| self.units[i].data == unit).map(|i| self.units[i].level).collect()
    }

    /// Time passes: units used up in a star-up at least the delay ago are destroyed, their copies return.
    pub fn advance(&mut self, now: f64, pool: &mut Pool) {
        self.now = self.now.max(now);
        let due: Vec<UnitId> = self.leaving.iter().filter(|(w, _)| *w <= self.now).map(|&(_, u)| u).collect();
        let now = self.now;
        self.leaving.retain(|(w, _)| *w > now);
        for u in due {
            self.units[u].set_pool_count(pool, 0);
        }
    }

    /// How many copies of a data make its next star (its NumCopiesToStarUp), for a data with no row in the shop table (a
    /// training dummy: 99).
    pub fn set_copies_needed(&mut self, unit: Name, copies: i64) {
        self.copies.entry(unit).or_insert(copies);
    }

    /// Does one more of this item fit on the item bench? The army's holder has 50 places (ITEM_BENCH) and every item takes one of
    /// them (Item.Holder.AllItemsUseOneCapacity); items that stack share one, and one that joins an open stack fits whatever room
    /// is left.
    pub fn item_bench_room(&self, item: Name) -> bool {
        let stack = |i: Name| self.item_rules.as_ref().and_then(|r| r.stack.get(&i).copied()).unwrap_or(1);
        let held = |i: Name| self.item_bench.iter().filter(|&&x| x == i).count();
        if stack(item) > 1 && held(item) % stack(item) != 0 {
            return true;
        }
        if self.item_bench.len() < ITEM_BENCH {
            return true;
        }
        let mut kinds: Vec<Name> = self.item_bench.clone();
        kinds.sort_unstable();
        kinds.dedup();
        kinds.into_iter().map(|i| held(i).div_ceil(stack(i))).sum::<usize>() < ITEM_BENCH
    }

    pub fn bench_full(&self) -> bool {
        self.bench_room() <= self.bench.len()
    }

    /// A unit onto the bench takes the lowest free spot, or the spot asked for when it is free; the bench's list is kept in spot
    /// order. An anvil holds its spot.
    pub fn bench_add(&mut self, id: UnitId, slot: Option<u32>) {
        let s = match slot {
            Some(s) if !self.bench_slot_held(s) => s,
            _ => self.free_bench_slot(),
        };
        self.units[id].bench_slot = Some(s);
        let k = self.bench.iter().position(|&u| self.units[u].bench_slot.map_or(false, |b| b > s)).unwrap_or(self.bench.len());
        self.bench.insert(k, id);
    }

    pub fn copies_needed(&self, unit: Name) -> i64 {
        self.copies.get(&unit).copied().unwrap_or(3)
    }

    /// Is the unit a star-up candidate: a champion without the tag Champion.IsIneligibleForStarUp, its Level below LevelMax, and
    /// in the right place: the board in the planning, the bench and off the grid out of two phases, anywhere else never. The tag
    /// is a clone's (`clone`) or its data's (`no_star_up`: Ionic Spark's fans).
    fn can_merge(&self, id: UnitId) -> bool {
        let u = &self.units[id];
        // (its actor's LevelMax above 0 and not above its Level: none; at 0 or less it does not hold it back)
        if u.clone || u.no_star_up || u.level >= self.level_max || u.level_max.is_some_and(|most| most > 0 && u.level >= most) {
            return false;
        }
        if self.board.contains(&id) {
            self.planning
        } else {
            self.bench_merge
        }
    }

    /// With a full bench, do `copies` more of the unit at `level` fit once every star-up is resolved.
    pub fn fits_after_star_ups(&self, unit: Name, level: u32, copies: i64) -> bool {
        let n = self.copies_needed(unit);
        if !(1..=4).contains(&level) || n <= 0 {
            return false;
        }
        let mut placed = [0i64; 6];
        let mut loose = [0i64; 6];
        for id in self.listed() {
            let u = &self.units[id];
            if u.data == unit && self.can_merge(id) && (1..=4).contains(&u.level) {
                if self.off_grid.contains(&id) {
                    loose[u.level as usize] += 1;
                } else {
                    placed[u.level as usize] += 1;
                }
            }
        }
        let settle = |placed: &mut [i64; 6], loose: &mut [i64; 6]| {
            for lvl in (level as usize)..4 {
                let m = (placed[lvl] + loose[lvl]) / n;
                if m > 0 {
                    let keep_placed = m.min(placed[lvl]);
                    let keep_loose = m - keep_placed;
                    let used = m * (n - 1);
                    let used_loose = used.min(loose[lvl] - keep_loose);
                    placed[lvl] -= keep_placed + (used - used_loose);
                    loose[lvl] -= keep_loose + used_loose;
                    placed[lvl + 1] += keep_placed;
                    loose[lvl + 1] += keep_loose;
                }
            }
        };
        settle(&mut placed, &mut loose);
        let before: i64 = placed[1..5].iter().sum();
        placed[level as usize] += copies;
        settle(&mut placed, &mut loose);
        placed[1..5].iter().sum::<i64>() <= before
    }

    /// Can the army take that many copies on the bench: it has room, or they fit once their star-ups are done.
    pub fn can_take(&self, unit: Name, copies: i64, level: u32) -> bool {
        if self.bench.len() < self.bench_room() {
            return true;
        }
        self.fits_after_star_ups(unit, level, copies)
    }

    /// The grant: bench, or off the grid when full. What it completes is merged later (settle): a unit put into an army only
    /// queues the army for the next tick, so the unit's own events, the grant's and the purchase's find it in the army first.
    pub fn put_in(&mut self, id: UnitId) {
        self.joins(id);
        if self.bench.len() < self.bench_room() {
            self.bench_add(id, None);
        } else {
            self.off_grid.push(id);
        }
        self.granted.push(id);
    }

    /// Star-ups again while anything merged.
    pub fn settle(&mut self, pool: &mut Pool) {
        while self.star_ups(pool) {}
    }

    /// put_in and settle, for a caller with no events between them.
    pub fn take(&mut self, id: UnitId, pool: &mut Pool) -> bool {
        self.put_in(id);
        self.settle(pool);
        true
    }

    /// The round enters a phase, as the star-up candidate test sees it (can_merge).
    pub fn enter_phase(&mut self, phase: u32) {
        self.planning = phase == 5;
        self.bench_merge = phase != 3 && phase != 4;
    }

    /// Would star_ups merge anything now?
    pub fn star_up_due(&self) -> bool {
        let mut groups: HashMap<(Name, u32), i64> = HashMap::new();
        self.board.iter().chain(&self.bench).chain(&self.off_grid).any(|&id| {
            let u = &self.units[id];
            if !self.can_merge(id) {
                return false;
            }
            let k = groups.entry((u.data, u.level)).or_insert(0);
            *k += 1;
            *k >= self.copies_needed(u.data)
        })
    }

    /// One pass of the star-ups: the candidates by {data, level} in the army list's order; per merge, on the group's own list:
    /// sorted ascending by place (board 2, bench 1, others 0) the LAST stays, the rest sorted (off the grid 3, board 2, bench 1)
    /// the last copies - 1 are used, in that order; both by an unstable sort (uesort). So with A (bench), B (board), C (bench): B
    /// stays, C then A are used. All used units are in the army until every merge of the pass is done; then each in turn leaves
    /// it, its items still on it to the item bench. True when anything merged.
    pub fn star_ups(&mut self, pool: &mut Pool) -> bool {
        let mut groups: Vec<((Name, u32), Vec<UnitId>)> = Vec::new();
        for id in self.listed() {
            if self.can_merge(id) {
                let key = (self.units[id].data, self.units[id].level);
                match groups.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, m)) => m.push(id),
                    None => groups.push((key, vec![id])),
                }
            }
        }
        let mut gone: Vec<UnitId> = Vec::new();
        let mut stayed: Vec<UnitId> = Vec::new();
        for ((unit, level), mut members) in groups {
            let n = self.copies_needed(unit);
            let times = members.len() as i64 / n;
            for t in 0..times {
                let stay_key = |u: UnitId| if self.board.contains(&u) { 2 } else { self.bench.contains(&u) as i32 };
                ue_sort(&mut members, |&a, &b| stay_key(a) < stay_key(b));
                let stays = members.pop().unwrap();
                let use_key = |u: UnitId| if self.off_grid.contains(&u) { 3 } else { stay_key(u) };
                ue_sort(&mut members, |&a, &b| use_key(a) < use_key(b));
                let used: Vec<UnitId> = (1..n).filter_map(|_| members.pop()).collect();
                // an unplaced survivor merges only if the MERGES STILL TO DO of the group (this one included: times, times - 1
                // ... 1) fit at the next level. A merge refused there leaves its units out of the group's list all the same, so
                // the next merge takes the next ones.
                if self.off_grid.contains(&stays) && !self.fits_after_star_ups(unit, level + 1, times - t) {
                    continue;
                }
                self.merge_items(stays, &used);
                self.units[stays].level = level + 1;
                let lvl = self.units[stays].level.min(self.level_max);
                let count = n.pow(lvl - 1);
                self.units[stays].set_pool_count(pool, count);
                self.star_ups_done.push((stays, used.clone(), self.units[stays].level));
                gone.extend(used);
                stayed.push(stays);
            }
        }
        for u in gone {
            self.items_off(u);
            self.drop_unit(u);
            self.leaving.push((self.now + self.merge_delay, u));
        }
        for &u in &stayed {
            if self.off_grid.contains(&u) && self.bench.len() < self.bench_room() {
                self.off_grid.retain(|&x| x != u);
                self.bench_add(u, None);
            }
        }
        !stayed.is_empty()
    }

    fn drop_unit(&mut self, id: UnitId) {
        self.bench_left |= self.bench.contains(&id);
        for place in [&mut self.bench, &mut self.board, &mut self.off_grid] {
            if let Some(p) = place.iter().position(|&u| u == id) {
                place.remove(p);
            }
        }
    }

    /// A star-up's items: every item of the used units, unit by unit in their order, item by item; consumables, reusables and
    /// temporary items (Item.Equippable.Consumable / Reusable / Item.Temporary) are left. The rest go in two lists: the
    /// components (Item.Equippable.Item.Component) and the others.
    /// The others first: one the unit that stays may not hold by the item data's rules is left; with room left on the unit it is
    /// tried on it; with none, the unit's last component (from its last item backwards) goes to the item bench and the item is
    /// tried then; no component: this walk ends. Then the components: each tried on it (try_equip: combined with one a recipe
    /// joins it to). What is left stays on its used unit, in its place there, and goes to the item bench when that unit leaves
    /// the army (star_ups' end: items_off, the last first).
    fn merge_items(&mut self, stays: UnitId, used: &[UnitId]) {
        let rules = self.item_rules.clone();
        // the used units' items, each with its place; None: moved
        let mut held: Vec<Vec<Option<Name>>> = used.iter().map(|&u| self.units[u].items.iter().map(|&x| Some(x)).collect()).collect();
        let (mut others, mut comps) = (Vec::new(), Vec::new());
        for (j, items) in held.iter().enumerate() {
            for (k, it) in items.iter().enumerate() {
                let it = it.unwrap();
                match &rules {
                    Some(r) if r.is_consumable(it) || r.is_temporary(it) => {}
                    Some(r) if r.is_component(it) => comps.push((it, j, k)),
                    _ => others.push((it, j, k)),
                }
            }
        }
        match rules {
            // no item data: as many as the unit has room for
            None => {
                for (it, j, k) in others {
                    if self.units[stays].items.len() < MAX_ITEMS {
                        self.units[stays].items.push(it);
                        held[j][k] = None;
                    }
                }
            }
            Some(r) => {
                for (it, j, k) in others {
                    let s = &self.units[stays];
                    if !r.may_hold_rules(s.present_data(), &s.items, None, it) {
                        continue;
                    }
                    if s.items.iter().map(|&x| r.slots_of(x)).sum::<usize>() >= r.holder(s.present_data()).capacity {
                        let Some(i) = s.items.iter().rposition(|&x| r.is_component(x)) else { break };
                        let c = self.units[stays].items.remove(i);
                        self.item_bench.push(c);
                    }
                    let s = &self.units[stays];
                    if r.may_hold(s.present_data(), &s.items, None, it) {
                        self.units[stays].items.push(it);
                        held[j][k] = None;
                    }
                }
                for (it, j, k) in comps {
                    let Some(at) = self.equip_slot(&r, stays, it) else { continue };
                    held[j][k] = None;
                    if at.is_some() {
                        self.merge_combines += 1;
                    }
                    if let Some(made) = self.put_on(&r, stays, it, at) {
                        // refused by the unit: back to the component's old holder, the used unit, else it is gone
                        let left: Vec<Name> = held[j].iter().filter_map(|x| *x).collect();
                        if r.may_hold(self.units[used[j]].present_data(), &left, None, made) {
                            held[j].push(Some(made));
                        } else {
                            self.merge_combines += 1;
                        }
                    }
                }
            }
        }
        for (&u, items) in used.iter().zip(held) {
            self.units[u].items = items.into_iter().flatten().collect();
        }
    }

    /// A script took the unit's actor out of the army (TFTArmy::RemoveActor): off its place, its items to the item bench last
    /// first. Its copies stay counted (the pool count follows the actor's destruction).
    pub fn removed_by_script(&mut self, id: UnitId) {
        self.items_off(id);
        self.drop_unit(id);
    }

    /// Every item still on the unit onto the army's item bench, its last item first.
    fn items_off(&mut self, id: UnitId) {
        let back = std::mem::take(&mut self.units[id].items);
        self.item_bench.extend(back.into_iter().rev());
    }

    /// A script destroyed the unit's actor (TFTActorSubsystem::DestroyActor / DestroyActorFromHandle): off its place, its copies
    /// back to the pool as a sold unit's. Its items come back to the item bench, the last first, but a clone's copied items,
    /// which end with it (Item.Equippable.Clone.DestroyOnOwnerDestroy).
    /// A unit used up in a star-up and still waiting out the merge's delay (`leaving`) is such an actor too: it is released now,
    /// so it waits for no later release.
    pub fn destroyed_by_script(&mut self, id: UnitId, pool: &mut Pool) {
        if self.units[id].clone {
            self.units[id].items.clear();
        }
        self.items_off(id);
        self.drop_unit(id);
        self.leaving.retain(|&(_, u)| u != id);
        self.units[id].set_pool_count(pool, 0);
    }

    /// The unit on bench spot `spot`, if any.
    pub fn bench_at(&self, spot: u32) -> Option<UnitId> {
        self.bench.iter().copied().find(|&u| self.units[u].bench_slot == Some(spot))
    }

    /// Sold: out of the army; its copies return to the pool, its items to the item bench.
    pub fn remove(&mut self, id: UnitId, pool: &mut Pool) {
        // a sale takes the unit out of the army: its items to the bench last first
        self.items_off(id);
        self.drop_unit(id);
        self.units[id].set_pool_count(pool, 0);
    }
}

// ---------------------------------------------------------------------------------------------------- items
/// How many items a unit holds at most.
pub const MAX_ITEMS: usize = 3;
/// The places of the army's item bench (the player army's TFTItemHolderDataComponent DefaultTotalItemCapacity).
pub const ITEM_BENCH: usize = 50;

/// The places of an item bench, each by the first of the items that lie in it (their numbers in the bench's list): an item joins
/// the first place of its own kind that is still open (StackLimit: `stack`, 1 where it names none), else it takes a new one at
/// the end. So the army's holder counts, and so the screen shows it. What the actions name (tft-engine env.rs ITEM_SLOTS).
pub fn item_places<S: std::hash::BuildHasher>(items: &[Name], stack: &HashMap<Name, usize, S>) -> Vec<usize> {
    let mut places: Vec<(usize, usize)> = Vec::with_capacity(items.len());
    for (k, i) in items.iter().enumerate() {
        let limit = stack.get(i).copied().unwrap_or(1);
        match places.iter_mut().find(|x| limit > 1 && items[x.0] == *i && x.1 < limit) {
            Some(x) => x.1 += 1,
            None => places.push((k, 1)),
        }
    }
    places.into_iter().map(|x| x.0).collect()
}

/// What a unit's data says of it as an item holder (its TFTItemHolderDataComponent: DefaultItemHolderTags,
/// DefaultTotalItemCapacity). A champion has all three tags and three places; Ocean Song's instruments only block, the
/// training dummies have no tag at all, the Magic Egg and Baron Nashor's instruments no place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Holder {
    /// Item.Holder.Combiner: two components join on it
    pub combiner: bool,
    /// Item.Holder.Consumer: a consumable works on it and is used up
    pub consumer: bool,
    /// Item.Holder.CanBlockEquip: the items' block lists and equip conditions are asked at all
    pub can_block: bool,
    pub capacity: usize,
}

impl Holder {
    pub const CHAMPION: Holder = Holder { combiner: true, consumer: true, can_block: true, capacity: MAX_ITEMS };
}

/// The item recipes (TFTItemData.CreationRecipes): which two components make which item, and what the item data
/// says about the units an item may go on. Built by the engine from the game data (tft-engine items.rs recipes).
#[derive(Clone, Debug, Default)]
pub struct Recipes {
    /// item -> the slots it takes on a unit, where not one (TFTItemData.ItemSlotsTaken: Thief's Gloves 3)
    pub slots: HashMap<Name, usize>,
    /// item -> how many of it stand in one place of a holder, where not one (TFTItemData.StackLimit: 99 for the ten
    /// booster and tool items)
    pub stack: HashMap<Name, usize>,
    /// item -> the trait whose units it may not go on (its EquipTargetingRules' TFTRemoveIfHasTraitTargetRule: the
    /// 15 trait emblems)
    pub banned_trait: HashMap<Name, Name>,
    /// item -> the trait its holder counts for (its ItemEffects' effect with a TFTTraitEffectComponent: the emblems)
    pub grants_trait: HashMap<Name, Name>,
    /// unit data -> the traits it counts for (its TraitComponent's ContributionEntries)
    pub unit_traits: HashMap<Name, Vec<Name>>,
    /// item -> the items a unit holding one of them may not take it with (TFTItemData.BlockedItems: an artifact
    /// names itself)
    pub blocked: HashMap<Name, Vec<Name>>,
    pub components: Vec<Name>,
    pub made: HashMap<(Name, Name), Name>,
    /// the consumables (ItemTags Item.Equippable.Consumable): held on the item bench and used up on a unit, never
    /// put on one as an item (the engine's consumables.rs uses them)
    pub consumables: Vec<Name>,
    /// the temporary items (ItemTags Item.Equippable.Item.Temporary: scrap, charm and Darkflight items): a star-up
    /// leaves them behind (Army::merge_items)
    pub temporary: Vec<Name>,
    /// the items that leave their unit when it goes from the board to the bench (ItemTags Item.Equippable.RemovedOnBench:
    /// the five Prismatic Quest items; Army::left_board_for_bench)
    pub removed_on_bench: Vec<Name>,
    /// item -> the trait a unit must have to take it (TFTRemoveIfNotHasTraitTargetRule: the two Heavenscale items)
    pub needs_trait: HashMap<Name, Name>,
    /// item -> the only units it goes on (TFTRemoveNonmatchingActorDataTargetRule: Bard's horn)
    pub only_data: HashMap<Name, Vec<Name>>,
    /// item -> what its ItemEffects add to the holder's army's MaxTeamSizeBonus (an infinite effect put on the army
    /// through TFTAddOwnArmyTargetRule whose modifier adds to it: the three tactician's items, CT_Tacticians*
    /// BonusTeamSize 1); Army::items_team_size (a diagnostic: the engine's effect is what counts, frame.rs team_size)
    pub team_size: HashMap<Name, f64>,
    /// unit data -> what it is as an item holder, where not as a champion
    pub holders: HashMap<Name, Holder>,
}

impl Recipes {
    /// What a unit of this data is as an item holder.
    pub fn holder(&self, data: Name) -> Holder {
        self.holders.get(&data).copied().unwrap_or(Holder::CHAMPION)
    }

    /// The slots an item takes on a unit.
    pub fn slots_of(&self, item: Name) -> usize {
        self.slots.get(&item).copied().unwrap_or(1)
    }

    /// May a unit of this data, holding these items, take `item` (in place of its `replacing`-th item, the component a recipe
    /// combines it with)? The item data's own rules: the slots it takes (a unit has MAX_ITEMS), an emblem not on a unit that
    /// counts for its trait already (by its data or by an emblem it holds), an item not beside one of its BlockedItems. What an
    /// equip condition adds beside these (the carousel's units on emblems, Bard's phases 4 to 7) takes nothing off in the
    /// planning.
    pub fn may_hold(&self, data: Name, items: &[Name], replacing: Option<usize>, item: Name) -> bool {
        let kept = || items.iter().enumerate().filter(move |(i, _)| Some(*i) != replacing).map(|(_, &x)| x);
        if kept().map(|x| self.slots_of(x)).sum::<usize>() + self.slots_of(item) > self.holder(data).capacity {
            return false;
        }
        self.may_hold_rules(data, items, replacing, item)
    }

    /// may_hold's rules of the item data, the slots apart (the star-up's merge tests them first, and the free slots after)
    pub fn may_hold_rules(&self, data: Name, items: &[Name], replacing: Option<usize>, item: Name) -> bool {
        if !self.holder(data).can_block {
            return true;
        }
        let kept = || items.iter().enumerate().filter(move |(i, _)| Some(*i) != replacing).map(|(_, &x)| x);
        if let Some(t) = self.banned_trait.get(&item) {
            let by_data = self.unit_traits.get(&data).map_or(false, |ts| ts.contains(t));
            if by_data || kept().any(|x| self.grants_trait.get(&x) == Some(t)) {
                return false;
            }
        }
        if let Some(t) = self.needs_trait.get(&item) {
            let by_data = self.unit_traits.get(&data).map_or(false, |ts| ts.contains(t));
            if !by_data && !kept().any(|x| self.grants_trait.get(&x) == Some(t)) {
                return false;
            }
        }
        if self.only_data.get(&item).is_some_and(|l| !l.contains(&data)) {
            return false;
        }
        if let Some(b) = self.blocked.get(&item) {
            if kept().any(|x| b.contains(&x)) {
                return false;
            }
        }
        true
    }

    pub fn is_component(&self, item: Name) -> bool {
        self.components.contains(&item)
    }

    pub fn combine(&self, a: Name, b: Name) -> Option<Name> {
        self.made.get(&(a, b)).or_else(|| self.made.get(&(b, a))).copied()
    }

    pub fn is_consumable(&self, item: Name) -> bool {
        self.consumables.contains(&item)
    }

    pub fn is_temporary(&self, item: Name) -> bool {
        self.temporary.contains(&item)
    }
}

impl Army {
    /// A unit went from the board to the bench: each item it holds that leaves with the board (Recipes::removed_on_bench) goes to
    /// the item bench, in its order.
    pub fn left_board_for_bench(&mut self, unit: UnitId) {
        let Some(r) = self.item_rules.clone() else { return };
        let (off, stay): (Vec<Name>, Vec<Name>) = self.units[unit].items.iter().partition(|x| r.removed_on_bench.contains(x));
        self.units[unit].items = stay;
        self.item_bench.extend(off);
    }

    /// Where an item goes on a unit: Some(Some(i)): it combines with the unit's i-th item, the LAST held one a recipe joins it
    /// to, whatever the unit may hold: the drop is let through and the combined item is tried after (put_on); Some(None): it goes
    /// on as an item of its own; None: refused (no room, or the item data's rules: Recipes::may_hold). A unit with
    /// DragDrop.Droppable.BlockItemDrops takes none (a clone's GE_Clone).
    pub fn equip_slot(&self, recipes: &Recipes, unit: UnitId, item: Name) -> Option<Option<usize>> {
        let u = &self.units[unit];
        if u.is_charm || u.clone || u.no_items || recipes.is_consumable(item) {
            return None;
        }
        if recipes.is_component(item) && recipes.holder(u.present_data()).combiner {
            if let Some(i) = u.items.iter().rposition(|&x| recipes.is_component(x) && recipes.combine(x, item).is_some()) {
                return Some(Some(i));
            }
        }
        if recipes.may_hold(u.present_data(), &u.items, None, item) {
            Some(None)
        } else {
            None
        }
    }

    /// equip_slot for one who wants the item to stay on the unit: None as well when it would combine into an item the unit may
    /// not hold, which lands on the item bench.
    pub fn equip_stays(&self, recipes: &Recipes, unit: UnitId, item: Name) -> Option<Option<usize>> {
        let at = self.equip_slot(recipes, unit, item)?;
        let u = &self.units[unit];
        match at {
            Some(i) if !recipes.may_hold(u.present_data(), &u.items, Some(i), recipes.combine(u.items[i], item)?) => None,
            _ => Some(at),
        }
    }

    /// The item, off its old holder, onto the unit at equip_slot's place. Combined: both components are gone and the made item is
    /// the last of the unit's list, or, when the unit may not hold it (its own rules or the room), it is given back to the
    /// caller, for the component's old holder.
    fn put_on(&mut self, recipes: &Recipes, unit: UnitId, item: Name, at: Option<usize>) -> Option<Name> {
        let u = &mut self.units[unit];
        let Some(i) = at else {
            u.items.push(item);
            return None;
        };
        let made = recipes.combine(u.items[i], item).unwrap();
        u.items.remove(i);
        if recipes.may_hold(u.present_data(), &u.items, None, made) {
            u.items.push(made);
            None
        } else {
            Some(made)
        }
    }

    /// The item bench's i-th item onto a unit (equip_slot, put_on); a combined item the unit may not hold goes to the
    /// bench's end.
    pub fn equip(&mut self, recipes: &Recipes, unit: UnitId, bench_index: usize) -> bool {
        if self.units.get(unit).is_none() {
            return false;
        }
        let Some(&item) = self.item_bench.get(bench_index) else { return false };
        let Some(at) = self.equip_slot(recipes, unit, item) else { return false };
        self.item_bench.remove(bench_index);
        if let Some(made) = self.put_on(recipes, unit, item, at) {
            self.item_bench.push(made);
        }
        true
    }

    /// What two items of the item bench make when one is dropped on the other: the recipe's item, or None: no recipe joins them,
    /// one is missing, or both are the same one.
    pub fn bench_recipe(&self, recipes: &Recipes, a: usize, b: usize) -> Option<Name> {
        let (&x, &y) = (self.item_bench.get(a)?, self.item_bench.get(b)?);
        if a == b { None } else { recipes.combine(x, y) }
    }

    /// The two combined: both are gone, the made item stands in the first one's place, one lower when the second stood before it.
    pub fn combine_on_bench(&mut self, recipes: &Recipes, a: usize, b: usize) -> bool {
        let Some(made) = self.bench_recipe(recipes, a, b) else { return false };
        self.item_bench[a] = made;
        self.item_bench.remove(b);
        true
    }

    /// Two items of the item bench trade places.
    pub fn swap_on_item_bench(&mut self, a: usize, b: usize) -> bool {
        if a == b || a.max(b) >= self.item_bench.len() {
            return false;
        }
        self.item_bench.swap(a, b);
        true
    }

    /// The unit that stands on a bench spot (its slot, not its place in the bench's list), or whether an anvil does.
    pub fn bench_spot(&self, s: u32) -> BenchSpot {
        if self.anvil_slots.contains(&Some(s)) {
            return BenchSpot::Anvil;
        }
        self.bench_at(s).map_or(BenchSpot::Free, BenchSpot::Unit)
    }

    /// A bench unit onto another bench spot: a free one it takes, with a unit or an anvil on it the two trade spots. False:
    /// nothing changed. The bench's list stays in the spots' order.
    pub fn move_on_bench(&mut self, id: UnitId, s: u32) -> bool {
        let Some(from) = self.units[id].bench_slot.filter(|_| self.bench.contains(&id)) else { return false };
        if from == s || s as usize >= self.bench_capacity {
            return false;
        }
        match self.bench_spot(s) {
            BenchSpot::Anvil => self.anvil_slots.iter_mut().filter(|a| **a == Some(s)).for_each(|a| *a = Some(from)),
            BenchSpot::Unit(v) => self.units[v].bench_slot = Some(from),
            BenchSpot::Free => {}
        }
        self.units[id].bench_slot = Some(s);
        let units = &self.units;
        self.bench.sort_by_key(|&u| units[u].bench_slot);
        true
    }

}

#[cfg(test)]
mod item_rules {
    use super::*;

    fn n(s: &str) -> Name {
        Name::new(s)
    }

    /// The item data's rules (Recipes::may_hold): Thief's Gloves take three slots, an emblem does not go on a unit that counts
    /// for its trait (by its data or by an emblem it holds), a component that would combine into such an emblem makes it and it
    /// goes to the item bench, an artifact does not go beside itself.
    #[test]
    fn equip_follows_the_item_data() {
        let mut r = Recipes::default();
        let (spat, glove, sword) = (n("DA_Component_Spatula"), n("DA_Component_SparringGloves"), n("DA_Component_BFSword"));
        let (tg, ie, emblem, art) = (n("DA_ThiefsGloves"), n("DA_InfinityEdge"), n("DA_TestEmblem"), n("DA_Artifact_GoldCollector"));
        let primal = n("DA_TestTrait");
        r.components = vec![spat, glove, sword];
        r.made.insert((glove, glove), tg);
        r.made.insert((sword, glove), ie);
        r.made.insert((spat, glove), emblem);
        r.slots.insert(tg, 3);
        r.banned_trait.insert(emblem, primal);
        r.grants_trait.insert(emblem, primal);
        r.unit_traits.insert(n("DA_TestUnit"), vec![primal]);
        r.blocked.insert(art, vec![art]);
        let data = ShopData::load_default();
        let mut a = Army::new(&data);
        let plain = a.spawn(Unit::new(n("DA_OtherUnit")));
        let beast = a.spawn(Unit::new(n("DA_TestUnit")));
        // Thief's Gloves: on a unit with nothing else; nothing beside them
        assert_eq!(a.equip_slot(&r, plain, tg), Some(None));
        a.units[plain].items = vec![ie];
        assert_eq!(a.equip_slot(&r, plain, tg), None);
        a.units[plain].items = vec![tg];
        assert_eq!(a.equip_slot(&r, plain, ie), None);
        // ... made from a lone glove on a unit that holds another item they do not stay there (equip_stays): the drop is let
        // through and what it makes goes to the item bench
        a.units[plain].items = vec![ie, glove];
        assert_eq!((a.equip_slot(&r, plain, glove), a.equip_stays(&r, plain, glove)), (Some(Some(1)), None));
        a.item_bench = vec![glove, ie];
        assert!(a.equip(&r, plain, 0));
        assert_eq!((a.units[plain].items.clone(), a.item_bench.clone()), (vec![ie], vec![ie, tg]));
        a.units[plain].items = vec![glove];
        assert_eq!(a.equip_stays(&r, plain, glove), Some(Some(0)));
        // a combined item is the last of the unit's list, wherever its component stood
        a.units[plain].items = vec![glove, art];
        a.item_bench = vec![sword];
        assert!(a.equip(&r, plain, 0));
        assert_eq!(a.units[plain].items, vec![art, ie]);
        // the emblem: not on a unit of its trait, nor on one that holds the emblem already
        a.units[plain].items = vec![];
        assert_eq!(a.equip_slot(&r, beast, emblem), None);
        assert_eq!(a.equip_slot(&r, plain, emblem), Some(None));
        a.units[plain].items = vec![emblem];
        assert_eq!(a.equip_slot(&r, plain, emblem), None);
        // ... nor does it stay there made from a spatula and a glove
        a.units[beast].items = vec![spat];
        assert_eq!((a.equip_slot(&r, beast, glove), a.equip_stays(&r, beast, glove)), (Some(Some(0)), None));
        assert_eq!(a.equip_slot(&r, beast, sword), Some(None));
        // an artifact that blocks itself
        a.units[plain].items = vec![art];
        assert_eq!(a.equip_slot(&r, plain, art), None);
        // with no rules (a default Recipes) a unit takes three items
        let none = Recipes::default();
        a.units[plain].items = vec![tg, tg];
        assert_eq!(a.equip_slot(&none, plain, ie), Some(None));
        a.units[plain].items = vec![tg, tg, tg];
        assert_eq!(a.equip_slot(&none, plain, ie), None);
        // equip itself: the bench's item onto the unit, combined where the rules allow
        a.units[plain].items = vec![glove];
        a.item_bench = vec![sword, emblem];
        assert!(a.equip(&r, plain, 0));
        assert_eq!(a.units[plain].items, vec![ie]);
        assert_eq!(a.item_bench, vec![emblem]);
        assert!(!a.equip(&r, beast, 0));
        assert_eq!(a.item_bench, vec![emblem]);
        // a star-up: the copies' items go to the unit that stays as the rules allow, the rest to the item bench
        let mut pool = Pool::new(&data);
        let mut b = Army::new(&data);
        b.item_rules = Some(std::sync::Arc::new(r.clone()));
        let mut ids = Vec::new();
        for items in [vec![tg], vec![ie], vec![emblem]] {
            let id = b.spawn(Unit::new(n("DA_TestUnit")));
            b.units[id].items = items;
            ids.push(id);
        }
        for &id in &ids {
            b.take(id, &mut pool);
        }
        let stays = ids.iter().copied().find(|&id| b.units[id].level == 2).expect("a star-up");
        assert_eq!(b.units[stays].items, vec![tg]);
        assert_eq!(b.item_bench, vec![ie, emblem]);
        assert_eq!(b.merge_combines, 0);
        // a unit a script destroys gives its items back, the last first; a clone's copies end with it
        let gone = b.spawn(Unit::new(n("DA_OtherUnit")));
        b.take(gone, &mut pool);
        b.units[gone].items = vec![art, ie];
        b.item_bench.clear();
        b.destroyed_by_script(gone, &mut pool);
        assert_eq!(b.item_bench, vec![ie, art]);
        let copy = b.spawn(Unit::new(n("DA_OtherUnit")));
        b.take(copy, &mut pool);
        b.units[copy].clone = true;
        b.units[copy].items = vec![art];
        b.destroyed_by_script(copy, &mut pool);
        assert_eq!(b.item_bench, vec![ie, art]);
    }

    /// A star-up joins components: each component of a used unit is tried on the unit that stays as a player's equip tries it. A
    /// sword on one copy and a glove on another end as one Infinity Edge on the unit that stays; the army counts it
    /// (merge_combines), so a check of its items knows why it holds one less with no equip.
    #[test]
    fn a_star_up_that_joins_two_components_is_counted() {
        let mut r = Recipes::default();
        let (glove, sword, ie) = (n("DA_Component_SparringGloves"), n("DA_Component_BFSword"), n("DA_InfinityEdge"));
        r.components = vec![glove, sword];
        r.made.insert((sword, glove), ie);
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut b = Army::new(&data);
        b.item_rules = Some(std::sync::Arc::new(r));
        let mut ids = Vec::new();
        for items in [vec![glove], vec![sword], vec![]] {
            let id = b.spawn(Unit::new(n("DA_TestUnit")));
            b.units[id].items = items;
            ids.push(id);
        }
        assert_eq!(b.merge_combines, 0);
        for &id in &ids {
            b.take(id, &mut pool);
        }
        let stays = ids.iter().copied().find(|&id| b.units[id].level == 2).expect("a star-up");
        assert_eq!(b.units[stays].items, vec![ie]);
        assert!(b.item_bench.is_empty());
        assert_eq!(b.merge_combines, 1);
    }
}

#[cfg(test)]
mod script_rules {
    use super::*;

    /// A unit used up in a star-up waits out the merge's delay before it is released (Army.leaving, its copies still counted). A
    /// script that destroys its actor in that time (DestroyActorFromHandle) releases it then: its copies are back in the pool and
    /// it waits for no second release.
    #[test]
    fn a_destroyed_unit_waits_for_no_release() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut a = Army::new(&data);
        let unit = Name::new("DA_TestUnit");
        let start = pool.count(unit);
        for _ in 0..3 {
            let id = a.spawn(Unit::new(unit));
            a.units[id].set_pool_count(&mut pool, 1);
            a.take(id, &mut pool);
        }
        let used: Vec<UnitId> = a.leaving.iter().map(|&(_, u)| u).collect();
        assert_eq!(used.len(), 2, "a star-up uses two units up");
        // the unit that stays holds three copies, each used unit its one until it is released
        assert_eq!(pool.count(unit), start - 5);
        a.destroyed_by_script(used[0], &mut pool);
        assert_eq!(a.units[used[0]].pool_count, 0);
        assert_eq!(pool.count(unit), start - 4);
        assert_eq!(a.leaving.iter().map(|&(_, u)| u).collect::<Vec<_>>(), vec![used[1]], "the destroyed unit still waits for its release");
        // the delay over: the other used unit is released, the destroyed one is not released again
        let later = a.now + a.merge_delay + 1.0;
        a.advance(later, &mut pool);
        assert!(a.leaving.is_empty());
        assert_eq!(pool.count(unit), start - 3);
    }
}

// ---------------------------------------------------------------------------------------------------- the shop
/// One slot of the shop (FTFTShopSlot). Its four lists with lifetimes, each entry (what, lifetime, count) and counted down by
/// count_lifetimes: data table filters, context objects, UI overlay tags, cost modifiers.
#[derive(Clone, Debug)]
pub struct Slot {
    pub actor: Option<UnitId>,
    pub level: u32,
    /// the shop data's default filters (always on)
    pub filters: Vec<Filter>,
    /// AddShopDataTableFilterToSlotIndex: filters a script added, with their lifetime
    pub extra_filters: Vec<(Vec<Filter>, u8, i64)>,
    /// AddContextObjectToShopSlot / AddShopLevelOffsetToShopSlot, with their lifetime
    pub contexts: Vec<(SlotContext, u8, i64)>,
    /// AddSpecialUIOverlayTagToShopSlot: the UI's marks, with their lifetime (no rule reads them)
    pub overlay_tags: Vec<(String, u8, i64)>,
    pub cost_modifiers: Vec<(u8, f64)>,
    /// (lifetime, count) of each cost modifier (none: Game)
    pub cost_lifetimes: Vec<(u8, i64)>,
    pub purchase_blocked: bool,
    pub rerolling: bool,
    /// The forced tier and the level offset of the roll that last filled the slot (fill). A one-roll context
    /// (GA_Inferno_LuckyShops_C: a TFTShopContext and a filter, Lifetime 2 = Roll, LifetimeCount 1) leaves the lists as the roll
    /// ends while the unit it chose stays: what the roll used is kept for the checks (no rule reads it).
    pub roll_tiers: (Option<u32>, i64),
}

impl Slot {
    /// The tier roll's level offset (the last TFTShopLevelOffsetContext of the pick's list; none: 0).
    pub fn level_offset(&self) -> i64 {
        self.contexts.iter().rev().find_map(|(c, _, _)| if let SlotContext::LevelOffset(o) = c { Some(*o) } else { None }).unwrap_or(0)
    }

    /// The tier a script's TFTShopContext forces on the slot (the last one added: each replaces the list's object of the same
    /// class).
    pub fn forced_tier(&self) -> Option<u32> {
        self.contexts.iter().rev().find_map(|(c, _, _)| if let SlotContext::Shop { tier } = c { Some(*tier) } else { None })
    }
}

/// A gameplay tag that is `root` or lies under it.
fn under(tag: &str, root: &str) -> bool {
    tag == root || (tag.starts_with(root) && tag[root.len()..].starts_with('.'))
}

/// Every entry of a slot list of that lifetime counts down by one and leaves below 1.
fn count_down<X>(list: &mut Vec<(X, u8, i64)>, lifetime: u8) {
    list.retain_mut(|e| {
        if e.1 == lifetime {
            e.2 -= 1;
            e.2 >= 1
        } else {
            true
        }
    });
}

/// Who hears the shop (OnShopPreRerolled, OnShopRerolled, the grant delegates, OnActorSold) and the army's
/// charm manager when one is bound (`Shop::charms_bound`). Every method defaults to doing nothing.
/// Every method gets the shop and what a shop call needs besides its listeners, so that a listener may act on the
/// shop in turn (a charm's script rolls the shop from inside a shop event): `shop.roll(&mut ShopEnv { data:
/// env.data, pool: env.pool, rand: env.rand, hooks: self }, ...)`.
/// The army attribute a shop price is paid in (TFTShopDataComponent CostCurrency: TFTArmyAttributes Gold or Exp).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Currency {
    Gold,
    Exp,
}

#[allow(unused_variables)]
pub trait ShopHooks {
    fn pre_rerolled(&mut self, shop: &mut Shop, env: &mut HookEnv, player_initiated: bool, price: f64) {}
    fn rerolled(&mut self, shop: &mut Shop, env: &mut HookEnv, player_initiated: bool, price: f64) {}
    fn pre_granted(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize, actor: UnitId) {}
    fn post_granted(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize, actor: UnitId) {}
    fn purchased(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize, actor: UnitId) {}
    fn sold(&mut self, shop: &mut Shop, env: &mut HookEnv, actor: UnitId, price: f64, currency: Currency) {}
    /// A unit's sale value in a currency other than gold (GetActorSellCost: the unit data's TFTShopDataComponent
    /// CostAmount at its star, times ShopSellCostMultiplier, rounded up, in its CostCurrency; DA_Bard19_Meeps: Exp).
    /// None: the shop table's gold price (sell_price).
    fn sale_value(&mut self, shop: &mut Shop, env: &mut HookEnv, actor: UnitId) -> Option<(f64, Currency)> {
        None
    }
    /// OnXPPurchased: the player bought experience, its level-ups made; `exp` the army's ExpPerPurchase as it stands now, `cost`
    /// the gold paid
    fn xp_purchased(&mut self, shop: &mut Shop, env: &mut HookEnv, exp: f64, cost: f64) {}
    /// OnShopSlotChanged: a slot's content was set
    fn slot_changed(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize) {}
    /// the purchase of a charm in a slot
    fn charms_buy(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize) -> i32 {
        NOT_NOW
    }
    /// a grant (its merges) or a sale may have changed the army's board, which the army tells at once (charms_match.rs
    /// PlayerCharms::follow); after the army took the unit, before OnPostShopUnitGranted; after the sold unit left, before its
    /// gold comes
    fn board_changed(&mut self, shop: &mut Shop, env: &mut HookEnv) {}
    /// a purchase has been told: the tick of that frame runs the army's star-ups
    fn settle_star_ups(&mut self, shop: &mut Shop, env: &mut HookEnv) {
        shop.army.settle(env.pool);
    }
}

/// What a listener gets besides the shop: the data, the shared pool, the random numbers.
pub struct HookEnv<'a> {
    pub data: &'a ShopData,
    pub pool: &'a mut Pool,
    pub rand: &'a mut dyn Rand,
}

/// No listeners.
pub struct NoHooks;
impl ShopHooks for NoHooks {}

/// What a shop call needs from outside the player: the shared pool, the random numbers, the listeners.
pub struct ShopEnv<'a> {
    pub data: &'a ShopData,
    pub pool: &'a mut Pool,
    pub rand: &'a mut dyn Rand,
    pub hooks: &'a mut dyn ShopHooks,
}

/// Extra luck for one player (no rule of the game): his shop slots and loot picks are drawn again until they give something his
/// comp wants, at most `redraws` times. Every redraw is the game's own draw (level odds, filters, the shared pool as it stands),
/// so only what the game could have given is given and the copies leave the pool as always. None, as in a fair match: nothing is
/// drawn beyond the game's draws.
#[derive(Clone, Debug, PartialEq)]
pub struct Steer {
    /// champions wanted and how many one-star copies of each (a two-star counts three, a three-star nine)
    pub units: Vec<(Name, i64)>,
    /// items wanted from the loot (the comp's components and finished items)
    pub items: Vec<Name>,
    /// redraws of a slot, and of a loot pick; a fraction is the chance of one more
    pub shop_redraws: f64,
    pub loot_redraws: f64,
    /// the luck begins at this stage and round
    pub from: (u32, u32),
    /// that round has come (Match::begin_round)
    pub on: bool,
    /// a hero comp's augment (such a comp is played only by one who was offered it): the first offer that can hold it, by the
    /// game's own draws, does
    pub augment: Option<Name>,
}

impl Steer {
    /// The comp still wants a copy of this champion.
    pub fn wants_unit(&self, army: &Army, unit: Name) -> bool {
        self.units.iter().any(|&(u, n)| u == unit && army.levels_of(unit).iter().map(|&l| 3i64.pow(l.clamp(1, 3) - 1)).sum::<i64>() < n)
    }

    /// Whether another redraw is taken, and what is left of them after it.
    pub fn again(left: &mut f64, rand: &mut dyn Rand) -> bool {
        tft_rng::tape::say("steer", String::new);
        let go = *left >= 1.0 || (*left > 0.0 && (rand.frand() as f64) < *left);
        *left -= 1.0;
        go
    }
}

/// One player's shop (TFTShopPlayerSubsystem).
#[derive(Clone, Debug)]
pub struct Shop {
    pub army: Army,
    pub level: u32,
    pub level_max: u32,
    pub gold: f64,
    pub exp: f64,
    pub reroll_cost: f64,
    pub exp_cost: f64,
    pub exp_per_purchase: f64,
    pub exp_per_round: f64,
    pub exp_per_level_min: f64,
    /// an effect's modifier on ExpPerLevel (an encounter's -2: encounters.rs)
    pub exp_per_level_add: f64,
    /// an army effect's override of ExpPerLevel (Heavenscale's ultimatum: 999 to level 11; the engine's take_numbers)
    pub exp_per_level_set: Option<f64>,
    pub sell_multiplier: f64,
    pub odds_weight_override: HashMap<u32, f64>,
    pub slots: Vec<Slot>,
    pub locked: bool,
    pub last_reroll_time: f64,
    pub rolls_done: u64,
    pub eliminated: bool,
    pub disable_tags: Vec<String>,
    /// RerollDisableTags: while it holds a tag the player's own re-roll is refused (not the free roll, not a script's); Good
    /// FOURtune's Shop.Reroll.Disable.RoundModifier
    pub reroll_disable_tags: Vec<String>,
    /// the re-rolls effects gave, each (its kind, its price), in the order given
    pub free_reroll_charges: Vec<(u8, f64)>,
    pub free_reroll_unlimited: Option<f64>,
    pub skipped: HashMap<Name, i64>,
    pub luck: Option<LuckProtection>,
    pub should_reroll: bool,
    pub grant_exp: bool,
    pub grant_gold: bool,
    pub charms_bound: bool,
    /// extra luck for this player (Steer); None: the game's shop
    pub steer: Option<Steer>,
}

impl Shop {
    pub fn new(data: &ShopData) -> Shop {
        Shop::with(data, 1, 0.0, 0.0)
    }

    pub fn with(data: &ShopData, level: u32, gold: f64, exp: f64) -> Shop {
        let a = |k: &str, d: f64| data.attributes.get(k).copied().unwrap_or(d);
        Shop {
            army: Army::new(data),
            level,
            level_max: a("LevelMax", 10.0) as u32,
            gold,
            exp,
            reroll_cost: a("RerollCost", 2.0),
            exp_cost: a("ExpCost", 4.0),
            exp_per_purchase: a("ExpPerPurchase", 4.0),
            exp_per_round: a("ExpPerRound", 2.0),
            exp_per_level_min: a("ExpPerLevelMin", 2.0),
            exp_per_level_add: 0.0,
            exp_per_level_set: None,
            sell_multiplier: a("ShopSellCostMultiplier", 1.0),
            odds_weight_override: HashMap::new(),
            slots: (0..data.slots)
                .map(|_| Slot {
                    actor: None,
                    level: 1,
                    filters: data.default_filters.clone(),
                    extra_filters: Vec::new(),
                    contexts: Vec::new(),
                    overlay_tags: Vec::new(),
                    cost_modifiers: Vec::new(),
                    cost_lifetimes: Vec::new(),
                    purchase_blocked: false,
                    rerolling: false,
                    roll_tiers: (None, 0),
                })
                .collect(),
            locked: false,
            last_reroll_time: 0.0,
            rolls_done: 0,
            eliminated: false,
            disable_tags: Vec::new(),
            reroll_disable_tags: Vec::new(),
            free_reroll_charges: Vec::new(),
            free_reroll_unlimited: None,
            skipped: HashMap::new(),
            luck: if data.luck_on { Some(LuckProtection::default()) } else { None },
            should_reroll: true,
            grant_exp: true,
            grant_gold: true,
            charms_bound: false,
            steer: None,
        }
    }

    /// The unit for sale in a slot (None: empty, or a charm).
    pub fn slot_unit(&self, index: usize) -> Option<Name> {
        self.slots[index].actor.and_then(|a| {
            let u = &self.army.units[a];
            if u.is_charm {
                None
            } else {
                Some(u.data)
            }
        })
    }

    /// What stands in a slot, a unit or a charm.
    fn slot_data(&self, index: usize) -> Option<Name> {
        self.slots[index].actor.map(|a| self.army.units[a].data)
    }

    /// The charm for sale in a slot, or None.
    pub fn slot_charm(&self, index: usize) -> Option<Name> {
        self.slots[index].actor.and_then(|a| {
            let u = &self.army.units[a];
            if u.is_charm {
                Some(u.data)
            } else {
                None
            }
        })
    }

    // -- odds
    pub fn odds_weight(&self, data: &ShopData, tier: u32) -> f32 {
        if let Some(&v) = self.odds_weight_override.get(&tier) {
            return v as f32;
        }
        data.odds[(tier - 1) as usize].eval(self.level as f64)
    }

    /// The odds weight of a tier at the player's level moved by the offset, at least 0.
    pub fn tier_odds(&self, data: &ShopData, tier: u32, level_offset: i64) -> f32 {
        let base = self.odds_weight(data, tier);
        if level_offset == 0 {
            return base;
        }
        let level = self.level as i64;
        let top = (self.level_max as i64).max(1);
        let new = (level + level_offset).min(top).max(1);
        if new == level {
            return base;
        }
        let curve = &data.odds[(tier - 1) as usize];
        let v = base + (curve.eval(new as f64) - curve.eval(level as f64));
        if v >= 0.0 {
            v
        } else {
            0.0
        }
    }

    /// Draws the tier of a slot by those weights; 0 when none is above 0.
    pub fn roll_tier(&self, data: &ShopData, rand: &mut dyn Rand, level_offset: i64) -> u32 {
        let mut w = [0f32; 5];
        for t in 1..=5u32 {
            let v = self.tier_odds(data, t, level_offset);
            w[(t - 1) as usize] = if v >= 0.0 { v } else { 0.0 };
        }
        let total = (((w[0] + 0.0) + w[1]) + w[2] + w[3]) + w[4];
        if !(total > 0.0) {
            return 0;
        }
        tft_rng::tape::say("shop tier", String::new);
        let x = total * rand.frand() + 0.0;
        let mut c = w[0] + 0.0;
        if x < c {
            return 1;
        }
        for t in 2..=5u32 {
            c += w[(t - 1) as usize];
            if x < c {
                return t;
            }
        }
        0
    }

    // -- a slot
    /// Fills a slot. The pick's filters: the slot's (its default ones, then those scripts added), then the shop's tier filter.
    /// Its contexts: the army's, the shop's own TFTShopContext, then the slot's context objects, each replacing the first object
    /// of its class. The tier is rolled with the last level offset context's offset and written into the shop's own context, so a
    /// script's TFTShopContext on the slot keeps its ShopTier while the roll still draws its number.
    fn fill(&mut self, env: &mut ShopEnv, index: usize, player_initiated: bool) {
        self.slots[index].purchase_blocked = false;
        let mut filters = self.slots[index].filters.clone();
        for (f, _, _) in &self.slots[index].extra_filters {
            filters.extend(f.iter().cloned());
        }
        filters.push(Filter::Tier { restrict: Vec::new() });
        let rolled = self.roll_tier(env.data, env.rand, self.slots[index].level_offset());
        self.slots[index].roll_tiers = (self.slots[index].forced_tier(), self.slots[index].level_offset());
        let mut shop_context = match self.slots[index].forced_tier() {
            // the script's context (its bPlayerInitiated as spawned: false)
            Some(tier) => ShopContext { tier, player_initiated: false },
            None => ShopContext { tier: rolled, player_initiated },
        };
        let rows = &env.data.rows;
        let in_shop = self.shown();
        fn build<'b>(
            rows: &'b [Row],
            army: &'b Army,
            pool: &'b Pool,
            filters: &'b [Filter],
            shop_context: ShopContext,
            strategy: u8,
            exclude: Vec<Name>,
            skipped: &'b HashMap<Name, i64>,
            unlock_weights: Option<&'b UnlockWeights>,
            in_shop: Vec<Name>,
        ) -> PickContext<'b> {
            PickContext {
                rows,
                filters,
                pool: Some(pool),
                army: Some(army),
                shop_context: Some(shop_context),
                strategy,
                count: 1,
                exclude,
                picked: Vec::new(),
                skipped: Some(skipped),
                unlock_weights,
                in_shop,
            }
        }
        let build = |shop_context, army, pool, filters, strategy, exclude| build(rows, army, pool, filters, shop_context, strategy, exclude, &self.skipped, env.data.unlock_weights.as_ref(), in_shop.clone());
        let mut unit: Option<Name> = None;
        let mut forced = false;
        if let Some(luck) = &self.luck {
            let mut ctx = build(shop_context, &self.army, env.pool, &filters, ALL, luck.forced_this_roll.clone());
            let could = pick(&mut ctx, env.rand);
            if !could.is_empty() {
                let mut best = 0.0;
                for &(u, ev) in &luck.ev {
                    if could.contains(&u) && LuckProtection::threshold(env.data, u) < ev && ev > best {
                        best = ev;
                        unit = Some(u);
                    }
                }
            }
        }
        if unit.is_none() {
            let mut ctx = build(shop_context, &self.army, env.pool, &filters, NORMAL, Vec::new());
            let got = pick(&mut ctx, env.rand);
            unit = got.first().copied();
            if let Some(steer) = self.steer.as_ref().filter(|s| s.on && self.slots[index].forced_tier().is_none()) {
                let mut left = steer.shop_redraws;
                while !unit.is_some_and(|u| steer.wants_unit(&self.army, u)) && Steer::again(&mut left, env.rand) {
                    let again = ShopContext { tier: self.roll_tier(env.data, env.rand, self.slots[index].level_offset()), player_initiated };
                    let mut ctx = build(again, &self.army, env.pool, &filters, NORMAL, Vec::new());
                    if let Some(&u) = pick(&mut ctx, env.rand).first().filter(|&&u| steer.wants_unit(&self.army, u)) {
                        unit = Some(u);
                        shop_context = again;
                    }
                }
            }
        } else {
            self.luck.as_mut().unwrap().forced_this_roll.push(unit.unwrap());
            forced = true;
        }
        if self.luck.is_some() {
            let chances = if forced {
                Vec::new()
            } else {
                let ctx = build(shop_context, &self.army, env.pool, &filters, NORMAL, Vec::new());
                pick_probabilities(&ctx)
            };
            self.luck.as_mut().unwrap().pending.push(Pending { slot: index, unit, chances, forced });
        }
        self.set_actor(env.pool, index, unit);
        env.hooks.slot_changed(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, index);
    }

    /// RestoreActorInShopOrReroll's test of a unit: a pick of one row (NORMAL: one weighted draw when a row passes) from the
    /// slot's table with the fill's filters (the slot's, then a new TFTShopTierDataTableFilter) and a new
    /// TFTIncludeDataDataTableFilter holding only the unit, under the army's context and a new TFTShopContext whose ShopTier is
    /// the unit's (its shop data's tier; bPlayerInitiated false), the slot's context objects replacing those of their class. True
    /// when the pick gives the unit back: the caller then sets it (SetActorInShop with no roll id: "STANDARD_ROLL"); else it
    /// rerolls the slot (not by the player). No tier roll: the tier is the unit's.
    pub fn restore_pick(&mut self, env: &mut ShopEnv, index: usize, unit: Name) -> bool {
        if index >= self.slots.len() {
            return false;
        }
        let mut filters = self.slots[index].filters.clone();
        for (f, _, _) in &self.slots[index].extra_filters {
            filters.extend(f.iter().cloned());
        }
        filters.push(Filter::Tier { restrict: Vec::new() });
        filters.push(Filter::Include(std::sync::Arc::new(std::sync::Mutex::new(vec![unit]))));
        // GetShopTier: invalid data (no shop data) gives 0
        let tier = env.data.row_of(unit).and_then(|r| r.tier).unwrap_or(0).max(0) as u32;
        let shop_context = ShopContext { tier: self.slots[index].forced_tier().unwrap_or(tier), player_initiated: false };
        let mut ctx = PickContext {
            rows: &env.data.rows,
            filters: &filters,
            pool: Some(&*env.pool),
            army: Some(&self.army),
            shop_context: Some(shop_context),
            strategy: NORMAL,
            count: 1,
            exclude: Vec::new(),
            picked: Vec::new(),
            skipped: Some(&self.skipped),
            unlock_weights: env.data.unlock_weights.as_ref(),
            in_shop: self.shown(),
        };
        pick(&mut ctx, env.rand).first() == Some(&unit)
    }

    /// The datas in the slots, units and charms (GetAllActorDataFromShop).
    pub fn shown(&self) -> Vec<Name> {
        self.slots.iter().filter_map(|s| s.actor).map(|a| self.army.units[a].data).collect()
    }

    /// Puts a unit in a slot, or empties it.
    pub fn set_actor(&mut self, pool: &mut Pool, index: usize, unit: Option<Name>) {
        if let Some(old) = self.slots[index].actor {
            self.army.units[old].set_pool_count(pool, 0);
        }
        self.slots[index].actor = None;
        self.slots[index].level = 1;
        if let Some(u) = unit {
            let id = self.army.spawn(Unit::new(u));
            self.army.units[id].is_charm = self.army.charm_rows.contains(&u);
            self.army.units[id].set_pool_count(pool, 1);
            self.slots[index].actor = Some(id);
        }
    }

    /// A slot settled: the unit that stands in it at the roll's end (chosen by the odds, forced, or put there by a script in the
    /// 'rerolled' notice) loses score (LuckProtection::after_shown), then its pick's chances are added to the others'. Slot after
    /// slot, each whole: a unit in two slots is cut twice.
    fn luck_settle(&mut self, data: &ShopData, slot: usize, unit: Option<Name>) {
        let Some(luck) = self.luck.as_mut() else { return };
        if let Some(u) = unit {
            if let Some(rec) = luck.ev.iter_mut().find(|r| r.0 == u) {
                rec.1 = LuckProtection::after_shown(data, u, rec.1);
            }
        }
        let Some(at) = luck.pending.iter().position(|p| p.slot == slot) else { return };
        let p = luck.pending.remove(at);
        if p.unit == unit && !p.forced {
            for (u, chance) in p.chances {
                if Some(u) != p.unit && chance > 0.0 {
                    let add = chance as f32 as f64;
                    match luck.ev.iter_mut().find(|r| r.0 == u) {
                        Some(rec) => rec.1 += add,
                        None => luck.ev.push((u, add)),
                    }
                }
            }
        }
    }

    fn luck_end_roll(&mut self) {
        if let Some(l) = self.luck.as_mut() {
            l.forced_this_roll.clear();
            l.pending.clear();
        }
    }

    // -- re-rolls
    pub fn current_reroll_cost(&self) -> f64 {
        if let Some(v) = self.free_reroll_unlimited {
            return v;
        }
        self.charge_in_force().map_or(self.reroll_cost, |i| self.free_reroll_charges[i].1)
    }

    /// The effect in force is the one of the LOWEST kind (TFTLevelRestrictEffectComponent PriorityMode 1), among equals the first
    /// given: this round's free ones, this round's priced ones, the lasting free ones, the lasting priced.
    fn charge_in_force(&self) -> Option<usize> {
        (0..self.free_reroll_charges.len()).min_by_key(|&i| self.free_reroll_charges[i].0)
    }

    /// RerollCounter: 9999 with one without end, else how many there are of the lowest kind.
    pub fn free_reroll_counter(&self) -> i64 {
        if self.free_reroll_unlimited.is_some() {
            return 9999;
        }
        let kind = self.charge_in_force().map(|i| self.free_reroll_charges[i].0);
        self.free_reroll_charges.iter().filter(|c| Some(c.0) == kind).count() as i64
    }

    /// ApplyRerollCostMod(NumRerolls, price): so many of kind 3, lasting, at any price.
    pub fn add_free_rerolls(&mut self, count: i64, price: f64) {
        self.free_reroll_charges.extend((0..count.max(0)).map(|_| (REROLL_FREE, price)));
    }

    /// ApplyRerollCostModifier(NumRerolls, price, Lifetime): a lifetime of the Game lasts, any other ends with the round; free
    /// when the price is exactly 0.
    pub fn add_reroll_modifiers(&mut self, count: i64, price: f64, lifetime: u8) {
        let kind = match (lifetime == LIFETIME_GAME, price == 0.0) {
            (true, true) => REROLL_FREE,
            (true, false) => REROLL_PRICED,
            (false, true) => REROLL_ROUND_FREE,
            (false, false) => REROLL_ROUND_PRICED,
        };
        self.free_reroll_charges.extend((0..count.max(0)).map(|_| (kind, price)));
    }

    /// The shop takes the player's commands now (no disable tag but Scouting, the player not out).
    pub fn open_to_player(&self) -> bool {
        self.allowed(&[])
    }

    fn allowed(&self, extra: &[&str]) -> bool {
        !self.eliminated
            && self.disable_tags.iter().all(|t| t == SCOUTING)
            && !extra.iter().any(|e| self.disable_tags.iter().any(|t| t == e))
    }

    /// Rolls the whole shop. `price`: the Cost the caller names; the roll itself takes no gold.
    pub fn roll(&mut self, env: &mut ShopEnv, player_initiated: bool, now: f64, price: f64) {
        self.army.advance(now, env.pool);
        self.rolls_done += 1;
        if self.eliminated {
            return;
        }
        env.hooks.pre_rerolled(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, player_initiated, price);
        self.army.rolled_rows = self.army.open_rows.clone();
        for i in 0..self.slots.len() {
            self.slots[i].rerolling = true;
            if let Some(u) = self.slot_unit(i) {
                *self.skipped.entry(u).or_insert(0) += 1;
            }
        }
        for i in 0..self.slots.len() {
            self.fill(env, i, player_initiated);
        }
        // (a paid roll uses up the one in force)
        if let Some(i) = self.charge_in_force().filter(|_| player_initiated && self.free_reroll_unlimited.is_none()) {
            self.free_reroll_charges.remove(i);
        }
        self.last_reroll_time = now as f32 as f64;
        self.count_lifetimes(LIFETIME_ROLL);
        env.hooks.rerolled(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, player_initiated, price);
        // the 'rerolled' notice is told first, then the bad-luck object gets the five units as they stand THEN
        // (GA_19_UnlockManager_C puts a freshly unlocked champion into the last slot at that notice), then it closes the roll
        if self.luck.is_some() {
            for i in 0..self.slots.len() {
                let u = self.slot_data(i);
                self.luck_settle(env.data, i, u);
            }
            self.luck_end_roll();
        }
        for s in &mut self.slots {
            s.rerolling = false;
        }
    }

    /// SetActorInShop as a script uses it: no roll; OnShopSlotChanged is the caller's to send (its listener).
    pub fn set_actor_in_shop(&mut self, pool: &mut Pool, index: usize, actor: Option<UnitId>) {
        if let Some(old) = self.slots[index].actor {
            self.army.units[old].set_pool_count(pool, 0);
        }
        self.slots[index].actor = actor;
        self.slots[index].level = 1;
    }

    // -- the slots' cost modifiers and the disable tags
    /// AddShopSlotCostModifier: false (logged, nothing done) for an index out of range.
    pub fn add_cost_modifier(&mut self, index: i64, mode: u8, amount: f64, lifetime: u8, count: i64) -> bool {
        if index < 0 || index as usize >= self.slots.len() {
            return false;
        }
        let slot = &mut self.slots[index as usize];
        while slot.cost_lifetimes.len() < slot.cost_modifiers.len() {
            slot.cost_lifetimes.push((LIFETIME_GAME, 0));
        }
        slot.cost_modifiers.push((mode, amount));
        slot.cost_lifetimes.push((lifetime, count));
        true
    }

    /// AddShopDataTableFilterToSlotIndex: false for an index out of range.
    pub fn add_slot_filters(&mut self, index: i64, filters: Vec<Filter>, lifetime: u8, count: i64) -> bool {
        let Some(slot) = usize::try_from(index).ok().and_then(|i| self.slots.get_mut(i)) else { return false };
        slot.extra_filters.push((filters, lifetime, count));
        true
    }

    /// AddContextObjectToShopSlot and AddShopLevelOffsetToShopSlot (a new TFTShopLevelOffsetContext through the same path; an
    /// index out of range is logged and adds nothing).
    pub fn add_slot_context(&mut self, index: i64, context: SlotContext, lifetime: u8, count: i64) -> bool {
        let Some(slot) = usize::try_from(index).ok().and_then(|i| self.slots.get_mut(i)) else { return false };
        slot.contexts.push((context, lifetime, count));
        true
    }

    /// AddSpecialUIOverlayTagToShopSlot.
    pub fn add_overlay_tag(&mut self, index: i64, tag: &str, lifetime: u8, count: i64) -> bool {
        let Some(slot) = usize::try_from(index).ok().and_then(|i| self.slots.get_mut(i)) else { return false };
        slot.overlay_tags.push((tag.to_owned(), lifetime, count));
        true
    }

    /// GetHighestShopTierPossible: from 5 down, the first tier whose odds weight at the player's level (each at least 0) is above
    /// 0; none: 0.
    pub fn highest_tier_possible(&self, data: &ShopData) -> u32 {
        (1..=5u32).rev().find(|&t| self.odds_weight(data, t).max(0.0) > 0.0).unwrap_or(0)
    }

    /// Every entry of the slots' lists of that lifetime counts down by one and leaves below 1: the filters, the context objects,
    /// the UI overlay tags, the cost modifiers.
    pub fn count_lifetimes(&mut self, lifetime: u8) {
        for slot in &mut self.slots {
            count_down(&mut slot.extra_filters, lifetime);
            count_down(&mut slot.contexts, lifetime);
            count_down(&mut slot.overlay_tags, lifetime);
        }
        for slot in &mut self.slots {
            if slot.cost_lifetimes.is_empty() {
                continue;
            }
            let (mut mods, mut lives) = (Vec::new(), Vec::new());
            for (i, &m) in slot.cost_modifiers.iter().enumerate() {
                let mut life = slot.cost_lifetimes.get(i).copied().unwrap_or((LIFETIME_GAME, 0));
                if life.0 == lifetime {
                    life.1 -= 1;
                    if life.1 < 1 {
                        continue;
                    }
                }
                mods.push(m);
                lives.push(life);
            }
            slot.cost_modifiers = mods;
            slot.cost_lifetimes = lives;
        }
    }

    /// A phase of a new round is entered (not for a player out): the Round lifetimes count down, and the re-rolls that were for
    /// the round go.
    pub fn round_entered(&mut self) {
        if !self.eliminated {
            self.count_lifetimes(LIFETIME_ROUND);
            self.free_reroll_charges.retain(|c| c.0 != REROLL_ROUND_FREE && c.0 != REROLL_ROUND_PRICED);
        }
    }

    /// SetDisableTag: only a tag under Shop.Disable.FullRound or Shop.Disable.Temporary.
    pub fn set_disable_tag(&mut self, tag: &str) -> bool {
        if !DISABLE_ROOTS.iter().any(|r| under(tag, r)) {
            return false;
        }
        if !self.disable_tags.iter().any(|t| t == tag) {
            self.disable_tags.push(tag.to_owned());
        }
        true
    }

    /// ClearDisableTag: the tag itself leaves the container.
    pub fn clear_disable_tag(&mut self, tag: &str) {
        self.disable_tags.retain(|t| t != tag);
    }

    /// SetRerollDisableTag: only a tag under Shop.Reroll.Disable (else logged, nothing).
    pub fn set_reroll_disable_tag(&mut self, tag: &str) -> bool {
        if !under(tag, REROLL_DISABLE) {
            return false;
        }
        if !self.reroll_disable_tags.iter().any(|t| t == tag) {
            self.reroll_disable_tags.push(tag.to_owned());
        }
        true
    }

    /// ClearRerollDisableTag: the same test, the tag itself leaves.
    pub fn clear_reroll_disable_tag(&mut self, tag: &str) {
        if under(tag, REROLL_DISABLE) {
            self.reroll_disable_tags.retain(|t| t != tag);
        }
    }

    /// The container's tags or their parents hold Shop.Disable.FullRound.
    pub fn full_round_disabled(&self) -> bool {
        self.disable_tags.iter().any(|t| t == FULL_ROUND || (t.starts_with(FULL_ROUND) && t[FULL_ROUND.len()..].starts_with('.')))
    }

    /// Rolls one slot.
    pub fn roll_slot(&mut self, env: &mut ShopEnv, index: usize, player_initiated: bool) {
        if index >= self.slots.len() {
            return;
        }
        self.army.rolled_rows = self.army.open_rows.clone();
        self.slots[index].rerolling = true;
        self.fill(env, index, player_initiated);
        if self.luck.is_some() {
            let u = self.slot_data(index);
            self.luck_settle(env.data, index, u);
            self.luck_end_roll();
        }
        self.slots[index].rerolling = false;
    }

    /// The player's own re-roll, paid; false when it is refused.
    pub fn try_reroll(&mut self, env: &mut ShopEnv, now: f64) -> bool {
        if !self.allowed(&[]) || !self.reroll_disable_tags.is_empty() {
            return false;
        }
        if !(((self.last_reroll_time as f32) + (env.data.reroll_cooldown as f32)) as f64 <= (now as f32) as f64) {
            return false;
        }
        let price = self.current_reroll_cost();
        if !self.add_gold(-price) {
            return false;
        }
        self.roll(env, true, now, price);
        true
    }

    // -- money
    /// Adds gold (or takes it, below 0); false, and nothing changed, when there is not enough.
    pub fn add_gold(&mut self, amount: f64) -> bool {
        if self.gold + amount < 0.0 {
            return false;
        }
        self.gold += amount;
        true
    }

    /// The planning phase begins. `income`: what the income pays at this moment.
    pub fn planning_starts(&mut self, env: &mut ShopEnv, now: f64, income: f64) {
        if self.eliminated {
            return;
        }
        if self.grant_exp {
            self.add_exp(env.data, self.exp_per_round.trunc() as i64);
        }
        if self.grant_gold {
            self.add_gold(0f64.max(income.trunc()));
        }
        if self.should_reroll && !self.full_round_disabled() {
            if !self.locked {
                self.roll(env, false, now, 0.0);
            } else {
                self.locked = false;
            }
        }
    }

    // -- experience
    pub fn exp_needed(&self, data: &ShopData) -> f64 {
        self.exp_per_level_set.unwrap_or(self.exp_needed_by_curve(data)).max(self.exp_per_level_min)
    }

    /// The same without an army effect's override.
    pub fn exp_needed_by_curve(&self, data: &ShopData) -> f64 {
        (data.exp_per_level.eval(self.level as f64) as f64 + self.exp_per_level_add).max(self.exp_per_level_min)
    }

    /// Adds experience, then the level-ups it brings.
    pub fn add_exp(&mut self, data: &ShopData, amount: i64) {
        self.exp += amount as f64;
        while self.level < self.level_max && self.exp_needed(data) > 0.0 && self.exp >= self.exp_needed(data) {
            let need = self.exp_needed(data);
            self.level += 1;
            self.exp -= need;
        }
    }

    /// Buys experience, when that is allowed.
    pub fn buy_exp(&mut self, data: &ShopData) -> bool {
        if !self.allowed(&[BUY_XP_DISABLED]) {
            return false;
        }
        if self.level == self.level_max {
            return false;
        }
        if !self.add_gold(-self.exp_cost) {
            return false;
        }
        self.add_exp(data, self.exp_per_purchase.trunc() as i64);
        true
    }

    /// The player's purchase of experience with its notice: paid, the experience and its level-ups, then OnXPPurchased.
    pub fn player_buys_exp(&mut self, env: &mut ShopEnv) -> bool {
        let cost = self.exp_cost;
        if !self.buy_exp(env.data) {
            return false;
        }
        let exp = self.exp_per_purchase;
        env.hooks.xp_purchased(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, exp, cost);
        true
    }

    // -- prices
    pub fn cost_at(&self, data: &ShopData, unit: Name, level: u32) -> f64 {
        // a unit with no row of the shop table costs 0; so does what can stand on a bench or board without a row, but for Bard's
        // Meep, which pays experience (sale_value).
        let Some(row) = data.row_of(unit) else { return 0.0 };
        // a row whose cost names no curve of the unit-cost table costs 0: such rows (summons, training dummies: curve None) all
        // have value 0
        let Some(curve) = row.cost_curve.as_deref().and_then(|c| data.unit_cost.get(c)) else { return 0.0 };
        ((row.cost_value as f32) * curve.eval(level as f64)) as f64
    }

    /// What the unit in the slot costs, its modifiers applied.
    pub fn buy_price(&self, data: &ShopData, index: usize) -> f64 {
        let slot = &self.slots[index];
        let unit = self.slot_unit(index).expect("a unit in the slot");
        let row = data.row_of(unit).unwrap();
        let level = if slot.level >= 2 { slot.level } else { 1 };
        let copies = match row.copies_to_star_up {
            Some(n) if n != 0 => n,
            _ => 3,
        };
        let mut amount = (self.cost_at(data, unit, 1) as f32) * ((copies as f32).powf((level - 1) as f32) as i64 as f32);
        for &(mode, value) in &slot.cost_modifiers {
            match mode {
                COST_OVERRIDE => amount = value as f32,
                COST_ADD => amount = value as f32 + amount,
                COST_MULTIPLY => amount = value as f32 * amount,
                _ => {}
            }
        }
        if amount >= 0.0 {
            amount as f64
        } else {
            0.0
        }
    }

    /// What the unit sells for.
    pub fn sell_price(&self, data: &ShopData, actor: UnitId) -> f64 {
        let u = &self.army.units[actor];
        let v = (self.cost_at(data, u.data, u.level) as f32) * (self.sell_multiplier as f32);
        let whole = v as i64;
        (if (whole as f32) < v { whole + 1 } else { whole }) as f64
    }

    // -- buying and selling
    fn bulk(&self, index: usize) -> bool {
        let s = &self.slots[index];
        self.army.bench_full() && s.actor.is_some() && s.cost_modifiers.is_empty() && s.level == 1
    }

    /// Buys what stands in the slot; BOUGHT, or the reason why not.
    pub fn buy(&mut self, env: &mut ShopEnv, index: usize) -> i32 {
        if self.eliminated {
            return NOT_NOW;
        }
        if index >= self.slots.len() {
            return NO_SUCH_SLOT;
        }
        if !self.disable_tags.iter().all(|t| t == SCOUTING) {
            return NOT_NOW;
        }
        if self.slots[index].purchase_blocked {
            return SLOT_BLOCKED;
        }
        if self.slots[index].actor.is_none() {
            return SLOT_EMPTY;
        }
        if self.slot_charm(index).is_some() {
            return if self.charms_bound { env.hooks.charms_buy(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, index) } else { NOT_NOW };
        }
        let unit = self.slot_unit(index).unwrap();
        let price = self.buy_price(env.data, index);
        // one copy: the room the slot's ACTOR needs at its own Level, which a script may have raised (tft-engine army_units.rs);
        // several: copies of the data at level 1
        let slot_level = self.slots[index].actor.map_or(1, |id| self.army.units[id].level);
        let mut indices = vec![index];
        if self.bulk(index) {
            for i in 0..self.slots.len() {
                if i != index && !self.slots[i].purchase_blocked && self.slot_unit(i) == Some(unit) && self.bulk(i) {
                    indices.push(i);
                }
            }
        }
        let mut answer = CANNOT_AFFORD;
        for n in 1..=indices.len() {
            let cost = ((price as f32) * (n as f32)) as f64;
            if self.gold - cost < 0.0 {
                break;
            }
            if !self.army.can_take(unit, n as i64, if n == 1 { slot_level } else { 1 }) {
                answer = BENCH_FULL;
                continue;
            }
            if !self.add_gold(-cost) {
                return PAYMENT_FAILED;
            }
            let mut granted = 0;
            for &i in &indices[..n] {
                let actor = self.slots[i].actor.take().unwrap();
                env.hooks.slot_changed(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, i);
                env.hooks.pre_granted(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, i, actor);
                // the unit in the army with its own events and the grant's (board_changed), then the purchase's; its star-up only
                // after all of them
                self.army.put_in(actor);
                granted += 1;
                env.hooks.board_changed(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand });
                env.hooks.post_granted(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, i, actor);
                env.hooks.purchased(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, i, actor);
            }
            env.hooks.settle_star_ups(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand });
            if granted > 0 {
                self.skipped.insert(unit, 0);
            }
            if granted < n {
                return if granted > 0 { PARTLY_GRANTED } else { NOTHING_GRANTED };
            }
            return BOUGHT;
        }
        answer
    }

    /// The player's own sale: refused while the shop takes no command. The planning's end sells the units over the team size
    /// through `sell`, which asks for no tag.
    pub fn player_sells(&mut self, env: &mut ShopEnv, actor: UnitId) -> bool {
        self.can_sell(actor) && self.sell(env, actor)
    }

    /// Would player_sells(actor) sell?
    pub fn can_sell(&self, actor: UnitId) -> bool {
        let u = &self.army.units[actor];
        self.open_to_player() && self.army.holds(actor) && !u.clone && !u.no_sell
    }

    /// The sale of a unit, the planning end's too.
    /// A unit with Shop.CannotBeSold (a clone's GE_Clone; `no_sell`) is not sold.
    pub fn sell(&mut self, env: &mut ShopEnv, actor: UnitId) -> bool {
        if !self.army.holds(actor) || self.army.units[actor].clone || self.army.units[actor].no_sell {
            return false;
        }
        // the sale pays in the unit's CostCurrency (sale_value: Exp for a Meep), the amount added to that attribute as the gold
        // is, after the notice and the removal
        let (price, currency) = match env.hooks.sale_value(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, actor) {
            Some((v, Currency::Exp)) => (v, Currency::Exp),
            _ => (self.sell_price(env.data, actor), Currency::Gold),
        };
        env.hooks.sold(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand }, actor, price, currency);
        self.army.remove(actor, env.pool);
        env.hooks.board_changed(self, &mut HookEnv { data: env.data, pool: &mut *env.pool, rand: &mut *env.rand });
        match currency {
            Currency::Exp => {
                self.add_exp(env.data, price as i64);
                true
            }
            Currency::Gold => self.add_gold(price),
        }
    }

    // -- what an action would do, asked without doing it (the legal actions)
    /// Would buy(index) take a unit? The same tests as `buy`, in its order, for a unit slot (a charm's slot is
    /// the charm manager's to answer: `charm_slot_open`).
    pub fn can_buy_unit(&self, data: &ShopData, index: usize) -> bool {
        if self.eliminated || index >= self.slots.len() || !self.disable_tags.iter().all(|t| t == SCOUTING) {
            return false;
        }
        if self.slots[index].purchase_blocked || self.slots[index].actor.is_none() || self.slot_charm(index).is_some() {
            return false;
        }
        let unit = self.slot_unit(index).unwrap();
        let price = self.buy_price(data, index);
        let slot_level = self.slots[index].actor.map_or(1, |id| self.army.units[id].level); // the actor's Level (buy)
        let mut copies = 1usize;
        if self.bulk(index) {
            copies += (0..self.slots.len())
                .filter(|&i| i != index && !self.slots[i].purchase_blocked && self.slot_unit(i) == Some(unit) && self.bulk(i))
                .count();
        }
        for n in 1..=copies {
            let cost = ((price as f32) * (n as f32)) as f64;
            if self.gold - cost < 0.0 {
                return false;
            }
            if self.army.can_take(unit, n as i64, if n == 1 { slot_level } else { 1 }) {
                return true;
            }
        }
        false
    }

    /// Could a charm in this slot be bought now (the slot holds one and nothing blocks the shop)? The price is the
    /// charm manager's (its gold is asked by the caller).
    pub fn charm_slot_open(&self, index: usize) -> bool {
        !self.eliminated
            && index < self.slots.len()
            && self.disable_tags.iter().all(|t| t == SCOUTING)
            && !self.slots[index].purchase_blocked
            && self.slot_charm(index).is_some()
            && self.charms_bound
    }

    /// Would try_reroll(now) roll?
    pub fn can_reroll(&self, data: &ShopData, now: f64) -> bool {
        self.allowed(&[])
            && self.reroll_disable_tags.is_empty()
            && ((self.last_reroll_time as f32) + (data.reroll_cooldown as f32)) as f64 <= (now as f32) as f64
            && self.gold - self.current_reroll_cost() >= 0.0
    }

    /// Would buy_exp() buy?
    pub fn can_buy_exp(&self) -> bool {
        self.allowed(&[BUY_XP_DISABLED]) && self.level != self.level_max && self.gold - self.exp_cost >= 0.0
    }

    /// The player's lock and a script's (SetShopLockState).
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An anvil holds a bench spot of its own: with units on 0 and 1 and an anvil on 2 the next unit stands on 3; the anvil
    /// opened, the next takes 2, before the older one.
    #[test]
    fn an_anvil_holds_its_bench_spot() {
        let data = ShopData::load_default();
        let units: Vec<Name> = data.rows.iter().filter_map(|r| r.data).take(4).collect();
        let mut a = Army::new(&data);
        let add = |a: &mut Army, k: usize| {
            let id = a.spawn(Unit::new(units[k]));
            a.put_in(id);
            a.units[id].bench_slot.unwrap()
        };
        assert_eq!((add(&mut a, 0), add(&mut a, 1)), (0, 1));
        a.add_anvil(Name::new("DA_AnvilComponent"), true);
        assert_eq!((a.anvil_slots.clone(), a.bench_room()), (vec![Some(2)], a.bench_capacity - 1));
        assert_eq!(add(&mut a, 2), 3);
        a.remove_anvil(0);
        assert_eq!(add(&mut a, 3), 2);
        assert_eq!(a.bench, [0, 1, 3, 2], "the bench in the order of its spots");
    }

    /// The round's free re-rolls go first and with the round, then its priced ones, then the lasting free ones; the counter shows
    /// the lowest kind there is.
    #[test]
    fn re_rolls_for_the_round_go_first() {
        let data = ShopData::load_default();
        let mut shop = Shop::with(&data, 5, 100.0, 0.0);
        let mut pool = Pool::new(&data);
        shop.add_free_rerolls(1, 0.0);
        shop.add_reroll_modifiers(2, 0.0, LIFETIME_ROUND);
        shop.add_reroll_modifiers(1, 1.0, LIFETIME_ROUND);
        shop.add_reroll_modifiers(0, 0.0, LIFETIME_GAME);
        let mut seen = vec![(shop.free_reroll_counter(), shop.current_reroll_cost())];
        for i in 1..=2 {
            let mut rand = || 0u32;
            assert!(shop.try_reroll(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, i as f64));
            seen.push((shop.free_reroll_counter(), shop.current_reroll_cost()));
        }
        assert_eq!(seen, [(2, 0.0), (1, 0.0), (1, 1.0)]);
        assert_eq!(shop.gold, 100.0);
        shop.round_entered();
        assert_eq!(shop.free_reroll_charges, [(REROLL_FREE, 0.0)], "the lasting one stays");
    }

    /// The thresholds by cost: 2.0 for the costs 1 to 3, 1.8 for 4 and 5, 1.1 for the five instruments; and a score of 1.9 forces
    /// a 5-cost into its cost's next slot, not a 1-cost.
    #[test]
    fn the_threshold_goes_by_the_cost() {
        let data = ShopData::load_default();
        let unit = |t: i64| data.rows.iter().find(|r| r.tier == Some(t) && !r.charm && r.weight_class == Some(WeightClass::Pool) && r.start > 0.0).and_then(|r| r.data).unwrap();
        let at = |n: Name| LuckProtection::threshold(&data, n);
        assert_eq!((1..=5).map(|t| at(unit(t))).collect::<Vec<_>>(), [2.0, 2.0, 2.0, 1.7999999523162842, 1.7999999523162842]);
        assert_eq!(data.luck_threshold_overrides.len(), 5);
        assert!(data.luck_threshold_overrides.keys().all(|&k| data.row_of(k).is_some() && at(k) == 1.100000023841858));
        for (tier, forced) in [(1, false), (5, true)] {
            let mut shop = Shop::with(&data, 10, 0.0, 0.0);
            shop.luck.as_mut().unwrap().ev = vec![(unit(tier), 1.9)];
            shop.slots[0].contexts.push((SlotContext::Shop { tier: tier as u32 }, LIFETIME_ROLL, 1));
            let mut pool = Pool::new(&data);
            let mut rand = || 0u32;
            shop.fill(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, 0, false);
            assert_eq!(shop.luck.as_ref().unwrap().forced_this_roll.contains(&unit(tier)), forced, "cost {tier}");
        }
    }

    /// A unit that shows up at a score of 1.9 goes on from 0.5, in two slots from 0, at 1.2 from 0; one with a threshold of its
    /// own (an instrument) from 0; with the switch off always from 0.
    #[test]
    fn a_shown_units_score_is_cut_by_a_fixed_amount() {
        let mut data = ShopData::load_default();
        let one = data.rows.iter().find(|r| r.tier == Some(1)).and_then(|r| r.data).unwrap();
        let own = *data.luck_threshold_overrides.keys().next().expect("the instruments have a threshold of their own");
        let settled = |data: &ShopData, unit: Name, score: f64, slots: usize| {
            let mut shop = Shop::new(data);
            shop.luck.as_mut().unwrap().ev = vec![(unit, score)];
            for i in 0..slots {
                shop.luck_settle(data, i, Some(unit));
            }
            shop.luck.unwrap().ev[0].1
        };
        assert_eq!(settled(&data, one, 1.9, 1), 1.9 - 1.399999976158142);
        assert_eq!(settled(&data, one, 1.9, 2), 0.0);
        assert_eq!(settled(&data, one, 1.2, 1), 0.0);
        assert_eq!(settled(&data, own, 1.9, 1), 0.0);
        data.luck_flat_reduction = false;
        assert_eq!(settled(&data, one, 1.9, 1), 0.0);
    }

    /// A training dummy (DA_TrainingDummy: a champion row with cost curve None, value 0) sells for 0 and gives its copy back.
    #[test]
    fn a_unit_with_no_cost_curve_sells_for_nothing() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 3, 5.0, 0.0);
        let dummy = Name::new("DA_TrainingDummy");
        let id = shop.army.spawn(Unit::new(dummy));
        shop.army.units[id].set_pool_count(&mut pool, 1);
        shop.army.take(id, &mut pool);
        assert_eq!(shop.sell_price(&data, id), 0.0);
        let mut rand = || 0u32;
        assert!(shop.sell(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, id));
        assert_eq!(shop.gold, 5.0);
        assert_eq!(pool.delta.get(&dummy).copied().unwrap_or(0), 0);
        assert!(shop.army.listed().is_empty());
    }

    /// A unit with no row of the shop table (DA_GoldenEggCharacter here) has cost 0 and can be sold.
    #[test]
    fn a_unit_outside_the_shop_table_sells_for_nothing() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 3, 5.0, 0.0);
        let egg = Name::new("DA_GoldenEggCharacter");
        assert!(data.row_of(egg).is_none());
        let id = shop.army.spawn(Unit::new(egg));
        shop.army.take(id, &mut pool);
        assert_eq!(shop.cost_at(&data, egg, 2), 0.0);
        assert_eq!(shop.sell_price(&data, id), 0.0);
        let mut rand = || 0u32;
        assert!(shop.sell(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, id));
        assert_eq!(shop.gold, 5.0);
        assert!(shop.army.listed().is_empty());
    }

    /// Inferno's lucky slot (GA_Inferno_LuckyShops): a TFTShopContext with ShopTier and an include filter on one slot for one
    /// roll (lifetime Roll, count 1). The slot gets the unit although the level rolls no such tier (the slot's context replaces
    /// the shop's own), the roll still draws its tier, and both entries are gone after the roll.
    #[test]
    fn a_lucky_slot_forces_its_tier_and_unit_for_one_roll() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 1, 0.0, 0.0);
        let three = data.rows.iter().find(|r| r.tier == Some(3) && r.weight_class == Some(WeightClass::Pool)).and_then(|r| r.data).unwrap();
        assert_eq!(shop.highest_tier_possible(&data), 1);
        let list = std::sync::Arc::new(std::sync::Mutex::new(vec![three]));
        assert!(shop.add_slot_filters(0, vec![Filter::Include(list.clone())], LIFETIME_ROLL, 1));
        assert!(shop.add_slot_context(0, SlotContext::Shop { tier: 3 }, LIFETIME_ROLL, 1));
        assert!(!shop.add_slot_context(9, SlotContext::Shop { tier: 3 }, LIFETIME_ROLL, 1));
        let mut rand = || 0u32;
        shop.roll(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, false, 0.0, 0.0);
        assert_eq!(shop.slot_unit(0), Some(three));
        assert!(shop.slots[0].extra_filters.is_empty() && shop.slots[0].contexts.is_empty());
        // the roll's forced tier stays known after its one-roll context left (the checks read it)
        assert_eq!(shop.slots[0].roll_tiers, (Some(3), 0));
        for i in 1..shop.slots.len() {
            assert_eq!(shop.slot_unit(i).and_then(|u| data.row_of(u)).and_then(|r| r.tier), Some(1));
            assert_eq!(shop.slots[i].roll_tiers, (None, 0));
        }
        // the next roll: the slot is an ordinary one again
        list.lock().unwrap().clear();
        let mut rand = || 0u32;
        shop.roll(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, false, 1.0, 0.0);
        assert_eq!(shop.slot_unit(0).and_then(|u| data.row_of(u)).and_then(|r| r.tier), Some(1));
        assert_eq!(shop.slots[0].roll_tiers, (None, 0));
    }

    /// Extra luck (Steer): with no redraws the shops and the random numbers drawn are the plain shop's; with redraws the wanted
    /// champion comes more often, never one the pool has none of or the level's odds exclude; once its copies are held it is
    /// wanted no more.
    #[test]
    fn a_steered_shop_redraws_within_the_games_odds() {
        let data = ShopData::load_default();
        let of_tier = |t: i64| data.rows.iter().filter(move |r| r.tier == Some(t) && r.weight_class == Some(WeightClass::Pool) && !r.disabled && r.filters.is_empty()).filter_map(|r| r.data).next().unwrap();
        let (one, five) = (of_tier(1), of_tier(5));
        let play = |steer: Option<Steer>, empty: bool, own: i64| -> (Vec<Name>, u32) {
            let mut pool = Pool::new(&data);
            if empty {
                pool.add_delta(one, -pool.start.get(&one).copied().unwrap_or(0) as i64);
            }
            let mut shop = Shop::with(&data, 3, 0.0, 0.0);
            shop.steer = steer;
            for _ in 0..own {
                let id = shop.army.spawn(Unit::new(one));
                shop.army.board.push(id);
            }
            let mut n = 0u32;
            let mut state = 12345u64;
            let mut seen = Vec::new();
            for i in 0..400 {
                let mut rand = || {
                    n += 1;
                    state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (state >> 33) as u32
                };
                shop.roll(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, false, i as f64, 0.0);
                seen.extend(shop.shown());
            }
            (seen, n)
        };
        let steer = |redraws: f64| Some(Steer { units: vec![(one, 9), (five, 9)], items: Vec::new(), shop_redraws: redraws, loot_redraws: 0.0, from: (1, 1), on: true, augment: None });
        let count = |v: &[Name]| v.iter().filter(|&&u| u == one).count();
        let plain = play(None, false, 0);
        assert_eq!(play(steer(0.0), false, 0), plain);
        assert_eq!(play(steer(2.0).map(|s| Steer { on: false, ..s }), false, 0), plain, "the luck has not begun");
        let (lucky, twice) = (play(steer(1.0), false, 0).0, play(steer(2.0), false, 0).0);
        assert!(count(&lucky) as f64 > 1.5 * count(&plain.0) as f64 && count(&twice) > count(&lucky), "{} {} {}", count(&plain.0), count(&lucky), count(&twice));
        assert!(!twice.contains(&five), "a level 3 shop has no 5-cost");
        assert_eq!(count(&play(steer(2.0), true, 0).0), 0, "the pool has none left");
        let full = play(steer(2.0), false, 9).0;
        assert!(count(&full) < count(&lucky), "nine copies held: no more wanted");
    }

    /// RestoreActorInShopOrReroll: the unit comes back only through a pick of the slot's table restricted to it, under a shop
    /// context of its own tier: one draw when it can be picked; refused (the caller rerolls the slot) when its pool is empty,
    /// when it is not in the shop's table (no draw), or when the slot's own TFTShopContext names another tier.
    /// TFTUnlockDataTableFilter: with the unlock system on, a champion that is not unlockable passes (it is always unlocked), an
    /// unlockable one only once unlocked.
    #[test]
    fn the_unlock_filter_passes_what_is_not_unlockable() {
        let data = ShopData::load_default();
        let rows: Vec<&Row> = data.rows.iter().filter(|r| r.tier == Some(1) && r.weight_class == Some(WeightClass::Pool)).collect();
        let (plain, locked) = (rows[0], rows[1]);
        let mut army = Army::new(&data);
        army.unlocks_on = true;
        army.unlockable.insert(locked.data.unwrap());
        let filters = vec![Filter::Unlock];
        let mut ctx = PickContext::new(&data.rows, &filters);
        ctx.army = Some(&army);
        assert!(Filter::Unlock.passes(&ctx, plain), "a champion that is not unlockable is unlocked");
        assert!(!Filter::Unlock.passes(&ctx, locked), "an unlockable champion waits for its unlock");
        let mut army2 = army.clone();
        army2.unlocked.insert(locked.data.unwrap());
        ctx.army = Some(&army2);
        assert!(Filter::Unlock.passes(&ctx, locked));
        // a shop roll at level 1 fills every slot with the unlock system on and nothing unlocked
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 1, 0.0, 0.0);
        shop.army.unlocks_on = true;
        shop.army.unlockable.insert(locked.data.unwrap());
        let mut x = 7u32;
        let mut rand = || {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            x
        };
        shop.roll(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, false, 0.0, 0.0);
        assert!(shop.slots.iter().all(|s| s.actor.is_some()), "every slot filled");
    }

    /// TFTUnlockDataTableFilter with no army in its context: an unlockable data is refused, whoever has unlocked it; any other
    /// passes. The data noted here is made up, so the process-wide list other tests read holds no real champion from this test.
    #[test]
    fn the_unlock_filter_with_no_army_refuses_unlockable_datas() {
        let data = ShopData::load_default();
        let plain = data.rows.iter().find(|r| r.data.is_some_and(|d| !data_unlockable(d))).unwrap();
        let mut locked = plain.clone();
        locked.data = Some(Name::new("DA_TestOnly_Unlockable19"));
        note_data_unlockable(locked.data.unwrap());
        let filters = vec![Filter::Unlock];
        let ctx = PickContext::new(&data.rows, &filters);
        assert!(ctx.army.is_none());
        assert!(Filter::Unlock.passes(&ctx, plain), "not unlockable: passes");
        assert!(!Filter::Unlock.passes(&ctx, &locked), "unlockable, no army: refused");
    }

    #[test]
    fn a_restored_unit_must_pass_the_slots_pick() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 1, 0.0, 0.0);
        let one = data.rows.iter().find(|r| r.tier == Some(1) && r.weight_class == Some(WeightClass::Pool)).and_then(|r| r.data).unwrap();
        let draws = std::cell::Cell::new(0);
        let mut rand = || {
            draws.set(draws.get() + 1);
            0u32
        };
        assert!(shop.restore_pick(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, 0, one));
        assert_eq!(draws.get(), 1, "one weighted draw");
        // every copy taken: weight 0, nothing picked, no draw
        let left = pool.count(one);
        pool.add_delta(one, -left);
        draws.set(0);
        let mut rand = || {
            draws.set(draws.get() + 1);
            0u32
        };
        assert!(!shop.restore_pick(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, 0, one));
        assert_eq!(draws.get(), 0);
        pool.add_delta(one, left);
        // not a row of the shop's table
        let mut rand = || 0u32;
        assert!(!shop.restore_pick(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, 0, Name::new("DA_GoldenEggCharacter")));
        // the slot's own shop context of another tier replaces the unit's
        assert!(shop.add_slot_context(0, SlotContext::Shop { tier: 3 }, LIFETIME_ROLL, 1));
        let mut rand = || 0u32;
        assert!(!shop.restore_pick(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, 0, one));
        // an index outside the slots
        let mut rand = || 0u32;
        assert!(!shop.restore_pick(&mut ShopEnv { data: &data, pool: &mut pool, rand: &mut rand, hooks: &mut NoHooks }, 99, one));
    }

    /// A unit the army got with no pool component (tft-engine charms_match.rs army_placed: a clone, a unit a script spawned and
    /// handed to the army with AddActor) has no pool count to set, so the pool never moves for it.
    #[test]
    fn a_unit_with_no_pool_component_never_moves_the_pool() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 3, 0.0, 0.0);
        let name = data.rows.iter().find(|r| r.tier == Some(1) && r.weight_class == Some(WeightClass::Pool)).and_then(|r| r.data).unwrap();
        let mut u = Unit::new(name);
        u.no_pool = true;
        let id = shop.army.spawn(u);
        shop.army.units[id].set_pool_count(&mut pool, 3);
        assert_eq!(shop.army.units[id].pool_count, 0);
        assert_eq!(shop.army.units[id].pool_unit, None);
        assert_eq!(pool.delta.get(&name).copied().unwrap_or(0), 0);
        shop.army.take(id, &mut pool);
        shop.army.remove(id, &mut pool);
        assert_eq!(pool.delta.get(&name).copied().unwrap_or(0), 0, "leaving gives back no copy it never took");
    }

    /// The star-up candidate test: an actor with Champion.IsIneligibleForStarUp is no candidate wherever it stands. Ionic Spark's
    /// fans stand off the grid (as a full bench's overflow does) with that tag from their data: three of one data at one star
    /// never merge, and three ordinary copies there do.
    #[test]
    fn off_grid_units_without_star_up_never_merge() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 3, 0.0, 0.0);
        let name = data.rows.iter().find(|r| r.tier == Some(1) && r.weight_class == Some(WeightClass::Pool)).and_then(|r| r.data).unwrap();
        for _ in 0..3 {
            let mut u = Unit::new(name);
            u.no_pool = true;
            u.no_star_up = true;
            let id = shop.army.spawn(u);
            shop.army.off_grid.push(id);
        }
        assert!(!shop.army.star_ups(&mut pool), "props off the grid are no candidates");
        assert_eq!(shop.army.off_grid.len(), 3);
        assert!(shop.army.listed().iter().all(|&u| shop.army.units[u].level == 1));
        // without the tag, one of them on the bench (a placed survivor: only an unplaced one is asked whether it fits) takes two
        // off the grid
        let off = shop.army.off_grid.clone();
        for &u in &off {
            shop.army.units[u].no_star_up = false;
        }
        shop.army.off_grid.retain(|&u| u != off[0]);
        shop.army.bench_add(off[0], None);
        assert!(shop.army.star_ups(&mut pool));
        assert_eq!(shop.army.off_grid.len(), 0);
        assert_eq!(shop.army.bench, vec![off[0]]);
        assert_eq!(shop.army.units[off[0]].level, 2);
    }

    /// The candidate test's phase gate (Match::army_phase sets the flags): a board unit is a candidate only in the planning
    /// (phase 5), a bench unit in any phase but 3 and 4. So two copies given after a fight with a third on the board stay 1-stars
    /// until the next planning.
    #[test]
    fn star_up_candidates_follow_the_phase() {
        let data = ShopData::load_default();
        let mut pool = Pool::new(&data);
        let mut shop = Shop::with(&data, 3, 0.0, 0.0);
        let name = data.rows.iter().find(|r| r.tier == Some(1) && r.weight_class == Some(WeightClass::Pool)).and_then(|r| r.data).unwrap();
        let mut ids = Vec::new();
        for _ in 0..3 {
            let mut u = Unit::new(name);
            u.no_pool = true;
            ids.push(shop.army.spawn(u));
        }
        shop.army.units[ids[0]].coord = Some((0, 0));
        shop.army.board.push(ids[0]);
        shop.army.bench_add(ids[1], None);
        shop.army.bench_add(ids[2], None);
        // the combat's phases: the board copy is no candidate, two bench copies are not enough
        shop.army.planning = false;
        assert!(!shop.army.star_ups(&mut pool), "a board unit merged outside the planning");
        // phase 3 or 4: no bench candidate either
        shop.army.bench_merge = false;
        shop.army.planning = true;
        assert!(!shop.army.star_ups(&mut pool), "bench units merged in phase 3 / 4");
        // the planning: all three
        shop.army.bench_merge = true;
        assert!(shop.army.star_ups(&mut pool));
        assert_eq!(shop.army.listed().len(), 1);
        assert_eq!(shop.army.units[shop.army.listed()[0]].level, 2);
    }
}
