//! Items: a thing a unit holds, with an ability system of its own.

use std::cell::RefCell;
use std::rc::Rc;

use crate::asc::{self, *};
use crate::n;
use crate::natives_board::{evaluate_rule, keep_live, rule};
use crate::natives_gas::{idle_task, new_task, target_data, TargetData};
use crate::py::*;
use crate::tags as T;
use crate::units::{apply_standing, raw_ability_props, raw_attributes, raw_meta_mods};
use crate::value::*;
use crate::world::World;

/// An item: an actor of its own for its whole life, on a holder (a unit, or an army's item bench) or on none.
pub struct ItemN {
    pub a: ActorN,
    /// its holder: none before its first equip and after an unequip
    on: RefCell<Option<ObjRef>>,
    /// the army of its first owner, whose player it keeps; none: no player
    of: RefCell<Option<ObjRef>>,
    /// its effects' records, one an entry of its ItemEffects
    records: RefCell<Vec<Rc<EffectRecord>>>,
}

/// One effect of an item: the entry's target rules, the ONE spec its item's ability system made for it, and who has it.
struct EffectRecord {
    rules: Vec<Value>,
    spec: Rc<SpecN>,
    on: RefCell<Vec<(ObjRef, i64)>>,
}

impl ItemN {
    pub fn held_by(&self) -> Option<ObjRef> {
        self.on.borrow().clone()
    }
}

impl ExtObj for ItemN {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "item"
    }
    fn actor(&self) -> Option<&ActorN> {
        Some(&self.a)
    }
    fn holder(&self) -> Option<ObjRef> {
        self.held_by()
    }
}

/// (team, item data name) -> the unit an item given to that army goes on (TFTItemSubsystem::GrantItem).
#[derive(Default)]
pub struct ItemHolders(pub RefCell<crate::fx::HashMap<(i64, Name), ObjRef>>);

pub fn item_of(o: &ObjRef) -> Option<Rc<ItemN>> {
    o.ext::<ItemN>()
}

/// An item actor that is there (made, not destroyed).
fn live_item(o: &ObjRef) -> Option<Rc<ItemN>> {
    item_of(o).filter(|it| !it.a.destroyed.get())
}

fn live_actor(o: &ObjRef) -> bool {
    actor_ext(o).map_or(false, |e| !e.actor().unwrap().destroyed.get()) && !crate::natives_more::pooled(o)
}

/// The actor's item holder component (TFTItemHolderComponent), one object per actor, made when first asked for.
pub fn holder_component(w: &World, holder: &ObjRef) -> ObjRef {
    if let Some(Value::Obj(s)) = holder.props().get(&n!("@item_holder")).cloned() {
        return s;
    }
    let s = w.make_obj(n!("TFTItemHolderComponent"), n!("ItemHolderComponent"), Rc::new(Default::default()), Some(holder.clone()));
    holder.set(n!("@item_holder"), Value::Obj(s.clone()));
    s
}

/// The item belongs to this owner now: its Owner, its side and its place.
fn owned_by(obj: &ObjRef, it: &ItemN, owner: &ObjRef) {
    let he = actor_ext(owner).unwrap();
    let h = he.actor().unwrap();
    *obj.outer.borrow_mut() = Some(owner.clone());
    it.a.team.set(h.team.get());
    *it.a.board.borrow_mut() = h.board.borrow().clone();
    it.a.pos.set(h.pos.get());
}

fn new_item(w: &World, data: &ObjRef, owner: &ObjRef) -> (ObjRef, Rc<ItemN>) {
    let key = actor_ext(owner).unwrap().actor().unwrap().key;
    let (obj, a) = ActorN::make(w, n!("TFTItem"), Name::new(&format!("{}@{key}", data.name)));
    *a.data.borrow_mut() = Some(data.clone());
    crate::units::make_sets(w, &a.asc, data);
    a.left.set(true);
    a.coord.set(None);
    let it = Rc::new(ItemN { a, on: RefCell::new(None), of: RefCell::new(None), records: RefCell::new(Vec::new()) });
    owned_by(&obj, &it, owner);
    obj.set(n!("ItemHolder"), Value::None);
    obj.set_ext(it.clone());
    (obj, it)
}

#[derive(Default)]
struct ItemIndex(RefCell<crate::fx::IndexMap<Name, Name>>);

fn index(w: &World) -> Rc<ItemIndex> {
    // the image's own data: made once for every world
    w.image.memo("item index", || {
        let mut m = crate::fx::IndexMap::default();
        for p in &w.image.raw_order {
            if w.image.raw[p]["class"].as_str() == Some("TFTItemData") {
                m.insert(Name::new(p.as_str().rsplit('.').next().unwrap_or("")), *p);
            }
        }
        ItemIndex(RefCell::new(m))
    })
}

/// An item's data by its name (DA_InfinityEdge), or the data object itself.
pub fn find_item(w: &World, name: &Value) -> Option<ObjRef> {
    match name {
        Value::Obj(o) => Some(o.clone()),
        Value::Soft(p) => w.image.object(*p),
        Value::Str(s) => {
            let path = index(w).0.borrow().get(s).copied()?;
            w.image.object(path)
        }
        _ => None,
    }
}

pub fn items_of(x: &Value) -> Vec<ObjRef> {
    match x.as_obj().filter(|o| is_actor(o)) {
        Some(o) => o.props().get(&n!("@items")).cloned().unwrap_or(Value::None).items().into_iter().filter_map(|i| i.as_obj().cloned()).collect(),
        None => Vec::new(),
    }
}

pub fn item_tags(data: Option<&ObjRef>) -> Vec<Name> {
    data.map(|d| T::names(&d.get_n(crate::n!("ItemTags")))).unwrap_or_default()
}

fn item_data(i: &ObjRef) -> Option<ObjRef> {
    actor_ext(i).and_then(|e| e.actor().unwrap().data.borrow().clone())
}

fn push_item(holder: &ObjRef, item: &ObjRef) {
    let got = holder.props().get(&n!("@items")).cloned();
    match got {
        Some(Value::List(l)) => l.borrow_mut().push(Value::Obj(item.clone())),
        _ => holder.set(n!("@items"), Value::new_list(vec![Value::Obj(item.clone())])),
    }
}

#[derive(Default)]
pub struct EquipListeners(pub RefCell<Vec<Rc<WaitEquipped>>>);

#[derive(Default)]
pub struct ItemEquipListeners(pub RefCell<Vec<Rc<WaitItemEquip>>>);

#[derive(Default)]
pub struct ItemUnequipListeners(pub RefCell<Vec<Rc<WaitItemUnequip>>>);

/// The item's ability system owns its data's ItemTags (units::apply_data does the same for a data pushed onto the item
/// later). In the game the item also holds DragDrop.Draggable.Item (its data's drag component): only the drag rules of
/// the player's hand ask for it, so it is left out here. Combat.InCombat: units.rs items_in_combat.
fn item_data_tags(w: &World, s: &Rc<AscN>, data: &ObjRef, tags_l: &ListRef) {
    for t in item_tags(Some(data)) {
        s.tags.add1(w, t);
        tags_l.borrow_mut().push(Value::Str(t));
    }
}

/// Put an item on a unit: the item's own abilities and effects, then its effects on whom its rules pick.
pub fn equip(w: &World, unit: &ObjRef, name: &Value) -> Option<ObjRef> {
    equip_with(w, unit, name, None)
}

/// equip, with `made` run on the new item once its data is on it and before it acts for its holder: a cloned item
/// (natives_clone.rs: the clone operations run before the item holder equips it). No test is asked (try_equip does).
pub fn equip_with(w: &World, unit: &ObjRef, name: &Value, made: Option<&dyn Fn(&World, &ObjRef)>) -> Option<ObjRef> {
    let data = find_item(w, name)?;
    let (item, it) = spawn_item(w, &data, unit);
    if let Some(f) = made {
        f(w, &item);
    }
    hand_over(w, &item, &it, unit, false);
    Some(item)
}

/// An item made from its data for an owner: the actor with the data's numbers, effects and abilities on it, on no holder
/// yet; it keeps the player of this first owner.
pub fn spawn_item(w: &World, data: &ObjRef, owner: &ObjRef) -> (ObjRef, Rc<ItemN>) {
    let (item, it) = new_item(w, data, owner);
    let s = it.a.asc.clone();
    for nm in ["Stack", "Stack2"] {
        s.init_attr(Name::new(nm), 0.0, None);
    }
    s.init_attr(n!("Level"), 1.0, None);
    // what the data put on the item, in the form units::apply_data keeps (the actor data stack's first entry): a data
    // pushed onto the item later (PushUpgradeDataToItem: Radiantize, Thief's Gloves) takes it off
    let (tags_l, effects_l, abilities_l) = (Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())), Rc::new(RefCell::new(Vec::new())));
    item_data_tags(w, &s, data, &tags_l);
    let comp = data.get_n(crate::n!("AbilityComponent"));
    let raw = raw_ability_props(w, &comp);
    for (nm, v) in raw_attributes(&raw) {
        s.init_attr(nm, v, None);
    }
    let mut mods = raw_meta_mods(w, &raw);
    mods.extend(data.get_n(crate::n!("CalcComponent")).get(crate::n!("Calculations")).items());
    if !mods.is_empty() {
        let h = apply_standing(w, &s, 1.0, mods);
        if h != -1 {
            effects_l.borrow_mut().push(Value::Int(h));
        }
    }
    w.actors.borrow_mut().push(item.clone());
    for cls in comp.get(crate::n!("Effects")).items() {
        if let Some(c) = cls.class_name() {
            let h = s.apply_to_self(w, c, 1.0, 1, None);
            if h != -1 {
                effects_l.borrow_mut().push(Value::Int(h));
            }
        }
    }
    // (their source object is the ability system's avatar, this actor, as a unit's)
    for ab in crate::data_abilities::of(w, data) {
        if let Some(spec) = ab.give(w, &s, 1, Some(item.clone())) {
            abilities_l.borrow_mut().push(Value::Ext(spec));
        }
    }
    let mut rf = crate::fx::IndexMap::default();
    rf.insert(n!("data"), Value::Obj(data.clone()));
    rf.insert(n!("tags"), Value::List(tags_l));
    rf.insert(n!("effects"), Value::List(effects_l));
    rf.insert(n!("abilities"), Value::List(abilities_l));
    item.set(n!("@stack"), Value::new_list(vec![Value::new_struct(rf)]));
    *it.of.borrow_mut() = crate::natives_board::army_of(w, owner);
    (item, it)
}

/// The hand-over after a successful add: the item at the end of the holder's list, off its old holder (take_off), the new
/// holder and owner set, its effects, its equip abilities, then the events (tell_equipped).
fn hand_over(w: &World, item: &ObjRef, it: &Rc<ItemN>, holder: &ObjRef, combined: bool) {
    let slot = change_holder(w, item, it, holder);
    item_effects_on(w, item, it);
    equip_event(w, item, it);
    if !it.a.destroyed.get() {
        if asc_of(holder).is_some_and(|h| h.tags.has(n!("Combat.InCombat"))) {
            it.a.asc.tags.add1(w, n!("Combat.InCombat")); // (the holder's; units.rs items_in_combat)
        }
        tell_equipped(w, item, holder, &slot, combined);
    }
}

/// The item at the end of the new holder's list, off its old one, with its holder and owner set; the holder's component.
fn change_holder(w: &World, item: &ObjRef, it: &Rc<ItemN>, holder: &ObjRef) -> ObjRef {
    push_item(holder, item);
    asc::held_items_changed(w, holder);
    if it.held_by().is_some() {
        take_off(w, item, it);
    }
    *it.on.borrow_mut() = Some(holder.clone());
    owned_by(item, it, holder);
    let slot = holder_component(w, holder);
    item.set(n!("ItemHolder"), Value::Obj(slot.clone()));
    tell_match(w, holder, item, true);
    slot
}

/// The equipped events, after the item's effects and abilities: the item's own (native: the last bound first; the
/// OnEquipItem tasks), then the holder's (the OnItemEquipped tasks) and the subsystem's, both script events (the first
/// bound first) with (holder, item, made by a combination).
fn tell_equipped(w: &World, item: &ObjRef, holder: &ObjRef, slot: &ObjRef, combined: bool) {
    let own = w.part::<ItemEquipListeners>("item equip listeners").0.borrow().clone();
    for t in own.iter().rev() {
        t.heard(w, item, slot);
    }
    let args = [Value::Obj(slot.clone()), Value::Obj(item.clone()), b(combined)];
    let theirs = w.part::<EquipListeners>("equip listeners").0.borrow().clone();
    for t in theirs {
        t.heard(w, holder, &args);
    }
    crate::army_events::broadcast_script(w, crate::army_events::ITEM_EQUIPPED, &args);
}

/// An army's target effects look for their targets again (every registration the ARMY owns).
fn army_looks_again(w: &World, army: Option<ObjRef>) {
    if let Some(a) = army.filter(live_actor) {
        crate::target_effects::refresh_owned(w, &a);
    }
}

fn used_up_item(data: &ObjRef) -> bool {
    let tags = item_tags(Some(data));
    T::has(&tags, n!("Item.Equippable.Consumable"), false) || T::has(&tags, n!("Item.Equippable.Reusable"), false)
}

/// Is the item used up on this holder: a consumable or reusable data on a holder with Item.Holder.Consumer?
fn consumed(w: &World, data: &ObjRef, holder: &ObjRef) -> bool {
    used_up_item(data) && holder_info(w, holder).is_some_and(|h| h.has("Item.Holder.Consumer"))
}

/// The entries of an item's ItemEffects: effect class, target rules, Lifetime.
fn effect_entries(data: &ObjRef) -> Vec<(Name, Vec<Value>, i64)> {
    let list = data.get_n(crate::n!("ItemEffectsComponent")).get(crate::n!("ItemEffects")).items();
    list.iter().filter_map(|e| Some((e.get(crate::n!("Effect")).class_name()?, e.get(crate::n!("TargetingRules")).items(), e.get(crate::n!("Lifetime")).i()))).collect()
}

/// Whom an entry's rules pick, run in order from the item's holder.
fn picked_by(w: &World, holder: &ObjRef, rules: &[Value]) -> Vec<ObjRef> {
    let mut targets = TargetData::new(Value::Obj(holder.clone()), Vec::new(), Vec::new());
    for r in rules {
        targets = evaluate_rule(w, &targets, r);
    }
    let list = target_data(&targets).map(|d| d.actors.borrow().clone()).unwrap_or_default();
    list.iter().filter_map(|t| t.as_obj().filter(|o| is_actor(o)).cloned()).collect()
}

/// The item subsystem's operation queue: first in, first out until empty; an operation asked for while one runs waits for
/// its turn.
#[derive(Default)]
struct ItemOps {
    queue: RefCell<std::collections::VecDeque<(ItemOp, ObjRef)>>,
    busy: std::cell::Cell<bool>,
}

#[derive(Clone, Copy, PartialEq)]
enum ItemOp {
    /// the records of the item's entries (for a consumed item only those with Lifetime 1)
    Make,
    /// each record's targets picked again
    Pick,
    /// the records off
    Off,
}

fn item_op(w: &World, op: ItemOp, item: &ObjRef) {
    let ops = w.part::<ItemOps>("item operations");
    ops.queue.borrow_mut().push_back((op, item.clone()));
    if ops.busy.replace(true) {
        return;
    }
    loop {
        let next = ops.queue.borrow_mut().pop_front();
        let Some((op, item)) = next else { break };
        let Some(it) = item_of(&item) else { continue };
        match op {
            ItemOp::Make => {
                let Some(data) = item_data(&item) else { continue };
                let used = it.held_by().is_some_and(|h| consumed(w, &data, &h));
                let made: Vec<Rc<EffectRecord>> = effect_entries(&data)
                    .into_iter()
                    .filter(|e| !used || e.2 == 1)
                    .map(|(cls, rules, _)| Rc::new(EffectRecord { rules, spec: SpecN::new(w, cls, 1.0, Some(it.a.asc.clone()), None), on: RefCell::new(Vec::new()) }))
                    .collect();
                it.records.borrow_mut().extend(made);
            }
            ItemOp::Pick => {
                let records = it.records.borrow().clone();
                for r in records {
                    pick_again(w, &it, &r);
                }
            }
            ItemOp::Off => {
                let records = std::mem::take(&mut *it.records.borrow_mut());
                for r in records {
                    let on = std::mem::take(&mut *r.on.borrow_mut());
                    for (t, h) in on {
                        off_target(w, &t, h);
                    }
                }
            }
        }
    }
    ops.busy.set(false);
}

fn off_target(w: &World, t: &ObjRef, h: i64) {
    let eff = asc::asc_of(t).and_then(|s| s.effects.borrow().get(&h).cloned());
    if let Some(eff) = eff {
        remove_effect(w, &eff, false);
    }
}

/// ItemOp::Pick for one record: a target no longer picked loses the effect, one still picked keeps it untouched, a new one
/// gets the record's spec.
fn pick_again(w: &World, it: &ItemN, r: &EffectRecord) {
    let Some(holder) = it.held_by() else { return };
    let picked = picked_by(w, &holder, &r.rules);
    let had = std::mem::take(&mut *r.on.borrow_mut());
    for (t, h) in had {
        if picked.iter().any(|p| Rc::ptr_eq(p, &t)) {
            r.on.borrow_mut().push((t, h));
        } else {
            off_target(w, &t, h);
        }
    }
    for t in picked {
        if r.on.borrow().iter().any(|(x, _)| Rc::ptr_eq(x, &t)) {
            continue;
        }
        let ts = asc::asc_of(&t).unwrap();
        let h = apply_spec(w, &r.spec.a_copy(), Some(&ts));
        if h != -1 {
            r.on.borrow_mut().push((t, h));
        }
    }
}

/// The item's effects on (its top data's ItemEffectsComponent, seen from its holder): ItemOp::Make and Pick, then its army
/// looks again. A consumed item (a consumable or reusable on a Consumer holder) first puts its entries with Lifetime 0 on
/// whom their rules pick, once, with no record: nothing takes them off; then the operations only when it has an entry with
/// Lifetime 1 (the Golden Remover's army effect) and is still held.
fn item_effects_on(w: &World, item: &ObjRef, it: &Rc<ItemN>) {
    let (Some(data), Some(holder)) = (item_data(item), it.held_by()) else { return };
    if consumed(w, &data, &holder) {
        let entries = effect_entries(&data);
        for (cls, rules, _) in entries.iter().filter(|e| e.2 == 0) {
            for t in picked_by(w, &holder, rules) {
                let spec = SpecN::new(w, *cls, 1.0, Some(it.a.asc.clone()), None);
                apply_spec(w, &spec, asc::asc_of(&t).as_ref());
            }
        }
        if !entries.iter().any(|e| e.2 == 1) || it.a.destroyed.get() || it.held_by().is_none() {
            return;
        }
    }
    item_op(w, ItemOp::Make, item);
    item_op(w, ItemOp::Pick, item);
    army_looks_again(w, crate::natives_board::army_of(w, item));
}

/// Every item the army's units hold picks its targets again: on each location change of the army, a removal, a deploy and
/// a way home, unit by unit in the army's list, item by item. Only an item with a rule that can answer otherwise after a
/// move is asked: every other entry picks its wearer (or its army).
pub fn army_picks_again(w: &World, army: &ObjRef) {
    let moves = |v: &Value| v.as_obj().is_some_and(|o| !["TFTAddSelfTargetRule", "TR_Add_SelfIfNotArmy_C", "TFTAddOwnArmyTargetRule"].contains(&o.cls.as_str()));
    for (u, _, _) in crate::natives_board::army_entries(army).unwrap_or_default() {
        for i in items_of(&Value::Obj(u)) {
            if live_item(&i).is_some_and(|it| it.records.borrow().iter().any(|r| r.rules.iter().any(moves))) {
                item_op(w, ItemOp::Pick, &i);
            }
        }
    }
}

/// The item subsystem hears an army's location changes and removals from the match's start on (bound before any script's
/// task, so these native events reach it last).
pub fn watch_places(w: &World) {
    use crate::army_events as AE;
    if w.part::<ByScript>("items by script").1.replace(true) {
        return;
    }
    for name in [AE::LOCATION_CHANGED, AE::REMOVED_FROM_ARMY] {
        AE::listen(w, name, Rc::new(|w: &World, a: &[Value]| {
            if let Some(army) = arg(a, 0).as_obj() {
                army_picks_again(w, army);
            }
        }));
    }
}

/// The item's equip abilities: an item whose data's ItemTags HasTag Item.Equippable.Consumable or
/// Item.Equippable.Reusable starts nothing unless its holder has Item.Holder.Consumer; otherwise every ability of the
/// item's ability system triggered by Item.Event.Equip (in grant order) that is not active is started: no gameplay event,
/// no payload. (Unequip cancels them.)
fn equip_event(w: &World, item: &ObjRef, it: &Rc<ItemN>) {
    let (Some(data), Some(holder)) = (item_data(item), it.held_by()) else { return };
    if used_up_item(&data) && !consumed(w, &data, &holder) {
        return;
    }
    for spec in equip_abilities(it) {
        if spec.active_count.get() == 0 {
            it.a.asc.try_activate(w, &spec, None);
        }
    }
}

fn equip_abilities(it: &ItemN) -> Vec<Rc<AbilitySpec>> {
    it.a.asc.specs.borrow().iter().filter(|sp| sp.triggers.borrow().contains(&n!("Item.Event.Equip"))).cloned().collect()
}

/// After a push or a pop on an item (its effects already on again, with its army's target effects looked at again in
/// item_effects_on): the equip event when asked and the holder is valid.
fn item_pushed(w: &World, item: &ObjRef, it: &Rc<ItemN>, trigger_equip: bool) {
    if let Some(army) = it.held_by().and_then(|h| crate::natives_board::army_of(w, &h)) {
        asc::army_waits(w, &army); // (an item changed)
    }
    if trigger_equip && it.held_by().is_some_and(|h| live_actor(&h)) {
        equip_event(w, item, it);
    }
}

fn persisted(v: &Value) -> Vec<Name> {
    val(v).items().iter().filter_map(attr_name).collect()
}

/// An item lying with an army, on its item bench, is equipped like an item on a unit, with the ARMY as its wearer: its
/// effects go on whom their rules pick from the army (a Tactician's item: the army itself, one team place more; an emblem:
/// nobody), its equip abilities start (a consumable's or reusable's not: the army is no Item.Holder.Consumer), the army's
/// listeners hear of it as of a unit's. An attribute whose set the army lacks is not changed (asc.rs holds_set).
pub fn hold_item(w: &World, holder: &ObjRef, name: Name) -> Option<ObjRef> {
    let data = find_item(w, &Value::Str(name))?;
    let (item, it) = spawn_item(w, &data, holder);
    hand_over(w, &item, &it, holder, false);
    Some(item)
}

/// UnequipItem's core: the item's own event with its holder (native: the last bound first); its effects off; its equip
/// abilities cancelled, in the trigger map's order; its army remembered; no owner; out of the holder's list, no holder; the
/// holder's and the subsystem's script events; that army's target effects look again. The item lives on, with the
/// abilities its data gave it.
fn take_off(w: &World, item: &ObjRef, it: &Rc<ItemN>) {
    let Some(holder) = it.held_by() else { return };
    let slot = holder_component(w, &holder);
    let own = w.part::<ItemUnequipListeners>("item unequip listeners").0.borrow().clone();
    for t in own.iter().rev() {
        t.heard(w, item, &slot);
    }
    item_op(w, ItemOp::Off, item);
    for spec in equip_abilities(it) {
        let insts: Vec<ObjRef> = spec.instances.borrow().clone();
        for inst in insts {
            if ability_of(&inst).map_or(false, |x| x.active.get()) {
                it.a.asc.end_ability(w, &inst, true);
            }
        }
    }
    let army = crate::natives_board::army_of(w, &holder);
    *item.outer.borrow_mut() = None;
    if let Some(Value::List(l)) = holder.props().get(&n!("@items")).cloned() {
        let mut l = l.borrow_mut();
        if let Some(p) = l.iter().position(|x| x.as_obj().map_or(false, |o| Rc::ptr_eq(o, item))) {
            l.remove(p);
        }
    }
    *it.on.borrow_mut() = None;
    item.set(n!("ItemHolder"), Value::None);
    asc::held_items_changed(w, &holder);
    tell_match(w, &holder, item, false);
    crate::army_events::broadcast_script(w, crate::army_events::ITEM_UNEQUIPPED, &[Value::Obj(slot), Value::Obj(item.clone())]);
    army_looks_again(w, army);
    it.a.asc.tags.remove1(w, n!("Combat.InCombat"));
}

/// DestroyItem: off its holder, when it has one, then the actor's end.
pub fn unequip(w: &World, item: &ObjRef) {
    let Some(it) = live_item(item) else { return };
    take_off(w, item, &it);
    // (who watches its end is told before its abilities end)
    crate::army_events::watched_gone(w, item);
    let s = it.a.asc.clone();
    let specs: Vec<_> = s.specs.borrow().clone();
    for spec in specs {
        s.remove_ability(w, &spec);
    }
    w.actors.borrow_mut().retain(|x| !Rc::ptr_eq(x, item));
    it.a.destroyed.set(true);
}

// ---------------------------------------------------------------------------------------------------- the equip test
/// What a holder's data says of it as an item holder (its TFTItemHolderDataComponent: the unit's or the player army's).
struct HolderInfo {
    tags: Vec<Name>,
    blocked: Vec<Name>,
    capacity: i64,
}

impl HolderInfo {
    fn has(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t.as_str() == tag)
    }
}

/// None: the actor has no item holder (an item, a trait ...).
fn holder_info(w: &World, holder: &ObjRef) -> Option<HolderInfo> {
    let data = if crate::natives_board::is_army(holder) {
        crate::target_effects::player_army_data(w)
    } else if item_of(holder).is_some() {
        None
    } else {
        actor_ext(holder).and_then(|e| e.actor().unwrap().data.borrow().clone())
    }?;
    let comp = data.get_n(n!("Components")).items().into_iter().find_map(|c| c.as_obj().filter(|c| w.image.is_a_str(c.cls, "TFTItemHolderDataComponent")).cloned())?;
    Some(HolderInfo { tags: T::names(&comp.get_n(n!("DefaultItemHolderTags"))), blocked: T::names(&comp.get_n(n!("BlockedItemTags"))), capacity: comp.get_n(n!("DefaultTotalItemCapacity")).i() })
}

fn number_or_one(data: &ObjRef, key: Name) -> i64 {
    match data.get_n(key) {
        Value::None => 1,
        v => v.i(),
    }
}

fn slots_taken(data: &ObjRef) -> i64 {
    number_or_one(data, n!("ItemSlotsTaken"))
}

fn stack_limit(data: &ObjRef) -> i64 {
    number_or_one(data, n!("StackLimit"))
}

fn item_has_tag(item: &ObjRef, tag: Name) -> bool {
    asc::asc_of(item).is_some_and(|s| s.tags.has(tag))
}

/// Does an item of this data fit the holder? It joins an open stack of its own data (StackLimit), or its size (1 where all
/// items use one place) is within the places left; `ignores`: the item has Item.Equippable.IgnoreItemCapacity; `freed`: an
/// item whose place counts as free.
fn fits(holder: &ObjRef, h: &HolderInfo, data: &ObjRef, ignores: bool, freed: Option<&ObjRef>) -> bool {
    let one = h.has("Item.Holder.AllItemsUseOneCapacity");
    let size = |d: &ObjRef| if one { 1 } else { slots_taken(d) };
    let mut held: Vec<(ObjRef, i64)> = Vec::new();
    for i in items_of(&Value::Obj(holder.clone())).iter().filter(|i| live_item(i).is_some() && !item_has_tag(i, n!("Item.Equippable.IgnoreItemCapacity"))) {
        let Some(d) = item_data(i) else { continue };
        match held.iter_mut().find(|(x, _)| Rc::ptr_eq(x, &d)) {
            Some(e) => e.1 += 1,
            None => held.push((d, 1)),
        }
    }
    let limit = stack_limit(data);
    if limit > 1 && freed.is_none() && held.iter().any(|(d, n)| Rc::ptr_eq(d, data) && n % limit != 0) {
        return true;
    }
    if ignores {
        return true;
    }
    let places = |(d, n): &(ObjRef, i64)| match stack_limit(d) {
        l if l > 0 => (n + l - 1) / l * size(d),
        _ => n * size(d),
    };
    let used: i64 = held.iter().map(places).sum();
    let free = freed.and_then(item_data).map_or(0, |d| size(&d));
    size(data) <= h.capacity - used + free
}

/// The item two datas combine into, in either order.
fn combination(w: &World, a: &ObjRef, b: &ObjRef) -> Option<ObjRef> {
    let made = recipes(&w.image).combine(a.name, b.name)?;
    find_item(w, &Value::Str(made))
}

/// The held item, by the walk given, that would combine with this data, and the data it makes; only on a holder that
/// combines, and none of them with Item.Equippable.CantBeCombined.
fn partner(w: &World, holder: &ObjRef, h: &HolderInfo, data: &ObjRef, last_first: bool) -> Option<(ObjRef, ObjRef)> {
    if !h.has("Item.Holder.Combiner") {
        return None;
    }
    let mut held = items_of(&Value::Obj(holder.clone()));
    if last_first {
        held.reverse();
    }
    held.into_iter().filter(|i| live_item(i).is_some() && !item_has_tag(i, n!("Item.Equippable.CantBeCombined"))).find_map(|i| {
        let made = combination(w, &item_data(&i)?, data)?;
        Some((i, made))
    })
}

/// TryEquipItem's result codes; 0: equipped
pub const EQUIPPED: i64 = 0;
pub const NO_OWNER: i64 = 2;
pub const NO_ITEM: i64 = 3;
pub const NO_HOLDER: i64 = 4;
pub const OTHER_PLAYER: i64 = 6;
pub const BLOCKED: i64 = 7;
pub const CONDITION: i64 = 8;
pub const BLOCKED_TAG: i64 = 9;
pub const NO_ROOM: i64 = 10;
pub const HELD_ALREADY: i64 = 12;

/// CanEquipItem's core on a data, only for a holder that can block (Item.Holder.CanBlockEquip): a held item's BlockedItems
/// name it (7); each of its EquipConditions must keep the holder in the set that holds it alone (8); the holder's blocked
/// tags (9).
fn equip_core(w: &World, holder: &ObjRef, h: &HolderInfo, data: &ObjRef) -> i64 {
    if !h.has("Item.Holder.CanBlockEquip") {
        return EQUIPPED;
    }
    let me = data.path.map(|p| p.as_str().to_string());
    for i in items_of(&Value::Obj(holder.clone())) {
        let blocks = item_data(&i).map(|d| d.get_n(n!("BlockedItems")).items()).unwrap_or_default();
        if blocks.iter().filter_map(data_path).any(|p| Some(p) == me) {
            return BLOCKED;
        }
    }
    for c in data.get_n(n!("EquipConditions")).items() {
        let rules = c.get(n!("TargetRules")).items();
        let mut set = TargetData::new(Value::Obj(holder.clone()), vec![Value::Obj(holder.clone())], Vec::new());
        for r in rules.iter().filter(|r| !r.is_none()) {
            set = evaluate_rule(w, &set, r);
        }
        let stays = target_data(&set).is_some_and(|d| d.actors.borrow().iter().any(|x| x.as_obj().is_some_and(|o| Rc::ptr_eq(o, holder))));
        if !rules.is_empty() && !stays {
            return CONDITION;
        }
    }
    let tags = item_tags(Some(data));
    if h.blocked.iter().any(|t| T::has(&tags, *t, false)) {
        return BLOCKED_TAG;
    }
    EQUIPPED
}

/// The equip test: 0, or the code of the first test that fails. (5, an eliminated player's item: the engine's eliminated
/// armies ask for nothing.)
pub fn can_equip(w: &World, item: &ObjRef, holder: &ObjRef) -> i64 {
    let (Some(it), Some(data)) = (live_item(item), item_data(item)) else { return NO_ITEM };
    let Some(h) = holder_info(w, holder).filter(|_| live_actor(holder)) else { return NO_HOLDER };
    let (mine, theirs) = (it.of.borrow().clone(), crate::natives_board::army_of(w, holder));
    if let (Some(a), Some(b)) = (&mine, &theirs) {
        if !Rc::ptr_eq(a, b) {
            return OTHER_PLAYER;
        }
    }
    if partner(w, holder, &h, &data, false).is_some() {
        return EQUIPPED;
    }
    match equip_core(w, holder, &h, &data) {
        EQUIPPED if !fits(holder, &h, &data, item_has_tag(item, n!("Item.Equippable.IgnoreItemCapacity")), None) => NO_ROOM,
        code => code,
    }
}

/// CanEquipItemData: a data has no player; with a partner in the holder the COMBINED data is the one tested, the partner's
/// place counted as free.
pub fn can_equip_data(w: &World, data: &ObjRef, holder: &ObjRef) -> bool {
    let Some(h) = holder_info(w, holder).filter(|_| live_actor(holder)) else { return false };
    let (asked, freed) = match partner(w, holder, &h, data, false) {
        Some((held, made)) => (made, Some(held)),
        None => (data.clone(), None),
    };
    equip_core(w, holder, &h, &asked) == EQUIPPED && fits(holder, &h, &asked, false, freed.as_ref())
}

/// The combination: the holder's items from the last to the first; the first that combines with the incoming one: the
/// combined item made, both components off their holders (the incoming one first) and destroyed.
fn try_combine(w: &World, item: &ObjRef, holder: &ObjRef, h: &HolderInfo) -> Option<ObjRef> {
    if item_has_tag(item, n!("Item.Equippable.CantBeCombined")) {
        return None;
    }
    let (held, made) = partner(w, holder, h, &item_data(item)?, true)?;
    let (new, _) = spawn_item(w, &made, holder);
    for c in [item, &held] {
        unequip(w, c);
    }
    Some(new)
}

/// TryEquipItem of an item that exists on an owner: the result code, 0 when it is equipped. In order: owner, item, holder
/// component; the equip test; the combination, whose item is tested with the core test and told to the combine event before
/// it goes on; the add and the hand-over; a consumable's end or a reusable's way back; a failed add's put-backs. (No item
/// of the set is an item mod, so there is no swap of one.)
pub fn try_equip(w: &World, item: &ObjRef, owner: &ObjRef) -> i64 {
    if !live_actor(owner) {
        return NO_OWNER;
    }
    let Some(it) = live_item(item).filter(|_| item_data(item).is_some()) else { return NO_ITEM };
    let Some(h) = holder_info(w, owner) else { return NO_HOLDER };
    let before = it.held_by();
    let place = before.as_ref().and_then(|p| items_of(&Value::Obj(p.clone())).iter().position(|x| Rc::ptr_eq(x, item)));
    let code = can_equip(w, item, owner);
    if code != EQUIPPED {
        return code;
    }
    let made = try_combine(w, item, owner, &h);
    let mut code = EQUIPPED;
    if let Some(new) = &made {
        code = item_data(new).map_or(NO_ITEM, |d| equip_core(w, owner, &h, &d));
        let slot = holder_component(w, owner);
        // (a native list, the last bound first)
        crate::army_events::broadcast(w, crate::army_events::ITEM_COMBINED, &[Value::Obj(slot), Value::Obj(new.clone())]);
    }
    let target = made.clone().unwrap_or_else(|| item.clone());
    let Some(ti) = live_item(&target) else { return NO_ITEM };
    if code == EQUIPPED {
        // the add
        let ignores = item_has_tag(&target, n!("Item.Equippable.IgnoreItemCapacity"));
        if item_data(&target).map_or(true, |d| !fits(owner, &h, &d, ignores, None)) {
            code = NO_ROOM;
        } else if items_of(&Value::Obj(owner.clone())).iter().any(|x| Rc::ptr_eq(x, &target)) {
            code = HELD_ALREADY;
        }
    }
    if code != EQUIPPED {
        // the put-backs: the item to the previous holder's owner; a combined item nobody takes is destroyed
        if let Some(p) = before.filter(live_actor).filter(|_| ti.held_by().is_none()) {
            try_equip(w, &target, &p);
        }
        if made.is_some() && !ti.a.destroyed.get() && ti.held_by().is_none() {
            unequip(w, &target);
        }
        return code;
    }
    hand_over(w, &target, &ti, owner, made.is_some());
    if live_item(&target).is_some() && h.has("Item.Holder.Consumer") {
        let tags = item_tags(item_data(&target).as_ref());
        if tags.contains(&n!("Item.Equippable.Consumable")) {
            unequip(w, &target);
        } else if let Some(p) = before.filter(live_actor).filter(|_| tags.contains(&n!("Item.Equippable.Reusable"))) {
            try_equip(w, &target, &p);
            if ti.held_by().is_some_and(|x| Rc::ptr_eq(&x, &p)) {
                if let (Some(i), Some(Value::List(l))) = (place, p.props().get(&n!("@items")).cloned()) {
                    let mut l = l.borrow_mut();
                    if let Some(e) = l.pop() {
                        let at = i.min(l.len());
                        l.insert(at, e); // back at its old slot
                    }
                }
            }
        }
    }
    EQUIPPED
}

/// Is the change of a unit's items a script's (true: the match hears it) or the match's own (false: it knows it)?
#[derive(Default)]
struct ByScript(std::cell::Cell<bool>, /* watch_places is bound */ std::cell::Cell<bool>);

fn asked_by<R>(w: &World, script: bool, f: impl FnOnce() -> R) -> R {
    let part = w.part::<ByScript>("items by script");
    let was = part.0.replace(script);
    let out = f();
    part.0.set(was);
    out
}

/// The match's unit follows what a script does to its actor's items (natives_shop.rs unit_item): one gone, or one more at
/// the end. The item bench it takes back by itself (army_items.rs take_bench); an effect's items it never holds.
fn tell_match(w: &World, holder: &ObjRef, item: &ObjRef, joined: bool) {
    if !w.part::<ByScript>("items by script").0.get() || crate::natives_board::is_army(holder) || item.props().contains_key(&n!("@by_effect")) {
        return;
    }
    let bridge = crate::natives_board::army_of(w, holder).and_then(|a| crate::natives_shop::shop_of_army(w, &a));
    if let (Some(sh), Some(d)) = (bridge, item_data(item)) {
        sh.unit_item(holder, d.name, joined);
    }
}

/// A script changed the item's data (PushUpgradeDataToItem and back): the match's unit holds the item under its new name.
fn renamed(w: &World, item: &ObjRef, it: &ItemN, was: Option<ObjRef>) {
    let (Some(holder), Some(was), Some(now)) = (it.held_by(), was, item_data(item)) else { return };
    if crate::natives_board::is_army(&holder) || item.props().contains_key(&n!("@by_effect")) {
        return;
    }
    if let Some(sh) = crate::natives_board::army_of(w, &holder).and_then(|a| crate::natives_shop::shop_of_army(w, &a)) {
        sh.unit_item_named(&holder, was.name, now.name);
    }
}

/// TFTTraitEffectComponent (an emblem, a trait's own contribution effect): while the effect is on, its target counts
/// for the trait by the component's Contribution:
/// - the amount: the Calculation's entries folded in order on the active effect's spec (asc::combine), then
///   floor(sum + 0.5); no entry gives 0;
/// - the add: the amount is worked out from the ACTIVE effect (an effect without a handle adds nothing), kept with the
///   effect and added to the trait's dynamic contribution, even an amount of 0;
/// - the change, when an attribute the entries read changes: worked out again; when it differs from the kept amount, the
///   new one is kept and only the difference is added (benefit-only when the difference is above 0);
/// - the removal: the kept amount (1 when none is kept) is taken off, with bBenefitOnly NOT the component's.
/// GE_KDA19_StarLevelContribution_C's entry is 1 x the target's TFTLevelAttributes.Level - 1: a K/DA unit adds its star
/// less one, and again when it stars up; 23 of 19.2's 24 components add a fixed 1. A Contribution without a Calculation
/// does not occur in 19.2 (then: Value, else 1).
/// All three go through the dynamic component as UpdateDynamicTraitContribution does (traits.rs
/// update_dynamic_contribution: no amount below 0, no entry made by a decrease, the entry gone when both numbers are
/// under 1), on the same entry a script's update writes (GA_Sona19_SwapForm_C's K/DA -1).
fn trait_contribution_amount(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) -> i64 {
    let amount = comp.get_n(crate::n!("Contribution"));
    let parts = if matches!(amount, Value::Struct(_)) { amount.get(crate::n!("Calculation")) } else { Value::None };
    if matches!(parts, Value::List(_)) {
        let s = if parts.items().is_empty() { 0.0 } else { f32r(crate::asc::combine(w, &parts, spec, Some(target))) };
        return (s as f32 + 0.5).floor() as i64;
    }
    let v = if matches!(amount, Value::Struct(_)) { amount.get(crate::n!("Value")) } else { Value::None };
    if v.truthy() {
        v.i()
    } else {
        1
    }
}

fn trait_effect_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let Value::Obj(t) = comp.get_n(crate::n!("Trait")) else { return };
    let Some(eff) = eff else { return };
    let nn = trait_contribution_amount(w, comp, spec, target);
    if let Some((_, old)) = eff.trait_contribution.borrow_mut().replace((t.clone(), nn)) {
        // told again (a re-application of the same active effect): the change's difference only, as the change does
        if nn != old {
            crate::traits::update_dynamic_contribution(w, &target.owner(), &t, nn - old, nn - old > 0);
        }
        return;
    }
    crate::traits::update_dynamic_contribution(w, &target.owner(), &t, nn, comp.get_n(crate::n!("bBenefitOnly")).truthy());
    // the change: a listener on each attribute the Calculation's entries read
    let amount = comp.get_n(crate::n!("Contribution"));
    let parts = if matches!(amount, Value::Struct(_)) { amount.get(crate::n!("Calculation")) } else { Value::None };
    for p in parts.items() {
        let a = p.get(crate::n!("Value")).get(crate::n!("AttributeBasedMagnitude"));
        let cap = a.get(crate::n!("BackingAttribute"));
        let Some(name) = crate::asc::attr_name(&cap.get(crate::n!("AttributeToCapture"))) else { continue };
        let who = if crate::asc::vnum(&cap, crate::n!("AttributeSource"), 0.0) as i64 == 0 { spec.source.clone() } else { Some(target.clone()) };
        let Some(who) = who else { continue };
        let (weak, comp2) = (Rc::downgrade(eff), comp.clone());
        let f: crate::asc::AttrListener = Rc::new(move |w: &World, _n, _old, _new| {
            let Some(e) = weak.upgrade() else { return };
            if e.removed.get() {
                return;
            }
            let now = trait_contribution_amount(w, &comp2, &e.spec, &e.target);
            let kept = e.trait_contribution.borrow().clone();
            if let Some((t, was)) = kept {
                if now != was {
                    *e.trait_contribution.borrow_mut() = Some((t.clone(), now));
                    crate::traits::update_dynamic_contribution(w, &e.target.owner(), &t, now - was, now - was > 0);
                }
            }
        });
        who.attr_listeners.borrow_mut().entry(name).or_default().push(f);
    }
}

/// TFTTraitEffectComponent's removal: the kept amount comes off the count, with bBenefitOnly the component's NOT (an amount
/// of 0 undoes the add's benefit-only step).
fn trait_effect_removed(w: &World, comp: &ObjRef, eff: &Rc<Eff>) {
    let kept = eff.trait_contribution.borrow_mut().take();
    let (t, amount) = match kept {
        Some(x) => x,
        None => {
            let Value::Obj(t) = comp.get_n(crate::n!("Trait")) else { return };
            (t, 1)
        }
    };
    crate::traits::update_dynamic_contribution(w, &eff.target.owner(), &t, -amount, !comp.get_n(crate::n!("bBenefitOnly")).truthy());
}

/// TFTItemEffectComponent: each item of the component is made, in list order, gets the component's tags and is then
/// equipped by TryEquipItem on the effect's target; one that can not be equipped is destroyed. A lasting effect's items go
/// with it (item_effect_removed); an instant one's stay.
fn item_effect_component(w: &World, comp: &ObjRef, _spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let holder = target.owner();
    if !is_actor(&holder) || item_of(&holder).is_some() {
        return;
    }
    let tags = T::names(&comp.get_n(crate::n!("ItemTags")));
    for d in comp.get_n(crate::n!("ItemDatas")).items() {
        let Some(data) = find_item(w, &d) else { continue };
        let (item, it) = spawn_item(w, &data, &holder);
        if let Some(eff) = eff {
            item.set(n!("@by_effect"), int(eff.handle));
        }
        for tag in &tags {
            it.a.asc.tags.add1(w, *tag);
        }
        if try_equip(w, &item, &holder) != EQUIPPED {
            unequip(w, &item);
        }
    }
}

/// UImmunityGameplayEffectComponent's OnActiveGameplayEffectAdded: the effect's queries are bound to the unit's
/// application queries while it is on (asc.rs immune asks them; a removed effect is dropped there).
fn immunity_applied(_w: &World, _comp: &ObjRef, _spec: &Rc<SpecN>, target: &Rc<AscN>, eff: Option<&Rc<Eff>>) {
    let Some(eff) = eff else { return };
    let owner = target.owner();
    let mut handles = owner.props().get(&n!("@immunity")).map(|v| v.items()).unwrap_or_default();
    handles.push(Value::Int(eff.handle));
    owner.set(n!("@immunity"), Value::new_list(handles));
}

/// The effect goes: each of its items that is still there is unequipped and destroyed, whoever holds it now.
fn item_effect_removed(w: &World, _comp: &ObjRef, eff: &Rc<Eff>) {
    let mine: Vec<ObjRef> = w.actors.borrow().iter().filter(|i| i.props().get(&n!("@by_effect")).is_some_and(|v| v.i() == eff.handle)).cloned().collect();
    for item in mine {
        unequip(w, &item);
    }
}

fn val(x: &Value) -> Value {
    match x {
        Value::Place(p) => p.get(),
        other => other.clone(),
    }
}

/// An item whose data has this tag, or one under it, is not among the items an actor is said to hold; one without data is.
pub fn counts(data: Option<&ObjRef>) -> bool {
    !T::has(&item_tags(data), n!("Item.Equippable.Item.ExcludeFromCount"), false)
}

/// The name of an item's data, none for one that is not among the items an actor is said to hold (counts).
pub fn data_name_counted(item: &ObjRef) -> Option<String> {
    let d = item_data(item)?;
    counts(Some(&d)).then(|| d.name.as_str().to_string())
}

/// The item meets the whole requirement: RequireTags, IgnoreTags and TagQuery, asked of the tags its own ability system
/// holds: its data's, and those the effect that gave it put there (Temporary, ThiefsGlovesItem, CantRemove: on no item's
/// data). So ask the lists of a holder's items and the two target rules on held items.
fn meets(item: &ObjRef, requirements: &Value) -> bool {
    asc_of(item).is_some_and(|a| crate::ride::requirements_met(requirements, &a.tags.all()))
}

/// Two tag containers as one requirement with an empty query.
fn requirement_of(require: &Value, ignore: &Value) -> Value {
    let mut r = crate::fx::IndexMap::default();
    r.insert(n!("RequireTags"), val(require));
    r.insert(n!("IgnoreTags"), val(ignore));
    Value::new_struct(r)
}

/// TFTAbilityTask_OnItemEquipped: an item put on the named holder (a unit, or an army: its item bench):
/// OnItemEquipped(holder component, item, made by a combination).
pub struct WaitEquipped {
    base: TaskBase,
    who: Option<ObjRef>,
}
crate::task_obj!(WaitEquipped, "WaitEquipped");

impl Task for WaitEquipped {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        // (it ends with its actor)
        let me: Rc<dyn Task> = self.clone();
        if !crate::army_events::watch_or_cancel(w, &self.who.clone().map_or(Value::None, Value::Obj), &me) {
            return;
        }
        w.part::<EquipListeners>("equip listeners").0.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        let me = self as *const WaitEquipped;
        crate::army_events::unwatch(w, me as *const ());
        w.part::<EquipListeners>("equip listeners").0.borrow_mut().retain(|t| !std::ptr::eq(Rc::as_ptr(t), me));
    }
}

impl WaitEquipped {
    fn heard(&self, w: &World, holder: &ObjRef, args: &[Value]) {
        if !self.base.ended.get() && self.who.as_ref().map_or(false, |x| Rc::ptr_eq(x, holder)) {
            self.base.fire(w, n!("OnItemEquipped"), args);
        }
    }
}

/// TFTAbilityTask_OnEquipItem: fires OnItemEquip(Holder) when the watched item actor is equipped.
pub struct WaitItemEquip {
    base: TaskBase,
    item: Option<ObjRef>,
}
crate::task_obj!(WaitItemEquip, "WaitItemEquip");

impl Task for WaitItemEquip {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        w.part::<ItemEquipListeners>("item equip listeners").0.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        let me = self as *const WaitItemEquip;
        w.part::<ItemEquipListeners>("item equip listeners").0.borrow_mut().retain(|t| !std::ptr::eq(Rc::as_ptr(t), me));
    }
}

impl WaitItemEquip {
    fn heard(&self, w: &World, item: &ObjRef, holder: &ObjRef) {
        if !self.base.ended.get() && self.item.as_ref().map_or(true, |x| Rc::ptr_eq(x, item)) {
            self.base.fire(w, n!("OnItemEquip"), &[Value::Obj(holder.clone())]);
        }
    }
}

/// TFTAbilityTask_OnUnequipItem: fires OnItemUnequip(Holder) when the watched item actor is unequipped.
pub struct WaitItemUnequip {
    base: TaskBase,
    item: Option<ObjRef>,
}
crate::task_obj!(WaitItemUnequip, "WaitItemUnequip");

impl Task for WaitItemUnequip {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        w.part::<ItemUnequipListeners>("item unequip listeners").0.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        let me = self as *const WaitItemUnequip;
        w.part::<ItemUnequipListeners>("item unequip listeners").0.borrow_mut().retain(|t| !std::ptr::eq(Rc::as_ptr(t), me));
    }
}

impl WaitItemUnequip {
    fn heard(&self, w: &World, item: &ObjRef, holder: &ObjRef) {
        if !self.base.ended.get() && self.item.as_ref().map_or(true, |x| Rc::ptr_eq(x, item)) {
            self.base.fire(w, n!("OnItemUnequip"), &[Value::Obj(holder.clone())]);
        }
    }
}

/// The items of a unit that leaves its army (sold, used up by a star-up, ended by a script) come off it and live on, for the
/// place the match has for them (an item is one actor for its whole life, its stacks with it); what an effect gave ends
/// with the unit.
pub fn take_all_off(w: &World, unit: &ObjRef) -> Vec<(Name, ObjRef)> {
    asked_by(w, false, || {
        let mine = synced_items(unit);
        for (_, item) in &mine {
            take_off(w, item, &item_of(item).unwrap());
        }
        for item in items_of(&Value::Obj(unit.clone())) {
            unequip(w, &item);
        }
        mine
    })
}

/// Every item a unit holds comes off it (unequip: listeners told, its effects on others off, its abilities gone), for a
/// unit leaving the army (sold, or used up by a star-up: the frame has put its items on the item bench or the unit that
/// stays, where the next sync equips them again) and for the old actor of a unit remade (Bridge::recreate_unit: what
/// neither the new actor nor the item bench took). A sold Tactician's Crown so takes its +1 MaxTeamSizeBonus off the army.
pub fn unequip_all(w: &World, unit: &ObjRef) {
    asked_by(w, false, || {
        for item in items_of(&Value::Obj(unit.clone())) {
            unequip(w, &item);
        }
    });
}

/// A re-made unit's items go from the old actor to the new one, in the old holder's order: TryEquipItem of each. One that
/// is refused stays on the old actor. (The match's unit keeps its list: the caller takes the refused out.)
pub(crate) fn take_over(w: &World, old: &ObjRef, new: &ObjRef) {
    asked_by(w, false, || {
        for item in items_of(&Value::Obj(old.clone())) {
            try_equip(w, &item, new);
        }
    });
}

/// The items a unit's actor holds and its match unit does not (`desired`: the match's list): they left it for the item bench,
/// for a combination, or for good.
pub fn loose_items(unit: &ObjRef, desired: &[Name]) -> Vec<(Name, ObjRef)> {
    match_against(synced_items(unit), desired).1
}

/// The held items against the wanted names: (the wanted ones not held, the held ones not wanted).
fn match_against(have: Vec<(Name, ObjRef)>, desired: &[Name]) -> (Vec<Name>, Vec<(Name, ObjRef)>) {
    let mut rest = have;
    let mut add = Vec::new();
    for &want in desired {
        match rest.iter().position(|(n, _)| *n == want) {
            Some(j) => {
                rest.remove(j);
            }
            None => add.push(want),
        }
    }
    (add, rest)
}

/// A unit's TFTItem actors as its match unit's items (`desired`): the player's equips, in the game's own steps. An item
/// keeps its actor when it moves (`loose`: the actors off the item bench or off a unit whose place is not found yet); a
/// component meeting the unit's component: both end (the one that came first), the combine event is sent, and the made
/// item goes on after it. What is held and not wanted any more ends. Items an effect gave are left alone.
pub fn sync_unit_items(w: &World, unit: &ObjRef, desired: &[Name], loose: &mut Vec<(Name, ObjRef)>) {
    let (add, off) = match_against(synced_items(unit), desired);
    if add.is_empty() && off.is_empty() {
        return;
    }
    asked_by(w, false, || {
        let recipes = recipes(&w.image);
        let mut made: Vec<Option<ObjRef>> = Vec::new();
        let mut off = off;
        loose.retain(|(_, x)| !off.iter().any(|(_, o)| Rc::ptr_eq(o, x)));
        for want in &add {
            // the unit's own component and one that came; else two that came (a star-up's), unless the item itself did
            let joins = |x: Name| loose.iter().position(|(y, _)| recipes.combine(x, *y) == Some(*want));
            let own = off.iter().enumerate().find_map(|(i, (x, _))| joins(*x).map(|j| (i, j)));
            let came = || {
                let known = loose.iter().any(|(n, _)| n == want);
                (0..loose.len()).filter(|_| !known).find_map(|i| (i + 1..loose.len()).find(|&j| recipes.combine(loose[i].0, loose[j].0) == Some(*want)).map(|j| (i, j)))
            };
            let pair = own.map(|p| (true, p)).or_else(|| came().map(|p| (false, p)));
            made.push(pair.and_then(|(own, (i, j))| {
                let data = find_item(w, &Value::Str(*want))?;
                let (new, _) = spawn_item(w, &data, unit);
                let incoming = loose.remove(j);
                for (_, c) in [incoming, if own { off.remove(i) } else { loose.remove(i) }] {
                    unequip(w, &c);
                }
                let slot = holder_component(w, unit);
                crate::army_events::broadcast(w, crate::army_events::ITEM_COMBINED, &[Value::Obj(slot), Value::Obj(new.clone())]);
                Some(new)
            }));
        }
        for (_, x) in off {
            unequip(w, &x);
        }
        for (want, new) in add.into_iter().zip(made) {
            let combined = new.is_some();
            let item = new.or_else(|| loose.iter().position(|(n, _)| *n == want).map(|j| loose.remove(j).1));
            match item.as_ref().and_then(|i| live_item(i).map(|it| (i, it))) {
                Some((i, it)) => hand_over(w, i, &it, unit, combined),
                None => {
                    equip(w, unit, &Value::Str(want));
                }
            }
        }
    });
}

/// The player uses the item (a consumable or a reusable of the item bench) on a unit: TryEquipItem, its scripts' item
/// changes told to the match.
pub fn used_by_player(w: &World, item: &ObjRef, unit: &ObjRef) -> bool {
    asked_by(w, true, || try_equip(w, item, unit)) == EQUIPPED
}

/// Everything an actor's holder has is taken away: each item off it, told; then all of them end, in order.
pub fn holder_emptied(w: &World, holder: &ObjRef) {
    asked_by(w, false, || {
        let all = items_of(&Value::Obj(holder.clone()));
        for i in &all {
            if let Some(it) = live_item(i) {
                take_off(w, i, &it);
            }
        }
        all.iter().for_each(|i| unequip(w, i));
    });
}

/// The loose items nobody took end (used up, or gone with their unit).
pub fn end_loose(w: &World, loose: Vec<(Name, ObjRef)>) {
    asked_by(w, false, || loose.iter().for_each(|(_, x)| unequip(w, x)));
}

/// An item two components of the player made that lies on the item bench: joined there (TryCombineItems), or joined on a
/// unit that may not hold it. In order: the made item, both components off and ended, the combine event with the holder they
/// were joined on, then the item on the army.
pub(crate) fn made_for_bench(w: &World, army: &ObjRef, name: Name, parts: [&ObjRef; 2]) -> Option<ObjRef> {
    let data = find_item(w, &Value::Str(name))?;
    let on = parts.iter().filter_map(|c| live_item(c).and_then(|it| it.held_by())).find(|h| !Rc::ptr_eq(h, army)).unwrap_or_else(|| army.clone());
    asked_by(w, false, || {
        let (new, _) = spawn_item(w, &data, &on);
        for c in parts {
            unequip(w, c);
        }
        crate::army_events::broadcast(w, crate::army_events::ITEM_COMBINED, &[Value::Obj(holder_component(w, &on)), Value::Obj(new.clone())]);
        if let Some(it) = live_item(&new) {
            hand_over(w, &new, &it, army, false);
        }
        Some(new)
    })
}

/// An item the match put on the item bench keeps its actor.
pub fn onto_bench(w: &World, item: &ObjRef, army: &ObjRef) {
    if let Some(it) = live_item(item) {
        asked_by(w, false, || hand_over(w, item, &it, army, false));
    }
}

/// The unit actor's items as the match gives them (not destroyed, not an effect's), by data name.
pub fn synced_items(unit: &ObjRef) -> Vec<(Name, ObjRef)> {
    items_of(&Value::Obj(unit.clone()))
        .into_iter()
        .filter(|i| {
            item_of(i).map_or(false, |it| !it.a.destroyed.get()) && i.props().get(&n!("@by_effect")).is_none()
        })
        .filter_map(|i| item_data(&i).map(|d| (d.name, i)))
        .collect()
}

fn has_specific(x: &Value, r: &ObjRef) -> bool {
    let want: Vec<Value> = r.get_n(crate::n!("MatchItems")).items().into_iter().filter(|d| !d.is_none()).collect();
    let have: Vec<Option<ObjRef>> = items_of(x).iter().map(item_data).collect();
    let hits: Vec<bool> = want.iter().map(|d| have.iter().any(|h| matches!((h, d), (Some(p), Value::Obj(q)) if Rc::ptr_eq(p, q)))).collect();
    !want.is_empty() && if r.get_n(crate::n!("MatchType")).i() == 0 { hits.iter().all(|x| *x) } else { hits.iter().any(|x| *x) }
}

/// The path an item data reference names (a soft path, or an object's own path).
fn data_path(v: &Value) -> Option<String> {
    match v {
        Value::Soft(p) => Some(p.as_str().to_string()),
        Value::Obj(o) => o.path.map(|p| p.as_str().to_string()),
        _ => None,
    }
}

/// TFTSpecificItemCountMagnitude: ItemsToSearch empty: 0. The actor asked is the effect's target (CaptureSource 1) or the
/// context's instigator (0). Then for each item the actor holds: +1 when its data is one of ItemsToSearch; with
/// IncludeComponentsInRecipes and a recipe on the data, +1 for each of the FIRST recipe's two components that is one of
/// them.
fn specific_item_count(w: &World, spec: &Rc<SpecN>, t: Option<&Rc<AscN>>) -> Option<f64> {
    let Some(cls) = spec.context.borrow().magnitude_class else { return Some(0.0) };
    let d = w.image.class_defaults(cls);
    let search: Vec<String> = d.get(&n!("ItemsToSearch")).map(|v| v.items().iter().filter_map(data_path).collect()).unwrap_or_default();
    if search.is_empty() {
        return Some(0.0);
    }
    let recipes = d.get(&n!("IncludeComponentsInRecipes")).is_some_and(|v| v.truthy());
    let actor = if d.get(&n!("CaptureSource")).map_or(0, |v| v.i()) == 1 {
        t.and_then(|a| a.owner.upgrade())
    } else {
        spec.source.as_ref().and_then(|s| s.owner.upgrade())
    };
    let Some(actor) = actor else { return Some(0.0) };
    let mut n = 0.0;
    for it in items_of(&Value::Obj(actor)) {
        let Some(data) = item_data(&it) else { continue };
        if data.path.is_some_and(|p| search.iter().any(|s| s == p.as_str())) {
            n += 1.0;
        }
        if recipes {
            if let Some(first) = data.get_n(n!("CreationRecipes")).items().into_iter().next() {
                for k in [n!("Component1"), n!("Component2")] {
                    if data_path(&first.get(k)).is_some_and(|p| search.contains(&p)) {
                        n += 1.0;
                    }
                }
            }
        }
    }
    Some(n)
}

/// TFTSpecificItemCountWithAttributeThresholdMagnitude (MMC_ArchangelsStaffCountMagnitude_C, Seraphim's Staff): the item
/// count; above 0 it is asked against ThresholdCurve at 1.0: the count when one of the class's captured attributes
/// (RelevantAttributesToCapture in order, with the effect's tags) is at least the threshold, else 0. The captures without a
/// snapshot are followed (asc::register_captures).
fn item_count_over_threshold(w: &World, spec: &Rc<SpecN>, t: Option<&Rc<AscN>>) -> Option<f64> {
    let count = specific_item_count(w, spec, t)?;
    if !(count > 0.0) {
        return Some(0.0);
    }
    let Some(cls) = spec.context.borrow().magnitude_class else { return Some(0.0) };
    let d = w.image.class_defaults(cls);
    let threshold = asc::curve_at(w, &asc::fd(&d, n!("ThresholdCurve")), 1.0).unwrap_or(0.0) as f32;
    let over = asc::fd(&d, n!("RelevantAttributesToCapture")).items().iter().any(|c| threshold <= asc::captured_attribute(w, spec, t, c, 0, 0).unwrap_or(0.0) as f32);
    Some(if over { count } else { 0.0 })
}

pub fn register(w: &mut World) {
    w.applied.borrow_mut().insert(n!("TFTTraitEffectComponent"), trait_effect_component);
    w.removed.borrow_mut().insert(n!("TFTTraitEffectComponent"), trait_effect_removed);
    w.applied.borrow_mut().insert(n!("TFTItemEffectComponent"), item_effect_component);
    w.removed.borrow_mut().insert(n!("TFTItemEffectComponent"), item_effect_removed);
    w.applied.borrow_mut().insert(n!("ImmunityGameplayEffectComponent"), immunity_applied);
    w.custom_magnitudes.borrow_mut().entry(n!("TFTSpecificItemCountMagnitude")).or_insert(specific_item_count);
    w.custom_magnitudes.borrow_mut().entry(n!("TFTSpecificItemCountWithAttributeThresholdMagnitude")).or_insert(item_count_over_threshold);
    reg(w, &["TFTItem::GetItemData"], |_, c, _| c.obj.as_ref().and_then(item_data).map(Value::Obj).unwrap_or(Value::None));
    // (ItemObject, TargetData, ItemDatas, ItemTags) -> the active effects' handles: a new GameplayEffect whose item
    // component (TFTItemEffectComponent) carries the item datas and the tags, its context from the item, applied at level 1
    // to each target: the component equips the datas on the holder and takes them off with the effect. Thief's Gloves,
    // Borrowed Gear, Hireling, Hero's Entrance ... give their items so.
    reg(w, &["TFTItemSubsystem::ApplyItemGameplayEffectSpec"], |w, _, a| {
        let mut props: crate::fx::IndexMap<Name, Value> = crate::fx::IndexMap::default();
        props.insert(n!("ItemDatas"), arg(a, 2));
        props.insert(n!("ItemTags"), arg(a, 3));
        let comp = w.make_obj(n!("TFTItemEffectComponent"), n!("TFTItemEffectComponent"), Rc::new(props), None);
        let mut d = crate::fx::IndexMap::default();
        d.insert(n!("DurationPolicy"), Value::Int(1));
        d.insert(n!("Modifiers"), Value::new_list(Vec::new()));
        d.insert(n!("GEComponents"), Value::new_list(vec![Value::Obj(comp)]));
        let defn = Rc::new(d);
        let source = arg(a, 0).as_obj().and_then(asc::asc_of);
        let mut out = Vec::new();
        for t in crate::natives_gas::takers_in(&arg(a, 1)) {
            let Some(ts) = asc::asc_of(&t) else { continue };
            let spec = SpecN::with_defn(n!("GameplayEffect"), defn.clone(), 1.0, source.clone(), None);
            out.push(crate::natives_gas::handle_struct(apply_spec(w, &spec, Some(&ts))));
        }
        Value::new_list(out)
    });
    reg(w, &["Actor::GetOwner"], |_, c, _| {
        let Some(o) = c.obj.as_ref() else { return Value::None };
        if let Some(it) = item_of(o) {
            return it.held_by().map(Value::Obj).unwrap_or(Value::None);
        }
        // a projectile: its Actor::Owner (ProjectileN::owner: the play's actor). A play from a place
        // (PlayChronoWithSourceAndTargetLocation) names no actor: the owner is the ability's OwnerActor. Miss Fortune's
        // pinball balls after the first are such plays, and GA_MissFortune19_SpellPinball's overlap handler takes a hit
        // only with a valid owner.
        if let Some(p) = o.ext::<crate::natives_tft::ProjectileN>() {
            return p.owner().map(Value::Obj).unwrap_or(Value::None);
        }
        o.outer().filter(is_actor).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTItemSubsystem::GetItemOwner"], |_, _, a| match arg(a, 0).as_obj().and_then(item_of) {
        Some(it) => it.held_by().map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    });
    reg(w, &["TFTItemSubsystem::GetAllItemsOnActor_BP"], |_, _, a| {
        let r = requirement_of(&arg(a, 1), &arg(a, 2));
        Value::new_list(items_of(&arg(a, 0)).into_iter().filter(|i| meets(i, &r)).map(Value::Obj).collect())
    });
    reg(w, &["TFTItemSubsystem::GetAllItemsOnActorWithRequirements"], |_, _, a| {
        let r = val(&arg(a, 1));
        Value::new_list(items_of(&arg(a, 0)).into_iter().filter(|i| meets(i, &r)).map(Value::Obj).collect())
    });
    reg(w, &["TFTItemSubsystem::GetAllItemDatasOnActor"], |_, _, a| {
        let r = requirement_of(&arg(a, 1), &arg(a, 2));
        Value::new_list(items_of(&arg(a, 0)).into_iter().filter(|i| meets(i, &r)).map(|i| item_data(&i).map(Value::Obj).unwrap_or(Value::None)).collect())
    });
    reg(w, &["TFTItemLibrary::GetNumItemsOnActor"], |_, _, a| int(items_of(&arg(a, 0)).iter().filter(|i| counts(item_data(i).as_ref()) && !T::has_any(&item_tags(item_data(i).as_ref()), &T::names(&val(&arg(a, 1))), false)).count() as i64));
    reg(w, &["TFTItemSubsystem::ActorHasItemWithItemData"], |_, _, a| {
        let d = arg(a, 1);
        b(items_of(&arg(a, 0)).iter().any(|i| matches!((item_data(i), &d), (Some(p), Value::Obj(q)) if Rc::ptr_eq(&p, q))))
    });
    // GetUpgradeDataFromActor(ItemActor): a live item actor's data's UpgradeItem; none -> none
    reg(w, &["TFTItemSubsystem::GetUpgradeDataFromActor"], |w, _, a| {
        let Some(item) = arg(a, 0).as_obj().cloned() else { return Value::None };
        if item_of(&item).is_some_and(|it| it.a.destroyed.get()) {
            return Value::None;
        }
        match item_data(&item).map(|d| d.get_n(crate::n!("UpgradeItem"))) {
            Some(Value::Soft(p)) => w.image.object(p).map(Value::Obj).unwrap_or(Value::None),
            Some(Value::Obj(o)) => Value::Obj(o),
            _ => Value::None,
        }
    });
    reg(w, &["TFTItemSubsystem::GetUpgradeDataFromItemData"], |w, _, a| match arg(a, 0) {
        Value::Obj(d) => match d.get_n(crate::n!("UpgradeItem")) {
            Value::Soft(p) => w.image.object(p).map(Value::Obj).unwrap_or(Value::None),
            other => other,
        },
        _ => Value::None,
    });
    // PushUpgradeDataToItem: the item's CURRENT data's UpgradeItem (none -> nothing); effects off, the actor data push
    // (keeping AttributesToPersist), effects on, the champion's target effects, the equip event.
    reg(w, &["TFTItemSubsystem::PushUpgradeDataToItem"], |w, _, a| {
        let Some(item) = arg(a, 0).as_obj().cloned() else { return Value::None };
        let Some(it) = item_of(&item).filter(|it| !it.a.destroyed.get()) else { return Value::None };
        let up = match item_data(&item).map(|d| d.get_n(crate::n!("UpgradeItem"))) {
            Some(Value::Soft(p)) => w.image.object(p),
            Some(Value::Obj(o)) => Some(o),
            _ => None,
        };
        let Some(up) = up else { return Value::None };
        item_op(w, ItemOp::Off, &item);
        let was = item_data(&item);
        crate::units::push_data(w, &item, &up, &persisted(&arg(a, 1)), false); // a pushed data, not the base
        renamed(w, &item, &it, was);
        item_effects_on(w, &item, &it);
        item_pushed(w, &item, &it, val(&arg(a, 2)).truthy());
        Value::None
    });
    // RemoveUpgradeDataFromItem: nothing when the base data is the top one; else effects off, the top data popped,
    // effects on, the champion's target effects, the equip event.
    reg(w, &["TFTItemSubsystem::RemoveUpgradeDataFromItem"], |w, _, a| {
        let Some(item) = arg(a, 0).as_obj().cloned() else { return Value::None };
        let Some(it) = item_of(&item).filter(|it| !it.a.destroyed.get()) else { return Value::None };
        let top = match item.props().get(&n!("@stack")).cloned() {
            Some(Value::List(l)) if l.borrow().len() >= 2 => l.borrow().last().unwrap().get(crate::n!("data")).as_obj().cloned(),
            _ => None,
        };
        let Some(top) = top else { return Value::None };
        item_op(w, ItemOp::Off, &item);
        crate::units::pop_data(w, &item, &top, &persisted(&arg(a, 1)));
        renamed(w, &item, &it, Some(top));
        item_effects_on(w, &item, &it);
        item_pushed(w, &item, &it, val(&arg(a, 2)).truthy());
        Value::None
    });
    // TFTRemoveIfMatchesTagQueryTargetRule: an actor whose ability system's owned tags the rule's TagQuery matches is
    // taken out.
    rule(w, &["TFTRemoveIfMatchesTagQueryTargetRule"], |_, data, r| {
        let q = r.get_n(crate::n!("TagQuery"));
        keep_live(data, |x| match x.as_obj().filter(|o| is_actor(o)).and_then(asc::asc_of) {
            Some(s) => !T::query_matches(&q, &s.tags.all()),
            None => true,
        });
    });
    reg(w, &["TFTItemSubsystem::GetAllItemDataWithTags"], |w, _, a| {
        let want = T::names(&val(&arg(a, 0)));
        let paths: Vec<Name> = index(w).0.borrow().values().copied().collect();
        let mut outv = Vec::new();
        for p in paths {
            if let Some(d) = w.image.object(p) {
                let tags = item_tags(Some(&d));
                if want.iter().all(|t| T::has(&tags, *t, false)) {
                    outv.push(Value::Obj(d));
                }
            }
        }
        Value::new_list(outv)
    });
    reg(w, &["TFTItemSubsystem::GrantItem"], |w, _, a| {
        let mut owner = arg(a, 1);
        // an item given to an army goes on the unit the world names as its holder (the Riftbeast alpha selector)
        if let Some(army) = owner.as_obj().filter(|o| crate::natives_board::is_army(o)) {
            let holders = w.part::<ItemHolders>("item holders");
            let found = find_item(w, &arg(a, 0)).and_then(|d| {
                let team = crate::asc::actor_ext(&army).map_or(0, |e| e.actor().unwrap().team.get());
                holders.0.borrow().get(&(team, d.name)).cloned()
            });
            if let Some(h) = found {
                owner = Value::Obj(h);
            }
        }
        // the flag starts true and only the equip's answer changes it: a dead data or owner and a refusal by the data
        // test answer {none, true}
        let answer = |item: Option<ObjRef>, ok: bool| st(&[("Item", item.map(Value::Obj).unwrap_or(Value::None)), ("bWasEquipSuccessful", b(ok))]);
        let (data, to) = (find_item(w, &arg(a, 0)), owner.as_obj().filter(|o| is_actor(o) && live_actor(o)));
        let (Some(data), Some(to)) = (data, to) else { return answer(None, true) };
        if !can_equip_data(w, &data, to) {
            return answer(None, true);
        }
        asked_by(w, true, || {
            let (item, _) = spawn_item(w, &data, to);
            let ok = try_equip(w, &item, to) == EQUIPPED;
            if !ok && opt(a, 2, b(false)).truthy() {
                unequip(w, &item);
                return answer(None, false);
            }
            answer(Some(item), ok)
        })
    });
    // TFTItemSubsystem::ReforgeItemsInHolder(HolderActor, bUseReforgeHistory) -> the new items: the holder's items in
    // order: reforgeable (consumables::reforgeable) -> ReforgeItem (consumables::reforge_item: the old item destroyed, the
    // new one granted to the holder's army); not reforgeable -> moved to the army unless the holder is the army.
    // GA_PandorasItems_C (holder the army: its bench) and GA_Reforger_C (holder a unit; the match side plays it:
    // match_loot.rs). The history is the match army's.
    reg(w, &["TFTItemSubsystem::ReforgeItemsInHolder"], |w, _, a| {
        let Some(holder) = arg(a, 0).as_obj().filter(|o| is_actor(o) && !crate::natives_more::pooled(o)).cloned() else { return Value::new_list(Vec::new()) };
        let use_history = opt(a, 1, b(false)).truthy();
        let army = if crate::natives_board::is_army(&holder) { Some(holder.clone()) } else { crate::natives_board::army_of(w, &holder) };
        let Some(army) = army else { return Value::new_list(Vec::new()) };
        let holder_is_army = Rc::ptr_eq(&holder, &army);
        let mut history: Vec<Vec<Name>> = Vec::new();
        let bridge = crate::natives_shop::shop_of_army(w, &army);
        if use_history {
            if let Some(sh) = &bridge {
                sh.with_reforge_history(&mut |h: &mut Vec<Vec<Name>>| history = h.clone());
            }
        }
        let mut made = Vec::new();
        for item in items_of(&Value::Obj(holder.clone())) {
            let Some(name) = item_data(&item).map(|d| d.name) else { continue };
            if !crate::consumables::reforgeable(w, name) {
                if let Some(it) = live_item(&item).filter(|_| !holder_is_army) {
                    asked_by(w, true, || hand_over(w, &item, &it, &army, false));
                }
                continue;
            }
            let new = crate::consumables::reforge_item(w, name, if use_history { Some(&mut history) } else { None });
            if let Some(new) = new {
                asked_by(w, true, || unequip(w, &item));
                if let Some(x) = hold_item(w, &army, new) {
                    made.push(Value::Obj(x));
                }
            }
        }
        if use_history {
            if let Some(sh) = &bridge {
                sh.with_reforge_history(&mut |h: &mut Vec<Vec<Name>>| *h = history.clone());
            }
        }
        Value::new_list(made)
    });
    // TFTItemSubsystem::ReforgeItem(Item, bUseReforgeHistory) -> the new item: the per-item step of ReforgeItemsInHolder:
    // an invalid item or one with no data, or no owning army, or not reforgeable -> none; else the reforged item to the
    // owning army, the old one gone. GA_PandorasItems_C reforges the army's items one by one (its granted items of the
    // round excluded).
    reg(w, &["TFTItemSubsystem::ReforgeItem"], |w, _, a| {
        let Some(item) = arg(a, 0).as_obj().filter(|o| item_of(o).map_or(false, |it| !it.a.destroyed.get())).cloned() else { return Value::None };
        let Some(name) = item_data(&item).map(|d| d.name) else { return Value::None };
        let Some(army) = crate::natives_board::army_of(w, &item) else { return Value::None };
        if !crate::consumables::reforgeable(w, name) {
            return Value::None;
        }
        let use_history = opt(a, 1, b(false)).truthy();
        let mut history: Vec<Vec<Name>> = Vec::new();
        let bridge = crate::natives_shop::shop_of_army(w, &army);
        if use_history {
            if let Some(sh) = &bridge {
                sh.with_reforge_history(&mut |h: &mut Vec<Vec<Name>>| history = h.clone());
            }
        }
        let new = crate::consumables::reforge_item(w, name, if use_history { Some(&mut history) } else { None });
        if use_history {
            if let Some(sh) = &bridge {
                sh.with_reforge_history(&mut |h: &mut Vec<Vec<Name>>| *h = history.clone());
            }
        }
        let Some(new) = new else { return Value::None };
        asked_by(w, true, || unequip(w, &item));
        hold_item(w, &army, new).map(Value::Obj).unwrap_or(Value::None)
    });
    // TryEquipItem(ItemActor, Owner) -> true when the code is 0
    reg(w, &["TFTItemSubsystem::TryEquipItem"], |w, _, a| match (arg(a, 0).as_obj(), arg(a, 1).as_obj().filter(|o| is_actor(o))) {
        (Some(item), Some(owner)) => b(asked_by(w, true, || try_equip(w, item, owner)) == EQUIPPED),
        _ => b(false),
    });
    // CanEquipItem / CanEquipItemData
    reg(w, &["TFTItemSubsystem::CanEquipItem"], |w, _, a| match (arg(a, 0).as_obj(), arg(a, 1).as_obj().filter(|o| is_actor(o))) {
        (Some(item), Some(owner)) => b(can_equip(w, item, owner) == EQUIPPED),
        _ => b(false),
    });
    reg(w, &["TFTItemSubsystem::CanEquipItemData"], |w, _, a| match (find_item(w, &arg(a, 0)), arg(a, 1).as_obj().filter(|o| is_actor(o))) {
        (Some(data), Some(owner)) => b(can_equip_data(w, &data, owner)),
        _ => b(false),
    });
    // UnequipItem: the item lives on without a holder; DestroyItem: it ends
    reg(w, &["TFTItemSubsystem::UnequipItem"], |w, _, a| {
        if let Some((i, it)) = arg(a, 0).as_obj().and_then(|o| live_item(o).map(|it| (o, it))) {
            asked_by(w, true, || take_off(w, i, &it));
        }
        Value::None
    });
    reg(w, &["TFTItemSubsystem::DestroyItem"], |w, _, a| {
        if let Some(i) = arg(a, 0).as_obj() {
            asked_by(w, true, || unequip(w, i));
        }
        Value::None
    });
    reg(w, &["TFTItemSubsystem::UnequipItemsOnActor"], |w, _, a| {
        asked_by(w, true, || {
            for i in items_of(&arg(a, 0)) {
                if let Some(it) = live_item(&i) {
                    take_off(w, &i, &it);
                }
            }
        });
        Value::None
    });
    reg(w, &["TFTAbilityTask_OnItemEquipped::WaitForItemEquippedToActor"], |w, _, a| {
        // the actor asked and no other (no task for none or one that is gone), and none for one without a
        // TFTItemHolderComponent of its own: units, armies, traits, grid slots and anvil keys have one, whatever their data
        // says; items, augments and teams have not (loot and flights get a task here; no script of 19.2 asks for one)
        // (a slot has no actor part in the engine and never goes)
        let slot = |x: &Value| x.as_obj().and_then(crate::natives_board::slot_of).is_some();
        let who = Some(arg(a, 1)).filter(|x| slot(x) || crate::army_events::valid(x)).and_then(|x| x.as_obj().cloned());
        let without = |o: &ObjRef| ["TFTItem", "TFTAugment", "TFTTeam"].iter().any(|c| w.image.is_a_str(o.cls, c));
        if who.as_ref().is_none_or(without) {
            return Value::None;
        }
        let (o, _) = new_task(w, n!("TFTAbilityTask_OnItemEquipped"), &arg(a, 0), |base| WaitEquipped { base, who });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_OnEquipItem::OnEquipItem"], |w, _, a| {
        let ability = arg(a, 0);
        let item = match arg(a, 1).as_obj().filter(|o| item_of(o).is_some()) {
            Some(x) => Some(x.clone()),
            None => ability.as_obj().and_then(ability_of).map(|x| x.asc().owner()).filter(|o| item_of(o).is_some()),
        };
        let (o, _) = new_task(w, n!("TFTAbilityTask_OnEquipItem"), &ability, |base| WaitItemEquip { base, item });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_OnUnequipItem::OnUnequipItem"], |w, _, a| {
        let ability = arg(a, 0);
        let item = match arg(a, 1).as_obj().filter(|o| item_of(o).is_some()) {
            Some(x) => Some(x.clone()),
            None => ability.as_obj().and_then(ability_of).map(|x| x.asc().owner()).filter(|o| item_of(o).is_some()),
        };
        let (o, _) = new_task(w, n!("TFTAbilityTask_OnUnequipItem"), &ability, |base| WaitItemUnequip { base, item });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_OnCombineItem::OnCombineItem"], |w, _, a| idle_task(w, n!("TFTAbilityTask_OnCombineItem"), &arg(a, 0)));
    reg(w, &["TFTAbilityTask_OnItemMovedInArmy::WaitForItemMovedInArmy"], |w, _, a| idle_task(w, n!("TFTAbilityTask_OnItemMovedInArmy"), &arg(a, 0)));
    rule(w, &["TFTRemoveIfHasItemsTargetRule"], |_, data, r| {
        let req = r.get_n(crate::n!("Requirements"));
        keep_live(data, |x| !items_of(x).iter().any(|i| meets(i, &req)));
    });
    rule(w, &["TFTRemoveIfNotHasItemsTargetRule"], |_, data, r| {
        let req = r.get_n(crate::n!("Requirements"));
        keep_live(data, |x| items_of(x).iter().any(|i| meets(i, &req)));
    });
    rule(w, &["TFTRemoveIfHasSpecificItemsTargetRule"], |_, data, r| keep_live(data, |x| !has_specific(x, r)));
    rule(w, &["TFTRemoveIfNotHasSpecificItemsTargetRule"], |_, data, r| keep_live(data, |x| has_specific(x, r)));
}

/// The item recipes of the game data (TFTItemData.CreationRecipes: Component1 + Component2 -> the item), for the
/// match's crafting, with what the item data says about the units an item may go on (tft-match Recipes::may_hold):
/// ItemSlotsTaken, the trait of an EquipTargetingRules' TFTRemoveIfHasTraitTargetRule, BlockedItems, the trait an
/// item's effect makes its holder count for (the effect class's TFTTraitEffectComponent), the traits of each unit
/// data (TraitComponent.ContributionEntries). The game makes the first item of the item table with a recipe of the two
/// components, in either order; no two items of 19.2 share a pair (55 recipes, 55 pairs), so the order never decides.
pub fn recipes(image: &crate::image::Image) -> std::rc::Rc<tft_match::shop::Recipes> {
    image.memo("item recipes", || {
        let short = |v: &serde_json::Value| v.get("@soft").or_else(|| v.get("@o")).and_then(|x| x.as_str()).map(|p| Name::new(p.rsplit('.').next().unwrap_or("")));
        let sub = |v: &serde_json::Value| v.get("@o").and_then(|x| x.as_str()).and_then(|p| image.raw.get(&Name::new(p)));
        let mut r = tft_match::shop::Recipes::default();
        // effect class -> the trait its TFTTraitEffectComponent names (the component sits on the class's default object)
        let mut effect_trait: crate::fx::HashMap<Name, Name> = Default::default();
        // effect class -> its default object (the class's own Modifiers)
        let mut cdo: crate::fx::HashMap<Name, &serde_json::Value> = Default::default();
        for path in &image.raw_order {
            let raw = &image.raw[path];
            if let (Some(cls), true) = (raw["class"].as_str(), path.as_str().contains(".Default__GE_")) {
                cdo.insert(Name::new(cls), raw);
            }
            match raw["class"].as_str() {
                Some("TFTTraitEffectComponent") => {
                    if let Some((_, rest)) = path.as_str().split_once(".Default__") {
                        if let Some(t) = short(&raw["props"]["Trait"]) {
                            effect_trait.insert(Name::new(rest.split('.').next().unwrap_or("")), t);
                        }
                    }
                }
                Some("TFTChampionData") => {
                    let traits: Vec<Name> = sub(&raw["props"]["TraitComponent"])
                        .and_then(|c| c["props"]["ContributionEntries"].as_array().cloned())
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|e| short(&e["TraitData"]))
                        .collect();
                    r.unit_traits.insert(Name::new(path.as_str().rsplit('.').next().unwrap_or("")), traits);
                }
                // (a unit's own: DA_X.DA_X.<component>)
                Some("TFTItemHolderDataComponent") => {
                    let has = |tag: &str| raw["props"]["DefaultItemHolderTags"]["GameplayTags"].as_array().is_some_and(|l| l.iter().any(|t| t["TagName"].as_str() == Some(tag)));
                    let holder = tft_match::shop::Holder {
                        combiner: has("Item.Holder.Combiner"),
                        consumer: has("Item.Holder.Consumer"),
                        can_block: has("Item.Holder.CanBlockEquip"),
                        capacity: raw["props"]["DefaultTotalItemCapacity"].as_u64().unwrap_or(0) as usize,
                    };
                    if let Some(data) = path.as_str().rsplit('.').nth(1).filter(|_| holder != tft_match::shop::Holder::CHAMPION) {
                        r.holders.insert(Name::new(data), holder);
                    }
                }
                _ => {}
            }
        }
        for path in &image.raw_order {
            let raw = &image.raw[path];
            if raw["class"].as_str() != Some("TFTItemData") {
                continue;
            }
            let item = Name::new(path.as_str().rsplit('.').next().unwrap_or(""));
            // a consumable is used up on a unit, not held by it (consumables.rs)
            let tags = raw["props"]["ItemTags"]["GameplayTags"].as_array().cloned().unwrap_or_default();
            // and the Golden Remover (the exact tag Item.Equippable.Reusable: used like the Remover, consumables.rs)
            if tags.iter().any(|t| t["TagName"].as_str().map_or(false, |n| n == "Item.Equippable.Consumable" || n.starts_with("Item.Equippable.Consumable.") || n == "Item.Equippable.Reusable")) && !r.consumables.contains(&item) {
                r.consumables.push(item);
            }
            // the star-up's item merge (shop.rs Army::merge_items) reads two more tags: temporary items stay behind,
            // components go after the other items
            let has = |name: &str| tags.iter().any(|t| t["TagName"].as_str() == Some(name));
            if has("Item.Equippable.Item.Temporary") && !r.temporary.contains(&item) {
                r.temporary.push(item);
            }
            if has("Item.Equippable.RemovedOnBench") && !r.removed_on_bench.contains(&item) {
                r.removed_on_bench.push(item);
            }
            if has("Item.Equippable.Item.Component") && !r.components.contains(&item) {
                r.components.push(item);
            }
            for rec in raw["props"]["CreationRecipes"].as_array().cloned().unwrap_or_default() {
                let (Some(a), Some(b)) = (short(&rec["Component1"]), short(&rec["Component2"])) else { continue };
                for c in [a, b] {
                    if !r.components.contains(&c) {
                        r.components.push(c);
                    }
                }
                if r.combine(a, b).is_none() {
                    r.made.insert((a, b), item);
                }
            }
            let props = &raw["props"];
            if let Some(n) = props["ItemSlotsTaken"].as_i64() {
                if n != 1 {
                    r.slots.insert(item, n.max(0) as usize);
                }
            }
            if let Some(n) = props["StackLimit"].as_i64().filter(|n| *n > 1) {
                r.stack.insert(item, n as usize);
            }
            // the item's equip rules: EquipTargetingRules, or EquipConditions[].TargetRules, every condition must keep the
            // unit (CanEquipItem; consumables.rs condition_takes): an emblem's condition is
            // [TFTRemoveIfHasTraitTargetRule, TFTAddCarouselUnitsTargetRule], a carousel unit only put back
            let conditions = props["EquipConditions"].as_array().cloned().unwrap_or_default();
            let rules = props["EquipTargetingRules"].as_array().cloned().unwrap_or_default().into_iter().chain(conditions.iter().flat_map(|c| c["TargetRules"].as_array().cloned().unwrap_or_default()));
            for rule in rules {
                let Some(o) = sub(&rule) else { continue };
                match (o["class"].as_str(), short(&o["props"]["TraitData"])) {
                    (Some("TFTRemoveIfHasTraitTargetRule"), Some(t)) => {
                        r.banned_trait.insert(item, t);
                    }
                    (Some("TFTRemoveIfNotHasTraitTargetRule"), Some(t)) => {
                        r.needs_trait.insert(item, t);
                    }
                    (Some("TFTRemoveNonmatchingActorDataTargetRule"), _) => {
                        r.only_data.insert(item, o["props"]["ActorDataArray"].as_array().cloned().unwrap_or_default().iter().filter_map(short).collect());
                    }
                    _ => {}
                }
            }
            let blocked: Vec<Name> = props["BlockedItems"].as_array().cloned().unwrap_or_default().iter().filter_map(short).collect();
            if !blocked.is_empty() {
                r.blocked.insert(item, blocked);
            }
            let effects = sub(&props["ItemEffectsComponent"]).and_then(|c| c["props"]["ItemEffects"].as_array().cloned()).unwrap_or_default();
            for e in effects {
                if let Some(t) = e["Effect"]["@c"].as_str().and_then(|c| effect_trait.get(&Name::new(c))) {
                    r.grants_trait.insert(item, *t);
                }
                // an infinite effect on the holder's own army that adds to MaxTeamSizeBonus (the tactician's items): its
                // scalable float at level 1 (an item's effects are applied at level 1)
                let on_army = e["TargetingRules"].as_array().map_or(false, |rs| {
                    rs.iter().any(|x| sub(x).map_or(false, |o| o["class"].as_str() == Some("TFTAddOwnArmyTargetRule")))
                });
                let Some(ge) = e["Effect"]["@c"].as_str().and_then(|c| cdo.get(&Name::new(c))) else { continue };
                if !on_army || ge["props"]["DurationPolicy"].as_i64() != Some(1) {
                    continue;
                }
                for m in ge["props"]["Modifiers"].as_array().cloned().unwrap_or_default() {
                    let mm = &m["ModifierMagnitude"];
                    if m["Attribute"]["AttributeName"].as_str() != Some("MaxTeamSizeBonus")
                        || m["ModifierOp"].as_i64().unwrap_or(0) != 0
                        || mm["MagnitudeCalculationType"].as_i64().unwrap_or(0) != 0
                    {
                        continue;
                    }
                    let sf = &mm["ScalableFloatMagnitude"];
                    let mut v = sf["Value"].as_f64().unwrap_or(0.0);
                    let table = sf["Curve"]["CurveTable"].get("@o").and_then(|x| x.as_str());
                    if let (Some(t), Some(row)) = (table, sf["Curve"]["RowName"].as_str()) {
                        if let Some(c) = image.curve(Name::new(t), row, 1.0) {
                            v = ((v as f32) * (c as f32)) as f64;
                        }
                    }
                    *r.team_size.entry(item).or_insert(0.0) += v;
                }
            }
        }
        r
    })
}
