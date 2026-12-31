//! A whole match on the engine with charms on, played by a simple bot: it buys charms and units, re-rolls, levels,
//! sells, lets time pass, opens its anvils and takes armory choices (charms_armory.rs), and puts units on the board.
//! The fights are the engine's, with the charms bought. With forced augments every player is given its augment (no
//! offers: MatchAugments::grant) at its first decision of the first augment round, and the fights have the augments
//! held; its sale also takes the board's first unit to the bench (so the army's events of a unit leaving the board
//! are played too).

use std::rc::Rc;
use std::sync::Arc;

use tft_match::frame::*;
use tft_match::shop::*;
use tft_rng::{PyRandom, SharedRand};

use crate::augment_offers::{augment_rounds, MatchAugments};
use crate::charms_match::{CharmShared, EngineCharms, SECONDS};
use crate::engine_match::EngineFight;
use crate::image::Image;
use crate::value::Name;

pub struct Driver {
    pub fights: EngineFight,
    pub charms: EngineCharms,
    /// forced augments (no offers): the match's augments, each player's augment and the round it is given in
    pub augments: Option<MatchAugments>,
    pub forced: Vec<Option<Name>>,
    pub force_at: u32,
}

impl MatchHooks for Driver {
    /// One pairing alone, in the match's one world (fight_round).
    fn fight(&mut self, m: &mut Match, home: usize, away: Option<usize>, r: &Round, ghost: bool) -> FightResult {
        self.fight_round(m, &[(home, away, -1.0, ghost)], r).and_then(|v| v.into_iter().next()).expect("a fight's result")
    }

    fn fight_round(&mut self, m: &mut Match, fights: &[(usize, Option<usize>, f64, bool)], r: &Round) -> Option<Vec<FightResult>> {
        let n = m.players.len();
        let charms_by_player: Vec<Vec<Name>> = (0..n).map(|p| self.charms.players[p].0.man.bought.borrow().clone()).collect();
        let augments_by_player: Vec<Vec<Name>> = match &self.augments {
            Some(aug) => (0..n).map(|p| aug.held(p)).collect(),
            None => vec![Vec::new(); n],
        };
        Some(self.fights.fight_round(m, fights, r, &charms_by_player, &augments_by_player, Some(&self.charms)))
    }

    fn decide(&mut self, m: &mut Match, p: usize) {
        if let Some(mut aug) = self.augments.take() {
            let at = m.round.map(|ri| m.rules.rounds[ri].index);
            if at == Some(self.force_at) && aug.players[p].held.is_empty() {
                let got = self.forced.get(p).copied().flatten().and_then(|nm| crate::augments::find_augment_in(&self.charms.shared.image, nm));
                if let Some(d) = got {
                    aug.grant(m, p, &d, &self.charms);
                    self.charms.wait(m, p, SECONDS);
                }
            }
            self.augments = Some(aug);
        }
        for k in 0..5 {
            let x = m.rand.rand() % 12;
            // decisions half a second apart: the phase's free roll set the re-roll cooldown's clock
            let now = m.now + 0.5 * (k + 1) as f64;
            self.charms.sync(m, p);
            if x < 3 {
                m.with_shop(self, p, |shop, env| {
                    for i in 0..shop.slots.len() {
                        if shop.slot_charm(i).is_some() && shop.buy(env, i) == BOUGHT {
                            break;
                        }
                    }
                });
            } else if x < 6 {
                m.with_shop(self, p, |shop, env| {
                    for i in 0..shop.slots.len() {
                        if shop.slot_unit(i).is_some() && shop.buy_price(env.data, i) <= shop.gold {
                            shop.buy(env, i);
                            break;
                        }
                    }
                });
            } else if x < 8 {
                m.with_shop(self, p, |shop, env| {
                    shop.try_reroll(env, now);
                });
            } else if x == 8 {
                let data = m.data.clone();
                m.players[p].shop.buy_exp(&data);
            } else if x == 9 {
                let first = m.players[p].shop.army.bench.first().copied();
                if let Some(u) = first {
                    m.with_shop(self, p, |shop, env| {
                        shop.sell(env, u);
                    });
                }
                if self.augments.is_some() {
                    // forced augments only: a unit off the board as well (the army's events: off the board, the
                    // traits; the loop below puts the bench's first back on)
                    if let Some(u) = m.players[p].shop.army.board.first().copied() {
                        if m.to_bench(p, u) {
                            self.charms.follow(m, p); // the traits follow
                        }
                    }
                }
            } else {
                self.charms.wait(m, p, 2.0);
            }
            self.charms.sync(m, p);
        }
        // an anvil held is opened or the open armory's option taken at random, at most twice a turn (a draw only
        // while one is open or held); then the engine's turn end
        for _ in 0..2 {
            let view = self.charms.armory_view(p);
            let keys = m.players[p].shop.army.armory_keys.len();
            if view.is_none() && keys == 0 {
                break;
            }
            let x = m.rand.rand() as usize;
            match view {
                Some(crate::armory::ArmoryShown { choices, .. }) => {
                    if choices.is_empty() {
                        break;
                    }
                    let c = x % choices.len();
                    if !self.charms.armory_can_pick(p, c, m.players[p].shop.gold) || !self.charms.pick_armory(m, p, c) {
                        break;
                    }
                }
                None => {
                    let Some(ri) = m.round else { break };
                    let r = m.rules.rounds[ri].clone();
                    self.charms.open_anvil(m, p, &r, x % keys);
                }
            }
        }
        self.charms.armory_turn_ended(m, p);
        loop {
            let team = m.team_size(p);
            let a = &m.players[p].shop.army;
            if a.board.len() >= team || a.bench.is_empty() {
                break;
            }
            let unit = a.bench[0];
            let taken: Vec<(i32, i32)> = a.board.iter().filter_map(|&u| a.units[u].coord).collect();
            let free = (0..4).flat_map(|r| (0..7).map(move |c| (r, c))).find(|c| !taken.contains(c));
            match free {
                Some(c) => {
                    if !m.place(p, unit, c) {
                        break;
                    }
                    self.charms.follow(m, p); // the board changed: the traits follow (EngineCharms::follow)
                }
                None => break,
            }
        }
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
        if let Some(mut aug) = self.augments.take() {
            aug.serve_grants(m, &self.charms);
            self.augments = Some(aug);
        }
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
    fn shop_hooks(&mut self, p: usize) -> Option<&mut dyn ShopHooks> {
        Some(&mut self.charms.players[p])
    }
    fn augments_round_begins(&mut self, m: &mut Match, r: &Round) {
        if let Some(mut aug) = self.augments.take() {
            aug.round_begins(m, r, &self.charms);
            self.augments = Some(aug);
        }
    }
    fn augments_planning_ended(&mut self, m: &mut Match, r: &Round) {
        if let Some(mut aug) = self.augments.take() {
            aug.planning_ended(m, r, &self.charms);
            self.augments = Some(aug);
        }
    }
}

impl Driver {
    /// Forced augments (no offers): `forced[p]` given to player p at its first decision of the first augment round.
    pub fn force_augments(&mut self, m: &mut Match, image: &Rc<Image>, forced: Vec<Option<Name>>) {
        let players = m.players.len();
        let mut aug = MatchAugments::new(image, &m.rules, &mut *m.rand, players);
        aug.offers = false;
        self.force_at = augment_rounds(&m.rules).first().copied().unwrap_or(0);
        self.augments = Some(aug);
        self.forced = forced;
    }
}

/// A match ready to play: its 1-1 (DA_Round_Encounter) draws the encounter and runs GA_InitializeRandomArmy, every
/// player's first champion (encounters.rs round_entered; Env::new does the same). Without it a Set 19 match has no
/// unit in stage 1 (no carousel there).
pub fn new_match(image: &Rc<Image>, rules: &Arc<Rules>, data: &Arc<ShopData>, seed: u64, players: usize) -> (Match, Driver, Rc<CharmShared>) {
    new_match_with(image, rules, data, seed, players, Some("draw"))
}

/// new_match with `encounter`: "draw", an encounter's name, or None (no encounter and no first champion).
pub fn new_match_with(image: &Rc<Image>, rules: &Arc<Rules>, data: &Arc<ShopData>, seed: u64, players: usize, encounter: Option<&str>) -> (Match, Driver, Rc<CharmShared>) {
    let rand = SharedRand::new(Box::new(PyRandom::new(seed as u128)));
    let mut m = Match::new(rules.clone(), data.clone(), Box::new(rand.clone()), players);
    if let Some(e) = encounter {
        m.set_encounter(tft_match::encounters::EncounterData::shared(), e);
    }
    let shared = CharmShared::new(image.clone(), rules.clone(), data.clone(), rand);
    m.variation = crate::variation::draw(&shared.world);
    m.draw_opening_encounter();
    let charms = EngineCharms::new(shared.clone(), &mut m);
    (m, Driver { fights: EngineFight::new(image.clone()), charms, augments: None, forced: Vec::new(), force_at: 0 }, shared)
}
