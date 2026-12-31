//! Charms in a fight: what a player bought out of the shop's fifth slot, and how long it lasts.

use std::cell::RefCell;
use crate::fx::HashMap;
use std::rc::Rc;

use crate::asc::{self, *};
use crate::n;
use crate::natives_board::{army_of, is_army};
use crate::py::*;
use crate::tables::{army_context, loaded, offered_charms, pick_from_table};
use crate::tags as T;
use crate::units::{apply_standing, raw_ability_props, raw_attributes, raw_meta_mods};
use crate::value::*;
use crate::world::{Board, World};

pub const CHARM_TABLE: &str = "/Set_18/Datatables/DA_18_CharmsTable_Standard.DA_18_CharmsTable_Standard";

#[derive(Default)]
struct CharmIndex(RefCell<HashMap<Name, Name>>);

#[derive(Default)]
pub struct CharmTable(pub RefCell<Option<ObjRef>>);

fn charm_index(w: &World) -> Rc<CharmIndex> {
    // the image's own data: made once for every world
    w.image.memo("charm index", || {
        let mut m = HashMap::default();
        for p in &w.image.raw_order {
            if w.image.raw[p]["class"].as_str() == Some("TFTCharmData") {
                m.insert(Name::new(p.as_str().rsplit('.').next().unwrap_or("")), *p);
            }
        }
        CharmIndex(RefCell::new(m))
    })
}

/// A charm's data by its name (DA_18_YordleSpirit), or the data object itself.
pub fn find_charm(w: &World, name: &Value) -> Option<ObjRef> {
    match name {
        Value::Obj(o) => Some(o.clone()),
        Value::Str(s) => {
            let p = charm_index(w).0.borrow().get(s).copied()?;
            w.image.object(p)
        }
        _ => None,
    }
}

pub fn charm_tags(data: &ObjRef) -> Vec<Name> {
    T::names(&data.get_n(crate::n!("TagsComponent")).get(crate::n!("Tags")))
}

/// Give the army of `team` on this board a charm; the charm's actor, or None when the data is not there.
/// `actor`: the actor that stood for the charm in the shop (it keeps what was put on it there).
pub fn add_charm(w: &World, board: &Rc<Board>, team: i64, name: &Value, actor: Option<ObjRef>) -> Option<ObjRef> {
    let data = find_charm(w, name)?;
    let a = match actor.filter(|x| w.owns(x)) {
        Some(x) => x,
        None => ActorN::new(w, n!("TFTCharm"), Name::new(&format!("{}@{}", data.name, team))),
    };
    let e = a.ext_ref().unwrap();
    let x = e.actor().unwrap();
    *x.data.borrow_mut() = Some(data.clone());
    x.team.set(team);
    *x.board.borrow_mut() = Some(Rc::downgrade(board));
    x.coord.set(None);
    x.left.set(true);
    let s = x.asc.clone();
    crate::units::make_sets(w, &s, &data);
    let comp = data.get_n(crate::n!("AbilityComponent"));
    let raw = raw_ability_props(w, &comp);
    for (nm, v) in raw_attributes(&raw) {
        s.init_attr(nm, v, None);
    }
    s.init_attr(n!("Level"), 1.0, None);
    let mut mods = raw_meta_mods(w, &raw);
    mods.extend(data.get_n(crate::n!("CalcComponent")).get(crate::n!("Calculations")).items());
    if !mods.is_empty() {
        apply_standing(w, &s, 1.0, mods);
    }
    w.actors.borrow_mut().push(a.clone());
    for cls in comp.get(crate::n!("Effects")).items() {
        if let Some(c) = cls.class_name() {
            s.apply_to_self(w, c, 1.0, 1, None);
        }
    }
    // (their source object is the ability system's avatar, this actor, as for a unit's abilities)
    for ab in crate::data_abilities::of(w, &data) {
        ab.give(w, &s, 1, Some(a.clone()));
    }
    // As with an augment's grant: the actor joins the army's charms, every ability that does not run is tried,
    // whatever its triggers, and the CharmEffects become target effects of the army, whose source is the charm.
    board.charm_actors.borrow_mut().entry(team).or_default().push(a.clone());
    crate::augments::start_all(w, &s);
    let on_grant = match data.get(n!("bApplyEffectsOnGrant")) {
        None => true,
        Some(v) => v.truthy(),
    };
    if on_grant {
        let army = army_of(w, &a).map_or(Value::None, Value::Obj);
        for te in data.get_n(crate::n!("CharmEffects")).items() {
            crate::target_effects::register_data(w, &army, &Value::Obj(a.clone()), &te);
        }
    }
    Some(a)
}

pub fn charms_of(army: &ObjRef) -> Vec<ObjRef> {
    if !is_army(army) {
        return Vec::new();
    }
    let e = army.ext_ref().unwrap();
    let x = e.actor().unwrap();
    match x.board() {
        Some(b) => b.charm_actors.borrow().get(&x.team.get()).cloned().unwrap_or_default(),
        None => Vec::new(),
    }
}

/// A round begins: every charm none of whose abilities is still running is taken away, from each army's last charm to
/// its first; what it put on goes with it. Returns those taken.
pub fn round_entered(w: &World, board: &Rc<Board>) -> Vec<ObjRef> {
    let mut gone = Vec::new();
    let teams: Vec<i64> = board.charm_actors.borrow().keys().copied().collect();
    for team in teams {
        let actors: Vec<ObjRef> = board.charm_actors.borrow().get(&team).cloned().unwrap_or_default();
        for a in actors.iter().rev() {
            let s = asc::asc_of(a).unwrap();
            let running = s.specs.borrow().iter().any(|sp| sp.instances.borrow().iter().any(|i| ability_of(i).map_or(false, |x| x.active.get())));
            if running {
                continue;
            }
            if let Some(l) = board.charm_actors.borrow_mut().get_mut(&team) {
                if let Some(p) = l.iter().position(|x| Rc::ptr_eq(x, a)) {
                    l.remove(p);
                }
            }
            gone.push(a.clone());
            // (who watches its end is told before its effects go)
            crate::army_events::watched_gone(w, a);
            let others: Vec<ObjRef> = w.actors.borrow().clone();
            for other in others {
                let Some(os) = asc::asc_of(&other) else { continue };
                let effs: Vec<Rc<Eff>> = os.effects.borrow().values().cloned().collect();
                for eff in effs {
                    if eff.spec.source.as_ref().map_or(false, |src| Rc::ptr_eq(src, &s)) {
                        remove_effect(w, &eff, false);
                    }
                }
            }
            a.ext_ref().unwrap().actor().unwrap().destroyed.set(true);
            w.actors.borrow_mut().retain(|x| !Rc::ptr_eq(x, a));
        }
    }
    gone
}

pub fn charm_table(w: &World) -> Option<ObjRef> {
    let t = w.part::<CharmTable>("charm table").0.borrow().clone();
    t.or_else(|| w.image.object_str(CHARM_TABLE))
}

/// TFTCharmSubsystem::RollCharmChoiceForArmy: a charm rolled for the army's shop; the last 100 offered are
/// remembered.
pub fn roll_charm(w: &World, army: Option<&ObjRef>, filters: Vec<Value>) -> Option<ObjRef> {
    let army = army?;
    let table = charm_table(w)?;
    let got = pick_from_table(w, &table, 0, 1, filters, vec![Value::Obj(army_context(w, &Value::Obj(army.clone())))], Vec::new(), None);
    let first = got.first().and_then(|v| v.as_obj().cloned())?;
    if !w.image.is_a(first.cls, n!("TFTCharmData")) {
        return None;
    }
    let history = offered_charms(army);
    if history.borrow().len() > 99 {
        history.borrow_mut().remove(0);
    }
    history.borrow_mut().push(Value::Obj(first.clone()));
    Some(first)
}

/// TFTCharmSubsystem::GetCharmUpgradeDepth: how many levels stand below this charm (-1 when it comes to 100).
pub fn upgrade_depth(data: Option<&ObjRef>) -> i64 {
    let mut nn = 0;
    let mut x = data.cloned();
    while let Some(d) = x {
        let prev = d.get_n(crate::n!("PreviousLevelCharm"));
        match prev {
            Value::Obj(p) => {
                x = Some(p);
                nn += 1;
                if nn == 100 {
                    return -1;
                }
            }
            _ => return nn,
        }
    }
    0
}

/// TFTCharmSubsystem::GetUpgradeForCharm: the charm `depth` levels above this one.
pub fn upgrade_for(w: &World, data: Option<ObjRef>, depth: i64) -> Option<ObjRef> {
    let table = charm_table(w);
    let mut every: Vec<Option<ObjRef>> = Vec::new();
    if let Some(t) = &table {
        for row in t.get_n(crate::n!("Rows")).items() {
            every.push(loaded(w, &row.get(crate::n!("Data"))));
        }
        for inc in t.get_n(crate::n!("TableIncludes")).items() {
            if let Value::Obj(inc) = inc {
                for row in inc.get_n(crate::n!("Rows")).items() {
                    every.push(loaded(w, &row.get(crate::n!("Data"))));
                }
            }
        }
    }
    let mut data = data;
    for _ in 0..depth.max(0) {
        let cur = data.clone();
        data = every
            .iter()
            .flatten()
            .find(|c| match (c.get_n(crate::n!("PreviousLevelCharm")), &cur) {
                (Value::Obj(p), Some(d)) => Rc::ptr_eq(&p, d),
                (Value::None, None) => true,
                _ => false,
            })
            .cloned();
        data.as_ref()?;
    }
    data
}

fn army_v(w: &World, v: &Value) -> Option<ObjRef> {
    let o = v.as_obj()?;
    if is_army(o) {
        Some(o.clone())
    } else {
        army_of(w, o)
    }
}

pub fn register(w: &mut World) {
    reg(w, &["TFTCharmSubsystem::RollCharmChoiceForArmy"], |w, _, a| {
        let army = army_v(w, &arg(a, 0));
        roll_charm(w, army.as_ref(), arg(a, 1).items()).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTCharmSubsystem::GetCharmDataTable"], |w, _, _| charm_table(w).map(Value::Obj).unwrap_or(Value::None));
    reg(w, &["TFTCharmSubsystem::GetCharmUpgradeDepth"], |_, _, a| int(upgrade_depth(arg(a, 0).as_obj())));
    reg(w, &["TFTCharmSubsystem::GetUpgradeForCharm"], |w, _, a| upgrade_for(w, arg(a, 0).as_obj().cloned(), opt(a, 1, int(0)).i()).map(Value::Obj).unwrap_or(Value::None));
    reg(w, &["TFTCharm::GetCharmData"], |_, c, _| {
        c.obj.as_ref().and_then(actor_ext).and_then(|e| e.actor().unwrap().data.borrow().clone()).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTCharmSubsystem::GetActiveCharmsForArmy"], |w, _, a| match army_v(w, &arg(a, 0)) {
        Some(ar) => Value::new_list(charms_of(&ar).into_iter().map(Value::Obj).collect()),
        None => Value::new_list(Vec::new()),
    });
    reg(w, &["TFTCharmSubsystem::GetNumActiveCharmsForArmy"], |w, _, a| int(army_v(w, &arg(a, 0)).map_or(0, |ar| charms_of(&ar).len() as i64)));
}
