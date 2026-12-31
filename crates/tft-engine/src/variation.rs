//! The match's variation: at the match's set-up one row is picked from each table of the set data's ActorVariationOverrideTable,
//! in list order, and the components each picked row names (TFTDataComponentOverrideListData.Overrides) are put over the target
//! datas' own, for every player and the whole match. Set 19's three tables: DT_OceanSong19_Variations (the tiers of
//! DA_OceanSong19: which two instruments), DT_Collab19_RandomTraitGroups (5 or 6 champions that have DA_Collab19 besides their
//! own traits), DT_TrueDamage19_PrismaticQuestVariations (the quest of DA_TrueDamage19).
//!
//! The datas themselves are shared by every world of a thread, so a world holds its match's overrides beside them (a part of the
//! world; an actor keeps its world's) and whoever reads one of the three components asks here. An actor's own modifiers win over
//! them, and they win over the data's own component.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::n;
use crate::tables::loaded;
use crate::value::*;
use crate::world::World;

/// The overrides of one world's match.
#[derive(Default)]
pub struct Variation {
    /// (target data's pointer, the field its component stands in): (the data, the component put over it)
    over: RefCell<HashMap<(usize, Name), (ObjRef, ObjRef)>>,
}

/// The world's (none until `draw` or `set`).
pub fn of(w: &World) -> Rc<Variation> {
    w.part::<Variation>("variation")
}

fn key(o: &ObjRef) -> usize {
    Rc::as_ptr(o) as usize
}

fn same(a: &Value, b: &Value) -> bool {
    match (a.as_obj(), b.as_obj()) {
        (Some(x), Some(y)) => Rc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

impl Variation {
    /// The data's component in that field, as this match has it.
    pub fn component(&self, data: &ObjRef, field: Name) -> Value {
        let own = data.get_n(field);
        let over = self.over.borrow();
        if over.is_empty() {
            return own;
        }
        let asset = crate::data_modifiers::asset(data);
        // an actor's data with modifiers in place: a component a modifier put there stands
        if !Rc::ptr_eq(&asset, data) && !same(&own, &asset.get_n(field)) {
            return own;
        }
        over.get(&(key(&asset), field)).map_or(own, |x| Value::Obj(x.1.clone()))
    }

    /// The overrides a row's data lists (a later one of the same component wins).
    fn put(&self, w: &World, list: &ObjRef) {
        for o in list.get_n(n!("Overrides")).items() {
            let Some(target) = loaded(w, &o.get(n!("TargetData"))) else { continue };
            for c in o.get(n!("Components")).items() {
                let Value::Obj(c) = c else { continue };
                let field = target.props().iter().chain(target.defaults().iter()).find(|(k, v)| **k != n!("Components") && v.as_obj().map_or(false, |x| x.cls == c.cls)).map(|(k, _)| *k);
                match field {
                    Some(f) => {
                        self.over.borrow_mut().insert((key(&target), f), (target.clone(), c));
                    }
                    None => w.count_missing(&format!("variation component {} of {}", c.cls, target.name)),
                }
            }
        }
    }
}

/// The variation tables of the set in use (TFTSetData.ActorVariationOverrideTable), in order.
pub fn tables(w: &World) -> Vec<ObjRef> {
    set_datas(w).into_iter().flat_map(|d| d.get_n(n!("ActorVariationOverrideTable")).items()).filter_map(|t| loaded(w, &t)).collect()
}

/// The data of the set in use (TFTSetData)
pub fn set_datas(w: &World) -> Vec<ObjRef> {
    thread_local! {
        static SET: RefCell<HashMap<usize, Vec<Name>>> = RefCell::new(HashMap::new());
    }
    let image = Rc::as_ptr(&w.image) as usize;
    let paths = SET.with(|s| {
        s.borrow_mut()
            .entry(image)
            .or_insert_with(|| w.image.raw_order.iter().copied().filter(|p| w.image.raw[p]["class"].as_str() == Some("TFTSetData") && !p.as_str().starts_with("/Script/")).collect())
            .clone()
    });
    paths.into_iter().filter_map(|p| w.image.object(p)).collect()
}

/// The match-start draws: one weighted pick per table (three numbers of the match's stream in Set 19), put over the datas
/// in this world; the rows' names, in table order, for the match state (Match::variation).
pub fn draw(w: &World) -> Vec<tft_match::Name> {
    let v = of(w);
    v.over.borrow_mut().clear();
    let mut names = Vec::new();
    for t in tables(w) {
        for row in crate::tables::pick_from_table(w, &t, crate::tables::NORMAL, 1, Vec::new(), Vec::new(), Vec::new(), None) {
            let Value::Obj(d) = row else { continue };
            v.put(w, &d);
            names.push(tft_match::Name::new(d.name.as_str()));
        }
    }
    names
}

/// Puts named rows over the datas without a draw, for another world of the same match. A name no table has is left out.
pub fn set(w: &World, names: &[tft_match::Name]) {
    let v = of(w);
    v.over.borrow_mut().clear();
    if names.is_empty() {
        return;
    }
    for t in tables(w) {
        for d in crate::tables::table_datas(w, &t) {
            if names.iter().any(|x| x.as_str() == d.name.as_str()) {
                v.put(w, &d);
            }
        }
    }
}

/// The row whose tiers give this effect (Ocean Song's nine pairs have a music effect each): None when no row or several do.
pub fn row_with_effect(w: &World, effect: &str) -> Option<tft_match::Name> {
    let gives = |d: &ObjRef| {
        d.get_n(n!("Overrides")).items().iter().flat_map(|o| o.get(n!("Components")).items()).any(|c| {
            c.get(n!("Tiers")).items().iter().flat_map(|t| t.get(n!("TargetEffectsForTier")).items()).any(|e| e.get(n!("Effect")).class_name().is_some_and(|c| c.as_str() == effect))
        })
    };
    let mut fits = tables(w).into_iter().flat_map(|t| crate::tables::table_datas(w, &t)).filter(gives);
    let one = fits.next()?;
    fits.next().is_none().then(|| tft_match::Name::new(one.name.as_str()))
}

/// The Collab group of a match from champions known to have the trait's own effect (GE_Collab19_ActivateChampionAbility_C): the
/// only row whose champions hold them all; None when several do. One that no row names has the trait otherwise (its own data's,
/// an item's) and says nothing of the draw.
pub fn collab_group(w: &World, champions: &[&str]) -> Option<tft_match::Name> {
    match collab_groups(w, champions)[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// Every group those champions could be of.
pub fn collab_groups(w: &World, champions: &[&str]) -> Vec<tft_match::Name> {
    let rows: Vec<(ObjRef, Vec<Name>)> = tables(w)
        .into_iter()
        .flat_map(|t| crate::tables::table_datas(w, &t))
        .filter(|d| d.name.as_str().starts_with("DA_Collab"))
        .map(|d| {
            let datas = d.get_n(n!("Overrides")).items().iter().filter_map(|o| loaded(w, &o.get(n!("TargetData")))).map(|x| x.name).collect();
            (d, datas)
        })
        .collect();
    let has = |datas: &[Name], c: &str| datas.iter().any(|x| x.as_str() == c);
    let drawn: Vec<&str> = champions.iter().copied().filter(|c| rows.iter().any(|r| has(&r.1, c))).collect();
    rows.iter().filter(|r| !drawn.is_empty() && drawn.iter().all(|c| has(&r.1, c))).map(|r| tft_match::Name::new(r.0.name.as_str())).collect()
}
