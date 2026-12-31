//! Natives the rest of the augments ask: the trait table and the traits a data object grants, the "actor data has trait"
//! table filter, the scripts' own custom table filter, the content an army was given by an instigator, an actor's
//! children by their data's class, a trait's tags, two tag containers equal. Registered after shop_events (natives.rs).

use std::rc::Rc;

use crate::asc::actor_ext;
use crate::n;
use crate::py::*;
use crate::tables::{context_component, loaded};
use crate::value::*;
use crate::world::World;

pub static TRAITS_TABLE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Shared/DataTables/DA_18_TraitsTable.DA_18_TraitsTable"));
const CONTENT_GRANTS: &str = "@content_grants"; // an army's records of content given

/// A live object; an actor that is going away is not.
fn usable(v: &Value) -> bool {
    match v {
        Value::Obj(o) => !actor_ext(o).map_or(false, |e| e.actor().unwrap().destroyed.get()),
        _ => false,
    }
}

// ---------------------------------------------------------------- traits
/// The first TFTTraitEffectComponent of the effect class's default object's GEComponents.
fn trait_component_of_effect(w: &World, cls: Name) -> Option<ObjRef> {
    let comps = w.image.class_defaults(cls).get(&n!("GEComponents")).cloned().unwrap_or(Value::None);
    comps.items().into_iter().find_map(|c| match c {
        Value::Obj(o) if w.image.is_a_str(o.cls, "TFTTraitEffectComponent") => Some(o),
        _ => None,
    })
}

/// One part of a magnitude struct onto what the parts before it made.
fn part_op(op: i64, acc: f64, v: f64) -> f64 {
    match op {
        3 => v,
        0 | 7 => f32r(acc + v),
        1 | 6 => f32r(acc * v),
        2 => {
            if v.abs() > 1e-8 {
                f32r(acc / v)
            } else {
                acc
            }
        }
        4 => {
            if acc < v {
                acc
            } else {
                v
            }
        }
        5 => {
            if v < acc {
                acc
            } else {
                v
            }
        }
        _ => acc,
    }
}

/// The Contribution's parts by their operations, from 0, rounded half up: each is worked out with a bare effect spec, whose
/// level is -1, so a curve gives its first value; a part that needs a real one (KDA's star level: a captured attribute) is
/// passed over. An emblem's one part: 1.0 x its row EmblemTraitContribution.
fn contribution_amount(w: &World, comp: &ObjRef) -> i64 {
    let mut acc = 0.0f64;
    for p in comp.get_n(n!("Contribution")).get(n!("Calculation")).items() {
        let m = p.get(n!("Value"));
        if m.get(n!("MagnitudeCalculationType")).i() == 0 {
            acc = part_op(p.get(n!("Operation")).i(), acc, crate::asc::scalable(w, &m.get(n!("ScalableFloatMagnitude")), -1.0));
        }
    }
    f32r(acc + 0.5).floor() as i64
}

/// The entries of a data object's trait component.
fn contributions_of(w: &World, data: &ObjRef) -> Vec<Value> {
    // as the world's match has it (the drawn Collab group)
    let c = crate::variation::of(w).component(data, n!("TraitComponent"));
    c.get(n!("ContributionEntries")).items().into_iter().filter(|e| matches!(e, Value::Struct(_))).collect()
}

/// The data's trait component has an entry of the trait.
pub fn data_has_trait(w: &World, data: &ObjRef, trait_: &Value) -> bool {
    let Some(t) = loaded(w, trait_) else { return false };
    contributions_of(w, data).iter().any(|e| loaded(w, &e.get(n!("TraitData"))).map_or(false, |x| Rc::ptr_eq(&x, &t)))
}

/// IncludeRow of TFTActorDataHasTraitDataTableFilter.
fn actor_data_has_trait_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    if !w.image.is_a_str(data.cls, "TFTActorData") {
        return true;
    }
    let passes = |need: Vec<Value>, without: Vec<Value>| {
        if !need.is_empty() && !need.iter().any(|t| data_has_trait(w, data, t)) {
            return false;
        }
        !without.iter().any(|t| data_has_trait(w, data, t))
    };
    if !passes(flt.get_n(n!("IncludeWithAnyMatching")).items(), flt.get_n(n!("ExcludeWithAnyMatching")).items()) {
        return false;
    }
    match context_component(w, ctx, Some(n!("TFTTraitDataContext"))) {
        Some(tc) => passes(tc.get_n(n!("RequiredTraits")).items(), tc.get_n(n!("ExcludedTraits")).items()),
        None => true,
    }
}

// ---------------------------------------------------------------- custom filters
/// TFTCustomDataTableFilter's IncludeRow for a filter a script made.
pub fn custom_rows(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let default = flt.get_n(n!("bDefaultEvaluationResult")).truthy();
    let st = flt.n.borrow().clone();
    let Value::Obj(evaluator) = st.get(n!("evaluator")) else { return default };
    let _ = (ctx, data); // both are there in the engine's picks (a context object, a loaded row's data)
    evaluator.set(n!("bEvaluationResult"), b(default));
    if let (true, Value::Obj(action)) = (st.get(n!("bound")).truthy(), st.get(n!("action"))) {
        let list = action.get_n(n!("OnRowEvaluation"));
        w.fire(&list, &[Value::Obj(ctx.clone()), Value::Obj(data.clone()), Value::Obj(evaluator.clone())]);
    }
    evaluator.get_n(n!("bEvaluationResult")).truthy()
}

/// An action CreateCustomDataTableFilter made is activated: its filter's row delegate is bound; true when the object is
/// such an action (natives_gas.rs asks first).
pub fn custom_filter_activate(_w: &World, o: &ObjRef) -> bool {
    let st = o.n.borrow().clone();
    let Value::Obj(flt) = st.get(n!("custom_filter")) else { return false };
    set_field(&flt.n.borrow(), "bound", b(true));
    true
}

pub fn register(w: &mut World) {
    reg(w, &["TFTTraitSubsystem::GetTraitDataTable"], |w, _, _| w.image.object_str(*TRAITS_TABLE).map(Value::Obj).unwrap_or(Value::None));
    // GetTraitTierForActor: no valid actor -> 0; level = the actor's Level attribute rounded; level > 0 and the actor's data
    // has a TFTTraitTierDataComponent with at least `level` Tiers -> Prestige of Tiers[level - 1]; else 0.
    reg(w, &["TFTTraitSubsystem::GetTraitTierForActor"], |w, _, a| {
        let Value::Obj(o) = arg(a, 0) else { return Value::Int(0) };
        let Some(e) = actor_ext(&o) else { return Value::Int(0) };
        let level = crate::asc::asc_of(&o).map_or(0, |s| (s.value_or(n!("Level"), 0.0) as f32 + 0.5).floor() as i64);
        if level <= 0 {
            return Value::Int(0);
        }
        let Some(d) = e.actor().and_then(|x| x.data.borrow().clone()) else { return Value::Int(0) };
        for c in d.get_n(n!("Components")).items() {
            let Value::Obj(c) = c else { continue };
            if w.image.is_a_str(c.cls, "TFTTraitTierDataComponent") {
                let tiers = c.get_n(n!("Tiers")).items();
                return match tiers.get(level as usize - 1) {
                    Some(t) => Value::Int(t.get(n!("Prestige")).i()),
                    None => Value::Int(0),
                };
            }
        }
        Value::Int(0)
    });
    reg(w, &["TFTTraitSubsystem::GetTraitContributionsGrantedByData"], |w, _, a| {
        let data = arg(a, 0);
        let Value::Obj(d) = &data else { return Value::new_list(Vec::new()) };
        if !usable(&data) || !w.image.is_a_str(d.cls, "TFTItemData") {
            return Value::new_list(Vec::new());
        }
        let holder = d.get(n!("ItemEffectsComponent")).unwrap_or(Value::None);
        let effects = if holder.is_none() { Vec::new() } else { holder.get(n!("ItemEffects")).items() };
        let mut outv = Vec::new();
        for e in effects {
            let Some(cls) = e.get(n!("Effect")).class_name() else { continue };
            if let Some(comp) = trait_component_of_effect(w, cls) {
                outv.push(st(&[("TraitData", comp.get_n(n!("Trait"))), ("ContributionAmount", int(contribution_amount(w, &comp))), ("BenefitAmount", int(0)), ("Visibility", int(0))]));
            }
        }
        Value::new_list(outv)
    });
    // HasTraitTag: a usable TFTTraitData and a tag, the tag one of its TraitTags or their parents (not exact)
    reg(w, &["TFTTraitSubsystem::HasTraitTag"], |w, _, a| {
        let (data, tag) = (arg(a, 0), arg(a, 1));
        let Value::Obj(d) = &data else { return b(false) };
        if !usable(&data) || !w.image.is_a_str(d.cls, "TFTTraitData") || !crate::tags::valid(&tag) {
            return b(false);
        }
        b(crate::tags::has(&crate::tags::names(&d.get_n(n!("TraitTags"))), crate::tags::name_of(&tag), false))
    });
    // two tag containers are equal: the counts differ: no; both empty: yes; else every tag of B exactly among A's (any
    // order). The Reforger asks it.
    reg(w, &["BlueprintGameplayTagLibrary::EqualEqual_GameplayTagContainer"], |_, _, a| {
        let (x, y) = (crate::tags::names(&arg(a, 0)), crate::tags::names(&arg(a, 1)));
        b(x.len() == y.len() && y.iter().all(|t| x.contains(t)))
    });
    reg(w, &["TFTActorDataHasTraitDataTableFilter::MakeTFTActorDataHasTraitDataTableFilter"], |w, _, a| {
        out(a, 3, Value::None);
        if !usable(&arg(a, 0)) {
            return int(1);
        }
        let cls = n!("TFTActorDataHasTraitDataTableFilter");
        let flt = w.make_obj(cls, Name::new(&format!("{}_{}", cls, w.handle())), w.image.class_defaults(cls), None);
        flt.set(n!("IncludeWithAnyMatching"), Value::new_list(arg(a, 1).items()));
        flt.set(n!("ExcludeWithAnyMatching"), Value::new_list(arg(a, 2).items()));
        out(a, 3, Value::Obj(flt));
        int(0)
    });
    crate::tables::add_filter(w, n!("TFTActorDataHasTraitDataTableFilter"), actor_data_has_trait_filter);

    reg(w, &["TFTCustomDataTableFilterAsyncAction::CreateCustomDataTableFilter"], |w, _, a| {
        let (ac, fc, ec) = (n!("TFTCustomDataTableFilterAsyncAction"), n!("TFTCustomDataTableFilter"), n!("TFTCustomDataTableFilterRowEvaluator"));
        let action = w.make_obj(ac, Name::new(&format!("{}_{}", ac, w.handle())), w.image.class_defaults(ac), None);
        let flt = w.make_obj(fc, Name::new(&format!("{}_{}", fc, w.handle())), w.image.class_defaults(fc), None);
        let evaluator = w.make_obj(ec, n!("RowEvaluator"), w.image.class_defaults(ec), None);
        flt.set(n!("bDefaultEvaluationResult"), b(arg(a, 1).truthy()));
        *flt.n.borrow_mut() = st(&[("action", Value::Obj(action.clone())), ("evaluator", Value::Obj(evaluator)), ("bound", b(false))]);
        action.set(n!("CustomFilter"), Value::Obj(flt.clone()));
        *action.n.borrow_mut() = st(&[("custom_filter", Value::Obj(flt.clone()))]);
        out(a, 2, Value::Obj(flt));
        Value::Obj(action)
    });
    reg(w, &["TFTCustomDataTableFilterRowEvaluator::IncludeRow"], |_, c, a| {
        if let Some(o) = &c.obj {
            o.set(n!("bEvaluationResult"), b(arg(a, 0).truthy()));
        }
        Value::None
    });

    reg(w, &["TFTArmySubsystem::TrackContentGrantFromSourceWithInstigator"], |_, _, a| {
        let (army, content, source, instigator) = (arg(a, 0), arg(a, 1), arg(a, 2), arg(a, 3));
        if !usable(&army) || !matches!(content, Value::Obj(_)) {
            return Value::None;
        }
        if !usable(&source) && !usable(&instigator) {
            return Value::None;
        }
        let Value::Obj(army) = army else { return Value::None };
        let rec = st(&[("Content", content), ("Source", source), ("Instigator", instigator)]);
        let had = army.props().get(&n!("@content_grants")).cloned(); // (the borrow ends here: set below takes it)
        match had {
            Some(Value::List(l)) => l.borrow_mut().push(rec),
            _ => army.set(Name::new(CONTENT_GRANTS), Value::new_list(vec![rec])),
        }
        Value::None
    });
    reg(w, &["TFTArmySubsystem::GetContentGrantedByInstigator"], |_, _, a| {
        let (army, instigator) = (arg(a, 0), arg(a, 1));
        if !usable(&army) || !usable(&instigator) {
            return Value::new_list(Vec::new());
        }
        let Value::Obj(army) = army else { return Value::new_list(Vec::new()) };
        let recs = army.props().get(&n!("@content_grants")).cloned().unwrap_or(Value::None).items();
        Value::new_list(recs.iter().filter(|r| is(&r.get(n!("Instigator")), &instigator) && matches!(r.get(n!("Content")), Value::Obj(_))).map(|r| r.get(n!("Content"))).collect())
    });

    // ---------------------------------------------------------------- actors, players
    reg(w, &["TFTActorSubsystem::FindChildrenWithDataClass"], |w, _, a| {
        let name = arg(a, 1).class_name().filter(|c| w.image.is_a_str(*c, "TFTActorData"));
        let recurse = opt(a, 2, b(false)).truthy();
        fn walk(w: &World, x: &ObjRef, name: Option<Name>, recurse: bool, outv: &mut Vec<Value>) {
            for child in crate::natives_board::children_of(w, x) {
                let data = actor_ext(&child).and_then(|e| e.actor().unwrap().data.borrow().clone());
                if let (Some(n), Some(d)) = (name, &data) {
                    if w.image.is_a(d.cls, n) {
                        outv.push(Value::Obj(child.clone()));
                    }
                }
                if recurse {
                    walk(w, &child, name, recurse, outv);
                }
            }
        }
        let mut outv = Vec::new();
        let x = arg(a, 0);
        if let Value::Obj(o) = &x {
            if actor_ext(o).is_some() && usable(&x) {
                walk(w, o, name, recurse, &mut outv);
            }
        }
        Value::new_list(outv)
    });
}
