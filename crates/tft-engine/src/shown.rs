//! What the screen shows of a player beyond the frame's own numbers: a unit's stats as its panel gives them, the
//! trait panel with the counters its texts name, the unlocks and quests with their progress, and what the match
//! showed the player before (the augments of its offers, the options of its armories). Taken from the match's one
//! world; nothing here changes it. env.rs observe() writes these as JSON.
//!
//! What of a trait's numbers is shown: the trait actor's Stack .. Stack9 are the scripts' own counters, and most of
//! them are never printed. The printed ones are those the trait's own text calculations use (its
//! CalculationDataComponent): Ionic Spark's Stack2 less Stack, Dr. Mundo's, Malzahar's and Glitter Bomb's Stack.
//! ILLBEATS' five are its mixer's (Env::mixer), shown apart. True Damage's stand on its prop, for everybody who looks
//! at the board (TrueDamageShown). A counter only a widget draws (Heartsteel's) cannot be told from a hidden one by
//! the data, so none of those is given.

use std::rc::Rc;

use serde_json::{json, Value as J};

use crate::asc::asc_of;
use crate::charms_match::ArmyWorld;
use crate::n;
use crate::value::{Name, Value};

/// The numbers of a unit's panel, in the order of STAT_NAMES.
pub const STATS: usize = 15;
pub type Stats = [f32; STATS];
/// The attributes of a unit's panel.
pub const STAT_NAMES: [&str; STATS] = [
    "HealthMax", "BasicAttackDamage", "AttackDamage", "AbilityPower", "Armor", "MagicResist", "AttackSpeed", "CritChance", "CritDamage", "Omnivamp",
    "ManaMax", "Mana", "AttackRange", "IncomingDamageMultiplier", "Health",
];

fn stat_names() -> &'static [Name; STATS] {
    static N: std::sync::OnceLock<[Name; STATS]> = std::sync::OnceLock::new();
    N.get_or_init(|| STAT_NAMES.map(Name::new))
}

/// A trait of a player's trait panel: its count, and the counter its text shows (0: none).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraitShown {
    pub data: Name,
    pub count: i64,
    pub counter: f32,
    /// its level in force / the tiers its data lists (a tier whose quest is not done is not reached, whatever the count); None: not
    /// told (then by the count)
    pub share: Option<f32>,
}

/// True Damage of a player as its prop shows it, to whoever looks: GA_TrueDamage19_Prop_C puts the trait actor's
/// numbers on the prop (SetPropDisplay) for its tooltip. The prop shows three more, which these and the tables give:
/// the cash-out's worth now and at the next step (Stack4, Stack7: from the bling) and the bling of the next loss
/// (Stack6: from the reputation and the level).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrueDamageShown {
    /// it stands on its win side; None: not told
    pub win: Option<bool>,
    /// the trait's Stack: what a row of losses adds to the next one's bling
    pub rep: f32,
    /// the trait's Stack2
    pub bling: f32,
    /// the trait's Stack5: rounds to the next armory
    pub armory_in: f32,
}

/// The side in force, by the trait actor's tag (GE_TrueDamage19_ActivateWinSide_C / _ActivateLossSide_C): the one reader of it.
pub fn stands_on_win_side(s: &crate::asc::AscN) -> bool {
    s.tags.has(n!("TraitTags.Variation.TrueDamage19.WinSide"))
}

/// Of an army that counts units for it or has gathered something with it; None else.
pub fn true_damage_of(aw: &ArmyWorld) -> Option<TrueDamageShown> {
    let a = aw.traits.actors.borrow().get(&n!("DA_TrueDamage19")).cloned()?;
    let s = asc_of(&a)?;
    let count = a.props().get(&n!("TraitCount")).map_or(0, |v| v.i());
    true_damage(count, Some(stands_on_win_side(&s)), [n!("Stack"), n!("Stack2"), n!("Stack5")].map(|k| s.value(k)))
}

/// The same from plain numbers: the count, the side, Stack, Stack2, Stack5.
pub fn true_damage(count: i64, win: Option<bool>, [rep, bling, armory_in]: [f64; 3]) -> Option<TrueDamageShown> {
    (count != 0 || rep != 0.0 || bling != 0.0).then_some(TrueDamageShown { win, rep: rep as f32, bling: bling as f32, armory_in: armory_in as f32 })
}

pub fn true_damage_json(t: Option<TrueDamageShown>) -> J {
    t.map_or(J::Null, |t| json!([t.win, j32(t.rep), j32(t.bling), j32(t.armory_in)]))
}

pub fn true_damage_from(j: &J) -> Option<TrueDamageShown> {
    let n = |i: usize| j[i].as_f64().unwrap_or(0.0) as f32;
    j.is_array().then(|| TrueDamageShown { win: j[0].as_bool(), rep: n(1), bling: n(2), armory_in: n(3) })
}

/// What another player's side can show beyond his units, the counts of his traits and his gold: seven kinds, a switch each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Mixer,
    Quests,
    GlitterBomb,
    Instruments,
    Augments,
    Unlocks,
    /// how many cards of one cost Twisted Fate holds (unit_counter)
    TwistedFate,
}

/// THE SWITCHES: is this kind told of the other players? Off: 0 and "not told". A player can see an opponent's items
/// and traits, and an augment's progress when hovering over it. The champions still to unlock are on the screen of a
/// scouted player: in his trait panel, a trait's tooltip has each champion of the trait with a lock, a bar and
/// "current / required" (in_a_tooltip says which). Twisted Fate's counter can NOT be seen (the hand is drawn for its
/// owner alone) nor worked out, the others' shops being hidden.
pub const TOLD_OF_OTHERS: [(Kind, bool); 7] =
    [(Kind::Mixer, true), (Kind::Quests, true), (Kind::GlitterBomb, true), (Kind::Instruments, true), (Kind::Augments, true), (Kind::Unlocks, true), (Kind::TwistedFate, false)];

/// The switches as a match holds them: the table's, but where a test sets one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Told(pub [bool; 7]);

impl Default for Told {
    fn default() -> Told {
        Told(TOLD_OF_OTHERS.map(|x| x.1))
    }
}

impl Told {
    pub fn has(&self, k: Kind) -> bool {
        self.0[k as usize]
    }
}

/// The attributes an augment's own script or text puts its numbers into (GE_*_Tracker_C, _Display_C, _Tooltip*_C,
/// _UpdateProgress_C, the text calculations). All five are told as they stand, since the texts that print them are
/// not in the image; the scripts keep what they count by in variables of their own and write these to show it
/// (carried.rs TOTALS).
pub const AUGMENT_NUMBERS: [&str; 5] = ["Stack", "Stack2", "GenericCalc1", "GenericCalc2", "GenericCalc3"];

/// What the side of a player shows of the six kinds; None: not told. Of the own side Glitter Bomb and the augments alone are here (the rest
/// has its own places: observe "mixer", "quests", "charms", "unlocks").
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SideShown {
    /// ILLBEATS' four channels and the points left; Some(None): the trait is not active
    pub mixer: Option<Option<[f64; 5]>>,
    pub quests: Option<Vec<QuestShown>>,
    /// Glitter Bomb's Stack2 (the points gathered) and Stack3 (at how many the next reward comes:
    /// GE_Glitterbomb19_SetNextProgress_C), which its prop shows beside the Stack its text prints
    /// (GA_Glitterbomb_Prop_C); 0 while there is none
    pub glitter: Option<[f32; 2]>,
    /// Baron Nashor's instruments held, in the order bought
    pub instruments: Option<Vec<Name>>,
    /// each augment's AUGMENT_NUMBERS, in the order the augments are listed
    pub augments: Option<Vec<[f32; 5]>>,
    /// the champions still locked that a tooltip of his trait panel lists, the nearest to its unlocking first
    pub unlocks: Option<Vec<UnlockShown>>,
}

/// The numbers of the army's augments, as `held` lists them.
pub fn augment_numbers(aw: &ArmyWorld, held: &[Name]) -> Vec<[f32; 5]> {
    let mut actors: Vec<_> = crate::augments::actors_of(&aw.army).into_iter().filter_map(|a| Some((a.ext_ref()?.actor()?.data.borrow().as_ref()?.name, asc_of(&a)?))).collect();
    let of = |s: &crate::asc::AscN| AUGMENT_NUMBERS.map(|k| s.value(Name::new(k)) as f32);
    held.iter().map(|n| actors.iter().position(|x| x.0 == *n).map_or([0.0; 5], |i| of(&actors.remove(i).1))).collect()
}

pub fn glitter_of(aw: &ArmyWorld) -> [f32; 2] {
    let s = aw.traits.actors.borrow().get(&n!("DA_GlitterBomb19")).and_then(asc_of);
    s.map_or([0.0; 2], |s| [s.value(n!("Stack2")) as f32, s.value(n!("Stack3")) as f32])
}

/// The champions not unlocked yet, the nearest first (then by the list's order).
pub fn still_locked(mut all: Vec<UnlockShown>) -> Vec<UnlockShown> {
    all.retain(|u| !u.unlocked);
    all.sort_by(|a, b| b.progress.total_cmp(&a.progress));
    all
}

impl SideShown {
    pub fn to_json(&self) -> J {
        let mut o = serde_json::Map::new();
        let mut put = |k: &str, v: Option<J>| if let Some(v) = v { o.insert(k.into(), v); };
        put("mixer", self.mixer.map(|m| json!(m)));
        put("quests", self.quests.as_ref().map(|q| quests_json(q)));
        put("glitter", self.glitter.map(|g| json!(g.map(j32))));
        put("instruments", self.instruments.as_ref().map(|l| l.iter().map(|n| n.as_str()).collect()));
        put("augments", self.augments.as_ref().map(|l| l.iter().map(|x| json!(x.map(j32))).collect()));
        put("unlocks", self.unlocks.as_ref().map(|u| unlocks_json(u)));
        J::Object(o)
    }

    pub fn from_json(j: &J) -> SideShown {
        let there = |k: &str| j.get(k);
        let n = |x: &J, i: usize| x[i].as_f64().unwrap_or(0.0);
        SideShown {
            mixer: there("mixer").map(|m| m.is_array().then(|| std::array::from_fn(|i| n(m, i)))),
            quests: there("quests").map(quests_from),
            glitter: there("glitter").map(|g| std::array::from_fn(|i| n(g, i) as f32)),
            instruments: there("instruments").map(|l| l.as_array().into_iter().flatten().map(|x| Name::new(x.as_str().unwrap_or(""))).collect()),
            augments: there("augments").map(|l| l.as_array().into_iter().flatten().map(|x| std::array::from_fn(|i| n(x, i) as f32)).collect()),
            unlocks: there("unlocks").map(unlocks_from),
        }
    }
}

/// What a click on a unit, or its look, tells beyond its name, star, items and panel, from its actor and the match's own rules.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnitShown {
    /// it stars up with others of its name (Rakan's clones do not)
    pub merges: bool,
    /// a clone (Rakan's two): it takes no room, cannot be sold nor benched
    pub clone: bool,
    /// the copies of the pool it holds
    pub pool: i64,
    /// the player damage it deals when it is left standing (None: not told, then its data's)
    pub damage: Option<f32>,
    /// the counter its spell's text prints (unit_counter); 0: none
    pub counter: f32,
    /// Heartsteel's chosen one: 1 or 2 (the selector it carries)
    pub chosen: u8,
    /// the form it stands in, when its army's list names another (Sona's, Seraphine's)
    pub form: Option<Name>,
    /// the items on it that its army's list does not name: what Thief's Gloves hold this round
    pub held: [Option<Name>; 2],
    /// what it counts for each trait (K/DA counts stars, an emblem one more, a form its own); told of the player's
    /// own units and of forms, empty for the rest
    pub counts: Vec<(Name, i64)>,
}

/// The counter a unit's own text calculations use (its CalcComponent): Kennen's with his hero augment and Nunu's
/// Stack; Viego's sword count is GenericCalc1. Twisted Fate's is GenericCalc2, how many cards of his player's last
/// rolled shop have the same cost, 1 to 5 (GA_TwistedFate19_Passive_C; the Stack his text uses as well is only ever
/// put back to 0): of another player's it is not told (Kind::TwistedFate).
pub fn unit_counter(data: &str, s: &crate::asc::AscN) -> f32 {
    match data {
        "DA_Viego19" => s.value(n!("GenericCalc1")) as f32,
        "DA_Kennen19" | "DA_Kennen19_HeroAugment_Override" | "DA_Nunu19" => s.value(n!("Stack")) as f32,
        "DA_TwistedFate19" => s.value(n!("GenericCalc2")) as f32,
        _ => 0.0,
    }
}

/// UnitShown of each of the units (None: no actor of it stands in the match's world); `own`: they are the watching player's; `told`: else, what is
/// told of the others.
pub fn units_more(aw: &ArmyWorld, army: &tft_match::shop::Army, units: &[usize], own: bool, told: Told, out: &mut Vec<Option<UnitShown>>) {
    let held = aw.units.borrow();
    out.clear();
    out.extend(units.iter().map(|id| {
        let actor = &held.iter().find(|x| x.0 == *id)?.1;
        let s = asc_of(actor)?;
        let u = &army.units[*id];
        let data = actor.ext_ref()?.actor()?.data.borrow().as_ref().map(|d| d.name)?;
        // the actor's items less those the list names, one for one
        let mut named = u.items.clone();
        let mut more = crate::items::items_of(&Value::Obj(actor.clone())).into_iter().filter_map(|i| crate::items::item_of(&i).and_then(|x| x.a.data.borrow().as_ref().map(|d| d.name))).filter(|n| match named.iter().position(|x| x == n) {
            Some(i) => {
                named.swap_remove(i);
                false
            }
            None => true,
        });
        let form = (data != u.data).then_some(data);
        let counts = if own || form.is_some() { crate::traits::contributions(actor).into_values().map(|(t, n)| (t.name, n)).filter(|x| x.1 != 0).collect() } else { Vec::new() };
        Some(UnitShown {
            merges: !u.clone && !u.no_star_up,
            clone: u.clone,
            pool: if u.clone || u.no_pool { 0 } else { u.pool_count },
            damage: Some(s.value_or(n!("TacticianDamage"), 1.0) as f32),
            counter: if own || data.as_str() != "DA_TwistedFate19" || told.has(Kind::TwistedFate) { unit_counter(data.as_str(), &s) } else { 0.0 },
            chosen: if s.tags.has(n!("Set19.Trait.Heartsteel.Selected.Selected2")) { 2 } else { s.tags.has(n!("Set19.Trait.Heartsteel.Selected.Selected1")) as u8 },
            form,
            held: [more.next(), more.next()],
            counts,
        })
    }));
}

/// Only what is not a plain unit's: most of a board says its pool copies alone (a missing "damage" is 1, null is not told).
pub fn more_json(l: &[Option<UnitShown>]) -> J {
    let one = |u: &UnitShown| {
        let mut o = serde_json::Map::new();
        o.insert("pool".into(), json!(u.pool));
        let mut put = |yes: bool, k: &str, v: &dyn Fn() -> J| if yes { o.insert(k.into(), v()); };
        put(!u.merges, "merges", &|| json!(false));
        put(u.clone, "clone", &|| json!(true));
        put(u.damage != Some(1.0), "damage", &|| json!(u.damage.map(j32)));
        put(u.counter != 0.0, "counter", &|| j32(u.counter));
        put(u.chosen != 0, "chosen", &|| json!(u.chosen));
        put(u.form.is_some(), "form", &|| json!(u.form.map(|n| n.as_str().to_owned())));
        put(u.held[0].is_some(), "held", &|| u.held.iter().flatten().map(|n| n.as_str()).collect());
        put(!u.counts.is_empty(), "counts", &|| u.counts.iter().map(|(t, n)| json!([t.as_str(), n])).collect());
        J::Object(o)
    };
    l.iter().map(|u| u.as_ref().map_or(J::Null, one)).collect()
}

pub fn more_from(j: &J) -> Vec<Option<UnitShown>> {
    let one = |u: &J| u.is_object().then(|| {
        let mut held = u["held"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(Name::new));
        UnitShown {
            merges: u["merges"].as_bool().unwrap_or(true),
            clone: u["clone"].as_bool().unwrap_or(false),
            pool: u["pool"].as_i64().unwrap_or(0),
            damage: u.get("damage").map_or(Some(1.0), |x| x.as_f64().map(|x| x as f32)),
            counter: u["counter"].as_f64().unwrap_or(0.0) as f32,
            chosen: u["chosen"].as_u64().unwrap_or(0) as u8,
            form: u["form"].as_str().map(Name::new),
            held: [held.next(), held.next()],
            counts: u["counts"].as_array().into_iter().flatten().map(|x| (Name::new(x[0].as_str().unwrap_or("")), x[1].as_i64().unwrap_or(0))).collect(),
        }
    });
    j.as_array().map(|a| a.iter().map(one).collect()).unwrap_or_default()
}

/// A champion that must be unlocked before the player's shop offers it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnlockShown {
    pub data: Name,
    pub unlocked: bool,
    /// its condition quests' progress, as a share of what each asks (1: none left): the least of them for the player
    /// himself (it says what still bars it), their mean, the bar on the screen, for another (unlocks.rs listed). Only
    /// Baron Nashor and Rakan ask two.
    pub progress: f32,
    /// the level it asks for (0: none)
    pub level: i64,
}

/// A quest of the player that is no champion's unlock condition (the traits' prismatic quests, Ionic Spark's fans).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QuestShown {
    pub data: Name,
    pub progress: f32,
    pub paused: bool,
}

/// Where the round stands and what the game told the player of it (Env::now_shown).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NowShown {
    /// the round's phase by its number: 2 a carousel, 5 the planning, 7 and 8 the way to the fights, 9 the fights, 10
    /// to 12 what comes after them; 0 none
    pub phase: u32,
    /// the seconds the phase has left
    pub left: f64,
    /// the moment that woke the player, counted from 1: the next shop, a choice, the opponent shown, the final scout,
    /// the fights' start, his fight's end; 0: something else
    pub woke: u32,
    /// whom he fights this round, once the game shows it, and whether that is a ghost of him
    pub opponent: Option<(usize, bool)>,
    /// his own fight of this round is over
    pub fight_over: bool,
}

impl NowShown {
    pub fn to_json(&self) -> J {
        json!({"phase": self.phase, "left": self.left, "woke": self.woke, "opponent": self.opponent.map(|o| json!([o.0, o.1])), "fight_over": self.fight_over})
    }

    pub fn from_json(j: &J) -> NowShown {
        let n = |k: &str| j[k].as_u64().unwrap_or(0) as u32;
        NowShown {
            phase: n("phase"),
            left: j["left"].as_f64().unwrap_or(0.0),
            woke: n("woke"),
            opponent: j["opponent"].as_array().map(|o| (o[0].as_u64().unwrap_or(0) as usize, o[1].as_bool().unwrap_or(false))),
            fight_over: j["fight_over"].as_bool().unwrap_or(false),
        }
    }
}

/// The counter a trait's text shows, from the trait actor's (Stack, Stack2).
pub fn counter_of(data: &str, stack: f64, stack2: f64) -> f32 {
    match data {
        "DA_IonicSpark19" => (stack2 - stack) as f32,
        "DA_DrMundo19_UniqueTrait" | "DA_Malzahar19_UniqueTrait" | "DA_GlitterBomb19" => stack as f32,
        _ => 0.0,
    }
}

/// The counters of counter_of, of TrueDamageShown and of the kinds Mixer and GlitterBomb (as TOLD_OF_OTHERS has them on): whose they are, and
/// the numbers they are made of.
pub const COUNTERS_SHOWN: [(&str, &[&str]); 6] = [
    ("DA_DrMundo19_UniqueTrait", &["Stack"]),
    ("DA_GlitterBomb19", &["Stack", "Stack2", "Stack3"]),
    ("DA_Illbeats19", &["Stack", "Stack2", "Stack3", "Stack4", "Stack5"]),
    ("DA_IonicSpark19", &["Stack", "Stack2"]), // (the difference is printed, and Stack2 is the goal its text names)
    ("DA_Malzahar19_UniqueTrait", &["Stack"]),
    ("DA_TrueDamage19", &["Stack", "Stack2", "Stack5"]),
];

/// A player's "lasting" (engine_match.rs lasting_told: panels, and all nine numbers of his traits) as another player
/// sees it. The panels stay: a click on a unit shows them. Of the nine numbers of a trait (Stack, Stack2 .. Stack9)
/// only COUNTERS_SHOWN are printed. Each other trait of the player says "hidden" and nothing else, whether it has
/// gathered or not: that would tell too.
pub fn lasting_seen(told: &J, traits: Vec<Name>) -> J {
    if told.is_null() {
        return J::Null;
    }
    let printed = |t: &str, k: &str| COUNTERS_SHOWN.iter().any(|(n, ks)| *n == t && ks.contains(&k));
    let mut out: Vec<J> = told["traits"].as_array().into_iter().flatten().filter(|x| printed(x[0].as_str().unwrap_or(""), x[1].as_str().unwrap_or(""))).cloned().collect();
    out.extend(traits.iter().filter(|t| !COUNTERS_SHOWN.iter().any(|x| x.0 == t.as_str())).map(|t| json!([t.as_str(), "hidden", 0.0])));
    json!({"stats": told["stats"], "hexes": told["hexes"], "traits": out})
}

/// Each of the units' stats, in the units' order (None: no actor of it stands in the match's world).
pub fn stats_of(aw: &ArmyWorld, units: &[usize], out: &mut Vec<Option<Stats>>) {
    let held = aw.units.borrow();
    let names = stat_names();
    out.clear();
    out.extend(units.iter().map(|u| {
        let a = held.iter().find(|x| x.0 == *u)?;
        let s = asc_of(&a.1)?;
        let attrs = s.attrs.borrow();
        Some(std::array::from_fn(|i| attrs.get(&names[i]).map_or(0.0, |v| v[1] as f32)))
    }));
}

/// The trait panel: the traits the player's army counts units for, in the order the army keeps them.
pub fn traits_of(aw: &ArmyWorld, out: &mut Vec<TraitShown>) {
    out.clear();
    for (name, a) in aw.traits.actors.borrow().iter() {
        let count = a.props().get(&n!("TraitCount")).map_or(0, |v| v.i());
        if count == 0 {
            continue;
        }
        let counter = match name.as_str() {
            "DA_IonicSpark19" | "DA_DrMundo19_UniqueTrait" | "DA_Malzahar19_UniqueTrait" | "DA_GlitterBomb19" => {
                asc_of(a).map_or(0.0, |s| counter_of(name.as_str(), s.value(n!("Stack")), s.value(n!("Stack2"))))
            }
            _ => 0.0,
        };
        let tiers = asc_of(a).and_then(|_| a.ext_ref()?.actor()?.data.borrow().clone()).map_or(0, |d| crate::traits::tiers_in(&aw.world, &d).len());
        let level = asc_of(a).map_or(0.0, |s| s.value(n!("Level")));
        out.push(TraitShown { data: *name, count, counter, share: Some(if tiers > 0 { (level / tiers as f64) as f32 } else { 0.0 }) });
    }
}

/// The champions the player has to unlock, and its other quests. `bar`: the unlocks' progress as the bar on the screen has it.
pub fn quests_of(aw: &ArmyWorld, bar: bool, unlocks: &mut Vec<UnlockShown>, quests: &mut Vec<QuestShown>) {
    unlocks.clear();
    quests.clear();
    let all = crate::quests::listed(&aw.world, &aw.army);
    crate::unlocks::listed(&aw.world, &aw.army, &all, bar, unlocks);
    quests.extend(all.iter().filter(|q| !crate::unlocks::is_condition(&aw.world, &aw.army, &q.0)).map(|q| QuestShown { data: q.0.name, progress: q.1, paused: q.2 }));
}

/// What the match has shown a player so far and shows no more: its armories' options. (The augments its offers showed the
/// augment subsystem keeps itself: PlayerAugments::previously.)
#[derive(Clone, Debug, Default)]
pub struct Seen {
    /// per player: the items its armories offered, in the order first shown
    pub items: Vec<Vec<Name>>,
}

impl Seen {
    pub fn new(players: usize) -> Seen {
        Seen { items: vec![Vec::new(); players] }
    }

    /// The options of the player's open armory, noted.
    pub fn armory(&mut self, p: usize, choices: &[Name]) {
        for c in choices {
            if !c.as_str().is_empty() && !self.items[p].contains(c) {
                self.items[p].push(*c);
            }
        }
    }
}

/// The progress of a champion's unlocking from that of its conditions (current / required). `bar`: as the bar on the
/// screen has it, the mean, each cut to 0..1, and 0 for one without a condition; else the least.
pub fn unlock_progress(of: impl ExactSizeIterator<Item = f32>, bar: bool) -> f32 {
    let n = of.len();
    if !bar {
        return of.fold(1.0, f32::min);
    }
    if n == 0 {
        return 0.0;
    }
    of.map(|x| x.clamp(0.0, 1.0)).sum::<f32>() / n as f32
}

/// What the data says of each champion by name, worked out once: of its trait entries (trait, visibility), of its
/// unlock conditions (the quests).
fn champion_lists() -> &'static (std::collections::HashMap<String, Vec<(Name, i64)>>, std::collections::HashMap<String, Vec<Name>>) {
    static LISTS: std::sync::OnceLock<(std::collections::HashMap<String, Vec<(Name, i64)>>, std::collections::HashMap<String, Vec<Name>>)> = std::sync::OnceLock::new();
    LISTS.get_or_init(|| {
        let image = crate::image::ImageData::shared_default();
        let last = |x: &J| x["@o"].as_str().map(|p| Name::new(p.rsplit('.').next().unwrap()));
        let (mut traits, mut asks) = (std::collections::HashMap::new(), std::collections::HashMap::new());
        for p in image.raw_order.iter().filter(|p| !p.as_str().starts_with("/Script/")) {
            // (the component's path: the asset, the data's name, the component's)
            let (o, Some(of)) = (&image.raw[p], p.as_str().rsplit('.').nth(1)) else { continue };
            if o["class"] == "TFTTraitDataComponent" {
                let l = o["props"]["ContributionEntries"].as_array().into_iter().flatten();
                traits.insert(of.to_owned(), l.filter_map(|e| Some((last(&e["TraitData"])?, e["Visibility"].as_i64().unwrap_or(0)))).collect());
            } else if o["class"] == "TFTUnlockDataComponent" {
                asks.insert(of.to_owned(), o["props"]["UnlockInfo"]["UnlockConditions"].as_array().into_iter().flatten().filter_map(last).collect());
            }
        }
        (traits, asks)
    })
}

/// The quests that unlock the champion.
pub fn unlock_conditions(data: &str) -> &'static [Name] {
    champion_lists().1.get(data).map_or(&[], |l| l.as_slice())
}

/// Does the screen list this champion for a scouted player: under one of the traits his panel shows (a count above
/// 0)? The tooltip takes every champion of the set whose data names the trait: one with visibility 1 never, with 2
/// (what Sona's forms have besides the form's own trait) only while it stands on his board. A champion the match's
/// drawn Collab group gave the trait to is not listed under Collab here.
pub fn in_a_tooltip(champion: Name, panel: &[Name], board: &[Name]) -> bool {
    let there = board.contains(&champion);
    champion_lists().0.get(champion.as_str()).is_some_and(|l| l.iter().any(|(t, v)| (*v == 0 || *v == 2 && there) && panel.contains(t)))
}

/// The level each champion to unlock asks for (its unlock component's LevelRequired), by its data's name.
pub fn unlock_level(data: &str) -> i64 {
    static LEVELS: std::sync::OnceLock<std::collections::HashMap<String, i64>> = std::sync::OnceLock::new();
    let levels = LEVELS.get_or_init(|| {
        let image = crate::image::ImageData::shared_default();
        let unlock = |p: &&Name| image.raw[*p]["class"] == "TFTUnlockDataComponent" && !p.as_str().starts_with("/Script/");
        // (the component's path: the asset, the data's name, the component's)
        let of = |p: &Name| Some((p.as_str().rsplit('.').nth(1)?.to_owned(), image.raw[p]["props"]["UnlockInfo"]["LevelRequired"].as_i64()?));
        image.raw_order.iter().filter(unlock).filter_map(of).collect()
    });
    levels.get(data).copied().unwrap_or(0)
}

/// An f32 as JSON that reads back as the same f32 (its shortest text, not the long one of its f64).
pub fn j32(x: f32) -> J {
    json!(x.to_string().parse::<f64>().unwrap_or(0.0))
}

pub fn stats_json(s: &[Option<Stats>]) -> J {
    J::Array(s.iter().map(|x| x.map_or(J::Null, |v| J::Array(v.iter().map(|f| j32(*f)).collect()))).collect())
}

pub fn stats_from(j: &J) -> Vec<Option<Stats>> {
    let one = |x: &J| x.as_array().map(|a| std::array::from_fn(|i| a.get(i).and_then(J::as_f64).unwrap_or(0.0) as f32));
    j.as_array().map(|a| a.iter().map(one).collect()).unwrap_or_default()
}

pub fn traits_json(t: &[TraitShown]) -> J {
    J::Array(t.iter().map(|x| json!([x.data.as_str(), x.count, j32(x.counter), x.share.map(j32)])).collect())
}

/// None: the observation does not tell (one made without the match's world).
pub fn traits_from(j: &J) -> Option<Vec<TraitShown>> {
    Some(j.as_array()?.iter().map(|x| TraitShown { data: Name::new(x[0].as_str().unwrap_or("")), count: x[1].as_i64().unwrap_or(0), counter: x[2].as_f64().unwrap_or(0.0) as f32, share: x[3].as_f64().map(|v| v as f32) }).collect())
}

pub fn unlocks_json(u: &[UnlockShown]) -> J {
    J::Array(u.iter().map(|x| json!([x.data.as_str(), x.unlocked, j32(x.progress), x.level])).collect())
}

pub fn unlocks_from(j: &J) -> Vec<UnlockShown> {
    let one = |x: &J| UnlockShown { data: Name::new(x[0].as_str().unwrap_or("")), unlocked: x[1].as_bool().unwrap_or(false), progress: x[2].as_f64().unwrap_or(0.0) as f32, level: x[3].as_i64().unwrap_or(0) };
    j.as_array().map(|a| a.iter().map(one).collect()).unwrap_or_default()
}

pub fn quests_json(q: &[QuestShown]) -> J {
    J::Array(q.iter().map(|x| json!([x.data.as_str(), j32(x.progress), x.paused])).collect())
}

pub fn quests_from(j: &J) -> Vec<QuestShown> {
    let one = |x: &J| QuestShown { data: Name::new(x[0].as_str().unwrap_or("")), progress: x[1].as_f64().unwrap_or(0.0) as f32, paused: x[2].as_bool().unwrap_or(false) };
    j.as_array().map(|a| a.iter().map(one).collect()).unwrap_or_default()
}

/// The army world of a player, as env.rs hands it out.
pub type Shown = Rc<ArmyWorld>;
