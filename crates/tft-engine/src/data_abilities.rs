//! The abilities a data gives its actor: one ability of each reference in its ability component's AbilitiesNewer, in
//! order; then the ability modifiers that take the data change that list, each in its turn.
//!
//! The modifiers are the loaded set's: every TFTAbilityModifier of its AbilityModifiers lists is registered in the lists'
//! order with the order Set (ETFTAbilityModifierOrder: Mode 0, Set 1; nothing registers one with Mode in 19.2's data).
//! For a data those whose selector takes it are sorted by that order, highest first, with the unstable sort. A
//! TFTAbilityDataModifier first takes out every ability of the class of each of its AbilitiesToRemove, then puts its
//! AbilitiesToAdd at the end: ability objects, given as they are.
//!
//! 19.2 has one, DA_SetDataAbilityModifierList19's: every TFTGameModeData gets GA_InitializeRandomArmy_C, the players' first
//! champions, which the match crate plays itself (encounters.rs starting_units).

use std::rc::Rc;

use crate::asc::{reference_params, AbilitySpec, AscN};
use crate::fx::IndexMap;
use crate::n;
use crate::value::{Name, ObjRef, Value};
use crate::world::World;

/// An ability of a data's: its class and what its object holds beside the class's defaults
#[derive(Clone)]
pub struct DataAbility {
    pub class: Name,
    pub params: IndexMap<Name, Value>,
}

impl DataAbility {
    /// A reference (TFTGameplayAbilityRef): None when it names no class
    fn of_ref(w: &World, r: &Value) -> Option<DataAbility> {
        Some(DataAbility { class: crate::units::ability_name(r)?, params: reference_params(w, r) })
    }

    /// An ability object: a copy of it runs
    fn of_object(o: &ObjRef) -> DataAbility {
        DataAbility { class: o.cls, params: o.props().iter().map(|(k, v)| (*k, v.clone())).collect() }
    }

    pub fn give(&self, w: &World, s: &Rc<AscN>, level: i64, source: Option<ObjRef>) -> Option<Rc<AbilitySpec>> {
        s.give_ability(w, self.class, level, Some(self.params.clone()), source)
    }
}

/// A registered modifier: its order and the TFTAbilityModifier
pub type Registered = (u8, ObjRef);

/// ETFTAbilityModifierOrder::Set
pub const SET: u8 = 1;

/// The loaded set's modifiers, in the order they are registered
fn registered(w: &World) -> Rc<Vec<Registered>> {
    #[derive(Default)]
    struct Known(std::cell::OnceCell<Rc<Vec<Registered>>>);
    let k = w.part::<Known>("ability modifiers");
    k.0.get_or_init(|| {
        let lists = crate::variation::set_datas(w).into_iter().flat_map(|d| d.get_n(n!("AbilityModifiers")).items());
        let all = lists.filter_map(|l| crate::tables::loaded(w, &l)).flat_map(|l| l.get_n(n!("Modifiers")).items());
        Rc::new(all.filter_map(|m| m.as_obj().cloned()).map(|m| (SET, m)).collect())
    })
    .clone()
}

/// Whether a modifier's selector takes the data: Type 1 its class or one below the selector's, Type 0 the very data it
/// names; no other
fn takes(w: &World, m: &ObjRef, data: &ObjRef) -> bool {
    let sel = m.get_n(n!("TargetDataSelector"));
    match sel.get(n!("Type")).i() {
        1 => sel.get(n!("TargetClassData")).class_name().is_some_and(|c| w.image.is_a(data.cls, c)),
        0 => crate::tables::loaded(w, &sel.get(n!("TargetData"))).is_some_and(|d| d.path == data.path && d.path.is_some()),
        _ => false,
    }
}

/// The abilities a data gives, in the order they are given
pub fn of(w: &World, data: &ObjRef) -> Vec<DataAbility> {
    with(w, data, &registered(w))
}

/// `of` with these modifiers registered
pub fn with(w: &World, data: &ObjRef, registered: &[Registered]) -> Vec<DataAbility> {
    let refs = data.get_n(n!("AbilityComponent")).get(n!("AbilitiesNewer")).items();
    let mut out: Vec<DataAbility> = refs.iter().filter(|r| !r.is_none()).filter_map(|r| DataAbility::of_ref(w, r)).collect();
    let mut mine: Vec<&Registered> = registered.iter().filter(|m| takes(w, &m.1, data)).collect();
    crate::natives_board::ue_sort(&mut mine, |a, b| a.0 > b.0);
    for (_, m) in mine {
        let objects = |k: Name| m.get_n(k).items().into_iter().filter_map(|x| x.as_obj().cloned()).collect::<Vec<_>>();
        for gone in objects(n!("AbilitiesToRemove")) {
            out.retain(|a| a.class != gone.cls);
        }
        out.extend(objects(n!("AbilitiesToAdd")).iter().map(DataAbility::of_object));
    }
    out
}
