//! The loot of a match (loot.rs's rules, opened into the match): the stage lists drawn when the match begins,
//! every round's loot modifiers for every player when the round begins, and after a fight against monsters the
//! orbs that fight's deaths and health marks let go, each opened by a pick from its own table and given.
//!
//! The picks run in a world of the match's loot: it draws the match's own random numbers, it has the standard match's
//! table modifiers on (a silver orb's champions come from there), it sees the match's shared pool (a champion's weight
//! is its copies left) and the player's loot item pool (an item orb's weight is the item's Count there).
//!
//! What an orb gives: its DropDataTable picked with its strategy, count and filters; what is picked:
//! - an orb again (a gold coin): opened in turn;
//! - a gameplay-effect payload: the Gold its effects add (GE_OneGold_C: 1) to the player;
//! - a champion: to the bench (out of the shared pool);
//! - an item: to the item bench, counted in the item pool (given_from_pool; twice in a round: the config's
//!   LootOnItemPoolRoundThresholdMet as well);
//! - a consumable (consumables.rs: Remover, Reforger, Duplicators, ...): to the item bench like an item (the item pool
//!   has no entry for it); used up on a unit with use_consumable;
//! - an anvil (TFTArmoryKeyData): to the player's anvils (Army.armory_keys: each takes a bench spot); sold, it opens
//!   its armory (armory.rs).
//!
//! The drops come in the order the fight lets them go (engine_match.rs LootEvent: health changes while marks are left,
//! and deaths). A champion that finds no place after the star-ups is returned and, on a converting orb, paid as its
//! cost in gold. A loot gives its AddedRewards, then its picks, then its SpecificDrops; a loot it gives is collected
//! after it. The pick's filters see the player's unlocks (this world has no army, so the unlock filter gets them
//! through unlocks.rs PickUnlocks). What finds no room in an orb that does not convert stays in it for a later opening
//! (`kept`).

use std::cell::Cell;
use std::rc::Rc;

use tft_match::frame::{Match, Round};
use tft_match::shop::{Pool, Shop, ShopData, Steer, Unit, UnitId};
use tft_rng::SharedRand;

use crate::charms_match::EngineCharms;
use crate::consumables::{self, Kind};
use crate::fx::{HashMap, IndexMap};
use crate::image::Image;
use crate::loot::{self, PlayerLoot};
use crate::n;
use crate::natives_shop::{ShopBridge, ShopPart};
use crate::tables::{loaded, pick_from_table, use_standard_modifiers, ItemPoolCounts};
use crate::value::*;
use crate::world::World;

/// The loot world's view of the match's shared pool (set while a pick runs).
struct PoolView {
    pool: Cell<*const Pool>,
    /// the player's shop and its rows: whose pick it is
    shop: Cell<(*const Shop, *const ShopData)>,
}

impl ShopBridge for PoolView {
    fn slots(&self) -> i64 {
        0
    }
    fn roll(&self, _w: &World, _player_initiated: bool, _price: f64, _currency: Value) {}
    fn roll_slot(&self, _w: &World, _index: i64, _player_initiated: bool) {}
    fn set_data(&self, _w: &World, _index: i64, _data: Option<ObjRef>) {}
    fn data_at(&self, _w: &World, _index: i64) -> Value {
        Value::None
    }
    fn actor_at(&self, _w: &World, _index: i64) -> Value {
        Value::None
    }
    fn free_rerolls(&self, _w: &World, _count: i64, _price: f64) {}
    fn locked(&self) -> bool {
        false
    }
    fn pool_delta(&self, data: &ObjRef) -> i64 {
        let p = self.pool.get();
        if p.is_null() {
            return 0;
        }
        crate::raw_pointer_site("match_loot pool_delta");
        // SAFETY: set from the match's own pool for the length of one pick, while the match is not otherwise used
        unsafe { (*p).delta.get(&data.name).copied().unwrap_or(0) }
    }
    /// The rows' unlock modifiers count in an orb's pick as in a script's.
    fn unlock_weight(&self, data: &ObjRef, mods: &[tft_match::shop::WeightModifier], weight: f64) -> f64 {
        let (p, (s, d)) = (self.pool.get(), self.shop.get());
        if p.is_null() || s.is_null() || d.is_null() {
            return weight;
        }
        // SAFETY: as pool_delta's; the shop and its rows are set with the pool, for the same pick
        unsafe { crate::charms_match::unlock_weight_of(&*s, &*d, &*p, data, mods, weight) }
    }
}

/// An orb that kept rewards: its object in the match's world and what is in it.
pub struct KeptOrb {
    pub loot: Option<ObjRef>,
    pub rewards: Vec<ObjRef>,
}

pub struct MatchLoot {
    pub world: World,
    view: Rc<PoolView>,
    pub players: Vec<PlayerLoot>,
    round_index: i64,
    /// what was given and what not, by kind
    pub stats: IndexMap<String, f64>,
    /// the items and consumables put on each player's item bench so far (what "items" and "consumables given" count, by
    /// player)
    pub items_given: Vec<f64>,
    /// the orb being opened converts what cannot be granted (its bConvertToCurrency)
    converting: bool,
    /// loots granted by the loot being opened, collected after it
    later: Vec<ObjRef>,
    /// the champions the loot being opened has granted, in order (settle)
    granted: Vec<(UnitId, ObjRef)>,
    /// what of the loot being opened found no room
    unplaced: Vec<ObjRef>,
    /// by player: the orbs with rewards that found no room: tried again when one of them fits (leave; Env::collect), or
    /// before the player's next opening and when a planning begins (without it)
    pub kept: Vec<Vec<KeptOrb>>,
    /// what a fight let go lies on the player's board until it is collected (Env::collect); false: every orb is opened
    /// as it falls
    pub leave: bool,
    /// by player: the orbs lying, in the order they fell
    pub lying: Vec<std::collections::VecDeque<LyingOrb>>,
}

/// An orb on a player's board, not opened: since when (the match's world's clock), its data, what rides on it, and its
/// object in the match's world, made as it dropped (what GetActiveLoots lists).
pub struct LyingOrb {
    pub since: f64,
    /// the round it dropped in: what it gives is counted there, whenever it is opened
    pub round: i64,
    pub data: ObjRef,
    pub riders: Vec<ObjRef>,
    pub loot: Option<ObjRef>,
}

/// TFTLootData.ReturnBehavior: a loot of behaviour Collect (1: gold coins, the shrooms) flies to the tactician when its
/// fight is decided, and is opened as the round ends if it still lies; one of MoveToHomeArena (0: every orb) lies until
/// the player's tactician walks over it, in this round or a later one.
pub fn collects_itself(orb: &ObjRef) -> bool {
    orb.get_n(crate::n!("ReturnBehavior")).i() == 1
}

/// Whether the orb turns what finds no place into gold (TFTLootData.bConvertToCurrency): the two silver orbs of the
/// monster rounds, each with one pick.
pub fn converts(orb: &ObjRef) -> bool {
    orb.get_n(crate::n!("bConvertToCurrency")).truthy()
}

impl MatchLoot {
    /// The match's loot begins: the stage lists are drawn (with the match's random numbers).
    pub fn new(image: &Rc<Image>, rand: SharedRand, players: usize) -> MatchLoot {
        let world = World::new(image.clone(), Box::new(rand), false);
        use_standard_modifiers(&world);
        let view = Rc::new(PoolView { pool: Cell::new(std::ptr::null()), shop: Cell::new((std::ptr::null(), std::ptr::null())) });
        *world.part::<ShopPart>("shop").current.borrow_mut() = Some(view.clone());
        let (lists, _tries) = loot::stage_lists(&world);
        let items_given = vec![0.0; players];
        let kept = (0..players).map(|_| Vec::new()).collect();
        let lying = (0..players).map(|_| Default::default()).collect();
        let players = (0..players).map(|_| PlayerLoot::new(&world, &lists)).collect();
        MatchLoot { world, view, players, round_index: -1, stats: IndexMap::default(), items_given, converting: false, later: Vec::new(), granted: Vec::new(), unplaced: Vec::new(), kept, leave: false, lying }
    }

    /// The rewards still waiting in the player's orbs are tried again, never turned to coins; what finds no room again
    /// goes on waiting.
    pub fn try_kept(&mut self, m: &mut Match, p: usize, charms: Option<&EngineCharms>) {
        if self.kept[p].is_empty() {
            return;
        }
        let converting = std::mem::replace(&mut self.converting, false);
        for orb in std::mem::take(&mut self.kept[p]) {
            if self.leave && !self.fits(m, p, &orb) {
                self.kept[p].push(orb);
                continue;
            }
            if let (Some(c), Some(l)) = (charms, &orb.loot) {
                c.orb_tried(m, p, l);
            }
            let before = charms.map_or_else(Vec::new, |c| c.orb_actors(p));
            for d in &orb.rewards {
                self.give(m, p, d, 0, charms);
            }
            self.settle(m, p, charms);
            self.orb_done(m, p, orb.loot, &before, charms);
        }
        self.converting = converting;
    }

    /// Whether one of the rewards left in an opened orb has its place now: a champion on the bench or in a star-up it completes,
    /// an anvil on the bench, an item on the item bench.
    fn fits(&self, m: &Match, p: usize, orb: &KeptOrb) -> bool {
        let (army, img) = (&m.players[p].shop.army, &self.world.image);
        orb.rewards.iter().any(|d| {
            if img.is_a(d.cls, n!("TFTChampionData")) {
                army.can_take(d.name, 1, 1)
            } else if img.is_a(d.cls, n!("TFTArmoryKeyData")) {
                !army.bench_full()
            } else {
                army.item_bench_room(d.name)
            }
        })
    }

    /// Whether an opened orb of the player's holds something that has its place now.
    pub fn kept_fits(&self, m: &Match, p: usize) -> bool {
        self.kept[p].iter().any(|o| self.fits(m, p, o))
    }

    /// How many rewards wait in the player's opened orbs, and how many of them are champions.
    pub fn stuck(&self, p: usize) -> (usize, usize) {
        let all = || self.kept[p].iter().flat_map(|o| &o.rewards);
        (all().count(), all().filter(|d| self.world.image.is_a(d.cls, n!("TFTChampionData"))).count())
    }

    /// The orb's end: with rewards left it stays (and tells nobody), else its army's scripts hear what it gave.
    fn orb_done(&mut self, m: &mut Match, p: usize, loot: Option<ObjRef>, before: &[ObjRef], charms: Option<&EngineCharms>) {
        let rewards = std::mem::take(&mut self.unplaced);
        if !rewards.is_empty() {
            self.kept[p].push(KeptOrb { loot, rewards });
        } else if let (Some(c), Some(l)) = (charms, &loot) {
            c.orb_ended(m, p, l, before);
        }
    }

    /// After an orb's grants: star-ups; then the granted champions still off the grid go to the bench while it has
    /// room, in the order granted, and after a pass that placed one star-ups and the pass again. One still off the grid
    /// leaves the army, the last granted first: its copy is the pool's again, and it is paid as its cost in gold (an
    /// orb that converts) or its data goes back into the orb. The army's scripts are told of the champions first, as
    /// grants, then of the star-ups.
    fn settle(&mut self, m: &mut Match, p: usize, charms: Option<&EngineCharms>) {
        let granted = std::mem::take(&mut self.granted);
        if granted.is_empty() {
            return;
        }
        let star_ups = |m: &mut Match| match charms {
            Some(c) => c.settle_star_ups(m, p),
            None => {
                m.players[p].shop.army.granted.clear();
                m.players[p].shop.army.settle(&mut m.pool)
            }
        };
        star_ups(m);
        loop {
            let shop = &mut m.players[p].shop;
            let mut placed = false;
            for (id, _) in &granted {
                if shop.army.off_grid.contains(id) && !shop.army.bench_full() {
                    shop.army.off_grid.retain(|u| u != id);
                    shop.army.bench_add(*id, None);
                    placed = true;
                }
            }
            if !placed {
                break;
            }
            star_ups(m);
        }
        for (id, d) in granted.iter().rev() {
            let shop = &mut m.players[p].shop;
            if !shop.army.off_grid.contains(id) {
                self.stat("champions", 1.0);
                continue;
            }
            shop.army.off_grid.retain(|u| u != id);
            shop.army.units[*id].set_pool_count(&mut m.pool, 0);
            let cost = crate::natives_board::base_cost(&self.world, &Value::Obj(d.clone())).map_or(0.0, |(c, _)| (c + 0.5).floor());
            if self.converting && cost > 0.0 {
                shop.gold += charms.map_or(cost, |c| c.coins_of_an_orb(p, cost));
                self.stat("champions converted to gold (no room)", 1.0);
                self.stat("gold (champions converted)", cost);
            } else {
                self.unplaced.push(d.clone());
                self.stat("rewards kept in their orb (no room)", 1.0);
            }
        }
        if let Some(c) = charms {
            c.follow(m, p); // (one that came to the bench, one that left)
        }
    }

    fn stat(&mut self, k: &str, v: f64) {
        *self.stats.entry(k.to_owned()).or_insert(0.0) += v;
    }

    /// A round begins: its loot modifiers, for every player. `rounds` is the match's own round list as it stands
    /// (m.rules.rounds): an encounter may have replaced rounds (Rules::replace_round, Scuttle Party's stage modifiers),
    /// and a replaced round gives its new data's loot.
    pub fn round_begins(&mut self, rounds: &[Round], r: &Round) {
        self.round_index = r.index as i64;
        let rounds = loot::rounds_of(&self.world, rounds);
        let Some((stage, index, data)) = rounds.iter().find(|(_, i, _)| *i == r.index as i64).cloned() else { return };
        self.world.stage.set(r.stage as i64);
        self.world.round.set(r.number as i64);
        let mut refs: Vec<&mut PlayerLoot> = self.players.iter_mut().collect();
        loot::round_begins(&self.world, &mut refs, &data, stage, index, &rounds);
    }

    /// After a player's fight against monsters: the orbs its deaths and health marks let go, in the order the fight let
    /// them go (engine_match.rs LootEvent: each Health change while marks are left, each death), opened and given in
    /// that order. The health listener is bound at the fight's start only when marks are left, and taken off once none
    /// is.
    pub fn after_fight(&mut self, m: &mut Match, p: usize, monsters: i64, events: &[crate::engine_match::LootEvent], charms: Option<&EngineCharms>) {
        use crate::engine_match::LootEvent;
        let w = &self.world;
        let mut batches = Vec::new();
        {
            let l = &mut self.players[p];
            let mut watch = loot::fight_begins(l, monsters);
            for e in events {
                match e {
                    LootEvent::Death => {
                        let died = loot::monster_died(w, l);
                        batches.push(loot::appear(w, l, died));
                    }
                    LootEvent::Share(share) if watch => {
                        let let_go = loot::health_changed(l, *share);
                        batches.push(loot::appear(w, l, let_go));
                        watch = !l.specific.is_empty() || (l.marks_on && !l.auto.is_empty());
                    }
                    LootEvent::Share(_) => {}
                }
            }
        }
        for (orb, riders) in batches.into_iter().flatten() {
            self.drops(m, p, &orb, &riders, charms);
        }
    }

    /// An orb drops for the player: it lies until it is collected, or is opened here and now (leave, collects_itself).
    pub fn drops(&mut self, m: &mut Match, p: usize, orb: &ObjRef, riders: &[ObjRef], charms: Option<&EngineCharms>) {
        if self.leave && !collects_itself(orb) {
            let since = charms.map_or(0.0, |c| c.shared.world.now.get());
            let loot = charms.and_then(|c| c.orb_drops(p, orb, riders));
            self.lying[p].push_back(LyingOrb { since, round: self.round_index, data: orb.clone(), riders: riders.to_vec(), loot });
        } else {
            self.open(m, p, orb, riders, 0, charms);
        }
    }

    /// The i-th of the player's lying orbs is opened (in the order they fell).
    pub fn open_lying(&mut self, m: &mut Match, p: usize, i: usize, charms: Option<&EngineCharms>) {
        if let Some(orb) = self.lying[p].remove(i) {
            let now = std::mem::replace(&mut self.round_index, orb.round);
            self.open_dropped(m, p, &orb.data, &orb.riders, 0, charms, orb.loot);
            self.round_index = now;
        }
    }

    /// An orb opened: its table picked, each pick given. The loot's AddedRewards (what rides on it) are granted first,
    /// then its DropDataTable picks, then its SpecificDrops; a reward that is a loot data is granted as a new loot,
    /// collected after this one.
    pub fn open(&mut self, m: &mut Match, p: usize, orb: &ObjRef, riders: &[ObjRef], depth: u32, charms: Option<&EngineCharms>) {
        self.open_dropped(m, p, orb, riders, depth, charms, None);
    }

    /// open, of an orb that dropped before (its object; None: it drops now).
    #[allow(clippy::too_many_arguments)]
    fn open_dropped(&mut self, m: &mut Match, p: usize, orb: &ObjRef, riders: &[ObjRef], depth: u32, charms: Option<&EngineCharms>, loot: Option<ObjRef>) {
        if depth > 4 {
            self.stat("orbs nested too deep", 1.0);
            return;
        }
        if depth == 0 && !self.leave {
            self.try_kept(m, p, charms);
        }
        // the army's scripts that wait for loot are told before anything is given, and after all of it
        let loot = loot.or_else(|| charms.and_then(|c| c.orb_drops(p, orb, riders)));
        if let (Some(c), Some(l)) = (charms, &loot) {
            c.orb_tried(m, p, l);
        }
        let before = charms.map_or_else(Vec::new, |c| c.orb_actors(p));
        let given = |m: &mut Match, d: &ObjRef| charms.map_or_else(|| d.clone(), |c| c.orb_reward(m, p, d));
        self.stat(&format!("orb {}", orb.name), 1.0);
        let converting_before = self.converting;
        self.converting = converts(orb);
        let later_before = std::mem::take(&mut self.later);
        for r in riders {
            self.give(m, p, r, depth, charms);
        }
        if let Some(table) = loaded(&self.world, &orb.get_n(crate::n!("DropDataTable"))) {
            let strategy = orb.get_n(crate::n!("TablePickStrategy")).i();
            let count = match orb.get_n(crate::n!("PickCount")) {
                Value::None => 1,
                v => v.i(),
            };
            let filters = orb.get_n(crate::n!("TableFilters")).items();
            let counts: HashMap<Name, i64> = self.players[p].pool.iter().map(|e| (e.item.name, e.count)).collect();
            *self.world.part::<ItemPoolCounts>("item pool counts").0.borrow_mut() = Some(counts);
            self.view.pool.set(&m.pool as *const Pool);
            self.view.shop.set((&m.players[p].shop as *const Shop, &*m.data as *const ShopData));
            // the pick sees the player and its army: the unlock filter lets the champions the player has unlocked
            // through
            let army = &m.players[p].shop.army;
            let unlocks = army.unlocks_on.then(|| (army.unlockable.clone(), army.unlocked.clone()));
            *self.world.part::<crate::unlocks::PickUnlocks>("pick unlocks").0.borrow_mut() = unlocks;
            let mut picked = pick_from_table(&self.world, &table, strategy, count, filters.clone(), Vec::new(), Vec::new(), None);
            // a player's luck steer (tft-match shop.rs Steer): the pick drawn again while it gives nothing wanted
            if let Some(steer) = m.players[p].shop.steer.as_ref().filter(|s| s.on) {
                let wanted = |v: &[Value]| v.iter().filter_map(|x| x.as_obj()).any(|d| steer.items.contains(&d.name) || steer.wants_unit(&m.players[p].shop.army, d.name));
                let mut left = steer.loot_redraws;
                while !wanted(&picked) && Steer::again(&mut left, &mut *m.rand) {
                    let again = pick_from_table(&self.world, &table, strategy, count, filters.clone(), Vec::new(), Vec::new(), None);
                    if wanted(&again) {
                        picked = again;
                    }
                }
            }
            if crate::env_once!("LOOT_DEBUG").is_some() {
                eprintln!("{} -> {:?}", orb.name, picked.iter().map(|x| x.as_obj().map(|o| o.name.as_str()).unwrap_or("?")).collect::<Vec<_>>());
            }
            self.view.pool.set(std::ptr::null());
            self.view.shop.set((std::ptr::null(), std::ptr::null()));
            *self.world.part::<ItemPoolCounts>("item pool counts").0.borrow_mut() = None;
            *self.world.part::<crate::unlocks::PickUnlocks>("pick unlocks").0.borrow_mut() = None;
            for d in picked {
                if let Some(d) = d.as_obj() {
                    let d = given(m, d);
                    self.give(m, p, &d, depth, charms);
                }
            }
        }
        for d in orb.get_n(crate::n!("SpecificDrops")).items() {
            if let Some(d) = loaded(&self.world, &d) {
                let d = given(m, &d);
                self.give(m, p, &d, depth, charms);
            }
        }
        self.settle(m, p, charms);
        self.converting = converting_before;
        self.orb_done(m, p, loot, &before, charms);
        // the loots this one granted, collected after it
        let nested = std::mem::replace(&mut self.later, later_before);
        for d in nested {
            self.open(m, p, &d, &[], depth + 1, charms);
        }
    }

    /// One reward given to the player; how many things it gave.
    fn give(&mut self, m: &mut Match, p: usize, d: &ObjRef, depth: u32, charms: Option<&EngineCharms>) -> usize {
        let img = self.world.image.clone();
        if img.is_a(d.cls, n!("TFTLootData")) {
            self.later.push(d.clone());
            return 1;
        }
        if img.is_a(d.cls, n!("TFTGameplayEffectPayloadData")) {
            let mut gold = 0.0;
            for e in d.get_n(crate::n!("Effects")).items() {
                if let Some(cls) = e.class_name() {
                    gold += self.gold_of_effect(cls);
                }
            }
            if gold != 0.0 {
                m.players[p].shop.gold += charms.map_or(gold, |c| c.coins_of_an_orb(p, gold));
                self.stat("gold", gold);
                return 1;
            }
        }
        if img.is_a(d.cls, n!("TFTGameplayAbilityPayloadData")) || img.is_a(d.cls, n!("TFTGameplayEffectPayloadData")) {
            // its abilities or effects go to the player's army, in its world
            let taken = charms.is_some_and(|c| c.give_payload(m, p, d));
            self.stat(if taken { "payloads given to the army" } else { "payloads not taken" }, 1.0);
            return taken as usize;
        }
        if img.is_a(d.cls, n!("TFTChampionData")) {
            if m.data.row_of(d.name).is_none() {
                self.stat(&format!("champions not in the shop table: {}", d.name), 1.0);
                return 0;
            }
            let shop = &mut m.players[p].shop;
            let id = shop.army.spawn(Unit::new(d.name));
            shop.army.units[id].set_pool_count(&mut m.pool, 1);
            // to the bench, or off the grid while the bench is full; the star-ups and who stays come after all of the
            // orb's grants (settle)
            if shop.army.bench_full() {
                shop.army.off_grid.push(id);
            } else {
                shop.army.bench_add(id, None);
            }
            shop.army.granted.push(id);
            self.granted.push((id, d.clone()));
            return 1;
        }
        if img.is_a(d.cls, n!("TFTArmoryKeyData")) {
            // an anvil: a TFTArmoryKey actor on the bench (armory.rs opens its armory when it is sold); its data bars
            // the board, so with the bench full it is not granted and waits in the orb (its cost is 0: nothing to pay)
            if m.players[p].shop.army.bench_full() {
                self.unplaced.push(d.clone());
                self.stat("rewards kept in their orb (no room)", 1.0);
                return 0;
            }
            m.players[p].shop.army.add_anvil(d.name, true);
            self.stat(&format!("anvils {}", d.name), 1.0);
            return 1;
        }
        if img.is_a(d.cls, n!("TFTItemData")) {
            // no place left on the item bench: it waits in the orb
            if !m.players[p].shop.army.item_bench_room(d.name) {
                self.unplaced.push(d.clone());
                self.stat("rewards kept in their orb (no room)", 1.0);
                return 0;
            }
            m.players[p].shop.army.item_bench.push(d.name);
            m.players[p].shop.army.items_granted.push(d.name); // told to the army world as granted (army_items.rs)
            self.items_given[p] += 1.0;
            if consumables::info(&self.world, d.name).is_some() {
                self.stat(&format!("consumables given: {}", d.name), 1.0);
            } else {
                self.stat("items", 1.0);
            }
            let ri = self.round_index;
            let w = &self.world;
            let l = &mut self.players[p];
            loot::given_from_pool(w, l, d);
            if loot::twice_in_a_round(w, l, d, ri) {
                let extra = loot::config(w).get(&n!("LootOnItemPoolRoundThresholdMet")).cloned().unwrap_or(Value::None).items();
                for x in extra {
                    if let Some(x) = loaded(&self.world, &x) {
                        self.give(m, p, &x, depth + 1, charms);
                    }
                }
            }
            return 1;
        }
        self.stat(&format!("not taken: {}", d.cls), 1.0);
        0
    }

    /// Can the player use the consumable at item-bench slot `bench_index` on a unit of its army: the item's target rule
    /// takes the unit (consumables.rs can_target) and, for a Duplicator, the army can add the copy (Army::can_take):
    /// with no room it would be given back. `actor`: the unit's actor in the army's world (EngineCharms::unit_actor),
    /// for the rules that ask its tags and traits.
    pub fn can_use_consumable(w: &World, m: &Match, p: usize, unit: UnitId, bench_index: usize, actor: Option<&ObjRef>) -> bool {
        let army = &m.players[p].shop.army;
        let Some(&item) = army.item_bench.get(bench_index) else { return false };
        let Some(c) = consumables::info(w, item) else { return false };
        let Some(u) = army.units.get(unit) else { return false };
        let t = consumables::Target { items: &u.items, data: u.data, on_bench: army.bench.contains(&unit), planning: army.planning, actor };
        // (nothing is dropped on a unit with DragDrop.Droppable.BlockItemDrops, neither an item nor a consumable)
        if u.is_charm || u.clone || u.no_items || !army.holds(unit) || !consumables::can_target_at(w, item, &t) {
            return false;
        }
        // on a holder without Item.Holder.Consumer (Ocean Song's instruments, the training dummies) nothing of it
        // starts and it is not used up; and it must fit the places (the Magic Egg has none). Such a drop would only
        // lose the consumable: it is not offered
        if let Some(r) = &army.item_rules {
            let h = r.holder(u.present_data());
            if !h.consumer || r.slots_of(item) > h.capacity {
                return false;
            }
        }
        c.kind != Kind::Duplicator || army.can_take(u.data, 1, 1)
    }

    /// The consumable at item-bench slot `bench_index` used up on a unit of player p's army (consumables.rs for what
    /// each does). Items moved or granted to the army go to the end of the item bench, in the order the ability
    /// hands them over; the consumable leaves the bench first. The Reforger draws the match's random numbers (this
    /// world's). False (nothing changed) when it cannot be used there, or when the game's scripts do it (Kind::Script:
    /// EngineCharms::use_item).
    pub fn use_consumable(&mut self, m: &mut Match, p: usize, unit: UnitId, bench_index: usize, actor: Option<&ObjRef>) -> bool {
        if !MatchLoot::can_use_consumable(&self.world, m, p, unit, bench_index, actor) {
            return false;
        }
        let item = m.players[p].shop.army.item_bench[bench_index];
        let kind = consumables::info(&self.world, item).map(|c| c.kind).unwrap_or(Kind::Held);
        // the Golden Remover is not used up: it stays where it is (consumables.rs Info::reusable)
        let reusable = consumables::info(&self.world, item).map_or(false, |c| c.reusable);
        let held: Vec<Name> = m.players[p].shop.army.units[unit].items.clone();
        let data = m.players[p].shop.army.units[unit].data;
        match kind {
            Kind::Remover => {
                let (stay, off) = consumables::remove(&self.world, &held);
                let army = &mut m.players[p].shop.army;
                if !reusable {
                    army.item_bench.remove(bench_index);
                }
                army.units[unit].items = stay;
                // (a Golden Remover has turned the army's Removers into Reforgers by its own army effect since it came
                // to the item bench: items.rs hold_item)
                army.item_bench.extend(off);
            }
            Kind::Reforger => {
                // the Reforger goes on the unit, whose items are reforged in their order (consumables::reforge; the
                // Reforger itself is a Consumable: not reforgeable), then it is destroyed
                let mut history = std::mem::take(&mut m.players[p].shop.army.reforge_history);
                let (stay, to_bench) = consumables::reforge(&self.world, &held, &mut history);
                let army = &mut m.players[p].shop.army;
                army.reforge_history = history;
                army.item_bench.remove(bench_index);
                army.units[unit].items = stay;
                army.item_bench.extend(to_bench);
            }
            Kind::Duplicator => {
                // GrantChampionToArmy: a one-star copy, given as the loot gives a champion (out of the shared pool)
                m.players[p].shop.army.item_bench.remove(bench_index);
                let shop = &mut m.players[p].shop;
                let id = shop.army.spawn(Unit::new(data));
                shop.army.units[id].set_pool_count(&mut m.pool, 1);
                shop.army.put_in(id); // (its star-up comes with the frame's settle: Env::step's follow)
            }
            Kind::Held | Kind::Script => return false,
        }
        self.stat(&format!("consumables used: {}", item), 1.0);
        true
    }

    /// The Gold an effect adds to its army (its modifiers on Gold, added, at level 1).
    fn gold_of_effect(&self, cls: Name) -> f64 {
        let defn = self.world.image.class_defaults(cls);
        let mut gold = 0.0;
        for m in crate::asc::modifiers(&defn) {
            let attr = crate::asc::attr_name(&m.get(crate::n!("Attribute")));
            let op = m.get(crate::n!("ModifierOp")).i();
            if attr == Some(n!("Gold")) && op == 0 {
                let mag = m.get(crate::n!("ModifierMagnitude"));
                gold += crate::asc::scalable(&self.world, &mag.get(crate::n!("ScalableFloatMagnitude")), 1.0);
            }
        }
        gold
    }
}
