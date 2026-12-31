//! Loot events in a player's army world: the loot tasks scripts wait on and the army's active loots.
//! THE ACTIVE LOOTS (GetActiveLoots): every loot of the army from its drop (natives_lootbox.rs new_loot) to the collect that
//! leaves nothing in it: an orb lying unopened and one that kept a reward for lack of room too. Bonus Gift notes them at its
//! pick and never rolls for them. A gold coin SpawnGoldCoins or a visitor gives is paid as gold, with no loot object and no
//! event; the one listener to all orbs, Bonus Gift, leaves coins out itself.
//! WHO HEARS: a task listens to ITS player's loot, so only the orbs its own army opens reach it (all armies share the match's
//! world), in the order the tasks started. OnLootCollected has the actors the orb granted, and comes only when nothing stayed
//! in the orb; one that kept something tells OnPreLootCollected again at each new try (`stays`, `retry`, `retried`).

use std::cell::RefCell;
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_board::is_army;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::value::*;
use crate::world::World;

/// TFTAbilityTask_WaitForLootGranted: OnLootGranted(PendingReward) for each reward picked from a loot.
pub struct WaitLootGranted {
    base: TaskBase,
    /// the task's player's army
    army: Option<ObjRef>,
    /// the (reward, override) pair of the grant being broadcast
    pair: RefCell<Option<Rc<RefCell<(ObjRef, Option<ObjRef>)>>>>,
}
crate::task_obj!(WaitLootGranted, "WaitLootGranted");

#[derive(Default)]
struct GrantedListeners(RefCell<Vec<Rc<WaitLootGranted>>>);

impl Task for WaitLootGranted {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        w.part::<GrantedListeners>("loot granted listeners").0.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        let me = self as *const WaitLootGranted;
        crate::natives_gas::leave_list(&mut w.part::<GrantedListeners>("loot granted listeners").0.borrow_mut(), |t| std::ptr::eq(Rc::as_ptr(t), me));
    }
}

/// TFTAbilityTask_WaitForLootOrbCollected: OnPreLootCollected / OnLootCollected(CollectedLoot, GrantedActors).
pub struct WaitLootCollected {
    base: TaskBase,
    army: Option<ObjRef>,
    target: Option<ObjRef>,
}
crate::task_obj!(WaitLootCollected, "WaitLootCollected");

#[derive(Default)]
struct CollectedListeners(RefCell<Vec<Rc<WaitLootCollected>>>);

impl Task for WaitLootCollected {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        w.part::<CollectedListeners>("loot collected listeners").0.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        let me = self as *const WaitLootCollected;
        crate::natives_gas::leave_list(&mut w.part::<CollectedListeners>("loot collected listeners").0.borrow_mut(), |t| std::ptr::eq(Rc::as_ptr(t), me));
    }
}

/// Is a task of `own` told of what `opening` opens? (A task or an orb without an army: as in a one-army world.)
fn hears(own: &Option<ObjRef>, opening: Option<&ObjRef>) -> bool {
    match (own, opening) {
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => true,
    }
}

fn army_arg(army: &Value) -> Option<ObjRef> {
    army.as_obj().filter(|o| is_army(o)).cloned()
}

fn player_kept(w: &World, t: &ObjRef, army: &Value) {
    if let Some(army) = army.as_obj().filter(|o| is_army(o)) {
        t.set(n!("PlayerState"), crate::natives_more::player_of(w, army).map(Value::Obj).unwrap_or(Value::None));
    }
}

pub fn register(w: &mut World) {
    reg(w, &["TFTAbilityTask_WaitForLootGranted::WaitForLootGranted"], |w, _, a| {
        let army = army_arg(&arg(a, 1));
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForLootGranted"), &arg(a, 0), |base| WaitLootGranted { base, army, pair: RefCell::new(None) });
        player_kept(w, &o, &arg(a, 1));
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForLootGranted::SetOverrideReward"], |_, c, a| {
        if let Some(t) = c.obj.as_ref().and_then(|o| o.ext::<WaitLootGranted>()) {
            if let Some(pair) = t.pair.borrow().as_ref() {
                pair.borrow_mut().1 = arg(a, 0).as_obj().cloned();
            }
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_WaitForLootOrbCollected::WaitForLootOrbCollected"], |w, _, a| {
        let target = arg(a, 2).as_obj().cloned();
        let army = army_arg(&arg(a, 1));
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForLootOrbCollected"), &arg(a, 0), |base| WaitLootCollected { base, army, target });
        player_kept(w, &o, &arg(a, 1));
        Value::Obj(o)
    });
    // (the subsystem is a player's own: natives_shop::player_sub, its @army)
    reg(w, &["TFTLootSubsystem::GetActiveLoots"], |w, c, _| {
        let army = c.obj.as_ref().and_then(|o| o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())).or_else(|| crate::natives_shop::active_army(w));
        Value::new_list(army.map_or_else(Vec::new, |a| active(w, &a)).into_iter().map(Value::Obj).collect())
    });
}

/// Every army's active loots, in the order they dropped: (the army, the loot).
#[derive(Default)]
struct ActiveLoots(RefCell<Vec<(ObjRef, ObjRef)>>);

/// A loot dropped for the army.
pub fn dropped(w: &World, army: &Value, loot: &ObjRef) {
    if let Some(a) = army.as_obj() {
        w.part::<ActiveLoots>("active loots").0.borrow_mut().push((a.clone(), loot.clone()));
    }
}

/// The army's active loots.
pub fn active(w: &World, army: &ObjRef) -> Vec<ObjRef> {
    w.part::<ActiveLoots>("active loots").0.borrow().iter().filter(|x| Rc::ptr_eq(&x.0, army)).map(|x| x.1.clone()).collect()
}

/// The loot is no longer one of the active ones.
pub fn gone(w: &World, loot: &ObjRef) {
    w.part::<ActiveLoots>("active loots").0.borrow_mut().retain(|x| !Rc::ptr_eq(&x.1, loot));
}

/// The loot is collected and nothing stayed in it: it leaves the active ones, then the army's scripts hear it with the actors
/// it granted.
pub fn collected(w: &World, army: Option<&ObjRef>, loot: &ObjRef, actors: Vec<Value>) {
    gone(w, loot);
    loot_collected(w, army, loot, actors, false);
}

/// Does any task of the army wait for its loot?
pub fn heard(w: &World, army: &ObjRef) -> bool {
    w.part::<GrantedListeners>("loot granted listeners").0.borrow().iter().any(|t| !t.base.ended.get() && hears(&t.army, Some(army)))
        || w.part::<CollectedListeners>("loot collected listeners").0.borrow().iter().any(|t| !t.base.ended.get() && hears(&t.army, Some(army)))
}

/// The actors in the army now, for `new_actors`.
pub fn actors_now(army: &ObjRef) -> Vec<ObjRef> {
    crate::natives_board::army_entries(army).unwrap_or_default().into_iter().map(|e| e.0).collect()
}

/// The army's actors that were not there `before`: what an orb granted.
pub fn new_actors(army: &ObjRef, before: &[ObjRef]) -> Vec<Value> {
    actors_now(army).into_iter().filter(|x| !before.iter().any(|b| Rc::ptr_eq(b, x))).map(Value::Obj).collect()
}

/// The orbs that kept a reward: (the army, the orb's loot object, what is still in it).
#[derive(Default)]
struct KeptOrbs(RefCell<Vec<(ObjRef, ObjRef, Vec<ObjRef>)>>);

/// The orb keeps these rewards.
pub fn stays(w: &World, army: &ObjRef, loot: &ObjRef, rewards: Vec<ObjRef>) {
    w.part::<KeptOrbs>("orbs with rewards left").0.borrow_mut().push((army.clone(), loot.clone(), rewards));
}

/// The army's orbs with rewards left are tried again: each tells OnPreLootCollected.
pub fn retry(w: &World, army: &ObjRef) {
    let orbs: Vec<ObjRef> = w.part::<KeptOrbs>("orbs with rewards left").0.borrow().iter().filter(|x| Rc::ptr_eq(&x.0, army)).map(|x| x.1.clone()).collect();
    for l in orbs {
        loot_collected(w, Some(army), &l, Vec::new(), true);
    }
}

/// After that try, with what still waits: an orb with nothing left tells OnLootCollected.
pub fn retried(w: &World, army: &ObjRef, waiting: &[ObjRef], before: &[ObjRef]) {
    let part = w.part::<KeptOrbs>("orbs with rewards left");
    let mut left: Vec<ObjRef> = waiting.to_vec();
    let mut done = Vec::new();
    part.0.borrow_mut().retain_mut(|(a, loot, rewards)| {
        if !Rc::ptr_eq(a, army) {
            return true;
        }
        rewards.retain(|r| left.iter().position(|x| Rc::ptr_eq(x, r)).map(|i| left.remove(i)).is_some());
        if rewards.is_empty() {
            done.push(loot.clone());
        }
        !rewards.is_empty()
    });
    for l in done {
        collected(w, Some(army), &l, new_actors(army, before));
    }
}

/// A reward picked from a loot the army opens, through the pre-grant event: what is given (the override, if a task set one).
pub fn loot_granted(w: &World, army: Option<&ObjRef>, reward: &ObjRef) -> ObjRef {
    let listeners: Vec<Rc<WaitLootGranted>> =
        w.part::<GrantedListeners>("loot granted listeners").0.borrow().iter().filter(|t| !t.base.ended.get() && hears(&t.army, army)).cloned().collect();
    if listeners.is_empty() {
        return reward.clone();
    }
    let pair = Rc::new(RefCell::new((reward.clone(), None)));
    for t in &listeners {
        if t.base.ended.get() {
            continue;
        }
        *t.pair.borrow_mut() = Some(pair.clone());
        t.base.fire(w, n!("OnLootGranted"), &[Value::Obj(reward.clone())]);
        *t.pair.borrow_mut() = None;
    }
    let got = pair.borrow().1.clone();
    got.unwrap_or_else(|| reward.clone())
}

/// A loot the army collects (pre: about to), with the actors it granted: the army's collect tasks that hear it are told.
pub fn loot_collected(w: &World, army: Option<&ObjRef>, loot: &ObjRef, actors: Vec<Value>, pre: bool) {
    let listeners: Vec<Rc<WaitLootCollected>> =
        w.part::<CollectedListeners>("loot collected listeners").0.borrow().iter().filter(|t| !t.base.ended.get() && hears(&t.army, army)).cloned().collect();
    for t in &listeners {
        if t.base.ended.get() || t.target.as_ref().map_or(false, |x| !Rc::ptr_eq(x, loot)) {
            continue;
        }
        let name = if pre { n!("OnPreLootCollected") } else { n!("OnLootCollected") };
        t.base.fire(w, name, &[Value::Obj(loot.clone()), Value::new_list(actors.clone())]);
    }
}
