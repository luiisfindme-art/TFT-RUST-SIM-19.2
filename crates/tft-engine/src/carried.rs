//! What the traits, augments and items of a fight had counted by its start. A fight played alone from a case makes their actors
//! anew; in a match they live on, and nothing here runs. The case's "carried" is put on them in two places: an augment's Stack
//! attributes and its script's totals as the actor is made, before its abilities start (several read them there:
//! GA_Pentakill19_GatheringStorm_C, GA_TrueDamage19_PainIntoPassion_C); the rest after the set-up.

use std::cell::RefCell;

use serde_json::Value as J;

use crate::asc::{actor_ext, asc_of, AscN};
use crate::fx::{HashMap, HashSet};
use crate::natives_kismet::KrandScript;
use crate::py::fl;
use crate::value::{Name, ObjRef, Value};
use crate::world::World;
use std::rc::Rc;

/// An augment's script keeps its total in a variable and shows it in an attribute of its actor, each time anew (by the effect
/// named beside each row): (ability, variable, attribute, the script's function that puts out what hangs on the total, if any).
/// Not here, as nothing of a fight reads them: GA_Swiftstriker19_DeathByAThousandCuts_C RewardsGranted,
/// GA_Oceansong19_EconAugment_C (planning), GA_GlitterBomb19_C NumKills (its curve KillsPerPoint is 1). No item's: their
/// counting abilities start anew in each fight (Combat.Event.Passive), or clear the count as it begins.
const TOTALS: &[(&str, &str, &str, &str)] = &[
    ("GA_TrueDamage19_PainIntoPassion_C", "LifetimeBling", "GenericCalc1", "RefreshSideEffects"), // GE_TrueDamage19_PainIntoPassion_Display_C
    ("GA_IonicSpark19_ForeverBurningBrighter_C", "GiftsGiven", "GenericCalc2", "RefreshBonus"), // GE_IonicSpark19_ForeverBurningBrighter_Display_C
    ("GA_GoodForSomething_C", "TotalGold", "Stack", ""),        // GE_GoodForSomething_Tracker_C
    ("GA_MaliciousMonetization_C", "TotalGold", "Stack", ""),   // GE_MaliciousMonetization_Tracker_C
    ("GA_Pilfer_C", "TotalValueStolen", "GenericCalc1", ""),    // GE_Pilfer_C
    ("GA_TraitLadder_C", "NextBreakpoint", "Stack", ""),        // GE_TraitLadder_C
    ("GA_EarlyLearnings_C", "TotalStacks", "GenericCalc3", ""), // GE_EarlyLearnings_StackCounter_C, one a round
];

/// The case's attributes by its augment actor ("DA_...@team"): [(attribute, value)].
#[derive(Default)]
struct Recorded(RefCell<HashMap<Name, Vec<(Name, f64)>>>);

fn recorded(w: &World) -> Rc<Recorded> {
    w.part::<Recorded>("carried attributes")
}

/// Before the augments are made: what the case has for them.
pub fn read(w: &World, sc: &J) {
    let mut m: HashMap<Name, Vec<(Name, f64)>> = Default::default();
    for x in sc["carried"]["attributes"].as_array().into_iter().flatten() {
        if let (Some(who), Some(attr), Some(v)) = (x[0].as_str(), x[1].as_str(), x[2].as_f64()) {
            m.entry(Name::new(who)).or_default().push((Name::new(attr), v));
        }
    }
    *recorded(w).0.borrow_mut() = m;
}

/// The augment actor `who` is made, its data's effects and abilities are not on it yet: its Stack numbers.
pub fn give(w: &World, who: &ObjRef, s: &Rc<AscN>) {
    let got = recorded(w).0.borrow().get(&who.name).cloned();
    for (attr, v) in got.into_iter().flatten().filter(|x| x.0.as_str().starts_with("Stack")) {
        s.set_base(w, attr, v);
    }
}

/// Its abilities have started (most in the giving itself: Ability.Event.Granted): its scripts' totals.
pub fn totals(w: &World, who: &ObjRef, s: &Rc<AscN>) {
    let Some(got) = recorded(w).0.borrow().get(&who.name).cloned() else { return };
    for (ability, var, attr, refresh) in TOTALS {
        let Some(v) = got.iter().find(|x| x.0.as_str() == *attr).map(|x| x.1) else { continue };
        let Some(inst) = instance(s, Name::new(ability)) else { continue };
        set_vars(w, s, &serde_json::json!({*ability: {*var: whole(v)}}));
        if !refresh.is_empty() {
            w.call(&inst, refresh, Vec::new());
        }
    }
}

fn whole(v: f64) -> J {
    if v.fract() == 0.0 { serde_json::json!(v as i64) } else { serde_json::json!(v) }
}

/// GA_EarlyLearnings_C keeps the handles of the buffs it has out (BuffActiveHandles) and takes them off before it buffs
/// everyone anew (UpdateBuffs, when a unit comes to the board or leaves it). Those of a case stand on the units from the set-up
/// (fight_play.rs), given by this augment.
fn standing_buffs(w: &World, s: &Rc<AscN>) {
    let Some(inst) = instance(s, crate::n!("GA_EarlyLearnings_C")) else { return };
    let Some(cls) = inst.get_n(crate::n!("BuffGE")).class_name() else { return };
    let units: Vec<ObjRef> = w.boards.borrow().iter().flat_map(|b| b.all_units()).collect();
    let mut out = Vec::new();
    for t in units.iter().filter_map(asc_of) {
        let of_mine = |e: &&Rc<crate::asc::Eff>| e.spec.cls == cls && e.spec.source.as_ref().is_some_and(|x| Rc::ptr_eq(x, s));
        out.extend(t.effects.borrow().values().filter(of_mine).map(|e| crate::natives_gas::handle_struct(e.handle)));
    }
    inst.set(crate::n!("BuffActiveHandles"), Value::new_list(out));
}

fn instance(s: &Rc<AscN>, ability: Name) -> Option<ObjRef> {
    let spec = s.specs.borrow().iter().find(|x| x.cls == ability).cloned()?;
    let inst = spec.instances.borrow().first().cloned();
    inst
}

/// Script variables of an ability system's abilities, {class: {variable: value}}: each value takes its variable's type (a bool
/// given as its byte, an int, a float); a name, an array or a struct is left as the set-up made it. A variable's name has
/// underscores for its spaces there ("Current Army HP").
pub fn set_vars(w: &World, s: &Rc<AscN>, vars: &J) {
    for (cls, list) in vars.as_object().into_iter().flatten() {
        let Some(spec) = s.specs.borrow().iter().find(|x| x.cls.as_str() == cls).cloned() else { continue };
        let types = w.image.prop_types(spec.cls);
        for inst in spec.instances.borrow().iter() {
            for (var, v) in list.as_object().into_iter().flatten() {
                let n = types.keys().find(|k| k.as_str() == var || k.as_str().replace(' ', "_") == *var).copied().unwrap_or_else(|| Name::new(var));
                let kind = types.get(&n).and_then(|t| t.as_ref()).map(|t| format!("{t:?}")).unwrap_or_default();
                let val = if kind.contains("Bool") {
                    Value::Bool(v.as_f64().unwrap_or(0.0) != 0.0)
                } else if kind.contains("Float") || kind.contains("Double") || (v.as_i64().is_none() && v.as_f64().is_some()) {
                    fl(v.as_f64().unwrap_or(0.0))
                } else if let Some(i) = v.as_i64() {
                    crate::py::int(i)
                } else {
                    continue;
                };
                inst.set(n, val);
            }
        }
    }
}

/// What an augment that is gone left on a trait (the case's "left_behind"), before the units' numbers are set: the lasting
/// effects the set-up has not made.
pub fn left_behind(w: &World, sc: &J) {
    for x in sc["carried"]["left_behind"].as_array().into_iter().flatten() {
        let (Some(who), Some(effect), Some(level)) = (x[0].as_str(), x[1].as_str(), x[2].as_f64()) else { continue };
        let effect = Name::new(effect);
        let lasts = w.image.class_defaults(effect).get(&crate::n!("DurationPolicy")).is_some_and(|d| d.i() == 1);
        // (a trait actor made again in the set-up leaves the first one, without abilities, in the world's list)
        let on = w.actors.borrow().iter().filter(|a| a.name.as_str() == who).filter_map(asc_of).last();
        if let Some(s) = on.filter(|_| lasts) {
            s.apply_to_self(w, effect, level, 1, None);
        }
    }
}

/// The fans' tags of an earlier choice of Heartsteel's (GA_Heartsteel19_BonusManager_C, StanBonus_1 and _2: TargetRulesStan and
/// TargetRulesStan2). The set-up runs the choice the army has now; the tag of one before it still stands, and so does its
/// registration, which takes the tag off a unit that falls. The rules are those of the two that pick now the very units the tag
/// is on; where neither does, the bare effects stand as they are.
pub fn older_choices(w: &World, units: &[(ObjRef, J)]) {
    let holders: Vec<ObjRef> = w.actors.borrow().iter().filter(|a| a.cls == crate::n!("TFTTrait")).cloned().collect();
    for team in [0i64, 1] {
        let manager = "GA_Heartsteel19_BonusManager_C";
        let Some(inst) = with_ability(&holders, &format!("DA_Heartsteel19@{team}"), manager).and_then(|s| instance(&s, Name::new(manager))) else { continue };
        let mut held: Vec<(Name, Vec<&ObjRef>)> = Vec::new();
        for (a, u) in units.iter().filter(|(_, u)| u["team"].as_i64() == Some(team)) {
            for e in u["state"]["fx"].as_object().into_iter().flatten().map(|x| x.0).filter(|e| e.starts_with("GE_Heartsteel19_") && e.ends_with("_StanTag_C")) {
                match held.iter_mut().find(|x| x.0.as_str() == e) {
                    Some(x) => x.1.push(a),
                    None => held.push((Name::new(e), vec![a])),
                }
            }
        }
        let has = |a: &ObjRef, e: Name| asc_of(a).is_some_and(|s| s.effects.borrow().values().any(|x| !x.removed.get() && x.spec.cls == e));
        for (tag, on) in held.iter().filter(|(tag, on)| !on.iter().any(|a| has(a, *tag))) {
            for rules in ["TargetRulesStan", "TargetRulesStan2"] {
                let get = |k: &str| inst.get_n(Name::new(k));
                let id = crate::target_effects::register_effect(w, &get("Army"), &get("Trait"), &get(rules), &Value::Class(*tag));
                let got = crate::target_effects::stands_on(w, id);
                if got.len() == on.len() && got.iter().all(|x| on.iter().any(|y| Rc::ptr_eq(x, y))) {
                    break;
                }
                crate::target_effects::remove(w, id);
            }
        }
    }
}

/// The augment Our Hearts Aligned and its ability: the one script of 19.2 that hears casts and does not ask whose they are.
pub const HEARTS: (&str, &str) = ("DA_IonicSpark19_OurHeartsAligned", "GA_IonicSpark19_OurHeartsAligned_C");

/// Would WaitForAbilityActivatedInArmy tell the script of this ability (with Combat.Casting, without
/// Combat.DoNotTriggerOnCastEffects)?
pub fn is_a_cast(image: &crate::image::Image, class: &str) -> bool {
    use crate::tags as T;
    let cls = Name::new(class);
    let tags = || T::names(&crate::asc::fd(&image.class_defaults(cls), crate::n!("AbilityTags")));
    image.classes.contains_key(&cls) && T::has(&tags(), crate::n!("Combat.Casting"), false) && !T::has(&tags(), crate::n!("Combat.DoNotTriggerOnCastEffects"), false)
}

/// The casts on other boards that Our Hearts Aligned hears (the case's "casts_elsewhere": the augment's team, the frame,
/// whether this board's update of the frame was behind it, the caster's data, items, ManaMax), of those with its trait, by
/// frame.
pub fn casts_elsewhere(w: &World, sc: &J) {
    let order = w.part::<crate::world::TickOrder>("tick order");
    let mut casts = order.casts.borrow_mut();
    casts.clear();
    if sc["casts_elsewhere"].as_array().map_or(true, |l| l.is_empty()) {
        return;
    }
    let spark = w.image.class_defaults(Name::new(HEARTS.1)).get(&crate::n!("IonicSparkTrait")).cloned().unwrap_or(Value::None);
    let of_unit = |d: &J| d.as_str().and_then(|n| crate::units::find_data(w, n)).is_some_and(|o| crate::shop_events::names_trait(w, &Value::Obj(o), &spark));
    let of_item = |d: &J| d.as_str().and_then(|n| crate::items::find_item(w, &Value::Str(Name::new(n)))).is_some_and(|o| crate::shop_events::item_grants_trait(w, &o, &spark));
    for x in sc["casts_elsewhere"].as_array().into_iter().flatten() {
        let (Some(team), Some(k), Some(mana)) = (x[0].as_i64(), x[1].as_i64(), x[5].as_f64()) else { continue };
        if of_unit(&x[3]) || x[4].as_array().into_iter().flatten().any(of_item) {
            casts.entry(k).or_default().push((team, mana, x[2].as_bool().unwrap_or(true)));
        }
    }
}

/// Those of this frame: the script's own steps.
pub fn hear_elsewhere(w: &World, after: bool) {
    let order = w.part::<crate::world::TickOrder>("tick order");
    let due: Vec<(i64, f64)> = match order.casts.borrow().get(&order.cur.get()) {
        Some(l) => l.iter().filter(|x| x.2 == after).map(|x| (x.0, x.1)).collect(),
        None => return,
    };
    let holders: Vec<ObjRef> = w.actors.borrow().iter().filter(|a| a.cls == crate::n!("TFTAugment")).cloned().collect();
    for (team, mana) in due {
        let Some(inst) = with_ability(&holders, &format!("{}@{team}", HEARTS.0), HEARTS.1).and_then(|s| instance(&s, Name::new(HEARTS.1))) else { continue };
        let sum = crate::n!("ManaAccumulated");
        inst.set(sum, fl(inst.get_n(sum).f() + mana));
        w.call(&inst, "TryToGrantShields", Vec::new());
    }
}

/// The set-up is over: what needs all of it, or is written over in it.
pub fn after_setup(w: &World, sc: &J) {
    let holders: Vec<ObjRef> = w.actors.borrow().iter().filter(|a| matches!(a.cls.as_str(), "TFTAugment" | "TFTTrait")).cloned().collect();
    for a in holders.iter().filter(|a| a.cls == crate::n!("TFTAugment")) {
        if let Some(s) = asc_of(a) {
            standing_buffs(w, &s);
        }
    }
    tell(w, sc);
    // True Damage's rewards count the rounds to the next armory in a variable and show it as the trait's Stack5
    // (GA_TrueDamage19_CombatRewardManager_C, GE_TrueDamage19__UpdateStack5_C): the ability's start puts both back to a whole
    // period (InitVariables), so the case's number is written again here.
    let rewards = "GA_TrueDamage19_CombatRewardManager_C";
    for (team, traits) in sc["traits"].as_object().into_iter().flatten() {
        let Some(left) = traits["DA_TrueDamage19"]["Stack5"].as_f64() else { continue };
        if let Some(s) = with_ability(&holders, &format!("DA_TrueDamage19@{team}"), rewards) {
            s.set_base(w, crate::n!("Stack5"), left);
            set_vars(w, &s, &serde_json::json!({rewards: {"PlayerCombatsUntilNextArmory": left}}));
        }
    }
    // The case's own variables, last, over everything above. Miss Fortune's LastTierReached
    // (GA_MissFortune19_UniqueTrait_Passive_C: the tiers up to the next one pay when it is reached) comes from here alone: the
    // trait's going and coming back sets it to 0, and no attribute shows it.
    for row in sc["carried"]["abilities"].as_array().into_iter().flatten() {
        let Some(cls) = row[1].as_str() else { continue };
        let s = match row[0].as_str() {
            Some(who) => with_ability(&holders, who, cls),
            None => item(w, &row[0]).and_then(|i| asc_of(&i)),
        };
        if let Some(s) = s {
            set_vars(w, &s, &serde_json::json!({cls: row[2]}));
        }
    }
    let order = registration_order(sc, &crate::target_effects::registered(w));
    crate::target_effects::put_in_order(w, &|source, effect| order.get(&(source, effect)).copied());
    // FC_REGS=TEXT (stderr, a diagnostic): the registrations as they stand now, each with the place the case gives it
    if let Some(x) = crate::env_once!("FC_REGS") {
        eprintln!("REGS of the case {}", sc["registrations"]);
        eprintln!("REGS givers {}", sc["givers"]);
        for (i, (owner, source, effect)) in crate::target_effects::rows(w).into_iter().enumerate().filter(|(_, r)| r.2.as_str().contains(x.as_str())) {
            eprintln!("REG {i} {owner} | {source} | {effect} | case's place {:?}", order.get(&(source, effect)));
        }
    }
    // the set-up starts every ability of a holder; one that had ended itself in the match is over again
    for s in holders.iter().filter_map(asc_of) {
        for (ability, done, of) in OVER {
            let Some(inst) = instance(&s, Name::new(ability)) else { continue };
            let n = |x: &str| inst.get_n(Name::new(x)).f();
            if n(of) > 0.0 && n(done) >= n(of) {
                s.end_ability(w, &inst, false);
            }
        }
    }
}

/// The order in which the effects of an army, with those of its traits and augments, stand in the list of registrations
/// (`registered`: by source and effect). A row goes to the end when it is registered, and a row that goes lets the last one
/// into its place, so the order is the match's history, not a rule. A case that has the list itself ("registrations") places
/// the rows of a side it names by it.
///
/// For the rest: a unit that comes takes the effects in the list's order, whatever trait they are of, so what ONE unit got from
/// the army's givers in ONE frame shows it. As the list changes, the latest such frame decides, and an earlier one only places
/// what the later ones do not have: beside its neighbour there.
fn registration_order(sc: &J, registered: &HashSet<(Name, Name)>) -> HashMap<(Name, Name), u64> {
    let side_of = |who: &str| who.rsplit(['@', '_']).next().unwrap_or("").to_string(); // ("DA_X@team", "Army_team")
    // the list itself, where the case has it
    let mut out: HashMap<(Name, Name), u64> = HashMap::default();
    let mut recorded: HashSet<String> = HashSet::default();
    for (i, row) in sc["registrations"].as_array().into_iter().flatten().enumerate() {
        if let (Some(who), Some(effect)) = (row[0].as_str(), row[1].as_str()) {
            recorded.insert(side_of(who));
            out.entry((Name::new(who), Name::new(effect))).or_insert(i as u64);
        }
    }
    // by the givers' side: (the frame, the unit) -> the effects, each with its giver, with their places among what the unit got
    let mut of: HashMap<String, HashMap<(u64, usize), HashMap<(Name, Name), u64>>> = HashMap::default();
    for (k, unit) in sc["fx_from"].as_object().into_iter().flat_map(|m| m.values()).enumerate() {
        for (effect, list) in unit.as_object().into_iter().flatten() {
            for one in list.as_array().into_iter().flatten() {
                if let (Some(who), Some(i), Some(f)) = (one[0].as_str().and_then(|w| sc["givers"][w].as_str()), one[2].as_u64(), one[3].as_u64()) {
                    let side = side_of(who);
                    let one = (Name::new(who), Name::new(effect));
                    if registered.contains(&one) && !recorded.contains(&side) {
                        of.entry(side).or_default().entry((f, k)).or_default().insert(one, i);
                    }
                }
            }
        }
    }
    for (_, frames) in of {
        // what a unit's own coming registered is given to everybody at once, that unit before the standing ones, and stands
        // last in the list (Heartsteel's bonus of the newcomer): another unit got it alone in that frame, one that had some of
        // the others before. (A tier that changes gives one effect to all and the next to the trait's own only, Frontman's,
        // Swiftstriker's: there the stranger has none of the others, ever.)
        let known: Vec<((u64, usize), Vec<(Name, Name)>)> = frames.iter().map(|(k, got)| (*k, got.keys().copied().collect())).collect();
        let had_before = |u: usize, f: u64, rest: &[(Name, Name)]| known.iter().any(|(at, got)| at.1 == u && at.0 < f && got.iter().any(|x| rest.contains(x)));
        let new_then = |(f, k): (u64, usize), all: &[(Name, Name)], e: &(Name, Name)| {
            let rest: Vec<(Name, Name)> = all.iter().filter(|x| *x != e).copied().collect();
            known.iter().any(|(at, got)| at.0 == f && at.1 != k && got.len() < all.len() && got.contains(e) && had_before(at.1, f, &rest))
        };
        let mut groups: Vec<(u64, usize, Vec<(u64, (Name, Name))>)> = frames
            .into_iter()
            .filter(|(_, got)| got.len() > 1)
            .map(|((f, k), got)| {
                let all: Vec<(Name, Name)> = got.keys().copied().collect();
                let mut l: Vec<(u64, (Name, Name))> = got.into_iter().map(|(e, i)| (i, e)).collect();
                l.sort_by_key(|x| (new_then((f, k), &all, &x.1), x.0));
                (f, l.len(), l)
            })
            .collect();
        groups.sort_by(|a, b| (b.0, b.1).cmp(&(a.0, a.1)));
        let mut order: Vec<(Name, Name)> = Vec::new();
        for (_, _, got) in &groups {
            for (j, (_, e)) in got.iter().enumerate().filter(|(_, x)| !order.contains(&x.1)).map(|(j, x)| (j, *x)).collect::<Vec<_>>() {
                let at = |x: &(u64, (Name, Name))| order.iter().position(|o| *o == x.1);
                let place = got[..j].iter().rev().find_map(at).map(|p| p + 1).or_else(|| got[j + 1..].iter().find_map(at)).unwrap_or(order.len());
                order.insert(place, e);
            }
        }
        out.extend(order.into_iter().enumerate().map(|(p, e)| (e, p as u64)));
    }
    out
}

/// The abilities of 19.2's augments, traits and items that act in fights and end themselves after a number of them: (ability,
/// the rounds it has had, the rounds it lasts). GA_MaliciousMonetization_C pays 2 gold for each enemy champion that falls in
/// two fights against players; GA_SoloLeveling_C holds the army's size and its one unit's buff. The others that end themselves
/// (quests, loot with a delay, an attribute or a level to reach, shop augments) do nothing in a fight but pay loot.
const OVER: &[(&str, &str, &str)] =
    &[("GA_MaliciousMonetization_C", "Cur Rounds", "RoundsDuration"), ("GA_SoloLeveling_C", "CurrentCombatRounds", "MaxCombatRounds")];

/// The ability system of the holder of that name that has the ability (a trait actor made again in the set-up leaves the first
/// one, without abilities, in the world's list).
fn with_ability(holders: &[ObjRef], who: &str, ability: &str) -> Option<Rc<AscN>> {
    holders.iter().filter(|a| a.name.as_str() == who).filter_map(asc_of).find(|s| s.specs.borrow().iter().any(|x| x.cls.as_str() == ability))
}

/// [unit, data, n]: the n-th item of that data on the unit.
fn item(w: &World, who: &J) -> Option<ObjRef> {
    let (unit, data, n) = (who[0].as_str()?, who[1].as_str()?, who[2].as_u64()? as usize);
    let units: Vec<ObjRef> = w.boards.borrow().iter().flat_map(|b| b.all_units()).collect();
    let u = units.into_iter().find(|u| actor_ext(u).and_then(|e| e.actor().map(|a| a.key.as_str() == unit)).unwrap_or(false))?;
    let named = |i: &ObjRef| actor_ext(i).and_then(|e| e.actor().unwrap().data.borrow().as_ref().map(|d| d.name.as_str() == data)).unwrap_or(false);
    crate::items::items_of(&Value::Obj(u)).into_iter().filter(named).nth(n)
}

/// High Rolling (GA_Renegade19_HighRolling_C) is told again what it was told since its pick: the first target's two draws, then
/// every takedown of its earlier fights, in their stages, with the payments' own draws. The script does its sums
/// (HandleTakedown), so Progress, TimeToNextReward, LeftoverGold, ComponentCooldownTracker and NumComponentsGiven are what they
/// were. The gold and the orbs of those payments were handed out then: they are taken back here. The story is right when the
/// payments took all the given draws, no more, and paid the given Stack; else it is counted as missing.
fn tell(w: &World, sc: &J) {
    for story in sc["carried"]["high_rolling"].as_array().into_iter().flatten() {
        let Some(who) = story["who"].as_str().map(Name::new) else { continue };
        let Some(actor) = w.actors.borrow().iter().find(|a| a.cls == crate::n!("TFTAugment") && a.name == who).cloned() else { continue };
        let Some(s) = asc_of(&actor) else { continue };
        let Some(inst) = instance(&s, crate::n!("GA_Renegade19_HighRolling_C")) else { continue };
        let stack = crate::n!("Stack");
        let recorded = s.value(stack);
        s.set_base(w, stack, 0.0);
        let first: i64 = story["first"].as_array().into_iter().flatten().filter_map(J::as_i64).sum();
        inst.set(crate::n!("TimeToNextReward"), fl(first as f64));
        let draws: Vec<u64> = story["draws"].as_array().into_iter().flatten().filter_map(J::as_u64).collect();
        let n = draws.len();
        // the draws of those fights, outside this fight's audit, and taken though the set-up runs (draw_audit.rs)
        let ks = w.part::<KrandScript>("krand script");
        let key = (who, 1u64);
        let kept = std::mem::replace(&mut *ks.0.borrow_mut(), [(key, (draws, 0usize))].into_iter().collect());
        let (strict, setup, phase, stage) = (w.draw_strict.replace(false), w.replay_setup.replace(false), w.phase.replace(crate::world::PHASE_COMBAT), w.stage.get());
        let grants = w.part::<crate::natives_shop::Grants>("grants");
        let given = grants.0.borrow().len();
        for (i, fight) in story["fights"].as_array().into_iter().flatten().enumerate() {
            w.stage.set(fight[0].as_i64().unwrap_or(stage));
            let mut fallen: HashMap<String, ObjRef> = Default::default();
            for x in fight[1].as_array().into_iter().flatten() {
                let name = x[0].as_str().unwrap_or("");
                // (a stand-in for the fallen: the script asks its id, to count it once a fight, and its place)
                let id = -(1 + (i * 1000 + fallen.len()) as i64);
                let v = fallen.entry(name.into()).or_insert_with(|| {
                    let o = crate::asc::ActorN::new(w, crate::n!("TFTCharacter"), Name::new(name));
                    actor_ext(&o).unwrap().actor().unwrap().actor_id.set(id);
                    o
                });
                w.call(&inst, "HandleTakedown", vec![Value::Obj(v.clone()), fl(x[1].as_f64().unwrap_or(1.0))]);
            }
            // (its OnCombatResolved)
            inst.set(crate::n!("ChampionsKilled"), Value::new_list(Vec::new()));
        }
        w.draw_strict.set(strict);
        w.replay_setup.set(setup);
        w.phase.set(phase);
        w.stage.set(stage);
        grants.0.borrow_mut().truncate(given);
        let used = ks.0.borrow().get(&key).map_or(0, |x| x.1);
        *ks.0.borrow_mut() = kept;
        if used != n || s.value(stack) != recorded {
            w.count_missing(&format!("High Rolling's story: {used} of {n} draws, Stack {} for the case's {recorded}", s.value(stack)));
            s.set_base(w, stack, recorded);
        }
    }
}
