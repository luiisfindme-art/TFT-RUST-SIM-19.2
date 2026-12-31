//! Set 19's quests (TFTQuestPlayerSubsystem; Ionic Spark's fan quests and its prismatic quest):
//!
//! - ActivateQuest(QuestData): an already active quest is left; else an entry (the data, the ability handles, the required
//!   progress) is added and each of the data's abilities (its AbilityComponent, parameters resolved) is given, level 1, to
//!   the player's army.
//! - GetQuestRequiredProgress(QuestData): the active entry's, else the data's requirement.
//! - SetActiveQuestProgress(QuestData, NewProgress): on the active entry that is not paused (SetActiveQuestPaused) and whose
//!   progress differs from NewProgress, the progress becomes min(NewProgress, required); each time it is then at the
//!   requirement (no memory of an earlier completion) the quest is complete: the completion broadcast (heard by
//!   TFTAbilityTask_WaitForQuestCompleted) and, with the data's QuestProgressComponent.bEndQuestOnCompletion, the quest's
//!   end (its abilities taken back).
//! - TFTAbilityTask_WaitForQuestCompleted::WaitForQuestCompleted(OwningAbility, Player): OnQuestCompleted(QuestData)
//!   for each quest of the player completed while it waits.
//!
//! The requirement is the RequiredProgressMagnitude's scalable float at level 1, an integer. Each army has its own subsystem
//! object and book, as natives_shop.rs shop_sub. The milestone index and the progress broadcast are for the UI and not kept.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::asc::*;
use crate::n;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::value::*;
use crate::vm::Ctx;
use crate::world::World;

struct Quest {
    data: ObjRef,
    required: i64,
    progress: Cell<f32>,
    paused: Cell<bool>,
    asc: Option<Rc<AscN>>,
    abilities: RefCell<Vec<Rc<AbilitySpec>>>,
}

/// One player's quests (the TFTQuestPlayerSubsystem is a player subsystem: each army has its own, natives_shop.rs
/// shop_sub's way). Every player activates the same unlock quests (unlocks.rs), so one book a world would refuse
/// the second player's ("This quest is already active").
#[derive(Default)]
struct Book {
    quests: RefCell<Vec<Rc<Quest>>>,
    /// the completion multicast, in the order bound: the scripts' WaitForQuestCompleted tasks, the unlock subsystem (bound
    /// after it activated every unlock quest) and the trait subsystem (bound before it activates the prismatic quest's
    /// subquests)
    bound: RefCell<Vec<Binder>>,
}

enum Binder {
    Wait(Weak<WaitQuest>),
    Unlock,
    Prismatic,
}

/// The unlock subsystem binds the army's completion multicast (unlocks.rs start, after its quests are activated).
pub fn bind_unlock(w: &World, army: &ObjRef) {
    book(w, Some(army)).bound.borrow_mut().push(Binder::Unlock);
}

/// The completion multicast's bindings in their order ("wait", "unlock", "prismatic"; the broadcast walks it backward).
pub fn binding_order(w: &World, army: &ObjRef) -> Vec<&'static str> {
    book(w, Some(army)).bound.borrow().iter().map(|x| match x { Binder::Wait(_) => "wait", Binder::Unlock => "unlock", Binder::Prismatic => "prismatic" }).collect()
}

/// The trait subsystem binds the army's completion multicast (traits.rs prismatic_activate, before its subquests are
/// activated; once per army: only when the army's list of prismatic quests was empty, a second trait's quest is heard by
/// the same binding).
pub fn bind_prismatic(w: &World, army: &ObjRef) {
    let b = book(w, Some(army));
    if !b.bound.borrow().iter().any(|x| matches!(x, Binder::Prismatic)) {
        b.bound.borrow_mut().push(Binder::Prismatic);
    }
}

#[derive(Default)]
struct Books(RefCell<HashMap<usize, Rc<Book>>>);

fn key(army: Option<&ObjRef>) -> usize {
    army.map_or(0, |a| Rc::as_ptr(a) as usize)
}

fn book(w: &World, army: Option<&ObjRef>) -> Rc<Book> {
    w.part::<Books>("quests").0.borrow_mut().entry(key(army)).or_default().clone()
}

/// The army a quest native serves: the per-army subsystem's (`@army`), else the active army.
fn army_of_call(w: &World, c: &Ctx) -> Option<ObjRef> {
    c.obj.as_ref().and_then(|o| o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())).or_else(|| crate::natives_shop::active_army(w))
}

/// The army of a Player argument (TFTPlayerState, army, ability, ...), else the active army.
fn army_of_player(w: &World, p: &Value) -> Option<ObjRef> {
    p.as_obj().and_then(|o| crate::natives_shop::army_from_obj(w, o)).or_else(|| crate::natives_shop::active_army(w))
}

/// The army's own TFTQuestPlayerSubsystem object.
fn quest_sub(w: &World, army: Option<&ObjRef>) -> ObjRef {
    let cls = n!("TFTQuestPlayerSubsystem");
    let Some(a) = army else { return w.subsystem(cls) };
    if let Some(Value::Obj(s)) = a.props().get(&n!("@quest_sub")).cloned() {
        return s;
    }
    let s = w.make_obj(cls, Name::new(&format!("TFTQuestPlayerSubsystem_{}", w.handle())), w.image.class_defaults(cls), None);
    s.set(n!("@army"), Value::Obj(a.clone()));
    a.set(n!("@quest_sub"), Value::Obj(s.clone()));
    s
}

fn progress_component(data: &ObjRef) -> Value {
    data.get_n(n!("QuestProgressComponent"))
}

/// A quest's required progress: RequiredProgressMagnitude at level 1; all 57 quests of 19.2 are plain numbers or curve
/// rows with whole values.
fn required_of(w: &World, data: &ObjRef) -> i64 {
    let m = progress_component(data).get(n!("RequiredProgressMagnitude"));
    scalable(w, &m.get(n!("ScalableFloatMagnitude")), 1.0) as i64
}

fn active(w: &World, army: Option<&ObjRef>, data: &ObjRef) -> Option<Rc<Quest>> {
    book(w, army).quests.borrow().iter().find(|q| Rc::ptr_eq(&q.data, data)).cloned()
}

/// TFTAbilityTask_WaitForQuestCompleted
pub struct WaitQuest {
    base: TaskBase,
}
crate::task_obj!(WaitQuest, "WaitQuest");

impl Task for WaitQuest {
    fn base(&self) -> &TaskBase {
        &self.base
    }
}

/// The quest's end: its abilities taken back, the entry gone.
pub fn end(w: &World, army: Option<&ObjRef>, data: &ObjRef) {
    let Some(q) = active(w, army, data) else { return };
    // (the entry goes first, so an ability that asks for its quest as it is taken back finds none)
    book(w, army).quests.borrow_mut().retain(|x| !Rc::ptr_eq(x, &q));
    let abilities = q.abilities.borrow_mut().split_off(0);
    if let Some(asc) = q.asc.as_ref() {
        for s in abilities {
            asc.remove_ability(w, &s);
        }
    }
}

/// ActivateQuest for the army: its abilities given to the army.
pub fn activate(w: &World, army: Option<&ObjRef>, data: &ObjRef) {
    if active(w, army, data).is_some() {
        return; // "This quest is already active"
    }
    let asc = army.and_then(asc_of);
    let q = Rc::new(Quest { data: data.clone(), required: required_of(w, data), progress: Cell::new(0.0), paused: Cell::new(false), asc: asc.clone(), abilities: RefCell::new(Vec::new()) });
    book(w, army).quests.borrow_mut().push(q.clone());
    if let Some(asc) = asc {
        for ab in crate::data_abilities::of(w, data) {
            // source object: the army
            if let Some(s) = ab.give(w, &asc, 1, army.cloned()) {
                // the ability ended its own quest as it was given: its handle was in the entry already, so it is gone with it,
                // and the remaining abilities are not given
                if !active(w, army, data).is_some_and(|x| Rc::ptr_eq(&x, &q)) {
                    asc.remove_ability(w, &s);
                    return;
                }
                q.abilities.borrow_mut().push(s);
            }
        }
    }
}

/// The army's active quests: (data, its progress as a share of what it asks, paused), in the order activated (shown.rs).
pub fn listed(w: &World, army: &ObjRef) -> Vec<(ObjRef, f32, bool)> {
    let b = book(w, Some(army));
    let quests = b.quests.borrow();
    quests.iter().map(|q| (q.data.clone(), if q.required > 0 { q.progress.get() / q.required as f32 } else { 1.0 }, q.paused.get())).collect()
}

/// The same with (data's name, progress, required, paused).
pub fn read(w: &World, army: &ObjRef) -> Vec<(Name, f32, i64, bool)> {
    book(w, Some(army)).quests.borrow().iter().map(|q| (q.data.name, q.progress.get(), q.required, q.paused.get())).collect()
}

/// The quest is active and its progress reached its requirement.
pub fn is_complete(w: &World, army: Option<&ObjRef>, data: &ObjRef) -> bool {
    active(w, army, data).map_or(false, |q| q.required as f32 <= q.progress.get())
}

pub fn register(w: &mut World) {
    reg(w, &["TFTQuestPlayerSubsystem::GetQuestSubsystem"], |w, _, a| {
        let army = army_of_player(w, &arg(a, 0));
        Value::Obj(quest_sub(w, army.as_ref()))
    });
    reg(w, &["TFTQuestPlayerSubsystem::ActivateQuest"], |w, c, a| {
        let Some(data) = arg(a, 0).as_obj().cloned() else { return Value::None };
        let army = army_of_call(w, c);
        activate(w, army.as_ref(), &data);
        Value::None
    });
    reg(w, &["TFTQuestPlayerSubsystem::GetQuestRequiredProgress"], |w, c, a| match arg(a, 0).as_obj() {
        Some(d) => int(active(w, army_of_call(w, c).as_ref(), d).map_or_else(|| required_of(w, d), |q| q.required)),
        None => int(0),
    });
    // GetActiveQuestProgress(QuestData): the progress of the first active quest whose data is QuestData; none: 0.
    // Rakan's milestone abilities ask it.
    reg(w, &["TFTQuestPlayerSubsystem::GetActiveQuestProgress"], |w, c, a| match arg(a, 0).as_obj() {
        Some(d) => fl(active(w, army_of_call(w, c).as_ref(), d).map_or(0.0, |q| q.progress.get() as f64)),
        None => fl(0.0),
    });
    reg(w, &["TFTQuestPlayerSubsystem::SetActiveQuestProgress"], |w, c, a| {
        let army = army_of_call(w, c);
        if let Some(d) = arg(a, 0).as_obj() {
            set_progress(w, army.as_ref(), d, arg(a, 1).f() as f32);
        }
        Value::None
    });
    // SetActiveQuestPaused(QuestData, bPaused) / IsActiveQuestPaused: the entry's paused flag; a quest not active:
    // nothing / false
    reg(w, &["TFTQuestPlayerSubsystem::SetActiveQuestPaused"], |w, c, a| {
        if let Some(d) = arg(a, 0).as_obj() {
            set_paused(w, army_of_call(w, c).as_ref(), d, arg(a, 1).truthy());
        }
        Value::None
    });
    reg(w, &["TFTQuestPlayerSubsystem::IsActiveQuestPaused"], |w, c, a| b(arg(a, 0).as_obj().and_then(|d| active(w, army_of_call(w, c).as_ref(), d)).is_some_and(|q| q.paused.get())));
    reg(w, &["TFTAbilityTask_WaitForQuestCompleted::WaitForQuestCompleted"], |w, _, a| {
        let army = army_of_player(w, &arg(a, 1));
        let (o, t) = new_task(w, n!("TFTAbilityTask_WaitForQuestCompleted"), &arg(a, 0), |base| WaitQuest { base });
        book(w, army.as_ref()).bound.borrow_mut().push(Binder::Wait(Rc::downgrade(&t)));
        Value::Obj(o)
    });
}

/// SetActiveQuestPaused for the army. The prismatic quests' own scripts call it: paused while the trait is below
/// its tier, asked again at every change of the trait actor's Level (WaitForAttributeChanged), so the trait's level must be
/// written with set_base for a quest to go on.
pub fn set_paused(w: &World, army: Option<&ObjRef>, data: &ObjRef, paused: bool) {
    if let Some(q) = active(w, army, data) {
        q.paused.set(paused);
    }
}

/// SetActiveQuestProgress for the army.
pub fn set_progress(w: &World, army: Option<&ObjRef>, data: &ObjRef, p: f32) {
    let Some(q) = active(w, army, data) else { return };
    if q.paused.get() || q.progress.get() == p {
        return;
    }
    if std::env::var_os("TFT_UNLOCK_LOG").is_some() {
        eprintln!("quest {} army {:x} progress {} of {} t {:.1}", data.name, army.map_or(0, |a| Rc::as_ptr(a) as usize), p, q.required, w.now.get());
    }
    let req = q.required as f32;
    q.progress.set(if req <= p { req } else { p });
    if req <= q.progress.get() {
        // the completion multicast: its bindings from the last bound to the first; a task gone is passed over
        let b = book(w, army);
        b.bound.borrow_mut().retain(|x| !matches!(x, Binder::Wait(t) if t.upgrade().is_none()));
        let order: Vec<Option<Rc<WaitQuest>>> = b.bound.borrow().iter().rev().map(|x| match x { Binder::Wait(t) => t.upgrade(), _ => None }).collect();
        let kinds: Vec<u8> = b.bound.borrow().iter().rev().map(|x| match x { Binder::Wait(_) => 0, Binder::Unlock => 1, Binder::Prismatic => 2 }).collect();
        for (t, k) in order.into_iter().zip(kinds) {
            match (k, army) {
                (0, _) => {
                    if let Some(t) = t {
                        t.base.fire(w, n!("OnQuestCompleted"), &[Value::Obj(q.data.clone())]);
                    }
                }
                (1, Some(army)) => crate::unlocks::quest_completed(w, army, &q.data),
                (2, Some(army)) => crate::traits::prismatic_quest_completed(w, army, &q.data),
                _ => {}
            }
        }
        if progress_component(&q.data).get(n!("bEndQuestOnCompletion")).truthy() {
            end(w, army, &q.data);
        }
    }
}
