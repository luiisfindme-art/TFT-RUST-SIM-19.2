//! Charms in a match (Set 19's are Baron Nashor's instruments: rows of the shop's table), and each player's army kept
//! in the match's one shared engine world (ArmyWorld: its own army, board, bridge and armory) that hears the shop's
//! events and whose charm scripts may act on the shop (ShopBridge).
//!
//! A charm's script may roll the shop from inside a shop event: a listener gets the shop and its environment
//! (tft-match's ShopHooks), and while the army's world runs, the bridge holds raw pointers to them: they are taken
//! from the listener's own `&mut` arguments, used only while those are not, and cleared after.

use std::cell::{Cell, RefCell};
use crate::fx::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use crate::fx::IndexMap;
use tft_match::frame::{Match, Round, Rules};
use tft_match::shop::{Currency, HookEnv, Pool, Shop, ShopData, ShopEnv, ShopHooks, Unit, UnitId, BOUGHT, CANNOT_AFFORD};
use tft_rng::{Rand, SharedRand};

use crate::asc::{self, actor_ext, asc_of};
use crate::image::Image;
use crate::n;
use crate::natives_board::{new_army, BENCH, BOARD};
use crate::natives_shop::{listeners_for, shop_event_for, ActiveArmy, Grants, ShopBridge, ShopPart};
use crate::py::*;
use crate::value::*;
use crate::world::{Board, World};

pub const PLANNING: i64 = 5;
/// how long a simple driver lets the match's world run after a pick (no number of the game: a player's turn moves the
/// planning clock itself, EngineCharms::planning_to)
pub const SECONDS: f64 = 3.0;
const TAKEN: [&str; 4] = ["Gold", "Health", "Exp", "ShopSellCostMultiplier"];
/// The army's numbers the match frame reads (see take_numbers): attributes of TFTArmyAttributes only effects change,
/// given to the army once from the match, taken back whenever the army's value is not the one taken last.
const ARMY_OWNED: [&str; 7] = ["HealthMax", "MaxInterest", "ExpCost", "ExpPerPurchase", "RerollCost", "MinimumTeamSize", "MaxTeamSizeBonus"];
/// a free re-roll as an effect (the shop config names /Set_Shared/Reroll/GE_RerollCostMod), whose level is its kind
/// (tft-match shop.rs REROLL_*)
const REROLL_COST_MOD: &str = "GE_RerollCostMod_C";

// a grant's delivery: ETFTGrantContentDeliveryDestination Board, and ETFTGrantContentFallbackDeliveryPolicy None and
// Overflow; orbs within orbs opened at most so deep (match_loot.rs)
const GRANT_BOARD: i64 = 2;
/// ETFTGrantContentFallbackDeliveryPolicy: None 0, Loot 1, Overflow 2, OverflowOffGrid 3
const TO_LOOT: i64 = 1;
const OVERFLOW: i64 = 2;
const OVERFLOW_OFF_GRID: i64 = 3;

/// The army locations a data may not stand in (its ArmyActorComponent.RestrictedArmyLocations, an ETFTArmyLocation
/// mask: the anvils bar the Board, the training dummy the Bench).
fn restricted_locations(d: &ObjRef) -> i64 {
    match d.get_n(n!("ArmyActorComponent")) {
        Value::Obj(c) => c.get_n(n!("RestrictedArmyLocations")).i(),
        _ => 0,
    }
}

/// The board's first free slot (from slot 0 upward, slot = row x 7 + column).
fn first_free_hex(army: &tft_match::shop::Army) -> Option<(i32, i32)> {
    let taken: Vec<(i32, i32)> = army.board.iter().filter_map(|&u| army.units[u].coord).collect();
    (0..28).map(|k| (k / 7, k % 7)).find(|c| !taken.contains(c))
}

/// Where a granted unit goes (place_champion): refused (the count to note), kept in an orb, or this unit at this
/// ETFTArmyLocation (OFF_GRID also for a copy that completes a star-up on a full bench: Army::star_ups places it).
enum Put {
    Refused(&'static str),
    Loot,
    At(UnitId, i64),
}

fn put_stat(loc: i64) -> &'static str {
    match loc {
        BOARD => "champions granted to the board",
        BENCH => "champions granted",
        _ => "champions granted off the grid",
    }
}

/// The army learns how many copies of a data make its next star (NumCopiesToStarUp), before its first unit comes in:
/// one with a row in the shop table is known already.
fn learn_copies(army: &mut tft_match::shop::Army, d: &ObjRef) {
    army.set_copies_needed(tft_match::Name::new(d.name.as_str()), match d.get_n(n!("NumCopiesToStarUp")) {
        Value::None => 3,
        v => v.i(),
    });
}

/// The unit grant's placing, the star-ups left to the caller. The location is the Board for Destination Board, and
/// for Default when the data's ArmyActorComponent.RestrictedArmyLocations bars the Bench (the training dummy); else
/// the Bench. There the place test: the data may not stand there: refused. Bench: room, or a copy that completes a
/// star-up; else "no room" (6) and the FallbackPolicy decides: Overflow the Board, OverflowOffGrid off the grid, Loot
/// packaged in the delivery's LootData orb, None not granted. In the planning (phase 5) a yes for a FULL bench (the
/// star-up's copy) takes the overflow delivery too when the policy is one of the two: the unit stands on the board
/// and the star-up leaves it there. Slot -1 takes the location's first free slot, with no team-size test (the
/// planning's end trims the board). Any live character data will do: one without a row in the shop table (a training
/// dummy, an egg, a golem) holds no copies of the pool.
fn place_champion(shop: &mut Shop, pool: &mut Pool, data: &ShopData, d: &ObjRef, star: u32, dest: i64, policy: i64) -> Put {
    let nm = tft_match::Name::new(d.name.as_str());
    let row = data.row_of(nm).is_some();
    learn_copies(&mut shop.army, d);
    let barred = restricted_locations(d);
    let mut to_board = dest == GRANT_BOARD || (dest == 0 && barred & BENCH != 0);
    let mut off_grid = false;
    if barred & (if to_board { BOARD } else { BENCH }) != 0 {
        return Put::Refused("champions not granted: the data may not stand there");
    }
    let room = if to_board { first_free_hex(&shop.army).is_some() } else { shop.army.can_take(nm, 1, star) };
    if room && !to_board && shop.army.planning && shop.army.bench_full() {
        to_board = policy == OVERFLOW;
        off_grid = policy == OVERFLOW_OFF_GRID;
    }
    if !room {
        match policy {
            OVERFLOW => to_board = true,
            OVERFLOW_OFF_GRID => {
                to_board = false;
                off_grid = true;
            }
            TO_LOOT => return Put::Loot,
            _ => return Put::Refused("champions not granted: no room"),
        }
    }
    let hex = if to_board { first_free_hex(&shop.army) } else { None };
    if to_board && (barred & BOARD != 0 || hex.is_none()) {
        return Put::Refused("champions not granted: board barred or full");
    }
    let mut u = Unit::new(nm);
    u.level = star;
    u.no_pool = !row;
    let id = shop.army.spawn(u);
    let copies = shop.army.copies_needed(nm).max(1).pow(star.saturating_sub(1));
    shop.army.units[id].set_pool_count(pool, copies);
    if to_board {
        shop.army.units[id].coord = hex;
        shop.army.onto_board(id); // (in the instant grant_now has set: one grant's champions have one board time)
        return Put::At(id, BOARD);
    }
    if !off_grid && !shop.army.bench_full() {
        shop.army.bench_add(id, None);
        return Put::At(id, BENCH);
    }
    shop.army.off_grid.push(id);
    Put::At(id, crate::natives_board::OFF_GRID)
}

const LOOT_DEPTH: i64 = 4;
/// take's passes over the grants handed out while it takes them (an engine guard, no game number)
const GRANT_PASSES: usize = 64;
/// the delivery of what a loot gives
const LOOT_REWARD: &str = "loot reward";

fn loot_reward() -> Value {
    Value::Str(Name::new(LOOT_REWARD))
}

fn is_loot_reward(v: &Value) -> bool {
    matches!(v, Value::Str(s) if s.as_str() == LOOT_REWARD)
}

fn frand(r: &mut dyn Rand) -> f32 {
    r.frand()
}

/// The Gold an effect adds to its army: its modifiers on Gold that add, at level 1 (match_loot.rs's gold_of_effect).
fn gold_of_effect(w: &World, cls: Name) -> f64 {
    let defn = w.image.class_defaults(cls);
    let mut gold = 0.0;
    for m in crate::asc::modifiers(&defn) {
        let attr = crate::asc::attr_name(&m.get(n!("Attribute")));
        if attr == Some(n!("Gold")) && m.get(n!("ModifierOp")).i() == 0 {
            gold += crate::asc::scalable(w, &m.get(n!("ModifierMagnitude")).get(n!("ScalableFloatMagnitude")), 1.0);
        }
    }
    gold
}

// ---------------------------------------------------------------------------------------------------- shared
/// What every player's charm side shares: the ONE match World, the image, the charms' paths and prices, the odds,
/// the counters, and the shared planning clock.
pub struct CharmShared {
    pub world: Rc<World>,
    pub image: Rc<Image>,
    pub rules: Arc<Rules>,
    pub data: Arc<ShopData>,
    pub rand: SharedRand,
    pub paths: HashMap<Name, Name>,
    info: RefCell<HashMap<Name, (f64, bool)>>,
    pub stats: RefCell<IndexMap<String, f64>>,
    /// every player's charm side, in the match's order (EngineCharms::new; Bridge::armies)
    pub players: RefCell<Vec<std::rc::Weak<PlayerCharms>>>,
    /// an orb a script gives lies on the player's board until it is collected (PlayerCharms::lying, Env::collect);
    /// false: it is opened as its grant is taken
    pub leave_loot: Cell<bool>,
    /// the players Stimmy has given (GA_StimmyEncounter_C: each army once)
    stimmy_given: RefCell<Vec<usize>>,
    /// seconds already elapsed in the current planning phase on the shared match world
    pub planning_run: Cell<f64>,
    /// the match's clock as the round began (Match::now)
    round_began: Cell<f64>,
    /// the world's time as the round's planning began, where the players act through the phases after it too (Env): the match's clock
    /// goes on in those. None: it stands at the planning's end until the next round.
    pub(crate) planning_from: Cell<Option<f64>>,
    /// whether the shared world has been initialized with a round yet
    round_set: Cell<bool>,
    /// A loot orb a script hands out is not opened by the frame but held here (player, the orb's TFTLootData name,
    /// its added rewards' names, how many picks its table draws), for the caller to give its content.
    pub hold_loot: Cell<bool>,
    /// The match follows given data: its clock and its players' choices come from outside
    pub record_play: Cell<bool>,
    pub loot_held: RefCell<Vec<HeldLoot>>,
    /// Players whose traits are looked at again when the world leaves the combat phase: those with no fight board in
    /// it (lifted: a bye, a one-sided pairing), whose trait effects go back on, and those who fought, whose units
    /// come home and take again what they lost at their death.
    pub(crate) pending_trait_restore: RefCell<Vec<usize>>,
    /// the round's fights that are over and whose boards still stand (engine_match.rs FightsLeft), until phase 12
    pub(crate) fights_left: RefCell<Option<crate::engine_match::FightsLeft>>,
    /// the fights' boards are gone: what only their ended things hold goes too, before the next phase (EngineCharms::collect)
    to_collect: Cell<bool>,
    /// the monsters' armies that wait for the round's fights
    pub monsters: RefCell<Vec<crate::engine_match::MonsterArmy>>,
    /// the top-four ceremony has been (once a match)
    top_four_shown: Cell<bool>,
    /// the players it shows now, whose shops take no command
    top_players: RefCell<Vec<usize>>,
}

/// a shown player's shop has this tag while the top-four ceremony runs.
const TOP_CEREMONY: &str = "Shop.Disable.Temporary.TopCeremony";

/// A loot orb held for the caller (CharmShared::hold_loot).
#[derive(Clone, Debug)]
pub struct HeldLoot {
    pub player: usize,
    pub orb: Option<String>,
    pub rewards: Vec<String>,
    pub picks: i64,
    /// gold coins (SpawnGoldCoins with Default collection timing): their gold
    pub gold: f64,
}

impl CharmShared {
    pub fn new(image: Rc<Image>, rules: Arc<Rules>, data: Arc<ShopData>, rand: SharedRand) -> Rc<CharmShared> {
        let mut paths = HashMap::default();
        for p in &image.raw_order {
            if image.raw[p]["class"].as_str() == Some("TFTCharmData") {
                paths.insert(Name::new(p.as_str().rsplit('.').next().unwrap_or("")), *p);
            }
        }
        let world = Rc::new(World::new(image.clone(), Box::new(rand.clone()), false));
        // every arena stands at its place in the world (board.rs world_frame): scripts use the zero vector
        world.grid.world_frame.set(true);
        world.player_controllers.set(true); // the players have their controllers, as in a match
        world.tick_places_of_a_match();
        crate::tables::use_standard_modifiers(&world);
        world.phase.set(PLANNING);
        // the unlock filter with no army refuses these from the match's first pick on (round 1-1's encounter runs
        // before any army world starts its unlocks)
        crate::unlocks::note_unlockable_datas(&world);
        Rc::new(CharmShared {
            world,
            image,
            rules,
            data,
            rand,
            paths,
            info: RefCell::new(HashMap::default()),
            stats: RefCell::new(IndexMap::default()),
            players: RefCell::new(Vec::new()),
            leave_loot: Cell::new(false),
            stimmy_given: RefCell::new(Vec::new()),
            planning_run: Cell::new(0.0),
            round_began: Cell::new(0.0),
            planning_from: Cell::new(None),
            round_set: Cell::new(false),
            hold_loot: Cell::new(false),
            record_play: Cell::new(false),
            loot_held: RefCell::new(Vec::new()),
            pending_trait_restore: RefCell::new(Vec::new()),
            fights_left: RefCell::new(None),
            to_collect: Cell::new(false),
            monsters: RefCell::default(),
            top_four_shown: Cell::new(false),
            top_players: RefCell::new(Vec::new()),
        })
    }

    /// The round's fight boards let go, when they still stand (FightsLeft::leave). Every player's shop is in reach
    /// (EngineCharms::in_all_ctx).
    pub(crate) fn leave_fights(&self, w: &World) {
        let left = self.fights_left.borrow_mut().take();
        if let Some(l) = left {
            l.leave(w, self);
            self.to_collect.set(true);
        }
    }

    /// The match's clock now, inside a planning to the frame.
    fn clock(&self) -> f64 {
        let w = &self.world;
        self.round_began.get()
            + match self.planning_from.get() {
                _ if w.phase.get() == PLANNING => w.now.get() - w.phase_start.get(),
                Some(from) => w.now.get() - from,
                None => self.planning_run.get(),
            }
    }

    /// The units used up in star-ups go back to the pool a second later (MergedChampionDestroyDelaySeconds), whoever's they were: before
    /// a roll that a script starts while the world runs, for every player whose shop is in reach.
    fn copies_return(&self) {
        for pc in self.players.borrow().iter().filter_map(std::rc::Weak::upgrade) {
            let Some(sc) = pc.aw.borrow().as_ref().and_then(|aw| aw.bridge.ctx.get()) else { continue };
            // SAFETY: see Bridge::with; nothing else holds the shop here.
            unsafe { (*sc.shop).army.advance(self.clock(), &mut *sc.pool) };
        }
    }

    /// A shown player's shop is shut or open again, through its army's bridge (every player's shop is in reach:
    /// EngineCharms::in_all_ctx).
    fn top_players_shops(&self, shut: bool) {
        let shown = if shut { self.top_players.borrow().clone() } else { std::mem::take(&mut *self.top_players.borrow_mut()) };
        for pc in self.players.borrow().iter().filter_map(std::rc::Weak::upgrade).filter(|pc| shown.contains(&pc.player_index)) {
            let Some(sc) = pc.aw.borrow().as_ref().and_then(|aw| aw.bridge.ctx.get()) else { continue };
            // SAFETY: see Bridge::with; nothing else holds the shop here.
            let shop = unsafe { &mut *sc.shop };
            if shut {
                shop.set_disable_tag(TOP_CEREMONY);
            } else {
                shop.clear_disable_tag(TOP_CEREMONY);
            }
        }
    }

    pub fn stat(&self, k: &str, v: f64) {
        *self.stats.borrow_mut().entry(k.to_owned()).or_insert(0.0) += v;
    }

    /// (price, True when the slot is not rolled again after the purchase).
    pub fn info(&self, w: &World, name: Name) -> (f64, bool) {
        if let Some(x) = self.info.borrow().get(&name) {
            return *x;
        }
        let data = self.paths.get(&name).and_then(|p| self.image.object(*p));
        let got = match data {
            Some(d) => {
                let price = crate::tables::shop_cost(w, &d).map_or(0.0, |c| c.0);
                (price, crate::tables::data_tags(&d).contains(&n!("Charm.NoRollShopAfterPurchase")))
            }
            None => (0.0, false),
        };
        self.info.borrow_mut().insert(name, got);
        got
    }

    /// The supplied players' traits on their home boards again (refresh_home_board_traits): at the combat phase's end, or
    /// right after a fight outside that phase.
    pub(crate) fn restore_planning_traits_for(&self, w: &World, players: &[usize]) {
        let aws: Vec<Rc<ArmyWorld>> = {
            let list = self.players.borrow();
            players
                .iter()
                .filter_map(|&p| list.get(p).and_then(std::rc::Weak::upgrade).and_then(|pc| pc.aw.borrow().clone()))
                .collect()
        };
        for aw in aws {
            refresh_home_board_traits(w, &aw, true);
        }
    }

    pub(crate) fn restore_pending_planning_traits(&self, w: &World) {
        let players = std::mem::take(&mut *self.pending_trait_restore.borrow_mut());
        if !players.is_empty() {
            self.restore_planning_traits_for(w, &players);
        }
    }
}

/// The army's traits counted again on its home board; `apply_effects`: their effects may stand there (not while the
/// combat phase runs and the player has no fight: lift_traits).
fn apply_home_board_traits(w: &World, board: &Rc<Board>, kept: &crate::traits::KeptTraits, apply_effects: bool) {
    if apply_effects {
        crate::traits::setup_traits(w, board, Some(kept));
    } else {
        crate::traits::setup_traits_counts_only(w, board, kept);
    }
}

fn refresh_home_board_traits(w: &World, aw: &ArmyWorld, apply_effects: bool) {
    if aw.deployed() {
        return; // its traits stand on a fight's board; counted again when it is home
    }
    let hb = aw.board.borrow().clone();
    if let Some(hb) = hb {
        apply_home_board_traits(w, &hb, &aw.traits, apply_effects);
        refresh_army(w, &aw.army);
    }
}

/// The refresh of a player's army: a unit added, moved or taken out: the magnitudes that hang on the army's refresh,
/// then its target effects look for their targets again.
fn refresh_army(w: &World, army: &ObjRef) {
    w.refresh_army(army);
}

/// The actor is gone (destroyed).
fn gone_actor(x: &ObjRef) -> bool {
    x.ext_ref().map_or(true, |e| e.actor().map_or(true, |a| a.destroyed.get()))
}

/// The army entry of an actor in the army's list (@actors: the actor, its ETFTArmyLocation, its slot, its Lifetime): its
/// location, 0 with no entry.
fn location(army: &ObjRef, x: &ObjRef) -> i64 {
    let list = army.props().get(&n!("@actors")).cloned().unwrap_or(Value::None).items();
    let mine = |e: &&Value| e.items().first().and_then(|v| v.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, x));
    list.iter().find(mine).and_then(|e| e.items().get(1).map(|v| v.i())).unwrap_or(0)
}

/// The actor's entry takes this location where it stands in the list; a new one joins at the end, Permanent.
fn set_location(army: &ObjRef, x: &ObjRef, loc: i64) {
    let got = army.props().get(&n!("@actors")).cloned();
    let l = match got {
        Some(Value::List(l)) => l,
        _ => {
            let l = Rc::new(RefCell::new(Vec::new()));
            army.set(n!("@actors"), Value::List(l.clone()));
            l
        }
    };
    let mut l = l.borrow_mut();
    let at = l.iter().position(|e| e.items().first().and_then(|v| v.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, x)));
    match at {
        Some(i) => {
            let mut v = l[i].items();
            v[1] = int(loc);
            l[i] = Value::new_list(v);
        }
        None => l.push(Value::new_list(vec![Value::Obj(x.clone()), int(loc), int(0), int(crate::natives_more::PERMANENT)])),
    }
}

/// The actor's entry has this slot: the hex's number (row x 7 + column) or the bench's spot.
fn set_slot(army: &ObjRef, x: &ObjRef, slot: i64) {
    if let Some(Value::List(l)) = army.props().get(&n!("@actors")).cloned() {
        for e in l.borrow_mut().iter_mut() {
            let mut v = e.items();
            if v.first().and_then(|v| v.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, x)) {
                v[2] = int(slot);
                *e = Value::new_list(v);
                return;
            }
        }
    }
}

fn drop_location(army: &ObjRef, x: &ObjRef) {
    if let Some(Value::List(l)) = army.props().get(&n!("@actors")).cloned() {
        l.borrow_mut().retain(|e| !e.items().first().and_then(|v| v.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, x)));
    }
}

/// The army's step of a re-made unit: the old actor is moved off the grid, then the new one is added at the location,
/// slot and lifetime it had: two ordinary adds, each with its events: for a unit of the board the board change (whose
/// last listener counts the traits) and the location change of the one, then the new one's slot events, added, board
/// change and location change; for one elsewhere no board event. An old actor with no entry gives none. `counted`:
/// the army counts its size again (each add does), before anybody hears of it: with false once the old one is off the
/// board and the new one not there, so that a unit over the size is let in; with true once the new one stands.
fn replace_in_army(w: &World, army: &ObjRef, old: &ObjRef, new: &ObjRef, counted: &dyn Fn(bool)) {
    use crate::army_events as AE;
    let list = || army.props().get(&n!("@actors")).cloned().unwrap_or(Value::None);
    let mine = |e: &&Value| e.items().first().and_then(|v| v.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, old));
    let Some(mut entry) = list().items().iter().find(mine).map(|e| e.items()) else { return };
    let loc = entry[1].i();
    let (me, out, comes) = (Value::Obj(army.clone()), Value::Obj(old.clone()), Value::Obj(new.clone()));
    let place = {
        let e = old.ext_ref().unwrap();
        let x = e.actor().unwrap();
        x.board().filter(|_| loc == BOARD).zip(x.coord.get())
    };
    if let Some((b, _)) = &place {
        off_board(w, b, old);
    }
    if loc != crate::natives_board::OFF_GRID {
        set_location(army, old, crate::natives_board::OFF_GRID);
        if loc == BOARD {
            counted(false);
            AE::broadcast(w, AE::BOARD_CHANGED, &[me.clone(), Value::None, Value::None, out.clone()]);
        }
        AE::broadcast(w, AE::LOCATION_CHANGED, &[me.clone(), out, int(loc), int(crate::natives_board::OFF_GRID)]);
        refresh_army(w, army);
        crate::units::set_army_location(w, old, crate::natives_board::OFF_GRID);
    }
    entry[0] = comes.clone();
    if let Value::List(l) = list() {
        l.borrow_mut().push(Value::new_list(entry));
    }
    match &place {
        Some((b, c)) => stand(w, b, new, *c),
        // (its bench slot, at the slot's height)
        None => {
            let (n_, o_) = (new.ext_ref().unwrap(), old.ext_ref().unwrap());
            n_.actor().unwrap().pos.set(o_.actor().unwrap().pos.get());
            n_.actor().unwrap().pos_z.set(o_.actor().unwrap().pos_z.get());
        }
    }
    if loc == BOARD {
        counted(true);
    }
    AE::broadcast(w, AE::ADDED_TO_ARMY, &[me.clone(), comes.clone()]);
    if loc == BOARD {
        AE::broadcast(w, AE::BOARD_CHANGED, &[me.clone(), comes.clone(), Value::Bool(crate::natives_more::overflows(new)), Value::None]);
    }
    AE::broadcast(w, AE::LOCATION_CHANGED, &[me, comes, int(0), int(loc)]);
    refresh_army(w, army);
    crate::units::set_army_location(w, new, loc);
}

/// A unit stands on this hex of its army's home board (as build_unit puts one there): its slot tells its events when the
/// hex is a new one (ActorN::set_coord).
fn stand(w: &World, board: &Rc<Board>, u: &ObjRef, c: (i32, i32)) {
    let e = u.ext_ref().unwrap();
    let ac = e.actor().unwrap();
    ac.team.set(0);
    *ac.board.borrow_mut() = Some(Rc::downgrade(board));
    ac.left.set(false);
    ac.home_slot.set((c.0 * w.grid.cols + c.1) as i64);
    ac.pos.set(w.grid.position_for(board.arena.get(), c));
    ac.pos_z.set(0.0); // (a bench stands higher)
    u.props_mut().shift_remove(&n!("@bench_seat"));
    crate::natives_tft::grid_placed(w, u, ac.pos.get());
    if !board.units.borrow().iter().any(|x| Rc::ptr_eq(x, u)) {
        ac.list_index.set(board.units.borrow().len());
        board.units.borrow_mut().push(u.clone());
    }
    ac.shown.set(Some(c));
    ac.set_coord(w, Some(c));
}

/// The loose tag Army.Actor.Overflow (and the entry's flag) on a unit's actor: true when it changed.
pub(crate) fn set_overflow(w: &World, u: &ObjRef, over: bool) -> bool {
    let (Some(s), tag) = (asc_of(u), n!("Army.Actor.Overflow")) else { return false };
    if s.tags.has_exact(tag) == over {
        return false;
    }
    if over {
        s.tags.add1(w, tag);
    } else {
        s.tags.remove1(w, tag);
    }
    true
}

/// A unit leaves its army's home board: its slot is free, the board's list has it no more.
fn off_board(w: &World, board: &Rc<Board>, u: &ObjRef) {
    let e = u.ext_ref().unwrap();
    let ac = e.actor().unwrap();
    ac.set_coord(w, None);
    ac.left.set(true);
    board.units.borrow_mut().retain(|x| !Rc::ptr_eq(x, u));
    *ac.board.borrow_mut() = None;
}

/// The end of an actor that left the match: who watches it is told, its running abilities end, then it is gone.
pub(crate) fn end_actor(w: &World, x: &ObjRef) {
    // a unit goes by the whole end of its life (natives_more::destroy): its effects and abilities with it, so what
    // they had bound to the round's lists is unbound there and then, and the lists' last entries take those places
    // (army_events::compact)
    if x.cls == n!("TFTCharacter") {
        return crate::natives_more::destroy(w, x);
    }
    crate::army_events::watched_gone(w, x);
    if let Some(s) = asc_of(x) {
        let specs: Vec<_> = s.specs.borrow().clone();
        for spec in specs {
            let insts: Vec<_> = spec.instances.borrow().clone();
            for inst in insts {
                if asc::ability_of(&inst).map_or(false, |x| x.active.get()) {
                    s.end_ability(w, &inst, true);
                }
            }
        }
    }
    let e = x.ext_ref().unwrap();
    let a = e.actor().unwrap();
    a.destroyed.set(true);
    w.actors.borrow_mut().retain(|y| !Rc::ptr_eq(y, x));
    w.move_unregister(a.key); // its end play
    unit_returned(w, x); // back in the pool
}

/// A unit stands on this slot of its army's bench, off every board: `at` as ArmyWorld::bench_seat has it.
fn sit(w: &World, at: (usize, bool), u: &ObjRef, k: i32) {
    crate::natives_board::seat_on_bench(w, u, at.0, at.1, k);
    u.ext_ref().unwrap().actor().unwrap().team.set(if at.1 { 0 } else { 1 });
}

/// The merge on the unit a star-up leaves, between the pre star-up and the star-up events and while the used copies
/// still hold their numbers and effects:
/// 1. each attribute of the unit takes the largest BASE value of the copies, but those of the config's
///    AttributeCombineRules.UseParentValue (ManaMax, ManaStarting, Mana): one instant override, worked out before it is
///    written;
/// 2. (the used copies' Actor.Effect.PersistThroughStarUp effects, the Stats On Stats boosters, are lost)
/// 3. Level + 1 (`level`: the unit's new star level; none for an actor made at it already), whose change reaches its data's
///    effects and abilities;
/// 4. the TFTCombinableEffectComponent merge (combinable.rs).
fn star_up_merge(w: &World, stays: &ObjRef, used: &[ObjRef], level: Option<u32>) {
    let Some(s) = asc_of(stays) else { return };
    let parents = [n!("ManaMax"), n!("ManaStarting"), n!("Mana"), n!("Level")];
    let copies: Vec<Rc<asc::AscN>> = used.iter().filter_map(asc_of).collect();
    let mut set: Vec<(Name, f64)> = Vec::new();
    for (k, v) in s.attrs.borrow().iter() {
        if parents.contains(k) {
            continue;
        }
        let most = copies.iter().filter(|c| c.has_attr(*k)).map(|c| c.base(*k)).fold(v[0], f64::max);
        if most != v[0] {
            set.push((*k, most));
        }
    }
    for (k, v) in set {
        s.set_base(w, k, v);
    }
    if let Some(l) = level.filter(|_| s.has_attr(n!("Level"))) {
        s.set_base(w, n!("Level"), l as f64);
    }
    crate::combinable::merge(w, Some(stays), used, stays);
}

// ---------------------------------------------------------------------------------------------------- the manager
/// What a player has of charms.
#[derive(Default)]
pub struct CharmManager {
    /// The charms his army has, by their data, in the order they came: each stays as long as one of its abilities
    /// runs (the five instruments for the match).
    pub bought: RefCell<Vec<Name>>,
}

// ---------------------------------------------------------------------------------------------------- the army's world
/// Where the shop is while the army's world runs (raw: taken from a listener's own arguments, see the top).
#[derive(Clone, Copy)]
pub(crate) struct ShopCtx {
    shop: *mut Shop,
    data: *const ShopData,
    pool: *mut Pool,
    rand: *mut dyn Rand,
}

/// The engine's side of a player's shop.
pub struct Bridge {
    pc: RefCell<std::rc::Weak<PlayerCharms>>,
    ctx: Cell<Option<ShopCtx>>,
    /// the Currency of the roll a script asked for, while it runs
    currency: RefCell<Value>,
}

impl Bridge {
    /// The items of the match unit this actor stands for (false: it stands for none).
    fn unit_items(&self, actor: &ObjRef, f: impl FnOnce(&mut Vec<tft_match::Name>) -> bool) -> bool {
        let Some(aw) = self.pc().aw.borrow().clone() else { return false };
        let Some(id) = aw.units.borrow().iter().find(|(_, a)| Rc::ptr_eq(a, actor)).map(|(u, _)| *u) else { return false };
        self.with(|s, _, _, _| s.army.units.get_mut(id).map_or(false, |u| f(&mut u.items))).unwrap_or(false)
    }

    fn pc(&self) -> Rc<PlayerCharms> {
        self.pc.borrow().upgrade().expect("the player's charms")
    }

    /// The shop context a script's call works on now: this bridge's, with the pool and the random numbers of the shop hook
    /// whose event runs (see with).
    fn live(&self) -> Option<ShopCtx> {
        let Some(c) = self.ctx.get() else {
            // No shop is in reach: the world is run for another player alone, or from outside the match. Nothing is
            // done and it is counted (Env::stats), so a script cut off from its shop shows. A bridge is made with
            // no context for this reason: the one it was made with pointed into the match as it lay at that moment,
            // and a restored match (Env::restore) lies elsewhere.
            if let Some(pc) = self.pc.borrow().upgrade() {
                pc.shared.stat("shop calls with no shop in reach", 1.0);
                if std::env::var_os("FUZZ_TRACE").is_some() {
                    let w = &pc.shared.world;
                    println!("NO SHOP IN REACH, player {}, {}-{} phase {}, scripts {}: {}", pc.player_index, w.stage.get(), w.round.get(), w.phase.get(), w.vm.running(), std::backtrace::Backtrace::force_capture());
                }
            }
            return None;
        };
        // A call made while a shop hook's event runs (PlayerCharms::send pushes the context the hook rebuilt from its
        // own live &mut arguments, ctx_of) takes the pool and the random numbers, and the shop when it is that
        // hook's, from that live context, not from the pointers stored in this bridge: in_all_ctx gives every
        // player's bridge the same pool and random-number pointers, so a script in one player's shop call that
        // reached another player's bridge would otherwise make a second &mut Pool / &mut dyn Rand beside the hook's.
        let live = ACTIVE.with(|a| a.borrow().last().copied());
        Some(match live {
            Some(o) => ShopCtx { shop: if std::ptr::eq(o.shop, c.shop) { o.shop } else { c.shop }, data: c.data, pool: o.pool, rand: o.rand },
            None => c,
        })
    }

    fn with<R>(&self, f: impl FnOnce(&mut Shop, &ShopData, &mut Pool, &mut dyn Rand) -> R) -> Option<R> {
        let c = self.live()?;
        // SAFETY: the pointers come from the &mut arguments of the listener (or match hook) now running the army's
        // world; that caller does not touch them until the world returns, and the context is cleared after it. Inside a
        // hook's event they come from the hook's own arguments, which the hook does not use until the event returns.
        unsafe { Some(f(&mut *c.shop, &*c.data, &mut *c.pool, &mut *c.rand)) }
    }
}

thread_local! {
    /// The live shop contexts of the shop hooks whose events run now (PlayerCharms::send), innermost last.
    static ACTIVE: RefCell<Vec<ShopCtx>> = const { RefCell::new(Vec::new()) };
}

impl ShopBridge for Bridge {
    fn with_reforge_history(&self, f: &mut dyn FnMut(&mut Vec<Vec<Name>>)) -> bool {
        self.with(|s, _, _, _| f(&mut s.army.reforge_history)).is_some()
    }
    fn team_size(&self) -> Option<(i64, i64)> {
        let pc = self.pc();
        self.with(|s, _, _, _| pc.team_numbers(s))
    }
    fn slots(&self) -> i64 {
        self.with(|s, _, _, _| s.slots.len() as i64).unwrap_or(0)
    }
    fn roll(&self, _w: &World, player_initiated: bool, price: f64, currency: Value) {
        *self.currency.borrow_mut() = currency;
        let pc = self.pc();
        let now = pc.shared.clock();
        pc.shared.copies_return();
        let mut hooks = PlayerHooks(pc.clone());
        self.with(|s, _, _, _| pc.rows_for_a_roll(s));
        self.with(|s, d, p, r| s.roll(&mut ShopEnv { data: d, pool: p, rand: r, hooks: &mut hooks }, player_initiated, now, price));
        *self.currency.borrow_mut() = Value::None;
    }
    fn roll_slot(&self, _w: &World, index: i64, player_initiated: bool) {
        let pc = self.pc();
        pc.shared.copies_return();
        let mut hooks = PlayerHooks(pc.clone());
        self.with(|s, _, _, _| pc.rows_for_a_roll(s));
        self.with(|s, d, p, r| s.roll_slot(&mut ShopEnv { data: d, pool: p, rand: r, hooks: &mut hooks }, index as usize, player_initiated));
    }
    fn set_data(&self, _w: &World, index: i64, data: Option<ObjRef>) {
        let pc = self.pc();
        pc.ledger.borrow_mut().shop += 1;
        self.with(|s, d, p, _| match &data {
            None => s.set_actor_in_shop(p, index as usize, None),
            Some(dd) if dd.cls == n!("TFTCharmData") => {
                let id = s.army.spawn(charm_unit(dd.name));
                s.set_actor_in_shop(p, index as usize, Some(id));
            }
            Some(dd) if d.row_of(dd.name).is_some() => s.set_actor(p, index as usize, Some(dd.name)),
            Some(dd) => {
                pc.shared.stat(&format!("set into the shop and not a thing of the shop: {}", dd.cls), 1.0);
                s.set_actor_in_shop(p, index as usize, None);
            }
        });
        if let Some(sc) = self.ctx.get() {
            pc.bridge_slot_changed(sc, index as usize);
        }
    }
    fn restore_pick(&self, _w: &World, index: i64, data: &ObjRef) -> bool {
        let mut hooks = PlayerHooks(self.pc());
        self.with(|s, d, p, r| s.restore_pick(&mut ShopEnv { data: d, pool: p, rand: r, hooks: &mut hooks }, index as usize, data.name)).unwrap_or(false)
    }
    fn data_at(&self, _w: &World, index: i64) -> Value {
        let pc = self.pc();
        let thing = self.with(|s, _, _, _| s.slots[index as usize].actor.map(|id| (id, s.army.units[id].data, s.army.units[id].is_charm))).flatten();
        pc.data_of(thing)
    }
    fn actor_at(&self, w: &World, index: i64) -> Value {
        let pc = self.pc();
        let thing = self.with(|s, _, _, _| s.slots[index as usize].actor.map(|id| (id, s.army.units[id].data, s.army.units[id].is_charm))).flatten();
        pc.actor_of(w, self.ctx.get(), thing)
    }
    fn free_rerolls(&self, _w: &World, count: i64, price: f64) {
        self.with(|s, _, _, _| s.add_free_rerolls(count, price));
        self.pc().shared.stat("free re-rolls given", count as f64);
    }
    fn reroll_modifiers(&self, _w: &World, count: i64, price: f64, lifetime: u8) {
        self.with(|s, _, _, _| s.add_reroll_modifiers(count, price, lifetime));
        self.pc().shared.stat("free re-rolls given", count as f64);
    }
    fn locked(&self) -> bool {
        self.with(|s, _, _, _| s.locked).unwrap_or(false)
    }
    fn pool_delta(&self, data: &ObjRef) -> i64 {
        self.with(|_, _, p, _| p.delta.get(&tft_match::Name::new(data.name.as_str())).copied().unwrap_or(0)).unwrap_or(0)
    }
    fn unlock_weight(&self, data: &ObjRef, mods: &[tft_match::shop::WeightModifier], weight: f64) -> f64 {
        self.with(|s, d, p, _| unlock_weight_of(s, d, p, data, mods, weight)).unwrap_or(weight)
    }
    /// The pick probabilities (weight / total) of the shop pool table under a fresh TFTShopTierDataTableFilter plus
    /// the settings' filters (the slots' default filters), with a shop context (ShopTier = the data's own tier, not
    /// player initiated) and the army's own; the entry of `data`, else 0.
    fn pool_proportion(&self, data: &ObjRef, tier: i64) -> Option<f64> {
        use tft_match::shop::{pick_probabilities, Filter, PickContext, ShopContext, NORMAL};
        let name = tft_match::Name::new(data.name.as_str());
        self.with(|s, d, p, _| {
            let mut filters = vec![Filter::Tier { restrict: Vec::new() }];
            filters.extend(d.default_filters.iter().cloned());
            let mut ctx = PickContext::new(&d.rows, &filters);
            ctx.pool = Some(&*p);
            ctx.army = Some(&s.army);
            ctx.shop_context = Some(ShopContext { tier: tier.max(0) as u32, player_initiated: false });
            ctx.strategy = NORMAL;
            pick_probabilities(&ctx).into_iter().find(|(u, _)| *u == name).map_or(0.0, |(_, c)| c)
        })
    }
    fn bench_actor(&self, spot: i64) -> Option<ObjRef> {
        if spot < 0 {
            return None;
        }
        let id = self.with(|s, _, _, _| s.army.bench_at(spot as u32))??;
        let aw = self.pc().aw.borrow().clone()?;
        let a = aw.units.borrow().iter().find(|(u, _)| *u == id).map(|(_, a)| a.clone());
        a
    }
    fn anvil_added(&self, data: Name, spot: i64) -> Option<u32> {
        self.with(|s, _, _, _| s.army.add_anvil_at(tft_match::Name::new(data.as_str()), u32::try_from(spot).ok()))?
    }
    fn bench_takes(&self, actor: &ObjRef) -> bool {
        let e = actor_ext(actor);
        let Some(data) = e.as_ref().and_then(|e| e.actor().unwrap().data.borrow().clone()) else { return false };
        let star = e.as_ref().map_or(1, |e| e.actor().unwrap().star.get()).max(1) as u32;
        let known = self.pc().aw.borrow().as_ref().and_then(|aw| aw.units.borrow().iter().find(|(_, a)| Rc::ptr_eq(a, actor)).map(|(u, _)| *u));
        self.with(|s, _, _, _| {
            let a = &s.army;
            known.is_some_and(|id| a.bench.contains(&id)) || !a.bench_full() || (data.cls == n!("TFTChampionData") && a.can_take(tft_match::Name::new(data.name.as_str()), 1, star))
        })
        .unwrap_or(true)
    }
    fn unit_left(&self, actor: &ObjRef, destroyed: bool) {
        let Some(aw) = self.pc().aw.borrow().clone() else { return };
        let Some(id) = aw.units.borrow().iter().find(|(_, a)| Rc::ptr_eq(a, actor)).map(|(u, _)| *u) else { return };
        self.with(|s, _, p, _| {
            if destroyed {
                s.army.destroyed_by_script(id, p);
            } else {
                s.army.removed_by_script(id);
            }
        });
        if destroyed {
            aw.units.borrow_mut().retain(|(u, _)| *u != id);
            // Mirror army_placed's aw.key update when the destroyed actor was never on the home board (e.g. a
            // combat-only summon like Pentakill's Ghoul/Maiden expiring at PHASE_COMBAT_DEPARTURE in
            // army_lifetimes_of, or a bench/off-grid actor): otherwise the next sync sees a stale aw.key and
            // needlessly rebuilds the home board (replacing aw.board and lifting/reapplying +HealthMax traits on
            // wounded survivors). An actor that stood on the home board leaves aw.key stale so sync removes it
            // from the home board and refreshes traits.
            let on_home_board = aw.board.borrow().as_ref().is_some_and(|b| b.units.borrow().iter().any(|u| Rc::ptr_eq(u, actor)));
            if !on_home_board {
                if let Some(k) = aw.key.borrow_mut().as_mut() {
                    k.retain(|e| e.0 != id);
                }
            }
        }
    }
    fn unit_item(&self, actor: &ObjRef, item: Name, joined: bool) {
        let name = tft_match::Name::new(item.as_str());
        let done = self.unit_items(actor, |l| match l.iter().position(|x| *x == name) {
            _ if joined => {
                l.push(name);
                true
            }
            Some(i) => {
                l.remove(i);
                true
            }
            None => false,
        });
        if done {
            let pc = self.pc();
            pc.items_given.set(pc.items_given.get() + if joined { 1.0 } else { -1.0 });
            pc.shared.stat(if joined { "items granted" } else { "bench items taken away by scripts" }, 1.0);
        }
    }
    fn unit_item_named(&self, actor: &ObjRef, was: Name, now: Name) {
        let (was, now) = (tft_match::Name::new(was.as_str()), tft_match::Name::new(now.as_str()));
        self.unit_items(actor, |l| match l.iter_mut().find(|x| **x == was) {
            Some(x) => {
                *x = now;
                true
            }
            None => false,
        });
    }
    fn add_cost_modifier(&self, index: i64, mode: u8, amount: f64, lifetime: u8, count: i64) -> bool {
        self.with(|s, _, _, _| s.add_cost_modifier(index, mode, amount, lifetime, count)).unwrap_or(false)
    }
    fn set_disable_tag(&self, tag: &str) -> bool {
        self.with(|s, _, _, _| s.set_disable_tag(tag)).unwrap_or(false)
    }
    fn set_reroll_disable_tag(&self, tag: &str) {
        self.with(|s, _, _, _| s.set_reroll_disable_tag(tag));
    }
    fn clear_reroll_disable_tag(&self, tag: &str) {
        self.with(|s, _, _, _| s.clear_reroll_disable_tag(tag));
    }
    fn set_locked(&self, locked: bool) {
        self.with(|s, _, _, _| s.set_locked(locked));
    }
    fn highest_tier(&self) -> Option<i64> {
        self.with(|s, d, _, _| s.highest_tier_possible(d) as i64)
    }
    fn roll_tier(&self, level_offset: i64) -> Option<i64> {
        self.with(|s, d, _, r| s.roll_tier(d, r, level_offset) as i64)
    }
    fn pool_count(&self, data: &ObjRef) -> Option<i64> {
        use tft_match::shop::WeightClass;
        let name = tft_match::Name::new(data.name.as_str());
        self.with(|_, d, p, _| match d.rows.iter().find(|r| r.data == Some(name)) {
            Some(r) if r.weight_class == Some(WeightClass::Pool) && !r.disabled => p.count(name),
            _ => 0,
        })
    }
    fn pool_start(&self, data: &ObjRef) -> Option<i64> {
        use tft_match::shop::WeightClass;
        let name = tft_match::Name::new(data.name.as_str());
        self.with(|_, d, _, _| d.row_of(name).filter(|r| r.weight_class == Some(WeightClass::Pool)).map_or(0, |r| r.start as i64))
    }
    fn add_slot_filters(&self, index: i64, filters: Vec<tft_match::shop::Filter>, lifetime: u8, count: i64) -> bool {
        self.with(|s, _, _, _| s.add_slot_filters(index, filters, lifetime, count)).unwrap_or(false)
    }
    fn add_slot_context(&self, index: i64, context: tft_match::shop::SlotContext, lifetime: u8, count: i64) -> bool {
        self.with(|s, _, _, _| s.add_slot_context(index, context, lifetime, count)).unwrap_or(false)
    }
    fn add_overlay_tag(&self, index: i64, tag: &str, lifetime: u8, count: i64) -> bool {
        self.with(|s, _, _, _| s.add_overlay_tag(index, tag, lifetime, count)).unwrap_or(false)
    }
    /// A script's add-or-move in the army's world (natives_shop.rs army_placed), into the match's army. A unit of the
    /// army moves (script moves are not the player's: no team size test; to the board: its hex, or the first free
    /// one; to the bench: the spot asked for when free, else the lowest free; off the grid). An actor that stands for
    /// no unit becomes one, its actor the script's: its data and star level, no items; a clone: the source's data and
    /// star level, its items when they were cloned, marked a clone. Neither holds copies of the pool (Unit::no_pool):
    /// only a granted unit does. A spawned unit may still star up with bought ones (natives_more.rs tell_match asks
    /// for the settle). The army's world keeps the actor as the new unit's (units_changed): the key gets it.
    fn army_placed(&self, actor: &ObjRef, location: i64, slot: i64, coord: Option<(i32, i32)>, clone: Option<(&ObjRef, bool)>) {
        let pc = self.pc();
        let Some(aw) = pc.aw.borrow().clone() else { return };
        // the match's hexes are the player's own half: a visitor's army stands turned round on the fight's board (engine_match.rs
        // deploy: (7 - row, 6 - column)), and what stands beyond the own half has no hex at home (first_free_hex below)
        let visits = aw.deployed() && actor_ext(&aw.army).and_then(|e| e.actor().map(|a| a.team.get())) == Some(1);
        let coord = coord.map(|c| if visits { (7 - c.0, 6 - c.1) } else { c }).filter(|c| (0..4).contains(&c.0));
        let find = |x: &ObjRef| aw.units.borrow().iter().find(|(_, a)| Rc::ptr_eq(a, x)).map(|(u, _)| *u);
        let known = find(actor);
        let source = match clone {
            Some((s, _)) => match find(s) {
                Some(id) => Some(id),
                None => {
                    pc.shared.stat("clones of an actor that is no unit of the army", 1.0);
                    return;
                }
            },
            None => None,
        };
        let spawned = if known.is_none() && source.is_none() {
            // the army's actor list holds every actor added, whatever its location, so an actor a script puts off the
            // grid (Ionic Spark's fans: GA_IonicSpark19_FansManager_C) is a unit of the match's army there, as a full
            // bench's overflow is; what keeps the fans out of the star-ups is their data's
            // Champion.IsIneligibleForStarUp (no_star_up), not their place. Sideboard and None join nothing: no
            // script of the set puts an actor there.
            if ![crate::natives_board::BOARD, crate::natives_board::BENCH, crate::natives_board::OFF_GRID].contains(&location) {
                return;
            }
            let e = actor_ext(actor);
            let data = e.as_ref().and_then(|e| e.actor().unwrap().data.borrow().clone());
            let star = e.as_ref().map_or(1, |e| e.actor().unwrap().star.get());
            let no_star_up = asc_of(actor).map_or(false, |s| s.owned_tags().contains(&n!("Champion.IsIneligibleForStarUp")));
            match data {
                Some(d) => Some((d, star.max(1) as u32, no_star_up)),
                None => return,
            }
        } else {
            None
        };
        let mut left_board = false;
        let mut stood = None;
        let placed = self.with(|s, _, _, _| {
            let id = match (known, source, &spawned) {
                (Some(id), _, _) => {
                    let a = &mut s.army;
                    if !a.holds(id) {
                        a.joins(id); // it left and comes back: at the list's end
                    }
                    stood = a.board.iter().position(|&u| u == id);
                    left_board = stood.is_some();
                    a.board.retain(|&u| u != id);
                    a.bench.retain(|&u| u != id);
                    a.off_grid.retain(|&u| u != id);
                    a.units[id].coord = None;
                    a.units[id].bench_slot = None;
                    id
                }
                (None, Some(src), _) => {
                    let mut u = Unit::new(s.army.units[src].data);
                    u.level = s.army.units[src].level;
                    u.clone = true;
                    u.no_pool = true;
                    if clone.map_or(false, |c| c.1) {
                        u.items = s.army.units[src].items.clone();
                    }
                    s.army.spawn(u)
                }
                (None, None, Some((d, star, no_star_up))) => {
                    // (Zz'Rot Portal's Void Spawn asks for 99 copies)
                    learn_copies(&mut s.army, d);
                    let mut u = Unit::new(tft_match::Name::new(d.name.as_str()));
                    u.level = *star;
                    u.no_pool = true;
                    u.no_star_up = *no_star_up;
                    s.army.spawn(u)
                }
                _ => return None,
            };
            let a = &mut s.army;
            let at = match location {
                crate::natives_board::BOARD => {
                    let c = match coord {
                        Some(c) if !a.board.iter().any(|&b| a.units[b].coord == Some(c)) => Some(c),
                        _ => first_free_hex(a),
                    };
                    match c {
                        Some(c) => {
                            a.units[id].coord = Some(c);
                            // (from hex to hex it keeps its board time: only one that comes from elsewhere gets a new
                            // one)
                            match stood {
                                Some(i) => a.board.insert(i, id),
                                None => {
                                    a.instant_of(aw.world.now.get());
                                    a.onto_board(id);
                                }
                            }
                        }
                        None => a.off_grid.push(id),
                    }
                    c
                }
                crate::natives_board::BENCH => {
                    a.bench_add(id, if slot >= 0 { Some(slot as u32) } else { None });
                    if left_board {
                        a.left_board_for_bench(id);
                    }
                    None
                }
                _ => {
                    a.off_grid.push(id);
                    None
                }
            };
            Some((id, a.units[id].data, a.units[id].level, at, location == crate::natives_board::BENCH))
        });
        let Some(Some((id, data, level, at, bench))) = placed else { return };
        if known.is_some() {
            pc.shared.stat("units moved by a script in the army's world", 1.0);
            return;
        }
        aw.unit_joins(id, actor, Name::new(data.as_str()), level, at.filter(|_| !bench), bench);
        pc.shared.stat(if clone.is_some() { "clones made in the army's world" } else { "units a script added in the army's world" }, 1.0);
    }
    fn grant_now(&self, _w: &World, _army: &ObjRef, data: &ObjRef, star: i64, destination: i64, policy: i64, source: &Value) -> Option<(i64, Option<ObjRef>)> {
        let pc = self.pc();
        if !pc.shared.image.is_a(data.cls, n!("TFTChampionData")) || pc.aw.borrow().is_none() {
            return None;
        }
        let sc = self.live()?;
        Some(pc.grant_now(sc, data, star, destination, policy, source))
    }
    fn settle_star_ups(&self, _w: &World, _army: &ObjRef) {
        let pc = self.pc();
        if let Some(sc) = self.live() {
            pc.settle_star_ups(sc);
        }
    }
    /// SwapActors on the match's army: the two units trade their hex or bench spot and their place in the lists.
    fn army_swapped(&self, a: &ObjRef, b: &ObjRef) {
        let pc = self.pc();
        let Some(aw) = pc.aw.borrow().clone() else { return };
        let find = |x: &ObjRef| aw.units.borrow().iter().find(|(_, y)| Rc::ptr_eq(y, x)).map(|(u, _)| *u);
        let (Some(i), Some(j)) = (find(a), find(b)) else { return };
        self.with(|s, _, _, _| s.army.swap_places(i, j));
        pc.shared.stat("units swapped by a script in the army's world", 1.0);
    }
    fn armies(&self) -> Vec<ObjRef> {
        let players: Vec<_> = self.pc().shared.players.borrow().iter().filter_map(|x| x.upgrade()).collect();
        players.iter().filter_map(|pc| pc.aw.borrow().as_ref().map(|aw| aw.army.clone())).collect()
    }
    fn clear_disable_tag(&self, tag: &str) {
        self.with(|s, _, _, _| s.clear_disable_tag(tag));
    }
    /// SetActorLevel on the actor of a unit of the match (army_units.rs): a shop slot's unit (its actor names it) or
    /// a unit of the army (the army world's own actors). On a unit of the army it changes that actor's Level and
    /// nothing else: the actor, its effects, tags and abilities stay, nothing leaves or joins and no army event is
    /// told. A script that kept the actor from the shop slot (Construct a Companion) holds the very unit the army
    /// bought: the engine's two actors get the Level both.
    fn set_unit_level(&self, w: &World, actor: &ObjRef, level: i64) {
        let pc = self.pc();
        let aw = pc.aw.borrow().clone();
        let army_actor = |id: UnitId| aw.as_ref().and_then(|aw| aw.units.borrow().iter().find(|(u, _)| *u == id).map(|(_, a)| a.clone()));
        let from_shop = match actor.get(n!("@shop_unit")) {
            Some(Value::Int(i)) => Some(i as UnitId),
            _ => None,
        };
        let id = from_shop.or_else(|| aw.as_ref().and_then(|aw| aw.units.borrow().iter().find(|(_, a)| Rc::ptr_eq(a, actor)).map(|(u, _)| *u)));
        let Some(id) = id else { return };
        let levels = self.with(|s, d, p, _| {
            let was = s.army.units[id].level;
            crate::army_units::unit_level(s, d, p, id, level);
            (was, s.army.units[id].level)
        });
        let (Some((was, now)), Some(aw), Some(x)) = (levels, aw.as_ref(), army_actor(id)) else { return };
        if let Some(e) = aw.key.borrow_mut().as_mut().and_then(|k| k.iter_mut().find(|e| e.0 == id)) {
            e.2 = now; // (the world's unit is of this level: units_changed makes no other)
        }
        x.ext_ref().unwrap().actor().unwrap().star.set(now as i64);
        if let Some(s) = asc_of(&x).filter(|_| from_shop.is_some()) {
            s.set_base(w, n!("Level"), level as f64);
        }
        if now != was {
            crate::natives_shop::unit_changed(w, &aw.army); // (its star-ups at the champion subsystem's next tick)
        }
    }
    /// The army counts its size again (PlayerCharms::reconcile).
    fn counts_again(&self) {
        let pc = self.pc();
        let aw = pc.aw.borrow().clone();
        if let Some((aw, sc)) = aw.and_then(|aw| aw.bridge.ctx.get().map(|sc| (aw, sc))) {
            pc.reconcile(&aw, sc);
        }
    }

    /// RecreateActorWithData on the actor of a unit of the army (army_units.rs): the match's unit, the new actor with
    /// the old one's items, its place in the army (replace_in_army), then the old actor's end: it leaves the army
    /// (the items the new one refused go to the army's item bench, the last first) and the army hears it.
    fn recreate_unit(&self, w: &World, actor: &ObjRef, data: &ObjRef, persist: &Value) -> Option<Result<ObjRef, &'static str>> {
        let pc = self.pc();
        let aw = pc.aw.borrow().clone()?;
        let id = aw.units.borrow().iter().find(|(_, a)| Rc::ptr_eq(a, actor)).map(|(u, _)| *u)?;
        let name = data.name.as_str().to_owned();
        if crate::units::find_data(w, &name).is_none() {
            return Some(Err("TFTActorSubsystem::RecreateActorWithData (data that is no unit of the shop)"));
        }
        let kept = crate::army_units::kept_attributes(actor, persist);
        let level = kept.iter().find(|(n, _)| *n == n!("Level")).map(|(_, v)| *v as i64);
        let Some(star) = self.with(|s, d, p, _| crate::army_units::remake_unit(s, d, p, id, &name, level))? else {
            return Some(Err("TFTActorSubsystem::RecreateActorWithData (data that is no unit of the shop)"));
        };
        let new = crate::army_units::remake_actor(w, &aw.army, actor, &name, star, &kept);
        crate::items::take_over(w, actor, &new);
        let refused = crate::items::synced_items(actor);
        // The match's unit: without the refused items (the item bench takes them with the army's own: army_items.rs), and in
        // its list where the new actor's entry goes, last of the board's (the bench goes by its spots).
        self.with(|s, _, _, _| {
            let a = &mut s.army;
            for (n, _) in &refused {
                if let Some(i) = a.units[id].items.iter().position(|x| x.as_str() == n.as_str()) {
                    a.units[id].items.remove(i);
                }
            }
            // (a new entry: one that comes onto the board has the board time of now, as all have that one script
            // makes again)
            if let Some(i) = a.board.iter().position(|&u| u == id) {
                a.board.remove(i);
                a.instant_of(w.now.get());
                a.onto_board(id);
            }
            if let Some(i) = a.off_grid.iter().position(|&u| u == id) {
                a.off_grid.remove(i);
                a.off_grid.push(id);
            }
            a.joins(id);
        });
        // the key tells what each unit's actor was made from: the re-made one's entry follows its new data, level and
        // place, else the next unit change takes it for changed and makes the actor a third time, destroying the one
        // the script was handed
        if let Some(k) = aw.key.borrow_mut().as_mut() {
            if let Some(i) = k.iter().position(|e| e.0 == id) {
                let bar = k.iter().position(|e| e.0 == usize::MAX).unwrap_or(k.len());
                let e = k.remove(i);
                k.insert(if i < bar { bar - 1 } else { i }, (id, Name::new(&name), star, e.3));
            }
        }
        for (_, a) in aw.units.borrow_mut().iter_mut().filter(|(u, _)| *u == id) {
            *a = new.clone();
        }
        replace_in_army(w, &aw.army, actor, &new, &|stands: bool| {
            aw.left_out.set((!stands).then_some(id)); // (the match's board has the new one already)
            self.counts_again();
            aw.left_out.set(None);
        });
        drop_location(&aw.army, actor);
        for (_, i) in refused.iter().rev() {
            crate::items::try_equip(w, i, &aw.army);
        }
        crate::items::unequip_all(w, actor);
        crate::army_events::broadcast(w, crate::army_events::REMOVED_FROM_ARMY, &[Value::Obj(aw.army.clone()), Value::Obj(actor.clone())]);
        refresh_army(w, &aw.army);
        crate::natives_more::destroy(w, actor);
        // A re-made unit can complete a star-up: it is a new unit put into the army, which queues the army for the
        // champion subsystem's next tick.
        crate::natives_shop::queue_star_ups(w, &aw.army);
        Some(Ok(new))
    }
}

fn charm_unit(name: Name) -> Unit {
    let mut u = Unit::new(tft_match::Name::new(name.as_str()));
    u.is_charm = true;
    u
}

/// The world is in the match's round: what the round subsystem's getters and the round tasks read (natives_gas.rs
/// round_key, round_struct): stage, round number, matchmade, the round's kind (ETFTRoundType's name: the rounds a
/// WaitForNumRoundsPassed counts) and type, its data, its index.
pub fn tell_round(w: &World, rnd: &Round) {
    w.stage.set(rnd.stage as i64);
    w.round.set(rnd.number as i64);
    w.part::<crate::natives_gas::Pvp>("pvp").0.set(Some(rnd.matchmade));
    *w.part::<crate::natives_gaps::RoundKind>("round kind").0.borrow_mut() = Some(Name::new(&rnd.kind));
    let kind = match rnd.kind.as_str() {
        "Carousel" => 1,
        "Encounter" => 2,
        "Combat" => 3,
        _ => 0,
    }; // ETFTRoundType
    w.part::<crate::natives_board::RoundType>("round type").0.set(Some(kind));
    w.part::<crate::natives_gas::RoundData>("round data").0.set(Some(Name::new(&rnd.data)));
    // the round's own phase lengths (its data's PhasesComponent: a TFTPhaseDataComponent)
    if let Some(rd) = crate::natives_gas::round_data_object(w, Some(Name::new(rnd.data.rsplit('.').next().unwrap_or(&rnd.data)))) {
        if let Value::Soft(p) = rd.get_n(n!("PhasesComponent")).get(n!("Phases")) {
            w.set_round_phases(p);
        }
    }
    w.part::<crate::tables::RoundIndex>("round index").0.set(Some(rnd.index as i64));
}

/// The unit actors the match's armies made so far, over every player: one count for the one shared world.
#[derive(Default)]
pub struct UnitsMade(pub Cell<i64>);

/// The next army unit's actor id; its key is "{data}#{id}" (units::make_unit). One sequence for the whole match,
/// since all actors share one world and everything the world looks up by key (places, facings, movement slots, hex
/// steps, deferred moves, followed targets, overlap checks) needs unique names: a count per army would give two
/// players the same key. A unit actor given BACK to the pool gets its next number in that step and waits with it; the
/// pool hands out the one given back last (from the frame after its return on), so a unit made then has the number of
/// that return, one made with none waiting the highest yet. The pool has a list for each actor class: `class`, the
/// new unit's (units::class_of).
pub fn next_unit_id(w: &World, class: Name) -> i64 {
    let back = w.part::<UnitsBack>("units back");
    let ready = back.waiting.borrow().iter().rposition(|x| x.frame < w.frame.get() && x.class == class);
    if let Some(i) = ready {
        let one = back.waiting.borrow_mut().remove(i);
        if let Some(b) = one.entry {
            back.listed.borrow_mut().insert(one.id, b);
        }
        back.rooms.borrow_mut().insert(one.id, one.room);
        return one.id;
    }
    count_unit(w)
}

/// The room for effects that the actor of a unit made now has from its life before (UnitBack::room); 0: it is a new one.
pub fn room_of(w: &World, id: i64) -> usize {
    w.part::<UnitsBack>("units back").rooms.borrow_mut().remove(&id).unwrap_or(0)
}

/// The entry of an ended combat that a unit of `data` made now brings with its actor (Board::refused).
pub fn old_entry_of(w: &World, data: Name, key: Name, id: i64) -> Option<crate::world::OldEntry> {
    let back = w.part::<UnitsBack>("units back");
    let life = {
        let mut lives = back.recorded.borrow_mut();
        let i = lives.iter().position(|x| (x.0, x.1) == (data, key));
        i.map(|i| lives.remove(i))
    };
    if life.is_some_and(|x| x.2) {
        return Some(crate::world::OldEntry::Recorded);
    }
    let entry = back.listed.borrow_mut().remove(&id);
    entry.map(crate::world::OldEntry::Combat)
}

/// Spawned actors in their order, by data and key, and whether an ended combat still lists that one. A key is one
/// life of its actor alone.
pub fn still_listed_by_record(w: &World, lives: impl Iterator<Item = (Name, Name, bool)>) {
    *w.part::<UnitsBack>("units back").recorded.borrow_mut() = lives.collect();
}

fn count_unit(w: &World) -> i64 {
    let c = w.part::<UnitsMade>("units made");
    c.0.set(c.0.get() + 1);
    c.0.get()
}

/// A unit actor back in its pool: the frame of the return, its class, the number it got then, and the ended combat that lists it
/// still (Board::end_actors).
struct UnitBack {
    frame: i64,
    class: Name,
    id: i64,
    entry: Option<std::rc::Weak<Board>>,
    /// its effect array's room, which stays: the reset removes every effect, which closes the places and leaves the
    /// room, and neither the return nor the next life touches the array
    room: usize,
}

/// The unit actors back in their pool, in the order of the returns.
#[derive(Default)]
pub struct UnitsBack {
    waiting: RefCell<Vec<UnitBack>>,
    /// given out again and not made yet, by number
    listed: RefCell<HashMap<i64, std::rc::Weak<Board>>>,
    rooms: RefCell<HashMap<i64, usize>>,
    recorded: RefCell<Vec<(Name, Name, bool)>>,
}

/// A unit leaves the world (sold, merged, a summon's end, a monster's): its actor goes back to the pool, once.
pub fn unit_returned(w: &World, u: &ObjRef) {
    if u.cls != n!("TFTCharacter") || u.props().get(&n!("@returned")).is_some() {
        return;
    }
    u.set(n!("@returned"), Value::Bool(true));
    count_from(w);
    let id = count_unit(w);
    // (one that was refused has its entry in that ended combat still: a third life of the same phase is refused too)
    let entry = actor_ext(u).and_then(|e| {
        let a = e.actor().unwrap();
        let own = a.entry.borrow().clone();
        own.or_else(|| match &*a.old_entry.borrow() {
            Some(crate::world::OldEntry::Combat(b)) => Some(b.clone()),
            _ => None,
        })
    });
    let entry = entry.filter(|b| b.upgrade().is_some_and(|b| b.listed()));
    let back = UnitBack { frame: w.frame.get(), class: crate::units::actor_class(u), id, entry, room: asc_of(u).map_or(0, |s| s.room.get()) };
    w.part::<UnitsBack>("units back").waiting.borrow_mut().push(back);
}

/// The count stands at least at the highest number of the world's actors.
pub fn count_from(w: &World) {
    let c = w.part::<UnitsMade>("units made");
    let units = w.actors.borrow().iter().filter_map(|o| asc::actor_ext(o).map(|e| e.actor().unwrap().actor_id.get())).max().unwrap_or(0);
    let spawns = w.spawn_ids.borrow().values().copied().max().unwrap_or(0);
    c.0.set(c.0.get().max(units).max(spawns));
}

/// A player's army in the shared match world.
pub struct ArmyWorld {
    pub world: Rc<World>,
    pub player_index: usize,
    pub army: ObjRef,
    pub board: RefCell<Option<Rc<Board>>>,
    pub bridge: Rc<Bridge>,
    pub armory: Rc<crate::armory::ArmoryPart>,
    key: RefCell<Option<Vec<(UnitId, Name, u32, Option<(i32, i32)>)>>>,
    pub units: RefCell<Vec<(UnitId, ObjRef)>>,
    /// the match's board by the time each came onto it, and its instant (Army::board_times), as the actors have it (natives_more::fielded)
    fielded: RefCell<Vec<(UnitId, u32)>>,
    pub numbers: RefCell<IndexMap<Name, f64>>,
    missing_seen: RefCell<IndexMap<String, usize>>,
    /// items off a unit that left the army, until the next take puts them where the match has them
    loose_items: RefCell<Vec<(Name, ObjRef)>>,
    /// champions of a loot not granted for want of room (give_champion)
    pub loot_waiting: RefCell<Vec<ObjRef>>,
    /// the army's trait actors, kept (traits.rs setup_traits)
    pub traits: crate::traits::KeptTraits,
    /// EngineCharms::follow runs (it does not run inside itself)
    following: Cell<bool>,
    /// units_changed runs: a star-up settle asked for inside it waits for the queue
    changing: Cell<bool>,
    /// a purchase is being told: the army's star-ups wait until it is over (Shop::buy's settle_star_ups)
    buying: Cell<bool>,
    /// the army's team size as last worked out
    team_size: Cell<Option<i64>>,
    /// PlayerCharms::reconcile runs (it does not run inside itself)
    reconciling: Cell<bool>,
    /// a unit of the match's board that the count of the team size leaves out: one made anew, between its two adds
    left_out: Cell<Option<UnitId>>,
}

impl ArmyWorld {
    /// A unit whose actor is there already joins the army world's list and, on the board or the bench, its key (units_changed
    /// then finds it as it is).
    fn unit_joins(&self, id: UnitId, actor: &ObjRef, data: Name, level: u32, hex: Option<(i32, i32)>, benched: bool) {
        self.units.borrow_mut().push((id, actor.clone()));
        if let Some(k) = self.key.borrow_mut().as_mut() {
            match (hex, k.iter().position(|e| e.0 == usize::MAX)) {
                (Some(_), Some(bar)) => k.insert(bar, (id, data, level, hex)),
                _ if benched => k.push((id, data, level, None)),
                _ => {}
            }
        }
    }

    /// The army stands on a fight's board, not on its own (engine_match.rs fight_round_one_world).
    pub(crate) fn deployed(&self) -> bool {
        let home = self.board.borrow();
        let on = actor_ext(&self.army).and_then(|e| e.actor().and_then(|a| a.board()));
        matches!((home.as_ref(), on), (Some(h), Some(b)) if !Rc::ptr_eq(h, &b))
    }

    /// Where the army's bench is now: its own arena's, and for a visitor, while it is deployed, the away bench of its
    /// host's (the bench is not mirrored): (arena, the home bench).
    pub(crate) fn bench_seat(&self) -> (usize, bool) {
        let on = actor_ext(&self.army).and_then(|e| e.actor().and_then(|a| Some((a.board()?, a.team.get()))));
        match on.filter(|_| self.deployed()) {
            Some((b, t)) if t != 0 => (b.arena.get(), false),
            _ => (self.player_index + 1, true),
        }
    }

    /// The army has moved to another board: its benched units sit down where its bench is now.
    pub(crate) fn seat_bench(&self, w: &World) {
        let at = self.bench_seat();
        for (u, loc, k) in crate::natives_board::army_entries(&self.army).unwrap_or_default() {
            if loc == BENCH && k >= 0 && u.cls == n!("TFTCharacter") {
                sit(w, at, &u, k as i32);
            }
        }
    }

    /// The world's units were made from the match's board and bench as they are now: the same units, in the same order,
    /// each with the data, star level and hex it was made from (units_changed's key).
    fn board_followed(&self, a: &tft_match::shop::Army) -> bool {
        if !a.granted.is_empty() {
            return false; // (a unit a grant put in, off the grid too, is told first: tell_granted)
        }
        let key = self.key.borrow();
        let Some(k) = key.as_ref() else { return true };
        let same = |u: UnitId, e: &(UnitId, Name, u32, Option<(i32, i32)>), hex: Option<(i32, i32)>| e.0 == u && e.2 == a.units[u].level && e.3 == hex && e.1.as_str() == a.units[u].data.as_str();
        let n = k.iter().position(|e| e.0 == usize::MAX).unwrap_or(k.len());
        n == a.board.len()
            && k.len().saturating_sub(n + 1) == a.bench.len()
            && a.board_listed().iter().zip(k.iter()).all(|(&u, e)| same(u, e, a.units[u].coord))
            && a.bench.iter().zip(k.iter().skip(n + 1)).all(|(&u, e)| same(u, e, None))
            && self.fielded_followed(a)
    }

    /// Its actors have the time each came onto the match's board (one that went to the bench and came back to its hex is the latest).
    fn fielded_followed(&self, a: &tft_match::shop::Army) -> bool {
        a.board.iter().map(|&u| (u, a.units[u].came_with)).eq(self.fielded.borrow().iter().copied())
    }
}

fn bench_names(a: &tft_match::shop::Army) -> Vec<Name> {
    a.item_bench.iter().map(|x| Name::new(x.as_str())).collect()
}

/// What the match knows of the player that a shop listener cannot reach (health, streaks ...), kept current at
/// every match hook; what the charms change of it waits in `pending_health` until the match is reachable again.
#[derive(Default, Clone)]
pub struct Mirror {
    pub health: f64,
    pub health_max: f64,
    pub win_streak: i64,
    pub loss_streak: i64,
    pub last_fielded: Vec<(Name, u32)>,
    pub now: f64,
    pub round: Option<Round>,
    /// the army's numbers the frame reads (tft-match Player; take_numbers)
    pub max_interest: f64,
    pub interest_override: Option<f64>,
    pub minimum_team_size: f64,
    pub max_team_size_bonus: f64,
    /// (add, mul) of the army's IncomingDamage modifiers (frame.rs Player::taken_damage)
    pub incoming: (f64, f64),
}

/// What take_numbers took for the match's Player while the match was not reachable (given at the next sync, as
/// pending_health is).
#[derive(Default, Clone)]
pub struct PendingNumbers {
    pub health_max: Option<f64>,
    pub max_interest: Option<f64>,
    pub minimum_team_size: Option<f64>,
    pub max_team_size_bonus: Option<f64>,
    pub streaks: Option<(i64, i64)>,
    pub interest_override: Option<Option<f64>>,
    pub incoming: Option<(f64, f64)>,
}

/// One player's charm side: the manager, the army's world, what the match told it last.
pub struct PlayerCharms {
    pub shared: Rc<CharmShared>,
    pub player_index: usize,
    pub man: CharmManager,
    pub aw: RefCell<Option<Rc<ArmyWorld>>>,
    pub mirror: RefCell<Mirror>,
    pub pending_health: Cell<f64>,
    /// how long the ceremony is that plays when he deals damage: the boom he has equipped (cosmetics: no rule gives it); None:
    /// the set's default one (ceremony.rs)
    pub boom: Cell<Option<f64>>,
    /// the script-given orbs on the player's board not opened yet, in the order they fell: since when, the grant
    lying: RefCell<std::collections::VecDeque<(f64, Value)>>,
    /// the coins he has not got yet: when each comes, from when on it can be his, its gold, in the order they come
    coins: RefCell<std::collections::VecDeque<(f64, f64, f64)>>,
    /// when the last of them comes (they stand in one line, whoever asked for them)
    last_coin: Cell<f64>,
    pub pending_numbers: RefCell<PendingNumbers>,
    pub charms_offered: RefCell<Vec<Name>>,
    /// items the army world's scripts put on this player's item bench so far
    pub items_given: Cell<f64>,
    /// what the army world's scripts changed on the player so far (gold, experience, health, streaks), in order
    pub ledger: RefCell<Ledger>,
    engine_actors: RefCell<HashMap<UnitId, ObjRef>>,
    /// the match's results of the player, as its army's world reads them (natives_results.rs)
    pub results: Rc<crate::natives_results::MatchResults>,
    me: RefCell<std::rc::Weak<PlayerCharms>>,
}

/// follow: the most times in a row the units are made again (PlayerCharms::follow)
const FOLLOW_MOST: usize = 8;

/// The listener a player's shop gets.
pub struct PlayerHooks(pub Rc<PlayerCharms>);

impl PlayerCharms {
    /// SpawnGoldCoins: N coins of 1 gold. The coin's data has a SpawnStaggerInterval (0.1 s): they come one by one,
    /// the first at once, behind those still to come; without one all at once. A coin of the timing VacuumOnSpawn (1)
    /// flies to the tactician by itself (loot.rs vacuum_delay). One of the timing Default (0) is a loot on the board
    /// like any other: it can be touched the loot's delay after it came, and is picked up then (nobody walks in the
    /// engine). `single`: a coin a visitor drops is a loot by itself and stands in no line.
    fn coins_come(&self, w: &World, t: f64, amount: f64, vacuum: bool, single: bool) {
        let (step, wait) = (crate::loot::coin_interval(w), if vacuum { crate::loot::vacuum_delay(w) } else { crate::loot::touch_delay(w) });
        if single {
            self.coins.borrow_mut().push_back((t, t + wait, amount));
            return;
        }
        let mut at = if step > 0.0 && t < self.last_coin.get() { self.last_coin.get() + step } else { t };
        for k in 0..amount as i64 {
            if k > 0 {
                at += step;
            }
            self.coins.borrow_mut().push_back((at, at + wait, 1.0));
        }
        self.last_coin.set(at);
    }

    /// The coins of an orb opened now (its own, or a champion's worth): they come all at once, each a loot that can
    /// be touched 0.75 s later like any other. In the planning they lie there until then; at any other time they are
    /// his here and now, as the round's end opens what lies before anything asks for his gold again. What of it is
    /// paid at once.
    fn coins_of_an_orb(&self, w: &World, gold: f64) -> f64 {
        if gold <= 0.0 || w.phase.get() != PLANNING || self.shared.record_play.get() {
            return gold;
        }
        self.coins_come(w, w.now.get(), gold, false, true);
        0.0
    }

    /// The gold of the coins he has got by now; `round_ends`: of all that have come (the round's end opens every loot
    /// of ReturnBehavior Collect that lies, touched or not), so none that lies misses the next income.
    fn coins_got(&self, w: &World, round_ends: bool) -> f64 {
        let mut gold = 0.0;
        self.coins.borrow_mut().retain(|c| {
            let got = (if round_ends { c.0 } else { c.1 }) <= w.now.get() + 1e-6;
            gold += if got { c.2 } else { 0.0 };
            !got
        });
        gold
    }

    /// How many script-given orbs lie there that can be opened already.
    fn open_to_touch(&self) -> usize {
        let w = &self.shared.world;
        let from = w.now.get() + 1e-6 - crate::loot::touch_delay(w);
        self.lying.borrow().iter().filter(|x| x.0 <= from).count()
    }

    /// The seconds of the ceremony that plays when he deals damage.
    pub fn boom_seconds(&self) -> f64 {
        self.boom.get().unwrap_or_else(|| crate::ceremony::of_the_default_boom(&self.shared.world))
    }

    pub fn new(shared: Rc<CharmShared>, player_index: usize) -> Rc<PlayerCharms> {
        let pc = Rc::new(PlayerCharms {
            shared,
            player_index,
            man: CharmManager::default(),
            aw: RefCell::new(None),
            mirror: RefCell::new(Mirror::default()),
            pending_health: Cell::new(0.0),
            boom: Cell::new(None),
            lying: RefCell::default(),
            coins: RefCell::default(),
            last_coin: Cell::new(f64::NEG_INFINITY),
            pending_numbers: RefCell::new(PendingNumbers::default()),
            charms_offered: RefCell::new(Vec::new()),
            items_given: Cell::new(0.0),
            ledger: RefCell::new(Ledger::default()),
            engine_actors: RefCell::new(HashMap::default()),
            results: Rc::new(Default::default()),
            me: RefCell::new(std::rc::Weak::new()),
        });
        *pc.me.borrow_mut() = Rc::downgrade(&pc);
        pc
    }

    fn rc(&self) -> Rc<PlayerCharms> {
        self.me.borrow().upgrade().unwrap()
    }

    /// The match's view of the player, taken in (what waits in pending_health is given to the match first). Each
    /// unit's star-up flag as its actor's Champion.IsIneligibleForStarUp is now: every settle in the match (a buy, a
    /// grant, the phase change, a script's request) reads the flag, and an effect may add or remove the tag after the
    /// unit was placed. With it the tags the player's commands ask for (Unit::no_sell, board_only, no_drag,
    /// no_items).
    fn refresh_star_up_flags(&self, army: &mut tft_match::shop::Army) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        for (id, actor) in aw.units.borrow().iter() {
            if let (Some(u), Some(s)) = (army.units.get_mut(*id), asc_of(actor)) {
                let tags = s.owned_tags();
                u.no_star_up = tags.contains(&n!("Champion.IsIneligibleForStarUp"));
                u.level_max = s.has_attr(n!("LevelMax")).then(|| s.value(n!("LevelMax")).max(0.0) as u32);
                // what the player may not do with it (No Scout No Pivot's effects on the units that fought ...)
                u.no_sell = tags.contains(&n!("Shop.CannotBeSold"));
                u.board_only = tags.contains(&n!("DragDrop.Draggable.BoardOnly"));
                u.no_drag = tags.contains(&n!("DragDrop.Draggable.Disabled"));
                u.no_items = tags.contains(&n!("DragDrop.Droppable.BlockItemDrops"));
                // the data on top of its own (Sona's form), whose traits the item rules ask for
                let now = actor_ext(actor).and_then(|e| e.actor().and_then(|a| a.data.borrow().as_ref().map(|d| crate::data_modifiers::asset(d).name)));
                u.form = now.filter(|d| *d != u.data);
            }
        }
    }

    /// The actors of units and charms that stand in no slot of the shop any more go: a unit's back to the pool, a charm's is let go. One
    /// that has been bought and is on its way into the army holds its copy of the pool still.
    fn shop_actors_gone(&self, shop: &Shop) {
        let stays = |id: UnitId| shop.slots.iter().any(|s| s.actor == Some(id)) || shop.army.units.get(id).is_some_and(|u| !u.is_charm && u.pool_count > 0);
        let mut gone: Vec<(UnitId, ObjRef)> = self.engine_actors.borrow().iter().filter(|(id, _)| !stays(**id)).map(|(id, x)| (*id, x.clone())).collect();
        gone.sort_by_key(|x| x.0);
        let Some(w) = gone.first().and(self.aw.borrow().as_ref().map(|aw| aw.world.clone())) else { return };
        self.engine_actors.borrow_mut().retain(|id, _| stays(*id));
        for (_, x) in gone.iter().filter(|(_, x)| x.cls == n!("TFTCharacter") && w.owns(x)) {
            end_actor(&w, x);
            crate::asc::release_gone(&w, x);
        }
    }

    /// The actor of the unit that stood in the slot goes back to the pool, then the new one's is made at once, by the
    /// spawn every unit has, the player's army its Owner. So a unit lives from the roll that showed it: its effects'
    /// periods run from there (GE_ManaPerSecond_C's quarter seconds go on through planning and fight), its scripts
    /// wait in the round's lists before it is bought, and it has its number. A purchase hands over that very actor.
    fn shop_slot_set(&self, sc: ShopCtx, index: usize) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        self.in_ctx(&aw, sc, || {
            // SAFETY: see Bridge::with; read only.
            let shop: &Shop = unsafe { &*sc.shop };
            self.shop_actors_gone(shop);
            let Some((id, u)) = shop.slots.get(index).and_then(|s| s.actor).and_then(|id| shop.army.units.get(id).map(|u| (id, u))) else { return };
            if !u.is_charm && !self.engine_actors.borrow().contains_key(&id) {
                self.shop_unit(&aw, id, Name::new(u.data.as_str()), u.level);
            }
        });
    }

    /// The shop has lost its units with nothing told of the slots.
    pub(crate) fn shop_emptied(&self, sc: ShopCtx) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        // SAFETY: see Bridge::with; read only.
        self.in_ctx(&aw, sc, || self.shop_actors_gone(unsafe { &*sc.shop }));
    }

    /// The actor of a unit that stands in the shop, made now.
    fn shop_unit(&self, aw: &Rc<ArmyWorld>, id: UnitId, data: Name, level: u32) -> Option<ObjRef> {
        let w = &aw.world;
        let d = crate::units::find_data(w, data.as_str())?;
        let army = &aw.army;
        let number = next_unit_id(w, crate::units::class_of(&d));
        let x = crate::units::build_unit(w, &d, 0, None, level as i64, &format!("{}#{number}", data.as_str()), None, number, &|u| {
            u.set(n!("@army"), Value::Obj(army.clone()));
            u.set(n!("@shop_unit"), int(id as i64));
        });
        x.ext_ref().unwrap().actor().unwrap().left.set(true);
        self.engine_actors.borrow_mut().insert(id, x.clone());
        Some(x)
    }

    /// The actor of a unit that joins the army: the one it had in the shop, else a new one.
    fn army_unit(&self, aw: &Rc<ArmyWorld>, id: UnitId, data: Name, level: u32, hex: Option<(i32, i32)>) -> ObjRef {
        let w = &aw.world;
        self.out_of_the_shop(w, id, level).unwrap_or_else(|| {
            crate::units::make_unit_of(w, &aw.army, data.as_str(), hex.unwrap_or((0, 0)), level as i64, next_unit_id(w, crate::units::class_named(w, data.as_str())))
        })
    }

    /// A bought unit's actor leaves the shop for the army, with the Level the match's unit has. None: it was in no shop.
    fn out_of_the_shop(&self, w: &World, id: UnitId, level: u32) -> Option<ObjRef> {
        let x = self.engine_actors.borrow_mut().remove(&id).filter(|x| w.owns(x) && !gone_actor(x))?;
        x.props_mut().shift_remove(&n!("@shop_unit"));
        let a = x.ext_ref().unwrap();
        let a = a.actor().unwrap();
        if a.star.replace(level as i64) != level as i64 {
            a.asc.set_base(w, n!("Level"), level as f64);
            a.asc.set_base(w, n!("Health"), a.asc.value(n!("HealthMax")));
        }
        Some(x)
    }

    pub fn sync(&self, m: &mut Match, p: usize) {
        crate::natives_gaps::seat_players(&self.shared.world, m);
        // (a new round: the last planning's seconds do not count from its start, also before it is entered: round_entered)
        if self.shared.round_began.replace(m.now) != m.now {
            self.shared.planning_run.set(0.0);
            self.shared.planning_from.set(None);
        }
        m.players[p].shop.army.advance(self.shared.clock(), &mut m.pool);
        self.refresh_star_up_flags(&mut m.players[p].shop.army);
        let healed = m.players[p].change_health(self.pending_health.replace(0.0));
        if healed != 0.0 {
            self.ledger.borrow_mut().health.push(healed);
            m.health_changed();
        }
        let pn = std::mem::take(&mut *self.pending_numbers.borrow_mut());
        {
            let pl = &mut m.players[p];
            if let Some(v) = pn.health_max {
                pl.health_max = v;
            }
            if let Some(v) = pn.max_interest {
                pl.max_interest = v;
            }
            if let Some(v) = pn.minimum_team_size {
                pl.minimum_team_size = v;
            }
            if let Some(v) = pn.max_team_size_bonus {
                pl.max_team_size_bonus = v;
            }
            if let Some((w, l)) = pn.streaks {
                pl.win_streak = w;
                pl.loss_streak = l;
                self.ledger.borrow_mut().streaks += 1;
            }
            if let Some(v) = pn.interest_override {
                pl.interest_override = v;
            }
            if let Some((add, mul)) = pn.incoming {
                pl.incoming_add = add;
                pl.incoming_mul = mul;
            }
        }
        m.players[p].charms_offered = self.charms_offered.borrow().iter().map(|x| tft_match::Name::new(x.as_str())).collect();
        let pl = &m.players[p];
        *self.mirror.borrow_mut() = Mirror {
            health: pl.health,
            health_max: pl.health_max,
            win_streak: pl.win_streak,
            loss_streak: pl.loss_streak,
            last_fielded: pl.last_fielded.iter().map(|(d, l)| (Name::new(d.as_str()), *l)).collect(),
            now: m.now,
            round: m.round.map(|i| m.rules.rounds[i].clone()),
            max_interest: pl.max_interest,
            interest_override: pl.interest_override,
            minimum_team_size: pl.minimum_team_size,
            max_team_size_bonus: pl.max_team_size_bonus,
            incoming: (pl.incoming_add, pl.incoming_mul),
        };
        crate::natives_results::sync_results(&self.results, &m.players[p]);
        if let Some(aw) = self.aw.borrow().as_ref() {
            self.rows_now(aw, &mut m.players[p].shop.army);
            // the shop takes no command while an armory is open (tag on at its opening, off when it is closed or
            // chosen). Not under record_play: no anvil is opened there and no choice taken.
            if aw.armory.0.borrow().active.is_some() && !self.shared.record_play.get() {
                m.players[p].shop.set_disable_tag(tft_match::shop::ARMORY_OFFERING);
            } else {
                m.players[p].shop.clear_disable_tag(tft_match::shop::ARMORY_OFFERING);
            }
        }
    }

    /// What the shop's filters ask of the army, as it stands now: its unlocks, and Baron Nashor's instruments it may
    /// be offered. This comes before every roll, also one that a purchase or a script starts (the slot of a bought
    /// instrument is filled again by GA_BaronNashor19_ArmyAbility_C, with its tag on the army).
    fn rows_now(&self, aw: &ArmyWorld, army: &mut tft_match::shop::Army) {
        crate::unlocks::sync_army(&aw.world, &aw.army, army);
        let mirror = self.mirror.borrow();
        let stage = mirror.round.as_ref().map_or(0, |r| r.stage as i64);
        army.open_rows = crate::unlocks::ensemble_rows(&aw.world, &aw.army, stage, &mirror.last_fielded);
    }

    /// `rows_now` for a roll inside an event of the shop.
    fn rows_for_a_roll(&self, shop: &mut Shop) {
        if let Some(aw) = self.aw.borrow().as_ref() {
            self.rows_now(aw, &mut shop.army);
        }
    }

    // -- the engine's data of the match's things
    fn data_of(&self, thing: Option<(UnitId, tft_match::Name, bool)>) -> Value {
        let Some((_id, data, is_charm)) = thing else { return Value::None };
        if is_charm {
            return self.shared.paths.get(&Name::new(data.as_str())).and_then(|p| self.shared.image.object(*p)).map(Value::Obj).unwrap_or(Value::None);
        }
        let aw = self.aw.borrow().clone();
        match aw {
            Some(aw) => crate::units::find_data(&aw.world, data.as_str()).map(Value::Obj).unwrap_or(Value::None),
            None => Value::None,
        }
    }

    fn actor_of(&self, w: &World, sc: Option<ShopCtx>, thing: Option<(UnitId, tft_match::Name, bool)>) -> Value {
        let Some((id, data, is_charm)) = thing else { return Value::None };
        if is_charm {
            let known = self.engine_actors.borrow().get(&id).cloned();
            if let Some(a) = known.filter(|a| w.owns(a)) {
                return Value::Obj(a);
            }
            let a = asc::ActorN::new(w, n!("TFTCharm"), Name::new(&format!("{}@shop", data.as_str())));
            let e = a.ext_ref().unwrap();
            let x = e.actor().unwrap();
            *x.data.borrow_mut() = self.data_of(Some((id, data, true))).as_obj().cloned();
            x.team.set(0);
            x.coord.set(None);
            x.left.set(true);
            self.engine_actors.borrow_mut().insert(id, a.clone());
            return Value::Obj(a);
        }
        let aw = self.aw.borrow().clone();
        if let Some(a) = aw.and_then(|aw| aw.units.borrow().iter().find(|(u, _)| *u == id).map(|(_, a)| a.clone())) {
            return Value::Obj(a);
        }
        // a unit standing in a shop slot (shop_slot_set)
        let Some(sc) = sc else { return Value::None };
        // SAFETY: see Bridge::with; read only.
        let level = {
            let shop: &Shop = unsafe { &*sc.shop };
            if shop.army.holds(id) {
                return Value::None;
            }
            shop.army.units[id].level
        };
        let known = self.engine_actors.borrow().get(&id).cloned();
        if let Some(a) = known.filter(|a| w.owns(a)) {
            return Value::Obj(a);
        }
        // (a slot nothing told of)
        let aw = self.aw.borrow().clone();
        aw.and_then(|aw| self.shop_unit(&aw, id, Name::new(data.as_str()), level)).map_or(Value::None, Value::Obj)
    }

    // -- the army's world (all players share self.shared.world; each owns its TFTArmy, Board, Bridge, ArmoryPart)
    fn army_world(&self, _sc: ShopCtx) -> Rc<ArmyWorld> {
        if let Some(aw) = self.aw.borrow().as_ref() {
            return aw.clone();
        }
        let w = self.shared.world.clone();
        if !self.shared.round_set.get() {
            let now = self.mirror.borrow().now;
            w.now.set(now);
            w.phase_start.set(now);
            w.set_phase_quiet(PLANNING);
            if let Some(r) = self.mirror.borrow().round.as_ref() {
                tell_round(&w, r);
                self.shared.round_set.set(true);
            }
        }
        let army = new_army(&w, None, 0);
        // its player's PlayerId: every player's army is side 0 of the one shared world, so the engine's fallback (the
        // army's side + 1, natives_gaps.rs player_id) would give every player 1 and GetHomeBench(1) the first army's
        // bench. The players have the PlayerIds 1..8, the arena number this file gives below (player_index + 1)
        if let Some(p) = crate::natives_more::player_of(&w, &army) {
            p.set(n!("PlayerId"), Value::Int(self.player_index as i64 + 1));
        }
        let bridge = Rc::new(Bridge { pc: RefCell::new(Rc::downgrade(&self.rc())), ctx: Cell::new(None), currency: RefCell::new(Value::None) });
        let armory = Rc::new(crate::armory::ArmoryPart::default());
        crate::armory::register_armory(&w, &army, armory.clone());
        crate::natives_shop::register_shop(&w, &army, bridge.clone());
        crate::natives_results::register_results(&w, &army, self.results.clone());
        let aw = Rc::new(ArmyWorld {
            world: w,
            player_index: self.player_index,
            army,
            board: RefCell::new(None),
            bridge,
            armory,
            key: RefCell::new(None),
            fielded: RefCell::default(),
            units: RefCell::new(Vec::new()),
            numbers: RefCell::new(IndexMap::default()),
            missing_seen: RefCell::new(IndexMap::default()),
            loot_waiting: RefCell::new(Vec::new()),
            loose_items: RefCell::default(),
            traits: crate::traits::KeptTraits::default(),
            following: Cell::new(false),
            changing: Cell::new(false),
            buying: Cell::new(false),
            team_size: Cell::new(None),
            reconciling: Cell::new(false),
            left_out: Cell::new(None),
        });
        *self.aw.borrow_mut() = Some(aw.clone());
        aw.army.set(n!("@actors"), Value::new_list(Vec::new())); // its list from the start: a script adds to an army without units too
        // its home board from the start, empty (a trait actor finds its army through it)
        let home = Board::new(&aw.world, &[], false);
        home.arena.set(self.player_index + 1);
        home.armies.borrow_mut().insert(0, aw.army.clone());
        *aw.army.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&home));
        *aw.board.borrow_mut() = Some(home.clone());
        crate::traits::keep_traits(&aw.world, &aw.army, &aw.traits);
        crate::natives_shop::watch_suppression(&aw.army);
        aw.world.tick_keep(&aw.army, self.player_index); // its places among the ability systems that tick
        crate::items::watch_places(&aw.world);
        // SAFETY: see Bridge::with; read only.
        let empty = unsafe { (*_sc.shop).army.listed().is_empty() };
        let first = self.mirror.borrow().round.as_ref().is_some_and(|r| (r.stage, r.number) == (1, 1));
        if empty || first {
            // the units to come are news to the scripts that listen from now on; a match taken up in its middle finds
            // its units there (nothing is told of them)
            *aw.key.borrow_mut() = Some(vec![(UnitId::MAX, n!("|"), 0, None)]);
        }
        // the player army data's abilities (target_effects.rs give_army_data_abilities), in the shop's context: some bind
        // the shop's events as they start (Twisted Fate's tracker, the unlock manager)
        self.in_ctx(&aw, _sc, || crate::target_effects::give_army_data_abilities(&aw.world, &aw.army));
        // then a trait actor for every trait of the set: the trait subsystem hears of the army when its own data has
        // acted, so the army's own scripts (GA_GameFeel .. GA_TwistedFate19_Army_TrackShop) stand before the traits'
        // (from GA_PlayTraitCelebration on) in every list of listeners and in the pass of the waiting ones.
        self.in_ctx(&aw, _sc, || crate::traits::make_all_trait_actors(&aw.world, &home, 0, &aw.army, &aw.traits));
        self.watch_team_size(&aw);
        // the unlock subsystem hears the army's created event, which comes after the spawn that grants the army
        // data's abilities
        self.in_ctx(&aw, _sc, || crate::unlocks::start(&aw.world, &aw.army));
        aw
    }

    /// Run `f` with the shared match world's active army, shop bridge, and armory pointing at this player (restored after: calls nest).
    fn in_ctx<R>(&self, aw: &Rc<ArmyWorld>, sc: ShopCtx, f: impl FnOnce() -> R) -> R {
        let old_ctx = aw.bridge.ctx.replace(Some(sc));
        let old_shop = aw.world.part::<ShopPart>("shop").current.replace(Some(aw.bridge.clone()));
        let old_army = aw.world.part::<ActiveArmy>("active army").0.replace(Some(aw.army.clone()));
        let old_armory = aw.world.parts.borrow_mut().insert("armory", aw.armory.clone());
        let r = f();
        if let Some(a) = old_armory {
            aw.world.parts.borrow_mut().insert("armory", a);
        } else {
            aw.world.parts.borrow_mut().remove("armory");
        }
        aw.world.part::<ActiveArmy>("active army").0.replace(old_army);
        aw.world.part::<ShopPart>("shop").current.replace(old_shop);
        aw.bridge.ctx.set(old_ctx);
        r
    }

    /// The engine's units follow the match's army when it is no longer what they were made from (true: something
    /// changed; false at once when the units, their data, star levels and hexes are what they were). A unit that was
    /// there before, the same unit, data and star level, keeps its actor; a new one is made, and one whose data or
    /// star level changed behind the world's back, told neither as leaving nor as coming (a star-up, SetActorLevel
    /// and RecreateActorWithData change the key with the unit). The army's home board is one for the whole match,
    /// with its grid, its slots, what the scripts put on it and the army's trait entry.
    ///
    /// The match does its changes at once and hands them over here; the world hears them one by one:
    /// - (1) the star-ups the shop's Army made (Army.star_ups_done), in their order, on the actors the world had
    ///   (tell_star_ups);
    /// - (2) each unit that left the board or the army, in the old order;
    /// - (3) each unit new to the army, to the board or to its hex, in the army's order.
    ///
    /// Each unit goes through all of its own change before the next one moves: its slot's events (left, occupied, the
    /// grid's drop), added to the army, board changed (whose last listener is the trait subsystem: the scripts still
    /// see the old trait counts), location changed, and for a unit out of the army removed; each location change and
    /// removal refreshes the army. A board unit and a bench unit that trade places are one board event naming both,
    /// then a location event each. Nothing is told of units found when a match is taken up in its middle (army_world:
    /// no key yet); their traits count all the same.
    fn units_changed(&self, sc: ShopCtx) -> bool {
        use crate::army_events as AE;
        let aw = self.army_world(sc);
        self.tell_granted(&aw, sc);
        if aw.deployed() {
            self.bench_left(&aw, sc);
            return false; // its units stand on a fight's board: the change is made when they are home again
        }
        // SAFETY: see Bridge::with; the star-ups made since the last time are taken (and the log emptied) before
        // the shop is read, nothing else of it is changed here.
        let star_ups = unsafe { std::mem::take(&mut (*sc.shop).army.star_ups_done) };
        let shop: &Shop = unsafe { &*sc.shop };
        let a = &shop.army;
        // when each came onto the board, before any script hears of the change
        if !aw.fielded_followed(a) {
            *aw.fielded.borrow_mut() = a.board.iter().map(|&u| (u, a.units[u].came_with)).collect();
            let came = a.board_times();
            for (id, x) in aw.units.borrow().iter() {
                if let Some(&t) = came.get(id) {
                    x.set(crate::natives_more::fielded(), Value::Float(t as f64));
                }
            }
        }
        let row = |u: UnitId| (u, Name::new(a.units[u].data.as_str()), a.units[u].level, a.units[u].coord);
        let mut key: Vec<(UnitId, Name, u32, Option<(i32, i32)>)> = a.board_listed().iter().map(|&u| row(u)).collect();
        key.push((usize::MAX, n!("|"), 0, None));
        key.extend(a.bench.iter().map(|&u| (u, Name::new(a.units[u].data.as_str()), a.units[u].level, None)));
        if aw.key.borrow().as_ref() == Some(&key) {
            return false;
        }
        let list_order = a.listed();
        // the units the world holds (those of the board and the bench) in the army's order, with their hex (none: the bench)
        let now: Vec<(UnitId, Name, u32, Option<(i32, i32)>)> = list_order
            .iter()
            .copied()
            .filter(|u| a.board.contains(u) || a.bench.contains(u))
            .map(|u| if a.board.contains(&u) { (u, row(u).1, row(u).2, Some(a.units[u].coord.unwrap_or((0, 0)))) } else { (u, row(u).1, row(u).2, None) })
            .collect();
        let board_ids = a.board_listed();
        let came = a.board_times();
        // each benched one's spot, else its place in the bench's list (a benched unit stands on its slot)
        let bench_at: HashMap<UnitId, i32> = a.bench.iter().enumerate().map(|(i, &u)| (u, a.units[u].bench_slot.map_or(i as i32, |k| k as i32))).collect();
        let over = self.overflowed(shop);
        let hex_now = |id: UnitId| now.iter().find(|e| e.0 == id).and_then(|e| e.3);
        // the clones: a clone remade here gets the army config's clone effect again (GE_Clone: no star-up, no sale,
        // TeamSizeContribution 0; natives_clone.rs AddActorClone)
        let clone_ids: Vec<UnitId> = a.listed().into_iter().filter(|&u| a.units[u].clone).collect();
        // what each unit's actor was made from (the last key), and the units that stay with theirs
        let old_key = aw.key.borrow().clone();
        let before: HashMap<UnitId, (Name, u32)> =
            old_key.as_ref().map(|k| k.iter().filter(|e| e.0 != usize::MAX).map(|e| (e.0, (e.1, e.2))).collect()).unwrap_or_default();
        // (a unit off the grid stands in no key: what its actor is)
        let was_made = |id: UnitId, x: &ObjRef| {
            before.get(&id).copied().or_else(|| {
                let e = x.ext_ref().filter(|_| old_key.is_some() && location(&aw.army, x) != 0)?;
                let ac = e.actor()?;
                let data = ac.data.borrow().as_ref()?.name;
                Some((data, ac.star.get().max(1) as u32))
            })
        };
        let hexes_before: HashMap<UnitId, (i32, i32)> =
            old_key.as_ref().map(|k| k.iter().take_while(|e| e.0 != usize::MAX).filter_map(|e| e.3.map(|c| (e.0, c))).collect()).unwrap_or_default();
        let mut stays: Vec<(UnitId, ObjRef)> = Vec::new();
        // the units off the grid that have an actor (a script's: army_placed) keep it where it is
        let mut off_kept: Vec<(UnitId, ObjRef)> = Vec::new();
        for (id, x) in aw.units.borrow().iter() {
            let now = (Name::new(a.units[*id].data.as_str()), a.units[*id].level);
            // a star-up's survivor keeps its actor: it is merged in place and the used copies are taken out; its
            // Level is raised between the pre star-up and the star-up events (tell_star_ups), and its planning
            // effects stay
            let was = was_made(*id, x);
            let survivor = star_ups.iter().any(|(s, _, _)| s == id) && was.is_some_and(|b| b.0 == now.0) && !gone_actor(x);
            if (was == Some(now) || survivor) && (a.board.contains(id) || a.bench.contains(id)) {
                if survivor {
                    x.ext_ref().unwrap().actor().unwrap().star.set(now.1 as i64);
                }
                stays.push((*id, x.clone()));
            } else if a.off_grid.contains(id) {
                off_kept.push((*id, x.clone()));
            }
        }
        let w = &aw.world;
        let Some(board) = aw.board.borrow().clone() else { return false };
        let army = Value::Obj(aw.army.clone());
        let tell = old_key.is_some();
        let event = |name: &'static str, args: &[Value]| {
            if tell {
                AE::broadcast(w, name, args);
            } else if name == AE::BOARD_CHANGED {
                crate::traits::board_changed(w, &aw.traits, &aw.army, args[1].as_obj().filter(|_| !args[2].truthy()), args[3].as_obj());
            }
        };
        let obj = |x: &ObjRef| Value::Obj(x.clone());
        // a location change told: the event, then the army subsystem's own handler of it (bound first, so told last):
        // the army's refresh, then the location's tags
        let relocated = |x: &ObjRef, from: i64, to: i64| {
            event(AE::LOCATION_CHANGED, &[army.clone(), obj(x), int(from), int(to)]);
            refresh_army(w, &aw.army);
            crate::units::set_army_location(w, x, to);
        };
        let hex_of = |x: &ObjRef| x.ext_ref().unwrap().actor().unwrap().coord.get();
        let changing = aw.changing.replace(true);
        self.in_ctx(&aw, sc, || {
            // with a listener or without: the merge itself (star_up_merge) belongs to the star-up, not to the telling
            let held: Vec<(UnitId, ObjRef)> = aw.units.borrow().clone();
            Self::tell_star_ups(&aw, &held, &star_ups);
            *aw.key.borrow_mut() = Some(key); // (a script's own change in an event below is written into it)
            let kept = |id: UnitId| stays.iter().find(|(k, _)| *k == id).map(|(_, x)| x.clone()).filter(|x| !gone_actor(x));
            // what the scripts put on the board and no unit of the match stands for gives way to the match's units: to the
            // free hex nearest to its own, on none when no hex is free
            for x in board.all_units().iter().filter(|x| !gone_actor(x) && !held.iter().any(|(_, a)| Rc::ptr_eq(a, x))) {
                let Some(c) = hex_of(x).filter(|c| now.iter().any(|e| e.3 == Some(*c))) else { continue };
                let mut taken: Vec<(i32, i32)> = now.iter().filter_map(|e| e.3).collect();
                taken.extend(board.alive().iter().filter(|v| !Rc::ptr_eq(v, x)).filter_map(hex_of));
                let e = x.ext_ref().unwrap();
                let ac = e.actor().unwrap();
                match crate::natives_board::nearest_coord(w, Some(board.centre(w, c)), &taken) {
                    Some(t) => stand(w, &board, x, t),
                    None => {
                        ac.set_coord(w, None);
                        ac.shown.set(None);
                        ac.left.set(true);
                    }
                }
            }
            // a board unit and a bench unit that trade places: (the one that comes, the one that goes)
            let comes_from_bench = |id: UnitId| kept(id).filter(|x| location(&aw.army, x) == BENCH);
            let swap: Option<(ObjRef, ObjRef)> = stays.iter().filter(|(id, x)| hex_now(*id).is_none() && location(&aw.army, x) == BOARD).find_map(|(id, x)| {
                let c = hexes_before.get(id)?;
                now.iter().find(|e| e.3 == Some(*c)).and_then(|e| comes_from_bench(e.0)).map(|u| (u, x.clone()))
            });
            // (2) the units that leave the board or the army
            let mut gone: Vec<ObjRef> = Vec::new();
            for (id, x) in &held {
                if off_kept.iter().any(|(_, k)| Rc::ptr_eq(k, x)) {
                    continue;
                }
                if gone_actor(x) {
                    drop_location(&aw.army, x); // a script ended it
                    aw.loose_items.borrow_mut().extend(crate::items::take_all_off(w, x));
                    gone.push(x.clone());
                    continue;
                }
                let was = location(&aw.army, x);
                if kept(*id).is_some() {
                    if was == BOARD && hex_now(*id).is_none() && !swap.as_ref().is_some_and(|(_, l)| Rc::ptr_eq(l, x)) {
                        off_board(w, &board, x);
                        if let Some(k) = bench_at.get(id) {
                            sit(w, aw.bench_seat(), x, *k);
                        }
                        set_location(&aw.army, x, BENCH);
                        if set_overflow(w, x, false) {
                            crate::traits::overflow_changed(w, &aw.traits, &aw.army, x, false);
                        }
                        event(AE::BOARD_CHANGED, &[army.clone(), Value::None, Value::None, obj(x)]);
                        relocated(x, BOARD, BENCH);
                    }
                    continue;
                }
                // out of the army: off its place, its items off it (the frame moved them to the item bench or the
                // unit that stays), then the events, and the actor's end after them
                if was == BOARD {
                    off_board(w, &board, x);
                }
                drop_location(&aw.army, x);
                aw.loose_items.borrow_mut().extend(crate::items::take_all_off(w, x));
                if now.iter().any(|e| e.0 == *id) {
                    crate::traits::board_changed(w, &aw.traits, &aw.army, None, Some(x)); // made anew below
                } else if was != 0 {
                    // (one with no entry any more: its leaving has been told)
                    if was == BOARD {
                        event(AE::BOARD_CHANGED, &[army.clone(), Value::None, Value::None, obj(x)]);
                    }
                    event(AE::REMOVED_FROM_ARMY, &[army.clone(), obj(x)]);
                    refresh_army(w, &aw.army);
                }
                end_actor(w, x);
                gone.push(x.clone());
            }
            aw.units.borrow_mut().retain(|(_, x)| !gone.iter().any(|g| Rc::ptr_eq(g, x)));
            // the units that change their hex leave the old one first (two that trade theirs)
            for (id, _, _, hex) in &now {
                if let (Some(x), Some(c)) = (kept(*id), hex) {
                    if location(&aw.army, &x) == BOARD && hex_of(&x) != Some(*c) {
                        x.ext_ref().unwrap().actor().unwrap().set_coord(w, None);
                    }
                }
            }
            if let Some((_, l)) = &swap {
                off_board(w, &board, l);
                if let Some(k) = stays.iter().find(|(_, x)| Rc::ptr_eq(x, l)).and_then(|(id, _)| bench_at.get(id)) {
                    sit(w, aw.bench_seat(), l, *k);
                }
            }
            // (3) the units that come, move or are made anew
            for &(id, data, level, hex) in &now {
                if crate::units::find_data(w, data.as_str()).is_none() {
                    continue;
                }
                // (a script ended it in one of the events above: Rakan's clones go with him,
                // GA_Rakan19_UniqueTrait_SpawnClones_C's K2_OnEndAbility; made anew here they would stay and hold his
                // trait up without him)
                // SAFETY: see Bridge::with; read only.
                if !unsafe { (*sc.shop).army.holds(id) } {
                    continue;
                }
                let had = held.iter().find(|(x, _)| *x == id).map(|(_, x)| x.clone());
                let (u, fresh) = match kept(id) {
                    Some(x) => (x, false),
                    None => {
                        let u = self.army_unit(&aw, id, data, level, hex);
                        let e = u.ext_ref().unwrap();
                        let ac = e.actor().unwrap();
                        ac.coord.set(None); // (it takes its place below)
                        ac.left.set(true);
                        if clone_ids.contains(&id) {
                            if let Some(s) = asc_of(&u) {
                                s.apply_to_self(w, n!("GE_Clone_C"), 1.0, 1, None);
                            }
                        }
                        // a staying unit whose actor is a new one, made at its star level: one the world never held (bought and
                        // used up between two looks) takes the used copies' numbers and stacks now, one whose data changed
                        // meanwhile its old actor's (tell_star_ups merged the copies into that one)
                        if let Some((_, used, _)) = star_ups.iter().find(|s| s.0 == id) {
                            let actor = |i: &UnitId| held.iter().find(|(x, _)| x == i).map(|(_, x)| x.clone());
                            let copies: Vec<ObjRef> = had.clone().map_or_else(|| used.iter().filter_map(actor).collect(), |x| vec![x]);
                            if !copies.is_empty() {
                                star_up_merge(w, &u, &copies, None);
                            }
                        }
                        if let Some(&t) = came.get(&id) {
                            u.set(crate::natives_more::fielded(), Value::Float(t as f64));
                        }
                        aw.units.borrow_mut().push((id, u.clone()));
                        (u, true)
                    }
                };
                let remade = fresh && had.is_some();
                if swap.as_ref().is_some_and(|(_, l)| Rc::ptr_eq(l, &u)) {
                    continue; // told with the unit that takes its place
                }
                let from = location(&aw.army, &u);
                if !fresh && from == 0 {
                    continue; // a script took it out of the army in one of the events above
                }
                let to = if hex.is_some() { BOARD } else { BENCH };
                let moved = hex.is_some() && (from != BOARD || hexes_before.get(&id).copied() != hex);
                set_location(&aw.army, &u, to);
                asc::set_army(w, &u, &aw.army);
                match (hex, bench_at.get(&id)) {
                    (Some(c), _) => {
                        stand(w, &board, &u, c);
                        set_slot(&aw.army, &u, (c.0 * 7 + c.1) as i64);
                    }
                    (None, Some(k)) => {
                        sit(w, aw.bench_seat(), &u, *k);
                        set_slot(&aw.army, &u, *k as i64);
                    }
                    _ => {}
                }
                let flagged = over.contains(&id);
                if set_overflow(w, &u, flagged) && from == BOARD {
                    crate::traits::overflow_changed(w, &aw.traits, &aw.army, &u, flagged);
                }
                if fresh && !remade {
                    crate::natives_shop::queue_star_ups(w, &aw.army);
                    event(AE::ADDED_TO_ARMY, &[army.clone(), obj(&u)]);
                }
                let leaves = swap.as_ref().filter(|(x, _)| Rc::ptr_eq(x, &u)).map(|(_, l)| l.clone());
                if let Some(l) = &leaves {
                    set_location(&aw.army, l, BENCH);
                }
                if remade {
                    if to == BOARD && !flagged {
                        crate::traits::board_changed(w, &aw.traits, &aw.army, Some(&u), None);
                    }
                    refresh_army(w, &aw.army);
                    crate::units::set_army_location(w, &u, to);
                    continue;
                }
                if to == BOARD && from != BOARD {
                    // (the third argument: the unit is over the team size)
                    event(AE::BOARD_CHANGED, &[army.clone(), obj(&u), Value::Bool(flagged), leaves.as_ref().map(obj).unwrap_or(Value::None)]);
                }
                if fresh || from != to || moved {
                    relocated(&u, from, to);
                    if let Some(l) = &leaves {
                        relocated(l, BOARD, BENCH);
                    }
                }
            }
            for x in &gone {
                // let go of it, unless a live effect still reads it (asc::release_gone); after the star-ups have read
                // its attributes and stacks
                crate::asc::release_gone(w, x);
            }
            // the lists as the match has them: its board units first, then what the scripts put there; the bench in
            // the order of its spots; the army entries' slots (a board unit's hex, row x 7 + column, a bench unit's
            // spot)
            let actor = |id: &UnitId| aw.units.borrow().iter().find(|(x, _)| x == id).map(|(_, x)| x.clone());
            let on: Vec<ObjRef> = board_ids.iter().filter_map(actor).filter(|x| location(&aw.army, x) == BOARD).collect();
            let mut list = on.clone();
            list.extend(board.all_units().into_iter().filter(|x| !gone_actor(x) && !on.iter().any(|y| Rc::ptr_eq(x, y))));
            for (i, x) in list.iter().enumerate() {
                x.ext_ref().unwrap().actor().unwrap().list_index.set(i);
            }
            *board.units.borrow_mut() = list;
            if let Some(Value::List(l)) = aw.army.props().get(&n!("@actors")).cloned() {
                for e in l.borrow_mut().iter_mut() {
                    let mut v = e.items();
                    let Some(x) = v.first().and_then(|x| x.as_obj().cloned()) else { continue };
                    let id = aw.units.borrow().iter().find(|(_, y)| Rc::ptr_eq(y, &x)).map(|(id, _)| *id);
                    let slot = id.and_then(|id| hex_now(id).map(|c| (c.0 * 7 + c.1) as i64).or_else(|| bench_at.get(&id).map(|&k| k as i64)));
                    if let Some(k) = slot {
                        v[2] = int(k);
                        *e = Value::new_list(v);
                    }
                }
                // the army's one list stands in the order the units joined it
                let at = |e: &Value| {
                    let o = e.items().first().and_then(|v| v.as_obj().cloned());
                    let id = o.and_then(|o| aw.units.borrow().iter().find(|(_, x)| Rc::ptr_eq(x, &o)).map(|(id, _)| *id));
                    id.and_then(|id| list_order.iter().position(|&u| u == id)).unwrap_or(usize::MAX)
                };
                l.borrow_mut().sort_by_key(at);
            }
            // the traits' safety look: a unit that came or went in a way nothing told (setup_kept), the lifted effects
            let defer_traits = w.phase.get() == crate::world::PHASE_COMBAT && self.shared.pending_trait_restore.borrow().contains(&self.player_index);
            apply_home_board_traits(w, &board, &aw.traits, !defer_traits);
        });
        aw.changing.set(changing);
        true
    }

    /// A benched unit that left the army while it fights (a sale: only one in combat cannot be sold) leaves its world
    /// at once: out of the army, then its actor ends; a flight over the bench finds it no more.
    fn bench_left(&self, aw: &Rc<ArmyWorld>, sc: ShopCtx) {
        use crate::army_events as AE;
        // SAFETY: see Bridge::with; read only.
        let holds = |id: UnitId| unsafe { (*sc.shop).army.holds(id) };
        let going: Vec<(UnitId, ObjRef)> = aw.units.borrow().iter().filter(|(id, x)| !holds(*id) && !gone_actor(x) && location(&aw.army, x) == BENCH).cloned().collect();
        if going.is_empty() {
            return;
        }
        let w = &aw.world;
        let changing = aw.changing.replace(true);
        self.in_ctx(aw, sc, || {
            for (id, x) in &going {
                drop_location(&aw.army, x);
                aw.loose_items.borrow_mut().extend(crate::items::take_all_off(w, x));
                AE::broadcast(w, AE::REMOVED_FROM_ARMY, &[Value::Obj(aw.army.clone()), Value::Obj(x.clone())]);
                refresh_army(w, &aw.army);
                end_actor(w, x);
                aw.units.borrow_mut().retain(|(u, _)| u != id);
                if let Some(k) = aw.key.borrow_mut().as_mut() {
                    k.retain(|e| e.0 != *id);
                }
                crate::asc::release_gone(w, x);
            }
        });
        aw.changing.set(changing);
    }

    /// The units the match's own grants put into the army since the last look (Army::put_in: a purchase, an
    /// encounter's, the carousel's, a loot's champion) are made and told now, each as a grant is: added, board,
    /// location, then OnContentGrantedToArmy with no source, all of it before any star-up the unit completes. Nothing
    /// is told of the units found when a match is taken up in its middle.
    fn tell_granted(&self, aw: &Rc<ArmyWorld>, sc: ShopCtx) {
        // SAFETY: see Bridge::with; the list is taken, then the shop is read only.
        let ids = unsafe { std::mem::take(&mut (*sc.shop).army.granted) };
        if aw.key.borrow().is_none() {
            return;
        }
        for id in ids {
            let loc = {
                let a = unsafe { &(*sc.shop).army };
                match () {
                    _ if a.units[id].is_charm || aw.units.borrow().iter().any(|(x, _)| *x == id) => continue,
                    _ if a.board.contains(&id) => BOARD,
                    _ if a.bench.contains(&id) => BENCH,
                    _ if a.off_grid.contains(&id) => crate::natives_board::OFF_GRID,
                    _ => continue,
                }
            };
            self.in_ctx(aw, sc, || self.granted_actor(aw, sc, id, loc, &Value::None));
        }
    }

    /// The army's star-ups, pass by pass until nothing merges, each told as it is made (star_ups_told). An army whose
    /// player is out or that holds Army.Actor.SuppressAllChampionStarups is passed over; one whose unit changes are
    /// being told waits in the queue.
    pub(crate) fn settle_star_ups(&self, sc: ShopCtx) {
        let aw = self.aw.borrow().clone();
        if let Some(aw) = &aw {
            if aw.changing.get() {
                crate::natives_shop::queue_star_ups(&aw.world, &aw.army);
                return;
            }
            crate::natives_shop::unqueue_star_ups(&aw.world, &aw.army);
            self.tell_granted(aw, sc);
            if asc_of(&aw.army).is_some_and(|s| s.owned_tags().contains(&n!("Army.Actor.SuppressAllChampionStarups"))) {
                return;
            }
        }
        if let Some(aw) = &aw {
            crate::natives_shop::settling(&aw.world, &aw.army, true);
        }
        loop {
            // SAFETY: see Bridge::with.
            let (shop, pool) = unsafe { (&mut *sc.shop, &mut *sc.pool) };
            self.refresh_star_up_flags(&mut shop.army);
            if shop.eliminated || !shop.army.star_ups(pool) {
                if let Some(aw) = &aw {
                    crate::natives_shop::settling(&aw.world, &aw.army, false);
                }
                return;
            }
            self.shared.stat("star-ups settled (passes)", 1.0);
            if aw.is_some() {
                self.star_ups_told(sc);
            }
        }
    }

    /// The star-ups the army just made, told to its world: units_changed at home. While the army fights only units of the bench
    /// and off the grid merge (Army::can_merge), and its board stands on the fight's: told here, on their own.
    pub(crate) fn star_ups_told(&self, sc: ShopCtx) {
        use crate::army_events as AE;
        let aw = self.army_world(sc);
        if !aw.deployed() {
            self.units_changed(sc);
            self.reconcile(&aw, sc);
            self.take_bench(sc); // (the items a merge moved)
            return;
        }
        self.tell_granted(&aw, sc);
        // SAFETY: see Bridge::with.
        let star_ups = unsafe { std::mem::take(&mut (*sc.shop).army.star_ups_done) };
        let held: Vec<(UnitId, ObjRef)> = aw.units.borrow().clone();
        let actor = |id: &UnitId| held.iter().find(|(x, _)| x == id).map(|(_, x)| x.clone()).filter(|x| !gone_actor(x));
        let w = &aw.world;
        let army = Value::Obj(aw.army.clone());
        self.in_ctx(&aw, sc, || {
            for (stays, _, level) in &star_ups {
                if let Some(x) = actor(stays) {
                    x.ext_ref().unwrap().actor().unwrap().star.set(*level as i64);
                }
                if let Some(e) = aw.key.borrow_mut().as_mut().and_then(|k| k.iter_mut().find(|e| e.0 == *stays)) {
                    e.2 = *level;
                }
            }
            Self::tell_star_ups(&aw, &held, &star_ups);
            let mut gone: Vec<ObjRef> = Vec::new();
            for id in star_ups.iter().flat_map(|s| &s.1) {
                if let Some(k) = aw.key.borrow_mut().as_mut() {
                    k.retain(|e| e.0 != *id);
                }
                aw.units.borrow_mut().retain(|(x, _)| x != id);
                let Some(x) = actor(id) else { continue };
                // (it leaves as any entry does)
                let stood = location(&aw.army, &x) == BOARD;
                drop_location(&aw.army, &x);
                aw.loose_items.borrow_mut().extend(crate::items::take_all_off(w, &x));
                if stood {
                    AE::broadcast(w, AE::BOARD_CHANGED, &[army.clone(), Value::None, Value::None, Value::Obj(x.clone())]);
                }
                AE::broadcast(w, AE::REMOVED_FROM_ARMY, &[army.clone(), Value::Obj(x.clone())]);
                refresh_army(w, &aw.army);
                end_actor(w, &x);
                gone.push(x);
            }
            // one that stayed off the grid has a place on the bench now (Army::star_ups)
            for (stays, _, _) in &star_ups {
                let spot = unsafe {
                    let a = &(*sc.shop).army;
                    a.bench.contains(stays).then(|| a.units[*stays].bench_slot).flatten()
                };
                let Some((x, k)) = actor(stays).zip(spot) else { continue };
                let from = location(&aw.army, &x);
                if from == BENCH || from == 0 {
                    continue;
                }
                set_location(&aw.army, &x, BENCH);
                sit(w, aw.bench_seat(), &x, k as i32);
                AE::broadcast(w, AE::LOCATION_CHANGED, &[army.clone(), Value::Obj(x.clone()), int(from), int(BENCH)]);
                refresh_army(w, &aw.army);
                crate::units::set_army_location(w, &x, BENCH);
            }
            for x in &gone {
                crate::asc::release_gone(w, x);
            }
        });
        self.take_bench(sc);
    }

    /// The match looks at the world after a call of its own: the frame that call was in is over, and the champion subsystem's
    /// tick has run the star-ups it queued. Not inside a script's own call, nor while a purchase is being told.
    fn settle_after_the_call(&self, aw: &ArmyWorld, sc: ShopCtx) {
        if aw.buying.get() || aw.changing.get() || aw.bridge.ctx.get().is_some() {
            return;
        }
        if crate::natives_shop::unqueue_star_ups(&aw.world, &aw.army) {
            self.settle_star_ups(sc);
        }
    }

    /// The army's world follows the match's board at once: the army's traits are counted again at each change of its
    /// board, an actor taken out of or put into the army's trait record and each trait it touched set to its new
    /// count and level, so a trait's ability starts in the same moment. Called after each change of the match's
    /// board: a unit put onto the board or taken from it (Match.place, Match.to_bench, the env's swap, the planning's
    /// end), a merge or a sale (the shop's board_changed), what the scripts changed (the end of take).
    ///
    /// Nothing is done when the army has no world yet or its units were made from the match's as they are
    /// (board_followed); else the units are made again (units_changed) and what the traits' start handed out is taken
    /// (take), again while that changed the board (a merge of a champion handed out), at most FOLLOW_MOST times. A
    /// unit moved to another hex, put on the bench or taken from it is followed at once too (every add-or-move sends
    /// its location event, a new unit its added event, in the player's own call). A player out of the match is
    /// followed once more, when its units leave (frame.rs eliminate after units_leave): its traits go off with its
    /// units.
    fn follow(&self, sc: ShopCtx) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        // SAFETY: see Bridge::with; read only.
        let followed = || {
            let shop = unsafe { &*sc.shop };
            // (an item a grant laid on the item bench works at once)
            aw.board_followed(&shop.army) && self.overflow_followed(&aw, shop) && crate::army_items::bench_followed(&aw.army, &bench_names(&shop.army))
        };
        if aw.deployed() {
            // (its board stands on the fight's; its bench is the player's own all the while)
            if !aw.following.replace(true) {
                self.units_changed(sc);
                aw.following.set(false);
            }
            return;
        }
        if aw.following.get() || followed() {
            return;
        }
        aw.following.set(true);
        let mut k = 0;
        loop {
            self.units_changed(sc);
            self.reconcile(&aw, sc);
            self.take(sc);
            if followed() {
                break;
            }
            k += 1;
            if k == FOLLOW_MOST {
                self.shared.stat("board still changing after 8 follows", 1.0);
                break;
            }
        }
        aw.following.set(false);
    }

    fn buying(&self, on: bool) {
        if let Some(aw) = self.aw.borrow().as_ref() {
            aw.buying.set(on);
        }
    }

    /// Nothing for follow to do: no army world, follow already running, or the board as it was made from (the
    /// cheap test before EngineCharms::follow syncs the match).
    pub fn board_followed(&self, shop: &Shop) -> bool {
        self.aw.borrow().as_ref().map_or(true, |aw| aw.following.get() || (aw.board_followed(&shop.army) && self.overflow_followed(aw, shop)))
    }

    /// Every unit actor of the army's world holds the items its match unit holds (items::sync_unit_items' test).
    /// board_followed does not look at items, so an equip needs this test: the item's effects (a Tactician's team
    /// size, an emblem's trait) and its listeners (WaitItemEquip) are due at once. The item bench's items the same.
    pub fn items_followed(&self, a: &tft_match::shop::Army) -> bool {
        let Some(aw) = self.aw.borrow().clone() else { return true };
        if !crate::army_items::bench_followed(&aw.army, &bench_names(a)) {
            return false;
        }
        let units = aw.units.borrow();
        units.iter().all(|(id, actor)| match a.units.get(*id) {
            Some(u) => {
                // as multisets: sync_unit_items keeps the actors it has and adds the new ones at the end
                let mut have: Vec<String> = crate::items::synced_items(actor).iter().map(|(h, _)| h.as_str().to_string()).collect();
                let mut want: Vec<String> = u.items.iter().map(|x| x.as_str().to_string()).collect();
                have.sort_unstable();
                want.sort_unstable();
                have == want
            }
            None => true,
        })
    }

    /// (1) of units_changed: the star-ups, on the actors the world had.
    fn tell_star_ups(aw: &ArmyWorld, units: &[(UnitId, ObjRef)], star_ups: &[(UnitId, Vec<UnitId>, u32)]) {
        use crate::army_events as AE;
        let actor_of = |u: UnitId| units.iter().find(|(x, _)| *x == u).map(|(_, a)| a.clone());
        let alive = |a: &ObjRef| !a.ext_ref().unwrap().actor().unwrap().destroyed.get();
        for (stays, used, level) in star_ups {
            let Some(a) = actor_of(*stays) else { continue };
            if !alive(&a) {
                continue;
            }
            let copies: Vec<ObjRef> = used.iter().filter_map(|u| actor_of(*u)).filter(|x| alive(x)).collect();
            let gone: Vec<Value> = copies.iter().cloned().map(Value::Obj).collect();
            let army = Value::Obj(aw.army.clone());
            AE::broadcast(&aw.world, AE::PRE_STAR_UP, &[army.clone(), Value::Obj(a.clone()), Value::new_list(gone.clone())]);
            star_up_merge(&aw.world, &a, &copies, Some(*level));
            AE::broadcast(&aw.world, AE::STAR_UP, &[army, Value::Obj(a.clone()), Value::new_list(gone)]);
        }
    }

    /// The player's army in its world as the match has it now.
    fn army(&self, sc: ShopCtx, rnd: &Round) -> Rc<ArmyWorld> {
        let aw = self.army_world(sc);
        tell_round(&aw.world, rnd); // the round first: what is made below may ask for it at once
        self.take(sc);
        self.units_changed(sc);
        let w = &aw.world;
        w.stage.set(rnd.stage as i64);
        w.round.set(rnd.number as i64);
        w.part::<crate::natives_gas::Pvp>("pvp").0.set(Some(rnd.matchmade));
        let mi = self.mirror.borrow().clone();
        self.set_numbers(sc, &aw);
        let s = asc_of(&aw.army).unwrap();
        let mut last = Vec::new();
        for (name, level) in &mi.last_fielded {
            if let Some(d) = crate::units::find_data(w, name.as_str()) {
                last.push(st(&[("CharacterData", Value::Obj(d.clone())), ("BaseCharacterData", Value::Obj(d)), ("Level", int(*level as i64))]));
            }
        }
        aw.army.set(n!("@last_fielded"), Value::new_list(last));
        let offered: Vec<Value> = self.charms_offered.borrow().iter().filter_map(|x| self.shared.paths.get(x)).filter_map(|p| self.shared.image.object(*p)).map(Value::Obj).collect();
        aw.army.set(n!("@charms_offered"), Value::new_list(offered));
        aw
    }

    /// The army's numbers set to the match's: a number that differs is set as its base, which tells the scripts that
    /// wait for it to change.
    fn set_numbers(&self, sc: ShopCtx, aw: &Rc<ArmyWorld>) {
        // SAFETY: see Bridge::with; read only.
        let shop: &Shop = unsafe { &*sc.shop };
        let mi = self.mirror.borrow().clone();
        let (health, health_max, win_streak, loss_streak) = (mi.health, mi.health_max, mi.win_streak, mi.loss_streak);
        // the army's Interest: the calculation effect of the army's data (DA_DefaultPlayerArmy_19) works it out of
        // Gold and MaxInterest. The phases up to 5 are told before the planning's income, with the interest of the
        // gold held then: GA_UnlockAbility_EarnInterest_C adds it up at phase 4 (Janna's unlock, while Xayah is on
        // the board). An effect that overrides it stays on top of this base (take_numbers).
        let interest = self.shared.rules.interest_with(shop.gold, mi.max_interest, None);
        // LevelMax and ExpPerLevel: the army's bases are the match's own, an effect's override of them goes to the shop (take_numbers)
        let s = asc_of(&aw.army).unwrap();
        let told = aw.numbers.borrow().contains_key(&n!("LevelMax"));
        let level_max = if told { s.base(n!("LevelMax")) } else { shop.level_max as f64 };
        let numbers: [(&str, f64); 17] = [
            ("LevelMax", level_max),
            ("ExpPerLevel", shop.exp_needed_by_curve(&self.shared.data)),
            ("Gold", shop.gold),
            ("Health", health + self.pending_health.get()),
            ("HealthMax", health_max),
            ("WinStreak", win_streak as f64),
            ("LossStreak", loss_streak as f64),
            ("Level", shop.level as f64),
            ("Exp", shop.exp),
            ("ShopSellCostMultiplier", shop.sell_multiplier),
            // the numbers the frame reads (take_numbers)
            ("MaxInterest", mi.max_interest),
            ("Interest", interest),
            ("ExpCost", shop.exp_cost),
            ("ExpPerPurchase", shop.exp_per_purchase),
            ("RerollCost", shop.reroll_cost),
            ("MinimumTeamSize", mi.minimum_team_size),
            ("MaxTeamSizeBonus", mi.max_team_size_bonus),
        ];
        let w = &aw.world;
        self.in_ctx(aw, sc, || {
            for (name, value) in numbers {
                let nm = Name::new(name);
                if !s.has_attr(nm) {
                    s.init_attr(nm, value, None);
                } else if ARMY_OWNED.contains(&name) {
                    // the army's own now (take_numbers takes it back): not set again, the match's value counts as taken
                    aw.numbers.borrow_mut().entry(nm).or_insert(value);
                    continue;
                } else if s.base(nm) != value && name != "ShopSellCostMultiplier" {
                    s.set_base(w, nm, value);
                }
                aw.numbers.borrow_mut().insert(nm, s.value(nm));
            }
            // the unlock subsystem's Level binding (unlocks.rs level_seen)
            crate::unlocks::level_seen(w, &aw.army);
        });
    }

    /// Before every event the match tells the army's world: what its scripts changed is taken, then the army's
    /// numbers are set to the match's. Nothing before the army's world is set up.
    fn numbers(&self, sc: ShopCtx) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        if aw.numbers.borrow().is_empty() {
            return;
        }
        self.take(sc);
        self.set_numbers(sc, &aw);
    }

    /// Time passes in a world, in frames of a thirtieth; when nothing waits for time the clock alone moves.
    fn run(w: &World, seconds: f64) {
        PlayerCharms::run_frames(w, crate::py_round(seconds * 30.0) as i64, &|| false);
    }

    /// run, this many frames; it ends after the frame in which `stop` says so. How many ran.
    fn run_frames(w: &World, frames: i64, stop: &dyn Fn() -> bool) -> i64 {
        let dt = crate::world::FRAME;
        let mut k = 0;
        while k < frames {
            if w.nothing_ticks() {
                let due = w.next_timer_due();
                let skip = match due {
                    None => frames - k,
                    Some(d) => (frames - k).min(0i64.max(((d - w.now.get() - 1e-9) / dt).ceil() as i64 - 1)),
                };
                if skip > 0 {
                    w.skip_latents(skip, dt);
                    w.now.set(w.now.get() + skip as f64 * dt);
                    w.frame.set(w.frame.get() + skip);
                    k += skip;
                    continue;
                }
            }
            w.tick(dt);
            k += 1;
            if stop() {
                break;
            }
        }
        k
    }

    /// What a player who waits for the planning's end sees change on his side, as one number: his gold, experience
    /// and level, his units with their stars and items, his item bench and anvils, his shop and free re-rolls, an
    /// armory that opened, a loot his scripts handed out.
    fn noticed(&self, sc: ShopCtx) -> u64 {
        use std::hash::{Hash, Hasher};
        // SAFETY: see Bridge::with; read only.
        let shop: &Shop = unsafe { &*sc.shop };
        let a = &shop.army;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for u in a.listed() {
            (u, a.units[u].level, a.units[u].items.len()).hash(&mut h);
        }
        (shop.level, a.item_bench.len(), a.armory_keys.len(), shop.free_reroll_counter()).hash(&mut h);
        shop.slots.iter().for_each(|s| s.actor.hash(&mut h));
        let (mut gold, mut exp) = (shop.gold, shop.exp);
        if let Some(aw) = self.aw.borrow().as_ref() {
            // (what the army's effects added and the match has not taken yet: take)
            let s = asc_of(&aw.army).unwrap();
            let more = |k: Name| aw.numbers.borrow().get(&k).map_or(0.0, |was| s.value(k) - was);
            gold += more(n!("Gold"));
            exp += more(n!("Exp"));
            crate::items::items_of(&Value::Obj(aw.army.clone())).len().hash(&mut h);
            aw.armory.0.borrow().active.as_ref().map(|x| x.handle).hash(&mut h);
            let mine = |g: &Value| g.get(n!("army")).as_obj().is_some_and(|x| Rc::ptr_eq(x, &aw.army));
            aw.world.part::<Grants>("grants").0.borrow().iter().filter(|g| mine(g)).count().hash(&mut h);
            (self.lying.borrow().len(), self.open_to_touch()).hash(&mut h);
            // (the coins count from the moment they are asked for, and once more when the last is there)
            let coins = self.coins.borrow();
            gold += coins.iter().map(|c| c.2).sum::<f64>();
            coins.iter().any(|c| c.1 > self.shared.world.now.get() + 1e-6).hash(&mut h);
        }
        (gold.to_bits(), exp.to_bits()).hash(&mut h);
        h.finish()
    }

    /// The board's team size count and the team size, as the frame works them out from the numbers it has (frame.rs
    /// Match::board_count: the units' contributions; Match::team_size: max(MinimumTeamSize, level +
    /// MaxTeamSizeBonus), not below 0; the tactician's items are in MaxTeamSizeBonus already: their effects add to
    /// the army's attribute, taken back by take). What the army's effects changed of the two and the match has not
    /// taken yet counts too.
    pub fn team_numbers(&self, shop: &Shop) -> (i64, i64) {
        let mi = self.mirror.borrow();
        let aw = self.aw.borrow();
        let army = aw.as_ref().and_then(|aw| Some((asc_of(&aw.army)?, aw.numbers.borrow())));
        let more = |k: Name| army.as_ref().and_then(|(s, taken)| Some(s.value(k) - taken.get(&k)?)).unwrap_or(0.0);
        let least = mi.minimum_team_size + more(n!("MinimumTeamSize"));
        let bonus = mi.max_team_size_bonus + more(n!("MaxTeamSizeBonus"));
        let team = ((least.floor() as i64).max(shop.level as i64 + bonus.floor() as i64)).max(0);
        let count: i64 = shop.army.board.iter().map(|&u| self.shared.rules.unit_contribution(&shop.army.units[u])).sum();
        (count, team)
    }

    /// The match's board units over the team size (Rules::overflowed): the player's own move never makes one; a team slot
    /// lost, or a unit a script or a loot puts on a full board does.
    fn overflowed(&self, shop: &Shop) -> Vec<UnitId> {
        self.shared.rules.overflowed(&shop.army, self.team_numbers(shop).1)
    }

    /// The units over the team size are flagged as the match has them.
    fn overflow_followed(&self, aw: &ArmyWorld, shop: &Shop) -> bool {
        let over = self.overflowed(shop);
        let units = aw.units.borrow();
        let flagged = |x: &ObjRef| asc_of(x).is_some_and(|s| s.tags.has_exact(n!("Army.Actor.Overflow")));
        units.iter().all(|(id, x)| flagged(x) == over.contains(id))
    }

    /// The reconciliation: flags change one at a time, the first unit in the army's order that is not as it should
    /// be, worked out anew after each; when none is left the first changed unit is told with the flag it has now (it
    /// leaves the trait counts or joins them again), then the flags are looked at again before the next one is told.
    /// In one run a unit is flagged once and cleared once at most; one whose flag or place changed while it was told
    /// is told again. 128 changes and 128 tellings at most. Asked for again inside itself it does nothing.
    fn reconcile(&self, aw: &Rc<ArmyWorld>, sc: ShopCtx) {
        if aw.reconciling.replace(true) {
            return;
        }
        let flag = |x: &ObjRef| crate::natives_more::overflows(x);
        let (mut done, mut changed): ([Vec<UnitId>; 2], Vec<(UnitId, ObjRef)>) = Default::default();
        let mut told = 0;
        loop {
            while done[0].len() + done[1].len() < 128 {
                // SAFETY: see Bridge::with; read only.
                let shop: &Shop = unsafe { &*sc.shop };
                aw.team_size.set(Some(self.team_numbers(shop).1));
                let over = match aw.left_out.get() {
                    None => self.overflowed(shop),
                    Some(id) => {
                        let mut army = shop.army.clone();
                        army.board.retain(|&u| u != id);
                        self.shared.rules.overflowed(&army, self.team_numbers(shop).1)
                    }
                };
                let mut units: Vec<(UnitId, ObjRef)> = aw.units.borrow().iter().filter(|(_, x)| !gone_actor(x)).cloned().collect();
                let list = aw.army.props().get(&n!("@actors")).cloned().unwrap_or(Value::None).items();
                let at = |x: &ObjRef| list.iter().position(|e| e.items().first().and_then(|v| v.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, x)));
                units.sort_by_key(|(_, x)| at(x).unwrap_or(usize::MAX));
                let next = units.into_iter().find(|(id, x)| over.contains(id) != flag(x) && !done[over.contains(id) as usize].contains(id));
                let Some((id, x)) = next else { break };
                let to = over.contains(&id);
                self.in_ctx(aw, sc, || set_overflow(&aw.world, &x, to));
                done[to as usize].push(id);
                changed.push((id, x));
            }
            let Some((id, x)) = changed.get(told).filter(|_| told < 128).cloned() else { break };
            told += 1;
            let was = (flag(&x), location(&aw.army, &x));
            self.in_ctx(aw, sc, || crate::traits::overflow_changed(&aw.world, &aw.traits, &aw.army, &x, was.0));
            if (flag(&x), location(&aw.army, &x)) != was {
                changed.push((id, x));
            }
        }
        aw.reconciling.set(false);
    }

    /// The army watches its Level, MinimumTeamSize and MaxTeamSizeBonus: at each change of one its greatest team size
    /// is worked out there and then, and when it is another the units over it are flagged or cleared at once. So a
    /// Tactician's item that goes from the item bench onto a unit takes its place away for a moment inside the move
    /// (off the army, then on the unit): on a full board the unit that came last is flagged and cleared again, and
    /// the traits count it out and in.
    fn watch_team_size(&self, aw: &Rc<ArmyWorld>) {
        let (me, at) = (Rc::downgrade(&self.rc()), Rc::downgrade(aw));
        let f: asc::AttrListener = Rc::new(move |_w: &World, _n: Name, old: f64, new: f64| {
            let (Some(pc), Some(aw)) = (me.upgrade(), at.upgrade()) else { return };
            // (outside a call for this player nothing of the match is at hand: follow does it after)
            let Some(sc) = aw.bridge.ctx.get().filter(|_| old != new) else { return };
            // SAFETY: see Bridge::with; read only.
            if aw.team_size.get() != Some(pc.team_numbers(unsafe { &*sc.shop }).1) {
                pc.reconcile(&aw, sc);
            }
        });
        let s = asc_of(&aw.army).unwrap();
        for name in [n!("Level"), n!("MinimumTeamSize"), n!("MaxTeamSizeBonus")] {
            s.attr_listeners.borrow_mut().entry(name).or_default().push(f.clone());
        }
    }

    /// What the scripts of the army's world handed out or changed since the last time goes into the match.
    fn take(&self, sc: ShopCtx) {
        self.take_bench(sc); // the item bench and anvils (army_items.rs), before all else
        let Some(aw) = self.aw.borrow().clone() else { return };
        // each unit's TeamSizeContribution as its actor holds it (effects change it: GE_TheGoldenDragon); the army's
        // team size count reads it as an int (frame.rs Rules::unit_contribution)
        for (id, actor) in aw.units.borrow().iter() {
            if let Some(s) = asc_of(actor) {
                if let Some(v) = Some(n!("TeamSizeContribution")).filter(|a| s.has_attr(*a)).map(|a| s.value(a)) {
                    // SAFETY: see Bridge::with.
                    unsafe {
                        let shop = &mut *sc.shop;
                        if let Some(u) = shop.army.units.get_mut(*id) {
                            u.team_size = Some(v as i64);
                        }
                    }
                }
            }
        }
        if aw.numbers.borrow().is_empty() {
            return;
        }
        let w = &aw.world;
        let s = asc_of(&aw.army).unwrap();
        let drain_mine = || -> Vec<Value> {
            let gp = w.part::<Grants>("grants");
            let mut all = gp.0.borrow_mut();
            let mut mine = Vec::new();
            let mut rest = Vec::new();
            for g in all.drain(..) {
                let target = g.get(crate::n!("army"));
                let is_mine = match target.as_obj() {
                    Some(a) => Rc::ptr_eq(a, &aw.army),
                    None => true,
                };
                if is_mine {
                    mine.push(g);
                } else {
                    rest.push(g);
                }
            }
            *all = rest;
            mine
        };
        let mut grants = drain_mine();
        // An army whose player is out has been cleaned up: what its scripts hand out in the frames until its augments
        // have ended goes to nobody. The coins are left as they were.
        // SAFETY: see Bridge::with; read only.
        if unsafe { (*sc.shop).eliminated } {
            grants.retain(|g| g.get(crate::n!("what")).name() == Some(n!("gold")));
            aw.loot_waiting.borrow_mut().clear();
        }
        // a loot's champion (or anvil) kept in its orb: given once there is room
        // (not inside a purchase, which is one call: what waits for a place is tried by the take that follows it)
        let waiting: Vec<ObjRef> = if aw.buying.get() { Vec::new() } else { std::mem::take(&mut *aw.loot_waiting.borrow_mut()) };
        let (retry, before) = (!waiting.is_empty(), crate::loot_events::actors_now(&aw.army));
        if retry {
            self.in_ctx(&aw, sc, || crate::loot_events::retry(&aw.world, &aw.army));
        }
        for d in waiting {
            if self.shared.image.is_a(d.cls, n!("TFTArmoryKeyData")) {
                self.give_anvil(sc, &d, &loot_reward()); // an anvil (charms_armory.rs)
                continue;
            }
            if self.shared.image.is_a(d.cls, n!("TFTItemData")) {
                self.give_data(sc, &aw, &d, &loot_reward(), &Value::None, 0); // (waits on when there is still no place)
                continue;
            }
            // SAFETY: see Bridge::with; read only.
            let room = unsafe { (*sc.shop).army.can_take(tft_match::Name::new(d.name.as_str()), 1, 1) };
            if room {
                self.give_champion(sc, &d, &loot_reward(), &Value::None);
            } else {
                aw.loot_waiting.borrow_mut().push(d);
            }
        }
        if retry {
            let left = aw.loot_waiting.borrow().clone();
            self.in_ctx(&aw, sc, || crate::loot_events::retried(&aw.world, &aw.army, &left, &before));
            // (what the listeners of a loot that ended just now grant, GA_BonusGift_C's next orb, is of this take too)
            grants.extend(drain_mine());
        }
        let mut change: IndexMap<&str, f64> = IndexMap::default();
        for k in TAKEN {
            let nm = Name::new(k);
            let before = aw.numbers.borrow().get(&nm).copied().unwrap_or(0.0);
            change.insert(k, s.value(nm) - before);
            aw.numbers.borrow_mut().insert(nm, s.value(nm));
        }
        let mut gold = change["Gold"];
        let mut handed: Vec<Name> = Vec::new();
        // What a collected orb's listeners hand out is taken in the same take: gold and what collects itself at once,
        // an orb lies until its player opens it (at once without leave_loot). GRANT_PASSES guards against a script
        // that never stops
        let mut pass = 0;
        while !grants.is_empty() {
            pass += 1;
            for g in std::mem::take(&mut grants) {
                // a grant's data named by a soft reference (GA_GrantDataAsLoot's item, a trait augment's champion) is loaded
                let data = match g.get(crate::n!("data")) {
                    v @ Value::Soft(_) => crate::tables::loaded(w, &v).map(Value::Obj).unwrap_or(v),
                    v => v,
                };
                if g.get(crate::n!("what")).name() == Some(n!("gold")) {
                    let a = g.get(crate::n!("amount"));
                    let amount = if a.truthy() { a.f() } else { 0.0 };
                    // SpawnGoldCoins' CollectionTiming: Default coins (0) lie on the board until the player collects
                    // them, VacuumOnSpawn (1) are taken as they come (coins_come). Under hold_loot the Default ones
                    // are held and the others taken at once. A grant with no timing (GrantGold) is gold.
                    let timing = g.get(crate::n!("timing"));
                    let default_timing = !matches!(timing, Value::None) && timing.i() == 0;
                    if self.shared.hold_loot.get() && amount > 0.0 && default_timing {
                        self.shared.loot_held.borrow_mut().push(HeldLoot { player: self.player_index, orb: Some("DA_GoldCoin".into()), rewards: Vec::new(), picks: 0, gold: amount });
                        self.shared.stat("gold coins held back", amount);
                        continue;
                    }
                    if matches!(timing, Value::None) || self.shared.record_play.get() {
                        gold += amount;
                    } else {
                        self.coins_come(w, g.get(crate::n!("t")).f(), amount, !default_timing, g.get(crate::n!("single")).truthy());
                    }
                } else if g.get(crate::n!("what")).name() == Some(n!("loot")) {
                    // a TFTLoot made by a grant ("data" its TFTLootData or none, "rewards")
                    self.shared.stat("loot granted", 1.0);
                    let rewards: Vec<ObjRef> = g.get(crate::n!("rewards")).items().iter().filter_map(|r| crate::tables::loaded(w, r)).collect();
                    if self.shared.hold_loot.get() {
                        let orb = data.as_obj();
                        let picks = match orb.filter(|o| crate::tables::loaded(w, &o.get_n(n!("DropDataTable"))).is_some()) {
                            Some(o) => match o.get_n(n!("PickCount")) {
                                Value::None => 1,
                                v => v.i(),
                            },
                            None => 0,
                        } + orb.map_or(0, |o| o.get_n(n!("SpecificDrops")).items().len() as i64);
                        self.shared.loot_held.borrow_mut().push(HeldLoot {
                            player: self.player_index,
                            orb: orb.map(|o| o.name.as_str().to_owned()),
                            rewards: rewards.iter().map(|r| r.name.as_str().to_owned()).collect(),
                            picks,
                            gold: 0.0,
                        });
                        self.shared.stat("loot held back", 1.0);
                        continue;
                    }
                    // (it lies until it is collected: its grant comes again then, EngineCharms::open_lying)
                    let opened = g.get(crate::n!("@opened")).truthy();
                    if self.shared.leave_loot.get() && !opened && data.as_obj().is_some_and(|o| !crate::match_loot::collects_itself(o)) {
                        self.lying.borrow_mut().push_back((g.get(crate::n!("t")).f(), g));
                        self.shared.stat("loot left lying", 1.0);
                        continue;
                    }
                    gold += self.coins_of_an_orb(w, self.open_loot(sc, &aw, data.as_obj(), &rewards, 0, g.get(crate::n!("loot")).as_obj()).0);
                    // (the player collects one orb after the other: the frame's star-ups before the next)
                    self.settle_after_the_call(&aw, sc);
                } else if let Some(d) = data.as_obj().filter(|d| d.cls == n!("TFTCharmData")) {
                    handed.push(d.name);
                } else if let Some(d) = data.as_obj() {
                    gold += self.give_data(sc, &aw, d, &g.get(crate::n!("delivery")), &g.get(crate::n!("source")), 0).0;
                } else {
                    self.shared.stat(&format!("handed out and not taken: {}", pstr(&g.get(crate::n!("what")))), 1.0);
                }
            }
            grants = drain_mine();
            if !grants.is_empty() {
                self.shared.stat("grants handed out while grants were taken", grants.len() as f64);
                if pass >= GRANT_PASSES {
                    self.shared.stat("grants left after take's last pass", grants.len() as f64);
                    w.part::<Grants>("grants").0.borrow_mut().extend(grants.drain(..)); // left for the next take
                    break;
                }
            }
        }
        gold += self.coins_got(w, false);
        // SAFETY: see Bridge::with.
        let shop = unsafe { &mut *sc.shop };
        if gold != 0.0 {
            let was = shop.gold;
            shop.gold = 0f64.max(shop.gold + gold);
            self.ledger.borrow_mut().gold.push(shop.gold - was);
            self.shared.stat("gold handed out", gold);
        }
        if change["Health"] != 0.0 {
            self.pending_health.set(self.pending_health.get() + change["Health"]);
            self.shared.stat("health changed", 1.0);
        }
        if change["Exp"] > 0.0 {
            let data = unsafe { &*sc.data };
            shop.add_exp(data, change["Exp"].trunc() as i64);
            self.ledger.borrow_mut().exp += change["Exp"].trunc();
            self.shared.stat("experience given", change["Exp"].trunc());
        }
        if change["ShopSellCostMultiplier"] != 0.0 {
            shop.sell_multiplier = s.value(n!("ShopSellCostMultiplier"));
            self.shared.stat("sell price factor changed", 1.0);
        }
        *self.charms_offered.borrow_mut() = aw.army.props().get(&n!("@charms_offered")).cloned().unwrap_or(Value::None).items().iter().filter_map(|d| d.as_obj().map(|o| o.name)).collect();
        let missing: Vec<(String, usize)> = w.vm.missing.borrow().iter().map(|(k, v)| (k.clone(), *v)).collect();
        for (k, v) in missing {
            if v > aw.missing_seen.borrow().get(&k).copied().unwrap_or(0) {
                self.shared.stat(&format!("asked for and not answered: {k}"), 1.0);
            }
            aw.missing_seen.borrow_mut().insert(k, v);
        }
        for other in handed {
            self.shared.stat("charms handed out by a charm", 1.0);
            self.man.bought.borrow_mut().push(other);
            self.give(sc, other, None);
        }
        self.take_numbers(sc);
        self.settle_after_the_call(&aw, sc);
        self.follow(sc); // what the scripts changed of the board (a merge): the traits follow
    }

    /// The army's numbers as the world's effects and scripts left them, into the match: free re-rolls a script put on
    /// the army as GE_RerollCostMod effects become the shop's charges of that kind and the effect is taken off the
    /// army; ARMY_OWNED where the army's value is not the one taken last; the streaks when the world changed them, a
    /// non-zero new one clearing the other; an Override on Interest. What goes to the match's Player waits in
    /// pending_numbers for the next sync; the mirror has it at once.
    pub(crate) fn take_numbers(&self, sc: ShopCtx) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        if aw.numbers.borrow().is_empty() {
            return;
        }
        let w = &aw.world;
        let s = asc_of(&aw.army).unwrap();
        let effects: Vec<Rc<asc::Eff>> = s.effects.borrow().values().cloned().collect();
        for eff in effects {
            // its level rounded half up is its kind; 0 (without end) no payload gives, outside 0 to 4 it is none
            let kind = (eff.spec.level.get() + 0.5).floor();
            if eff.removed.get() || eff.spec.cls != Name::new(REROLL_COST_MOD) || !(1.0..=4.0).contains(&kind) {
                continue;
            }
            let mut price = 0.0;
            for m in asc::modifiers(&eff.spec.defn) {
                if asc::attr_name(&m.get(n!("Attribute"))) == Some(n!("RerollCost")) {
                    price = asc::magnitude(w, &m.get(n!("ModifierMagnitude")), &eff.spec, Some(&s)).unwrap_or(0.0);
                }
            }
            // SAFETY: see Bridge::with.
            unsafe { (*sc.shop).free_reroll_charges.push((kind as u8, price as f32 as f64)) };
            self.in_ctx(&aw, sc, || asc::remove_effect(w, &eff, false));
            self.shared.stat("free re-rolls given", 1.0);
        }
        for name in ARMY_OWNED {
            let nm = Name::new(name);
            let Some(last) = aw.numbers.borrow().get(&nm).copied() else { continue };
            if !s.has_attr(nm) {
                continue;
            }
            let v = s.value(nm);
            if v == last {
                continue;
            }
            aw.numbers.borrow_mut().insert(nm, v);
            let mut pn = self.pending_numbers.borrow_mut();
            let mut mi = self.mirror.borrow_mut();
            match name {
                "HealthMax" => {
                    pn.health_max = Some(v);
                    mi.health_max = v;
                }
                "MaxInterest" => {
                    pn.max_interest = Some(v);
                    mi.max_interest = v;
                }
                "MinimumTeamSize" => {
                    pn.minimum_team_size = Some(v);
                    mi.minimum_team_size = v;
                }
                "MaxTeamSizeBonus" => {
                    pn.max_team_size_bonus = Some(v);
                    mi.max_team_size_bonus = v;
                }
                // SAFETY: see Bridge::with.
                "ExpCost" => unsafe { (*sc.shop).exp_cost = v },
                "ExpPerPurchase" => unsafe { (*sc.shop).exp_per_purchase = v },
                _ => unsafe { (*sc.shop).reroll_cost = v },
            }
            drop((pn, mi));
            self.shared.stat(&format!("army number taken: {name}"), 1.0);
        }
        let (cap, need) = (n!("LevelMax"), n!("ExpPerLevel"));
        if aw.numbers.borrow().contains_key(&cap) {
            // SAFETY: see Bridge::with.
            unsafe {
                (*sc.shop).level_max = s.value(cap).max(0.0) as u32;
                (*sc.shop).exp_per_level_set = (s.value(need) != s.base(need)).then(|| s.value(need));
            }
        }
        let (wn, ln) = (n!("WinStreak"), n!("LossStreak"));
        let last_win = aw.numbers.borrow().get(&wn).copied();
        let last_loss = aw.numbers.borrow().get(&ln).copied();
        if let (true, true, Some(last_win), Some(last_loss)) = (s.has_attr(wn), s.has_attr(ln), last_win, last_loss) {
            let (win, loss) = (s.value(wn), s.value(ln));
            let (new_win, new_loss) = (win != last_win, loss != last_loss);
            if new_win || new_loss {
                if new_win && win != 0.0 && loss != 0.0 {
                    // a non-zero new WinStreak clears LossStreak
                    self.in_ctx(&aw, sc, || s.set_base(w, ln, 0.0));
                } else if new_loss && loss != 0.0 && win != 0.0 {
                    // ... and the other way round
                    self.in_ctx(&aw, sc, || s.set_base(w, wn, 0.0));
                }
                let (win, loss) = (s.value(wn), s.value(ln));
                aw.numbers.borrow_mut().insert(wn, win);
                aw.numbers.borrow_mut().insert(ln, loss);
                self.pending_numbers.borrow_mut().streaks = Some((win as i64, loss as i64));
                {
                    let mut mi = self.mirror.borrow_mut();
                    mi.win_streak = win as i64;
                    mi.loss_streak = loss as i64;
                }
                self.shared.stat("army number taken: streak", 1.0);
            }
        }
        let (a, b) = (s.evaluate(n!("Interest"), 0.0, None), s.evaluate(n!("Interest"), 1.0, None));
        let overridden = if a == b { Some(a) } else { None };
        let before = self.mirror.borrow().interest_override;
        if overridden != before {
            self.pending_numbers.borrow_mut().interest_override = Some(overridden);
            self.mirror.borrow_mut().interest_override = overridden;
            self.shared.stat("army number taken: Interest", 1.0);
        }
        // the player damage the army takes goes through the modifiers in force on its IncomingDamage
        // (GE_CursedCrown_Army_C x 2); the frame holds them as a line, base x mul + add
        let (a, b) = (s.evaluate(n!("IncomingDamage"), 0.0, None), s.evaluate(n!("IncomingDamage"), 1.0, None));
        let incoming = (a, b - a);
        if incoming != self.mirror.borrow().incoming {
            self.pending_numbers.borrow_mut().incoming = Some(incoming);
            self.mirror.borrow_mut().incoming = incoming;
            self.shared.stat("army number taken: IncomingDamage", 1.0);
        }
    }

    // -- what a grant gives, by the data's class
    /// One thing granted to the player; (gold it gives, how many things it gave).
    fn give_data(&self, sc: ShopCtx, aw: &Rc<ArmyWorld>, d: &ObjRef, delivery: &Value, source: &Value, depth: i64) -> (f64, i64) {
        let img = self.shared.image.clone();
        if img.is_a(d.cls, n!("TFTLootData")) {
            let (gold, _n) = self.open_loot(sc, aw, Some(d), &[], depth + 1, None);
            return (gold, 1);
        }
        if img.is_a(d.cls, n!("TFTGameplayAbilityPayloadData")) {
            return (0.0, self.give_abilities(sc, aw, d));
        }
        if img.is_a(d.cls, n!("TFTGameplayEffectPayloadData")) {
            return self.give_effects(sc, aw, d);
        }
        if img.is_a(d.cls, n!("TFTChampionData")) {
            return (0.0, self.give_champion(sc, d, delivery, source));
        }
        if img.is_a(d.cls, n!("TFTArmoryKeyData")) {
            return (0.0, self.give_anvil(sc, d, delivery)); // an anvil (charms_armory.rs)
        }
        if img.is_a(d.cls, n!("TFTItemData")) {
            // no place left on the item bench: the grant is refused, a loot's item waits in its orb
            // SAFETY: see Bridge::with; read only.
            if !unsafe { (*sc.shop).army.item_bench_room(tft_match::Name::new(d.name.as_str())) } {
                if let (true, Some(aw)) = (is_loot_reward(delivery), self.aw.borrow().clone()) {
                    aw.loot_waiting.borrow_mut().push(d.clone());
                }
                self.shared.stat("items not granted: the item bench is full", 1.0);
                return (0.0, 0);
            }
            // SAFETY: see Bridge::with.
            unsafe {
                let army = &mut (*sc.shop).army;
                army.item_bench.push(tft_match::Name::new(d.name.as_str()));
                army.items_granted.push(tft_match::Name::new(d.name.as_str()));
            }
            self.shared.stat("items granted", 1.0);
            self.items_given.set(self.items_given.get() + 1.0);
            return (0.0, 1);
        }
        self.shared.stat(&format!("handed out and not taken: {}", d.cls), 1.0);
        (0.0, 0)
    }

    /// An ability payload: each entry of its Abilities, in the list's order, is given to the army at level 1 with the
    /// payload data as its source and activated once (it goes when its run ends). An entry with no ability refuses
    /// the whole grant (code 2). What the scripts hand out is taken in take's next pass: True Damage's cash-outs,
    /// Sona's forms, the Glitterbomb finale's radiant items.
    fn give_abilities(&self, sc: ShopCtx, aw: &Rc<ArmyWorld>, d: &ObjRef) -> i64 {
        let given = self.in_ctx(aw, sc, || crate::natives_armory::give_ability_payload(&aw.world, &aw.army, d));
        self.shared.stat(if given { "ability payloads" } else { "ability payloads not granted" }, 1.0);
        given as i64
    }

    /// An effect payload: each of its Effects is applied to the army itself at level 1, in the list's order; the next
    /// take carries the experience, health and free re-rolls into the match. An effect that adds Gold is paid as
    /// gold. The effects of the set's payloads are one constant modifier each, so the grant's source actor plays no
    /// part.
    fn give_effects(&self, sc: ShopCtx, aw: &Rc<ArmyWorld>, d: &ObjRef) -> (f64, i64) {
        let classes: Option<Vec<Name>> = d.get_n(n!("Effects")).items().iter().map(|e| e.class_name()).collect();
        let Some(classes) = classes.filter(|l| !l.is_empty()) else {
            self.shared.stat("effect payloads not granted: an entry that is no effect", 1.0);
            return (0.0, 0);
        };
        let s = asc_of(&aw.army).unwrap();
        let mut gold = 0.0;
        self.in_ctx(aw, sc, || {
            for cls in classes {
                let coins = gold_of_effect(&aw.world, cls);
                if coins == 0.0 {
                    s.apply_to_self(&aw.world, cls, 1.0, 1, None);
                }
                gold += coins;
            }
        });
        self.shared.stat(if gold != 0.0 { "gold payloads" } else { "effect payloads" }, 1.0);
        (gold, 1)
    }

    /// A champion granted, by its delivery (see place_champion); how many things it gave. A loot's champion with no room waits
    /// in its orb, a grant's in the orb its delivery names, opened as a loot's is.
    fn give_champion(&self, sc: ShopCtx, d: &ObjRef, delivery: &Value, source: &Value) -> i64 {
        let (dest, policy) = (delivery.get(n!("Destination")).i(), delivery.get(n!("FallbackPolicy")).i());
        (self.grant_now(sc, d, 1, dest, if is_loot_reward(delivery) { TO_LOOT } else { policy }, source).0 == 0) as i64
    }

    /// GrantContentToArmy of a champion data done at once (Bridge::grant_now): the unit placed (place_champion), its
    /// actor made and put into the army, the events of one add in their order (added, board changed, location
    /// changed), then the grant told. Its star-up is settled later, at the champion subsystem's next tick, so the
    /// actor answered is the granted one even when the star-up uses it.
    fn grant_now(&self, sc: ShopCtx, d: &ObjRef, star: i64, dest: i64, policy: i64, source: &Value) -> (i64, Option<ObjRef>) {
        let Some(aw) = self.aw.borrow().clone() else { return (10, None) };
        let (id, loc) = {
            // SAFETY: see Bridge::with.
            let (shop, pool, data) = unsafe { (&mut *sc.shop, &mut *sc.pool, &*sc.data) };
            shop.army.instant_of(aw.world.now.get());
            match place_champion(shop, pool, data, d, star.max(1) as u32, dest, policy) {
                Put::Refused(why) => {
                    self.shared.stat(why, 1.0);
                    return (10, None);
                }
                Put::Loot => {
                    aw.loot_waiting.borrow_mut().push(d.clone());
                    self.shared.stat("champions kept in an orb (no room)", 1.0);
                    return (0, None);
                }
                Put::At(id, loc) => (id, loc),
            }
        };
        self.shared.stat(put_stat(loc), 1.0);
        let u = self.in_ctx(&aw, sc, || self.granted_actor(&aw, sc, id, loc, source));
        (0, Some(u))
    }

    /// The actor of a unit just granted, standing where the match has it, and the events of its coming (grant_now).
    fn granted_actor(&self, aw: &Rc<ArmyWorld>, sc: ShopCtx, id: UnitId, loc: i64, source: &Value) -> ObjRef {
        use crate::army_events as AE;
        let w = &aw.world;
        let (data, level, hex, spot) = {
            // SAFETY: see Bridge::with; read only.
            let u = unsafe { &(&(*sc.shop).army.units)[id] };
            (Name::new(u.data.as_str()), u.level, u.coord, u.bench_slot)
        };
        let u = self.army_unit(aw, id, data, level, hex);
        // on the home board at once: the scripts that grant to the board (Destination 2: Armor Stand, Call to Chaos,
        // Dummify, GA_GrantBoardOnlyUnit_C, Omelas, Replication, The Tower) do it at their augment's pick or as a
        // round changes, when the armies are at home. An offer that waited for an armory and is picked while the
        // fights run: the unit waits for the way home
        let home = aw.board.borrow().clone().filter(|_| !aw.deployed());
        match (hex, home) {
            (Some(c), Some(b)) => crate::natives_more::join(w, &b, &u, 0, c),
            _ => {
                let e = u.ext_ref().unwrap();
                let x = e.actor().unwrap();
                x.coord.set(None);
                x.left.set(true);
                *x.board.borrow_mut() = None;
                if let Some(k) = spot {
                    sit(w, aw.bench_seat(), &u, k as i32);
                }
            }
        }
        aw.unit_joins(id, &u, data, level, hex, loc == BENCH);
        crate::natives_shop::queue_star_ups(w, &aw.army);
        let army = Value::Obj(aw.army.clone());
        set_location(&aw.army, &u, loc);
        if let Some(k) = hex.map(|c| (c.0 * 7 + c.1) as i64).or(spot.map(|k| k as i64)) {
            set_slot(&aw.army, &u, k);
        }
        asc::set_army(w, &u, &aw.army);
        if loc == crate::natives_board::OFF_GRID {
            // a grant that waits off the grid for its star-up fights nowhere until it is on the board
            if let Some(s) = asc_of(&u) {
                s.tags.add1(w, n!("Army.Actor.SkipOffGridCombatRegistration"));
            }
        }
        // (the army counts its size again and flags who is over it before anybody hears of the newcomer, and hands
        // his flag on: one over the size never counts for a trait)
        if loc == BOARD {
            self.reconcile(aw, sc);
        }
        let me = Value::Obj(u.clone());
        AE::broadcast(w, AE::ADDED_TO_ARMY, &[army.clone(), me.clone()]);
        if loc == BOARD {
            AE::broadcast(w, AE::BOARD_CHANGED, &[army.clone(), me.clone(), Value::Bool(crate::natives_more::overflows(&u)), Value::None]);
        }
        AE::broadcast(w, AE::LOCATION_CHANGED, &[army.clone(), me.clone(), int(0), int(loc)]);
        refresh_army(w, &aw.army);
        crate::units::set_army_location(w, &u, loc); // (after the listeners of the change)
        AE::broadcast(w, AE::CONTENT_GRANTED, &[army, me, source.clone(), source.clone()]);
        u
    }

    /// A loot collected by the player (an orb's TFTLootData or none, and the rewards added to it), in its army's
    /// world, in the collect order; (gold, things given).
    fn open_loot(&self, sc: ShopCtx, aw: &Rc<ArmyWorld>, orb: Option<&ObjRef>, rewards: &[ObjRef], depth: i64, loot: Option<&ObjRef>) -> (f64, i64) {
        if depth > LOOT_DEPTH {
            self.shared.stat("orbs nested too deep", 1.0);
            return (0.0, 0);
        }
        let w = &aw.world;
        // the loot's events in the army world (loot_events.rs)
        let loot: Option<ObjRef> = match (loot, orb) {
            (Some(l), _) => Some(l.clone()),
            // (one an orb held drops now)
            (None, Some(o)) => Some(self.in_ctx(aw, sc, || crate::natives_lootbox::new_loot(w, Value::Obj(aw.army.clone()), o, Value::new_list(Vec::new()), Value::None, false))),
            (None, None) => None,
        };
        if let Some(l) = &loot {
            self.in_ctx(aw, sc, || crate::loot_events::loot_collected(w, Some(&aw.army), l, Vec::new(), true));
        }
        let (before, waited) = (crate::loot_events::actors_now(&aw.army), aw.loot_waiting.borrow().len());
        let mut picks: Vec<ObjRef> = Vec::new();
        if let Some(orb) = orb {
            self.shared.stat(&format!("orb {}", orb.name), 1.0);
            if let Some(table) = crate::tables::loaded(w, &orb.get_n(n!("DropDataTable"))) {
                let strategy = orb.get_n(n!("TablePickStrategy")).i();
                let count = match orb.get_n(n!("PickCount")) {
                    Value::None => 1,
                    v => v.i(),
                };
                let filters = orb.get_n(n!("TableFilters")).items();
                // the pick's context is the player's army: the unlock filter lets the champions this player has
                // unlocked through, and only his
                let army = Value::Obj(crate::tables::army_context(w, &Value::Obj(aw.army.clone())));
                let picked = self.in_ctx(aw, sc, || crate::tables::pick_from_table(w, &table, strategy, count, filters, vec![army], Vec::new(), None));
                picks.extend(picked.iter().filter_map(|d| d.as_obj().cloned()));
            }
            picks.extend(orb.get_n(n!("SpecificDrops")).items().iter().filter_map(|r| crate::tables::loaded(w, r)));
        }
        let (mut gold, mut given) = (0.0, 0);
        let mut later: Vec<ObjRef> = Vec::new();
        for (k, d) in rewards.iter().chain(picks.iter()).enumerate() {
            // a pick: through the pre-grant event
            let d = if k >= rewards.len() { self.in_ctx(aw, sc, || crate::loot_events::loot_granted(w, Some(&aw.army), d)) } else { d.clone() };
            if self.shared.image.is_a(d.cls, n!("TFTLootData")) {
                later.push(d.clone());
                continue;
            }
            let (g, n) = self.give_data(sc, aw, &d, &loot_reward(), &Value::None, depth);
            gold += g;
            given += n;
        }
        if let Some(l) = &loot {
            // told only when nothing stayed in the orb
            let kept: Vec<ObjRef> = aw.loot_waiting.borrow().iter().skip(waited).cloned().collect();
            if kept.is_empty() {
                let actors = crate::loot_events::new_actors(&aw.army, &before);
                self.in_ctx(aw, sc, || crate::loot_events::collected(w, Some(&aw.army), l, actors));
            } else {
                crate::loot_events::stays(w, &aw.army, l, kept);
            }
        }
        for d in &later {
            let (g, _n) = self.open_loot(sc, aw, Some(d), &[], depth + 1, None);
            gold += g;
            given += 1;
        }
        // (an orb that gives nothing gives nothing: no gold in its place)
        (gold, given)
    }

    /// The army has the augment: its army-world part runs there, the world runs as after a bought charm and what it
    /// hands out is taken.
    fn picked(&self, sc: ShopCtx, rnd: &Round, data: &ObjRef) {
        if self.picked_add(sc, rnd, data, true) {
            self.picked_run(sc, rnd);
        }
    }

    /// picked's first half: the augment's actor joins the army's world; fresh: the army is first made as the match
    /// has it (not for an augment granted inside another's grant).
    fn picked_add(&self, sc: ShopCtx, rnd: &Round, data: &ObjRef, fresh: bool) -> bool {
        let aw = if fresh { self.army(sc, rnd) } else { self.army_world(sc) };
        let board = aw.board.borrow().clone();
        let got = match board {
            Some(b) => self.in_ctx(&aw, sc, || crate::augments::add_augment_part(&aw.world, &b, 0, &Value::Obj(data.clone()), None)),
            None => None,
        };
        if got.is_none() {
            self.shared.stat("no such augment in the image", 1.0);
            return false;
        }
        self.shared.stat("augments picked", 1.0);
        true
    }

    /// picked's second half: what the scripts handed out is taken. What they hand out later comes as the planning clock runs
    /// on (EngineCharms::planning_to).
    fn picked_run(&self, sc: ShopCtx, _rnd: &Round) {
        self.take(sc);
    }

    /// The army gets a charm: its actor joins the army's world and its scripts start.
    fn give(&self, sc: ShopCtx, name: Name, shop_actor: Option<UnitId>) {
        let aw = self.army_world(sc);
        let board = aw.board.borrow().clone();
        let actor = shop_actor.and_then(|id| self.engine_actors.borrow().get(&id).cloned());
        let got = match board {
            Some(b) => self.in_ctx(&aw, sc, || crate::charms::add_charm(&aw.world, &b, 0, &Value::Str(name), actor)),
            None => None,
        };
        if got.is_none() {
            self.shared.stat("no such charm in the image", 1.0);
            return;
        }
        self.shared.stat("charms bought", 1.0);
        self.take(sc);
    }

    /// The army has the charm (bought in a planning phase): its scripts run and what they hand out at once is taken
    /// (give); time in the match's one world passes for every player at once, never here.
    fn bought(&self, sc: ShopCtx, name: Name, shop_actor: Option<UnitId>) {
        let rnd = self.mirror.borrow().round.clone();
        if let Some(r) = &rnd {
            self.army(sc, r);
        }
        self.give(sc, name, shop_actor);
    }

    /// The charms' round entry for the army's world, then the world is in the new round.
    pub(crate) fn round_entered(&self, sc: ShopCtx, rnd: &Round) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        self.numbers(sc);
        let board = aw.board.borrow().clone();
        if let Some(b) = board {
            self.in_ctx(&aw, sc, || crate::charms::round_entered(&aw.world, &b));
        }
        aw.world.stage.set(rnd.stage as i64);
        aw.world.round.set(rnd.number as i64);
        aw.world.part::<crate::natives_gas::Pvp>("pvp").0.set(Some(rnd.matchmade));
        // ETFTRoundType's name: the rounds a WaitForNumRoundsPassed counts (natives_gaps.rs)
        *aw.world.part::<crate::natives_gaps::RoundKind>("round kind").0.borrow_mut() = Some(Name::new(&rnd.kind));
        tell_round(&aw.world, rnd); // (and the round's type, data, index)
        self.shared.round_set.set(true);
        self.shared.planning_run.set(0.0);
        self.take(sc);
    }

    /// A shop event into the shared match world: only when something for this army listens.
    fn send(&self, sc: ShopCtx, name: &str, args: impl FnOnce(&World) -> Vec<Value>) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        let nm = Name::new(name);
        if listeners_for(&aw.world, Some(&aw.army)).iter().any(|(k, _)| *k == nm) {
            let a = args(&aw.world);
            self.numbers(sc);
            // the hook's live context, for any bridge reached while the event runs (Bridge::with)
            ACTIVE.with(|x| x.borrow_mut().push(sc));
            self.in_ctx(&aw, sc, || shop_event_for(&aw.world, Some(&aw.army), nm, &a));
            ACTIVE.with(|x| x.borrow_mut().pop());
            self.take(sc);
        }
    }

    fn listens(&self, name: &str) -> bool {
        let Some(aw) = self.aw.borrow().clone() else { return false };
        let nm = Name::new(name);
        let found = listeners_for(&aw.world, Some(&aw.army)).iter().any(|(k, _)| *k == nm);
        found
    }

    /// A round was entered: the charms the army still has (charms.rs round_entered has taken away those with no ability left).
    pub fn round_changed(&self) {
        if let Some(aw) = self.aw.borrow().as_ref() {
            let data = |c: ObjRef| actor_ext(&c).and_then(|e| e.actor().and_then(|a| a.data.borrow().as_ref().map(|d| d.name)));
            *self.man.bought.borrow_mut() = crate::charms::charms_of(&aw.army).into_iter().filter_map(data).collect();
        }
    }

    /// The shop's purchase of a slot that holds a charm: the same events in the same order as a unit's. The shop does
    /// nothing else for a charm: an instrument's slot is filled again by the script that hears of the purchase
    /// (GA_BaronNashor19_ArmyAbility_C, OnPostShopUnitGranted), and one on offer stays there when the planning ends.
    fn buy(&self, sc: ShopCtx, index: usize) -> i32 {
        // SAFETY: see Bridge::with.
        let (actor, data) = unsafe {
            let shop = &*sc.shop;
            let id = shop.slots[index].actor.unwrap();
            (id, shop.army.units[id].data)
        };
        let name = Name::new(data.as_str());
        let (price, _keep) = self.shared.info(&self.army_world(sc).world, name);
        unsafe {
            let shop = &mut *sc.shop;
            if shop.gold - price < 0.0 {
                return CANNOT_AFFORD;
            }
            shop.add_gold(-price);
            shop.slots[index].actor = None;
            shop.slots[index].level = 1;
        }
        self.bridge_slot_changed(sc, index);
        self.bridge_pre_granted(sc, index, actor);
        self.man.bought.borrow_mut().push(name);
        self.bought(sc, name, Some(actor));
        self.bridge_post_granted(sc, index, actor);
        self.bridge_purchased(sc, index, actor);
        BOUGHT
    }

    // -- the bridge's listeners
    fn gold_currency() -> Value {
        st(&[("AttributeName", s("Gold"))])
    }

    fn currency_or_gold(&self) -> Value {
        let aw = self.aw.borrow().clone();
        match aw.map(|a| a.bridge.currency.borrow().clone()) {
            Some(c) if c.truthy() => c,
            _ => PlayerCharms::gold_currency(),
        }
    }

    fn thing(sc: ShopCtx, actor: UnitId) -> Option<(UnitId, tft_match::Name, bool)> {
        // SAFETY: see Bridge::with; read only.
        let shop: &Shop = unsafe { &*sc.shop };
        shop.army.units.get(actor).map(|u| (actor, u.data, u.is_charm))
    }

    fn bridge_pre_granted(&self, sc: ShopCtx, index: usize, actor: UnitId) {
        let d = self.data_of(PlayerCharms::thing(sc, actor));
        self.send(sc, "OnPreShopUnitGranted", move |_| vec![int(index as i64), d]);
    }

    fn bridge_post_granted(&self, sc: ShopCtx, index: usize, actor: UnitId) {
        if self.listens("OnPostShopUnitGranted") {
            self.units_changed(sc);
            let th = PlayerCharms::thing(sc, actor);
            let d = self.data_of(th);
            self.send(sc, "OnPostShopUnitGranted", |w| vec![int(index as i64), d, self.actor_of(w, Some(sc), th)]);
        }
    }

    fn bridge_purchased(&self, sc: ShopCtx, index: usize, actor: UnitId) {
        if self.listens("OnShopUnitPurchased") {
            self.units_changed(sc);
            let th = PlayerCharms::thing(sc, actor);
            let aw = self.aw.borrow().clone().unwrap();
            let d = self.data_of(th);
            self.send(sc, "OnShopUnitPurchased", |w| {
                let player = crate::natives_more::player_of(w, &aw.army).map(Value::Obj).unwrap_or(Value::None);
                vec![int(index as i64), d, player]
            });
        }
    }

    /// OnShopSlotChanged(SlotIndex, ActorData).
    pub(crate) fn bridge_slot_changed(&self, sc: ShopCtx, index: usize) {
        self.shop_slot_set(sc, index);
        if self.listens("OnShopSlotChanged") {
            // SAFETY: see Bridge::with; read only.
            let th = unsafe {
                let shop: &Shop = &*sc.shop;
                shop.slots.get(index).and_then(|sl| sl.actor).and_then(|id| shop.army.units.get(id).map(|u| (id, u.data, u.is_charm)))
            };
            let d = self.data_of(th);
            self.send(sc, "OnShopSlotChanged", move |_| vec![int(index as i64), d]);
        }
    }
}

fn ctx_of(shop: &mut Shop, env: &mut HookEnv) -> ShopCtx {
    crate::raw_pointer_site("charms_match ctx_of");
    let r: *mut (dyn Rand + '_) = &mut *env.rand;
    // SAFETY: only the pointer's lifetime is widened; it is used while the listener's arguments live (see the top).
    let rand = unsafe { std::mem::transmute::<*mut (dyn Rand + '_), *mut (dyn Rand + 'static)>(r) };
    ShopCtx { shop: shop as *mut Shop, data: env.data as *const ShopData, pool: env.pool as *mut Pool, rand }
}

/// A pool row's weight after its unlock modifiers for the player of the shop: a script's pick (Bridge) and an orb's (match_loot.rs).
pub(crate) fn unlock_weight_of(s: &Shop, d: &ShopData, p: &Pool, data: &ObjRef, mods: &[tft_match::shop::WeightModifier], weight: f64) -> f64 {
    let name = tft_match::Name::new(data.name.as_str());
    let (Some(u), Some(row)) = (d.unlock_weights.as_ref(), d.row_of(name)) else { return weight };
    let a = &s.army;
    let skips = s.skipped.get(&name).copied().unwrap_or(0);
    let players = a.unlock_players.get(&name).copied().unwrap_or(0);
    let delta = p.delta.get(&name).copied().unwrap_or(0);
    tft_match::shop::unlock_modified(mods, u, row.tier, row.start, a.unlockable.contains(&name), a.owned(name), skips, players, delta, weight)
}

impl ShopHooks for PlayerHooks {
    fn pre_rerolled(&mut self, shop: &mut Shop, env: &mut HookEnv, player_initiated: bool, price: f64) {
        let sc = ctx_of(shop, env);
        let cur = self.0.currency_or_gold();
        self.0.send(sc, "OnShopPreRerolled", move |_| vec![b(player_initiated), fl(f32r(price)), cur]);
        // (the filters are asked as each slot is filled: what the last shop changed counts in this one, however soon
        // it comes)
        self.0.rows_for_a_roll(shop);
    }
    fn rerolled(&mut self, shop: &mut Shop, env: &mut HookEnv, player_initiated: bool, price: f64) {
        let sc = ctx_of(shop, env);
        let cur = self.0.currency_or_gold();
        self.0.send(sc, "OnShopRerolled", move |_| vec![b(player_initiated), fl(f32r(price)), cur]);
    }
    fn pre_granted(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize, actor: UnitId) {
        let sc = ctx_of(shop, env);
        self.0.numbers(sc); // (paid, and the slot empty: what the scripts see when the unit comes)
        self.0.buying(true);
        self.0.bridge_pre_granted(sc, index, actor);
    }
    /// The purchase has been told: the frame's star-ups.
    fn settle_star_ups(&mut self, shop: &mut Shop, env: &mut HookEnv) {
        let sc = ctx_of(shop, env);
        self.0.buying(false);
        self.0.settle_star_ups(sc);
        self.0.take(sc);
    }
    fn post_granted(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize, actor: UnitId) {
        let sc = ctx_of(shop, env);
        self.0.bridge_post_granted(sc, index, actor);
    }
    fn purchased(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize, actor: UnitId) {
        let sc = ctx_of(shop, env);
        self.0.bridge_purchased(sc, index, actor);
    }
    /// OnXPPurchased (the experience in and its level-ups told: send sets the army's numbers first).
    fn xp_purchased(&mut self, shop: &mut Shop, env: &mut HookEnv, exp: f64, cost: f64) {
        let sc = ctx_of(shop, env);
        self.0.send(sc, "OnXPPurchased", move |_| vec![fl(f32r(exp)), st(&[("Currency", PlayerCharms::gold_currency()), ("Amount", fl(f32r(cost)))])]);
    }
    fn slot_changed(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize) {
        let sc = ctx_of(shop, env);
        self.0.bridge_slot_changed(sc, index);
    }
    fn sold(&mut self, shop: &mut Shop, env: &mut HookEnv, actor: UnitId, price: f64, currency: Currency) {
        let sc = ctx_of(shop, env);
        if self.0.listens("OnActorSold") {
            self.0.units_changed(sc);
            let th = PlayerCharms::thing(sc, actor);
            let pc = self.0.clone();
            let cur = match currency {
                Currency::Gold => PlayerCharms::gold_currency(),
                Currency::Exp => st(&[("AttributeName", s("Exp"))]),
            };
            self.0.send(sc, "OnActorSold", |w| vec![pc.actor_of(w, Some(sc), th), fl(f32r(price)), cur]);
        }
    }
    /// GetActorSellCost (natives_more.rs): the unit data's TFTShopDataComponent CostAmount at the unit's star, times
    /// ShopSellCostMultiplier, rounded up, in its CostCurrency; only a currency other than gold is answered (the gold
    /// price is the shop table's, Shop::sell_price).
    fn sale_value(&mut self, shop: &mut Shop, env: &mut HookEnv, actor: UnitId) -> Option<(f64, Currency)> {
        let sc = ctx_of(shop, env);
        let th = PlayerCharms::thing(sc, actor)?;
        if th.2 {
            return None;
        }
        let data = self.0.data_of(Some(th));
        let comp = data.as_obj()?.get_n(n!("ShopComponent"));
        if comp.is_none() {
            return None;
        }
        if asc::attr_name(&comp.get(n!("CostCurrency"))) != Some(n!("Exp")) {
            return None;
        }
        let aw = self.0.aw.borrow().clone()?;
        let star = shop.army.units.get(actor).map_or(1, |u| u.level.max(1));
        let v = f32r(f32r(asc::scalable(&aw.world, &comp.get(n!("CostAmount")), star as f64)) * f32r(shop.sell_multiplier));
        let whole = v.trunc();
        Some((if f32r(whole) < v { whole + 1.0 } else { whole }, Currency::Exp))
    }
    fn charms_buy(&mut self, shop: &mut Shop, env: &mut HookEnv, index: usize) -> i32 {
        let sc = ctx_of(shop, env);
        self.0.buy(sc, index)
    }
    /// The shop's grant or sale may have changed the board (a merge, a board unit sold): the traits follow
    /// (PlayerCharms::follow).
    fn board_changed(&mut self, shop: &mut Shop, env: &mut HookEnv) {
        if self.0.board_followed(shop) {
            return;
        }
        let sc = ctx_of(shop, env);
        self.0.follow(sc);
    }
}

/// ILLBEATS' trait numbers its mixer shows: the channels, then the points left.
const MIXER: [&str; 5] = ["Stack", "Stack2", "Stack3", "Stack4", "Stack5"];

/// The shops EngineCharms::others_in_reach put in reach, and what was there before.
pub(crate) struct InReach(Vec<(Rc<ArmyWorld>, Option<ShopCtx>)>);

impl Drop for InReach {
    fn drop(&mut self) {
        for (aw, old) in self.0.drain(..) {
            aw.bridge.ctx.set(old);
        }
    }
}

/// Every player's charm side for a match, and the match hooks' work.
pub struct EngineCharms {
    pub shared: Rc<CharmShared>,
    pub players: Vec<PlayerHooks>,
}

impl EngineCharms {
    pub fn new(shared: Rc<CharmShared>, m: &mut Match) -> EngineCharms {
        let players: Vec<PlayerHooks> = (0..m.players.len()).map(|p| PlayerHooks(PlayerCharms::new(shared.clone(), p))).collect();
        *shared.players.borrow_mut() = players.iter().map(|h| Rc::downgrade(&h.0)).collect();
        for p in &mut m.players {
            p.shop.charms_bound = true;
        }
        crate::ceremony::begin(&shared.world);
        let weak_shared = Rc::downgrade(&shared);
        shared.world.post_phase.borrow_mut().push(Rc::new(move |w, _old, new| {
            if new != crate::world::PHASE_COMBAT {
                if let Some(sh) = weak_shared.upgrade() {
                    sh.restore_pending_planning_traits(w);
                }
            }
            // the champion subsystem hears the phase's change after the scripts' waits and the game mode's work:
            // every player army's star-ups, queued or not. The planning's come after the shop's handler of its entry
            // (Match::begin_round).
            if new != PLANNING {
                if let Some(sh) = weak_shared.upgrade() {
                    let players: Vec<Rc<PlayerCharms>> = sh.players.borrow().iter().filter_map(std::rc::Weak::upgrade).collect();
                    for pc in players {
                        let Some(sc) = pc.aw.borrow().as_ref().and_then(|aw| aw.bridge.ctx.get()) else { continue };
                        // SAFETY: see Bridge::with.
                        let army = unsafe { &mut (*sc.shop).army };
                        army.enter_phase(new as u32);
                        if army.star_up_due() {
                            pc.settle_star_ups(sc);
                        }
                    }
                }
            }
        }));
        EngineCharms { shared, players }
    }

    fn match_ctx(m: &mut Match, p: usize) -> ShopCtx {
        let data: &ShopData = &m.data;
        let data_ptr = data as *const ShopData;
        ShopCtx { shop: &mut m.players[p].shop as *mut Shop, data: data_ptr, pool: &mut m.pool as *mut Pool, rand: &mut *m.rand as *mut dyn Rand }
    }

    /// Run `f` on the shared match world with EVERY player's Bridge holding its live ShopCtx (disjoint shops in `m`,
    /// restored on exit). Used for match-wide world transitions (phase changes, shared planning clock ticks) where
    /// scripts belonging to any player may wake up and touch their own shop.
    pub(crate) fn in_all_ctx<R>(&self, m: &mut Match, f: impl FnOnce() -> R) -> R {
        let data_ptr: *const ShopData = &*m.data;
        let pool_ptr: *mut Pool = &mut m.pool;
        let rand_ptr: *mut dyn Rand = &mut *m.rand;
        let n = m.players.len().min(self.players.len());
        let mut saved: Vec<(Rc<ArmyWorld>, Option<ShopCtx>)> = Vec::with_capacity(n);
        // one pass of iter_mut: each shop's pointer comes from the same borrow of the players. Indexing m.players[p]
        // again for every p would reborrow the whole list mutably, which under Stacked Borrows invalidates the
        // pointers taken to the earlier players' shops before they are used.
        for (p, pl) in m.players.iter_mut().enumerate().take(n) {
            if let Some(aw) = self.players[p].0.aw.borrow().clone() {
                let shop_ptr: *mut Shop = &mut pl.shop;
                let sc = ShopCtx { shop: shop_ptr, data: data_ptr, pool: pool_ptr, rand: rand_ptr };
                let old = aw.bridge.ctx.replace(Some(sc));
                saved.push((aw, old));
            }
        }
        let r = f();
        for (aw, old) in saved {
            aw.bridge.ctx.set(old);
        }
        r
    }

    /// Time has passed for everybody: what the star-ups used up at least the delay ago is back in the pool, whoever's
    /// it was, before anybody's next roll.
    pub(crate) fn copies_return(&self, m: &mut Match) {
        let (now, pool) = (self.shared.clock(), &mut m.pool);
        m.players.iter_mut().for_each(|pl| pl.shop.army.advance(now, pool));
    }

    /// Player `p` acts, or what his scripts gave is taken, while the armies stand on the fights' boards: every effect
    /// of the board looks for its targets again, scripts of the other army's among them, which ask THEIR player's
    /// shop (Akali's TR_Add_AllAlliesOfSkinIncludingBenchAndShop_C: the actors of its source player's shop; every
    /// shop is there at any time). So every other player's shop is in reach while the guard stands. (His own is put
    /// there by each call for its time, as ever: in_ctx, the shop's hooks.)
    pub(crate) fn others_in_reach(&self, m: &mut Match, p: usize) -> InReach {
        let data: *const ShopData = &*m.data;
        let pool: *mut Pool = &mut m.pool;
        let rand: *mut dyn Rand = &mut *m.rand;
        let mut saved = Vec::new();
        for (q, pl) in m.players.iter_mut().enumerate().filter(|x| x.0 != p) {
            if let Some(aw) = self.players[q].0.aw.borrow().clone() {
                let old = aw.bridge.ctx.replace(Some(ShopCtx { shop: &mut pl.shop, data, pool, rand }));
                saved.push((aw, old));
            }
        }
        InReach(saved)
    }

    /// Match-wide phase transition on the ONE shared match world: finishes remaining planning time once when leaving
    /// PLANNING, sets the opponents' army references on entering Combat (phase 9, told by EngineFight::fight_round
    /// once the round's fight boards stand), transitions `w.set_phase` once for all players, and takes grants for
    /// every alive player.
    pub fn phase_all(&self, m: &mut Match, phase: u32, r: &Round) {
        if self.shared.to_collect.take() {
            self.collect(m);
        }
        let alive = m.alive();
        let any_aw = alive.iter().any(|&p| self.players[p].0.aw.borrow().is_some());
        if !any_aw {
            return;
        }
        for &p in &alive {
            self.sync(m, p);
        }
        self.set_combat_enemies(m, phase);
        let w = self.shared.world.clone();
        // (a round whose departure was not told: its boards go before anything of the next one)
        if phase < crate::world::PHASE_COMBAT as u32 {
            if !self.shared.top_players.borrow().is_empty() {
                self.in_all_ctx(m, || self.shared.top_players_shops(false)); // (the clock went past the ceremony)
            }
            self.leave_fights(m);
        }
        if phase <= 4 || phase >= 12 {
            self.end_monsters(m);
        }
        if w.phase.get() == phase as i64 {
            // Defensive fallback for quiet/manual phase syncs (e.g. set_phase_quiet) that bypassed World::post_phase.
            if phase as i64 != crate::world::PHASE_COMBAT && !self.shared.pending_trait_restore.borrow().is_empty() {
                self.in_all_ctx(m, || self.shared.restore_pending_planning_traits(&w));
            }
            return;
        }
        if w.phase.get() == PLANNING {
            // the phase's whole rest is run
            self.wait_all(m, 1e9, Some(r));
        }
        self.phase_passes(m);
        if phase >= 12 {
            // whatever of the damage no hit has paid yet
            crate::engine_match::EngineFight::hits_after_the_fights(self, m, None);
        }
        for &p in &alive {
            let _reach = self.others_in_reach(m, p);
            let sc = EngineCharms::match_ctx(m, p);
            self.players[p].0.numbers(sc);
            m.players[p].shop.army.enter_phase(phase); // (the star-up candidates of the phase the scripts hear of)
        }
        // the first time the living come down to TopPlayerCount in a match of more, phase 12 is CeremonyDuration
        // longer
        let config = w.image.class_defaults(n!("BP_Config_TopCeremony19_C"));
        let value = |k: Name| config.get(&k).map_or(0.0, Value::f);
        let (count, ceremony) = (value(n!("TopPlayerCount")) as usize, value(n!("CeremonyDuration")));
        let lives = |p: usize| alive.contains(&p) && m.players[p].health.trunc() >= 1.0;
        let enabled = config.get(&n!("bEnabled")).is_some_and(Value::truthy);
        let top_four = enabled && phase == 12 && m.players.len() > count && !self.shared.top_four_shown.get() && alive.iter().filter(|&&p| lives(p)).count() <= count;
        if top_four {
            // the best TopPlayerCount by standing are shown, one who has just fallen too when fewer live (the round's
            // standings are worked out after the phase is told: the living come first in them)
            let mut best: Vec<usize> = (0..m.players.len()).collect();
            best.sort_by_key(|&p| (!lives(p), !alive.contains(&p), m.players[p].standing));
            best.truncate(count);
            *self.shared.top_players.borrow_mut() = best;
        }
        let rules = m.rules.clone();
        self.in_all_ctx(m, || {
            // A fighting army stands on its fight's board since phase 8 with its trait effects on. A player without
            // one (a bye) keeps his units at home: the phase's trait abilities (e.g. GA_IonicSpark19_WaveOfFans_C)
            // must not run there, so his trait effects stand off until the phase ends.
            if phase as i64 == crate::world::PHASE_COMBAT {
                for &p in &alive {
                    let Some(aw) = self.players[p].0.aw.borrow().clone().filter(|aw| !aw.deployed()) else { continue };
                    let mut pending = self.shared.pending_trait_restore.borrow_mut();
                    if !pending.contains(&p) {
                        pending.push(p);
                    }
                    drop(pending);
                    crate::traits::lift_traits(&w, &aw.traits);
                }
            }
            // the last fight's end asks the round machine to go on, and after such a step its tick looks again only
            // while that is still asked (the phase's entry takes it back): the phase that comes, of 0 s in a round
            // against monsters, lasts until the next tick (one frame of phase 10)
            let asked = w.phase.get() == crate::world::PHASE_COMBAT && w.phase_end.get() > w.now.get();
            w.set_phase(phase as i64);
            if asked {
                w.phase_end.set(w.phase_end.get().max(w.now.get() + crate::world::FRAME));
            }
            // the game mode's entry work of the planning arrival, before the armies are deployed at home: in a round
            // against monsters each living player's are made and stand on his arena's away side
            if phase == 4 && r.kind == "Combat" && !r.matchmade {
                self.make_monsters(&rules, &alive, r);
            }
            // the armies leave the fights' boards on the game mode's entry work of phase 12, after everybody has
            // heard the phase; in the round of the top-four ceremony at its end
            if phase == 12 {
                if top_four {
                    self.shared.top_four_shown.set(true);
                    w.phase_end.set(w.phase_end.get() + ceremony);
                    self.shared.top_players_shops(true);
                    let shared = Rc::downgrade(&self.shared);
                    w.set_timer(ceremony, Box::new(move |w: &World| {
                        if let Some(s) = shared.upgrade() {
                            s.top_players_shops(false);
                            s.leave_fights(w);
                        }
                    }), 0.0);
                } else {
                    self.shared.leave_fights(&w);
                }
            }
            // (the scripts' waits hear a phase in its first frame, phase_runs_to: one of 0 s, a combat round's phase
            // 4, has none. The fights' phase too: in its first frame the combats have begun, engine_match.rs
            // fight_frame)
            // the unlock subsystems' CombatDeparture binding (unlocks.rs)
            if phase == 12 {
                crate::unlocks::combat_departure(&w);
            }
        });
        for &p in &alive {
            let _reach = self.others_in_reach(m, p);
            let sc = EngineCharms::match_ctx(m, p);
            self.players[p].0.take(sc);
            self.sync(m, p);
        }
        // (not when armies stand on fights' boards: the fight begins in this very frame, engine_match.rs
        // start_fights; a frame run here before it would keep whatever asks for an elapsed time below 0.01 s from
        // ever coming)
        let fights = self.players.iter().any(|h| h.0.aw.borrow().as_ref().is_some_and(|aw| aw.deployed()));
        if phase == 9 && !fights && crate::natives_results::due(&w) {
            self.run_all(m, crate::natives_results::FRAME);
        }
    }

    /// The round's monsters against each living player, his opponent from now on.
    fn make_monsters(&self, rules: &tft_match::frame::Rules, alive: &[usize], r: &Round) {
        let w = &self.shared.world;
        let mut made = 0;
        for &p in alive {
            let Some(x) = crate::engine_match::MonsterArmy::make(w, rules, r, p, &mut made) else { continue };
            if let Some(aw) = self.players[p].0.aw.borrow().as_ref() {
                crate::natives_results::set_enemy_for(w, &aw.army, Some(x.army.clone()));
            }
            self.shared.monsters.borrow_mut().push(x);
        }
    }

    /// Those no fight has taken go (a round without its fights).
    fn end_monsters(&self, m: &mut Match) {
        let left = std::mem::take(&mut *self.shared.monsters.borrow_mut());
        if !left.is_empty() {
            self.in_all_ctx(m, || left.into_iter().for_each(|x| x.unfought(&self.shared.world)));
        }
    }

    /// The round's fight boards let go now, when they still stand (CharmShared::leave_fights), and the armies' changes made
    /// meanwhile followed.
    pub fn leave_fights(&self, m: &mut Match) {
        if self.shared.fights_left.borrow().is_none() {
            return;
        }
        let w = self.shared.world.clone();
        self.in_all_ctx(m, || self.shared.leave_fights(&w));
        for p in m.alive() {
            self.take_player(m, p);
        }
    }

    /// The rest of a phase in which nobody acts passes in the match's world: 1 to 3 of a carousel's round and of 1-1
    /// (the draft's arrival, the draft, its departure), 4 before the planning, 7 and 8 between it and the fight (the
    /// planning's departure, the combat's arrival), 10 to 12 after it (the ceremony, the clean-up, the departure).
    /// The scripts' waits do act in them (GA_TimeSkip_C counts a carousel at the end of phase 3;
    /// GA_Illbeats19_Trait_C deals its left-over points at the end of phase 7; GA_GoodFOURtune_C locks its shop 0.01
    /// s before phase 12 ends; Pyramid Scheme's augment comes a second after the fight). Called before the next phase
    /// is told. Not under record_play, whose clock is given.
    pub fn phase_passes(&self, m: &mut Match) {
        let w = self.shared.world.clone();
        self.phase_runs_to(m, f64::INFINITY);
        // the unlock subsystems hear phase 12's exit as they hear its entry: a quest completed while the phase ran
        // unlocks its champion now, not a round later
        if w.phase.get() == 12 {
            let alive = m.alive();
            self.in_all_ctx(m, || crate::unlocks::combat_departure(&w));
            for p in alive {
                self.take_player(m, p);
            }
        }
        // (an army out in the round of the top-four ceremony is off its fight's board by now: its home board and traits
        // follow; the others' took what changed in run_all)
        if w.phase.get() == 12 {
            for p in (0..m.players.len()).filter(|&p| m.players[p].eliminated).collect::<Vec<_>>() {
                self.follow(m, p);
            }
        }
    }

    /// The phase under way (one nobody plays: not the planning, not the fights) runs on to the world's time `until`,
    /// or to its own end when that comes first. It is over in the first frame in which max(0, end - now) is 0 (asked
    /// after the frame's tasks), so the scripts' waits on its very end are met in that frame (natives_gas.rs
    /// WaitTimeInPhase), and a phase of 0 s has no frame at all. Its end can move on while it runs
    /// (EnsureRemainingTime).
    pub fn phase_runs_to(&self, m: &mut Match, until: f64) {
        use crate::world::FRAME;
        let w = self.shared.world.clone();
        while matches!(w.phase.get(), 1..=4 | 7 | 8 | 10..=12) && !self.shared.record_play.get() {
            let left = w.phase_end.get() - w.now.get();
            // the whole frames up to `until`; the one that reaches the phase's end is run too
            let there = ((until - w.now.get()) / FRAME + 1e-6).floor();
            if left <= 0.0 || there < 1.0 {
                break;
            }
            // (the damage's hits land in their own frames)
            crate::engine_match::EngineFight::hits_after_the_fights(self, m, Some(w.now.get() + FRAME));
            let free = crate::ceremony::frames_free(&w, FRAME).map_or(f64::INFINITY, |n| n.max(1) as f64);
            let frames = (left / FRAME).floor().max(1.0).min(there).min(free);
            self.run_all(m, frames / 30.0);
        }
    }

    /// Bench units that were moved to another spot of the bench (Army::move_on_bench): their actors take their slots,
    /// and each is told as moved from the Bench to the Bench. One bought in a fight has no actor until the army is
    /// home. An anvil that traded spots with one keeps its actor, which takes the new spot (army_items.rs
    /// take_anvils).
    pub fn bench_moved(&self, m: &mut Match, p: usize, moved: &[UnitId]) {
        self.follow(m, p);
        let Some(aw) = self.players[p].0.aw.borrow().clone() else { return };
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let slots: Vec<(ObjRef, i64)> = moved.iter().filter_map(|&u| Some((self.unit_actor(p, u)?, m.players[p].shop.army.units[u].bench_slot? as i64))).collect();
        let pc = &self.players[p].0;
        pc.in_ctx(&aw, sc, || {
            for (x, k) in &slots {
                sit(&aw.world, aw.bench_seat(), x, *k as i32);
                set_slot(&aw.army, x, *k);
            }
            for (x, _) in &slots {
                let args = [Value::Obj(aw.army.clone()), Value::Obj(x.clone()), int(BENCH), int(BENCH)];
                crate::army_events::broadcast(&aw.world, crate::army_events::LOCATION_CHANGED, &args);
                refresh_army(&aw.world, &aw.army);
                crate::units::set_army_location(&aw.world, x, BENCH);
            }
        });
        pc.take(sc);
        self.sync(m, p);
    }

    /// The handle of the armory that stands open before the player (none: 0).
    pub fn open_armory(&self, p: usize) -> i64 {
        let aw = self.players[p].0.aw.borrow();
        let handle = aw.as_ref().and_then(|aw| aw.armory.0.borrow().active.as_ref().map(|x| x.handle as i64));
        handle.unwrap_or(0)
    }

    /// Advance the ONE shared match world's clock by `seconds` (clamped to remaining planning time during PLANNING),
    /// with all players' shop contexts live, then take grants and sync for every alive player.
    pub fn wait_all(&self, m: &mut Match, seconds: f64, rnd: Option<&Round>) {
        let any_aw = m.alive().iter().any(|&p| self.players[p].0.aw.borrow().is_some());
        if !any_aw {
            return;
        }
        let w = self.shared.world.clone();
        let mut secs = seconds;
        if w.phase.get() == PLANNING {
            if let Some(r) = rnd {
                let left = 0f64.max(self.shared.rules.planning_seconds(r) - self.shared.planning_run.get());
                // (whole frames, as the world runs them: the planning's count and the world's clock reach its end together)
                secs = crate::py_round(secs.min(left) * 30.0) as f64 / 30.0;
                self.shared.planning_run.set(self.shared.planning_run.get() + secs);
            }
        }
        if secs <= 0.0 {
            return;
        }
        self.run_all(m, secs);
    }

    /// The match's one world runs `secs` seconds as they are (no planning clamp): every alive player's numbers are
    /// set, every player's shop is in reach while the world runs (in_all_ctx), and what the scripts handed out is
    /// taken for every alive player. The only way time passes in the match's world: a script of any player may wake
    /// in any tick, so a tick with one player's shop in reach would cut the others' scripts off from theirs.
    pub(crate) fn run_all(&self, m: &mut Match, secs: f64) {
        let alive = m.alive();
        let w = self.shared.world.clone();
        for &p in &alive {
            self.sync(m, p);
            let _reach = self.others_in_reach(m, p);
            let sc = EngineCharms::match_ctx(m, p);
            self.players[p].0.numbers(sc);
        }
        self.in_all_ctx(m, || PlayerCharms::run(&w, secs));
        for &p in &alive {
            let _reach = self.others_in_reach(m, p);
            let sc = EngineCharms::match_ctx(m, p);
            self.players[p].0.take(sc);
            self.sync(m, p);
        }
    }

    /// The planning has ONE clock, the match's world's: it runs on to `t` seconds into the planning (whole frames,
    /// never past the phase's length), with every script timer due by then fired and every player's shop in reach. It
    /// stops after the frame in which something reached a player (noticed), so that who waits may act on it. Where
    /// the clock stands then, and whether it stopped for that: in the last frame before `t` too, but not at the
    /// planning's end, where nobody acts any more.
    pub fn planning_to(&self, m: &mut Match, t: f64) -> (f64, bool) {
        let at = self.shared.planning_run.get();
        let Some(r) = m.round.map(|ri| m.rules.rounds[ri].clone()) else { return (at, false) };
        let w = self.shared.world.clone();
        let end = self.shared.rules.planning_seconds(&r);
        let frames = ((t.min(end) - at) * 30.0 + 1e-6).floor() as i64;
        if w.phase.get() != PLANNING || frames <= 0 {
            return (at, false);
        }
        let alive = m.alive();
        for &p in &alive {
            self.sync(m, p);
            let _reach = self.others_in_reach(m, p);
            let sc = EngineCharms::match_ctx(m, p);
            self.players[p].0.numbers(sc);
        }
        let before: Vec<(usize, u64)> = alive.iter().map(|&p| (p, self.noticed(m, p))).collect();
        let stopped = Cell::new(false);
        let ran = self.in_all_ctx(m, || {
            let changed = || {
                stopped.set(before.iter().any(|(p, was)| {
                    let pc = &self.players[*p].0;
                    let sc = pc.aw.borrow().as_ref().and_then(|aw| aw.bridge.ctx.get());
                    sc.is_some_and(|sc| pc.noticed(sc) != *was)
                }));
                stopped.get()
            };
            PlayerCharms::run_frames(&w, frames, &changed)
        });
        self.shared.planning_run.set(at + ran as f64 / 30.0);
        for &p in &alive {
            let _reach = self.others_in_reach(m, p);
            let sc = EngineCharms::match_ctx(m, p);
            self.players[p].0.take(sc);
            self.sync(m, p);
        }

        let now = self.shared.planning_run.get();
        (now, stopped.get() && now < end - 0.5 / 30.0)
    }

    /// The coins of an orb of a fight the player opens (match_loot.rs): what of them is his now (PlayerCharms::coins_of_an_orb).
    pub fn coins_of_an_orb(&self, p: usize, gold: f64) -> f64 {
        self.players[p].0.coins_of_an_orb(&self.shared.world, gold)
    }

    /// The script-given orbs lying on the player's board, in the order they fell: since when, and whether each turns
    /// what finds no place into gold (match_loot.rs converts).
    pub fn lying(&self, p: usize) -> Vec<(f64, bool)> {
        self.players[p].0.lying.borrow().iter().map(|x| (x.0, x.1.get(n!("data")).as_obj().is_some_and(crate::match_loot::converts))).collect()
    }

    /// The champions waiting in the player's opened script-given orbs for a place (PlayerCharms::take gives them once there is one).
    pub fn stuck(&self, p: usize) -> Vec<Name> {
        let Some(aw) = self.players[p].0.aw.borrow().clone() else { return Vec::new() };
        let waiting = aw.loot_waiting.borrow();
        waiting.iter().filter(|d| self.shared.image.is_a(d.cls, n!("TFTChampionData"))).map(|d| d.name).collect()
    }

    /// The i-th of them is opened: its grant is taken now.
    pub fn open_lying(&self, m: &mut Match, p: usize, i: usize) {
        let Some((_, g)) = self.players[p].0.lying.borrow_mut().remove(i) else { return };
        if let Value::Struct(s) = &g {
            s.borrow_mut().insert(n!("@opened"), Value::Bool(true));
        }
        self.shared.world.part::<Grants>("grants").0.borrow_mut().push(g);
        self.take_player(m, p);
    }

    /// What the player sees on his side as one number (PlayerCharms::noticed).
    pub fn noticed(&self, m: &mut Match, p: usize) -> u64 {
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.noticed(sc)
    }

    /// The player's star-ups now (the match's own moments: a phase's entry, MatchHooks::settle_star_ups).
    pub fn settle_star_ups(&self, m: &mut Match, p: usize) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.settle_star_ups(sc);
        self.players[p].0.take(sc);
        self.sync(m, p);
    }

    /// Take pending Grants and army-number changes for player `p` from the shared match world and sync into `m`.
    pub fn take_player(&self, m: &mut Match, p: usize) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.take(sc);
        self.sync(m, p);
    }

    /// Publish updated match numbers (such as Level after buy_exp) to the player's script army and take any
    /// synchronous grants they emit.
    pub(crate) fn numbers_and_take(&self, m: &mut Match, p: usize) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        pc.numbers(sc);
        pc.take(sc);
        self.sync(m, p);
    }

    pub fn sync(&self, m: &mut Match, p: usize) {
        self.players[p].0.sync(m, p);
    }

    /// What the match's world is done with is let go of, once a round (collect.rs).
    pub(crate) fn collect(&self, m: &Match) {
        for (pc, pl) in self.players.iter().zip(&m.players) {
            pc.0.shop_actors_gone(&pl.shop);
        }
        crate::collect::collect(&self.shared.world);
        self.shared.world.prune_made();
    }

    /// ILLBEATS' mixer: the points in its four channels (health, attack damage, ability power, gold chance: the trait
    /// actor's Stack to Stack4) and those left (Stack5); None while the trait has no level.
    pub fn mixer(&self, p: usize) -> Option<[f64; 5]> {
        let aw = self.players.get(p)?.0.aw.borrow().clone()?;
        let a = aw.traits.actors.borrow().get(&n!("DA_Illbeats19")).cloned()?;
        let s = asc_of(&a)?;
        (s.value(n!("Level")) > 0.0).then(|| MIXER.map(|x| s.base(Name::new(x))))
    }

    /// One turn of a channel of the mixer: the player's command with the channel's new number (traits.rs
    /// set_trait_attribute).
    pub fn turn_mixer(&self, m: &mut Match, p: usize, channel: usize, by: f64) {
        let (Some(mix), Some(r)) = (self.mixer(p), m.round.map(|ri| m.rules.rounds[ri].clone())) else { return };
        self.with_army(m, p, &r, |w, army| {
            crate::traits::set_trait_attribute(w, army, n!("DA_Illbeats19"), Name::new(MIXER[channel]), mix[channel] + by);
        });
    }

    /// A payload data (abilities or effects for the army) that a loot of the match gave: granted in the player's army
    /// world, and what its scripts hand out taken. False: not granted.
    pub fn give_payload(&self, m: &mut Match, p: usize, d: &ObjRef) -> bool {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        let Some(aw) = pc.aw.borrow().clone() else { return false };
        pc.numbers(sc);
        let (gold, given) = pc.give_data(sc, &aw, d, &Value::None, &Value::None, 0);
        m.players[p].shop.gold += gold;
        self.take_player(m, p);
        given > 0
    }

    /// The trait actor whose button the player may click (only DA_TrueDamage19 shows one), there from the match's
    /// start.
    pub fn trait_button(&self, p: usize) -> Option<ObjRef> {
        let aw = self.players.get(p)?.0.aw.borrow().clone()?;
        let a = aw.traits.actors.borrow().get(&n!("DA_TrueDamage19")).cloned();
        a.filter(|a| !gone_actor(a))
    }

    /// Does True Damage stand on its win side (its trait actor's tag: GA_TrueDamage19_SideManager_C)? None: no such trait.
    pub fn win_side(&self, p: usize) -> Option<bool> {
        Some(crate::shown::stands_on_win_side(&*asc_of(&self.trait_button(p)?)?))
    }

    /// The player clicks it: GA_TrueDamage19_SideManager_C switches the win side and the loss side, in planning, as
    /// often as it is asked. False: there is no such trait.
    pub fn click_trait_button(&self, m: &mut Match, p: usize) -> bool {
        let Some(actor) = self.trait_button(p) else { return false };
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        let Some(aw) = pc.aw.borrow().clone() else { return false };
        pc.numbers(sc);
        pc.in_ctx(&aw, sc, || crate::army_events::broadcast(&aw.world, crate::army_events::TRAIT_BUTTON, &[Value::Obj(actor)]));
        pc.take(sc);
        self.sync(m, p);
        true
    }

    /// The prop whose item conversion the player may cancel now: one of his army's actors with a source item in its
    /// converter, while an ability of his waits for the cancel.
    pub fn conversion_to_cancel(&self, p: usize) -> Option<ObjRef> {
        let aw = self.players.get(p)?.0.aw.borrow().clone()?;
        let player = crate::natives_more::player_of(&aw.world, &aw.army)?;
        if !crate::item_converter::waited_for(&aw.world, &player) {
            return None;
        }
        let mine: Vec<ObjRef> = aw.world.actors.borrow().iter().filter(|a| crate::natives_board::army_of(&aw.world, a).is_some_and(|x| Rc::ptr_eq(&x, &aw.army))).cloned().collect();
        crate::item_converter::cancellable(&aw.world, &player, &mine)
    }

    /// He cancels it (item_converter.rs), and what the script does then is taken. False: nothing to cancel.
    pub fn cancel_conversion(&self, m: &mut Match, p: usize) -> bool {
        if self.conversion_to_cancel(p).is_none() {
            return false;
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        let Some(aw) = pc.aw.borrow().clone() else { return false };
        let Some(player) = crate::natives_more::player_of(&aw.world, &aw.army) else { return false };
        pc.numbers(sc);
        let heard = pc.in_ctx(&aw, sc, || crate::item_converter::cancel_conversion(&aw.world, &player));
        pc.take(sc);
        self.sync(m, p);
        heard
    }

    /// The actor of a unit of the player's army in its world.
    pub fn unit_actor(&self, p: usize, unit: UnitId) -> Option<ObjRef> {
        let aw = self.players.get(p)?.0.aw.borrow().clone()?;
        let actor = aw.units.borrow().iter().find(|(u, _)| *u == unit).map(|(_, a)| a.clone());
        actor
    }

    /// A consumable or reusable item of the player's item bench used on a unit: the bench item's actor is equipped on
    /// the unit's (TryEquipItem): its effects and equip abilities run, then it ends or goes back to its place; what
    /// its scripts moved, made or granted the match takes as after every script. False: refused.
    pub fn use_item(&self, m: &mut Match, p: usize, unit: UnitId, bench_index: usize) -> bool {
        let Some(r) = m.round.map(|ri| m.rules.rounds[ri].clone()) else { return false };
        self.follow(m, p);
        self.take_player(m, p); // (the item bench's actors as the match's list)
        let used = self.with_army(m, p, &r, |w, army| {
            let item = army.props().get(&n!("@bench_items")).map(|v| v.items()).and_then(|l| l.get(bench_index)?.items().get(1)?.as_obj().cloned());
            match (item, self.unit_actor(p, unit)) {
                (Some(item), Some(u)) => crate::items::used_by_player(w, &item, &u),
                _ => false,
            }
        });
        if used {
            self.shared.stat("consumables used by the game's scripts", 1.0);
        }
        used
    }

    /// A unit has this many stars from now on, staged and not bought: up, as the survivor of a star-up without copies (it keeps its
    /// actor and all it gathered, the scripts hear of it); down, which the game does not know, the level alone.
    pub fn set_star(&self, m: &mut Match, p: usize, unit: UnitId, star: u32) {
        let army = &mut m.players[p].shop.army;
        let was = std::mem::replace(&mut army.units[unit].level, star);
        if star > was {
            army.star_ups_done.push((unit, Vec::new(), star));
        } else if let (Some(aw), Some(x)) = (self.players[p].0.aw.borrow().clone(), self.unit_actor(p, unit)) {
            if let Some(e) = aw.key.borrow_mut().as_mut().and_then(|k| k.iter_mut().find(|e| e.0 == unit)) {
                e.2 = star; // (units_changed makes no other of it)
            }
            x.ext_ref().unwrap().actor().unwrap().star.set(star as i64);
            asc_of(&x).unwrap().set_base(&aw.world, n!("Level"), star as f64);
        }
        self.follow(m, p);
    }

    /// The player's board changed (Match::place, Match::to_bench, the env's swap, the planning's end ...): its
    /// army's traits follow (PlayerCharms::follow).
    pub fn follow(&self, m: &mut Match, p: usize) {
        if self.players[p].0.board_followed(&m.players[p].shop) {
            // the board is as it was, but an item may have gone on or come off a unit (an equip): the world's units
            // take it now (take: the item bench and every unit's items, PlayerCharms::take_bench)
            if !self.players[p].0.items_followed(&m.players[p].shop.army) {
                // (an emblem's contribution counts its trait again at once: traits.rs update_dynamic_contribution)
                self.take_player(m, p);
            }
            return;
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.follow(sc);
        self.sync(m, p);
    }

    pub fn round_entered(&self, m: &mut Match, p: usize, r: &Round) {
        self.leave_fights(m); // (the exit of phase 12 completes the departure at the latest)
        // the round before is over: the coins that lie there are his, before this one's income (coins_got)
        let gold = self.players[p].0.coins_got(&self.shared.world, true);
        if gold != 0.0 {
            m.players[p].shop.gold += gold;
            self.players[p].0.ledger.borrow_mut().gold.push(gold);
            self.shared.stat("gold handed out", gold);
        }
        // The army (and its player subsystems, the unlocks among them) is there from the match's start; the engine's
        // army world is made at the first round entered, before the round's first shop roll (the unlocks hold
        // champions back from it).
        if self.players[p].0.aw.borrow().is_none() && crate::unlocks::enabled(&self.shared.world) {
            self.make_army(m, p, r);
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.round_entered(sc, r);
        self.players[p].0.round_changed();
        // the revival at the round's start (engine_match.rs revive_units)
        if let Some(aw) = self.players[p].0.aw.borrow().clone() {
            let units: Vec<ObjRef> = aw.units.borrow().iter().map(|(_, u)| u.clone()).collect();
            let in_combat_phase = aw.world.phase.get() == crate::world::PHASE_COMBAT;
            let any_dead = units
                .iter()
                .any(|u| asc_of(u).is_some_and(|s| s.tags.has_exact(n!("Damage.Status.Dead"))));
            crate::engine_match::revive_units(&aw.world, &units);
            // the end of the army's deploy tells its own event: the magnitudes that ask for an ally alive
            // (MMC_Bodyguard19_HasBodyguardAlive) are worked out again, the fallen standing once more
            asc::army_or_death_told(&aw.world, &aw.army);
            if in_combat_phase {
                if any_dead {
                    let mut pending = self.shared.pending_trait_restore.borrow_mut();
                    if !pending.contains(&p) {
                        pending.push(p);
                    }
                }
            } else {
                let was_pending = {
                    let mut pending = self.shared.pending_trait_restore.borrow_mut();
                    if let Some(pos) = pending.iter().position(|&q| q == p) {
                        pending.swap_remove(pos);
                        true
                    } else {
                        false
                    }
                };
                if any_dead || was_pending {
                    self.players[p].0.in_ctx(&aw, sc, || refresh_home_board_traits(&aw.world, &aw, true));
                }
            }
        }
        self.sync(m, p);
    }

    /// A phase told for one player: the match's world has one phase, so it is told for the match (phase_all; the
    /// later players' calls find the world in the phase already).
    pub fn phase(&self, m: &mut Match, _p: usize, phase: u32, r: &Round) {
        self.phase_all(m, phase, r);
    }

    pub fn planning_ended(&self, m: &mut Match, p: usize) {
        self.sync(m, p);
    }

    /// The player's army in its world as the match has it now (as a charm roll sees it), and `f` run there: the
    /// augment offers' rolls (augment_offers.rs).
    pub fn with_army<R>(&self, m: &mut Match, p: usize, r: &Round, f: impl FnOnce(&World, &ObjRef) -> R) -> R {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        let aw = pc.army(sc, r);
        let out = pc.in_ctx(&aw, sc, || f(&aw.world, &aw.army));
        pc.take(sc);
        self.sync(m, p);
        out
    }

    /// The player's army world made as the match has it now and what its traits' start handed out taken.
    pub fn make_army(&self, m: &mut Match, p: usize, r: &Round) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        pc.army(sc, r);
        pc.take(sc);
        self.sync(m, p);
    }

    /// The player has the augment (augment_offers.rs hold): its army-world part runs in the army's world and what it
    /// hands out is taken.
    pub fn picked(&self, m: &mut Match, p: usize, r: &Round, data: &ObjRef) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.picked(sc, r, data);
        self.sync(m, p);
    }

    /// A slot of player p's shop was given its content without a roll: the scripts that wait for it hear of it.
    pub fn slot_set(&self, m: &mut Match, p: usize, index: usize) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.bridge_slot_changed(sc, index);
        self.sync(m, p);
    }

    /// The player's army has the charm, bought in some round before.
    pub fn charm_held(&self, m: &mut Match, p: usize, name: Name) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.give(sc, name, None);
        self.players[p].0.man.bought.borrow_mut().push(name);
        self.sync(m, p);
    }

    /// picked's halves (augment_offers.rs grant: what the augment's scripts asked of the augment subsystem is served
    /// between them); fresh: see PlayerCharms::picked_add.
    pub fn picked_add(&self, m: &mut Match, p: usize, r: &Round, data: &ObjRef, fresh: bool) -> bool {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let got = self.players[p].0.picked_add(sc, r, data, fresh);
        self.sync(m, p);
        got
    }

    pub fn picked_run(&self, m: &mut Match, p: usize, r: &Round) {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.picked_run(sc, r);
        self.sync(m, p);
    }

    /// Match.wait: a player lets time pass in its planning phase. The match's world has one clock, so the time
    /// passes for the match (wait_all).
    pub fn wait(&self, m: &mut Match, p: usize, seconds: f64) {
        let Some(ri) = m.round else { return };
        let r = m.rules.rounds[ri].clone();
        self.wait_all(m, seconds, Some(&r));
        // (no time passed, the phase has none left: what the player's scripts handed out is taken all the same)
        self.take_player(m, p);
    }
}

// the fights' results told to the army's world
#[path = "charms_results.rs"]
mod results;

/// What a player's army world's scripts changed on the player, in order (PlayerCharms.ledger): every change of its
/// gold take() made (after the floor at 0), the experience it gave, every health change a sync applied, and how many
/// times the scripts set its streaks and put a thing into its shop's slots (Bridge::set_data).
#[derive(Clone, Debug, Default)]
pub struct Ledger {
    pub gold: Vec<f64>,
    pub exp: f64,
    pub health: Vec<f64>,
    pub streaks: u64,
    pub shop: u64,
}

// the army world's copy of the match's item bench and anvils (army_items.rs)
impl PlayerCharms {
    /// What the world's scripts did to the bench since the last time goes to the match's item bench first (an item a
    /// script put on the army: given; an item of the copy destroyed or unequipped: taken away), then the copy is made
    /// again from the match's lists, and every unit actor's equipped TFTItem actors are kept in sync with the match.
    fn take_bench(&self, sc: ShopCtx) {
        let Some(aw) = self.aw.borrow().clone() else { return };
        // SAFETY: see Bridge::with. (Copies: the item events of the changes below reach scripts, which may come back here.)
        let (mut bench, anvils, mut given_items) = unsafe {
            let army = &mut (*sc.shop).army;
            (army.item_bench.clone(), army.anvils(), std::mem::take(&mut army.items_granted))
        };
        let was = bench.clone();
        let holds = |id: UnitId| -> Option<Vec<Name>> { unsafe { &(*sc.shop).army }.units.get(id).map(|u| u.items.iter().map(|n| Name::new(n.as_str())).collect()) };
        let held: Vec<(UnitId, ObjRef)> = aw.units.borrow().clone();
        let (given, gone) = self.in_ctx(&aw, sc, || {
            let mut loose: Vec<(Name, ObjRef)> = std::mem::take(&mut *aw.loose_items.borrow_mut());
            loose.extend(held.iter().filter_map(|(id, actor)| Some((actor, holds(*id)?))).flat_map(|(actor, items)| crate::items::loose_items(actor, &items)));
            let (given, gone, granted) = crate::army_items::take_bench(&aw.world, &aw.army, &mut bench, &anvils, &mut given_items, &mut loose);
            // (what the match's bench got meanwhile stays on it: an emblem that comes off ends its trait, the trait's
            // summon leaves the army and its items come back. The copy gets them the next time)
            let mut before = was;
            for x in unsafe { &(*sc.shop).army.item_bench } {
                match before.iter().position(|y| y == x) {
                    Some(i) => {
                        before.remove(i);
                    }
                    None => bench.push(*x),
                }
            }
            unsafe { (*sc.shop).army.item_bench = bench };
            // (a unit that ended by it wears nothing more; each one's list as it is at its turn: an item put on one
            // may give others theirs, as Thief's Gloves on Rakan do his clones)
            for (id, actor) in held {
                if gone_actor(&actor) || !aw.units.borrow().iter().any(|(i, a)| *i == id && Rc::ptr_eq(a, &actor)) {
                    continue;
                }
                if let Some(items) = holds(id) {
                    crate::items::sync_unit_items(&aw.world, &actor, &items, &mut loose);
                }
            }
            crate::items::end_loose(&aw.world, loose);
            // a granted item's actor is told as a granted unit is, when the world first holds the actor; source and
            // instigator None
            let army_v = Value::Obj(aw.army.clone());
            for a in granted {
                crate::army_events::broadcast(&aw.world, crate::army_events::CONTENT_GRANTED, &[army_v.clone(), Value::Obj(a), Value::None, Value::None]);
            }
            (given, gone)
        });
        if given > 0 {
            self.shared.stat("items granted", given as f64);
        }
        if gone > 0 {
            self.shared.stat("bench items taken away by scripts", gone as f64);
        }
        // what the scripts gave less what they took away
        self.items_given.set(self.items_given.get() + given as f64 - gone as f64);
    }
}

// the carousel (carousel_events.rs)
impl EngineCharms {
    /// The custom carousel release rule player p's army world holds (0: none, or no army world).
    pub fn carousel_rule(&self, p: usize) -> i64 {
        let Some(aw) = self.players[p].0.aw.borrow().clone() else { return 0 };
        crate::carousel_events::rule_of(&aw.world, &aw.army)
    }

    /// The carousel granted player p its champion and item (env.rs, after carousel.rs's grant): its army world's copy
    /// of the item bench made again (take), its tasks told with the item's new actor (the last of its name in the
    /// copy), what they hand out taken; the one listener, Pandora's Items, reads the items only.
    pub fn carousel_granted(&self, m: &mut Match, p: usize, item: Option<Name>) {
        if self.players[p].0.aw.borrow().is_none() {
            return;
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        self.players[p].0.carousel_granted(sc, item);
        self.sync(m, p);
    }
}

impl EngineCharms {
    /// Set 19 encounters' loot (tft-match encounters.rs LootDue), drained after the encounter's 1-1 and each planning
    /// start: Stimmy's loot picked; a table's picks spawned for a player (GA_Encounter_SummonBoardVistorAtRounds_C
    /// GrantLoot) in his army world at their moment of the planning, by a timer of the match's world, where the
    /// grants are taken as a script's.
    pub fn encounter_loot(&self, m: &mut Match, r: &Round) {
        let due = match m.encounters.as_mut() {
            Some(e) => std::mem::take(&mut e.loot_due),
            None => return,
        };
        for d in due {
            match d {
                tft_match::encounters::LootDue::StimmyPick { table } => {
                    // one draw for the whole match (GA_StimmyEncounter_C picks once at its activation), asked through
                    // the first living player's context; the draws are the match's one random stream whoever asks
                    let Some(p) = (0..m.players.len()).find(|&p| m.players[p].health > 0.0) else { continue };
                    let got = self.with_army(m, p, r, |w, _| {
                        let first = short_object(w, &table).and_then(|t| pick_results(w, &t).into_iter().next())?;
                        pick_results(w, &first).into_iter().next().map(|o| o.name.as_str().to_owned())
                    });
                    self.shared.stat("encounter loot picked (Stimmy)", 1.0);
                    if let Some(e) = m.encounters.as_mut() {
                        e.stimmy_loot = got;
                    }
                }
                tft_match::encounters::LootDue::Table { player, table, orb, at } => {
                    if self.players[player].0.aw.borrow().is_none() {
                        self.make_army(m, player, r);
                    }
                    self.players[player].0.visitor_loot_after(at, table, orb);
                }
                tft_match::encounters::LootDue::Coins { player, gold } => {
                    if self.players[player].0.aw.borrow().is_none() {
                        self.make_army(m, player, r);
                    }
                    let w = &self.shared.world;
                    self.players[player].0.coins_come(w, w.now.get(), gold, false, false);
                    self.shared.stat("coins an encounter called for", gold);
                }
                tft_match::encounters::LootDue::Stimmy { health, table, orb, wait, spawn } => {
                    let shared = Rc::downgrade(&self.shared);
                    self.shared.world.set_timer(
                        wait,
                        Box::new(move |_| {
                            let Some(shared) = shared.upgrade() else { return };
                            let players: Vec<Rc<PlayerCharms>> = shared.players.borrow().iter().filter_map(std::rc::Weak::upgrade).collect();
                            for pc in players {
                                // (the army's Health as it stands now)
                                let hurt = pc.aw.borrow().as_ref().and_then(|aw| asc_of(&aw.army)).is_some_and(|s| s.has_attr(n!("Health")) && s.value(n!("Health")) <= health);
                                if hurt && !shared.stimmy_given.borrow().contains(&pc.player_index) {
                                    shared.stimmy_given.borrow_mut().push(pc.player_index);
                                    pc.visitor_loot_after(spawn, table.clone(), orb.clone());
                                }
                            }
                        }),
                        0.0,
                    );
                }
            }
        }
    }
}

impl PlayerCharms {
    /// GrantLoot for this player's army, `secs` of the match's world from now.
    fn visitor_loot_after(&self, secs: f64, table: String, orb: Option<String>) {
        let me = self.me.borrow().clone();
        self.shared.world.set_timer(
            secs,
            Box::new(move |w: &World| {
                let Some((pc, aw)) = me.upgrade().and_then(|pc| pc.aw.borrow().clone().map(|aw| (pc.clone(), aw))) else { return };
                let Some(t) = short_object(w, &table) else { return };
                let orb = orb.as_deref().and_then(|o| short_object(w, o));
                for d in crate::tables::pick_from_table(w, &t, crate::tables::ALL, 99, Vec::new(), Vec::new(), Vec::new(), None) {
                    if let Some(d) = d.as_obj() {
                        crate::natives_lootbox::encounter_loot(w, &aw.army, d, orb.as_ref());
                    }
                }
                pc.shared.stat("encounter loot granted", 1.0);
            }),
            0.0,
        );
    }
}

/// An image object by its short name (DT_Encounter_ItemForge), through the world's loader.
fn short_object(w: &World, short: &str) -> Option<ObjRef> {
    let idx = w.image.memo("short object names", || {
        let mut m: std::collections::HashMap<String, Name> = std::collections::HashMap::new();
        for p in &w.image.raw_order {
            let s = p.as_str();
            if let Some(last) = s.rsplit('.').next() {
                m.entry(last.to_owned()).or_insert(*p);
            }
        }
        m
    });
    let path = *idx.get(short)?;
    w.image.object(path)
}

/// PickDataTableResultFromDataTable(table, Normal, 1): a picked row that is a table is the result, not picked from.
fn pick_results(w: &World, table: &ObjRef) -> Vec<ObjRef> {
    let ctx = crate::tables::make_context(w, table, crate::tables::NORMAL, 1, Vec::new(), Vec::new(), Vec::new());
    ctx.set(n!("bDoNotRecurseOnDataTableResults"), Value::Bool(true));
    crate::tables::pick(w, &ctx, None, Vec::new()).iter().filter_map(|v| v.as_obj().cloned()).collect()
}

impl PlayerCharms {
    fn carousel_granted(&self, sc: ShopCtx, item: Option<Name>) {
        // the champion first, told as a grant, then the items one by one
        self.follow(sc);
        self.take(sc);
        let Some(aw) = self.aw.borrow().clone() else { return };
        let copy = aw.army.props().get(&n!("@bench_items")).cloned().unwrap_or(Value::None).items();
        let items: Vec<ObjRef> = match item {
            Some(name) => copy
                .iter()
                .filter_map(|e| {
                    let l = e.items();
                    (l.first().and_then(|v| v.name()) == Some(name)).then(|| l.get(1).and_then(|v| v.as_obj().cloned())).flatten()
                })
                .last()
                .into_iter()
                .collect(),
            None => Vec::new(),
        };
        self.in_ctx(&aw, sc, || crate::carousel_events::rewards_granted(&aw.world, &aw.army, None, &items));
        self.take(sc);
    }
}

// the armories: anvils opened, choices taken, a turn's end
#[path = "charms_armory.rs"]
mod armory_side;

#[cfg(test)]
mod tests {
    use super::*;

    /// in_all_ctx gives every player's bridge the same pool and random-number pointers, so a script that one player's
    /// shop hook runs and that reaches ANOTHER player's bridge must take the pool and the random numbers from the
    /// hook's live context (PlayerCharms::send pushes it), not from that bridge's stored pointers (a second &mut Pool
    /// / &mut dyn Rand beside the hook's). Its own shop stays its own.
    #[test]
    fn another_players_bridge_in_a_hook_uses_the_hooks_pool_and_rand() {
        let data = ShopData::load_default();
        let (mut shop_a, mut shop_b) = (Shop::new(&data), Shop::new(&data));
        let (mut stored_pool, mut live_pool) = (Pool::new(&data), Pool::new(&data));
        let (mut stored_rand, mut live_rand) = (tft_rng::PyRandom::new(1), tft_rng::PyRandom::new(2));
        let ctx = |shop: &mut Shop, pool: &mut Pool, rand: &mut dyn Rand| {
            let r: *mut (dyn Rand + '_) = rand;
            ShopCtx { shop, data: &data as *const ShopData, pool, rand: unsafe { std::mem::transmute::<*mut (dyn Rand + '_), *mut (dyn Rand + 'static)>(r) } }
        };
        let bridge_b = Bridge { pc: RefCell::new(std::rc::Weak::new()), ctx: Cell::new(Some(ctx(&mut shop_b, &mut stored_pool, &mut stored_rand))), currency: RefCell::new(Value::None) };
        let hook = ctx(&mut shop_a, &mut live_pool, &mut live_rand);
        let seen = |b: &Bridge| b.with(|s, _, p, r| (s as *mut Shop as usize, p as *mut Pool as usize, r as *mut dyn Rand as *mut u8 as usize)).unwrap();
        // outside any hook: the bridge's own context
        let (s0, p0, _) = seen(&bridge_b);
        assert_eq!((s0, p0), (&mut shop_b as *mut Shop as usize, &mut stored_pool as *mut Pool as usize));
        // inside player A's hook event: B's shop, the hook's pool and random numbers
        ACTIVE.with(|a| a.borrow_mut().push(hook));
        let (s1, p1, r1) = seen(&bridge_b);
        ACTIVE.with(|a| a.borrow_mut().pop());
        assert_eq!(s1, &mut shop_b as *mut Shop as usize, "another player's bridge kept its own shop");
        assert_eq!(p1, &mut live_pool as *mut Pool as usize, "the hook's pool, not the bridge's stored pointer");
        assert_eq!(r1, &mut live_rand as *mut tft_rng::PyRandom as *mut u8 as usize, "the hook's random numbers");
    }
}
