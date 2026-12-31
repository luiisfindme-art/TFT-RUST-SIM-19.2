//! A match as an environment for programs that play it: one decision a step (buy, sell, roll, level, place, bench, end the
//! turn), with what the acting player can see, the exact legal actions, and each player's final place as it is settled.
//!
//! The match frame, the engine's fights, the charms and the loot (match_loot.rs: orbs from the monster rounds, opened into
//! gold, champions and items) run as in driver.rs; the players of a planning phase act on one planning clock (Env::next_turn),
//! each until it ends its turn or reaches the step cap. The round's fights are played together in the match's one world
//! (EngineFight::fight_round): the players' own actors fight, and what a fight makes (gold, units, loot from the scripts)
//! reaches the match. A position is saved as the seed and the actions taken; restoring makes the match again and takes the
//! actions again, its fights included (a fight changes the one world, so no fight's result can stand in for it).
//!
//! The action space (ACTIONS ids): END_TURN, ROLL, LEVEL, BUY slot 0..4, SELL spot, PLACE spot -> board hex, BENCH board hex,
//! EQUIP item-bench slot -> spot. A spot is 0..8 a bench position, 9..36 a board hex (row * 7 + column, rows 0..3 of the
//! player's half). An item put on a unit holding a lone component combines with it where a recipe says so; a unit holds at most
//! three items. A consumable on the item bench (consumables.rs: Remover, Reforger, Champion Duplicators) is used with the same
//! EQUIP action: allowed where its target rule takes the unit (and a Duplicator's copy has room).
//!
//! While the acting player holds an augment offer (augment_offers.rs: rolled when 2-1, 3-2 and 4-2 begin), PICK AUGMENT slot
//! 0..2 takes that slot's augment and REROLL AUGMENT slot 0..2 rolls a slot that has a re-roll left; an offer still open when
//! the round's decisions are over gives its last slot. While an augment offer or an armory is open the shop takes no command
//! (no ROLL, LEVEL, BUY, SELL, OPEN_ANVIL; moves, items and the choice itself stay).
//!
//! OPEN_ANVIL k: an anvil held (the loot's, an encounter's, an augment's: it takes a bench spot) is sold, which grants its
//! armory (armory.rs: a few choices drawn from the game's tables); PICK_ARMORY c takes one of the open armory's choices (one
//! with a cost, a charm's, only while the player's gold covers it). Every armory of a player, an anvil's or one a script grants
//! (Portable Forge, Radiant Relic, Replication, the charms Peddler and Curio Cart), is its army world's (charms_armory.rs): one
//! queue, the highest priority opening first. A timed armory's 30 s run from its opening on the world's clock, into the fight
//! too: nobody else ends it. A timerless one (Replication's) waits for the player.
//!
//! TIME: one clock for all, the match's world's. Every action costs its player the seconds it takes (action_times.rs), and who
//! can act earliest acts next (Env::next_turn). The players act in the planning AND after it, in the phases 7 to 12 with their
//! fights (Env::phase). What may be done after the planning: the shop's commands, sales of bench units, moves on the bench,
//! items onto any unit that stands, the item bench, armories; nothing that takes a unit onto the board, off it or across it.
//!
//! A player who has nothing more to do WAITS UNTIL a moment (Moment; END_TURN is WAIT_UNTIL(NEXT_SHOP)) and the match runs
//! straight on to it. What wakes him before it: always a choice put before him (an augment offer, an armory), the next planning
//! and the carousel; in the planning also whatever else reaches him, unless he waits for a CHOICE.
//!
//! COMBINE_ITEMS, SWAP_ITEMS: an item of the item bench dropped on another. MOVE_BENCH: a bench unit to another bench spot.
//! SURRENDER is in the table and never legal.
//!
//! The loot is no action: it is collected without the player (Env::collect), all of it but the orbs that would turn a champion
//! without a place into gold, which stay closed while the bench is full. observe "orbs" and "stuck" show what waits.
//!
//! LOCK: the shop's lock button: a locked shop is not rolled at the next planning's start, which takes the lock off instead
//! (Shop::planning_starts). observe "shop_locked" shows it.
//!
//! CANCEL_CONVERSION: the item conversion under way in a prop is cancelled.
//!
//! TRAIT_BUTTON: the button of the True Damage trait is clicked: its win side and loss side change places (any time in a
//! planning phase, with no unit of the trait too).
//!
//! A carousel round (2-4 .. 8-4; carousel.rs): the carousel is drawn when the round begins; the living players act once each,
//! in the release order (the lowest health first): CAROUSEL i takes the carousel's i-th unit (the mask allows the units still
//! free), END_TURN takes none (one of those left is then given); at the end every player's champion, holding its item, goes to
//! its bench. observe() shows the carousel ("carousel": its units, who took which, the release groups).
//!
//! Every match begins with an encounter drawn at 1-1 and every player's first champion (tft-match encounters.rs);
//! `Env::with_encounter` names one, or None for the frame without encounters. The encounter's anvils go to the players' anvils,
//! its augment tiers, re-rolls and excluded tags to the augment offers.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use serde_json::{json, Value as J};
use tft_match::frame::*;
use tft_match::shop::*;
use tft_rng::{PyRandom, Rand, SharedRand};

pub mod tape;

use crate::action_times::ActionTimes;
use crate::augment_offers::MatchAugments;
use crate::charms_match::{CharmShared, EngineCharms};
use crate::engine_match::{EngineFight, RoundFights};
use crate::image::Image;
use crate::match_loot::MatchLoot;
use crate::value::Name;
use crate::world::World;

pub const BENCH_SPOTS: usize = 9;
pub const BOARD_HEXES: usize = 28;
pub const SPOTS: usize = BENCH_SPOTS + BOARD_HEXES;
pub const END_TURN: usize = 0;
pub const ROLL: usize = 1;
pub const LEVEL: usize = 2;
pub const BUY: usize = 3;
pub const SELL: usize = BUY + 5;
pub const PLACE: usize = SELL + SPOTS;
pub const BENCH: usize = PLACE + SPOTS * BOARD_HEXES;
/// how many places of the item bench the actions name: all it has (tft-match ITEM_BENCH). An action names a place, not an entry
/// of the list: equal items that stack (Removers, boosters) lie in one (tft-match item_places).
pub const ITEM_SLOTS: usize = tft_match::shop::ITEM_BENCH;
pub const EQUIP: usize = BENCH + BOARD_HEXES;
/// how many augment slots the actions name
pub const AUGMENT_SLOTS: usize = 3;
pub const PICK_AUGMENT: usize = EQUIP + ITEM_SLOTS * SPOTS;
pub const REROLL_AUGMENT: usize = PICK_AUGMENT + AUGMENT_SLOTS;
/// how many anvils the actions name (each takes a bench spot)
pub const ANVIL_SLOTS: usize = BENCH_SPOTS;
/// open (sell) the k-th anvil held
pub const OPEN_ANVIL: usize = REROLL_AUGMENT + AUGMENT_SLOTS;
/// how many choices an armory offers at most (DA_ArmoryCompletedItems, DA_ArmoryFiveRadiantItems: 5)
pub const ARMORY_CHOICES: usize = 5;
/// take the c-th offer of the open armory
pub const PICK_ARMORY: usize = OPEN_ANVIL + ANVIL_SLOTS;
/// a carousel round's pick: the carousel's i-th unit (carousel.rs; at most CAROUSEL_SLOTS stand on it)
pub const CAROUSEL: usize = PICK_ARMORY + ARMORY_CHOICES;
pub const CAROUSEL_SLOTS: usize = crate::carousel::MAX_UNITS;
/// ILLBEATS' mixer: one of the trait's points into channel c (0 health, 1 attack damage, 2 ability power, 3 gold chance), then
/// one out of it
pub const MIX: usize = CAROUSEL + CAROUSEL_SLOTS;
pub const MIX_CHANNELS: usize = 4;
/// True Damage's button clicked: the win side and the loss side change places
pub const TRAIT_BUTTON: usize = MIX + 2 * MIX_CHANNELS;

/// the shop's lock button: a locked shop is not rolled at the next planning's start, which takes the lock off instead
pub const LOCK: usize = TRAIT_BUTTON + 1;
/// the item conversion under way in a prop of the player's army is cancelled (no prop of the data has one: never legal with it)
pub const CANCEL_CONVERSION: usize = LOCK + 1;
/// two items of the item bench combined: the pairs i < j of its places (item_pair)
pub const COMBINE_ITEMS: usize = CANCEL_CONVERSION + 1;
pub const ITEM_PAIRS: usize = ITEM_SLOTS * (ITEM_SLOTS - 1) / 2;
/// two items of the item bench trade places
pub const SWAP_ITEMS: usize = COMBINE_ITEMS + ITEM_PAIRS;
/// the k-th bench unit to bench spot s (0..8: Unit::bench_slot)
pub const MOVE_BENCH: usize = SWAP_ITEMS + ITEM_PAIRS;
/// WAIT_UNTIL, one id a moment (MOMENTS from the second on; the first, the next shop, is END_TURN)
pub const WAIT: usize = MOVE_BENCH + BENCH_SPOTS * BENCH_SPOTS;
/// never legal: it would give the worst place that is left
pub const SURRENDER: usize = WAIT + MOMENTS.len() - 1;
pub const ACTIONS: usize = SURRENDER + 1;

/// A moment a player waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    /// the next planning and its new shop
    NextShop,
    /// something to choose is put before him: an augment offer, an armory, the carousel
    Choice,
    /// the opponent is shown: phase 7, when the boards can no longer change
    OpponentShown,
    /// the last moment for the final look at the boards (action_times.rs final_scout)
    FinalScout,
    /// the fights begin
    FightStart,
    /// his own fight is over
    FightEnd,
}

pub const MOMENTS: [Moment; 6] = [Moment::NextShop, Moment::Choice, Moment::OpponentShown, Moment::FinalScout, Moment::FightStart, Moment::FightEnd];

/// The number of the pair i < j of the item bench's places.
pub fn item_pair(i: usize, j: usize) -> usize {
    i * (2 * ITEM_SLOTS - i - 1) / 2 + (j - i - 1)
}

/// The pair of a number (item_pair).
pub fn items_of_pair(mut k: usize) -> (usize, usize) {
    let mut i = 0;
    while k >= ITEM_SLOTS - 1 - i {
        k -= ITEM_SLOTS - 1 - i;
        i += 1;
    }
    (i, i + 1 + k)
}
/// How many actions a player may take in one round (its planning and its fights) before only ending the turn is left: a SAFETY
/// cap against a player that never ends its turn, not a rule of the game. The game's only limit is time (Env::next_turn).
pub const MAX_STEPS: u32 = 500;
// The clock. An action happens at its player's clock and his clock then stands its cost later (action_times.rs), a paid re-roll
// at the first moment the shop's cooldown allows (0.15 s after the shop's last roll of any kind, the free one included). What
// only the planning allows (moves on, to and off the board, the augment offer, True Damage's button) must be done by its end:
// its cost has to fit (Env::fits_the_planning), and who could not finish it in time may not begin it. A purchase, a sale, a
// re-roll and a move on the bench go on in the fight as before. These clocks are one with the match's world's: who acts next is
// the player with the earliest clock, the world has run up to it, and the planning ends by its timer.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    EndTurn,
    Roll,
    Level,
    Buy(usize),
    Sell(usize),
    Place(usize, usize),
    Bench(usize),
    /// item-bench slot -> spot
    Equip(usize, usize),
    /// the k-th anvil held is opened
    OpenAnvil(usize),
    /// the c-th offer of the open armory is taken
    PickArmory(usize),
    /// the augment of an offer's slot taken
    PickAugment(usize),
    /// an offer's slot rolled again
    RerollAugment(usize),
    /// a carousel round: take the carousel's i-th unit
    Carousel(usize),
    /// ILLBEATS' mixer: a point into the channel
    MixIn(usize),
    /// and one out of it
    MixOut(usize),
    /// the button of the True Damage trait
    TraitButton,

    /// the shop is locked, or the lock taken off
    Lock,
    /// the item conversion under way is cancelled
    CancelConversion,
    /// two items of the item bench (i < j) become one
    CombineItems(usize, usize),
    /// two items of the item bench (i < j) trade places
    SwapItems(usize, usize),
    /// the k-th bench unit to a bench spot
    MoveBench(usize, usize),
    /// WAIT_UNTIL a moment other than the next shop (that one is EndTurn)
    Wait(Moment),
    Surrender,
}

impl Action {
    pub fn id(self) -> usize {
        match self {
            Action::EndTurn => END_TURN,
            Action::Roll => ROLL,
            Action::Level => LEVEL,
            Action::Buy(i) => BUY + i,
            Action::Sell(s) => SELL + s,
            Action::Place(s, h) => PLACE + s * BOARD_HEXES + h,
            Action::Bench(h) => BENCH + h,
            Action::Equip(i, s) => EQUIP + i * SPOTS + s,
            Action::OpenAnvil(k) => OPEN_ANVIL + k,
            Action::PickArmory(c) => PICK_ARMORY + c,
            Action::PickAugment(i) => PICK_AUGMENT + i,
            Action::RerollAugment(i) => REROLL_AUGMENT + i,
            Action::Carousel(i) => CAROUSEL + i,
            Action::MixIn(c) => MIX + c,
            Action::MixOut(c) => MIX + MIX_CHANNELS + c,
            Action::TraitButton => TRAIT_BUTTON,

            Action::Lock => LOCK,
            Action::CancelConversion => CANCEL_CONVERSION,
            Action::CombineItems(i, j) => COMBINE_ITEMS + item_pair(i, j),
            Action::SwapItems(i, j) => SWAP_ITEMS + item_pair(i, j),
            Action::MoveBench(k, s) => MOVE_BENCH + k * BENCH_SPOTS + s,
            Action::Wait(m) => match MOMENTS.iter().position(|x| *x == m).unwrap() {
                0 => END_TURN,
                k => WAIT + k - 1,
            },
            Action::Surrender => SURRENDER,
        }
    }

    pub fn from_id(a: usize) -> Action {
        match a {
            END_TURN => Action::EndTurn,
            ROLL => Action::Roll,
            LEVEL => Action::Level,
            x if x < SELL => Action::Buy(x - BUY),
            x if x < PLACE => Action::Sell(x - SELL),
            x if x < BENCH => Action::Place((x - PLACE) / BOARD_HEXES, (x - PLACE) % BOARD_HEXES),
            x if x < EQUIP => Action::Bench(x - BENCH),
            x if x < PICK_AUGMENT => Action::Equip((x - EQUIP) / SPOTS, (x - EQUIP) % SPOTS),
            x if x < REROLL_AUGMENT => Action::PickAugment(x - PICK_AUGMENT),
            x if x < OPEN_ANVIL => Action::RerollAugment(x - REROLL_AUGMENT),
            x if x < PICK_ARMORY => Action::OpenAnvil(x - OPEN_ANVIL),
            x if x < CAROUSEL => Action::PickArmory(x - PICK_ARMORY),
            x if x < MIX => Action::Carousel(x - CAROUSEL),
            x if x < MIX + MIX_CHANNELS => Action::MixIn(x - MIX),
            x if x < TRAIT_BUTTON => Action::MixOut(x - MIX - MIX_CHANNELS),
            TRAIT_BUTTON => Action::TraitButton,

            LOCK => Action::Lock,
            CANCEL_CONVERSION => Action::CancelConversion,
            x if x < SWAP_ITEMS => {
                let (i, j) = items_of_pair(x - COMBINE_ITEMS);
                Action::CombineItems(i, j)
            }
            x if x < MOVE_BENCH => {
                let (i, j) = items_of_pair(x - SWAP_ITEMS);
                Action::SwapItems(i, j)
            }
            x if x < WAIT => Action::MoveBench((x - MOVE_BENCH) / BENCH_SPOTS, (x - MOVE_BENCH) % BENCH_SPOTS),
            x if x < SURRENDER => Action::Wait(MOMENTS[x - WAIT + 1]),
            _ => Action::Surrender,
        }
    }
}

pub fn hex_coord(h: usize) -> (i32, i32) {
    ((h / 7) as i32, (h % 7) as i32)
}

pub fn coord_hex(c: (i32, i32)) -> usize {
    (c.0 * 7 + c.1) as usize
}

/// The match's one random generator (the match, its world and its fights draw from it).
struct EnvRand(Rc<RefCell<PyRandom>>);

impl Rand for EnvRand {
    fn rand(&mut self) -> u32 {
        let v = self.0.borrow_mut().rand();
        tft_rng::tape::drawn(v)
    }
}

/// The match's hooks: the engine's fights, the charms, the loot, the augments.
struct Hooks {
    fights: EngineFight,
    charms: EngineCharms,
    loot: Option<MatchLoot>,
    augments: MatchAugments,
    /// how many trait numbers other than 0 the fights so far wrote into the match's world (Env::fight_writes)
    writes: usize,
    /// the round's fights so far, for Env::keep_fielded: (host, visitor, a ghost, its report)
    pending: Vec<Fought>,
}

/// A fight that is over: the host, the visitor, whether that was a ghost, its report.
type Fought = (usize, Option<usize>, bool, Option<Rc<crate::engine_match::FightReport>>);

impl Hooks {
    /// The charms and the augments each player's army fights with.
    fn held(&self, m: &Match) -> (Vec<Vec<Name>>, Vec<Vec<Name>>) {
        let n = m.players.len();
        let charms = (0..n).map(|p| self.charms.players[p].0.man.bought.borrow().clone()).collect();
        let augments = (0..n).map(|p| self.fights.overrides.get(&p).map_or_else(|| self.augments.held(p), |o| o.augments.clone())).collect();
        (charms, augments)
    }

    /// After a round's fights: their reports kept, the loot of those against monsters.
    fn fought(&mut self, m: &mut Match, fights: &[Pairing]) {
        self.writes += self.fights.last_traits.iter().map(|(_, l)| l.iter().filter(|x| x.2 != 0.0 || x.3 != 0.0).count()).sum::<usize>();
        let outs = std::mem::take(&mut self.fights.last_round);
        for (&(home, away, _, ghost), out) in fights.iter().zip(outs) {
            self.pending.push((home, away, ghost, out.report.map(Rc::new)));
            if let (Some(l), Some((monsters, events)), None) = (self.loot.as_mut(), out.pve, away) {
                l.after_fight(m, home, monsters, &events, Some(&self.charms));
            }
        }
    }
}

impl MatchHooks for Hooks {
    fn fight(&mut self, m: &mut Match, home: usize, away: Option<usize>, r: &Round, ghost: bool) -> FightResult {
        self.fight_round(m, &[(home, away, -1.0, ghost)], r).and_then(|v| v.into_iter().next()).expect("a fight's result")
    }
    /// The round's fights, played together in the match's one world (engine_match.rs fight_round):
    /// the players' own unit, item, trait, augment and charm actors fight, and what the fights make (a script's gold, units,
    /// loot) is taken into the match after them. A player fighting with a board override (BoardOverride) makes the round a
    /// world of its own, with its override's augments.
    fn fight_round(&mut self, m: &mut Match, fights: &[(usize, Option<usize>, f64, bool)], r: &Round) -> Option<Vec<FightResult>> {
        let (charms_by_player, augments_by_player) = self.held(m);
        let results = self.fights.fight_round(m, fights, r, &charms_by_player, &augments_by_player, Some(&self.charms));
        self.fought(m, fights);
        Some(results)
    }
    fn fights_enter_combat(&self) -> bool {
        true
    }
    fn charms_on(&self) -> bool {
        true
    }
    fn charms_round_entered(&mut self, m: &mut Match, p: usize, r: &Round) {
        self.charms.round_entered(m, p, r);
    }
    fn encounter_loot(&mut self, m: &mut Match, r: &Round) {
        self.charms.encounter_loot(m, r);
    }
    fn charms_phase(&mut self, m: &mut Match, p: usize, phase: u32, r: &Round) {
        self.charms.phase(m, p, phase, r);
    }
    fn charms_phase_all(&mut self, m: &mut Match, phase: u32, r: &Round) {
        self.charms.phase_all(m, phase, r);
    }
    fn charms_planning_ended(&mut self, m: &mut Match, p: usize) {
        self.charms.planning_ended(m, p);
    }
    fn departure_passes(&mut self, m: &mut Match, _r: &Round) {
        self.charms.phase_passes(m);
        self.augments.serve_grants(m, &self.charms); // Pyramid Scheme's, a second after the fight
    }
    fn settle_star_ups(&mut self, m: &mut Match, p: usize) {
        self.charms.settle_star_ups(m, p);
    }
    fn charms_board_changed(&mut self, m: &mut Match, p: usize) {
        self.charms.follow(m, p);
    }
    fn charms_army_out(&mut self, m: &mut Match, p: usize) {
        self.charms.army_out(m, p);
    }
    fn charms_damage_paid(&mut self, m: &mut Match, r: &Round, paid: &tft_match::frame::Paid) {
        self.charms.damage_paid(m, r, paid);
    }
    fn charms_combat_result(&mut self, m: &mut Match, p: usize, r: &Round, result: u8, kind: u8, length: i64) {
        self.charms.combat_result(m, p, r, result, kind, length);
    }
    fn charms_player_death(&mut self, m: &mut Match, dead: usize) {
        self.charms.player_death(m, dead);
    }
    fn augments_round_begins(&mut self, m: &mut Match, r: &Round) {
        self.augments.round_begins(m, r, &self.charms);
    }
    fn augments_planning_ended(&mut self, m: &mut Match, r: &Round) {
        self.augments.planning_ended(m, r, &self.charms);
    }
    fn shop_hooks(&mut self, p: usize) -> Option<&mut dyn ShopHooks> {
        Some(&mut self.charms.players[p])
    }
}

/// A saved position: everything needed to make the same match again up to this point.
#[derive(Clone)]
pub struct Snapshot {
    pub seed: u64,
    /// the step cap at the save (the restored match goes on under it)
    pub max_steps: u32,
    pub players: usize,
    pub actions: Vec<u16>,
    /// the encounter setting the match was made with ("draw", a name, or None)
    pub encounter: Option<String>,
    /// the fights' start-frame order (Env::set_first_update_in_start_frame)
    pub first_update_in_start_frame: bool,
    /// the players open their orbs themselves (Env::set_leave_orbs)
    pub leave_orbs: bool,
    /// the augment rounds offer augments (Env::set_augment_offers)
    pub augment_offers: bool,
    /// per player: what steers his shop's luck (tft-match Shop::steer; none: the plain draws)
    pub steer: Vec<Option<Steer>>,
    /// Env::forbid_game_faults
    pub no_game_faults: bool,
    /// Env::set_fight_board, each call: after how many actions, whose, which board
    pub fight_boards: Vec<(usize, usize, Option<crate::engine_match::BoardOverride>)>,
}

pub struct Env {
    pub m: Match,
    /// the actions that use a fault of the game itself are not legal (Env::forbid_game_faults)
    no_game_faults: bool,
    /// Snapshot::fight_boards
    fight_boards: Vec<(usize, usize, Option<crate::engine_match::BoardOverride>)>,
    hooks: Hooks,
    image: Rc<Image>,
    shared: Rc<CharmShared>,
    /// a world of its own for the charms' prices (their shop component's cost)
    scratch: World,
    round: Option<(usize, Round)>,
    order: Vec<usize>,
    at: usize,
    /// the players of the round under way, by place in `order`
    seats: Vec<Seat>,
    /// the phase the round stands in (5 the planning, 7 and 8, 9 the fights, 10 to 12; a carousel round: 2)
    phase: u32,
    /// the world's clock as the planning began
    zero: f64,
    /// the same clock as the round's carousel began (the tape's times count from it)
    carousel_zero: f64,
    /// who fights whom, from the planning's end on
    pairs: Vec<Pairing>,
    /// the fights under way in the match's world, from phase 8 to the end of phase 9
    under: Option<RoundFights>,
    /// the results of fights that were played in one call (Env::next_phase), until phase 9 is left
    results: Option<Vec<FightResult>>,
    times: Arc<ActionTimes>,
    /// per player: how often he was woken so far (Env::moments)
    woken: Vec<u32>,
    pub max_steps: u32,
    /// per player: its shop's luck protection as it works it out from its own shops (luck.rs LuckSeen)
    luck_seen: Vec<crate::luck::LuckSeen>,
    /// for checks only (never observed, not in a snapshot): the same rule run on the true pool, set by
    /// measure_luck_with_true_pool
    luck_oracle: Option<Vec<crate::luck::LuckSeen>>,
    /// called each time the players look at their shops (look_at_shops): a caller's own reader looks with them
    pub at_each_look: Option<Box<dyn FnMut(&Env)>>,
    seed: u64,
    players: usize,
    actions: Vec<u16>,
    rewarded: Vec<bool>,
    recipes: Rc<Recipes>,
    encounter: Option<String>,
    /// the match's carousel (its own world on the match's random numbers) and the carousel round under way
    carousel: crate::carousel::MatchCarousel,
    on_carousel: Option<crate::carousel::CarouselRound>,

    /// per player, per frame Entry (Player.entries, the same index): the board it fielded in that round's fight
    /// (Player.last_fielded as the round's fights began: champion, star)
    fielded: Vec<Vec<Vec<(Name, u32)>>>,
    /// per player, per frame Entry (the same index): that round's fight report and the player's side in it (0 the
    /// host, 1 the visitor), when it fought (observe "history" "report")
    reports: Vec<Vec<Option<(Rc<crate::engine_match::FightReport>, u8)>>>,
    /// what the match showed each player and shows no more (shown.rs; observe "seen_items")
    seen: crate::shown::Seen,
    /// the share of decisions whose observation says "meta_hidden" (set_meta_hidden)
    meta_hidden: f64,
    /// what is told of the other players (shown.rs TOLD_OF_OTHERS)
    told_of_others: crate::shown::Told,
    /// a match made from an incomplete picture of one: per player what the picture does not say (row_told.rs UNTOLD, "shop"),
    /// and the encounter it names. A match played here from its start lacks nothing
    unread: Vec<Vec<&'static str>>,
    encounter_read: Option<String>,
    /// a tape is written of the match (env/tape.rs)
    told: Option<tape::Told>,
}

/// A player's place in the round under way.
#[derive(Clone, Debug)]
struct Seat {
    /// the actions taken in the round
    steps: u32,
    /// when he can act next (the world's seconds)
    clock: f64,
    /// he has touched something in this planning (its first touch takes longer)
    acted: bool,
    /// he waits
    asleep: Option<Sleep>,
    /// what woke him last (Env::woke_by)
    woke: Option<Moment>,
}

#[derive(Clone, Debug)]
struct Sleep {
    until: Moment,
    /// what he saw as he went to sleep (EngineCharms::noticed) and the choice that was before him then (Env::choice)
    noticed: u64,
    choice: (bool, i64),
    /// the moment is this time of the world's clock (infinite: it is told, not timed)
    wake: f64,
}

impl Seat {
    fn at(clock: f64) -> Seat {
        Seat { steps: 0, clock, acted: false, asleep: None, woke: Some(Moment::NextShop) }
    }
}


/// How far the world ran (Env::run_to).
enum Ran {
    /// to the time asked for
    There,
    /// something happened before it, for one who waits
    Stopped,
    /// the phase is over before it
    Over,
}

const PLANNING: u32 = 5;
const FIGHTS: u32 = 9;
const HALF_A_FRAME: f64 = 0.5 / 30.0;

/// What observe() shows of a player's past fights ("history"): its frame entries from the end, at least the last HISTORY_ROUNDS
/// and back to its PAIRING_ROUNDS-th last player fight (the pairing's score of a pair no longer changes after that many player
/// rounds: frame.rs pair_score).
pub const HISTORY_ROUNDS: usize = 7;
pub const PAIRING_ROUNDS: usize = 4;

/// The first of a player's entries observe() shows (see HISTORY_ROUNDS).
pub fn history_start(entries: &[Entry]) -> usize {
    let (mut taken, mut matchmade) = (0usize, 0usize);
    let mut at = entries.len();
    while at > 0 && (taken < HISTORY_ROUNDS || matchmade < PAIRING_ROUNDS) {
        at -= 1;
        taken += 1;
        matchmade += entries[at].matchmade as usize;
    }
    at
}

impl Env {
    /// A match whose 1-1 draws its encounter.
    pub fn new(image: &Rc<Image>, rules: &Arc<Rules>, data: &Arc<ShopData>, seed: u64, players: usize) -> Env {
        Env::with_encounter(image, rules, data, seed, players, Some("draw"))
    }

    /// `encounter`: "draw", an encounter's name (DA_19_CheaperLevels ...), or None (no encounter, no first champion).
    pub fn with_encounter(image: &Rc<Image>, rules: &Arc<Rules>, data: &Arc<ShopData>, seed: u64, players: usize, encounter: Option<&str>) -> Env {
        Env::make(image, rules, data, seed, players, encounter.map(str::to_owned), None)
    }

    /// `variation`: the match's rows (variation.rs) when they are known, else they are drawn.
    fn make(image: &Rc<Image>, rules: &Arc<Rules>, data: &Arc<ShopData>, seed: u64, players: usize, encounter: Option<String>, variation: Option<&[Name]>) -> Env {
        let mut e = Env::unbegun(image, rules, data, seed, players, encounter, variation);
        e.set_leave_orbs(true);
        e.advance();
        e
    }

    /// The match before its first round.
    fn unbegun(image: &Rc<Image>, rules: &Arc<Rules>, data: &Arc<ShopData>, seed: u64, players: usize, encounter: Option<String>, variation: Option<&[Name]>) -> Env {
        let rng = Rc::new(RefCell::new(PyRandom::new(seed as u128)));
        let shared_rand = SharedRand::new(Box::new(EnvRand(rng.clone())));
        let mut m = Match::new(rules.clone(), data.clone(), Box::new(shared_rand.clone()), players);
        if let Some(e) = &encounter {
            m.set_encounter(tft_match::encounters::EncounterData::shared(), e);
        }
        let shared = CharmShared::new(image.clone(), rules.clone(), data.clone(), shared_rand.clone());
        // the match-start draws, before the armies are made; the loot's and the carousel's worlds are the match's too
        m.variation = crate::variation::draw(&shared.world);
        m.draw_opening_encounter();
        if let Some(v) = variation {
            m.variation = v.to_vec();
            crate::variation::set(&shared.world, v);
        }
        let charms = EngineCharms::new(shared.clone(), &mut m);
        let carousel = crate::carousel::MatchCarousel::new(image, shared_rand.clone());
        crate::variation::set(&carousel.world, &m.variation);
        let loot = Some(MatchLoot::new(image, shared_rand, players));
        if let Some(l) = &loot {
            crate::variation::set(&l.world, &m.variation);
        }
        let augments = MatchAugments::new(image, rules, &mut *m.rand, players);
        let fights = EngineFight::new(image.clone());
        let hooks = Hooks { fights, charms, loot, augments, writes: 0, pending: Vec::new() };
        let scratch = World::new(image.clone(), Box::new(tft_rng::Fixed(0)), false);
        // the item data's rules hold for the items a star-up moves as they do for an equip
        let item_rules = Arc::new((*crate::items::recipes(image)).clone());
        for pl in &mut m.players {
            pl.shop.army.item_rules = Some(item_rules.clone());
        }
        Env {
            m,
            no_game_faults: false,
            hooks,
            image: image.clone(),
            shared,
            scratch,
            round: None,
            order: Vec::new(),
            at: 0,
            seats: Vec::new(),
            phase: 0,
            zero: 0.0,
            carousel_zero: 0.0,
            pairs: Vec::new(),
            under: None,
            results: None,
            times: ActionTimes::shared(),
            woken: vec![0; players],
            max_steps: MAX_STEPS,
            luck_seen: vec![crate::luck::LuckSeen::default(); players],
            luck_oracle: None,
            at_each_look: None,
            seed,
            players,
            actions: Vec::new(),
            rewarded: vec![false; players],
            recipes: crate::items::recipes(image),
            encounter,
            carousel,
            on_carousel: None,

            fielded: vec![Vec::new(); players],
            reports: vec![Vec::new(); players],
            seen: crate::shown::Seen::new(players),
            meta_hidden: 0.0,
            told_of_others: Default::default(),
            unread: vec![Vec::new(); players],
            encounter_read: None,
            told: None,
            fight_boards: Vec::new(),
        }
    }

    /// Whether the augment rounds offer augments (the rule); a staged match may do without. To be set before the first offer.
    pub fn set_augment_offers(&mut self, on: bool) {
        self.hooks.augments.offers = on;
    }

    /// Whether the orbs lie until they are collected (Env::collect, the rule) or are opened as they fall (a check that follows
    /// a round's end in one step). To be set before the first fight.
    pub fn set_leave_orbs(&mut self, on: bool) {
        self.shared.leave_loot.set(on);
        if let Some(l) = self.hooks.loot.as_mut() {
            l.leave = on;
        }
    }

    /// How many orbs lie closed on the player's board (a fight's and his scripts').
    pub fn orbs(&self, p: usize) -> usize {
        self.hooks.loot.as_ref().map_or(0, |l| l.lying[p].len()) + self.hooks.charms.lying(p).len()
    }

    /// How many champions wait in the player's opened orbs for a place (a fight's orbs and his scripts'). Which ones they are
    /// is not shown to the player.
    pub fn stuck(&self, p: usize) -> usize {
        self.hooks.loot.as_ref().map_or(0, |l| l.stuck(p).1) + self.hooks.charms.stuck(p).len()
    }

    /// Loot is collected without a decision of the player's: first what waits in opened orbs for a place, as soon as it has
    /// one; then the closed orbs that can be touched (0.75 s after they fell) in the order they fell, one at a time. An orb
    /// that would turn a champion without a place into gold (match_loot.rs converts) stays closed while the bench is full.
    /// Nothing is forced and nothing expires: what waits lies on into later rounds. True: something was collected. (The silver
    /// orb of stages 1 and 2 holds two one-cost champions 48 times in 100, DT_SilverOrb_Stage12Table: opened with one place
    /// free, it pays the second.) The walk to an orb takes no time here.
    fn collect(&mut self, p: usize) -> bool {
        if !self.shared.leave_loot.get() {
            return false;
        }
        let mut any = false;
        // (a script's orb keeps its champion in the army's world: taking its grants gives him as soon as he has a place)
        let inside = self.hooks.charms.stuck(p);
        if inside.iter().any(|n| self.m.players[p].shop.army.can_take(*n, 1, 1)) {
            self.hooks.charms.take_player(&mut self.m, p);
            any = self.hooks.charms.stuck(p).len() < inside.len();
        }
        loop {
            if let Some(l) = self.hooks.loot.as_mut() {
                if l.kept_fits(&self.m, p) {
                    let before = l.stuck(p).0;
                    l.try_kept(&mut self.m, p, Some(&self.hooks.charms));
                    if l.stuck(p).0 < before {
                        any = true;
                        continue;
                    }
                }
            }
            let w = &self.shared.world;
            let from = w.now.get() + 1e-6 - crate::loot::touch_delay(w);
            let full = self.m.players[p].shop.army.bench_full();
            let open = |since: f64, converts: bool| since <= from && !(converts && full);
            let of_a_fight = self.hooks.loot.as_ref().and_then(|l| l.lying[p].iter().enumerate().find(|(_, o)| open(o.since, crate::match_loot::converts(&o.data))).map(|(i, o)| (o.since, i)));
            let of_a_script = self.hooks.charms.lying(p).iter().enumerate().find(|(_, x)| open(x.0, x.1)).map(|(i, x)| (x.0, i));
            match (of_a_fight, of_a_script, self.hooks.loot.as_mut()) {
                (Some(a), b, Some(l)) if b.is_none_or(|b| a.0 <= b.0) => l.open_lying(&mut self.m, p, a.1, Some(&self.hooks.charms)),
                (_, Some(b), _) => self.hooks.charms.open_lying(&mut self.m, p, b.1),
                _ => break,
            }
            any = true;
        }
        any
    }

    /// A round is over: its loot is collected, before the next round's income.
    fn round_over(&mut self, ri: usize, r: Round) {
        if self.phase > PLANNING {
            // (its phases were gone through one by one: next_phase)
            self.m.combat_leaves(&mut self.hooks, &r);
            self.m.round_took = self.world_clock() - self.zero;
            self.m.round_leaves();
        } else {
            self.m.end_round(&mut self.hooks, ri, &r);
        }
        self.phase = 0;
        self.keep_fielded();
        if !self.m.over {
            let alive = self.m.alive();
            if alive.into_iter().fold(false, |any, p| self.collect(p) || any) {
                self.after_the_world_ran();
            }
        }
    }

    /// The board each new frame entry fielded (called after every round's end; a restore goes through it the same way).
    /// A fight that ends is told at once (keep_reports), so what is kept already is left as it is.
    fn keep_fielded(&mut self) {
        let pending = std::mem::take(&mut self.hooks.pending);
        self.keep_entries(&pending);
    }

    /// The fights that ended while others still run: their players see them in their histories from that moment on.
    fn keep_reports(&mut self) {
        let Some(f) = self.under.as_ref() else { return };
        let over: Vec<_> = f.reports().into_iter().map(|(h, a, g, r)| (h, a, g, Some(Rc::new(r)))).collect();
        self.keep_entries(&over);
    }

    fn keep_entries(&mut self, pending: &[Fought]) {
        for (p, pl) in self.m.players.iter().enumerate() {
            while self.fielded[p].len() < pl.entries.len() {
                // (a board from outside is what the others saw)
                self.fielded[p].push(self.hooks.fights.overrides.get(&p).filter(|_| self.hooks.fights.fights_outside(&self.pairs, p)).map_or_else(|| pl.last_fielded.clone(), |b| b.units.iter().map(|u| (Name::new(&u.0), u.1 as u32)).collect()));
            }
            // the round's fight the player fought: as the host, or as the visitor (not a ghost: the copy's player fights
            // its own fight)
            let mine = pending.iter().rev().find_map(|(h, a, g, r)| match r {
                Some(r) if *h == p => Some((r.clone(), 0u8)),
                Some(r) if *a == Some(p) && !*g => Some((r.clone(), 1u8)),
                _ => None,
            });
            while self.reports[p].len() + 1 < pl.entries.len() {
                self.reports[p].push(None);
            }
            if self.reports[p].len() < pl.entries.len() {
                self.reports[p].push(mine);
            }
        }
    }

    /// The fight report of player `p`'s frame entry `i` and its side in it (Env::reports).
    pub fn report(&self, p: usize, i: usize) -> Option<&(Rc<crate::engine_match::FightReport>, u8)> {
        self.reports.get(p).and_then(|r| r.get(i)).and_then(|x| x.as_ref())
    }

    /// The board (champion, star) player `p` fielded in the fight of its frame entry `i` (Player.entries[i]).
    pub fn fielded(&self, p: usize, i: usize) -> &[(Name, u32)] {
        self.fielded.get(p).and_then(|f| f.get(i)).map_or(&[], |v| v.as_slice())
    }

    /// What observe() shows beyond the frame, for readers of the match itself: the match's augment tier this round.
    pub fn augment_tier(&self) -> Name {
        self.hooks.augments.tier()
    }

    /// The augment tier a player is SHOWN (observe "augment_tier"): the tier of the augment round being played, while it is
    /// (its offer shows it), else none. The tiers of all three augment rounds are drawn when the match begins, and
    /// MatchAugments::tier() names the next round's tier long before its offer opens: a player learns a round's tier from the
    /// offer's augments only, so it is not shown before. Player p's own: the tier its offer's augments show (rolled at its
    /// override tier, PrismaticTicket's, else the round's; or handed out), kept through the round after the pick; the round's
    /// before an offer.
    pub fn augment_tier_shown(&self, p: usize) -> Option<Name> {
        let a = &self.hooks.augments;
        match &self.round {
            // an offer that waits for an open armory is not rolled yet: it shows nothing, and once open its own
            Some(_) if a.players.get(p).is_some_and(|x| x.waiting) => None,
            Some(_) if a.is_open(p) => a.players[p].shown_tier,
            Some((_, r)) if a.offers && a.is_augment_round(r) => Some(a.players.get(p).and_then(|x| x.shown_tier).unwrap_or_else(|| a.tier())),
            _ => None,
        }
    }

    /// For tests: the round index whose tier is shown now (augment_tier_shown) and the match's tiers.
    #[cfg(test)]
    pub(crate) fn augment_tiers_mut(&mut self) -> (Option<usize>, &mut Vec<Name>) {
        let shown = self.augment_tier_shown(0).map(|_| self.hooks.augments.index.max(0) as usize);
        (shown, &mut self.hooks.augments.tiers)
    }

    /// The open armory of a player (its data, its choices, the armories waiting behind it).
    pub fn armory_open(&self, p: usize) -> Option<crate::armory::ArmoryShown> {
        self.hooks.charms.armory_view(p)
    }

    fn armory_json(&self, p: usize) -> J {
        self.hooks.charms.armory_view(p).map_or(J::Null, |a| a.to_json())
    }

    /// A player's past fights as observe() shows them ("history", see HISTORY_ROUNDS): round index, a player round,
    /// the other player's number (None against monsters), a ghost, the result (frame WIN/LOSS/DRAW), player damage
    /// dealt and taken, the board fielded. `own`: the observing player's, with the fights as it watched them.
    fn history_json(&self, q: usize, own: bool) -> J {
        let n = self.m.players[q].entries.len();
        J::Array((history_start(&self.m.players[q].entries)..n).map(|i| self.entry_json(q, i, own)).collect())
    }

    fn entry_json(&self, q: usize, i: usize, own: bool) -> J {
        let e = &self.m.players[q].entries[i];
        let board: Vec<J> = self.fielded(q, i).iter().map(|(d, s)| json!([d.as_str(), s])).collect();
        // the fight as the player watched it: per unit [mine 1 / enemy 0, data, star, dealt, taken, died (seconds) or null]
        let report = match self.report(q, i).filter(|_| own) {
            Some((r, side)) => json!({"seconds": r.seconds, "units": r.units.iter().map(|u| json!([(u.side == *side) as u8, u.data.as_str(), u.star, u.dealt, u.taken, u.died])).collect::<Vec<_>>()}),
            None => J::Null,
        };
        json!({"round": e.round_index, "matchmade": e.matchmade, "opponent": e.opponent, "ghost": e.ghost,
               "result": e.result, "dealt": e.dealt, "received": e.received, "board": board, "report": report})
    }

    /// The player's last fight against each opponent still in that its history no longer reaches (observe "met": every living
    /// opponent is remembered at least once), as indexes of its entries, oldest first.
    pub fn met_before(&self, p: usize) -> Vec<usize> {
        let entries = &self.m.players[p].entries;
        let from = history_start(entries);
        let mut out: Vec<usize> = Vec::new();
        for q in self.m.players.iter().filter(|q| !q.eliminated && q.number != self.m.players[p].number) {
            if let Some(i) = entries.iter().rposition(|e| e.opponent == Some(q.number)).filter(|&i| i < from) {
                out.push(i);
            }
        }
        out.sort_unstable();
        out
    }

    /// Player `p`'s army in the match's world, for what the screen shows of it (shown.rs).
    pub fn army_shown(&self, p: usize) -> Option<crate::shown::Shown> {
        self.hooks.charms.players[p].0.aw.borrow().clone()
    }

    /// The augments the player's offers showed it so far (observe "seen_augments").
    pub fn seen_augments(&self, p: usize) -> impl Iterator<Item = Name> + '_ {
        self.hooks.augments.players[p].previously.iter().map(|d| d.name)
    }

    /// The items the player's armories offered it so far (observe "seen_items").
    pub fn seen_items(&self, p: usize) -> &[Name] {
        &self.seen.items[p]
    }

    /// From now on this share of the decisions says "meta_hidden" in its observation, for a caller that shows statistics from
    /// outside the match beside it and wants some decisions without them. Which ones hangs on the match's seed and its count of
    /// actions alone, so a match played again hides the same. Not part of a snapshot: set it again after a restore.
    pub fn set_meta_hidden(&mut self, share: f64) {
        self.meta_hidden = share;
    }

    /// For tests: other switches than shown.rs TOLD_OF_OTHERS. Not part of a snapshot.
    pub fn set_told_of_others(&mut self, t: crate::shown::Told) {
        self.told_of_others = t;
    }

    pub fn told_of_others(&self) -> crate::shown::Told {
        self.told_of_others
    }

    /// The side of player q as p sees it (shown.rs SideShown): his own, or another's by the switches. A board from outside tells nothing.
    pub fn side_shown(&self, p: usize, q: usize) -> crate::shown::SideShown {
        use crate::shown::{augment_numbers, glitter_of, in_a_tooltip, quests_of, still_locked, traits_of, Kind, SideShown};
        let Some(aw) = self.army_shown(q).filter(|_| p == q || self.fight_board(q).is_none()) else { return SideShown::default() };
        let on = |k: Kind| if p == q { matches!(k, Kind::GlitterBomb | Kind::Augments) } else { self.told_of_others.has(k) };
        let (mut unlocks, mut quests) = (Vec::new(), Vec::new());
        if on(Kind::Quests) || on(Kind::Unlocks) {
            quests_of(&aw, true, &mut unlocks, &mut quests);
            // (his trait panel's tooltips list them, and no other place of the screen)
            let (a, mut panel) = (&self.m.players[q].shop.army, Vec::new());
            traits_of(&aw, &mut panel);
            let panel: Vec<Name> = panel.iter().filter(|t| t.count > 0).map(|t| t.data).collect();
            let board: Vec<Name> = a.board.iter().map(|&u| a.units[u].data).collect();
            unlocks.retain(|u| in_a_tooltip(u.data, &panel, &board));
        }
        SideShown {
            mixer: on(Kind::Mixer).then(|| self.mixer(q)),
            quests: on(Kind::Quests).then_some(quests),
            glitter: on(Kind::GlitterBomb).then(|| glitter_of(&aw)),
            instruments: on(Kind::Instruments).then(|| self.charms_bought(q)),
            augments: on(Kind::Augments).then(|| augment_numbers(&aw, &self.augments_held(q))),
            unlocks: on(Kind::Unlocks).then(|| still_locked(unlocks)),
        }
    }

    /// Does this decision say "meta_hidden" (set_meta_hidden)?
    pub fn meta_hidden(&self, p: usize) -> bool {
        if self.meta_hidden <= 0.0 {
            return false;
        }
        // splitmix64's finisher over the seed, the action count and the player
        let mut x = self.seed ^ (self.actions.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ ((p as u64 + 1) << 56);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^= x >> 31;
        ((x >> 11) as f64 / (1u64 << 53) as f64) < self.meta_hidden
    }

    fn true_damage_json(&self, q: usize) -> J {
        crate::shown::true_damage_json(self.army_shown(q).and_then(|aw| crate::shown::true_damage_of(&aw)))
    }

    /// observe()'s keys of shown.rs for a player's units and traits: (its board's stats, its bench's, its traits).
    fn shown_json(&self, q: usize, own: bool) -> [J; 5] {
        let Some(aw) = self.army_shown(q) else { return [J::Null, J::Null, J::Null, J::Null, J::Null] };
        let a = &self.m.players[q].shop.army;
        let mut more = Vec::new();
        let [board_more, bench_more] = [&a.board, &a.bench].map(|ids| {
            crate::shown::units_more(&aw, a, ids, own, self.told_of_others, &mut more);
            crate::shown::more_json(&more)
        });
        let (mut s, mut t) = (Vec::new(), Vec::new());
        crate::shown::stats_of(&aw, &a.board, &mut s);
        let board = crate::shown::stats_json(&s);
        crate::shown::stats_of(&aw, &a.bench, &mut s);
        crate::shown::traits_of(&aw, &mut t);
        [board, crate::shown::stats_json(&s), crate::shown::traits_json(&t), board_more, bench_more]
    }

    /// The number its random numbers come from (for what is kept a match; nothing a player decides by).
    pub(crate) fn seed(&self) -> u64 {
        self.seed
    }

    /// The match as it stands, saved.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot { seed: self.seed, max_steps: self.max_steps, players: self.players, actions: self.actions.clone(), encounter: self.encounter.clone(), first_update_in_start_frame: self.hooks.fights.first_update_in_start_frame, leave_orbs: self.shared.leave_loot.get(), augment_offers: self.hooks.augments.offers, steer: self.m.players.iter().map(|p| p.shop.steer.clone()).collect(), no_game_faults: self.no_game_faults, fight_boards: self.fight_boards.clone() }
    }

    /// The same match again at a saved position: the match made again from its seed and its actions taken again, its
    /// fights fought again. A fight in the match's one world changes that world (its units' kept effects, the trait
    /// actors' numbers, what its scripts made), so no fight's result can be taken from the save: the same seed and
    /// the same actions give the same fights.
    pub fn restore(image: &Rc<Image>, rules: &Arc<Rules>, data: &Arc<ShopData>, s: &Snapshot) -> Env {
        let mut e = Env::make(image, rules, data, s.seed, s.players, s.encounter.clone(), None);
        e.hooks.fights.first_update_in_start_frame = s.first_update_in_start_frame;
        e.set_leave_orbs(s.leave_orbs);
        e.set_augment_offers(s.augment_offers);
        // (the luck had not begun yet at the match's start: Match::begin_round turns it on again in its round)
        e.m.players.iter_mut().zip(&s.steer).for_each(|(p, x)| p.shop.steer = x.clone().map(|x| Steer { on: false, ..x }));
        let mut boards = s.fight_boards.iter().peekable();
        for (i, &a) in s.actions.iter().enumerate() {
            while let Some((_, p, b)) = boards.next_if(|b| b.0 <= i) {
                e.set_fight_board(*p, b.clone());
            }
            e.replay_step(a as usize);
            assert_eq!(e.actions.len(), i + 1, "restore: action {i} ({:?}) is not legal in the match made again: it is not the saved one", Action::from_id(a as usize));
        }
        boards.for_each(|(_, p, b)| e.set_fight_board(*p, b.clone()));
        e.max_steps = s.max_steps;
        e.no_game_faults = s.no_game_faults; // (its actions were legal in their time, whatever the switch says now)
        e
    }

    /// A switch, off unless somebody turns it on: the actions that use a fault of the game itself are not legal for any player
    /// (Env::legal). Nothing else changes: the simulator plays the same either way.
    pub fn forbid_game_faults(&mut self, on: bool) {
        self.no_game_faults = on;
    }

    pub fn game_faults_forbidden(&self) -> bool {
        self.no_game_faults
    }

    /// The board units that would keep Solo Leveling's buff when they leave for the bench: GA_SoloLeveling_C counts the board while
    /// their clones still stand there and gives it back to them (Rakan alone brings clones).
    fn keeps_solo_leveling(&self, p: usize) -> Vec<UnitId> {
        let a = &self.m.players[p].shop.army;
        if !a.board.iter().any(|&u| a.units[u].clone) {
            return Vec::new();
        }
        let buffed = |u: UnitId| self.unit_actor(p, u).as_ref().and_then(crate::asc::asc_of).is_some_and(|s| s.effects.borrow().values().any(|e| e.spec.cls == crate::n!("GE_SoloLeveling_UnitBuff_C")));
        a.board.iter().copied().filter(|&u| !a.units[u].clone && buffed(u)).collect()
    }

    /// A kept action taken again (restore): it was legal under the step cap of its time, which may have been
    /// changed since, so no cap refuses it.
    fn replay_step(&mut self, a: usize) {
        let cap = std::mem::replace(&mut self.max_steps, u32::MAX);
        self.step(a);
        self.max_steps = cap;
    }

    pub fn image(&self) -> &Rc<Image> {
        &self.image
    }

    /// ILLBEATS' mixer as the player sees it (EngineCharms::mixer).
    pub fn mixer(&self, p: usize) -> Option<[f64; 5]> {
        self.hooks.charms.mixer(p)
    }

    /// True Damage's side (EngineCharms::win_side).
    pub fn win_side(&self, p: usize) -> Option<bool> {
        self.hooks.charms.win_side(p)
    }

    /// The actor of a unit of the player's army in the match's world (EngineCharms::unit_actor).
    pub fn unit_actor(&self, p: usize, unit: UnitId) -> Option<crate::value::ObjRef> {
        self.hooks.charms.unit_actor(p, unit)
    }

    /// A world of the match's image for looking things up (it draws no random numbers of the match).
    pub fn world(&self) -> &World {
        &self.scratch
    }

    /// The steps the acting player has left this round.
    pub fn steps_left(&self) -> u32 {
        self.max_steps.saturating_sub(self.seats.get(self.at).map_or(0, |s| s.steps))
    }

    /// When the planning phase under way ends (game seconds): its start (the frame's Match::now) + the round's Planning
    /// duration. A round without one: no end (it never happens in the data).
    pub fn planning_end(&self) -> f64 {
        match &self.round {
            Some((_, r)) if r.planning => {
                let s = self.m.rules.planning_seconds(r);
                if s > 0.0 {
                    self.m.now + s
                } else {
                    f64::INFINITY
                }
            }
            _ => self.m.now,
        }
    }

    /// The seconds of planning player `p` has left on its clock (what the game's timer shows it): a player who is awake from
    /// its own clock, one that waits (or after the planning, or a round without one) none. Capped at the phase's length.
    pub fn time_left(&self, p: usize) -> f64 {
        if self.phase != PLANNING {
            return 0.0;
        }
        let length = (self.planning_end() - self.m.now).min(1.0e6);
        match self.order.iter().position(|&q| q == p) {
            Some(i) if self.seats[i].asleep.is_none() => (self.zero + length - self.seats[i].clock).clamp(0.0, length),
            _ => 0.0,
        }
    }

    /// The phase the round stands in: 5 the planning, 7 and 8 the way to the fights, 9 the fights, 10 to
    /// 12 what comes after them; 2 on a carousel.
    pub fn phase(&self) -> u32 {
        self.phase
    }

    /// The seconds since the phase began, and how many it has left (the fights: until the overtime's end at the latest).
    pub fn phase_time(&self) -> (f64, f64) {
        let w = &self.shared.world;
        if self.phase < PLANNING {
            return (0.0, 0.0);
        }
        let end = match self.phase {
            PLANNING => self.zero + self.planning_end() - self.m.now,
            FIGHTS => w.phase_start.get() + w.phase_length + w.overtime_length,
            _ => w.phase_end.get(),
        };
        (w.now.get() - w.phase_start.get(), (end - w.now.get()).max(0.0))
    }

    /// Whom player `p` fights this round, and whether it is a ghost of that player's army, once it is shown: in a round between
    /// players from phase 7 on.
    pub fn opponent_shown(&self, p: usize) -> Option<(usize, bool)> {
        if self.phase <= PLANNING {
            return None;
        }
        self.pairs.iter().find_map(|&(home, away, _, ghost)| match away {
            Some(a) if home == p => Some((a, ghost)),
            Some(a) if a == p && !ghost => Some((home, false)),
            _ => None,
        })
    }

    /// Is player `p`'s fight of this round over? False before it began too.
    pub fn fight_over(&self, p: usize) -> bool {
        self.phase > FIGHTS || (self.phase == FIGHTS && self.under.as_ref().is_none_or(|f| f.over(p).unwrap_or(true)))
    }

    /// How often player `p` was woken so far: the decisions with one number are one burst.
    pub fn moments(&self, p: usize) -> u32 {
        self.woken[p]
    }

    /// The moment that woke player `p` last; None: something else that reached him in the planning (a gift, an orb he can open).
    pub fn woke_by(&self, p: usize) -> Option<Moment> {
        self.order.iter().position(|&q| q == p).and_then(|i| self.seats.get(i)).and_then(|s| s.woke)
    }

    /// What each action costs in time.
    pub fn times(&self) -> &ActionTimes {
        &self.times
    }

    /// Player `p`'s shop luck protection as it works it out from its own shops (luck.rs LuckSeen; observe "luck").
    pub fn luck_seen(&self, p: usize) -> &crate::luck::LuckSeen {
        &self.luck_seen[p]
    }

    /// For checks only: from now on also run the luck rule on the match's TRUE pool (hidden from the players), to tell a fault
    /// in the rule from what a player cannot see. Read by luck_oracle only.
    pub fn measure_luck_with_true_pool(&mut self) {
        self.luck_oracle = Some(self.luck_seen.clone());
    }

    /// For checks only: see measure_luck_with_true_pool (None unless it was called).
    pub fn luck_oracle(&self, p: usize) -> Option<&crate::luck::LuckSeen> {
        self.luck_oracle.as_ref().map(|o| &o[p])
    }

    /// Every player looks at its shop: a roll since its last look is worked into its luck sums (luck.rs LuckSeen).
    /// `acting_rolled`: the acting player, if its ROLL (a paid re-roll) came just before; else a roll is the planning phase's
    /// free one or a script's.
    fn look_at_shops(&mut self, acting_rolled: Option<usize>) {
        for q in 0..self.players {
            if let Some(a) = self.armory_open(q) {
                self.seen.armory(q, &a.choices);
            }
        }
        if !self.m.data.luck_on {
            return;
        }
        for q in 0..self.players {
            let mut l = std::mem::take(&mut self.luck_seen[q]);
            l.look(&self.m, q, acting_rolled == Some(q));
            self.luck_seen[q] = l;
        }
        if let Some(mut w) = self.at_each_look.take() {
            w(self);
            self.at_each_look = Some(w);
        }
        if let Some(o) = &mut self.luck_oracle {
            for q in 0..self.players {
                o[q].look_with_true_pool_for_measurement(&self.m, q, acting_rolled == Some(q));
            }
        }
    }

    /// The round being planned.
    pub fn planning_round(&self) -> Option<&Round> {
        self.round.as_ref().map(|(_, r)| r)
    }

    /// What buying shop slot `i` costs player `p`.
    pub fn slot_cost(&self, p: usize, i: usize) -> Option<f64> {
        let shop = &self.m.players[p].shop;
        let id = shop.slots.get(i)?.actor?;
        Some(if shop.army.units[id].is_charm { self.charm_price(p, i).unwrap_or(0.0) } else { shop.buy_price(&self.m.data, i) })
    }

    /// Every action taken so far, in order (Action ids).
    pub fn taken(&self) -> &[u16] {
        &self.actions
    }

    /// Player p fights with this board (and its augments) instead of its army's from now on, or with its own again (None): an
    /// opponent fielding a board from outside (engine_match.rs BoardOverride). Its shop, gold, health and army go on as its own
    /// play makes them; only its fights use the board.
    pub fn set_fight_board(&mut self, p: usize, board: Option<crate::engine_match::BoardOverride>) {
        if board.is_none() && self.fight_board(p).is_none() {
            return;
        }
        self.fight_boards.push((self.actions.len(), p, board.clone()));
        match board {
            Some(b) => {
                self.hooks.fights.overrides.insert(p, b);
            }
            None => {
                self.hooks.fights.overrides.remove(&p);
            }
        }
    }

    /// The board player p fights with in place of its army's (set_fight_board), if any.
    pub fn fight_board(&self, p: usize) -> Option<&crate::engine_match::BoardOverride> {
        self.hooks.fights.overrides.get(&p)
    }

    /// The board player p is seen with and fights with: [data, star, row, column, items] a unit, in the army list's order
    /// (set_fight_board's, else his army's).
    pub fn board_seen(&self, p: usize) -> J {
        crate::engine_match::board_told(&self.m, &self.hooks.fights.overrides, p)
    }

    /// The augments player p is seen with: his army's, or those of the board he fights with.
    pub fn augments_seen(&self, p: usize) -> Vec<Name> {
        self.fight_board(p).map_or_else(|| self.augments_held(p), |b| b.augments.clone())
    }

    /// What the board of player p does not tell and another player can still see of him: his units' panels and the trait
    /// counters the game shows (shown.rs lasting_seen). Null for a board from outside: it has no past.
    pub fn lasting_seen(&self, p: usize) -> J {
        if self.fight_board(p).is_some() { J::Null } else { crate::engine_match::lasting_seen(&self.m, &self.hooks.charms, p) }
    }

    /// Keep a row of every fight from now on; `take_fights` hands them over.
    pub fn record_fights(&mut self, on: bool) {
        self.hooks.fights.keep_fights = on;
    }

    /// The fights' first combat update in their start frame (the default) or a frame later: engine_match.rs
    /// EngineFight::first_update_in_start_frame.
    pub fn set_first_update_in_start_frame(&mut self, on: bool) {
        self.hooks.fights.first_update_in_start_frame = on;
    }

    /// What a player's board alone does not tell: each unit's panel, in the board's order (Army::board_listed), and what his
    /// traits gathered so far, as a fight's row tells it ("home_lasting").
    pub fn lasting(&self, p: usize) -> J {
        crate::engine_match::lasting_told(&self.m, &self.hooks.charms, p)
    }

    /// What a match made from a picture does not know of player p is told as not known.
    pub fn set_unread(&mut self, p: usize, what: &[&'static str]) {
        self.unread[p] = what.to_vec();
    }

    pub fn unread(&self, p: usize) -> &[&'static str] {
        &self.unread[p]
    }

    /// The match's encounter by name, as its rows tell it: its own, or, in a match made from a picture, the picture's.
    pub fn encounter_told(&self) -> Option<String> {
        self.encounter_read.clone().or_else(|| self.m.encounters.as_ref().and_then(|e| e.name.clone()))
    }

    /// These parts of a side's telling taken out and named as not known ("home_untold": row_told.rs UNTOLD).
    fn untell(out: &mut J, what: &[&str]) {
        let has = |k: &str| what.contains(&k);
        let marks: u64 = [("favourite", 2 | 4), ("star", 8), ("collab", 32)].iter().filter(|x| has(x.0)).map(|x| x.1).sum();
        for u in out["home"].as_array_mut().into_iter().flatten().filter(|u| u[5].is_u64()) {
            u[5] = json!(u[5].as_u64().unwrap() & !marks);
        }
        if has("quests") {
            out["home_traits"].as_array_mut().into_iter().flatten().for_each(|t| t[3] = J::Null);
        }
        if has("stack") {
            out["home_lasting"]["more"].as_array_mut().into_iter().flatten().filter(|m| m.is_array()).for_each(|m| m[5] = J::Null);
        }
        if has("charms") {
            out["home_charms"] = json!([]);
        }
        let o = out.as_object_mut().unwrap();
        for (k, key) in [("side", "home_true_damage"), ("shop", "home_shop")] {
            if has(k) {
                o.shift_remove(key);
            }
        }
        let before = o.get("home_untold").cloned().unwrap_or(J::Null);
        let names: Vec<&str> = crate::row_told::UNTOLD.into_iter().filter(|k| has(k) || before.as_array().is_some_and(|l| l.iter().any(|x| x == k))).collect();
        if !names.is_empty() {
            o.insert("home_untold".into(), json!(names));
        }
    }

    /// A player's side of a fight begun now, as a fight's row tells it (row_told.rs, his as the host's: "home", "home_traits"
    /// ...), from the actors of the match's world.
    pub fn told(&self, p: usize) -> J {
        let a = &self.m.players[p].shop.army;
        let on: Vec<UnitId> = a.board_listed().into_iter().filter(|&u| a.units[u].coord.is_some()).collect();
        let board: J = on.iter().map(|&u| json!([a.units[u].data.as_str(), a.units[u].level, a.units[u].coord.unwrap().0, a.units[u].coord.unwrap().1, a.units[u].items.iter().map(|x| x.as_str()).collect::<Vec<_>>()])).collect();
        let mut out = json!({"home": board, "home_lasting": self.lasting(p), "home_augments": self.augments_held(p).iter().map(|x| x.as_str()).collect::<Vec<_>>(),
            "home_charms": self.charms_bought(p).iter().map(|x| x.as_str()).collect::<Vec<_>>()});
        let actors: Vec<_> = on.iter().filter_map(|&u| self.unit_actor(p, u)).collect();
        if let Some(w) = self.army_world(p) {
            crate::row_told::side(&w.world, &self.m, "home", p, &board, &actors, &mut out);
        }
        crate::row_told::of_match(&self.m, &mut out);
        out["encounter"] = json!(self.encounter_told());
        if !self.unread[p].is_empty() {
            Env::untell(&mut out, &self.unread[p]);
        }
        out
    }

    /// The same of a player as another one sees him (shown.rs lasting_seen, TOLD_OF_OTHERS): his units, their panels, his
    /// traits' counts and levels, the counters the game shows, True Damage's side, his quests and his instruments; not the
    /// numbers no panel shows, not his shop. A board from outside: the board alone.
    pub fn told_seen(&self, p: usize) -> J {
        let names = |v: Vec<Name>| v.iter().map(|x| x.as_str()).collect::<Vec<_>>();
        if self.fight_board(p).is_some() {
            return json!({"home": self.board_seen(p), "home_lasting": null, "home_augments": names(self.augments_seen(p))});
        }
        let mut out = self.told(p);
        let seen = self.lasting_seen(p);
        let of: Vec<(&str, i64, f64)> = seen["traits"].as_array().into_iter().flatten().map(|t| {
            let k = t[1].as_str().unwrap_or("");
            (t[0].as_str().unwrap_or(""), if k == "hidden" { 10 } else { k.strip_prefix("Stack").and_then(|n| if n.is_empty() { Some(1) } else { n.parse().ok() }).unwrap_or(0) }, t[2].as_f64().unwrap_or(0.0))
        }).collect();
        if let Some(traits) = out["home_traits"].as_array_mut() {
            traits.retain(|t| t[1] != 0 || t[2] != 0);
            for t in traits {
                t[4] = of.iter().filter(|x| t[0] == x.0).map(|x| json!([x.1, x.2])).collect();
            }
        }
        out["home_lasting"] = seen;
        use crate::shown::Kind;
        let mut not = vec!["stack"];
        for (kind, name) in [(Kind::Quests, "quests"), (Kind::Instruments, "charms"), (Kind::TwistedFate, "shop")] {
            if !self.told_of_others.has(kind) {
                not.push(name);
            }
        }
        Env::untell(&mut out, &not);
        out
    }

    pub(crate) fn parts_seen(&self) -> &Recipes {
        &self.recipes
    }

    pub(crate) fn offer_of(&mut self, p: usize) -> &mut Vec<(Option<crate::value::ObjRef>, i64)> {
        &mut self.hooks.augments.players[p].offer
    }

    /// What the first slot of player p's augment offer could show, by the offer's own filters (staged.rs could_be_offered).
    pub(crate) fn could_give(&mut self, p: usize, r: &Round) -> Vec<Name> {
        self.hooks.augments.could_give(&mut self.m, p, 0, r, &self.hooks.charms).iter().map(|d| d.name).collect()
    }

    pub(crate) fn army_world(&self, p: usize) -> Option<Rc<crate::charms_match::ArmyWorld>> {
        self.hooks.charms.players.get(p).and_then(|h| h.0.aw.borrow().clone())
    }

    /// The match with what drives it, for staging (staged.rs).
    pub(crate) fn parts(&mut self) -> (&mut Match, &crate::charms_match::EngineCharms, &tft_match::shop::Recipes) {
        (&mut self.m, &self.hooks.charms, &self.recipes)
    }

    /// A fight that is none of the match's: two players' boards as they stand (or one against a round's monsters), with their augments
    /// and what their traits gathered so far, on random numbers of its own, in a world of its own. The match stays as it is.
    pub fn other_fight(&mut self, by: &mut EngineFight, rand: Box<dyn Rand>, home: usize, away: Option<usize>, round: &Round, charms: [&[Name]; 2]) -> tft_match::frame::FightResult {
        let aug = [self.augments_seen(home), away.map(|a| self.augments_seen(a)).unwrap_or_default()];
        by.overrides.clone_from(&self.hooks.fights.overrides);
        let saved = std::mem::replace(&mut self.m.rand, rand);
        by.nothing_back = true;
        let result = by.fight_carried(&mut self.m, home, away, round, charms[0], charms[1], &aug[0], &aug[1], false, Some(&self.hooks.charms));
        self.m.rand = saved;
        result
    }

    /// The instruments both sides of a fight tried outside the match bring (the home side's first), as player `p` may know them: his own, and the
    /// other's where they are told (shown.rs Kind::Instruments).
    pub fn charms_known(&self, p: usize, home: usize, away: usize) -> [Vec<Name>; 2] {
        [home, away].map(|q| if q == p || self.told_of_others.has(crate::shown::Kind::Instruments) { self.charms_bought(q) } else { Vec::new() })
    }

    /// other_fight between two players with player `who`'s units standing on these hexes for that fight alone (units of his
    /// board, no two on one hex). They stand where they stood when it is over.
    #[allow(clippy::too_many_arguments)]
    pub fn other_fight_placed(&mut self, by: &mut EngineFight, rand: Box<dyn Rand>, home: usize, away: usize, round: &Round, charms: [&[Name]; 2], who: usize, at: &[(UnitId, usize)]) -> tft_match::frame::FightResult {
        let units = &mut self.m.players[who].shop.army.units;
        let stood: Vec<_> = at.iter().map(|&(u, h)| units[u].coord.replace(hex_coord(h))).collect();
        let result = self.other_fight(by, rand, home, Some(away), round, charms);
        let units = &mut self.m.players[who].shop.army.units;
        for (&(u, _), c) in at.iter().zip(stood) {
            units[u].coord = c;
        }
        result
    }

    /// A check of other_fight: every fight of the match between two armies is tried `n` times outside it as it begins
    /// (EngineFight::twins). The match itself goes on the same.
    pub fn try_fights_outside(&mut self, n: usize) {
        self.hooks.fights.twins = n;
    }

    /// What the copies had otherwise than the match's own actors since the last call (the fight's host, carry.rs differences), and how many such
    /// fights there were in how many seconds.
    pub fn take_outside_notes(&mut self) -> (Vec<(usize, [String; 4])>, (u64, f64)) {
        (std::mem::take(&mut self.hooks.fights.twin_notes), std::mem::take(&mut self.hooks.fights.twin_seconds))
    }

    pub fn take_fights(&mut self) -> Vec<J> {
        std::mem::take(&mut self.hooks.fights.fights_log)
    }

    /// The match's loot by stage, as drawn at its start (a read-out for checks): the orbs still owed to player 0.
    pub fn loot_lists(&self) -> Vec<Vec<String>> {
        self.hooks.loot.as_ref().map_or(Vec::new(), |l| l.players[0].remaining.iter().map(|s| s.iter().map(|o| o.name.as_str().to_owned()).collect()).collect())
    }

    /// What the loot gave so far, by kind (and what it could not give yet).
    pub fn loot_stats(&self) -> Vec<(String, f64)> {
        self.hooks.loot.as_ref().map(|l| l.stats.iter().map(|(k, v)| (k.clone(), *v)).collect()).unwrap_or_default()
    }

    /// How many items and consumables the loot put on player p's item bench so far.
    pub fn loot_items(&self, p: usize) -> f64 {
        self.hooks.loot.as_ref().map_or(0.0, |l| l.items_given[p])
    }

    /// A read-out for the checks: anvils granted and opened, armory offers taken, timeouts, by kind (what an offer gave
    /// is counted with the scripts' grants: charm_stats' "items granted" ..., script_items).
    pub fn armory_stats(&self) -> Vec<(String, f64)> {
        self.charm_stats().into_iter().filter(|(k, _)| k.starts_with("anvils ") || k.starts_with("armory ")).collect()
    }

    /// What the army worlds' scripts (charms bought, augments picked) handed out so far, by kind (charms_match.rs
    /// take: "items granted", "champions granted", "gold handed out" ...).
    pub fn charm_stats(&self) -> Vec<(String, f64)> {
        let shared = &self.hooks.charms.shared;
        let mut out: Vec<(String, f64)> = shared.stats.borrow().iter().map(|(k, v)| (k.clone(), *v)).collect();
        let lost = shared.world.part::<crate::natives_shop::Nobodys>("asked in nobody's name").0.get();
        if lost > 0 {
            out.push(("calls in nobody's name".into(), lost as f64));
        }
        out
    }

    /// How many items the army world's scripts (charms, augments) put on player p's item bench so far.
    pub fn script_items(&self, p: usize) -> f64 {
        self.hooks.charms.players[p].0.items_given.get()
    }

    /// The match's one world (its scripts, armies and fights).
    pub fn match_world(&self) -> &Rc<World> {
        &self.hooks.charms.shared.world
    }

    /// The clock of the match's one world (seconds its scripts ran so far): it moves only when time passes for
    /// every player (EngineCharms::run_all).
    pub fn world_clock(&self) -> f64 {
        self.hooks.charms.shared.world.now.get()
    }

    /// The traits player p's army counts units for in the match's world: (trait, its kept actor's TraitCount) where
    /// that is not 0. Empty once the player is out and its units left (frame.rs eliminate).
    pub fn trait_counts(&self, p: usize) -> Vec<(String, i64)> {
        let Some(aw) = self.hooks.charms.players[p].0.aw.borrow().clone() else { return Vec::new() };
        let mut out: Vec<(String, i64)> = Vec::new();
        for (name, a) in aw.traits.actors.borrow().iter() {
            let count = a.props().get(&crate::n!("TraitCount")).map_or(0, |v| v.i());
            if count != 0 {
                out.push((name.as_str().to_string(), count));
            }
        }
        out.sort();
        out
    }

    /// What the scripts of the match's world handed out and no player took yet (natives_shop.rs Grants), leaving
    /// out what is for an army out of the match (nobody takes that). 0 after every step: time passes for every
    /// player at once, and each takes what its scripts handed out in it (EngineCharms::run_all).
    pub fn grants_waiting(&self) -> usize {
        let w = &self.hooks.charms.shared.world;
        let out: Vec<crate::value::ObjRef> = (0..self.m.players.len())
            .filter(|&p| self.m.players[p].eliminated)
            .filter_map(|p| self.hooks.charms.players[p].0.aw.borrow().as_ref().map(|aw| aw.army.clone()))
            .collect();
        let gp = w.part::<crate::natives_shop::Grants>("grants");
        let n = gp.0.borrow().iter().filter(|g| g.get(crate::n!("army")).as_obj().map_or(true, |a| !out.iter().any(|o| Rc::ptr_eq(o, a)))).count();
        n
    }

    /// From now on the scripts' orbs are held, not opened (CharmShared::hold_loot).
    pub fn hold_script_loot(&self) {
        self.hooks.charms.shared.hold_loot.set(true);
    }

    /// The scripts' orbs held so far (CharmShared::loot_held).
    pub fn loot_held(&self) -> Vec<crate::charms_match::HeldLoot> {
        self.hooks.charms.shared.loot_held.borrow().clone()
    }

    /// The grants waiting in the match's world, each with the player whose army it is for (told by the army's pointer: every
    /// player's army world names its army alike) and the grant as text, for looking into what grants_waiting counts.
    pub fn grants_waiting_text(&self) -> Vec<(Option<usize>, String)> {
        let w = &self.hooks.charms.shared.world;
        let armies: Vec<Option<crate::value::ObjRef>> =
            (0..self.m.players.len()).map(|p| self.hooks.charms.players[p].0.aw.borrow().as_ref().map(|aw| aw.army.clone())).collect();
        let gp = w.part::<crate::natives_shop::Grants>("grants");
        let out = gp
            .0
            .borrow()
            .iter()
            .map(|g| {
                let p = g.get(crate::n!("army")).as_obj().and_then(|a| armies.iter().position(|o| o.as_ref().is_some_and(|o| Rc::ptr_eq(o, a))));
                (p, crate::py::pstr(g))
            })
            .collect();
        out
    }

    /// What the augment offers did so far, by kind.
    pub fn augment_stats(&self) -> Vec<(String, i64)> {
        self.hooks.augments.stats.iter().map(|(k, v)| (k.clone(), *v)).collect()
    }

    /// A player's augment offer: each slot's augment (its data) and re-rolls left; empty when none is open.
    pub fn augment_slots(&self, p: usize) -> Vec<(Option<crate::value::ObjRef>, i64)> {
        self.hooks.augments.players[p].offer.clone()
    }

    /// The places of the player's item bench, each by the first entry of the list that lies in it: place i is what Equip(i, _) names.
    pub fn item_places(&self, p: usize) -> Vec<usize> {
        tft_match::shop::item_places(&self.m.players[p].shop.army.item_bench, &self.recipes.stack)
    }

    /// The place an entry of the player's item-bench list lies in.
    pub fn item_place(&self, p: usize, entry: usize) -> Option<usize> {
        let bench = &self.m.players[p].shop.army.item_bench;
        let i = *bench.get(entry)?;
        let places = self.item_places(p);
        // (the last place of its kind that begins at it or before it)
        places.iter().rposition(|&k| k <= entry && bench[k] == i)
    }

    /// The augments a player's army holds, in the order picked.
    pub fn augments_held(&self, p: usize) -> Vec<Name> {
        self.hooks.augments.held(p)
    }

    /// Staging and tests: a table filter of the class (its class defaults) added to every augment roll of the match,
    /// as an encounter's filters are (MatchAugments::add_filters).
    pub fn add_augment_filter(&mut self, class: &str) {
        let cls = Name::new(class);
        let flt = self.scratch.make_obj(cls, Name::new(&format!("{class}_staged")), self.image.class_defaults(cls), None);
        self.hooks.augments.add_filters(vec![crate::value::Value::Obj(flt)]);
    }

    /// Staging and tests: the named augment granted to the player as a pick's would be (MatchAugments::grant: its
    /// tag filters, its actor and scripts); false when no augment data has that name.
    pub fn grant_augment(&mut self, p: usize, name: &str) -> bool {
        let Some(d) = crate::augments::find_augment_in(&self.image, Name::new(name)) else { return false };
        self.hooks.augments.grant(&mut self.m, p, &d, &self.hooks.charms);
        true
    }

    /// A player's loot item pool (item, Count), as the loot keeps it (TFTLootItemPoolRoundModifier adds to it).
    pub fn loot_pool(&self, p: usize) -> Vec<(String, i64)> {
        self.hooks.loot.as_ref().map(|l| l.players[p].pool.iter().map(|e| (e.item.name.as_str().to_owned(), e.count)).collect()).unwrap_or_default()
    }

    /// The carousel's grants told to the players' army worlds (charms_match.rs carousel_granted: Pandora's Items).
    fn carousel_granted(&mut self, granted: &[(usize, Name, Option<Name>)]) {
        for &(p, _champion, item) in granted {
            self.hooks.charms.carousel_granted(&mut self.m, p, item);
        }
    }

    /// The carousel round under way, if any (its units, who took which, the release groups).
    pub fn carousel(&self) -> Option<&crate::carousel::CarouselRound> {
        self.on_carousel.as_ref()
    }

    /// The charms player p's army holds (bought this match, in order; its fights have them).
    pub fn charms_bought(&self, p: usize) -> Vec<Name> {
        self.hooks.charms.players[p].0.man.bought.borrow().clone()
    }

    /// The trait numbers player p's kept trait actors hold in the match's world that are not 0 (traits.rs numbers_of: trait,
    /// number or b.number for its base, value), sorted: what the player's fights gathered there (engine_match.rs fight_round).
    /// Part of a saved position.
    pub fn trait_numbers(&self, p: usize) -> Vec<(String, String, f64)> {
        let Some(aw) = self.hooks.charms.players[p].0.aw.borrow().clone() else { return Vec::new() };
        let mut out = Vec::new();
        if let J::Object(traits) = crate::traits::numbers_of(&aw.traits) {
            for (name, numbers) in &traits {
                for (k, v) in numbers.as_object().into_iter().flatten() {
                    let v = v.as_f64().unwrap_or(0.0);
                    if v != 0.0 {
                        out.push((name.clone(), k.clone(), v));
                    }
                }
            }
        }
        out.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        out
    }

    /// How many trait numbers other than 0 the fights played so far wrote into the match's world (EngineFight::last_traits).
    pub fn fight_writes(&self) -> usize {
        self.hooks.writes
    }

    /// The wall-clock seconds the match's fights took so far (EngineFight's stats).
    pub fn fight_seconds(&self) -> f64 {
        self.hooks.fights.stats.seconds
    }

    /// What player p's army world's scripts changed on the player so far (charms_match.rs Ledger).
    pub fn ledger(&self, p: usize) -> crate::charms_match::Ledger {
        self.hooks.charms.players[p].0.ledger.borrow().clone()
    }

    /// The augment offers' whole state (tiers, every player's offer, offered and held augments, tag instances), for checks.
    pub fn augments_state(&self) -> J {
        self.hooks.augments.state()
    }

    /// Rounds are played until a planning phase waits for a player (or the match is over).
    fn advance(&mut self) {
        loop {
            self.keep_fielded();
            if self.m.over {
                self.round = None;
                return;
            }
            // (an encounter's anvils are put on the benches at 1-1 by tft-match encounters.rs itself: Army.armory_keys)
            let (ri, r) = self.m.begin_round(&mut self.hooks);
            if let Some(l) = self.hooks.loot.as_mut() {
                // the match's own round list: an encounter may have replaced rounds (Rules::replace_round)
                l.round_begins(&self.m.rules.rounds, &r);
                // a planning begins: what found no room waits in its orb on the player's board, opened again
                if r.planning && !l.leave {
                    for p in self.m.alive() {
                        l.try_kept(&mut self.m, p, Some(&self.hooks.charms));
                    }
                }
            }
            // the planning phase's free rolls: every player sees its new shop (its luck sums, luck.rs LuckSeen), before he
            // collects what lies: a champion out of an orb was still in the pool as the shop was rolled
            self.look_at_shops(None);
            if r.planning {
                for p in self.m.alive() {
                    self.collect(p);
                }
            }
            if r.kind == "Carousel" {
                // the carousel (carousel.rs): the living players pick in the release order, one decision each
                // each player's custom release rule, from its army world (carousel_events.rs: Young and Wild and
                // Free, Hard Bargain); a DoNotRelease player has no decision (carousel.rs deciders)
                let rules: Vec<(usize, i64)> = (0..self.m.players.len()).map(|p| (p, self.hooks.charms.carousel_rule(p))).filter(|x| x.1 != 0).collect();
                let c = self.carousel.start(&self.m, &r, &rules);
                self.order = c.deciders();
                self.at = 0;
                self.phase = 2;
                self.seats = vec![Seat { woke: Some(Moment::Choice), ..Seat::at(self.world_clock()) }; self.order.len()];
                if !self.order.is_empty() {
                    self.order.iter().for_each(|&p| self.woken[p] += 1);
                    self.carousel_zero = self.world_clock();
                    self.on_carousel = Some(c);
                    self.round = Some((ri, r));
                    return;
                }
                let granted = self.carousel.finish(&mut self.m, c);
                self.carousel_granted(&granted);
            }
            if r.planning {
                self.phase = PLANNING;
                self.zero = self.world_clock();
                self.shared.planning_from.set(Some(self.zero));
                self.pairs.clear();
                // (an action begun as the last round ended goes on into this planning)
                let busy = |p: usize| self.order.iter().position(|&q| q == p).and_then(|i| self.seats.get(i)).map_or(self.zero, |s| s.clock.max(self.zero));
                let order = self.m.alive();
                self.seats = order.iter().map(|&p| Seat::at(busy(p))).collect();
                self.order = order;
                self.at = 0;
                if !self.order.is_empty() {
                    self.order.iter().for_each(|&p| self.woken[p] += 1);
                    self.round = Some((ri, r));
                    if self.next_turn() {
                        return;
                    }
                    let (ri, r) = self.round.take().unwrap();
                    self.round_over(ri, r);
                    continue;
                }
            }
            self.round_over(ri, r);
        }
    }

    /// The players act on one clock, the match's world's, through the planning and the phases after it. The next to act is, of
    /// those awake, the one with the earliest clock (ties in the players' order), and the world runs up to that moment first,
    /// so every script timer due by then has fired whoever acts, and the fights stand where they stand then. Who waits is woken
    /// by his moment, or by what reaches him before it (Sleep, wake_the_noticing). A phase ends by the world's clock alone
    /// (none ends early because every player is ready). False: the round is over.
    fn next_turn(&mut self) -> bool {
        loop {
            let next = (0..self.order.len())
                .filter(|&i| !self.m.players[self.order[i]].eliminated)
                .map(|i| (i, self.seats[i].asleep.as_ref().map_or(self.seats[i].clock, |s| s.wake)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .filter(|x| x.1.is_finite());
            let ran = self.run_to(next.map_or(f64::INFINITY, |x| x.1));
            self.hooks.charms.copies_return(&mut self.m);
            match ran {
                Ran::There => {
                    let i = next.expect("a time asked for is somebody's").0;
                    if self.m.players[self.order[i]].eliminated {
                        continue; // (he fell while the world ran up to his time)
                    }
                    self.wake(i, Some(Moment::FinalScout)); // (the one moment that is a time)
                    self.at = i;
                    if self.phase == FIGHTS {
                        // (what the fight gave or took from anybody so far is written now, for all to see: Pyramid Scheme's
                        // gold, say, does not wait for that player's next turn)
                        for q in self.m.alive() {
                            self.hooks.charms.take_player(&mut self.m, q);
                        }
                        self.look_at_shops(None);
                    }
                    return true;
                }
                Ran::Stopped if self.phase == PLANNING => {
                    self.after_the_world_ran();
                    self.wake_the_noticing();
                }
                Ran::Stopped => {}
                Ran::Over => {
                    if !self.next_phase() {
                        return false;
                    }
                }
            }
        }
    }

    /// The world runs to its time `to`, inside the phase the round stands in.
    fn run_to(&mut self, to: f64) -> Ran {
        match self.phase {
            PLANNING => {
                let length = self.planning_end() - self.m.now;
                let (_, stopped) = self.hooks.charms.planning_to(&mut self.m, to - self.zero);
                match stopped {
                    true => Ran::Stopped,
                    false if to - self.zero < length - HALF_A_FRAME => Ran::There,
                    false => Ran::Over,
                }
            }
            FIGHTS => {
                let Some(f) = self.under.as_mut() else { return Ran::Over };
                let mut over = f.ended();
                loop {
                    let f = self.under.as_mut().unwrap();
                    if self.shared.world.now.get() >= to - HALF_A_FRAME {
                        return Ran::There;
                    }
                    if !self.hooks.fights.fight_frame(&mut self.m, &self.hooks.charms, f) {
                        return Ran::Over;
                    }
                    let ended = f.ended() != std::mem::replace(&mut over, f.ended());
                    self.frame_told();
                    if ended {
                        self.keep_reports();
                    }
                    self.hooks.augments.open_waiting(&mut self.m, &self.hooks.charms); // (an armory ended in this frame)
                    if (ended && self.wake_whose(|e, p| e.fight_over(p), Moment::FightEnd)) | self.wake_for_choices() {
                        return Ran::Stopped;
                    }
                }
            }
            _ if !to.is_finite() => Ran::Over, // (nobody acts: the next phase's entry runs what is left)
            _ => {
                self.hooks.charms.phase_runs_to(&mut self.m, to);
                self.hooks.augments.open_waiting(&mut self.m, &self.hooks.charms);
                if self.wake_for_choices() {
                    Ran::Stopped
                } else if to < self.shared.world.phase_end.get() - HALF_A_FRAME {
                    Ran::There
                } else {
                    Ran::Over
                }
            }
        }
    }

    /// The phase is over: the round enters its next one, and who waited for that is awake. False: that was the last.
    fn next_phase(&mut self) -> bool {
        let r = self.round.as_ref().expect("a round is on").1.clone();
        self.shared.world.timers_done.set(true); // (the round's own tick comes after the timers')
        if self.phase == PLANNING {
            self.m.planning_ends(&mut self.hooks, &r);
            self.pairs = self.m.draw_fights(&mut self.hooks, &r);
        } else if self.phase == FIGHTS {
            let results = match self.under.take() {
                Some(f) => {
                    let results = self.hooks.fights.finish_fights(&mut self.m, &self.hooks.charms, f);
                    self.fights_told();
                    self.hooks.fought(&mut self.m, &self.pairs);
                    Some(results)
                }
                None => self.results.take(),
            };
            self.m.settle_fights(&mut self.hooks, self.pairs.clone(), results, &r);
        }
        let ahead = self.m.phases_between(&r, self.phase + 1, u32::MAX);
        let Some(&phase) = ahead.first() else { return false };
        if phase == FIGHTS {
            match self.under.as_mut() {
                Some(f) => self.hooks.fights.start_fights(&mut self.m, &self.hooks.charms, f),
                // (nobody fights)
                None => self.results = self.hooks.fight_round(&mut self.m, &self.pairs, &r),
            }
        } else {
            self.m.next_phase(&mut self.hooks, phase, &r);
        }
        self.phase = phase;
        match phase {
            7 if r.matchmade => {
                self.wake_whose(|_, _| true, Moment::OpponentShown);
            }
            8 => {
                self.m.combat_begins(&mut self.hooks, &self.pairs, &r);
                if !self.pairs.is_empty() {
                    let (charms, augments) = self.hooks.held(&self.m);
                    self.under = Some(self.hooks.fights.deploy(&mut self.m, &self.pairs, &r, &charms, &augments, &self.hooks.charms));
                }
            }
            FIGHTS => {
                self.wake_whose(|_, _| true, Moment::FightStart);
            }
            _ => {}
        }
        if ahead.len() == 1 {
            self.m.eliminations(&mut self.hooks, &r);
            if self.m.over {
                return false;
            }
        }
        self.wake_whose(|e, p| e.fight_over(p), Moment::FightEnd);
        self.wake_for_choices();
        true
    }

    /// The choice before a player: is an augment offer open, and which armory (its handle, 0: none).
    fn choice(&self, p: usize) -> (bool, i64) {
        (self.hooks.augments.is_open(p), self.hooks.charms.open_armory(p))
    }

    /// He is awake from now on (or from the end of what he was doing).
    fn wake(&mut self, i: usize, by: Option<Moment>) {
        if let Some(s) = self.seats[i].asleep.take() {
            // (a timed moment is its time, not the frame before it in which the world stands)
            let now = if s.wake.is_finite() && by == Some(Moment::FinalScout) { s.wake } else { self.world_clock() };
            self.seats[i].woke = by;
            self.seats[i].clock = self.seats[i].clock.max(now);
            self.woken[self.order[i]] += 1;
        }
    }

    /// Those who wait and have a new choice before them are woken (a CHOICE always wakes). True: somebody was.
    fn wake_for_choices(&mut self) -> bool {
        self.wake_who(Moment::Choice, |e, s, p| {
            let now = e.choice(p);
            now != s.choice && now != (false, 0)
        })
    }

    fn wake_whose(&mut self, comes: impl Fn(&Env, usize) -> bool, moment: Moment) -> bool {
        self.wake_who(moment, |e, s, p| s.until == moment && comes(e, p))
    }

    fn wake_who(&mut self, by: Moment, test: impl Fn(&Env, &Sleep, usize) -> bool) -> bool {
        let mut any = false;
        for i in 0..self.order.len() {
            let p = self.order[i];
            if !self.m.players[p].eliminated && self.seats[i].asleep.as_ref().is_some_and(|s| test(self, s, p)) {
                self.wake(i, Some(by));
                any = true;
            }
        }
        any
    }

    /// Something reached a player in the planning (a script's gift, a visitor's loot, an armory: EngineCharms::noticed): who waits
    /// and sees something new on his side is awake, but for one who waits for a choice and got none.
    fn wake_the_noticing(&mut self) {
        self.wake_for_choices();
        for i in 0..self.order.len() {
            let p = self.order[i];
            let saw = self.seats[i].asleep.as_ref().filter(|s| s.until != Moment::Choice).map(|s| s.noticed);
            if saw.is_some_and(|saw| self.hooks.charms.noticed(&mut self.m, p) != saw) {
                self.wake(i, None);
            }
        }
    }

    /// What the match does after its world's scripts ran: offers that waited, augments they granted, places freed on a bench,
    /// the loot that can be collected now, and every player's look at its shop.
    fn after_the_world_ran(&mut self) {
        self.settle_benches();
        self.look_at_shops(None); // (before the loot, as at the planning's start)
        let alive = self.m.alive();
        if alive.into_iter().fold(false, |any, q| self.collect(q) || any) {
            self.settle_benches();
            self.look_at_shops(None);
        }
    }

    fn settle_benches(&mut self) {
        self.hooks.augments.open_waiting(&mut self.m, &self.hooks.charms); // (an armory's own timer ran out in that time)
        self.hooks.augments.serve_grants(&mut self.m, &self.hooks.charms);
        for q in self.m.alive() {
            if self.m.overflow_to_bench(q) {
                self.hooks.charms.follow(&mut self.m, q);
            }
        }
    }

    pub fn done(&self) -> bool {
        self.m.over
    }

    /// The player whose decision is awaited (None when the match is over).
    pub fn acting(&self) -> Option<usize> {
        self.round.as_ref().map(|_| self.order[self.at])
    }

    /// The unit at a spot of a player's army.
    pub fn unit_at(&self, p: usize, spot: usize) -> Option<UnitId> {
        let a = &self.m.players[p].shop.army;
        if spot < BENCH_SPOTS {
            a.bench.get(spot).copied()
        } else {
            let c = hex_coord(spot - BENCH_SPOTS);
            a.board.iter().copied().find(|&u| a.units[u].coord == Some(c))
        }
    }

    /// The moment the acting player's next re-roll would happen (what its cooldown is measured against; the clock's rules stand
    /// above Action): the player's clock, or the first moment the shop's cooldown allows if that is later (the shop's own f32
    /// sum, as Shop::can_reroll compares it, so a re-roll at it passes; on the frames' grid, so the first of them that is late
    /// enough).
    pub fn clock(&self) -> f64 {
        let mine = self.seats.get(self.at).map_or(self.m.now, |s| self.m.now + s.clock - self.zero);
        let Some(p) = self.acting() else { return mine };
        let shop = &self.m.players[p].shop;
        let ready = ((shop.last_reroll_time as f32) + (self.m.data.reroll_cooldown as f32)) as f64;
        if mine >= ready { mine } else { self.m.now + ((ready - self.m.now) * 30.0 - 1e-6).ceil() / 30.0 }
    }

    /// Can the acting player still do this before the planning ends (what the planning alone allows)?
    pub(crate) fn fits_the_planning(&self, a: Action) -> bool {
        let s = &self.seats[self.at];
        self.phase == PLANNING && s.clock + self.times.seconds(a, !s.acted) <= self.zero + self.planning_end() - self.m.now + 1e-6
    }

    /// Does the unit of the player's board stand where an item can be dropped on it: in the fights and after them the dead do not.
    pub(crate) fn stands(&self, p: usize, u: UnitId) -> bool {
        if self.phase < 8 {
            return true;
        }
        let Some(actor) = self.hooks.charms.unit_actor(p, u) else { return false };
        let there = crate::asc::actor_ext(&actor).and_then(|e| e.actor().map(|a| !a.destroyed.get() && !a.left.get())).unwrap_or(false);
        there && crate::asc::asc_of(&actor).is_some_and(|s| s.value(crate::n!("Health")) > 0.0)
    }

    /// Does this action end what the acting player can do to his board this round: a wait in the planning whose moment comes after it?
    pub fn leaves_the_planning(&self, a: usize) -> bool {
        self.phase == PLANNING && matches!(Action::from_id(a), Action::EndTurn | Action::Wait(Moment::OpponentShown | Moment::FightStart | Moment::FightEnd | Moment::Choice))
    }

    /// The moments the acting player can wait for: those still to come in this round, and the next shop and the next choice always.
    fn ahead(&self, p: usize, moment: Moment) -> bool {
        match moment {
            Moment::NextShop | Moment::Choice => true,
            Moment::OpponentShown => self.phase == PLANNING && self.round.as_ref().is_some_and(|(_, r)| r.matchmade),
            Moment::FinalScout => self.phase == PLANNING && self.seats[self.at].clock < self.final_scout(),
            Moment::FightStart => self.phase < FIGHTS,
            Moment::FightEnd => !self.fight_over(p),
        }
    }

    /// When the FINAL_SCOUT of the planning under way comes (the world's seconds; at its start at the earliest).
    fn final_scout(&self) -> f64 {
        self.zero + (self.planning_end() - self.m.now - self.times.final_scout).max(0.0)
    }

    fn charm_price(&self, p: usize, slot: usize) -> Option<f64> {
        let name = self.m.players[p].shop.slot_charm(slot)?;
        Some(self.shared.info(&self.scratch, name).0)
    }

    /// The acting player's legal actions, as a mask over ACTIONS.
    pub fn legal(&self) -> Vec<bool> {
        let mut ok = vec![false; ACTIONS];
        let Some(p) = self.acting() else { return ok };
        ok[END_TURN] = true;
        if let Some(c) = &self.on_carousel {
            // a carousel round: a free unit, or END_TURN: who takes none is given one of those left at the departure
            // (carousel.rs finish)
            // (an orb still lying waits for the next planning)
            for i in c.free() {
                if i < CAROUSEL_SLOTS {
                    ok[CAROUSEL + i] = true;
                }
            }
            return ok;
        }
        if self.steps_left() == 0 {
            return ok;
        }

        let pl = &self.m.players[p];
        let shop = &pl.shop;
        let data = &self.m.data;
        // WAIT_UNTIL: the moments still to come
        for (k, &moment) in MOMENTS.iter().enumerate().skip(1) {
            ok[WAIT + k - 1] = self.ahead(p, moment);
        }
        // (none of the shop's commands asks for the phase: they go on through the fights.) A re-roll at the first moment its
        // cooldown allows
        ok[ROLL] = shop.can_reroll(data, self.clock());
        ok[LEVEL] = shop.can_buy_exp();
        for i in 0..shop.slots.len().min(5) {
            ok[BUY + i] = shop.can_buy_unit(data, i) || (shop.charm_slot_open(i) && self.charm_price(p, i).map_or(false, |c| shop.gold - c >= 0.0));
        }
        let army = &shop.army;
        let places = self.item_places(p);
        let (team, count) = (self.m.team_size(p) as i64, self.m.board_count(p));
        // the board is the player's in the planning alone: after it nobody may take a unit from it or put one on it
        let (planning, moves) = (self.phase == PLANNING, self.fits_the_planning(Action::Place(0, 0)));
        for spot in 0..SPOTS {
            let Some(u) = self.unit_at(p, spot) else { continue };
            let from_bench = spot < BENCH_SPOTS;
            // (no sale while the shop takes no command; never a unit with Shop.CannotBeSold; a unit of the board cannot be
            // dragged to the shop after the planning)
            // (and like every other act of the planning alone it must still fit into it)
            ok[SELL + spot] = (from_bench || self.fits_the_planning(Action::Sell(spot))) && self.m.can_sell(p, u);
            for h in 0..if moves { BOARD_HEXES } else { 0 } {
                // (Match::can_place)
                ok[PLACE + spot * BOARD_HEXES + h] = self.m.can_place_in(p, u, hex_coord(h), team, count);
            }
            if from_bench {
                // (the bench is his in every phase but 0 to 3)
                for s in 0..BENCH_SPOTS {
                    ok[MOVE_BENCH + spot * BENCH_SPOTS + s] = self.m.can_move_on_bench(p, u, s as u32);
                }
            } else {
                ok[BENCH + (spot - BENCH_SPOTS)] = moves && self.m.can_bench(p, u);
                if !planning && !self.stands(p, u) {
                    continue;
                }
            }
            // (no item command asks for the phase; an item put on a fighting unit works at once)
            let actor = self.hooks.charms.unit_actor(p, u);
            for (i, &k) in places.iter().enumerate().take(ITEM_SLOTS) {
                ok[EQUIP + i * SPOTS + spot] = if self.recipes.is_consumable(army.item_bench[k]) {
                    MatchLoot::can_use_consumable(&self.scratch, &self.m, p, u, k, actor.as_ref())
                } else {
                    army.equip_slot(&self.recipes, u, army.item_bench[k]).is_some()
                };
            }
        }
        // two items of the item bench: a recipe makes one of them; else they may trade places (alike they would change
        // nothing). Dropping one on the other combines them where a recipe is, so the trade of such a pair is no gesture of its
        // own
        for j in 1..places.len().min(ITEM_SLOTS) {
            for i in 0..j {
                let made = army.bench_recipe(&self.recipes, places[i], places[j]).is_some();
                ok[COMBINE_ITEMS + item_pair(i, j)] = made;
                ok[SWAP_ITEMS + item_pair(i, j)] = !made && army.item_bench[places[i]] != army.item_bench[places[j]];
            }
        }
        // an anvil held can be opened: a sale of the shop's as any other (none while an augment or an armory is on offer); an
        // offer of the open armory can be taken when its price is covered
        for k in 0..army.armory_keys.len().min(ANVIL_SLOTS) {
            ok[OPEN_ANVIL + k] = shop.open_to_player();
        }
        for c in 0..ARMORY_CHOICES {
            ok[PICK_ARMORY + c] = self.hooks.charms.armory_can_pick(p, c, shop.gold);
        }
        // an open augment offer: any slot taken, a slot with a re-roll left rolled again
        let offer = &self.hooks.augments.players[p].offer;
        for (i, (_, rerolls)) in offer.iter().enumerate().take(AUGMENT_SLOTS) {
            // (the two commands ask no phase: an offer that waited for an armory may open in the fight)
            let fits = |a: Action| self.phase != PLANNING || self.fits_the_planning(a);
            ok[PICK_AUGMENT + i] = fits(Action::PickAugment(i));
            ok[REROLL_AUGMENT + i] = *rerolls > 0 && fits(Action::RerollAugment(i));
        }
        if let Some(mix) = self.hooks.charms.mixer(p) {
            // (in any phase; turns that would change nothing are left out: no point left, a full or an empty channel)
            for c in 0..MIX_CHANNELS {
                ok[MIX + c] = mix[MIX_CHANNELS] >= 1.0 && mix[c] < 10.0;
                ok[MIX + MIX_CHANNELS + c] = mix[c] >= 1.0;
            }
        }
        // the trait's actor is there from the match's start, with no unit of it too; no cost, no limit; in the planning alone
        // (GA_TrueDamage19_SideManager_C's IsPlanningPhase)
        ok[TRAIT_BUTTON] = self.fits_the_planning(Action::TraitButton) && self.hooks.charms.trait_button(p).is_some();
        // the lock, like the shop's other commands: while the shop is open to the player
        ok[LOCK] = shop.open_to_player();
        // the cancel: the button is there while a conversion runs
        ok[CANCEL_CONVERSION] = self.hooks.charms.conversion_to_cancel(p).is_some();
        if self.no_game_faults {
            for u in self.keeps_solo_leveling(p) {
                let Some(h) = army.units[u].coord.map(coord_hex) else { continue };
                ok[BENCH + h] = false;
                for spot in 0..BENCH_SPOTS {
                    ok[PLACE + spot * BOARD_HEXES + h] = false;
                }
            }
        }
        ok
    }

    /// The choices of a player's open armory (none open: empty).
    pub fn armory_choices(&self, p: usize) -> Vec<Name> {
        self.hooks.charms.armory_view(p).map(|a| a.choices).unwrap_or_default()
    }

    /// One decision of the acting player (an action the mask forbids is ignored). Returns what it settled: (player, final
    /// place), once a player's place is known (out of the match, or the match's end).
    pub fn step(&mut self, a: usize) -> Vec<(usize, f64)> {
        if self.act(a) { self.pass() } else { Vec::new() }
    }

    /// The first half of a step: the decision is carried out, no time passes. False: the mask forbids it.
    pub(crate) fn act(&mut self, a: usize) -> bool {
        let Some(p) = self.acting() else { return false };
        // an action the mask forbids does nothing at all (it is not counted or kept either)
        if a >= ACTIONS || !self.legal()[a] {
            return false;
        }
        self.actions.push(a as u16);
        let action = Action::from_id(a);
        if self.on_carousel.is_some() {
            // a carousel round: one decision a player, a pick or END_TURN (no pick)
            if let (Action::Carousel(i), Some(c)) = (action, self.on_carousel.as_mut()) {
                c.pick(p, i);
            }
            return true;
        }
        // (a re-roll that waits for the shop's cooldown: the world runs on until then, so that the new units are made at that time)
        if action == Action::Roll && self.phase == PLANNING {
            let to = self.zero + self.clock() - self.m.now + 1e-6;
            while matches!(self.run_to(to), Ran::Stopped) {
                self.after_the_world_ran();
                self.wake_the_noticing();
            }
        }
        // (an order comes in at the head of a frame, before that frame's timers: what it sets waits for them and counts from
        // there, one frame later than the world's time it stands under)
        self.shared.world.timers_done.set(false);
        let reach = (self.phase >= 8).then(|| self.hooks.charms.others_in_reach(&mut self.m, p));
        self.hooks.charms.sync(&mut self.m, p);
        let now = self.clock();
        let mut began = self.seats[self.at].clock;
        // (an item action names a place: here it is the entry of the list that lies first in it)
        let places = if matches!(action, Action::Equip(..) | Action::CombineItems(..) | Action::SwapItems(..)) { self.item_places(p) } else { Vec::new() };
        match action {
            Action::EndTurn | Action::Wait(_) | Action::Surrender => {}
            Action::CombineItems(i, j) => {
                let (i, j) = (places[i], places[j]);
                self.m.players[p].shop.army.combine_on_bench(&self.recipes, i, j);
            }
            Action::SwapItems(i, j) => {
                let (i, j) = (places[i], places[j]);
                self.m.players[p].shop.army.swap_on_item_bench(i, j);
            }
            Action::MoveBench(k, s) => {
                let army = &mut self.m.players[p].shop.army;
                let there = army.bench_at(s as u32);
                if let Some(u) = army.bench.get(k).copied().filter(|&u| army.move_on_bench(u, s as u32)) {
                    let moved: Vec<UnitId> = [Some(u), there].into_iter().flatten().collect();
                    self.hooks.charms.bench_moved(&mut self.m, p, &moved);
                }
            }
            Action::OpenAnvil(k) => {
                let r = self.round.as_ref().map(|(_, r)| r.clone());
                if let Some(r) = r {
                    self.hooks.charms.open_anvil(&mut self.m, p, &r, k);
                }
            }
            Action::PickArmory(c) => {
                self.hooks.charms.pick_armory(&mut self.m, p, c);
            }
            Action::TraitButton => {
                self.hooks.charms.click_trait_button(&mut self.m, p);
            }

            Action::Lock => {
                // (the lock is set to its other value)
                let shop = &mut self.m.players[p].shop;
                shop.set_locked(!shop.locked);
            }
            Action::CancelConversion => {
                self.hooks.charms.cancel_conversion(&mut self.m, p);
            }
            Action::Roll => {
                let rolled = self.m.with_shop(&mut self.hooks, p, |shop, env| shop.try_reroll(env, now));
                if rolled {
                    // (it happened at the first moment the cooldown allowed)
                    began = self.zero + now - self.m.now;
                }
            }
            Action::Level => {
                if self.m.with_shop(&mut self.hooks, p, |shop, env| shop.player_buys_exp(env)) {
                    self.hooks.charms.numbers_and_take(&mut self.m, p);
                }
            }
            Action::Buy(i) => {
                self.m.with_shop(&mut self.hooks, p, |shop, env| {
                    shop.buy(env, i);
                });
            }
            Action::Sell(spot) => {
                if let Some(u) = self.unit_at(p, spot) {
                    self.m.with_shop(&mut self.hooks, p, |shop, env| {
                        shop.player_sells(env, u);
                    });
                }
            }
            Action::Place(spot, h) => self.place(p, spot, h),
            Action::Bench(h) => {
                if let Some(u) = self.unit_at(p, BENCH_SPOTS + h) {
                    self.m.to_bench(p, u);
                }
            }
            Action::Equip(i, spot) => {
                let i = places[i];
                if let Some(u) = self.unit_at(p, spot) {
                    let recipes = self.recipes.clone();
                    let consumable = self.m.players[p].shop.army.item_bench.get(i).map_or(false, |&x| recipes.is_consumable(x));
                    if consumable {
                        let by_script = self.m.players[p].shop.army.item_bench.get(i).and_then(|&x| crate::consumables::info(&self.scratch, x)).is_some_and(|c| c.kind == crate::consumables::Kind::Script);
                        if by_script {
                            self.hooks.charms.use_item(&mut self.m, p, u, i);
                        } else if let Some(l) = self.hooks.loot.as_mut() {
                            let actor = self.hooks.charms.unit_actor(p, u);
                            l.use_consumable(&mut self.m, p, u, i, actor.as_ref());
                        }
                    } else {
                        self.m.players[p].shop.army.equip(&recipes, u, i);
                    }
                }
            }
            Action::PickAugment(i) => {
                self.hooks.augments.select(&mut self.m, p, i, &self.hooks.charms);
            }
            Action::RerollAugment(i) => {
                self.hooks.augments.reroll(&mut self.m, p, i, &self.hooks.charms);
            }
            Action::Carousel(_) => {}
            Action::MixIn(c) => self.hooks.charms.turn_mixer(&mut self.m, p, c, 1.0),
            Action::MixOut(c) => self.hooks.charms.turn_mixer(&mut self.m, p, c, -1.0),
        }
        // an armory ended whose player's augment offer waited for it: the offer is rolled at once
        self.hooks.augments.open_waiting(&mut self.m, &self.hooks.charms);
        // a unit or an anvil left a bench: the units over that team's size take its place (not in the phases 8 to 12)
        for q in self.m.alive() {
            if self.phase >= 8 {
                self.m.players[q].shop.army.bench_left = false;
            } else if self.m.overflow_to_bench(q) && q != p {
                self.hooks.charms.follow(&mut self.m, q);
            }
        }
        // the board as the action left it (a unit placed, benched or swapped, a merge): the army's traits follow
        // (EngineCharms::follow)
        self.hooks.charms.follow(&mut self.m, p);
        self.hooks.augments.serve_grants(&mut self.m, &self.hooks.charms);
        self.hooks.charms.sync(&mut self.m, p);
        if let Some(r) = reach {
            drop(r);
        }
        // what the player's shop showed since its last look (a re-roll, a script's roll): its luck sums
        self.look_at_shops(if action == Action::Roll { Some(p) } else { None });
        // a place the action freed takes what waits for one; after the planning it waits for the round's end (round_over)
        if self.phase == PLANNING && self.collect(p) {
            self.after_the_world_ran();
        }
        let until = match action {
            Action::EndTurn => Some(Moment::NextShop),
            Action::Wait(m) => Some(m),
            _ => None,
        };
        let asleep = until.map(|until| Sleep {
            until,
            noticed: self.hooks.charms.noticed(&mut self.m, p),
            choice: self.choice(p),
            wake: if until == Moment::FinalScout { self.final_scout() } else { f64::INFINITY },
        });
        let cost = self.times.seconds(action, !self.seats[self.at].acted);
        let seat = &mut self.seats[self.at];
        seat.steps += 1;
        if asleep.is_none() {
            seat.acted = true;
            seat.clock = began + cost;
        }
        seat.asleep = asleep;
        true
    }

    /// The other half: time passes until somebody has a decision to take. Returns the places settled by it.
    pub(crate) fn pass(&mut self) -> Vec<(usize, f64)> {
        if self.on_carousel.is_some() {
            self.at += 1;
            if self.at >= self.order.len() {
                let c = self.on_carousel.take().unwrap();
                let granted = self.carousel.finish(&mut self.m, c);
                self.carousel_granted(&granted);
                let (ri, r) = self.round.take().unwrap();
                self.round_over(ri, r);
                self.advance();
            }
            return self.settled();
        }
        if !self.next_turn() {
            let (ri, r) = self.round.take().unwrap();
            self.round_over(ri, r);
            self.advance();
        }
        self.settled()
    }

    /// A unit to a board hex: onto an empty hex it moves (from the bench while the team has room); onto a unit
    /// they change places (a bench unit takes the other's place on the board, the other its place on the bench).
    fn place(&mut self, p: usize, spot: usize, h: usize) {
        let Some(u) = self.unit_at(p, spot) else { return };
        let to = hex_coord(h);
        if !self.m.can_place(p, u, to) {
            return;
        }
        match self.unit_at(p, BENCH_SPOTS + h) {
            None => {
                self.m.place(p, u, to);
            }
            Some(v) if v == u => {}
            Some(v) => {
                self.m.players[p].shop.army.swap_places(u, v);
            }
        }
    }

    /// The players whose final place is known since the last call: (player, place).
    fn settled(&mut self) -> Vec<(usize, f64)> {
        let mut out = Vec::new();
        for p in 0..self.players {
            if !self.rewarded[p] {
                if let Some(place) = self.m.players[p].place {
                    self.rewarded[p] = true;
                    out.push((p, place as f64));
                }
            }
        }
        out
    }

    /// What a player can see: its own shop, army, gold, level, health, streak; every other player's health,
    /// level, gold, board and bench (they can be scouted); the round; every player's past fights ("history": who
    /// fought whom, the result, the damage, the board fielded: shown to every player as the fights are played).
    pub fn observe(&self, p: usize) -> J {
        let f = observe_frame(&self.m, p, &|i| self.charm_price(p, i));
        let others: Vec<J> = f.others.into_iter().map(|(q, mut o)| {
            o["augments"] = json!(self.augments_seen(q).iter().map(|x| x.as_str()).collect::<Vec<_>>());
            o["history"] = self.history_json(q, false);
            let [mut board, bench, mut traits, mut board_more, bench_more] = self.shown_json(q, false);
            if let Some(b) = self.fight_board(q) {
                // he is seen with the board he fights with; "holds": the champions of his own, whose copies are out of the pool
                o["holds"] = o["board"].as_array().into_iter().flatten().map(|u| json!([u[0], u[1]])).collect();
                o["board"] = b.units.iter().map(|(d, l, c, items)| json!([d, l, coord_hex(*c), items.iter().map(|x| x.as_str()).collect::<Vec<_>>()])).collect();
                (board, traits, board_more) = (J::Null, J::Null, J::Null);
            }
            (o["board_stats"], o["bench_stats"], o["traits"], o["board_more"], o["bench_more"]) = (board, bench, traits, board_more, bench_more);
            // True Damage's side and stacks (a board from outside has none, as its traits)
            o["true_damage"] = if self.fight_board(q).is_some() { J::Null } else { self.true_damage_json(q) };
            // the six kinds that have a switch each
            o["side"] = self.side_shown(p, q).to_json();
            // the orbs that lie on its board
            o["orbs"] = json!(self.orbs(q));
            o
        }).collect();
        let r = self.round.as_ref().map(|(_, r)| round_json(r));
        // a carousel round: what stands on it (champion, star, item, who took it) and the release groups
        let carousel = self.on_carousel.as_ref().map(|c| c.observe());
        let s = f.scalars;
        let (mut unlocks, mut quests) = (Vec::new(), Vec::new());
        if let Some(aw) = self.army_shown(p) {
            crate::shown::quests_of(&aw, false, &mut unlocks, &mut quests);
        }
        let names = |v: &[Name]| J::Array(v.iter().map(|x| json!(x.as_str())).collect());
        let [board_stats, bench_stats, traits, board_more, bench_more] = self.shown_json(p, true);
        let mut out = json!({
            // (are the actions that use a fault of the game itself forbidden?)
            "player": p, "round": r, "steps_left": self.steps_left(), "faults_forbidden": self.no_game_faults,
            "gold": s["gold"], "level": s["level"], "exp": s["exp"], "health": s["health"], "win_streak": s["win_streak"],
            "loss_streak": s["loss_streak"], "team_size": s["team_size"], "reroll_cost": s["reroll_cost"],
            "exp_cost": s["exp_cost"], "exp_needed": s["exp_needed"], "shop": f.shop, "board": f.board, "bench": f.bench, "others": others,
            "max_interest": s["max_interest"], "interest": s["interest"],
            "items": f.items,
            "anvils": f.anvils,
            "armory": self.armory_json(p),
            "augments": self.hooks.augments.held(p).iter().map(|x| x.as_str()).collect::<Vec<_>>(),
            "augment_offer": self.hooks.augments.players[p].offer.iter().map(|(d, n)| json!({
                "data": d.as_ref().map(|d| d.name.as_str()),
                "tier": d.as_ref().map(|d| crate::tags::name_of(&d.get_n(crate::n!("Tier"))).as_str().to_owned()),
                "rerolls": n})).collect::<Vec<_>>(),
            // the tier of the augment round being played only (augment_tier_shown: the next rounds' tiers are hidden)
            "augment_tier": self.augment_tier_shown(p).map(|t| t.as_str().to_owned()),
            "encounter": self.m.encounters.as_ref().and_then(|e| e.name.clone()),
            "variation": self.m.variation.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
            "carousel": carousel,
            "history": self.history_json(p, true),
            // the seconds of planning left on its clock (the game's timer), and its shop's luck-protection sums as it works
            // them out from its own shops ([champion, sum] in the order first met: luck.rs LuckSeen)
            "time_left": self.time_left(p),
            // the shop's free re-rolls, as its re-roll button shows them (Shop::free_reroll_counter: 9999 when they have no count)
            "free_rerolls": s["free_rerolls"],
            // its shop's lock
            "shop_locked": s["shop_locked"],
            // ILLBEATS' mixer: its four channels and the points left (null: the trait is not active)
            "mixer": self.hooks.charms.mixer(p),
            // True Damage stands on its win side (its button changes it; null: not known)
            "win_side": self.hooks.charms.win_side(p),
            // its side and what it stacked up, as everybody sees them (shown.rs TrueDamageShown)
            "true_damage": self.true_damage_json(p),
            // Glitter Bomb's points and the augments' counters (shown.rs SideShown)
            "side": self.side_shown(p, p).to_json(),
            // the orbs lying closed on its board; the champions waiting in opened ones for a place (Env::collect)
            "orbs": self.orbs(p), "stuck": self.stuck(p),
            "luck": self.luck_seen[p].sums.iter().map(|(n, s)| json!([n.as_str(), s])).collect::<Vec<_>>(),
        });
        let army = &self.m.players[p].shop.army;
        let new = json!({
            "met": self.met_before(p).into_iter().map(|i| self.entry_json(p, i, true)).collect::<Vec<_>>(),
            "board_stats": board_stats, "bench_stats": bench_stats, "traits": traits,
            // what else a unit shows; what its board counts for the team size; what his army does to the damage he takes; the
            // shop's weights beside the copies left
            "board_more": board_more, "bench_more": bench_more, "board_count": self.m.board_count(p),
            "incoming": [self.m.players[p].incoming_mul, self.m.players[p].incoming_add],
            "shop_factors": self.shop_factors(p).iter().map(|(n, f)| json!([n.as_str(), f])).collect::<Vec<_>>(),
            "bench_free": self.bench_free(p), "bench_slots": bench_slots(&self.m.players[p]), "anvil_slots": self.m.players[p].shop.army.anvil_slots,
            // where the round stands: its phase, the seconds left, what woke him, the opponent once he is shown, is the own fight over
            "now": self.now_shown(p).to_json(),
            // the hexes whose units have fallen in the fight; has he touched something in this planning yet (its first touch takes
            // longer)
            "fallen": army.board.iter().filter(|&&u| !self.stands(p, u)).filter_map(|&u| army.units[u].coord.map(coord_hex)).collect::<Vec<_>>(),
            "touched": self.order.iter().position(|&q| q == p).and_then(|i| self.seats.get(i)).is_some_and(|s| s.acted),
            "unlocks": crate::shown::unlocks_json(&unlocks), "quests": crate::shown::quests_json(&quests),
            "charms": names(&self.charms_bought(p)),
            "seen_augments": names(&self.seen_augments(p).collect::<Vec<_>>()), "seen_items": names(self.seen_items(p)),
            "meta_hidden": self.meta_hidden(p),
        });
        if let (Some(o), J::Object(n)) = (out.as_object_mut(), new) {
            o.extend(n);
        }
        out
    }

    /// Where the round stands for the player (observe "now"). The seconds left are what the game's timer shows: in the planning those
    /// of his own clock, in the fights those to the end the game has set by then (the overtime moves it as it begins).
    pub fn now_shown(&self, p: usize) -> crate::shown::NowShown {
        let w = &self.shared.world;
        let phase = if self.round.is_some() { self.phase } else { 0 };
        crate::shown::NowShown {
            phase,
            left: if phase > PLANNING { (w.phase_end.get() - w.now.get()).max(0.0) } else { self.time_left(p) },
            woke: self.woke_by(p).and_then(|m| MOMENTS.iter().position(|x| *x == m)).map_or(0, |i| i as u32 + 1),
            opponent: self.opponent_shown(p),
            fight_over: self.fight_over(p),
        }
    }

    /// The champions whose weight in the player's shop is not their copies left alone, with the factor (tft-match unlock_modified: one
    /// unlocked and not held yet comes less often the more shops showed it, a contested one the fewer copies are left), on the copies
    /// he can count: those on the boards and benches.
    pub fn shop_factors(&self, p: usize) -> Vec<(Name, f64)> {
        let data = &self.m.data;
        let shop = &self.m.players[p].shop;
        let Some(u) = data.unlock_weights.as_ref() else { return Vec::new() };
        let army = &shop.army;
        let rows = data.rows.iter().filter(|r| !r.modifiers.is_empty()).filter_map(|r| r.data.filter(|d| army.unlockable.contains(d)).map(|d| (r, d)));
        // the copies on all boards and benches of the champions that have to be unlocked, in one pass
        let mut held: Vec<(Name, i64)> = Vec::new();
        for a in self.m.players.iter().map(|q| &q.shop.army) {
            for u in a.board.iter().chain(&a.bench).map(|&x| &a.units[x]).filter(|u| !u.clone && !u.no_pool && army.unlockable.contains(&u.data)) {
                match held.iter_mut().find(|x| x.0 == u.data) {
                    Some(x) => x.1 += u.pool_count,
                    None => held.push((u.data, u.pool_count)),
                }
            }
        }
        rows.filter_map(|(r, d)| {
            let out = held.iter().find(|x| x.0 == d).map_or(0, |x| x.1);
            let f = unlock_modified(&r.modifiers, u, r.tier, r.start, true, army.owned(d), shop.skipped.get(&d).copied().unwrap_or(0), army.unlock_players.get(&d).copied().unwrap_or(0), -out, 1.0);
            (f != 1.0).then_some((d, f))
        }).collect()
    }

    /// The bench places free for a champion (an anvil takes one too).
    pub fn bench_free(&self, p: usize) -> usize {
        let a = &self.m.players[p].shop.army;
        a.bench_room().saturating_sub(a.bench.len())
    }
}

/// The bench spot of each of a player's bench units, in the bench's order.
fn bench_slots(p: &Player) -> Vec<Option<u32>> {
    let a = &p.shop.army;
    a.bench.iter().map(|&u| a.units[u].bench_slot).collect()
}

/// observe()'s "round": the frame round's stage, number, kind and whether it is a player round.
pub fn round_json(r: &Round) -> J {
    json!({"stage": r.stage, "round": r.number, "kind": r.kind, "pvp": r.matchmade})
}

/// What observe() shows that the frame (the match's game state) holds: the player's numbers, shop, board, bench, item bench,
/// armory keys, and every other player's numbers, board and bench ("others" without the augments and history the env adds).
pub struct FrameObs {
    pub scalars: J,
    pub shop: Vec<J>,
    pub board: Vec<J>,
    pub bench: Vec<J>,
    pub items: Vec<String>,
    pub anvils: Vec<String>,
    /// (player, its object)
    pub others: Vec<(usize, J)>,
}

/// A player's board and bench as observe() lists them: board [data, star, hex, items] in the army's board order,
/// bench [data, star, items] in its bench order (the bench slot's order: Army::bench_add).
pub fn units_json(pl: &Player) -> (Vec<J>, Vec<J>) {
    let a = &pl.shop.army;
    let items = |u: UnitId| a.units[u].items.iter().map(|x| x.as_str()).collect::<Vec<_>>();
    let board: Vec<J> = a.board.iter().map(|&u| json!([a.units[u].data.as_str(), a.units[u].level, a.units[u].coord.map(coord_hex), items(u)])).collect();
    let bench: Vec<J> = a.bench.iter().map(|&u| json!([a.units[u].data.as_str(), a.units[u].level, items(u)])).collect();
    (board, bench)
}

/// The frame's part of observe(p); `charm_price(slot)`: a charm slot's price (the env's charm world).
pub fn observe_frame(m: &Match, p: usize, charm_price: &dyn Fn(usize) -> Option<f64>) -> FrameObs {
    let me = &m.players[p];
    let shop = &me.shop;
    let a = &shop.army;
    let slots: Vec<J> = (0..shop.slots.len())
        .map(|i| match shop.slots[i].actor {
            None => J::Null,
            Some(id) => {
                let charm = a.units[id].is_charm;
                let cost = if charm { charm_price(i).unwrap_or(0.0) } else { shop.buy_price(&m.data, i) };
                // the star of the unit in the slot is its actor's level (a script may star a shop unit), not the slot's own
                // level (always 1)
                json!({"data": a.units[id].data.as_str(), "charm": charm, "star": a.units[id].level, "cost": cost})
            }
        })
        .collect();
    let (board, bench) = units_json(me);
    let others: Vec<(usize, J)> = (0..m.players.len())
        .filter(|&q| q != p)
        .map(|q| {
            let o = &m.players[q];
            let (b, n) = units_json(o);
            // its experience and what its next level needs (every player's XP bar is shown in the game)
            (q, json!({"player": q, "health": o.health, "level": o.shop.level, "exp": o.shop.exp, "exp_needed": o.shop.exp_needed(&m.data),
                   "gold": o.shop.gold, "win_streak": o.win_streak,
                   "loss_streak": o.loss_streak, "out": o.eliminated, "place": o.place, "board": b, "bench": n, "bench_slots": bench_slots(o),
                   // its item bench, which scouting shows
                   "items": o.shop.army.item_bench.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
                   "anvils": o.shop.army.armory_keys.iter().map(|x| x.as_str()).collect::<Vec<_>>()}))
        })
        .collect();
    FrameObs {
        scalars: json!({"gold": shop.gold, "level": shop.level, "exp": shop.exp, "health": me.health, "win_streak": me.win_streak,
            "loss_streak": me.loss_streak, "team_size": m.team_size(p), "reroll_cost": shop.current_reroll_cost(),
            "exp_cost": shop.exp_cost, "exp_needed": shop.exp_needed(&m.data), "max_interest": me.max_interest, "interest": m.rules.player_interest(me),
            "free_rerolls": shop.free_reroll_counter(), "shop_locked": shop.locked}),
        shop: slots,
        board,
        bench,
        items: a.item_bench.iter().map(|x| x.as_str().to_string()).collect(),
        anvils: a.armory_keys.iter().map(|x| x.as_str().to_string()).collect(),
        others,
    }
}

/// observe(p)'s schema for a frame alone (no env): the frame's part, the round given, and the env's own keys empty (steps_left
/// 0, no augments, offers, armory, carousel, history, time_left 0, luck empty).
pub fn observe_match(m: &Match, p: usize, round: Option<&Round>) -> J {
    let f = observe_frame(m, p, &|_| None);
    let s = f.scalars;
    let others: Vec<J> = f.others.into_iter().map(|(_, mut o)| {
        o["augments"] = json!([]);
        o["history"] = json!([]);
        o
    }).collect();
    json!({
        "player": p, "round": round.map(round_json), "steps_left": 0,
        "gold": s["gold"], "level": s["level"], "exp": s["exp"], "health": s["health"], "win_streak": s["win_streak"],
        "loss_streak": s["loss_streak"], "team_size": s["team_size"], "reroll_cost": s["reroll_cost"],
        "exp_cost": s["exp_cost"], "exp_needed": s["exp_needed"], "shop": f.shop, "board": f.board, "bench": f.bench, "others": others,
        "max_interest": s["max_interest"], "interest": s["interest"], "items": f.items, "anvils": f.anvils,
        "armory": J::Null, "augments": [], "augment_offer": [], "augment_tier": J::Null,
        "encounter": m.encounters.as_ref().and_then(|e| e.name.clone()), "variation": m.variation.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
        "carousel": J::Null, "history": [],
        "time_left": 0.0, "free_rerolls": s["free_rerolls"], "shop_locked": s["shop_locked"], "luck": [], "mixer": J::Null, "win_side": J::Null, "orbs": 0, "stuck": 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everybody ends his turn until `p` acts in a later round's planning.
    fn next_planning(env: &mut Env, p: usize) -> bool {
        let round = env.planning_round().map(|r| r.index);
        for _ in 0..400 {
            if env.done() {
                return false;
            }
            if env.acting() == Some(p) && env.planning_round().is_some_and(|r| r.planning && Some(r.index) != round) && !env.legal()[PICK_AUGMENT] {
                return true;
            }
            let a = if env.legal()[PICK_AUGMENT] { PICK_AUGMENT } else { END_TURN };
            env.step(a);
        }
        false
    }

    /// An armory of player 0 still open as the first augment round's fights begin; the round played to them, he acting.
    fn an_armory_open_in_the_fight(secs: f64) -> Env {
        use crate::armory::{self, Armory, DEFAULT, FIRST_CHOICE, TAKE_ONE};
        let mut env = Env::with_encounter(&Rc::new(Image::load_default()), &Arc::new(Rules::load_default()), &Arc::new(ShopData::load_default()), 3, 2, None);
        while env.planning_round().is_none_or(|r| (r.stage, r.number) < (1, 4)) {
            env.step(END_TURN);
        }
        let r = env.planning_round().unwrap().clone();
        for p in 0..2 {
            // (two alike that take long to fall, so the fight is on)
            let army = &mut env.m.players[p].shop.army;
            let id = army.spawn(tft_match::shop::Unit::new(Name::new("DA_Sett19")));
            army.units[id].level = 3;
            assert!(army.take(id, &mut env.m.pool));
            if env.m.players[p].shop.army.board.len() as i64 >= env.m.players[p].shop.level as i64 {
                let u = env.m.players[p].shop.army.board[0];
                env.m.to_bench(p, u);
            }
            let free = (0..28).map(|h| (h / 7, h % 7)).find(|&c| env.m.place(p, id, c));
            assert!(free.is_some());
        }
        env.hooks.charms.with_army(&mut env.m, 0, &r, |w, army| {
            let vest = crate::items::find_item(w, &crate::value::Value::Str(Name::new("DA_Component_ChainVest"))).unwrap();
            let a = Armory { data: None, choices: vec![Some(vest)], tables: Vec::new(), timeout: FIRST_CHOICE, take: TAKE_ONE, priority: DEFAULT, costs: vec![0.0], handle: 0, timerless: secs == 0.0, no_loot: false, timeout_secs: secs, by: None };
            armory::of_army(w, army).unwrap().0.borrow_mut().queue(w, a, Vec::new());
        });
        for _ in 0..400 {
            let there = env.phase() == FIGHTS && env.round.as_ref().is_some_and(|(_, r)| r.stage == 2);
            if there && env.acting() == Some(0) {
                return env;
            }
            env.m.players.iter_mut().for_each(|p| p.health = 100.0);
            let a = Action::Wait(Moment::FightStart).id();
            env.step(if env.legal()[a] { a } else { END_TURN });
        }
        panic!("player 0 never acted in the fights of 2-1");
    }

    #[test]
    fn an_offer_that_opens_in_the_fight_is_picked_there() {
        let mut env = an_armory_open_in_the_fight(0.0);
        assert!(env.hooks.augments.players[0].waiting && !env.hooks.augments.is_open(0) && env.legal()[PICK_ARMORY]);
        env.act(PICK_ARMORY);
        assert!(env.hooks.augments.is_open(0), "rolled as the armory ends");
        let ok = env.legal();
        assert!(!ok[LEVEL] && ok[PICK_AUGMENT] && ok[REROLL_AUGMENT], "the shop is shut, the offer can be taken");
        let held = env.augments_held(0).len();
        env.act(PICK_AUGMENT);
        assert_eq!(env.augments_held(0).len(), held + 1);
        assert!(!env.hooks.augments.is_open(0) && env.m.players[0].shop.open_to_player());
        // and it goes on after the fights: its actor is still there in the next planning
        let of_his = |env: &mut Env| {
            let r = env.round.as_ref().unwrap().1.clone();
            let mut live = Vec::new();
            env.hooks.charms.with_army(&mut env.m, 0, &r, |w, army| {
                let board = army.ext_ref().unwrap().actor().unwrap().board().expect("his home board");
                for a in board.augment_actors.borrow().values().flatten() {
                    let ended = a.ext_ref().unwrap().actor().unwrap().destroyed.get();
                    live.push(!ended && w.actors.borrow().iter().any(|x| Rc::ptr_eq(x, a)));
                }
            });
            live
        };
        assert!(next_planning(&mut env, 0));
        let live = of_his(&mut env);
        assert!(live.len() > held && live.iter().all(|&x| x), "his augments' actors after the fights: {live:?}");
    }

    #[test]
    fn an_armory_that_runs_out_in_the_fight_opens_the_offer_there() {
        let mut env = an_armory_open_in_the_fight(0.0);
        let r = env.round.as_ref().unwrap().1.clone();
        // (it ends without a command, as its own timer would end it)
        env.hooks.charms.with_army(&mut env.m, 0, &r, |w, army| {
            let arm = crate::armory::of_army(w, army).unwrap();
            let handle = arm.0.borrow().active.as_ref().unwrap().handle;
            crate::armory::cancel(&arm.0, w, handle, Vec::new());
        });
        assert!(!env.hooks.charms.armory_active(0) && env.hooks.augments.players[0].waiting);
        let to = env.world_clock() + 0.2;
        assert!(!matches!(env.run_to(to), Ran::Over), "the fights go on");
        assert!(env.phase() == FIGHTS && env.hooks.augments.is_open(0));
    }

    /// With too little of the planning left no board unit is benched, moved or sold any more (seconds: action_times.rs).
    #[test]
    fn a_sale_from_the_board_must_fit_the_planning_too() {
        let image = Rc::new(Image::load_default());
        let (mut env, p) = with_a_full_bench(&image, &Arc::new(ShopData::load_default()));
        let h = (0..BOARD_HEXES).find(|&h| env.unit_at(p, BENCH_SPOTS + h).is_some()).unwrap_or_else(|| {
            assert!(env.legal()[PLACE + 24]);
            env.act(PLACE + 24);
            24
        });
        assert!(env.legal()[SELL + BENCH_SPOTS + h]);
        // his clock almost at the planning's end
        env.seats[env.at].clock = env.zero + env.planning_end() - env.m.now - 1e-3;
        assert!(!env.fits_the_planning(Action::Sell(BENCH_SPOTS + h)));
        let ok = env.legal();
        assert_eq!((ok[SELL + BENCH_SPOTS + h], ok[BENCH + h]), (false, false));
    }

    // (Env::act alone: the decision without the time it takes, so the same player goes on)

    /// Player p at 2-1 without an augment, no orb left and nine champions, no two alike, on the bench.
    fn with_a_full_bench(image: &Rc<Image>, data: &Arc<ShopData>) -> (Env, usize) {
        let rules = Arc::new(Rules::load_default());
        let mut env = Env::with_encounter(image, &rules, data, 3, 2, None);
        env.set_augment_offers(false); // (which augment a seed brings, and what it gives, is no part of this)
        while env.planning_round().is_none_or(|r| !r.planning || r.stage < 2) {
            env.step(END_TURN);
        }
        let p = env.acting().unwrap();
        let round = env.planning_round().unwrap().index;
        for _ in 0..4 {
            if env.orbs(p) == 0 && env.acting() == Some(p) {
                break;
            }
            env.step(END_TURN);
        }
        assert_eq!((env.acting(), env.orbs(p), env.stuck(p), env.planning_round().unwrap().index), (Some(p), 0, 0, round));
        // nine champions, no two alike: the bench is full
        for name in ["DA_Elise19", "DA_Gnar19", "DA_Katarina19", "DA_Kayn19", "DA_Kennen19", "DA_Lillia19", "DA_Neeko19", "DA_Olaf19", "DA_Sett19"] {
            if env.m.players[p].shop.army.bench_full() {
                break;
            }
            let mut u = Unit::new(Name::new(name));
            u.set_pool_count(&mut env.m.pool, 1);
            let army = &mut env.m.players[p].shop.army;
            let id = army.spawn(u);
            army.take(id, &mut env.m.pool);
        }
        assert!(env.m.players[p].shop.army.bench_full());
        env.hooks.charms.follow(&mut env.m, p);
        (env, p)
    }

    /// What an orb gives is counted for the round the orb dropped in, not for the one it is opened in.
    #[test]
    fn an_orb_s_item_counts_for_the_round_it_dropped_in() {
        let image = Rc::new(Image::load_default());
        let data = Arc::new(ShopData::load_default());
        let (mut env, p) = with_a_full_bench(&image, &data);
        let named = |n: &str| image.object(*image.raw_order.iter().find(|x| x.as_str().ends_with(&format!(".{n}"))).unwrap()).unwrap();
        let (sword, now) = (named("DA_Component_BFSword"), env.planning_round().unwrap().index as i64);
        let since = env.shared.world.now.get() - 1.0;
        let counted = |e: &Env, round: i64| e.hooks.loot.as_ref().unwrap().players[p].pool.iter().find(|x| x.item.name == sword.name).and_then(|x| x.by_round.get(&round).copied()).unwrap_or(0);
        let before = counted(&env, now);
        env.hooks.loot.as_mut().unwrap().lying[p].push_back(crate::match_loot::LyingOrb { since, round: now - 1, data: named("DA_GiftOrb_Empty"), riders: vec![sword.clone()], loot: None });
        let was = counted(&env, now - 1);
        env.act(LOCK);
        assert_eq!((counted(&env, now - 1), counted(&env, now)), (was + 1, before));
    }

    /// With a full bench the silver orbs stay closed and the champion of another orb stays inside, with nothing paid for him;
    /// each place the player frees takes what waits, the champion inside first, then the silver orbs in the order they fell.
    #[test]
    fn a_full_bench_leaves_the_silver_orbs_closed() {
        let image = Rc::new(Image::load_default());
        let data = Arc::new(ShopData::load_default());
        let (mut env, p) = with_a_full_bench(&image, &data);
        let named = |n: &str| {
            let end = format!(".{n}");
            image.object(*image.raw_order.iter().find(|x| x.as_str().ends_with(&end)).unwrap_or_else(|| panic!("{n}"))).unwrap()
        };
        let mordekaiser = named("DA_Mordekaiser19");
        let since = env.shared.world.now.get() - 1.0;
        for (orb, riders) in [("DA_SilverOrb_Stage12", vec![]), ("DA_GiftOrb_Empty", vec![mordekaiser.clone()]), ("DA_SilverOrb_Stage3+", vec![])] {
            env.hooks.loot.as_mut().unwrap().lying[p].push_back(crate::match_loot::LyingOrb { since, round: 0, data: named(orb), riders, loot: None });
        }
        let lies = |e: &Env| e.hooks.loot.as_ref().unwrap().lying[p].iter().map(|o| o.data.name.as_str().to_string()).collect::<Vec<_>>();
        let holds = |e: &Env| e.m.players[p].shop.army.levels_of(mordekaiser.name).len();
        let paid = |e: &Env| e.loot_stats().iter().any(|(k, _)| k.contains("converted"));
        // any action: the orb that converts nothing is opened, its champion stays inside
        let gold = env.m.players[p].shop.gold;
        env.act(LOCK);
        assert_eq!((lies(&env), env.stuck(p), holds(&env)), (vec!["DA_SilverOrb_Stage12".into(), "DA_SilverOrb_Stage3+".into()], 1, 0));
        let o = env.observe(p);
        assert_eq!((o["orbs"].as_u64(), o["stuck"].as_u64(), env.m.players[p].shop.gold), (Some(2), Some(1), gold));
        // nothing changes while the bench stays full
        env.act(LOCK);
        assert_eq!((env.orbs(p), env.stuck(p), env.m.players[p].shop.gold), (2, 1, gold));
        // the first place is the champion's who waits, not a silver orb's; the sale alone is paid
        let price = env.m.players[p].shop.sell_price(&data, env.unit_at(p, 0).unwrap());
        env.act(SELL);
        assert_eq!((env.orbs(p), env.stuck(p), holds(&env)), (2, 0, 1));
        assert_eq!(env.m.players[p].shop.gold, gold + price);
        assert!(env.m.players[p].shop.army.bench_full() && !paid(&env));
        // the next one is the first silver orb's; the second is opened too only when the first left the place free
        env.act(SELL);
        let left = lies(&env);
        assert!(!left.contains(&"DA_SilverOrb_Stage12".to_string()), "{left:?}");
        assert!(env.m.players[p].shop.army.bench_full() || left.is_empty(), "{left:?}");
        // (the orb of stages 1 and 2 holds two one-cost champions 48 times in 100: the one place it was opened for takes one,
        // the other is paid. The rule asks whether the bench is full, not how many an orb may hold)
        let turned = env.loot_stats().iter().find(|(k, _)| k == "champions converted to gold (no room)").map_or(0.0, |x| x.1);
        assert!(turned <= 1.0, "{:?}", env.loot_stats());
        // one still closed lies on into the next round's planning and after it
        if !left.is_empty() {
            let round = env.planning_round().unwrap().index;
            while env.acting() != Some(p) || env.planning_round().is_none_or(|r| !r.planning || r.index == round) {
                env.step(END_TURN);
            }
            assert!(env.orbs(p) >= 1 || !env.m.players[p].shop.army.bench_full());
        }
    }

    /// The same for a script's orb: its champion stays inside while the bench is full and takes the next place.
    #[test]
    fn a_champion_in_a_scripts_orb_takes_the_next_place() {
        use crate::value::Value;
        let image = Rc::new(Image::load_default());
        let data = Arc::new(ShopData::load_default());
        let (mut env, p) = with_a_full_bench(&image, &data);
        let army = env.hooks.charms.players[p].0.aw.borrow().clone().unwrap().army.clone();
        let mordekaiser = image.object(*image.raw_order.iter().find(|x| x.as_str().ends_with(".DA_Mordekaiser19")).unwrap()).unwrap();
        let w = &env.shared.world;
        let fields = [("what", Value::str("loot")), ("t", Value::Float(w.now.get())), ("army", Value::Obj(army)), ("data", Value::None), ("rewards", Value::new_list(vec![Value::Obj(mordekaiser.clone())]))];
        w.part::<crate::natives_shop::Grants>("grants").0.borrow_mut().push(crate::py::st(&fields));
        env.hooks.charms.take_player(&mut env.m, p);
        let holds = |e: &Env| e.m.players[p].shop.army.levels_of(mordekaiser.name).len();
        assert_eq!((env.stuck(p), holds(&env)), (1, 0));
        env.act(LOCK);
        assert_eq!((env.stuck(p), holds(&env)), (1, 0), "the bench is still full");
        env.act(SELL);
        assert_eq!((env.stuck(p), holds(&env)), (0, 1), "at once, by the sale alone");
    }

    /// A purchase of two copies is one call: a third one that waits in an orb does not come between them.
    #[test]
    fn a_waiting_champion_does_not_come_inside_a_purchase() {
        use crate::value::Value;
        let image = Rc::new(Image::load_default());
        let data = Arc::new(ShopData::load_default());
        let (mut env, p) = with_a_full_bench(&image, &data);
        let elise = image.object(*image.raw_order.iter().find(|x| x.as_str().ends_with(".DA_Elise19")).unwrap()).unwrap();
        let army = env.hooks.charms.players[p].0.aw.borrow().clone().unwrap().army.clone();
        let w = &env.shared.world;
        let fields = [("what", Value::str("loot")), ("t", Value::Float(w.now.get())), ("army", Value::Obj(army)), ("data", Value::None), ("rewards", Value::new_list(vec![Value::Obj(elise.clone())]))];
        w.part::<crate::natives_shop::Grants>("grants").0.borrow_mut().push(crate::py::st(&fields));
        env.hooks.charms.take_player(&mut env.m, p);
        assert_eq!((env.stuck(p), env.m.players[p].shop.army.levels_of(elise.name)), (1, vec![1]), "one on the bench, one waits");
        // two of her in the shop
        for i in 0..2 {
            let mut u = Unit::new(elise.name);
            u.set_pool_count(&mut env.m.pool, 1);
            let id = env.m.players[p].shop.army.spawn(u);
            env.m.players[p].shop.slots[i].actor = Some(id);
        }
        env.m.players[p].shop.gold = 10.0;
        env.hooks.charms.sync(&mut env.m, p);
        assert!(env.legal()[BUY]);
        env.act(BUY);
        let a = &env.m.players[p].shop.army;
        assert_eq!((a.levels_of(elise.name), a.off_grid.len(), env.stuck(p)), (vec![2], 0, 1));
    }

    /// An orb that has just fallen cannot be touched: it is collected 0.75 s later, and its player has the turn again.
    #[test]
    fn an_orb_is_collected_as_soon_as_it_can_be_touched() {
        let image = Rc::new(Image::load_default());
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let mut env = Env::with_encounter(&image, &rules, &data, 3, 2, None);
        env.set_augment_offers(false);
        while env.planning_round().is_none_or(|r| !r.planning || r.stage < 2) {
            env.step(END_TURN);
        }
        let p = env.acting().unwrap();
        let aw = env.hooks.charms.players[p].0.aw.borrow().clone().unwrap();
        let path = image.raw_order.iter().find(|x| x.as_str().ends_with(".DA_GiftOrb_Empty")).unwrap();
        let gift = image.object(*image.raw_order.iter().find(|x| x.as_str().ends_with(".DA_Component_BFSword")).unwrap()).unwrap();
        let (orb, army) = (image.object(*path).unwrap(), aw.army.clone());
        env.shared.world.set_timer(
            2.0,
            Box::new(move |w| {
                let fields = [("what", crate::value::Value::str("loot")), ("t", crate::value::Value::Float(w.now.get())), ("army", crate::value::Value::Obj(army.clone())), ("data", crate::value::Value::Obj(orb.clone())), ("rewards", crate::value::Value::new_list(vec![crate::value::Value::Obj(gift.clone())]))];
                w.part::<crate::natives_shop::Grants>("grants").0.borrow_mut().push(crate::py::st(&fields));
            }),
            0.0,
        );
        let start = env.shared.world.now.get();
        let bench = env.m.players[p].shop.army.item_bench.len();
        let mut told = Vec::new();
        while env.acting() == Some(p) && env.m.players[p].shop.army.item_bench.len() == bench && told.len() < 6 {
            env.step(END_TURN);
            while env.acting().is_some_and(|q| q != p) {
                env.step(END_TURN);
            }
            told.push((env.shared.world.now.get() - start, env.orbs(p), env.m.players[p].shop.army.item_bench.len() - bench));
        }
        let first = told.iter().find(|x| x.1 == 1).expect("the orb lies first");
        let last = told.last().unwrap();
        assert!((first.0 - 2.0).abs() < 0.1 && last.2 == 1 && (last.0 - first.0 - 0.75).abs() < 0.1, "{told:?}");
    }

    /// No lock while the augment is on offer; after it the button turns the lock round, the next planning finds the same slots
    /// and no lock, and a shop locked and unlocked again is rolled as ever.
    #[test]
    fn a_locked_shop_is_kept_for_the_next_planning() {
        let image = Rc::new(Image::load_default());
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let mut after = Vec::new();
        for presses in [1, 2] {
            let mut env = Env::with_encounter(&image, &rules, &data, 3, 2, None);
            while env.planning_round().is_none_or(|r| !r.planning || r.stage < 2) {
                assert!(env.planning_round().is_none_or(|r| r.shop_open) || !env.legal()[LOCK], "a round whose data shuts the shop");
                env.step(END_TURN);
            }
            assert!(env.legal()[PICK_AUGMENT] && !env.legal()[LOCK], "the augment is on offer");
            let p = env.acting().unwrap();
            env.act(PICK_AUGMENT);
            assert_eq!(env.acting(), Some(p));
            for i in 0..presses {
                assert!(env.legal()[LOCK]);
                assert_eq!(env.observe(p)["shop_locked"], json!(i == 1));
                env.act(LOCK);
            }
            let slots = |e: &Env| (0..5).map(|i| e.m.players[p].shop.slot_unit(i)).collect::<Vec<_>>();
            let (left, rolls, round) = (slots(&env), env.m.players[p].shop.rolls_done, env.planning_round().unwrap().index);
            assert_eq!(env.observe(p)["shop_locked"], json!(presses == 1));
            while env.acting() != Some(p) || env.planning_round().is_none_or(|r| !r.planning || r.index == round) {
                env.step(END_TURN);
            }
            assert_eq!(env.observe(p)["shop_locked"], json!(false), "the planning took the lock off");
            after.push((slots(&env) == left, env.m.players[p].shop.rolls_done - rolls));
        }
        assert_eq!(after, [(true, 0), (false, 1)]);
    }

    /// The cancel is legal while a prop of the player's holds a source item and an ability of his waits for it; the waiting
    /// ability hears it. (No prop of the data has a converter: this one is made here.)
    #[test]
    fn a_conversion_under_way_can_be_cancelled() {
        let image = Rc::new(Image::load_default());
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let mut env = Env::new(&image, &rules, &data, 3, 2);
        while env.planning_round().is_none_or(|r| !r.planning) || !(0..SPOTS).any(|s| env.unit_at(env.acting().unwrap(), s).is_some()) {
            env.step(END_TURN);
        }
        let p = env.acting().unwrap();
        let unit = (0..SPOTS).find_map(|s| env.unit_at(p, s)).unwrap();
        let prop = env.hooks.charms.unit_actor(p, unit).expect("its actor");
        let aw = env.hooks.charms.players[p].0.aw.borrow().clone().unwrap();
        let w = &aw.world;
        let heard = Rc::new(std::cell::Cell::new(0));
        let system = crate::asc::asc_of(&prop).unwrap();
        let spec = system.specs.borrow().first().cloned().expect("an ability");
        let ability = spec.instances.borrow().first().cloned().unwrap_or_else(|| crate::asc::AbilityN::new(w, &system, &spec));
        crate::asc::ability_of(&ability).unwrap().active.set(true);
        let call = |name: &str, on: Option<crate::value::ObjRef>, a: &[crate::value::Value]| {
            let f = *w.vm.natives.get(&Name::new(name)).unwrap_or_else(|| panic!("no native {name}"));
            f(w, &crate::vm::Ctx { obj: on, caller: None, name: Name::new("test") }, a)
        };
        let task = call("TFTAbilityTask_WaitForItemConversionCancelled::WaitForItemConversionCancelled", None, &[crate::value::Value::Obj(ability)]);
        let h = heard.clone();
        let o = task.as_obj().unwrap();
        o.set(crate::n!("OnCancelled"), crate::value::Value::new_list(vec![crate::value::Value::Ext(Rc::new(crate::vm::Callback(Box::new(move |_, _| h.set(h.get() + 1)))))]));
        call("GameplayTask::ReadyForActivation", Some(o.clone()), &[]);
        assert!(!env.legal()[CANCEL_CONVERSION], "it waits, but nothing is converted");
        let item = crate::items::hold_item(w, &aw.army, Name::new("DA_Bloodthirster")).unwrap();
        crate::item_converter::converter_component(w, &prop).set(crate::n!("SourceItemHandle"), crate::value::Value::Obj(item));
        assert!(env.legal()[CANCEL_CONVERSION]);
        env.step(CANCEL_CONVERSION);
        assert_eq!(heard.get(), 1);
    }

    #[test]
    fn level_step_drains_caretakers_favor_grant() {
        let image = Rc::new(Image::load_default());
        let Some(caretaker) = crate::augments::find_augment_in(&image, Name::new("DA_CaretakersFavor")) else {
            eprintln!("DA_CaretakersFavor is not in this set: skipped");
            return;
        };
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let mut env = Env::with_encounter(&image, &rules, &data, 3, 2, None);
        env.hold_script_loot();

        while env.planning_round().is_none_or(|r| !r.planning || r.stage < 2) {
            assert!(!env.done(), "match ended before stage 2 planning");
            env.step(END_TURN);
        }
        // 2-1's augment first: the shop is shut while it is on offer
        assert!(env.legal()[PICK_AUGMENT] && !env.legal()[LEVEL]);
        env.act(PICK_AUGMENT);
        let p = env.acting().expect("acting player");
        let r = env.planning_round().expect("planning round").clone();
        env.m.players[p].shop.gold = 200.0;
        assert!(env.legal()[LEVEL], "LEVEL should be legal with 200 gold");
        while env.m.players[p].shop.level < 5 {
            assert!(env.legal()[LEVEL]);
            env.act(LEVEL);
        }
        assert_eq!(env.m.players[p].shop.level, 5);
        env.hooks.charms.picked(&mut env.m, p, &r, &caretaker);
        assert_eq!(env.grants_waiting(), 0);
        let favor_held = |e: &Env| {
            e.loot_held()
                .into_iter()
                .filter(|h| h.player == p && h.orb.as_deref() == Some("DA_CaretakersFavorLoot"))
                .count()
        };
        assert_eq!(favor_held(&env), 0);

        while env.m.players[p].shop.level < 6 {
            assert!(env.legal()[LEVEL]);
            env.act(LEVEL);
            assert_eq!(env.grants_waiting(), 0, "Env::step(LEVEL) must not leave a waiting grant");
        }
        assert_eq!(env.m.players[p].shop.level, 6);
        assert_eq!(favor_held(&env), 1, "crossing level 6 via Env::step(LEVEL) must hold one Caretaker's Favor orb");
    }

    /// A bench unit dropped on a clone's hex would swap the clone onto the bench, which is never allowed (a clone, GE_Clone, is
    /// board only: to_bench refuses it). Not legal, and the move does nothing.
    #[test]
    fn a_clone_is_never_swapped_onto_the_bench() {
        let image = Rc::new(Image::load_default());
        let rules = Arc::new(Rules::load_default());
        let data = Arc::new(ShopData::load_default());
        let mut env = Env::with_encounter(&image, &rules, &data, 5, 2, None);
        while env.planning_round().is_none_or(|r| !r.planning || r.stage < 2) {
            assert!(!env.done(), "match ended before stage 2 planning");
            env.step(END_TURN);
        }
        let p = env.acting().expect("acting player");
        env.m.players[p].shop.gold = 200.0;
        // while 2-1's augment is on offer the shop takes no command; after the pick it does again
        let shop_acts = |e: &Env| {
            let l = e.legal();
            l[ROLL] || l[LEVEL] || (BUY..PLACE).any(|a| l[a]) || (OPEN_ANVIL..PICK_ARMORY).any(|a| l[a])
        };
        assert!(env.legal()[PICK_AUGMENT] && env.legal()[END_TURN], "2-1 opens with the offer");
        assert!(!shop_acts(&env), "a shop action is legal while an augment is on offer");
        env.act(PICK_AUGMENT);
        assert!(shop_acts(&env), "the shop is open again after the pick");
        // a unit on the board and one on the bench
        for _ in 0..20 {
            let has_bench = (0..BENCH_SPOTS).any(|s| env.unit_at(p, s).is_some());
            let board = (0..BOARD_HEXES).filter(|h| env.unit_at(p, BENCH_SPOTS + h).is_some()).count();
            if has_bench && board > 0 {
                break;
            }
            if !has_bench {
                let l = env.legal();
                let Some(i) = (0..5).find(|i| l[BUY + i]) else { env.act(ROLL); continue };
                env.act(BUY + i);
            } else {
                let s = (0..BENCH_SPOTS).find(|s| env.unit_at(p, *s).is_some()).unwrap();
                let h = (0..BOARD_HEXES).find(|h| env.unit_at(p, BENCH_SPOTS + h).is_none()).unwrap();
                env.act(Action::Place(s, h).id());
            }
        }
        let s = (0..BENCH_SPOTS).find(|s| env.unit_at(p, *s).is_some()).expect("a bench unit");
        let h = (0..BOARD_HEXES).find(|h| env.unit_at(p, BENCH_SPOTS + h).is_some()).expect("a board unit");
        let (u, v) = (env.unit_at(p, s).unwrap(), env.unit_at(p, BENCH_SPOTS + h).unwrap());
        env.m.players[p].shop.army.units[v].clone = true;
        assert!(!env.legal()[Action::Place(s, h).id()], "a swap that benches a clone is legal");
        env.place(p, s, h);
        assert_eq!(env.unit_at(p, BENCH_SPOTS + h), Some(v), "the clone left its hex");
        assert_eq!(env.unit_at(p, s), Some(u), "the bench unit moved");
        // without the clone the same swap is legal (the test's setup is a real swap)
        env.m.players[p].shop.army.units[v].clone = false;
        assert!(env.legal()[Action::Place(s, h).id()] || env.m.board_count(p) > env.m.team_size(p) as i64);
    }
}
