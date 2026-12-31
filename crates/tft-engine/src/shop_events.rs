//! The shop's events as tasks, the shop's own lists a script changes, and a few small natives augments ask. Registered after
//! ride (natives.rs), so these are the engine's answers.

use std::cell::RefCell;
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_gas::new_task;
use crate::natives_shop::{army_from_obj, listen_for, shop_of, unlisten_for};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::vm::Callback;
use crate::world::World;

thread_local! {
    /// each task fire counted, by the task's delegate
    pub static FIRED: RefCell<crate::fx::IndexMap<String, i64>> = RefCell::new(Default::default());
}

/// The task's player: the one named, else the ability's own (natives_more::player_of); None: no task.
fn player(w: &World, ability: &ObjRef, named: &Value) -> Option<ObjRef> {
    match named {
        Value::Obj(p) => Some(p.clone()),
        _ => crate::natives_more::player_of(w, ability),
    }
}

/// What a shop task passes on of the shop's delegate.
enum Pass {
    /// every send, its arguments as they are
    All,
    /// a sale of `actor`, or any sale with `entire` (WaitForActorSold)
    Sold { actor: Value, entire: bool },
}

/// A task bound to one of the shop's delegates while it lives.
pub struct ShopTask {
    base: TaskBase,
    delegate: Name,
    out: Name,
    pass: Pass,
    /// whose shop's: its player's (PlayerOwner), whoever the match is driving as the task starts or ends
    army: RefCell<Option<ObjRef>>,
    heard: RefCell<Option<Value>>,
}
crate::task_obj!(ShopTask, "ShopTask");

impl Task for ShopTask {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        if let Pass::Sold { actor, .. } = &self.pass {
            // WaitForActorSold: no actor, the task ends; bound to the shop of the actor's army's player. It ends with the
            // actor
            let me: Rc<dyn Task> = self.clone();
            if !crate::army_events::watch_or_cancel(w, actor, &me) {
                return;
            }
            let Value::Obj(a) = actor else { return };
            let Some(army) = crate::natives_board::army_of(w, a) else { return };
            let Some(p) = crate::natives_more::player_of(w, &army) else { return };
            self.base.obj().set(n!("PlayerOwner"), Value::Obj(p));
        }
        let me = Rc::downgrade(&self);
        let heard = Value::Ext(Rc::new(Callback(Box::new(move |w: &World, a: &[Value]| {
            if let Some(t) = me.upgrade() {
                let go = match &t.pass {
                    Pass::All => true,
                    Pass::Sold { actor, entire } => *entire || (!arg(a, 0).is_none() && is(&arg(a, 0), actor)),
                };
                if go {
                    if !t.base.ended.get() {
                        FIRED.with(|f| *f.borrow_mut().entry(t.out.as_str().to_owned()).or_insert(0) += 1);
                    }
                    t.base.fire(w, t.out, a);
                }
            }
        }))));
        let army = self.base.obj().get(n!("PlayerOwner")).and_then(|p| p.as_obj().and_then(|p| army_from_obj(w, p)));
        listen_for(w, army.as_ref(), self.delegate, heard.clone());
        *self.army.borrow_mut() = army;
        *self.heard.borrow_mut() = Some(heard);
    }
    fn cleanup(&self, w: &World) {
        if matches!(self.pass, Pass::Sold { .. }) {
            crate::army_events::unwatch(w, self as *const ShopTask as *const ());
        }
        if let Some(h) = self.heard.borrow().as_ref() {
            unlisten_for(w, self.army.borrow().as_ref(), self.delegate, h);
        }
    }
}

fn shop_task(w: &World, cls: &str, ability: &Value, named: &Value, delegate: Name, out: Name, pass: Pass) -> Option<ObjRef> {
    let ab = ability.as_obj().cloned()?;
    let p = player(w, &ab, named)?;
    let (o, _) = new_task(w, Name::new(cls), ability, |base| ShopTask { base, delegate, out, pass, army: Default::default(), heard: RefCell::new(None) });
    o.set(n!("PlayerOwner"), Value::Obj(p));
    Some(o)
}

// ---------------------------------------------------------------- bits
/// A bit of a 32-bit number is clear (the shift takes the low five bits).
fn clear(data: i64, i: i64) -> bool {
    (data >> (i & 31)) & 1 == 0
}

fn place(a: &[Value], i: usize) -> Value {
    match a.get(i) {
        Some(Value::Place(p)) => p.get(),
        Some(v) => v.clone(),
        None => Value::None,
    }
}

fn int_of(v: &Value) -> i64 {
    if v.truthy() {
        v.i()
    } else {
        0
    }
}

// ---------------------------------------------------------------- traits
/// The trait contributions a data object names (its TraitComponent's ContributionEntries).
fn contributions_of(w: &World, data: &Value) -> Vec<Value> {
    let Value::Obj(d) = data else { return Vec::new() };
    // as the world's match has it (the drawn Collab group)
    let c = crate::variation::of(w).component(d, n!("TraitComponent"));
    c.get(n!("ContributionEntries")).items().into_iter().filter(|e| matches!(e, Value::Struct(_))).collect()
}

/// Does the data's trait component name the trait?
pub(crate) fn names_trait(w: &World, data: &Value, trait_: &Value) -> bool {
    contributions_of(w, data).iter().any(|e| is(&e.get(n!("TraitData")), trait_))
}

/// An item's effect classes name a TFTTraitEffectComponent of the trait.
pub(crate) fn item_grants_trait(w: &World, data: &ObjRef, trait_: &Value) -> bool {
    if !matches!(trait_, Value::Obj(_)) || !w.image.is_a_str(data.cls, "TFTItemData") {
        return false;
    }
    let holder = data.get(n!("ItemEffectsComponent")).unwrap_or(Value::None);
    let effects = if holder.is_none() { Vec::new() } else { holder.get(n!("ItemEffects")).items() };
    for e in effects {
        let Some(cls) = e.get(n!("Effect")).class_name() else { continue };
        let comps = w.image.class_defaults(cls).get(&n!("GEComponents")).cloned().unwrap_or(Value::None);
        for c in comps.items() {
            let Value::Obj(c) = c else { continue };
            if w.image.is_a_str(c.cls, "TFTTraitEffectComponent") && is(&c.get_n(n!("Trait")), trait_) {
                return true;
            }
        }
    }
    false
}

/// IncludeRow of TFTDataGrantsTraitDataTableFilter. A row that is no actor data fails first.
fn data_grants_trait_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    if !w.image.is_a(data.cls, n!("TFTActorData")) {
        return false;
    }
    let passes = |o: &ObjRef| {
        let need = o.get(n!("RequiredTraits")).unwrap_or(Value::None).items();
        let without = o.get(n!("ExcludedTraits")).unwrap_or(Value::None).items();
        if !need.is_empty() && !need.iter().any(|t| item_grants_trait(w, data, t)) {
            return false;
        }
        !without.iter().any(|t| item_grants_trait(w, data, t))
    };
    if !passes(flt) {
        return false;
    }
    match crate::tables::context_component(w, ctx, Some(n!("TFTTraitDataContext"))) {
        Some(tc) => passes(&tc),
        None => true,
    }
}

/// The data's role tags: (explicit tags, parent tags).
fn role_tags(w: &World, data: &ObjRef) -> (Vec<Name>, Vec<Name>) {
    let comp = data.get(n!("Components")).unwrap_or(Value::None).items().into_iter().find_map(|c| match c {
        Value::Obj(o) if w.image.is_a_str(o.cls, "TFTActorRoleDataComponent") => Some(o),
        _ => None,
    });
    let Some(comp) = comp else { return (Vec::new(), Vec::new()) };
    let role = crate::tables::loaded(w, &comp.get_n(n!("RoleData")));
    let mut tags = role.map(|r| r.get_n(n!("RoleTags"))).unwrap_or(Value::None);
    if T::names(&tags).is_empty() {
        tags = comp.get_n(n!("RoleTags"));
    }
    let parents = if tags.is_none() { Vec::new() } else { tags.get(n!("ParentTags")).items().iter().filter(|t| T::valid(t)).map(T::name_of).collect() };
    (T::names(&tags), parents)
}

/// IncludeRow of TFTChampionRoleTagDataFilter.
fn champion_role_tag_filter(w: &World, flt: &ObjRef, _ctx: &ObjRef, data: &ObjRef) -> bool {
    let (tags, parents) = role_tags(w, data);
    if T::names(&flt.get_n(n!("RequiredTags"))).iter().any(|t| !tags.contains(t) && !parents.contains(t)) {
        return false;
    }
    !T::names(&flt.get_n(n!("ExcludedTags"))).iter().any(|t| tags.contains(t))
}

pub fn register(w: &mut World) {
    reg(w, &["TFTAbilityTask_WaitForUnitPurchased::WaitForUnitPurchased"], |w, _, a| {
        shop_task(w, "TFTAbilityTask_WaitForUnitPurchased", &arg(a, 0), &arg(a, 1), n!("OnShopUnitPurchased"), n!("UnitPurchased"), Pass::All)
            .map(Value::Obj)
            .unwrap_or(Value::None)
    });
    // WaitForXPPurchased(Ability, Player): the shop's OnXPPurchased, passed on as ExpPurchased(the army's ExpPerPurchase now)
    reg(w, &["TFTAbilityTask_WaitForXPPurchased::WaitForXPPurchased"], |w, _, a| {
        shop_task(w, "TFTAbilityTask_WaitForXPPurchased", &arg(a, 0), &arg(a, 1), n!("OnXPPurchased"), n!("ExpPurchased"), Pass::All)
            .map(Value::Obj)
            .unwrap_or(Value::None)
    });
    reg(w, &["TFTAbilityTask_WaitForShopSlotChanged::WaitForShopSlotChanged"], |w, _, a| {
        shop_task(w, "TFTAbilityTask_WaitForShopSlotChanged", &arg(a, 0), &arg(a, 1), n!("OnShopSlotChanged"), n!("ShopSlotChanged"), Pass::All)
            .map(Value::Obj)
            .unwrap_or(Value::None)
    });
    reg(w, &["TFTAbilityTask_WaitForActorSold::WaitForActorSold"], |w, _, a| {
        let ability = arg(a, 0);
        // no task for an ability that is over
        if ability.as_obj().is_none() || crate::natives_gas::ability_over(&ability) {
            return Value::None;
        }
        let entire = arg(a, 2).truthy();
        let actor = match arg(a, 1) {
            Value::None => match ability.as_obj().and_then(ability_of) {
                Some(ab) => Value::Obj(ab.asc().owner()),
                None => Value::None,
            },
            v => v,
        };
        let actor = match actor {
            Value::Obj(o) if is_actor(&o) => Value::Obj(o),
            _ => Value::None,
        };
        let pass = Pass::Sold { actor, entire };
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForActorSold"), &ability, |base| ShopTask { base, delegate: n!("OnActorSold"), out: n!("ActorSold"), pass, army: Default::default(), heard: RefCell::new(None) });
        o.set(n!("bTriggerForEntireArmy"), b(entire));
        Value::Obj(o)
    });

    // ---------------------------------------------------------------- the shop's lists
    reg(w, &["TFTShopPlayerSubsystem::AddShopSlotCostModifier"], |w, c, a| {
        let Some(sh) = shop_of(w, c, "AddShopSlotCostModifier") else { return Value::None };
        let m = arg(a, 1);
        let cost = m.get(n!("CostAmount"));
        sh.add_cost_modifier(int_of(&arg(a, 0)), int_of(&m.get(n!("Mode"))) as u8, f32r(if cost.get(n!("Amount")).truthy() { cost.get(n!("Amount")).f() } else { 0.0 }), int_of(&m.get(n!("Lifetime"))) as u8, int_of(&m.get(n!("LifetimeCount"))));
        Value::None
    });
    reg(w, &["TFTShopPlayerSubsystem::SetDisableTag"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "SetDisableTag") {
            let t = arg(a, 0);
            if T::valid(&t) {
                sh.set_disable_tag(T::name_of(&t).as_str());
            }
        }
        Value::None
    });
    reg(w, &["TFTShopPlayerSubsystem::ClearDisableTag"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "ClearDisableTag") {
            let t = arg(a, 0);
            if T::valid(&t) {
                sh.clear_disable_tag(T::name_of(&t).as_str());
            }
        }
        Value::None
    });

    // SetRerollDisableTag / ClearRerollDisableTag (Shop::set_reroll_disable_tag)
    reg(w, &["TFTShopPlayerSubsystem::SetRerollDisableTag"], |w, c, a| {
        let t = arg(a, 0);
        if let (Some(sh), true) = (shop_of(w, c, "SetRerollDisableTag"), T::valid(&t)) {
            sh.set_reroll_disable_tag(T::name_of(&t).as_str());
        }
        Value::None
    });
    reg(w, &["TFTShopPlayerSubsystem::ClearRerollDisableTag"], |w, c, a| {
        let t = arg(a, 0);
        if let (Some(sh), true) = (shop_of(w, c, "ClearRerollDisableTag"), T::valid(&t)) {
            sh.clear_reroll_disable_tag(T::name_of(&t).as_str());
        }
        Value::None
    });

    // Unreal's GetValidValue: the value when the enum has it, else the enum's MAX. No 19.2 script calls this; the
    // entries of Set 18's one enum (Enum_Primal18_Selection: 0..5, MAX 6) are listed, any other passes its value.
    reg(w, &["KismetNodeHelperLibrary::GetValidValue"], |_, _, a| {
        let v = int_of(&arg(a, 1));
        let max = match &arg(a, 0) {
            Value::Obj(o) if o.path.map_or(false, |p| p.as_str().ends_with("Enum_Primal18_Selection")) => Some(6),
            _ => None,
        };
        int(match max {
            Some(m) if !(0..m).contains(&v) => m,
            _ => v,
        })
    });

    // ---------------------------------------------------------------- bits
    reg(w, &["KismetNodeHelperLibrary::MarkBit"], |_, _, a| {
        let i = int_of(&arg(a, 1));
        if i <= 31 {
            let v = ((int_of(&place(a, 0)) | (1i64 << (i & 31))) & 0xffff_ffff) as u32 as i32 as i64;
            out(a, 0, int(v));
        }
        Value::None
    });
    reg(w, &["KismetNodeHelperLibrary::ClearAllBits"], |_, _, a| {
        out(a, 0, int(0));
        Value::None
    });
    reg(w, &["KismetNodeHelperLibrary::HasUnmarkedBit"], |_, _, a| {
        let (data, n) = (int_of(&arg(a, 0)), int_of(&arg(a, 1)));
        b((1..=31).contains(&n) && (0..n).any(|i| clear(data, i)))
    });
    reg(w, &["KismetNodeHelperLibrary::GetUnmarkedBit"], |w, _, a| {
        if arg(a, 3).truthy() {
            w.count_missing("KismetNodeHelperLibrary::GetRandomUnmarkedBit");
        }
        let (data, mut s0, n) = (int_of(&arg(a, 0)), int_of(&arg(a, 1)), int_of(&arg(a, 2)));
        if !((1..=31).contains(&n) && (0..n).any(|i| clear(data, i))) {
            return int(-1);
        }
        if !(0 <= s0 && s0 < n) {
            s0 = 0;
        }
        while !clear(data, s0) {
            s0 = (s0 + 1) % n;
        }
        int(s0)
    });

    // ---------------------------------------------------------------- the dice, traits
    reg(w, &["TFTAugmentSubsystem::Get3d6CheatForArmy"], |_, _, _| st(&[("bCheatEnabled", b(false)), ("Die1", int(1)), ("Die2", int(1)), ("Die3", int(1))]));
    reg(w, &["TFTTraitSubsystem::GetDataTraitContributions"], |w, _, a| {
        let outv = contributions_of(w, &arg(a, 0))
            .iter()
            .map(|e| st(&[("TraitData", e.get(n!("TraitData"))), ("ContributionAmount", int(int_of(&e.get(n!("Amount"))))), ("BenefitAmount", int(0)), ("Visibility", int(0))]))
            .collect();
        Value::new_list(outv)
    });
    reg(w, &["TFTDataGrantsTraitDataTableFilter::MakeTFTDataGrantsTraitDataTableFilter"], |w, _, a| {
        if arg(a, 0).is_none() {
            return int(1);
        }
        let cls = n!("TFTDataGrantsTraitDataTableFilter");
        let flt = w.make_obj(cls, Name::new(&format!("{}_{}", cls, w.handle())), w.image.class_defaults(cls), None);
        flt.set(n!("RequiredTraits"), Value::new_list(arg(a, 1).items()));
        flt.set(n!("ExcludedTraits"), Value::new_list(arg(a, 2).items()));
        out(a, 3, Value::Obj(flt));
        int(0)
    });
    crate::tables::add_filter(w, n!("TFTDataGrantsTraitDataTableFilter"), data_grants_trait_filter);
    crate::tables::add_filter(w, n!("TFTChampionRoleTagDataFilter"), champion_role_tag_filter);
}
