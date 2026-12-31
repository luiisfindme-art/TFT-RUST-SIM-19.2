//! The frame of a match: rounds in their order, the planning grants, who fights whom, what a lost fight costs, streaks,
//! win gold, standings, who is out and in which place. The fight itself is a [`MatchHooks::fight`] given to the match.
//! The numbers come from the data folder's rules file.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use tft_rng::Rand;

use crate::curve::Curve;
use crate::pysort::sort_small;
use crate::shop::{NoHooks, Pool, Shop, ShopData, ShopEnv, ShopHooks, UnitId, ROUND_MODIFIER};

pub const WIN: u8 = 1;
pub const LOSS: u8 = 2;
pub const DRAW: u8 = 3;

pub fn default_rules_path() -> std::path::PathBuf {
    crate::data_file("rules")
}

#[derive(Clone, Debug)]
pub struct Round {
    pub stage: u32,
    pub number: u32,
    pub index: u32,
    pub data: String,
    pub kind: String,
    pub matchmade: bool,
    pub army: Option<String>,
    pub planning: bool,
    /// false: the round's data shuts the shop (TFTDisableShopRoundModifier; begin_round) or it has no planning
    pub shop_open: bool,
    pub grant_exp: bool,
    pub grant_gold: bool,
    pub reroll: bool,
}

#[derive(Clone)]
pub struct Rules {
    pub raw: Value,
    pub rounds: Vec<Round>,
    phases: HashMap<String, Vec<(u32, f64)>>,
    pub passive: Curve,
    pub win_streak: Curve,
    pub loss_streak: Curve,
    pub matchup: Curve,
    pub max_score: f64,
    pub min_score: f64,
    pub base_damage: Vec<f64>,
    pub units_deal_damage: bool,
    pub health: f64,
    pub interest_threshold: f64,
    pub max_interest: f64,
    pub gold_per_win: f64,
    /// the team size's two numbers, both 0 unless an effect changes them
    pub minimum_team_size: f64,
    pub max_team_size_bonus: f64,
    /// each unit data's TeamSizeContribution: 1 for champions, 0 for summons, Elderwood trees and training dummies, 2
    /// for the Elder Dragon, 100 for Magic Roll's egg. The data's number, for a unit whose actor has not been read; an
    /// effect's change comes with Unit::team_size (Rules::unit_contribution)
    pub team_size_of: HashMap<String, i64>,
    /// what each unit data's own components say of where it stands and whether it is sold (rules data army_actor_data)
    pub places: UnitPlaces,
}

/// Unit data -> the army locations it may not stand at (bits: Board 1, Bench 2, OffGrid 4, Sideboard 8), and the datas
/// whose drag tags hold DragDrop.Draggable.BoardOnly / BenchOnly (the player's drag) or whose effects hold
/// GE_CannotBeSold.
#[derive(Clone, Debug, Default)]
pub struct UnitPlaces {
    pub restricted: HashMap<String, i64>,
    pub board_only: BTreeSet<String>,
    pub bench_only: BTreeSet<String>,
    pub cannot_be_sold: BTreeSet<String>,
}

/// The army locations, as bits
pub const BOARD: i64 = 1;
pub const BENCH: i64 = 2;

fn last_part(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// A round of the list from its round asset (rules_setN.json rounds.round_assets) and its place.
fn make_round(a: &Value, default: &Value, name: &str, stage: u32, number: u32, index: u32, matchmade: bool) -> Round {
    let mods: Vec<&Value> = a.get("modifiers").and_then(Value::as_array).map(|m| m.iter().collect()).unwrap_or_default();
    let shop_off = mods.iter().any(|m| m.get("class").and_then(Value::as_str) == Some("TFTDisableShopRoundModifier"));
    let config = mods
        .iter()
        .find(|m| m.get("class").and_then(Value::as_str) == Some("TFTShopConfigRoundModifier") && m.get("RoundConfig").is_some())
        .map(|m| &m["RoundConfig"])
        .unwrap_or(default);
    let flag = |k: &str| config.get(k).and_then(Value::as_bool).unwrap_or(true);
    let planning = a["Type"].as_str() == Some("Combat");
    let army = a.get("army").and_then(Value::as_str).map(|s| last_part(s).to_owned()).filter(|s| !s.is_empty());
    Round {
        stage,
        number,
        index,
        data: name.to_owned(),
        kind: a["Type"].as_str().unwrap().to_owned(),
        matchmade,
        army,
        planning,
        shop_open: planning && !shop_off,
        grant_exp: planning && flag("bGrantExp"),
        grant_gold: planning && flag("bGrantGold"),
        reroll: planning && flag("bShouldReroll"),
    }
}

impl Rules {
    /// A stage modifier (Set 19's Scuttle Party) replaces a round: the round at (stage, number) is played from another
    /// round asset (short name), at the same place of the list and with the new data's own round modifiers
    /// (make_round). The matchmade flag stays the old round's: Scuttle Party, the only user, puts monster rounds in
    /// place of monster rounds. False: no such round or asset.
    pub fn replace_round(&mut self, stage: u32, number: u32, data: &str) -> bool {
        let Some(i) = self.rounds.iter().position(|r| r.stage == stage && r.number == number) else { return false };
        let Some((_, a)) = self.raw["rounds"]["round_assets"].as_object().and_then(|m| m.iter().find(|(p, _)| last_part(p) == data)) else { return false };
        let old = &self.rounds[i];
        let round = make_round(a, &self.raw["planning_grants"]["default"], data, old.stage, old.number, old.index, old.matchmade);
        self.rounds[i] = round;
        true
    }
    pub fn load_default() -> Rules {
        Rules::load(&default_rules_path())
    }

    pub fn load(path: &Path) -> Rules {
        let d: Value = serde_json::from_str(&fs::read_to_string(path).expect("rules json")).expect("rules json");
        let assets: HashMap<String, &Value> =
            d["rounds"]["round_assets"].as_object().unwrap().iter().map(|(p, a)| (last_part(p).to_owned(), a)).collect();
        let default = &d["planning_grants"]["default"];
        let mut rounds = Vec::new();
        for r in d["rounds"]["expanded"]["rounds"].as_array().unwrap() {
            let name = r["data"].as_str().unwrap();
            rounds.push(make_round(assets[name], default, name, r["stage"].as_u64().unwrap() as u32, r["round"].as_u64().unwrap() as u32, r["index"].as_u64().unwrap() as u32, r["matchmade"].as_bool().unwrap_or(false)));
        }
        let row = |table: &str, name: &str| Curve::from_json(&d["curves"][table]["rows"][name]);
        let number_of: HashMap<String, u32> = d["enums"]["ETFTPhaseType"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(n, name)| (name.as_str().unwrap().to_owned(), n.parse().unwrap()))
            .collect();
        let mut phases = HashMap::new();
        for (name, a) in &assets {
            let asset = a
                .get("phases_asset")
                .and_then(Value::as_str)
                .and_then(|p| d["rounds"]["phase_assets"].get(p));
            let mut v: Vec<(u32, f64)> = asset
                .and_then(|x| x.get("phases"))
                .and_then(Value::as_array)
                .map(|ph| {
                    ph.iter()
                        .map(|x| (number_of[x["phase"].as_str().unwrap()], x["Duration"].as_f64().unwrap()))
                        .collect()
                })
                .unwrap_or_default();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            phases.insert(name.clone(), v);
        }
        let mut team_size_of: HashMap<String, i64> = HashMap::new();
        for g in d["player_damage"]["unit_values"].as_array().unwrap() {
            if let Some(v) = g["values"]["TeamSizeContribution"].as_f64() {
                for path in g["data"].as_array().unwrap() {
                    team_size_of.insert(last_part(path.as_str().unwrap()).to_owned(), v as i64);
                }
            }
        }
        let aad = &d["army_actor_data"];
        let list = |k: &str| -> BTreeSet<String> { aad[k].as_array().map(|a| a.iter().filter_map(Value::as_str).map(|p| last_part(p).to_owned()).collect()).unwrap_or_default() };
        let places = UnitPlaces {
            restricted: aad["restricted"].as_object().map(|m| m.iter().filter_map(|(p, v)| Some((last_part(p).to_owned(), v.as_i64()?))).collect()).unwrap_or_default(),
            board_only: list("board_only"),
            bench_only: list("bench_only"),
            cannot_be_sold: list("cannot_be_sold"),
        };
        let matchup = row("CT_Round_MatchupScores", "ScoresPerRoundNotPlayed");
        let max_score = matchup.eval(d["matchmaking"]["max_score_probe_x"]["value"].as_f64().unwrap()) as f64;
        let attributes = &d["player_army"]["attributes"];
        let number = |name: &str, fallback: f64| -> f64 {
            match attributes.get(name) {
                Some(Value::Object(o)) => o["value"].as_f64().unwrap(),
                Some(v) => v.as_f64().unwrap_or(fallback),
                None => fallback,
            }
        };
        Rules {
            rounds,
            phases,
            passive: row("CT_CalculateArmyPassiveIncome", "IncomeBasedOnRoundIndex"),
            win_streak: row("CT_CalculateArmyWinStreakIncome", "WinStreakCount"),
            loss_streak: row("CT_CalculateArmyLossStreakIncome", "LossStreakCount"),
            matchup,
            max_score,
            min_score: d["matchmaking"]["MinPvPMatchupScore"].as_f64().unwrap(),
            base_damage: d["player_damage"]["base_per_stage"]["value"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect(),
            units_deal_damage: d["player_damage"]["remaining_units_deal_damage"]["value"].as_bool().unwrap(),
            health: number("Health", 100.0),
            interest_threshold: number("InterestThreshold", 10.0),
            max_interest: number("MaxInterest", 5.0),
            gold_per_win: number("GoldPerPVPWin", 1.0),
            minimum_team_size: number("MinimumTeamSize", 0.0),
            max_team_size_bonus: number("MaxTeamSizeBonus", 0.0),
            team_size_of,
            places,
            raw: d,
        }
    }

    /// How many of the team size's places a unit of this data takes (team_size_of). 1 for a name that is no unit data
    /// (a test's own).
    pub fn contribution(&self, data: &str) -> i64 {
        self.team_size_of.get(data).copied().unwrap_or(1)
    }

    /// A unit's TeamSizeContribution: its actor's attribute as the engine last read it from the army's world (an effect
    /// may change it: GE_TheGoldenDragon adds its curve's IncreasedTeamSizeContribution), else its data's.
    pub fn unit_contribution(&self, u: &crate::shop::Unit) -> i64 {
        u.team_size.unwrap_or_else(|| self.contribution(u.data.as_str()))
    }

    /// The data may not stand at that army location.
    pub fn restricted(&self, data: &str, location: i64) -> bool {
        self.places.restricted.get(data).map_or(false, |m| m & location != 0)
    }

    /// The units of a board that are over the team size: the board's units, in the army list's order, sorted by the
    /// time they came onto it, the LATEST first. Of units that came in one instant (the planning's end puts several
    /// there) the sort says which is first (three equal ones a, b, c come out b, c, a: uesort.rs). From the front,
    /// those that count for the team size until their NUMBER is the excess (the count less the team size: a unit that
    /// counts 2 uses up 1 of it). In the army list's order.
    pub fn overflowed(&self, army: &crate::shop::Army, team: i64) -> Vec<UnitId> {
        let count: i64 = army.board.iter().map(|&u| self.unit_contribution(&army.units[u])).sum();
        let excess = (count - team).max(0) as usize;
        if excess == 0 {
            return Vec::new();
        }
        let mut latest = army.board_listed();
        let came = army.board_times();
        crate::uesort::ue_sort(&mut latest, |a, b| came[a] > came[b]);
        let over: Vec<UnitId> = latest.into_iter().filter(|&u| self.unit_contribution(&army.units[u]) > 0).take(excess).collect();
        army.board_listed().into_iter().filter(|u| over.contains(u)).collect()
    }

    /// The phases a round goes through (ETFTPhaseType numbers), in the order run.
    pub fn phases(&self, r: &Round) -> Vec<u32> {
        self.phases.get(&r.data).map(|v| v.iter().map(|&(n, _)| n).collect()).unwrap_or_default()
    }

    /// The seconds from the round's start to the end of that phase of it.
    pub fn seconds_to(&self, r: &Round, phase: u32) -> f64 {
        self.phases.get(&r.data).map_or(0.0, |v| v.iter().filter(|x| x.0 <= phase).map(|x| x.1).sum())
    }

    pub fn planning_seconds(&self, r: &Round) -> f64 {
        self.phases.get(&r.data).and_then(|v| v.iter().find(|&&(n, _)| n == 5).map(|&(_, s)| s)).unwrap_or(0.0)
    }

    /// The interest on this gold, with the rules' own limit.
    pub fn interest(&self, gold: f64) -> f64 {
        self.max_interest.min((gold / self.interest_threshold).trunc())
    }

    /// The army's Interest: min(MaxInterest, trunc(Gold / threshold)) with the player's army's MaxInterest, or the
    /// Override its effects put on Interest (Going Long's and Hustler's 0), which stands in place of the calculation.
    pub fn interest_with(&self, gold: f64, max_interest: f64, overridden: Option<f64>) -> f64 {
        match overridden {
            Some(v) => v,
            None => max_interest.min((gold / self.interest_threshold).trunc()),
        }
    }

    pub fn passive_income(&self, round_index: u32) -> f64 {
        self.passive.eval(round_index as f64) as f64
    }

    pub fn streak_income(&self, win: i64, loss: i64) -> f64 {
        self.win_streak.eval(win as f64) as f64 + self.loss_streak.eval(loss as f64) as f64
    }

    /// The three parts, each cut to a whole number, never below 0.
    pub fn income(&self, gold: f64, round_index: u32, win: i64, loss: i64) -> f64 {
        self.income_with(gold, round_index, win, loss, self.max_interest, None)
    }

    /// income() with the interest of the player's army's numbers (interest_with).
    pub fn income_with(&self, gold: f64, round_index: u32, win: i64, loss: i64, max_interest: f64, overridden: Option<f64>) -> f64 {
        let v = self.passive_income(round_index).trunc() as i64
            + self.interest_with(gold, max_interest, overridden).trunc() as i64
            + self.streak_income(win, loss).trunc() as i64;
        v.max(0) as f64
    }

    /// income() for a player: its gold, streaks and its army's interest numbers.
    pub fn player_income(&self, p: &Player, round_index: u32) -> f64 {
        self.income_with(p.gold(), round_index, p.win_streak, p.loss_streak, p.max_interest, p.interest_override)
    }

    /// interest() for a player: its gold and its army's interest numbers.
    pub fn player_interest(&self, p: &Player) -> f64 {
        self.interest_with(p.gold(), p.max_interest, p.interest_override)
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub round_index: u32,
    pub matchmade: bool,
    pub opponent: Option<u32>,
    pub home: bool,
    pub ghost: bool,
    pub result: u8,
    pub dealt: f64,
    pub received: f64,
    /// `received` by its sources, in the order they are paid: the stage's base, then each unit left against it
    pub hits: Vec<Part>,
    /// `dealt` the same way when a ghost army takes it (told as any army's, nobody's Health); empty for any other opponent
    pub ghost_hits: Vec<Part>,
    pub score: f64,
    pub possible: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct Player {
    pub number: u32,
    pub shop: Shop,
    pub health: f64,
    pub win_streak: i64,
    pub loss_streak: i64,
    pub standing: u32,
    pub planning_health: i64,
    /// the interest part of the last planning income
    pub last_interest: i64,
    /// the number of the player this one fights in the round (a ghost: the copied one), from the pairing to the end
    /// of the round's fights
    pub fighting: Option<u32>,
    /// its army's Health has fallen to 0 or less: never cleared, its Health does not rise any more
    pub dead: bool,
    /// that death has been told (Match::newly_dead)
    pub death_told: bool,
    pub eliminated: bool,
    pub place: Option<u32>,
    pub out_round: Option<u32>,
    pub entries: Vec<Entry>,
    pub last_fielded: Vec<(crate::Name, u32)>,
    pub charms_offered: Vec<crate::Name>,
    /// the army's numbers the frame reads, as the army's effects leave them (tft-engine charms_match.rs take_numbers);
    /// the rules' values at the start
    pub health_max: f64,
    /// MaxInterest (the income's interest)
    pub max_interest: f64,
    /// an Override on the army's Interest (Going Long, Hustler: 0)
    pub interest_override: Option<f64>,
    /// MinimumTeamSize and MaxTeamSizeBonus (team_size)
    pub minimum_team_size: f64,
    pub max_team_size_bonus: f64,
    /// what the army's effects do to the player damage it takes: the modifiers in force on its IncomingDamage as a
    /// line, value x incoming_mul + incoming_add (GE_CursedCrown_Army x 2; taken_damage)
    pub incoming_add: f64,
    pub incoming_mul: f64,
    /// gold from the units the planning's end sold (over the team size with the bench full: planning_left), all match
    /// long
    pub planning_sale_gold: f64,
    /// gold the match's encounter gave at a planning's start (Gold Subscription, Final Showdown; encounters.rs), all
    /// match long
    pub encounter_gold: f64,
}

impl Player {
    /// The army's Health changed by `d`; what was applied. Once at 0 or less it does not rise (`dead`).
    pub fn change_health(&mut self, d: f64) -> f64 {
        if d > 0.0 && self.dead {
            return 0.0;
        }
        let before = self.health;
        self.health += d;
        self.dead |= before > 0.0 && self.health <= 0.0;
        d
    }
    pub fn gold(&self) -> f64 {
        self.shop.gold
    }
    pub fn level(&self) -> u32 {
        self.shop.level
    }
    /// The damage the army takes for the pending total `raw` (stage base + units left): `raw` as the base of its
    /// IncomingDamage, read back with every modifier in force, at least 1 (floats); raw 0: no damage.
    pub fn taken_damage(&self, raw: f64) -> f64 {
        if raw <= 0.0 {
            return raw;
        }
        ((raw as f32) * (self.incoming_mul as f32) + (self.incoming_add as f32)).max(1.0) as f64
    }
}

#[derive(Clone, Debug, Default)]
pub struct FightResult {
    /// Some(true): home won, Some(false): away won, None: a draw
    pub home_won: Option<bool>,
    pub home_left: Vec<f64>,
    pub away_left: Vec<f64>,
}

/// Rounded to the nearest whole number, halves up.
pub fn round_half_up(v: f64) -> i64 {
    (v + 0.5).floor() as i64
}

/// The player's streak as (type: 2 wins, 0 losses, 1 none; length).
pub fn streak_of(p: &Player) -> (u8, i64) {
    if p.win_streak > 0 {
        (2, p.win_streak)
    } else if p.loss_streak > 0 {
        (0, p.loss_streak)
    } else {
        (1, 0)
    }
}

/// One pairing of a round: (host, visitor or none for monsters, score, the visitor is a ghost of its army).
pub type Pairing = (usize, Option<usize>, f64, bool);

/// A part of the damage an army deals: from which of its units left (by its place among them), or None for the stage's base, which
/// is its tactician's; and how much.
pub type Part = (Option<usize>, f64);

/// One entry of the damage a side of a fight takes, about to be paid (Match::hits): from whom (Part), the player who deals it (None:
/// monsters), the player whose army takes it or None for the ghost army, the amount, what still waits for that army after it, and
/// whether the fight was one against a ghost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub from: Option<usize>,
    pub source: Option<usize>,
    pub target: Option<usize>,
    pub amount: f64,
    pub left: f64,
    pub ghost: bool,
}

/// A hit paid (Match::take_hit): the player whose army dealt it, the player whose army took it or None for the ghost
/// army (its Health stays, the whole amount counts as dealt), the amount, the player's Health before this hit, what
/// still waits for him, and whether the fight was one against a ghost.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Paid {
    pub source: usize,
    pub target: Option<usize>,
    pub amount: f64,
    pub before: f64,
    pub left: f64,
    pub ghost: bool,
}

/// The damage of a side by its sources: `total`, what the army takes in the end, shared out over the entries as they
/// came, each its share rounded down but 1 at least while 1 is left to give; what is left over goes to the entry with
/// the largest share, the first of equals. (Floats.)
fn shared_out(total: f64, parts: &[Part]) -> Vec<Part> {
    let (total, raw) = (total as f32, parts.iter().map(|x| x.1 as f32).sum::<f32>());
    let (mut given, mut most, mut largest) = (0f32, 0f32, None);
    let mut out: Vec<f32> = Vec::with_capacity(parts.len());
    for (i, x) in parts.iter().enumerate() {
        let share = total * x.1 as f32 / raw;
        if share > most {
            (most, largest) = (share, Some(i));
        }
        let v = if total - given >= 1.0 { share.floor().max(1.0) } else { 0.0 };
        given += v;
        out.push(v);
    }
    if let Some(i) = largest.filter(|_| total - given > 0.0) {
        out[i] += total - given;
    }
    parts.iter().zip(out).map(|(x, v)| (x.0, f64::from(v))).collect()
}

/// What a match asks of the outside: the fight, the players' decisions, and the charm hooks (bound when the match's
/// shops offer charms).
#[allow(unused_variables)]
pub trait MatchHooks {
    fn fight(&mut self, m: &mut Match, home: usize, away: Option<usize>, r: &Round, ghost: bool) -> FightResult;
    /// Run all fights of a combat round together in one shared world. Returning `None` falls back to calling `fight`
    /// per pairing.
    fn fight_round(&mut self, m: &mut Match, fights: &[(usize, Option<usize>, f64, bool)], r: &Round) -> Option<Vec<FightResult>> {
        None
    }
    /// fight_round enters the combat phase (9) itself, once the round's fight boards stand (the armies are deployed in
    /// phase 8): the frame does not tell the charms of it then.
    fn fights_enter_combat(&self) -> bool {
        false
    }
    fn decide(&mut self, m: &mut Match, player: usize) {}
    /// Optional round-wide planning decision hook (returns true if handled; otherwise `decide` is called per alive
    /// player), for one who merges all players' planning actions onto one shared clock.
    fn decide_round(&mut self, m: &mut Match, r: &Round) -> bool {
        false
    }
    fn charms_on(&self) -> bool {
        false
    }
    fn charms_round_entered(&mut self, m: &mut Match, player: usize, r: &Round) {}
    fn charms_phase(&mut self, m: &mut Match, player: usize, phase: u32, r: &Round) {}
    /// Match-wide phase transition (default calls `charms_phase` for every alive player; a shared-world implementation
    /// transitions the single match world once for all players).
    fn charms_phase_all(&mut self, m: &mut Match, phase: u32, r: &Round) {
        for p in m.alive() {
            self.charms_phase(m, p, phase, r);
        }
    }
    fn charms_planning_ended(&mut self, m: &mut Match, player: usize) {}
    /// the rest of the round's last phase (CombatDeparture) passes: nobody acts in it, the scripts do (Good FOURtune
    /// locks its shop 0.01 s before the phase's end); after the eliminations
    fn departure_passes(&mut self, m: &mut Match, r: &Round) {}
    /// the match changed the player's board (planning_left's moves): its army's traits follow
    /// (charms_match.rs EngineCharms::follow)
    fn charms_board_changed(&mut self, m: &mut Match, player: usize) {}
    /// a fight of the player's own army is over: its result and the streak, after the round's entry and the streak,
    /// before the win's gold and the damage. Not called for a fight that fight_round recorded itself, in the frame it
    /// ended (Match::recorded).
    fn charms_combat_result(&mut self, m: &mut Match, player: usize, r: &Round, result: u8, streak_type: u8, streak_length: i64) {}
    /// the pending damage of one side of a fight has been paid (Paid)
    fn charms_damage_paid(&mut self, m: &mut Match, r: &Round, paid: &Paid) {}
    /// `dead`'s army has fallen to 0 Health (Match::newly_dead): every player's scripts hear it, in one walk
    fn charms_player_death(&mut self, m: &mut Match, dead: usize) {}
    /// an eliminated player's units have left the match: its army's own abilities go
    fn charms_army_out(&mut self, m: &mut Match, player: usize) {}
    /// an augment round's offers are rolled: after the round is entered, before the planning phase's grants
    fn augments_round_begins(&mut self, m: &mut Match, r: &Round) {}
    /// the players' decisions are over: the offers still open time out
    fn augments_planning_ended(&mut self, m: &mut Match, r: &Round) {}
    /// The encounter's loot the match cannot open (encounters.rs Encounters::loot_due): the engine opens it.
    fn encounter_loot(&mut self, m: &mut Match, r: &Round) {}
    /// the player's star-ups are run until nothing merges (the engine tells its world of them)
    fn settle_star_ups(&mut self, m: &mut Match, player: usize) {
        let Match { players, pool, .. } = m;
        players[player].shop.army.settle(pool);
    }
    /// the listeners of a player's shop (its charm manager)
    fn shop_hooks(&mut self, player: usize) -> Option<&mut dyn ShopHooks> {
        None
    }
    /// who fights whom in a matchmade round in place of the match's own pairing (pair): (home, away, score, ghost);
    /// None (the default): the match pairs
    fn pairing(&mut self, m: &mut Match, r: &Round) -> Option<Vec<(usize, Option<usize>, f64, bool)>> {
        None
    }
    /// a living player's planning grant (Shop::planning_starts) is about to be paid (`before`) or was paid
    fn planning_grant(&mut self, m: &mut Match, player: usize, before: bool) {}
}

pub struct Match {
    pub rules: Arc<Rules>,
    pub data: Arc<ShopData>,
    pub pool: Pool,
    pub players: Vec<Player>,
    /// the player list as the standings keep it (indices into `players`)
    pub order: Vec<usize>,
    /// the round's entries: the players in the order of their standings as the round began, best first
    pub entries: Vec<usize>,
    pub next_round: usize,
    pub now: f64,
    pub over: bool,
    pub round: Option<usize>,
    pub rand: Box<dyn Rand>,
    possible: HashMap<u32, BTreeSet<u32>>,
    /// who meets whom in the round that is on, drawn as it was entered, and whether by the match itself (else by a hook). Nobody is told
    /// before phase 7: no view of a player's reads it.
    paired: Option<(Vec<Pairing>, bool)>,
    /// the match's encounter (encounters.rs; None: no encounter and no first champion)
    pub encounters: Option<Box<crate::encounters::Encounters>>,
    /// the rows the match-start draws gave, in the order of the set data's variation tables (Ocean Song's pair, the
    /// Collab group, True Damage's quest; tft-engine variation.rs draws them and puts them over the datas)
    pub variation: Vec<crate::Name>,
    /// the hosts of this round's fights that MatchHooks::fight_round recorded in the frame each ended (record_side,
    /// win_gold, and pay for a ghost fight); settle_fights then only pays what is still open
    pub recorded: BTreeSet<usize>,
    /// how long the round under way took on the match's clock, when it is known (env.rs, whose players act in the fights too): round_leaves
    pub round_took: f64,
    /// the players put out in the combat (put_out): their armies leave with the round's others, before them
    going: Vec<usize>,
}

/// One pairing of the slots: (a, b) with b None for a's ghost round.
type Pairs = Vec<(usize, Option<usize>)>;

impl Match {
    pub fn new(rules: Arc<Rules>, data: Arc<ShopData>, rand: Box<dyn Rand>, players: usize) -> Match {
        let pool = Pool::new(&data);
        let players: Vec<Player> = (0..players)
            .map(|i| Player {
                number: i as u32 + 1,
                shop: Shop::new(&data),
                health: rules.health,
                win_streak: 0,
                loss_streak: 0,
                standing: i as u32 + 1,
                planning_health: 100,
                last_interest: 0,
                fighting: None,
                dead: false,
                death_told: false,
                eliminated: false,
                place: None,
                out_round: None,
                entries: Vec::new(),
                last_fielded: Vec::new(),
                charms_offered: Vec::new(),
                health_max: rules.health,
                max_interest: rules.max_interest,
                interest_override: None,
                minimum_team_size: rules.minimum_team_size,
                max_team_size_bonus: rules.max_team_size_bonus,
                incoming_add: 0.0,
                incoming_mul: 1.0,
                planning_sale_gold: 0.0,
                encounter_gold: 0.0,
            })
            .collect();
        let order: Vec<usize> = (0..players.len()).collect();
        Match { rules, data, pool, players, entries: order.clone(), order, next_round: 0, now: 0.0, over: false, round: None, rand, possible: HashMap::new(), paired: None, encounters: None, variation: Vec::new(), recorded: BTreeSet::new(), round_took: 0.0, going: Vec::new() }
    }

    /// The match with an encounter: "draw" (round 1-1 draws one) or an encounter's name.
    pub fn set_encounter(&mut self, data: Arc<crate::encounters::EncounterData>, choice: &str) {
        self.encounters = Some(Box::new(crate::encounters::Encounters::new(data, choice)));
    }

    /// The opening encounter's draw, at the match's set-up: right after the set's own draws and before the loot's lists
    /// and the augment tiers. It begins at 1-1 (Encounters::round_entered).
    pub fn draw_opening_encounter(&mut self) {
        let Some(e) = self.encounters.as_ref().filter(|e| e.choice.is_none() && e.name.is_none() && e.opening.is_none()) else { return };
        let data = e.data.clone();
        let first = self.rules.rounds.iter().find(|r| r.kind == "Encounter").map_or((1, 1), |r| (r.stage, r.number));
        let drawn = crate::encounters::draw(&data, self, first.0, first.1).map(|n| n.as_str().to_owned());
        self.encounters.as_mut().expect("asked above").opening = Some(drawn);
    }

    pub fn alive(&self) -> Vec<usize> {
        (0..self.players.len()).filter(|&i| !self.players[i].eliminated).collect()
    }

    /// A shop call's environment for one player (the match's pool and random numbers, the player's listeners).
    pub fn with_shop<R>(
        &mut self,
        hooks: &mut dyn MatchHooks,
        p: usize,
        f: impl FnOnce(&mut Shop, &mut ShopEnv) -> R,
    ) -> R {
        let mut none = NoHooks;
        let listeners: &mut dyn ShopHooks = match hooks.shop_hooks(p) {
            Some(h) => h,
            None => &mut none,
        };
        let mut env = ShopEnv { data: &self.data, pool: &mut self.pool, rand: &mut *self.rand, hooks: listeners };
        let was = tft_rng::tape::player(p as u8 + 1);
        let out = f(&mut self.players[p].shop, &mut env);
        tft_rng::tape::player(was);
        out
    }

    /// How many units may stand on the board: max(floor(MinimumTeamSize), floor(Level) + floor(MaxTeamSizeBonus)), not
    /// below 0; the two numbers are the army's (Player), 0 unless an effect changed them, so the level (Solo Leveling:
    /// MinimumTeamSize 1 and MaxTeamSizeBonus -100, a team of one).
    /// The tactician's items are in MaxTeamSizeBonus already: their ItemEffects add to the army's attribute in its
    /// engine world (CT_Tacticians* BonusTeamSize 1), which the match takes back (tft-engine charms_match.rs take).
    /// Adding Army::items_team_size here as well would count each item twice.
    pub fn team_size(&self, p: usize) -> usize {
        let pl = &self.players[p];
        let bonus = pl.max_team_size_bonus;
        let n = (pl.minimum_team_size.floor() as i64).max(pl.level() as i64 + bonus.floor() as i64);
        n.max(0) as usize
    }

    /// The board's team size count: its units' contributions summed (Rules.contribution). A unit goes on the board only
    /// when it fits: the count and its contribution within the team size. The player's own move is held to the same
    /// test (a swap: size + coming - leaving <= max).
    pub fn board_count(&self, p: usize) -> i64 {
        let a = &self.players[p].shop.army;
        a.board.iter().map(|&u| self.rules.unit_contribution(&a.units[u])).sum()
    }

    /// May the player put this unit at that army location: its drag tags. DragDrop.Draggable.Disabled: nowhere;
    /// BoardOnly: the Board alone; BenchOnly: the Bench alone. The place is asked, not the way: from hex to hex too.
    pub fn drag_allowed(&self, p: usize, unit: UnitId, location: i64) -> bool {
        let u = &self.players[p].shop.army.units[unit];
        !u.no_drag && (location == BOARD || !self.board_only(p, unit)) && (location == BENCH || !self.rules.places.bench_only.contains(u.data.as_str()))
    }

    /// May the player drag `unit` to hex `to` of its half: the drag's tags of the unit for the Board and of the one it
    /// changes places with for the place that one would go to, and the data's places?
    /// - From hex to hex: not while the board holds more than the team size.
    /// - From the bench: not a unit kept on the bench (BenchOnly, or its data bars the Board); to a free hex when it
    /// fits; onto a unit (a swap) when the count after it is within the team size (size + incoming - outgoing <= max,
    /// so a board over the team size refuses a swap of equals too), and never one that sends a BoardOnly unit to the
    /// bench.
    pub fn can_place(&self, p: usize, unit: UnitId, to: (i32, i32)) -> bool {
        self.can_place_in(p, unit, to, self.team_size(p) as i64, self.board_count(p))
    }

    /// can_place with the team size and the board's count given (for a caller that asks many moves at once).
    pub fn can_place_in(&self, p: usize, unit: UnitId, to: (i32, i32), team: i64, count: i64) -> bool {
        let army = &self.players[p].shop.army;
        if !(0..4).contains(&to.0) || !(0..7).contains(&to.1) {
            return false;
        }
        let there = army.board.iter().copied().find(|&u| army.units[u].coord == Some(to));
        let on_board = army.board.contains(&unit);
        // (the unit for the Board, the one there for the unit's old place)
        if !self.drag_allowed(p, unit, BOARD) || there.is_some_and(|v| v != unit && !self.drag_allowed(p, v, if on_board { BOARD } else { BENCH })) {
            return false;
        }
        if on_board {
            return there != Some(unit) && count <= team;
        }
        let data = army.units[unit].data.as_str();
        if !(army.bench.contains(&unit) || army.off_grid.contains(&unit)) || self.rules.restricted(data, BOARD) {
            return false;
        }
        let takes = |u: UnitId| self.rules.unit_contribution(&army.units[u]);
        match there {
            None => count + takes(unit) <= team,
            Some(v) => count + takes(unit) - takes(v) <= team,
        }
    }

    /// The player may not drag the unit off the board (DragDrop.Draggable.BoardOnly: its data's, a clone's, an effect's).
    pub fn board_only(&self, p: usize, unit: UnitId) -> bool {
        let u = &self.players[p].shop.army.units[unit];
        u.clone || u.board_only || self.rules.places.board_only.contains(u.data.as_str())
    }

    /// May the player drag `unit` from the board to the bench (to_bench)?
    pub fn can_bench(&self, p: usize, unit: UnitId) -> bool {
        let army = &self.players[p].shop.army;
        army.board.contains(&unit) && !army.bench_full() && self.drag_allowed(p, unit, BENCH) && !self.rules.restricted(army.units[unit].data.as_str(), BENCH)
    }

    /// May the player drag the bench unit to bench spot `s` (in every phase but 0 to 3)? Not onto its own spot; a trade
    /// with a unit there asks both units' drag tags and a team that is not over its size. An anvil is traded like a
    /// unit: who stands on the spot may be any actor of the army, and an anvil's own tag, DragDrop.Draggable.BenchOnly,
    /// lets it go from spot to spot.
    pub fn can_move_on_bench(&self, p: usize, unit: UnitId, s: u32) -> bool {
        let army = &self.players[p].shop.army;
        if !army.bench.contains(&unit) || s as usize >= army.bench_capacity || army.units[unit].bench_slot == Some(s) || !self.drag_allowed(p, unit, BENCH) {
            return false;
        }
        match army.bench_spot(s) {
            crate::shop::BenchSpot::Free => true,
            crate::shop::BenchSpot::Anvil => self.board_count(p) <= self.team_size(p) as i64,
            crate::shop::BenchSpot::Unit(v) => self.drag_allowed(p, v, BENCH) && self.board_count(p) <= self.team_size(p) as i64,
        }
    }

    /// May the player sell the unit now (Shop::can_sell and its data's own effects)?
    pub fn can_sell(&self, p: usize, unit: UnitId) -> bool {
        let shop = &self.players[p].shop;
        shop.can_sell(unit) && !self.rules.places.cannot_be_sold.contains(shop.army.units[unit].data.as_str())
    }

    /// The player puts a unit on a free hex of its half (put_on_board), when the unit's drag tags let it.
    pub fn place(&mut self, p: usize, unit: UnitId, coord: (i32, i32)) -> bool {
        self.players[p].shop.army.next_instant(); // (an act of its own)
        self.drag_allowed(p, unit, BOARD) && self.put_on_board(p, unit, coord)
    }

    /// A unit of the player on a free hex of its half, from the bench or from another hex (when it fits: board_count).
    /// From hex to hex not while the board holds more than the team size, onto the board not a data that bars it. The
    /// drag's tags are the player's alone: the planning's end does not ask them.
    fn put_on_board(&mut self, p: usize, unit: UnitId, coord: (i32, i32)) -> bool {
        let team = self.team_size(p);
        let count = self.board_count(p);
        let fits = count + self.rules.unit_contribution(&self.players[p].shop.army.units[unit]) <= team as i64;
        let barred = self.rules.restricted(self.players[p].shop.army.units[unit].data.as_str(), BOARD);
        let army = &mut self.players[p].shop.army;
        let on_board = army.board.contains(&unit);
        if on_board && count > team as i64 {
            return false;
        }
        if !(0..4).contains(&coord.0) || !(0..7).contains(&coord.1)
            || army.board.iter().any(|&u| u != unit && army.units[u].coord == Some(coord))
        {
            return false;
        }
        if !on_board {
            if !(army.bench.contains(&unit) || army.off_grid.contains(&unit)) || !fits || barred {
                return false;
            }
            army.bench.retain(|&u| u != unit);
            army.off_grid.retain(|&u| u != unit);
            army.onto_board(unit);
        }
        army.units[unit].coord = Some(coord);
        true
    }

    /// The player's drag of a board unit to the bench (can_bench: a BoardOnly unit stays, a clone among them, and a Disabled one).
    pub fn to_bench(&mut self, p: usize, unit: UnitId) -> bool {
        self.can_bench(p, unit) && self.moved_to_bench(p, unit)
    }

    /// A board unit moved to the bench's lowest free spot: only the bench's room and the data's restricted places are
    /// asked, not the drag's tags (as the planning's end does it).
    fn moved_to_bench(&mut self, p: usize, unit: UnitId) -> bool {
        let barred = self.rules.restricted(self.players[p].shop.army.units[unit].data.as_str(), BENCH);
        let army = &mut self.players[p].shop.army;
        if !army.board.contains(&unit) || army.bench_full() || barred {
            return false;
        }
        army.board.retain(|&u| u != unit);
        army.bench_add(unit, None);
        army.units[unit].coord = None;
        army.left_board_for_bench(unit);
        true
    }

    /// The board when the planning phase (5) ends, for one player:
    /// - (1) the units over the team size (overflowed) leave the board, in the army list's order: each to the bench's
    /// first free spot, or sold (the shop's sale) when the bench is full;
    /// - (2) the board is filled: while it holds fewer than the team size, the bench's units in their spot order, each
    /// that may stand there and fits, go to the board's first free spot (its hexes row after row).
    ///
    /// The board's list is in the order its units went on it (the newest is over first); a move from hex to hex changes
    /// nothing of it. The over and the fit count the units' contributions (board_count): a tree or a training dummy (0)
    /// is never over and always fits; the excess is a number of units.
    pub fn planning_left(&mut self, hooks: &mut dyn MatchHooks, p: usize) {
        // (1) each board unit in the army list's order that is over the size when its turn comes (a move recounts the
        // team, so the flags follow)
        for u in self.players[p].shop.army.board_listed() {
            if !self.overflowed(p).contains(&u) {
                continue;
            }
            if self.players[p].shop.army.bench_full() {
                // sold as the player would sell it, with the same test: refused (an augment offer or an armory still
                // open, a unit not for sale) the unit stays on the board and fights
                if !self.can_sell(p, u) {
                    continue;
                }
                let before = self.players[p].shop.gold;
                self.with_shop(hooks, p, |shop, env| {
                    shop.sell(env, u);
                });
                let sold = self.players[p].shop.gold - before;
                self.players[p].planning_sale_gold += sold;
            } else if self.moved_to_bench(p, u) {
                hooks.charms_board_changed(self, p);
            }
        }
        // (2) the bench in its spots' order onto the lowest free hexes while there is room
        let team = self.team_size(p);
        let bench: Vec<UnitId> = self.players[p].shop.army.bench.clone();
        // (all of them in one instant: their board times are equal)
        self.players[p].shop.army.next_instant();
        for u in bench {
            let count = self.board_count(p);
            if count >= team as i64 {
                break;
            }
            let army = &self.players[p].shop.army;
            if count + self.rules.unit_contribution(&army.units[u]) > team as i64 {
                continue;
            }
            let taken: Vec<(i32, i32)> = army.board.iter().filter_map(|&x| army.units[x].coord).collect();
            let free = (0..4).flat_map(|r| (0..7).map(move |c| (r, c))).find(|c| !taken.contains(c));
            if let Some(c) = free {
                if self.put_on_board(p, u, c) {
                    hooks.charms_board_changed(self, p);
                }
            }
        }
    }

    /// The player's units over the team size (Rules::overflowed).
    pub fn overflowed(&self, p: usize) -> Vec<UnitId> {
        self.rules.overflowed(&self.players[p].shop.army, self.team_size(p) as i64)
    }

    /// A unit (or an anvil) has left the army from the bench outside the phases 8 to 12: the units over the team size
    /// move onto the bench while it has room, none is sold. True when the board changed.
    pub fn overflow_to_bench(&mut self, p: usize) -> bool {
        if !std::mem::take(&mut self.players[p].shop.army.bench_left) {
            return false;
        }
        let mut moved = false;
        for u in self.players[p].shop.army.board_listed() {
            if self.overflowed(p).contains(&u) {
                moved |= self.moved_to_bench(p, u);
            }
        }
        moved
    }

    // -- one round
    pub fn play_round(&mut self, hooks: &mut dyn MatchHooks) -> usize {
        let (ri, r) = self.begin_round(hooks);
        if r.planning && !hooks.decide_round(self, &r) {
            for p in self.alive() {
                hooks.decide(self, p);
            }
        }
        self.end_round(hooks, ri, &r);
        ri
    }

    /// A round up to the players' decisions: the round is entered (the charms told), and in a planning round
    /// every living player's planning starts (income, the free roll). Returns the round's index and the round.
    pub fn begin_round(&mut self, hooks: &mut dyn MatchHooks) -> (usize, Round) {
        assert!(!self.over);
        // what a star-up of the time after the last fight used up (a champion out of an orb: the loot is collected once
        // the clock stands at this round's start) goes a second after it, long before this round: in the pool for
        // everybody's first roll
        let now = self.now;
        for pl in &mut self.players {
            pl.shop.army.leaving.iter_mut().for_each(|l| l.0 = l.0.min(now));
        }
        let ri = self.next_round;
        let r = self.rules.rounds[ri].clone();
        self.next_round += 1;
        self.round = Some(ri);
        self.entries = self.order.clone();
        // before any phase is told: who meets whom. It stays the match's secret until phase 7
        self.paired = if r.matchmade && r.kind == "Combat" { Some(hooks.pairing(self, &r).map_or_else(|| (self.pair(), true), |v| (v, false))) } else { None };
        for s in self.players.iter_mut().filter_map(|pl| pl.shop.steer.as_mut()) {
            s.on |= (r.stage, r.number) >= s.from; // (helped luck begins: shop.rs Steer)
        }
        for p in self.alive() {
            // the shop's Round lifetimes: the shops hear the new round's first phase before the traits and armies do
            self.players[p].shop.round_entered();
            // the round's modifier shuts the shop before any phase is told
            if !r.shop_open {
                self.players[p].shop.set_disable_tag(ROUND_MODIFIER);
            }
        }
        if let Some(mut e) = self.encounters.take() {
            e.round_entered(self, &r); // 1-1: the encounter
            self.encounters = Some(e);
            self.tell_granted(hooks);
            hooks.encounter_loot(self, &r);
        }
        let charms = hooks.charms_on();
        let phases = self.rules.phases(&r);
        if charms {
            for p in self.alive() {
                hooks.charms_round_entered(self, p, &r);
            }
        }
        for &phase in phases.iter().filter(|&&ph| ph <= 5) {
            self.enter_phase(hooks, phase, charms, &r);
            // (the planning's star-ups come after the shop's handler of its entry: below)
            if phase != 5 {
                self.army_phase(hooks, phase);
            }
        }
        hooks.augments_round_begins(self, &r);
        if r.planning {
            // the encounter tasks on the planning's entry run before the shop's handler there (last bound first:
            // Encounters::planning_entered)
            if let Some(mut e) = self.encounters.take() {
                // (what they put onto a board comes in this one instant)
                self.players.iter_mut().for_each(|pl| pl.shop.army.next_instant());
                e.planning_entered(self, &r);
                self.encounters = Some(e);
                self.tell_granted(hooks);
            }
            // what the last round's star-ups used up is back in the pool before anybody's roll
            let (now, pool) = (self.now, &mut self.pool);
            self.players.iter_mut().for_each(|pl| pl.shop.army.advance(now, pool));
            // each player's shop is a listener of its own on the planning's entry (experience, gold and the free roll),
            // and the listeners are told from the last bound to the first: the last player is served first
            for p in self.alive().into_iter().rev() {
                let pl = &mut self.players[p];
                pl.planning_health = pl.health.trunc() as i64;
                let interest = self.rules.player_interest(pl).trunc() as i64; // the income's interest part
                pl.shop.should_reroll = r.reroll;
                pl.shop.grant_exp = r.grant_exp;
                pl.shop.grant_gold = r.grant_gold;
                let income = self.rules.player_income(pl, r.index); // the army's interest numbers
                let now = self.now;
                hooks.planning_grant(self, p, true);
                self.with_shop(hooks, p, |shop, env| shop.planning_starts(env, now, income));
                hooks.planning_grant(self, p, false);
                if r.grant_gold {
                    // written with the gold; its readers come later in the planning
                    self.players[p].last_interest = interest;
                }
            }
            if let Some(mut e) = self.encounters.take() {
                e.planning_started(self, &r);
                self.encounters = Some(e);
                hooks.encounter_loot(self, &r);
            }
        }
        // the planning's entry is told first (the encounter's tasks, the shop's exp, gold and free roll), then every
        // army's star-ups run
        if phases.contains(&5) {
            self.army_phase(hooks, 5);
        }
        (ri, r)
    }

    /// The rest of a round after the players' decisions: the planning phase ends (the charms told), the fights,
    /// the standings, the eliminations, the clock, the end of the match after the last round.
    pub fn end_round(&mut self, hooks: &mut dyn MatchHooks, _ri: usize, r: &Round) {
        self.planning_ends(hooks, r);
        let fights = if r.kind == "Combat" { self.draw_fights(hooks, r) } else { Vec::new() };
        for phase in self.phases_between(r, 6, 8) {
            self.next_phase(hooks, phase, r);
        }
        if r.kind == "Combat" {
            self.combat_begins(hooks, &fights, r);
            let results = hooks.fight_round(self, &fights, r);
            self.settle_fights(hooks, fights, results, r);
            for phase in self.phases_between(r, 10, u32::MAX) {
                self.next_phase(hooks, phase, r);
            }
            self.eliminations(hooks, r);
        }
        // (a carousel's departure too, before the next round is told: the scripts' waits on its end hear it in its own round)
        self.combat_leaves(hooks, r);
        self.round_leaves();
    }

    // The parts of a round after the players' decisions, for one who acts between them (tft-engine env.rs):
    // planning_ends, draw_fights, next_phase for 7 and 8, combat_begins, the fights, settle_fights, next_phase for 10
    // to 12, eliminations, combat_leaves, round_leaves; end_round is all of them in this order.

    /// The round's phases from `from` to `to`, in order.
    pub fn phases_between(&self, r: &Round, from: u32, to: u32) -> Vec<u32> {
        self.rules.phases(r).into_iter().filter(|ph| (from..=to).contains(ph)).collect()
    }

    /// The planning is over: every board is trimmed and filled, the offers still open are taken by timeout, the charms told.
    pub fn planning_ends(&mut self, hooks: &mut dyn MatchHooks, r: &Round) {
        if !r.planning {
            return;
        }
        // the planning's exit comes before the offers still open are taken by timeout, at the entry of phase 7: what
        // such an augment gives comes after the board is filled
        for p in self.alive() {
            self.planning_left(hooks, p);
        }
        hooks.augments_planning_ended(self, r);
        if hooks.charms_on() {
            for p in self.alive() {
                hooks.charms_planning_ended(self, p);
            }
        }
    }

    /// The round enters its phase 7 or 8, or one after the fights.
    pub fn next_phase(&mut self, hooks: &mut dyn MatchHooks, phase: u32, r: &Round) {
        let told = hooks.charms_on() && (r.planning || phase > 9);
        self.enter_phase(hooks, phase, told, r);
        self.army_phase(hooks, phase);
    }

    /// The combat phase (9) begins: the boards fielded are noted, who fights whom is known to the scripts.
    pub fn combat_begins(&mut self, hooks: &mut dyn MatchHooks, fights: &[Pairing], r: &Round) {
        for p in self.alive() {
            let army = &self.players[p].shop.army;
            let fielded = army.board_listed().iter().map(|&u| (army.units[u].data, army.units[u].level)).collect();
            self.players[p].last_fielded = fielded;
        }
        // The Combat phase (9) is entered with the round's pairing known (Kingslayer reads the enemy army's Health at its entry).
        for &(home, away, _, ghost) in fights {
            if let Some(a) = away {
                self.players[home].fighting = Some(self.players[a].number);
                if !ghost {
                    self.players[a].fighting = Some(self.players[home].number);
                }
            }
        }
        for phase in self.phases_between(r, 9, 9) {
            let told = hooks.charms_on() && !hooks.fights_enter_combat();
            self.enter_phase(hooks, phase, told, r);
            self.army_phase(hooks, phase);
        }
        self.recorded.clear();
    }

    /// The standings and the eliminations, once the last phase is entered.
    pub fn eliminations(&mut self, hooks: &mut dyn MatchHooks, r: &Round) {
        self.standings(r.index);
        self.eliminate(hooks, r);
        if let Some(e) = self.encounters.as_mut() {
            e.combat_ended(r);
        }
    }

    /// The last phase's seconds that are left pass.
    pub fn combat_leaves(&mut self, hooks: &mut dyn MatchHooks, r: &Round) {
        if hooks.charms_on() && !self.over {
            hooks.departure_passes(self, r);
        }
    }

    /// The round is left: its modifier's tag goes, the clock stands at the next round's start (60 s on, or more where the round
    /// took more: `round_took`), the match ends after the last round.
    pub fn round_leaves(&mut self) {
        // the round's exit takes its modifier's tag off
        for pl in &mut self.players {
            pl.shop.clear_disable_tag(ROUND_MODIFIER);
        }
        self.now += std::mem::take(&mut self.round_took).max(60.0);
        if self.next_round >= self.rules.rounds.len() && !self.over {
            self.finish();
        }
    }

    /// A phase the round enters, as each army's star-ups see it (4 the planning's arrival, 5 the planning, 7 its
    /// departure, 8 the combat's arrival, 9 the combat): a board unit is a candidate only in phase 5, a bench or
    /// off-grid unit in any phase but 3 and 4. Each phase's entry settles every army's star-ups by that phase's
    /// candidates, after the phase has been told (enter_phase): after the scripts' waits and the rest of the entry's
    /// work.
    pub fn army_phase(&mut self, hooks: &mut dyn MatchHooks, phase: u32) {
        for p in self.alive() {
            self.players[p].shop.army.enter_phase(phase);
            if self.players[p].shop.army.star_up_due() {
                hooks.settle_star_ups(self, p);
            }
            if (8..=12).contains(&phase) {
                self.players[p].shop.army.bench_left = false;
            } else if self.overflow_to_bench(p) && hooks.charms_on() {
                hooks.charms_board_changed(self, p);
            }
        }
    }

    /// The units the match's own grants just put into the armies (Army::granted) are told to the scripts now, before
    /// anything else of the phase (without an engine's world nobody hears it).
    fn tell_granted(&mut self, hooks: &mut dyn MatchHooks) {
        for p in 0..self.players.len() {
            if self.players[p].shop.army.granted.is_empty() {
                continue;
            }
            if hooks.charms_on() {
                hooks.charms_board_changed(self, p);
            }
            self.players[p].shop.army.granted.clear();
        }
    }

    /// The round enters a phase: told to the charms' side (`told`), whose world runs the old phase's rest first and gives the
    /// armies the new phase's candidates itself (tft-engine charms_match.rs phase_all).
    fn enter_phase(&mut self, hooks: &mut dyn MatchHooks, phase: u32, told: bool, r: &Round) {
        if told {
            hooks.charms_phase_all(self, phase, r);
        }
        for p in self.alive() {
            self.players[p].shop.army.enter_phase(phase);
        }
    }

    /// Plays to the end; the players in their places.
    pub fn play(&mut self, hooks: &mut dyn MatchHooks) -> Vec<usize> {
        while !self.over {
            self.play_round(hooks);
        }
        let mut v: Vec<usize> = (0..self.players.len()).collect();
        v.sort_by_key(|&i| self.players[i].place);
        v
    }

    // -- who fights whom
    fn rounds_ago(&self, p: usize, test: impl Fn(&Entry) -> bool) -> Option<u32> {
        let mut n = 0;
        for e in self.players[p].entries.iter().rev() {
            if e.matchmade {
                n += 1;
                if test(e) {
                    return Some(n);
                }
            }
        }
        None
    }

    /// The score of a pair: how long ago the two met last, the lower of both views, at most `cap`.
    fn pair_score(&self, a: usize, b: usize, cap: f64) -> f64 {
        let f = |x: usize, y: usize| -> f64 {
            let yn = self.players[y].number;
            match self.rounds_ago(x, |e| e.opponent == Some(yn)) {
                None => self.rules.max_score,
                Some(n) => self.rules.matchup.eval(n as f64) as f64,
            }
        };
        f(a, b).min(f(b, a)).min(cap)
    }

    /// The score of a player's fight against a ghost: how long ago the last one was; not capped
    fn ghost_score(&self, a: usize) -> f64 {
        match self.rounds_ago(a, |e| e.ghost) {
            None => self.rules.max_score,
            Some(n) => self.rules.matchup.eval(n as f64) as f64,
        }
    }

    /// Every way of pairing the slots, in a fixed order: the first unpaired with each later one in turn.
    fn matchings(order: &[Option<usize>], out: &mut Vec<Vec<(Option<usize>, Option<usize>)>>, prefix: &mut Vec<(Option<usize>, Option<usize>)>) {
        if order.is_empty() {
            out.push(prefix.clone());
            return;
        }
        let first = order[0];
        let rest = &order[1..];
        for i in 0..rest.len() {
            let mut remaining: Vec<Option<usize>> = Vec::with_capacity(rest.len() - 1);
            remaining.extend_from_slice(&rest[..i]);
            remaining.extend_from_slice(&rest[i + 1..]);
            prefix.push((first, rest[i]));
            Match::matchings(&remaining, out, prefix);
            prefix.pop();
        }
    }

    /// The player whose army is copied for `a`'s ghost fight: the one with the best pair score, the first of equals.
    fn ghost_source(&self, a: usize, order: &[usize], cap: f64) -> Option<usize> {
        let mut best: Option<(usize, f64)> = None;
        for &c in order {
            if c != a {
                let s = self.pair_score(a, c, cap);
                if best.map_or(true, |(_, bs)| s > bs) {
                    best = Some((c, s));
                }
            }
        }
        best.map(|(c, _)| c)
    }

    /// Shuffles the players: each place takes one of those still left at random.
    fn shuffle(&mut self, players: &mut [usize]) {
        let n = players.len();
        for i in 0..n.saturating_sub(1) {
            let k = n - i;
            tft_rng::tape::say("pairing shuffle", String::new);
            let j = ((self.rand.frand() * k as f32) as usize).min(k - 1);
            if j != 0 {
                players.swap(i, i + j);
            }
        }
    }

    /// (home, away, score, ghost) for a round of players against players: of all the ways to pair them those with the
    /// highest total score, of these those with the fewest scores of 1, and one of them at random.
    pub fn pair(&mut self) -> Vec<(usize, Option<usize>, f64, bool)> {
        // in the order of their standings as the round began, best first
        let mut order: Vec<usize> = self.entries.iter().copied().filter(|&p| !self.players[p].eliminated).collect();
        if order.is_empty() {
            order = self.alive();
        }
        if order.is_empty() {
            return Vec::new();
        }
        self.shuffle(&mut order);
        let cap = self.rules.min_score.max(self.rules.max_score - (self.players.len() - order.len()) as f64);
        let mut slots: Vec<Option<usize>> = order.iter().map(|&p| Some(p)).collect();
        if order.len() % 2 == 1 {
            slots.push(None);
        }
        let mut all = Vec::new();
        Match::matchings(&slots, &mut all, &mut Vec::new());
        let mut scored: Vec<(f64, Pairs, Vec<f64>)> = Vec::with_capacity(all.len());
        for m in all {
            let pairs: Pairs = m.into_iter().map(|(a, b)| (a.unwrap(), b)).collect();
            let scores: Vec<f64> = pairs
                .iter()
                .map(|&(a, b)| match b {
                    None => self.ghost_score(a),
                    Some(b) => self.pair_score(a, b, cap),
                })
                .collect();
            let mut total = 0.0;
            for s in &scores {
                total += s;
            }
            scored.push((total, pairs, scores));
        }
        let top = scored.iter().map(|t| t.0).fold(f64::NEG_INFINITY, f64::max);
        let best: Vec<(Pairs, Vec<f64>)> = scored.into_iter().filter(|t| t.0 == top).map(|t| (t.1, t.2)).collect();
        let mut possible: HashMap<u32, BTreeSet<u32>> = order.iter().map(|&p| (self.players[p].number, BTreeSet::new())).collect();
        for (pairs, _) in &best {
            for &(a, b) in pairs {
                let other = match b {
                    None => self.ghost_source(a, &order, cap),
                    Some(b) => Some(b),
                };
                if let Some(o) = other {
                    let on = self.players[o].number;
                    possible.get_mut(&self.players[a].number).unwrap().insert(on);
                }
                if let Some(b) = b {
                    let an = self.players[a].number;
                    possible.get_mut(&self.players[b].number).unwrap().insert(an);
                }
            }
        }
        let ones = |scores: &Vec<f64>| scores.iter().filter(|&&s| s == 1.0).count();
        let fewest = best.iter().map(|(_, s)| ones(s)).min().unwrap();
        let kept: Vec<&(Pairs, Vec<f64>)> = best.iter().filter(|(_, s)| ones(s) == fewest).collect();
        tft_rng::tape::say("pairing pick", String::new);
        let pick = ((self.rand.frand() * kept.len() as f32) as usize).min(kept.len() - 1);
        let (pairs, scores) = kept[pick].clone();
        self.possible = possible;
        pairs
            .iter()
            .zip(scores)
            .map(|(&(a, b), s)| match b {
                None => (a, self.ghost_source(a, &order, cap), s, true),
                Some(b) => (a, Some(b), s, false),
            })
            .collect()
    }

    /// Who fights whom this round, as drawn at its entry (begin_round) and shown from phase 7 on.
    pub fn draw_fights(&mut self, hooks: &mut dyn MatchHooks, r: &Round) -> Vec<Pairing> {
        if r.matchmade {
            match self.paired.take() {
                Some((v, true)) if v.iter().all(|x| !self.players[x.0].eliminated) => v,
                Some((v, false)) => {
                    self.possible.clear();
                    v
                }
                // (a round nobody began, a test's; or one who was to play is out before his fight)
                _ => self.pair(),
            }
        } else {
            self.possible.clear();
            self.alive().into_iter().map(|p| (p, None, -1.0, false)).collect()
        }
    }

    /// The fights' results recorded, told and paid, but for what the fights themselves did as they ended (`recorded`). No results:
    /// each fight is played alone now.
    pub fn settle_fights(&mut self, hooks: &mut dyn MatchHooks, fights: Vec<Pairing>, results: Option<Vec<FightResult>>, r: &Round) {
        let charms = hooks.charms_on();
        let mut round_results = results.map(|v| v.into_iter());
        for (home, away, score, ghost) in fights {
            let result = match round_results.as_mut() {
                Some(it) => it.next().expect("fight_round result per pairing"),
                None => hooks.fight(self, home, away, r, ghost),
            };
            let fight = (home, away, score, ghost);
            // (a fight that fight_round recorded as it ended is paid by it too)
            if !self.recorded.contains(&home) {
                for (player, e) in self.fight_entries(r, &fight, &result) {
                    let (result, kind, length) = self.record_side(r, player, e);
                    if charms {
                        hooks.charms_combat_result(self, player, r, result, kind, length);
                    }
                }
                self.win_gold(r, &fight);
            }
            if !self.recorded.contains(&home) {
                for hit in self.hits(r, &fight) {
                    let paid = self.take_hit(&hit);
                    if let Some(paid) = paid.filter(|_| charms) {
                        hooks.charms_damage_paid(self, r, &paid);
                    }
                    self.tell_deaths(hooks);
                }
            }
            self.tell_deaths(hooks); // (the monsters' payment, a side with no one to tell)
        }
        for pl in self.players.iter_mut() {
            pl.fighting = None;
        }
    }

    /// The entries of what an army with these units left deals: the stage's base, then each unit; one of 0 makes none.
    /// The base is filed under the player's tactician; the monsters have none, theirs goes to the first of them that
    /// stands, in one entry with his own
    fn parts(&self, r: &Round, left: &[f64], monsters: bool) -> Vec<Part> {
        let base = self.rules.base_damage[r.stage as usize];
        let mut out: Vec<Part> = vec![(None, base)];
        out.extend(left.iter().filter(|_| self.rules.units_deal_damage).enumerate().map(|(i, &v)| (Some(i), round_half_up(v) as f64)));
        if monsters && out.len() > 1 {
            out.remove(0);
            out[0].1 += base;
        }
        out.retain(|x| x.1 != 0.0);
        out
    }

    /// The round entries of a finished fight's players, the host's first: each one's result, the damage it takes (it
    /// did not win: the stage's base and the units left against it, through its army's IncomingDamage) and deals.
    pub fn fight_entries(&self, r: &Round, fight: &Pairing, result: &FightResult) -> Vec<(usize, Entry)> {
        let &(home, away, score, ghost) = fight;
        let sum = |parts: &[Part]| parts.iter().map(|x| x.1).sum::<f64>();
        // (player, is_home, enemy units left, the other player)
        let mut sides: Vec<(usize, bool, &[f64], Option<usize>)> = vec![(home, true, &result.away_left, away)];
        if let (Some(a), false) = (away, ghost) {
            sides.push((a, false, &result.home_left, Some(home)));
        }
        let mut entries: Vec<(usize, Entry)> = Vec::new();
        for (player, is_home, enemy_left, other) in sides {
            let pn = self.players[player].number;
            let possible: Vec<u32> = self.possible.get(&pn).map(|s| s.iter().copied().collect()).unwrap_or_default();
            let mut e = Entry {
                round_index: r.index,
                matchmade: r.matchmade,
                opponent: other.map(|o| self.players[o].number),
                home: is_home,
                ghost: ghost && is_home,
                result: match result.home_won {
                    None => DRAW,
                    Some(hw) if hw == is_home => WIN,
                    Some(_) => LOSS,
                },
                dealt: 0.0,
                received: 0.0,
                hits: Vec::new(),
                ghost_hits: Vec::new(),
                score,
                possible,
            };
            if e.result != WIN {
                let parts = self.parts(r, enemy_left, other.is_none());
                e.received = self.players[player].taken_damage(sum(&parts));
                e.hits = shared_out(e.received, &parts);
            }
            entries.push((player, e));
        }
        if entries.len() == 2 {
            let (h, a) = (entries[0].1.received, entries[1].1.received);
            entries[0].1.dealt = a;
            entries[1].1.dealt = h;
        } else if entries[0].1.result != LOSS {
            // the monsters' army and the ghost army take what a player's would when they did not win, a draw too; the
            // ghost has its source's augments again, so its IncomingDamage is its source's (Cursed Crown x 2)
            let parts = self.parts(r, &result.home_left, false);
            let raw = sum(&parts);
            entries[0].1.dealt = away.map_or(raw, |a| self.players[a].taken_damage(raw));
            if ghost {
                entries[0].1.ghost_hits = shared_out(entries[0].1.dealt, &parts);
            }
        }
        entries
    }

    /// A fight's result for one side: the entry into the player's rounds, then the streak. Returns (the result, the
    /// streak's type and length) as the round result's listeners are told: a draw is told with the streak before it,
    /// and in a round that is not matchmade no streak moves.
    pub fn record_side(&mut self, r: &Round, player: usize, e: Entry) -> (u8, u8, i64) {
        let p = &mut self.players[player];
        let before = streak_of(p);
        if r.matchmade {
            (p.win_streak, p.loss_streak) = match e.result {
                DRAW => (0, 0),
                WIN => (if p.win_streak > 0 { p.win_streak + 1 } else { 1 }, 0),
                _ => (0, if p.loss_streak > 0 { p.loss_streak + 1 } else { 1 }),
            };
        }
        let (kind, length) = if r.matchmade && e.result != DRAW { streak_of(p) } else { before };
        let result = e.result;
        p.entries.push(e);
        (result, kind, length)
    }

    /// The win's gold of a recorded fight: in a matchmade round, to the winner.
    pub fn win_gold(&mut self, r: &Round, fight: &Pairing) {
        if !r.matchmade {
            return;
        }
        let g = self.rules.gold_per_win;
        for p in Match::sides(fight) {
            if self.entry_of(r, p).is_some_and(|e| e.result == WIN) {
                self.players[p].shop.add_gold(g);
            }
        }
    }

    /// The damage waiting from a recorded fight, entry by entry as it is paid, after both results: the host's own, then
    /// the other side's, each the stage's base first and then the units left; the ghost army's too.
    pub fn hits(&self, r: &Round, fight: &Pairing) -> Vec<Hit> {
        let &(home, away, _, ghost) = fight;
        let none: &[Part] = &[];
        let own = Match::sides(fight).map(|p| (Some(p), if p == home { away } else { Some(home) }, self.entry_of(r, p).map_or(none, |e| &e.hits)));
        let ghosts = (None, Some(home), self.entry_of(r, home).map_or(none, |e| &e.ghost_hits));
        let mut out = Vec::new();
        for (target, source, amounts) in own.chain(Some(ghosts).filter(|_| ghost)) {
            let mut left: f64 = amounts.iter().map(|x| x.1).sum();
            for &(from, amount) in amounts {
                left -= amount;
                out.push(Hit { from, source, target, amount, left, ghost });
            }
        }
        out
    }

    /// One of them paid: the player's Health goes down by it, the ghost army's stays. What is told: none for the
    /// monsters' damage. (What a player deals to monsters is not told: both listeners, GA_Warpath_C and Lee Sin's
    /// quest, refuse it themselves.)
    pub fn take_hit(&mut self, hit: &Hit) -> Option<Paid> {
        let mut before = 0.0;
        if let Some(p) = hit.target {
            before = self.players[p].health;
            self.players[p].change_health(-hit.amount);
        }
        hit.source.map(|source| Paid { source, target: hit.target, amount: hit.amount, before, left: hit.left, ghost: hit.ghost })
    }

    /// All of them.
    pub fn pay(&mut self, r: &Round, fight: &Pairing) -> Vec<Paid> {
        self.hits(r, fight).iter().filter_map(|h| self.take_hit(h)).collect()
    }

    /// The players of a pairing whose own armies fight in it, the host first.
    fn sides(fight: &Pairing) -> impl Iterator<Item = usize> {
        [Some(fight.0), fight.1.filter(|_| !fight.3)].into_iter().flatten()
    }

    /// The player's entry of this round.
    fn entry_of(&self, r: &Round, p: usize) -> Option<&Entry> {
        self.players[p].entries.last().filter(|e| e.round_index == r.index)
    }

    fn last_win(&self, p: usize, round_index: u32) -> Option<u32> {
        for e in self.players[p].entries.iter().rev() {
            if e.round_index < round_index && e.result == WIN {
                return Some(round_index - 1 - e.round_index);
            }
        }
        None
    }

    /// A player's Health changed outside the payment of a round's damage (a script's heal or loss): the standings are
    /// sorted anew at every change, so the carousel after it releases the players in that order.
    pub fn health_changed(&mut self) {
        if let Some(i) = self.round {
            self.standings(self.rules.rounds[i].index);
        }
    }

    /// The standings: those still in before those out, then by Health, the Health at the planning's start, and the
    /// latest win.
    fn standings(&mut self, round_index: u32) {
        // the player list each time, not the last standings: players equal in everything stand in that list's order
        let mut order: Vec<usize> = (0..self.players.len()).collect();
        let cmp = |a: &usize, b: &usize| -> Ordering {
            let (pa, pb) = (&self.players[*a], &self.players[*b]);
            if pa.eliminated != pb.eliminated {
                return if pa.eliminated { Ordering::Greater } else { Ordering::Less };
            }
            if pa.eliminated {
                return pa.standing.cmp(&pb.standing);
            }
            if (pa.health - pb.health).abs() > 1e-8 {
                return if pa.health > pb.health { Ordering::Less } else { Ordering::Greater };
            }
            if pa.planning_health != pb.planning_health {
                return if pa.planning_health > pb.planning_health { Ordering::Less } else { Ordering::Greater };
            }
            let (wa, wb) = (self.last_win(*a, round_index), self.last_win(*b, round_index));
            if let (Some(wa), Some(wb)) = (wa, wb) {
                if wa != wb {
                    return if wa < wb { Ordering::Less } else { Ordering::Greater };
                }
            }
            Ordering::Equal
        };
        sort_small(&mut order, cmp);
        self.order = order;
        for (i, &p) in self.order.iter().enumerate() {
            self.players[p].standing = i as u32 + 1;
        }
    }

    /// The players whose army has fallen to 0 Health since the last time: each one's shop is emptied and shut at once,
    /// whatever becomes of him in the round's sweep.
    pub fn newly_dead(&mut self) -> Vec<usize> {
        let mut out = Vec::new();
        for p in self.alive() {
            let pl = &mut self.players[p];
            if pl.dead && !pl.death_told {
                pl.death_told = true;
                pl.shop.eliminated = true;
                self.shop_empties(p);
                out.push(p);
            }
        }
        out
    }

    /// Every living player's world hears each death, the dead one's too, before anybody is eliminated.
    fn tell_deaths(&mut self, hooks: &mut dyn MatchHooks) {
        for dead in self.newly_dead() {
            if hooks.charms_on() {
                hooks.charms_player_death(self, dead);
            }
        }
    }

    /// Is this the only death of the combat: no other living player is at 0 Health, and none would fall to it by the
    /// damage his present opponent would deal him now. `against`: the units of that opponent on the board of his fight
    /// (none: he has no fight).
    pub fn only_death(&self, r: &Round, dead: usize, against: &dyn Fn(usize) -> Option<Vec<f64>>) -> bool {
        self.alive().into_iter().filter(|&p| p != dead).all(|p| {
            let pl = &self.players[p];
            pl.health > 0.0 && against(p).is_none_or(|left| pl.health > pl.taken_damage(self.parts(r, &left, false).iter().map(|x| x.1).sum()).trunc())
        })
    }

    /// A player who has died in the combat is out now: in the place the standings give him, as they are after his
    /// Health's change. His army is only put on the list of those that leave: its units stay on their board until the
    /// combat departure (eliminate); his shop is empty at once. With one player left the match is over at once.
    pub fn put_out(&mut self, r: &Round, p: usize) {
        self.standings(r.index);
        self.take_place(r, p);
        self.shop_empties(p);
        self.going.push(p);
        if self.alive().len() <= 1 {
            self.finish();
        }
    }

    fn take_place(&mut self, r: &Round, p: usize) {
        let pl = &mut self.players[p];
        pl.eliminated = true;
        pl.place = Some(pl.standing);
        pl.out_round = Some(r.index);
        pl.shop.eliminated = true;
    }

    /// The entry work of the combat departure: every player at 0 Health is eliminated, and only then, after the round's
    /// last elimination, their armies are taken out of the match in the order they went out (the units, in the army's
    /// list order, then the army's own abilities; the army itself stays).
    fn eliminate(&mut self, hooks: &mut dyn MatchHooks, r: &Round) {
        self.tell_deaths(hooks); // (a player a script has killed since the fights)
        let charms = hooks.charms_on();
        let mut out = std::mem::take(&mut self.going);
        for &p in &self.order.clone() {
            let pl = &self.players[p];
            if !pl.eliminated && (pl.health.trunc() as i64) < 1 {
                self.take_place(r, p);
                out.push(p);
            }
        }
        for p in out {
            self.units_leave(p);
            if charms {
                // Its army's traits follow the units leaving, as they follow every change of a board: a trait with no
                // unit left is off and its abilities end. Else a dead army's trait would keep running in the match's
                // one world (Inferno's lucky shops would go on writing its shop's slot lists each round).
                hooks.charms_board_changed(self, p);
                hooks.charms_army_out(self, p);
            }
            // (the army's item bench after its units)
            let army = &mut self.players[p].shop.army;
            army.item_bench.clear();
            army.items_granted.clear();
        }
        if self.alive().len() <= 1 {
            self.finish();
        }
    }

    /// The units of a player's shop slots go; their pool copies go back.
    fn shop_empties(&mut self, p: usize) {
        let shop = &mut self.players[p].shop;
        for i in 0..shop.slots.len() {
            if let Some(a) = shop.slots[i].actor.take() {
                shop.army.units[a].set_pool_count(&mut self.pool, 0);
            }
        }
    }

    /// An eliminated player's units leave the match, after all eliminations of the round: its shop's units and every
    /// unit of its army. Their pool copies go back with them as a sold unit's do.
    pub fn units_leave(&mut self, p: usize) {
        self.shop_empties(p);
        let shop = &mut self.players[p].shop;
        let pool = &mut self.pool;
        let army = &mut shop.army;
        let mut gone = army.listed();
        gone.extend(army.leaving.iter().map(|&(_, u)| u));
        for u in gone {
            army.units[u].set_pool_count(pool, 0);
        }
        army.board.clear();
        army.bench.clear();
        army.off_grid.clear();
        army.leaving.clear();
        while !army.armory_keys.is_empty() {
            army.remove_anvil(0); // (actors of the army like the units)
        }
    }

    fn finish(&mut self) {
        for &p in &self.order {
            if self.players[p].place.is_none() {
                self.players[p].place = Some(self.players[p].standing);
            }
        }
        self.over = true;
    }
}
