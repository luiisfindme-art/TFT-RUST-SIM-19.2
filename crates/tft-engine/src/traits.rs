//! Traits: what an army's units count towards, and what an active trait does.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::fx::IndexMap;

use crate::asc::{self, *};
use crate::n;
use crate::natives_board::{army_of, evaluate_rule, is_army, keep_live, made_rule, rule, src_of};
use crate::natives_gas::{target_data, TargetData};
use crate::py::*;
use crate::tags as T;
use crate::units::{apply_standing, raw_ability_props, raw_attributes, raw_meta_mods};
use crate::value::*;
use crate::world::{Board, World};

fn actor(o: &ObjRef) -> Option<ExtRef> {
    actor_ext(o)
}

macro_rules! act {
    ($e:expr) => {
        $e.actor().unwrap()
    };
}

fn key(o: &ObjRef) -> usize {
    Rc::as_ptr(o) as usize
}

fn data_of(u: &ObjRef) -> Option<ObjRef> {
    actor(u).and_then(|e| act!(e).data.borrow().clone())
}

/// The unit's data's trait component, as its match has it (the drawn Collab group's champions).
fn trait_component(unit: &ObjRef) -> Option<Value> {
    actor(unit).and_then(|e| {
        let a = act!(e);
        let d = a.data.borrow().clone();
        d.map(|d| a.variation.component(&d, crate::n!("TraitComponent")))
    })
}

/// {trait data: (trait data, amount)} of a unit, in order: its data's entries, then what was added to it.
pub fn contributions(unit: &ObjRef) -> IndexMap<usize, (ObjRef, i64)> {
    let mut out: IndexMap<usize, (ObjRef, i64)> = IndexMap::default();
    if let Some(c) = trait_component(unit) {
        for e in c.get(crate::n!("ContributionEntries")).items() {
            if let Value::Obj(t) = e.get(crate::n!("TraitData")) {
                let amount = match e.get(crate::n!("Amount")) {
                    Value::None => 1,
                    v => v.i(),
                };
                out.insert(key(&t), (t, amount));
            }
        }
    }
    let extra = unit.props().get(&n!("@extra_traits")).cloned();
    if let Some(Value::List(l)) = extra {
        for e in l.borrow().iter() {
            let e = e.items();
            if let Some(Value::Obj(t)) = e.first() {
                let nn = e.get(1).map_or(0, |v| v.i());
                let have = out.get(&key(t)).map_or(0, |x| x.1);
                out.insert(key(t), (t.clone(), have + nn));
            }
        }
    }
    out
}

/// What one unit puts into its traits' counts (member_counts): per trait, its data's amount plus its dynamic amount
/// (@extra_traits) when that is above 0.
fn unit_amounts(unit: &ObjRef) -> IndexMap<usize, (ObjRef, i64)> {
    let mut parts: IndexMap<usize, (ObjRef, i64, i64)> = IndexMap::default();
    if let Some(c) = trait_component(unit) {
        for e in c.get(crate::n!("ContributionEntries")).items() {
            if let Value::Obj(t) = e.get(crate::n!("TraitData")) {
                let amount = match e.get(crate::n!("Amount")) {
                    Value::None => 1,
                    v => v.i(),
                };
                parts.entry(key(&t)).or_insert((t.clone(), 0, 0)).1 = amount;
            }
        }
    }
    for (t, nn) in extra_traits(unit) {
        parts.entry(key(&t)).or_insert((t.clone(), 0, 0)).2 += nn;
    }
    parts.into_iter().map(|(k, (t, data, dynamic))| (k, (t, data + dynamic.max(0)))).collect()
}

/// The (trait data, amount) an actor counts for on top of its data's own (its @extra_traits): a unit's
/// (emblems' effects) or an army's (Phantom Splash).
pub fn extra_traits(o: &ObjRef) -> Vec<(ObjRef, i64)> {
    match o.props().get(&n!("@extra_traits")).cloned() {
        Some(Value::List(l)) => l
            .borrow()
            .iter()
            .filter_map(|e| {
                let e = e.items();
                match e.first() {
                    Some(Value::Obj(t)) => Some((t.clone(), e.get(1).map_or(0, |v| v.i()))),
                    _ => None,
                }
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A unit counts more for a trait from now on (its @extra_traits).
pub fn add_extra_trait(unit: &ObjRef, t: &ObjRef, nn: i64) {
    let got = unit.props().get(&n!("@extra_traits")).cloned();
    let l = match got {
        Some(Value::List(l)) => l,
        _ => {
            let l = Rc::new(std::cell::RefCell::new(Vec::new()));
            unit.set(n!("@extra_traits"), Value::List(l.clone()));
            l
        }
    };
    let mut l = l.borrow_mut();
    for e in l.iter_mut() {
        let items = e.items();
        if let Some(Value::Obj(x)) = items.first() {
            if Rc::ptr_eq(x, t) {
                let have = items.get(1).map_or(0, |v| v.i());
                // an entry the dynamic update made keeps its benefit-only count (update_dynamic_contribution)
                let mut v = vec![Value::Obj(t.clone()), int(have + nn)];
                v.extend(items.get(2).cloned());
                *e = Value::new_list(v);
                return;
            }
        }
    }
    l.push(Value::new_list(vec![Value::Obj(t.clone()), int(nn)]));
}

/// The trait counts a fight set up on its own starts with, when they are given: (army, trait, count).
#[derive(Default)]
struct RecordedCounts(RefCell<Vec<(ObjRef, ObjRef, i64)>>);

/// The army starts at this count (fight_play.rs), whatever the set-up puts on its units: the count holds the
/// planning's contribution effects already (K/DA's, a unit's stars less one), and it can lie below the units' own:
/// one put on the board after the planning is not counted before the next one, if at all.
pub fn count_as_recorded(w: &World, army: &ObjRef, t: &ObjRef, count: i64) {
    let part = w.part::<RecordedCounts>("recorded trait counts");
    let mut list = part.0.borrow_mut();
    list.retain(|e| !(Rc::ptr_eq(&e.0, army) && Rc::ptr_eq(&e.1, t)));
    list.push((army.clone(), t.clone(), count));
}

/// ... held so: the army's own contribution is what its units' lacks to that count, or has too much.
fn hold_recorded(w: &World, army: &ObjRef, members: &[ObjRef], only: Option<&ObjRef>) {
    let part = w.part::<RecordedCounts>("recorded trait counts");
    for (_, t, count) in part.0.borrow().iter().filter(|e| Rc::ptr_eq(&e.0, army) && only.is_none_or(|t| Rc::ptr_eq(t, &e.1))) {
        let own = member_counts(members).get(&key(t)).map_or(0, |x| x.1);
        let given = extra_traits(army).into_iter().find(|x| Rc::ptr_eq(&x.0, t)).map_or(0, |x| x.1);
        if count - own != given {
            add_extra_trait(army, t, count - own - given);
        }
    }
}

/// The given counts that lie below what the units on the board make, a line each (fight_play::SetupNotes).
pub fn counts_below_units(w: &World) -> Vec<String> {
    let part = w.part::<RecordedCounts>("recorded trait counts");
    let list = part.0.borrow();
    let own = |army: &ObjRef, t: &ObjRef| kept_of(w, army).and_then(|k| member_counts(&counting(&k)).get(&key(t)).map(|x| x.1)).unwrap_or(0);
    list.iter().map(|(a, t, n)| (a, t, *n, own(a, t))).filter(|x| x.3 > x.2).map(|(a, t, n, own)| format!("COUNT {} {}: the units make {own}, the given count is {n}", a.name, t.name)).collect()
}

/// TFTTraitSubsystem::UpdateDynamicTraitContribution(actor, trait, delta, benefit only, visibility) on the actor's
/// own list of extra traits (@extra_traits). An invalid or pooled actor or no trait: nothing. The amount takes the
/// delta; the benefit-only count takes 0 when the delta is not 0, else +1 with the benefit-only flag and -1 without.
/// An entry of the trait: both numbers take their deltas, and when both are below 1 the entry is removed; no entry:
/// one is made only when a delta is above 0, each number from max(delta, 0). So an amount never goes below 0 and a
/// decrease with no entry does nothing. The benefit-only count keeps the entry alive and never reaches the army's
/// count.
pub fn update_dynamic_contribution(w: &World, unit: &ObjRef, t: &ObjRef, delta: i64, benefit_only: bool) {
    if !alive(unit) {
        return;
    }
    let benefit = if delta != 0 { 0 } else if benefit_only { 1 } else { -1 };
    let got = unit.props().get(&n!("@extra_traits")).cloned();
    let l = match got {
        Some(Value::List(l)) => l,
        _ => {
            let l = Rc::new(std::cell::RefCell::new(Vec::new()));
            unit.set(n!("@extra_traits"), Value::List(l.clone()));
            l
        }
    };
    {
        let mut l = l.borrow_mut();
        let at = l.iter().position(|e| matches!(e.items().first(), Some(Value::Obj(x)) if Rc::ptr_eq(x, t)));
        match at {
        Some(i) => {
            let items = l[i].items();
            let amount = items.get(1).map_or(0, |v| v.i()) + delta;
            let ben = items.get(2).map_or(0, |v| v.i()) + benefit;
            if amount < 1 && ben < 1 {
                l.remove(i);
            } else {
                l[i] = Value::new_list(vec![Value::Obj(t.clone()), int(amount), int(ben)]);
            }
        }
        None if delta > 0 || benefit > 0 => l.push(Value::new_list(vec![Value::Obj(t.clone()), int(delta.max(0)), int(benefit.max(0))])),
        None => {}
        }
    }
    // with an amount (not a benefit-only step) the army is told: a unit it counts, or the army itself: that trait is
    // counted again at once, in a fight as in the planning; for any other actor (one on the bench) nothing
    if delta == 0 || trait_armies(w).entries.borrow().is_empty() {
        return;
    }
    let army = if is_army(unit) { Some(unit.clone()) } else { army_of(w, unit) };
    if let Some((army, kept)) = army.and_then(|a| kept_of(w, &a).map(|k| (a, k))) {
        let counted = Rc::ptr_eq(&army, unit) || kept.listed.borrow().iter().any(|x| Rc::ptr_eq(x, unit));
        if counted {
            if w.replay_setup.get() {
                hold_recorded(w, &army, &counting(&kept), Some(t));
            }
            kept.named.borrow_mut().retain(|x| !(Rc::ptr_eq(&x.0, unit) && Rc::ptr_eq(&x.1, t)));
            recount(w, &kept, &army, t);
        }
    }
}

/// TFTTraitSubsystem::GetDynamicTraitContribution(actor, trait): an invalid or pooled actor or no trait: 0; else the
/// amount of the actor's first entry for the trait, 0 when it has none.
pub fn dynamic_contribution(unit: &ObjRef, t: &ObjRef) -> i64 {
    if !alive(unit) {
        return 0;
    }
    extra_traits(unit).into_iter().find(|(x, _)| Rc::ptr_eq(x, t)).map_or(0, |(_, nn)| nn)
}

fn alive(o: &ObjRef) -> bool {
    is_actor(o) && actor_ext(o).map_or(false, |e| !e.actor().unwrap().destroyed.get()) && !crate::natives_more::pooled(o)
}

/// ActorHasTrait with benefit-only entries included, as every rule and count asks but two.
pub fn has_trait(w: &World, unit: &Value, t: &Value) -> bool {
    match (unit.as_obj().filter(|o| is_actor(o)), t) {
        (Some(u), Value::Obj(x)) => contributions(u).contains_key(&key(x)) || has_trait_itself(w, unit, t),
        _ => false,
    }
}

/// ActorHasTrait without them (the script call's default): an entry of its data, whatever its amount; a dynamic
/// amount above 0; last, the army's own list of the units it counts, which took a benefit-only entry in as the unit
/// joined and keeps it until its amount changes.
pub fn has_trait_itself(w: &World, unit: &Value, t: &Value) -> bool {
    let (Some(u), Value::Obj(t)) = (unit.as_obj().filter(|o| alive(o)), t) else { return false };
    let named = || army_of(w, u).and_then(|a| kept_of(w, &a)).is_some_and(|k| k.named.borrow().iter().any(|x| Rc::ptr_eq(&x.0, u) && Rc::ptr_eq(&x.1, t)));
    data_traits(u).iter().any(|x| Rc::ptr_eq(x, t)) || dynamic_contribution(u, t) > 0 || named()
}

pub fn traits_of(board: &Rc<Board>, team: i64) -> IndexMap<usize, ObjRef> {
    board.traits.borrow().get(&team).cloned().unwrap_or_default()
}

/// The trait data's own tiers.
pub fn tiers_of(t: &ObjRef) -> Vec<Value> {
    t.get_n(crate::n!("TiersComponent")).get(crate::n!("Tiers")).items()
}

/// The trait's tiers in the world's match (Ocean Song's are the drawn pair's).
pub fn tiers_in(w: &World, t: &ObjRef) -> Vec<Value> {
    crate::variation::of(w).component(t, crate::n!("TiersComponent")).get(crate::n!("Tiers")).items()
}

/// The match's Ocean Song variation. DA_OceanSong19's own TiersComponent is a placeholder (one tier, Threshold
/// 0..300, no effects); at the match's start one of nine variations is put over it, one for each pair of instruments:
/// tier 3 summons the first instrument and applies the pair's music effect, tier 5 summons the second, tier 7 has the
/// effect of seven pieces. A match draws it at its start (variation.rs). For a fight set up on its own it is given
/// here: the pair by its data's name or by its music effect; None keeps the placeholder and level_unlocked's 3 / 5 /
/// 7.
/// `collab`: the champions with Collab's effect, which name the drawn group (variation::collab_group). The rows
/// found.
pub fn set_record_variation(w: &World, name: Option<&str>, collab: &[&str]) -> Vec<tft_match::Name> {
    let row = name.and_then(|n| if n.starts_with("GE_") { crate::variation::row_with_effect(w, n) } else { Some(tft_match::Name::new(n)) });
    let rows: Vec<_> = row.into_iter().chain(crate::variation::collab_group(w, collab)).collect();
    crate::variation::set(w, &rows);
    rows
}

pub const TRAIT_NUMBERS: [&str; 9] = ["Stack", "Stack2", "Stack3", "Stack4", "Stack5", "Stack6", "Stack7", "Stack8", "Stack9"];

/// The counts at which the trait gains a tier: its tiers' Thresholds, rising, each once. A trait's alternative tiers
/// (Pentakill and Heartsteel's 7 with and without the prismatic quest, True Damage's two sides) repeat a count: it is
/// one breakpoint.
pub fn breakpoints(w: &World, t: &ObjRef) -> Vec<i64> {
    let mut v: Vec<i64> = tiers_in(w, t).iter().map(|x| x.get(crate::n!("Threshold")).i()).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// The trait's level with no unlock filter read: level_unlocked's rule (the last tier whose Threshold ..= ThresholdMax
/// holds the count, 1-based).
pub fn level_for(w: &World, t: &ObjRef, count: i64) -> i64 {
    tiers_in(w, t).iter().enumerate().filter(|(_, x)| in_tier(x, count)).map(|(i, _)| i as i64 + 1).last().unwrap_or(0)
}

/// Threshold <= count <= ThresholdMax.
fn in_tier(tier: &Value, count: i64) -> bool {
    tier.get(crate::n!("Threshold")).i() <= count && count <= tier.get(crate::n!("ThresholdMax")).i()
}

/// A trait tier's gate (UnlockDataTableFilter): none: open; else what its filter class says of the army
/// (army_filters.rs). Five traits have gates, always a script: Heartsteel's and Pentakill's two 7-unit tiers (quest
/// not completed / completed), Ionic Spark's 10 (completed), K/DA's 21 (the army's own quest entry; a ghost army has
/// a copy of its source's: ghost_takes_traits), True Damage's six (its side, and the quest). The answers are asked
/// again at each count or level change, at the trait actor's making and at ForceUpdateTraitUnlockStateForArmy
/// (unlock_state, unlock_refresh).
pub fn tier_unlocked(w: &World, tier: &Value, army: Option<&ObjRef>) -> bool {
    crate::army_filters::opens_tier(w, &tier.get(crate::n!("UnlockDataTableFilter")), army)
}

/// One army's prismatic quest of one trait: the current subquest, the subquests, and whether it is completed.
pub struct PrismaticQuest {
    army: ObjRef,
    t: ObjRef,
    current: Cell<i64>,
    completed: Cell<bool>,
    /// (quest data, its SubquestUponCompletionAbility, bCompleteImmediately, bRunInParallel, claimed, done)
    subs: RefCell<Vec<(ObjRef, Value, bool, bool, bool, bool)>>,
}

#[derive(Default)]
pub struct PrismaticQuests(pub RefCell<Vec<Rc<PrismaticQuest>>>);

/// ForceUpdateTraitUnlockStateForArmy(army, trait): the trait's gates asked again for the army; when the result
/// differs from the stored one it is stored and the trait's count and level are worked out again at once. It covers
/// what a board change does not: it is called by the five quest items, True Damage's side manager and the quest's
/// completion.
pub fn force_unlock_update(w: &World, army: &ObjRef, t: &ObjRef) {
    if let Some(kept) = kept_of(w, army) {
        let a = kept.actors.borrow().get(&t.name).cloned();
        if let Some(a) = a {
            unlock_refresh(w, &kept, army, &a);
        }
    }
}

/// The army owns the trait's prismatic quest (IsTraitPrismaticQuestOwnedForArmy answers yes), not completed unless it
/// was: for a fight whose units show a quest that is owned (fight_play PRISMATIC_SIGNS).
pub fn prismatic_owned(army: &ObjRef, t: &ObjRef) {
    let have = army.props().get(&n!("@prismatic_quests")).and_then(|v| v.as_struct().map(|s| s.borrow().contains_key(&t.name))).unwrap_or(false);
    if !have {
        prismatic_mark(army, t, false);
    }
}

/// The gates of the trait tiers that ask a prismatic quest completed, and the one that asks it owned (K/DA's 21), by
/// the class of their script. Heartsteel, Pentakill and True Damage have two tiers at one count, told apart by the
/// gate alone.
pub const QUEST_COMPLETED: [&str; 3] =
    ["DF_PrismaticQuest_TraitPrismaticQuestComplete_C", "DF_TrueDamage19_PrismaticQuestCompletedAndIsWinSide_C", "DF_TrueDamage19_PrismaticQuestCompletedAndIsLossSide_C"];
pub const QUEST_OWNED: &str = "DF_PrismaticQuest_TraitPrismaticQuestObtained_C";

/// A fight set up on its own has the trait at this level at its start: where that tier's gate asks the army's
/// prismatic quest, the army has it so; and where it asks True Damage's loss side (levels 4 to 6), its trait stands
/// on that side, not on the data's own, the win side. Before the traits are set up.
pub fn recorded_level(w: &World, army: &ObjRef, t: &ObjRef, level: i64) {
    let tiers = tiers_in(w, t);
    let Some(tier) = usize::try_from(level - 1).ok().and_then(|i| tiers.get(i)) else { return };
    let gate = tier.get(n!("UnlockDataTableFilter")).get(n!("FilterScript"));
    let Some(gate) = gate.as_obj().map(|o| o.cls) else { return };
    if gate.as_str().ends_with("IsLossSide_C") {
        army.set(n!("@loss_side"), Value::Bool(true));
    }
    if QUEST_COMPLETED.contains(&gate.as_str()) {
        prismatic_mark(army, t, true);
    } else if gate.as_str() == QUEST_OWNED {
        prismatic_owned(army, t);
    }
}

fn prismatic_mark(army: &ObjRef, t: &ObjRef, completed: bool) {
    let mut m = army.props().get(&n!("@prismatic_quests")).and_then(|v| v.as_struct().map(|s| s.borrow().clone())).unwrap_or_default();
    m.insert(t.name, Value::Bool(completed));
    army.set(n!("@prismatic_quests"), Value::new_struct(m));
}

/// ActivatePrismaticQuest: a trait data with a prismatic quest and none started for the army: its subquests listed,
/// the current one the first that does not run in parallel, and the quest subsystem asked to activate the current one
/// and every parallel one, in order.
pub fn prismatic_activate(w: &World, army: &ObjRef, t: &ObjRef) {
    let comp = crate::variation::of(w).component(t, n!("PrismaticQuestComponent"));
    if !comp.get(n!("bHasPrismaticQuest")).truthy() {
        return;
    }
    let part = w.part::<PrismaticQuests>("prismatic quests");
    if part.0.borrow().iter().any(|q| Rc::ptr_eq(&q.army, army) && Rc::ptr_eq(&q.t, t)) {
        return;
    }
    let mut subs = Vec::new();
    for e in comp.get(n!("PrismaticQuestInfo")).get(n!("Subquests")).items() {
        let Some(d) = crate::tables::loaded(w, &e.get(n!("QuestData"))) else { continue };
        subs.push((d, e.get(n!("SubquestUponCompletionAbility")), e.get(n!("bCompleteImmediately")).truthy(), e.get(n!("bRunInParallel")).truthy(), false, false));
    }
    // the quests' completion is heard before they are activated
    crate::quests::bind_prismatic(w, army);
    let current = subs.iter().position(|x| !x.3).map_or(-1, |i| i as i64);
    let q = Rc::new(PrismaticQuest { army: army.clone(), t: t.clone(), current: Cell::new(current), completed: Cell::new(false), subs: RefCell::new(subs) });
    part.0.borrow_mut().push(q.clone());
    prismatic_mark(army, t, false);
    let list: Vec<(usize, ObjRef, bool)> = q.subs.borrow().iter().enumerate().map(|(i, x)| (i, x.0.clone(), x.3)).collect();
    for (i, d, parallel) in list {
        if i as i64 == current || parallel {
            crate::quests::activate(w, Some(army), &d);
        }
    }
}

/// Staging: the army's prismatic quest of this trait, activated, and `done`: every subquest done and claimed, as the quest
/// subsystem's completions would have it (prismatic_quest_completed, prismatic_claim, prismatic_advance), the quests' ends with them.
pub fn prismatic_stage(w: &World, army: &ObjRef, t: &ObjRef, done: bool) {
    prismatic_activate(w, army, t);
    let q = w.part::<PrismaticQuests>("prismatic quests").0.borrow().iter().find(|q| Rc::ptr_eq(&q.army, army) && Rc::ptr_eq(&q.t, t)).cloned();
    let Some(q) = q.filter(|_| done) else { return };
    for _ in 0..8 {
        let next = q.subs.borrow().iter().position(|x| !x.4);
        let Some(i) = next else { break };
        q.subs.borrow_mut()[i].5 = true;
        let d = q.subs.borrow()[i].0.clone();
        crate::quests::end(w, Some(army), &d);
        prismatic_claim(w, &q, i);
        prismatic_advance(w, &q);
    }
}

/// How the army's prismatic quest of a trait stands: None not begun, false under way, true done.
pub fn prismatic_state(army: &ObjRef, t: Name) -> Option<bool> {
    army.props().get(&n!("@prismatic_quests")).and_then(|v| v.as_struct().and_then(|s| s.borrow().get(&t).map(|v| v.truthy())))
}

/// The claim: the subquest claimed and its SubquestUponCompletionAbility run: a spec at level 1, source the army,
/// given to the army's ability system; tried once unless its instance is already active.
fn prismatic_claim(w: &World, q: &PrismaticQuest, i: usize) {
    let ability = {
        let mut subs = q.subs.borrow_mut();
        subs[i].4 = true;
        subs[i].1.clone()
    };
    if let (Some(nm), Some(asc)) = (crate::units::ability_name(&ability), asc_of(&q.army)) {
        let params = crate::asc::reference_params(w, &ability);
        if let Some(spec) = asc.give_ability(w, nm, 1, Some(params), Some(q.army.clone())) {
            if !spec.instances.borrow().iter().any(|i| ability_of(i).is_some_and(|x| x.active.get())) {
                asc.try_activate(w, &spec, None);
            }
        }
    }
}

/// The advance, when the quest is not completed: the first subquest that is not parallel and not claimed is activated
/// when it comes after the current one (it becomes the current); when every subquest is claimed, the quest is
/// completed and the army's trait unlock state worked out again (here the level reads the state when next worked
/// out).
fn prismatic_advance(w: &World, q: &PrismaticQuest) {
    if q.completed.get() {
        return;
    }
    let next = q.subs.borrow().iter().position(|x| !x.3 && !x.4);
    if let Some(i) = next {
        if q.current.get() < i as i64 {
            let d = q.subs.borrow()[i].0.clone();
            crate::quests::activate(w, Some(&q.army), &d);
            q.current.set(i as i64);
            return;
        }
    }
    if q.subs.borrow().iter().all(|x| x.4) {
        q.completed.set(true);
        prismatic_mark(&q.army, &q.t, true);
        force_unlock_update(w, &q.army, &q.t);
    }
}

/// A quest is completed: the army's subquest of that quest data, neither claimed nor done, is done; claimed and
/// advanced at once when bCompleteImmediately.
pub fn prismatic_quest_completed(w: &World, army: &ObjRef, data: &ObjRef) {
    let qs: Vec<Rc<PrismaticQuest>> = w.part::<PrismaticQuests>("prismatic quests").0.borrow().iter().filter(|q| Rc::ptr_eq(&q.army, army)).cloned().collect();
    for q in qs {
        let hit = q.subs.borrow().iter().position(|x| Rc::ptr_eq(&x.0, data) && !x.4 && !x.5);
        if let Some(i) = hit {
            q.subs.borrow_mut()[i].5 = true;
            if q.subs.borrow()[i].2 {
                prismatic_claim(w, &q, i);
                prismatic_advance(w, &q);
            }
            return;
        }
    }
}

/// At the start of phase 4, every army's quest not completed: each done subquest claimed; if any was, the quest
/// advanced. It comes after the phase-limited effects, the shops, the encounter and the combat, and before the
/// armies.
fn prismatic_phase_four(w: &World) {
    let qs: Vec<Rc<PrismaticQuest>> = w.part::<PrismaticQuests>("prismatic quests").0.borrow().clone();
    for q in qs {
        if q.completed.get() {
            continue;
        }
        let done: Vec<usize> = q.subs.borrow().iter().enumerate().filter(|(_, x)| x.5 && !x.4).map(|(i, _)| i).collect();
        for &i in &done {
            prismatic_claim(w, &q, i);
        }
        if !done.is_empty() {
            prismatic_advance(w, &q);
        }
    }
}

/// The trait's level with the tiers' unlock filters: every tier is looked at, none ending the walk; the level is the
/// last tier i (+1) with Threshold <= count <= ThresholdMax that is unlocked for the army. So a locked tier is
/// skipped, not a stop: Pentakill [3-4, 5-6, 7 quest not done, 7 quest done] is 3 at 7 before the quest and 4 after;
/// True Damage's Side A tiers (3, 4, 5) give levels 4 to 6, its Side B tiers 1 to 3.
pub fn level_unlocked(w: &World, t: &ObjRef, count: i64, army: Option<&ObjRef>) -> i64 {
    let tiers = tiers_in(w, t);
    // A fight with no given instrument pair has only DA_OceanSong19's own placeholder tier (0..300): all nine pairs a
    // match draws from (variation.rs) have the thresholds 3 / 5 / 7, so the level is known without the pair.
    if tiers.len() == 1
        && tiers[0].get(crate::n!("Threshold")).i() == 0
        && t.path.is_some_and(|p| p.as_str().ends_with(".DA_OceanSong19"))
    {
        return if count >= 7 { 3 } else if count >= 5 { 2 } else if count >= 3 { 1 } else { 0 };
    }
    let mut level = 0;
    for (i, tier) in tiers.iter().enumerate() {
        if in_tier(tier, count) && tier_unlocked(w, tier, army) {
            level = i as i64 + 1;
        }
    }
    level
}

/// A fight's given trait numbers by team: {trait data name: {Stack: value, "b.Stack": base, ...}}.
#[derive(Default)]
pub struct TraitNumbers(pub std::cell::RefCell<std::collections::HashMap<i64, serde_json::Value>>);

/// A match's trait numbers between fights. An army has one trait actor per trait for the whole match, and what it
/// gathers stays on it (Stack to Stack9: Fae's Stack, its fairies in Stack2, the next threshold in Stack3). A fight's
/// trait actors are made anew (engine_match.rs): they start from the army world's kept actors' numbers (numbers_of,
/// read by setup_traits) and hand theirs back after the fight (keep_numbers).
pub fn numbers_of(kept: &KeptTraits) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for (name, a) in kept.actors.borrow().iter() {
        let Some(e) = a.ext_ref() else { continue };
        let Some(x) = e.actor() else { continue };
        let mut o = serde_json::Map::new();
        for nm in TRAIT_NUMBERS {
            let n = Name::new(nm);
            if x.asc.has_attr(n) {
                o.insert(nm.to_string(), serde_json::json!(x.asc.value(n)));
                o.insert(format!("b.{nm}"), serde_json::json!(x.asc.base(n)));
            }
        }
        out.insert(name.as_str().to_string(), serde_json::Value::Object(o));
    }
    serde_json::Value::Object(out)
}

/// The fight's trait numbers back onto the army world's kept trait actors (numbers_of), written into the attribute
/// table without telling anyone: the army world's own copies of the trait abilities listen to these (Fae's Stack
/// listener would count a fairy the fight counted already).
pub fn keep_numbers(kept: &KeptTraits, fight: &IndexMap<usize, ObjRef>) {
    let list = numbers_kept(kept, fight);
    put_numbers(kept, &list);
}

/// What keep_numbers writes: (trait, number, base, value) for each kept trait actor the fight's trait has a number of
/// (EngineFight::last_traits: how many a round's fights wrote, env.rs fight_writes).
pub fn numbers_kept(kept: &KeptTraits, fight: &IndexMap<usize, ObjRef>) -> Vec<(Name, Name, f64, f64)> {
    let held = kept.actors.borrow();
    let mut out = Vec::new();
    for a in fight.values() {
        let Some(e) = a.ext_ref() else { continue };
        let Some(x) = e.actor() else { continue };
        let Some(name) = x.data.borrow().as_ref().map(|d| d.name) else { continue };
        let Some(k) = held.get(&name) else { continue };
        let Some(ke) = k.ext_ref() else { continue };
        let Some(kx) = ke.actor() else { continue };
        for nm in TRAIT_NUMBERS {
            let n = Name::new(nm);
            if x.asc.has_attr(n) && kx.asc.has_attr(n) {
                out.push((name, n, x.asc.base(n), x.asc.value(n)));
            }
        }
    }
    out
}

/// The numbers onto the kept trait actors (keep_numbers).
pub fn put_numbers(kept: &KeptTraits, list: &[(Name, Name, f64, f64)]) {
    let held = kept.actors.borrow();
    for (name, n, b, v) in list {
        let Some(k) = held.get(name) else { continue };
        let Some(ke) = k.ext_ref() else { continue };
        let Some(kx) = ke.actor() else { continue };
        kx.asc.attrs.borrow_mut().insert(*n, [*b, *v]);
    }
}

/// One registered target effect of a kept trait: the trait, tier, effect, the count range it holds for, the
/// registration, kept in the order the notes were made.
struct Note {
    a: usize,
    /// the tier's place in the trait's list, INNATE for the trait's innate list
    tier: i64,
    effect: usize,
    lo: i64,
    hi: i64,
    /// target_effects.rs' registration (0 while it is being made)
    id: i64,
}

const INNATE: i64 = -1;

/// An army's traits: the units it counts, the trait actors by trait name in the order they were made, the target
/// effects their counts registered. A player's army world keeps one for the whole match, a fight's other armies
/// (those of a fight set up on its own, a ghost, monsters) one for the fight. A handle: its copies are the same entry
/// (kept_of finds it by the army).
#[derive(Default, Clone)]
pub struct KeptTraits(Rc<KeptState>);

impl std::ops::Deref for KeptTraits {
    type Target = KeptState;
    fn deref(&self) -> &KeptState {
        &self.0
    }
}

#[derive(Default)]
pub struct KeptState {
    /// the units counted: one that enters the army's board joins at the end, one that leaves the board goes; a death
    /// in a fight touches nothing
    listed: std::cell::RefCell<Vec<ObjRef>>,
    /// the benefit-only traits a unit had as it joined (has_trait_itself), which the units' dynamic amounts do not
    /// show
    named: std::cell::RefCell<Vec<(ObjRef, ObjRef)>>,
    /// what listens for the trait tags of each unit counted
    watched: std::cell::RefCell<Vec<(ObjRef, T::TagEvent)>>,
    /// a fight's own entry: its registrations end with the fight (target_effects::register_trait)
    fight: Cell<bool>,
    pub actors: std::cell::RefCell<IndexMap<Name, ObjRef>>,
    /// the army's registered trait effects (Note)
    notes: std::cell::RefCell<Vec<Note>>,
    /// The effects stand off for now (lift_traits): a player with no fight board while the world is in the combat phase.
    lifted: Cell<bool>,
    /// the trait actors that have the abilities of their trait's data (give_trait_abilities: once each). What else stands in an actor's
    /// list says nothing of it: a tier's effect may have granted it one already
    given: std::cell::RefCell<std::collections::HashSet<usize>>,
    /// the trait actors whose trait ever had a count (only those have effects registered, the innate ones too)
    counted: std::cell::RefCell<std::collections::HashSet<usize>>,
    /// the unlock state last worked out, one flag a tier, of each trait that has unlock filters (made with the
    /// trait's actor)
    unlocks: std::cell::RefCell<IndexMap<usize, Vec<bool>>>,
    /// A kept trait actor's initialisation effects (its data's own Effects, its Calculations and MetaAttributes): the
    /// handles. They stay on from one setup to the next and take each new level where they stand.
    standing: std::cell::RefCell<IndexMap<usize, Vec<i64>>>,
}

impl KeptTraits {
    /// A unit joins the army's list: its dynamic traits are named there, and its tags are heard from now on:
    /// Trait.DoNotContribute coming or going has every trait of the unit counted again, Trait.HasAll the count's step
    /// taken again, with the same numbers, for every trait of the army that has a count or a level and not that tag
    /// in its own data. (Only clones get the first, whose data counts once anyway; none has the second.)
    fn join(&self, army: &ObjRef, u: &ObjRef) {
        let only: Vec<ObjRef> = extra_traits(u).into_iter().filter(|x| x.1 < 1).map(|x| x.0).collect();
        self.named.borrow_mut().extend(only.into_iter().map(|t| (u.clone(), t)));
        let Some(s) = asc::asc_of(u) else { return };
        let (kept, army, unit) = (Rc::downgrade(&self.0), Rc::downgrade(army), Rc::downgrade(u));
        let heard: T::TagEvent = Rc::new(move |w: &World, tag: Name, _| {
            let (Some(kept), Some(army), Some(u)) = (kept.upgrade().map(KeptTraits), army.upgrade(), unit.upgrade()) else { return };
            if tag == n!("Trait.HasAll") {
                let all: Vec<ObjRef> = kept.actors.borrow().values().cloned().collect();
                for a in all {
                    let has = |t: &ObjRef| T::names(&t.get_n(n!("GameplayTagsComponent")).get(n!("Tags"))).contains(&tag);
                    let count = a.get_n(n!("TraitCount")).i();
                    if (count > 0 || level_of(&a) > 0.0) && !data_of(&a).is_some_and(|t| has(&t)) {
                        if !kept.lifted.get() {
                            sync_target_effects(w, &kept, &army, &a);
                        }
                        trait_level_set(w, &a, level_of(&a) as i64);
                        let every: Vec<ObjRef> = kept.actors.borrow().values().cloned().collect();
                        for x in every {
                            unlock_refresh(w, &kept, &army, &x);
                        }
                    }
                }
                return;
            }
            let dynamic = extra_traits(&u).into_iter().map(|x| x.0);
            let mut seen: IndexMap<usize, ObjRef> = IndexMap::default();
            for t in data_traits(&u).into_iter().chain(dynamic) {
                seen.entry(key(&t)).or_insert(t);
            }
            for t in seen.into_values() {
                recount(w, &kept, &army, &t);
            }
        });
        for tag in [n!("Trait.DoNotContribute"), n!("Trait.HasAll")] {
            s.tags.listen(tag, T::TagKind::NewOrRemoved, &heard);
        }
        self.watched.borrow_mut().push((u.clone(), heard));
    }

    /// It leaves the list.
    fn leave(&self, u: &ObjRef) {
        self.named.borrow_mut().retain(|x| !Rc::ptr_eq(&x.0, u));
        let mut gone = Vec::new();
        self.watched.borrow_mut().retain(|x| {
            let its = Rc::ptr_eq(&x.0, u);
            if its {
                gone.push(x.1.clone());
            }
            !its
        });
        if let Some(s) = asc::asc_of(u) {
            for (tag, f) in gone.iter().flat_map(|f| [(n!("Trait.DoNotContribute"), f), (n!("Trait.HasAll"), f)]) {
                s.tags.unlisten(tag, T::TagKind::NewOrRemoved, f);
            }
        }
    }

    /// The effect is noted first and made after, so that a recount it sets off finds the note; when that took the
    /// note off again, the new registration goes at once; one that was not made leaves no note.
    #[allow(clippy::too_many_arguments)]
    fn register(&self, w: &World, army: &ObjRef, a: &ObjRef, tier: i64, effect: usize, lo: i64, hi: i64, te: &Value) {
        let me = key(a);
        let mine = |n: &Note| n.a == me && n.tier == tier && n.effect == effect;
        if self.notes.borrow().iter().any(mine) {
            return;
        }
        self.notes.borrow_mut().push(Note { a: me, tier, effect, lo, hi, id: 0 });
        let id = if self.fight.get() {
            crate::target_effects::register_trait(w, a, te)
        } else {
            crate::target_effects::register_data(w, &Value::Obj(army.clone()), &Value::Obj(a.clone()), te)
        };
        let at = self.notes.borrow().iter().position(mine);
        match at {
            Some(i) if id == 0 => {
                self.notes.borrow_mut().remove(i);
            }
            Some(i) => self.notes.borrow_mut()[i].id = id,
            None if id != 0 => crate::target_effects::remove(w, id),
            None => {}
        }
    }

    /// The handles of all target effects its traits' data have registered.
    pub(crate) fn of_data(&self) -> std::collections::HashSet<i64> {
        self.notes.borrow().iter().map(|n| n.id).collect()
    }

    /// The handles of the registered target effects of a trait.
    pub fn registered(&self, t: Name) -> Vec<i64> {
        let Some(a) = self.actors.borrow().get(&t).map(key) else { return Vec::new() };
        self.notes.borrow().iter().filter(|n| n.a == a).map(|n| n.id).collect()
    }
}

/// Every army's trait entry in this world, by the army (KeptTraits), and the trait subsystem's handler of the board event.
#[derive(Default)]
pub struct TraitArmies {
    entries: RefCell<Vec<(ObjRef, KeptTraits)>>,
    bound: Cell<bool>,
}

fn trait_armies(w: &World) -> Rc<TraitArmies> {
    w.part::<TraitArmies>("trait armies")
}

/// The army's trait entry.
pub fn kept_of(w: &World, army: &ObjRef) -> Option<KeptTraits> {
    trait_armies(w).entries.borrow().iter().find(|(a, _)| Rc::ptr_eq(a, army)).map(|(_, k)| k.clone())
}

/// The army's traits are counted from now on. The first one binds the trait counting to the board-changed event:
/// bound before any script's task, so in this event (the last bound first) it runs after all of them: the scripts
/// still see the old counts.
pub fn keep_traits(w: &World, army: &ObjRef, kept: &KeptTraits) {
    let part = trait_armies(w);
    if !part.bound.replace(true) {
        use crate::army_events as AE;
        AE::listen(w, AE::BOARD_CHANGED, Rc::new(|w: &World, a: &[Value]| {
            if let Some((army, kept)) = arg(a, 0).as_obj().and_then(|army| kept_of(w, army).map(|k| (army.clone(), k))) {
                // (one that enters over the team size does not count: the third argument)
                let entering = arg(a, 1).as_obj().filter(|_| !arg(a, 2).truthy()).cloned();
                board_changed(w, &kept, &army, entering.as_ref(), arg(a, 3).as_obj());
            }
        }));
    }
    let mut l = part.entries.borrow_mut();
    match l.iter_mut().find(|(a, _)| Rc::ptr_eq(a, army)) {
        Some(e) => e.1 = kept.clone(),
        None => l.push((army.clone(), kept.clone())),
    }
}

/// A fight's own entries go with its fight (target_effects::clear_fight_regs takes their effects).
pub(crate) fn drop_fight_entries(w: &World) {
    trait_armies(w).entries.borrow_mut().retain(|(_, k)| !k.fight.get());
}

/// The army's board changed: the unit that leaves goes out of the army's count and the one that enters joins it; the
/// traits touched make one set in the order they are added: the leaving unit's (its dynamic contributions from the
/// last to the first, then its data's), then the entering one's (dynamic, then data's); each is counted again once.
pub fn board_changed(w: &World, kept: &KeptTraits, army: &ObjRef, entering: Option<&ObjRef>, leaving: Option<&ObjRef>) {
    let mut touched: IndexMap<usize, ObjRef> = IndexMap::default();
    let mut touch = |u: &ObjRef, back: bool| {
        let mut dynamic: Vec<ObjRef> = extra_traits(u).into_iter().map(|(t, _)| t).collect();
        if back {
            dynamic.reverse();
        }
        for t in dynamic.into_iter().chain(data_traits(u)) {
            touched.entry(key(&t)).or_insert(t);
        }
    };
    if let Some(u) = leaving {
        let had = kept.listed.borrow().len();
        kept.listed.borrow_mut().retain(|x| !Rc::ptr_eq(x, u));
        if kept.listed.borrow().len() < had {
            kept.leave(u);
            touch(u, true);
        }
    }
    if let Some(u) = entering.filter(|u| !kept.listed.borrow().iter().any(|x| Rc::ptr_eq(x, u))) {
        kept.listed.borrow_mut().push(u.clone());
        kept.join(army, u);
        touch(u, false);
    }
    for t in touched.into_values() {
        recount(w, kept, army, &t);
    }
}

/// A unit of the army came over the team size or is within it again: it leaves the count, or joins it when it is not
/// in it.
pub fn overflow_changed(w: &World, kept: &KeptTraits, army: &ObjRef, u: &ObjRef, over: bool) {
    match over {
        true => board_changed(w, kept, army, None, Some(u)),
        false => board_changed(w, kept, army, Some(u), None),
    }
}

/// Another data is on top of the unit's stack: when its army counts it (the fallen of a fight too; not one on the
/// bench, off the grid or over the team size), the traits of the new data in its order, then those of the old one
/// that the new has not, are each counted again: the new form's goes up before the old one's goes down. What hangs on
/// the actor itself (emblems, K/DA's stars) is not asked.
pub fn data_pushed(w: &World, u: &ObjRef, old: Option<&ObjRef>) {
    if !alive(u) {
        return;
    }
    let Some((army, kept)) = army_of(w, u).and_then(|a| kept_of(w, &a).map(|k| (a, k))) else { return };
    if !kept.listed.borrow().iter().any(|x| Rc::ptr_eq(x, u)) {
        return;
    }
    let was = old.and_then(|d| actor(u).map(|e| act!(e).variation.component(d, crate::n!("TraitComponent"))));
    let mut touched: IndexMap<usize, ObjRef> = IndexMap::default();
    for t in data_traits(u).into_iter().chain(was.iter().flat_map(listed_traits)) {
        touched.entry(key(&t)).or_insert(t);
    }
    for t in touched.into_values() {
        if w.replay_setup.get() {
            hold_recorded(w, &army, &counting(&kept), Some(&t));
        }
        recount(w, &kept, &army, &t);
    }
}

/// The traits a unit's data contributes to, in its order.
fn data_traits(u: &ObjRef) -> Vec<ObjRef> {
    trait_component(u).as_ref().map(listed_traits).unwrap_or_default()
}

fn listed_traits(component: &Value) -> Vec<ObjRef> {
    component.get(crate::n!("ContributionEntries")).items().iter().filter_map(|e| e.get(crate::n!("TraitData")).as_obj().cloned()).collect()
}

/// The count of one trait for an army: every unit of the army's own list, the fallen ones too, without
/// Trait.DoNotContribute, and the army's own contributions; no actor and a count of 0: nothing.
fn recount(w: &World, kept: &KeptTraits, army: &ObjRef, t: &ObjRef) {
    let count = team_counts(&counting(kept), Some(army)).get(&key(t)).map_or(0, |x| x.1);
    let known = kept.actors.borrow().get(&t.name).cloned();
    let a = match known {
        Some(a) => a,
        None if count == 0 => return,
        None => {
            let Some(e) = actor(army) else { return };
            let Some(board) = act!(e).board() else { return };
            make_kept(w, &board, act!(e).team.get(), army, kept, t)
        }
    };
    set_count(w, kept, army, &a, count);
}

fn counting(kept: &KeptTraits) -> Vec<ObjRef> {
    kept.listed.borrow().iter().filter(|u| alive(u) && contributes(u)).cloned().collect()
}

fn contributes(u: &ObjRef) -> bool {
    !asc::asc_of(u).map_or(false, |s| s.tags.has(n!("Trait.DoNotContribute")))
}

/// A trait's tiers as their target effects read them: (place in the list, the tier, Threshold, ThresholdMax).
fn effect_tiers(w: &World, t: &ObjRef) -> Vec<(i64, Value, i64, i64)> {
    let row = |i: usize, tier: Value| {
        let hi = match tier.get(crate::n!("ThresholdMax")) {
            v if v.truthy() => v.i(),
            _ => 1_000_000_000,
        };
        (i as i64, tier.clone(), tier.get(crate::n!("Threshold")).i(), hi)
    };
    let mut out: Vec<(i64, Value, i64, i64)> = tiers_in(w, t).into_iter().enumerate().map(|(i, x)| row(i, x)).collect();
    // no given instrument pair (level_unlocked), at 7: that tier's effects are the same in all nine pairs
    if out.len() == 1 && out[0].2 == 0 && t.path.is_some_and(|p| p.as_str().ends_with(".DA_OceanSong19")) {
        if let Some(comp) = w.image.object(n!("/Set_19/Traits/OceanSong/Trait/Variation/RainstickUkelele/DA_OceanSong19_RainstickUkelele.DA_OceanSong19_RainstickUkelele.TFTTraitTierDataComponent_0")) {
            for (i, x) in comp.get_n(crate::n!("Tiers")).items().into_iter().enumerate() {
                if x.get(crate::n!("Threshold")).i() == 7 {
                    let (_, tier, _, _) = row(i, x);
                    out.push((100 + i as i64, tier, 7, 1_000_000_000));
                }
            }
        }
    }
    out
}

/// The sides of a fight set up on its own and the traits they have counted in an earlier round and have no unit of
/// now: at a count of 0 the trait's actor and its innate target effects stay (their range is every count from 0 up).
/// Heavenscale's innate effect alone reaches units without the trait: every living ally.
#[derive(Default)]
struct OnceCounted(RefCell<Vec<(i64, ObjRef)>>);

/// They show by an innate effect on the side's units (`shown`: side, effect class).
pub fn note_once_counted(w: &World, shown: &dyn Fn(i64, Name) -> bool) {
    let all = w.image.memo("traits with innate effects", || {
        let traits = w.image.raw_order.iter().filter(|p| w.image.raw.get(*p).is_some_and(|o| o["class"] == "TFTTraitData"));
        let effects = |p: &Name| w.image.object(*p).map_or(Vec::new(), |t| innate_effects(&t).iter().filter_map(|(_, te)| te.get(crate::n!("Effect")).class_name()).collect::<Vec<Name>>());
        traits.map(|p| (*p, effects(p))).filter(|x| !x.1.is_empty()).collect::<Vec<_>>()
    });
    let mut list = Vec::new();
    for team in [0, 1] {
        list.extend(all.iter().filter(|x| x.1.iter().any(|e| shown(team, *e))).filter_map(|x| w.image.object(x.0)).map(|t| (team, t)));
    }
    *w.part::<OnceCounted>("once counted").0.borrow_mut() = list;
}

/// The trait's innate target effects (its EffectDataComponent's InnateEffectList).
fn innate_effects(t: &ObjRef) -> Vec<(usize, Value)> {
    let list = t.get_n(crate::n!("EffectDataComponent")).get(crate::n!("InnateEffectList")).items();
    list.into_iter().map(|e| e.get(crate::n!("TargetEffect"))).enumerate().filter(|(_, te)| te.truthy()).collect()
}

/// The trait's registered target effects follow its count. (1) Off go those whose count range no longer holds the
/// count or whose tier is locked now; (2) when any tier is unlocked, each unlocked tier whose range holds the count
/// gets each of its effects not yet registered, in tier order; (3) then the innate ones not yet registered, whose
/// range is every count from 0 up. An effect whose range still holds is left alone: what it granted runs on.
fn sync_target_effects(w: &World, kept: &KeptTraits, army: &ObjRef, a: &ObjRef) {
    let Some(t) = data_of(a) else { return };
    // the actor's TraitCount is read at every comparison, never handed over: an effect put on here may move it
    // (K/DA's star levels), and the tiers after it, and every later run, see the new one
    let count = || a.get_n(n!("TraitCount")).i();
    let me = key(a);
    let tiers = effect_tiers(w, &t);
    // (the state kept for the army, not the filters: set_count has just asked them, a ghost has its source's)
    let state = kept.unlocks.borrow().get(&me).cloned().unwrap_or_default();
    let open: Vec<bool> = tiers.iter().map(|x| state.get(x.0 as usize).copied().unwrap_or_else(|| tier_unlocked(w, &x.1, Some(army)))).collect();
    let locked = |tier: i64| tiers.iter().zip(&open).any(|(x, o)| x.0 == tier && !*o);
    let mut off = Vec::new();
    kept.notes.borrow_mut().retain(|n| {
        let stays = n.a != me || (n.lo <= count() && count() <= n.hi && !locked(n.tier));
        if !stays {
            off.push(n.id);
        }
        stays
    });
    for id in off.into_iter().filter(|id| *id != 0) {
        crate::target_effects::remove(w, id);
    }
    if !open.is_empty() && !open.contains(&true) {
        return;
    }
    for ((i, tier, lo, hi), _) in tiers.iter().zip(&open).filter(|(x, o)| **o && x.2 <= count() && count() <= x.3) {
        for (k, te) in tier.get(crate::n!("TargetEffectsForTier")).items().iter().enumerate() {
            kept.register(w, army, a, *i, k, *lo, *hi, te);
        }
    }
    for (k, te) in innate_effects(&t) {
        kept.register(w, army, a, INNATE, k, 0, i32::MAX as i64, &te);
    }
}

/// The unlock state of a trait for the army, one flag a tier; none for a trait none of whose tiers has a gate.
fn unlock_state(w: &World, t: &ObjRef, army: &ObjRef) -> Option<Vec<bool>> {
    let tiers = tiers_in(w, t);
    let gated = tiers.iter().any(|x| x.get(crate::n!("UnlockDataTableFilter")).as_obj().is_some());
    gated.then(|| tiers.iter().map(|x| tier_unlocked(w, x, Some(army))).collect())
}

/// ForceUpdateTraitUnlockStateForArmy for one trait: the filters asked again; a state that differs from the one kept
/// is stored and the trait is recounted at once (its new tier, its effects, its abilities). Nothing for a trait with
/// no state kept (no actor).
pub(crate) fn unlock_refresh(w: &World, kept: &KeptTraits, army: &ObjRef, a: &ObjRef) {
    let Some(was) = kept.unlocks.borrow().get(&key(a)).cloned() else { return };
    let Some(now) = data_of(a).and_then(|t| unlock_state(w, &t, army)) else { return };
    if now != was {
        kept.unlocks.borrow_mut().insert(key(a), now);
        set_count(w, kept, army, a, a.get_n(n!("TraitCount")).i());
    }
}

/// One trait of an army has this count now: its level is worked out with the tiers' unlock filters; the count, then
/// the level is set (an attribute store: the initialisation effects take the new level first, then the target effects
/// that hang on the trait's Level look again); and when either changed: the target effects, the abilities, the unlock
/// state of every trait.
fn set_count(w: &World, kept: &KeptTraits, army: &ObjRef, a: &ObjRef, count: i64) {
    let Some(t) = data_of(a) else { return };
    if let Some(open) = unlock_state(w, &t, army) {
        kept.unlocks.borrow_mut().insert(key(a), open);
    }
    let level = level_unlocked(w, &t, count, Some(army));
    let (old_count, old_level) = (a.get_n(n!("TraitCount")).i(), level_of(a) as i64);
    a.set(n!("TraitCount"), int(count));
    if level != old_level {
        update_kept_standing(w, kept, a, level);
    }
    // the level is set before the test whether anything changed, and compares nothing: an equal Level is written and
    // heard too. GA_19_Ahri_SunglassesOn_C puts the glasses on at its start (its number is not read yet: 0 >= 0) and
    // takes them off when it hears the Level again
    asc::asc_of(a).unwrap().set_base(w, n!("Level"), level as f64);
    if (count, level) == (old_count, old_level) {
        return;
    }
    kept.counted.borrow_mut().insert(key(a));
    if !kept.lifted.get() {
        sync_target_effects(w, kept, army, a);
    }
    // (a fight's own actor made at level 0 has no abilities yet: setup_fight_army)
    if kept.fight.get() && old_level == 0 && level > 0 {
        give_trait_abilities(w, kept, a, &t, level);
    }
    trait_level_set(w, a, level);
    let all: Vec<ObjRef> = kept.actors.borrow().values().cloned().collect();
    for x in all {
        unlock_refresh(w, kept, army, &x);
    }
    // the events, in this order: the level's (scripts hear it), its twin that only the three active-trait magnitudes
    // hear, and the count's (the last bound first)
    use crate::army_events as AE;
    let (who, what) = (Value::Obj(army.clone()), Value::Obj(crate::data_modifiers::asset(&t)));
    if level != old_level {
        AE::broadcast_script(w, AE::TRAIT_LEVEL, &[who.clone(), what.clone(), int(old_level), int(level)]);
        asc::trait_levels_changed(w);
    }
    AE::broadcast(w, AE::TRAIT_COUNT, &[AE::trait_count_change(&who, &what, old_count, count, old_level, level)]);
}

/// A fight set up on its own gives its traits their levels before the units' abilities start; in a match a recount
/// has written each since (set_count: an equal one too). Told once, as the set-up ends.
pub fn levels_told(w: &World, board: &Board) {
    let actors: Vec<ObjRef> = board.traits.borrow().values().flat_map(|m| m.values().cloned()).collect();
    for a in actors {
        if let Some(s) = asc::asc_of(&a) {
            s.set_base(w, n!("Level"), s.base(n!("Level")));
        }
    }
}

/// The trait's data abilities on its actor (data_abilities.rs), at this level; one with the trigger
/// Ability.Event.Granted starts right there. The trait celebration, a show, is among them: its timelines on the
/// trait's units move nothing, but they stand in the timeline list like any other and take their places there. Their
/// source object is the trait actor, at every level change too.
fn give_trait_abilities(w: &World, kept: &KeptTraits, a: &ObjRef, t: &ObjRef, level: i64) {
    if !kept.given.borrow_mut().insert(key(a)) {
        return;
    }
    let s = asc::asc_of(a).unwrap();
    for ab in crate::data_abilities::of(w, t).iter() {
        ab.give(w, &s, level, Some(a.clone()));
    }
}

/// A player's army gets a trait actor for every row of the set's trait table when it is made, in the table's order,
/// before any unit exists: count 0, level 0, no trait effect. Their abilities triggered by Ability.Event.Granted run
/// from then on.
pub fn make_all_trait_actors(w: &World, board: &Rc<Board>, team: i64, army: &ObjRef, kept: &KeptTraits) {
    let Some(table) = w.image.object_str(*crate::augments_rest::TRAITS_TABLE) else { return };
    for r in table.get_n(n!("Rows")).items() {
        if let Some(t) = crate::tables::loaded(w, &r.get(n!("Data"))) {
            if !kept.actors.borrow().contains_key(&t.name) {
                make_kept(w, board, team, army, kept, &t);
            }
        }
    }
}

/// One trait actor of an army at count 0 and level 0: in the army's trait list before its data acts on it (a script
/// it starts finds it); its initialisation effects; the trait's unlock state; its abilities, given at spec level 1 as
/// every data's are: the trait's level reaches them at its first change (set_count).
fn make_kept(w: &World, board: &Rc<Board>, team: i64, army: &ObjRef, kept: &KeptTraits, t: &ObjRef) -> ObjRef {
    let a = make_trait_actor(w, board, team, t, 0, 0);
    w.actors.borrow_mut().push(a.clone());
    kept.actors.borrow_mut().insert(t.name, a.clone());
    board.traits.borrow_mut().entry(team).or_default().insert(key(t), a.clone());
    let s = asc::asc_of(&a).unwrap();
    let mut on: Vec<i64> = s.effects.borrow().keys().copied().collect();
    let mods = trait_mods(w, t);
    if !mods.is_empty() {
        on.push(apply_standing(w, &s, 0.0, mods));
    }
    kept.standing.borrow_mut().insert(key(&a), on);
    if let Some(open) = unlock_state(w, t, army) {
        kept.unlocks.borrow_mut().insert(key(&a), open);
    }
    give_trait_abilities(w, kept, &a, t, 1);
    a
}

/// A player's army's traits on this board: every trait actor of its on it, the army's trait list all of them; its counted
/// units made the board's (each one that came or went in a way no board event told is told to the trait entry here), each
/// trait counted again. `effects`: the army's trait effects may stand (they are put on again when they were lifted).
fn setup_kept(w: &World, board: &Rc<Board>, team: i64, kept: &KeptTraits, effects: bool) {
    // (a unit over the team size is no counted member: overflow_changed)
    let over = |u: &ObjRef| asc::asc_of(u).is_some_and(|s| s.tags.has_exact(n!("Army.Actor.Overflow")));
    let members: Vec<ObjRef> = team_units(board, team).into_iter().filter(|u| !over(u)).collect();
    let army = board.armies.borrow().get(&team).cloned().or_else(|| members.first().and_then(|u| army_of(w, u)));
    home_kept(board, team, kept);
    let Some(army) = army else { return };
    let listed = kept.listed.borrow().clone();
    let has = |l: &[ObjRef], u: &ObjRef| l.iter().any(|x| Rc::ptr_eq(x, u));
    for u in listed.iter().filter(|u| !has(&members, u)) {
        board_changed(w, kept, &army, None, Some(u));
    }
    for u in members.iter().filter(|u| !has(&listed, u)) {
        board_changed(w, kept, &army, Some(u), None);
    }
    let counting: Vec<ObjRef> = kept.listed.borrow().iter().filter(|u| contributes(u)).cloned().collect();
    let counts = team_counts(&counting, Some(&army));
    let all: Vec<ObjRef> = kept.actors.borrow().values().cloned().collect();
    for a in &all {
        let count = data_of(a).and_then(|t| counts.get(&key(&t)).map(|x| x.1)).unwrap_or(0);
        if count != a.get_n(n!("TraitCount")).i() {
            set_count(w, kept, &army, a, count); // (a trait nothing touched keeps the level it was made with)
        }
    }
    if effects {
        stand_again(w, kept, &army);
    }
}

/// The effects lift_traits took off stand again, of every trait that ever counted, at its count now.
fn stand_again(w: &World, kept: &KeptTraits, army: &ObjRef) {
    if !kept.lifted.replace(false) {
        return;
    }
    let all: Vec<ObjRef> = kept.actors.borrow().values().cloned().collect();
    for a in all.iter().filter(|a| kept.counted.borrow().contains(&key(a))) {
        sync_target_effects(w, kept, army, a);
    }
}

/// Every kept trait actor stands with its army on this board, and the army's trait list there is all of them.
fn home_kept(board: &Rc<Board>, team: i64, kept: &KeptTraits) {
    let mut mine: IndexMap<usize, ObjRef> = IndexMap::default();
    for a in kept.actors.borrow().values() {
        let e = a.ext_ref().unwrap();
        let x = act!(e);
        x.team.set(team);
        *x.board.borrow_mut() = Some(Rc::downgrade(board));
        if let Some(t) = data_of(a) {
            mine.insert(key(&t), a.clone());
        }
    }
    board.traits.borrow_mut().insert(team, mine);
}

/// The player sets a number of its trait actor. Only a trait with the tag
/// Trait.Ability.HasClientEditableTraitAttributes and an attribute its data lists (ILLBEATS' mixer: Stack to Stack4
/// the four channels, Stack5 the points left); the value is held between the entry's MinValue and MaxValue at the
/// trait's level (the lowest wins when they cross) and written as the attribute's base value. No phase and no points
/// are tested here: the trait's script does that when it hears the change.
pub fn set_trait_attribute(w: &World, army: &ObjRef, trait_: Name, attribute: Name, value: f64) -> bool {
    let Some(a) = kept_of(w, army).and_then(|k| k.actors.borrow().get(&trait_).cloned()).filter(alive) else { return false };
    let Some(t) = data_of(&a) else { return false };
    if !crate::tags::has(&crate::tags::names(&t.get_n(n!("TraitTags"))), n!("Trait.Ability.HasClientEditableTraitAttributes"), false) {
        return false;
    }
    let list = t.get_n(n!("ClientEditableAttributeComponent")).get(n!("ClientEditableAttributes")).items();
    let Some(e) = list.iter().find(|e| attr_name(&e.get(n!("Attribute"))) == Some(attribute)) else { return false };
    let level = level_of(&a);
    let (lo, hi) = (scalable(w, &e.get(n!("MinValue")), level), scalable(w, &e.get(n!("MaxValue")), level));
    asc::asc_of(&a).unwrap().set_base(w, attribute, value.min(hi).max(lo));
    true
}

/// The kept trait effects come off (every registration of theirs), until setup_traits puts them on again: a player
/// who has no fight board while the world is in the combat phase (the units wait on the home board, where the phase's
/// trait abilities must not run).
pub fn lift_traits(w: &World, kept: &KeptTraits) {
    kept.lifted.set(true);
    let notes = std::mem::take(&mut *kept.notes.borrow_mut());
    for n in notes.into_iter().filter(|n| n.id != 0) {
        crate::target_effects::remove(w, n.id);
    }
}

/// A team's units on a board that are not out of the fight.
fn team_units(board: &Rc<Board>, team: i64) -> Vec<ObjRef> {
    board.all_units().into_iter().filter(|u| actor(u).map_or(false, |e| act!(e).team.get() == team && !act!(e).left.get())).collect()
}

/// The board's units of a team that count for its traits: not out of the fight, without Trait.DoNotContribute (Late
/// Bloomer's and Hireling's units, clones, and those of Hero's Entrance have it).
fn counted_members(board: &Rc<Board>, team: i64) -> Vec<ObjRef> {
    team_units(board, team).into_iter().filter(contributes).collect()
}

/// The units' counts (member_counts) with the army's own contributions, which
/// TFTTraitSubsystem::UpdateDynamicTraitContribution puts on the army (Phantom Splash: the count its trait needs to
/// activate). The army's contributions of one trait count once, the largest.
fn team_counts(members: &[ObjRef], army: Option<&ObjRef>) -> IndexMap<usize, (ObjRef, i64)> {
    let mut counts = member_counts(members);
    if let Some(army) = army {
        let mut extra: IndexMap<usize, (ObjRef, i64)> = IndexMap::default();
        for (t, nn) in extra_traits(army) {
            // (below 0 only through hold_recorded)
            let e = extra.entry(key(&t)).or_insert((t, nn));
            e.1 = e.1.max(nn);
        }
        for (k, (t, nn)) in extra {
            counts.entry(k).or_insert((t, 0)).1 += nn;
        }
    }
    counts
}

/// The units' own counts for each trait (no army contributions).
fn member_counts(members: &[ObjRef]) -> IndexMap<usize, (ObjRef, i64)> {
    let mut counts: IndexMap<usize, (ObjRef, i64)> = IndexMap::default();
    // one map from a contributor's base data (the asset under its data modifiers and forms) to the largest amount
    // among the actors sharing it; the count is the map's sum. A unit counts its data's amount plus its dynamic
    // amount when that is positive (an emblem, K/DA's star contribution), never less than its data's amount and never
    // below 0, and a champion's copies count once, the largest.
    let mut best: IndexMap<usize, IndexMap<usize, i64>> = IndexMap::default();
    for u in members {
        let Some(d) = crate::natives_more::base_data(u) else { continue };
        for (k, (t, nn)) in unit_amounts(u) {
            counts.entry(k).or_insert((t, 0));
            let per = best.entry(k).or_default();
            let have = per.get(&key(&d)).copied().unwrap_or(0);
            per.insert(key(&d), have.max(nn));
        }
    }
    for (k, entry) in counts.iter_mut() {
        entry.1 = best[k].values().sum();
    }
    counts
}

/// A team's units' own counts for each trait on a board, by the trait's data (no army contributions); the units
/// setup_traits counts.
pub fn board_counts(board: &Rc<Board>, team: i64) -> Vec<(ObjRef, i64)> {
    member_counts(&counted_members(board, team)).into_values().collect()
}

/// A trait actor for the army of `team` on this board (setup_traits' making, and GetTraitActorForArmy's when the
/// army's trait has none yet): data, team, its AbilityComponent's attributes, Level, the given numbers.
fn make_trait_actor(w: &World, board: &Rc<Board>, team: i64, t: &ObjRef, count: i64, level: i64) -> ObjRef {
        // the actor's name is its own in the match's one world: the home board's arena tells the players' ones apart (every
        // player's army is team 0 there)
        let home = board.armies.borrow().get(&team).is_some_and(|x| crate::natives_shop::by_army(w, x));
        let own = if home { format!("p{}", board.arena.get()) } else { String::new() };
        let a = ActorN::new(w, n!("TFTTrait"), Name::new(&format!("{}@{}{own}", t.name, team)));
        let e = a.ext_ref().unwrap();
        let x = act!(e);
        *x.data.borrow_mut() = Some(t.clone());
        x.team.set(team);
        *x.board.borrow_mut() = Some(Rc::downgrade(board));
        x.coord.set(None);
        x.left.set(true);
        a.set(n!("TraitCount"), int(count));
        crate::units::make_sets(w, &x.asc, t);
        let raw = raw_ability_props(w, &t.get_n(crate::n!("AbilityComponent")));
        for (nm, v) in raw_attributes(&raw) {
            x.asc.init_attr(nm, v, None);
        }
        x.asc.init_attr(n!("Level"), level as f64, None);
        // The data's own Effects on the trait actor, as units::apply_data does for a unit's data. True Damage's owned
        // tag TraitTags.Variation.TrueDamage19.WinSide is what GA_TrueDamage19_DealBonusTD_C reads (the full level
        // with it, floor(level / 2) without); a click on the trait swaps it for the loss side.
        // (a True Damage that stands on the loss side at the start: recorded_level)
        let loss = board.armies.borrow().get(&team).is_some_and(|x| x.props().get(&n!("@loss_side")).is_some_and(|v| v.truthy()));
        for cls in t.get_n(crate::n!("AbilityComponent")).get(crate::n!("Effects")).items() {
            if let Some(c) = cls.class_name() {
                let c = if loss && c == n!("GE_TrueDamage19_ActivateWinSide_C") { n!("GE_TrueDamage19_ActivateLossSide_C") } else { c };
                x.asc.apply_to_self(w, c, level as f64, 1, None);
            }
        }
        // given numbers: what the trait has gathered over the match so far (Stack to Stack9) at the fight's start; a
        // number that is not named is 0
        let given = w.part::<TraitNumbers>("trait numbers").0.borrow().get(&team).cloned();
        // A value above its base is held by effects on the trait actor that the fight does not have (Maokai's Old
        // Growth: an AddBase of 1 a stack). It is held as a standing AddBase of the difference, so a new stack adds
        // on top. The difference is what the actor's own effects do not give: they are on already (its data's
        // Effects, above) and work on the given bases first, so Glitter Bomb's Override of Stack by its breakpoint
        // curve of Stack2 sets the hype level itself, and nothing is added for it. The rest is additive (Ionic
        // Spark's item easter egg, Nunu's takedown stack).
        if let Some(rec) = given.as_ref().and_then(|g| g.get(t.name.as_str())) {
            let mut held = Vec::new();
            let value = |nm: &str| rec.get(nm).and_then(|v| v.as_f64()).unwrap_or(0.0);
            for nm in TRAIT_NUMBERS {
                let base = rec.get(&format!("b.{nm}")).map_or(Some(value(nm)), |v| v.as_f64()).unwrap_or(0.0);
                let n = Name::new(nm);
                if x.asc.has_attr(n) {
                    x.asc.set_base(w, n, base);
                } else {
                    x.asc.init_attr(n, base, Some(base));
                }
            }
            for nm in TRAIT_NUMBERS {
                let by = value(nm) - x.asc.value(Name::new(nm));
                if by.abs() > 1e-6 {
                    held.push(held_number(nm, by));
                }
            }
            if !held.is_empty() {
                apply_standing(w, &x.asc, level as f64, held);
            }
        }
    a
}

/// Count each army's traits and put what they give on their units. kept: the player whose home board this is (team
/// 0): the trait actors are kept from one setup to the next (setup_kept); None (a fight of its own): every trait is
/// made new.
pub fn setup_traits(w: &World, board: &Rc<Board>, kept: Option<&KeptTraits>) {
    match kept {
        Some(kp) => setup_traits_inner(w, board, &[(0, kp)], true, false, None),
        None => setup_traits_inner(w, board, &[], true, false, None),
    }
}

/// Recount a player's kept home-board traits while their effects stay off (lift_traits): the combat phase's planning
/// board, whose effects wait for the phase's end.
pub(crate) fn setup_traits_counts_only(w: &World, board: &Rc<Board>, kept: &KeptTraits) {
    setup_traits_inner(w, board, &[(0, kept)], false, false, None);
}

/// The traits of a fight board in the match's one world: a listed team is a player's army, whose kept trait actors
/// move there with their counts, levels, abilities and effects as they are (deploying changes nothing); any other
/// team (a ghost army, monsters) is set up new. `ghost`: the traits of the army the board's ghost army copies.
pub(crate) fn setup_traits_combat(w: &World, board: &Rc<Board>, kept: &[(i64, &KeptTraits)], ghost: Option<&KeptTraits>) {
    setup_traits_inner(w, board, kept, true, true, ghost);
}

/// The traits of an army that lives for one fight (that of a fight set up on its own, monsters, a ghost army): its
/// own entry, every trait with units made at its count and level.
fn setup_fight_army(w: &World, board: &Rc<Board>, team: i64, source: Option<&KeptTraits>) {
    let units = team_units(board, team);
    let Some(army) = units.first().and_then(|u| army_of(w, u)) else { return };
    let kept = KeptTraits::default();
    kept.fight.set(true);
    let ghost = army.get_n(n!("@ghost")).truthy();
    if let Some(source) = source.filter(|_| ghost) {
        keep_traits(w, &army, &kept);
        ghost_takes_traits(w, board, team, &army, &kept, source, &units);
        return;
    }
    let counting: Vec<ObjRef> = units.iter().filter(|u| contributes(u)).cloned().collect();
    for u in &units {
        kept.join(&army, u);
    }
    *kept.listed.borrow_mut() = units;
    keep_traits(w, &army, &kept);
    hold_recorded(w, &army, &counting, None);
    let counts = team_counts(&counting, Some(&army));
    let mut mine: IndexMap<usize, ObjRef> = IndexMap::default();
    for (k, (t, count)) in counts {
        let level = level_unlocked(w, &t, count, Some(&army));
        let a = make_trait_actor(w, board, team, &t, count, level);
        w.actors.borrow_mut().push(a.clone());
        kept.counted.borrow_mut().insert(key(&a));
        if let Some(open) = unlock_state(w, &t, &army) {
            kept.unlocks.borrow_mut().insert(key(&a), open);
        }
        // (after the gates: the board's list is not set yet, so a gate that asks for the trait's actor (True Damage's
        // side) gets one made with count 0, which would take the counted one's place)
        kept.actors.borrow_mut().insert(t.name, a.clone());
        mine.insert(k, a);
    }
    let once: Vec<ObjRef> = w.part::<OnceCounted>("once counted").0.borrow().iter().filter(|(s, t)| *s == team && !kept.actors.borrow().contains_key(&t.name)).map(|x| x.1.clone()).collect();
    for t in once {
        let a = make_trait_actor(w, board, team, &t, 0, 0);
        w.actors.borrow_mut().push(a.clone());
        kept.actors.borrow_mut().insert(t.name, a.clone());
        kept.counted.borrow_mut().insert(key(&a));
        mine.insert(key(&t), a);
    }
    board.traits.borrow_mut().insert(team, mine.clone());
    // A player has every trait actor since the match began, its granted abilities running, so a trait the player has
    // no unit of can count in mid-fight: a 3-star Smeech throws emblems at allies. A fight set up on its own makes
    // them all here.
    // (a match's fight makes them when they first count: recount, set_count)
    let whole = w.replay_setup.get() && !ghost && crate::natives_more::player_of(w, &army).is_some();
    if whole {
        make_all_trait_actors(w, board, team, &army, &kept);
    }
    // A trait actor's Calculations are worked out with the army's traits all in place: a calculation of the army's
    // active traits (TFTNumActiveTraitsOnArmyMagnitude: Jazz's health and damage amp) counts the army's traits, and
    // one with no captured attribute is not worked out again later.
    for a in mine.values() {
        let (s, t) = (asc::asc_of(a).unwrap(), data_of(a).unwrap());
        let mut on: Vec<i64> = s.effects.borrow().keys().copied().collect();
        let mods = trait_mods(w, &t);
        if !mods.is_empty() {
            on.push(apply_standing(w, &s, level_of(a), mods));
        }
        kept.standing.borrow_mut().insert(key(a), on);
    }
    for a in mine.values() {
        let t = data_of(a).unwrap();
        // A player's army fields a trait unit by unit, so the innate effects (registered at count 1) stand before the
        // tiers'; a ghost army's traits are applied at once: per trait the tiers first, then the innate ones
        if !ghost {
            for (k, te) in innate_effects(&t) {
                kept.register(w, &army, a, INNATE, k, 0, i32::MAX as i64, &te);
            }
        }
        // (read after them: K/DA's innate effect counts its units' stars)
        let level = level_of(a) as i64;
        sync_target_effects(w, &kept, &army, a);
        if level > 0 {
            give_trait_abilities(w, &kept, a, &t, level);
            trait_level_set(w, a, level);
        } else if whole {
            give_trait_abilities(w, &kept, a, &t, 1);
            trait_level_set(w, a, 0);
        }
    }
}

/// The ghost army's traits, once its units stand: its units have joined it one by one, each counted as any army's
/// (board_changed). Then the source's list of prismatic quests and its unlock states become the ghost's (a ghost has
/// the tiers its source has opened, True Damage's side among them). Then each trait actor of the source, in order, is
/// carried over when the ghost has one already, its count or level is 1 or more, or one of its base values differs
/// from its data's starting value (by more than 1e-8): the ghost's actor found or made whole (starting values,
/// effects, its abilities given, the Granted ones started), and only then the clone operations write the source's
/// base values, its Level among them, and ability levels (natives_clone.rs clone_values): a script that reads a
/// number as it starts sees the starting value, one that waits for its change hears the copy. The counts stay the
/// ghost's own. Last its trait effects are all taken off and put on anew (by the count and the kept unlock states;
/// per trait the tiers', then the innate ones, at a count of 0 too; nothing evaluates a filter or writes a level
/// there). The first application asks no refresh rule: a row effect of phases 5 and 6 (Choreographer's) finds nobody,
/// the ghost stands in the rows 4 to 7 (target_effects.rs targets_of), and no refresh of the fight's phases is
/// allowed to look again.
fn ghost_takes_traits(w: &World, board: &Rc<Board>, team: i64, army: &ObjRef, kept: &KeptTraits, source: &KeptTraits, units: &[ObjRef]) {
    // (one over the team size counts for no trait: flagged as the ghost was made)
    for u in units.iter().filter(|u| !crate::natives_more::overflows(u)) {
        board_changed(w, kept, army, Some(u), None);
    }
    let quests = army.get_n(n!("CloneSource")).as_obj().and_then(|s| s.props().get(&n!("@prismatic_quests")).and_then(|v| v.as_struct().map(|m| m.borrow().clone())));
    if let Some(m) = quests {
        army.set(n!("@prismatic_quests"), Value::new_struct(m));
    }
    let theirs: Vec<(Name, ObjRef)> = source.actors.borrow().iter().map(|(n, a)| (*n, a.clone())).collect();
    for (name, from) in theirs {
        let Some(t) = data_of(&from) else { continue };
        let known = kept.actors.borrow().get(&name).cloned();
        let carried = known.is_some() || from.get_n(n!("TraitCount")).i() >= 1 || level_of(&from) >= 1.0 || {
            let start = raw_attributes(&raw_ability_props(w, &t.get_n(crate::n!("AbilityComponent"))));
            let s = asc::asc_of(&from).unwrap();
            start.iter().any(|(k, v)| (s.base(*k) - v).abs() > 1e-8)
        } || !from.props().get(&n!("@related_data")).cloned().unwrap_or(Value::None).items().is_empty();
        if !carried {
            continue;
        }
        if let (Some(a), Some(open)) = (&known, source.unlocks.borrow().get(&key(&from)).cloned()) {
            kept.unlocks.borrow_mut().insert(key(a), open);
        }
        let a = known.unwrap_or_else(|| make_kept(w, board, team, army, kept, &t));
        crate::natives_clone::clone_values(w, &from, &a);
        update_kept_standing(w, kept, &a, level_of(&a) as i64);
    }
    let old: Vec<i64> = std::mem::take(&mut *kept.notes.borrow_mut()).into_iter().map(|n| n.id).collect();
    for id in old.into_iter().filter(|id| *id != 0) {
        crate::target_effects::remove(w, id);
    }
    let all: Vec<ObjRef> = kept.actors.borrow().values().cloned().collect();
    for a in &all {
        sync_target_effects(w, kept, army, a);
    }
}

/// This copy of a trait actor has the abilities of its data (they came over with what the match's actor has: carry.rs): a tier that
/// opens later gives them no second time.
pub(crate) fn has_its_abilities(w: &World, army: &ObjRef, a: &ObjRef) {
    if let Some(kept) = kept_of(w, army).filter(|_| asc::asc_of(a).is_some_and(|s| !s.specs.borrow().is_empty())) {
        kept.given.borrow_mut().insert(key(a));
    }
}

/// The trait actors an army of the match has and its copy for a fight outside it lacks (nobody counts for them there
/// now, but something was gathered: a base value differs from its data's start, as in ghost_takes_traits, or a script
/// of theirs has put something on them or registered a target effect), made at count 0.
pub(crate) fn make_gathered(w: &World, from: &World, board: &Rc<Board>, team: i64, army: &ObjRef, source: &KeptTraits) {
    let Some(kept) = kept_of(w, army) else { return };
    let theirs: Vec<(Name, ObjRef)> = source.actors.borrow().iter().map(|(n, a)| (*n, a.clone())).collect();
    for (name, a) in theirs {
        let Some(t) = data_of(&a).filter(|_| !kept.actors.borrow().contains_key(&name)) else { continue };
        let s = asc::asc_of(&a).unwrap();
        let start = raw_attributes(&raw_ability_props(w, &t.get_n(crate::n!("AbilityComponent"))));
        let standing = source.standing.borrow().get(&key(&a)).cloned().unwrap_or_default();
        if start.iter().any(|(k, v)| (s.base(*k) - v).abs() > 1e-8)
            || s.effects.borrow().keys().any(|h| !standing.contains(h))
            || crate::target_effects::by_source(from, &a).iter().any(|te| !source.of_data().contains(&te.id))
        {
            let made = make_kept(w, board, team, army, &kept, &t);
            // (one that ever counted keeps its innate effects at a count of 0)
            if source.counted.borrow().contains(&key(&a)) {
                kept.counted.borrow_mut().insert(key(&made));
                sync_target_effects(w, &kept, army, &made);
            }
            recount(w, &kept, army, &t);
        }
    }
}

/// deployed: a fight's board (setup_traits_combat); effects: see setup_kept; ghost: see setup_traits_combat.
fn setup_traits_inner(w: &World, board: &Rc<Board>, kept: &[(i64, &KeptTraits)], effects: bool, deployed: bool, ghost: Option<&KeptTraits>) {
    board.traits.borrow_mut().clear();
    // the strongest-of-skin tags first: they are registered at the match's start, before any tier's registration
    // (target_effects::ARMY_ABILITIES_FIRST); the rest of the army abilities come after the traits
    crate::target_effects::setup_army_tags(w, board);
    let units = board.all_units();
    let team_of = |u: &ObjRef| actor(u).map_or(0, |e| act!(e).team.get());
    let mut teams: Vec<i64> = units.iter().map(team_of).chain(kept.iter().map(|k| k.0)).collect();
    teams.sort();
    teams.dedup();
    for &team in &teams {
        match kept.iter().find(|k| k.0 == team) {
            Some((_, kp)) if deployed => {
                home_kept(board, team, kp);
                let army = board.armies.borrow().get(&team).cloned();
                if let Some(army) = army {
                    stand_again(w, kp, &army);
                }
            }
            Some((_, kp)) => setup_kept(w, board, team, kp, effects),
            None => setup_fight_army(w, board, team, ghost),
        }
    }
    crate::target_effects::setup_armies(w, board);
}

/// A standing AddBase of `by` on a trait number (make_trait_actor: what a given value holds above its base).
fn held_number(nm: &str, by: f64) -> Value {
    let mut sf = IndexMap::default();
    sf.insert(n!("Value"), Value::Float(by));
    let mut mag = IndexMap::default();
    mag.insert(n!("MagnitudeCalculationType"), Value::Int(0));
    mag.insert(n!("ScalableFloatMagnitude"), Value::new_struct(sf));
    let mut m = IndexMap::default();
    m.insert(n!("Attribute"), Value::Str(Name::new(nm)));
    m.insert(n!("ModifierOp"), Value::Int(0));
    m.insert(n!("ModifierMagnitude"), Value::new_struct(mag));
    Value::new_struct(m)
}

fn trait_mods(w: &World, t: &ObjRef) -> Vec<Value> {
    let raw = raw_ability_props(w, &t.get_n(crate::n!("AbilityComponent")));
    let mut mods = t.get_n(crate::n!("CalculationDataComponent")).get(crate::n!("Calculations")).items();
    mods.extend(raw_meta_mods(w, &raw));
    mods
}

// A player's army keeps its trait actors from one change of its units to the next (setup_traits' kept). A trait's
// ability starts when the trait's level goes from 0 to above 0 (Trait.Ability.HasPositiveLevel, its AbilityTriggers),
// runs on while the level stays above 0 and ends when it falls to 0 (Trait.Ability.HasZeroLevel, its
// AbilityDeactivationTriggers): trait_level_set. So Riftbeast's selector is one item for as long as the trait stays
// active, and the trait's numbers stay at count 0. Its target effects stand the same way: only a change of the
// trait's own count or level touches them (sync_target_effects).
/// The kept trait actor's initialisation effects take the level where they stand, and their magnitudes are worked out
/// again in place. They are never lifted: Brawler's unit effect multiplies HealthMax by a number of the trait actor,
/// and a moment at 0 would kill every Brawler.
fn update_kept_standing(w: &World, kept: &KeptTraits, a: &ObjRef, level: i64) {
    let s = asc::asc_of(a).unwrap();
    let on = kept.standing.borrow().get(&key(a)).cloned().unwrap_or_default();
    for h in on {
        let Some(eff) = s.effects.borrow().get(&h).filter(|eff| !eff.removed.get()).cloned() else { continue };
        asc::set_effect_level(w, &eff, level);
    }
}

/// A list of ability triggers has the word: a trigger tag that is the word or under it.
fn trait_tags_hold(entries: &Value, word: &str) -> bool {
    match entries {
        Value::List(l) => l.borrow().iter().any(|d| {
            let t = T::name_of(&d.get(n!("TriggerTag")));
            let t = t.as_str();
            t == word || (t.len() > word.len() && t.starts_with(word) && t.as_bytes()[word.len()] == b'.')
        }),
        _ => false,
    }
}

/// A trait's level set: the word is Trait.Ability.HasPositiveLevel at a level above 0, Trait.Ability.HasZeroLevel at
/// 0; for each ability of the trait's ability system, in their order: its level becomes the trait's (a running one
/// hears K2_OnAbilityLevelChanged: AscN::set_ability_level); then a running one that has the word in its
/// AbilityDeactivationTriggers is cancelled, one not running that has it in its AbilityTriggers is started, with no
/// event data.
fn trait_level_set(w: &World, a: &ObjRef, level: i64) {
    let s = asc::asc_of(a).unwrap();
    let word = if level > 0 { "Trait.Ability.HasPositiveLevel" } else { "Trait.Ability.HasZeroLevel" };
    let specs: Vec<Rc<AbilitySpec>> = s.specs.borrow().clone();
    for spec in specs {
        s.set_ability_level(w, &spec, level);
        if spec.active_count.get() > 0 {
            if trait_tags_hold(&fd(&spec.defaults, n!("AbilityDeactivationTriggers")), word) {
                let insts: Vec<ObjRef> = spec.instances.borrow().clone();
                for inst in insts {
                    if ability_of(&inst).map_or(false, |x| x.active.get()) {
                        s.end_ability(w, &inst, true);
                    }
                }
            }
        } else if trait_tags_hold(&fd(&spec.defaults, n!("AbilityTriggers")), word) {
            // no event data
            s.try_activate(w, &spec, None);
        }
    }
}

fn set_by_caller_of(w: &World, spec: &Rc<SpecN>, te: &Value, lvl: f64) {
    for sbc in te.get(crate::n!("SetByCallerData")).items() {
        let t = sbc.get(crate::n!("Tag"));
        let tag = T::name_of(&if t.truthy() { t } else { sbc.get(crate::n!("DataTag")) });
        if tag != T::none() {
            let v = sbc.get(crate::n!("Value"));
            let v = if v.truthy() { v } else { sbc.get(crate::n!("Magnitude")) };
            spec.set_by_caller.borrow_mut().insert(tag, scalable(w, &v, lvl));
        }
    }
}

fn te_level(w: &World, te: &Value, level: f64) -> f64 {
    if te.get(crate::n!("LevelType")).i() == 0 {
        level
    } else {
        scalable(w, &te.get(crate::n!("EffectLevel")), level)
    }
}

/// The units a target effect's own rules pick, seen from the source, in the order the rules leave them.
pub fn target_effect_picks(w: &World, source: &ObjRef, te: &Value) -> Vec<ObjRef> {
    let mut data = TargetData::new(Value::Obj(source.clone()), Vec::new(), Vec::new());
    for r in te.get(crate::n!("TargetRules")).items() {
        data = evaluate_rule(w, &data, &r);
    }
    let picks = target_data(&data).map(|d| d.actors.borrow().iter().filter_map(|x| x.as_obj().cloned()).collect());
    picks.unwrap_or_default()
}

/// The actors one target rule picks, seen from the source, in the order it leaves them.
pub(crate) fn picked_by(w: &World, source: &ObjRef, rule: &Value) -> Vec<ObjRef> {
    let data = evaluate_rule(w, &TargetData::new(Value::Obj(source.clone()), Vec::new(), Vec::new()), rule);
    let picks = target_data(&data).map(|d| d.actors.borrow().iter().filter_map(|x| x.as_obj().cloned()).collect());
    picks.unwrap_or_default()
}

/// The level a target effect is given at by this source.
pub fn target_effect_level(w: &World, source: &ObjRef, te: &Value) -> f64 {
    te_level(w, te, asc::asc_of(source).map_or(1.0, |s| s.value_or(n!("Level"), 1.0)))
}

/// A target effect put on one unit (its rules are not asked).
pub fn target_effect_put(w: &World, source: &ObjRef, te: &Value, unit: &ObjRef) -> Option<i64> {
    let cls = te.get(crate::n!("Effect")).class_name()?;
    let lvl = target_effect_level(w, source, te);
    let spec = SpecN::new(w, cls, lvl, asc::asc_of(source), None);
    set_by_caller_of(w, &spec, te, lvl);
    Some(apply_spec(w, &spec, asc::asc_of(unit).as_ref()))
}

/// The army's actor for a trait, if it has one.
pub(crate) fn find_trait_actor(army: &Value, t: &Value) -> Option<ObjRef> {
    let army = army.as_obj().filter(|a| is_army(a))?;
    let Value::Obj(t) = t else { return None };
    let e = actor(army)?;
    let board = act!(e).board()?;
    traits_of(&board, act!(e).team.get()).get(&key(t)).cloned()
}

/// TFTTraitBlueprintFunctionLibrary::GetTraitActorForArmy: the army's actor for the trait; none found: it is made
/// then. So an army whose trait counts nobody still gets one: Ionic Spark's augment Light Up the Sky takes it as its
/// damage's source at its start. Made with count 0 and its level for 0; a ghost army's is made whole, its abilities
/// given and the Granted ones started: Ionic Spark's Fan Quest draws its reward list there. In a match
/// make_all_trait_actors has made the actor already.
fn trait_actor(w: &World, army: &Value, t: &Value) -> Option<ObjRef> {
    let army = army.as_obj().filter(|a| is_army(a))?;
    let Value::Obj(t) = t else { return None };
    let e = actor(army)?;
    let board = act!(e).board()?;
    let team = act!(e).team.get();
    if let Some(a) = traits_of(&board, team).get(&key(t)).cloned() {
        return Some(a);
    }
    let kept = kept_of(w, army);
    if let Some(kept) = kept.as_ref().filter(|_| army.get_n(n!("@ghost")).truthy()) {
        return Some(make_kept(w, &board, team, army, kept, t));
    }
    let level = level_for(w, t, 0);
    let a = make_trait_actor(w, &board, team, t, 0, level);
    if let Some(kept) = &kept {
        kept.actors.borrow_mut().insert(t.name, a.clone());
    }
    w.actors.borrow_mut().push(a.clone());
    board.traits.borrow_mut().entry(team).or_default().insert(key(t), a.clone());
    let mods = trait_mods(w, t);
    if !mods.is_empty() {
        apply_standing(w, &actor(&a).map(|x| act!(x).asc.clone())?, level as f64, mods);
    }
    Some(a)
}

/// The army's trait actors at a level above 0, in its trait list's order.
pub(crate) fn active_traits(army: &Value) -> Vec<ObjRef> {
    army_traits(army).into_iter().filter(|x| level_of(x) > 0.0).collect()
}

fn army_traits(army: &Value) -> Vec<ObjRef> {
    let Some(army) = army.as_obj().filter(|a| is_army(a)) else { return Vec::new() };
    let e = actor(army).unwrap();
    match act!(e).board() {
        Some(b) => traits_of(&b, act!(e).team.get()).values().cloned().collect(),
        None => Vec::new(),
    }
}

pub(crate) fn level_of(a: &ObjRef) -> f64 {
    asc::asc_of(a).map_or(0.0, |s| s.value(n!("Level")))
}

/// TFTTotalTraitStarLevelMagnitude: the army of the actor the effect comes from; the units COUNTED for it, in the
/// order they joined, the fallen too: a unit leaves that list with the board, not with its life. Each that has the
/// trait (a unit that only takes the trait's benefit too) brings its star level when it is a champion (rounded), any
/// other actor 1; per unit data the sum, or with bUniqueOnly the largest; the sum over the datas.
/// (Before the army's trait entry is made: its board's list of the army's units, the fallen too.)
fn total_trait_star_level(w: &World, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> Option<f64> {
    let mc = spec.context.borrow().magnitude_class.unwrap_or_else(|| crate::n!(""));
    let d = w.image.class_defaults(mc);
    let (t, unique) = (fd(&d, n!("TraitData")), fd(&d, n!("bUniqueOnly")).truthy());
    let who = spec.source.as_ref().map(|s| s.owner()).or_else(|| target.map(|t| t.owner()));
    let Some(army) = who.filter(alive).and_then(|u| army_of(w, &u)) else { return Some(0.0) };
    let counted = match kept_of(w, &army) {
        Some(kept) => kept.listed.borrow().clone(),
        None => crate::natives_board::army_units(&army),
    };
    let mut by_data: IndexMap<usize, f32> = IndexMap::default();
    for u in counted.iter().filter(|u| alive(u) && has_trait(w, &Value::Obj((*u).clone()), &t)) {
        let Some(data) = data_of(u).map(|d| crate::data_modifiers::asset(&d)) else { continue };
        let level = match w.image.is_a(data.cls, n!("TFTChampionData")) {
            true => (level_of(u) as f32 + 0.5).floor(),
            false => 1.0,
        };
        let e = by_data.entry(key(&data)).or_insert(0.0);
        *e = if unique { e.max(level) } else { *e + level };
    }
    Some(by_data.values().sum::<f32>() as f64)
}

/// TFTNumActiveTraitsOnArmyMagnitude: the army's traits at a level above 0 whose tags meet the requirements.
fn num_active_traits(w: &World, spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> Option<f64> {
    let mc = spec.context.borrow().magnitude_class.unwrap_or_else(|| crate::n!(""));
    let d = w.image.class_defaults(mc);
    let cap = match fd(&d, n!("CaptureSource")) {
        Value::None => 1,
        v => v.i(),
    };
    let side = if cap == 1 { target.cloned() } else { spec.source.clone() };
    let Some(unit) = side.map(|s| s.owner()) else { return Some(0.0) };
    let Some(e) = actor(&unit) else { return Some(0.0) };
    let Some(board) = act!(e).board() else { return Some(0.0) };
    let req = fd(&d, n!("TagRequirements"));
    let (need, without, query) = (T::names(&req.get(crate::n!("RequireTags"))), T::names(&req.get(crate::n!("IgnoreTags"))), req.get(crate::n!("TagQuery")));
    let mut nn = 0;
    for a in traits_of(&board, act!(e).team.get()).values() {
        if level_of(a) <= 0.0 {
            continue;
        }
        let tags = T::names(&data_of(a).map(|d| d.get_n(crate::n!("TraitTags"))).unwrap_or(Value::None));
        if T::has_all(&tags, &need, false) && !T::has_any(&tags, &without, false) && (T::query_empty(&query) || T::query_matches(&query, &tags)) {
            nn += 1;
        }
    }
    Some(nn as f64)
}

/// TFTNumTraitsAtTierOnArmyMagnitude: the army's traits whose present tier has this Prestige.
fn num_traits_at_tier(w: &World, spec: &Rc<SpecN>, _target: Option<&Rc<AscN>>) -> Option<f64> {
    let mc = spec.context.borrow().magnitude_class.unwrap_or_else(|| crate::n!(""));
    let d = w.image.class_defaults(mc);
    let want = fd(&d, n!("TraitTier")).i();
    let Some(unit) = spec.source.as_ref().map(|s| s.owner()) else { return Some(0.0) };
    let Some(e) = actor(&unit) else { return Some(0.0) };
    let Some(board) = act!(e).board() else { return Some(0.0) };
    let mut nn = 0;
    for a in traits_of(&board, act!(e).team.get()).values() {
        let level = level_of(a) as i64;
        let tiers = data_of(a).map(|d| tiers_in(w, &d)).unwrap_or_default();
        if 1 <= level && level as usize <= tiers.len() && tiers[(level - 1) as usize].get(crate::n!("Prestige")).i() == want {
            nn += 1;
        }
    }
    Some(nn as f64)
}

pub fn register(w: &mut World) {
    // The prismatic quests (PrismaticQuests): started here, claimed at phase 4's start when a subquest is done.
    reg(w, &["TFTTraitSubsystem::ActivatePrismaticQuest"], |w, _, a| {
        if let (Some(army), Value::Obj(t)) = (arg(a, 0).as_obj().filter(|x| is_army(x)).cloned(), arg(a, 1)) {
            prismatic_activate(w, &army, &t);
        }
        Value::None
    });
    {
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(|w: &World, _old, _new| prismatic_phase_four(w));
        w.listen_phase(crate::world::DELEGATE_PHASE_ENTERED + 4, &f);
    }
    // the army's quest entry of the trait, and its completed flag (kept on the army: @prismatic_quests)
    fn quest(a: &[Value]) -> Option<Value> {
        let army = arg(a, 0).as_obj().filter(|x| is_army(x)).cloned()?;
        let Value::Obj(t) = arg(a, 1) else { return None };
        let q = army.props().get(&n!("@prismatic_quests")).cloned();
        q.and_then(|v| v.as_struct().and_then(|s| s.borrow().get(&t.name).cloned()))
    }
    reg(w, &["TFTTraitSubsystem::IsTraitPrismaticQuestOwnedForArmy"], |_, _, a| Value::Bool(quest(a).is_some()));
    reg(w, &["TFTTraitSubsystem::IsTraitPrismaticQuestCompletedForArmy"], |_, _, a| Value::Bool(quest(a).is_some_and(|v| v.truthy())));
    {
        let mut cm = w.custom_magnitudes.borrow_mut();
        cm.insert(n!("TFTTotalTraitStarLevelMagnitude"), total_trait_star_level);
        cm.insert(n!("TFTNumActiveTraitsOnArmyMagnitude"), num_active_traits);
        cm.insert(n!("TFTNumTraitsAtTierOnArmyMagnitude"), num_traits_at_tier);
    }
    rule(w, &["TFTAddAlliesWithTraitsOfSource"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        let wanted: Vec<ObjRef> = if src.cls == n!("TFTTrait") {
            data_of(&src).into_iter().collect()
        } else {
            contributions(&src).into_values().map(|x| x.0).collect()
        };
        let dv = Value::Ext(data.clone());
        for t in wanted {
            let r2 = made_rule(
                w,
                n!("TFTAddAlliesWithTraitRule"),
                &[("TraitData", Value::Obj(t)), ("bIncludeSource", b(true)), ("bIncludeDead", b(r.get_n(crate::n!("bIncludeDead")).truthy()))],
            );
            evaluate_rule(w, &dv, &Value::Obj(r2));
        }
    });
    rule(w, &["TFTAddAlliesWithTraitRule"], |w, data, r| {
        let dv = Value::Ext(data.clone());
        let r1 = made_rule(w, n!("TFTAddAllAlliesTargetRule"), &[("bIncludeSource", b(r.get_n(crate::n!("bIncludeSource")).truthy())), ("bIncludeDead", b(r.get_n(crate::n!("bIncludeDead")).truthy()))]);
        evaluate_rule(w, &dv, &Value::Obj(r1));
        let r2 = made_rule(w, n!("TFTRemoveIfNotHasTraitTargetRule"), &[("TraitData", r.get_n(crate::n!("TraitData")))]);
        evaluate_rule(w, &dv, &Value::Obj(r2));
    });
    // TFTAddAlliesWithTraitWithinLevelBoundsRule: the source's army valid and TraitData set, the army's level in it
    // within [MinTraitLevel, MaxTraitLevel] -> TFTAddAllAlliesTargetRule (bIncludeSource copied) then
    // TFTRemoveIfNotHasTraitTargetRule (TraitData), each evaluated on the target data in order; else nothing.
    // Heartsteel's bonus manager has two of them.
    rule(w, &["TFTAddAlliesWithTraitWithinLevelBoundsRule"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        let t = r.get_n(crate::n!("TraitData"));
        if t.as_obj().is_none() {
            return;
        }
        let Some(army) = crate::natives_board::army_of(w, &src) else { return };
        let level = find_trait_actor(&Value::Obj(army), &t).map_or(0, |x| level_of(&x) as i64);
        if level < r.get_n(crate::n!("MinTraitLevel")).i() || level > r.get_n(crate::n!("MaxTraitLevel")).i() {
            return;
        }
        let dv = Value::Ext(data.clone());
        let r1 = made_rule(w, n!("TFTAddAllAlliesTargetRule"), &[("bIncludeSource", b(r.get_n(crate::n!("bIncludeSource")).truthy()))]);
        evaluate_rule(w, &dv, &Value::Obj(r1));
        let r2 = made_rule(w, n!("TFTRemoveIfNotHasTraitTargetRule"), &[("TraitData", t)]);
        evaluate_rule(w, &dv, &Value::Obj(r2));
    });
    // TFTAddEnemiesTargetingSourceTargetRule: TFTAddAllEnemiesTargetRule then TFTRemoveIfSourceNotTargeted, each
    // evaluated on the target data in order. Juggernaut's added durability asks it.
    rule(w, &["TFTAddEnemiesTargetingSourceTargetRule"], |w, data, _| {
        let dv = Value::Ext(data.clone());
        let r1 = made_rule(w, n!("TFTAddAllEnemiesTargetRule"), &[]);
        evaluate_rule(w, &dv, &Value::Obj(r1));
        let r2 = made_rule(w, n!("TFTRemoveIfSourceNotTargeted"), &[]);
        evaluate_rule(w, &dv, &Value::Obj(r2));
    });
    // TFTRemoveIfSourceNotTargeted: out a unit whose target is not the source (the saved target natives_more.rs
    // enemies_targeting reads: TFTNumberOfEnemiesTargetingMagnitude makes the same pair of rules)
    rule(w, &["TFTRemoveIfSourceNotTargeted"], |_, data, _| {
        let Some(src) = src_of(data) else { return };
        keep_live(data, |x| x.as_obj().and_then(actor).and_then(|e| act!(e).target()).is_some_and(|tg| Rc::ptr_eq(&tg, &src)));
    });
    // TFTAddAlliesWithoutTraitRule: TFTAddAllAlliesTargetRule with bIncludeSource and bIncludeDead copied, then
    // TFTRemoveIfHasTraitTargetRule with TraitData, as TFTAddAlliesWithTraitRule. Illbeats' Selfless rules set
    // bIncludeDead.
    rule(w, &["TFTAddAlliesWithoutTraitRule"], |w, data, r| {
        let dv = Value::Ext(data.clone());
        let r1 = made_rule(w, n!("TFTAddAllAlliesTargetRule"), &[("bIncludeSource", b(r.get_n(crate::n!("bIncludeSource")).truthy())), ("bIncludeDead", b(r.get_n(crate::n!("bIncludeDead")).truthy()))]);
        evaluate_rule(w, &dv, &Value::Obj(r1));
        let r2 = made_rule(w, n!("TFTRemoveIfHasTraitTargetRule"), &[("TraitData", r.get_n(crate::n!("TraitData")))]);
        evaluate_rule(w, &dv, &Value::Obj(r2));
    });
    rule(w, &["TFTRemoveIfNotHasTraitTargetRule"], |w, data, r| {
        let t = r.get_n(crate::n!("TraitData"));
        keep_live(data, |x| has_trait(w, x, &t));
    });
    rule(w, &["TFTRemoveIfHasTraitTargetRule"], |w, data, r| {
        let t = r.get_n(crate::n!("TraitData"));
        keep_live(data, |x| !has_trait(w, x, &t));
    });
    rule(w, &["TFTRemoveIfNotHasAnyTraitsTargetRule"], |w, data, r| {
        let ts = r.get_n(crate::n!("TraitData")).items();
        keep_live(data, |x| ts.iter().any(|t| has_trait(w, x, t)));
    });

    reg(w, &["TFTTraitBlueprintFunctionLibrary::GetTraitActorForArmy"], |w, _, a| trait_actor(w, &arg(a, 0), &arg(a, 1)).map(Value::Obj).unwrap_or(Value::None));
    // GetTraitTags(data): a trait data's TraitTags; anything else: an empty container.
    reg(w, &["TFTTraitSubsystem::GetTraitTags"], |w, _, a| match arg(a, 0).as_obj() {
        Some(d) if w.image.is_a(d.cls, n!("TFTTraitData")) => d.get_n(crate::n!("TraitTags")),
        _ => st(&[("GameplayTags", Value::new_list(Vec::new())), ("ParentTags", Value::new_list(Vec::new()))]),
    });
    reg(w, &["TFTTraitSubsystem::GetTraitLevelForArmy"], |_, _, a| int(find_trait_actor(&arg(a, 0), &arg(a, 1)).map_or(0, |x| level_of(&x) as i64)));
    // GetTraitLevelForActor(actor, trait): the trait level of the actor's army (the actor itself when it is an army).
    reg(w, &["TFTTraitSubsystem::GetTraitLevelForActor"], |w, _, a| {
        let army = arg(a, 0).as_obj().and_then(|o| army_of(w, o)).map(Value::Obj).unwrap_or(Value::None);
        int(find_trait_actor(&army, &arg(a, 1)).map_or(0, |x| level_of(&x) as i64))
    });
    // TryAddRelatedDataToTraitInArmy(data, owner, trait, army, tag) -> bool: the army's trait actor gets the data and
    // the answer is true; no actor: false. Heavenscale's items. The list feeds the trait's tooltip; no script reads
    // it: kept on the trait actor's @related_data.
    reg(w, &["TFTTraitSubsystem::TryAddRelatedDataToTraitInArmy"], |_, _, a| match find_trait_actor(&arg(a, 3), &arg(a, 2)) {
        Some(t) => {
            let mut l = t.props().get(&n!("@related_data")).cloned().unwrap_or(Value::None).items();
            l.push(arg(a, 0));
            t.set(n!("@related_data"), Value::new_list(l));
            Value::Bool(true)
        }
        None => Value::Bool(false),
    });
    // GetTraitCountRequiredForLevel(trait, level, >result, >count): a valid data and 1 <= level <= its number of
    // tiers: result 0 (exists) and that tier's Threshold; else result 1 and 0. Phantom Splash asks it for level 1.
    reg(w, &["TFTTraitSubsystem::GetTraitCountRequiredForLevel"], |w, _, a| {
        let level = arg(a, 1).i();
        let tiers = arg(a, 0).as_obj().map(|t| tiers_in(w, t)).unwrap_or_default();
        if level >= 1 && level as usize <= tiers.len() {
            out(a, 2, int(0));
            out(a, 3, int(tiers[(level - 1) as usize].get(crate::n!("Threshold")).i()));
        } else {
            out(a, 2, int(1));
            out(a, 3, int(0));
        }
        Value::None
    });
    reg(w, &["TFTTraitSubsystem::GetTraitCountAndLevelForArmy"], |_, _, a| {
        let t = find_trait_actor(&arg(a, 0), &arg(a, 1));
        out(a, 2, int(t.as_ref().map_or(0, |x| x.props().get(&n!("TraitCount")).map_or(0, |v| v.i()))));
        out(a, 3, int(t.as_ref().map_or(0, |x| level_of(x) as i64)));
        Value::None
    });
    reg(w, &["TFTTraitSubsystem::GetAllActiveTraitsForArmy"], |_, _, a| Value::new_list(active_traits(&arg(a, 0)).into_iter().map(Value::Obj).collect()));
    // GetAllContributedTraitsForArmy: the army's trait actors with a count or a level above 0; an actor
    // GetTraitActorForArmy made for a trait nobody counts is left out
    reg(w, &["TFTTraitSubsystem::GetAllContributedTraitsForArmy"], |_, _, a| {
        Value::new_list(army_traits(&arg(a, 0)).into_iter().filter(|t| t.get_n(n!("TraitCount")).i() > 0 || level_of(t) > 0.0).map(Value::Obj).collect())
    });
    reg(w, &["TFTTraitSubsystem::ActorHasTrait"], |w, _, a| {
        let (u, t) = (arg(a, 0), arg(a, 1));
        b(if arg(a, 2).truthy() { has_trait(w, &u, &t) } else { has_trait_itself(w, &u, &t) })
    });
    reg(w, &["TFTTraitSubsystem::GetTraitDatasForActor"], |_, _, a| match arg(a, 0).as_obj().filter(|o| is_actor(o)) {
        Some(u) => Value::new_list(contributions(u).into_values().map(|x| Value::Obj(x.0)).collect()),
        None => Value::new_list(Vec::new()),
    });
    // GetActorsInArmyWithTrait(army, trait, places): over the army's own entries, bit 0 of the places the board
    // entries, bit 1 the bench entries, each list in entry order; an actor is kept when it has the trait. No test of
    // life: a unit dead in this fight stays its army's board entry and is listed (Virtuoso's damage amp still reaches
    // it).
    // In a fight the board entries are the army's units of the board, the fallen too (natives_board::army_units). A
    // fight set up alone lists no bench (bit 1): every call asks for the board.
    reg(w, &["TFTTraitSubsystem::GetActorsInArmyWithTrait"], |w, _, a| {
        let (army, t, places) = (arg(a, 0), arg(a, 1), arg(a, 2).i());
        let Some(army) = army.as_obj().filter(|x| is_army(x)).cloned() else { return Value::new_list(Vec::new()) };
        let with = |u: &ObjRef| has_trait(w, &Value::Obj(u.clone()), &t);
        if let Some(own) = crate::natives_board::army_entries(&army) {
            let mut l: Vec<Value> = Vec::new();
            for (bit, place) in [(1, crate::natives_board::BOARD), (2, crate::natives_board::BENCH)] {
                if places & bit != 0 {
                    l.extend(own.iter().filter(|e| e.1 == place && with(&e.0)).map(|e| Value::Obj(e.0.clone())));
                }
            }
            return Value::new_list(l);
        }
        let e = actor(&army).unwrap();
        let Some(bd) = act!(e).board() else { return Value::new_list(Vec::new()) };
        if places & 1 == 0 {
            return Value::new_list(Vec::new());
        }
        let team = act!(e).team.get();
        let mut mine: Vec<ObjRef> = bd
            .all_units()
            .into_iter()
            .filter(|u| {
                actor(u).map_or(false, |x| {
                    let a = act!(x);
                    a.team.get() == team && !a.destroyed.get() && (!a.left.get() || a.asc.tags.has(n!("Damage.Status.Dead")))
                })
            })
            .collect();
        mine.sort_by_key(|v| v.props().get(&n!("@army_index")).map(|x| x.i()).unwrap_or(1 << 20));
        Value::new_list(mine.into_iter().filter(|u| with(u)).map(Value::Obj).collect())
    });
    // DataGrantsTrait: an item data one of whose effects' trait component names the trait (an emblem).
    reg(w, &["TFTTraitSubsystem::DataGrantsTrait"], |w, _, a| b(arg(a, 0).as_obj().is_some_and(|d| crate::shop_events::item_grants_trait(w, d, &arg(a, 1)))));
    reg(w, &["TFTTraitSubsystem::DataHasTrait"], |w, _, a| {
        let (d, t) = (arg(a, 0), arg(a, 1));
        let Value::Obj(d) = d else { return b(false) };
        b(crate::variation::of(w).component(&d, crate::n!("TraitComponent")).get(crate::n!("ContributionEntries")).items().iter().any(|e| is(&e.get(crate::n!("TraitData")), &t)))
    });
    reg(w, &["TFTTrait::GetTraitData"], |_, c, _| c.obj.as_ref().and_then(data_of).map(Value::Obj).unwrap_or(Value::None));
    reg(w, &["TFTTrait::GetTraitCount"], |_, c, _| int(c.obj.as_ref().filter(|o| is_actor(o)).map_or(0, |o| o.props().get(&n!("TraitCount")).map_or(0, |v| v.i()))));
    reg(w, &["TFTTrait::GetArmyForTrait"], |w, c, _| match c.obj.as_ref().filter(|o| is_actor(o)) {
        Some(o) => army_of(w, o).map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    });
    reg(w, &["TFTTraitSubsystem::GetTraitTierFromLevel"], |w, _, a| {
        let tiers = arg(a, 0).as_obj().map(|t| tiers_in(w, t)).unwrap_or_default();
        let level = arg(a, 1).i();
        int(if 0 < level && level as usize <= tiers.len() { tiers[(level - 1) as usize].get(crate::n!("Prestige")).i() } else { 0 })
    });
    reg(w, &["TFTTraitSubsystem::IsTraitUnlocked"], |_, _, _| b(true));
    reg(w, &["TFTTraitSubsystem::ForceUpdateTraitUnlockStateForArmy"], |w, _, a| {
        if let (Some(army), Value::Obj(t)) = (arg(a, 0).as_obj().filter(|x| is_army(x)).cloned(), arg(a, 1)) {
            force_unlock_update(w, &army, &t);
        }
        Value::None
    });
    reg(w, &["TFTTraitSubsystem::UpdateDynamicTraitContribution"], |w, _, a| {
        if let (Some(u), Value::Obj(t)) = (arg(a, 0).as_obj().filter(|o| is_actor(o)), arg(a, 1)) {
            update_dynamic_contribution(w, u, &t, arg(a, 2).i(), opt(a, 3, b(false)).truthy());
        }
        Value::None
    });
    // Sona asks it for K/DA as she swaps her form.
    reg(w, &["TFTTraitSubsystem::GetDynamicTraitContribution"], |_, _, a| match (arg(a, 0).as_obj(), arg(a, 1)) {
        (Some(u), Value::Obj(t)) => int(dynamic_contribution(u, &t)),
        _ => int(0),
    });
}
