//! Encounters: what round 1-1 sets for the whole match: one TFTEncounterData drawn from the encounters table at 1-1,
//! its effects and its abilities' scripts applied to the match frame; the numbers come from the set's encounter data
//! file and the champion tables from the shop table's includes. With an encounter every player also gets its first
//! champion at 1-1.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use tft_rng::Rand;

use crate::frame::{Match, Round};
use crate::shop::{pick, Filter, PickContext, Row, ShopContext, Unit, WeightClass, NORMAL, UNIQUE};
use crate::Name;

pub fn default_data_path() -> std::path::PathBuf {
    crate::data_file("encounters")
}

/// The rows of one data table as the shop data file writes them (own rows only).
pub fn table_rows(table: &Value) -> Vec<Row> {
    let filters: Vec<Filter> = table["filters"].as_array().map(|a| a.iter().map(Filter::from_json).collect()).unwrap_or_default();
    let mut out = Vec::new();
    for r in table["rows"].as_array().unwrap() {
        let w = r.get("weight").filter(|w| !w.is_null());
        let wclass = w.and_then(|w| w.get("class")).and_then(Value::as_str).map(|c| match c {
            "TFTShopPoolTableWeightCalculation" => WeightClass::Pool,
            "TFTDefaultWeightCalculation" => WeightClass::Default,
            _ => WeightClass::Other,
        });
        let start = w.and_then(|w| w.get("StartingPoolCount").or_else(|| w.get("Weight"))).and_then(Value::as_f64).unwrap_or(0.0);
        let cost = r.get("cost").filter(|c| !c.is_null());
        out.push(Row {
            charm: false,
            data: r["data"].as_str().map(Name::new),
            tier: r.get("tier").and_then(Value::as_i64),
            weight_class: wclass,
            start,
            disabled: w.and_then(|w| w.get("bDisabled")).and_then(Value::as_bool).unwrap_or(false),
            pick_count: r.get("pick_count").and_then(Value::as_i64).unwrap_or(1),
            filters: r.get("filters").and_then(Value::as_array).map(|a| a.iter().map(Filter::from_json).collect()).unwrap_or_default(),
            table_filters: filters.clone(),
            cost_curve: cost.and_then(|c| c.get("curve")).and_then(Value::as_str).map(str::to_owned),
            cost_value: cost.and_then(|c| c.get("value")).and_then(Value::as_f64).unwrap_or(1.0),
            copies_to_star_up: r.get("copies_to_star_up").and_then(Value::as_i64),
            modifiers: Vec::new(),
        });
    }
    out
}

/// The encounter data, and the champion tables the encounters pick from.
pub struct EncounterData {
    pub raw: Value,
    pub rows: Vec<(Name, f64, i64)>,
    pub bounds: Vec<(String, (u32, u32), (u32, u32))>,
    pub encounters: serde_json::Map<String, Value>,
    pub augment_rounds: usize,
    pub gold_scale: Vec<(f64, f64)>,
    /// (emblem, its trait is an origin, a class)
    pub emblems: Vec<(Name, bool, bool)>,
    pub tables: HashMap<String, Vec<Row>>,
    /// a visitor GrantLoot chrono's SpawnLoot moment from its start (s), by chrono name (encounter_loot_chronos.json
    /// beside the encounter data; empty when there is none)
    pub loot_chronos: HashMap<String, f64>,
}

/// GA_StimmyEncounter_C waits this many seconds of the Planning phase (5), then sends its payload to the visitor
pub const STIMMY_WAIT: f64 = 4.0;

/// GA_Encounter_GoldSubscription_C pays from the stage after this one on
pub const GOLD_SUBSCRIPTION_AFTER_STAGE: u32 = 1;

/// GA_Encounter_SuperStar_C waits for this many combat rounds, monsters' included, counted at CombatDeparture, and
/// repeats in the Planning
pub const SUPERSTAR_ROUND_DELAY: i64 = 3;

/// encounter_loot_chronos.json: SpawnLoot = PhaseDurations.Default x PlayPoint.RelativeOffset
fn loot_chronos(path: &Path) -> HashMap<String, f64> {
    let Some(text) = path.parent().and_then(|d| fs::read_to_string(d.join("encounter_loot_chronos.json")).ok()) else { return HashMap::new() };
    let v: Value = serde_json::from_str(&text).expect("encounter_loot_chronos.json");
    v["chronos"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, c)| (k.clone(), c["phase_seconds"].as_f64().unwrap() * c["spawn_loot_offset"].as_f64().unwrap()))
        .collect()
}

impl EncounterData {
    /// The default data, read once a process and shared.
    pub fn shared() -> Arc<EncounterData> {
        static D: std::sync::OnceLock<Arc<EncounterData>> = std::sync::OnceLock::new();
        D.get_or_init(|| Arc::new(EncounterData::load_default())).clone()
    }

    pub fn load_default() -> EncounterData {
        EncounterData::load(&default_data_path(), &crate::shop::default_data_path())
    }

    pub fn load(path: &Path, shop_path: &Path) -> EncounterData {
        let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let d: Value = serde_json::from_str(&text).expect("encounters json");
        let shop_text = fs::read_to_string(shop_path).unwrap_or_else(|e| panic!("{}: {e}", shop_path.display()));
        let shop: Value = serde_json::from_str(&shop_text).expect("shop json");
        let pair = |v: &Value| (v[0].as_u64().unwrap() as u32, v[1].as_u64().unwrap() as u32);
        EncounterData {
            rows: d["table"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (Name::new(r["data"].as_str().unwrap()), r["weight"].as_f64().unwrap(), r.get("pick_count").and_then(Value::as_i64).unwrap_or(1)))
                .collect(),
            bounds: d["table"]["round_bounds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| (b["tag"].as_str().unwrap().to_owned(), pair(&b["start"]), pair(&b["end"])))
                .collect(),
            encounters: d["encounters"].as_object().unwrap().clone(),
            augment_rounds: d["augment_rounds"]["count"].as_u64().unwrap() as usize,
            gold_scale: d["gold_subscription"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (r["probability"].as_f64().unwrap(), r["gold_scalar"].as_f64().unwrap()))
                .collect(),
            emblems: d["emblems"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| (Name::new(e["data"].as_str().unwrap()), e["origin"].as_bool().unwrap(), e["class"].as_bool().unwrap()))
                .collect(),
            loot_chronos: loot_chronos(path),
            tables: shop["table"]["includes"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap().to_owned(), table_rows(t))).collect(),
            raw: d,
        }
    }

    pub fn script(&self, cls: &str) -> &Value {
        &self.raw["scripts"][cls]
    }

    /// What the encounter's effects add to every army's ExpPerLevel.
    pub fn exp_per_level_add(&self, name: &str) -> f64 {
        let mut total = 0.0;
        for e in self.encounters[name]["effects"].as_array().into_iter().flatten() {
            for m in self.raw["effects"][e.as_str().unwrap()]["all_armies_modifiers"].as_array().into_iter().flatten() {
                if m["attribute"].as_str() == Some("ExpPerLevel") && m["op"].as_i64() == Some(0) {
                    total += m["value"].as_f64().unwrap();
                }
            }
        }
        total
    }
}

fn round_index_of(m: &Match, stage: u32, number: u32) -> i64 {
    m.rules.rounds.iter().find(|r| r.stage == stage && r.number == number).map_or(-1, |r| r.index as i64)
}

/// The round filter of the table: a bound whose first round the match has and whose tag is among the data's tags (own
/// or parent) lets it pass when the round is at or past its first round and either at or before its last round or the
/// stage is at or below the last round's stage.
pub fn passes_round_filter(data: &EncounterData, m: &Match, name: &str, stage: u32, number: u32) -> bool {
    let enc = &data.encounters[name];
    let mut tags: Vec<&str> = enc["tags"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    tags.extend(enc["parent_tags"].as_array().into_iter().flatten().filter_map(Value::as_str));
    // Set 19: DA_19_EncountersTable has no filters and its rows none: the pick filters nothing, every row passes
    if data.bounds.is_empty() {
        return true;
    }
    let now = round_index_of(m, stage, number);
    for (tag, first, last) in &data.bounds {
        let start = round_index_of(m, first.0, first.1);
        let end = round_index_of(m, last.0, last.1);
        if start == -1 || !tags.contains(&tag.as_str()) {
            continue;
        }
        if start <= now && (now <= end || stage <= last.0) {
            return true;
        }
    }
    false
}

/// One pick (NORMAL, 1) from the encounters table at the given round.
pub fn draw(data: &EncounterData, m: &mut Match, stage: u32, number: u32) -> Option<Name> {
    let mut passing = Vec::new();
    for &(n, w, c) in &data.rows {
        if passes_round_filter(data, m, n.as_str(), stage, number) {
            passing.push((n, w, c));
        }
    }
    let rows: Vec<Row> = passing
        .into_iter()
        .map(|(n, w, c)| Row {
            charm: false,
            data: Some(n),
            tier: None,
            weight_class: Some(WeightClass::Default),
            start: w,
            disabled: false,
            pick_count: c,
            filters: Vec::new(),
            table_filters: Vec::new(),
            cost_curve: None,
            cost_value: 1.0,
            copies_to_star_up: None,
            modifiers: Vec::new(),
        })
        .collect();
    let mut ctx = PickContext::new(&rows, &[]);
    ctx.strategy = NORMAL;
    ctx.count = 1;
    let got = pick(&mut ctx, &mut *m.rand);
    got.first().copied()
}

/// FMath::RandHelper: a whole number in 0 .. n-1 (the product in single precision).
pub fn rand_helper(rand: &mut dyn Rand, n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    ((rand.frand() * n as f32) as i64).min(n - 1)
}

/// KismetArrayLibrary::Array_Shuffle: for i = 0 .. n - 1, the last item too, one rand() each: item i swaps with i +
/// RandHelper(n - i) when that is not i. So n draws (a one-item list draws one).
pub fn shuffle(rand: &mut dyn Rand, items: &mut [Name]) {
    let n = items.len() as i64;
    for i in 0..n {
        tft_rng::tape::say("Array_Shuffle", String::new);
        let j = i + rand_helper(rand, n - i);
        if i != j {
            items.swap(i as usize, j as usize);
        }
    }
}

struct EmblemPools {
    all: Vec<Name>,
    origin: Vec<Name>,
    class: Vec<Name>,
}

/// One match's encounter.
pub struct Encounters {
    pub data: Arc<EncounterData>,
    /// None: drawn at 1-1; Some: this one
    pub choice: Option<String>,
    /// the opening encounter already drawn (Match::draw_opening_encounter; the inner None: the table had none)
    pub opening: Option<Option<String>>,
    pub name: Option<String>,
    pub abilities: Vec<String>,
    pub augment_tiers: Vec<Option<String>>,
    /// player number -> extra augment re-rolls
    pub augment_rerolls: BTreeMap<u32, i64>,
    /// player number -> anvils given (TFTArmoryKeyData)
    pub armory_keys: BTreeMap<u32, Vec<String>>,
    /// player number -> anvils with no bench room (see grant_key)
    pub not_given: BTreeMap<u32, Vec<String>>,
    pub augment_excluded_tags: Vec<String>,
    pub final_showdown_done: bool,
    emblems_waiting: bool,
    emblem_pools: Option<EmblemPools>,
    /// Set 19 GA_Encounter_SuperStar_C: (player, the champion granted at 1-1) in grant order, and its count of combat
    /// rounds ended since the last copies, monsters' too
    superstar: Vec<(usize, Name)>,
    superstar_count: i64,
    /// Set 19 GA_Encounter_EmblemEnsemble_C: each player draws from his own shuffled copies of the pools
    emblems_per_player: bool,
    /// Set 19 GA_5CostEncounter_C: (player, champion, its recommended item) and (stage, round, star level) of the
    /// grant
    five_cost: Vec<(usize, Name, Option<Name>)>,
    five_cost_round: Option<(u32, u32, u32)>,
    /// loot the engine opens (it reads the image's tables; MatchHooks::encounter_loot drains this)
    pub loot_due: Vec<LootDue>,
    /// Set 19 GA_Encounter_SummonBoardVistorAtRounds_C: ((stage, round), its LootTableToGrant, its Orbvariant)
    visitor_rounds: Vec<((u32, u32), String, Option<String>)>,
    /// Set 19 GA_StimmyEncounter_C: HealthThreshold, the loot picked at 1-1 (the engine's answer to
    /// LootDue::StimmyPick), the visitor's Orbvariant
    stimmy: Option<f64>,
    pub stimmy_loot: Option<String>,
    stimmy_orb: Option<String>,
    /// the visitor ability's TimeBeforeSummonOnRounds and its chrono's SpawnLoot moment (LootDue::Table's at)
    visitor_wait: f64,
    visitor_spawn: f64,
}

/// A loot the match cannot open itself (the tables are in the engine's image).
#[derive(Clone, Debug)]
pub enum LootDue {
    /// GrantLoot: PickFromDataTable(table, All, 99), each pick spawned for the player's army in the orb; `at`: when,
    /// in seconds into the Planning phase: the summon wait (the visitor's TimeBeforeSummonOnRounds) + the visitor's
    /// GrantLoot chrono's SpawnLoot (WhenToSpawnLoot 2). A timer of the match's world (tft-engine charms_match.rs
    /// encounter_loot).
    Table { player: usize, table: String, orb: Option<String>, at: f64 },
    /// GA_StimmyEncounter_C in a Planning phase: `wait` seconds into it every army with Health at `health` or less that has not
    /// been given yet gets the payload, whose visitor gives the loot `spawn` seconds later (as Table)
    Stimmy { health: f64, table: String, orb: Option<String>, wait: f64, spawn: f64 },
    /// GA_StimmyEncounter_C's start: PickDataTableResultFromDataTable(table, Normal, 1)[0], then the same on that:
    /// the loot every player may get (Encounters::stimmy_loot)
    StimmyPick { table: String },
    /// SpawnGoldCoins for the player's army as the Planning phase begins (GA_Encounter_GoldSubscription_C): the coins
    /// come one by one in the match's world (tft-engine charms_match.rs coins_come)
    Coins { player: usize, gold: f64 },
}

/// An ability's value: the encounter data's Parameters (a name with its spaces as '_') over the class defaults.
fn ability_value<'a>(a: &'a Value, key: &str) -> &'a Value {
    let p = &a["params"];
    for k in [key.to_owned(), key.replace(' ', "_")] {
        if let Some(v) = p.get(&k) {
            return v;
        }
    }
    &a["defaults"][key]
}

fn filters_of(v: &Value) -> Vec<Filter> {
    v.as_array().into_iter().flatten().filter(|f| !f.is_null()).map(Filter::from_json).collect()
}

impl Encounters {
    /// The encounter setting: "draw" or an encounter's name.
    pub fn new(data: Arc<EncounterData>, choice: &str) -> Encounters {
        let choice = if choice == "draw" {
            None
        } else {
            assert!(data.encounters.contains_key(choice), "no encounter {choice}");
            Some(choice.to_owned())
        };
        let n = data.augment_rounds;
        Encounters {
            data,
            choice,
            opening: None,
            name: None,
            abilities: Vec::new(),
            augment_tiers: vec![None; n],
            augment_rerolls: BTreeMap::new(),
            armory_keys: BTreeMap::new(),
            not_given: BTreeMap::new(),
            augment_excluded_tags: Vec::new(),
            final_showdown_done: false,
            emblems_waiting: false,
            emblem_pools: None,
            superstar: Vec::new(),
            superstar_count: 0,
            emblems_per_player: false,
            five_cost: Vec::new(),
            five_cost_round: None,
            loot_due: Vec::new(),
            visitor_rounds: Vec::new(),
            stimmy: None,
            stimmy_loot: None,
            stimmy_orb: None,
            visitor_wait: 0.0,
            visitor_spawn: 0.0,
        }
    }

    /// PickFromDataTable(GetRecommendedItems(champion), Normal, count, the exclude-items filter): the table's rows
    /// (weight 1 each) less the excluded, drawn as shop.rs pick draws. The filter fails an item row that is in
    /// ItemsToExclude or in the pick's own list of excluded items (this pick has none). No table: no draw.
    fn recommended_item(&self, m: &mut Match, champ: Name, count: i64, excluded: &[Name]) -> Option<Name> {
        let rows: Vec<Row> = self.data.raw["recommended_items"][champ.as_str()]["rows"]
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(|d| Row {
            charm: false,
                data: Some(Name::new(d)),
                tier: None,
                weight_class: None,
                start: 0.0,
                disabled: false,
                pick_count: 1,
                filters: Vec::new(),
                table_filters: Vec::new(),
                cost_curve: None,
                cost_value: 1.0,
                copies_to_star_up: None,
                modifiers: Vec::new(),
            })
            .collect();
        let mut ctx = PickContext::new(&rows, &[]);
        ctx.strategy = NORMAL;
        ctx.count = count;
        ctx.exclude = excluded.to_vec();
        pick(&mut ctx, &mut *m.rand).into_iter().next()
    }

    /// The 5-cost encounter's Planning listener (see activate19): at its round each player's champion and item.
    fn five_cost_unlock(&mut self, m: &mut Match, r: &Round) {
        let Some((stage, round, level)) = self.five_cost_round else { return };
        if r.index as i64 != round_index_of(m, stage, round) {
            return;
        }
        self.five_cost_round = None;
        for (p, champ, item) in std::mem::take(&mut self.five_cost) {
            // an eliminated player's army takes the grant like any other: its copy leaves the shared pool, and the
            // unit plays no part any more
            if m.players[p].health <= 0.0 {
                m.pool.add_delta(champ, -1);
                continue;
            }
            // the script's GrantContentToArmy, SetActorLevel(1), GrantItem(the item, its CreatedActor, no destroy on
            // a failed equip) run in one frame; the star-up settle comes after them and after the shop's planning
            // grant, at the phase's change (Match::begin_round), so the item is on the new unit before any merge, and
            // the merge moves it (merge_items). GrantItem: an owner that is gone or being destroyed, or one that
            // cannot equip the item, gets nothing (no item made).
            let Some(u) = grant_overflow(m, p, champ) else { continue };
            set_level(m, p, u, level);
            if let Some(item) = item {
                let army = &mut m.players[p].shop.army;
                if army.units[u].items.len() < 3 {
                    army.units[u].items.push(item);
                    // counted when it is equipped
                    army.items_by_match += 1;
                }
            }
        }
    }

    // -- 1-1
    pub fn round_entered(&mut self, m: &mut Match, r: &Round) {
        if r.kind != "Encounter" || self.name.is_some() {
            return;
        }
        // The first champions come first (GA_InitializeRandomArmy, before the first phase), then the encounter's
        // abilities on Round.Event.DraftArrival, at 1-1's first phase, all but the 5-cost encounter's:
        // GA_5CostEncounter_C starts at its grant and shows its champions one tick later. The encounter is drawn
        // before all of this (Match::draw_opening_encounter); no draw uses the other's result.
        self.starting_units(m);
        let data = self.data.clone();
        self.name = match &self.choice {
            None => self.opening.take().unwrap_or_else(|| draw(&data, m, r.stage, r.number).map(|n| n.as_str().to_owned())),
            Some(c) => Some(c.clone()),
        };
        let Some(name) = self.name.clone() else { return };
        self.begin(m, &name);
    }

    /// The encounter `name` begins: its spawn filters, its experience rule and every ability activated (each starts
    /// on Round.Event.DraftArrival, GA_5CostEncounter_C at its grant), what they hand out at once and what they keep
    /// for later rounds (the emblem pools, the augment tiers and re-rolls, the visitor rounds, ...).
    pub fn begin(&mut self, m: &mut Match, name: &str) {
        let data = self.data.clone();
        self.name = Some(name.to_owned());
        let enc = &data.encounters[name];
        for f in enc["filters_on_spawn"].as_array().into_iter().flatten() {
            for t in f["ExcludedTags"].as_array().into_iter().flatten() {
                self.augment_excluded_tags.push(t.as_str().unwrap().to_owned());
            }
        }
        let add = data.exp_per_level_add(name);
        if add != 0.0 {
            for p in m.players.iter_mut() {
                p.shop.exp_per_level_add += add;
            }
        }
        for a in enc["abilities"].as_array().into_iter().flatten() {
            let cls = a["class"].as_str().unwrap();
            if !self.activate19(m, cls, a) {
                self.activate(m, cls, &a["params"]);
            }
        }
    }

    /// GA_InitializeRandomArmy: for every player in order one pick of the 1-cost champions, granted.
    fn starting_units(&mut self, m: &mut Match) {
        let data = self.data.clone();
        let s = &data.raw["starting"];
        let mut rows = data.tables[s["table"].as_str().unwrap()].clone();
        // Set 19: the pick's own TFTShopTierDataTableFilter (RestrictToTiers [1]): only rows of those tiers
        let tiers: Vec<u32> = s["filters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["class"].as_str() == Some("TFTShopTierDataTableFilter"))
            .flat_map(|f| f["RestrictToTiers"].as_array().into_iter().flatten().filter_map(Value::as_u64).map(|t| t as u32))
            .collect();
        if !tiers.is_empty() {
            rows.retain(|r| r.tier.is_some_and(|t| tiers.contains(&(t as u32))));
        }
        let (strategy, count) = (s["strategy"].as_u64().unwrap() as u8, s["count"].as_i64().unwrap());
        for p in 0..m.players.len() {
            grant_picks(m, p, &rows, strategy, count);
        }
    }

    /// Set 19's encounter abilities (/Set_Shared/Encounters, /Set_19/Encounters, /Item_Shared/Encounter). Each starts
    /// on Round.Event.DraftArrival (its AbilityTriggers). False: not a Set 19 class.
    fn activate19(&mut self, m: &mut Match, cls: &str, a: &Value) -> bool {
        let n = m.players.len();
        let tier = |k: &str| ability_value(a, k).as_str().filter(|t| *t != "None").map(str::to_owned);
        match cls {
            // OverrideAugmentTierForRound(i, AugmentTier) for i in 0..=GetNumAugmentRounds-1
            "GA_Encounter_AllAugmentsAreTier_C" => {
                for i in 0..self.data.augment_rounds {
                    self.augment_tiers[i] = tier("AugmentTier");
                }
            }
            "GA_Encounter_FirstAugmentIsTier_C" => self.augment_tiers[0] = tier("Tier"),
            "GA_Encounter_LastAugmentIsTier_C" => {
                let last = self.data.augment_rounds - 1;
                self.augment_tiers[last] = tier("Tier");
            }
            // three literal overrides: round 0 Silver, 1 Gold, 2 Prismatic
            "GA_Encounter_CrescendoEncounter_C" => {
                for (i, t) in ["Augment.Tier.Silver", "Augment.Tier.Gold", "Augment.Tier.Prismatic"].into_iter().enumerate() {
                    if i < self.augment_tiers.len() {
                        self.augment_tiers[i] = Some(t.to_owned());
                    }
                }
            }
            // for each player: IncAugmentSelectionRerolls(NumRerolls=1)
            "GA_Encounter_ScoutingParty_C" => {
                for p in 0..n {
                    *self.augment_rerolls.entry(m.players[p].number).or_insert(0) += 1;
                }
            }
            // for copy 1..=NumCopies, for each player: GrantContentToArmy(DataToGrant, Destination Bench, SlotIndex
            // -1, FallbackPolicy None): anvils (DA_AnvilComponent x2, DA_AnvilCompletedItems x1), copy by copy
            "GA_Encounter_GrantDataToAllPlayers_C" => {
                let copies = ability_value(a, "NumCopies").as_i64().unwrap_or(0);
                let data = ability_value(a, "DataToGrant").as_str().unwrap_or("").to_owned();
                let how = serde_json::json!({"destination": 1});
                for _ in 1..=copies {
                    for p in 0..n {
                        self.grant_key(m, p, &data, &how);
                    }
                }
            }
            // GetAllChampionsOfCost once, then each player: the bench cleared (see clear_bench), the list's entry at
            // the last cleared index granted and removed (the list picked again when empty); UpgradedStart also
            // SetActorLevel 2 on it
            "GA_Encounter_XCostStart_C" | "GA_Encounter_UpgradedStart_C" => {
                let cost = ability_value(a, "Champion Cost").as_i64().unwrap_or(0) as u32;
                let filters = filters_of(ability_value(a, "PickParamsDataFilter"));
                let upgraded = cls == "GA_Encounter_UpgradedStart_C";
                start_champions(m, &self.data, cost, &filters, |m, p, u, _| {
                    if upgraded {
                        set_level(m, p, u, 2);
                    }
                });
            }
            // GetAllChampionsOfCost (its filter made anew: RestrictToTiers [1], tier context 1), each player as
            // XCostStart (SetActorLevel 1), the army and the champion kept; every third combat round after that, in
            // the Planning, each kept champion is granted again (GrantContentToArmy: Bench, FallbackPolicy Overflow):
            // superstar_*
            "GA_Encounter_SuperStar_C" => {
                let filters = vec![Filter::Tier { restrict: vec![1] }];
                let superstar = &mut self.superstar;
                start_champions(m, &self.data, 1, &filters, |m, p, u, name| {
                    superstar.push((p, name));
                    set_level(m, p, u, 1);
                });
            }
            // every augment round AugmentTier; each player: the bench cleared, then PickFromDataTable (the champion
            // table, Unique, 3, "Champ params" RestrictToTiers [1], ExcludeResults) and each pick granted
            "GA_19_PrismaticTour_C" => {
                for i in 0..self.data.augment_rounds {
                    self.augment_tiers[i] = tier("AugmentTier");
                }
                let filters = filters_of(ability_value(a, "Champ params"));
                let exclude: Vec<Name> = ability_value(a, "Exclude Results").as_array().into_iter().flatten().filter_map(Value::as_str).map(Name::new).collect();
                let table = champion_table(&self.data);
                for p in 0..n {
                    clear_bench(m, p);
                    let got = {
                        let rows = &self.data.tables[table];
                        let mut ctx = PickContext::new(rows, &filters);
                        ctx.pool = Some(&m.pool);
                        ctx.strategy = UNIQUE;
                        ctx.count = 3;
                        ctx.exclude = exclude.clone();
                        pick(&mut ctx, &mut *m.rand)
                    };
                    for name in got {
                        grant_champion(m, p, name);
                    }
                }
            }
            // GetAllChampionsOfCost(5) with PickParamsDataFilter (RestrictToTiers []); for each army i: the list's
            // entry i (no removal) shown beside the board (a display-only actor) with
            // PickFromDataTable(GetRecommendedItems(it), Normal, RecommendedItemCount 1, RecommendedItemsDataFilter)
            // granted to it; then, at the Planning of the round UnlockStage-UnlockRound (4-6): each army
            // GrantContentToArmy(it, Bench, Overflow), SetActorLevel StarLevel (1), GrantItem(the item,
            // bDestroyItemOnFailedEquip false): five_cost_unlock
            "GA_5CostEncounter_C" => {
                let filters = filters_of(ability_value(a, "PickParamsDataFilter"));
                let list = all_champions_of_cost(m, &self.data, 5, &filters);
                let count = ability_value(a, "RecommendedItemCount").as_i64().unwrap_or(1);
                let excluded: Vec<Name> = ability_value(a, "RecommendedItemsDataFilter")
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|f| f["ItemsToExclude"].as_array().into_iter().flatten().filter_map(Value::as_str).map(Name::new))
                    .collect();
                let stage = ability_value(a, "UnlockStage").as_u64().unwrap_or(4) as u32;
                let round = ability_value(a, "UnlockRound").as_u64().unwrap_or(6) as u32;
                let level = ability_value(a, "StarLevel").as_u64().unwrap_or(1) as u32;
                self.five_cost_round = Some((stage, round, level));
                // the armies in registration order, the players' order
                for p in 0..n {
                    let Some(&champ) = list.get(p) else { continue };
                    let item = self.recommended_item(m, champ, count, &excluded);
                    self.five_cost.push((p, champ, item));
                }
            }
            "GA_Encounter_EmblemEnsemble_C" => {
                self.emblem_pools = self.build_emblem_pools();
                self.emblems_waiting = self.emblem_pools.is_some();
                self.emblems_per_player = true;
            }
            // after TimeBeforeSummonOnRounds seconds of the Planning, when the round is on RoundsToAppearOn, each
            // player gets the ActorToSpawnForCeremony beside his board and, at its chrono's SpawnLoot event
            // (WhenToSpawnLoot 2) or at once (1), GrantLoot(the army): LootDue::Table. The gameplay event
            // EncounterGameplay.SendPayload does the same for one army with the payload's LootToGrant (Stimmy). The
            // moment is the wait + the chrono's SpawnLoot, LootDue::Table's at
            "GA_Encounter_SummonBoardVistorAtRounds_C" => {
                let orb = ability_value(a, "Orbvariant").as_str().map(str::to_owned);
                if let Some(table) = ability_value(a, "LootTableToGrant").as_str() {
                    for sr in ability_value(a, "RoundsToAppearOn").as_array().into_iter().flatten() {
                        let get = |prefix: &str| sr.as_object().and_then(|o| o.iter().find(|(k, _)| k.starts_with(prefix))).and_then(|(_, v)| v.as_u64()).unwrap_or(0) as u32;
                        self.visitor_rounds.push(((get("Stage"), get("Round")), table.to_owned(), orb.clone()));
                    }
                }
                self.stimmy_orb = orb;
                self.visitor_wait = ability_value(a, "TimeBeforeSummonOnRounds").as_f64().unwrap_or(0.0);
                // WhenToSpawnLoot 2: at the chrono's SpawnLoot event; otherwise at the summon
                if ability_value(a, "WhenToSpawnLoot").as_i64() == Some(2) {
                    let chrono = ability_value(a, "ChronoToPlayOnSummon");
                    self.visitor_spawn = chrono.as_str().and_then(|c| self.data.loot_chronos.get(c)).copied().unwrap_or(0.0);
                }
            }
            // at activation the loot for all (the engine's pick: LootDue::StimmyPick of the literal
            // DT_StimmyEncounter); then 4 s into each Planning every army whose Health is then <= HealthThreshold and
            // not yet given: the SendPayload event, so the visitor's GrantLoot of that loot for it (LootDue::Stimmy)
            "GA_StimmyEncounter_C" => {
                self.stimmy = Some(ability_value(a, "HealthThreshold").as_f64().unwrap_or(40.0));
                self.loot_due.push(LootDue::StimmyPick { table: "DT_StimmyEncounter".into() });
            }
            // the stage modifiers of the literal DA_ScuttlePartyStageModifier: each stage's
            // TFTReplaceRoundStageModifier puts its round asset in at its round number (Rules::replace_round: the
            // scuttle crab minion rounds 1-2..1-4 and x-7)
            "GA_ScuttlePartyEncounter_C" => {
                let list = &self.data.raw["stage_modifier_lists"]["DA_ScuttlePartyStageModifier"];
                let mut rules = (*m.rules).clone();
                for s in list.as_array().into_iter().flatten() {
                    let stage = s["stage"].as_u64().unwrap_or(0) as u32;
                    for rep in s["replace"].as_array().into_iter().flatten() {
                        let (round, data) = (rep["round"].as_u64().unwrap_or(0) as u32, rep["data"].as_str().unwrap_or(""));
                        assert!(rules.replace_round(stage, round, data), "Scuttle Party: no round {stage}-{round} or no asset {data} in the rules");
                    }
                }
                m.rules = Arc::new(rules);
            }
            // planning_started does their work
            "GA_Encounter_GoldSubscription_C" | "GA_Encounter_RerollSubscription_C" => {}
            // presentation only (a champion or crab in the arena's centre, its animations and voice, the portrait)
            "GA_Encounter_CenterChampion_C" | "GA_Encounters19_SetPortrait_C" | "GA_ScuttleParty_CenterCrab_C" => {}
            _ => return false,
        }
        self.abilities.push(cls.to_owned());
        true
    }

    fn activate(&mut self, m: &mut Match, cls: &str, params: &Value) {
        self.abilities.push(cls.to_owned());
        let data = self.data.clone();
        let s = data.script(cls);
        let n = m.players.len();
        match cls {
            "GA_18_AllAugmentsAreTier_C" => {
                for i in 0..data.augment_rounds {
                    self.augment_tiers[i] = Some(params["AugmentTier"].as_str().unwrap().to_owned());
                }
            }
            "GA_18_GoldenPrelude_C" | "GA_18_PrismaticOpener_C" => {
                self.augment_tiers[s["round"].as_u64().unwrap() as usize] = Some(s["tier"].as_str().unwrap().to_owned());
            }
            "GA_18_GoldenFinale_C" | "GA_18_LastAugmentPrismatic_C" => {
                self.augment_tiers[data.augment_rounds - 1] = Some(s["tier"].as_str().unwrap().to_owned());
            }
            "GA_18_ScoutingParty_C" => {
                // IncAugmentSelectionRerolls: NumRerollsPerSlot += n and every open slot's NumRerolls += n; the
                // match's offers do it (augment_offers.rs add_rerolls) when the encounter is told to them
                for p in 0..n {
                    *self.augment_rerolls.entry(m.players[p].number).or_insert(0) += s["rerolls"].as_i64().unwrap();
                }
            }
            "GA_ComponentAnvils18_C" | "GA_18_CompletedAnvil_C" | "GA_18_ItemForge_C" => {
                // player by player, the script's GrantContentToArmy calls in turn
                let keys = s["keys"].as_array().unwrap();
                let how = s["deliveries"].as_array().unwrap();
                for p in 0..n {
                    for (k, d) in keys.iter().zip(how.iter()) {
                        self.grant_key(m, p, k.as_str().unwrap(), d);
                    }
                }
            }
            "GA_18_UpgradedStart_C" => {
                let level = s["level"].as_u64().unwrap() as u32;
                for p in 0..n {
                    let bench = m.players[p].shop.army.bench.clone();
                    for u in bench {
                        set_level(m, p, u, level);
                    }
                }
            }
            "GA_18_XCostStart_C" | "GA_18_HowlingAbyss_C" => {
                let rows = &data.tables[params["ChampionTable"].as_str().unwrap()];
                let (strategy, count) = (s["strategy"].as_u64().unwrap() as u8, s["count"].as_i64().unwrap());
                for p in 0..n {
                    // GetBenchActors()[i] for i = 0, 1, ...: the list asked again each time
                    let mut i = 0;
                    while i < m.players[p].shop.army.bench.len() {
                        let u = m.players[p].shop.army.bench[i];
                        m.players[p].shop.army.remove(u, &mut m.pool);
                        i += 1;
                    }
                    grant_picks(m, p, rows, strategy, count);
                }
            }
            "GA_18_EmblemEnsemble_C" => {
                self.emblem_pools = self.build_emblem_pools();
                self.emblems_waiting = self.emblem_pools.is_some();
            }
            "GA_18_GoldSubscription_C" | "GA_18_RerollSubscription_C" | "GA_FinalShowdown18_C" | "GA_18_NoEncounter_C"
            | "GA_Encounter_CenterChampion_C" => {}
            other => panic!("an encounter ability not built: {other}"),
        }
    }

    /// GrantContentToArmy of an anvil: a TFTArmoryKey on the bench when the bench has room (a free spot, units and
    /// anvils counted); none: the FallbackPolicy None gives nothing when there is no room, counted in not_given; at
    /// 1-1 the bench holds one unit and at most two anvils, so it does not come up.
    fn grant_key(&mut self, m: &mut Match, p: usize, key: &str, how: &Value) {
        let number = m.players[p].number;
        let army = &mut m.players[p].shop.army;
        if how["destination"].as_i64() == Some(1) && army.bench.len() < army.bench_room() {
            army.add_anvil(Name::new(key), true);
            self.armory_keys.entry(number).or_default().push(key.to_owned());
        } else {
            self.not_given.entry(number).or_default().push(key.to_owned());
        }
    }

    fn build_emblem_pools(&self) -> Option<EmblemPools> {
        let all: Vec<Name> = self.data.emblems.iter().map(|e| e.0).collect();
        let origin: Vec<Name> = self.data.emblems.iter().filter(|e| e.1).map(|e| e.0).collect();
        let class: Vec<Name> = self.data.emblems.iter().filter(|e| e.2).map(|e| e.0).collect();
        if class.is_empty() || origin.is_empty() || all.len() <= 2 {
            return None;
        }
        Some(EmblemPools { all, origin, class })
    }

    fn grant_emblems(&mut self, m: &mut Match, p: usize) {
        if self.emblems_per_player {
            // the emblems of one player: shuffled copies of the three pools (origin, class, all, in that order); the
            // origin and class copies' first; the all copy without those two, its first when any is left; each is
            // granted (Destination Default), the third only when there is one
            let pools = self.emblem_pools.as_ref().unwrap();
            let (mut origin, mut class, mut all) = (pools.origin.clone(), pools.class.clone(), pools.all.clone());
            shuffle(&mut *m.rand, &mut origin);
            shuffle(&mut *m.rand, &mut class);
            shuffle(&mut *m.rand, &mut all);
            let (o, c) = (origin[0], class[0]);
            all.retain(|&x| x != o && x != c);
            let army = &mut m.players[p].shop.army;
            army.item_bench.extend([o, c]);
            if let Some(&third) = all.first() {
                army.item_bench.push(third);
            }
            return;
        }
        let pools = self.emblem_pools.as_mut().unwrap();
        shuffle(&mut *m.rand, &mut pools.origin);
        shuffle(&mut *m.rand, &mut pools.class);
        shuffle(&mut *m.rand, &mut pools.all);
        let mut mine = pools.all.clone();
        let origin = if !pools.origin.is_empty() { pools.origin.remove(0) } else { mine[0] };
        if let Some(i) = mine.iter().position(|&x| x == origin) {
            mine.remove(i);
        }
        let class = if !pools.class.is_empty() { pools.class.remove(0) } else { mine[0] };
        if let Some(i) = mine.iter().position(|&x| x == class) {
            mine.remove(i);
        }
        let third = mine[0];
        m.players[p].shop.army.item_bench.extend([origin, class, third]);
    }

    // -- a planning phase
    /// The encounter tasks that wait for the planning's entry: GA_5CostEncounter_C's and GA_Encounter_SuperStar_C's.
    /// The shop's planning work (experience, gold, the free roll) waits for the same moment, bound before any
    /// encounter; the last bound is told first, so these grants come before the shop's. Match::begin_round calls this
    /// first.
    pub fn planning_entered(&mut self, m: &mut Match, r: &Round) {
        if self.name.is_none() {
            return;
        }
        for cls in self.abilities.clone() {
            match cls.as_str() {
                "GA_5CostEncounter_C" => self.five_cost_unlock(m, r),
                "GA_Encounter_SuperStar_C" if self.superstar_count >= SUPERSTAR_ROUND_DELAY => {
                    self.superstar_count = 0;
                    for (p, name) in self.superstar.clone() {
                        // an eliminated player's army too: only its copy's leaving the pool shows
                        if m.players[p].health > 0.0 {
                            grant_overflow(m, p, name);
                        } else {
                            m.pool.add_delta(name, -1);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The rest of the planning's start: the visitors' and Stimmy's loot, and the tasks that wait for the phase's
    /// change, which is told after its entry and after the shop's work: GoldSubscription, RerollSubscription and
    /// Emblem Ensemble.
    pub fn planning_started(&mut self, m: &mut Match, r: &Round) {
        if self.name.is_none() {
            return;
        }
        // every player, out or not
        let alive: Vec<usize> = (0..m.players.len()).collect();
        for (at, table, orb) in &self.visitor_rounds {
            if (r.stage, r.number) == *at {
                for &p in &alive {
                    self.loot_due.push(LootDue::Table { player: p, table: table.clone(), orb: orb.clone(), at: self.visitor_wait + self.visitor_spawn });
                }
            }
        }
        if let (Some(threshold), Some(loot)) = (self.stimmy, self.stimmy_loot.clone()) {
            self.loot_due.push(LootDue::Stimmy { health: threshold, table: loot, orb: self.stimmy_orb.clone(), wait: STIMMY_WAIT, spawn: self.visitor_spawn });
        }
        let data = self.data.clone();
        for cls in self.abilities.clone() {
            let s = data.script(&cls);
            match cls.as_str() {
                "GA_18_GoldSubscription_C" if r.stage > 1 && r.number == 1 => {
                    let gold = (self.gold_scale(m) * r.stage as f64).trunc();
                    for p in m.players.iter_mut() {
                        p.shop.add_gold(gold);
                        p.encounter_gold += gold;
                    }
                }
                "GA_18_RerollSubscription_C" if r.stage != 1 && r.number == 1 => {
                    let k = r.stage as i64 + s["add"].as_i64().unwrap();
                    for p in m.players.iter_mut() {
                        p.shop.add_free_rerolls(k, 0.0);
                    }
                }
                "GA_FinalShowdown18_C" if !self.final_showdown_done => {
                    let alive: Vec<usize> = (0..m.players.len()).filter(|&p| m.players[p].health > 0.0).collect();
                    if alive.len() == 2 {
                        let gold = s["gold"].as_f64().unwrap();
                        for &p in alive.iter().rev() {
                            m.players[p].shop.add_gold(gold);
                            m.players[p].encounter_gold += gold;
                        }
                        self.final_showdown_done = true;
                    }
                }
                // at round 1 of every stage from 2 on, one draw of the scale for all
                "GA_Encounter_GoldSubscription_C" if r.number == 1 && r.stage > GOLD_SUBSCRIPTION_AFTER_STAGE => {
                    let gold = (self.gold_scale(m) * r.stage as f64).trunc();
                    self.loot_due.extend((0..m.players.len()).map(|player| LootDue::Coins { player, gold }));
                }
                // ApplyRerollCostMod(NumRerolls = stage + 2, RerollCostOverride 0) from stage 2, round 1
                "GA_Encounter_RerollSubscription_C" if r.stage != 1 && r.number == 1 => {
                    for p in m.players.iter_mut() {
                        p.shop.add_free_rerolls(r.stage as i64 + 2, 0.0);
                    }
                }
                "GA_18_EmblemEnsemble_C" | "GA_Encounter_EmblemEnsemble_C" if self.emblems_waiting => {
                    self.emblems_waiting = false;
                    if r.stage == 1 {
                        for p in 0..m.players.len() {
                            self.grant_emblems(m, p);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// A round's CombatDeparture: SuperStar's wait counts every combat round, monsters' too.
    pub fn combat_ended(&mut self, r: &Round) {
        if !self.superstar.is_empty() && r.kind == "Combat" {
            self.superstar_count += 1;
        }
    }

    fn gold_scale(&self, m: &mut Match) -> f64 {
        tft_rng::tape::say("RandomFloat", || "encounter's gold".into());
        let roll = m.rand.frand() as f64;
        let mut threshold = 0.0f64;
        for &(probability, scalar) in &self.data.gold_scale {
            threshold += probability;
            if roll <= threshold {
                return scalar;
            }
        }
        0.0
    }

    /// The encounter's state as JSON.
    pub fn state(&self) -> Value {
        serde_json::json!({
            "name": self.name, "abilities": self.abilities, "tiers": self.augment_tiers,
            "rerolls": self.augment_rerolls.iter().map(|(k, v)| serde_json::json!([k, v])).collect::<Vec<_>>(),
            "keys": self.armory_keys.iter().map(|(k, v)| serde_json::json!([k, v])).collect::<Vec<_>>(),
            "not_given": self.not_given.iter().map(|(k, v)| serde_json::json!([k, v])).collect::<Vec<_>>(),
            "excluded": self.augment_excluded_tags, "showdown": self.final_showdown_done,
        })
    }
}

/// The champion table the start pick names in the data: every pick of champions by cost uses it.
fn champion_table(data: &EncounterData) -> &str {
    data.raw["starting"]["table"].as_str().expect("the start pick's table")
}

/// GetAllChampionsOfCost (XCostStart, UpgradedStart, SuperStar): PickFromDataTable(the champion table, Unique, 99, a
/// shop context of the tier `cost`, the filters) then Array_Shuffle of the picks (one draw per pick).
fn all_champions_of_cost(m: &mut Match, data: &EncounterData, cost: u32, filters: &[Filter]) -> Vec<Name> {
    let mut got = {
        let rows = &data.tables[champion_table(data)];
        let mut ctx = PickContext::new(rows, filters);
        ctx.pool = Some(&m.pool);
        ctx.shop_context = Some(ShopContext { tier: cost, player_initiated: false });
        ctx.strategy = UNIQUE;
        ctx.count = 99;
        pick(&mut ctx, &mut *m.rand)
    };
    shuffle(&mut *m.rand, &mut got);
    got
}

/// XCostStart, UpgradedStart and SuperStar: GetAllChampionsOfCost once, then each player's bench cleared (see
/// clear_bench) and the list's entry at the last cleared index granted and removed (the list picked again when
/// empty). `granted(m, player, unit, champion)` runs after each grant, before the next player's (its star level
/// moves the pool a refill reads).
fn start_champions(m: &mut Match, data: &EncounterData, cost: u32, filters: &[Filter], mut granted: impl FnMut(&mut Match, usize, usize, Name)) {
    let mut list = all_champions_of_cost(m, data, cost, filters);
    for p in 0..m.players.len() {
        let idx = clear_bench(m, p);
        if list.is_empty() {
            list = all_champions_of_cost(m, data, cost, filters);
        }
        if idx < list.len() {
            let name = list.remove(idx);
            let u = grant_champion(m, p, name);
            granted(m, p, u, name);
        }
    }
}

/// The scripts' bench loop: for i = 0, 1, ... while i < GetBenchActors().Length (asked again each time):
/// DestroyActor(GetBenchActors()[i]); so every other unit goes when there are several. The last i used (0 when the
/// bench was empty): XCostStart and SuperStar take the list's entry at it.
fn clear_bench(m: &mut Match, p: usize) -> usize {
    let (mut i, mut last) = (0, 0);
    while i < m.players[p].shop.army.bench.len() {
        last = i;
        let u = m.players[p].shop.army.bench[i];
        m.players[p].shop.army.remove(u, &mut m.pool);
        i += 1;
    }
    last
}

/// A champion granted to the army: the unit made, its copy taken from the pool, to the bench (as grant_picks); its
/// id.
fn grant_champion(m: &mut Match, p: usize, name: Name) -> usize {
    let army = &mut m.players[p].shop.army;
    let id = army.spawn(Unit::new(name));
    army.units[id].set_pool_count(&mut m.pool, 1);
    army.take(id, &mut m.pool);
    id
}

/// The board's first free hex, row by row.
fn free_hex(army: &crate::shop::Army) -> Option<(i32, i32)> {
    let taken: Vec<(i32, i32)> = army.board.iter().filter_map(|&u| army.units[u].coord).collect();
    (0..28).map(|k| (k / 7, k % 7)).find(|c| !taken.contains(c))
}

/// GrantContentToArmy of a champion (Destination Bench, FallbackPolicy Overflow; the engine's side is give_champion,
/// charms_match.rs): the bench when it has room (Army::can_take), else the board's first free slot (slot = row x 7 +
/// column, no team-size test). The star-ups are the caller's (they come with the phase's change, Match::begin_round).
fn grant_overflow(m: &mut Match, p: usize, name: Name) -> Option<usize> {
    let army = &mut m.players[p].shop.army;
    if army.can_take(name, 1, 1) {
        let id = army.spawn(Unit::new(name));
        army.units[id].set_pool_count(&mut m.pool, 1);
        // a copy that completes a star-up on a FULL bench: in the planning the grant's Overflow delivery puts it on
        // the board, before the star-up runs
        let hex = free_hex(army).filter(|_| army.planning);
        if army.bench.len() < army.bench_room() {
            army.bench_add(id, None);
        } else if hex.is_some() {
            army.units[id].coord = hex;
            army.onto_board(id);
        } else {
            army.off_grid.push(id);
        }
        army.granted.push(id);
        return Some(id);
    }
    let hex = free_hex(army)?;
    let id = army.spawn(Unit::new(name));
    army.units[id].set_pool_count(&mut m.pool, 1);
    army.units[id].coord = Some(hex);
    army.onto_board(id);
    army.granted.push(id);
    Some(id)
}

/// PickFromDataTable on a champion table (copies left in the shared pool), then each pick granted.
fn grant_picks(m: &mut Match, p: usize, rows: &[Row], strategy: u8, count: i64) {
    let got = {
        let mut ctx = PickContext::new(rows, &[]);
        ctx.pool = Some(&m.pool);
        // no army: the script's pick has no context objects (GA_InitializeRandomArmy_C), so a champion that has to be
        // unlocked is refused (Kobuko)
        ctx.strategy = strategy;
        ctx.count = count;
        pick(&mut ctx, &mut *m.rand)
    };
    for name in got {
        let army = &mut m.players[p].shop.army;
        let id = army.spawn(Unit::new(name));
        army.units[id].set_pool_count(&mut m.pool, 1);
        army.take(id, &mut m.pool);
    }
}

/// SetActorLevel: the unit's Level; its pool count follows the Level.
fn set_level(m: &mut Match, p: usize, u: usize, level: u32) {
    let copies: i64 = match m.data.row_of(m.players[p].shop.army.units[u].data).and_then(|r| r.copies_to_star_up) {
        Some(n) if n != 0 => n,
        _ => 3,
    };
    let army = &mut m.players[p].shop.army;
    army.units[u].level = level;
    // no encounter gives a level below 1 (Superstar 1, Upgraded Start 2, the 5-cost's StarLevel 1); max(1) only guards
    // the power
    let lvl = army.units[u].level.min(army.level_max).max(1);
    army.units[u].set_pool_count(&mut m.pool, copies.pow(lvl - 1));
}

#[cfg(test)]
mod shuffle_tests {
    use super::*;

    /// Array_Shuffle draws once per item, the last one too: 0, 1 and 5 items draw 0, 1 and 5.
    #[test]
    fn shuffle_draws_once_per_item() {
        for n in [0usize, 1, 5] {
            let mut draws = 0;
            let mut rand = || {
                draws += 1;
                0x7f_ffffu32
            };
            let mut items: Vec<Name> = (0..n).map(|i| Name::new(&format!("x{i}"))).collect();
            shuffle(&mut rand, &mut items);
            assert_eq!(draws, n, "{n} items");
        }
    }
}

#[cfg(test)]
mod subscription_tests {
    use super::*;
    use crate::frame::Rules;
    use crate::shop::ShopData;

    fn a_match(name: &str) -> (Match, Encounters) {
        let mut x = 11u32;
        let rand = Box::new(move || {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            x
        });
        let mut m = Match::new(Arc::new(Rules::load_default()), Arc::new(ShopData::load_default()), rand, 2);
        let mut e = Encounters::new(EncounterData::shared(), name);
        e.begin(&mut m, name);
        (m, e)
    }

    /// Gold Subscription pays both players the same at 2-1, 3-1, 4-1 ..., never at 1-1 nor in a later round. The
    /// first champion of 1-1 is never one that has to be unlocked (Kobuko, the only such 1-cost).
    #[test]
    fn the_first_champion_is_never_a_locked_one() {
        crate::shop::note_data_unlockable(Name::new("DA_Kobuko19"));
        for seed in 0..60 {
            let mut m = Match::new(Arc::new(crate::frame::Rules::load_default()), Arc::new(ShopData::load_default()), Box::new(tft_rng::PyRandom::new(seed)), 8);
            let mut e = Encounters::new(EncounterData::shared(), "DA_19_ScoutingParty");
            let r = m.rules.rounds[0].clone();
            e.round_entered(&mut m, &r);
            for pl in &m.players {
                let got: Vec<Name> = pl.shop.army.bench.iter().map(|&u| pl.shop.army.units[u].data).collect();
                assert!(got.len() == 1 && got[0] != Name::new("DA_Kobuko19"), "{got:?}");
            }
        }
    }

    #[test]
    fn gold_subscription_pays_at_every_stage_from_two_on() {
        let (mut m, mut e) = a_match("DA_19_GoldSubscription");
        let mut paid = Vec::new();
        for r in m.rules.clone().rounds.iter().filter(|r| r.stage <= 5) {
            e.planning_started(&mut m, r);
            let coins: Vec<(usize, f64)> = std::mem::take(&mut e.loot_due).iter().filter_map(|d| if let LootDue::Coins { player, gold } = d { Some((*player, *gold)) } else { None }).collect();
            if coins.is_empty() {
                continue;
            }
            paid.push((r.stage, r.number));
            assert!(coins.len() == 2 && coins[0].1 > 0.0 && coins == [(0, coins[0].1), (1, coins[0].1)], "{coins:?}");
        }
        assert_eq!(paid, [(2, 1), (3, 1), (4, 1), (5, 1)]);
    }

    /// The Superstar's next copy comes at the planning after every third combat, monsters' counted (the carousel is
    /// no combat and has no planning): 2-1, 2-5, 3-1, 3-5 ...
    #[test]
    fn superstar_hands_out_a_copy_after_every_third_combat() {
        let (mut m, mut e) = a_match("DA_19_SuperstarEncounter");
        let copies = |m: &Match| -> i64 { m.players[0].shop.army.units.iter().map(|u| u.pool_count).sum() };
        let mut got = Vec::new();
        for r in m.rules.clone().rounds.iter().filter(|r| r.stage <= 4) {
            let before = m.players[0].shop.army.units.len();
            if r.planning {
                e.planning_entered(&mut m, r);
            }
            if m.players[0].shop.army.units.len() > before {
                got.push((r.stage, r.number));
            }
            e.combat_ended(r);
        }
        assert_eq!(got, [(2, 1), (2, 5), (3, 1), (3, 5), (4, 1), (4, 5)]);
        assert!(copies(&m) >= 7);
    }
}

#[cfg(test)]
mod five_cost_tests {
    use super::*;
    use crate::frame::Rules;
    use crate::shop::ShopData;

    /// GA_5CostEncounter_C's grant: GrantContentToArmy, SetActorLevel, then GrantItem on the created actor in one
    /// frame, and the star-up settle after: with two copies already on the bench, the granted 1-star merges into a
    /// 2-star that holds the item (merge_items), not the item bench.
    #[test]
    fn the_item_rides_the_merge() {
        if crate::set_number() != 19 {
            return;
        }
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let mut x = 11u32;
        let rand = Box::new(move || {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            x
        });
        let mut m = Match::new(rules, data.clone(), rand, 3);
        let five = data.rows.iter().find(|r| r.tier == Some(5) && r.data.is_some()).and_then(|r| r.data).unwrap();
        let item = Name::new("DA_Component_BFSword");
        for _ in 0..2 {
            let crate::frame::Match { players, pool, .. } = &mut m;
            let a = &mut players[0].shop.army;
            let id = a.spawn(Unit::new(five));
            a.units[id].set_pool_count(pool, 1);
            a.bench_add(id, None);
        }
        let r = m.rules.rounds.iter().find(|r| r.stage == 4 && r.number == 6).unwrap().clone();
        let mut e = Encounters::new(EncounterData::shared(), "DA_19_5CostEncounter");
        e.five_cost = vec![(0, five, Some(item))];
        e.five_cost_round = Some((4, 6, 1));
        e.five_cost_unlock(&mut m, &r);
        assert_eq!(m.players[0].shop.army.listed().len(), 3, "the star-up waits for the phase's change");
        let Match { players, pool, .. } = &mut m;
        players[0].shop.army.settle(pool);
        let a = &m.players[0].shop.army;
        let held: Vec<usize> = a.listed().into_iter().filter(|&u| a.units[u].data == five).collect();
        assert_eq!(held.len(), 1, "three copies merged");
        assert_eq!(a.units[held[0]].level, 2);
        assert_eq!(a.units[held[0]].items, vec![item], "the item went on the granted unit and rode the merge");
        assert!(a.item_bench.is_empty(), "not to the item bench");
    }

    /// A player who is out gets no unit, but its five-cost leaves the shared pool all the same.
    #[test]
    fn a_dead_players_five_cost_leaves_the_pool() {
        if crate::set_number() != 19 {
            return;
        }
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let mut m = Match::new(rules, data.clone(), Box::new(|| 7u32), 3);
        let five = data.rows.iter().find(|r| r.tier == Some(5) && r.data.is_some()).and_then(|r| r.data).unwrap();
        let r = m.rules.rounds.iter().find(|r| r.stage == 4 && r.number == 6).unwrap().clone();
        m.players[2].health = 0.0;
        let mut e = Encounters::new(EncounterData::shared(), "DA_19_5CostEncounter");
        e.five_cost = vec![(2, five, None)];
        e.five_cost_round = Some((4, 6, 1));
        let before = m.pool.count(five);
        e.five_cost_unlock(&mut m, &r);
        assert_eq!((m.pool.count(five), m.players[2].shop.army.listed().len()), (before - 1, 0));
    }
}

#[cfg(test)]
mod visitor_loot_tests {
    use super::*;
    use crate::frame::Rules;
    use crate::shop::ShopData;

    /// The Set 19 visitors' loot moment: the summon wait + the GrantLoot chrono's SpawnLoot (PhaseDurations.Default x
    /// PlayPoint.RelativeOffset): Item Forge 3 + 1.4231, Salvager 3 + 1.1334, Radiant 3 + 0.3945, Stimmy STIMMY_WAIT
    /// 4 + 1.0935.
    #[test]
    fn the_loot_comes_at_the_chronos_spawnloot() {
        if crate::set_number() != 19 {
            return;
        }
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let rand = Box::new(|| 7u32);
        for (name, want) in [("DA_19_ItemForge", 3.0 + 2.1002345085144043 * 0.6776136159896851), ("DA_19_SalvagerEncounter", 3.0 + 2.1002349853515625 * 0.5396426916122437), ("DA_19_RadiantItemEncounter", 3.0 + 1.9333332777023315 * 0.20406483113765717), ("DA_19_StimmyEncounter", 4.0 + 2.1002349853515625 * 0.520648181438446)] {
            let mut m = Match::new(rules.clone(), data.clone(), rand.clone(), 2);
            let mut e = Encounters::new(EncounterData::shared(), name);
            e.begin(&mut m, name);
            e.loot_due.clear();
            let at = match name {
                "DA_19_StimmyEncounter" => {
                    e.stimmy_loot = Some("DT_StimmyEncounter_Loot".into());
                    (2, 1)
                }
                _ => e.visitor_rounds[0].0,
            };
            let r = rules.rounds.iter().find(|r| (r.stage, r.number) == at).cloned().unwrap();
            e.planning_started(&mut m, &r);
            let times: Vec<f64> = e.loot_due.iter().filter_map(|d| match d {
                LootDue::Table { at, .. } => Some(*at),
                LootDue::Stimmy { wait, spawn, .. } => Some(wait + spawn),
                LootDue::StimmyPick { .. } | LootDue::Coins { .. } => None,
            }).collect();
            assert!(!times.is_empty(), "{name}: no loot due at {at:?}");
            for t in times {
                assert!((t - want).abs() < 1e-9, "{name}: loot at {t} s, the game's {want} s");
            }
        }
    }
}
