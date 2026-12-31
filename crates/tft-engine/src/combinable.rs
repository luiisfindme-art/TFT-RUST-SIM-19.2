//! TFTCombinableEffectComponent: the merge of an effect's copies at a star-up.
//!
//! For each infinite effect definition with the component that the survivor or a used copy holds:
//! - the values: the survivor's stack count and level when it has the effect or bTreatMissingGameplayEffectsAsZero is
//! set (0 and 0 when it has none); each copy's when it has the effect, else 0 and 0 only with
//! bTreatMissingGameplayEffectsAsZero;
//! - the stack count: StackCountOperation over the stack values (0 the largest, 1 the smallest, 2 the sum, any other
//! the first), rounded (floor of x + 0.5). Below 1: the survivor's effect is removed with every stack. Else, when the
//! survivor has none: a copy of the first copy's effect is applied to it;
//! - the level: LevelOperation over the level values, rounded.
//!
//! Set 19's users: the 8 GE_IonicSpark19_*ConsumableEffect_C (sum, largest level, missing as zero) and
//! GE_Illaoi19_BlingedOut_C (largest, largest, missing as zero).
//!
//! A starred-up survivor keeps its actor (charms_match.rs units_changed): its own effect is changed in place; a
//! survivor made anew gets the merge applied from the old effects. The component's SetByCaller rules are left out: no
//! effect with the component has one.

use std::rc::Rc;

use crate::asc::{self, asc_of, Eff};
use crate::n;
use crate::value::{Name, ObjRef};
use crate::world::World;

/// The combine operation over the values (none: 0).
pub fn combine(op: i64, values: &[f64]) -> f64 {
    let Some(&first) = values.first() else { return 0.0 };
    match op {
        2 => values.iter().map(|v| *v as f32).sum::<f32>() as f64,
        1 => values.iter().copied().fold(first, f64::min),
        0 => values.iter().copied().fold(first, f64::max),
        _ => first,
    }
}

/// The rounding of a combined value (floor of x + 0.5, in f32).
fn rounded(x: f64) -> i64 {
    ((x as f32) + 0.5).floor() as i64
}

fn combinable(eff: &Eff) -> Option<ObjRef> {
    if eff.removed.get() || asc::fnum(&eff.spec.defn, n!("DurationPolicy"), 0.0) as i64 != 1 {
        return None;
    }
    eff.spec.comps().iter().find(|c| c.cls == n!("TFTCombinableEffectComponent")).cloned()
}

fn first_of(u: &ObjRef, cls: Name) -> Option<Rc<Eff>> {
    let s = asc_of(u)?;
    let e = s.effects.borrow().values().find(|e| !e.removed.get() && e.spec.cls == cls).cloned();
    e
}

/// The merge of a star-up: `survivor` the staying unit's actor before the star-up, `copies` the used-up units'
/// actors, `target` the actor the star-up leaves (the engine's remade one). Returns the definitions applied.
pub fn merge(w: &World, survivor: Option<&ObjRef>, copies: &[ObjRef], target: &ObjRef) -> Vec<Name> {
    let Some(target_asc) = asc_of(target) else { return Vec::new() };
    // the definitions, the survivor's first, then the copies' (each once)
    let mut defs: Vec<(Name, ObjRef)> = Vec::new();
    for u in survivor.into_iter().chain(copies.iter()) {
        let Some(s) = asc_of(u) else { continue };
        let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for e in effs {
            if let Some(c) = combinable(&e) {
                if !defs.iter().any(|(d, _)| *d == e.spec.cls) {
                    defs.push((e.spec.cls, c));
                }
            }
        }
    }
    let mut applied = Vec::new();
    for (cls, comp) in defs {
        let treat = comp.get_n(n!("bTreatMissingGameplayEffectsAsZero")).truthy();
        let (op_stack, op_level) = (comp.get_n(n!("StackCountOperation")).i(), comp.get_n(n!("LevelOperation")).i());
        let own = survivor.and_then(|s| first_of(s, cls));
        let (mut stacks, mut levels) = (Vec::new(), Vec::new());
        if treat || own.is_some() {
            stacks.push(own.as_ref().map_or(0.0, |e| e.stacks.get() as f64));
            levels.push(own.as_ref().map_or(0.0, |e| e.spec.level.get()));
        }
        let mut template = own.clone();
        for c in copies {
            match first_of(c, cls) {
                Some(e) => {
                    stacks.push(e.stacks.get() as f64);
                    levels.push(e.spec.level.get());
                    if template.is_none() {
                        template = Some(e);
                    }
                }
                None if treat => {
                    stacks.push(0.0);
                    levels.push(0.0);
                }
                None => {}
            }
        }
        let n = rounded(combine(op_stack, &stacks));
        let level = rounded(combine(op_level, &levels)) as f64;
        // the survivor kept as the target (units_changed keeps a starred-up survivor's actor): its own effect is
        // changed in place: below 1 removed with every stack; else the stack count and the level set when they differ
        if let (Some(e), Some(s)) = (own.as_ref(), survivor) {
            if Rc::ptr_eq(s, target) {
                if n < 1 {
                    target_asc.remove_effect(w, e.handle, -1);
                } else {
                    let mut changed = false;
                    if e.stacks.get() != n {
                        e.stacks.set(n);
                        changed = true;
                    }
                    if e.spec.level.get() != level {
                        e.spec.level.set(level);
                        changed = true;
                    }
                    if changed {
                        target_asc.world_update_effect(w, e);
                        asc::restack_components(w, e);
                    }
                }
                applied.push(cls);
                continue;
            }
        }
        let Some(t) = template else { continue };
        if n < 1 {
            continue;
        }
        let spec = t.spec.a_copy();
        spec.stacks.set(n);
        spec.level.set(level);
        asc::apply_spec(w, &spec, Some(&target_asc));
        applied.push(cls);
    }
    applied
}
