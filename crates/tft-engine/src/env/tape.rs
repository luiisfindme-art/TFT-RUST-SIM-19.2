//! A match told as it is played: every action with its phase and time and the thing it touches named by its place,
//! every random draw (tft_rng::tape), every planning's state as the player sees it, and every fight frame by frame.
//! The lines are JSON objects, in their order:
//!   {"k":"round","round":"2-1","t"}                       a planning (or a carousel) begins, after its income and free roll
//!   {"k":"state","round","p":1..8, gold, exp, level, health, shop, bench, board, items, augments, traits}
//!   {"k":"act","round","phase","t":seconds since the planning began,"f":the world's frames since then as it is done,"p","a":the action,...}
//!   {"k":"draw","site","p","who","v":rand()'s 31 bits}
//!   {"k":"fight","round","home","away","ghost","units":[[name, side, data, star, row, column, items]...]}
//!   {"k":"frame","home","f":frame of the fight,"u":[[name, health, shield, mana, x, y, target]...]}  (what changed)
//!   {"k":"end","home","f","winner","left"}

use super::*;
use crate::asc::{actor_ext, asc_of};

/// What Env keeps for a tape between two looks of its writer.
#[derive(Default)]
pub struct Told {
    pub lines: Vec<J>,
    /// by the fight's host: frames so far, each unit's last row
    fights: std::collections::HashMap<usize, (i64, std::collections::HashMap<Name, J>, bool)>,
}

fn unit_told(u: &Unit) -> J {
    json!([u.data.as_str(), u.level, u.items.iter().map(|x| x.as_str()).collect::<Vec<_>>()])
}

impl Env {
    /// From here on the match is told (tape_lines); its draws run on this thread's tape.
    pub fn tell_a_tape(&mut self) {
        self.told = Some(Told::default());
        tft_rng::tape::begin();
    }

    fn draws_told(&mut self) {
        let Some(t) = self.told.as_mut() else { return };
        t.lines.extend(tft_rng::tape::take().into_iter().map(|d| json!({"k": "draw", "site": d.site, "p": d.player, "who": d.who, "v": d.value})));
    }

    /// What was told since the last call, the draws where they were made.
    pub fn tape_lines(&mut self) -> Vec<J> {
        self.draws_told();
        self.told.as_mut().map(|t| std::mem::take(&mut t.lines)).unwrap_or_default()
    }

    /// The round under way by its number ("2-1"), and its phase.
    pub fn round_told(&self) -> (String, u32) {
        (self.round.as_ref().map_or(String::new(), |(_, r)| format!("{}-{}", r.stage, r.number)), self.phase)
    }

    /// When the acting player's action happens: seconds since the planning (or the carousel) began. A re-roll waits
    /// for the shop's cooldown (Env::clock).
    pub fn time_told(&self, a: Action) -> f64 {
        match a {
            Action::Roll => self.clock() - self.m.now,
            Action::Carousel(_) => self.seats.get(self.at).map_or(0.0, |s| (s.clock - self.carousel_zero).max(0.0)),
            _ => self.seats.get(self.at).map_or(0.0, |s| s.clock - self.zero),
        }
    }

    /// How many frames of the world lie between the planning's (or the carousel's) begin and the acting player's action: what it makes counts
    /// its time from there, a unit's mana regeneration to the frame.
    fn frame_of(&self, a: Action) -> i64 {
        let stands = ((self.world_clock() - self.zero) * 30.0).round();
        if a == Action::Roll && self.phase == PLANNING { stands.max((self.time_told(a) * 30.0 + 1e-3).floor()) as i64 } else { stands as i64 }
    }

    /// A player's state as that player sees it.
    pub fn state_told(&self, p: usize) -> J {
        let (pl, a) = (&self.m.players[p], &self.m.players[p].shop.army);
        let bench: Vec<J> = a.bench.iter().map(|&u| json!([a.units[u].bench_slot, unit_told(&a.units[u])])).collect();
        let board: Vec<J> = a.board_listed().into_iter().map(|u| json!([a.units[u].coord, unit_told(&a.units[u])])).collect();
        let anvils: Vec<J> = a.anvils().into_iter().map(|(k, slot, _)| json!([slot, k.as_str()])).collect();
        let mut traits = self.trait_counts(p);
        traits.retain(|x| x.1 > 0);
        traits.sort();
        json!({"k": "state", "round": self.round_told().0, "p": p + 1, "out": pl.eliminated, "gold": pl.shop.gold, "exp": pl.shop.exp, "level": pl.shop.level, "health": pl.health, "win": pl.win_streak, "loss": pl.loss_streak,
            "shop": (0..pl.shop.slots.len()).map(|i| pl.shop.slot_unit(i).map(|n| n.as_str())).collect::<Vec<_>>(), "locked": pl.shop.locked,
            "bench": bench, "board": board, "anvils": anvils, "items": a.item_bench.iter().map(|x| x.as_str()).collect::<Vec<_>>(),
            "offered": self.augment_slots(p).iter().map(|x| x.0.as_ref().map(|d| d.name.as_str())).collect::<Vec<_>>(),
            "augments": self.augments_held(p).iter().map(|x| x.as_str()).collect::<Vec<_>>(), "traits": traits})
    }

    /// The acting player's action in the game's terms: what it touches by its place, as it stands before the action.
    pub fn action_told(&self, a: Action) -> J {
        let Some(p) = self.acting() else { return J::Null };
        let army = &self.m.players[p].shop.army;
        let unit = |spot: usize| {
            self.unit_at(p, spot).map_or(J::Null, |u| {
                let x = &army.units[u];
                json!({"bench": x.bench_slot.filter(|_| spot < BENCH_SPOTS), "hex": x.coord.filter(|_| spot >= BENCH_SPOTS), "is": unit_told(x)})
            })
        };
        // (the action names a place of the item bench; the bench's list is told by the number of the entry that lies
        // first in it)
        let places = self.item_places(p);
        let item = |i: usize| json!([places.get(i), places.get(i).map(|&k| army.item_bench[k].as_str())]);
        let hex = |h: usize| {
            let c = hex_coord(h);
            json!([c.0, c.1])
        };
        let more = match a {
            Action::Buy(i) => json!({"slot": i, "unit": self.m.players[p].shop.slot_unit(i).map(|n| n.as_str())}),
            Action::Sell(s) => json!({"unit": unit(s)}),
            Action::Place(s, h) => json!({"unit": unit(s), "to": hex(h)}),
            Action::Bench(h) => json!({"unit": unit(BENCH_SPOTS + h)}),
            Action::Equip(i, s) => json!({"item": item(i), "unit": unit(s)}),
            Action::CombineItems(i, j) | Action::SwapItems(i, j) => json!({"item": item(i), "with": item(j)}),
            Action::MoveBench(k, s) => json!({"unit": unit(k), "to_bench": s}),
            Action::OpenAnvil(k) => json!({"anvil": army.anvils().get(k).map(|x| json!([x.1, x.0.as_str()]))}),
            Action::PickArmory(c) => json!({"index": c, "handle": self.hooks.charms.open_armory(p), "choice": self.armory_choices(p).get(c).map(|x| x.as_str())}),
            Action::PickAugment(i) | Action::RerollAugment(i) => json!({"index": i, "augment": self.augment_slots(p).get(i).and_then(|x| x.0.as_ref().map(|d| d.name.as_str()))}),
            Action::Carousel(i) => {
                let u = self.on_carousel.as_ref().and_then(|c| c.observe()["units"].get(i).cloned()).unwrap_or_default();
                json!({"index": i, "unit": u["data"], "item": u["item"]})
            }
            Action::MixIn(c) | Action::MixOut(c) => json!({"channel": c}),
            _ => json!({}),
        };
        let name = format!("{a:?}");
        let (round, phase) = self.round_told();
        let mut out = json!({"k": "act", "round": round, "phase": phase, "t": self.time_told(a), "f": self.frame_of(a), "p": p + 1, "a": name.split('(').next().unwrap_or("")});
        for (k, v) in more.as_object().into_iter().flatten() {
            out[k] = v.clone();
        }
        out
    }

    /// A frame of the fights has run (Env::run_to): what changed on each board.
    pub(super) fn frame_told(&mut self) {
        if self.told.is_none() {
            return;
        }
        self.draws_told();
        let round = self.round_told().0;
        let pairs = self.pairs.clone();
        let Some(f) = self.under.as_ref() else { return };
        let t = self.told.as_mut().expect("asked above");
        for (home, away, _, ghost) in pairs {
            let Some(b) = f.board_of(home) else { continue };
            let fresh = !t.fights.contains_key(&home);
            let row = t.fights.entry(home).or_default();
            if row.2 {
                continue;
            }
            let mut changed = Vec::new();
            let mut units = Vec::new();
            for u in b.all_units() {
                let (Some(e), Some(s)) = (actor_ext(&u), asc_of(&u)) else { continue };
                let a = e.actor().unwrap();
                let v = |k: &str| (s.value(Name::new(k)) * 100.0).round() / 100.0;
                let at = a.pos.get();
                if fresh {
                    let items: Vec<&str> = crate::items::items_of(&crate::value::Value::Obj(u.clone())).iter().filter_map(|i| actor_ext(i).and_then(|e| e.actor().and_then(|a| a.data.borrow().as_ref().map(|d| d.name.as_str())))).collect();
                    units.push(json!([a.key.as_str(), a.team.get(), a.data.borrow().as_ref().map(|d| d.name.as_str()), a.star.get(), a.coord.get(), items]));
                }
                let r = json!([a.key.as_str(), v("Health"), v("Shield"), v("Mana"), (at.0 * 10.0).round() / 10.0, (at.1 * 10.0).round() / 10.0, a.target().and_then(|t| actor_ext(&t).map(|x| x.actor().unwrap().key.as_str()))]);
                if row.1.get(&a.key) != Some(&r) {
                    row.1.insert(a.key, r.clone());
                    changed.push(r);
                }
            }
            if fresh {
                t.lines.push(json!({"k": "fight", "round": round, "home": home + 1, "away": away.map(|a| a + 1), "ghost": ghost, "units": units}));
            }
            row.0 += 1;
            if !changed.is_empty() {
                t.lines.push(json!({"k": "frame", "home": home + 1, "f": row.0, "u": changed}));
            }
            if b.state.get() == 2 {
                row.2 = true;
                let left = b.alive().iter().filter_map(|u| actor_ext(u).map(|e| e.actor().unwrap().key.as_str())).collect::<Vec<_>>();
                t.lines.push(json!({"k": "end", "home": home + 1, "f": row.0, "winner": b.winner.get(), "left": left}));
            }
        }
    }

    /// The round's fights are over.
    pub(super) fn fights_told(&mut self) {
        if let Some(t) = self.told.as_mut() {
            t.fights.clear();
        }
    }
}
