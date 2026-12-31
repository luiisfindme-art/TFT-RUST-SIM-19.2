//! What a TFTArmyData gives the units it lists: each entry of Actors is made and added to the army, then its AttributeModifiers
//! go on it as ONE instant effect at level 1, before its effects and items (no army lists any). The monsters' armies hold their
//! numbers there: round 2-7's big wolf (Level 2, HealthMax + 750, AttackDamage + 0.95), the big raptor's + 800, the dragons'
//! levels, every Scuttle Party army's health. The entries are found in the image by the army's path and the entry's place in
//! the list (the rules file's pve_armies names the same list: Actor, Location, Slot).

use crate::asc::{asc_of, attr_name, scalable};
use crate::fx::IndexMap;
use crate::n;
use crate::value::*;
use crate::world::World;

/// The AttributeModifiers of the army data's `index`-th unit onto its actor. Each modifier in its list's order changes the
/// attribute's base (an instant effect's execution): ModifierOp 0 adds, 1 and 6 multiply, 2 divides, 3 overrides. Level is then
/// held to the data's LevelMax (Dragon + 3 to 3, Scuttle boss + 4 to 2) and the health is full again.
pub fn apply_overrides(w: &World, army: &str, index: usize, u: &ObjRef) {
    let Some(entry) = w.image.object_str(army).and_then(|d| d.get_n(n!("Actors")).items().into_iter().nth(index)) else { return };
    let mods = entry.get(n!("AttributeModifiers")).items();
    let (Some(s), false) = (asc_of(u), mods.is_empty()) else { return };
    let mut new: IndexMap<Name, f64> = IndexMap::default();
    for m in &mods {
        let Some(attr) = attr_name(&m.get(n!("Attribute"))) else { continue };
        let v = scalable(w, &m.get(n!("ModifierMagnitude")).get(n!("ScalableFloatMagnitude")), 1.0);
        let base = new.get(&attr).copied().unwrap_or_else(|| s.base(attr));
        let to = match m.get(n!("ModifierOp")).i() {
            0 => base + v,
            1 | 6 => base * v,
            2 if v != 0.0 => base / v,
            3 => v,
            _ => base,
        };
        new.insert(attr, f32r(to));
    }
    for (attr, mut v) in new {
        if attr == n!("Level") {
            v = v.clamp(0.0, s.value_or(n!("LevelMax"), v));
            let e = u.ext_ref();
            if let Some(a) = e.as_ref().and_then(|e| e.actor()) {
                a.star.set(v as i64);
            }
        }
        s.set_base(w, attr, v);
    }
    s.set_base(w, n!("Health"), s.value(n!("HealthMax")));
}
