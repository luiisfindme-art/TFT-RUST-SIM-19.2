//! The armories in the match: the player's armory is its army world's (armory.rs ArmoryPart, put there when the army world is
//! made); the player's actions on it (open an anvil, take a choice, end the turn) go through these. A child of charms_match: it
//! uses the army's world as the charms do.

use tft_match::frame::{Match, Round};

use super::{is_loot_reward, EngineCharms, PlayerCharms, ShopCtx, GRANT_BOARD, OVERFLOW_OFF_GRID, TO_LOOT};
use crate::armory::{self as A, ArmoryShown};
use crate::n;
use crate::natives_board::BENCH;
use crate::value::*;

impl PlayerCharms {
    /// An anvil (a TFTArmoryKeyData: a TFTCharacterData) granted. The four anvil datas bar the Board
    /// (ArmyActorComponent.RestrictedArmyLocations 1), so an anvil goes to the Bench, where each holds a spot (Army::bench_room).
    /// Destination Board, or the Overflow fallback, asks for the Board and is refused: nothing granted. With the bench full: Loot
    /// packages it in the delivery's LootData orb (that must be a TFTLootData), as a loot's own anvil waits in its orb (given at
    /// the first take after the bench has room); OverflowOffGrid puts it off the grid, where it holds no bench spot; None gives
    /// nothing. Returns how many were given (a kept one counts).
    pub(crate) fn give_anvil(&self, sc: ShopCtx, d: &ObjRef, delivery: &Value) -> i64 {
        // SAFETY: see Bridge::with.
        let army = unsafe { &mut (*sc.shop).army };
        let (dest, policy) = (delivery.get(n!("Destination")).i(), delivery.get(n!("FallbackPolicy")).i());
        let barred = super::restricted_locations(d);
        let to_board = dest == GRANT_BOARD || (dest == 0 && barred & BENCH != 0);
        if to_board {
            self.shared.stat("anvils not granted: the board is barred", 1.0);
            return 0;
        }
        if army.bench.len() < army.bench_room() {
            army.add_anvil(tft_match::Name::new(d.name.as_str()), true);
            self.shared.stat("anvils granted", 1.0);
            return 1;
        }
        let mut loot = is_loot_reward(delivery);
        if policy == TO_LOOT {
            if let Some(aw) = self.aw.borrow().clone() {
                let orb = crate::tables::loaded(&aw.world, &delivery.get(n!("LootData")));
                loot = loot || orb.map_or(false, |o| self.shared.image.is_a(o.cls, n!("TFTLootData")));
            }
        }
        if loot {
            if let Some(aw) = self.aw.borrow().clone() {
                aw.loot_waiting.borrow_mut().push(d.clone());
            }
            self.shared.stat("anvils kept in their orb (no room)", 1.0);
            return 1;
        }
        if policy == OVERFLOW_OFF_GRID {
            army.add_anvil(tft_match::Name::new(d.name.as_str()), false);
            self.shared.stat("anvils granted off the grid", 1.0);
            return 1;
        }
        self.shared.stat("anvils not granted: no room", 1.0);
        0
    }
}

impl EngineCharms {
    /// The player sells its k-th anvil: its armory is granted in the player's army world (priority Default, LastChoice, not
    /// timerless), opened and drawn there when none is open; what that hands out is taken. Returns whether an armory was granted.
    pub fn open_anvil(&self, m: &mut Match, p: usize, r: &Round, k: usize) -> bool {
        if k >= m.players[p].shop.army.armory_keys.len() {
            return false;
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let pc = &self.players[p].0;
        let aw = pc.army(sc, r);
        let arm = aw.armory.clone();
        // the key taken off the bench before the armory's script runs: no reference into the shop is held across in_ctx, whose
        // script reaches the shop through the bridge
        // SAFETY: see Bridge::with; the borrow ends at the end of this statement.
        let key = {
            let army = unsafe { &mut (*sc.shop).army };
            if k >= army.armory_keys.len() {
                return false;
            }
            army.bench_left = true; // its bench place is free for a unit over the team size
            army.remove_anvil(k)
        };
        self.shared.stat(&format!("anvils opened {}", key.as_str()), 1.0);
        let got = pc.in_ctx(&aw, sc, || {
            let components = A::army_components(&aw.world, Some(&aw.army));
            let ok = arm.0.borrow_mut().open_key(&aw.world, key, components);
            if ok {
                A::schedule_timeout(&arm, &aw.world, Some(aw.army.clone()));
            }
            ok
        });
        pc.take(sc);
        self.sync(m, p);
        got
    }

    /// The player takes choice c of its open armory (TrySelectArmoryChoice); what it gives is taken.
    pub fn pick_armory(&self, m: &mut Match, p: usize, c: usize) -> bool {
        let pc = &self.players[p].0;
        let Some(aw) = pc.aw.borrow().clone() else { return false };
        let arm = aw.armory.clone();
        if arm.0.borrow().active.is_none() {
            return false;
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        pc.numbers(sc);
        let got = pc.in_ctx(&aw, sc, || {
            let got = A::select(&arm.0, &aw.world, c as i64, Some(&aw.army));
            if got.is_some() {
                self.shared.stat("armory choices taken", 1.0);
                let components = A::army_components(&aw.world, Some(&aw.army));
                arm.0.borrow_mut().update(&aw.world, components);
                A::schedule_timeout(&arm, &aw.world, Some(aw.army.clone()));
            }
            got.is_some()
        });
        pc.take(sc);
        self.sync(m, p);
        got
    }

    /// The player's turn ends: a timed armory still open gives its timeout choice now, and so does each timed one that opens
    /// after it, until none is open or a timerless one is (which stays open). The player takes no decision after its turn, so the
    /// timer each has from its own opening is not waited for.
    pub fn armory_turn_ended(&self, m: &mut Match, p: usize) {
        let pc = &self.players[p].0;
        let Some(aw) = pc.aw.borrow().clone() else { return };
        let arm = aw.armory.clone();
        if arm.0.borrow().active.as_ref().map_or(true, |a| a.timerless) {
            return;
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        pc.numbers(sc);
        let given = pc.in_ctx(&aw, sc, || {
            let mut given = Vec::new();
            // a bound on the passes: a listener of the selection may grant another armory
            for _ in 0..64 {
                let open = arm.0.borrow().active.as_ref().filter(|a| !a.timerless).map(|a| a.handle);
                let Some(h) = open else { break };
                let components = A::army_components(&aw.world, Some(&aw.army));
                given.extend(A::turn_ended(&arm.0, &aw.world, components, Some(&aw.army)));
                // a guard against an endless loop: `resolve` always closes the armory it was asked for
                if arm.0.borrow().active.as_ref().map_or(false, |a| a.handle == h) {
                    break;
                }
            }
            given
        });
        self.shared.stat("armory timeouts", 1.0);
        if !given.is_empty() {
            self.shared.stat("armory timeout choices", given.len() as f64);
        }
        pc.take(sc);
        self.sync(m, p);
    }

    /// An orb of the match's own loot (match_loot.rs: the monster rounds') drops for the player: its object in the match's
    /// world, the same from now to its end. None when the player's army has no world yet.
    pub fn orb_drops(&self, p: usize, orb: &ObjRef, riders: &[ObjRef]) -> Option<ObjRef> {
        let aw = self.players[p].0.aw.borrow().clone()?;
        let rewards = Value::new_list(riders.iter().cloned().map(Value::Obj).collect());
        Some(crate::natives_lootbox::new_loot(&aw.world, Value::Obj(aw.army.clone()), orb, rewards, Value::None, true))
    }

    /// Does a task of the player's army wait for loot?
    fn hears_loot(&self, p: usize) -> bool {
        self.players[p].0.aw.borrow().as_ref().is_some_and(|aw| crate::loot_events::heard(&aw.world, &aw.army))
    }

    /// OnPreLootCollected of an orb about to be opened (each try tells it).
    pub fn orb_tried(&self, m: &mut Match, p: usize, loot: &ObjRef) {
        if self.hears_loot(p) {
            self.in_army(m, p, |w, army| crate::loot_events::loot_collected(w, Some(army), loot, Vec::new(), true));
        }
    }

    /// A pick of the orb before it is given: what is given in its place.
    pub fn orb_reward(&self, m: &mut Match, p: usize, reward: &ObjRef) -> ObjRef {
        if !self.hears_loot(p) {
            return reward.clone();
        }
        self.in_army(m, p, |w, army| crate::loot_events::loot_granted(w, Some(army), reward)).unwrap_or_else(|| reward.clone())
    }

    /// The player's army's actors now (orb_ended).
    pub fn orb_actors(&self, p: usize) -> Vec<ObjRef> {
        self.players[p].0.aw.borrow().as_ref().map_or_else(Vec::new, |aw| crate::loot_events::actors_now(&aw.army))
    }

    /// Nothing stayed in the orb: OnLootCollected with the units it gave (those not there `before`).
    pub fn orb_ended(&self, m: &mut Match, p: usize, loot: &ObjRef, before: &[ObjRef]) {
        if !self.hears_loot(p) {
            crate::loot_events::gone(&self.shared.world, loot);
            return;
        }
        self.take_player(m, p); // the units it gave stand in the army's world
        self.in_army(m, p, |w, army| {
            let actors = crate::loot_events::new_actors(army, before);
            crate::loot_events::collected(w, Some(army), loot, actors)
        });
    }

    /// Run in the player's army's world when there is one; what the scripts handed out is taken.
    fn in_army<R>(&self, m: &mut Match, p: usize, f: impl FnOnce(&crate::world::World, &ObjRef) -> R) -> Option<R> {
        let pc = &self.players[p].0;
        let aw = pc.aw.borrow().clone()?;
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        let got = pc.in_ctx(&aw, sc, || f(&aw.world, &aw.army));
        pc.take(sc);
        self.sync(m, p);
        Some(got)
    }

    /// Has the player an armory open?
    pub fn armory_active(&self, p: usize) -> bool {
        self.players[p].0.aw.borrow().as_ref().is_some_and(|aw| aw.armory.0.borrow().active.is_some())
    }

    /// The player's augment offer waits for its open armory, or no more.
    pub fn armory_offer_waits(&self, p: usize, waits: bool) {
        if let Some(aw) = self.players[p].0.aw.borrow().as_ref() {
            aw.armory.0.borrow_mut().offer_waits = waits;
        }
    }

    /// DisableArmories (by 1) and EnableArmories (by -1: the count never below 0, then the waiting ones are looked at); by 0 only
    /// looks at them.
    pub fn armories_disable(&self, m: &mut Match, p: usize, by: i64) {
        let pc = &self.players[p].0;
        let Some(aw) = pc.aw.borrow().clone() else { return };
        let arm = aw.armory.clone();
        {
            let mut x = arm.0.borrow_mut();
            x.disabled = (x.disabled + by).max(0);
            if by > 0 || x.active.is_some() || x.pending.is_empty() {
                return;
            }
        }
        self.sync(m, p);
        let _reach = self.others_in_reach(m, p);
        let sc = EngineCharms::match_ctx(m, p);
        pc.in_ctx(&aw, sc, || {
            let components = A::army_components(&aw.world, Some(&aw.army));
            arm.0.borrow_mut().update(&aw.world, components);
            A::schedule_timeout(&arm, &aw.world, Some(aw.army.clone()));
        });
        pc.take(sc);
        self.sync(m, p);
    }

    /// What the player sees of its armories (ArmoryShown).
    pub fn armory_view(&self, p: usize) -> Option<ArmoryShown> {
        let aw = self.players.get(p)?.0.aw.borrow().clone()?;
        let x = aw.armory.0.borrow();
        let a = x.active.as_ref()?;
        Some(ArmoryShown {
            from: a.data.as_ref().map(|d| d.name).or(a.by).unwrap_or(Name::new("")),
            choices: a.choices.iter().map(|d| d.as_ref().map_or(Name::new(""), |d| d.name)).collect(),
            costs: a.costs.clone(),
            waiting: x.pending.len() as i64,
            left: x.seconds_left(aw.world.now.get()),
            takes: a.timeout_choice(),
        })
    }

    /// Would the open armory take choice c (its cost covered by the player's gold)?
    pub fn armory_can_pick(&self, p: usize, c: usize, gold: f64) -> bool {
        let Some(aw) = self.players.get(p).and_then(|x| x.0.aw.borrow().clone()) else { return false };
        let x = aw.armory.0.borrow();
        x.can_take(c, Some(gold))
    }
}
