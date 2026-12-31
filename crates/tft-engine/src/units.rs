//! Units for the engine, made from their unit data: attribute sets with the data's base values, the data's computed
//! attributes as standing modifiers at the star level, its role (tags, resource, effects), its effects, its abilities
//! with their settings.

use std::cell::RefCell;
use crate::fx::HashMap;
use std::rc::Rc;

use crate::fx::IndexMap;
use serde_json::Value as J;

use crate::asc::{self, *};
use crate::n;
use crate::tags as T;
use crate::value::*;
use crate::world::World;

pub const SETS: [&str; 7] =
    ["TFTDamageAttributes", "TFTSpellAttributes", "TFTCombatAttributes", "TFTCharacterAttributes", "TFTDamageTrackingAttributes", "TFTCalculationAttributes", "TFTLevelAttributes"];

pub const MEASURED_DEFAULTS: [(&str, f64); 13] = [
    ("AttackDamage", 1.0),
    ("AbilityPower", 1.0),
    ("OutgoingDamageMultiplier", 1.0),
    ("OutgoingHealMultiplier", 1.0),
    ("IncomingHealMultiplier", 1.0),
    ("IncomingShieldMultiplier", 1.0),
    ("OutgoingShieldMultiplier", 1.0),
    ("ArmorMultiplier", 1.0),
    ("MagicResistMultiplier", 1.0),
    ("IncomingManaMultiplier", 1.0),
    ("Scale", 1.0),
    ("Threat", 100.0),
    ("TacticianDamage", 1.0),
];

/// The classes of a unit's data (find_data).
pub const UNIT_DATA: [&str; 5] = ["TFTChampionData", "TFTMinionData", "TFTCharacterData", "TFTSummonData", "TFTMonsterData"];

/// The unit data object of this name (e.g. DA_Yuumi19).
pub fn find_data(w: &World, name: &str) -> Option<ObjRef> {
    // the index of unit data by short name belongs to the image: made once for every world
    let index = w.image.memo("unit data", || {
        let mut c: HashMap<Name, Name> = HashMap::default();
        for path in &w.image.raw_order {
            let cls = w.image.raw[path]["class"].as_str().unwrap_or("");
            if UNIT_DATA.contains(&cls) {
                let short = path.as_str().rsplit('.').next().unwrap_or("");
                c.insert(Name::new(short), *path);
            }
        }
        c
    });
    let path = index.get(&Name::new(name)).copied()?;
    w.image.object(path)
}

/// Whether the unit data's GameplayTagsComponent holds the tag (what its actor gets at its making).
pub fn data_has_tag(w: &World, name: &str, tag: Name) -> bool {
    let Some(data) = find_data(w, name) else { return false };
    let comp = data.get_n(crate::n!("GameplayTagsComponent"));
    !comp.is_none() && T::names(&comp.get(crate::n!("Tags"))).contains(&tag)
}

/// The attribute sets a data gives its actor: those its AttributeMap lists, and TFTCalculationAttributes when it has
/// calculations. An attribute the system holds already stays. Without them a trait's own calculation would read its
/// army's attribute of that name.
pub fn make_sets(w: &World, s: &Rc<AscN>, data: &ObjRef) {
    let raw = raw_ability_props(w, &data.get_n(crate::n!("AbilityComponent")));
    for c in raw["AttributeMap"]["AttributeSets"].as_array().into_iter().flatten().filter_map(|c| c["@c"].as_str()) {
        make_set(w, s, Name::new(c), false);
    }
    // (its calculations' component: a trait's data names it otherwise than the others')
    if data.get_n(crate::n!("CalcComponent")).truthy() || data.get_n(crate::n!("CalculationDataComponent")).truthy() {
        make_set(w, s, n!("TFTCalculationAttributes"), false);
    }
}

/// Every attribute of the unit's sets at its class's default value.
pub fn set_defaults(w: &World, s: &Rc<AscN>) {
    for cls in SETS {
        crate::vm::note_live("attribute set", cls);
        make_set(w, s, Name::new(cls), true);
    }
    for (name, v) in MEASURED_DEFAULTS {
        s.init_attr(Name::new(name), v, None);
    }
}

/// The attributes of one set at its class's defaults (`over`: those there already too).
fn make_set(w: &World, s: &Rc<AscN>, cls: Name, over: bool) {
    s.add_set(cls);
    let d = w.image.class_defaults(cls);
    for (name, td) in w.image.prop_order(cls) {
        if let Some(td) = td {
            if td.kind == n!("StructProperty") && td.sub == Some(n!("GameplayAttributeData")) {
                let v = fd(&d, name);
                let base = match v.get(crate::n!("BaseValue")) {
                    Value::None => 0.0,
                    x => x.f(),
                };
                let cur = match v.get(crate::n!("CurrentValue")) {
                    Value::None => base,
                    x => x.f(),
                };
                if over || !s.has_attr(name) {
                    s.init_attr(name, base, Some(cur));
                }
            }
        }
    }
}

/// The roles of the role list.
pub fn role_list(w: &World) -> Vec<ObjRef> {
    // the image's data alone decides it: worked out once for every world
    let roles = w.image.memo("role list", || {
        let mut paths: Vec<Name> = w.image.raw.keys().copied().collect();
        paths.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        let mut roles = Vec::new();
        for path in paths {
            let o = &w.image.raw[&path];
            let p = path.as_str();
            if o["class"].as_str() == Some("TFTRoleData") && p.matches('.').count() == 1 && p.contains("/Role/") {
                let below = p.splitn(2, "/Role/").nth(1).unwrap_or("");
                if below.matches('/').count() == 1 {
                    if let Some(obj) = w.image.object(path) {
                        roles.push(obj);
                    }
                }
            }
        }
        roles
    });
    (*roles).clone()
}

/// The actor's class: the one its data names (a form pushed over the data changes no class). The engine makes every
/// character as TFTCharacter: the trait props, many skins and the tacticians have blueprint classes above it, which
/// scripts look for (Glitterbomb's prop: GetAllActorsOfClass).
pub fn actor_class(o: &ObjRef) -> Name {
    if o.cls != n!("TFTCharacter") {
        return o.cls;
    }
    let data = crate::natives_more::base_data(o).or_else(|| crate::army_events::actor_data(&Value::Obj(o.clone())).as_obj().cloned());
    data.map_or(o.cls, |d| class_of(&d))
}

/// The class a unit's data names.
pub fn class_of(data: &ObjRef) -> Name {
    match data.get_n(n!("Actor")) {
        Value::Soft(p) | Value::Str(p) => p.as_str().rsplit('.').next().filter(|x| !x.is_empty()).map_or(n!("TFTCharacter"), Name::new),
        Value::Class(c) => c,
        _ => n!("TFTCharacter"),
    }
}

/// The class of the unit data of this name.
pub fn class_named(w: &World, data_name: &str) -> Name {
    find_data(w, data_name).map_or(n!("TFTCharacter"), |d| class_of(&d))
}

pub fn make_unit(w: &World, data_name: &str, team: i64, coord: (i32, i32), star: i64, key: Option<&str>, home_slot: Option<i64>, actor_id: i64) -> ObjRef {
    let data = find_data(w, data_name).unwrap_or_else(|| panic!("no unit data {data_name} in the image"));
    let key = key.map(|k| k.to_owned()).unwrap_or_else(|| format!("{data_name}#{actor_id}"));
    build_unit(w, &data, team, Some(coord), star, &key, home_slot, actor_id, &|_| ())
}

/// The name and the actor number the next unit of a player's army takes instead of the match's own (a fight given from
/// outside and staged in a match keeps its units' names).
#[derive(Default)]
pub struct GivenKeys(pub std::cell::RefCell<Vec<(String, i64)>>);

/// A unit of a player's army, made at home (its owner is the army): its scripts find the army as they start; the army's
/// entry comes after it.
pub fn make_unit_of(w: &World, army: &ObjRef, data_name: &str, coord: (i32, i32), star: i64, actor_id: i64) -> ObjRef {
    let data = find_data(w, data_name).unwrap_or_else(|| panic!("no unit data {data_name} in the image"));
    let (key, actor_id) = w.part::<GivenKeys>("given keys").0.borrow_mut().pop().unwrap_or_else(|| (format!("{data_name}#{actor_id}"), actor_id));
    build_unit(w, &data, 0, Some(coord), star, &key, None, actor_id, &|u| u.set(n!("@army"), Value::Obj(army.clone())))
}

/// A unit from its data object; with no hex it stands nowhere yet. `owned` gives it its owner, before its data starts.
#[allow(clippy::too_many_arguments)]
pub fn build_unit(w: &World, data: &ObjRef, team: i64, coord: Option<(i32, i32)>, star: i64, key: &str, home_slot: Option<i64>, actor_id: i64, owned: &dyn Fn(&ObjRef)) -> ObjRef {
    let u = ActorN::new(w, n!("TFTCharacter"), Name::new(key));
    let e = u.ext_ref().unwrap();
    let a = e.actor().unwrap();
    *a.data.borrow_mut() = Some(data.clone());
    a.team.set(team);
    a.coord.set(coord);
    a.star.set(star);
    a.actor_id.set(actor_id);
    *a.old_entry.borrow_mut() = crate::charms_match::old_entry_of(w, data.name, a.key, actor_id);
    if let Some(c) = coord {
        a.home_slot.set(home_slot.unwrap_or((c.0 * w.grid.cols + c.1) as i64));
        a.pos.set(w.centre(c));
    }
    crate::world::stand_arrived(a, team == 0);
    let s = a.asc.clone();
    s.room.set(crate::charms_match::room_of(w, actor_id));
    items_in_combat(&s, &u); // (bound first: it hears last)
    set_defaults(w, &s);
    // Every unit starts at Level 1, whatever its stars: no data names a Level, the abilities are given at 1, and who
    // asks for a 3-star one, a copy too, writes the Level afterwards. So what comes on when the Level REACHES 3 comes
    // after the initialisation, not with it: GE_FourCostBonusStats_C stays at level 1, GA_ForceSequentialAttack_C's
    // first tag is raised.
    s.init_attr(n!("Level"), 1.0, None);
    // the unit's nine counters of a combat, in the order they are set back (World::reset_at_combat)
    w.reset_at_combat(
        &s,
        vec![
            n!("PhysicalDamageDealtThisCombat"),
            n!("MagicDamageDealtThisCombat"),
            n!("TrueDamageDealtThisCombat"),
            n!("TotalDamageDealtThisCombat"),
            n!("PhysicalDamageMitigatedThisCombat"),
            n!("MagicDamageMitigatedThisCombat"),
            n!("DamageMitigatedByShieldsThisCombat"),
            n!("HealthHealedThisCombat"),
            n!("ShieldGivenThisCombat"),
        ],
    );
    owned(&u);
    crate::natives_more::starting(w, &u, || {
        let rec = apply_data(w, &u, data, 1, true, &[]);
        u.set(n!("@stack"), Value::new_list(vec![rec]));
        settle_level(w, &u);
        s.set_base(w, n!("Health"), s.value(n!("HealthMax")));
        s.set_base(w, n!("Mana"), s.value(n!("ManaStarting")));
    });
    crate::army_events::army_binds(w, &u); // (its army's entry comes next)
    watch_level(&u);
    if star != 1 {
        s.set_base(w, n!("Level"), star as f64);
        s.set_base(w, n!("Health"), s.value(n!("HealthMax")));
    }
    crate::natives_shop::watch_suppression(&u);
    w.actors.borrow_mut().push(u.clone());
    // it joins the list of movers and stays there, standing or walking, alive or dead, until the actor goes
    // (World::move_unregister)
    w.move_register(a.key);
    // a unit made without a rotation holds yaw 0; the fight's start turns it (world.rs face_the_fight)
    if w.player_controllers.get() {
        crate::world::spawn_rotation(w, a, 0.0);
    }
    u
}

/// When the unit's Combat.InCombat comes, each item it holds gets the loose tag too, in holder order, and loses it when
/// it goes (items.rs equip_with and unequip give and take it for an item that changes hands): Heart of Steel's stacking
/// effect on the item is in force by it.
fn items_in_combat(s: &Rc<AscN>, u: &ObjRef) {
    let holder = Rc::downgrade(u);
    let f: T::TagEvent = Rc::new(move |w: &World, tag: Name, count: i64| {
        let Some(u) = holder.upgrade() else { return };
        let items = u.props().get(&n!("@items")).cloned().unwrap_or(Value::None).items();
        for item in items {
            if let Some(it) = item.as_obj().and_then(asc::asc_of) {
                if count > 0 {
                    it.tags.add1(w, tag);
                } else {
                    it.tags.remove1(w, tag);
                }
            }
        }
    });
    s.tags.listen(n!("Combat.InCombat"), T::TagKind::NewOrRemoved, &f);
}

fn rec_list(rec: &Value, key: &str) -> ListRef {
    match rec.field(key) {
        Value::List(l) => l,
        _ => Rc::new(RefCell::new(Vec::new())),
    }
}

/// What stands of a data on its actor, in lists of their own: the initialisation's effects and abilities, the data's
/// tags, the role's tags and effects.
const REC_LISTS: [&str; 5] = ["effects", "abilities", "tags", "role_tags", "role_effects"];

fn new_record(data: &ObjRef) -> Value {
    let mut rf = IndexMap::default();
    rf.insert(n!("data"), Value::Obj(data.clone()));
    for l in REC_LISTS {
        rf.insert(Name::new(l), Value::new_list(Vec::new()));
    }
    Value::new_struct(rf)
}

/// What a unit's data gives it: the record of what was put on.
pub fn apply_data(w: &World, u: &ObjRef, data: &ObjRef, star: i64, first: bool, keep: &[Name]) -> Value {
    let rec = new_record(data);
    data_attributes(w, u, data, first, keep);
    role_tags_on(w, u, data, &rec);
    data_tags_on(w, u, data, &rec);
    init_on(w, u, data, star, &rec);
    role_effects_on(w, u, data, star, &rec);
    rec
}

fn attribute_map(w: &World, data: &ObjRef) -> J {
    match data.get_n(crate::n!("AbilityComponent")).as_obj().and_then(|c| c.path) {
        Some(p) => w.image.raw.get(&p).map(|r| r["props"]["AttributeMap"].clone()).unwrap_or(J::Null),
        None => J::Null,
    }
}

/// The attributes that are set back to their neutral values (set_defaults' own) when an actor is made, over the data's
/// starting values. (Health and StoredHealth are set at the unit's making.) Three datas name one: the Krug an
/// AttackDamage of 0 and the two Infernal Idols one of 70; they stand at 1.
const RESET_AT_START: [&str; 14] = [
    "OutgoingDamageMultiplier", "IncomingDamageMultiplier", "OutgoingHealMultiplier", "IncomingHealMultiplier", "OutgoingShieldMultiplier", "IncomingShieldMultiplier",
    "FlatDamageBlock", "DodgeChance", "AbilityPower", "AttackDamage", "HealthMin", "ExcessCritChance", "ArmorMultiplier", "MagicResistMultiplier",
];

/// The data's starting values (its AttributeMap), but for those a push keeps.
fn data_attributes(w: &World, u: &ObjRef, data: &ObjRef, first: bool, keep: &[Name]) {
    let s = asc::asc_of(u).unwrap();
    if let Some(pairs) = attribute_map(w, data)["Attributes"]["@map"].as_array() {
        for kv in pairs {
            let name = Name::new(kv[0]["AttributeName"].as_str().unwrap_or(""));
            let v = kv[1].as_f64().unwrap_or(0.0);
            if first && RESET_AT_START.contains(&name.as_str()) {
                continue;
            }
            if first || !s.has_attr(name) {
                s.init_attr(name, v, None);
            } else if !keep.contains(&name) && s.base(name) != v {
                s.set_base(w, name, v);
            }
        }
    }
}

/// The data's role (its role component's RoleData) and its tags: the role data's RoleTags, else the component's own.
fn role_of(w: &World, data: &ObjRef) -> (Value, Vec<Name>) {
    let role_comp = data.get_n(crate::n!("RoleDataComponent"));
    let mut role = role_comp.get(crate::n!("RoleData"));
    if let Value::Soft(p) = role {
        role = w.image.object(p).map(Value::Obj).unwrap_or(Value::None);
    }
    let mut role_tags = if role.is_none() { Vec::new() } else { T::names(&role.get(crate::n!("RoleTags"))) };
    if role_tags.is_empty() && !role_comp.is_none() {
        role_tags = T::names(&role_comp.get(crate::n!("RoleTags")));
    }
    (role, role_tags)
}

fn put_tag(w: &World, s: &Rc<AscN>, t: Name, rec: &Value, list: &str) {
    s.tags.add1(w, t);
    rec_list(rec, list).borrow_mut().push(Value::Str(t));
}

/// The role's tags with its resource tag.
fn role_tags_on(w: &World, u: &ObjRef, data: &ObjRef, rec: &Value) {
    let s = asc::asc_of(u).unwrap();
    let (role, role_tags) = role_of(w, data);
    for t in &role_tags {
        if !s.tags.has_exact(*t) {
            put_tag(w, &s, *t, rec, "role_tags");
        }
    }
    if !role.is_none() {
        let rt = role.get(crate::n!("RoleResourceType"));
        if T::valid(&rt) {
            s.resource.set(T::name_of(&rt));
        }
        put_tag(w, &s, s.resource.get(), rec, "role_tags");
    }
}

/// The tags of the data's own GameplayTagsComponent; an item data's ItemTags on its item actor (items.rs item_data_tags).
fn data_tags_on(w: &World, u: &ObjRef, data: &ObjRef, rec: &Value) {
    let s = asc::asc_of(u).unwrap();
    let tags_comp = data.get_n(crate::n!("GameplayTagsComponent"));
    if !tags_comp.is_none() {
        for t in T::names(&tags_comp.get(crate::n!("Tags"))) {
            put_tag(w, &s, t, rec, "tags");
        }
    }
    // its drag component's (DragDropTags); GA_Dummify_C, GA_Expedition_C and GA_PandorasBench_Transform_C ask the actor
    // for DragDrop.Draggable.BenchOnly, which the eggs and the anvils have
    if UNIT_DATA.contains(&data.cls.as_str()) {
        let drag = data.get_n(crate::n!("DragComponent"));
        if !drag.is_none() {
            for t in T::names(&drag.get(crate::n!("DragDropTags"))) {
                put_tag(w, &s, t, rec, "tags");
            }
        }
    }
    if data.cls == n!("TFTItemData") {
        for t in T::names(&data.get_n(crate::n!("ItemTags"))) {
            put_tag(w, &s, t, rec, "tags");
        }
    }
}

/// The initialisation's lasting part: the computed attributes and calculations as modifiers that stay, the data's
/// effects, its abilities. The data's effects are all those that came on meanwhile, in their order, then those that
/// were put on and did not come into force; so also what an instant one leaves (GE_GlobalChampion_C's additional
/// effects).
fn init_on(w: &World, u: &ObjRef, data: &ObjRef, star: i64, rec: &Value) {
    let s = asc::asc_of(u).unwrap();
    let (effects_l, abilities_l) = (rec_list(rec, "effects"), rec_list(rec, "abilities"));
    let comp = data.get_n(crate::n!("AbilityComponent"));
    let had: Vec<i64> = s.effects.borrow().keys().copied().collect();
    let knew: Vec<Rc<AbilitySpec>> = s.specs.borrow().clone();
    // computed attributes, as modifiers that stay
    let mut mods: Vec<Value> = Vec::new();
    if let Some(pairs) = attribute_map(w, data)["MetaAttributes"]["@map"].as_array() {
        mods.extend(pairs.iter().map(|kv| meta_modifier(w, kv)));
    }
    let calc = data.get_n(crate::n!("CalcComponent"));
    if !calc.is_none() {
        mods.extend(calc.get(crate::n!("Calculations")).items());
    }
    if !mods.is_empty() {
        let mut d = IndexMap::default();
        d.insert(n!("Modifiers"), Value::new_list(mods));
        d.insert(n!("DurationPolicy"), Value::Int(1));
        d.insert(n!("bFactorInStackCount"), Value::Bool(false));
        let _ = w.image.class_defaults(n!("GameplayEffect"));
        let spec = SpecN::with_defn(n!("GameplayEffect"), Rc::new(d), star as f64, Some(s.clone()), None);
        apply_spec(w, &spec, Some(&s));
    }
    if !comp.is_none() {
        for cls in comp.get(crate::n!("Effects")).items() {
            if let Some(c) = cls.class_name() {
                s.apply_to_self(w, c, star as f64, 1, None);
            }
        }
        for ab in crate::data_abilities::of(w, data) {
                // The data's abilities have the unit as their source object, not its data (GE_Yuumi19_Disc_C, made by
                // GA_Yuumi19_GESpecReceiver_C, carries the Yuumi actor in its context). They are given at the unit's
                // level here, which data_abilities_level keeps in step afterwards.
                if let Some(spec) = ab.give(w, &s, star, Some(u.clone())) {
                    abilities_l.borrow_mut().push(Value::Ext(spec));
                }
        }
    }
    let mut put: Vec<(bool, i64)> = s.effects.borrow().iter().filter(|(h, _)| !had.contains(h)).map(|(h, e)| (e.inhibited.get(), *h)).collect();
    put.sort();
    effects_l.borrow_mut().extend(put.into_iter().map(|x| Value::Int(x.1)));
    // every ability granted meanwhile, an effect's too, is one of the data's: it wears Ability.AddedFromActorData, so
    // it takes the unit's Level (data_abilities_level), and goes with the data
    let of_effects: Vec<Rc<AbilitySpec>> = s.specs.borrow().iter().filter(|x| !knew.iter().any(|k| Rc::ptr_eq(k, x))).cloned().collect();
    let mut listed = abilities_l.borrow_mut();
    for sp in of_effects {
        if !listed.iter().any(|v| v.as_ext().and_then(ext_as::<AbilitySpec>).is_some_and(|k| Rc::ptr_eq(&k, &sp))) {
            listed.push(Value::Ext(sp));
        }
    }
}

fn role_effects_on(w: &World, u: &ObjRef, data: &ObjRef, star: i64, rec: &Value) {
    let s = asc::asc_of(u).unwrap();
    let role_tags = role_of(w, data).1;
    // The role's effects come after the data's own effects and abilities. Their abilities (GA_Role_Tank_ManaGain) are
    // therefore given after the champion's, and since triggers start abilities in the order they were given, the
    // champion's Passive abilities start first (GA_Kennen19_Passive, then GA_Role_Tank_ManaGain).
    for listed in role_list(w) {
        let need = T::names(&listed.get_n(crate::n!("RoleTags")));
        if !need.is_empty() && need.iter().all(|t| T::has(&role_tags, *t, false)) {
            for cls in listed.get_n(crate::n!("Effects")).items() {
                if let Some(c) = cls.class_name() {
                    let h = s.apply_to_self(w, c, star as f64, 1, None);
                    if h != -1 {
                        rec_list(rec, "role_effects").borrow_mut().push(Value::Int(h));
                    }
                }
            }
        }
    }
}

/// An ability a data change leaves on the actor (bPersistThroughDataPush): Thief's Gloves'.
fn persists(spec: &AbilitySpec) -> bool {
    crate::asc::fd(&spec.defaults, n!("bPersistThroughDataPush")).truthy()
}

/// What the initialisation put on goes, at a change of the data: its effects, but one whose definition has a
/// TFTPersistThroughDataPushEffectComponent, then its abilities, but one that persists. These stay in the record's
/// lists; the new data's own copy is given beside them.
fn init_off(w: &World, u: &ObjRef, rec: &Value) {
    let s = asc::asc_of(u).unwrap();
    let effects = rec_list(rec, "effects");
    let put: Vec<Value> = std::mem::take(&mut *effects.borrow_mut());
    for h in put {
        let Some(eff) = s.effects.borrow().get(&h.i()).cloned() else { continue };
        if eff.spec.comps().iter().any(|c| c.cls == n!("TFTPersistThroughDataPushEffectComponent")) {
            effects.borrow_mut().push(h);
        } else {
            remove_effect(w, &eff, false);
        }
    }
    let abilities = rec_list(rec, "abilities");
    let given: Vec<Value> = std::mem::take(&mut *abilities.borrow_mut());
    for x in given {
        let Some(sp) = x.as_ext().and_then(ext_as::<AbilitySpec>) else { continue };
        if persists(&sp) {
            abilities.borrow_mut().push(x);
        } else {
            s.remove_ability(w, &sp);
        }
    }
}

/// What its data gave an actor goes as its life ends, before the full reset: the role's tags and effects, then all the
/// data's effects and abilities, each in the order given, those that outlast a change of the data too.
pub(crate) fn data_gone(w: &World, u: &ObjRef) {
    let Some(Value::List(stack)) = u.props().get(&n!("@stack")).cloned() else { return };
    let Some(top) = stack.borrow().last().cloned() else { return };
    let s = asc::asc_of(u).unwrap();
    tags_off(w, u, &top, "role_tags");
    for list in ["role_effects", "effects"] {
        let put: Vec<Value> = std::mem::take(&mut *rec_list(&top, list).borrow_mut());
        for h in put {
            let eff = s.effects.borrow().get(&h.i()).cloned();
            if let Some(eff) = eff {
                remove_effect(w, &eff, false);
            }
        }
    }
    let given: Vec<Value> = std::mem::take(&mut *rec_list(&top, "abilities").borrow_mut());
    for sp in given.iter().filter_map(|x| x.as_ext().and_then(ext_as::<AbilitySpec>)) {
        s.remove_ability(w, &sp);
    }
}

fn tags_off(w: &World, u: &ObjRef, rec: &Value, list: &str) {
    let s = asc::asc_of(u).unwrap();
    let put: Vec<Value> = std::mem::take(&mut *rec_list(rec, list).borrow_mut());
    let names: Vec<Name> = put.iter().filter_map(|t| if let Value::Str(t) = t { Some(*t) } else { None }).collect();
    s.tags.remove_all(w, &names);
}

/// The actor's data changed, `old` the record of the one before: the initialisation off and the new data's on, then the
/// role is swapped (swap_role_in).
fn change_data(w: &World, u: &ObjRef, old: Option<&Value>, data: &ObjRef, star: i64, keep: &[Name]) -> Value {
    let rec = new_record(data);
    if let Some(old) = old {
        init_off(w, u, old);
        tags_off(w, u, old, "tags");
        for l in ["effects", "abilities", "role_tags", "role_effects"] {
            let kept: Vec<Value> = std::mem::take(&mut *rec_list(old, l).borrow_mut());
            *rec_list(&rec, l).borrow_mut() = kept;
        }
    }
    data_attributes(w, u, data, false, keep);
    data_tags_on(w, u, data, &rec);
    init_on(w, u, data, star, &rec);
    swap_role_in(w, u, data, star, &rec);
    rec
}

/// The role's three steps: the role tags off, the new ones on, the role effects off, the new ones on at the star level.
/// Nothing else of the actor is touched.
fn swap_role_in(w: &World, u: &ObjRef, data: &ObjRef, star: i64, rec: &Value) {
    tags_off(w, u, rec, "role_tags");
    role_tags_on(w, u, data, rec);
    let s = asc::asc_of(u).unwrap();
    let put: Vec<Value> = std::mem::take(&mut *rec_list(rec, "role_effects").borrow_mut());
    for h in put {
        let eff = s.effects.borrow().get(&h.i()).cloned();
        if let Some(eff) = eff {
            remove_effect(w, &eff, false);
        }
    }
    role_effects_on(w, u, data, star, rec);
}

/// A data modifier changed the actor's role component: Yone's, each time his AbilityPower passes his AttackDamage or
/// the reverse.
pub fn swap_role(w: &World, u: &ObjRef, data: &ObjRef) {
    let top = stack_of(u).borrow().last().cloned();
    if let Some(top) = top {
        crate::py::set_field(&top, "data", Value::Obj(data.clone()));
        swap_role_in(w, u, data, star_now(u), &top);
    }
}

/// A data modifier changed the actor's GameplayTags component: those tags off, the new ones on.
pub fn swap_data_tags(w: &World, u: &ObjRef, data: &ObjRef) {
    let top = stack_of(u).borrow().last().cloned();
    if let Some(top) = top {
        crate::py::set_field(&top, "data", Value::Obj(data.clone()));
        tags_off(w, u, &top, "tags");
        data_tags_on(w, u, data, &top);
    }
}

fn stack_of(u: &ObjRef) -> ListRef {
    let got = u.props().get(&n!("@stack")).cloned();
    match got {
        Some(Value::List(l)) => l,
        _ => {
            let l = Rc::new(RefCell::new(Vec::new()));
            u.set(n!("@stack"), Value::List(l.clone()));
            l
        }
    }
}

pub(crate) fn star_now(u: &ObjRef) -> i64 {
    let e = u.ext_ref().unwrap();
    let a = e.actor().unwrap();
    let v = a.asc.value_or(n!("Level"), a.star.get() as f64) as i64;
    if v != 0 {
        v
    } else {
        a.star.get()
    }
}

/// The actors whose initialisation effects wait for a level.
#[derive(Default)]
struct LevelRefresh {
    running: std::cell::Cell<bool>,
    waiting: RefCell<Vec<ObjRef>>,
}

/// A unit's Level (or LevelMax) moved: the effects its data put on take the level. A level change made by one of them
/// waits and is worked off after, 32 rounds at most.
pub(crate) fn init_effects_level(w: &World, u: &ObjRef) {
    if !u.props().contains_key(&n!("@stack")) || crate::natives_more::pooled(u) {
        return;
    }
    let q = w.part::<LevelRefresh>("level refresh");
    q.waiting.borrow_mut().push(u.clone());
    if q.running.replace(true) {
        return;
    }
    let mut rounds = 0;
    loop {
        let list = std::mem::take(&mut *q.waiting.borrow_mut());
        if list.is_empty() {
            break;
        }
        rounds += 1;
        if rounds > 32 {
            w.count_missing("initialization-effect level refresh exceeded 32 rounds");
            break;
        }
        for a in list {
            level_onto_effects(w, &a);
        }
    }
    q.running.set(false);
}

/// Every effect of the data's initialisation (the list, and those whose source object is the top data: the role's) gets
/// floor(Level + 0.5), but one with a component that sets its level itself.
fn level_onto_effects(w: &World, u: &ObjRef) {
    let Some(s) = asc::asc_of(u) else { return };
    let Some(top) = stack_of(u).borrow().last().cloned() else { return };
    let level = (s.value(n!("Level")) + 0.5).floor() as i64;
    for h in top.get(crate::n!("effects")).items().into_iter().chain(top.get(crate::n!("role_effects")).items()) {
        let Some(eff) = s.effects.borrow().get(&h.i()).cloned() else { continue };
        let own_level = eff.spec.comps().iter().any(|c| c.cls == n!("TFTSetLevelToTagCountEffectComponent") || c.cls == n!("TFTSetLevelToTraitLevelEffectComponent"));
        if !own_level {
            asc::set_effect_level(w, &eff, level);
        }
    }
}

/// A champion's Level changed: every ability from its data (Ability.AddedFromActorData) takes the whole number of it.
/// Items', traits' and augments' abilities on the unit keep theirs.
pub(crate) fn data_abilities_level(w: &World, u: &ObjRef, level: i64) {
    let champion = actor_ext(u).and_then(|e| e.actor().and_then(|a| a.data.borrow().as_ref().map(|d| w.image.is_a(d.cls, n!("TFTChampionData"))))).unwrap_or(false);
    if !champion || !u.props().contains_key(&n!("@stack")) || crate::natives_more::pooled(u) {
        return;
    }
    let Some(s) = asc::asc_of(u) else { return };
    let Some(top) = stack_of(u).borrow().last().cloned() else { return };
    for sp in top.get(crate::n!("abilities")).items() {
        if let Some(sp) = sp.as_ext().and_then(ext_as::<AbilitySpec>) {
            if s.has_spec(&sp) {
                s.set_ability_level(w, &sp, level);
            }
        }
    }
}

/// The watches on a unit's Level, bound as it joins its army, in this order: the script waits of its making, the
/// army's, the champion's; the last bound hears first. So a wait a script binds as the unit is made hears of a star-up
/// when its abilities have their new level, and one bound later, while they have the old one still:
/// GA_Kobuko19_Passive_C binds its own a tick after its start and puts his growth on anew at the old level.
fn watch_level(u: &ObjRef) {
    let Some(s) = asc::asc_of(u) else { return };
    u.set(n!("@level watch"), Value::Bool(true));
    let me = Rc::downgrade(u);
    s.attr_listeners.borrow_mut().entry(n!("Level")).or_default().push(Rc::new(move |w: &World, _n: Name, old: f64, new: f64| {
        let Some(u) = me.upgrade().filter(|_| (old - new).abs() > 1e-8) else { return };
        data_abilities_level(w, &u, new as i64);
        let has_health = asc::asc_of(&u).is_some_and(|s| s.has_attr(n!("HealthMax")));
        if let Some(army) = crate::natives_board::army_of(w, &u).filter(|_| has_health) {
            asc::army_waits(w, &army);
            asc::army_calcs(w, &army, asc::CalcEvent::PlaceOrLevel);
        }
    }));
}

/// The end of an initialisation: its effects take the unit's Level, whatever level they were put on with
/// (GA_ForceSequentialAttack_C puts its first tag on at 1), its abilities too (a data's own effect may have set the
/// Level while they went on: GE_SetLevel_0_C, GE_SetLevel_4_C, Bard's meeps, Cho'Gath).
fn settle_level(w: &World, u: &ObjRef) {
    let s = asc::asc_of(u).unwrap();
    if s.has_attr(n!("Level")) {
        init_effects_level(w, u);
        data_abilities_level(w, u, s.value(n!("Level")) as i64);
    }
}

/// Other data onto a unit (its data stack: a transformation, a form). Each entry has the data and whether it is a base.
/// A push appends (data, base) unless the data is already in the stack or is not of the current top's data class (then
/// nothing happens). When the top changed, the old data's initialisation (its abilities and effects) goes off and the
/// new top's goes on, and then the change is told (top_changed).
/// `keep`: attributes whose starting value the new data does not write (data_attributes). Nobody remembers their value
/// or writes it back, so Health follows HealthMax while the old data's star scaling (GE_StatScaling_C) goes off and the
/// new one's on: a 2-star Sona at 900 of 1800 is pushed a form in a fight: 900 of 1000, then 1700 of 1800.
pub fn push_data(w: &World, u: &ObjRef, data: &ObjRef, keep: &[Name], base: bool) {
    let stack = stack_of(u);
    if stack.borrow().iter().any(|r| rec_data_is(r, data)) {
        return;
    }
    let top = stack.borrow().last().cloned();
    let star = star_now(u);
    // the actor's data modifiers stay on it: the new top with them (data_modifiers::effective)
    let eff = crate::data_modifiers::effective(w, u, data);
    let rec = change_data(w, u, top.as_ref(), &eff, star, keep);
    crate::py::set_field(&rec, "base", Value::Bool(base));
    stack.borrow_mut().push(rec);
    settle_level(w, u);
    let e = u.ext_ref().unwrap();
    let a = e.actor().unwrap();
    *a.data.borrow_mut() = Some(eff);
    let (k, d) = (a.key, data.name);
    w.emit("data", || serde_json::json!({"unit": k.as_str(), "data": d.as_str(), "pushed": true}));
    top_changed(w, u, top.as_ref());
}

/// The actor's top data is another one, initialised by now: the data-pushed event (only with an old top: not at the
/// first data, nor at a data modifier's rebuild, reinit_top; the last bound first) with the actor and its old top data:
/// Thief's Gloves, Gilded Steel and the consumables that end with their base data wait on it. Then, after the scripts,
/// the actor's army refreshes; the traits hear it last (traits::data_pushed).
fn top_changed(w: &World, u: &ObjRef, was: Option<&Value>) {
    let Some(was) = was else { return };
    let old = was.get(crate::n!("data")).as_obj().map(|o| Value::Obj(crate::data_modifiers::asset(o))).unwrap_or(Value::None);
    crate::army_events::broadcast(w, crate::army_events::DATA_PUSHED, &[Value::Obj(u.clone()), old.clone()]);
    w.army_refreshed_of(u);
    // (the traits hear it after the army: the refresh still sees the old counts)
    crate::traits::data_pushed(w, u, old.as_obj());
}

/// A stack record holds this data: the assets compared (a record's data may be a modifier's copy, data_modifiers.rs).
fn rec_data_is(r: &Value, data: &ObjRef) -> bool {
    matches!(r.get(crate::n!("data")), Value::Obj(o) if Rc::ptr_eq(&crate::data_modifiers::asset(&o), &crate::data_modifiers::asset(data)))
}

/// A data modifier changed the actor's Ability or Calc component (data_modifiers.rs): the whole re-initialisation on
/// the stack's top: the initialisation's effects and abilities off but for the persisting ones, the starting values
/// written again, the new data's on. Not the tags, not the role (each has its own listener). Lillia with her hero
/// augment (GE_Lillia19_HeroAugment_C, a TFTDataModifierEffectComponent taking DA_Lillia19_HeroAugmentOverride's
/// components) starts the fight with the override's numbers, its extra effect GE_Lillia19_HeroAugment_Omnivamp_new_C
/// and the Fighter role.
pub fn reinit_top(w: &World, u: &ObjRef, data: &ObjRef) {
    let Some(top) = stack_of(u).borrow().last().cloned() else { return };
    init_off(w, u, &top);
    crate::py::set_field(&top, "data", Value::Obj(data.clone()));
    let star = star_now(u);
    data_attributes(w, u, data, false, &[]);
    init_on(w, u, data, star, &top);
    settle_level(w, u);
}

/// A pushed data taken off again: the first entry of the data goes wherever it stands; when it was the top, the unit
/// starts again from the one below, which keeps its base flag, and the data-changed event is told (top_changed).
pub fn pop_data(w: &World, u: &ObjRef, data: &ObjRef, keep: &[Name]) {
    let stack = stack_of(u);
    let len = stack.borrow().len();
    if len < 2 || !stack.borrow().iter().any(|r| rec_data_is(r, data)) {
        return;
    }
    if !rec_data_is(stack.borrow().last().unwrap(), data) {
        let mut st = stack.borrow_mut();
        if let Some(i) = st.iter().position(|r| rec_data_is(r, data)) {
            st.remove(i);
        }
        return;
    }
    let top = stack.borrow_mut().pop().unwrap();
    let below = crate::data_modifiers::asset(&stack.borrow().last().unwrap().get(crate::n!("data")).as_obj().cloned().unwrap());
    let below = crate::data_modifiers::effective(w, u, &below);
    let star = star_now(u);
    let rec = change_data(w, u, Some(&top), &below, star, keep);
    let n = stack.borrow().len();
    // the removed entry is cut out of the list and no other entry is written, so the entry below keeps its base flag
    // (as reinit_top)
    let base = stack.borrow()[n - 1].field("base");
    crate::py::set_field(&rec, "base", base);
    stack.borrow_mut()[n - 1] = rec;
    settle_level(w, u);
    let e = u.ext_ref().unwrap();
    let a = e.actor().unwrap();
    *a.data.borrow_mut() = Some(below.clone());
    let (k, d) = (a.key, below.name);
    w.emit("data", || serde_json::json!({"unit": k.as_str(), "data": d.as_str(), "pushed": false}));
    top_changed(w, u, Some(&top));
}

/// The army location of a unit changed: the new pair of loose tags Army.Location.X and Animation.Group.Location.X goes
/// on, THEN the old pair off. The old location is the one whose tag the unit holds. Nothing at a removal: a removed
/// unit keeps its tags until its pool reset.
pub fn set_army_location(w: &World, u: &ObjRef, location: i64) {
    let Some(s) = asc::asc_of(u) else { return };
    let tags = |l: i64| {
        let x = match l {
            1 => "Board",
            2 => "Bench",
            4 => "OffGrid",
            8 => "Sideboard",
            _ => "None",
        };
        [Name::new(&format!("Army.Location.{x}")), Name::new(&format!("Animation.Group.Location.{x}"))]
    };
    let old = [1, 2, 4, 8, 0].into_iter().find(|l| s.tags.has_exact(tags(*l)[0]));
    if old == Some(location) {
        return;
    }
    if location == crate::natives_board::BOARD {
        // on the board it fights: every count of the mark a grant off the grid put on it goes
        let t = n!("Army.Actor.SkipOffGridCombatRegistration");
        let k = s.tags.count.borrow().get(&t).copied().unwrap_or(0);
        if k > 0 {
            s.tags.remove(w, t, k);
        }
    }
    for t in tags(location) {
        s.tags.add1(w, t);
    }
    if let Some(old) = old {
        for t in tags(old) {
            s.tags.remove1(w, t);
        }
    }
}

/// What a unit of the board carries while it fights: its army location (a fight set up alone gives it here; one off the
/// grid keeps OffGrid) and Combat.InCombat.
pub fn enter_combat(w: &World, u: &ObjRef) {
    let s = asc::asc_of(u).unwrap();
    if !s.tags.has_exact(n!("Army.Location.OffGrid")) {
        set_army_location(w, u, crate::natives_board::BOARD);
    }
    if !s.tags.has_exact(n!("Combat.InCombat")) {
        s.tags.add1(w, n!("Combat.InCombat"));
    }
}

/// The raw props of a data object's AbilityComponent (the image's own JSON, unconverted).
pub fn raw_ability_props(w: &World, comp: &Value) -> J {
    match comp.as_obj().and_then(|c| c.path) {
        Some(p) => w.image.raw.get(&p).map(|r| r["props"].clone()).unwrap_or(J::Null),
        None => J::Null,
    }
}

/// The AttributeMap's plain attributes: (name, value).
pub fn raw_attributes(raw: &J) -> Vec<(Name, f64)> {
    raw["AttributeMap"]["Attributes"]["@map"]
        .as_array()
        .map(|a| a.iter().map(|kv| (Name::new(kv[0]["AttributeName"].as_str().unwrap_or("")), kv[1].as_f64().unwrap_or(0.0))).collect())
        .unwrap_or_default()
}

/// One computed attribute of a data (its AttributeMap's MetaAttributes) as the modifier it is: operation 3, Override,
/// in evaluation channel 0: the number stands in place of the attribute's own base, and the modifiers of the later
/// channels work on it.
fn meta_modifier(w: &World, kv: &J) -> Value {
    let mut m = IndexMap::default();
    m.insert(n!("Attribute"), w.image.conv(&kv[0]));
    m.insert(n!("ModifierOp"), Value::Int(3));
    m.insert(n!("ModifierMagnitude"), w.image.conv(&kv[1]));
    m.insert(n!("EvaluationChannelSettings"), crate::py::st(&[("Channel", Value::Int(0))]));
    Value::new_struct(m)
}

/// The AttributeMap's computed attributes as modifiers.
pub fn raw_meta_mods(w: &World, raw: &J) -> Vec<Value> {
    raw["AttributeMap"]["MetaAttributes"]["@map"]
        .as_array()
        .map(|a| a.iter().map(|kv| meta_modifier(w, kv)).collect())
        .unwrap_or_default()
}

/// Standing modifiers, held like an effect that never ends, applied to the system itself.
pub fn apply_standing(w: &World, s: &Rc<AscN>, level: f64, mods: Vec<Value>) -> i64 {
    let mut d = IndexMap::default();
    d.insert(n!("Modifiers"), Value::new_list(mods));
    d.insert(n!("DurationPolicy"), Value::Int(1));
    d.insert(n!("bFactorInStackCount"), Value::Bool(false));
    let _ = w.image.class_defaults(n!("GameplayEffect"));
    let spec = SpecN::with_defn(n!("GameplayEffect"), Rc::new(d), level, Some(s.clone()), None);
    apply_spec(w, &spec, Some(s))
}

/// The name of an ability a data's AbilitiesNewer entry names (a class, or an asset not loaded).
pub fn ability_name(r: &Value) -> Option<Name> {
    match r.get(crate::n!("Ability")) {
        Value::Class(c) => Some(c),
        Value::Soft(p) => Some(Name::new(p.as_str().rsplit('.').next().unwrap_or(""))),
        _ => None,
    }
    .filter(|n| !n.as_str().is_empty())
}

// ---------------------------------------------------------------------------------------------------- given states
/// A unit takes over, from a given state, the tags one of its own effects asks about (an effect's
/// OngoingTagRequirements) that the state has and the unit lacks: what an earlier fight left there, Adaptor's mark. To
/// be called before set_recorded.
pub fn carry_tags(w: &World, u: &ObjRef, state: &J) {
    let have = match state.get("tags").and_then(|t| t.as_object()) {
        Some(m) if !m.is_empty() => m,
        _ => return,
    };
    let s = asc_of(u).unwrap();
    let mut asked: Vec<Name> = Vec::new();
    let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
    for eff in effs {
        for t in tag_requirements(&eff.spec.defn, n!("OngoingTagRequirements")).asked() {
            if !asked.contains(&t) {
                asked.push(t);
            }
        }
    }
    asked.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    for tag in asked {
        if have.get(tag.as_str()).and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0 && !s.tags.has(tag) {
            s.tags.add1(w, tag);
        }
    }
}

fn json_number(v: &J) -> Option<f64> {
    match v {
        J::Number(x) => x.as_f64(),
        _ => None,
    }
}

/// set_recorded's last-channel patches: (unit, attribute, delta). Nothing in the engine reads them.
#[derive(Default)]
pub struct RestPatches(pub RefCell<Vec<(Name, Name, f64)>>);

/// The base values set_recorded wrote over others of our own: (unit, attribute, ours, the given one). A setup that
/// gives a wrong base is put right by it, and only this says so.
#[derive(Default)]
pub struct BasePatches(pub RefCell<Vec<(Name, Name, f64, f64)>>);

/// Make a unit's attributes those of a given state: base values as given; where the engine's own modifiers do not give
/// the state's current value, the rest is added as one more modifier, found in rounds. `state`: {name: current,
/// "b."+name: base, ...}.
pub fn set_recorded(w: &World, u: &ObjRef, state: &J) {
    let s = asc_of(u).unwrap();
    let Some(st) = state.as_object() else { return };
    let mut names: Vec<(Name, f64, f64)> = Vec::new();
    for (name, cur) in st {
        if name.starts_with("b.") || name.ends_with("ThisCombat") {
            continue;
        }
        let Some(cur) = json_number(cur) else { continue };
        let Some(base) = st.get(&format!("b.{name}")).filter(|v| !v.is_null()) else { continue };
        let nm = Name::new(name);
        if !s.attrs.borrow().contains_key(&nm) {
            continue;
        }
        let base = f32r(json_number(base).or_else(|| base.as_bool().map(|b| b as i64 as f64)).unwrap_or(0.0));
        let ours = std::mem::replace(&mut s.attrs.borrow_mut().get_mut(&nm).unwrap()[0], base);
        if (ours - base).abs() > 1e-4 {
            w.part::<BasePatches>("base patches").0.borrow_mut().push((s.owner_key(), nm, ours, base));
        }
        names.push((nm, base, cur));
    }
    // the effects whose magnitudes capture one of these attributes (a non-snapshot capture: Juggernaut's durability
    // reads Health and HealthMax) are worked out again from the given current values before the rest is found: else
    // they would keep what they read before the copy, and the rest modifier below would make up the difference for good
    for (name, _base, cur) in &names {
        s.attrs.borrow_mut().get_mut(name).unwrap()[1] = f32r(*cur);
    }
    let capturing: Vec<Rc<Eff>> = s
        .effects
        .borrow()
        .values()
        .filter(|o| !o.removed.get() && o.links.borrow().iter().any(|l| Rc::ptr_eq(&l.sys, &s) && names.iter().any(|(n, _, _)| *n == l.capture.name)))
        .cloned()
        .collect();
    let recorded = |n: Name| names.iter().any(|(x, _, _)| *x == n);
    for o in capturing {
        asc::refresh_quiet(w, &o, &recorded);
    }
    // CritChance is stored at most 1 and the part over 1 goes into ExcessCritChance's base (0 at 1 or less): a given
    // CritChance of 1 is what the modifiers gave less that part. The rest is fitted against the value the modifiers
    // give (else a unit at 1.15 by its own modifiers would get a -0.15 rest for good).
    let excess = st.get("b.ExcessCritChance").and_then(json_number).or_else(|| st.get("ExcessCritChance").and_then(json_number)).unwrap_or(0.0);
    let unclamped = |name: Name, cur: f64| if name == n!("CritChance") && cur >= 1.0 { f32r(cur + excess) } else { cur };
    let mut eff: Option<Rc<Eff>> = None;
    for _round in 0..4 {
        let mut extra: Vec<(Name, f64)> = Vec::new();
        for (name, base, cur) in &names {
            let got = s.evaluate(*name, *base, None);
            let cur = unclamped(*name, *cur);
            // (a value its limit holds is no rest: an instrument's attack speed is 0 and stands at 0.01, the least
            // there is; with 0.01 added, its next change would be none)
            let off = |x: f64| (x - cur).abs() > 1e-6 * 1f64.max(cur.abs());
            if off(got) && off(f32r(s.clamp(*name, got))) {
                extra.push((*name, f32r(cur - got)));
            }
        }
        if extra.is_empty() {
            for (name, base, cur) in &names {
                asc::sum_as_recorded(&s, *name, *base, *cur);
            }
            break;
        }
        let e = match &eff {
            Some(e) => e.clone(),
            None => {
                let handle = w.handle();
                let mut d = IndexMap::default();
                d.insert(n!("Modifiers"), Value::new_list(Vec::new()));
                d.insert(n!("DurationPolicy"), Value::Int(1));
                d.insert(n!("bFactorInStackCount"), Value::Bool(false));
                let _ = w.image.class_defaults(n!("GameplayEffect"));
                let spec = SpecN::with_defn(n!("GameplayEffect"), Rc::new(d), 1.0, Some(s.clone()), None);
                let e = Eff::new(handle, spec, s.clone());
                {
                    let _lock = s.scope_lock();
                    s.take_place(&e);
                }
                crate::asc::note_effect_owner(w, handle, &s);
                eff = Some(e.clone());
                e
            }
        };
        {
            let rp = w.part::<RestPatches>("rest patches");
            let key = s.owner_key();
            rp.0.borrow_mut().extend(extra.iter().map(|(n, d)| (key, *n, *d)));
        }
        for (name, d) in &extra {
            // added after every channel (AddFinal in the last one)
            s.mods.borrow_mut().entry(*name).or_default().push((Some(e.clone()), mod_code(7, CHANNEL_LAST), *d));
            e.mods.borrow_mut().push((*name, mod_code(7, CHANNEL_LAST), *d));
        }
        let mut touched: Vec<Name> = Vec::new();
        for (name, _d) in &extra {
            let base = s.attrs.borrow()[name][0];
            let mut v = f32r(s.evaluate(*name, base, None));
            if *name == n!("CritChance") {
                v = v.min(1.0); // stored at most 1: what the effects that capture it read
            }
            s.attrs.borrow_mut().get_mut(name).unwrap()[1] = v;
            if !touched.contains(name) {
                touched.push(*name);
            }
        }
        let others: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for o in others {
            if Rc::ptr_eq(&o, &e) || o.removed.get() || o.inhibited.get() {
                continue;
            }
            let hit = o.links.borrow().iter().any(|l| Rc::ptr_eq(&l.sys, &s) && touched.contains(&l.capture.name));
            if hit {
                asc::refresh_quiet(w, &o, &recorded);
            }
        }
        for (name, base, _cur) in &names {
            s.attrs.borrow_mut().get_mut(name).unwrap()[0] = *base;
        }
    }
    let keys: Vec<Name> = s.attrs.borrow().keys().copied().collect();
    for name in keys {
        if name.as_str().ends_with("ThisCombat") {
            continue;
        }
        let v = st.get(name.as_str()).and_then(|v| json_number(v).or_else(|| v.as_bool().map(|b| b as i64 as f64)));
        if let Some(v) = v {
            s.attrs.borrow_mut().get_mut(&name).unwrap()[1] = f32r(v);
        }
    }
}
