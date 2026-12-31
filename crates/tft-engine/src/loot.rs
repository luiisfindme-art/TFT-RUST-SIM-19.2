//! Loot: the orbs a match's monster rounds drop: the four stage lists a match begins with, what a round takes of them
//! for each player, when an orb drops, the player's item pool and its cap.

use crate::fx::HashMap;
use std::rc::Rc;

use crate::fx::IndexMap;

use crate::asc::fd;
use crate::n;
use crate::tables::{data_tags, loaded, pick_from_table, ALL};
use crate::tags as T;
use crate::value::*;
use crate::world::World;

pub static CONFIG: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("BP_Config_Loot18_C"));
pub const ITEM_ORB: &str = "Loot.Type.Orb.Item";
pub const TRIES: usize = 5;
pub static ITEMS_TABLE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Shared/DataTables/DA_18_ItemsTable.DA_18_ItemsTable"));

/// Which loot config and items table a world's match uses (the standard match's when not set).
#[derive(Default)]
pub struct LootSetup {
    pub config: std::cell::RefCell<Option<Name>>,
    pub items_table: std::cell::RefCell<Option<Name>>,
}

pub fn config(w: &World) -> Rc<Fields> {
    let name = w.part::<LootSetup>("loot setup").config.borrow().unwrap_or_else(|| Name::new(*CONFIG));
    w.image.class_defaults(name)
}

/// How long after it came a loot can be touched (DelaySecondsUntilCollectionAllowed): every loot that lies on the
/// board, orb or coin.
pub fn touch_delay(w: &World) -> f64 {
    fd(&config(w), n!("DelaySecondsUntilCollectionAllowed")).f()
}

/// How long a coin that flies to the tactician by itself (CollectionTiming VacuumOnSpawn) stays where it came: its
/// timeline plays at once (LootCollectionVacuumMovement, the coin's own or the config's), and its one part, the flight,
/// starts a fifth into it: 1.0 s. The way itself is left out: the tactician does not walk here.
pub fn vacuum_delay(w: &World) -> f64 {
    let own = gold_loot(w).map(|c| c.get_n(n!("LootCollectionVacuumMovement"))).filter(|v| !v.is_none());
    let Some(line) = loaded(w, &own.unwrap_or_else(|| fd(&config(w), n!("LootCollectionVacuumMovement")))) else { return 0.0 };
    let of = |m: &Value| m.get(n!("PlayPoint")).get(n!("RelativeOffset")).f();
    let first = line.get_n(n!("Group")).get(n!("Modules")).items().iter().map(of).reduce(f64::min).unwrap_or(0.0);
    let whole: f64 = match line.get_n(n!("DefaultPhaseFlow")).get(n!("PhaseDurations")) {
        Value::Map(m) => m.borrow().values().map(|v| v.f()).sum(),
        _ => 0.0,
    };
    first * whole
}

/// The loot that stands for Gold (the config's CurrencyToLoot): the gold coin.
fn gold_loot(w: &World) -> Option<ObjRef> {
    let coin = match &fd(&config(w), n!("CurrencyToLoot")) {
        Value::Map(m) => m.borrow().iter().find(|(k, _)| crate::asc::attr_name(&thaw(k)) == Some(n!("Gold"))).map(|(_, v)| v.clone()),
        _ => None,
    };
    coin.and_then(|c| loaded(w, &c))
}

/// The time between two coins of one call: SpawnStaggerInterval of the loot that stands for Gold (CurrencyToLoot).
pub fn coin_interval(w: &World) -> f64 {
    gold_loot(w).map_or(0.0, |c| c.get_n(n!("PlacementParams")).get(n!("SpawnStaggerInterval")).f())
}

fn cfg_i(w: &World, key: &str) -> i64 {
    fd(&config(w), Name::new(key)).i()
}

fn is_a(w: &World, o: &ObjRef, base: &str) -> bool {
    w.image.is_a_str(o.cls, base)
}

/// One draw of the stage lists.
pub fn draw_stage_lists(w: &World) -> Vec<Vec<ObjRef>> {
    let Some(table) = loaded(w, &fd(&config(w), n!("GlobalStageInitializerDataTable"))) else { return Vec::new() };
    let mut out = Vec::new();
    for data in pick_from_table(w, &table, 0, 1, Vec::new(), Vec::new(), Vec::new(), None) {
        let mut drops = Vec::new();
        if let Some(data) = data.as_obj().filter(|d| is_a(w, d, "TFTDataTablePickData")) {
            let pick = data.get_n(crate::n!("Pick"));
            if let Some(inner) = loaded(w, &pick.get(crate::n!("Table"))) {
                let count = match pick.get(crate::n!("PickCount")) {
                    Value::None => 1,
                    v => v.i(),
                };
                let got = pick_from_table(w, &inner, pick.get(crate::n!("TablePickStrategy")).i(), count, pick.get(crate::n!("DataFilters")).items(), Vec::new(), Vec::new(), None);
                drops.extend(got.iter().filter_map(|d| d.as_obj().cloned()).filter(|d| is_a(w, d, "TFTLootData")));
            }
        }
        out.push(drops);
    }
    out
}

/// An orb's tags: a TFTLootData keeps them in its GameplayTagsComponent.
pub fn data_tags_of(data: &ObjRef) -> Vec<Name> {
    match data.get_n(crate::n!("GameplayTagsComponent")) {
        Value::None => data_tags(data),
        comp => T::names(&comp.get(crate::n!("Tags"))),
    }
}

/// (orbs with the item tag, the orbs' gold value added up) over all the lists.
pub fn counts(lists: &[Vec<ObjRef>]) -> (i64, i64) {
    let orbs: Vec<&ObjRef> = lists.iter().flatten().collect();
    let items = orbs.iter().filter(|d| T::has(&data_tags_of(d), Name::new(ITEM_ORB), false)).count() as i64;
    let gold = orbs.iter().map(|d| d.get_n(crate::n!("EquivalentGoldValue")).i()).sum();
    (items, gold)
}

/// Do these lists keep to the config's limits: the number of item orbs and the bonus gold value of a match?
pub fn constraints_hold(w: &World, lists: &[Vec<ObjRef>]) -> bool {
    if !fd(&config(w), n!("ConstraintsEnabled")).truthy() {
        return true;
    }
    let (items, gold) = counts(lists);
    cfg_i(w, "MinItemOrbsPerGame") <= items && items <= cfg_i(w, "MaxItemOrbsPerGame") && cfg_i(w, "MinBonusGoldValuePerGame") <= gold && gold <= cfg_i(w, "MaxBonusGoldValuePerGame")
}

/// The match's stage lists, drawn again until they keep to the limits, and how many draws it took.
pub fn stage_lists(w: &World) -> (Vec<Vec<ObjRef>>, usize) {
    let mut lists = Vec::new();
    for k in 1..=TRIES {
        lists = draw_stage_lists(w);
        if constraints_hold(w, &lists) {
            return (lists, k);
        }
    }
    (lists, TRIES)
}

pub fn orb_names(lists: &[Vec<ObjRef>]) -> Vec<Vec<String>> {
    lists
        .iter()
        .map(|d| {
            let mut v: Vec<String> = d.iter().map(|x| x.name.as_str().to_owned()).collect();
            v.sort();
            v
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------------- a player's loot
/// An item of a player's loot pool.
pub struct PoolEntry {
    pub item: ObjRef,
    pub count: i64,
    pub dropped: i64,
    pub by_round: IndexMap<i64, i64>,
    pub at_cap: bool,
}

/// One player's loot: what is still owed and where it waits.
pub struct PlayerLoot {
    /// what is left of each stage's list
    pub remaining: Vec<Vec<ObjRef>>,
    /// the orbs that wait to drop (the end drops first)
    pub queue: Vec<ObjRef>,
    /// rewards added to the next batch that drops
    pub added: Vec<ObjRef>,
    /// orbs with an evenly spaced health mark (orb, mark in per cent)
    pub auto: Vec<(ObjRef, f64)>,
    /// orbs whose health mark the round names
    pub specific: Vec<(ObjRef, f64)>,
    /// how many monsters can still drop
    pub enemies: i64,
    /// the next fight's monsters drop the queue
    pub deaths_drop: bool,
    /// the evenly spaced marks count
    pub marks_on: bool,
    /// the items the player's orbs can hold
    pub pool: Vec<PoolEntry>,
    /// how many times one item can drop
    pub cap: i64,
}

impl PlayerLoot {
    pub fn new(w: &World, lists: &[Vec<ObjRef>]) -> PlayerLoot {
        PlayerLoot {
            remaining: lists.to_vec(),
            queue: Vec::new(),
            added: Vec::new(),
            auto: Vec::new(),
            specific: Vec::new(),
            enemies: 0,
            deaths_drop: false,
            marks_on: false,
            pool: Vec::new(),
            cap: cfg_i(w, "InitialSingleItemDropCap"),
        }
    }

    pub fn owed(&self) -> usize {
        self.queue.len() + self.auto.len() + self.specific.len()
    }

    /// The item's entry in the pool, made when it is not there yet.
    pub fn entry(&mut self, item: &ObjRef) -> &mut PoolEntry {
        let at = match self.pool.iter().position(|e| Rc::ptr_eq(&e.item, item)) {
            Some(i) => i,
            None => {
                self.pool.push(PoolEntry { item: item.clone(), count: 0, dropped: 0, by_round: IndexMap::default(), at_cap: false });
                self.pool.len() - 1
            }
        };
        &mut self.pool[at]
    }

    fn find(&mut self, item: &ObjRef) -> Option<&mut PoolEntry> {
        self.pool.iter_mut().find(|e| Rc::ptr_eq(&e.item, item))
    }
}

/// The orbs' health marks: N orbs get 100/N x (N-1), ..., 0, worked out in single precision.
pub fn marks(orbs: Vec<ObjRef>) -> Vec<(ObjRef, f64)> {
    let nn = orbs.len();
    let step = if nn > 0 { f32r(f32r(100.0) / f32r(nn as f64)) } else { 0.0 };
    orbs.into_iter().enumerate().map(|(i, o)| (o, f32r(step * f32r((nn - 1 - i) as f64)))).collect()
}

/// Every orb still owed, with those just taken, gets an evenly spaced health mark.
pub fn lay_out_marks(loot: &mut PlayerLoot, taken: &[ObjRef]) {
    let mut orbs: Vec<ObjRef> = loot.auto.iter().map(|(o, _)| o.clone()).collect();
    orbs.extend(loot.specific.iter().map(|(o, _)| o.clone()));
    orbs.extend(loot.queue.iter().cloned());
    orbs.extend(taken.iter().cloned());
    loot.specific.clear();
    loot.queue.clear();
    loot.auto = marks(orbs);
}

/// Every orb still owed, with those just taken, goes into the queue the monsters' deaths drop.
pub fn queue_all(loot: &mut PlayerLoot, taken: &[ObjRef]) {
    let auto = std::mem::take(&mut loot.auto);
    let specific = std::mem::take(&mut loot.specific);
    loot.queue.extend(auto.into_iter().map(|(o, _)| o));
    loot.queue.extend(specific.into_iter().map(|(o, _)| o));
    loot.queue.extend(taken.iter().rev().cloned());
    loot.deaths_drop = true;
}

#[derive(Default)]
struct LootRounds(std::cell::RefCell<Option<Rc<Vec<(i64, i64, ObjRef)>>>>);

#[derive(Default)]
struct RoundDatas(std::cell::RefCell<Option<Rc<HashMap<String, Name>>>>);

/// The image's round datas (TFTRoundData assets) by short name.
fn round_datas(w: &World) -> Rc<HashMap<String, Name>> {
    let part = w.part::<RoundDatas>("loot round datas");
    if let Some(r) = part.0.borrow().as_ref() {
        return r.clone();
    }
    let mut by_name: HashMap<String, Name> = HashMap::default();
    for p in &w.image.raw_order {
        let ps = p.as_str();
        if ps.matches('.').count() == 1 {
            if let Some(cls) = w.image.raw[p]["class"].as_str() {
                if w.image.is_a_str(Name::new(cls), "TFTRoundData") {
                    by_name.insert(ps.rsplit('.').next().unwrap().to_owned(), *p);
                }
            }
        }
    }
    let rc = Rc::new(by_name);
    *part.0.borrow_mut() = Some(rc.clone());
    rc
}

/// (stage, index, round data) of every round of a match's own round list (tft-match Rules.rounds as the match holds it
/// now), from the image's round data: a round an encounter replaced (Rules::replace_round, Scuttle Party's stage
/// modifiers) is there with its new data.
pub fn rounds_of(w: &World, rounds: &[tft_match::frame::Round]) -> Vec<(i64, i64, ObjRef)> {
    let by_name = round_datas(w);
    let mut out = Vec::new();
    for r in rounds {
        if let Some(p) = by_name.get(r.data.as_str()) {
            if let Some(o) = w.image.object(*p) {
                out.push((r.stage as i64, r.index as i64, o));
            }
        }
    }
    out
}

/// (stage, index, round data) of every round of the standard match, from the rules' round list and the image's round
/// data.
pub fn match_rounds(w: &World) -> Rc<Vec<(i64, i64, ObjRef)>> {
    let part = w.part::<LootRounds>("loot rounds");
    if let Some(r) = part.0.borrow().as_ref() {
        return r.clone();
    }
    let path = tft_match::data_file("rules");
    let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).expect("rules data")).unwrap();
    let by_name = round_datas(w);
    let mut out = Vec::new();
    for r in d["rounds"]["expanded"]["rounds"].as_array().unwrap() {
        let name = r["data"].as_str().unwrap_or("");
        if let Some(p) = by_name.get(name) {
            if let Some(o) = w.image.object(*p) {
                out.push((r["stage"].as_i64().unwrap(), r["index"].as_i64().unwrap(), o));
            }
        }
    }
    let rc = Rc::new(out);
    *part.0.borrow_mut() = Some(rc.clone());
    rc
}

/// The stage's rounds from this one on that have a TFTLootRoundModifier.
pub fn loot_rounds_left(w: &World, rounds: &[(i64, i64, ObjRef)], stage: i64, index: i64) -> i64 {
    let mut nn = 0;
    for (st, i, data) in rounds {
        if *st == stage && *i >= index {
            for m in data.get_n(crate::n!("Modifiers")).items() {
                if m.as_obj().map_or(false, |m| is_a(w, m, "TFTLootRoundModifier")) {
                    nn += 1;
                }
            }
        }
    }
    nn
}

/// How many actors the round's army data lists.
pub fn monsters_of(w: &World, round_data: &ObjRef) -> i64 {
    match round_data.get_n(crate::n!("ArmyComponent")) {
        Value::Obj(comp) => loaded(w, &comp.get_n(crate::n!("ArmyData"))).map_or(0, |a| a.get_n(crate::n!("Actors")).items().len() as i64),
        _ => 0,
    }
}

fn index_in(list: &[ObjRef], d: &ObjRef) -> usize {
    list.iter().position(|x| Rc::ptr_eq(x, d)).unwrap_or(usize::MAX)
}

/// What the round takes for this player: its replacing rewards, else its share of the stage's list.
pub fn take_for_round(w: &World, loot: &mut PlayerLoot, modifier: &ObjRef, stage: i64, rounds_left: i64, monsters: i64) -> Vec<ObjRef> {
    let mut taken: Vec<ObjRef> = modifier.get_n(crate::n!("ReplacingRoundRewards")).items().iter().filter_map(|x| loaded(w, x)).collect();
    if !taken.is_empty() {
        return taken;
    }
    let stage = stage.max(1) as usize;
    if stage > loot.remaining.len() {
        return taken;
    }
    let mut left = loot.remaining[stage - 1].clone();
    let whole = left.clone();
    let nn = left.len() as i64;
    let mut take = nn;
    if rounds_left > 1 && nn > 0 {
        take = nn / rounds_left;
        let rest = nn - take * rounds_left;
        tft_rng::tape::say("round loot count", String::new);
        if take < monsters && rest != 0 && w.rand_helper(rounds_left) < rest {
            take += 1;
        }
    }
    if take > 0 {
        taken.push(left[0].clone());
        let mut at = 0usize;
        loop {
            left.remove(at);
            take -= 1;
            if take == 0 {
                break;
            }
            tft_rng::tape::say("round loot pick", String::new);
            at = w.rand_helper(left.len() as i64) as usize;
            taken.push(left[at].clone());
        }
    }
    if taken.len() > 1 {
        taken.sort_by_key(|d| index_in(&whole, d));
    }
    for d in &taken {
        let list = &mut loot.remaining[stage - 1];
        if let Some(i) = list.iter().position(|x| Rc::ptr_eq(x, d)) {
            list.remove(i);
        }
    }
    taken
}

/// The items of the match's items table a pool update's filter passes, in the table's order.
pub fn pool_items(w: &World, tag_filter: &Value) -> Vec<ObjRef> {
    let name = w.part::<LootSetup>("loot setup").items_table.borrow().unwrap_or_else(|| Name::new(*ITEMS_TABLE));
    let Some(table) = w.image.object(name) else { return Vec::new() };
    let filters = if tag_filter.is_none() { Vec::new() } else { vec![tag_filter.clone()] };
    pick_from_table(w, &table, ALL, 1, filters, Vec::new(), Vec::new(), None).iter().filter_map(|d| d.as_obj().cloned()).filter(|d| is_a(w, d, "TFTItemData")).collect()
}

/// The round's loot modifiers, each for every player in turn.
pub fn round_begins(w: &World, loots: &mut [&mut PlayerLoot], round_data: &ObjRef, stage: i64, index: i64, rounds: &[(i64, i64, ObjRef)]) {
    for m in round_data.get_n(crate::n!("Modifiers")).items() {
        let Some(m) = m.as_obj().cloned() else { continue };
        if is_a(w, &m, "TFTLootArmyAggregateHealthRoundModifier") {
            let rewards: Vec<(Option<ObjRef>, f64)> = m.get_n(crate::n!("Rewards")).items().iter().map(|r| (loaded(w, &r.get(crate::n!("Loot"))), f32r(r.get(crate::n!("HealthThresholdPercent")).f()))).collect();
            for loot in loots.iter_mut() {
                lay_out_marks(loot, &[]);
                loot.marks_on = true;
                if !rewards.is_empty() {
                    let mut sp: Vec<(ObjRef, f64)> = rewards.iter().filter_map(|(o, mk)| o.clone().map(|o| (o, *mk))).collect();
                    sp.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
                    loot.specific = sp;
                }
            }
        } else if is_a(w, &m, "TFTLootRoundModifier") {
            let left = loot_rounds_left(w, rounds, stage, index);
            let monsters = monsters_of(w, round_data);
            let included: Vec<ObjRef> = m.get_n(crate::n!("IncludedRoundRewards")).items().iter().filter_map(|x| loaded(w, x)).collect();
            let on_marks = m.get_n(crate::n!("bDropStageLootOnHealthThreshold")).truthy();
            for loot in loots.iter_mut() {
                let taken = take_for_round(w, loot, &m, stage, left, monsters);
                if on_marks {
                    lay_out_marks(loot, &taken);
                } else {
                    queue_all(loot, &taken);
                }
                loot.added.extend(included.iter().cloned());
                loot.marks_on = true;
            }
        } else if is_a(w, &m, "TFTLootItemPoolRoundModifier") {
            let mut more: IndexMap<usize, (ObjRef, i64)> = IndexMap::default();
            for update in m.get_n(crate::n!("PlayerLootItemPoolUpdates")).items() {
                let count = update.get(crate::n!("Count")).i();
                for item in pool_items(w, &update.get(crate::n!("ItemTagFilter"))) {
                    more.insert(Rc::as_ptr(&item) as usize, (item, count));
                }
            }
            for loot in loots.iter_mut() {
                for (item, count) in more.values() {
                    let e = loot.entry(item);
                    if !e.at_cap {
                        e.count += count;
                    }
                }
            }
        }
    }
}

/// The fight begins: the monsters are counted when their deaths drop the queue. Whether the monsters' health is to be
/// watched.
pub fn fight_begins(loot: &mut PlayerLoot, monsters: i64) -> bool {
    if loot.deaths_drop {
        loot.deaths_drop = false;
        loot.enemies = monsters;
    }
    !loot.specific.is_empty() || (loot.marks_on && !loot.auto.is_empty())
}

/// The orbs this death drops, in the order they come off the queue.
pub fn monster_died(w: &World, loot: &mut PlayerLoot) -> Vec<ObjRef> {
    let mut out = Vec::new();
    let (q, e) = (loot.queue.len() as i64, loot.enemies);
    if q > 0 && e != 0 {
        let mut nn = q / e;
        let rest = q - nn * e;
        tft_rng::tape::say("loot per death", String::new);
        if rest > 0 && (if e >= 1 { w.rand_helper(e) + 1 } else { 1 }) <= rest {
            nn += 1;
        }
        for _ in 0..nn {
            if let Some(o) = loot.queue.pop() {
                out.push(o);
            }
        }
    }
    if loot.enemies > 0 {
        loot.enemies -= 1;
    }
    out
}

/// The monsters' health left in per cent (single precision; none left: 0).
pub fn health_share(health: f64, full: f64) -> f64 {
    if full != 0.0 {
        f32r(f32r(f32r(health) / f32r(full)) * f32r(100.0))
    } else {
        0.0
    }
}

/// The orbs the marks let go at this share of health.
pub fn health_changed(loot: &mut PlayerLoot, share: f64) -> Vec<ObjRef> {
    let mut out = Vec::new();
    if loot.marks_on {
        while !loot.auto.is_empty() && (share <= 0.0 || share <= loot.auto[0].1) {
            out.push(loot.auto.remove(0).0);
        }
    }
    while !loot.specific.is_empty() && (share <= 0.0 || share <= loot.specific[0].1) {
        out.push(loot.specific.remove(0).0);
    }
    out
}

/// (orb, what rides on it) for a batch that drops.
pub fn appear(w: &World, loot: &mut PlayerLoot, orbs: Vec<ObjRef>) -> Vec<(ObjRef, Vec<ObjRef>)> {
    let mut orbs = orbs;
    let added: Vec<ObjRef> = loot.added.clone();
    for d in added {
        if is_a(w, &d, "TFTLootData") {
            orbs.push(d.clone());
            if let Some(i) = loot.added.iter().position(|x| Rc::ptr_eq(x, &d)) {
                loot.added.remove(i);
            }
        }
    }
    if orbs.is_empty() {
        return Vec::new();
    }
    let riders = std::mem::take(&mut loot.added);
    orbs.into_iter().enumerate().map(|(i, o)| (o, if i == 0 { riders.clone() } else { Vec::new() })).collect()
}

/// Note the item as given from the pool: its count goes down, and at the cap it is out. The first item to reach the
/// initial cap lowers the cap by one for all.
pub fn given_from_pool(w: &World, loot: &mut PlayerLoot, item: &ObjRef) {
    let initial = cfg_i(w, "InitialSingleItemDropCap");
    let cap = loot.cap;
    let Some(e) = loot.find(item) else { return };
    if e.count <= 0 {
        return;
    }
    e.dropped += 1;
    if e.dropped < cap {
        e.count -= 1;
        return;
    }
    e.count = 0;
    e.at_cap = true;
    if loot.cap >= 2 && loot.cap == initial {
        loot.cap -= 1;
        let cap = loot.cap;
        for x in loot.pool.iter_mut() {
            if !x.at_cap && x.dropped >= cap {
                x.count = 0;
                x.at_cap = true;
            }
        }
    }
}

/// Note the item as given from an orb of that round; has it now been given the threshold's times?
pub fn twice_in_a_round(w: &World, loot: &mut PlayerLoot, item: &ObjRef, round_index: i64) -> bool {
    let threshold = cfg_i(w, "SingleItemDropThresholdInRound");
    let Some(e) = loot.find(item) else { return false };
    if round_index >= 0 {
        *e.by_round.entry(round_index).or_insert(0) += 1;
    }
    threshold <= e.by_round.get(&round_index).copied().unwrap_or(0)
}
