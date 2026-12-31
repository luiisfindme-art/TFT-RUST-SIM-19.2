//! The fights' results in a player's army world: WaitForRoundResult, WaitForCombatResolved and WaitForPlayerDeath as
//! tasks, GetLastPlayerCombatResult and GetLastInterestEarned answered from the match, and what the match frame sends
//! (tft-match frame.rs -> charms_results.rs).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_board::is_army;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::value::*;
use crate::world::World;

pub const LOSS_STREAK: u8 = 0;
pub const NO_STREAK: u8 = 1;
pub const WIN_STREAK: u8 = 2;
/// ETFTRoundType: the Type of every round that has fights
pub const COMBAT: i64 = 3;
/// one frame of the army's world
pub const FRAME: f64 = crate::world::FRAME;

/// What the match's frame says of the world's player: set by PlayerCharms::sync (charms_match.rs) whenever the match
/// is reachable, put into the army's world when it is made. A world without it (a fight's) answers 0.
#[derive(Default)]
pub struct MatchResults {
    pub on: Cell<bool>,
    /// the result of the player's last entry (frame.rs Entry.result), 0 for none
    pub last_result: Cell<i64>,
    /// Player.last_interest
    pub last_interest: Cell<i64>,
}

/// The match's numbers of a player into its results part.
pub fn sync_results(r: &MatchResults, p: &tft_match::frame::Player) {
    r.on.set(true);
    r.last_result.set(p.entries.iter().rev().find(|e| e.result != 0).map_or(0, |e| e.result as i64));
    r.last_interest.set(p.last_interest);
}

#[derive(Default)]
struct Waiting {
    round_result: RefCell<Vec<Rc<WaitRoundResult>>>,
    combat_resolved: NativeList<WaitCombatResolved>,
    player_death: NativeList<WaitPlayerDeath>,
}

/// A list of listeners told from the last entry to the first. A task that ends takes itself out and the last entry
/// fills the gap at once; while the list is told its place stays, empty, and after the walk the list is gone over
/// from the front, each empty place taking the last entry, which is looked at next.
struct NativeList<T> {
    list: RefCell<Vec<Rc<T>>>,
    telling: Cell<u32>,
}

impl<T> Default for NativeList<T> {
    fn default() -> Self {
        NativeList { list: RefCell::new(Vec::new()), telling: Cell::new(0) }
    }
}

impl<T: Task> NativeList<T> {
    fn remove(&self, me: *const T) {
        if self.telling.get() == 0 {
            drop_from(&self.list, me);
        }
    }

    /// `hear` for each task that has not ended; how many it says heard.
    fn tell(&self, mut hear: impl FnMut(&T) -> bool) -> usize {
        self.telling.set(self.telling.get() + 1);
        let mut n = 0;
        for i in (0..self.list.borrow().len()).rev() {
            let t = self.list.borrow()[i].clone(); // (nothing leaves meanwhile; who joins is not heard)
            n += (!t.base().ended.get() && hear(&t)) as usize;
        }
        self.telling.set(self.telling.get() - 1);
        if self.telling.get() == 0 {
            let mut l = self.list.borrow_mut();
            let mut i = 0;
            while i < l.len() {
                if l[i].base().ended.get() {
                    l.swap_remove(i);
                } else {
                    i += 1;
                }
            }
        }
        n
    }
}

fn waiting(w: &World) -> Rc<Waiting> {
    w.part::<Waiting>("results waiting")
}

/// A binding taken out: the list's last entry fills its place.
fn drop_from<T>(list: &RefCell<Vec<Rc<T>>>, me: *const T) {
    let mut l = list.borrow_mut();
    if let Some(p) = l.iter().position(|t| Rc::as_ptr(t) == me) {
        l.swap_remove(p);
    }
}

/// TFTAbilityTask_WaitForRoundResult: in the world's list while it is active, in binding order.
pub struct WaitRoundResult {
    base: TaskBase,
}
crate::task_obj!(WaitRoundResult, "WaitRoundResult");

impl Task for WaitRoundResult {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        waiting(w).round_result.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        drop_from(&waiting(w).round_result, self as *const WaitRoundResult);
    }
}

/// TFTAbilityTask_WaitForCombatResolved: the army whose fight it waits for, and whether clones count.
pub struct WaitCombatResolved {
    base: TaskBase,
    army: ObjRef,
    #[allow(dead_code)]
    clones: bool,
}
crate::task_obj!(WaitCombatResolved, "WaitCombatResolved");

impl Task for WaitCombatResolved {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        waiting(w).combat_resolved.list.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        waiting(w).combat_resolved.remove(self);
    }
}

/// TFTAbilityTask_WaitForPlayerDeath: the optional external army.
pub struct WaitPlayerDeath {
    base: TaskBase,
    external: Option<ObjRef>,
}
crate::task_obj!(WaitPlayerDeath, "WaitPlayerDeath");

impl Task for WaitPlayerDeath {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        waiting(w).player_death.list.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        waiting(w).player_death.remove(self);
    }
}

/// The army subsystem's OnDamageDealtToPlayer: one list for the scripts that bind it and the tasks below, in binding
/// order.
pub const DAMAGE_DEALT: &str = "OnDamageDealtToPlayer";
const ARMY_SUBSYSTEM: &str = "TFTArmySubsystem";

/// TFTAbilityTask_WaitForDealPlayerDamage: hears the army subsystem's OnDamageDealtToPlayer. When its source army is
/// valid and its player is the event's SourcePlayer, the task tells OnDealPlayerDamage(TargetArmy,
/// PostMitigatedDamage). Lee Sin's unlock quest sums it.
pub struct WaitDealPlayerDamage {
    base: TaskBase,
    source: Option<ObjRef>,
    heard: RefCell<Option<Value>>,
}
crate::task_obj!(WaitDealPlayerDamage, "WaitDealPlayerDamage");

impl Task for WaitDealPlayerDamage {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me = Rc::downgrade(&self);
        let heard = Value::Ext(Rc::new(crate::vm::Callback(Box::new(move |w: &World, a: &[Value]| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() {
                return;
            }
            let ev = arg(a, 0);
            let Some(src) = t.source.as_ref().and_then(|s| valid_army(&Value::Obj(s.clone()))) else { return };
            let mine = crate::natives_more::player_of(w, &src);
            let from = ev.get(n!("SourcePlayer"));
            if mine.is_none() || !matches!((&mine, from.as_obj()), (Some(p), Some(f)) if Rc::ptr_eq(p, f)) {
                return;
            }
            t.base.fire(w, n!("OnDealPlayerDamage"), &[ev.get(n!("TargetArmy")), ev.get(n!("PostMitigatedDamage"))]);
        }))));
        let sub = w.subsystem(n!(ARMY_SUBSYSTEM));
        match sub.get(n!(DAMAGE_DEALT)) {
            Some(Value::List(l)) => l.borrow_mut().push(heard.clone()),
            _ => sub.set(n!(DAMAGE_DEALT), Value::new_list(vec![heard.clone()])),
        }
        *self.heard.borrow_mut() = Some(heard);
    }
    fn cleanup(&self, w: &World) {
        let sub = w.subsystems.borrow().get(&n!(ARMY_SUBSYSTEM)).cloned();
        if let (Some(sub), Some(h)) = (sub, self.heard.borrow().as_ref()) {
            if let Some(Value::List(l)) = sub.get(n!(DAMAGE_DEALT)) {
                let mut l = l.borrow_mut();
                if let Some(p) = l.iter().position(|x| is(x, h)) {
                    l.swap_remove(p);
                }
            }
        }
    }
}

/// The pending player damage of each army: gathered before the results are recorded, applied after them. One total
/// per army for the fight being told (charms_results.rs).
#[derive(Default)]
pub struct PendingDamage(pub RefCell<crate::fx::HashMap<usize, f64>>);

pub fn set_pending(w: &World, army: &ObjRef, damage: Option<f64>) {
    let p = w.part::<PendingDamage>("pending damage");
    match damage {
        Some(d) => {
            p.0.borrow_mut().insert(Rc::as_ptr(army) as usize, d);
        }
        None => {
            p.0.borrow_mut().remove(&(Rc::as_ptr(army) as usize));
        }
    }
}

pub fn pending(w: &World, army: &ObjRef) -> f64 {
    w.part::<PendingDamage>("pending damage").0.borrow().get(&(Rc::as_ptr(army) as usize)).copied().unwrap_or(0.0)
}

/// Something in the world is bound to the army subsystem's OnDamageDealtToPlayer.
pub fn damage_listening(w: &World) -> bool {
    w.subsystems.borrow().get(&n!(ARMY_SUBSYSTEM)).map_or(false, |s| !s.get_n(n!(DAMAGE_DEALT)).items().is_empty())
}

/// The damage `target` takes from `source` is applied: the army subsystem tells OnDamageDealtToPlayer with
/// {SourcePlayer: the source army's player, TargetArmy, PreMitigatedDamage: the damage, PostMitigatedDamage: Health
/// before - after, PreDamageHealth}. The army's Health has no floor, so PostMitigatedDamage is the damage. How many
/// bindings heard it.
pub fn damage_dealt(w: &World, source_player: &ObjRef, target: &ObjRef, damage: f64, pre_health: f64) -> usize {
    let sub = w.subsystem(n!(ARMY_SUBSYSTEM));
    let ds = sub.get_n(n!(DAMAGE_DEALT));
    let n = ds.items().len();
    if n == 0 {
        return 0;
    }
    let dmg = f32r(damage);
    let pre = f32r(pre_health);
    let post = f32r(pre - f32r(pre - dmg));
    let ev = st(&[
        ("SourcePlayer", Value::Obj(source_player.clone())),
        ("TargetArmy", Value::Obj(target.clone())),
        ("PreMitigatedDamage", fl(dmg)),
        ("PostMitigatedDamage", fl(post)),
        ("PreDamageHealth", fl(pre)),
    ]);
    w.fire(&ds, &[ev]);
    n
}

fn valid_army(v: &Value) -> Option<ObjRef> {
    let o = v.as_obj()?;
    if !is_army(o) {
        return None;
    }
    let dead = actor_ext(o).map_or(false, |e| e.actor().unwrap().destroyed.get());
    if dead {
        None
    } else {
        Some(o.clone())
    }
}

/// Per-army match results map in a shared match world.
#[derive(Default)]
pub struct MatchResultsMap(pub RefCell<crate::fx::HashMap<usize, Rc<MatchResults>>>);

pub fn register_results(w: &World, army: &ObjRef, r: Rc<MatchResults>) {
    w.part::<MatchResultsMap>("match results map").0.borrow_mut().insert(Rc::as_ptr(army) as usize, r);
}

/// The world's results part when `army` is a player's army in this world.
fn match_results(w: &World, army: &Value) -> Option<Rc<MatchResults>> {
    let a = valid_army(army)?;
    if let Some(r) = w.part::<MatchResultsMap>("match results map").0.borrow().get(&(Rc::as_ptr(&a) as usize)).cloned() {
        if r.on.get() {
            return Some(r);
        }
    }
    let r = w.part::<MatchResults>("match results");
    if r.on.get() {
        Some(r)
    } else {
        None
    }
}

/// The army's opponent for the round's fight (the real opponent's TFTArmy in the shared match world, or a stand-in).
#[derive(Default)]
pub struct EnemyArmy {
    pub single: RefCell<Option<ObjRef>>,
    pub by_army: RefCell<crate::fx::HashMap<usize, ObjRef>>,
}

/// Set the real opponent army for `army` in the shared match world (None clears it).
pub fn set_enemy_for(w: &World, army: &ObjRef, enemy: Option<ObjRef>) {
    let part = w.part::<EnemyArmy>("enemy army");
    let mut map = part.by_army.borrow_mut();
    match enemy {
        Some(e) => {
            map.insert(Rc::as_ptr(army) as usize, e);
        }
        None => {
            map.remove(&(Rc::as_ptr(army) as usize));
        }
    }
}

/// The army world's enemy for the round's fight: a stand-in army with the opponent's Health (None: none).
pub fn set_enemy(w: &World, health: Option<f64>) {
    let got = health.map(|h| {
        let a = ActorN::new(w, n!("TFTArmy"), n!("Army_enemy@match"));
        {
            let e = a.ext_ref().unwrap();
            let x = e.actor().unwrap();
            x.team.set(1);
            x.left.set(true);
            x.coord.set(None);
            x.asc.init_attr(n!("Health"), h, None);
        }
        a
    });
    *w.part::<EnemyArmy>("enemy army").single.borrow_mut() = got;
}

/// The army of a unit of another team on the army's board.
fn board_opponent(w: &World, a: &[Value]) -> Value {
    let Some(army) = arg(a, 0).as_obj().filter(|o| is_army(o)).cloned() else { return Value::None };
    // an army world's army stands on no board until its first units change (natives_board.rs GetDeployedBoard): no
    // opponent on a board, and the caller's fallbacks (the round's enemy) answer
    let Some(bd) = actor_ext(&army).and_then(|e| e.actor().unwrap().board()) else { return Value::None };
    let team = |o: &ObjRef| actor_ext(o).map_or(0, |e| e.actor().unwrap().team.get());
    let t = team(&army);
    let found = bd.all_units().iter().find(|u: &&ObjRef| team(*u) != t).cloned();
    match found {
        Some(o) => crate::natives_board::army_of(w, &o).map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    }
}

pub fn register(w: &mut World) {
    // the fight's lookup; in an army world (no other army on its board) the round's enemy stand-in for the world's
    // own army while the round's fights go on
    reg(w, &["TFTArmySubsystem::GetOpponentArmy", "TFTArmySubsystem::GetEnemyArmy"], |w, _, a| {
        let got = board_opponent(w, a);
        if got.is_none() {
            if let Some(army) = valid_army(&arg(a, 0)) {
                let ea = w.part::<EnemyArmy>("enemy army");
                // (until the next round; a ghost army is none once it is destroyed)
                if let Some(e) = ea.by_army.borrow().get(&(Rc::as_ptr(&army) as usize)).cloned() {
                    return valid_army(&Value::Obj(e)).map(Value::Obj).unwrap_or(Value::None);
                }
                if match_results(w, &arg(a, 0)).is_some() {
                    if let Some(e) = ea.single.borrow().clone() {
                        return Value::Obj(e);
                    }
                }
            }
        }
        got
    });
    reg(w, &["TFTAbilityTask_WaitForRoundResult::WaitForRoundResult"], |w, _, a| {
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForRoundResult"), &arg(a, 0), |base| WaitRoundResult { base });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForCombatResolved::WaitForCombatResolved"], |w, _, a| {
        // no valid army: no task
        let Some(army) = valid_army(&arg(a, 1)) else { return Value::None };
        let clones = arg(a, 2).truthy();
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForCombatResolved"), &arg(a, 0), |base| WaitCombatResolved { base, army, clones });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForPlayerDeath::WaitForPlayerDeath"], |w, _, a| {
        let external = valid_army(&arg(a, 1));
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForPlayerDeath"), &arg(a, 0), |base| WaitPlayerDeath { base, external });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForDealPlayerDamage::WaitForDealPlayerDamage"], |w, _, a| {
        // no source army, or one that is gone: no task; else the task with it, tested again at each event
        let Some(army) = valid_army(&arg(a, 1)) else { return Value::None };
        let source = Some(army);
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForDealPlayerDamage"), &arg(a, 0), |base| WaitDealPlayerDamage { base, source, heard: RefCell::new(None) });
        Value::Obj(o)
    });
    // TFTTacticianFinisherSubsystem::IsIncomingDamageLethal(TargetArmy): the Health of a valid army less its pending
    // damage, at or below 0; else false. Asked by Rakan's quests when their round result is heard: a lethal loss is
    // not counted.
    reg(w, &["TFTTacticianFinisherSubsystem::IsIncomingDamageLethal"], |w, _, a| {
        let Some(army) = valid_army(&arg(a, 0)) else { return b(false) };
        let Some(s) = asc_of(&army).filter(|s| s.has_attr(n!("Health"))) else { return b(false) };
        b(f32r(f32r(s.value(n!("Health"))) - f32r(pending(w, &army))) <= 0.0)
    });
    reg(w, &["TFTRoundFunctionLibrary::GetLastPlayerCombatResult"], |w, _, a| {
        int(match_results(w, &arg(a, 0)).map_or(0, |r| r.last_result.get()))
    });
    reg(w, &["TFTIncomeSubsystem::GetLastInterestEarned"], |w, _, a| int(match_results(w, &arg(a, 0)).map_or(0, |r| r.last_interest.get())));
    // AddIncome(Army, Amount {Currency: an attribute, Amount}) -> result: no valid army 1; the army's ability system
    // missing 2; the attribute not on it 3; the Currency is Health and value + Amount <= 0: 5; value + Amount < 0: 4;
    // else Amount is added to the attribute's base and the answer is 0 when Amount is 0 or the value moved, 6 when it
    // did not. The match takes an army world's Gold change (charms_match TAKEN). Callers: 3-star Dr. Mundo's steal
    // (Gold -1 from the opponent per coin), Pyramid Scheme.
    reg(w, &["TFTIncomeSubsystem::AddIncome"], |w, _, a| {
        let army = arg(a, 0);
        let Some(army) = army.as_obj().filter(|o| is_army(o)) else { return int(1) };
        let Some(s) = asc_of(army) else { return int(2) };
        let amount = arg(a, 1);
        let Some(attr) = attr_name(&amount.get(n!("Currency"))) else { return int(3) };
        if !s.has_attr(attr) {
            return int(3);
        }
        let add = f32r(amount.get(n!("Amount")).f());
        let cur = f32r(s.value(attr));
        let sum = f32r(cur + add);
        if attr == n!("Health") && sum <= 0.0 {
            return int(5);
        }
        if sum < 0.0 {
            return int(4);
        }
        s.set_base(w, attr, f32r(s.base(attr) + add));
        int(if add == 0.0 || f32r(s.value(attr)) != cur { 0 } else { 6 })
    });
}

// ---------------------------------------------------------------------------------------------------- what is sent
/// Something in the world waits for a fight's end or its result.
pub fn listening(w: &World) -> bool {
    let t = waiting(w);
    let any = !t.round_result.borrow().is_empty() || !t.combat_resolved.list.borrow().is_empty();
    // or a script bound to the game mode's OnCombatResolved itself (round_result)
    any || w.subsystems.borrow().get(&crate::value::Name::new(tft_match::set_name("BP_Mode_Standard_18_C"))).map_or(false, |gm| !gm.get_n(n!("OnCombatResolved")).items().is_empty())
}

/// Something in the world waits for this very moment.
pub fn due(w: &World) -> bool {
    w.next_timer_due().map_or(false, |t| t <= w.now.get() + FRAME + 1e-9)
}

/// How many WaitForRoundResult, WaitForCombatResolved and WaitForPlayerDeath tasks wait.
pub fn waiting_counts(w: &World) -> (usize, usize, usize) {
    let t = waiting(w);
    let c = (t.round_result.borrow().len(), t.combat_resolved.list.borrow().len(), t.player_death.list.borrow().len());
    c
}

pub fn death_listening(w: &World) -> bool {
    let t = waiting(w);
    let any = !t.player_death.list.borrow().is_empty();
    any
}

/// A fight is over: the WaitForCombatResolved tasks of its armies hear it, the last bound first whichever army it
/// waits for. How many heard.
pub fn combat_resolved(w: &World, armies: &[ObjRef]) -> usize {
    waiting(w).combat_resolved.tell(|t| {
        let mine = armies.iter().any(|a| Rc::ptr_eq(&t.army, a));
        if mine {
            t.base.fire(w, n!("OnCombatResolved"), &[]);
        }
        mine
    })
}

/// The army owning a task's ability, if any (used to scope round-result / player-death tasks in a shared match world).
fn task_army(w: &World, base: &TaskBase) -> Option<ObjRef> {
    let ab = base.ability.as_ref().and_then(ability_of)?;
    crate::natives_board::army_of(w, &ab.asc().owner())
}

/// A round's result for the world's player: every WaitForRoundResult task of `army` hears OnCombatResolved, in
/// binding order. How many.
pub fn round_result(w: &World, army: Option<&ObjRef>, result: i64, streak_type: i64, streak_length: i64, round_type: i64) -> usize {
    let list: Vec<Rc<WaitRoundResult>> = waiting(w).round_result.borrow().clone();
    let args = [int(round_type), int(result), int(streak_type), int(streak_length)];
    let mut n = 0;
    for t in &list {
        if !t.base.ended.get() {
            if let Some(target) = army {
                if let Some(ta) = task_army(w, &t.base) {
                    if !Rc::ptr_eq(&ta, target) {
                        continue;
                    }
                }
            }
            t.base.fire(w, n!("OnCombatResolved"), &args);
            n += 1;
        }
    }
    // scripts bound to the game mode's delegate itself (GameplayStatics::GetGameMode)
    if let Some(gm) = w.subsystems.borrow().get(&crate::value::Name::new(tft_match::set_name("BP_Mode_Standard_18_C"))).cloned() {
        let ds = gm.get_n(n!("OnCombatResolved"));
        if matches!(ds, Value::List(_)) {
            // the game mode's delegate names the player first (player, round type, result, streak type, streak
            // length); each handler checks that it is its own player
            let player = army.and_then(|a| crate::natives_more::player_of(w, a)).map(Value::Obj).unwrap_or(Value::None);
            let mut full = vec![player];
            full.extend(args.iter().cloned());
            n += ds.items().len();
            w.fire(&ds, &full);
        }
    }
    n
}

/// The end of a fight that is played alone, outside a match. First of all, as in a match (charms_results.rs
/// fight_resolved), the fight's end itself is told to every WaitForCombatResolved of both armies, their traits' and
/// augments' too: it has no arguments. Then the waits of the fight's own units and their items hear the result in the
/// frame it ends, the home army's first, before the combat phase is left: Heavenscale's dangerous item gives its army
/// experience for the win, which can raise its level in that last frame. `winner`: the side that won, none for a
/// draw. The streak is the match's and is not known here: no script of a unit or an item reads it; the waits of the
/// armies' own abilities, their traits and augments count over the match and are left alone. How many heard it.
pub fn fight_result(w: &World, armies: &[(i64, ObjRef)], winner: Option<i64>) -> usize {
    let mut n = 0;
    combat_resolved(w, &armies.iter().map(|(_, a)| a.clone()).collect::<Vec<_>>());
    for (team, army) in armies {
        let result = match winner {
            None => 3,
            Some(t) if t == *team => WIN as i64,
            Some(_) => 2,
        };
        let exp = || asc_of(army).map_or(0.0, |s| s.value_or(n!("Exp"), 0.0));
        let had = exp();
        let list: Vec<Rc<WaitRoundResult>> = waiting(w).round_result.borrow().clone();
        for t in list.iter().filter(|t| !t.base.ended.get()) {
            let owner = t.base.ability.as_ref().and_then(ability_of).map(|a| a.asc().owner());
            let fights = owner.is_some_and(|o| w.image.is_a(o.cls, n!("TFTItem")) || w.image.is_a(o.cls, n!("TFTCharacter")));
            if fights && task_army(w, &t.base).is_some_and(|a| Rc::ptr_eq(&a, army)) {
                t.base.fire(w, n!("OnCombatResolved"), &[int(0), int(result), int(result), int(1)]);
                n += 1;
            }
        }
        // (only a gain asks for the level: an army that already had more experience than its level takes keeps its
        // level)
        if exp() > had {
            raise_level(w, army);
        }
    }
    n
}

/// An army whose experience reaches what its level takes goes up a level, the rest is kept (tft-match's Shop::add_exp
/// does it for a match's players; here the army of a fight played alone, by its attributes).
fn raise_level(w: &World, army: &ObjRef) {
    let Some(s) = asc_of(army) else { return };
    let (level, exp, need) = (s.value_or(n!("Level"), 0.0), s.value_or(n!("Exp"), 0.0), s.value_or(n!("ExpPerLevel"), 0.0));
    if need > 0.0 && exp >= need && level < HIGHEST_LEVEL {
        s.set_base(w, n!("Exp"), exp - need);
        s.set_base(w, n!("Level"), level + 1.0);
    }
}

/// (what the next level takes is not known here: one level at most, as the only gift of a fight's end gives 4
/// experience)
const HIGHEST_LEVEL: f64 = 10.0;

pub const WIN: u8 = 1;

/// A player's army has fallen to 0 Health: every WaitForPlayerDeath task of the match hears OnPlayerDeath in one
/// walk, the last bound first.
pub fn player_death(w: &World, player: &ObjRef, army: &ObjRef) -> usize {
    waiting(w).player_death.tell(|t| {
        match &t.external {
            None => t.base.fire(w, n!("OnPlayerDeath"), &[Value::Obj(player.clone()), Value::Obj(army.clone())]),
            Some(e) => {
                let theirs = crate::natives_more::player_of(w, e);
                if !theirs.map_or(false, |p| Rc::ptr_eq(&p, player)) {
                    return false;
                }
                t.base.fire(w, n!("OnPlayerDeath"), &[Value::Obj(player.clone()), Value::Obj(e.clone())]);
            }
        }
        true
    })
}
