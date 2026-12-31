//! The fights' results told to a player's army world. A child of charms_match: it uses the army's world as the charms do.

use tft_match::frame::{Entry, Match, Paid, Round};

use super::{EngineCharms, PlayerCharms, ShopCtx};
use crate::natives_results as R;

/// The ghost army the player's army fights now, on the fight's board.
fn ghost_opponent(aw: &super::ArmyWorld) -> Option<crate::value::ObjRef> {
    let on = crate::asc::actor_ext(&aw.army)?.actor()?.board()?;
    let ghost = on.ghost_team.get()?;
    let army = on.armies.borrow().get(&ghost).cloned();
    army.filter(|a| !std::rc::Rc::ptr_eq(a, &aw.army))
}

/// ClearAllAbilities: every ability of the system is taken away, in the list's order.
fn clear_all_abilities(w: &crate::world::World, s: &std::rc::Rc<crate::asc::AscN>) {
    let specs: Vec<_> = s.specs.borrow().clone();
    for spec in specs {
        s.remove_ability(w, &spec);
    }
}

impl PlayerCharms {
    /// See EngineCharms::combat_result. True when something heard it: a frame is due (the match's to run). `resolved`: the
    /// fight's end has been told already (EngineCharms::fight_resolved), the result alone is left.
    pub(crate) fn combat_result(&self, sc: ShopCtx, rnd: &Round, result: u8, streak_type: u8, streak_length: i64, resolved: bool) -> bool {
        let Some(aw) = self.aw.borrow().clone() else { return false };
        if !R::listening(&aw.world) {
            return false;
        }
        let aw = self.army(sc, rnd);
        let (ends, results) = self.in_ctx(&aw, sc, || {
            let a = if resolved { 0 } else { R::combat_resolved(&aw.world, std::slice::from_ref(&aw.army)) };
            (a, R::round_result(&aw.world, Some(&aw.army), result as i64, streak_type as i64, streak_length, R::COMBAT))
        });
        self.shared.stat("fights' ends heard", ends as f64);
        self.shared.stat("round results heard", results as f64);
        self.take(sc);
        ends + results > 0
    }

}

impl EngineCharms {
    /// A fight of the player's own army is over (frame.rs fights: after the round's entry and the streak, before the
    /// damage): the army's numbers are set to the match's, its world hears WaitForCombatResolved then
    /// WaitForRoundResult, one frame passes there and what the scripts handed out is taken. Nothing is done when nothing there
    /// waits for a fight's end. The frame is the match's (run_all): the world is one, and a frame run with this player's shop
    /// alone in reach would cut every other player's script that wakes in it off from its shop. The match's own fights are told
    /// in the frame each ends instead (engine_match.rs: fight_resolved, pending_damage, round_result, then the next frame of
    /// the round).
    pub fn combat_result(&self, m: &mut Match, p: usize, r: &Round, result: u8, streak_type: u8, streak_length: i64) {
        // the player's pending damage (gathered by PlayerDamage before the results: IsIncomingDamageLethal reads it)
        let taken = m.players[p].entries.last().filter(|e| e.round_index == r.index).map(|e| e.received);
        self.set_pending(p, taken);
        if self.result_told(m, p, r, result, streak_type, streak_length, false) {
            self.run_all(m, R::FRAME);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn result_told(&self, m: &mut Match, p: usize, r: &Round, result: u8, streak_type: u8, streak_length: i64, resolved: bool) -> bool {
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let heard = self.players[p].0.combat_result(sc, r, result, streak_type, streak_length, resolved);
        self.sync(m, p);
        heard
    }

    fn set_pending(&self, p: usize, damage: Option<f64>) {
        if let Some(a) = self.players[p].0.aw.borrow().as_ref() {
            R::set_pending(&self.shared.world, &a.army, damage.filter(|d| *d > 0.0));
        }
    }

    /// A fight of the round is over, in the frame it ended: every WaitForCombatResolved of its armies hears it, before
    /// any result is recorded (a script that asks for the last result then has the round before's).
    pub(crate) fn fight_resolved(&self, m: &mut Match, armies: &[crate::value::ObjRef]) {
        let w = self.shared.world.clone();
        let heard = self.in_all_ctx(m, || R::combat_resolved(&w, armies));
        self.shared.stat("fights' ends heard", heard as f64);
    }

    /// The damage each side of a finished fight is about to take, gathered before its results are recorded.
    pub(crate) fn pending_damage(&self, entries: &[(usize, Entry)]) {
        for (p, e) in entries {
            self.set_pending(*p, Some(e.received));
        }
    }

    /// One side's result, recorded just now (Match::record_side), told to its WaitForRoundResult tasks.
    pub(crate) fn round_result(&self, m: &mut Match, p: usize, r: &Round, (result, streak_type, streak_length): (u8, u8, i64)) {
        self.result_told(m, p, r, result, streak_type, streak_length, true);
    }

    /// One entry of the damage a side of a fight takes has been paid (Match::take_hit: both results are recorded first, then
    /// each army's entries are paid one by one, each told with the Health the one before left): OnDamageDealtToPlayer is
    /// broadcast (natives_results.rs damage_dealt), every player's shop in reach as in a frame. The source is the dealing
    /// player (the one a ghost was copied from). The ghost army is told as a target like any army: its Health stays, so the
    /// Health before is what it always is, and the whole amount is dealt. The scripts sort it out themselves: Warpath and Lee
    /// Sin's quest refuse only what a ghost DEALS (GetOpponentArmy(TargetArmy) is the ghost army), and what the player deals to
    /// the ghost counts. A fight against monsters is not told (Match::take_hit). How many bindings heard it.
    pub fn damage_paid(&self, m: &mut Match, r: &Round, paid: &Paid) -> usize {
        let w = self.shared.world.clone();
        if let Some(t) = paid.target {
            self.set_pending(t, Some(paid.left));
        }
        if !r.matchmade || !R::damage_listening(&w) {
            return 0;
        }
        // (a ghost fight outside the match's world, a restored save's: no ghost army stands here to be named)
        let ghost = crate::natives_board::ghost_army(&w);
        if paid.ghost && ghost.is_none() {
            return 0;
        }
        let (target, before) = match (paid.target, ghost) {
            (Some(t), _) => {
                let sc = EngineCharms::match_ctx(m, t);
                (self.players[t].0.army_world(sc).army.clone(), paid.before + self.players[t].0.pending_health.get())
            }
            (None, Some(g)) => {
                let health = crate::asc::asc_of(&g).map_or(0.0, |s| s.value_or(crate::n!("Health"), 0.0));
                (g, health)
            }
            (None, None) => return 0,
        };
        let sc = EngineCharms::match_ctx(m, paid.source);
        let source = self.players[paid.source].0.army_world(sc).army.clone();
        let Some(player) = crate::natives_more::player_of(&w, &source) else { return 0 };
        let heard = self.in_all_ctx(m, || R::damage_dealt(&w, &player, &target, paid.amount, before));
        self.shared.stat("damage dealt heard", heard as f64);
        self.take_player(m, paid.source);
        heard
    }

    /// For checks: the player's army world, as the match has it now, is given an augment by hand (augments.rs add_augment: its
    /// abilities start), and what its scripts hand out is taken. The pick's own path is augment_offers.rs.
    pub fn give_augment_now(&self, m: &mut Match, p: usize, name: &str) -> bool {
        let Some(ri) = m.round else { return false };
        let r = m.rules.rounds[ri].clone();
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        let aw = pc.army(sc, &r);
        let board = aw.board.borrow().clone();
        let got = match board {
            Some(b) => pc.in_ctx(&aw, sc, || {
                let w = &aw.world;
                crate::augments::add_augment(w, &b, 0, &crate::value::Value::Str(crate::value::Name::new(name))).is_some()
            }),
            None => false,
        };
        pc.take(sc);
        self.sync(m, p);
        got
    }

    /// An eliminated player's army, once its units are gone: what lies on the army's own holder goes, its item bench (an emblem
    /// left there would go on changing itself every round), then its ability system is emptied (clear_all_abilities): its
    /// quests, unlocks and every other ability of its own end, and its augments' too. The army stays in the match's list. In
    /// the round of the top-four ceremony it stands on its fight's board still: its units are ended there (at home
    /// EngineCharms::follow has done it), and the home board follows when the armies leave (EngineCharms::phase_passes).
    pub fn army_out(&self, m: &mut Match, p: usize) {
        let Some(aw) = self.players[p].0.aw.borrow().clone() else { return };
        let Some(s) = crate::asc::asc_of(&aw.army) else { return };
        let w = self.shared.world.clone();
        // (a unit a script took out and has not ended yet stands in no list of the match's any more, and its copies go back too)
        if aw.deployed() {
            for (id, _) in aw.units.borrow().iter() {
                if let Some(u) = m.players[p].shop.army.units.get_mut(*id) {
                    u.set_pool_count(&mut m.pool, 0);
                }
            }
        }
        self.in_all_ctx(m, || {
            if aw.deployed() {
                let units = std::mem::take(&mut *aw.units.borrow_mut());
                for (_, u) in units {
                    for it in crate::items::items_of(&crate::value::Value::Obj(u.clone())) {
                        super::end_actor(&w, &it);
                    }
                    u.ext_ref().unwrap().actor().unwrap().left.set(true);
                    super::end_actor(&w, &u);
                }
            }
            crate::items::holder_emptied(&w, &aw.army);
            aw.army.set(crate::n!("@bench_items"), crate::value::Value::new_list(Vec::new())); // (the copy of the match's: army_items.rs)
            clear_all_abilities(&w, &s);
            // the army is told gone: every active effect goes off each of its augments and their ability systems are emptied.
            // The actors stay: they go on blocking their trait
            for a in crate::augments::actors_of(&aw.army) {
                let Some(s) = crate::asc::asc_of(&a) else { continue };
                crate::asc::remove_matching(&w, &s, -1, &|_| true);
                clear_all_abilities(&w, &s);
            }
        });
    }

    /// The round's pairs stand from its entry to the next round's: the opponent of every paired army set as Combat (phase 9) is
    /// entered, kept through the phases 10 to 12 (Pyramid Scheme takes it a second after the fight), let go as a phase of the
    /// next round is told. (The frame draws the pairs when the fights begin, and no script asks before phase 8.) In a ghost
    /// fight it is the ghost army itself, never the player it was copied from; destroyed with the fight's boards it is none
    /// (natives_results.rs GetOpponentArmy). Ensures the opponent's TFTArmy exists in the shared world and carries its current
    /// Health.
    pub(crate) fn set_combat_enemies(&self, m: &mut Match, phase: u32) {
        if phase > 9 {
            return;
        }
        let w = self.shared.world.clone();
        for p in 0..self.players.len() {
            let Some(aw) = self.players[p].0.aw.borrow().clone() else { continue };
            if phase != 9 {
                let monsters = self.shared.monsters.borrow().iter().find(|x| x.host == p).map(|x| x.army.clone());
                R::set_enemy_for(&w, &aw.army, monsters);
                continue;
            }
            // (a real pair names both ways; a ghost fight only its own player's source)
            let opp_idx = m.players[p].fighting.and_then(|num| m.players.iter().position(|q| q.number == num)).filter(|&q| m.players[q].fighting == Some(m.players[p].number));
            if opp_idx.is_none() {
                R::set_enemy_for(&w, &aw.army, ghost_opponent(&aw));
                continue;
            }
            let opp_army = opp_idx.map(|qi| {
                let q_sc = EngineCharms::match_ctx(m, qi);
                let q_aw = self.players[qi].0.army_world(q_sc);
                let h = m.players[qi].health + self.players[qi].0.pending_health.get();
                if let Some(s) = crate::asc::asc_of(&q_aw.army) {
                    if !s.has_attr(crate::n!("Health")) {
                        s.init_attr(crate::n!("Health"), h, None);
                    } else if s.base(crate::n!("Health")) != h {
                        s.set_base(&w, crate::n!("Health"), h);
                    }
                }
                q_aw.army.clone()
            });
            R::set_enemy_for(&w, &aw.army, opp_army);
        }
    }

    /// The army of `dead` has fallen to 0 Health: every WaitForPlayerDeath of the match hears it in one walk of the list, with
    /// `dead`'s own TFTArmy and TFTPlayerState and every player's shop in reach.
    pub fn player_death(&self, m: &mut Match, dead: usize) {
        // (his shop was emptied, Match::shop_empties: its units go with it, not at the round's end)
        let sc = EngineCharms::match_ctx(m, dead);
        self.players[dead].0.shop_emptied(sc);
        let w = self.shared.world.clone();
        if !R::death_listening(&w) {
            return;
        }
        let army = {
            let sc = EngineCharms::match_ctx(m, dead);
            self.players[dead].0.army_world(sc).army.clone()
        };
        let Some(player) = crate::natives_more::player_of(&w, &army) else { return };
        for p in m.alive() {
            self.sync(m, p);
        }
        let heard = self.in_all_ctx(m, || R::player_death(&w, &player, &army));
        self.shared.stat("deaths heard", heard as f64);
        for p in m.alive() {
            self.take_player(m, p);
            self.sync(m, p);
        }
    }
}
