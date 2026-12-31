//! Set 19's champion unlocks (TFTUnlockPlayerSubsystem):
//!
//! - The unlockable champions: the datas carrying a TFTUnlockDataComponent, sorted by their shop tier, then by name.
//! - When an army is made (start): for each whose component's bIsUnlockable is set: each UnlockInfo.UnlockConditions quest is
//!   activated for the player and a progress entry {data, not unlocked} is added; then the
//!   UnlockMilestoneInfo.IndependentMilestones abilities are given to the army. What tries an entry: the CombatDeparture phase
//!   (12: the entries whose bEvaluateConditionsPostCombat is set), the army's Level change (the others), a condition quest
//!   completed (its entry, when not post-combat).
//! - The try: an unlocked entry stays; else, forced, or the level check (the army's Level + 0.5 floored >= LevelRequired,
//!   sticky once true) and every condition quest complete (its progress at its requirement; none: complete): the entry is
//!   unlocked, the data queued as a recent unlock, its condition quests ended, the match's count of players who unlocked it
//!   raised (the shop's three-star weight reduction asks for it), the unlock broadcast. An eliminated player's is refused, a
//!   forced unlock included.
//! - IsActorUnlocked: a data that is not unlockable (the unlock config's bEnableUnlocks and the component's flag) is unlocked;
//!   else its entry's flag.
//! - TryGetRecentUnlockedChampion: the queue's last is popped; found when its row of the shop's pool STARTS with a copy (those
//!   left are not asked). RemoveActorFromUnlockShopQueue: every copy leaves the queue. ForceUnlockActor: the entry tried,
//!   forced. GetLevelRequiredForActor: LevelRequired. GetIfActorNeedsToBeFielded: bEvaluateConditionsPostCombat.
//! - TFTUnlockDataTableFilter: with the context's army, IsActorUnlocked for that player; with none, every unlockable data
//!   refused; the match's shop (tft-match shop.rs Filter::Unlock) asks Army.unlocked, kept here by sync_army, and the
//!   unlockable datas noted at start.
//!
//! The calls that only serve the display are not kept. The unlocks start after the player army data's abilities are given; the
//! quest-completed binding is bound after the unlock quests are activated (quests.rs bind_unlock).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::py::*;
use crate::value::*;
use crate::vm::Ctx;
use crate::world::World;
use crate::natives_gas::new_task;

struct Entry {
    data: ObjRef,
    comp: ObjRef,
    unlocked: Cell<bool>,
    level_ok: Cell<bool>,
    /// its condition quests and LevelRequired, read once (shown.rs asks at every decision)
    asks: (Vec<ObjRef>, i64),
    /// the independent milestones reached (HandleIndependentMilestoneReached)
    milestones: Cell<i32>,
}

impl Entry {
    fn info(&self) -> Value {
        self.comp.get_n(n!("UnlockInfo"))
    }
    fn post_combat(&self) -> bool {
        self.info().get(n!("bEvaluateConditionsPostCombat")).truthy()
    }
    fn conditions(&self) -> Vec<ObjRef> {
        self.info().get(n!("UnlockConditions")).items().iter().filter_map(|q| q.as_obj().cloned()).collect()
    }
}

/// One player's unlock subsystem.
struct State {
    army: ObjRef,
    entries: Vec<Rc<Entry>>,
    /// the recent unlocks, the last popped first
    recent: RefCell<Vec<ObjRef>>,
    /// the army's Level the last time it was looked at (the Level change binding)
    level: Cell<f64>,
    /// the order the armies started in
    order: usize,
}

#[derive(Default)]
struct Part {
    by_army: RefCell<HashMap<usize, Rc<State>>>,
    /// the match's count of players who unlocked each data
    counts: RefCell<HashMap<Name, i64>>,
    /// each army's TFTAbilityTask_WaitForUnitUnlocked tasks; kept apart from State: the unlock quests' abilities bind them
    /// while start activates the quests
    waits: RefCell<HashMap<usize, Vec<std::rc::Weak<WaitUnlock>>>>,
}

/// TFTAbilityTask_WaitForUnitUnlocked: OnUnlock(ActorData) when the player unlocks a champion, whether its ability is active or
/// not
pub struct WaitUnlock {
    base: TaskBase,
}
crate::task_obj!(WaitUnlock, "WaitUnlock");

impl Task for WaitUnlock {
    fn base(&self) -> &TaskBase {
        &self.base
    }
}

fn part(w: &World) -> Rc<Part> {
    w.part::<Part>("unlocks")
}

fn state(w: &World, army: &ObjRef) -> Option<Rc<State>> {
    part(w).by_army.borrow().get(&(Rc::as_ptr(army) as usize)).cloned()
}

/// Are unlocks on (the TFTUnlockConfig's bEnableUnlocks)?
pub fn enabled(w: &World) -> bool {
    let path = *w.image.memo("unlock config path", || {
        w.image.raw_order.iter().copied().find(|p| {
            let s = p.as_str();
            s.contains(".Default__") && w.image.raw.get(p).map_or(false, |r| r["props"]["NativeClass"]["@c"].as_str() == Some("TFTUnlockConfig"))
        })
    });
    path.and_then(|p| w.image.object(p)).map_or(false, |c| c.get_n(n!("bEnableUnlocks")).truthy())
}

/// The data's TFTUnlockDataComponent.
fn component(data: &ObjRef) -> Option<ObjRef> {
    data.get_n(n!("UnlockDataComponent")).as_obj().cloned().filter(|c| c.cls == n!("TFTUnlockDataComponent"))
}

/// IsActorDataUnlockable.
pub fn unlockable(w: &World, data: &ObjRef) -> bool {
    enabled(w) && component(data).map_or(false, |c| c.get_n(n!("bIsUnlockable")).truthy())
}

/// The datas with a TFTUnlockDataComponent, by shop tier, then by name.
fn unlockable_datas(w: &World) -> Vec<ObjRef> {
    let paths = w.image.memo("unlockable datas", || {
        let mut out: Vec<Name> = Vec::new();
        for p in &w.image.raw_order {
            let Some(r) = w.image.raw.get(p) else { continue };
            if r["class"].as_str() != Some("TFTUnlockDataComponent") {
                continue;
            }
            if let Some(o) = r["outer"].as_str() {
                out.push(Name::new(o));
            }
        }
        out
    });
    let mut datas: Vec<ObjRef> = paths.iter().filter_map(|p| w.image.object(*p)).filter(|d| component(d).is_some()).collect();
    let tier = |d: &ObjRef| d.get_n(n!("ShopComponent")).get(n!("ShopTier")).i();
    datas.sort_by(|a, b| tier(a).cmp(&tier(b)).then_with(|| a.name.as_str().to_lowercase().cmp(&b.name.as_str().to_lowercase())));
    datas
}

fn army_level(army: &ObjRef) -> f64 {
    asc_of(army).map_or(0.0, |s| s.value(n!("Level")))
}

/// The match's shop learns which datas are unlockable (the unlock filter with no army refuses them):
/// at the match's start, before any pick, so the answer does not depend on when a player's unlocks started.
pub fn note_unlockable_datas(w: &World) {
    if !enabled(w) {
        return;
    }
    for d in unlockable_datas(w) {
        if component(&d).is_some_and(|c| c.get_n(n!("bIsUnlockable")).truthy()) {
            tft_match::shop::note_data_unlockable(tft_match::Name::new(d.name.as_str()));
        }
    }
}

/// The unlocks of an army start: once.
pub fn start(w: &World, army: &ObjRef) {
    if !enabled(w) || state(w, army).is_some() {
        return;
    }
    let mut entries = Vec::new();
    for d in unlockable_datas(w) {
        let Some(comp) = component(&d) else { continue };
        if !comp.get_n(n!("bIsUnlockable")).truthy() {
            continue;
        }
        // the match's shop refuses it when a pick has no army (tft-match shop.rs Filter::Unlock)
        tft_match::shop::note_data_unlockable(tft_match::Name::new(d.name.as_str()));
        let info = comp.get_n(n!("UnlockInfo"));
        let asks = (info.get(n!("UnlockConditions")).items().iter().filter_map(|q| q.as_obj().cloned()).collect(), info.get(n!("LevelRequired")).i());
        entries.push(Rc::new(Entry { data: d.clone(), comp: comp.clone(), asks, unlocked: Cell::new(false), level_ok: Cell::new(false), milestones: Cell::new(0) }));
    }
    // the state is made whole before the walk, so an entry asked for during it is there and not unlocked
    let st = Rc::new(State { army: army.clone(), entries, recent: RefCell::new(Vec::new()), level: Cell::new(army_level(army)), order: part(w).by_army.borrow().len() });
    part(w).by_army.borrow_mut().insert(Rc::as_ptr(army) as usize, st.clone());
    if std::env::var_os("TFT_UNLOCK_LOG").is_some() {
        eprintln!("unlocks start army {:x}: {} entries, stage {}-{}", Rc::as_ptr(army) as usize, st.entries.len(), w.stage.get(), w.round.get());
    }
    // entry by entry: its condition quests activated, then its milestone abilities: each a spec at level 1, its source the
    // army, given to the army's ability system and tried once unless its instance is already active
    for e in &st.entries {
        for q in e.conditions() {
            crate::quests::activate(w, Some(army), &q);
        }
        let Some(s) = asc_of(army) else { continue };
        for r in e.comp.get_n(n!("UnlockInfo")).get(n!("UnlockMilestoneInfo")).get(n!("IndependentMilestones")).items().into_iter().filter(|r| !r.is_none()) {
            if let Some(nm) = crate::units::ability_name(&r) {
                if let Some(spec) = s.give_ability(w, nm, 1, Some(reference_params(w, &r)), Some(army.clone())) {
                    if !spec.instances.borrow().iter().any(|i| crate::asc::ability_of(i).is_some_and(|x| x.active.get())) {
                        s.try_activate(w, &spec, None);
                    }
                }
            }
        }
    }
    // then the bindings: the quests' completion among them, after the quests
    crate::quests::bind_unlock(w, army);
}

/// Level + 0.5 floored reaches LevelRequired; once true it stays.
fn level_check(e: &Entry, army: &ObjRef) -> bool {
    if e.level_ok.get() {
        return true;
    }
    let level = (army_level(army) as f32 + 0.5).floor() as i64;
    let ok = e.info().get(n!("LevelRequired")).i() <= level;
    e.level_ok.set(ok);
    ok
}

/// Every condition quest complete (none: complete).
fn quests_done(w: &World, army: &ObjRef, e: &Entry) -> bool {
    e.conditions().iter().all(|q| crate::quests::is_complete(w, Some(army), q))
}

/// The try: an army whose player is gone or eliminated unlocks nothing more, forced or not.
fn try_unlock(w: &World, st: &State, e: &Entry, force: bool) -> bool {
    if e.unlocked.get() {
        return true;
    }
    if crate::natives_gaps::player_out(w, crate::natives_more::player_of(w, &st.army).as_ref()) {
        return false;
    }
    if !(force || (level_check(e, &st.army) && quests_done(w, &st.army, e))) {
        return false;
    }
    e.unlocked.set(true);
    if std::env::var_os("TFT_UNLOCK_LOG").is_some() {
        eprintln!("unlock {} army {:x} stage {}-{} t {:.1}{}", e.data.name, Rc::as_ptr(&st.army) as usize, w.stage.get(), w.round.get(), w.now.get(), if force { " forced" } else { "" });
    }
    st.recent.borrow_mut().push(e.data.clone());
    for q in e.conditions() {
        crate::quests::end(w, Some(&st.army), &q);
    }
    *part(w).counts.borrow_mut().entry(e.data.name).or_insert(0) += 1;
    // the unlock broadcast: the listeners from the last bound
    let waits: Vec<Rc<WaitUnlock>> = part(w).waits.borrow().get(&(Rc::as_ptr(&st.army) as usize)).map_or(Vec::new(), |v| v.iter().rev().filter_map(|t| t.upgrade()).collect());
    for t in waits {
        t.base.fire_unasked(w, n!("OnUnlock"), &[Value::Obj(e.data.clone())]); // (whether its ability is active or not)
    }
    true
}

/// A condition quest of the army was completed: the first entry it is a condition of, when it is not evaluated after combat.
pub fn quest_completed(w: &World, army: &ObjRef, quest: &ObjRef) {
    let Some(st) = state(w, army) else { return };
    let Some(e) = st.entries.iter().find(|e| e.conditions().iter().any(|q| Rc::ptr_eq(q, quest))).cloned() else { return };
    if !e.post_combat() {
        try_unlock(w, &st, &e, false);
    }
}

/// The CombatDeparture phase: every army's post-combat entries are tried, the player whose unlocks started last first.
pub fn combat_departure(w: &World) {
    let mut states: Vec<Rc<State>> = part(w).by_army.borrow().values().cloned().collect();
    states.sort_by_key(|s| std::cmp::Reverse(s.order));
    for st in states {
        for e in &st.entries {
            if e.post_combat() {
                try_unlock(w, &st, e, false);
            }
        }
    }
}

/// The army's Level changed: the entries not evaluated after combat are tried.
pub fn level_seen(w: &World, army: &ObjRef) {
    let Some(st) = state(w, army) else { return };
    let level = army_level(army);
    if level == st.level.get() {
        return;
    }
    st.level.set(level);
    for e in &st.entries {
        if !e.post_combat() {
            try_unlock(w, &st, e, false);
        }
    }
}

/// The independent milestones the army reached for an unlockable data (HandleIndependentMilestoneReached).
pub fn milestones(w: &World, army: &ObjRef, data: &ObjRef) -> i32 {
    state(w, army).and_then(|st| st.entries.iter().rev().find(|e| Rc::ptr_eq(&e.data, data)).map(|e| e.milestones.get())).unwrap_or(0)
}

/// The army's unlockable champions as the player's unlock panel shows them (shown.rs); `quests`: its active quests; `bar`: shown.rs unlock_progress.
pub fn listed(w: &World, army: &ObjRef, quests: &[(ObjRef, f32, bool)], bar: bool, out: &mut Vec<crate::shown::UnlockShown>) {
    let Some(st) = state(w, army) else { return };
    out.extend(st.entries.iter().map(|e| {
        let unlocked = e.unlocked.get();
        let of = |q: &ObjRef| quests.iter().find(|x| Rc::ptr_eq(&x.0, q)).map_or(0.0, |x| x.1);
        let progress = if unlocked { 1.0 } else { crate::shown::unlock_progress(e.asks.0.iter().map(of), bar) };
        crate::shown::UnlockShown { data: e.data.name, unlocked, progress, level: e.asks.1 }
    }));
}

/// Is the quest one of the army's unlock conditions?
pub fn is_condition(w: &World, army: &ObjRef, quest: &ObjRef) -> bool {
    state(w, army).is_some_and(|st| st.entries.iter().any(|e| e.asks.0.iter().any(|q| Rc::ptr_eq(q, quest))))
}

/// IsActorUnlocked for the army's player. An army whose unlocks never started (a fight outside the match's world, an army
/// without a player) has every champion unlocked; there it decides a reward at most.
pub fn is_unlocked(w: &World, army: &ObjRef, data: &ObjRef) -> bool {
    if !unlockable(w, data) {
        return true;
    }
    let Some(st) = state(w, army) else { return true };
    // no progress entry for an unlockable data: true
    st.entries.iter().find(|e| Rc::ptr_eq(&e.data, data)).map_or(true, |e| e.unlocked.get())
}

/// The match's army follows: the shop's Filter::Unlock holds back what this player has not unlocked.
pub fn sync_army(w: &World, army: &ObjRef, to: &mut tft_match::shop::Army) {
    let Some(st) = state(w, army) else { return };
    to.unlocks_on = true;
    for e in &st.entries {
        if e.unlocked.get() {
            to.unlocked.insert(tft_match::Name::new(e.data.name.as_str()));
        }
        // the unlock weight modifiers' inputs (tft-match shop.rs modified): unlockable, and the match's count
        if unlockable(w, &e.data) {
            to.unlockable.insert(tft_match::Name::new(e.data.name.as_str()));
        }
    }
    to.unlock_players = part(w).counts.borrow().iter().map(|(k, v)| (tft_match::Name::new(k.as_str()), *v)).collect();
}

/// The unlocks of the player whose orb is being opened, in a world with no army of its (match_loot.rs: the pick is made for the
/// player's army): (the unlockable champions, those the player has unlocked).
#[derive(Default)]
pub struct PickUnlocks(pub RefCell<Option<(BTreeSet<tft_match::Name>, BTreeSet<tft_match::Name>)>>);

/// The table filter TFTUnlockDataTableFilter. With no army in the context every unlockable data is refused.
fn unlock_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    match crate::tables::context_army(w, ctx).as_obj() {
        Some(a) if crate::natives_board::is_army(a) && state(w, a).is_some() => is_unlocked(w, a, data),
        Some(a) if crate::natives_board::is_army(a) => true,
        _ => match w.part::<PickUnlocks>("pick unlocks").0.borrow().as_ref() {
            Some((unlockable, unlocked)) => {
                let d = tft_match::Name::new(data.name.as_str());
                !unlockable.contains(&d) || unlocked.contains(&d)
            }
            None => !unlockable(w, data),
        },
    }
}

/// The rows of Baron Nashor's instruments the army may be offered now: DF_BaronNashor19_EnsembleFilter_C's test
/// but for the shop's own slots (tft-match shop.rs Filter::Ensemble asks those as it fills). From stage 2 on; Malzahar's
/// unique trait active, its Stack2 not 1; Baron Nashor not unlocked; Malzahar fielded in the last fight; and the army
/// without that instrument's tag (the filter object's ChampDataTagMap at its Champ Data Asset).
pub fn ensemble_rows(w: &World, army: &ObjRef, stage: i64, fielded: &[(Name, u32)]) -> BTreeSet<tft_match::Name> {
    let none = BTreeSet::new();
    if stage <= 1 || !fielded.iter().any(|x| x.0 == n!("DA_Malzahar19")) {
        return none;
    }
    let object = |p: &str| w.image.object(Name::new(p));
    let (Some(own), Some(baron)) = (object("/Set_19/Champions/Malzahar/UniqueTrait/DA_Malzahar19_UniqueTrait.DA_Malzahar19_UniqueTrait"), object("/Set_19/Champions/BaronNashor/BaronNashor/DA_BaronNashor19.DA_BaronNashor19")) else { return none };
    let Some(t) = crate::traits::find_trait_actor(&Value::Obj(army.clone()), &Value::Obj(own)).and_then(|a| asc_of(&a)) else { return none };
    if t.value(n!("Level")) <= 0.0 || t.value(n!("Stack2")) == 1.0 || state(w, army).is_some() && is_unlocked(w, army, &baron) {
        return none;
    }
    let (Some(table), Some(s)) = (object("/Set_19/Shared/DataTables/DT_19_BaronTable.DT_19_BaronTable"), asc_of(army)) else { return none };
    let mut rows = BTreeSet::new();
    for r in table.get_n(n!("Rows")).items() {
        for f in r.get(n!("DataFilters")).items().iter().filter_map(|f| f.as_obj().cloned()).filter(|f| f.cls == n!("DF_BaronNashor19_EnsembleFilter_C")) {
            let asset = f.get_n(n!("Champ Data Asset"));
            let tag = match f.get_n(n!("ChampDataTagMap")) {
                Value::Map(m) => m.borrow().iter().find(|(k, _)| is(&thaw(k), &asset)).map(|(_, v)| crate::tags::name_of(v)),
                _ => None,
            };
            if let (Some(tag), Some(d)) = (tag, crate::tables::loaded(w, &r.get(n!("Data")))) {
                if !s.tags.has(tag) {
                    rows.insert(tft_match::Name::new(d.name.as_str()));
                }
            }
        }
    }
    rows
}

/// The army a native of the subsystem serves: the per-army subsystem's (`@army`), else the active army.
fn army_of_call(w: &World, c: &Ctx) -> Option<ObjRef> {
    c.obj.as_ref().and_then(|o| o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())).or_else(|| crate::natives_shop::active_army(w))
}

fn unlock_sub(w: &World, army: Option<&ObjRef>) -> ObjRef {
    let cls = n!("TFTUnlockPlayerSubsystem");
    let Some(a) = army else { return w.subsystem(cls) };
    if let Some(Value::Obj(s)) = a.props().get(&n!("@unlock_sub")).cloned() {
        return s;
    }
    let s = w.make_obj(cls, Name::new(&format!("TFTUnlockPlayerSubsystem_{}", w.handle())), w.image.class_defaults(cls), None);
    s.set(n!("@army"), Value::Obj(a.clone()));
    a.set(n!("@unlock_sub"), Value::Obj(s.clone()));
    s
}

fn info_of(data: &Value) -> Value {
    data.as_obj().and_then(component).map_or(Value::None, |c| c.get_n(n!("UnlockInfo")))
}

pub fn register(w: &mut World) {
    crate::tables::add_filter(w, n!("TFTUnlockDataTableFilter"), unlock_filter);
    // GetUnlockSubsystem(Player): none without a player, so what a script asks of it is false
    // (GA_BaronNashor19_GrantInstrument_C on a ghost army's charm)
    reg(w, &["TFTUnlockPlayerSubsystem::GetUnlockSubsystem"], |w, _, a| {
        if arg(a, 0).is_none() {
            return Value::None;
        }
        let army = arg(a, 0).as_obj().and_then(|o| crate::natives_shop::army_from_obj(w, o)).or_else(|| crate::natives_shop::active_army(w));
        Value::Obj(unlock_sub(w, army.as_ref()))
    });
    reg(w, &["TFTAbilityTask_WaitForUnitUnlocked::WaitForUnitUnlocked"], |w, _, a| {
        let army = arg(a, 1).as_obj().and_then(|o| crate::natives_shop::army_from_obj(w, o)).or_else(|| crate::natives_shop::active_army(w));
        let (o, t) = new_task(w, n!("TFTAbilityTask_WaitForUnitUnlocked"), &arg(a, 0), |base| WaitUnlock { base });
        if let Some(army) = army {
            part(w).waits.borrow_mut().entry(Rc::as_ptr(&army) as usize).or_default().push(Rc::downgrade(&t));
        }
        Value::Obj(o)
    });
    reg(w, &["TFTUnlockPlayerSubsystem::IsActorDataUnlockable"], |w, _, a| b(arg(a, 0).as_obj().map_or(false, |d| unlockable(w, d))));
    reg(w, &["TFTUnlockPlayerSubsystem::IsActorUnlocked"], |w, c, a| {
        let Some(d) = arg(a, 0).as_obj().cloned() else { return b(false) };
        match army_of_call(w, c) {
            Some(army) => b(is_unlocked(w, &army, &d)),
            None => b(true),
        }
    });
    reg(w, &["TFTUnlockPlayerSubsystem::GetLevelRequiredForActor"], |_, _, a| int(info_of(&arg(a, 0)).get(n!("LevelRequired")).i()));
    reg(w, &["TFTUnlockPlayerSubsystem::GetIfActorNeedsToBeFielded"], |_, _, a| b(info_of(&arg(a, 0)).get(n!("bEvaluateConditionsPostCombat")).truthy()));
    reg(w, &["TFTUnlockPlayerSubsystem::ForceUnlockActor"], |w, c, a| {
        let (Some(d), Some(army)) = (arg(a, 0).as_obj().cloned(), army_of_call(w, c)) else { return Value::None };
        if let Some(st) = state(w, &army) {
            for e in st.entries.iter().filter(|e| Rc::ptr_eq(&e.data, &d)) {
                try_unlock(w, &st, e, true);
            }
        }
        Value::None
    });
    // HandleIndependentMilestoneReached(ActorData, Ability): the last entry whose data is ActorData: its milestone count + 1,
    // then the ability ended (not cancelled) when it is valid. No entry: nothing, the ability runs on. Callers: Rakan's
    // GA_UnlockAbility_Rakan19_WinStreakMilestone_C / _LossStreakMilestone_C.
    reg(w, &["TFTUnlockPlayerSubsystem::HandleIndependentMilestoneReached"], |w, c, a| {
        let (Some(d), Some(army)) = (arg(a, 0).as_obj().cloned(), army_of_call(w, c)) else { return Value::None };
        let Some(st) = state(w, &army) else { return Value::None };
        let Some(e) = st.entries.iter().rev().find(|e| Rc::ptr_eq(&e.data, &d)).cloned() else { return Value::None };
        e.milestones.set(e.milestones.get() + 1);
        if let Some(inst) = arg(a, 1).as_obj().cloned() {
            if let Some(ab) = ability_of(&inst) {
                ab.asc().end_ability(w, &inst, false);
            }
        }
        Value::None
    });
    reg(w, &["TFTUnlockPlayerSubsystem::RemoveActorFromUnlockShopQueue"], |w, c, a| {
        let (Some(d), Some(army)) = (arg(a, 0).as_obj().cloned(), army_of_call(w, c)) else { return Value::None };
        if let Some(st) = state(w, &army) {
            st.recent.borrow_mut().retain(|x| !Rc::ptr_eq(x, &d));
        }
        Value::None
    });
    reg(w, &["TFTUnlockPlayerSubsystem::TryGetRecentUnlockedChampion"], |w, c, a| {
        out(a, 0, b(false));
        let Some(army) = army_of_call(w, c) else { return Value::None };
        let Some(st) = state(w, &army) else { return Value::None };
        let Some(d) = st.recent.borrow_mut().pop() else { return Value::None };
        let starts = crate::natives_shop::shop_for(w, c).and_then(|s| s.pool_start(&d)).unwrap_or(0);
        out(a, 0, b(0 < starts));
        Value::Obj(d)
    });
}
