//! The shop's luck protection as a player can work it out from its own shops.


use crate::value::Name;

/// The shop's luck protection as the player works it out from its OWN shops. The game's rule
/// (TFTShopWeightedLuckProtection; tft-match shop.rs fill / luck_settle): when a slot of the player's shop is filled,
/// every champion that could have come there (the slot's rolled cost tier) has its chance added to a running sum and the
/// one that came loses 1.4 of its own, down to 0 at the least (LuckProtection::after_shown; at the end of the roll, slot
/// by slot); when a slot is filled and a champion of its tier has a sum above its threshold (2.0, cost 4 and 5: 1.8),
/// the one with the largest is put there (forced: such a slot adds no chances; one champion once a roll). The player
/// sees each of its shops and every board and bench, so it can run the same rule with chances from the copies it can
/// count: a champion's pool start minus every copy on a board or bench (all players), minus its own off-grid units
/// and its own merged units still leaving (MergedChampionDestroyDelaySeconds), minus its own shop's copies (as the
/// game's fill does: the slots not filled again yet, and the roll's earlier ones). A single slot filled again between
/// two whole rolls (Shop::roll_slot: a bought charm's slot, the charms cleared at a round's end) is worked in as a
/// one-slot roll.
///
/// What the player can not see: the copies in other players' shops are left out; a slot a charm took after the roll
/// filled and settled it hides its champion, so it is worked in by expectation over the slot's cost tiers; several rolls
/// between two looks are seen as one (only the last one's slots are seen); a slot a script sets without a fill looks
/// like a one-slot roll. A slot is taken as forced when the estimate names the very champion it shows. The env keeps one
/// per player and looks after every decision and when a round begins (env.rs look_at_shops).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LuckSeen {
    /// (champion, sum) in the order first met (as the game keeps them: a tie for the largest goes to the first)
    pub sums: Vec<(Name, f64)>,
    /// the shop's rolls_done at the last look, and its slots then (unit actor, champion; None: empty or a charm)
    rolls: u64,
    slots: Vec<(Option<usize>, Option<Name>)>,
    /// the player's unlocked champions at the last whole roll worked out (None: none yet)
    unlocked: Option<std::collections::BTreeSet<Name>>,
    /// whole rolls worked out; rolls not seen (more than one between two looks); slots taken as forced; slots whose
    /// champion was not the one the estimate would have forced there
    pub rolls_seen: u64,
    pub rolls_unseen: u64,
    pub forced_seen: u64,
    pub surprises: u64,
    /// single slots filled again between whole rolls (worked in as one-slot rolls); slots a charm took after a roll
    /// (worked in by expectation)
    pub singles_seen: u64,
    pub hidden_seen: u64,
}

/// The data of a shop slot's actor that a row of the shop table put there: a champion, or one of Baron Nashor's
/// instruments (a charm with a row); None for a charm that took the slot after its fill.
fn of_table(army: &tft_match::shop::Army, id: usize) -> Option<Name> {
    let u = &army.units[id];
    (!u.is_charm || army.charm_rows.contains(&u.data)).then_some(u.data)
}

impl LuckSeen {
    /// A champion's sum (0 when never met).
    pub fn sum(&self, n: Name) -> f64 {
        self.sums.iter().find(|x| x.0 == n).map_or(0.0, |x| x.1)
    }

    /// Player `p` looks at its shop: a whole roll since the last look is worked into the sums. `player_initiated`: the
    /// roll was its own paid re-roll (the pick's TFTShopContext; else the planning phase's free roll or a script's).
    pub fn look(&mut self, m: &tft_match::frame::Match, p: usize, player_initiated: bool) {
        let shops: Vec<&tft_match::shop::Shop> = m.players.iter().map(|x| &x.shop).collect();
        self.look_as(&m.data, &shops, p, player_initiated, None);
    }

    /// `look` on the players' shops as given (index = player). The rule reads the shops only: their armies (boards, benches,
    /// the player's own off-grid and leaving units, unlock state), the player's slots, level, roll count and skip counts.
    pub fn look_in(&mut self, data: &tft_match::shop::ShopData, shops: &[&tft_match::shop::Shop], p: usize, player_initiated: bool) {
        self.look_as(data, shops, p, player_initiated, None);
    }

    /// For comparison only: the same rule with the chances from the match's TRUE pool, which is hidden from the player.
    /// What `look` misses beside it is what the player cannot see.
    pub fn look_with_true_pool_for_measurement(&mut self, m: &tft_match::frame::Match, p: usize, player_initiated: bool) {
        let shops: Vec<&tft_match::shop::Shop> = m.players.iter().map(|x| &x.shop).collect();
        self.look_as(&m.data, &shops, p, player_initiated, Some(&m.pool));
    }

    fn look_as(&mut self, data: &tft_match::shop::ShopData, shops: &[&tft_match::shop::Shop], p: usize, player_initiated: bool, true_pool: Option<&tft_match::shop::Pool>) {
        let shop = shops[p];
        let on = !shop.eliminated && data.luck_on;
        if shop.rolls_done != self.rolls {
            let n = shop.rolls_done.saturating_sub(self.rolls);
            self.rolls = shop.rolls_done;
            if on {
                self.rolls_unseen += n.saturating_sub(1);
                self.rolls_seen += 1;
                self.work_out(data, shops, p, player_initiated, true_pool, None);
            }
        } else if on && self.slots.len() == shop.slots.len() {
            // a single slot filled again between two whole rolls (Shop::roll_slot: a bought charm's slot, the charms
            // cleared at a round's end, a script's): its new champion is shown, worked in as a one-slot roll
            for i in 0..shop.slots.len() {
                let now = shop.slots[i].actor;
                if now.is_some() && now != self.slots[i].0 && now.map_or(false, |id| of_table(&shop.army, id).is_some()) {
                    self.singles_seen += 1;
                    self.work_out(data, shops, p, false, true_pool, Some(i));
                    let name = now.map(|id| shop.army.units[id].data);
                    self.slots[i] = (now, name);
                }
            }
        }
        let same = self.slots.len() == shop.slots.len() && shop.slots.iter().zip(&self.slots).all(|(s, o)| s.actor == o.0);
        if !same {
            self.slots.clear();
            for s in &shop.slots {
                let name = s.actor.and_then(|id| of_table(&shop.army, id));
                self.slots.push((s.actor, name));
            }
        }
    }

    /// A whole roll of player `p`'s shop (`only` None), or one slot filled again (`only` its index), as its slots show
    /// it, worked in by the game's rule (see the type).
    fn work_out(&mut self, data: &tft_match::shop::ShopData, shops: &[&tft_match::shop::Shop], p: usize, player_initiated: bool, true_pool: Option<&tft_match::shop::Pool>, only: Option<usize>) {
        use tft_match::shop::{candidates, pick_probabilities, LuckProtection, PickContext, Pool, ShopContext, ALL, NORMAL};
        let shop = shops[p];
        let mut then: Option<tft_match::shop::Army> = None;
        if shop.army.rolled_rows != shop.army.open_rows {
            // (what this roll showed closed rows to the player that were open to it, or a sync opened some since)
            let a = then.insert(shop.army.clone());
            a.open_rows = a.rolled_rows.clone();
        }
        let army = then.as_ref().unwrap_or(&shop.army);
        let mut pool = Pool::default();
        if let Some(true_pool) = true_pool {
            // the true pool as the roll began: the roll's new slots back, its old ones out (below)
            pool.delta = true_pool.delta.clone();
            for (i, s) in shop.slots.iter().enumerate() {
                if only.map_or(true, |k| k == i) {
                    if let Some(d) = s.actor.and_then(|id| of_table(army, id)) {
                        pool.add_delta(d, 1);
                    }
                }
            }
            // a single fill: the other slots still hold what the old list says (out of the true pool already, and
            // taken out again below)
            if let Some(k) = only {
                for (i, (_, name)) in self.slots.iter().enumerate() {
                    if i != k {
                        if let Some(n) = name {
                            pool.add_delta(*n, 1);
                        }
                    }
                }
            }
        } else {
            // the copies out of the pool that the player can count (pool copies: 3 to the power star - 1)
            let copies = |level: u32| 3i64.pow(level.max(1) - 1);
            for (q, pl) in shops.iter().enumerate() {
                let a = &pl.army;
                let own: &[usize] = if q == p { &a.off_grid } else { &[] };
                for &u in a.board.iter().chain(a.bench.iter()).chain(own.iter()) {
                    let x = &a.units[u];
                    if !x.is_charm && !x.clone && !x.no_pool {
                        pool.add_delta(x.data, -copies(x.level));
                    }
                }
            }
            for &(_, u) in &army.leaving {
                pool.add_delta(army.units[u].data, -copies(army.units[u].level));
            }
        }
        // the shop's old slots stay out until each is filled again (the old actor is handed back after the pick)
        for (_, name) in &self.slots {
            if let Some(n) = name {
                pool.add_delta(*n, -1);
            }
        }
        let mut forced_this_roll: Vec<Name> = Vec::new();
        // per slot as it settles: the champion shown with its chances (None: taken as forced), or, for a slot a charm
        // took after the fill, per cost tier its odds and the champion due there (forced) or the tier's chances
        enum Fill {
            Shown(Name, Option<Vec<(Name, f64)>>),
            Hidden(Vec<(f64, Option<Name>, Vec<(Name, f64)>)>),
        }
        let mut pending: Vec<Fill> = Vec::with_capacity(shop.slots.len());
        // a champion the player unlocked since its last roll is put over the last slots' picks at the roll's notice
        // (GA_19_UnlockManager_C), before the luck sums are told the slots: its sum is cut, no chances are added for that
        // slot, as for a forced one
        let mut put: Vec<usize> = Vec::new();
        if only.is_none() {
            if let Some(before) = &self.unlocked {
                for (i, slot) in shop.slots.iter().enumerate().rev() {
                    let u = slot.actor.map(|id| army.units[id].data);
                    if !u.map_or(false, |u| army.unlocked.contains(&u) && !before.contains(&u)) {
                        break;
                    }
                    put.push(i);
                }
            }
            self.unlocked = Some(army.unlocked.clone());
        }
        for (i, slot) in shop.slots.iter().enumerate() {
            if only.map_or(false, |k| k != i) {
                continue;
            }
            let shown = slot.actor.and_then(|id| of_table(army, id));
            let charm = slot.actor.is_some() && shown.is_none();
            // what stood in the shop as this slot was filled: the slots filled before it, the old ones of the rest
            let in_shop: Vec<Name> = (0..shop.slots.len())
                .filter_map(|k| if k < i || only.is_some() && k != i { shop.slots[k].actor.map(|id| army.units[id].data) } else { self.slots.get(k).and_then(|x| x.1) })
                .collect();
            let mut filters = slot.filters.clone();
            filters.push(tft_match::shop::Filter::Tier { restrict: Vec::new() });
            let ctx = |tier: u32, strategy: u8, exclude: Vec<Name>| PickContext {
                rows: &data.rows,
                filters: &filters,
                pool: Some(&pool),
                army: Some(army),
                shop_context: Some(ShopContext { tier, player_initiated }),
                strategy,
                count: 1,
                exclude,
                picked: Vec::new(),
                skipped: Some(&shop.skipped),
                unlock_weights: data.unlock_weights.as_ref(),
                in_shop: in_shop.clone(),
            };
            // the champion the rule would force into a slot of this tier (the largest sum above its threshold, the
            // first of a tie)
            let due_of = |tier: u32, forced: &Vec<Name>, sums: &Vec<(Name, f64)>| -> Option<Name> {
                let could: Vec<Name> = candidates(&ctx(tier, ALL, forced.clone())).into_iter().filter_map(|k| data.rows[k].data).collect();
                let mut best = 0.0;
                let mut due: Option<Name> = None;
                for &(n, s) in sums {
                    if could.contains(&n) && LuckProtection::threshold(data, n) < s && s > best {
                        best = s;
                        due = Some(n);
                    }
                }
                due
            };
            if let (Some(u), true) = (shown, put.contains(&i)) {
                pending.push(Fill::Shown(u, None));
            } else if let Some(u) = shown {
                if let Some(tier) = data.row_of(u).and_then(|r| r.tier) {
                    let due = due_of(tier as u32, &forced_this_roll, &self.sums);
                    if due == Some(u) {
                        forced_this_roll.push(u);
                        self.forced_seen += 1;
                        pending.push(Fill::Shown(u, None));
                    } else {
                        if due.is_some() {
                            self.surprises += 1;
                        }
                        pending.push(Fill::Shown(u, Some(pick_probabilities(&ctx(tier as u32, NORMAL, Vec::new())))));
                    }
                }
            } else if charm && only.is_none() {
                // the champion is hidden from the player: a charm took the slot after the roll filled and settled it, so the
                // shop worked a champion in here; worked in by expectation over the slot's cost tiers (the shop's odds at its
                // level, which the player knows)
                self.hidden_seen += 1;
                let off = slot.level_offset();
                let w: Vec<f64> = (1..=5u32).map(|t| (shop.tier_odds(data, t, off) as f64).max(0.0)).collect();
                let total: f64 = w.iter().sum();
                if total > 0.0 {
                    let mut parts = Vec::new();
                    for t in 1..=5u32 {
                        let wt = w[(t - 1) as usize] / total;
                        if wt <= 0.0 {
                            continue;
                        }
                        match due_of(t, &forced_this_roll, &self.sums) {
                            Some(d) => parts.push((wt, Some(d), Vec::new())),
                            None => parts.push((wt, None, pick_probabilities(&ctx(t, NORMAL, Vec::new())))),
                        }
                    }
                    pending.push(Fill::Hidden(parts));
                }
            }
            // the slot's old champion goes back, the new one is out
            if let Some(Some(old)) = self.slots.get(i).map(|x| x.1) {
                pool.add_delta(old, 1);
            }
            if let Some(n) = shown {
                pool.add_delta(n, -1);
            }
        }
        // settled slot by slot: the shown champion's sum is cut, then a slot that was not forced adds every other
        // champion's chance (as a 32-bit float, to a double sum)
        let after = |n: Name, sum: f64| LuckProtection::after_shown(data, n, sum);
        for fill in pending {
            match fill {
                Fill::Shown(u, chances) => {
                    if let Some(rec) = self.sums.iter_mut().find(|r| r.0 == u) {
                        rec.1 = after(u, rec.1);
                    }
                    for (n, c) in chances.unwrap_or_default() {
                        if n != u && c > 0.0 {
                            let add = c as f32 as f64;
                            match self.sums.iter_mut().find(|r| r.0 == n) {
                                Some(rec) => rec.1 += add,
                                None => self.sums.push((n, add)),
                            }
                        }
                    }
                }
                Fill::Hidden(parts) => {
                    // the expected sum: tier t (odds w) forces its due champion (its sum cut), or shows champion n
                    // with chance c (its sum cut) or another one (n's chance added)
                    for (w, due, chances) in parts {
                        if let Some(d) = due {
                            if let Some(rec) = self.sums.iter_mut().find(|r| r.0 == d) {
                                rec.1 = (1.0 - w) * rec.1 + w * after(d, rec.1);
                            }
                            continue;
                        }
                        for (n, c) in chances {
                            if c > 0.0 {
                                let add = c as f32 as f64;
                                match self.sums.iter_mut().find(|r| r.0 == n) {
                                    Some(rec) => rec.1 = (1.0 - w) * rec.1 + w * c * after(n, rec.1) + w * (1.0 - c) * (rec.1 + add),
                                    None => self.sums.push((n, w * (1.0 - c) * add)),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
