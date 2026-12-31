//! What a fight outside the match needs of a side's PLAYER, not of his army: his shop. Twisted Fate's passive keeps the
//! costs of the shop as last rolled (GA_TwistedFate19_Passive_C StoreShop: CurrentShopActors, CurrentShopSlotCosts) and
//! his spell throws a card for each; in a world without a shop he has none and throws nothing. And staging: a player's
//! army taken away and another one put in its place, by the ways the match itself has (field), so that its scripts make
//! of it what they make of any army: instruments, the idol, forms, panels.

use std::rc::Rc;

use tft_match::frame::{Match, Round};
use tft_match::shop::Unit;

use crate::asc::asc_of;
use crate::charms_match::EngineCharms;
use crate::env::Env;
use crate::n;
use crate::natives_shop::{FixedShop, ShopBridge, ShopPart};
use crate::value::*;
use crate::world::World;

const CARDS: &str = "GA_TwistedFate19_Passive_C";

/// The running passive of the first Twisted Fate among these units.
fn cards_of<'a>(units: impl Iterator<Item = &'a ObjRef>) -> Option<ObjRef> {
    let cls = Name::new(CARDS);
    units.filter_map(asc_of).find_map(|s| {
        let spec = s.specs.borrow().iter().find(|x| x.cls == cls).cloned()?;
        let inst = spec.instances.borrow().first().cloned();
        inst
    })
}

/// The costs of the shop as the first Twisted Fate among these units holds it (0: an empty slot). None: no Twisted Fate.
pub fn cards_told<'a>(units: impl Iterator<Item = &'a ObjRef>) -> Option<Vec<i64>> {
    let costs = cards_of(units)?.get_n(n!("CurrentShopSlotCosts")).items();
    Some(costs.iter().map(|v| v.i()).collect())
}

/// The units of player p that stand on his board in the match's world.
fn fielded(m: &Match, ch: &EngineCharms, p: usize) -> Vec<ObjRef> {
    let Some(aw) = ch.players.get(p).and_then(|h| h.0.aw.borrow().clone()) else { return Vec::new() };
    let a = &m.players[p].shop.army;
    let held = aw.units.borrow();
    a.board_listed().iter().filter(|&&u| a.units[u].coord.is_some()).filter_map(|&u| held.iter().find(|x| x.0 == u).map(|x| x.1.clone())).collect()
}

/// cards_told of player p's board at home.
pub fn cards_at_home(m: &Match, ch: &EngineCharms, p: usize) -> Option<Vec<i64>> {
    cards_told(fielded(m, ch, p).iter())
}

/// Each side's shop stands in the fight's world, before its units are made (their abilities read it as they are given): as his
/// Twisted Fate holds it where he has one on the board, else as it stands now.
pub fn seat_shops(w: &World, m: &Match, ch: Option<&EngineCharms>, sides: [Option<usize>; 2]) {
    for (team, p) in sides.into_iter().enumerate() {
        let Some(p) = p else { continue };
        let held = ch.and_then(|ch| cards_of(fielded(m, ch, p).iter())).map(|c| c.get_n(n!("CurrentShopActors")).items()).unwrap_or_default();
        let names: Vec<Option<Name>> = if held.is_empty() {
            let shop = &m.players[p].shop;
            shop.slots.iter().map(|s| s.actor.map(|u| shop.army.units[u].data)).collect()
        } else {
            held.iter().map(|d| d.as_obj().map(|d| crate::data_modifiers::asset(d).name)).collect()
        };
        let datas = names.into_iter().map(|n| n.and_then(|n| crate::units::find_data(w, n.as_str()))).collect();
        let shop: Rc<dyn ShopBridge> = Rc::new(FixedShop { datas });
        w.part::<ShopPart>("shop").by_team.borrow_mut().insert(team as i64, shop);
    }
}

/// A unit of a staged board: its data, star, hex (row 3 the front) and items (the emblems among them).
#[derive(Clone, Debug, PartialEq)]
pub struct Put {
    pub data: Name,
    pub star: u32,
    pub hex: (i32, i32),
    pub items: Vec<Name>,
}

/// The free hex nearest to this one, in its row first.
fn free_hex(m: &Match, p: usize, hex: (i32, i32)) -> Option<(i32, i32)> {
    let a = &m.players[p].shop.army;
    let taken = |h: (i32, i32)| a.board.iter().any(|&u| a.units[u].coord == Some(h));
    (0..4).flat_map(|r| (0..7).map(move |c| (r, c))).filter(|&h| !taken(h)).min_by_key(|h| ((h.0 - hex.0).abs() * 4 + (h.1 - hex.1).abs(), h.0, h.1))
}

impl Env {
    /// Player p's army goes, and these units stand in its place, each put on the board and handed its items as the match does it, at
    /// this level. What does not fit (the team size, an item that may not go there) is told: the units and items left out.
    pub fn field(&mut self, p: usize, level: u32, board: &[Put]) -> Vec<String> {
        self.field_over(p, level, board, &[])
    }

    /// field, the units made one after the other over so many frames (`births`: each one's frame, in the board's order, none before the one
    /// before it; empty: all in one instant). An effect that ticks all the while (GE_ManaPerSecond_C, every 0.25 s) keeps the beat of the moment
    /// its unit was made, in every fight after it (carry.rs take_period): made in one instant, a whole army ticks in the same frames.
    pub fn field_over(&mut self, p: usize, level: u32, board: &[Put], births: &[u32]) -> Vec<String> {
        let mut out = Vec::new();
        let mut at = 0;
        let (m, ch, recipes) = self.parts();
        let all = m.players[p].shop.army.listed();
        for u in all {
            m.players[p].shop.army.remove(u, &mut m.pool);
        }
        m.players[p].shop.army.item_bench.clear();
        m.players[p].shop.level = level;
        ch.follow(m, p);
        for (k, b) in board.iter().enumerate() {
            if let Some(&f) = births.get(k).filter(|&&f| f > at) {
                ch.wait_all(m, (f - at) as f64 / 30.0, None);
                at = f;
            }
            let mut u = Unit::new(b.data);
            u.level = b.star;
            let copies = m.players[p].shop.army.copies_needed(b.data).pow(b.star - 1);
            u.set_pool_count(&mut m.pool, copies);
            let army = &mut m.players[p].shop.army;
            let id = army.spawn(u);
            army.put_in(id);
            ch.follow(m, p);
            for it in &b.items {
                let army = &mut m.players[p].shop.army;
                army.item_bench.push(*it);
                let at = army.item_bench.len() - 1;
                if !army.equip(recipes, id, at) {
                    army.item_bench.truncate(at);
                    out.push(format!("{it} on {}", b.data));
                }
            }
            ch.follow(m, p);
            let hex = free_hex(m, p, b.hex);
            if !hex.is_some_and(|h| m.place(p, id, h)) {
                out.push(format!("{} (level {level}, team {}, {} there)", b.data, m.team_size(p), m.board_count(p)));
                m.players[p].shop.army.remove(id, &mut m.pool);
            }
            ch.follow(m, p);
        }
        out
    }

    /// These units of player p's board hold these items from now on, nothing else changes (the same items moved: their actors go with
    /// them). The caller asks the items' own rules (Recipes::may_hold).
    pub fn regive(&mut self, p: usize, held: &[(usize, Vec<Name>)]) {
        let (m, ch, _) = self.parts();
        for (u, items) in held {
            m.players[p].shop.army.units[*u].items = items.clone();
        }
        ch.follow(m, p);
    }

    /// A unit of player p's board stars up as the match does it: the copies it lacks join the army and are merged into it, so that it
    /// keeps what it has gathered (a level set by hand makes its actor anew). False: it did not.
    pub fn stage_star_up(&mut self, p: usize, unit: usize) -> bool {
        let (m, ch, _) = self.parts();
        let (data, star) = (m.players[p].shop.army.units[unit].data, m.players[p].shop.army.units[unit].level);
        for _ in 1..m.players[p].shop.army.copies_needed(data) {
            let mut u = Unit::new(data);
            u.level = star;
            let id = m.players[p].shop.army.spawn(u);
            m.players[p].shop.army.put_in(id);
        }
        ch.follow(m, p);
        ch.settle_star_ups(m, p);
        ch.follow(m, p);
        let a = &m.players[p].shop.army;
        a.board.contains(&unit) && a.units[unit].level == star + 1
    }

    /// A form's data on top of a unit's of player p's board (Seraphine's later forms), as her script pushes it. False: no such data.
    pub fn stage_form(&mut self, p: usize, round: &Round, unit: usize, form: &str) -> bool {
        let Some(u) = self.unit_actor(p, unit) else { return false };
        let (m, ch, _) = self.parts();
        let ok = ch.with_army(m, p, round, |w, _| crate::units::find_data(w, form).map(|d| crate::units::push_data(w, &u, &d, &[n!("Level")], false)).is_some());
        ch.follow(m, p);
        ok
    }

    /// Player p chooses this feature for his Sona (KDA, Pentakill, TrueDamage, IonicSpark, Heartsteel): the payload her armory gives.
    pub fn stage_sona(&mut self, p: usize, feature: &str) -> bool {
        let path = format!("/Set_19/Champions/Sona/Trait/{feature}Feature/DA_Sona19_{feature}FeaturePayloadAbility.DA_Sona19_{feature}FeaturePayloadAbility");
        let Some(d) = self.image().object(Name::new(&path)) else { return false };
        let (m, ch, _) = self.parts();
        let ok = ch.give_payload(m, p, &d);
        ch.follow(m, p);
        ok
    }

    /// Another champion takes a unit's place on player p's board: its stars, hex and items. None: he may not hold them, or the board
    /// does not take him; the old one is gone either way.
    pub fn stage_instead(&mut self, p: usize, unit: usize, data: Name) -> bool {
        let (m, ch, _) = self.parts();
        let old = &m.players[p].shop.army.units[unit];
        let (star, hex, items) = (old.level, old.coord, old.items.clone());
        m.players[p].shop.army.units[unit].items.clear();
        m.players[p].shop.army.remove(unit, &mut m.pool);
        ch.follow(m, p);
        let mut u = Unit::new(data);
        (u.level, u.items) = (star, items);
        let army = &mut m.players[p].shop.army;
        let id = army.spawn(u);
        army.put_in(id);
        ch.follow(m, p);
        let ok = hex.is_some_and(|h| m.place(p, id, h));
        ch.follow(m, p);
        ok
    }

    pub fn recipes(&self) -> &tft_match::shop::Recipes {
        self.parts_seen()
    }

    /// Player p's open augment offer shows one of these in its first slot, the first of them that is of the offer's
    /// tier (or `any`) and that he does not hold. The slot, to be picked as any other. None: no offer, or none fits.
    pub fn offer_instead(&mut self, p: usize, names: &[Name], any: bool) -> Option<usize> {
        let held = self.augments_held(p);
        let tier = |d: &ObjRef| crate::tags::name_of(&d.get_n(n!("Tier")));
        let image = self.image().clone();
        let offer = self.offer_of(p);
        let shown = offer.first()?.0.as_ref().map(tier)?;
        let there: Vec<Name> = offer.iter().filter_map(|x| x.0.as_ref().map(|d| d.name)).collect();
        for x in names.iter().filter(|x| !held.contains(x)) {
            if let Some(i) = there.iter().position(|y| y == x) {
                return Some(i);
            }
            if let Some(d) = crate::augments::find_augment_in(&image, *x).filter(|d| any || tier(d) == shown) {
                offer[0].0 = Some(d);
                return Some(0);
            }
        }
        None
    }

    /// Time passes for every player (what the staged armies' scripts still wait for: an instrument's spawn).
    pub fn staged_wait(&mut self, seconds: f64) {
        let (m, ch, _) = self.parts();
        ch.wait_all(m, seconds, None);
    }

    /// Player p's prismatic quest of a trait begins, and is done when `done` (traits.rs prismatic_stage). False: no such trait.
    pub fn stage_quest(&mut self, p: usize, round: &Round, t: Name, done: bool) -> bool {
        let (m, ch, _) = self.parts();
        let Some(data) = trait_actor(ch, p, t).and_then(|a| a.ext_ref().and_then(|e| e.actor().and_then(|x| x.data.borrow().clone()))) else { return false };
        ch.with_army(m, p, round, |w, army| {
            crate::traits::prismatic_stage(w, army, &data, done);
            crate::traits::force_unlock_update(w, army, &data);
        });
        ch.sync(m, p);
        true
    }

    /// Is player p's prismatic quest of this trait done? It stays so for the match, whatever board stands there next.
    pub fn quest_done(&self, p: usize, t: Name) -> bool {
        self.army_world(p).is_some_and(|aw| crate::traits::prismatic_state(&aw.army, t) == Some(true))
    }

    /// A number player p's trait gathered (Stack ..), written as its scripts write it: those that wait for it hear it.
    pub fn stage_number(&mut self, p: usize, round: &Round, t: Name, number: Name, value: f64) {
        let (m, ch, _) = self.parts();
        let Some(a) = trait_actor(ch, p, t) else { return };
        ch.with_army(m, p, round, |w, _| {
            if let Some(s) = asc_of(&a) {
                s.set_base(w, number, value);
            }
        });
        ch.sync(m, p);
    }

    /// A number a unit of player p's board gathered itself (its Stack: Viego's takedowns, Illaoi's bling, Neeko's
    /// ability power), written as its scripts leave it. Their abilities start with a champion's first fight, so what
    /// they make of the number is made here as they do it: Viego's swords (GA_Viego19_SwordStacking_C: a sword for
    /// every KillsToGainSword takedowns, put into GenericCalc2 by GE_Viego19_SwordStacks); Illaoi, once she has
    /// BlingRequired, wears GE_Illaoi19_BlingedOut for good (GA_Illaoi19_Passive_C).
    pub fn stage_unit_number(&mut self, p: usize, round: &Round, unit: usize, number: Name, value: f64) {
        let Some(u) = self.unit_actor(p, unit) else { return };
        let (m, ch, _) = self.parts();
        ch.with_army(m, p, round, |w, _| {
            let Some(s) = asc_of(&u) else { return };
            s.set_base(w, number, value);
            if number != n!("Stack") {
                return;
            }
            let runs = |c: Name| s.specs.borrow().iter().any(|x| x.cls == c);
            // (the rows as the scripts read them, by the ability's level: her star)
            let row = |who: &str, row: &str| w.image.curve(Name::new(&format!("/Set_19/Champions/{who}/CT_{who}19.CT_{who}19")), row, s.value(n!("Level"))).unwrap_or_else(|| panic!("no row {row} of {who}'s"));
            if runs(n!("GA_Viego19_SwordStacking_C")) {
                s.set_base(w, n!("GenericCalc2"), (value / row("Viego", "KillsToGainSword")).trunc());
            }
            if runs(n!("GA_Illaoi19_Passive_C")) && value >= row("Illaoi", "BlingRequired") {
                let spec = s.make_spec(w, n!("GE_Illaoi19_BlingedOut_C"), 1.0, None);
                crate::asc::apply_spec(w, &spec, Some(&s));
            }
        });
        ch.sync(m, p);
    }

    /// Player p puts this item of his item bench on the first of these units that takes it (the item's own check and
    /// scripts): a choice that is his alone (Heartsteel's favourites, Dr. Mundo's contract). Who has it now; None: he
    /// has no such item, or nobody may.
    pub fn stage_use(&mut self, p: usize, item: &str, among: &[usize]) -> Option<usize> {
        let (m, ch, _) = self.parts();
        ch.follow(m, p);
        among.iter().copied().find(|&u| {
            let Some(i) = m.players[p].shop.army.item_bench.iter().position(|x| x.as_str() == item) else { return false };
            ch.use_item(m, p, u, i)
        })
    }

    /// Every augment the first slot of player p's open offer could show now, by all the offer's own filters
    /// (MatchAugments::could_give: nothing is drawn). Empty: no offer is open.
    pub fn could_be_offered(&mut self, p: usize) -> Vec<Name> {
        if self.offer_of(p).is_empty() {
            return Vec::new();
        }
        let Some(r) = self.m.round.map(|ri| self.m.rules.rounds[ri].clone()) else { return Vec::new() };
        self.could_give(p, &r)
    }

    /// Player p's traits as their actors stand in the match's world: (trait, count, level).
    pub fn trait_levels(&self, p: usize) -> Vec<(Name, i64, i64)> {
        let Some(aw) = self.army_world(p) else { return Vec::new() };
        let v = aw.traits.actors.borrow().iter().map(|(n, a)| (*n, a.get_n(n!("TraitCount")).i(), asc_of(a).map_or(0, |s| s.value(n!("Level")) as i64))).filter(|x| x.1 > 0).collect();
        v
    }

    /// The points of ILLBEATS' mixer, moved into a channel (health, attack damage, ability power, gold chance).
    pub fn stage_mix(&mut self, p: usize, channel: usize, by: f64) {
        let (m, ch, _) = self.parts();
        ch.turn_mixer(m, p, channel, by);
    }

    /// Player p holds these instruments of Baron Nashor's, those he has not yet (charms_match.rs charm_held: the charm's own scripts give their tags).
    pub fn stage_charms(&mut self, p: usize, names: &[Name]) {
        let held = self.charms_bought(p);
        let (m, ch, _) = self.parts();
        names.iter().filter(|n| !held.contains(n)).for_each(|n| ch.charm_held(m, p, *n));
    }

    /// True Damage's button.
    pub fn stage_side(&mut self, p: usize) {
        let (m, ch, _) = self.parts();
        ch.click_trait_button(m, p);
    }
}

fn trait_actor(ch: &EngineCharms, p: usize, t: Name) -> Option<ObjRef> {
    let aw = ch.players.get(p)?.0.aw.borrow().clone()?;
    let a = aw.traits.actors.borrow().get(&t).cloned();
    a
}

/// The augments a match can offer (the rows of the game's table) whose ability works in the fight itself (augments.rs class lists), in the
/// data's order: Set 19's own.
pub fn fight_augments(image: &crate::image::Image) -> Vec<Name> {
    let mut out: Vec<Name> = Vec::new();
    let offered = offered_augments(image);
    for p in &image.raw_order {
        let raw = &image.raw[p];
        if raw["class"].as_str() != Some("TFTGameplayAbilityRef") {
            continue;
        }
        let Some((owner, _)) = p.as_str().split_once(".AbilityComponent.") else { continue };
        let name = owner.rsplit('.').next().unwrap_or("");
        if image.raw.get(&Name::new(owner)).is_none_or(|o| o["class"].as_str() != Some("TFTAugmentData")) || name.contains("18") || name.contains("Hero") {
            continue;
        }
        let a = &raw["props"]["Ability"];
        let class = a["@soft"].as_str().or(a["@c"].as_str()).or(a.as_str()).unwrap_or("").rsplit('.').next().unwrap_or("").to_owned();
        let base = class.strip_suffix("_C").unwrap_or(&class);
        let n = Name::new(name);
        if (crate::augments::FIGHT_CLASSES.contains(&base) || crate::augments::BOTH_CLASSES.contains(&base)) && offered.contains(&n) && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// Every augment of the game's table, in its order.
pub fn offered_augments(image: &crate::image::Image) -> Vec<Name> {
    let name_of = |v: &serde_json::Value| v["@o"].as_str().or(v["@soft"].as_str()).or(v.as_str()).map(|p| Name::new(p.rsplit('.').next().unwrap_or("")));
    let rows = &image.raw[&Name::new(*crate::augment_offers::TABLE)]["props"]["Rows"];
    rows.as_array().into_iter().flatten().filter_map(|r| name_of(&r["Data"])).collect()
}
