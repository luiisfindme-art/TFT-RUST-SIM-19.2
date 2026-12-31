//! The carousel in a player's army world: the custom release rules scripts register, and the carousel's rewards
//! granted. The match's carousel is in carousel.rs and env.rs. An army hears of its own grant once the champion and
//! the item are its own: the item is the last item actor of that name on the bench copy. The champion and the list of
//! offers nobody took are left empty: the one listener, GA_PandorasItems, reads the items only. The rules a player's
//! army world holds are its player's.

use std::cell::RefCell;
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_board::is_army;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::value::*;
use crate::world::World;

/// TFTAbilityTask_WaitForCarouselRewardsGranted: OnRewardsGranted(champion, items, unclaimed champions).
pub struct WaitRewardsGranted {
    base: TaskBase,
    army: Option<ObjRef>,
}
crate::task_obj!(WaitRewardsGranted, "WaitRewardsGranted");

#[derive(Default)]
struct Listeners(RefCell<Vec<Rc<WaitRewardsGranted>>>);

/// (player, rule), in the order registered
#[derive(Default)]
struct Rules(RefCell<Vec<(ObjRef, i64)>>);

impl Task for WaitRewardsGranted {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        w.part::<Listeners>("carousel listeners").0.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        let me = self as *const WaitRewardsGranted;
        crate::natives_gas::leave_list(&mut w.part::<Listeners>("carousel listeners").0.borrow_mut(), |t| std::ptr::eq(Rc::as_ptr(t), me));
    }
}

pub fn register(w: &mut World) {
    reg(w, &["TFTCarouselSubsystem::RegisterCustomCarouselRule"], |w, _, a| {
        let Some(player) = arg(a, 1).as_obj().cloned() else { return Value::None };
        let rule = arg(a, 0).i();
        let rules = w.part::<Rules>("carousel rules");
        let mut l = rules.0.borrow_mut();
        match l.iter_mut().find(|x| Rc::ptr_eq(&x.0, &player)) {
            Some(x) => x.1 = rule,
            None => l.push((player, rule)),
        }
        Value::None
    });
    reg(w, &["TFTCarouselSubsystem::UnregisterCustomCarouselRule"], |w, _, a| {
        let player = arg(a, 1).as_obj().cloned();
        w.part::<Rules>("carousel rules").0.borrow_mut().retain(|x| !player.as_ref().map_or(false, |p| Rc::ptr_eq(&x.0, p)));
        Value::None
    });
    reg(w, &["TFTAbilityTask_WaitForCarouselRewardsGranted::WaitForCarouselRewardsGranted"], |w, _, a| {
        let army = arg(a, 1).as_obj().filter(|o| is_army(o)).cloned();
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForCarouselRewardsGranted"), &arg(a, 0), |base| WaitRewardsGranted { base, army: army.clone() });
        if let Some(army) = army {
            o.set(n!("Army"), Value::Obj(army));
        }
        Value::Obj(o)
    });
}

/// The custom release rule of the army's player in its world (0: none).
pub fn rule_of(w: &World, army: &ObjRef) -> i64 {
    let Some(player) = crate::natives_more::player_of(w, army) else { return 0 };
    let rules = w.part::<Rules>("carousel rules");
    let l = rules.0.borrow();
    l.iter().find(|x| Rc::ptr_eq(&x.0, &player)).map_or(0, |x| x.1)
}

/// The carousel granted the army its champion and items: the tasks of that army are told.
pub fn rewards_granted(w: &World, army: &ObjRef, champion: Option<ObjRef>, items: &[ObjRef]) {
    let listeners: Vec<Rc<WaitRewardsGranted>> = w.part::<Listeners>("carousel listeners").0.borrow().iter().filter(|t| !t.base.ended.get()).cloned().collect();
    for t in &listeners {
        if t.base.ended.get() || t.army.as_ref().map_or(false, |x| !Rc::ptr_eq(x, army)) {
            continue;
        }
        let args = [
            champion.clone().map(Value::Obj).unwrap_or(Value::None),
            Value::new_list(items.iter().map(|i| Value::Obj(i.clone())).collect()),
            Value::new_list(Vec::new()),
        ];
        t.base.fire(w, n!("OnRewardsGranted"), &args);
    }
}
