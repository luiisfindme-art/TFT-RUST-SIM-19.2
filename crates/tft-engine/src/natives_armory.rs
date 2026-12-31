//! The armory natives a script calls: GrantArmoryFromAsset, GrantArmoryFromDataSet, GrantArmoryFromTables,
//! TFTAbilityTask_WaitForArmoryLootSelection, CancelArmoryFromHandle, IsArmoryOpen, TimeoutArmoryFromHandle. The player's
//! armory is its army world's (armory.rs of_world; charms_match.rs puts it there).
//!
//! A world without a player's armory (a single fight, a test) grants none: the handle is 0, the call counted. An armory a
//! trait's ability grants is granted as any other.

use std::cell::RefCell;
use std::rc::Rc;

use crate::armory as A;
use crate::asc::*;
use crate::n;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::tables::loaded;
use crate::value::*;
use crate::vm::{Callback, Ctx};
use crate::world::World;

fn no_handle() -> Value {
    st(&[("ID", int(0))])
}

/// An ability payload given to an army: each entry of its Abilities, in the list's order, at level 1 with the payload data
/// as its source, activated once (it goes when its run ends). False: an entry without an ability, or one there is none of.
pub fn give_ability_payload(w: &World, army: &ObjRef, d: &ObjRef) -> bool {
    let refs = d.get_n(n!("Abilities")).items();
    let names: Option<Vec<Name>> = refs.iter().map(crate::units::ability_name).collect();
    let (Some(names), Some(s)) = (names.filter(|l| !l.is_empty()), crate::asc::asc_of(army)) else { return false };
    names.iter().zip(&refs).all(|(cls, r)| {
        let params = crate::asc::reference_params(w, r);
        let Some(spec) = s.give_ability(w, *cls, 1, Some(params), Some(d.clone())) else { return false };
        spec.remove_after.set(true);
        if !s.try_activate(w, &spec, None) && spec.active_count.get() == 0 {
            s.remove_ability(w, &spec);
        }
        true
    })
}

/// In a fight set up from given data: the armories that were open as it began, by what each gives: (the army's team, the
/// ability payload). A fight's world has no player's armory; the script that opened one in the planning asks for it again in
/// the set-up and gets a handle of these, and closes it at its moment: Sona's forms, GA_Sona19_UniqueTrait_C at the combat
/// phase's entry (TimeoutArmoryFromHandle).
#[derive(Default)]
pub struct LeftOpen(pub RefCell<Vec<(i64, Option<ObjRef>)>>);

/// The first handle of those: no player's armory counts that far.
const LEFT_OPEN: i64 = 1 << 30;

fn count(w: &World, what: &str) {
    w.count_missing(&format!("TFTArmorySubsystem::{what}"));
}

fn param(params: &Value, key: Name) -> Value {
    params.get(key)
}

/// The player's armory the grant goes to, or None (counted): no army in the params, or a world without one (above).
fn player_armory(w: &World, _c: &Ctx, what: &str, params: &Value) -> Option<Rc<A::ArmoryPart>> {
    let Some(army) = param(params, n!("Army")).as_obj().cloned() else {
        count(w, &format!("{what} (no army)"));
        return None;
    };
    // the params' army's player, not the army the match is driving: one army's script can grant for another
    let Some(arm) = A::of_army(w, &army) else {
        count(w, &format!("{what} (no player armory in this world)"));
        return None;
    };
    // a trait's ability (Primal, Draven, Kha'Zix, Coven) grants as any script does; it runs in the army's world, which
    // holds the player's armory, and in a fight, which holds none (above). Primal takes its armory back with
    // CancelArmoryFromHandle.
    Some(arm)
}

/// The grant with the script's TFTArmoryParam {Army, bIsTimerless, SelectionTimeoutSecsOverride, Priority, bDoNotGrantLoot,
/// TimeoutSelection, TakeMode} (TakeMode: the data's).
fn grant(w: &World, arm: &Rc<A::ArmoryPart>, params: &Value, data: &ObjRef) -> Value {
    let army = param(params, n!("Army")).as_obj().cloned();
    let components = A::army_components(w, army.as_ref());
    let pr = param(params, n!("Priority"));
    let to = param(params, n!("TimeoutSelection"));
    let priority = if pr.is_none() { A::DEFAULT } else { pr.i() };
    let timeout = if to.is_none() { A::LAST_CHOICE } else { to.i() };
    let timerless = param(params, n!("bIsTimerless")).truthy();
    let no_loot = param(params, n!("bDoNotGrantLoot")).truthy();
    let mut a = A::instance(w, data, priority, timeout, timerless, no_loot);
    let ov = param(params, n!("SelectionTimeoutSecsOverride"));
    if !timerless && !ov.is_none() && ov.f() > 0.0 {
        a.timeout_secs = ov.f();
    }
    let h = arm.0.borrow_mut().queue(w, a, components);
    A::schedule_timeout(arm, w, army);
    st(&[("ID", int(h))])
}

/// TFTAbilityTask_WaitForArmoryLootSelection: bound to the player's armory's OnArmoryChoiceSelected while it lives; a
/// selection with its handle is passed on as OnArmoryLootSelected(ArmoryLoot, Handle) (a task that has ended passes nothing
/// on).
pub struct WaitArmoryLootSelection {
    base: TaskBase,
    handle: i64,
    /// the OwningArmy, by its pointer: the player whose selections it hears (armory.rs SelectedListeners)
    army: usize,
    heard: RefCell<Option<Value>>,
}
crate::task_obj!(WaitArmoryLootSelection, "WaitArmoryLootSelection");

impl Task for WaitArmoryLootSelection {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me = Rc::downgrade(&self);
        let heard = Value::Ext(Rc::new(Callback(Box::new(move |w: &World, a: &[Value]| {
            if let Some(t) = me.upgrade() {
                let h = arg(a, 1).get(n!("ID"));
                if !h.is_none() && h.i() == t.handle {
                    t.base.fire(w, n!("OnArmoryLootSelected"), a);
                }
            }
        }))));
        // bound to its own player's selections (the handles are each player's own count, so another player's selection can
        // have the same handle)
        w.part::<A::SelectedListeners>("armory selected listeners").0.borrow_mut().push((self.army, heard.clone()));
        *self.heard.borrow_mut() = Some(heard);
    }
    fn cleanup(&self, w: &World) {
        if let Some(h) = self.heard.borrow().as_ref() {
            let part = w.part::<A::SelectedListeners>("armory selected listeners");
            let mut l = part.0.borrow_mut();
            if let Some(p) = l.iter().position(|(_, x)| is(x, h)) {
                l.swap_remove(p);
            }
        }
    }
}

pub fn register(w: &mut World) {
    // The three calls that take only a handle: each player counts its own handles, so the first army of the list whose
    // armory has this one is meant. A handle below 1, or no player armory in this world (a fight's): false.
    // CancelArmoryFromHandle(Handle) (armory.rs cancel): the armory of that handle, open or waiting, taken away without a
    // reward; whether there was one.
    reg(w, &["TFTArmorySubsystem::CancelArmoryFromHandle"], |w, _, a| {
        let id = arg(a, 0).get(n!("ID")).i();
        let has = |x: &Rc<A::ArmoryPart>| x.0.borrow().is_open(id) || x.0.borrow().is_queued(id);
        let Some((army, arm)) = A::all(w).into_iter().find(|(_, x)| id > 0 && has(x)) else { return b(false) };
        // the armory that opens in the cancelled one's place is opened as every other opener opens one: its tables drawn
        // with the army's context (armory.rs roll) and its timeout timed on the planning clock (schedule_timeout)
        let was_open = arm.0.borrow().is_open(id);
        let done = A::cancel(&arm.0, w, id, A::army_components(w, army.as_ref()));
        if was_open {
            A::schedule_timeout(&arm, w, army);
        }
        b(done)
    });
    // IsArmoryOpen(Handle): some player's OPEN armory has it (a waiting one is not open)
    reg(w, &["TFTArmorySubsystem::IsArmoryOpen"], |w, _, a| {
        let id = arg(a, 0).get(n!("ID")).i();
        if id >= LEFT_OPEN {
            return b(w.part::<LeftOpen>("armories left open").0.borrow().get((id - LEFT_OPEN) as usize).is_some_and(|x| x.1.is_some()));
        }
        b(id > 0 && A::all(w).iter().any(|(_, x)| x.0.borrow().is_open(id)))
    });
    // TimeoutArmoryFromHandle(Handle): the first army whose open armory has the handle gives what its timeout gives now,
    // timerless too, and the next waiting one opens. Sona's form armory.
    reg(w, &["TFTArmorySubsystem::TimeoutArmoryFromHandle"], |w, _, a| {
        let id = arg(a, 0).get(n!("ID")).i();
        if id >= LEFT_OPEN {
            let gives = w.part::<LeftOpen>("armories left open").0.borrow_mut().get_mut((id - LEFT_OPEN) as usize).and_then(|x| Some((x.0, x.1.take()?)));
            let army = gives.as_ref().and_then(|g| w.boards.borrow().iter().find_map(|b| b.armies.borrow().get(&g.0).cloned()));
            return b(gives.zip(army).is_some_and(|((_, d), army)| give_ability_payload(w, &army, &d)));
        }
        let Some((army, arm)) = A::all(w).into_iter().find(|(_, x)| id > 0 && x.0.borrow().is_open(id)) else { return b(false) };
        A::resolve(&arm.0, w, A::army_components(w, army.as_ref()), army.as_ref());
        A::schedule_timeout(&arm, w, army);
        b(true)
    });
    reg(w, &["TFTArmorySubsystem::GrantArmoryFromAsset"], |w, c, a| {
        let data = loaded(w, &arg(a, 1)).filter(|d| w.image.is_a(d.cls, n!("TFTBaseArmoryData")));
        let Some(data) = data else {
            count(w, "GrantArmoryFromAsset (no armory data)");
            return no_handle();
        };
        if w.replay_setup.get() {
            let team = param(&arg(a, 0), n!("Army")).as_obj().and_then(|x| x.ext_ref().and_then(|e| e.actor().map(|a| a.team.get())));
            let part = w.part::<LeftOpen>("armories left open");
            let k = part.0.borrow().iter().position(|x| Some(x.0) == team && x.1.is_some());
            if let Some(k) = k {
                return st(&[("ID", int(LEFT_OPEN + k as i64))]);
            }
        }
        let Some(arm) = player_armory(w, c, "GrantArmoryFromAsset", &arg(a, 0)) else { return no_handle() };
        grant(w, &arm, &arg(a, 0), &data)
    });
    // GrantArmoryFromDataSet: an armory of the data set's entries, in their order, none costing anything (armory.rs
    // data_set_instance); TakeMode is the params' here. An entry that is nothing is a choice too (Masterwork Upgrade on a
    // unit with a Tactician's item, which has no upgrade). bAwardChoiceToTeammates changes nothing: each player of a
    // standard match is a team of its own.
    reg(w, &["TFTArmorySubsystem::GrantArmoryFromDataSet"], |w, c, a| {
        let Some(arm) = player_armory(w, c, "GrantArmoryFromDataSet", &arg(a, 0)) else { return no_handle() };
        let params = arg(a, 0);
        let army = param(&params, n!("Army")).as_obj().cloned();
        let set = arg(a, 1);
        let choices: Vec<Option<ObjRef>> = if matches!(set, Value::List(_)) { set.items().iter().map(|x| loaded(w, x)).collect() } else { Vec::new() };
        let get = |k: Name, d: i64| {
            let v = param(&params, k);
            if v.is_none() {
                d
            } else {
                v.i()
            }
        };
        let mut x = A::data_set_instance(choices, get(n!("Priority"), A::DEFAULT), get(n!("TimeoutSelection"), A::LAST_CHOICE), get(n!("TakeMode"), A::TAKE_ONE),
                                     param(&params, n!("bIsTimerless")).truthy(), param(&params, n!("bDoNotGrantLoot")).truthy());
        let ov = param(&params, n!("SelectionTimeoutSecsOverride"));
        if !x.timerless && !ov.is_none() && ov.f() > 0.0 {
            x.timeout_secs = ov.f();
        }
        x.by = c.caller.as_ref().map(|o| o.cls);
        let components = A::army_components(w, army.as_ref());
        let h = arm.0.borrow_mut().queue(w, x, components);
        A::schedule_timeout(&arm, w, army);
        st(&[("ID", int(h))])
    });
    // GrantArmoryFromTables(Params, DataTableParams, bAwardChoiceToTeammates): each TFTArmoryDataTableParam copied (the same
    // fields as an armory data's DataTableChoices: the set table or DataTable, TablePickStrategy, TableFilters, PickCount,
    // CostAmount and currency) into an instance with no armory data (so no bUniqueArmoryChoices or bShuffleEntries), the
    // params' Priority, TimeoutSelection, TakeMode, bIsTimerless, bDoNotGrantLoot; its choices drawn from the tables when it
    // opens (armory.rs roll). bAwardChoiceToTeammates: no teams in the simulator's match.
    reg(w, &["TFTArmorySubsystem::GrantArmoryFromTables"], |w, c, a| {
        let Some(arm) = player_armory(w, c, "GrantArmoryFromTables", &arg(a, 0)) else { return no_handle() };
        let params = arg(a, 0);
        let army = param(&params, n!("Army")).as_obj().cloned();
        let get = |k: Name, d: i64| {
            let v = param(&params, k);
            if v.is_none() {
                d
            } else {
                v.i()
            }
        };
        let tables: Vec<Value> = arg(a, 1).items();
        let timerless = param(&params, n!("bIsTimerless")).truthy();
        let ov = param(&params, n!("SelectionTimeoutSecsOverride"));
        let timeout_secs = A::selection_secs(timerless, if ov.is_none() { 0.0 } else { ov.f() });
        let x = A::Armory {
            data: None,
            choices: Vec::new(),
            tables,
            timeout: get(n!("TimeoutSelection"), A::LAST_CHOICE),
            take: get(n!("TakeMode"), A::TAKE_ONE),
            priority: get(n!("Priority"), A::DEFAULT),
            costs: Vec::new(),
            handle: 0,
            timerless,
            no_loot: param(&params, n!("bDoNotGrantLoot")).truthy(),
            timeout_secs,
            by: c.caller.as_ref().map(|o| Name::new(&format!("{}{}", o.cls.as_str(), ".Tables"))),
        };
        let components = A::army_components(w, army.as_ref());
        let h = arm.0.borrow_mut().queue(w, x, components);
        A::schedule_timeout(&arm, w, army);
        st(&[("ID", int(h))])
    });
    // AddArmoryGrantOverrides(ArmoryData, Overrides, bReplaceExisting): on the player's own subsystem (its army), else the
    // active one's.
    reg(w, &["TFTArmoryPlayerSubsystem::AddArmoryGrantOverrides"], |w, c, a| {
        let army = c.obj.as_ref().and_then(|o| o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned()));
        let Some(arm) = army.map_or_else(|| A::of_world(w), |x| A::of_army(w, &x)) else { return Value::None };
        let list: Vec<Option<ObjRef>> = arg(a, 1).items().iter().map(|x| loaded(w, x)).collect();
        arm.0.borrow_mut().add_overrides(loaded(w, &arg(a, 0)), &list, arg(a, 2).truthy());
        Value::None
    });
    // the armory's view only
    reg(w, &["TFTArmoryPlayerSubsystem::SetArmoryIconVisibility", "TFTArmoryPlayerSubsystem::SetArmoryDescriptionPopupVisibility"], |_, _, _| Value::None);
    // no task (None) for no army or a handle not above 0
    reg(w, &["TFTAbilityTask_WaitForArmoryLootSelection::WaitForArmoryLootSelection"], |w, _, a| {
        let ability = arg(a, 0);
        let h = arg(a, 2).get(n!("ID"));
        let handle = if h.is_none() { 0 } else { h.i() };
        if ability.as_obj().is_none() || arg(a, 1).as_obj().is_none() || handle <= 0 {
            return Value::None;
        }
        let army = arg(a, 1).as_obj().map_or(0, |x| Rc::as_ptr(x) as usize);
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForArmoryLootSelection"), &ability, |base| WaitArmoryLootSelection { base, handle, army, heard: RefCell::new(None) });
        o.set(n!("OwningArmy"), arg(a, 1));
        o.set(n!("Handle"), st(&[("ID", int(handle))]));
        Value::Obj(o)
    });
}
