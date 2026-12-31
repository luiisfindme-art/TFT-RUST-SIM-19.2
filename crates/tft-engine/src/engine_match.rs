//! The engine's fights for the match frame: a round's fight played with the game's own scripts. The host's board as it stands,
//! the visitor's mirrored onto the far half (or the round's minions), every unit built from the game's data at its star level,
//! traits counted, then frames of 1/30 s until one side is gone or the fight phase's time is up. Who won and the TacticianDamage
//! of every unit still standing go back.

use std::rc::Rc;

use crate::fx::IndexMap;
use tft_match::frame::{FightResult, Hit, Match, Round};
use tft_rng::{Fixed, Rand};

use crate::asc::asc_of;
use crate::image::Image;
use crate::n;
use crate::units::{enter_combat, find_data, make_unit};
use crate::value::*;
use crate::world::{Board, World};

pub const STEP: f64 = crate::world::FRAME;

#[derive(Default, Debug)]
pub struct FightStats {
    pub fights: u64,
    pub frames: u64,
    pub seconds: f64,
    pub game_seconds: f64,
    pub timeouts: u64,
    pub missing: IndexMap<String, usize>,
    pub errors: IndexMap<String, usize>,
    pub no_data: IndexMap<String, usize>,
}

/// One unit's part in a fight, as a player watching it sees: its side (0 the host, 1 the visitor or the monsters), data, star,
/// the damage it dealt (physical + magic + true), the damage it took (health lost, healing and shields' absorption counted back)
/// and when it died (seconds from the fight's start; None: it lived to the end).
#[derive(Clone, Debug)]
pub struct FightUnit {
    pub side: u8,
    pub data: Name,
    pub star: u32,
    pub dealt: f64,
    pub taken: f64,
    pub died: Option<f64>,
}

/// What a fight was, unit by unit, and how long it lasted (EngineFight::last_report).
#[derive(Clone, Debug, Default)]
pub struct FightReport {
    pub seconds: f64,
    pub units: Vec<FightUnit>,
}

/// What the loot subsystem hears during a fight against monsters, in the order it hears it (match_loot.rs after_fight plays them
/// back): at each change of a monster's Health (old != new, while health marks are left) the share left = sum of Health / sum of
/// HealthMax x 100 (single precision) over the enemy army's actors that are not pooled, the marks at or above it let go and
/// dropped with the round's added rewards; at each death of a loot-dropping monster its share of the queue drops. A killing
/// blow's Health change comes before its death (the engine's set_base tells the Health listeners, then dies).
#[derive(Clone, Debug)]
pub enum LootEvent {
    Share(f64),
    Death,
}

/// One arena of a round's fights (EngineFight::fight_round, in the pairing's order): what the loot needs of a fight
/// against monsters (EngineFight::last_pve) and the fight's report (EngineFight::last_report).
#[derive(Clone, Debug, Default)]
pub struct ArenaOut {
    pub pve: Option<(i64, Vec<LootEvent>)>,
    pub report: Option<FightReport>,
}

/// The fight report of units after their fight: their health at the start (h0) and when each died.
fn report_of(units: &[ObjRef], h0: &[f64], died: &[Option<f64>], seconds: f64) -> FightReport {
    let team_of = |u: &ObjRef| u.ext_ref().unwrap().actor().unwrap().team.get();
    let health = |u: &ObjRef| asc_of(u).unwrap().value(n!("Health"));
    let stat = |u: &ObjRef, k: &str| asc_of(u).map_or(0.0, |s| s.value_or(Name::new(k), 0.0));
    FightReport {
        seconds,
        units: units
            .iter()
            .enumerate()
            .map(|(i, u)| {
                // the unit's data name from its key: a fight's copy "side n data", an army's actor "data#id" (make_unit)
                let key = u.ext_ref().and_then(|e| e.actor().map(|a| a.key.as_str().to_string())).unwrap_or_default();
                let data = Name::new(key.rsplit(' ').next().unwrap_or("").split('#').next().unwrap_or(""));
                let dealt = stat(u, "PhysicalDamageDealtThisCombat") + stat(u, "MagicDamageDealtThisCombat") + stat(u, "TrueDamageDealtThisCombat");
                let lost = h0.get(i).copied().unwrap_or(0.0) - health(u).max(0.0);
                let taken = (lost + stat(u, "HealthHealedThisCombat") + stat(u, "DamageMitigatedByShieldsThisCombat")).max(0.0);
                FightUnit { side: team_of(u).clamp(0, 1) as u8, data, star: stat(u, "Level").max(1.0) as u32, dealt, taken, died: died.get(i).copied().flatten() }
            })
            .collect(),
    }
}

/// The monsters' Health listeners and their deaths' listener, for the fight's loot events. The share is over the monsters the
/// fight began with, the dead ones too: no monster of Set 19 brings another.
/// Returns the deaths' listener (a fight in the match's one world takes it off again after the round).
pub fn watch_monsters(w: &World, monsters: &[ObjRef], events: &Rc<std::cell::RefCell<Vec<LootEvent>>>) -> Rc<dyn crate::world::DeathListener> {
    let weak: Rc<Vec<std::rc::Weak<Obj>>> = Rc::new(monsters.iter().map(Rc::downgrade).collect());
    for u in monsters {
        let Some(s) = asc_of(u) else { continue };
        let (weak, events) = (weak.clone(), events.clone());
        let f: crate::asc::AttrListener = Rc::new(move |_w: &World, _name: Name, old: f64, new: f64| {
            if old == new {
                return;
            }
            let (mut left, mut full) = (0f32, 0f32);
            for m in weak.iter().filter_map(|m| m.upgrade()) {
                if crate::natives_more::pooled(&m) {
                    continue;
                }
                if let Some(a) = asc_of(&m) {
                    left += a.value(n!("Health")) as f32;
                    // the attribute is HealthMax; there is no "MaxHealth", which would read 0 and let every health mark's loot go
                    // at the first hit
                    full += a.value(n!("HealthMax")) as f32;
                }
            }
            let share = if full != 0.0 { (left / full) * 100.0 } else { 0.0 };
            events.borrow_mut().push(LootEvent::Share(share as f64));
        });
        s.attr_listeners.borrow_mut().entry(n!("Health")).or_default().push(f);
    }
    struct Deaths {
        monsters: Rc<Vec<std::rc::Weak<Obj>>>,
        events: Rc<std::cell::RefCell<Vec<LootEvent>>>,
    }
    impl crate::world::DeathListener for Deaths {
        fn heard(&self, _w: &World, unit: &ObjRef, _killer: &Value) {
            if self.monsters.iter().any(|m| std::ptr::eq(m.as_ptr(), Rc::as_ptr(unit))) {
                self.events.borrow_mut().push(LootEvent::Death);
            }
        }
    }
    let l: Rc<dyn crate::world::DeathListener> = Rc::new(Deaths { monsters: weak, events: events.clone() });
    w.death_listeners.borrow_mut().push(l.clone());
    l
}

fn actor_key(u: &ObjRef) -> Name {
    u.ext_ref().unwrap().actor().unwrap().key
}

/// A player's unit in the match's one world, when it has its actor there.
fn original(charms: Option<&crate::charms_match::EngineCharms>, player: usize, id: tft_match::shop::UnitId) -> Option<ObjRef> {
    let aw = charms?.players.get(player)?.0.aw.borrow().clone()?;
    let units = aw.units.borrow();
    units.iter().find(|(u, _)| *u == id).map(|(_, u)| u.clone())
}

/// Its key.
fn original_key(charms: Option<&crate::charms_match::EngineCharms>, player: usize, id: tft_match::shop::UnitId) -> Option<Name> {
    original(charms, player, id).map(|u| actor_key(&u))
}

/// The copies of a fight in a world of its own stand in its movement list as their originals stand in the match's (the units keep
/// the slots they took when they were made): made side by side, the host's copies would step and land first in every such fight.
/// What has no original (monsters, a board given in place of the army's) comes after.
fn order_copies(w: &World, charms: Option<&crate::charms_match::EngineCharms>, origin: &[(Name, Name)]) {
    let Some(ch) = charms else { return };
    let slots = ch.shared.world.move_slots.borrow();
    let mut at: Vec<(usize, Name)> = origin.iter().filter_map(|(c, o)| slots.iter().position(|x| x.0 == Some(*o)).map(|i| (i, *c))).collect();
    at.sort_by_key(|x| x.0);
    w.move_order(&at.into_iter().map(|x| x.1).collect::<Vec<_>>());
}

/// A board a player fights with in place of its army's: units [data, star, (row, column) on its own half, items] and the augments
/// it fights with. The fight takes no carried effects, no trait numbers and no charms from the player's army for that side (they
/// belong to the army it replaces), and gives none back. In the match's world it is an army made for the fight (outside_army),
/// the visitor on its opponent's arena; the player's own army stays at home.
#[derive(Clone, Debug, Default)]
pub struct BoardOverride {
    pub units: Vec<(String, i64, (i32, i32), Vec<Name>)>,
    pub augments: Vec<Name>,
    /// its player's level and gold where they are known; none: worked out (outside_numbers)
    pub level: Option<i64>,
    pub gold: Option<f64>,
}

/// What the scripts ask of the army of a board from outside, which stands for the living player `p` of the match (a visitor like
/// any other): the board's own level and gold, else those of the seat in this round, the level at least the places its units
/// take; the seat's health, which the fight is about; the greatest team size. Bodyguard Training, the Gambler's Blade, Comeback
/// Story and what is summoned over the team size need them. For both fights of such a board: the match's (outside_army) and those
/// outside it (fight_carried).
fn outside_numbers(w: &World, army: &ObjRef, m: &Match, p: usize, o: &BoardOverride) {
    let (Some(s), pl) = (asc_of(army), &m.players[p]) else { return };
    let takes: i64 = o.units.iter().map(|u| m.rules.unit_contribution(&tft_match::shop::Unit::new(tft_match::Name::new(&u.0)))).sum();
    let level = o.level.unwrap_or_else(|| (pl.shop.level as i64).max(takes.min(pl.shop.level_max as i64)));
    let gold = o.gold.unwrap_or(pl.shop.gold);
    let numbers = [("Level", level as f64), ("LevelMax", pl.shop.level_max as f64), ("Exp", pl.shop.exp), ("Gold", gold), ("HealthMax", pl.health_max), ("Health", pl.health)];
    for (k, v) in numbers {
        s.init_attr(Name::new(k), v, None);
    }
    army.set(crate::natives_more::most_places(), Value::Int(level.max(takes)));
    // (a copy of the list: army_of makes the army of a side that has none yet, which joins it)
    let there = w.actors.borrow().clone();
    for u in there.iter().filter(|u| crate::natives_board::army_of(w, u).is_some_and(|a| Rc::ptr_eq(&a, army))) {
        if let Some(s) = asc_of(u) {
            crate::asc::take_missed_captures(w, &s);
        }
    }
}

/// In how many frames of a match its units are made that fight side by side at one time (give_ages).
const BIRTHS: u64 = 4;
/// Every period that runs on out of force (0.25 s of mana, 0.5, 1 and 2 s) goes into this many frames.
const AGES: u64 = 60;

/// The units of a board from outside as if they had come together over a match: the periods that run on since a unit was made
/// (the mana regeneration's 0.25 s: asc::aged) stand where they would. In a match units of one roll have one age, others another:
/// BIRTHS frames are drawn for the army, one of them for each unit. The numbers hang on `seed`, the side and the unit's place in
/// its list, on nothing the fight draws: a board with one thing changed fights at the same ages.
fn give_ages(w: &World, seed: u64, side: i64, units: &[ObjRef]) {
    let draw = |k: u64| {
        let mut z = seed.wrapping_add((side as u64 * 1000 + k + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    for (i, u) in units.iter().enumerate() {
        let birth = draw(100 + i as u64) % BIRTHS;
        crate::asc::aged(w, u, (draw(birth) % AGES) as f64 / 30.0);
    }
}

/// Who stands where in a fight of the round (EngineFight::sides).
#[derive(Clone)]
struct Sides {
    /// the player whose own army hosts, and the visitor
    home: usize,
    away: Option<usize>,
    /// the visitor is an army made for this fight (a ghost, or `outside`)
    ghost: bool,
    /// the visitor's board when it is none of his army's
    outside: Option<BoardOverride>,
    /// the pairing's visitor hosts: its host fights with a board from outside
    flipped: bool,
}

pub struct EngineFight {
    pub image: Rc<Image>,
    pub step: f64,
    pub stats: FightStats,
    /// keep every fight's event log
    pub keep_log: bool,
    pub logs: Vec<Vec<serde_json::Value>>,
    /// keep what every fight was and how it ended: see `record`
    pub keep_fights: bool,
    pub fights_log: Vec<serde_json::Value>,
    /// a carried fight changes nothing of the match: what its traits gathered is not given back to the army worlds
    pub nothing_back: bool,
    /// the last fight against monsters, for the loot: their number and what the loot heard during it, in its order (LootEvent)
    pub last_pve: Option<(i64, Vec<LootEvent>)>,
    /// the last fight's report (FightReport)
    pub last_report: Option<FightReport>,
    /// what the last fight (fight_carried) wrote into the match's world: each side's trait numbers put on its kept
    /// trait actors (traits.rs numbers_kept: player, [trait, number, base, value]). A match restored from a save
    /// (env.rs Env::restore) takes its fights' results from the save instead of fighting them again, so it must put
    /// these numbers again (traits.rs put_numbers) or its world is not the saved one.
    pub last_traits: Vec<(usize, Vec<(Name, Name, f64, f64)>)>,
    /// the last round's fights (fight_round), one per pairing in its order: each one's loot events and report
    pub last_round: Vec<ArenaOut>,
    /// players fighting with another board than their army's (BoardOverride), by player index
    pub overrides: std::collections::HashMap<usize, BoardOverride>,
    /// The units of a board from outside (`overrides`) get ages, drawn from this number alone (give_ages); None: all are made as the fight is
    /// set up and tick together.
    pub ages: Option<u64>,
    /// The fight's first combat update runs in its start frame, at the round's elapsed time 0. The scripts testing
    /// TFTRoundSubsystem::GetElapsedTime < 0.01 at combat start then fire: GA_ProtectorsVow_C, GA_Quicksilver_C, GA_BlueBuff_C,
    /// GA_Juggernaut19_Emblem_C, GA_Evenshroud_C, GA_RoamingMovement_C. false: the first update comes a frame later. Default
    /// true.
    pub first_update_in_start_frame: bool,
    /// A check: every fight of the match between two armies is fought this many times more outside it as it begins
    /// (fight_carried, the armies on its board already), on random numbers of their own; its row gets their winners ("twins").
    pub twins: usize,
    /// what the first twin's actors have otherwise than the match's own as the fight begins (the host of the fight, carry.rs differences), with `twins`
    pub twin_notes: Vec<(usize, [String; 4])>,
    /// how long the twins took: (fights, seconds, the match's own share)
    pub twin_seconds: (u64, f64),
    twin_winners: std::collections::HashMap<usize, Vec<Option<i64>>>,
    twin_begun: Vec<(usize, Vec<crate::carry::Pair>, crate::carry::Told)>,
    /// a twin's: keep its actors and what they are two frames after its begin
    pub keep_begin: bool,
    pub begun: Option<(Vec<crate::carry::Pair>, crate::carry::Told)>,
}

impl EngineFight {
    /// A world for a fight outside the match's one world: its arenas stand where the match's do, and every player has a
    /// controller there.
    fn own_world(&self, rand: Box<dyn Rand>) -> World {
        let w = World::new(self.image.clone(), rand, false);
        w.grid.world_frame.set(true);
        w.player_controllers.set(true);
        w
    }

    pub fn new(image: Rc<Image>) -> EngineFight {
        EngineFight { image, step: STEP, stats: FightStats::default(), keep_log: false, logs: Vec::new(), keep_fights: false, fights_log: Vec::new(), nothing_back: false, last_pve: None, last_report: None, last_traits: Vec::new(), last_round: Vec::new(), overrides: Default::default(), ages: None, first_update_in_start_frame: true, twins: 0, twin_notes: Vec::new(), twin_seconds: (0, 0.0), twin_winners: Default::default(), twin_begun: Vec::new(), keep_begin: false, begun: None }
    }

    pub fn fight(&mut self, m: &mut Match, home: usize, away: Option<usize>, rnd: &Round) -> FightResult {
        self.fight_with(m, home, away, rnd, &[], &[])
    }

    /// A fight in which the two sides' armies have the charms named (bought in the round's planning phase; a ghost has its source
    /// army's: the clone is given each of them anew, in the same order).
    pub fn fight_with(&mut self, m: &mut Match, home: usize, away: Option<usize>, rnd: &Round, home_charms: &[Name], away_charms: &[Name]) -> FightResult {
        self.fight_full(m, home, away, rnd, home_charms, away_charms, &[], &[])
    }

    /// A fight in which the two sides' armies also hold the augments named (augment_offers.rs; put in after the traits and before
    /// the charms, in the order picked).
    #[allow(clippy::too_many_arguments)]
    pub fn fight_full(&mut self, m: &mut Match, home: usize, away: Option<usize>, rnd: &Round, home_charms: &[Name], away_charms: &[Name], home_augments: &[Name], away_augments: &[Name]) -> FightResult {
        self.fight_carried(m, home, away, rnd, home_charms, away_charms, home_augments, away_augments, false, None)
    }

    /// A fight in a world of its own, with copies of the sides' units made anew from the match's board (a hypothetical fight).
    /// With the players' army worlds (charms_match.rs) the copies take the kept trait numbers and give the fight's back; nothing
    /// else the fight makes reaches the match. The match's own fights are fought in its one world (fight_round). ghost: the
    /// visitor is a ghost's copy.
    #[allow(clippy::too_many_arguments)]
    pub fn fight_carried(&mut self, m: &mut Match, home: usize, away: Option<usize>, rnd: &Round, home_charms: &[Name], away_charms: &[Name], home_augments: &[Name], away_augments: &[Name], ghost: bool, charms: Option<&crate::charms_match::EngineCharms>) -> FightResult {
        let t0 = std::time::Instant::now();
        self.last_traits.clear();
        // the match's own random numbers go into the fight's world and come back after it
        let rand: Box<dyn Rand> = std::mem::replace(&mut m.rand, Box::new(Fixed(0)));
        let w = self.own_world(rand);
        // (what the actors carry over names times of the match's clock)
        if let Some(ch) = charms {
            for (mine, theirs) in [(&w.now, &ch.shared.world.now), (&w.timer_clock, &ch.shared.world.timer_clock), (&w.phase_start, &ch.shared.world.now)] {
                mine.set(theirs.get());
            }
        }
        entries_first(&w, &m.entries, home, away.filter(|_| !ghost));
        crate::natives_gaps::seat_players(&w, m);
        crate::variation::set(&w, &m.variation);
        // the host's arena (player N fights at home on arena N), whose slot places the grid takes (board.rs
        // BoardData::arena_slots)
        w.grid.arena.set(home + 1);
        // tie_place's salt: the fight (no dice drawn for it)
        w.tie_salt.set(((rnd.stage as u64) << 32) ^ ((rnd.number as u64) << 16) ^ ((home as u64) << 8) ^ away.map_or(0xff, |a| a as u64));
        w.round_tick_first.set(self.first_update_in_start_frame);
        w.stage.set(rnd.stage as i64);
        w.round.set(rnd.number as i64);
        w.part::<crate::natives_gas::Pvp>("pvp").0.set(Some(away.is_some()));
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        if self.keep_log {
            let l2 = log.clone();
            *w.log.borrow_mut() = Some(Box::new(move |e| l2.borrow_mut().push(e)));
        }
        crate::staged::seat_shops(&w, m, charms, [Some(home), away]);
        let mut told = serde_json::json!({});
        let mut units: Vec<ObjRef> = Vec::new();
        // each copy's key and its original's in the match's world (order_copies)
        let mut origin: Vec<(Name, Name)> = Vec::new();
        let mut twins: [Vec<(ObjRef, ObjRef)>; 2] = Default::default(); // each side's units, the match's and the copy
        // what the match's board says otherwise than the units' actors at home (a placement or a star level tried): a copy is made as
        // its original stands, and changed when it has become what that is (carry.rs changes)
        let mut changed: [Vec<crate::carry::Changed>; 2] = Default::default();
        // a side's units, the board's in its order and those of the actors' board that it leaves out: (id, data, items, the actor's hex,
        // its star, what the match's board says otherwise)
        type Stands = (tft_match::shop::UnitId, String, Vec<Name>, (i32, i32), i64, (Option<(i32, i32)>, Option<i64>, Option<crate::carry::Bench>));
        let stands = |m: &Match, p: usize| -> Vec<Stands> {
            use crate::carry::Bench;
            let a = &m.players[p].shop.army;
            let home = charms.and_then(|ch| ch.players.get(p)).and_then(|h| h.0.aw.borrow().clone()).filter(|aw| !aw.deployed());
            let row = |u: tft_match::shop::UnitId, at: (i32, i32), star: i64, other| (u, a.units[u].data.as_str().to_owned(), a.units[u].items.clone(), at, star, other);
            let hex_there = |o: &ObjRef| o.ext_ref().unwrap().actor().unwrap().coord.get();
            let mut out: Vec<Stands> = Vec::new();
            for u in a.board_listed() {
                let (Some(c), star) = (a.units[u].coord, a.units[u].level as i64) else { continue };
                let there = home.as_ref().and_then(|_| original(charms, p, u));
                out.push(match there {
                    None => row(u, c, star, (None, None, None)),
                    Some(o) => {
                        let (at, was) = (hex_there(&o), crate::units::star_now(&o));
                        let bench = at.is_none().then_some(Bench::From);
                        row(u, at.unwrap_or(c), was, (Some(c).filter(|c| at != Some(*c)), Some(star).filter(|l| *l != was), bench))
                    }
                });
            }
            // (whoever stands there and not on the match's board, whether it lists him on the bench or, as a trial may, nowhere)
            let left_out = |id: &tft_match::shop::UnitId, o: &ObjRef| hex_there(o).is_some() && !a.board.contains(id);
            for (id, o) in home.iter().flat_map(|aw| aw.units.borrow().clone()).filter(|(id, o)| left_out(id, o)) {
                out.push(row(id, hex_there(&o).unwrap(), crate::units::star_now(&o), (None, None, Some(Bench::To))));
            }
            if out.iter().all(|x| x.5 .2.is_some()) {
                // (none of them stands there yet: there is no board to come from, they are made as the match's board has them)
                out.retain(|x| x.5 .2 == Some(Bench::From));
                for x in &mut out {
                    (x.4, x.5) = (x.5 .1.unwrap_or(x.4), (None, None, None));
                }
            }
            out
        };
        let mut nn = 0i64;
        // a player's army stands before its units, which are made with it as their owner, as in the match (units.rs
        // make_unit_of): a script that binds to its army as it starts finds it here
        let army_there = |p: Option<usize>| p.filter(|p| !self.overrides.contains_key(p)).and_then(|p| charms?.players.get(p)?.0.aw.borrow().clone()).is_some();
        let armies: [Option<ObjRef>; 2] = [Some(home), away].map(army_there).into_iter().zip(0i64..).map(|(there, t)| there.then(|| crate::natives_board::new_army(&w, None, t))).collect::<Vec<_>>().try_into().unwrap();
        #[allow(clippy::too_many_arguments)]
        let mut add = |w: &World, stats: &mut FightStats, name: &str, team: i64, coord: (i32, i32), star: i64, home_slot: Option<i64>, key: &str, items: &[Name]| -> Option<ObjRef> {
            if find_data(w, name).is_none() {
                *stats.no_data.entry(name.to_owned()).or_insert(0) += 1;
                return None;
            }
            nn += 1;
            let k = format!("{key} {nn} {name}");
            let id = crate::charms_match::next_unit_id(w, crate::units::class_named(w, name)); // one count per world, the summons' too
            let u = match &armies[team as usize] {
                None => make_unit(w, name, team, coord, star, Some(&k), home_slot, id),
                Some(army) => crate::units::build_unit(w, &find_data(w, name).unwrap(), team, Some(coord), star, &k, home_slot, id, &|u| u.set(n!("@army"), Value::Obj(army.clone()))),
            };
            crate::world::face_the_fight(w, &u);
            // the unit's items (after the unit is made, before the board)
            for it in items {
                crate::items::equip(w, &u, &Value::Str(*it));
            }
            units.push(u.clone());
            Some(u)
        };
        let over_home = self.overrides.get(&home).cloned();
        let over_away = away.and_then(|a| self.overrides.get(&a).cloned());
        if let Some(o) = &over_home {
            for (name, lv, c, items) in &o.units {
                add(&w, &mut self.stats, name, 0, *c, *lv, None, "home", items);
            }
        } else {
            for (id, name, items, at, star, (hex, up, bench)) in stands(&*m, home) {
                if let Some(u) = add(&w, &mut self.stats, &name, 0, at, star, None, "home", &items) {
                    changed[0].push(crate::carry::Changed { copy: u.clone(), hex, star: up, bench });
                    if let Some(o) = original(charms, home, id) {
                        origin.push((actor_key(&u), actor_key(&o)));
                        twins[0].push((o, u));
                    }
                }
            }
        }
        match away {
            Some(_) if over_away.is_some() => {
                for (name, lv, c, items) in &over_away.as_ref().unwrap().units {
                    add(&w, &mut self.stats, name, 1, (7 - c.0, 6 - c.1), *lv, Some((c.0 * 7 + c.1) as i64), "away", items);
                }
            }
            Some(aw) => {
                for (id, name, items, at, star, (hex, up, bench)) in stands(&*m, aw) {
                    if let Some(u) = add(&w, &mut self.stats, &name, 1, (7 - at.0, 6 - at.1), star, Some((at.0 * 7 + at.1) as i64), "away", &items) {
                        changed[1].push(crate::carry::Changed { copy: u.clone(), hex, star: up, bench });
                        if let Some(o) = original(charms, aw, id) {
                            origin.push((actor_key(&u), actor_key(&o)));
                            twins[1].push((o, u));
                        }
                    }
                }
            }
            None => {
                let armies = &m.rules.raw["rounds"]["pve_armies"];
                let want = rnd.army.clone().unwrap_or_default();
                if let Some(obj) = armies.as_object() {
                    if let Some((path, army)) = obj.iter().find(|(p, _)| p.rsplit('.').next() == Some(want.as_str())) {
                        for (i, spot) in army["units"].as_array().cloned().unwrap_or_default().into_iter().enumerate() {
                            let actor = spot["Actor"].as_str().unwrap_or("");
                            let name = actor.rsplit('.').next().unwrap_or("").to_owned();
                            let slot = spot["Slot"].as_i64().or_else(|| spot["Slot"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
                            if let Some(u) = add(&w, &mut self.stats, &name, 1, ((7 - slot / 7) as i32, (6 - slot % 7) as i32), 1, Some(slot), "minion", &[]) {
                                crate::army_data::apply_overrides(&w, path, i, &u); // the army data's level, health and damage
                            }
                        }
                    }
                }
            }
        }
        order_copies(&w, charms, &origin);
        if let Some(seed) = self.ages {
            for (side, outside) in [(0i64, over_home.is_some()), (1, over_away.is_some())] {
                if outside {
                    give_ages(&w, seed, side, &units.iter().filter(|u| u.ext_ref().unwrap().actor().unwrap().team.get() == side).cloned().collect::<Vec<_>>());
                }
            }
        }
        // (who comes from the bench stands on no board while the copies become what their originals are)
        let is = |b: crate::carry::Bench, u: &ObjRef| changed.iter().flatten().any(|c| c.bench == Some(b) && Rc::ptr_eq(&c.copy, u));
        let in_order = units.clone();
        for u in units.iter().filter(|u| is(crate::carry::Bench::From, u)) {
            let e = u.ext_ref().unwrap();
            let a = e.actor().unwrap();
            a.coord.set(None);
            a.shown.set(None);
            a.left.set(true);
        }
        units.retain(|u| !is(crate::carry::Bench::From, u));
        let team_of = |u: &ObjRef| u.ext_ref().unwrap().actor().unwrap().team.get();
        let mut sides: Vec<i64> = units.iter().map(team_of).collect();
        sides.sort();
        sides.dedup();
        let tdmg = |u: &ObjRef| asc_of(u).unwrap().value_or(n!("TacticianDamage"), 1.0);
        let health = |u: &ObjRef| asc_of(u).unwrap().value(n!("Health"));
        let monsters: Vec<ObjRef> = if away.is_none() { units.iter().filter(|u| team_of(u) == 1).cloned().collect() } else { Vec::new() };
        let loot_events: Rc<std::cell::RefCell<Vec<LootEvent>>> = Rc::default();
        let (winner, left0, left1);
        // the fight report: a side alone fights nothing (seconds 0, its units as they stand)
        let mut report = FightReport { seconds: 0.0, units: Vec::new() };
        if sides.len() < 2 {
            winner = sides.first().copied();
            left0 = units.iter().filter(|u| team_of(u) == 0).map(tdmg).collect::<Vec<f64>>();
            left1 = units.iter().filter(|u| team_of(u) == 1).map(tdmg).collect::<Vec<f64>>();
        } else {
            let board = Board::new(&w, &units, false);
            for (army, t) in armies.iter().zip(0i64..).filter_map(|(a, t)| Some((a.as_ref()?, t))) {
                board.armies.borrow_mut().insert(t, army.clone());
                *army.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&board));
                crate::augments::prop_stands(&w, army);
            }
            for (team, p, o) in [(0i64, Some(home), &over_home), (1, away, &over_away)] {
                let first = units.iter().find(|u| team_of(u) == team);
                if let (Some(p), Some(o), Some(army)) = (p, o, first.and_then(|u| crate::natives_board::army_of(&w, u))) {
                    outside_numbers(&w, &army, m, p, o);
                }
            }
            // both players' benches, as they are (a board from outside tells none)
            board.arena.set(home + 1);
            for (team, p) in [(0i64, Some(home).filter(|_| over_home.is_none())), (1, away.filter(|_| over_away.is_none()))] {
                let Some(a) = p.map(|p| &m.players[p].shop.army) else { continue };
                let mut of: Vec<(u32, tft_match::shop::UnitId)> = a.bench.iter().enumerate().map(|(i, &u)| (a.units[u].bench_slot.unwrap_or(i as u32), u)).collect();
                of.sort_unstable();
                for (k, u) in of.into_iter().filter(|x| !a.units[x.1].is_charm) {
                    crate::natives_board::bench_actor(&w, &board, &format!("bench {team} {k}"), a.units[u].data.as_str(), a.units[u].level as i64, team, k as i32);
                }
            }
            if ghost {
                w.part::<crate::natives_board::GhostTeam>("ghost team").0.set(Some(1)); // the visitor is a ghost's copy
            }
            if away.is_none() {
                board.neutral.borrow_mut().push(1);
            }
            // the traits' numbers gathered over the match so far: the army worlds' kept trait actors (traits.rs
            // numbers_of; a ghost fights with the copied player's)
            if let Some(ch) = charms {
                let mut tn = std::collections::HashMap::new();
                for (team, p) in [(0i64, Some(home).filter(|_| over_home.is_none())), (1i64, away.filter(|_| over_away.is_none()))] {
                    if let Some(aw) = p.and_then(|p| ch.players.get(p)).and_then(|h| h.0.aw.borrow().clone()) {
                        tn.insert(team, crate::traits::numbers_of(&aw.traits));
                        // the army's own trait contributions (Phantom Splash's, made in its world's planning) count in
                        // the fight too (traits.rs setup_traits)
                        let extra = crate::traits::extra_traits(&aw.army);
                        if let Some(first) = units.iter().find(|u| team_of(u) == team).filter(|_| !extra.is_empty()) {
                            if let Some(fa) = crate::natives_board::army_of(&w, first) {
                                for (t, n) in extra {
                                    crate::traits::add_extra_trait(&fa, &t, n);
                                }
                            }
                        }
                    }
                }
                *w.part::<crate::traits::TraitNumbers>("trait numbers").0.borrow_mut() = tn;
            }
            // (a side with the board of another player has no army of the match)
            let sides_of: Vec<(i64, Rc<crate::charms_match::ArmyWorld>)> = [(0i64, Some(home).filter(|_| over_home.is_none())), (1, away.filter(|_| over_away.is_none()))]
                .into_iter()
                .filter_map(|(side, p)| Some((side, charms?.players.get(p?)?.0.aw.borrow().clone()?)))
                .collect();
            for (side, aw) in &sides_of {
                crate::carry::forms(&w, &twins[*side as usize]);
                crate::carry::belongings(&w, &twins[*side as usize]);
                if let Some(army) = twins[*side as usize].first().and_then(|u| crate::natives_board::army_of(&w, &u.1)) {
                    crate::carry::before_traits(&w, aw, &army);
                }
            }
            crate::traits::setup_traits(&w, &board, None);
            for (team, names) in [(0i64, home_augments), (1i64, if away.is_some() { away_augments } else { &[] })] {
                for name in names {
                    if crate::augments::add_augment_part(&w, &board, team, &Value::Str(*name), Some(crate::augments::Part::Fight)).is_none() {
                        *self.stats.no_data.entry(name.as_str().to_owned()).or_insert(0) += 1;
                    }
                }
            }
            for (team, names) in [(0i64, home_charms), (1i64, if away.is_some() { away_charms } else { &[] })] {
                for name in names {
                    if crate::charms::add_charm(&w, &board, team, &Value::Str(*name), None).is_none() {
                        *self.stats.no_data.entry(name.as_str().to_owned()).or_insert(0) += 1;
                    }
                }
            }
            if !sides_of.is_empty() {
                let from = charms.unwrap().shared.world.clone();
                for (side, aw) in &sides_of {
                    if let Some(army) = twins[*side as usize].first().and_then(|u| crate::natives_board::army_of(&w, &u.1)) {
                        crate::traits::make_gathered(&w, &from, &board, *side, &army, &aw.traits);
                    }
                }
                let mut all = Vec::new();
                for (side, aw) in &sides_of {
                    all.extend(crate::carry::pairs(&w, *side, aw, &twins[*side as usize]));
                }
                crate::carry::over(&from, &w, &all);
                for (side, _) in &sides_of {
                    if let Some(army) = twins[*side as usize].first().and_then(|u| crate::natives_board::army_of(&w, &u.1)) {
                        crate::carry::changes(&w, &board, *side, &army, &changed[*side as usize]);
                    }
                }
                if changed.iter().flatten().any(|c| c.bench.is_some()) {
                    // the lists as the match's board has them
                    units = in_order.iter().filter(|u| !is(crate::carry::Bench::To, u)).cloned().collect();
                    let own = |x: &ObjRef| units.iter().position(|u| Rc::ptr_eq(u, x)).unwrap_or(usize::MAX);
                    board.units.borrow_mut().sort_by_key(own);
                    for (i, x) in board.units.borrow().iter().enumerate() {
                        x.ext_ref().unwrap().actor().unwrap().list_index.set(i);
                    }
                }
                revive_units(&w, &all.iter().filter(|p| p.what == "unit").map(|p| p.copy.clone()).collect::<Vec<_>>());
            }
            crate::world::face_the_rest(&w, &board, &units);
            for u in &units {
                enter_combat(&w, u);
            }
            if away.is_none() {
                watch_monsters(&w, &monsters, &loot_events);
            }
            let own = |p: Option<usize>, over: bool| p.filter(|_| !over);
            w.part::<crate::world::OvertimeFirst>("overtime first").0.set(overtime_first(&m.entries, own(Some(home), over_home.is_some()), own(away, ghost || over_away.is_some())));
            board.begin(&w, true);
            if self.keep_fights {
                for (key, team, p) in [("home", 0i64, Some(home).filter(|_| over_home.is_none())), ("away", 1, away.filter(|_| over_away.is_none()))] {
                    if let Some(p) = p {
                        let of: Vec<ObjRef> = units.iter().filter(|u| team_of(u) == team).cloned().collect();
                        crate::row_told::side(&w, m, key, p, &board_told(m, &self.overrides, p), &of, &mut told);
                    }
                }
            }
            // the fight report (FightReport): each unit's health at the start and the frame it died
            let h0: Vec<f64> = units.iter().map(health).collect();
            let mut died: Vec<Option<f64>> = vec![None; units.len()];
            // the first combat update in the start frame (first_update_in_start_frame)
            if self.first_update_in_start_frame {
                w.start_frame_update(std::slice::from_ref(&board));
            }
            let limit = ((w.phase_length + w.overtime_length) / self.step) as i64 + 2;
            let mut frames = 0;
            while board.state.get() == 1 && frames < limit {
                w.tick(self.step);
                frames += 1;
                if self.keep_begin && frames == 2 {
                    let mut all = Vec::new();
                    for (side, p) in [(0i64, Some(home)), (1, away)] {
                        if let Some(aw) = p.and_then(|p| charms?.players.get(p)).and_then(|h| h.0.aw.borrow().clone()) {
                            all.extend(crate::carry::pairs(&w, side, &aw, &twins[side as usize]));
                        }
                    }
                    let told = crate::carry::told_all(&all, true);
                    self.begun = Some((all, told));
                }
                for (i, u) in units.iter().enumerate() {
                    let dead = u.ext_ref().and_then(|e| e.actor().map(|a| a.dead())).unwrap_or(false);
                    died[i] = if dead { died[i].or(Some(w.now.get() - board.start.get())) } else { None };
                }
            }
            report = report_of(&units, &h0, &died, w.now.get() - board.start.get());
            if board.state.get() == 1 {
                board.force_resolve(&w);
            }
            if w.now.get() - board.start.get() >= w.phase_length + w.overtime_length - self.step {
                self.stats.timeouts += 1;
            }
            // the combat phase's exit: EndAllCombats' teardown (Board::tear_down)
            board.tear_down(&w);
            winner = board.winner.get();
            // ... and what the fight gathered, back to them (traits.rs keep_numbers; a ghost's copy keeps nothing)
            if let Some(ch) = charms.filter(|_| !self.nothing_back) {
                for (team, p) in [(0i64, Some(home).filter(|_| over_home.is_none())), (1i64, if ghost || over_away.is_some() { None } else { away })] {
                    let Some(p) = p else { continue };
                    if let Some(aw) = ch.players.get(p).and_then(|h| h.0.aw.borrow().clone()) {
                        if let Some(mine) = board.traits.borrow().get(&team) {
                            let list = crate::traits::numbers_kept(&aw.traits, mine);
                            crate::traits::put_numbers(&aw.traits, &list);
                            self.last_traits.push((p, list)); // the fight's one write into the match's world
                        }
                    }
                }
            }
            // a unit off the grid (the Sprykin's riding summon, ride.rs) deals no player damage
            let stands = |u: &ObjRef, s: i64| {
                team_of(u) == s
                    && !asc_of(u).unwrap().tags.has(n!("Combat.DoesNotBlockCombatResolution"))
                    && !u.props().get(&n!("@off_grid")).map_or(false, |v| v.truthy())
            };
            left0 = board.alive().iter().filter(|u| stands(u, 0)).map(tdmg).collect();
            left1 = board.alive().iter().filter(|u| stands(u, 1)).map(tdmg).collect();
            self.stats.frames += frames as u64;
            self.stats.game_seconds += w.now.get() - board.start.get();
        }
        self.last_pve = if away.is_none() { Some((monsters.len() as i64, loot_events.borrow().clone())) } else { None };
        self.last_report = Some(report);
        self.stats.fights += 1;
        self.stats.seconds += t0.elapsed().as_secs_f64();
        for (k, v) in w.vm.missing.borrow().iter() {
            *self.stats.missing.entry(k.clone()).or_insert(0) += v;
        }
        for (k, v) in w.vm.errors.borrow().iter() {
            *self.stats.errors.entry(k.clone()).or_insert(0) += v;
        }
        *w.log.borrow_mut() = None;
        if self.keep_log {
            self.logs.push(std::mem::take(&mut *log.borrow_mut()));
        }
        m.rand = std::mem::replace(&mut *w.rand.borrow_mut(), Box::new(Fixed(0)));
        drop(units);
        drop(w);
        if self.keep_fights {
            let mut rec = record(m, &self.overrides, home, away, rnd, home_charms, away_charms, winner, &left0, &left1);
            if let Some(ch) = charms {
                (rec["home_lasting"], rec["away_lasting"]) = (lasting_told(m, ch, home), away.map(|a| lasting_told(m, ch, a)).unwrap_or_default());
            }
            for (k, v) in told.as_object().into_iter().flatten() {
                rec[k.as_str()] = v.clone();
            }
            crate::row_told::of_match(m, &mut rec);
            if let Some(r) = &self.last_report {
                went_told(&mut rec, r);
            }
            // (fought by the armies as the match had made them)
            if charms.is_some() {
                rec["carried"] = true.into();
            }
            rec["home_augments"] = serde_json::json!(home_augments.iter().map(|x| x.as_str()).collect::<Vec<_>>());
            rec["away_augments"] = serde_json::json!(away_augments.iter().map(|x| x.as_str()).collect::<Vec<_>>());
            self.fights_log.push(rec);
        }
        FightResult {
            home_won: match winner {
                Some(0) => Some(true),
                Some(1) => Some(false),
                _ => None,
            },
            home_left: left0,
            away_left: left1,
        }
    }

    /// Run all fights of a combat round together in ONE shared World with ONE clock and ONE Chrono timeline list. When `charms`
    /// is provided, runs directly on `charms.shared.world` using the players' persistent unit, item, trait, augment, charm, and
    /// army actors.
    #[allow(clippy::too_many_arguments)]
    pub fn fight_round(
        &mut self,
        m: &mut Match,
        fights: &[(usize, Option<usize>, f64, bool)],
        rnd: &Round,
        charms_by_player: &[Vec<Name>],
        augments_by_player: &[Vec<Name>],
        charms: Option<&crate::charms_match::EngineCharms>,
    ) -> Vec<FightResult> {
        self.last_round.clear();
        self.last_traits.clear();
        if fights.is_empty() {
            if let Some(ch) = charms {
                ch.phase_all(m, crate::world::PHASE_COMBAT as u32, rnd);
                ch.run_all(m, STEP); // (the phase's one frame: the scripts' waits hear it there)
            }
            return Vec::new();
        }
        if let Some(ch) = charms {
            return self.fight_round_one_world(m, fights, rnd, charms_by_player, augments_by_player, ch);
        }
        let t0 = std::time::Instant::now();
        let rand: Box<dyn Rand> = std::mem::replace(&mut m.rand, Box::new(Fixed(0)));
        let w = self.own_world(rand);
        w.round_tick_first.set(self.first_update_in_start_frame);
        crate::natives_gaps::seat_players(&w, m);
        crate::variation::set(&w, &m.variation);
        w.stage.set(rnd.stage as i64);
        w.round.set(rnd.number as i64);
        w.part::<crate::natives_gas::Pvp>("pvp").0.set(Some(rnd.matchmade));
        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        if self.keep_log {
            let l2 = log.clone();
            *w.log.borrow_mut() = Some(Box::new(move |e| l2.borrow_mut().push(e)));
        }

        struct ArenaRun {
            home: usize,
            away: Option<usize>,
            ghost: bool,
            over_home: bool,
            over_away: bool,
            units: Vec<ObjRef>,
            board: Option<Rc<Board>>,
            h0: Vec<f64>,
            report: Option<FightReport>,
            died: Vec<Option<f64>>,
            end_time: Option<f64>,
            monsters: Vec<ObjRef>,
            loot_events: Rc<std::cell::RefCell<Vec<LootEvent>>>,
            winner: Option<i64>,
            left0: Vec<f64>,
            left1: Vec<f64>,
        }

        let team_of = |u: &ObjRef| u.ext_ref().unwrap().actor().unwrap().team.get();
        let tdmg = |u: &ObjRef| asc_of(u).unwrap().value_or(n!("TacticianDamage"), 1.0);
        let health = |u: &ObjRef| asc_of(u).unwrap().value(n!("Health"));
        let mut origin: Vec<(Name, Name)> = Vec::new(); // (order_copies)
        let mut nn = 0i64;
        let mut arenas: Vec<ArenaRun> = Vec::with_capacity(fights.len());
        let mut active_boards: Vec<Rc<Board>> = Vec::new();

        for &(home, away, _, ghost) in fights {
            w.grid.arena.set(home + 1);
            let mut units: Vec<ObjRef> = Vec::new();
            let mut add = |w: &World, stats: &mut FightStats, name: &str, team: i64, coord: (i32, i32), star: i64, home_slot: Option<i64>, key: &str, items: &[Name]| -> Option<ObjRef> {
                if find_data(w, name).is_none() {
                    *stats.no_data.entry(name.to_owned()).or_insert(0) += 1;
                    return None;
                }
                nn += 1;
                let k = format!("{key} {nn} {name}");
                let u = make_unit(w, name, team, coord, star, Some(&k), home_slot, crate::charms_match::next_unit_id(w, crate::units::class_named(w, name))); // one count per world, the summons' too
                crate::world::face_the_fight(w, &u);
                for it in items {
                    crate::items::equip(w, &u, &Value::Str(*it));
                }
                units.push(u.clone());
                Some(u)
            };
            let over_home = self.overrides.get(&home).cloned();
            let over_away = away.and_then(|a| self.overrides.get(&a).cloned());
            if let Some(o) = &over_home {
                for (name, lv, c, items) in &o.units {
                    add(&w, &mut self.stats, name, 0, *c, *lv, None, "home", items);
                }
            } else {
                let a = &m.players[home].shop.army;
                let list: Vec<(tft_match::shop::UnitId, String, (i32, i32), i64, Vec<Name>)> = a.board_listed().iter().filter_map(|&u| a.units[u].coord.map(|c| (u, a.units[u].data.as_str().to_owned(), c, a.units[u].level as i64, a.units[u].items.clone()))).collect();
                for (id, name, c, lv, items) in list {
                    if let Some(u) = add(&w, &mut self.stats, &name, 0, c, lv, None, "home", &items) {
                        origin.extend(original_key(charms, home, id).map(|k| (actor_key(&u), k)));
                    }
                }
            }
            match away {
                Some(_) if over_away.is_some() => {
                    for (name, lv, c, items) in &over_away.as_ref().unwrap().units {
                        add(&w, &mut self.stats, name, 1, (7 - c.0, 6 - c.1), *lv, Some((c.0 * 7 + c.1) as i64), "away", items);
                    }
                }
                Some(aw) => {
                    let a = &m.players[aw].shop.army;
                    let list: Vec<(tft_match::shop::UnitId, String, (i32, i32), i64, Vec<Name>)> = a.board_listed().iter().filter_map(|&u| a.units[u].coord.map(|c| (u, a.units[u].data.as_str().to_owned(), c, a.units[u].level as i64, a.units[u].items.clone()))).collect();
                    for (id, name, c, lv, items) in list {
                        if let Some(u) = add(&w, &mut self.stats, &name, 1, (7 - c.0, 6 - c.1), lv, Some((c.0 * 7 + c.1) as i64), "away", &items) {
                            origin.extend(original_key(charms, aw, id).map(|k| (actor_key(&u), k)));
                        }
                    }
                }
                None => {
                    let armies = &m.rules.raw["rounds"]["pve_armies"];
                    let want = rnd.army.clone().unwrap_or_default();
                    if let Some(obj) = armies.as_object() {
                        if let Some((path, army)) = obj.iter().find(|(p, _)| p.rsplit('.').next() == Some(want.as_str())) {
                            for (i, spot) in army["units"].as_array().cloned().unwrap_or_default().into_iter().enumerate() {
                                let actor = spot["Actor"].as_str().unwrap_or("");
                                let name = actor.rsplit('.').next().unwrap_or("").to_owned();
                                let slot = spot["Slot"].as_i64().or_else(|| spot["Slot"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
                                if let Some(u) = add(&w, &mut self.stats, &name, 1, ((7 - slot / 7) as i32, (6 - slot % 7) as i32), 1, Some(slot), "minion", &[]) {
                                    crate::army_data::apply_overrides(&w, path, i, &u); // the army data's level, health and damage
                                }
                            }
                        }
                    }
                }
            }
            let mut sides: Vec<i64> = units.iter().map(team_of).collect();
            sides.sort();
            sides.dedup();
            let monsters: Vec<ObjRef> = if away.is_none() { units.iter().filter(|u| team_of(u) == 1).cloned().collect() } else { Vec::new() };
            let loot_events: Rc<std::cell::RefCell<Vec<LootEvent>>> = Rc::default();
            if sides.len() < 2 {
                let winner = sides.first().copied();
                let left0 = units.iter().filter(|u| team_of(u) == 0).map(tdmg).collect();
                let left1 = units.iter().filter(|u| team_of(u) == 1).map(tdmg).collect();
                arenas.push(ArenaRun {
                    home, away, ghost, over_home: over_home.is_some(), over_away: over_away.is_some(),
                    units, board: None, h0: Vec::new(), report: None, died: Vec::new(),
                    end_time: Some(0.0), monsters, loot_events, winner, left0, left1,
                });
                continue;
            }
            let board = Board::new(&w, &units, false);
            for (team, p, o) in [(0i64, Some(home), &over_home), (1, away, &over_away)] {
                let first = units.iter().find(|u| team_of(u) == team);
                if let (Some(p), Some(o), Some(army)) = (p, o, first.and_then(|u| crate::natives_board::army_of(&w, u))) {
                    outside_numbers(&w, &army, m, p, o);
                }
            }
            board.arena.set(home + 1);
            if ghost {
                board.ghost_team.set(Some(1));
            }
            if away.is_none() {
                board.neutral.borrow_mut().push(1);
            }
            if let Some(ch) = charms {
                let mut tn = std::collections::HashMap::new();
                for (team, p) in [(0i64, Some(home).filter(|_| over_home.is_none())), (1i64, away.filter(|_| over_away.is_none()))] {
                    if let Some(aw) = p.and_then(|p| ch.players.get(p)).and_then(|h| h.0.aw.borrow().clone()) {
                        tn.insert(team, crate::traits::numbers_of(&aw.traits));
                        let extra = crate::traits::extra_traits(&aw.army);
                        if let Some(first) = units.iter().find(|u| team_of(u) == team).filter(|_| !extra.is_empty()) {
                            if let Some(fa) = crate::natives_board::army_of(&w, first) {
                                for (t, n) in extra {
                                    crate::traits::add_extra_trait(&fa, &t, n);
                                }
                            }
                        }
                    }
                }
                *w.part::<crate::traits::TraitNumbers>("trait numbers").0.borrow_mut() = tn;
            }
            crate::traits::setup_traits(&w, &board, None);
            let home_augments: &[Name] = augments_by_player.get(home).map(|v| v.as_slice()).unwrap_or(&[]);
            let away_augments: &[Name] = away.and_then(|a| augments_by_player.get(a)).map(|v| v.as_slice()).unwrap_or(&[]);
            for (team, names) in [(0i64, home_augments), (1i64, if away.is_some() { away_augments } else { &[] })] {
                for name in names {
                    if crate::augments::add_augment_part(&w, &board, team, &Value::Str(*name), Some(crate::augments::Part::Fight)).is_none() {
                        *self.stats.no_data.entry(name.as_str().to_owned()).or_insert(0) += 1;
                    }
                }
            }
            let home_charms: &[Name] = charms_by_player.get(home).map(|v| v.as_slice()).unwrap_or(&[]);
            let away_charms: &[Name] = away.and_then(|a| charms_by_player.get(a)).map(|v| v.as_slice()).unwrap_or(&[]);
            for (team, names) in [(0i64, home_charms), (1i64, if away.is_some() { away_charms } else { &[] })] {
                for name in names {
                    if crate::charms::add_charm(&w, &board, team, &Value::Str(*name), None).is_none() {
                        *self.stats.no_data.entry(name.as_str().to_owned()).or_insert(0) += 1;
                    }
                }
            }
            crate::world::face_the_rest(&w, &board, &units);
            for u in &units {
                enter_combat(&w, u);
            }
            if away.is_none() {
                watch_monsters(&w, &monsters, &loot_events);
            }
            active_boards.push(board.clone());
            arenas.push(ArenaRun {
                home, away, ghost, over_home: over_home.is_some(), over_away: over_away.is_some(),
                units, board: Some(board), h0: Vec::new(), report: None, died: Vec::new(),
                end_time: None, monsters, loot_events, winner: None, left0: Vec::new(), left1: Vec::new(),
            });
        }

        order_copies(&w, charms, &origin);
        if !active_boards.is_empty() {
            Board::begin_many(&w, &active_boards, true);
            for ar in &mut arenas {
                if ar.board.is_some() {
                    ar.h0 = ar.units.iter().map(health).collect();
                    ar.died = vec![None; ar.units.len()];
                }
            }
            // the first combat update in the start frame (first_update_in_start_frame)
            if self.first_update_in_start_frame {
                w.start_frame_update(&active_boards);
            }
            let limit = ((w.phase_length + w.overtime_length) / self.step) as i64 + 2;
            let mut frames = 0;
            while active_boards.iter().any(|b| b.state.get() == 1) && frames < limit {
                w.tick(self.step);
                frames += 1;
                for ar in &mut arenas {
                    let Some(board) = &ar.board else { continue };
                    for (i, u) in ar.units.iter().enumerate() {
                        // (one that comes back to life did not die: as the two other ways to run a fight tell it)
                        let dead = u.ext_ref().and_then(|e| e.actor().map(|a| a.dead())).unwrap_or(false);
                        ar.died[i] = if dead { ar.died[i].or(Some(w.now.get() - board.start.get())) } else { None };
                    }
                    if ar.end_time.is_none() && board.state.get() != 1 {
                        ar.end_time = Some(w.now.get() - board.start.get());
                    }
                }
            }
            self.stats.frames += frames as u64;
            for ar in &mut arenas {
                let Some(board) = &ar.board else { continue };
                let elapsed = ar.end_time.unwrap_or_else(|| w.now.get() - board.start.get());
                // the report as the fight ended (fight_carried: before a timed-out board is resolved)
                ar.report = Some(report_of(&ar.units, &ar.h0, &ar.died, elapsed));
                if board.state.get() == 1 {
                    board.force_resolve(&w);
                }
                if elapsed >= w.phase_length + w.overtime_length - self.step {
                    self.stats.timeouts += 1;
                }
                // the combat phase's exit: EndAllCombats' teardown (Board::tear_down)
                board.tear_down(&w);
                ar.winner = board.winner.get();
                let stands = |u: &ObjRef, s: i64| {
                    team_of(u) == s
                        && !asc_of(u).unwrap().tags.has(n!("Combat.DoesNotBlockCombatResolution"))
                        && !u.props().get(&n!("@off_grid")).map_or(false, |v| v.truthy())
                };
                ar.left0 = board.alive().iter().filter(|u| stands(u, 0)).map(tdmg).collect();
                ar.left1 = board.alive().iter().filter(|u| stands(u, 1)).map(tdmg).collect();
                self.stats.game_seconds += elapsed;
            }
        }

        for (k, v) in w.vm.missing.borrow().iter() {
            *self.stats.missing.entry(k.clone()).or_insert(0) += v;
        }
        for (k, v) in w.vm.errors.borrow().iter() {
            *self.stats.errors.entry(k.clone()).or_insert(0) += v;
        }
        *w.log.borrow_mut() = None;
        if self.keep_log {
            self.logs.push(std::mem::take(&mut *log.borrow_mut()));
        }
        m.rand = std::mem::replace(&mut *w.rand.borrow_mut(), Box::new(Fixed(0)));

        let mut results = Vec::with_capacity(arenas.len());
        for ar in &mut arenas {
            if let Some(board) = &ar.board {
                if let Some(ch) = charms {
                    for (team, p) in [(0i64, Some(ar.home).filter(|_| !ar.over_home)), (1i64, if ar.ghost || ar.over_away { None } else { ar.away })] {
                        if let Some(aw) = p.and_then(|p| ch.players.get(p).and_then(|h| h.0.aw.borrow().clone())) {
                            if let Some(mine) = board.traits.borrow().get(&team) {
                                let list = crate::traits::numbers_kept(&aw.traits, mine);
                                crate::traits::put_numbers(&aw.traits, &list);
                                if let Some(p) = p {
                                    self.last_traits.push((p, list));
                                }
                            }
                        }
                    }
                }
            }
            self.last_pve = if ar.away.is_none() { Some((ar.monsters.len() as i64, ar.loot_events.borrow().clone())) } else { None };
            // a side alone fights nothing: seconds 0, no units (fight_carried's report)
            let report = ar.report.take().unwrap_or_default();
            self.last_round.push(ArenaOut { pve: self.last_pve.clone(), report: Some(report) });
            self.stats.fights += 1;
            if self.keep_fights {
                let hc: &[Name] = charms_by_player.get(ar.home).map(|v| v.as_slice()).unwrap_or(&[]);
                let ac: &[Name] = ar.away.and_then(|a| charms_by_player.get(a)).map(|v| v.as_slice()).unwrap_or(&[]);
                let ha: &[Name] = augments_by_player.get(ar.home).map(|v| v.as_slice()).unwrap_or(&[]);
                let aa: &[Name] = ar.away.and_then(|a| augments_by_player.get(a)).map(|v| v.as_slice()).unwrap_or(&[]);
                let mut rec = record(m, &self.overrides, ar.home, ar.away, rnd, hc, ac, ar.winner, &ar.left0, &ar.left1);
                rec["home_augments"] = serde_json::json!(ha.iter().map(|x| x.as_str()).collect::<Vec<_>>());
                rec["away_augments"] = serde_json::json!(aa.iter().map(|x| x.as_str()).collect::<Vec<_>>());
                self.fights_log.push(rec);
            }
            results.push(FightResult {
                home_won: match ar.winner {
                    Some(0) => Some(true),
                    Some(1) => Some(false),
                    _ => None,
                },
                home_left: std::mem::take(&mut ar.left0),
                away_left: std::mem::take(&mut ar.left1),
            });
        }
        self.stats.seconds += t0.elapsed().as_secs_f64();
        drop(arenas);
        drop(active_boards);
        drop(w);
        results
    }

    /// Run all fights of a combat round directly on `charms.shared.world` using every player's persistent unit, item, trait,
    /// augment, charm, and army actors. Visitors move onto the host's arena mirrored `(7 - row, 6 - col)` and return to their
    /// home arena at combat end; ghost fights clone via `create_ghost_army`. No world of its own and no copies of the units.
    #[allow(clippy::too_many_arguments)]
    fn fight_round_one_world(
        &mut self,
        m: &mut Match,
        fights: &[(usize, Option<usize>, f64, bool)],
        rnd: &Round,
        charms_by_player: &[Vec<Name>],
        augments_by_player: &[Vec<Name>],
        ch: &crate::charms_match::EngineCharms,
    ) -> Vec<FightResult> {
        let mut f = self.deploy(m, fights, rnd, charms_by_player, augments_by_player, ch);
        self.start_fights(m, ch, &mut f);
        while self.fight_frame(m, ch, &mut f) {}
        self.finish_fights(m, ch, f)
    }

    /// The sides of a pairing. A board from outside always visits; where the other side is no player's own army either (a ghost,
    /// another board from outside), the host fields his own army: a fight needs one army of the match's.
    fn sides(&self, &(home, away, _, ghost): &tft_match::frame::Pairing) -> Sides {
        let board = |p: usize| self.overrides.get(&p).cloned();
        match (away.and_then(board), away, board(home)) {
            (Some(o), ..) => Sides { home, away, ghost: true, outside: Some(o), flipped: false },
            (None, Some(a), Some(o)) if !ghost => Sides { home: a, away: Some(home), ghost: true, outside: Some(o), flipped: true },
            _ => Sides { home, away, ghost, outside: None, flipped: false },
        }
    }

    /// Whether player p fights these pairings with his board from outside (he has one, and does not field his own army as a host: `sides`).
    pub fn fights_outside(&self, pairs: &[tft_match::frame::Pairing], p: usize) -> bool {
        let his = pairs.iter().find(|f| f.0 == p || (f.1 == Some(p) && !f.3)).map(|f| self.sides(f));
        self.overrides.contains_key(&p) && his.is_none_or(|s| s.home != p)
    }

    /// The first part of a round's fights: every fighting army on its fight's board (phase 8; the phase's rest is run by whoever
    /// calls, or by start_fights).
    pub fn deploy(
        &mut self,
        m: &mut Match,
        fights: &[tft_match::frame::Pairing],
        rnd: &Round,
        charms_by_player: &[Vec<Name>],
        augments_by_player: &[Vec<Name>],
        ch: &crate::charms_match::EngineCharms,
    ) -> RoundFights {
        self.last_round.clear();
        self.last_traits.clear();
        let t0 = std::time::Instant::now();
        let w = ch.shared.world.clone();
        ch.leave_fights(m); // (the last round's, when no phase after it was told)
        w.round_tick_first.set(self.first_update_in_start_frame);

        // a planning still running (a caller that told no phase after it) ends at home, before the armies are deployed
        if w.phase.get() == crate::charms_match::PLANNING {
            ch.wait_all(m, 1e9, Some(rnd));
        }

        // Ensure every participating player has an up-to-date persistent ArmyWorld (units + items) in `w`.
        let mut participants: Vec<usize> = Vec::new();
        for &(home, away, _, _) in fights {
            if !participants.contains(&home) {
                participants.push(home);
            }
            if let Some(a) = away {
                if !participants.contains(&a) {
                    participants.push(a);
                }
            }
        }
        if w.phase.get() == crate::world::PHASE_COMBAT {
            let mut pending = ch.shared.pending_trait_restore.borrow_mut();
            for &p in &participants {
                if !pending.contains(&p) {
                    pending.push(p);
                }
            }
        }
        for &p in &participants {
            ch.make_army(m, p, rnd);
        }
        let sides: Vec<Sides> = fights.iter().map(|f| self.sides(f)).collect();
        let own = Default::default();
        let boards = match self.keep_fights {
            true => sides.iter().map(|f| (board_told(m, &own, f.home), f.away.map(|a| board_told(m, if f.outside.is_some() { &self.overrides } else { &own }, a)))).collect(),
            false => Vec::new(),
        };
        let lasting = match self.keep_fights {
            true => sides.iter().map(|f| (lasting_told(m, ch, f.home), f.away.map(|a| if f.outside.is_some() { serde_json::Value::Null } else { lasting_told(m, ch, a) }))).collect(),
            false => Vec::new(),
        };

        // The actors before the fights: what the fights made and no army holds (PvE monsters, the ghost army and its units,
        // projectiles, the combat's trait actors) goes after them; an army's actor goes by its Lifetime (natives_more.rs
        // army_lifetimes).
        // (the monsters are of the fights, though they stand since the planning arrival)
        let pre_actors = {
            let monsters = ch.shared.monsters.borrow();
            let theirs = |a: &ObjRef| monsters.iter().any(|x| Rc::ptr_eq(&x.army, a) || x.units.iter().any(|u| Rc::ptr_eq(u, a)));
            ActorSet::of(&w.actors.borrow().iter().filter(|a| !theirs(a)).cloned().collect::<Vec<_>>())
        };

        w.stage.set(rnd.stage as i64);
        w.round.set(rnd.number as i64);
        w.part::<crate::natives_gas::Pvp>("pvp").0.set(Some(rnd.matchmade));

        let log = Rc::new(std::cell::RefCell::new(Vec::new()));
        if self.keep_log {
            let l2 = log.clone();
            *w.log.borrow_mut() = Some(Box::new(move |e| l2.borrow_mut().push(e)));
        }

        let team_of = |u: &ObjRef| u.ext_ref().unwrap().actor().unwrap().team.get();
        let mut nn = 0i64;
        let mut snaps: Vec<UnitSnap> = Vec::new();
        let mut off_grid: Vec<(ObjRef, Option<Rc<Board>>)> = Vec::new();
        let mut side_restores: Vec<SideRestore> = Vec::new();
        let mut arenas: Vec<ArenaRun> = Vec::with_capacity(fights.len());
        let mut active_boards: Vec<Rc<Board>> = Vec::new();
        let mut combat_boards: Vec<Rc<Board>> = Vec::new();

        let snapshot_unit = |u: &ObjRef, home_board: Option<Rc<Board>>, home_arena: usize, home_coord: (i32, i32)| -> UnitSnap {
            UnitSnap { unit: u.clone(), home_board, home_arena, home_coord }
        };

        for (Sides { home, away, ghost, outside, flipped }, pair) in sides.into_iter().zip(fights) {
            let host_arena = home + 1;
            w.grid.arena.set(host_arena);
            let mut units: Vec<ObjRef> = Vec::new();
            let mut monsters: Vec<ObjRef> = Vec::new();
            let mut monster_army: Option<MonsterArmy> = None;
            let home_aw = ch.players[home].0.aw.borrow().clone().unwrap();
            let home_board_prev = home_aw.board.borrow().clone();

            // an army's entries in its list's order: the board's, each with its hex, and those off the grid, whose first is the
            // augment prop (made with the army)
            let entries = |p: usize| -> Vec<(tft_match::shop::UnitId, Option<(i32, i32)>)> {
                let a = &m.players[p].shop.army;
                a.listed().into_iter().filter(|id| a.board.contains(id) || a.off_grid.contains(id)).map(|id| (id, a.units[id].coord)).collect()
            };
            // who joins the fight on no hex: in the fight's list, not among the units its report and its result count
            let mut aside: Vec<ObjRef> = Vec::new();
            let mut listed: Vec<ObjRef> = Vec::new();
            let mut join_aside = |u: &ObjRef, team: i64, home: Option<Rc<Board>>, listed: &mut Vec<ObjRef>| {
                if crate::augments::joins_off_grid(&w, u, team) {
                    off_grid.push((u.clone(), home));
                    aside.push(u.clone());
                    listed.push(u.clone());
                }
            };
            // Team 0: home player's persistent board unit actors
            if let Some(p) = crate::augments::prop_of(&w, &Value::Obj(home_aw.army.clone())) {
                join_aside(&p, 0, home_board_prev.clone(), &mut listed);
            }
            for (id, c) in entries(home) {
                if let Some((_, u)) = home_aw.units.borrow().iter().find(|(uid, _)| *uid == id) {
                    let Some(c) = c else {
                        join_aside(u, 0, home_board_prev.clone(), &mut listed);
                        continue;
                    };
                    listed.push(u.clone());
                    snaps.push(snapshot_unit(u, home_board_prev.clone(), host_arena, c));
                    let e = u.ext_ref().unwrap();
                    let ac = e.actor().unwrap();
                    ac.team.set(0);
                    ac.coord.set(Some(c));
                    ac.shown.set(Some(c));
                    ac.pos.set(w.grid.position_for(host_arena, c));
                    crate::natives_tft::grid_placed(&w, u, ac.pos.get());
                    ac.home_slot.set((c.0 * 7 + c.1) as i64);
                    crate::world::face_the_fight(&w, u);
                    ac.left.set(false);
                    ac.destroyed.set(false);
                    units.push(u.clone());
                }
            }

            // Team 1: away player's persistent units (normal PvP), CreateGhostArmy (ghost), or PvE monsters
            let mut ghost_made: Option<Ghost> = None;
            let mut away_aw_opt: Option<Rc<crate::charms_match::ArmyWorld>> = None;
            match away {
                Some(p) if outside.is_some() => {
                    let g = outside_army(&w, outside.as_ref().unwrap(), m, p, host_arena, &mut nn, &mut self.stats, self.ages);
                    units.extend(g.units.iter().cloned());
                    listed.extend(g.listed.iter().cloned());
                    ghost_made = Some(g);
                }
                Some(aw_idx) if !ghost => {
                    let away_aw = ch.players[aw_idx].0.aw.borrow().clone().unwrap();
                    let away_board_prev = away_aw.board.borrow().clone();
                    let away_arena = aw_idx + 1;
                    if let Some(p) = crate::augments::prop_of(&w, &Value::Obj(away_aw.army.clone())) {
                        join_aside(&p, 1, away_board_prev.clone(), &mut listed);
                    }
                    for (id, c) in entries(aw_idx) {
                        if let Some((_, u)) = away_aw.units.borrow().iter().find(|(uid, _)| *uid == id) {
                            let Some(c) = c else {
                                join_aside(u, 1, away_board_prev.clone(), &mut listed);
                                continue;
                            };
                            listed.push(u.clone());
                            snaps.push(snapshot_unit(u, away_board_prev.clone(), away_arena, c));
                            let mc = (7 - c.0, 6 - c.1);
                            let e = u.ext_ref().unwrap();
                            let ac = e.actor().unwrap();
                            ac.team.set(1);
                            ac.coord.set(Some(mc));
                            ac.shown.set(Some(mc));
                            ac.pos.set(w.grid.position_for(host_arena, mc));
                            crate::natives_tft::grid_placed(&w, u, ac.pos.get());
                            ac.home_slot.set((c.0 * 7 + c.1) as i64);
                            crate::world::face_the_fight(&w, u);
                            ac.left.set(false);
                            ac.destroyed.set(false);
                            units.push(u.clone());
                        }
                    }
                    away_aw_opt = Some(away_aw);
                }
                Some(aw_idx) => {
                    // Ghost fight: the visitor is a clone of the source player's army
                    let away_aw = ch.players[aw_idx].0.aw.borrow().clone().unwrap();
                    let shop = &m.players[aw_idx].shop;
                    let most = ch.players[aw_idx].0.team_numbers(shop).1;
                    let g = create_ghost_army(&w, &away_aw, &shop.army, (most, &m.rules.overflowed(&shop.army, most)), host_arena);
                    units.extend(g.units.iter().cloned());
                    listed.extend(g.listed.iter().cloned());
                    aside.extend(g.listed.iter().filter(|u| crate::augments::case_off_grid(u)).cloned());
                    ghost_made = Some(g);
                    away_aw_opt = Some(away_aw);
                }
                None => {
                    // (they stand here since the round's planning arrival; made now in a round that was told no phase)
                    let waiting = {
                        let mut l = ch.shared.monsters.borrow_mut();
                        let i = l.iter().position(|x| x.host == home);
                        i.map(|i| l.remove(i))
                    };
                    monster_army = waiting.or_else(|| MonsterArmy::make(&w, &m.rules, rnd, home, &mut nn));
                    if let Some(x) = &monster_army {
                        for name in &x.no_data {
                            *self.stats.no_data.entry(name.clone()).or_insert(0) += 1;
                        }
                        for u in &x.units {
                            crate::world::face_the_fight(&w, u); // (at phase 8)
                        }
                        monsters = x.units.clone();
                        units.extend(x.units.iter().cloned());
                        listed.extend(x.units.iter().cloned());
                    }
                }
            }

            let loot_events: Rc<std::cell::RefCell<Vec<LootEvent>>> = Rc::default();
            // (every host's fight is one, whoever stands in it: both armies are added without asking for units; where one side
            // has nobody, or neither has, the first update ends it)
            let board = Board::new(&w, &listed, false);
            board.arena.set(host_arena);
            combat_boards.push(board.clone());
            board.with_benches();
            if ghost && outside.is_none() {
                board.ghost_team.set(Some(1));
            }
            if away.is_none() {
                board.neutral.borrow_mut().push(1);
            }

            // Attach persistent armies, augments, and charms to the combat board
            let home_augs: Vec<ObjRef> = home_board_prev.as_ref().map(|b| b.augment_actors.borrow().get(&0).cloned().unwrap_or_default()).unwrap_or_default();
            let home_charms: Vec<ObjRef> = home_board_prev.as_ref().map(|b| b.charm_actors.borrow().get(&0).cloned().unwrap_or_default()).unwrap_or_default();
            if let Some(x) = &monster_army {
                board.armies.borrow_mut().insert(1, x.army.clone());
                *x.army.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&board));
            }
            board.armies.borrow_mut().insert(0, home_aw.army.clone());
            *home_aw.army.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&board));
            home_aw.army.ext_ref().unwrap().actor().unwrap().team.set(0);
            let home_augments: Vec<Name> = home_augs.iter().filter_map(|a| a.ext_ref()?.actor()?.data.borrow().as_ref().map(|d| d.name)).collect();
            if !home_augs.is_empty() {
                let datas: Vec<Value> = home_augs.iter().map(|a| a.ext_ref().unwrap().actor().unwrap().data.borrow().clone().map(Value::Obj).unwrap_or(Value::None)).collect();
                board.augments.borrow_mut().insert(0, datas);
                board.augment_actors.borrow_mut().insert(0, home_augs.clone());
                for a in &home_augs {
                    let ext = a.ext_ref().unwrap();
                    let ac = ext.actor().unwrap();
                    ac.team.set(0);
                    *ac.board.borrow_mut() = Some(Rc::downgrade(&board));
                }
            }
            if !home_charms.is_empty() {
                board.charm_actors.borrow_mut().insert(0, home_charms.clone());
                for c in &home_charms {
                    let ext = c.ext_ref().unwrap();
                    let ac = ext.actor().unwrap();
                    ac.team.set(0);
                    *ac.board.borrow_mut() = Some(Rc::downgrade(&board));
                }
            }
            side_restores.push(SideRestore {
                aw: home_aw.clone(),
                army: home_aw.army.clone(),
                home_board: home_board_prev.clone(),
                augments: home_augs,
                charms: home_charms,
            });

            if let Some(g) = &ghost_made {
                board.armies.borrow_mut().insert(1, g.army.clone());
                *g.army.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&board));
            } else if let Some(away_aw) = &away_aw_opt {
                let away_board_prev = away_aw.board.borrow().clone();
                let away_augs: Vec<ObjRef> = away_board_prev.as_ref().map(|b| b.augment_actors.borrow().get(&0).cloned().unwrap_or_default()).unwrap_or_default();
                let away_charms: Vec<ObjRef> = away_board_prev.as_ref().map(|b| b.charm_actors.borrow().get(&0).cloned().unwrap_or_default()).unwrap_or_default();
                board.armies.borrow_mut().insert(1, away_aw.army.clone());
                *away_aw.army.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&board));
                away_aw.army.ext_ref().unwrap().actor().unwrap().team.set(1);
                away_aw.seat_bench(&w);
                if !away_augs.is_empty() {
                    let datas: Vec<Value> = away_augs.iter().map(|a| a.ext_ref().unwrap().actor().unwrap().data.borrow().clone().map(Value::Obj).unwrap_or(Value::None)).collect();
                    board.augments.borrow_mut().insert(1, datas);
                    board.augment_actors.borrow_mut().insert(1, away_augs.clone());
                    for a in &away_augs {
                        let ext = a.ext_ref().unwrap();
                        let ac = ext.actor().unwrap();
                        ac.team.set(1);
                        *ac.board.borrow_mut() = Some(Rc::downgrade(&board));
                    }
                }
                if !away_charms.is_empty() {
                    board.charm_actors.borrow_mut().insert(1, away_charms.clone());
                    for c in &away_charms {
                        let ext = c.ext_ref().unwrap();
                        let ac = ext.actor().unwrap();
                        ac.team.set(1);
                        *ac.board.borrow_mut() = Some(Rc::downgrade(&board));
                    }
                }
                side_restores.push(SideRestore {
                    aw: away_aw.clone(),
                    army: away_aw.army.clone(),
                    home_board: away_board_prev,
                    augments: away_augs,
                    charms: away_charms,
                });
            }

            // Update item actors' team & board to match their unit on the combat board
            for u in &units {
                let ut = team_of(u);
                for it in crate::items::items_of(&Value::Obj(u.clone())) {
                    if let Some(e) = it.ext_ref() {
                        if let Some(ac) = e.actor() {
                            ac.team.set(ut);
                            *ac.board.borrow_mut() = Some(Rc::downgrade(&board));
                        }
                    }
                }
            }

            // Each real participant's trait actors come along with their counts, levels, abilities and effects as they stand
            // (deploying changes nothing); a ghost's and the monsters' are made now, under live shop contexts.
            ch.in_all_ctx(m, || {
                {
                    let mut pending = ch.shared.pending_trait_restore.borrow_mut();
                    pending.retain(|&p| p != home && (ghost || away != Some(p)));
                }
                // a ghost's trait actors take their numbers from the source's own (traits.rs)
                w.part::<crate::traits::TraitNumbers>("trait numbers").0.borrow_mut().clear();
                if let (Some(g), Some(away_aw)) = (&ghost_made, &away_aw_opt) {
                    crate::items::army_picks_again(&w, &g.army); // (its deploy)
                    g.tell_clones(&w, &board, away_aw);
                }
                let mut kept_teams: Vec<(i64, &crate::traits::KeptTraits)> = vec![(0i64, &home_aw.traits)];
                if !ghost {
                    if let Some(away_aw) = &away_aw_opt {
                        kept_teams.push((1i64, &away_aw.traits));
                    }
                }
                crate::traits::setup_traits_combat(&w, &board, &kept_teams, away_aw_opt.as_ref().filter(|_| ghost).map(|a| &a.traits));
                if let (Some(g), Some(o)) = (&ghost_made, &outside) {
                    for name in &o.augments {
                        if crate::augments::add_augment_part(&w, &board, 1, &Value::Str(*name), Some(crate::augments::Part::Fight)).is_none() {
                            *self.stats.no_data.entry(name.as_str().to_owned()).or_insert(0) += 1;
                        }
                    }
                    w.refresh_army(&g.army);
                }
                if let (Some(g), Some(away_aw)) = (&ghost_made, &away_aw_opt) {
                    g.charms_of(&w, &board, away_aw);
                    // the ghost's trait effects look for their targets again, the units its own scripts have just made among
                    // them; then the source's grid slot modifiers
                    w.refresh_army(&g.army);
                    crate::natives_board::copy_slot_modifiers(&w, &away_aw.army, &g.army);
                }
                // each player's army deployed: RefreshArmy, its target effects on this board's units and hexes
                for (team, _) in &kept_teams {
                    if let Some(a) = board.armies.borrow().get(team).cloned() {
                        crate::natives_board::reseat_slot_modifiers(&w, &a);
                        crate::items::army_picks_again(&w, &a);
                        w.refresh_army(&a);
                    }
                }
                // what the scripts of this set-up put on the board fights too (a ghost Rakan's clones)
                crate::world::face_the_rest(&w, &board, &units);
                for u in board.alive() {
                    if !crate::augments::case_off_grid(&u) && !units.iter().any(|x| Rc::ptr_eq(x, &u)) {
                        units.push(u);
                    }
                }
                for u in units.iter().chain(&aside) {
                    // each army actor that joins a combat first loses one count of the loose tag Combat.ActiveLastCombat (the
                    // last combat's end put it on: Board::end_actors)
                    if let Some(s) = asc_of(u) {
                        if s.tags.has_exact(n!("Combat.ActiveLastCombat")) {
                            s.tags.remove1(&w, n!("Combat.ActiveLastCombat"));
                        }
                    }
                    enter_combat(&w, u);
                }
            });
            let deaths = if away.is_none() { Some(watch_monsters(&w, &monsters, &loot_events)) } else { None };
            active_boards.push(board.clone());
            arenas.push(ArenaRun {
                home, away, ghost, own: !pair.3, flipped, home_augments, units, board: Some(board), armies: Vec::new(), h0: Vec::new(), died: Vec::new(), report: None, deaths, end_time: None, monsters, loot_events, winner: None, left0: Vec::new(), left1: Vec::new(),
            });
        }

        self.stats.seconds += t0.elapsed().as_secs_f64();
        RoundFights {
            rnd: rnd.clone(),
            fights: fights.to_vec(),
            charms_by_player: charms_by_player.to_vec(),
            augments_by_player: augments_by_player.to_vec(),
            participants,
            pre_actors,
            snaps,
            off_grid,
            side_restores,
            active_boards,
            combat_boards,
            arenas,
            log,
            frames: 0,
            boards,
            lasting,
            told: Vec::new(),
        }
    }

    /// The fights begin: phase 9 is entered (what is left of phase 8 is run first) and, with first_update_in_start_frame, the
    /// first combat update runs in the start frame.
    pub fn start_fights(&mut self, m: &mut Match, ch: &crate::charms_match::EngineCharms, f: &mut RoundFights) {
        let t0 = std::time::Instant::now();
        let w = ch.shared.world.clone();
        self.twin_begun = if self.twins > 0 { self.fight_twins(m, ch, f) } else { Vec::new() };
        let RoundFights { rnd, fights, active_boards, arenas, boards, told, .. } = f;
        let rnd: &Round = rnd;
        // The combat phase is entered now, with every fighting army on its board (the game deploys them in phase 8), so
        // its trait and unit abilities start there; nothing when the world is in it already.
        ch.phase_all(m, crate::world::PHASE_COMBAT as u32, rnd);
        let army = |p: &usize| ch.players.get(*p)?.0.aw.borrow().as_ref().map(|a| a.army.clone());
        *w.part::<crate::world::RoundEntries>("round entries").0.borrow_mut() = m.entries.iter().filter_map(army).collect();

        if !active_boards.is_empty() {
            ch.in_all_ctx(m, || {
                // each army's deploy onto its fight's board ends with its own event
                for b in active_boards.iter() {
                    let armies: Vec<ObjRef> = b.armies.borrow().values().cloned().collect();
                    for a in &armies {
                        crate::asc::army_or_death_told(&w, a);
                    }
                }
                Board::begin_many(&w, active_boards, true);
                let health = |u: &ObjRef| asc_of(u).unwrap().value(n!("Health"));
                for ar in arenas.iter_mut() {
                    if ar.board.is_some() {
                        ar.h0 = ar.units.iter().map(health).collect();
                        ar.died = vec![None; ar.units.len()];
                    }
                }
            });
            // (what the rows say of each side: its actors as the fight begins, before the first update)
            if self.keep_fights {
                let team_of = |u: &ObjRef| u.ext_ref().unwrap().actor().unwrap().team.get();
                *told = arenas.iter().zip(boards.iter()).map(|(ar, b)| {
                    let mut t = serde_json::json!({});
                    let of = |team: i64| -> Vec<ObjRef> { ar.units.iter().filter(|u| team_of(u) == team).cloned().collect() };
                    crate::row_told::side(&w, m, "home", ar.home, &b.0, &of(0), &mut t);
                    if let (Some(a), Some(b)) = (ar.away, &b.1) {
                        crate::row_told::side(&w, m, "away", a, b, &of(1), &mut t);
                    }
                    t
                }).collect();
            }
            // the first combat update in the start frame (elapsed 0), after the combat's start
            if self.first_update_in_start_frame {
                ch.in_all_ctx(m, || w.start_frame_update(active_boards));
            }
            // each fight is told, recorded (and a ghost's damage paid) in the frame it ends, at the end of that frame's combat
            // update, while the other boards fight on
        }
        self.fights_over(ch, m, rnd, fights, arenas);
        self.stats.seconds += t0.elapsed().as_secs_f64();
    }

    /// `twins`: each fight of two armies tried outside the match first. What the first try's actors were as it began.
    fn fight_twins(&mut self, m: &mut Match, ch: &crate::charms_match::EngineCharms, f: &RoundFights) -> Vec<(usize, Vec<crate::carry::Pair>, crate::carry::Told)> {
        let mut out = Vec::new();
        self.twin_winners.clear();
        for (i, &(home, away, _, ghost)) in f.fights.iter().enumerate() {
            // (a board from outside is no army of the match: nothing to compare)
            let outside = |p: usize| self.overrides.contains_key(&p);
            let Some(a) = away.filter(|&a| !ghost && !outside(home) && !outside(a)) else { continue };
            for rep in 0..self.twins {
                let mut by = EngineFight::new(self.image.clone());
                (by.nothing_back, by.keep_begin, by.first_update_in_start_frame) = (true, rep == 0, self.first_update_in_start_frame);
                let seed = ((f.rnd.stage as u128) << 40) | ((f.rnd.number as u128) << 32) | ((home as u128) << 16) | rep as u128;
                let saved = std::mem::replace(&mut m.rand, Box::new(tft_rng::PyRandom::new(seed)));
                let r = by.fight_carried(m, home, away, &f.rnd, &f.charms_by_player[home], &f.charms_by_player[a], &f.augments_by_player[home], &f.augments_by_player[a], false, Some(ch));
                m.rand = saved;
                self.twin_seconds.0 += 1;
                self.twin_seconds.1 += by.stats.seconds;
                self.twin_winners.entry(i).or_default().push(r.home_won.map(|x| if x { 0 } else { 1 }));
                out.extend(by.begun.take().map(|(p, t)| (home, p, t)));
            }
        }
        out
    }

    /// One frame of the fights. False (and no frame): they are all over.
    pub fn fight_frame(&mut self, m: &mut Match, ch: &crate::charms_match::EngineCharms, f: &mut RoundFights) -> bool {
        let w = ch.shared.world.clone();
        // (a match given from outside can have longer frames than this step)
        let limit = ((w.phase_length + w.overtime_length) / self.step.min(STEP)) as i64 + 2;
        if f.frames >= limit || !f.active_boards.iter().any(|b| b.state.get() == 1) {
            return false;
        }
        let t0 = std::time::Instant::now();
        let RoundFights { rnd, fights, arenas, frames, .. } = f;
        Self::hits_land(ch, m, rnd, w.now.get() + self.step, arenas);
        let pass = ch.in_all_ctx(m, || w.tick_to_combats(self.step));
        *frames += 1;
        if *frames == 2 {
            for (home, pairs, copies) in std::mem::take(&mut self.twin_begun) {
                self.twin_notes.extend(crate::carry::differences(&crate::carry::told_all(&pairs, false), &copies).into_iter().map(|d| (home, d)));
            }
        }
        for ar in arenas.iter_mut() {
            ar.note_deaths(&w);
        }
        self.fights_over(ch, m, rnd, fights, arenas);
        ch.in_all_ctx(m, || w.tick_rest(pass, self.step));
        self.stats.seconds += t0.elapsed().as_secs_f64();
        true
    }

    /// The fights are over: what is left of them is ended, told and taken into the match. Their results, in the pairings' order.
    pub fn finish_fights(&mut self, m: &mut Match, ch: &crate::charms_match::EngineCharms, f: RoundFights) -> Vec<FightResult> {
        let t0 = std::time::Instant::now();
        let w = ch.shared.world.clone();
        let RoundFights { rnd, fights, charms_by_player, augments_by_player, participants, pre_actors, snaps, off_grid, side_restores, active_boards, combat_boards, mut arenas, log, frames, boards, lasting, told } = f;
        let rnd = &rnd;
        if !active_boards.is_empty() {
            self.stats.frames += frames as u64;
            // (the phase's own end ends what is left, World::set_phase; a fight the frame limit alone stops is ended here)
            if active_boards.iter().any(|b| b.state.get() == 1) {
                ch.in_all_ctx(m, || {
                    for b in &active_boards {
                        b.force_resolve(&w);
                    }
                });
            }
            self.fights_over(ch, m, rnd, &fights, &mut arenas);
        }

        // Persist updated trait numbers back into each player's ArmyWorld::traits
        for ar in &arenas {
            if let Some(board) = &ar.board {
                for (team, p) in [(0i64, Some(ar.home)), (1i64, if ar.ghost { None } else { ar.away })] {
                    if let Some(aw) = p.and_then(|p| ch.players.get(p)).and_then(|h| h.0.aw.borrow().clone()) {
                        if let Some(mine) = board.traits.borrow().get(&team) {
                            let list = crate::traits::numbers_kept(&aw.traits, mine);
                            crate::traits::put_numbers(&aw.traits, &list);
                            self.last_traits.push((p.unwrap(), list));
                        }
                    }
                }
            }
            // the loot's death listener of a fight against monsters goes with the fight
            if let Some(l) = ar.deaths.as_ref() {
                w.death_listeners.borrow_mut().retain(|x| !Rc::ptr_eq(x, l));
            }
        }

        for (k, v) in w.vm.missing.borrow().iter() {
            *self.stats.missing.entry(k.clone()).or_insert(0) += v;
        }
        for (k, v) in w.vm.errors.borrow().iter() {
            *self.stats.errors.entry(k.clone()).or_insert(0) += v;
        }
        *w.log.borrow_mut() = None;
        if self.keep_log {
            self.logs.push(std::mem::take(&mut *log.borrow_mut()));
        }

        // the boards stand as they are, the units on them out of combat, what is in the air flying on, until the departure (phase
        // 12) takes every army off its board and ends the monsters' and the ghost army (charms_match.rs phase_all,
        // EngineCharms::leave_fights)
        let since = ActorSet::of(&w.actors.borrow());
        *ch.shared.fights_left.borrow_mut() = Some(FightsLeft { pre_actors, since, snaps, off_grid, side_restores, combat_boards });

        // what the fights' scripts handed out (gold, units, loot: the grants) taken into the match from its one world
        for &p in &participants {
            ch.take_player(m, p);
        }

        let mut results = Vec::with_capacity(arenas.len());
        for (i, ar) in arenas.iter_mut().enumerate() {
            self.last_pve = if ar.away.is_none() { Some((ar.monsters.len() as i64, ar.loot_events.borrow().clone())) } else { None };
            let mut report = ar.report.take().unwrap_or_default();
            self.stats.fights += 1;
            if self.keep_fights {
                let hc: &[Name] = charms_by_player.get(ar.home).map(|v| v.as_slice()).unwrap_or(&[]);
                let ac: &[Name] = ar.away.and_then(|a| charms_by_player.get(a)).map(|v| v.as_slice()).unwrap_or(&[]);
                // (the host fields his own army whatever board he has from outside: Sides)
                let own = ar.home_augments.clone();
                let ha: &[Name] = if self.overrides.contains_key(&ar.home) { &own } else { augments_by_player.get(ar.home).map(|v| v.as_slice()).unwrap_or(&[]) };
                let aa: &[Name] = ar.away.and_then(|a| augments_by_player.get(a)).map(|v| v.as_slice()).unwrap_or(&[]);
                let mut rec = record(m, &self.overrides, ar.home, ar.away, rnd, hc, ac, ar.winner, &ar.left0, &ar.left1);
                rec["home_augments"] = serde_json::json!(ha.iter().map(|x| x.as_str()).collect::<Vec<_>>());
                rec["away_augments"] = serde_json::json!(aa.iter().map(|x| x.as_str()).collect::<Vec<_>>());
                if let Some((h, a)) = boards.get(i) {
                    (rec["home"], rec["away"]) = (h.clone(), a.clone().unwrap_or_default());
                }
                if let Some(t) = told.get(i).and_then(|t| t.as_object()) {
                    for (k, v) in t {
                        rec[k.as_str()] = v.clone();
                    }
                    crate::row_told::of_match(m, &mut rec);
                }
                if let Some((h, a)) = lasting.get(i) {
                    (rec["home_lasting"], rec["away_lasting"]) = (h.clone(), a.clone().unwrap_or_default());
                }
                went_told(&mut rec, &report);
                if let Some(t) = self.twin_winners.get(&i) {
                    rec["twins"] = serde_json::json!(t);
                }
                (rec["home_player"], rec["away_player"], rec["ghost"]) = (ar.home.into(), ar.away.into(), (!ar.own).into());
                self.fights_log.push(rec);
            }
            if ar.flipped {
                report.units.iter_mut().for_each(|u| u.side = 1 - u.side);
            }
            self.last_round.push(ArenaOut { pve: self.last_pve.clone(), report: Some(report) });
            results.push(ar.result());
        }
        self.stats.seconds += t0.elapsed().as_secs_f64();
        results
    }

    /// What is done for every fight that is over and not told yet (at the end of the update, one fight after the other): the
    /// scripts that wait for the fight's end (both armies', the last bound first), then the player damage: the damage of both
    /// sides is worked out, the host's result is recorded and told, then the visitor's; against a ghost the damage is paid at
    /// once (no tactician, no ceremony), for any other a ceremony begins (ceremony.rs); last the win's gold.
    fn fights_over(&mut self, ch: &crate::charms_match::EngineCharms, m: &mut Match, rnd: &Round, fights: &[tft_match::frame::Pairing], arenas: &mut [ArenaRun]) {
        let w = ch.shared.world.clone();
        for (i, fight) in fights.iter().enumerate() {
            let ar = &mut arenas[i];
            if ar.end_time.is_some() || ar.board.as_ref().is_some_and(|b| b.state.get() == 1) {
                continue;
            }
            let elapsed = ar.ended(&w);
            if ar.board.is_some() {
                self.stats.game_seconds += elapsed;
                if elapsed >= w.phase_length + w.overtime_length - self.step {
                    self.stats.timeouts += 1;
                }
            }
            ch.fight_resolved(m, &ar.armies);
            let entries = m.fight_entries(rnd, fight, &ar.result());
            ch.pending_damage(&entries);
            let hurt: Vec<usize> = entries.iter().filter(|(_, e)| e.received > 0.0).map(|(p, _)| *p).collect();
            for (p, e) in entries {
                let told = m.record_side(rnd, p, e);
                ch.round_result(m, p, rnd, told);
            }
            if fight.3 {
                for hit in m.hits(rnd, fight) {
                    Self::pay(ch, m, rnd, &hit, arenas);
                }
            } else if ch.shared.record_play.get() {
                // (where the match's clock is given from outside, no frame passes in its phases for a hit to land in)
                for hit in m.hits(rnd, fight) {
                    Self::pay(ch, m, rnd, &hit, arenas);
                }
            } else {
                let hits = m.hits(rnd, fight);
                let army = |p: usize| ch.players[p].0.aw.borrow().as_ref().map(|a| a.army.clone());
                let tactician = |p: usize| army(p).and_then(|a| crate::tactician::of_army(&w, &a));
                let sides = [arenas[i].left_of(0), arenas[i].left_of(1)];
                for p in hurt {
                    let foe = [Some(fight.0), fight.1].into_iter().flatten().find(|&q| q != p);
                    let theirs: Vec<Hit> = hits.iter().filter(|h| h.target == Some(p)).copied().collect();
                    let from = |h: &Hit| match h.from {
                        Some(u) => sides[if p == fight.0 { 1 } else { 0 }].get(u).cloned(),
                        None => foe.and_then(tactician),
                    };
                    crate::ceremony::hits_leave(&w, &theirs, &from, tactician(p), foe.is_none());
                    crate::ceremony::plays(&w, foe.map_or_else(|| crate::ceremony::of_monsters(&w), |q| ch.players[q].0.boom_seconds()));
                }
            }
            m.win_gold(rnd, fight);
            m.recorded.insert(fight.0);
        }
    }

    /// One hit paid, and told; whoever it kills.
    fn pay(ch: &crate::charms_match::EngineCharms, m: &mut Match, rnd: &Round, hit: &Hit, arenas: &[ArenaRun]) {
        if let Some(paid) = m.take_hit(hit) {
            ch.damage_paid(m, rnd, &paid);
        }
        Self::deaths(ch, m, rnd, arenas);
    }

    /// The hits that arrive in the frame at `at` (ceremony.rs). Missiles move before the frame's combat update, so this comes
    /// before the frame runs.
    fn hits_land(ch: &crate::charms_match::EngineCharms, m: &mut Match, rnd: &Round, at: f64, arenas: &[ArenaRun]) {
        for hit in crate::ceremony::hits_land(&ch.shared.world, at) {
            Self::pay(ch, m, rnd, &hit, arenas);
        }
    }

    /// The same outside the fights (the phases after them); all that is still on its way with `at` None.
    pub(crate) fn hits_after_the_fights(ch: &crate::charms_match::EngineCharms, m: &mut Match, at: Option<f64>) {
        let w = &ch.shared.world;
        let Some(rnd) = m.round.map(|ri| m.rules.rounds[ri].clone()) else { return };
        for hit in at.map_or_else(|| crate::ceremony::rest_of_the_hits(w), |at| crate::ceremony::hits_land(w, at)) {
            Self::pay(ch, m, &rnd, &hit, &[]);
        }
    }

    /// The players whose Health has fallen to 0 since the last look, by a ghost fight's payment or by a script: each death is
    /// told, and the one who is alone in it is out at once (only in phase 9, and only while nobody alive has an army with
    /// Army.Actor.PossiblyEliminated: Heavenscale's ultimatum may still take somebody). The others are left to the sweep of the
    /// combat departure.
    fn deaths(ch: &crate::charms_match::EngineCharms, m: &mut Match, rnd: &Round, arenas: &[ArenaRun]) {
        let w = &ch.shared.world;
        for dead in m.newly_dead() {
            ch.player_death(m, dead);
            let doubtful = |p: usize| ch.players[p].0.aw.borrow().as_ref().and_then(|a| asc_of(&a.army)).is_some_and(|s| s.tags.has(n!("Army.Actor.PossiblyEliminated")));
            if w.phase.get() != crate::world::PHASE_COMBAT || m.alive().into_iter().any(doubtful) {
                continue;
            }
            let against = |p: usize| {
                let ar = arenas.iter().find(|a| a.home == p || (a.away == Some(p) && a.own))?;
                Some(ar.standing(if ar.home == p { 1 } else { 0 }))
            };
            if m.only_death(rnd, dead, &against) {
                m.put_out(rnd, dead);
            }
        }
    }
}

/// A unit's place at home while it fights on a board of the round.
struct UnitSnap {
    unit: ObjRef,
    home_board: Option<Rc<Board>>,
    home_arena: usize,
    home_coord: (i32, i32),
}

/// A player's army whose board, augments and charms stand on a fight's board.
struct SideRestore {
    aw: Rc<crate::charms_match::ArmyWorld>,
    army: ObjRef,
    home_board: Option<Rc<Board>>,
    augments: Vec<ObjRef>,
    charms: Vec<ObjRef>,
}

/// A round's fights under way in the match's one world, between two frames (EngineFight::deploy to finish_fights).
pub struct RoundFights {
    rnd: Round,
    fights: Vec<tft_match::frame::Pairing>,
    charms_by_player: Vec<Vec<Name>>,
    augments_by_player: Vec<Vec<Name>>,
    participants: Vec<usize>,
    pre_actors: ActorSet,
    snaps: Vec<UnitSnap>,
    off_grid: Vec<(ObjRef, Option<Rc<Board>>)>,
    side_restores: Vec<SideRestore>,
    active_boards: Vec<Rc<Board>>,
    combat_boards: Vec<Rc<Board>>,
    arenas: Vec<ArenaRun>,
    log: Rc<std::cell::RefCell<Vec<serde_json::Value>>>,
    frames: i64,
    /// both boards of each fight as the armies left home for it (keep_fights): what a fight summons, and what a player puts on a unit
    /// while it runs, was not there as it began
    boards: Vec<(serde_json::Value, Option<serde_json::Value>)>,
    lasting: Vec<(serde_json::Value, Option<serde_json::Value>)>,
    /// what each fight's row says of its sides as it begins (row_told.rs)
    told: Vec<serde_json::Value>,
}

impl RoundFights {
    /// Is player p's own fight over (a copy of his army that fights elsewhere is not his)? None: he has none this round.
    pub fn over(&self, p: usize) -> Option<bool> {
        self.arenas.iter().find(|a| a.home == p || (a.away == Some(p) && a.own)).map(|a| a.end_time.is_some())
    }

    /// The fights that are over, as their pairing names them, each with its report (Hooks::pending).
    pub fn reports(&self) -> Vec<(usize, Option<usize>, bool, FightReport)> {
        let told = self.fights.iter().zip(&self.arenas).filter(|x| x.1.end_time.is_some());
        told.filter_map(|(&(home, away, _, ghost), a)| {
            let mut r = a.report.clone()?;
            if a.flipped {
                r.units.iter_mut().for_each(|u| u.side = 1 - u.side);
            }
            Some((home, away, ghost, r))
        }).collect()
    }

    /// The board of that host's fight.
    pub fn board_of(&self, home: usize) -> Option<Rc<Board>> {
        self.arenas.iter().find(|a| a.home == home).and_then(|a| a.board.clone())
    }

    /// How many fights are over.
    pub fn ended(&self) -> usize {
        self.arenas.iter().filter(|a| a.end_time.is_some()).count()
    }
}

/// One fight of a round in the match's one world.
struct ArenaRun {
    home: usize,
    away: Option<usize>,
    /// the visitor is an army made for this fight: a ghost's, or a board from outside
    ghost: bool,
    /// the fight is the visitor's own (not one of a copy of his army)
    own: bool,
    /// the host here is the pairing's visitor (Sides)
    flipped: bool,
    /// the host's augments as his own army holds them
    home_augments: Vec<Name>,
    units: Vec<ObjRef>,
    /// none: one side fields nobody
    board: Option<Rc<Board>>,
    /// the fight's armies, once it is over (`ended`)
    armies: Vec<ObjRef>,
    h0: Vec<f64>,
    died: Vec<Option<f64>>,
    report: Option<FightReport>,
    deaths: Option<Rc<dyn crate::world::DeathListener>>,
    /// when it ended and was told (seconds from its start)
    end_time: Option<f64>,
    monsters: Vec<ObjRef>,
    loot_events: Rc<std::cell::RefCell<Vec<LootEvent>>>,
    winner: Option<i64>,
    left0: Vec<f64>,
    left1: Vec<f64>,
}

impl ArenaRun {
    /// The report's clock: when each unit fell.
    fn note_deaths(&mut self, w: &World) {
        let Some(board) = &self.board else { return };
        for (i, u) in self.units.iter().enumerate() {
            let dead = u.ext_ref().and_then(|e| e.actor().map(|a| a.dead())).unwrap_or(false);
            // (one that came back to life has not fallen)
            self.died[i] = if dead { self.died[i].or(Some(w.now.get() - board.start.get())) } else { None };
        }
    }

    /// The fight is over: who won, whom each side has left, its report. The seconds it took.
    fn ended(&mut self, w: &World) -> f64 {
        let Some(board) = &self.board else {
            self.end_time = Some(0.0);
            return 0.0;
        };
        let elapsed = w.now.get() - board.start.get();
        self.end_time = Some(elapsed);
        self.armies = board.armies.borrow().values().cloned().collect();
        self.winner = board.winner.get();
        self.report = Some(report_of(&self.units, &self.h0, &self.died, elapsed));
        (self.left0, self.left1) = (self.standing(0), self.standing(1));
        elapsed
    }

    /// The TacticianDamage of a side's units that stand on the board: whoever stands on the grid, by slot; of the other army each
    /// is taken out and the list's last put in its place
    fn standing(&self, side: i64) -> Vec<f64> {
        if self.board.is_none() {
            return if side == 0 { self.left0.clone() } else { self.left1.clone() };
        }
        self.left_on(side).iter().map(|u| asc_of(u).unwrap().value_or(n!("TacticianDamage"), 1.0)).collect()
    }

    /// Those units, in the order of their damage's entries.
    fn left_on(&self, side: i64) -> Vec<ObjRef> {
        let Some(board) = &self.board else { return Vec::new() };
        let coord = |u: &ObjRef| u.ext_ref().unwrap().actor().unwrap().coord.get();
        let mut on: Vec<ObjRef> = board.alive().into_iter().filter(|u| coord(u).is_some()).collect();
        on.sort_by_key(|u| coord(u).map(|c| c.0 * 7 + c.1));
        let mut i = 0;
        while i < on.len() {
            if on[i].ext_ref().unwrap().actor().unwrap().team.get() == side {
                i += 1;
            } else {
                on.swap_remove(i);
            }
        }
        let stands = |u: &ObjRef| {
            !asc_of(u).unwrap().tags.has(n!("Combat.DoesNotBlockCombatResolution")) && !u.props().get(&n!("@off_grid")).map_or(false, |v| v.truthy())
        };
        on.retain(|u| stands(u));
        on
    }

    /// left_on for a side of the pairing (0 its host, 1 its visitor).
    fn left_of(&self, side: i64) -> Vec<ObjRef> {
        self.left_on(if self.flipped { 1 - side } else { side })
    }

    /// The result as the pairing has its sides.
    fn result(&self) -> FightResult {
        let (left0, left1) = if self.flipped { (&self.left1, &self.left0) } else { (&self.left0, &self.left1) };
        FightResult {
            home_won: match self.winner {
                Some(0) => Some(!self.flipped),
                Some(1) => Some(self.flipped),
                _ => None,
            },
            home_left: left0.clone(),
            away_left: left1.clone(),
        }
    }
}

/// The monsters' army against one player. It stands on the away side of his arena from the round's planning arrival (phase 4), on
/// a board of its own here until the fight puts both on one.
pub struct MonsterArmy {
    pub host: usize,
    _board: Rc<Board>,
    pub army: ObjRef,
    pub units: Vec<ObjRef>,
    /// what the round's army lists and the image has no data of
    no_data: Vec<String>,
}

impl MonsterArmy {
    /// The round's army made for this player, or None when the round has none. `nn`: the round's monsters so far.
    pub(crate) fn make(w: &World, rules: &tft_match::frame::Rules, rnd: &Round, host: usize, nn: &mut i64) -> Option<MonsterArmy> {
        let want = rnd.army.as_deref()?;
        let (path, data) = rules.raw["rounds"]["pve_armies"].as_object()?.iter().find(|(p, _)| p.rsplit('.').next() == Some(want))?;
        let before = w.grid.arena.replace(host + 1);
        let board = Board::new(w, &[], false);
        w.boards.borrow_mut().retain(|b| !Rc::ptr_eq(b, &board)); // (nobody looks for it there: the arena's board is the player's)
        board.neutral.borrow_mut().push(1);
        let army = crate::natives_board::new_army(w, Some(&board), 1);
        board.armies.borrow_mut().insert(1, army.clone());
        let (mut units, mut no_data) = (Vec::new(), Vec::new());
        for (i, spot) in data["units"].as_array().cloned().unwrap_or_default().into_iter().enumerate() {
            let name = spot["Actor"].as_str().unwrap_or("").rsplit('.').next().unwrap_or("").to_owned();
            if find_data(w, &name).is_none() {
                no_data.push(name);
                continue;
            }
            let slot = spot["Slot"].as_i64().or_else(|| spot["Slot"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
            *nn += 1;
            let c = ((7 - slot / 7) as i32, (6 - slot % 7) as i32);
            let unit = find_data(w, &name).unwrap();
            let given = w.part::<crate::units::GivenKeys>("given keys").0.borrow_mut().pop();
            let (key, id) = given.unwrap_or_else(|| (format!("minion {nn} {name}"), crate::charms_match::next_unit_id(w, crate::units::class_of(&unit))));
            let u = crate::units::build_unit(w, &unit, 1, Some(c), 1, &key, Some(slot), id, &|u| {
                *u.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&board));
            });
            u.ext_ref().unwrap().actor().unwrap().pos.set(w.grid.position_for(host + 1, c));
            board.units.borrow_mut().push(u.clone());
            crate::army_data::apply_overrides(w, path, i, &u); // the army data's level, health and damage
            units.push(u);
        }
        w.grid.arena.set(before);
        Some(MonsterArmy { host, _board: board, army, units, no_data })
    }

    /// One no fight has taken: it goes, as the others do with their fights' boards.
    pub(crate) fn unfought(self, w: &World) {
        for u in self.units.iter().chain(std::iter::once(&self.army)) {
            crate::natives_more::destroy(w, u);
        }
    }
}

/// A round's fights that are over, their boards still standing: the units on their hexes, out of combat, the monsters' and the
/// ghost army, what is in the air. The entry of phase 12 lets them go, after the armies' lifetimes, the end of the combat
/// abilities and the scripts' waits have heard the phase: every army is taken off its board, then the temporary armies are
/// destroyed. The armies stand at home again from here on (nothing asks where they stand before phase 4 of the next round).
pub struct FightsLeft {
    /// the actors before the fights
    pre_actors: ActorSet,
    /// the actors as the last fight ended: what came after it is no fight's, but the ghost army's own
    since: ActorSet,
    snaps: Vec<UnitSnap>,
    /// the armies' entries off the grid that were in the fights, with their home boards
    off_grid: Vec<(ObjRef, Option<Rc<Board>>)>,
    side_restores: Vec<SideRestore>,
    combat_boards: Vec<Rc<Board>>,
}

impl FightsLeft {
    pub(crate) fn leave(self, w: &World, shared: &crate::charms_match::CharmShared) {
        let FightsLeft { pre_actors, since, snaps, off_grid, side_restores, combat_boards } = self;
        let of_a_ghost = |a: &ObjRef| crate::natives_board::army_of(w, a).is_some_and(|x| crate::natives_board::made_for_fight(&x));
        // Clear the trait effects made for these fights (the ghosts' and the monsters') before removing temporary actors and combat boards.
        crate::target_effects::clear_fight_regs(w);
        crate::traits::drop_fight_entries(w);

        // What the fights made and no army holds goes: the monster armies and the ghost army end at the entry of phase 12. An
        // actor an army's list holds stays: its Lifetime ends it (natives_more.rs army_lifetimes, at the round's next phases).
        // A projectile is no actor of this list: it flies on.
        let held_by_army: std::collections::HashSet<usize> = w
            .actors
            .borrow()
            .iter()
            // (a ghost army goes with its fight, and all of its own with it)
            .filter(|o| crate::natives_board::is_army(o) && !crate::natives_board::made_for_fight(o))
            .filter_map(|army| match army.props().get(&n!("@actors")).cloned() {
                Some(Value::List(l)) => Some(l.borrow().iter().filter_map(|e| e.items().first().and_then(|x| x.as_obj().map(|o| Rc::as_ptr(o) as usize))).collect::<Vec<_>>()),
                _ => None,
            })
            .flatten()
            .collect();
        let kept_trait_actors: std::collections::HashSet<usize> = side_restores
            .iter()
            .flat_map(|sr| sr.aw.traits.actors.borrow().values().map(|ta| Rc::as_ptr(ta) as usize).collect::<Vec<_>>())
            .collect();
        // what a player got for good while the fights ran is his too (a pick, a purchase and an armory ask no phase): his
        // augments' and charms' actors (his home board's lists) and his anvils stay and do not go with the fight
        let his: std::collections::HashSet<usize> = side_restores
            .iter()
            .flat_map(|sr| {
                let mut l: Vec<usize> = sr.army.props().get(&n!("@anvils")).cloned().unwrap_or(Value::None).items().iter().filter_map(|v| v.as_obj().map(|o| Rc::as_ptr(o) as usize)).collect();
                if let Some(b) = &sr.home_board {
                    l.extend(b.augment_actors.borrow().values().flatten().map(|o| Rc::as_ptr(o) as usize));
                    l.extend(b.charm_actors.borrow().values().flatten().map(|o| Rc::as_ptr(o) as usize));
                }
                l
            })
            .collect();
        // an item a script put on a player's item bench during the fight (or as it began) is his: the next take gives it to the
        // match (army_items.rs). One a script put on his unit stays there (the match's unit was told); an effect's stays as long
        // as the effect that lent it is on him (item_effect_removed)
        let lent_no_more = |a: &ObjRef, h: &ObjRef| a.props().get(&n!("@by_effect")).is_some_and(|v| !asc_of(h).is_some_and(|s| s.effects.borrow().contains_key(&v.i())));
        let benched = |a: &ObjRef| {
            let owner = crate::items::item_of(a).and_then(|_| a.outer.borrow().clone());
            owner.is_some_and(|h| if crate::natives_board::is_army(&h) { !crate::natives_board::made_for_fight(&h) } else {
                // (a unit bought in the fight is in his army's list: what was put on it there stays as on any other of his)
                (pre_actors.contains(&h) || held_by_army.contains(&(Rc::as_ptr(&h) as usize))) && !lent_no_more(a, &h)
            })
        };
        let temp_actors: Vec<ObjRef> = w
            .actors
            .borrow()
            .iter()
            .filter(|a| {
                let p = Rc::as_ptr(a) as usize;
                !pre_actors.contains(a) && (since.contains(a) || of_a_ghost(a)) && !held_by_army.contains(&p) && !kept_trait_actors.contains(&p) && !his.contains(&p) && !benched(a)
            })
            .cloned()
            .collect();
        for a in &temp_actors {
            // (who watches its end is told before anything of it ends)
            crate::army_events::watched_gone(w, a);
            if let Some(e) = a.ext_ref() {
                if let Some(ac) = e.actor() {
                    ac.destroyed.set(true);
                    w.move_unregister(ac.key); // its movement component's end play
                }
            }
            // a clone's source lets go of it
            if let Some(Value::Obj(src)) = a.props().get(&n!("CloneSource")).cloned() {
                if let Some(Value::List(l)) = src.props().get(&n!("Clones")).cloned() {
                    l.borrow_mut().retain(|x| !x.as_obj().is_some_and(|o| Rc::ptr_eq(o, a)));
                }
            }
            if let Some(s) = asc_of(a) {
                let specs: Vec<_> = s.specs.borrow().clone();
                for spec in specs {
                    let insts: Vec<_> = spec.instances.borrow().clone();
                    for inst in insts {
                        if crate::asc::ability_of(&inst).map_or(false, |x| x.active.get()) {
                            s.end_ability(w, &inst, true);
                        }
                    }
                }
            }
        }
        w.actors.borrow_mut().retain(|a| !temp_actors.iter().any(|t| Rc::ptr_eq(a, t)));
        // let go of them: a system and its effects point at each other in circles that the list's retain does not undo; kept when
        // a live effect still reads one (asc::release_gone)
        for a in &temp_actors {
            crate::asc::release_gone(w, a);
        }
        // What the fights' scripts handed to an army that goes with its fight (the ghost army: its gold coins and orbs) goes too:
        // no player takes it. A ghost army has no player as its owner, so a grant to it finds none. A script that wants the
        // source player asks with bGetClonedPlayerIfGhost (natives_more.rs GetPlayerFromObject).
        w.part::<crate::natives_shop::Grants>("grants").0.borrow_mut().retain(|g| g.get(n!("army")).as_obj().map_or(true, |a| !temp_actors.iter().any(|t| Rc::ptr_eq(a, t))));
        drop(temp_actors);
        // the world's list of made objects: the gone ones dropped
        let left = w.prune_made();
        // FC_MADE (stderr, a diagnostic): the made-object list after each fight's cleanup
        if std::env::var_os("FC_MADE").is_some() {
            eprintln!("MADE {left}");
        }

        // Remove combat Boards from w.boards (each player's home Board stays intact)
        w.boards.borrow_mut().retain(|b| !combat_boards.iter().any(|cb| Rc::ptr_eq(b, cb)));

        // The units go back to their home arenas. What the fight's end did to them stands (Board::end_actors, asc::combat_told):
        // no effect is stripped and no tag restored here; effects end by their own durations and phase components as the clock
        // runs on; Health comes back at the next round's start (revive_army). Each unit is at its home slot at once, facing and
        // moves cleared, although it leaves the fight's board at phase 12 and is on its own slot again at phase 4: no script that
        // waits for a moment in between asks where a unit stands. What hears the new round or stage reads numbers.
        for snap in snaps {
            // (one that has left its army since, ended by its lifetime or by a script, does not come home)
            if !side_restores.iter().any(|sr| sr.aw.units.borrow().iter().any(|(_, u)| Rc::ptr_eq(u, &snap.unit))) {
                continue;
            }
            let e = snap.unit.ext_ref().unwrap();
            let ac = e.actor().unwrap();
            ac.team.set(0);
            ac.coord.set(Some(snap.home_coord));
            ac.shown.set(Some(snap.home_coord));
            ac.pos.set(w.grid.position_for(snap.home_arena, snap.home_coord));
            crate::natives_tft::grid_placed(w, &snap.unit, ac.pos.get());
            ac.home_slot.set((snap.home_coord.0 * 7 + snap.home_coord.1) as i64);
            crate::world::stand_arrived(ac, true);
            ac.face_goal.set(None);
            // the store is not emptied between rounds; the face move's and the step's layers go by the next ones on their
            // handles, a timeline's by its part's stop. One whose part has let its handle go and that never ends (world.rs
            // request_rotation_from) stays with the unit until its actor goes
            // (its lowest layer stays with it too: at rest it turns the unit back to its spawn yaw)
            ac.rot_layers.borrow_mut().retain(|x| x.id == ac.turn_handle.get() || (x.prio == 9 && x.state == 3 && x.part.is_none()));
            crate::world::eval_rotation(ac, w.now.get());
            ac.face_move.set(0);
            ac.step_move.set(0);
            ac.face_blend.set(None);
            ac.face_until.set(0.0);
            *ac.target.borrow_mut() = None;
            ac.next_node.set(None);
            ac.path_distance.set(-1);
            ac.left.set(false);
            ac.destroyed.set(false);
            *ac.board.borrow_mut() = snap.home_board.as_ref().map(Rc::downgrade);
            // Restore persistent items on the unit and strip temporary @by_effect combat items
            let cur_items = crate::items::items_of(&Value::Obj(snap.unit.clone()));
            for it in cur_items {
                // (a lent one stays while the effect that lent it is on him, as above)
                if !pre_actors.contains(&it) && lent_no_more(&it, &snap.unit) {
                    crate::items::unequip(w, &it);
                } else if let Some(ie) = it.ext_ref() {
                    if let Some(iac) = ie.actor() {
                        iac.team.set(0);
                        iac.pos.set(ac.pos.get());
                        *iac.board.borrow_mut() = snap.home_board.as_ref().map(Rc::downgrade);
                    }
                }
            }
        }

        for (u, home) in &off_grid {
            crate::augments::leaves_off_grid(u, home.as_ref());
        }

        // Restore armies, augments, and charms back to team 0 on their home boards (the armies' combat counters stay as the fight
        // left them until the next combat phase begins: natives_board.rs new_army)
        for sr in &side_restores {
            let ext = sr.army.ext_ref().unwrap();
            let ac = ext.actor().unwrap();
            ac.team.set(0);
            *ac.board.borrow_mut() = sr.home_board.as_ref().map(Rc::downgrade);
            for a in sr.augments.iter().chain(sr.charms.iter()) {
                let aext = a.ext_ref().unwrap();
                let aac = aext.actor().unwrap();
                aac.team.set(0);
                *aac.board.borrow_mut() = sr.home_board.as_ref().map(Rc::downgrade);
            }
            for ta in sr.aw.traits.actors.borrow().values() {
                if let Some(text) = ta.ext_ref() {
                    if let Some(tac) = text.actor() {
                        tac.team.set(0);
                        *tac.board.borrow_mut() = sr.home_board.as_ref().map(Rc::downgrade);
                    }
                }
            }
        }
        for sr in &side_restores {
            sr.aw.seat_bench(w);
            crate::natives_board::reseat_slot_modifiers(w, &sr.army);
            crate::items::army_picks_again(w, &sr.army);
        }
        let players: Vec<usize> = side_restores.iter().map(|sr| sr.aw.player_index).collect();
        if w.phase.get() == crate::world::PHASE_COMBAT {
            let mut pending = shared.pending_trait_restore.borrow_mut();
            for p in players {
                if !pending.contains(&p) {
                    pending.push(p);
                }
            }
        } else {
            shared.restore_planning_traits_for(w, &players);
        }
    }
}

/// The side whose army gets the fight phase's ability first in a fight outside the match: as in the match (World begin_many), whose player
/// stands first among the round's entries; an army that is no player's own comes last.
fn overtime_first(entries: &[usize], home: Option<usize>, away: Option<usize>) -> Option<i64> {
    let at = |p: Option<usize>| p.and_then(|p| entries.iter().position(|e| *e == p)).unwrap_or(usize::MAX);
    Some(if at(away) < at(home) { 1 } else { 0 })
}

/// The revival at a round's start, at the army's deploy: every unit of the army (living ones too) at HealthMax, StoredHealth at 0
/// and Mana at ManaStarting; a Health above 0 clears Damage.Status.Dead (its count to 0). Shield is not written. Team.WinningTeam
/// is not this one's: the combat phase's exit takes it off (Board::tear_down).
/// A unit holding Army.Actor.DoNotRefreshAttributes is passed over: Health, StoredHealth and Mana all stay
/// (GE_DoesNotRefreshAttributes_C on the Golden Egg and the Magic Egg, whose Health is their countdown).
pub fn revive_units(w: &World, units: &[ObjRef]) {
    for u in units {
        // its collision, off since its death, is on in the next fight
        u.props_mut().shift_remove(&n!("@no_collision"));
        let Some(s) = asc_of(u) else { continue };
        if s.tags.has(n!("Army.Actor.DoNotRefreshAttributes")) {
            continue;
        }
        if s.has_attr(n!("HealthMax")) && s.has_attr(n!("Health")) {
            let max_hp = s.value(n!("HealthMax"));
            s.set_base(w, n!("Health"), max_hp);
            if max_hp > 0.0 {
                while s.tags.has_exact(n!("Damage.Status.Dead")) {
                    s.tags.remove1(w, n!("Damage.Status.Dead"));
                }
            }
        }
        if s.has_attr(n!("StoredHealth")) {
            s.set_base(w, n!("StoredHealth"), 0.0);
        }
        if s.has_attr(n!("Mana")) {
            let start_mana = if s.has_attr(n!("ManaStarting")) { s.value(n!("ManaStarting")) } else { 0.0 };
            s.set_base(w, n!("Mana"), start_mana);
        }
    }
}

/// Of a fight outside the match's world the side of the player who comes first in the round's entries (best standing first) gets the
/// phase's army abilities first, as in the match (World::begin_many's RoundEntries): the overtime's buff in that order.
fn entries_first(w: &World, entries: &[usize], home: usize, away: Option<usize>) {
    let at = |p: usize| entries.iter().position(|&e| e == p).unwrap_or(usize::MAX);
    let first = away.map(|a| (at(a) < at(home)) as i64);
    w.part::<crate::world::OvertimeFirst>("overtime first").0.set(first);
}

#[cfg(test)]
mod own_world_tests {
    use super::*;

    /// A fight in a world of its own (a board override, a hypothetical fight) stands at its arena's place, as the match's own
    /// fights do.
    #[test]
    fn a_fight_of_its_own_stands_in_the_games_world() {
        let f = EngineFight::new(Rc::new(Image::load_default()));
        let w = f.own_world(Box::new(Fixed(0)));
        w.grid.arena.set(3);
        let p = w.centre((0, 0));
        assert!((p.0 - 119377.56).abs() < 0.01 && (p.1 + 578.98).abs() < 0.01, "{p:?}");
        assert!(w.player_controllers.get());
    }

    /// The better placed player's side gets the overtime first, the host's or the visitor's.
    #[test]
    fn the_first_of_the_entries_gets_the_overtime_first() {
        let f = EngineFight::new(Rc::new(Image::load_default()));
        let w = f.own_world(Box::new(Fixed(0)));
        let first = |entries: &[usize], away: Option<usize>| {
            entries_first(&w, entries, 2, away);
            w.part::<crate::world::OvertimeFirst>("overtime first").0.get()
        };
        assert_eq!(first(&[5, 0, 2], Some(5)), Some(1), "the visitor stands better");
        assert_eq!(first(&[2, 0, 5], Some(5)), Some(0));
        assert_eq!(first(&[5, 0, 2], None), None);
    }

    /// A death alone in the combat phase puts its player out there and then; not in another phase, nor while a living player's
    /// army has Army.Actor.PossiblyEliminated.
    #[test]
    fn a_death_alone_in_the_fight_is_out_at_once() {
        let (image, rules, data) = (Rc::new(Image::load_default()), std::sync::Arc::new(tft_match::frame::Rules::load_default()), std::sync::Arc::new(tft_match::shop::ShopData::load_default()));
        let out = |phase: i64, tagged: Option<usize>| {
            let (mut m, mut driver, shared) = crate::driver::new_match(&image, &rules, &data, 7, 3);
            m.play_round(&mut driver);
            let (w, rnd) = (&shared.world, m.rules.rounds[m.round.unwrap()].clone());
            w.phase.set(phase);
            if let Some(p) = tagged {
                let army = driver.charms.players[p].0.aw.borrow().as_ref().unwrap().army.clone();
                asc_of(&army).unwrap().tags.add1(w, n!("Army.Actor.PossiblyEliminated"));
            }
            m.players[1].change_health(-1000.0);
            EngineFight::deaths(&driver.charms, &mut m, &rnd, &[]);
            assert!(m.players[1].death_told);
            (m.players[1].eliminated, m.players[1].place)
        };
        assert_eq!(out(crate::world::PHASE_COMBAT, None), (true, Some(3)));
        assert_eq!(out(10, None), (false, None), "the sweep of phase 12 takes him");
        assert_eq!(out(crate::world::PHASE_COMBAT, Some(2)), (false, None), "Heavenscale's ultimatum may still take another");
        assert_eq!(out(crate::world::PHASE_COMBAT, Some(1)), (false, None), "or himself");
    }
}

/// A ghost army as CreateGhostArmy leaves it before its scripts start (create_ghost_army).
struct Ghost {
    army: ObjRef,
    /// its units on the fight's board
    units: Vec<ObjRef>,
    /// these and what it has off the grid (its prop first), in its list's order: who joins the fight
    listed: Vec<ObjRef>,
    /// (the source's unit, its clone), on the board or not, in the source army's list order
    clones: Vec<(ObjRef, ObjRef)>,
}

/// The army of a board from outside (BoardOverride), the visitor on `host_arena`: units made anew with their items, no player's and
/// nobody's copy. It goes with its fight as a ghost army does, and as with a ghost what its scripts hand out finds no player.
#[allow(clippy::too_many_arguments)]
fn outside_army(w: &World, o: &BoardOverride, m: &Match, p: usize, host_arena: usize, nn: &mut i64, stats: &mut FightStats, ages: Option<u64>) -> Ghost {
    let board = Board::new(w, &[], false);
    w.boards.borrow_mut().retain(|b| !Rc::ptr_eq(b, &board)); // (nobody looks for it there: the arena's board is the player's)
    let army = crate::natives_board::new_army(w, Some(&board), 1);
    // (no copy of an army, a visitor who hands nothing home: he has his overtime, his rows are his own board's)
    army.set(n!("@outside"), Value::Bool(true));
    outside_numbers(w, &army, m, p, o);
    board.armies.borrow_mut().insert(1, army.clone());
    let mut units = Vec::new();
    for (name, star, c, items) in &o.units {
        let Some(data) = find_data(w, name) else {
            *stats.no_data.entry(name.clone()).or_insert(0) += 1;
            continue;
        };
        *nn += 1;
        let mc = (7 - c.0, 6 - c.1);
        let u = crate::units::build_unit(w, &data, 1, Some(mc), *star, &format!("outside {nn} {name}"), Some((c.0 * 7 + c.1) as i64), crate::charms_match::next_unit_id(w, crate::units::class_of(&data)), &|u| {
            u.set(n!("@army"), Value::Obj(army.clone()));
            *u.ext_ref().unwrap().actor().unwrap().board.borrow_mut() = Some(Rc::downgrade(&board));
        });
        u.ext_ref().unwrap().actor().unwrap().pos.set(w.grid.position_for(host_arena, mc));
        crate::world::face_the_fight(w, &u);
        board.units.borrow_mut().push(u.clone());
        for it in items {
            crate::items::equip(w, &u, &Value::Str(*it));
        }
        units.push(u);
    }
    let list = units.iter().zip(0..).map(|(u, i)| Value::new_list(vec![Value::Obj(u.clone()), Value::Int(crate::natives_board::BOARD), Value::Int(i), Value::Int(0)])).collect();
    army.set(n!("@actors"), Value::new_list(list));
    for u in &units {
        crate::asc::set_army(w, u, &army);
    }
    if let Some(seed) = ages {
        give_ages(w, seed, 1, &units);
    }
    Ghost { army, listed: units.clone(), units, clones: Vec::new() }
}

/// CreateGhostArmy, up to its deploy. The source army itself is cloned (its base values, Actor.Clone, the link), then every unit
/// of its list in list order, the bench's and the off-grid ones too, but those whose ability system holds Army.Actor.DoNotClone
/// (what AddActorClone made: Rakan's clones; the two eggs): each with the clone operations (base values, ability levels, its
/// items as clones), at the same location, slot and lifetime, no GE_Clone. The army is deployed as a visitor: board units on the
/// mirrored hex (7 - row, 6 - column) of `host_arena`, bench units on the away bench, not mirrored, and every one refreshed. Its
/// scripts start once the fight's board stands: Ghost::tell_clones. It goes with its fight. The ghost's own summons are not
/// matched with the source's units left out: nothing in Set 19 needs it.
/// `places`: the source's greatest team size and its units over it. Each clone takes the time its source came onto the board;
/// then the count of places is switched on and reconciled at once, as for a player's army: what comes onto its board over the
/// team size counts for no trait.
fn create_ghost_army(w: &World, src_aw: &Rc<crate::charms_match::ArmyWorld>, src_match_army: &tft_match::shop::Army, places: (i64, &[tft_match::shop::UnitId]), host_arena: usize) -> Ghost {
    let army = crate::natives_board::new_army(w, None, 1);
    army.set(n!("@ghost"), Value::Bool(true));
    army.set(crate::natives_more::most_places(), Value::Int(places.0));
    let came = src_match_army.board_times();
    // GetCloneSource and GetPlayerFromObject's bGetClonedPlayerIfGhost reach the source player through the links
    if let (Some(from), Some(to)) = (asc_of(&src_aw.army), asc_of(&army)) {
        let names: Vec<Name> = from.attrs.borrow().keys().copied().collect();
        for nm in names.into_iter().filter(|nm| !to.has_attr(*nm)) {
            to.init_attr(nm, 0.0, None);
        }
    }
    crate::natives_clone::clone_values(w, &src_aw.army, &army);
    let ctx = {
        let items = Value::new_struct([(n!("bCloneItems"), Value::Bool(true))].into_iter().collect());
        Value::new_struct([(n!("ContextParams"), Value::new_list(vec![items]))].into_iter().collect())
    };
    let entries = src_aw.army.props().get(&n!("@actors")).cloned().unwrap_or(Value::None).items();
    let (mut units, mut clones, mut list) = (Vec::new(), Vec::new(), Vec::new());
    let mut listed: Vec<ObjRef> = crate::augments::prop_of(w, &Value::Obj(army.clone())).into_iter().filter(|p| crate::augments::joins_off_grid(w, p, 1)).collect();
    for e in entries {
        let e = e.items();
        let Some(src) = e.first().and_then(|x| x.as_obj().cloned()).filter(|o| o.cls == n!("TFTCharacter") && !crate::natives_more::pooled(o)) else { continue };
        if asc_of(&src).is_none_or(|s| s.tags.has(n!("Army.Actor.DoNotClone"))) {
            continue;
        }
        let at = |i: usize| e.get(i).map_or(0, |v| v.i());
        let (loc, k) = (at(1), at(2));
        // its hex in the army's own rows: the match's (the actor itself may stand in its own fight already)
        let id = src_aw.units.borrow().iter().find(|(_, u)| Rc::ptr_eq(u, &src)).map(|(id, _)| *id);
        let hex = id.and_then(|id| src_match_army.units[id].coord);
        if loc == crate::natives_board::BOARD && hex.is_none() {
            continue;
        }
        let Some(u) = crate::natives_clone::clone_unit(w, &src, &ctx, Some(&army)) else { continue };
        let ext = u.ext_ref().unwrap();
        let a = ext.actor().unwrap();
        a.team.set(1);
        crate::asc::set_army(w, &u, &army);
        match hex.filter(|_| loc == crate::natives_board::BOARD) {
            Some(c) => {
                let mc = (7 - c.0, 6 - c.1);
                a.coord.set(Some(mc));
                a.shown.set(Some(mc));
                a.pos.set(w.grid.position_for(host_arena, mc));
                a.home_slot.set((c.0 * 7 + c.1) as i64);
                crate::world::face_the_fight(w, &u);
                a.left.set(false);
                // (before all that the fight adds, in the source's order)
                if let Some(i) = id.and_then(|id| came.get(&id)) {
                    u.set(crate::natives_more::onto_board(), Value::Float(*i as f64 - 1e6));
                }
                if id.is_some_and(|id| places.1.contains(&id)) {
                    crate::charms_match::set_overflow(w, &u, true);
                }
                units.push(u.clone());
                listed.push(u.clone());
            }
            None if loc == crate::natives_board::OFF_GRID && crate::augments::joins_off_grid(w, &u, 1) => listed.push(u.clone()),
            None if loc == crate::natives_board::BENCH => crate::natives_board::seat_on_bench(w, &u, host_arena, false, k as i32),
            None => {}
        }
        crate::units::set_army_location(w, &u, loc);
        crate::natives_clone::ghost_items(w, &u);
        list.push(Value::new_list(vec![Value::Obj(u.clone()), Value::Int(loc), Value::Int(k), Value::Int(at(3))]));
        clones.push((src, u));
    }
    army.set(n!("@actors"), Value::new_list(list));
    revive_units(w, &clones.iter().map(|x| x.1.clone()).collect::<Vec<_>>());
    Ghost { army, units, listed, clones }
}

impl Ghost {
    /// The ghost deployed on its fight's board: each unit's cloned event in list order (the effects that follow a clone), then
    /// the army's (heard by the augments first, then the traits, then the charms). The augments: a NEW actor of each augment's
    /// data for the ghost, its abilities and target effects started, and only then the source's values on it, so a script reads
    /// the data's starting numbers as it starts; the ghost's prop came with the army (augments.rs make_prop). The traits after
    /// them (traits.rs setup_traits_combat), the charms last (charms_of).
    fn tell_clones(&self, w: &World, board: &Rc<Board>, source: &crate::charms_match::ArmyWorld) {
        for (src, clone) in &self.clones {
            crate::natives_clone::follow_clone(w, src, clone);
        }
        // (the source's stand on its home board, or on its own fight's by now)
        for a in crate::augments::actors_of(&source.army) {
            let Some(data) = crate::asc::actor_ext(&a).and_then(|e| e.actor().unwrap().data.borrow().clone()) else { continue };
            if let Some(made) = crate::augments::add_augment(w, board, 1, &Value::Obj(data)) {
                crate::natives_clone::clone_values(w, &a, &made);
                crate::natives_clone::follow_clone(w, &a, &made); // (bAutoBroadcast)
            }
        }
    }

    /// Each of the source's charms, in order, is given to the ghost anew by its data, with none of the source's values. Set 19's
    /// are Baron Nashor's instruments: the ghost's army has their Set19.Trait.Composer tags.
    fn charms_of(&self, w: &World, board: &Rc<Board>, source: &crate::charms_match::ArmyWorld) {
        for c in crate::charms::charms_of(&source.army) {
            let data = crate::asc::actor_ext(&c).and_then(|e| e.actor().unwrap().data.borrow().clone());
            if let Some(data) = data {
                crate::charms::add_charm(w, board, 1, &Value::Obj(data), None);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// A player's board as a fight's row tells it: each unit's data, star, row, column and items.
pub(crate) fn board_told(m: &Match, overrides: &std::collections::HashMap<usize, BoardOverride>, p: usize) -> serde_json::Value {
    // the board fought with (a BoardOverride's, else the army's)
    if let Some(o) = overrides.get(&p) {
        return o.units.iter().map(|(d, lv, c, items)| serde_json::json!([d, lv, c.0, c.1, items.iter().map(|x| x.as_str()).collect::<Vec<_>>()])).collect();
    }
    let a = &m.players[p].shop.army;
    a.board_listed()
        .iter()
        .filter_map(|&u| a.units[u].coord.map(|c| serde_json::json!([a.units[u].data.as_str(), a.units[u].level, c.0, c.1, a.units[u].items.iter().map(|x| x.as_str()).collect::<Vec<_>>()])))
        .collect()
}

/// What a board alone does not tell, as it stands at home: each unit's panel (shown.rs STAT_NAMES, in the board's order) and what the
/// player's traits gathered so far ([trait, number, value], the ones that are not 0).
pub(crate) fn lasting_told(m: &Match, ch: &crate::charms_match::EngineCharms, p: usize) -> serde_json::Value {
    let Some(aw) = ch.players.get(p).and_then(|h| h.0.aw.borrow().clone()) else { return serde_json::Value::Null };
    let a = &m.players[p].shop.army;
    let units: Vec<_> = a.board_listed().into_iter().filter(|&u| a.units[u].coord.is_some()).collect();
    let mut stats = Vec::new();
    crate::shown::stats_of(&aw, &units, &mut stats);
    // the numbers beside the panel, read at home where the panel is: Choreographer's back row holds its bonus in every phase but
    // the fight's own
    let more: Vec<serde_json::Value> = {
        let held = aw.units.borrow();
        units
            .iter()
            .map(|u| match held.iter().find(|x| x.0 == *u).and_then(|x| crate::asc::asc_of(&x.1)) {
                Some(s) => serde_json::json!(crate::row_told::MORE.map(|k| s.value_or(Name::new(k), 0.0))),
                None => serde_json::Value::Null,
            })
            .collect()
    };
    // the hex each unit stood on as they were read (null: none): what hangs on the hex (Choreographer's rows, Manager's hexes, Ocean Song's) is
    // that hex's, and a placement tried is told with the numbers of the board as it stands
    let hexes: Vec<serde_json::Value> = {
        let held = aw.units.borrow();
        let hex = |u: &tft_match::shop::UnitId| held.iter().find(|x| x.0 == *u)?.1.ext_ref()?.actor()?.coord.get();
        units.iter().map(|u| hex(u).map_or(serde_json::Value::Null, |c| serde_json::json!([c.0, c.1]))).collect()
    };
    let mut traits = Vec::new();
    for (name, numbers) in crate::traits::numbers_of(&aw.traits).as_object().into_iter().flatten() {
        for (k, v) in numbers.as_object().into_iter().flatten().filter(|(k, v)| !k.starts_with("b.") && v.as_f64().unwrap_or(0.0) != 0.0) {
            traits.push(serde_json::json!([name, k, v]));
        }
    }
    serde_json::json!({"stats": crate::shown::stats_json(&stats), "more": more, "hexes": hexes, "traits": traits})
}

/// lasting_told as another player sees it: the counters no player is shown are gone (shown.rs lasting_seen).
pub(crate) fn lasting_seen(m: &Match, ch: &crate::charms_match::EngineCharms, p: usize) -> serde_json::Value {
    let mut panel = Vec::new();
    if let Some(aw) = ch.players[p].0.aw.borrow().as_ref() {
        crate::shown::traits_of(aw, &mut panel);
    }
    crate::shown::lasting_seen(&lasting_told(m, ch, p), panel.iter().map(|t| t.data).collect())
}

/// How the fight went for each unit, a side's in its board's order ([data, damage dealt, taken, the second it died | null]), and how
/// long it took.
fn went_told(rec: &mut serde_json::Value, r: &FightReport) {
    let side = |s: u8| -> Vec<serde_json::Value> {
        r.units.iter().filter(|u| u.side == s).map(|u| serde_json::json!([u.data.as_str(), u.dealt.round(), u.taken.round(), u.died.map(|t| (t * 10.0).round() / 10.0)])).collect()
    };
    // (the names as the boards tell them, where they are the same units: a form's data)
    let side = |s: u8| -> Vec<serde_json::Value> {
        let mut v = side(s);
        if let Some(b) = rec[["home", "away"][s as usize]].as_array().filter(|b| b.len() == v.len()) {
            for (x, u) in v.iter_mut().zip(b) {
                if x[0] == u[0] || x[0] == u[6] {
                    x[0] = u[0].clone();
                }
            }
        }
        v
    };
    let (h, a) = (side(0), side(1));
    (rec["seconds"], rec["home_went"], rec["away_went"]) = (serde_json::json!((r.seconds * 10.0).round() / 10.0), h.into(), a.into());
}

/// One fight's row: the round, both boards (data, star, row, column; the visitor's as it stands on its own half), the charms, the
/// minions' army for a round against them, who won (0 the host, 1 the visitor, null a draw) and the TacticianDamage of the units
/// each side had left.
fn record(m: &Match, overrides: &std::collections::HashMap<usize, BoardOverride>, home: usize, away: Option<usize>, rnd: &Round, hc: &[Name], ac: &[Name], winner: Option<i64>, left0: &[f64], left1: &[f64]) -> serde_json::Value {
    let board = |p: usize| board_told(m, overrides, p);
    serde_json::json!({
        "stage": rnd.stage, "round": rnd.number, "pvp": away.is_some(),
        "home": board(home), "away": away.map(board), "minions": if away.is_none() { rnd.army.clone() } else { None },
        "home_charms": hc.iter().map(|x| x.as_str()).collect::<Vec<_>>(), "away_charms": ac.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
        "winner": winner, "home_left": left0, "away_left": left1,
    })
}

/// A set of objects by pointer that holds them: none of them is freed while the set stands, so no object made later can take one
/// of their places in memory and pass for it.
pub struct ActorSet {
    _held: Vec<ObjRef>,
    keys: std::collections::HashSet<usize>,
}

impl ActorSet {
    pub fn of(list: &[ObjRef]) -> ActorSet {
        ActorSet { keys: list.iter().map(|a| Rc::as_ptr(a) as usize).collect(), _held: list.to_vec() }
    }

    pub fn contains(&self, o: &ObjRef) -> bool {
        self.keys.contains(&(Rc::as_ptr(o) as usize))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_better_placed_army_is_first_in_overtime() {
        let first = |h, a| super::overtime_first(&[3, 0, 5], h, a);
        assert_eq!([first(Some(0), Some(3)), first(Some(0), Some(5)), first(Some(5), None), first(None, Some(5))], [Some(1), Some(0), Some(0), Some(1)]);
    }
}
