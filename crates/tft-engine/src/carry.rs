//! A fight outside the match (engine_match.rs fight_carried) between two of its armies as they stand: what each actor of the
//! match's world has become there, put on the copy the fight's own world made of it.

use std::rc::Rc;

use crate::asc::{self, actor_ext, asc_of};
use crate::fx::IndexMap;
use crate::n;
use crate::value::*;
use crate::world::World;

/// An actor of the match's world and its copy in the fight's.
pub struct Pair {
    pub what: &'static str,
    pub side: i64,
    pub src: ObjRef,
    pub copy: ObjRef,
}

fn data_name(o: &ObjRef) -> Name {
    actor_ext(o).and_then(|e| e.actor().unwrap().data.borrow().as_ref().map(|d| crate::data_modifiers::asset(d).name)).unwrap_or(o.cls)
}

/// Everything of an actor a fight could ask for, as text: (what, value).
pub fn told(o: &ObjRef) -> IndexMap<String, String> {
    let mut out: IndexMap<String, String> = IndexMap::default();
    let Some(s) = asc_of(o) else { return out };
    for (k, v) in s.attrs.borrow().iter() {
        out.insert(format!("attr {k}"), format!("{:.4} / {:.4}", v[0], v[1]));
    }
    for (k, v) in s.tags.count.borrow().iter() {
        out.insert(format!("tag {k}"), v.to_string());
    }
    let mut effs: IndexMap<Name, Vec<String>> = IndexMap::default();
    for e in s.effects.borrow().values() {
        let by = e.spec.source.as_ref().and_then(|x| x.owner.upgrade()).map(|x| data_name(&x));
        let cls = if e.spec.cls == n!("GameplayEffect") { Name::new(&format!("GameplayEffect of {}", by.unwrap_or(n!("none")))) } else { e.spec.cls };
        let sbc: Vec<String> = e.spec.set_by_caller.borrow().iter().map(|(k, v)| format!("{k}={v:.3}")).collect();
        effs.entry(cls).or_default().push(format!("l{} x{}{} by {} {}", e.spec.level.get(), e.stacks.get(), if e.inhibited.get() { " off" } else { "" }, by.unwrap_or(n!("none")), sbc.join(",")));
    }
    for (k, mut v) in effs {
        v.sort();
        out.insert(format!("effect {k}"), v.join(" | "));
    }
    let mut abil: IndexMap<Name, Vec<String>> = IndexMap::default();
    for sp in s.specs.borrow().iter() {
        abil.entry(sp.cls).or_default().push(format!("l{} running {}", sp.level.get(), sp.active_count.get()));
        for i in sp.instances.borrow().iter() {
            for (k, v) in i.props().iter() {
                if let Some(t) = plain(v) {
                    if sp.defaults.get(k).and_then(plain).as_ref() != Some(&t) {
                        out.insert(format!("var {}.{k}", sp.cls), t);
                    }
                }
            }
        }
    }
    for (k, v) in abil {
        out.insert(format!("ability {k}"), v.join(" | "));
    }
    let datas: Vec<String> = stack(o).iter().map(|(d, base)| format!("{}{}", d.name, if *base { " (base)" } else { "" })).collect();
    if !datas.is_empty() {
        out.insert("datas".into(), datas.join(", "));
    }
    for (k, v) in o.props().iter().filter(|x| *x.0 != n!("@stack")) {
        out.insert(format!("prop {k}"), plain(v).unwrap_or_else(|| "...".into()));
    }
    out
}

fn plain(v: &Value) -> Option<String> {
    Some(match v {
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => format!("{f:.4}"),
        Value::Str(s) => s.to_string(),
        Value::Class(c) => c.to_string(),
        Value::Struct(s) => {
            let l: Vec<String> = s.borrow().iter().filter_map(|(k, v)| Some(format!("{k}={}", plain(v)?))).collect();
            format!("{{{}}}", l.join(","))
        }
        Value::List(l) => {
            let l = l.borrow();
            let got: Vec<String> = l.iter().filter_map(plain).collect();
            format!("[{} {}]", l.len(), got.join(","))
        }
        Value::Obj(o) => format!("<{}>", data_name(o)),
        _ => return None,
    })
}

pub type Told = Vec<(String, IndexMap<String, String>)>;

pub fn told_all(pairs: &[Pair], copies: bool) -> Told {
    pairs.iter().map(|p| (format!("{}:{}", p.what, data_name(&p.src)), told(if copies { &p.copy } else { &p.src }))).collect()
}

/// What stands otherwise on the copies: (actor, item, the match's, the copy's).
pub fn differences(src: &Told, copy: &Told) -> Vec<[String; 4]> {
    let mut out = Vec::new();
    for ((who, a), (_, b)) in src.iter().zip(copy) {
        for (k, v) in a {
            match b.get(k) {
                Some(x) if x == v => {}
                x => out.push([who.clone(), k.clone(), v.clone(), x.cloned().unwrap_or_else(|| "-".into())]),
            }
        }
        for (k, v) in b.iter().filter(|x| !a.contains_key(x.0)) {
            out.push([who.clone(), k.clone(), "-".into(), v.clone()]);
        }
    }
    out
}

/// The actors of a side of the match's world and of the fight's, two by two: the army, the units (given), their items in holder
/// order, the traits by name, the augments and charms in the order they were taken.
pub fn pairs(w: &World, side: i64, aw: &crate::charms_match::ArmyWorld, units: &[(ObjRef, ObjRef)]) -> Vec<Pair> {
    let mut out = Vec::new();
    let mut add = |what, src: &ObjRef, copy: &ObjRef| out.push(Pair { what, side, src: src.clone(), copy: copy.clone() });
    let Some(army) = units.first().and_then(|u| crate::natives_board::army_of(w, &u.1)) else { return out };
    add("army", &aw.army, &army);
    for (a, b) in units {
        add("unit", a, b);
        let mut left = crate::items::items_of(&Value::Obj(b.clone()));
        for i in crate::items::items_of(&Value::Obj(a.clone())) {
            if let Some(k) = left.iter().position(|x| data_name(x) == data_name(&i)) {
                add("item", &i, &left.remove(k));
            }
        }
    }
    if let Some(kept) = crate::traits::kept_of(w, &army) {
        let mine = kept.actors.borrow();
        for (n, a) in aw.traits.actors.borrow().iter() {
            if let Some(b) = mine.get(n) {
                add("trait", a, b);
            }
        }
    }
    for (what, theirs, mine) in [("augment", crate::augments::actors_of(&aw.army), crate::augments::actors_of(&army)), ("charm", crate::charms::charms_of(&aw.army), crate::charms::charms_of(&army))] {
        let mut left = mine;
        for a in theirs {
            if let Some(k) = left.iter().position(|x| data_name(x) == data_name(&a)) {
                add(what, &a, &left.remove(k));
            }
        }
    }
    out
}

/// The actor's data, the lowest first (units.rs push_data), each with its base flag.
pub(crate) fn stack(o: &ObjRef) -> Vec<(ObjRef, bool)> {
    let Some(Value::List(l)) = o.props().get(&n!("@stack")).cloned() else { return Vec::new() };
    let l = l.borrow();
    l.iter().filter_map(|r| Some((crate::data_modifiers::asset(r.get(n!("data")).as_obj()?), r.get(n!("base")).truthy()))).collect()
}

/// The data a unit was given on top of its own (Sona's and Seraphine's forms), before the traits are counted.
pub fn forms(w: &World, units: &[(ObjRef, ObjRef)]) {
    for (src, copy) in units {
        let have = stack(copy);
        for (d, base) in stack(src).into_iter().filter(|x| !have.iter().any(|y| Rc::ptr_eq(&x.0, &y.0))) {
            crate::units::push_data(w, copy, &d, &[], base);
        }
    }
}

/// What decides the traits' tiers, before the fight's traits are set up: the army's numbers and its prismatic quests, True
/// Damage's side.
pub fn before_traits(w: &World, aw: &crate::charms_match::ArmyWorld, army: &ObjRef) {
    bases(w, &aw.army, army, &[]);
    let quests = aw.army.props().get(&n!("@prismatic_quests")).and_then(|v| v.as_struct().map(|m| m.borrow().clone()));
    if let Some(m) = quests {
        army.set(n!("@prismatic_quests"), Value::new_struct(m));
    }
    crate::printed::carry(&aw.army, army); // (what its texts print: no rule reads it)
    let side = |a: &ObjRef| asc_of(a).is_some_and(|s| s.effects.borrow().values().any(|e| e.spec.cls == n!("GE_TrueDamage19_ActivateLossSide_C")));
    if aw.traits.actors.borrow().values().any(side) {
        army.set(n!("@loss_side"), Value::Bool(true));
    }
}

/// The source's base values on the copy.
fn bases(w: &World, src: &ObjRef, copy: &ObjRef, but: &[Name]) {
    let (Some(from), Some(to)) = (asc_of(src), asc_of(copy)) else { return };
    let all: Vec<(Name, [f64; 2])> = from.attrs.borrow().iter().map(|(k, v)| (*k, *v)).collect();
    for (k, v) in all.into_iter().filter(|x| !but.contains(&x.0)) {
        if !to.has_attr(k) {
            to.init_attr(k, v[0], None);
        } else if to.base(k) != v[0] {
            to.set_base(w, k, v[0]);
        }
    }
}

/// The actors of a world that others were made by or name, with their copies in the fight's; one that has none stands beside the
/// fight as it is (its numbers and tags alone: a unit on the bench, one that is gone).
struct Others<'a> {
    w: &'a World,
    known: std::collections::HashMap<usize, ObjRef>,
    /// the active effects' and the registered target effects' handles
    effects: std::collections::HashMap<i64, i64>,
    twins: Vec<(Rc<asc::Eff>, Rc<asc::Eff>)>,
    registered: std::collections::HashMap<i64, i64>,
}

/// The stand-ins of a fight's world, held by it.
#[derive(Default)]
struct StandIns(std::cell::RefCell<Vec<ObjRef>>);

impl Others<'_> {
    /// A spec as it is, by the copy of its giver.
    fn spec(&self, s: &Rc<asc::SpecN>, by: &ObjRef) -> Rc<asc::SpecN> {
        let giver = asc_of(by).unwrap();
        let spec = if s.cls == n!("GameplayEffect") { asc::SpecN::with_defn(s.cls, s.defn.clone(), s.level.get(), Some(giver), None) } else { giver.make_spec(self.w, s.cls, s.level.get(), None) };
        spec.stacks.set(s.stacks.get());
        *spec.set_by_caller.borrow_mut() = s.set_by_caller.borrow().clone();
        *spec.dynamic_tags.borrow_mut() = s.dynamic_tags.borrow().clone();
        *spec.dynamic_granted.borrow_mut() = s.dynamic_granted.borrow().clone();
        spec
    }

    /// A script's value as the copy's script would have it; None: it holds something of the match's world that the fight's has
    /// not (a task, a subsystem, somebody else's actor), or a handle of what did not come over.
    fn value(&self, v: &Value) -> Option<Value> {
        Some(match v {
            Value::None | Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::Str(_) | Value::Class(_) | Value::Soft(_) | Value::Field(..) | Value::Func(..) => v.clone(),
            Value::Obj(o) => match self.known.get(&(Rc::as_ptr(o) as usize)) {
                Some(x) => Value::Obj(x.clone()),
                None if o.path.is_some() && actor_ext(o).is_none() => v.clone(),
                None => return None,
            },
            Value::Struct(s) => {
                let s = s.borrow();
                if let Some(h) = s.get(&n!("TargetEffectId")).map(|x| x.i()).filter(|h| *h != 0) {
                    let mut c = s.clone();
                    c.insert(n!("TargetEffectId"), Value::Int(*self.registered.get(&h)?));
                    return Some(Value::new_struct(c));
                }
                if let Some(h) = s.get(&n!("Handle")).map(|x| x.i()).filter(|h| *h > 0) {
                    let mut c = s.clone();
                    c.insert(n!("Handle"), Value::Int(*self.effects.get(&h)?));
                    return Some(Value::new_struct(c));
                }
                let mut c = IndexMap::default();
                for (k, v) in s.iter() {
                    c.insert(*k, self.value(v)?);
                }
                Value::new_struct(c)
            }
            Value::List(l) => Value::new_list(l.borrow().iter().map(|x| self.value(x)).collect::<Option<Vec<_>>>()?),
            _ => return None,
        })
    }

    fn of(&mut self, o: &ObjRef) -> ObjRef {
        if let Some(x) = self.known.get(&(Rc::as_ptr(o) as usize)) {
            return x.clone();
        }
        let e = actor_ext(o).unwrap();
        let a = e.actor().unwrap();
        let x = asc::ActorN::new(self.w, o.cls, Name::new(&format!("{} beside", a.key)));
        let xe = x.ext_ref().unwrap();
        let xa = xe.actor().unwrap();
        *xa.data.borrow_mut() = a.data.borrow().clone();
        (xa.star.set(a.star.get()), xa.left.set(true), xa.coord.set(None));
        for (k, v) in a.asc.attrs.borrow().iter() {
            xa.asc.init_attr(*k, v[0], Some(v[1]));
        }
        for (k, v) in a.asc.tags.count.borrow().iter() {
            xa.asc.tags.add(self.w, *k, *v);
        }
        self.w.part::<StandIns>("stand-ins").0.borrow_mut().push(x.clone());
        self.known.insert(Rc::as_ptr(o) as usize, x.clone());
        x
    }
}

fn lasting(s: &Rc<asc::AscN>) -> Vec<Rc<asc::Eff>> {
    s.effects.borrow().values().filter(|e| !e.removed.get() && e.parent.borrow().is_none()).cloned().collect()
}

/// What an effect is, apart from who gave it: its class, or, for one put together as the match runs (class GameplayEffect), what it
/// changes and the items it gives.
fn kind(e: &asc::Eff) -> Name {
    if e.spec.cls != n!("GameplayEffect") {
        return e.spec.cls;
    }
    let mut t = String::from("GameplayEffect");
    for m in asc::modifiers(&e.spec.defn).iter() {
        let size = m.get(n!("ModifierMagnitude"));
        let number = size.get(n!("ScalableFloatMagnitude")).get(n!("Value"));
        t += &format!(" {}:{}:{}:{}", asc::attr_name(&m.get(n!("Attribute"))).unwrap_or(n!("none")), m.get(n!("ModifierOp")).i(), size.get(n!("MagnitudeCalculationType")).i(), plain(&number).unwrap_or_default());
    }
    for d in items_given(e) {
        t += &format!(" item {d}");
    }
    Name::new(&t)
}

/// The items an effect gives (Thief's Gloves' pair).
fn items_given(e: &asc::Eff) -> Vec<Name> {
    let own = e.spec.comps();
    let datas = own.iter().filter(|c| c.cls == n!("TFTItemEffectComponent")).flat_map(|c| c.get_n(n!("ItemDatas")).items());
    datas.map(|d| d.as_obj().map(|o| o.name).or(d.class_name()).unwrap_or(n!("none"))).collect()
}

fn given_by(e: &asc::Eff) -> Option<ObjRef> {
    e.spec.source.as_ref().and_then(|s| s.owner.upgrade()).filter(|o| actor_ext(o).is_some())
}

/// The items a unit was given by an effect are the match's, not a new draw's (Thief's Gloves): before anything asks what it holds.
pub fn belongings(w: &World, units: &[(ObjRef, ObjRef)]) {
    for (src, copy) in units {
        let (Some(a), Some(b)) = (asc_of(src), asc_of(copy)) else { continue };
        let gives = |s: &Rc<asc::AscN>| -> Vec<Rc<asc::Eff>> { lasting(s).into_iter().filter(|e| !items_given(e).is_empty()).collect() };
        let (theirs, mut mine) = (gives(&a), gives(&b));
        let missing: Vec<_> = theirs.into_iter().filter(|e| match mine.iter().position(|x| kind(x) == kind(e)) {
            Some(k) => { mine.remove(k); false }
            None => true,
        }).collect();
        for x in mine {
            b.remove_effect(w, x.handle, 0);
        }
        for e in missing {
            // its giver: the unit's own item of that data, else the unit
            let by = given_by(&e).and_then(|g| crate::items::items_of(&Value::Obj(copy.clone())).into_iter().find(|i| data_name(i) == data_name(&g))).unwrap_or_else(|| copy.clone());
            let spec = asc::SpecN::with_defn(e.spec.cls, e.spec.defn.clone(), e.spec.level.get(), asc_of(&by), None);
            asc::apply_spec(w, &spec, Some(&b));
        }
    }
}

/// The tags an actor has of its own, not by an effect in force.
fn loose(s: &Rc<asc::AscN>) -> IndexMap<Name, i64> {
    let mut out = s.tags.count.borrow().clone();
    for e in s.effects.borrow().values() {
        for t in e.tags.borrow().iter() {
            *out.entry(*t).or_insert(0) -= 1;
        }
    }
    out
}

/// What the match's actors have become, on their copies, whose traits, augments and items stand already: base values, the target
/// effects their scripts registered, the effects they carry with their stacks and what is left of their time, tags, abilities given
/// to them and every ability's level, and what each ability's script keeps in its variables (the handles in them made the copies').
pub fn over(from: &World, w: &World, pairs: &[Pair]) {
    let mut others = Others { w, known: pairs.iter().map(|p| (Rc::as_ptr(&p.src) as usize, p.copy.clone())).collect(), effects: Default::default(), twins: Vec::new(), registered: Default::default() };
    for p in pairs {
        let but: &[Name] = match p.what {
            "unit" => &[n!("Health"), n!("Mana"), n!("StoredHealth"), n!("Shield"), n!("Level")],
            "trait" => &[n!("Level")],
            _ => &[],
        };
        bases(w, &p.src, &p.copy, but);
        let (Some(a), Some(b)) = (asc_of(&p.src), asc_of(&p.copy)) else { continue };
        for (s, t) in both(&a, &b) {
            // (a run the making began and the match's has ended: Kraken's Fury begins it with each fight)
            if s.active_count.get() == 0 && t.active_count.get() > 0 {
                let on: Vec<ObjRef> = t.instances.borrow().clone();
                on.iter().filter(|i| asc::ability_of(i).is_some_and(|a| a.active.get())).for_each(|i| b.end_ability(w, i, true));
            }
            if s.level.get() != t.level.get() {
                b.set_ability_level(w, &t, s.level.get());
            }
        }
    }
    let by_data: std::collections::HashSet<i64> =
        pairs.iter().filter(|p| p.what == "army").filter_map(|p| crate::traits::kept_of(from, &p.src)).flat_map(|k| k.of_data()).collect();
    let own_data: std::collections::HashSet<i64> =
        pairs.iter().filter(|p| p.what == "army").filter_map(|p| crate::traits::kept_of(w, &p.copy)).flat_map(|k| k.of_data()).collect();
    let run = w.part::<HasRun>("has run");
    for p in pairs {
        if let (Some(a), Some(b)) = (asc_of(&p.src), asc_of(&p.copy)) {
            let over: Vec<Name> = a.specs.borrow().iter().filter(|s| !waits(from, s)).map(|s| s.cls).collect();
            run.0.borrow_mut().insert(Rc::as_ptr(&b) as usize, over);
        }
    }
    w.carrying.set(true);
    register(from, w, pairs, &mut others, &by_data, &own_data, false);
    let by_rule = crate::target_effects::all_on(from);
    for p in pairs {
        let (Some(a), Some(b)) = (asc_of(&p.src), asc_of(&p.copy)) else { continue };
        let mut seen: Vec<(Name, usize)> = Vec::new();
        let mut held: Vec<i64> = Vec::new();
        let own: Vec<Rc<asc::Eff>> = lasting(&b);
        for e in lasting(&a) {
            let Some(by) = given_by(&e) else { continue };
            let by = others.of(&by);
            let giver = asc_of(&by).unwrap();
            let what = (kind(&e), Rc::as_ptr(&by) as usize);
            seen.push(what);
            let k = seen.iter().filter(|x| **x == what).count() - 1;
            let same = lasting(&b).into_iter().filter(|x| kind(x) == what.0 && x.spec.source.as_ref().is_some_and(|s| Rc::ptr_eq(s, &giver))).nth(k);
            let handle = match same {
                Some(x) => {
                    if x.stacks.get() != e.stacks.get() {
                        asc::set_stacks(w, &x, e.stacks.get());
                    }
                    if x.spec.level.get() != e.spec.level.get() {
                        asc::set_effect_level(w, &x, e.spec.level.get() as i64);
                    }
                    if *x.spec.set_by_caller.borrow() != *e.spec.set_by_caller.borrow() {
                        *x.spec.set_by_caller.borrow_mut() = e.spec.set_by_caller.borrow().clone(); // (its magnitudes: take_sizes)
                    }
                    x.handle
                }
                // (an enemy's, which stands there by a rule of his: his own copy's rule puts it on)
                None if by_rule.contains(&e.handle) => continue,
                None => {
                    let spec = others.spec(&e.spec, &by);
                    spec.stacks.set(e.stacks.get());
                    if e.duration.get() > 0.0 {
                        spec.duration.set(Some((e.start.get() + e.duration.get() - from.now.get()).max(0.001)));
                    }
                    asc::apply_spec(w, &spec, Some(&b))
                }
            };
            others.effects.insert(e.handle, handle);
            let got = b.effects.borrow().get(&handle).cloned();
            others.twins.extend(got.map(|x| (e.clone(), x)));
            held.push(handle);
        }
        // what the making of the copy gave it and the match's actor has no more
        let ruled = crate::target_effects::all_on(w);
        for x in own.iter().filter(|x| !held.contains(&x.handle) && !ruled.contains(&x.handle) && !x.removed.get()) {
            b.remove_effect(w, x.handle, 0);
        }
    }
    register(from, w, pairs, &mut others, &by_data, &own_data, true);
    for p in pairs {
        let (Some(a), Some(b)) = (asc_of(&p.src), asc_of(&p.copy)) else { continue };
        let (theirs, mine) = (loose(&a), loose(&b));
        for (t, n) in &theirs {
            let by = n - mine.get(t).copied().unwrap_or(0);
            if by > 0 && !of_the_moment(*t) {
                b.tags.add(w, *t, by);
            }
        }
        for (t, n) in &mine {
            let by = n - theirs.get(t).copied().unwrap_or(0).max(0);
            if by > 0 && !of_the_moment(*t) {
                b.tags.remove(w, *t, by);
            }
        }
        let have: Vec<Name> = b.specs.borrow().iter().map(|s| s.cls).collect();
        let theirs: Vec<Rc<asc::AbilitySpec>> = a.specs.borrow().clone();
        // (a player's army has what the shop, the quests and the loot do for it in the planning: no fight's)
        for s in theirs.iter().filter(|s| p.what != "army" && !have.contains(&s.cls) && s.config.is_none()) {
            let source = s.source.as_ref().map(|o| if actor_ext(o).is_some() { others.of(o) } else { o.clone() });
            if let Some(got) = b.give_ability(w, s.cls, s.level.get(), Some(s.params.clone()), source) {
                *got.set_by_caller.borrow_mut() = s.set_by_caller.borrow().clone();
                if s.active_count.get() > 0 && got.active_count.get() == 0 {
                    b.try_activate(w, &got, None);
                }
            }
        }
    }
    for p in pairs {
        let (Some(a), Some(b)) = (asc_of(&p.src), asc_of(&p.copy)) else { continue };
        for (s, t) in both(&a, &b) {
            let (x, y) = (s.instances.borrow().clone(), t.instances.borrow().clone());
            for (x, y) in x.iter().zip(&y) {
                others.known.insert(Rc::as_ptr(x) as usize, y.clone());
            }
            for (x, y) in x.iter().zip(&y) {
                let vars: Vec<(Name, Value)> = x.props().iter().map(|(k, v)| (*k, v.clone())).collect();
                for (k, v) in vars.into_iter().filter(|x| !x.0.as_str().starts_with('@')) {
                    if let Some(v) = others.value(&v) {
                        y.set(k, v);
                    }
                }
                // one that has done all it does and was not ended stands so
                if let (Some(i), Some(j)) = (asc::ability_of(x), asc::ability_of(y)) {
                    if i.active.get() && !j.active.get() && t.active_count.get() == 0 && !waits(from, &s) {
                        j.active.set(true);
                        t.active_count.set(1);
                    }
                }
            }
        }
    }
    // (twice: a number put right may have another worked out anew)
    for _ in 0..2 {
        for (e, x) in &others.twins {
            asc::take_sizes(w, e, x);
        }
    }
    let step = 1.0 / 30.0;
    let ahead = (w.arrival_length / step).round() * step;
    for (e, x) in &others.twins {
        asc::take_period(w, from, e, x, ahead);
    }
    for p in pairs.iter().filter(|p| p.what == "trait") {
        if let Some(army) = crate::natives_board::army_of(w, &p.copy) {
            crate::traits::has_its_abilities(w, &army, &p.copy);
        }
    }
    w.carrying.set(false);
    run.0.borrow_mut().clear();
}

/// A unit of the match and its copy, what the match's board gives it that its actor there has not yet: another hex of its own half
/// (a placement tried), another star level.
pub struct Changed {
    pub copy: ObjRef,
    pub hex: Option<(i32, i32)>,
    pub star: Option<i64>,
    /// it comes from the bench onto `hex`, or goes to the bench
    pub bench: Option<Bench>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Bench {
    From,
    To,
}

/// The copies stand as their originals do; now the changes, made as the match's world would make them in the planning: the stars
/// first (a star-up's survivor keeps its actor and all it gathered, charms_match.rs star_up_merge), then the moves: every moved unit
/// leaves its hex, and one after the other takes its new one, the location told and the army refreshed (units_changed). So whatever
/// hangs on a hex, a row or a neighbour looks again by its own rules, those that may only in the planning too. Who goes to the bench
/// goes before, who comes from it comes with the moves: the board's change is told, and the traits are counted by it.
pub fn changes(w: &World, board: &Rc<crate::world::Board>, side: i64, army: &ObjRef, changed: &[Changed]) {
    for (u, star) in changed.iter().filter_map(|c| Some((&c.copy, c.star?))) {
        let up = star > crate::units::star_now(u);
        let told = [Value::Obj(army.clone()), Value::Obj(u.clone()), Value::new_list(Vec::new())];
        if up {
            crate::army_events::broadcast(w, crate::army_events::PRE_STAR_UP, &told);
        }
        u.ext_ref().unwrap().actor().unwrap().star.set(star);
        asc_of(u).unwrap().set_base(w, n!("Level"), star as f64);
        if up {
            crate::army_events::broadcast(w, crate::army_events::STAR_UP, &told); // (a trait that counts them hears it)
        }
    }
    let moved: Vec<(&ObjRef, (i32, i32))> = changed.iter().filter_map(|c| Some((&c.copy, c.hex?))).collect();
    let goes: Vec<&ObjRef> = changed.iter().filter(|c| c.bench == Some(Bench::To)).map(|c| &c.copy).collect();
    if moved.is_empty() && goes.is_empty() {
        return;
    }
    let (on, off, me) = (Value::Int(crate::natives_board::BOARD), Value::Int(crate::natives_board::BENCH), Value::Obj(army.clone()));
    use crate::army_events as AE;
    let (phase, began) = (w.phase.get(), w.phase_start.get());
    w.set_phase_quiet(crate::charms_match::PLANNING);
    let home = w.part::<crate::natives_board::AtHome>("at home");
    let own_rows = w.part::<crate::natives_board::OwnRows>("own rows");
    home.0.set(Some(side));
    own_rows.0.set(side == 1);
    for (k, u) in goes.into_iter().enumerate() {
        let e = u.ext_ref().unwrap();
        let a = e.actor().unwrap();
        a.set_coord(w, None);
        a.left.set(true);
        board.units.borrow_mut().retain(|x| !Rc::ptr_eq(x, u));
        *a.board.borrow_mut() = None;
        crate::natives_board::seat_on_bench(w, u, board.arena.get(), side == 0, k as i32);
        AE::broadcast(w, AE::BOARD_CHANGED, &[me.clone(), Value::None, Value::None, Value::Obj(u.clone())]);
        AE::broadcast(w, AE::LOCATION_CHANGED, &[me.clone(), Value::Obj(u.clone()), on.clone(), off.clone()]);
        w.refresh_army(army);
        crate::units::set_army_location(w, u, crate::natives_board::BENCH);
    }
    for (u, _) in &moved {
        u.ext_ref().unwrap().actor().unwrap().set_coord(w, None);
    }
    for (u, c) in &moved {
        let comes = changed.iter().any(|x| Rc::ptr_eq(&x.copy, u) && x.bench == Some(Bench::From));
        let e = u.ext_ref().unwrap();
        let a = e.actor().unwrap();
        let here = if side == 1 { (7 - c.0, 6 - c.1) } else { *c };
        a.home_slot.set((c.0 * w.grid.cols + c.1) as i64);
        a.pos.set(w.centre(here));
        if comes {
            *a.board.borrow_mut() = Some(Rc::downgrade(board));
            a.left.set(false);
            a.pos_z.set(0.0);
            u.props_mut().shift_remove(&n!("@bench_seat"));
            a.list_index.set(board.units.borrow().len());
            board.units.borrow_mut().push((*u).clone());
        }
        crate::natives_tft::grid_placed(w, u, a.pos.get());
        a.shown.set(Some(here));
        a.set_coord(w, Some(here));
        crate::world::face_the_fight(w, u);
        if comes {
            AE::broadcast(w, AE::BOARD_CHANGED, &[me.clone(), Value::Obj((*u).clone()), Value::Bool(false), Value::None]);
        }
        AE::broadcast(w, AE::LOCATION_CHANGED, &[me.clone(), Value::Obj((*u).clone()), if comes { off.clone() } else { on.clone() }, on.clone()]);
        w.refresh_army(army);
        crate::units::set_army_location(w, u, crate::natives_board::BOARD);
    }
    own_rows.0.set(false);
    home.0.set(None);
    w.set_phase_quiet(phase);
    w.phase_start.set(began);
}

/// By ability system: the abilities whose run is over in the match (HasRun): the copy does not start them again.
#[derive(Default)]
struct HasRun(std::cell::RefCell<std::collections::HashMap<usize, Vec<Name>>>);

pub fn has_run(w: &World, s: &Rc<asc::AscN>, cls: Name) -> bool {
    w.part::<HasRun>("has run").0.borrow().get(&(Rc::as_ptr(s) as usize)).is_some_and(|l| l.contains(&cls))
}

/// Does a run of the ability wait for something still (a task, a delay)? One that does not has done all it does, ended or not.
fn waits(w: &World, s: &asc::AbilitySpec) -> bool {
    s.instances.borrow().iter().any(|i| asc::ability_of(i).is_some_and(|a| a.active.get() && (!a.tasks.borrow().is_empty() || w.latents.borrow().waits_for(i))))
}

/// The target effects the match's actors have registered, on their copies, standing on whom they stand on there. `last`: the counts
/// are final, and what a trait's data registered and the copy's trait has not is registered too.
fn register(from: &World, w: &World, pairs: &[Pair], others: &mut Others, by_data: &std::collections::HashSet<i64>, own_data: &std::collections::HashSet<i64>, last: bool) {
    for p in pairs {
        let mut mine = crate::target_effects::by_source(w, &p.copy);
        for te in crate::target_effects::by_source(from, &p.src) {
            let Some(owner) = te.owner.as_obj().and_then(|o| others.known.get(&(Rc::as_ptr(o) as usize)).cloned()) else { continue };
            let id = match mine.iter().position(|x| x.spec.cls == te.spec.cls && x.owner.as_obj().is_some_and(|o| Rc::ptr_eq(o, &owner))) {
                Some(k) => mine.remove(k).id,
                None if by_data.contains(&te.id) && !last => continue,
                None => {
                    let spec = others.spec(&te.spec, &p.copy);
                    let (owner, source) = (Value::Obj(owner), Value::Obj(p.copy.clone()));
                    crate::target_effects::register(w, &owner, &source, &Value::new_list(te.rules.clone()), Some(spec), te.level_type, te.effect_level.clone(), te.events, te.no_auto, te.rule.clone())
                }
            };
            others.registered.insert(te.id, id);
            // (on its own side: the match's armies may stand at home, where no enemy is)
            let own = |o: &ObjRef| pairs.iter().any(|x| x.side == p.side && Rc::ptr_eq(&x.copy, o));
            let on: Vec<ObjRef> = te.on.borrow().iter().filter_map(|(t, _)| others.known.get(&(Rc::as_ptr(t) as usize)).cloned()).filter(|t| own(t)).collect();
            crate::target_effects::stand_as(w, id, &on, &own);
        }
        for te in mine.iter().filter(|te| !last && !own_data.contains(&te.id)) {
            crate::target_effects::remove(w, te.id);
        }
    }
}

/// The abilities two systems both have, each with its like.
fn both(a: &Rc<asc::AscN>, b: &Rc<asc::AscN>) -> Vec<(Rc<asc::AbilitySpec>, Rc<asc::AbilitySpec>)> {
    let mut left: Vec<_> = b.specs.borrow().clone();
    a.specs.borrow().iter().filter_map(|s| left.iter().position(|t| t.cls == s.cls).map(|k| (s.clone(), left.remove(k)))).collect()
}

/// A tag that says where an actor is or what it does just now: the fight's own to give.
fn of_the_moment(t: Name) -> bool {
    let t = t.as_str();
    ["Combat.", "Army.Actor.Location", "Damage.Status", "Actor.Location"].iter().any(|x| t.starts_with(x))
}
