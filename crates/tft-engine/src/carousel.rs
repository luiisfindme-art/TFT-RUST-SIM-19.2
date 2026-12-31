//! The carousel: the shared draft of rounds 2-4 .. 8-4: the champions and their items drawn, the release groups, the picks, what
//! a player that picks nothing is given, the champion and its item onto the bench.

use std::cell::Cell;
use std::rc::Rc;

use serde_json::{json, Value as J};
use tft_match::frame::{Match, Round};
use tft_match::shop::{Pool, Unit};
use tft_rng::SharedRand;

use crate::asc::fd;
use crate::image::Image;
use crate::n;
use crate::natives_shop::{ShopBridge, ShopPart};
use crate::tables::{loaded, pick_data, pick_from_table, NORMAL};
use crate::value::*;
use crate::world::World;

pub static CONFIG: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("BP_Config_Carousel18_C"));
/// the arrangements' TablePickCount: no carousel holds more
pub const MAX_UNITS: usize = 13;

pub fn config(w: &World) -> Rc<Fields> {
    w.image.class_defaults(Name::new(*CONFIG))
}

fn is_a(w: &World, o: &ObjRef, base: &str) -> bool {
    w.image.is_a_str(o.cls, base)
}

/// The entry of the stage whose table loads; else the last entry's table.
pub fn stage_table(w: &World, entries: &Value, stage: i64) -> Option<ObjRef> {
    let entries = entries.items();
    for e in &entries {
        if e.get(n!("StageNumber")).i() == stage {
            if let Some(t) = loaded(w, &e.get(n!("DataTable"))) {
                return Some(t);
            }
            break;
        }
    }
    entries.last().and_then(|e| loaded(w, &e.get(n!("DataTable"))))
}

/// The number of champions to spawn: the row of the config's ChampionSpawnCountDataTable (DT_19_CarouselChampSpawnCount) for the
/// stage (StageIndex; none: the last row, logged); its weights summed (a negative one as 0; sum 0: 0 champions, logged); r =
/// min(trunc(FRand() * sum), sum - 1); the first entry where r + 1 minus the weights before it is at most its weight gives the
/// count. No table: DefaultNumberOfChampionRewardsToSpawn.
pub fn spawn_count(w: &World, stage: i64) -> i64 {
    let odds = w.image.memo("carousel spawn counts", || {
        let c = config(w);
        let mut rows: Vec<(i64, Vec<(i64, i64)>)> = Vec::new();
        if let Some(Value::Struct(all)) = loaded(w, &fd(&c, n!("ChampionSpawnCountDataTable"))).map(|t| t.get_n(n!("@rows"))) {
            for r in all.borrow().values() {
                let entries = r.get(n!("ChampionSpawnCountOdds")).items();
                rows.push((r.get(n!("StageIndex")).i(), entries.iter().map(|e| (e.get(n!("ChampionCount")).i(), e.get(n!("RollWeight")).i())).collect()));
            }
        }
        (rows, fd(&c, n!("DefaultNumberOfChampionRewardsToSpawn")).i())
    });
    let Some((_, row)) = odds.0.iter().find(|r| r.0 == stage).or(odds.0.last()) else { return odds.1 };
    let sum: i64 = row.iter().map(|e| e.1.max(0)).sum();
    if sum == 0 {
        return 0;
    }
    tft_rng::tape::say("carousel count", String::new);
    let r = ((w.frand32() * sum as f32) as i64).min(sum - 1);
    let mut left = r + 1;
    for &(count, weight) in row {
        let after = left - weight;
        if after == 0 || left < weight {
            return count;
        }
        left = after;
    }
    0
}

/// The champions of the stage's draw.
pub fn draw_champions(w: &World, stage: i64) -> Vec<ObjRef> {
    let Some(table) = stage_table(w, &fd(&config(w), n!("ChampionDataTablesByStage")), stage) else { return Vec::new() };
    let mut out: Vec<ObjRef> = Vec::new();
    // The carousel's picks carry no army (only the pick data's own context objects, which Set 19 has none of, and the champions
    // chosen so far): the unlock filter refuses every unlockable champion without an army.
    for d in pick_from_table(w, &table, NORMAL, 1, Vec::new(), Vec::new(), Vec::new(), None) {
        let Some(d) = d.as_obj().cloned() else { continue };
        if is_a(w, &d, "TFTDataTablePickData") {
            let exclude: Vec<Value> = out.iter().map(|x| Value::Obj(x.clone())).collect();
            let got = pick_data(w, &d, exclude, Vec::new(), Some(n!("TFTCharacterData")));
            out.extend(got.iter().filter_map(|x| x.as_obj().cloned()).filter(|x| is_a(w, x, "TFTCharacterData")));
        } else if is_a(w, &d, "TFTCharacterData") {
            out.push(d);
        }
    }
    out
}

/// The items of the stage's draw.
pub fn draw_items(w: &World, stage: i64) -> Vec<ObjRef> {
    let Some(table) = stage_table(w, &fd(&config(w), n!("ItemDataTablesByStage")), stage) else { return Vec::new() };
    let got = pick_from_table(w, &table, NORMAL, 1, Vec::new(), item_context(w), Vec::new(), None);
    got.iter().filter_map(|x| x.as_obj().cloned()).filter(|x| is_a(w, x, "TFTItemData")).collect()
}

/// The count, the champions (cut to the count, then placed by arrange_champions), the items (cut to the count, then shuffled by
/// arrange_items); slot k's champion holds the k-th item; an empty slot spawns nothing; star level 1.
pub fn draw(w: &World, stage: i64) -> Vec<CarouselUnit> {
    let count = spawn_count(w, stage).max(0) as usize;
    let mut champions = draw_champions(w, stage);
    champions.truncate(count);
    let champions = arrange_champions(w, champions);
    let mut items = draw_items(w, stage);
    items.truncate(count);
    let items = arrange_items(w, items);
    champions.into_iter().enumerate().filter_map(|(k, c)| c.map(|c| CarouselUnit { champion: c, item: items.get(k).cloned(), star: 1 })).collect()
}

// ---------------------------------------------------------------------------------------------------- the round
/// One unit on the carousel: a champion, its star level, the item it holds.
#[derive(Clone)]
pub struct CarouselUnit {
    pub champion: ObjRef,
    pub item: Option<ObjRef>,
    pub star: u32,
}

/// A carousel under way: its units, the release groups (players, the first group let go first), who took what.
#[derive(Clone)]
pub struct CarouselRound {
    pub stage: i64,
    pub units: Vec<CarouselUnit>,
    pub groups: Vec<Vec<usize>>,
    /// unit -> the player that took it
    pub taken: Vec<Option<usize>>,
    /// (player, the unit it took), in the order taken
    pub chosen: Vec<(usize, usize)>,
    /// DoNotRelease players: never let go (given a unit at the end)
    pub held: Vec<usize>,
}

impl CarouselRound {
    pub fn new(stage: i64, units: Vec<CarouselUnit>, groups: Vec<Vec<usize>>) -> CarouselRound {
        let taken = vec![None; units.len()];
        CarouselRound { stage, units, groups, taken, chosen: Vec::new(), held: Vec::new() }
    }

    pub fn order(&self) -> Vec<usize> {
        self.groups.iter().flatten().copied().collect()
    }

    /// The players let go, in the release order: each may take a unit (a held one is given one at the end).
    pub fn deciders(&self) -> Vec<usize> {
        self.order().into_iter().filter(|p| !self.held.contains(p)).collect()
    }

    pub fn free(&self) -> Vec<usize> {
        (0..self.units.len()).filter(|&i| self.taken[i].is_none()).collect()
    }

    pub fn chosen_by(&self, p: usize) -> Option<usize> {
        self.chosen.iter().find(|(q, _)| *q == p).map(|x| x.1)
    }

    /// The player takes unit i: only a player of the carousel that has taken none, only a free unit.
    pub fn pick(&mut self, p: usize, i: usize) -> bool {
        if !self.deciders().contains(&p) || self.chosen_by(p).is_some() || i >= self.units.len() || self.taken[i].is_some() {
            return false;
        }
        self.taken[i] = Some(p);
        self.chosen.push((p, i));
        true
    }

    /// What a player sees of it.
    pub fn observe(&self) -> J {
        let units: Vec<J> = self
            .units
            .iter()
            .enumerate()
            .map(|(i, u)| json!({"data": u.champion.name.as_str(), "star": u.star, "item": u.item.as_ref().map(|x| x.name.as_str()), "taken_by": self.taken[i]}))
            .collect();
        json!({"stage": self.stage, "units": units, "groups": self.groups})
    }
}

/// ETFTCarouselReleaseRule: 1 ImmediateRelease, 2 FirstReleaseGroup, 3 DoNotRelease, 4 PriorityRelease.
pub const IMMEDIATE_RELEASE: i64 = 1;
pub const FIRST_RELEASE_GROUP: i64 = 2;
pub const DO_NOT_RELEASE: i64 = 3;
pub const PRIORITY_RELEASE: i64 = 4;

fn rule_of(rules: &[(usize, i64)], p: usize) -> i64 {
    rules.iter().find(|x| x.0 == p).map_or(0, |x| x.1)
}

/// Who is let go when (the release plan): the living players (player, standing) stable-sorted by Standing, the worst first, in
/// pairs, as their custom release rules (player, rule) change it. No random number is drawn.
pub fn release_groups(players: &[(usize, i64)], rules: &[(usize, i64)]) -> Vec<Vec<usize>> {
    let mut ranked = players.to_vec();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));
    let rank = |p: usize| ranked.iter().position(|x| x.0 == p).unwrap_or(0);
    let mut order = ranked.clone();
    order.sort_by_key(|x| if rule_of(rules, x.0) == PRIORITY_RELEASE { 0 } else { 1 });
    let (mut immediate, mut first, mut timed) = (Vec::new(), Vec::new(), Vec::new());
    for (i, &(p, _)) in order.iter().enumerate() {
        match rule_of(rules, p) {
            FIRST_RELEASE_GROUP => first.push(p),
            IMMEDIATE_RELEASE => immediate.push(p),
            _ => timed.push((i / 2, p)),
        }
    }
    let mut groups: Vec<Vec<usize>> = vec![immediate];
    let mut times: Vec<usize> = timed.iter().map(|x| x.0).collect();
    times.sort();
    times.dedup();
    for g in times {
        groups.push(timed.iter().filter(|x| x.0 == g).map(|x| x.1).collect());
    }
    if !first.is_empty() {
        if groups.len() == 1 {
            groups.push(Vec::new());
        }
        groups[1].extend(first);
    }
    groups
        .into_iter()
        .filter(|g| !g.is_empty())
        .map(|mut g| {
            g.sort_by_key(|&p| rank(p));
            g
        })
        .collect()
}

/// The players whose rule is DoNotRelease (Hard Bargain): their prison never opens.
pub fn held_players(players: &[(usize, i64)], rules: &[(usize, i64)]) -> Vec<usize> {
    players.iter().filter(|x| rule_of(rules, x.0) == DO_NOT_RELEASE).map(|x| x.0).collect()
}

/// The order of the units nobody took: items, one holding an item with Item.Equippable.Item.Component first, ShopTier, the higher
/// spawn index first; the last is given first.
fn leftover_key(c: &CarouselRound, i: usize) -> (i64, bool, i64, i64) {
    let unit = &c.units[i];
    let items = if unit.item.is_some() { 1 } else { 0 };
    let tag_x = unit.item.as_ref().map_or(false, |it| match it.get(n!("ItemTags")) {
        Some(t) => crate::tags::has(&crate::tags::names(&t), n!("Item.Equippable.Item.Component"), false),
        None => false,
    });
    let tier = match unit.champion.get_n(n!("ShopComponent")) {
        Value::Obj(shop) => shop.get_n(n!("ShopTier")).i(),
        _ => 0,
    };
    (items, !tag_x, tier, -(i as i64))
}

/// The departure: (player, unit) for every player in the release order; a player that took nothing is given the last of the units
/// nobody took (leftover_key). No random number is drawn.
pub fn finish(_w: &World, c: &mut CarouselRound) -> Vec<(usize, usize)> {
    let mut leftover: Vec<usize> = (0..c.units.len()).filter(|&i| c.taken[i].is_none()).collect();
    leftover.sort_by_key(|&i| leftover_key(c, i));
    for p in c.order() {
        if c.chosen_by(p).is_none() {
            if let Some(i) = leftover.pop() {
                c.taken[i] = Some(p);
                c.chosen.push((p, i));
            }
        }
    }
    c.order().into_iter().filter_map(|p| c.chosen_by(p).map(|i| (p, i))).collect()
}

/// The departure's grant: Destination Bench, no slot named, Fallback Overflow, 1 copy: a fresh 1-star onto the bench out of the
/// shared pool (with the bench full on the board's first free slot: see below), told to the scripts as any grant (Army::granted);
/// the carousel's own actor is destroyed and its item given to the army. Returns the unit's id.
pub fn grant(army: &mut tft_match::shop::Army, pool: &mut Pool, unit: &CarouselUnit) -> usize {
    let id = army.spawn(Unit::new(unit.champion.name));
    army.units[id].set_pool_count(pool, 1);
    // Onto the bench when it has room, else onto the board, the first free slot of the location (from 0 upward, slot = row * 7 +
    // column). No team-size test there (the planning's end trims the board).
    // A full bench refuses a copy that would complete a star-up too: the hand-out comes in a phase where a bench has no unit that
    // may merge (so nothing merges here: the star-ups come with a later phase's entry).
    if army.bench.len() < army.bench_room() {
        army.put_in(id);
    } else {
        let taken: Vec<(i32, i32)> = army.board.iter().filter_map(|&b| army.units[b].coord).collect();
        match (0..28).map(|k| (k / 7, k % 7)).find(|c| !taken.contains(c)) {
            Some(c) => {
                army.units[id].coord = Some(c);
                army.next_instant(); // the hand-out: one unit a player
                army.onto_board(id);
                army.granted.push(id);
            }
            None => army.put_in(id),
        }
    }
    if let Some(item) = &unit.item {
        army.item_bench.push(item.name);
    }
    id
}

// ---------------------------------------------------------------------------------------------------- in the match
/// The carousel world's view of the match's shared pool (set while a draw runs): a champion's weight is its copies
/// left (TFTShopPoolTableWeightCalculation).
struct PoolView {
    pool: Cell<*const Pool>,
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
        crate::raw_pointer_site("carousel pool_delta");
        // SAFETY: set from a live pool for the length of one draw, while nothing else uses it
        unsafe { (*p).delta.get(&data.name).copied().unwrap_or(0) }
    }
}

/// The match's carousel: a world of its own on the match's random numbers, seeing the match's shared pool.
pub struct MatchCarousel {
    pub world: World,
    view: Rc<PoolView>,
}

impl MatchCarousel {
    pub fn new(image: &Rc<Image>, rand: SharedRand) -> MatchCarousel {
        let world = World::new(image.clone(), Box::new(rand), false);
        let view = Rc::new(PoolView { pool: Cell::new(std::ptr::null()) });
        *world.part::<ShopPart>("shop").current.borrow_mut() = Some(view.clone());
        MatchCarousel { world, view }
    }

    /// A world seeing this pool, for a draw.
    pub fn with_pool<R>(&self, pool: &Pool, f: impl FnOnce(&World) -> R) -> R {
        self.view.pool.set(pool as *const Pool);
        let out = f(&self.world);
        self.view.pool.set(std::ptr::null());
        out
    }

    /// A carousel round begins: drawn with the match's pool; the living players (in the game's player list order,
    /// each with its standing) make the release groups, as their custom release rules (player, rule) change them.
    pub fn start(&mut self, m: &Match, r: &Round, rules: &[(usize, i64)]) -> CarouselRound {
        let players: Vec<(usize, i64)> = (0..m.players.len()).filter(|&p| !m.players[p].eliminated).map(|p| (p, m.players[p].standing as i64)).collect();
        // what the living players hold is left out of the items' draw
        let held: Vec<Name> = m.players.iter().filter(|pl| !pl.eliminated).flat_map(|pl| pl.shop.army.item_bench.iter().copied()).collect();
        *self.world.part::<HeldItems>("carousel held items").0.borrow_mut() = held;
        self.with_pool(&m.pool, |w| start(w, r.stage as i64, r.number as i64, &players, rules))
    }

    /// The carousel ends: the players that took nothing are given one, every player's champion and item granted.
    /// What each player was given (player, champion, item), in the release order.
    pub fn finish(&mut self, m: &mut Match, mut c: CarouselRound) -> Vec<(usize, Name, Option<Name>)> {
        let grants = finish(&self.world, &mut c);
        let mut out = Vec::new();
        for (p, i) in grants {
            let unit = c.units[i].clone();
            let pl = &mut m.players[p];
            grant(&mut pl.shop.army, &mut m.pool, &unit);
            out.push((p, unit.champion.name, unit.item.as_ref().map(|x| x.name)));
        }
        out
    }
}

/// A carousel round begins (its world at the round, seeing the match's pool): drawn, and the living players
/// (player, standing) in their release groups.
pub fn start(w: &World, stage: i64, number: i64, players: &[(usize, i64)], rules: &[(usize, i64)]) -> CarouselRound {
    w.stage.set(stage);
    w.round.set(number);
    let mut c = CarouselRound::new(stage, draw(w, stage), release_groups(players, rules));
    c.held = held_players(players, rules);
    c
}

// ---------------------------------------------------------------------------------------------------- the spawn's helpers
/// A champion's ShopTier (its shop component); None without one.
fn shop_tier(data: &ObjRef) -> Option<i64> {
    match data.get_n(n!("ShopComponent")) {
        Value::Obj(shop) => Some(shop.get_n(n!("ShopTier")).i()),
        _ => None,
    }
}

/// m of the free slots, evenly spaced.
fn spread(free: &[usize], m: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if m < 1 {
        return out;
    }
    let step = free.len() as f64 / m as f64;
    let mut x = 0.0f64;
    for _ in 0..m {
        out.push(free[(x + 0.5).floor() as usize]);
        x = step + x;
    }
    out
}

/// Where each champion stands: by ShopTier, the highest first, each group's last champion first into the slots spread() picks of
/// those still empty.
fn arrange_champions(_w: &World, champions: Vec<ObjRef>) -> Vec<Option<ObjRef>> {
    let mut slots: Vec<Option<ObjRef>> = vec![None; champions.len()];
    let mut groups: Vec<(i64, Vec<ObjRef>)> = Vec::new();
    for c in champions {
        if let Some(tier) = shop_tier(&c) {
            match groups.iter_mut().find(|(t, _)| *t == tier) {
                Some((_, g)) => g.push(c),
                None => groups.push((tier, vec![c])),
            }
        }
    }
    groups.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, mut group) in groups {
        let free: Vec<usize> = (0..slots.len()).filter(|&i| slots[i].is_none()).collect();
        for at in spread(&free, group.len()) {
            slots[at] = group.pop();
        }
    }
    slots
}

/// The items shuffled: for i = 0 .. n-2, j = RandHelper(n - i), a j other than 0 swaps items i and i + j.
fn arrange_items(w: &World, items: Vec<ObjRef>) -> Vec<ObjRef> {
    let mut out = items;
    let n = out.len();
    for i in 0..n.saturating_sub(1) {
        tft_rng::tape::say("carousel shuffle", String::new);
        let j = w.rand_helper((n - i) as i64) as usize;
        if j != 0 {
            out.swap(i, i + j);
        }
    }
    out
}

/// The item datas the players hold on their armies' item benches (the match tells it as a round begins).
#[derive(Default)]
pub struct HeldItems(pub std::cell::RefCell<Vec<Name>>);

/// The item pick's context: a TFTExcludedItemsDataTableContextComponent whose ExcludedItems are, for every player, the items held
/// by its army (the item bench; a pooled item skipped) whose data's ItemTags hold Item.Equippable.Item.Craftable, in player
/// order, a copy each.
fn item_context(w: &World) -> Vec<Value> {
    let held = w.part::<HeldItems>("carousel held items").0.borrow().clone();
    let craftable = n!("Item.Equippable.Item.Craftable");
    let items: Vec<Value> = held
        .iter()
        .filter_map(|nm| crate::items::find_item(w, &Value::Str(*nm)))
        .filter(|d| crate::items::item_tags(Some(d)).contains(&craftable))
        .map(Value::Obj)
        .collect();
    let comp = w.make_obj(
        n!("TFTExcludedItemsDataTableContextComponent"),
        Name::new("CarouselExcludedItems"),
        w.image.class_defaults(n!("TFTExcludedItemsDataTableContextComponent")),
        None,
    );
    comp.set(n!("ExcludedItems"), Value::new_list(items));
    vec![Value::Obj(comp)]
}
