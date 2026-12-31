//! The board as the scripts see it: target data and target rules, the grid and its hexes, armies, a few damage and
//! combat helpers.

use std::cell::{Cell, RefCell};
use crate::fx::HashMap;
use std::rc::{Rc, Weak};

use crate::fx::IndexMap;

use crate::asc::{self, *};
use crate::board::{hexdist, py_hypot, Pt};
use crate::n;
use crate::natives_gas::{asc_v, handle_struct, target_data, targets_of, TargetData};
use crate::natives_tft::{in_reach, save_target, targetable};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::vm::Ctx;
use crate::world::{Board, World};

pub type RuleFn = fn(&World, &Rc<TargetData>, &ObjRef);

#[derive(Default)]
pub struct Rules(pub RefCell<HashMap<Name, RuleFn>>);

/// Set while a fight's away team's traits are set up (traits.rs setup_traits): GetGridSlotForCoord answers in its own
/// board's coordinates. The game applies trait tier effects in the planning phase, on each army's own board
/// (Choreographer 19's tiers pick rows 0-1 / 2-3 there, TR_Add_ActorsWithTraitInRows, TR_Add_UnitsWithinRowByGridCoord);
/// the fight's board holds the away army mirrored.
#[derive(Default)]
pub struct OwnRows(pub std::cell::Cell<bool>);

/// The side of a fight's world whose units are being moved as if it stood at home still (carry.rs moves): its rules see its own rows
/// and no enemy's army looks again.
#[derive(Default)]
pub struct AtHome(pub std::cell::Cell<Option<i64>>);

pub fn rule(w: &World, names: &[&str], f: RuleFn) {
    let r = w.part::<Rules>("rules");
    for n in names {
        r.0.borrow_mut().insert(Name::new(n), f);
    }
}

fn actor(o: &ObjRef) -> Option<ExtRef> {
    actor_ext(o)
}

/// A unit's data when it is a champion's (TFTChampionData).
fn champion_data(v: &Value) -> Option<ObjRef> {
    let e = actor(v.as_obj()?)?;
    let d = crate::data_modifiers::asset(&e.actor()?.data.borrow().clone()?);
    (d.cls == n!("TFTChampionData")).then_some(d)
}

macro_rules! act {
    ($e:expr) => {
        $e.actor().unwrap()
    };
}

// ---------------------------------------------------------------- the grid's objects
pub type SlotOccupantFn = dyn Fn(&World, &ObjRef);
pub type SlotOccupantListener = Rc<SlotOccupantFn>;

/// A hex of a board (or a bench slot), as a real TFTGridSlot actor with its own ability system and occupation
/// delegates (OnOccupied, OnUnoccupied).
pub struct SlotN {
    pub coord: Pt,
    pub pos: (f64, f64),
    /// its height (the board's hexes BOARD_Z, a bench's its own)
    pub z: f64,
    pub board: Option<Weak<Board>>,
    pub asc: Rc<asc::AscN>,
    pub on_occupied: crate::world::Multicast<SlotOccupantFn>,
    pub on_unoccupied: crate::world::Multicast<SlotOccupantFn>,
}
impl ExtObj for SlotN {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "slot"
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        let system: ExtRef = self.asc.clone();
        t.ext(&system);
    }
}

pub struct GridN {
    pub board: Weak<Board>,
    pub slots: IndexMap<Pt, ObjRef>,
    /// the grid actor's own ability system (3-star Twisted Fate puts Combat.DoNotResolveCombat on it)
    pub asc: Rc<asc::AscN>,
}
impl ExtObj for GridN {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "grid"
    }
    fn trace(&self, t: &mut crate::collect::Tracer) {
        self.slots.values().for_each(|x| t.obj(x));
        let system: ExtRef = self.asc.clone();
        t.ext(&system);
    }
}

/// The ability system of a board's grid object.
pub fn grid_asc(o: &ObjRef) -> Option<Rc<asc::AscN>> {
    o.n.borrow().as_ext().and_then(ext_as::<GridN>).map(|g| g.asc.clone())
}

pub fn slot_of(o: &ObjRef) -> Option<Rc<SlotN>> {
    o.ext::<SlotN>()
}

/// An ability system of its own for an object that is no unit (a hex, a player).
pub(crate) fn attach_slot_asc(w: &World, o: &ObjRef) -> Rc<asc::AscN> {
    let asc_obj = w.make_obj(n!("TFTAbilitySystemComponent"), n!("AbilitySystemComponent"), Rc::new(IndexMap::default()), Some(o.clone()));
    let asc = asc::AscN::new(&asc_obj, o);
    asc_obj.set_ext(asc.clone());
    o.set(n!("AbilitySystemComponent"), Value::Obj(asc_obj));
    asc
}

fn make_slot(w: &World, board: &Rc<Board>, coord: Pt) -> ObjRef {
    let o = w.make_obj(n!("TFTGridSlot"), Name::new(&format!("Slot_{}_{}", coord.0, coord.1)), w.image.class_defaults(n!("TFTGridSlot")), None);
    o.set(n!("Coord"), st(&[("Row", int(coord.0 as i64)), ("Col", int(coord.1 as i64))]));
    o.set(n!("Index"), int((coord.0 * w.grid.cols + coord.1) as i64));
    let asc = attach_slot_asc(w, &o);
    o.set_ext(Rc::new(SlotN {
        coord,
        pos: board.centre(w, coord),
        z: BOARD_Z,
        board: Some(Rc::downgrade(board)),
        asc,
        on_occupied: Default::default(),
        on_unoccupied: Default::default(),
    }));
    o
}

/// Broadcast a unit's slot departure / arrival on the board's existing grid slots.
pub fn notify_slot_change(w: &World, board: Option<&Rc<Board>>, unit: &ObjRef, old: Option<Pt>, new: Option<Pt>) {
    if old == new {
        return;
    }
    let Some(board) = board else { return };
    // an army world's board is made anew at each change: its grid is made when a drop is listened for
    // (the grid taken out first: a match on the borrow itself would hold it while grid_of makes the grid)
    let made = board.grid_object.borrow().clone();
    let g = match made {
        Some(g) => g,
        None if crate::army_events::listening_to(w, crate::army_events::GRID_DROPPED) => match grid_of(w, Some(board)) {
            Some(g) => g,
            None => return,
        },
        None => return,
    };
    let Some(gn) = g.n.borrow().as_ext().and_then(ext_as::<GridN>) else { return };
    if let Some(c) = old {
        if let Some(s) = gn.slots.get(&c).and_then(slot_of) {
            s.on_unoccupied.broadcast(|f| f(w, unit));
        }
    }
    if let Some(c) = new {
        if let Some(s) = gn.slots.get(&c).and_then(slot_of) {
            s.on_occupied.broadcast(|f| f(w, unit));
            // then the grid's OnActorDroppedOnGrid: the slot's and the grid's are sent in that order
            // (TFTAbilityTask_WaitForActorDroppedOnGrid)
            crate::army_events::broadcast(w, crate::army_events::GRID_DROPPED, &[Value::Obj(g.clone()), Value::Obj(unit.clone())]);
        }
    }
}

/// The army whose board this is (an army world's planning board holds one army; a fight's board the home team's,
/// team 0 first).
pub fn army_of_board(_w: &World, b: &Rc<Board>) -> Option<ObjRef> {
    let armies = b.armies.borrow();
    armies.get(&0).cloned().or_else(|| armies.values().next().cloned())
}

pub fn grid_of(w: &World, board: Option<&Rc<Board>>) -> Option<ObjRef> {
    let board = board?;
    if let Some(g) = board.grid_object.borrow().as_ref() {
        return Some(g.clone());
    }
    let g = w.make_obj(n!("TFTGrid"), n!("Grid"), w.image.class_defaults(n!("TFTGrid")), None);
    let slots: IndexMap<Pt, ObjRef> = w.slots.iter().map(|c| (*c, make_slot(w, board, *c))).collect();
    let asc = attach_slot_asc(w, &g);
    *g.n.borrow_mut() = Value::Ext(Rc::new(GridN { board: Rc::downgrade(board), slots, asc }));
    *board.grid_object.borrow_mut() = Some(g.clone());
    Some(g)
}

/// GetGridCenter: X and Y are the middle of the grid's first and last slots' places, but Z is the grid actor's own root. A
/// board's root lies GRID_ROOT_Z high, its hexes' meshes 4.1 above: what is aimed at the centre from a hex falls.
pub fn grid_center(w: &World, place: impl Fn(Pt) -> (f64, f64)) -> Value {
    let (Some(a), Some(b)) = (w.slots.first(), w.slots.last()) else { return vec3(0.0, 0.0, 0.0) };
    let (pa, pb) = (place(*a), place(*b));
    vec3((pa.0 + pb.0) * 0.5, (pa.1 + pb.1) * 0.5, GRID_ROOT_Z)
}

/// The grid an army stands on (TFTArmy::GetDeployedBoard): its board's, or while it has none (an army world's army while
/// its abilities start: its board is made with its units, anew at each change) a grid of its own that names it
/// (army_events.rs: a drop by its army counts as its grid's).
pub fn deployed_board(w: &World, ar: &ObjRef) -> Value {
    if let Some(bd) = actor(ar).and_then(|e| act!(e).board()) {
        return grid_of(w, Some(&bd)).map(Value::Obj).unwrap_or(Value::None);
    }
    if let Some(Value::Obj(g)) = ar.props().get(&n!("@deployed_grid")).cloned() {
        return Value::Obj(g);
    }
    let g = w.make_obj(n!("TFTGrid"), n!("Grid"), w.image.class_defaults(n!("TFTGrid")), None);
    g.set(n!("@army"), Value::Obj(ar.clone()));
    ar.set(n!("@deployed_grid"), Value::Obj(g.clone()));
    Value::Obj(g)
}

/// TFTArmy::GetHomeGrid: the board grid of the arena of the army's own player, wherever the army stands; none without a
/// player. The engine makes a board for a planning and for a fight's host: an army away from home gets a grid of its own
/// there (one per army), whose middle is its arena's (PlayerId N lives on arena N).
pub fn home_grid(w: &World, ar: &ObjRef) -> Value {
    let Some(p) = crate::natives_more::player_of(w, ar) else { return Value::None };
    let Some(e) = actor(ar) else { return Value::None };
    if act!(e).team.get() == 0 {
        return deployed_board(w, ar);
    }
    if let Some(Value::Obj(g)) = ar.props().get(&n!("@home_grid")).cloned() {
        return Value::Obj(g);
    }
    let arena = p.get_n(n!("PlayerId")).i().max(0) as usize;
    let g = w.make_obj(n!("TFTGrid"), n!("HomeGrid"), w.image.class_defaults(n!("TFTGrid")), None);
    g.set(n!("@bench_center"), grid_center(w, |c| w.grid.position_for(arena, c)));
    ar.set(n!("@home_grid"), Value::Obj(g.clone()));
    Value::Obj(g)
}

pub fn slot_at(w: &World, board: Option<&Rc<Board>>, coord: Pt) -> Option<ObjRef> {
    let g = grid_of(w, board)?;
    let gn = g.n.borrow().as_ext().and_then(ext_as::<GridN>)?;
    gn.slots.get(&coord).cloned()
}

pub fn board_of(x: &Value) -> Option<Rc<Board>> {
    let o = x.as_obj()?;
    if let Some(e) = actor(o) {
        return act!(e).board();
    }
    if let Some(s) = slot_of(o) {
        return s.board.as_ref().and_then(|b| b.upgrade());
    }
    if let Some(g) = o.n.borrow().as_ext().and_then(ext_as::<GridN>) {
        return g.board.upgrade();
    }
    None
}

pub fn coord_of(x: &Value) -> Option<Pt> {
    let o = x.as_obj()?;
    if let Some(e) = actor(o) {
        return act!(e).coord.get();
    }
    slot_of(o).map(|s| s.coord)
}

pub fn pos_of(x: &Value) -> Option<(f64, f64)> {
    match x {
        Value::Obj(o) => {
            if let Some(e) = actor(o) {
                return Some(act!(e).pos.get());
            }
            slot_of(o).map(|s| s.pos)
        }
        Value::Struct(_) => Some((getf(x, "X", 0.0), getf(x, "Y", 0.0))),
        Value::List(l) if l.borrow().len() >= 2 => Some((l.borrow()[0].f(), l.borrow()[1].f())),
        _ => None,
    }
}

/// The height of every hex: 8.1 (a unit stands on its slot). No place on a board is the zero vector, which the target rules
/// read as "no LocationOverride". A bench slot and a flight have heights of their own.
pub const BOARD_Z: f64 = 8.1;

/// The height of a board's own root (BP_DefaultBoard_C): its hexes stand 4.1 above it (TFTGridMesh's RelativeLocation Z).
const GRID_ROOT_Z: f64 = 4.0;

pub fn vec2(p: Option<(f64, f64)>) -> Value {
    match p {
        Some(p) => vec3(p.0, p.1, BOARD_Z),
        None => vec3(0.0, 0.0, 0.0),
    }
}

fn team(o: &ObjRef) -> i64 {
    actor(o).map_or(0, |e| act!(e).team.get())
}

fn coord(o: &ObjRef) -> Option<Pt> {
    actor(o).and_then(|e| act!(e).coord.get())
}

/// An army that lives for one fight and hands nothing home: a ghost's copy, or a board from outside (engine_match.rs).
pub fn made_for_fight(army: &ObjRef) -> bool {
    [n!("@ghost"), n!("@outside")].iter().any(|k| army.props().get(k).is_some_and(|v| v.truthy()))
}

/// The board of an actor's army, which the rules list from (the source's army's deployed grid), else its own. A prop keeps
/// the board its army had when it was made, while a player's army gets another with each change of its units: so the
/// army's is asked first (Cloning's source is the prop).
fn army_board(o: &ObjRef) -> Option<Rc<Board>> {
    let of = |x: &ObjRef| actor(x).and_then(|e| act!(e).board());
    let army = o.props().get(&n!("@army")).and_then(|a| a.as_obj().cloned());
    army.and_then(|a| of(&a)).or_else(|| of(o))
}

pub fn units_of(src: &ObjRef) -> Vec<ObjRef> {
    match army_board(src) {
        Some(b) => b.alive().into_iter().filter(|v| coord(v).is_some()).collect(),
        None => Vec::new(),
    }
}

/// The enemies on the grid. TFTAddAllEnemiesTargetRule keeps every live, unpooled occupant that is no ally and asks no
/// tag: a dying unit has Damage.Status.Dead before it leaves its hex (asc::die), so what hears the tag still finds it. When
/// the last enemy falls with Teemo's virus, nobody is left to infect, and the explosion hits the fallen one himself.
pub fn enemies(src: &ObjRef) -> Vec<ObjRef> {
    let t = team(src);
    units_of(src).into_iter().filter(|v| team(v) != t).collect()
}

/// Units as the board's own list has them: slot by slot, row after row.
pub fn in_slot_order(mut units: Vec<ObjRef>, w: &World) -> Vec<ObjRef> {
    let cols = w.grid.cols;
    units.sort_by_key(|v| {
        let c = coord(v).unwrap();
        c.0 * cols + c.1
    });
    units
}

pub fn has_override(v: &Value) -> bool {
    matches!(v, Value::Struct(_)) && (getf(v, "X", 0.0).abs() + getf(v, "Y", 0.0).abs() + getf(v, "Z", 0.0).abs()) > 0.0
}

// ---------------------------------------------------------------- applying rules
pub use tft_match::uesort::ue_sort;

/// The game's own sort of a target list (Unreal's stable sort).
pub fn stable_sort<T: Clone>(a: &mut Vec<T>, mut before: impl FnMut(&T, &T) -> bool) {
    let n = a.len();
    let mut i = 0;
    while i + 1 < n {
        if before(&a[i + 1], &a[i]) {
            a.swap(i, i + 1);
        }
        i += 2;
    }
    let mut size = 2usize;
    while size < n {
        let mut first = 0usize;
        while first < n {
            let num = (size << 1).min(n - first);
            let (mut at, mut mid) = (0usize, size);
            while at < mid && mid < num {
                let value = a[first + mid].clone();
                let (mut start, mut left) = (0usize, mid - at);
                while left > 0 {
                    let odd = left % 2;
                    left /= 2;
                    if !before(&value, &a[first + at + start + left]) {
                        start += left + odd;
                    }
                }
                at += start;
                if at >= mid {
                    break;
                }
                let value = a[first + at].clone();
                let (mut start, mut left) = (0usize, num - mid);
                while left > 0 {
                    let odd = left % 2;
                    left /= 2;
                    if before(&a[first + mid + start + left], &value) {
                        start += left + odd;
                    }
                }
                let (lo, m, hi) = (first + at, first + mid, first + mid + start);
                a[lo..hi].rotate_left(m - lo);
                mid += start;
                at += start + 1;
            }
            first += size << 1;
        }
        size <<= 1;
    }
}

fn same_obj(x: &Value, y: &Value) -> bool {
    is(x, y)
}

/// One rule applied to target data.
pub fn evaluate_rule(w: &World, data: &Value, r: &Value) -> Value {
    if let Value::Obj(o) = r {
        crate::vm::note_live("target rule", o.cls.as_str());
    }
    let (Some(td), Value::Obj(r)) = (target_data(data), r) else { return data.clone() };
    match td.source.as_obj() {
        None => return data.clone(),
        Some(s) => {
            if actor(s).map_or(false, |e| act!(e).destroyed.get()) {
                if crate::env_once!("FC_SORTD").is_some() {
                    eprintln!("RULESKIP f{} {} source {} destroyed", w.frame.get(), r.cls.as_str(), s.name.as_str());
                }
                return data.clone();
            }
        }
    }
    if td.source.is_none() {
        return data.clone();
    }
    let img = &w.image;
    let cls = r.cls;
    let chain = img.chain(cls);
    let chain: Vec<Name> = if chain.is_empty() { vec![cls] } else { (*chain).clone() };
    let scripted = img.classes.get(&cls).map_or(false, |c| !c.native);
    let rules = w.part::<Rules>("rules");
    let f = chain.iter().find_map(|c| rules.0.borrow().get(c).copied());
    let missing = || {
        w.count_missing(&format!("target rule {cls}"));
        data.clone()
    };
    if chain.contains(&n!("TFTAddTargetRule")) {
        let sheet = Rc::new(TargetData { source: td.source.clone(), actors: RefCell::new(td.actors.borrow().clone()), locations: RefCell::new(Vec::new()) });
        if scripted && w.has_script(r, "AddTargets") {
            w.call(r, "AddTargets", vec![Value::Ext(sheet.clone())]);
        } else if let Some(f) = f {
            f(w, &sheet, r);
        } else {
            return missing();
        }
        let items = sheet.actors.borrow().clone();
        add(&td, &items);
    } else if chain.contains(&n!("TFTRemoveTargetRule")) {
        let sheet = Rc::new(TargetData { source: td.source.clone(), actors: RefCell::new(td.actors.borrow().clone()), locations: RefCell::new(Vec::new()) });
        if scripted && w.has_script(r, "RemoveTargets") {
            w.call(r, "RemoveTargets", vec![Value::Ext(sheet.clone())]);
        } else if let Some(f) = f {
            f(w, &sheet, r);
        } else {
            return missing();
        }
        let left = sheet.actors.borrow().clone();
        let kept: Vec<Value> = td.actors.borrow().iter().filter(|x| left.iter().any(|y| same_obj(x, y))).cloned().collect();
        *td.actors.borrow_mut() = kept;
    } else if chain.contains(&n!("TFTSortTargetRule")) {
        if scripted && w.has_script(r, "PreSort") {
            w.call(r, "PreSort", vec![data.clone()]);
        }
        if scripted && w.has_script(r, "CompareTargets") {
            let src = td.source.clone();
            let mut v = td.actors.borrow().clone();
            stable_sort(&mut v, |x, y| w.call(r, "CompareTargets", vec![src.clone(), x.clone(), y.clone()]).truthy());
            *td.actors.borrow_mut() = v;
        } else if let Some(f) = f {
            f(w, &td, r);
        } else {
            return missing();
        }
    } else if scripted && w.has_script(r, "AddTargets") {
        w.call(r, "AddTargets", vec![data.clone()]);
    } else if scripted && w.has_script(r, "UpdateTargets") {
        w.call(r, "UpdateTargets", vec![data.clone()]);
    } else if let Some(f) = f {
        f(w, &td, r);
    } else {
        return missing();
    }
    data.clone()
}

/// TFTTargetLibrary's one validity test for an actor entering target data: not null, not garbage (a rule marked after its
/// evaluation: "@destroyed"), not a TFT actor back in its pool (the engine's destroyed flag, natives_more::pooled). The
/// library's reads give back a pooled actor as it is: only a collected object reads null, and the engine's destroyed
/// actors are its pooled ones.
pub fn td_valid(v: &Value) -> bool {
    match v {
        Value::Obj(o) => !crate::natives_more::pooled(o) && !matches!(o.props().get(&n!("@destroyed")), Some(Value::Bool(true))),
        _ => false,
    }
}

/// The library's add: a valid actor, once (an entry already naming it is not added again).
pub fn add(data: &Rc<TargetData>, items: &[Value]) {
    for x in items {
        if td_valid(x) && !data.actors.borrow().iter().any(|y| same_obj(x, y)) {
            data.actors.borrow_mut().push(x.clone());
        }
    }
}

fn add_objs(data: &Rc<TargetData>, items: Vec<ObjRef>) {
    let v: Vec<Value> = items.into_iter().map(Value::Obj).collect();
    add(data, &v);
}

pub fn keep(data: &Rc<TargetData>, test: impl Fn(&Value) -> bool) {
    let v: Vec<Value> = data.actors.borrow().iter().filter(|x| test(x)).cloned().collect();
    *data.actors.borrow_mut() = v;
}

/// The driver of nearly every remove rule: each entry that is live and not pooled is asked, and those answered no go, every
/// copy at once; a gone or pooled entry is not asked and stays. Only TFTRemoveIfHasTagTargetRule and the partition rules
/// (both tag requirements, shop tiers, both actor data lists, FilterTargetData) ask every entry: `keep`.
pub fn keep_live(data: &Rc<TargetData>, test: impl Fn(&Value) -> bool) {
    keep(data, |x| !td_valid(x) || test(x));
}

pub fn src_of(data: &Rc<TargetData>) -> Option<ObjRef> {
    data.source.as_obj().filter(|o| is_actor(o)).cloned()
}

/// Where a data's source stands: its board, its hex (none: off the grid) and its place. A hex is a source too: an actor of
/// its grid that stands on its own coordinate. TR_Add_GridSlotsWithinDistance_C asks both rules below on the holder's hex
/// (Zeke's Herald, Chalice of Power, Randuin's Omen), a Lunar rule the hexes round its units'.
fn source_stand(data: &Rc<TargetData>) -> Option<(Rc<Board>, Option<Pt>, (f64, f64))> {
    let o = data.source.as_obj()?;
    if let Some(s) = slot_of(o) {
        return Some((s.board.as_ref()?.upgrade()?, Some(s.coord), s.pos));
    }
    let e = actor(o)?;
    Some((act!(e).board()?, act!(e).coord.get(), act!(e).pos.get()))
}

/// Does a data's source find a board? The grid its grid component stands on; when it stands on none (a dead caster whose
/// script still runs) its army's deployed board, whatever the rule's bFallbackToArmyBoard says. Only a character has that
/// component: a trait's or an augment's actor looks for a grid among its owners and finds none, so its rule must fall back.
fn finds_board(w: &World, source: &ObjRef, here: Option<Pt>) -> bool {
    here.is_some() || w.image.is_a(source.cls, n!("TFTCharacter"))
}

fn is_actor_v(x: &Value) -> bool {
    x.as_obj().map_or(false, is_actor)
}

fn x_team(x: &Value) -> Option<i64> {
    x.as_obj().filter(|o| is_actor(o)).map(team)
}

fn x_asc(x: &Value) -> Option<Rc<AscN>> {
    x.as_obj().and_then(|o| actor(o).map(|e| act!(e).asc.clone()))
}

/// Whether an actor stands in a running fight (TFTCombatSubsystem::IsActorInCombat: the running combats' main lists, the
/// entry's mark, the tag Combat.InCombat; one still waiting to join is not in it).
fn in_combat(x: &Value) -> bool {
    x.as_obj().filter(|o| is_actor(o)).is_some_and(crate::natives_tft::in_running_combat)
}

/// An army's own list of its units on the board, the fallen of this fight too, in the list's order.
pub fn army_units(src: &ObjRef) -> Vec<ObjRef> {
    let Some(b) = army_board(src) else { return vec![src.clone()] };
    let t = team(src);
    // the walk takes the army's entries at location Board only, live and unpooled, in entry order: an actor the fight's
    // list holds off the grid (augments.rs at_off_grid) is none of them
    let mut mine: Vec<ObjRef> =
        b.all_units().iter().filter(|v| team(v) == t && !actor(v).map_or(true, |e| act!(e).destroyed.get()) && !crate::augments::at_off_grid(v)).cloned().collect();
    mine.sort_by_key(|v| v.props().get(&n!("@army_index")).map(|x| x.i()).unwrap_or(1 << 20));
    mine
}

pub fn made_rule(w: &World, cls: Name, settings: &[(&str, Value)]) -> ObjRef {
    let r = w.make_obj(cls, Name::new(&format!("{cls}_made")), w.image.class_defaults(cls), None);
    for (k, v) in settings {
        r.set(Name::new(k), v.clone());
    }
    r
}

pub fn meets(asc: &Rc<AscN>, req: &Value) -> bool {
    let (need, without) = (T::names(&req.get(crate::n!("RequireTags"))), T::names(&req.get(crate::n!("IgnoreTags"))));
    if !need.is_empty() && !asc.tags.has_all(&need) {
        return false;
    }
    if !without.is_empty() && asc.tags.has_any(&without) {
        return false;
    }
    let q = req.get(crate::n!("TagQuery"));
    T::query_empty(&q) || T::query_matches(&q, &asc.tags.all())
}

/// (what a data object costs in the shop at level 1, the army number it is paid in), from its shop component.
pub fn base_cost(w: &World, data: &Value) -> Option<(f64, Option<Name>)> {
    let shop = match data {
        Value::Obj(o) => o.get_n(crate::n!("ShopComponent")),
        _ => return None,
    };
    if shop.is_none() {
        return None;
    }
    Some((scalable(w, &shop.get(crate::n!("CostAmount")), 1.0), attr_name(&shop.get(crate::n!("CostCurrency")))))
}

fn small_number() -> f64 {
    f32r(1e-8)
}

/// The game's attribute filter, all in single precision.
pub fn filter_passes(op: i64, v: f64, lo: f64, hi: f64, eq: f64) -> bool {
    let (v, lo, hi, eq) = (f32r(v), f32r(lo), f32r(hi), f32r(eq));
    match op {
        0 => (v - eq).abs() <= small_number(),
        1 => (v - eq).abs() > small_number(),
        2 => lo < v,
        3 => lo <= v,
        4 => hi > v,
        5 => hi >= v,
        6 | 7 => lo <= v && v <= hi,
        8 => lo >= v || hi <= v,
        9 => v < lo || hi < v,
        _ => false,
    }
}

fn sort_by(data: &Rc<TargetData>, value: impl Fn(&Value) -> f64, highest: bool) {
    let mut v: Vec<(Value, f64)> = data.actors.borrow().iter().map(|x| (x.clone(), f32r(value(x)))).collect();
    if crate::env_once!("FC_SORTD").is_some() {
        let s: Vec<String> = v.iter().map(|(x, d)| format!("{}={:?}", x.as_obj().map(|o| o.name.as_str().to_string()).unwrap_or_default(), d)).collect();
        eprintln!("SORTD {}", s.join(" "));
    }
    if highest {
        stable_sort(&mut v, |x, y| x.1 > y.1);
    } else {
        stable_sort(&mut v, |x, y| x.1 < y.1);
    }
    *data.actors.borrow_mut() = v.into_iter().map(|x| x.0).collect();
}

/// The game's safe normal of a vector: itself when its squared length is 1, the zero vector when that is below 1e-8.
fn unit_vector(d: [f64; 3]) -> [f64; 3] {
    let sq = d[1] * d[1] + d[0] * d[0] + d[2] * d[2];
    if sq == 1.0 {
        d
    } else if sq < 9.99999993922529e-09 {
        [0.0; 3]
    } else {
        let k = 1.0 / sq.sqrt();
        d.map(|x| x * k)
    }
}

/// A single-precision cosine: worked out in doubles and rounded once, the same on every machine.
fn cosf(x: f32) -> f32 {
    (x as f64).cos() as f32
}

/// The angle test of the two cone rules that add: the dot product of the unit vectors as a float against the cosine of half
/// the cone's angle; the edge itself is inside, an angle of 360 and more holds everybody, a negative one nobody.
fn cone_edge(angle: f64) -> impl Fn([f64; 3], [f64; 3]) -> bool {
    let half = angle as f32 * 0.5;
    let edge = cosf(half.min(180.0).max(0.0) * 0.017453292);
    move |axis, u| half >= 0.0 && (((axis[1] * u[1] + axis[0] * u[0]) + axis[2] * u[2]) as f32 >= edge || half >= 180.0)
}

fn on_grid(w: &World, c: Pt) -> bool {
    c.0 >= 0 && c.0 < w.grid.rows && c.1 >= 0 && c.1 < w.grid.cols
}

/// The height of an actor's root: a unit's the board's plus its lift, a slot's its own.
fn root_z(x: &ObjRef) -> f64 {
    match slot_of(x) {
        Some(s) => s.z,
        None => BOARD_Z + actor(x).map_or(0.0, |e| act!(e).pos_z.get()),
    }
}

/// The world place of an entry's root (an actor without one: the zero vector).
fn root_place(x: &Value) -> [f64; 3] {
    match (pos_of(x), x.as_obj()) {
        (Some(p), Some(o)) => [p.0, p.1, root_z(o)],
        _ => [0.0; 3],
    }
}

/// AActor::GetActorForwardVector: the root's X axis in space: a flight's own, a tilted unit's, a unit's yaw.
fn forward_of(o: &ObjRef) -> [f64; 3] {
    if let Some(p) = o.ext::<crate::natives_tft::ProjectileN>() {
        let f = p.forward();
        return [f.0, f.1, f.2];
    }
    let Some(e) = actor(o) else { return [1.0, 0.0, 0.0] };
    act!(e).tilt.get().map(crate::capsule::forward).unwrap_or_else(|| {
        let f = act!(e).forward.get();
        [f.0, f.1, 0.0]
    })
}

/// The world place of the grid slot an entry stands on (a slot stands on itself), on the board or its bench.
fn slot_place(w: &World, x: &Value) -> Option<[f64; 3]> {
    let o = x.as_obj()?;
    if let Some(s) = slot_of(o) {
        return Some([s.pos.0, s.pos.1, s.z]);
    }
    let bd = board_of(x);
    if let Some(p) = coord_of(x).filter(|c| on_grid(w, *c)).map(|c| w.centre_for(bd.as_ref(), c)) {
        return Some([p.0, p.1, BOARD_Z]);
    }
    let s = slot_of(&bench_slot_of(w, o)?)?;
    Some([s.pos.0, s.pos.1, s.z])
}

/// A squared distance as the rules compare it, (dx*dx + dy*dy) + dz*dz in doubles, no root and no rounding: the last bits
/// of the two places decide between hexes equally far on paper.
fn squared(p: [f64; 3], q: [f64; 3]) -> f64 {
    let (dx, dy, dz) = (p[0] - q[0], p[1] - q[1], p[2] - q[2]);
    (dx * dx + dy * dy) + dz * dz
}

/// The list by squared distance, nearest or farthest first; with `live` a gone or pooled entry is never before another.
fn sort_by_squared(w: &World, data: &Rc<TargetData>, value: impl Fn(&Value) -> f64, farthest: bool, live: bool) {
    let mut v: Vec<(Value, f64, bool)> = data.actors.borrow().iter().map(|x| (x.clone(), value(x), !live || td_valid(x))).collect();
    if crate::env_once!("FC_SORTD").is_some() {
        let s: Vec<String> = v.iter().map(|(x, d, _)| format!("{}={:?}", x.as_obj().map(|o| o.name.as_str().to_string()).unwrap_or_default(), d)).collect();
        eprintln!("SORTD f{} src {} squared {}", w.frame.get(), data.source.as_obj().map(|o| o.name.as_str().to_string()).unwrap_or_default(), s.join(" "));
    }
    stable_sort(&mut v, |a, b| a.2 && b.2 && if farthest { a.1 > b.1 } else { a.1 < b.1 });
    *data.actors.borrow_mut() = v.into_iter().map(|x| x.0).collect();
}

/// A grid move to a place (ResetLocationToCurrentCoord, SetLocation) whose place a live higher layer hides: it is the
/// unit's place once that layer goes, unless a step asked before then replaces it (natives_tft.rs MoveToCoord takes
/// "@pending_teleport" away).
struct PendingTeleport {
    unit: ObjRef,
    place: (f64, f64),
    /// the place's own height above the board: the request goes to the slot's root in 3-D
    z: f64,
    mark: i64,
    ticking: Cell<bool>,
}

impl crate::world::Ticker for PendingTeleport {
    fn ticking(&self) -> bool {
        self.ticking.get()
    }
    fn tick(&self, w: &World, _dt: f64) {
        let mine = matches!(self.unit.props().get(&n!("@pending_teleport")), Some(Value::Int(i)) if *i == self.mark);
        if !mine {
            self.ticking.set(false);
            return;
        }
        // a Priority 4 move: a higher timeline move still holding the place hides it until it goes
        if crate::natives_tft::location_held(w, &self.unit, 4) {
            return;
        }
        self.unit.props_mut().shift_remove(&n!("@pending_teleport"));
        if let Some(e) = actor(&self.unit) {
            crate::world::root_place(act!(e), self.place, self.z);
        }
        self.ticking.set(false);
    }
}

/// The place of each unit's held grid move (PendingTeleport) and its height above the board, by the unit's object name.
#[derive(Default)]
pub struct PendingPlaces(RefCell<HashMap<Name, ((f64, f64), f64)>>);

/// Each held grid move's own number (the unit's "@pending_teleport" and its PendingTeleport's mark): a newer request on the
/// unit's move handle replaces the older one, also within one frame.
#[derive(Default)]
struct PendingSeq(Cell<i64>);

/// The unit's held Priority-4 grid move place, if one is pending (without consuming it).
pub fn pending_place(w: &World, u: &ObjRef) -> Option<(f64, f64)> {
    if !u.props().contains_key(&n!("@pending_teleport")) {
        return None;
    }
    w.part::<PendingPlaces>("pending places").0.borrow().get(&u.name).map(|x| x.0)
}

/// The unit's movement component evaluated after a higher layer was cancelled (CancelMove blends the layers left and writes
/// the actor's place at once): a held grid move's place shows now unless another live higher layer still holds it.
pub fn reveal_pending(w: &World, u: &ObjRef) {
    if !u.props().contains_key(&n!("@pending_teleport")) || crate::natives_tft::location_held(w, u, 4) {
        return;
    }
    let Some((place, z)) = w.part::<PendingPlaces>("pending places").0.borrow_mut().remove(&u.name) else { return };
    u.props_mut().shift_remove(&n!("@pending_teleport"));
    if let Some(e) = actor(u) {
        crate::world::root_place(act!(e), place, z);
    }
}

// ---------------------------------------------------------------- grid helpers
pub fn nearest_coord(w: &World, p: Option<(f64, f64)>, exclude: &[Pt]) -> Option<Pt> {
    nearest_coord_on(w, w.arena_at(p?), p, exclude)
}

/// nearest_coord among the hexes of one arena.
pub fn nearest_coord_on(w: &World, arena: usize, p: Option<(f64, f64)>, exclude: &[Pt]) -> Option<Pt> {
    let p = p?;
    let mut best: Option<(Pt, f64)> = None;
    for c in &w.slots {
        if exclude.contains(c) {
            continue;
        }
        let q = w.grid.position_for(arena, *c);
        let d = (q.0 - p.0) * (q.0 - p.0) + (q.1 - p.1) * (q.1 - p.1);
        if best.map_or(true, |(_, bd)| d < bd) {
            best = Some((*c, d));
        }
    }
    best.map(|x| x.0)
}

/// The grid's nearest slot to a place: the slots in the grid's order, each one's squared distance to the place taken as an
/// f32, the first strictly nearer kept, starting from 1048576 (1024 units) with the first slot: none nearer gives the first
/// slot, taken or not. A slot in exclude is skipped. The places are on the board's plane (a height adds the same to every
/// slot).
pub fn nearest_slot(w: &World, p: Option<(f64, f64)>, exclude: &[Pt]) -> Option<Pt> {
    let p = p?;
    let mut best = *w.slots.first()?;
    let mut best_d = 1048576.0f32;
    let arena = w.arena_at(p);
    for c in &w.slots {
        if exclude.contains(c) {
            continue;
        }
        let q = w.grid.position_for(arena, *c);
        let d = ((q.0 - p.0) * (q.0 - p.0) + (q.1 - p.1) * (q.1 - p.1)) as f32;
        if d < best_d {
            best = *c;
            best_d = d;
        }
    }
    Some(best)
}

pub fn coord_struct(c: Option<Pt>) -> Value {
    let c = c.unwrap_or((-1, -1));
    st(&[("Row", int(c.0 as i64)), ("Col", int(c.1 as i64))])
}

pub fn coord_tuple(s: &Value) -> Pt {
    match s {
        Value::Struct(_) => (getf(s, "Row", -1.0) as i32, getf(s, "Col", -1.0) as i32),
        _ => (-1, -1),
    }
}

/// The grid move to the unit's own slot (a step's completion snap, ResetLocationToCurrentCoord): the slot its grid component
/// names is looked up (none: result 3, NO move); the slot's occupant must be the unit itself (another live unit on it:
/// result 1, NO move); only then the teleport request (Priority 4) is made. Ok: the hex to put the unit on; Err: the
/// ETFTGridMovementResult. Result 6 (the unit inside its own slot change) does not occur in Set 19: no script snaps a unit
/// from inside its slot-change broadcast.
pub fn own_slot(w: &World, u: &ObjRef) -> Result<Pt, i64> {
    let Some(e) = actor(u) else { return Err(4) };
    let a = act!(e);
    let Some(c) = a.coord.get() else { return Err(3) };
    if !on_grid(w, c) {
        return Err(3);
    }
    if let Some(b) = a.board() {
        if b.alive().iter().any(|v| coord(v) == Some(c) && !Rc::ptr_eq(v, u)) {
            return Err(1);
        }
    }
    Ok(c)
}

/// The place of the unit's own slot, its height above the board with it: the grid is the one the unit's grid component names,
/// a bench as well as a board; its slot of the unit's coordinate (none: 3); the request goes to that slot's root in 3-D. A
/// champion Virtuoso, Cloning or Seraphine gives to the bench is hidden 100,000 up by SetLocation and brought back to its
/// bench slot by this.
fn own_slot_place(w: &World, u: &ObjRef) -> Result<((f64, f64), f64), i64> {
    if actor(u).is_some_and(|e| act!(e).coord.get().is_none()) {
        if let Some(Value::List(l)) = u.get(n!("@bench_seat")) {
            let l = l.borrow();
            let p = bench_slot_place(w, l[0].i().max(0) as usize, l[1].truthy(), l[2].i() as i32);
            return Ok(((p[0], p[1]), p[2] - BOARD_Z));
        }
    }
    let c = own_slot(w, u)?;
    Ok((w.centre_for(actor(u).and_then(|e| act!(e).board()).as_ref(), c), 0.0))
}

/// Put a unit on a hex of its board at once: a grid teleport request (Priority 4) through the grid component's move handle.
/// The unit stands on the hex's centre at once unless a live higher layer (a timeline move, Priority 9) holds its place,
/// then the place waits (PendingTeleport) until that layer goes. The handle's old move (a running step or roam) is
/// cancelled. Used by ResetLocationToCurrentCoord and SetCoordTeleportOnCurrentGrid.
pub fn grid_teleport(w: &World, u: &ObjRef, c: Pt) {
    let Some(e) = actor(u) else { return };
    let place = w.centre_for(act!(e).board().as_ref(), c);
    grid_teleport_to(w, u, place, 0.0);
}

/// The same to a slot's place, its height above the board with it.
fn grid_teleport_to(w: &World, u: &ObjRef, place: (f64, f64), z: f64) {
    // a teleport persists its location: the movement component's location store holds it (ActorN::loc_live)
    if let Some(e) = actor(u) {
        act!(e).loc_live.set(true);
    }
    let Some(e) = actor(u) else { return };
    crate::events::teleport(w.now.get(), act!(e).key.as_str());
    crate::world::turns_in_call(w, u);
    if crate::natives_tft::location_held(w, u, 4) {
        hold_place_at(w, u, place, z);
    } else {
        u.props_mut().shift_remove(&n!("@pending_teleport"));
        crate::natives_tft::grid_moved_to(w, u, place, z);
    }
    // (a request of any priority: when Jax's leap is aimed anew, the walk drops its first arrival; his spell puts him back
    // on his hex in the same frame, and the leap arrives inside that request)
    crate::natives_tft::moves_in_call(w, u);
    crate::natives_tft::cancel_step(w, u);
    crate::roaming::interrupt(w, u); // a roam on the same handle: OnInterrupted
}

/// A Priority-4 move's place that a live higher layer hides: it shows once that layer goes (PendingTeleport), unless a
/// newer move on the handle replaces it first. Grid teleports, and a step that arrives under such a layer (its layer
/// persists its location, natives_tft MoveToCoord::tick_task).
pub fn hold_place(w: &World, u: &ObjRef, place: (f64, f64)) {
    hold_place_at(w, u, place, 0.0);
}

fn hold_place_at(w: &World, u: &ObjRef, place: (f64, f64), z: f64) {
    let seq = w.part::<PendingSeq>("pending teleport seq");
    seq.0.set(seq.0.get() + 1);
    let mark = seq.0.get();
    u.set(n!("@pending_teleport"), Value::Int(mark));
    w.part::<PendingPlaces>("pending places").0.borrow_mut().insert(u.name, (place, z));
    crate::natives_tft::grid_moved_to(w, u, place, z);
    w.add_ticker(Rc::new(PendingTeleport { unit: u.clone(), place, z, mark, ticking: Cell::new(true) }));
}

pub fn place(w: &World, u: &ObjRef, c: Pt, mv: bool) -> i64 {
    let Some(e) = actor(u) else { return 1 };
    let a = act!(e);
    let Some(b) = a.board() else { return 1 };
    if !on_grid(w, c) {
        return 1;
    }
    // a unit with a tag of the grid's own list is refused, before the slot's holder is looked at. A combat's start puts
    // Damage.Status.Dead there and its end takes it off: a dead unit takes no hex while the combat runs, whatever
    // its script goes on with. One that asks for the slot it holds already has it: answered 0 before that test, nothing
    // changed (and the teleport that asked is made).
    if a.coord.get() != Some(c) && b.state.get() == 1 && a.asc.tags.has(n!("Damage.Status.Dead")) {
        return 5;
    }
    if b.alive().iter().any(|v| coord(v) == Some(c) && !Rc::ptr_eq(v, u)) {
        return 1;
    }
    a.set_coord(w, Some(c));
    a.shown.set(Some(c));
    if mv {
        crate::natives_tft::grid_moved(w, u, b.centre(w, c));
    }
    // No army refresh here: an army is refreshed only by the army subsystem's own lists (added, moved, deployed,
    // extracted), the actor subsystem's data change and the augment subsystem's list; a grid teleport and a slot's set or
    // clear tell none of them.
    0
}

// ---------------------------------------------------------------- armies
/// A player's army: an actor with an ability system of its own, standing on no hex and in no fight's list.
pub struct ArmyN {
    pub a: ActorN,
}

impl ExtObj for ArmyN {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn into_any(self: Rc<Self>) -> Rc<dyn std::any::Any> {
        self
    }
    fn type_name(&self) -> &'static str {
        "army"
    }
    fn actor(&self) -> Option<&ActorN> {
        Some(&self.a)
    }
}

pub fn new_army(w: &World, board: Option<&Rc<Board>>, team: i64) -> ObjRef {
    let (obj, a) = ActorN::make(w, n!("TFTArmy"), Name::new(&format!("Army_{team}")));
    a.team.set(team);
    // the sets of every army data (DA_DefaultPlayerArmy_19 and the 18 others of the image)
    for set in [n!("TFTLevelAttributes"), n!("TFTArmyAttributes"), n!("TFTCombatScoreTrackingAttributes")] {
        a.asc.add_set(set);
    }
    // the fight's counters of TFTArmyAttributes (asc.rs credit_army), from 0: traits listen to them; a player's
    // DamageDealtThisCombat is its opponent's DamageTakenThisCombat
    let counters = vec![n!("DamageDealtThisCombat"), n!("DamageTakenThisCombat"), n!("HealthHealedThisCombat"), n!("ShieldGainedThisCombat")];
    for nm in &counters {
        if !a.asc.has_attr(*nm) {
            a.asc.init_attr(*nm, 0.0, None);
        }
    }
    // back to 0 at the entry of every combat phase, for every army
    w.reset_at_combat(&a.asc, counters);
    *a.board.borrow_mut() = board.map(Rc::downgrade);
    a.left.set(true);
    a.coord.set(None);
    obj.set_ext(Rc::new(ArmyN { a }));
    w.actors.borrow_mut().push(obj.clone());
    // the augment subsystem hears every new army and makes its augment prop (augments.rs make_prop)
    crate::augments::make_prop(w, &obj);
    obj
}

pub fn is_army(o: &ObjRef) -> bool {
    o.ext::<ArmyN>().is_some()
}

/// A vector's (or struct's) number field.
fn vnum(v: &Value, key: Name, default: f64) -> f64 {
    match v.get(key) {
        Value::None => default,
        x => x.f(),
    }
}

/// The team of a fight's world that is a ghost's copy (engine_match.rs: the visitor of a ghost fight), if any.
#[derive(Default)]
pub struct GhostTeam(pub std::cell::Cell<Option<i64>>);

/// The ghost army while it stands (GetGhostArmy: the army copied to fill an odd player's seat; none once it is destroyed at
/// phase 12). Polymorph does nothing for it. A fight's board knows its ghost team (Board::ghost_team); a
/// fight tried outside the match's world has GhostTeam.
pub fn ghost_army(w: &World) -> Option<ObjRef> {
    let of = |b: &Rc<Board>, team: i64| {
        let army = b.armies.borrow().get(&team).cloned();
        army.or_else(|| b.all_units().into_iter().find(|u| actor(u).map_or(false, |e| act!(e).team.get() == team)).and_then(|u| army_of(w, &u)))
    };
    let boards = w.boards.borrow().clone();
    boards.iter().find_map(|b| of(b, b.ghost_team.get()?)).or_else(|| {
        let team = w.part::<GhostTeam>("ghost team").0.get()?;
        boards.iter().find_map(|b| of(b, team))
    })
}

pub fn army_of(w: &World, x: &ObjRef) -> Option<ObjRef> {
    if is_army(x) {
        return Some(x.clone());
    }
    let e = actor(x)?;
    if let Some(Value::Obj(a)) = x.props().get(&n!("@army")).cloned() {
        return Some(a); // a unit of an army set up outside a fight (planning_army)
    }
    // GetActorArmy: the actor's Owner chain walked up to the first TFTArmy (a pooled actor on the way: none). An item's
    // Owner is its holder (items.rs new_item: the outer), so its army is its holder's, on the bench too (Tactician's
    // Crown pays GetArmyForActor(self.Item)).
    if x.cls == n!("TFTItem") {
        // (one that was taken off its holder has no Owner: no army)
        let owner = x.outer.borrow().clone().filter(|h| actor(h).is_some());
        return owner.and_then(|h| army_of(w, &h));
    }
    let b = act!(e).board()?;
    let t = act!(e).team.get();
    if t == crate::natives_more::NO_ARMY {
        return None;
    }
    if let Some(a) = b.armies.borrow().get(&t) {
        // (a ghost army's True Damage prop too: its data lists no ability, and GA_TrueDamage19_Manager_C's SpawnProp ends
        // before it gives the prop its script when GetPlayerFromObject finds no player: the prop never reacts)
        return Some(a.clone());
    }
    let a = new_army(w, Some(&b), t);
    b.armies.borrow_mut().insert(t, a.clone());
    Some(a)
}

pub const BOARD: i64 = 1;
pub const BENCH: i64 = 2;
/// ETFTArmyLocation: None 0, Board 1, Bench 2, OffGrid 4, Sideboard 8
pub const OFF_GRID: i64 = 4;
/// A bench's slots: one row of 9 (BP_DefaultBench_C; GetDeployedBench below)
pub const BENCH_SLOTS: i32 = 9;

/// An army outside a fight carries its list of (actor, place, slot) itself.
pub fn army_entries(a: &ObjRef) -> Option<Vec<(ObjRef, i64, i64)>> {
    if !is_army(a) {
        return None;
    }
    let own = a.props().get(&n!("@actors")).cloned()?.items();
    // its anvils (army_items.rs), each on its own bench spot and where it joined the list
    let mut all = own;
    for x in a.props().get(&n!("@anvils")).cloned().unwrap_or(Value::None).items().into_iter().rev() {
        let (spot, after) = x.as_obj().map_or((-1, 0), |o| (o.get_n(n!("@spot")).i(), o.get_n(n!("@after")).i()));
        let at = (after.max(0) as usize).min(all.len());
        all.insert(at, Value::new_list(vec![x, int(if spot < 0 { OFF_GRID } else { BENCH }), int(spot)]));
    }
    Some(
        all.iter()
            .filter_map(|e| {
                let l = e.items();
                let o = l.first()?.as_obj()?.clone();
                if actor(&o).map_or(true, |x| act!(x).destroyed.get()) {
                    return None;
                }
                Some((o, l.get(1).map_or(0, |v| v.i()), l.get(2).map_or(0, |v| v.i())))
            })
            .collect(),
    )
}

/// The army's location of one of its actors (as TFTArmy::GetActorLocation: the army's entry for the actor; no entry: 0). An
/// army with its own list (a planning world): that list. A fight world's armies hold no list: the army's augment prop
/// (augments.rs: an OffGrid entry from OnArmyCreated) is OffGrid, a unit of the army's team standing on a hex of the board
/// is Board, one a script put off the grid in the fight (ride.rs put_off_grid: AddActor OffGrid) is OffGrid; anything else
/// 0 (bench units are not in a fight's world).
pub fn army_place(army: &ObjRef, x: &ObjRef) -> i64 {
    if let Some(own) = army_entries(army) {
        return own.iter().find(|t| Rc::ptr_eq(&t.0, x)).map_or(0, |t| t.1);
    }
    if army.props().get(&n!("@augment_prop")).and_then(|p| p.as_obj().cloned()).is_some_and(|p| Rc::ptr_eq(&p, x)) {
        return OFF_GRID;
    }
    let Some(e) = actor(x) else { return 0 };
    if team(x) != team(army) || act!(e).destroyed.get() {
        return 0;
    }
    if act!(e).coord.get().is_some() && !act!(e).left.get() {
        return BOARD;
    }
    if x.props().get(&n!("@off_grid")).is_some_and(|v| v.truthy()) {
        return OFF_GRID;
    }
    // (one that fell keeps its entry, on the Board, until the round ends)
    crate::natives_more::entry_of(x).filter(|(own, _)| Rc::ptr_eq(own, army)).map_or(0, |e| e.1)
}

/// The actor valid and not pooled, its owning army valid and not pooled, and the army's location of it the one asked.
fn at_army_location(w: &World, x: &Value, location: i64) -> bool {
    let Some(u) = x.as_obj().filter(|o| is_actor(o) && !crate::natives_more::pooled(o)).cloned() else { return false };
    let Some(army) = army_of(w, &u).filter(|x| !crate::natives_more::pooled(x)) else { return false };
    army_place(&army, &u) == location
}

/// An arena's two benches, from the arena's centre (40000 n, 0): the X of the slots, the Y of slot 0, the way to the next
/// slot, the slots' height (the bench root's plus the mesh's 4.1), the root's. At home BP_DefaultBench_C_1; the visitors'
/// BP_DefaultBench_C_0 is turned round. All eight arenas are alike. The place belongs to the arena's SKIN: these are the
/// default arena's.
const BENCHES: [(f64, f64, f64, f64, f64); 2] = [(-859.466186525775, -790.0, 185.0, 14.1, 10.0), (923.166259765625, 801.0, -185.0, 16.6, 12.5)];

/// Hex (0, 0) from its arena's centre (board_set19.json arenas.board_slots).
const HEX_ZERO: (f64, f64) = (-622.4355225826133, -578.9847415288032);

/// Where slot k of a bench stands, given where the arena's hex (0, 0) stands in the engine's frame.
fn bench_place(hex_zero: (f64, f64), home: bool, k: i32) -> [f64; 3] {
    let (x, y, step, z, _) = BENCHES[if home { 0 } else { 1 }];
    [hex_zero.0 - HEX_ZERO.0 + x, hex_zero.1 - HEX_ZERO.1 + y + step * k as f64, z]
}

/// Where bench slot k of an arena stands.
pub fn bench_slot_place(w: &World, arena: usize, home: bool, k: i32) -> [f64; 3] {
    bench_place(w.grid.position_for(arena, (0, 0)), home, k)
}

/// A unit stands on slot k of a bench, at the slot's height.
pub fn seat_on_bench(w: &World, u: &ObjRef, arena: usize, home: bool, k: i32) {
    let Some(e) = actor(u) else { return };
    let p = bench_slot_place(w, arena, home, k);
    act!(e).pos.set((p[0], p[1]));
    act!(e).pos_z.set(p[2] - BOARD_Z);
    // its own slot, until it stands on a board (own_slot_place)
    u.set(n!("@bench_seat"), Value::new_list(vec![int(arena as i64), b(home), int(k as i64)]));
}

/// A benched unit of a fight that has no army world of its players (one tried outside the match): an actor on its slot, with
/// no ability and no attribute, which flights overlap (Board::bench).
pub fn bench_actor(w: &World, board: &Rc<Board>, key: &str, data: &str, star: i64, team: i64, slot: i32) -> ObjRef {
    let u = crate::asc::ActorN::new(w, n!("TFTCharacter"), Name::new(key));
    let e = u.ext_ref().unwrap();
    let a = e.actor().unwrap();
    if let Some(d) = crate::units::find_data(w, data) {
        *a.data.borrow_mut() = Some(d);
    }
    a.team.set(team);
    a.star.set(star);
    seat_on_bench(w, &u, board.arena.get(), team == 0, slot);
    u.set(n!("@benched"), Value::Bool(true));
    board.bench.borrow_mut().push(u.clone());
    u
}

/// The middle of a bench's slots 0 and 8, at the height of the bench's own root (GetGridCenter: `grid_center`).
fn bench_center(hex_zero: (f64, f64), home: bool) -> Value {
    let (a, b) = (bench_place(hex_zero, home, 0), bench_place(hex_zero, home, BENCH_SLOTS - 1));
    vec3((a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, BENCHES[if home { 0 } else { 1 }].4)
}

/// The middle of a player's home bench (PlayerId N lives on arena N).
pub fn home_bench_center(w: &World, player: i64) -> Value {
    bench_center(w.grid.position_for(player.max(0) as usize, (0, 0)), true)
}

/// A bench slot (TFTGridSlot of BP_DefaultBench_C): Coord (Row 0, Col k) and Index k of the bench grid, at its place.
fn make_bench_slot(w: &World, k: i32, p: [f64; 3]) -> ObjRef {
    let o = w.make_obj(n!("TFTGridSlot"), Name::new(&format!("BenchSlot_{k}")), w.image.class_defaults(n!("TFTGridSlot")), None);
    o.set(n!("Coord"), st(&[("Row", int(0)), ("Col", int(k as i64))]));
    o.set(n!("Index"), int(k as i64));
    o.set(n!("@bench_col"), int(k as i64)); // a slot of a bench, not a board hex
    let asc = attach_slot_asc(w, &o);
    o.set_ext(Rc::new(SlotN { coord: (0, k), pos: (p[0], p[1]), z: p[2], board: None, asc, on_occupied: Default::default(), on_unoccupied: Default::default() }));
    o
}

/// An actor a timeline puts at a place of the world (a TFTChronoActor, a NiagaraActor; no unit): a thing with a place, as a slot
/// is, on no grid (chrono.rs, a spawn part).
pub fn place_actor(w: &World, class: Name, p: [f64; 3]) -> ObjRef {
    let o = w.make_obj(class, class, Rc::new(IndexMap::default()), None);
    put_place_actor(w, &o, p);
    o
}

/// Such an actor put at another place.
pub fn put_place_actor(w: &World, o: &ObjRef, p: [f64; 3]) {
    let asc = slot_of(o).map_or_else(|| attach_slot_asc(w, o), |s| s.asc.clone());
    o.set_ext(Rc::new(SlotN { coord: (-1, -1), pos: (p[0], p[1]), z: p[2], board: None, asc, on_occupied: Default::default(), on_unoccupied: Default::default() }));
}

/// A slot of a player's home bench (natives_gaps.rs GetHomeBench), one object per slot, where the bench stands beside its
/// arena (PlayerId N lives on arena N).
fn home_bench_slot(w: &World, bench: &ObjRef, k: i32) -> ObjRef {
    let key = Name::new(&format!("@bench_slot_{k}"));
    if let Some(Value::Obj(s)) = bench.get(key) {
        return s;
    }
    let s = make_bench_slot(w, k, bench_slot_place(w, bench.get_n(n!("@bench_of")).i().max(0) as usize, true, k));
    s.set(n!("@bench_of"), bench.get_n(n!("@bench_of")));
    bench.set(key, Value::Obj(s.clone()));
    s
}

/// The bench slot a unit of a match player's army stands on (a slot of its grid component as a hex is), in a planning.
fn bench_slot_of(w: &World, u: &ObjRef) -> Option<ObjRef> {
    let army = army_of(w, u)?;
    let shop = crate::natives_shop::shop_of_army(w, &army)?;
    let k = (0..BENCH_SLOTS).find(|k| shop.bench_actor(*k as i64).is_some_and(|x| Rc::ptr_eq(&x, u)))?;
    let bench = crate::natives_gaps::home_bench_of(w, &army)?;
    Some(home_bench_slot(w, &bench, k))
}

/// An army as it stands in a planning phase.
pub fn planning_army(
    w: &World,
    team_: i64,
    board_units: &[ObjRef],
    bench_units: &[ObjRef],
    attributes: &[(Name, f64)],
    last_fielded: &[Value],
    fight_board: bool,
    items: &[Name],
) -> ObjRef {
    let army = if fight_board && !board_units.is_empty() { army_of(w, &board_units[0]).unwrap() } else { new_army(w, None, team_) };
    let s = asc::asc_of(&army).unwrap();
    for (name, v) in attributes {
        s.init_attr(*name, *v, None);
    }
    let mut entries: Vec<Value> = Vec::new();
    for (i, u) in board_units.iter().enumerate() {
        entries.push(Value::new_list(vec![Value::Obj(u.clone()), int(BOARD), int(i as i64)]));
    }
    for (i, u) in bench_units.iter().enumerate() {
        entries.push(Value::new_list(vec![Value::Obj(u.clone()), int(BENCH), int(i as i64)]));
    }
    army.set(n!("@actors"), Value::new_list(entries));
    army.set(n!("@last_fielded"), Value::new_list(last_fielded.iter().map(copy_value).collect()));
    for u in board_units.iter().chain(bench_units.iter()) {
        asc::set_army(w, u, &army);
    }
    for name in items {
        crate::items::hold_item(w, &army, *name);
    }
    army
}

/// The actors an actor owns. An army: its units, then its augments and charms, then the items lying with it; a
/// unit: its items.
pub fn children_of(_w: &World, x: &ObjRef) -> Vec<ObjRef> {
    let items_of = |o: &ObjRef| -> Vec<ObjRef> {
        o.props()
            .get(&n!("@items"))
            .cloned()
            .unwrap_or(Value::None)
            .items()
            .into_iter()
            .filter_map(|i| i.as_obj().cloned())
            .filter(|i| !actor(i).map_or(false, |e| act!(e).destroyed.get()))
            .collect()
    };
    if is_army(x) {
        let e = actor(x).unwrap();
        let a = act!(e);
        let mut units: Vec<ObjRef> = match army_entries(x) {
            Some(own) => own.into_iter().map(|t| t.0).collect(),
            None => match a.board() {
                Some(b) => b.all_units().iter().filter(|u| team(u) == a.team.get() && !actor(u).map_or(true, |x| act!(x).destroyed.get())).cloned().collect(),
                None => Vec::new(),
            },
        };
        if let Some(b) = a.board() {
            units.extend(b.augment_actors.borrow().get(&a.team.get()).cloned().unwrap_or_default());
            units.extend(b.charm_actors.borrow().get(&a.team.get()).cloned().unwrap_or_default());
        }
        units.extend(items_of(x));
        return units;
    }
    if is_actor(x) {
        return items_of(x);
    }
    Vec::new()
}

#[derive(Default)]
pub struct RoundType(pub std::cell::Cell<Option<i64>>);

#[derive(Default)]
pub struct SlotModifierIds(pub std::cell::Cell<i64>);

fn slot_modifiers(army: &ObjRef) -> ListRef {
    let got = army.props().get(&n!("@slot modifiers")).cloned();
    match got {
        Some(Value::List(l)) => l,
        _ => {
            let l = Rc::new(RefCell::new(Vec::new()));
            army.set(n!("@slot modifiers"), Value::List(l.clone()));
            l
        }
    }
}

/// A modifier of the Board (Location 1) or the Bench (2) acts at once on the slot at its coordinate; any other location is
/// refused. The Bench is the one of the arena the army stands in: its own at home. An away army's bench in the other arena
/// is not in the engine: a bench's modifier stays on the home bench's slot during an away fight, where the game ends its
/// abilities and starts them on the other bench. 19.2 has one, Pandora's Bench, which acts in phase 5 alone.
fn give_slot_modifier(w: &World, army: &ObjRef, m: &Value) {
    let loc = match m.get(crate::n!("Location")) {
        Value::None => 0,
        v => v.i(),
    };
    if !m.get(crate::n!("bActive")).truthy() || !(loc == 1 || loc == BENCH) || !m.get(crate::n!("on")).is_none() {
        return;
    }
    let c = m.get(crate::n!("Coord"));
    let (row, col) = (getf(&c, "Row", 0.0) as i32, getf(&c, "Col", 0.0) as i32);
    let slot = if loc == BENCH {
        if !(0..BENCH_SLOTS).contains(&col) {
            return;
        }
        crate::natives_gaps::home_bench_of(w, army).map(|bench| home_bench_slot(w, &bench, col))
    } else {
        let Some(b) = actor(army).and_then(|e| act!(e).board()) else { return };
        slot_at(w, Some(&b), army_frame(army, (row, col)))
    };
    let (Some(slot), Value::Obj(data)) = (slot, m.get(crate::n!("SlotModifierData"))) else { return };
    set_field(m, "on", Value::Obj(slot.clone()));
    let ss = asc::asc_of(&slot).unwrap();
    // Slot modifiers grant their abilities directly onto the TFTGridSlot's own ability system
    // (GA_GenericTraitEmpoweredHex, etc.); the abilities listen to the slot's occupation delegates via
    // WaitForGridSlotOccupation.
    for ab in data.get_n(crate::n!("Abilities")).items() {
        if let Value::Obj(ab) = ab {
            let spec = ss.give_ability(w, ab.cls, 1, Some((*ab.defaults()).clone()), m.get(crate::n!("SourceActor")).as_obj().cloned());
            if let Some(spec) = spec {
                if let Value::List(l) = m.get(crate::n!("granted")) {
                    l.borrow_mut().push(Value::Ext(spec));
                }
            }
        }
    }
}

fn take_slot_modifier(w: &World, m: &Value) {
    if let Value::Obj(slot) = m.get(crate::n!("on")) {
        if let Some(ss) = asc::asc_of(&slot) {
            for g in m.get(crate::n!("granted")).items() {
                if let Some(spec) = g.as_ext().and_then(ext_as::<AbilitySpec>) {
                    ss.remove_ability(w, &spec);
                }
            }
        }
    }
    set_field(m, "on", Value::None);
    set_field(m, "granted", Value::new_list(Vec::new()));
}

/// The army's grid slot modifiers whose Lifetime ends at this phase entry: CombatOnly (2) when the new phase is not a combat
/// phase, EndOfRound (1) when the round's index changed; each is taken off its slot and leaves the list. Permanent stays.
pub fn end_slot_modifiers(w: &World, army: &ObjRef, combat: bool, round_changed: bool) {
    let list = slot_modifiers(army);
    let going: Vec<Value> = list
        .borrow()
        .iter()
        .filter(|m| {
            let lt = match m.get(crate::n!("Lifetime")) {
                Value::None => 0,
                v => v.i(),
            };
            (lt == crate::natives_more::COMBAT_ONLY && !combat) || (lt == crate::natives_more::END_OF_ROUND && round_changed)
        })
        .cloned()
        .collect();
    for m in going {
        take_slot_modifier(w, &m);
        let mut l = list.borrow_mut();
        if let Some(p) = l.iter().position(|x| is(x, &m)) {
            l.remove(p);
        }
    }
}

/// Toggle a slot modifier's activation by handle (used by TFTGridSlotModifierEffectComponent inhibition).
pub fn set_slot_modifier_active(w: &World, army: &ObjRef, id: i64, active: bool) {
    let mods = slot_modifiers(army).borrow().clone();
    for m in mods {
        if m.get(crate::n!("ActiveSlotModifierHandle")).get(crate::n!("GridSlotModifierId")).i() == id {
            set_field(&m, "bActive", b(active));
            if active {
                give_slot_modifier(w, army, &m);
            } else {
                take_slot_modifier(w, &m);
            }
        }
    }
}

/// A slot modifier that is not a script's (the slot-modifier effect component on a grid slot, target_effects.rs):
/// into `army`'s list at `coord` (the army's own frame, as Coord is), on the board (Location 1), given at once as
/// AddGridSlotModifier gives. Its id (GridSlotModifierId).
pub fn add_slot_modifier(w: &World, army: &ObjRef, coord: Pt, data: &ObjRef, source: Value) -> i64 {
    let ids = w.part::<SlotModifierIds>("slot modifier ids");
    ids.0.set(ids.0.get() + 1);
    let id = ids.0.get();
    let mut m: Fields = IndexMap::default();
    m.insert(n!("SlotModifierData"), Value::Obj(data.clone()));
    m.insert(n!("Coord"), st(&[("Row", int(coord.0 as i64)), ("Col", int(coord.1 as i64))]));
    m.insert(n!("Location"), int(1));
    m.insert(n!("SourceActor"), source);
    m.insert(n!("bActive"), b(true));
    m.insert(n!("ActiveSlotModifierHandle"), st(&[("GridSlotModifierId", int(id))]));
    m.insert(n!("on"), Value::None);
    m.insert(n!("granted"), Value::new_list(Vec::new()));
    let mv = Value::new_struct(m);
    slot_modifiers(army).borrow_mut().push(mv.clone());
    give_slot_modifier(w, army, &mv);
    id
}

/// The army stands on another board now (deployed for a fight, home again): each of its active slot modifiers leaves the old
/// board's slot and acts on the new one's (its abilities end there and start here).
pub fn reseat_slot_modifiers(w: &World, army: &ObjRef) {
    let mods = slot_modifiers(army).borrow().clone();
    for m in mods.iter().filter(|m| m.get(crate::n!("bActive")).truthy() && m.get(crate::n!("Location")).i() != BENCH) {
        take_slot_modifier(w, m);
        give_slot_modifier(w, army, m);
    }
}

/// The slot modifier `id` leaves `army`'s list, its abilities taken back (they end: K2_OnEndAbility).
pub fn remove_slot_modifier(w: &World, army: &ObjRef, id: i64) {
    let list = slot_modifiers(army);
    let at = list.borrow().iter().position(|m| m.get(crate::n!("ActiveSlotModifierHandle")).get(crate::n!("GridSlotModifierId")).i() == id);
    if let Some(p) = at {
        let m = list.borrow_mut().remove(p);
        take_slot_modifier(w, &m);
    }
}

/// The entries of an army's list that `out` names leave it, their abilities taken back.
fn drop_slot_modifiers(w: &World, army: &ObjRef, out: impl Fn(&Value) -> bool) {
    let list = slot_modifiers(army);
    let going: Vec<Value> = list.borrow().iter().filter(|m| out(m)).cloned().collect();
    for m in going {
        take_slot_modifier(w, &m);
        list.borrow_mut().retain(|x| !is(x, &m));
    }
}

/// CopyGridSlotModifiers, the last step of a ghost army's making: `to` gets a copy of every slot modifier of `from` but those
/// tagged Army.Actor.DoNotClone, with its place in the army (its hex on the board is where the ghost's units stand:
/// army_frame), its lifetime and whether it is on; its source becomes that actor's clone in the ghost army, the original
/// only when there is none, so the ghost's own abilities find their entries by source.
pub fn copy_slot_modifiers(w: &World, from: &ObjRef, to: &ObjRef) {
    let ids = w.part::<SlotModifierIds>("slot modifier ids");
    let clone_of = |src: &ObjRef| -> Option<ObjRef> {
        let all: Vec<ObjRef> = w.actors.borrow().clone();
        all.into_iter().find(|o| {
            matches!(o.props().get(&n!("CloneSource")), Some(Value::Obj(s)) if Rc::ptr_eq(s, src)) && !crate::natives_more::pooled(o) && army_of(w, o).is_some_and(|a| Rc::ptr_eq(&a, to))
        })
    };
    let mine: Vec<Value> = slot_modifiers(from).borrow().clone();
    for m in mine {
        if T::has(&T::names(&m.get(crate::n!("GameplayTags"))), n!("Army.Actor.DoNotClone"), false) {
            continue;
        }
        let Some(fields) = m.as_struct() else { continue };
        let mut f: Fields = fields.borrow().clone();
        ids.0.set(ids.0.get() + 1);
        f.insert(n!("ActiveSlotModifierHandle"), st(&[("GridSlotModifierId", int(ids.0.get()))]));
        f.insert(n!("on"), Value::None);
        f.insert(n!("granted"), Value::new_list(Vec::new()));
        if let Some(c) = m.get(crate::n!("SourceActor")).as_obj().and_then(clone_of) {
            f.insert(n!("SourceActor"), Value::Obj(c));
        }
        let copy = Value::new_struct(f);
        slot_modifiers(to).borrow_mut().push(copy.clone());
        give_slot_modifier(w, to, &copy);
    }
}

/// An army's slot coordinate from the board's (and back): team 1 sees the board turned round.
pub fn army_frame(army: &ObjRef, c: Pt) -> Pt {
    if team(army) == 0 {
        c
    } else {
        (7 - c.0, 6 - c.1)
    }
}

/// TFTAbilityTask_WaitForGridSlotOccupation: the slot is OptionalExternalTarget, else the ability's owning actor's; Activate
/// binds the slot's occupied and unoccupied delegates and, when the slot holds a unit now, tells OnOccupied(it) at once.
pub struct WaitSlotOccupation {
    base: TaskBase,
    slot: Option<ObjRef>,
    occ: RefCell<Option<SlotOccupantListener>>,
    unocc: RefCell<Option<SlotOccupantListener>>,
}
crate::task_obj!(WaitSlotOccupation, "WaitForGridSlotOccupation");

impl Task for WaitSlotOccupation {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let Some(s) = self.slot.as_ref().and_then(slot_of) else { return };
        let me = Rc::downgrade(&self);
        let f_occ: SlotOccupantListener = Rc::new(move |w: &World, u: &ObjRef| {
            if let Some(t) = me.upgrade() {
                if !t.base.ended.get() {
                    t.base.fire(w, n!("OnOccupied"), &[Value::Obj(u.clone())]);
                }
            }
        });
        let me = Rc::downgrade(&self);
        let f_unocc: SlotOccupantListener = Rc::new(move |w: &World, u: &ObjRef| {
            if let Some(t) = me.upgrade() {
                if !t.base.ended.get() {
                    t.base.fire(w, n!("OnUnoccupied"), &[Value::Obj(u.clone())]);
                }
            }
        });
        s.on_occupied.add(&f_occ);
        s.on_unoccupied.add(&f_unocc);
        *self.occ.borrow_mut() = Some(f_occ);
        *self.unocc.borrow_mut() = Some(f_unocc);
        let Some(bd) = s.board.as_ref().and_then(|b| b.upgrade()) else { return };
        let occ = bd.all_units().iter().find(|u| actor(u).map_or(false, |e| !act!(e).left.get() && act!(e).coord.get() == Some(s.coord))).cloned();
        if let Some(o) = occ {
            self.base.fire(w, n!("OnOccupied"), &[Value::Obj(o)]);
        }
    }
    fn cleanup(&self, _w: &World) {
        if let Some(s) = self.slot.as_ref().and_then(slot_of) {
            if let Some(f) = self.occ.borrow_mut().take() {
                s.on_occupied.remove(&f);
            }
            if let Some(f) = self.unocc.borrow_mut().take() {
                s.on_unoccupied.remove(&f);
            }
        }
    }
}

fn army_c(c: &Ctx) -> Option<ObjRef> {
    c.obj.as_ref().filter(|o| is_army(o)).cloned()
}

/// The base data of an entry; none for what is no actor.
fn base_of(x: &Value) -> Option<ObjRef> {
    x.as_obj().filter(|o| is_actor(o)).and_then(crate::natives_more::base_data)
}

/// Whether a data asset (or no data) is in a rule's list.
fn in_datas(d: &Option<ObjRef>, list: &[Value]) -> bool {
    list.iter().any(|x| match (d, x) {
        (Some(d), Value::Obj(o)) => Rc::ptr_eq(d, o),
        (None, Value::None) => true,
        _ => false,
    })
}

// ---------------------------------------------------------------- the strongest allies
/// The attribute sort: an entry without the attribute after one with it.
fn sort_by_attribute(data: &Rc<TargetData>, name: Option<Name>, highest: bool) {
    let got = |x: &Value| -> Option<f64> {
        let (a, nm) = (x_asc(x)?, name?);
        a.has_attr(nm).then(|| f32r(a.value(nm)))
    };
    let mut v: Vec<(Value, Option<f64>)> = data.actors.borrow().iter().map(|x| (x.clone(), got(x))).collect();
    stable_sort(&mut v, |x, y| match (x.1, y.1) {
        (None, _) => false,
        (_, None) => true,
        (Some(a), Some(b)) => {
            if highest {
                a > b
            } else {
                a < b
            }
        }
    });
    *data.actors.borrow_mut() = v.into_iter().map(|x| x.0).collect();
}

/// The fielded time sort: a unit on the board before one that is not. One that came in the fight is later than all that began
/// it, whatever clock theirs are of (natives_more::fielded).
fn sort_by_fielded(data: &Rc<TargetData>, latest: bool) {
    let when = |x: &Value| -> Option<(bool, f64)> {
        let o = x.as_obj()?;
        let e = actor(o)?;
        if is_army(o) || act!(e).board().is_none() {
            return None;
        }
        let has = |k: Name| o.props().get(&k).filter(|v| !v.is_none()).map(|v| v.f());
        let before = || has(crate::natives_more::fielded()).map(|t| (false, t));
        let since = || has(crate::natives_more::onto_board()).map(|t| (true, t));
        Some(before().or_else(since).unwrap_or((false, act!(e).list_index.get() as f64)))
    };
    let mut v: Vec<(Value, Option<(bool, f64)>)> = data.actors.borrow().iter().map(|x| (x.clone(), when(x))).collect();
    stable_sort(&mut v, |x, y| match (x.1, y.1) {
        (Some(a), Some(b)) => {
            if latest {
                a > b
            } else {
                a < b
            }
        }
        (a, b) => a.is_some() && b.is_none(),
    });
    *data.actors.borrow_mut() = v.into_iter().map(|x| x.0).collect();
}

/// The allies of the source with a tag go.
fn remove_allies_with_tag(data: &Rc<TargetData>, tag: Name) {
    let side = src_of(data).as_ref().map(team);
    keep_live(data, |x| !(is_actor_v(x) && side.is_some() && x_team(x) == side && x_asc(x).map_or(false, |a| a.tags.has(tag))));
}

/// STRENGTH ORDER: three stable sorts, the last the most important: fielded time, latest first; with `by_level` the star
/// level, highest first; the items: 2.5 for a holder of Thief's Gloves, else the number of its items that are neither
/// consumable nor reusable, most first. Then only the live, unpooled ones, each once.
fn strength_order(data: &Rc<TargetData>, by_level: bool) {
    if !td_valid(&data.source) {
        return;
    }
    sort_by_fielded(data, true);
    if by_level {
        sort_by_attribute(data, Some(n!("Level")), true);
    }
    let held = |x: &Value| -> f64 {
        let tags: Vec<Vec<Name>> =
            crate::items::items_of(x).iter().map(|i| crate::items::item_tags(actor(i).and_then(|e| act!(e).data.borrow().clone()).as_ref())).collect();
        if tags.iter().any(|t| T::has(t, n!("Item.Equippable.Item.ThiefsGloves"), false)) {
            return 2.5;
        }
        let used_up = |t: &Vec<Name>| T::has(t, n!("Item.Equippable.Consumable"), false) || T::has(t, n!("Item.Equippable.Reusable"), false);
        tags.iter().filter(|t| !used_up(t)).count() as f64
    };
    let mut v: Vec<(Value, f64)> = data.actors.borrow().iter().map(|x| (x.clone(), held(x))).collect();
    stable_sort(&mut v, |x, y| x.1 > y.1);
    data.actors.borrow_mut().clear();
    add(data, &v.into_iter().map(|x| x.0).collect::<Vec<Value>>());
}

/// The filter before it, in this order: a star level below `min_level` or above 999 goes, then the allies with one of the
/// tags, then who is of another BASE data than `base`, then who has not the trait.
fn strongest_filter(w: &World, data: &Rc<TargetData>, trait_: &Value, min_level: i64, base: &Value, tags: &[Name]) {
    keep_live(data, |x| !x_asc(x).map_or(false, |a| filter_passes(9, a.value(n!("Level")), min_level as f64, 999.0, 0.0)));
    for t in tags {
        remove_allies_with_tag(data, *t);
    }
    if let Value::Obj(b) = base {
        keep_live(data, |x| base_of(x).is_some_and(|d| Rc::ptr_eq(&d, b)));
    }
    if trait_.as_obj().is_some() {
        keep_live(data, |x| crate::traits::has_trait(w, x, trait_));
    }
}

/// All allies on a fresh data of the same source.
fn fresh_allies(w: &World, data: &Rc<TargetData>, include_source: bool, include_dead: bool) -> Rc<TargetData> {
    let fresh = Rc::new(TargetData { source: data.source.clone(), actors: RefCell::new(Vec::new()), locations: RefCell::new(Vec::new()) });
    let r = made_rule(w, n!("TFTAddAllAlliesTargetRule"), &[("bIncludeSource", b(include_source)), ("bIncludeDead", b(include_dead))]);
    evaluate_rule(w, &Value::Ext(fresh.clone()), &Value::Obj(r));
    fresh
}

fn register_strongest(w: &World) {
    // the filtered allies in strength order (by level only for one asked-for data), the first ReturnNUnits
    rule(w, &["TFTAddStrongestUnitsTargetRule"], |w, data, r| {
        if !td_valid(&data.source) {
            return;
        }
        let flag = |k: Name| r.get_n(k).truthy();
        let fresh = fresh_allies(w, data, flag(crate::n!("bIncludeSource")), flag(crate::n!("bIncludeDead")));
        let base = r.get_n(crate::n!("ActorDataRequired"));
        let min = match r.get_n(crate::n!("MinLevelRequirement")) {
            Value::None => 0,
            v => v.i(),
        };
        strongest_filter(w, &fresh, &r.get_n(crate::n!("TraitRequirement")), min, &base, &T::names(&r.get_n(crate::n!("TagsToIgnore"))));
        strength_order(&fresh, base.as_obj().is_some());
        let n = match r.get_n(crate::n!("ReturnNUnits")) {
            Value::None => 1, // the class's own default
            v => v.i().max(0) as usize,
        };
        let first: Vec<Value> = fresh.actors.borrow().iter().take(n).cloned().collect();
        add(data, &first);
    });
    // the BASE data of each ally, the source included and the dead not, each noted once in list order; the filter with the
    // one tag; in strength order by level the first unit of each noted data. An ally without a data stands for the strongest
    // of all by items and fielded time. The source is the army that asks (GA_TagStrongestOfEachUniqueUnit registers
    // GE_StrongestOfSkinTag with this rule): it is an entry too, the only one of its own data, so it comes first
    rule(w, &["TFTAddStrongestOfEachSkinTargetRule"], |w, data, _| {
        if !td_valid(&data.source) {
            return;
        }
        let data_of = |x: &Value| x.as_obj().filter(|o| is_army(o)).cloned().or_else(|| base_of(x));
        let same = |a: &Option<ObjRef>, b: &Option<ObjRef>| match (a, b) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let fresh = fresh_allies(w, data, true, false);
        let mut noted: Vec<Option<ObjRef>> = Vec::new();
        for x in fresh.actors.borrow().iter().filter(|x| td_valid(x) && is_actor_v(x)) {
            let d = data_of(x);
            if !noted.iter().any(|y| same(y, &d)) {
                noted.push(d);
            }
        }
        strongest_filter(w, &fresh, &Value::None, 0, &Value::None, &[n!("Champion.DoesNotCountAsGameplayChampion")]);
        let any = noted.iter().any(|d| d.is_none()).then(|| {
            let all = Rc::new(TargetData { source: fresh.source.clone(), actors: RefCell::new(fresh.actors.borrow().clone()), locations: RefCell::new(Vec::new()) });
            strength_order(&all, false);
            let first = all.actors.borrow().first().cloned();
            first
        });
        strength_order(&fresh, true);
        let picks: Vec<Value> = noted
            .iter()
            .filter_map(|d| match d {
                None => any.clone().flatten(),
                Some(_) => fresh.actors.borrow().iter().find(|x| same(&data_of(x), d)).cloned(),
            })
            .collect();
        add(data, &picks);
    });
}

// ---------------------------------------------------------------- rules
/// TFTAutoAttackTargetRule's pick for a source (the rule below; the line rules evaluate a fresh one).
fn aa_rule_target(w: &World, src: &ObjRef, ignore: bool) -> Option<ObjRef> {
    actor(src)?;
    // the rule only adds its pick to the target data; it never sets the unit's current target nor turns its face. The
    // unit's target is written later by GA_SetAATarget (SetSavedActorTargetWithRules, bShouldFaceTarget true), which faces
    // because the target changed then. Its keep test is aa_keep_test: reach and the deprioritized tag too, so a current
    // target pushed out of reach is searched again. A source off its hex is asked the same way.
    crate::natives_tft::aa_rule_pick(w, src, ignore).0
}

fn register_rules(w: &World) {
    register_strongest(w);
    rule(w, &["TFTAutoAttackTargetRule"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        let ignore = r.get_n(crate::n!("bIgnoreExistingAATarget")).truthy();
        let t = aa_rule_target(w, &src, ignore).map(Value::Obj).unwrap_or(Value::None);
        add(data, &[t]);
    });
    rule(w, &["TFTAddCurrentSavedTargetRule"], |_, data, _| {
        if let Some(src) = src_of(data) {
            let t = actor(&src).and_then(|e| act!(e).target()).map(Value::Obj).unwrap_or(Value::None);
            add(data, &[t]);
        }
    });
    rule(w, &["TFTAddSelfTargetRule"], |_, data, _| add(data, &[data.source.clone()]));
    rule(w, &["TFTAddOwnArmyTargetRule"], |w, data, _| {
        if let Some(src) = src_of(data) {
            if let Some(a) = army_of(w, &src) {
                add(data, &[Value::Obj(a)]);
            }
        }
    });
    rule(w, &["TFTAddAllAlliesTargetRule"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        if r.get_n(crate::n!("bIncludeSource")).truthy() {
            add(data, &[Value::Obj(src.clone())]);
        }
        let t = team(&src);
        keep(data, |x| x_team(x) == Some(t));
        // the army board's occupants (with bIncludeDead the army's actors too); a dead unit holds no slot
        let mut mine: Vec<ObjRef> = units_of(&src).into_iter().filter(|v| team(v) == t && !Rc::ptr_eq(v, &src)).collect();
        let ghost = || actor(&src).and_then(|e| act!(e).board()).is_some_and(|b| b.ghost_team.get() == Some(t));
        if w.replay_setup.get() && t == 1 && !ghost() {
            // a fight set up on its own puts a visiting army on the fight's hexes; what its traits and augments gave its units
            // they gave at home, in its own board's slots. A ghost army stands on the host's board before its traits and
            // augments start: the host's hexes
            mine.sort_by_key(|v| actor(v).map_or(i64::MAX, |e| act!(e).home_slot.get()));
            add_objs(data, mine);
        } else {
            add_objs(data, in_slot_order(mine, w));
        }
        if r.get_n(crate::n!("bIncludeDead")).truthy() {
            add_objs(data, army_units(&src).into_iter().filter(|v| !Rc::ptr_eq(v, &src)).collect());
        }
    });
    rule(w, &["TFTAddArmyBoardUnitsTargetRule"], |_, data, _| {
        if let Some(src) = src_of(data) {
            add_objs(data, army_units(&src));
        }
    });
    rule(w, &["TFTAddAllEnemiesTargetRule"], |w, data, _| {
        let Some(src) = src_of(data) else { return };
        let t = team(&src);
        keep(data, |x| x_team(x) != Some(t));
        add_objs(data, in_slot_order(enemies(&src), w));
    });
    rule(w, &["TFTAddAllUnitsTargetRule"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        if r.get_n(crate::n!("bIncludeSource")).truthy() {
            add(data, &[Value::Obj(src.clone())]);
        }
        let others: Vec<ObjRef> = units_of(&src).into_iter().filter(|v| !Rc::ptr_eq(v, &src)).collect();
        add_objs(data, in_slot_order(others, w));
    });
    rule(w, &["TFTAddAllArmiesTargetRule"], |w, data, _| {
        if src_of(data).is_none() {
            return;
        }
        let __held1: Vec<_> = w.boards.borrow().clone();
        for b in __held1 {
            let mut teams: Vec<i64> = b.all_units().iter().map(team).collect();
            teams.sort();
            teams.dedup();
            for t in teams {
                if let Some(one) = b.all_units().iter().find(|u| team(u) == t) {
                    if let Some(a) = army_of(w, one) {
                        add(data, &[Value::Obj(a)]);
                    }
                }
            }
        }
    });
    // the grid's occupants but the source in slot order, 3-D from the source's root: within ConeLength (a negative one:
    // nobody) and inside the cone round its facing. (No 19.2 script or object uses it.)
    rule(w, &["TFTAddAllUnitsInFacingConeTargetRule"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        let e = actor(&src).unwrap();
        if act!(e).board().is_none() {
            return;
        }
        let rv = Value::Obj(r.clone());
        let length = getf(&rv, "ConeLength", 0.0) as f32;
        if !(length >= 0.0) {
            return;
        }
        let inside = cone_edge(getf(&rv, "ConeAngle", 0.0));
        let (f, here) = (act!(e).forward.get(), root_place(&data.source));
        let others: Vec<ObjRef> = units_of(&src).into_iter().filter(|v| !Rc::ptr_eq(v, &src)).collect();
        let out = in_slot_order(others, w).into_iter().filter(|v| {
            let p = root_place(&Value::Obj(v.clone()));
            squared(p, here) <= (length * length) as f64 && inside([f.0, f.1, 0.0], unit_vector([p[0] - here[0], p[1] - here[1], p[2] - here[2]]))
        });
        add_objs(data, out.collect());
    });
    // The target cone: the source must be a live, unpooled actor with an army (else nothing); the cone's axis is
    // ConeTargetLocation - ConeStartPoint, normalized (equal points: nothing). Every occupant of the grid (a pooled one left
    // out) is taken when its root's offset from the start, d, has (float)|d|^2 <= ConeLength^2 (a negative ConeLength:
    // nobody) and its unit vector passes cone_edge (|d|^2 below 1e-8: the zero vector, 90 degrees). The occupants go by slot
    // index (row x cols + col), so the hits go in slot order (in_slot_order). The source is measured like any other.
    rule(w, &["TFTAddAllUnitsInTargetConeTargetRule"], |_w, data, r| {
        let Some(src) = src_of(data) else { return };
        if actor(&src).and_then(|e| act!(e).board()).is_none() {
            return;
        }
        let rv = Value::Obj(r.clone());
        let v3 = |k: &str| {
            let s = rv.get(Name::new(k));
            (getf(&s, "X", 0.0), getf(&s, "Y", 0.0), getf(&s, "Z", 0.0))
        };
        let (start, end) = (v3("ConeStartPoint"), v3("ConeTargetLocation"));
        let length = getf(&rv, "ConeLength", 0.0) as f32;
        if start == end || !(length >= 0.0) {
            return;
        }
        let mut axis = [end.0 - start.0, end.1 - start.1, end.2 - start.2];
        let n = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
        if n > 9.99999993922529e-09 {
            let k = 1.0 / n.sqrt();
            axis = axis.map(|x| x * k);
        }
        let inside = cone_edge(getf(&rv, "ConeAngle", 0.0));
        let out = in_slot_order(units_of(&src), _w).into_iter().filter(|v| {
            // the unit's root height: the board's plus its lift (True Damage Akali hanging 250 up in her shroud detonate is
            // out of Camille's cone)
            let p = root_place(&Value::Obj(v.clone()));
            let d = [p[0] - start.0, p[1] - start.1, p[2] - start.2];
            (((d[1] * d[1] + d[0] * d[0]) + d[2] * d[2]) as f32) <= length * length && inside(axis, unit_vector(d))
        });
        add_objs(data, out.collect());
    });
    rule(w, &["TFTAddHexesWithinHexRangeTargetRule"], |w, data, r| {
        // (the middle is the grid's own search from the place named or from the source's)
        let (Some((board, here, at)), Some(source)) = (source_stand(data), data.source.as_obj()) else { return };
        if !finds_board(w, source, here) {
            return;
        }
        let lo = r.get_n(crate::n!("LocationOverride"));
        let Some(centre) = nearest_slot(w, if has_override(&lo) { pos_of(&lo) } else { Some(at) }, &[]) else { return };
        let mut taken: Vec<Pt> = board.alive().into_iter().filter_map(|v| coord(&v)).collect();
        let maxd = r.get_n(crate::n!("MaxHexDistance")).i() as i32;
        let (occ, unocc) = (r.get_n(crate::n!("bIncludeOccupied")).truthy(), r.get_n(crate::n!("bIncludeUnoccupied")).truthy());
        // the source's own hex is free only where free hexes are asked for; with occupied ones alone it stays taken
        if unocc && r.get_n(crate::n!("bTreatSourceHexAsUnoccupied")).truthy() {
            if let Some(sc) = here {
                taken.retain(|c| *c != sc);
            }
        }
        let mut out = Vec::new();
        for c in &w.slots {
            if hexdist(centre, *c) <= maxd {
                let occupied = taken.contains(c);
                if (occupied && occ) || (!occupied && unocc) {
                    if let Some(sl) = slot_at(w, Some(&board), *c) {
                        out.push(sl);
                    }
                }
            }
        }
        add_objs(data, out);
    });
    rule(w, &["TFTAddAllHexesTargetRule"], |w, data, r| {
        let (Some((board, here, _)), Some(source)) = (source_stand(data), data.source.as_obj()) else { return };
        if !finds_board(w, source, here) && !r.get_n(crate::n!("bFallbackToArmyBoard")).truthy() {
            return;
        }
        add_objs(data, w.slots.iter().filter_map(|c| slot_at(w, Some(&board), *c)).collect());
    });
    rule(w, &["TFTAddAllUnoccupiedHexesTargetRule"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        let e = actor(&src).unwrap();
        let Some(board) = act!(e).board() else { return };
        // a character's own grid alone, none when it stands on no hex; another actor's army's deployed board
        if act!(e).coord.get().is_none() && w.image.is_a(src.cls, n!("TFTCharacter")) {
            return;
        }
        let taken: Vec<Pt> = units_of(&src).iter().filter_map(coord).collect();
        add_objs(data, w.slots.iter().filter(|c| !taken.contains(c)).filter_map(|c| slot_at(w, Some(&board), *c)).collect());
        if r.get_n(crate::n!("bIncludeSourceActorHex")).truthy() {
            if let Some(sc) = act!(e).coord.get() {
                add_objs(data, slot_at(w, Some(&board), sc).into_iter().collect());
            }
        }
    });
    rule(w, &["TFTAddActorsThatStartCombatInRowsTargetRule"], |w, data, r| {
        let Some(src) = src_of(data) else { return };
        let half = (w.grid.rows / 2) as i64;
        let rows: Vec<i64> = r.get_n(crate::n!("Rows")).items().iter().map(|x| half - x.i()).collect();
        let out_too = r.get_n(crate::n!("bIncludeOutOfCombat")).truthy();
        let cols = w.grid.cols as i64;
        let units: Vec<ObjRef> = army_units(&src)
            .into_iter()
            .filter(|v| {
                let a = actor(v).unwrap();
                rows.contains(&act!(a).home_slot.get().div_euclid(cols)) && (out_too || act!(a).asc.tags.has(n!("Combat.InCombat")))
            })
            .collect();
        add_objs(data, units);
    });
    rule(w, &["TFTAddCarouselUnitsTargetRule"], |_, _, _| {});
    // the tactician of the source's army (tactician.rs)
    rule(w, &["TFTAddOwnTacticianTargetRule"], |w, data, _| {
        let army = src_of(data).and_then(|src| army_of(w, &src));
        add_objs(data, army.and_then(|a| crate::tactician::of_army(w, &a)).into_iter().collect());
    });
    // the source's army's bench units, for an army outside a fight
    rule(w, &["TFTAddBenchUnitsTargetRule"], |w, data, _| {
        let Some(src) = src_of(data) else { return };
        let Some(army) = army_of(w, &src) else { return };
        let Some(own) = army_entries(&army) else { return };
        let bench: Vec<ObjRef> = own.into_iter().filter(|(_, place, _)| *place == BENCH).map(|(u, _, _)| u).collect();
        if !bench.is_empty() {
            add_objs(data, bench);
        }
    });
    rule(w, &["TFTAddAlliesIfSpecifiedChampionRule"], |w, data, r| {
        let dv = Value::Ext(data.clone());
        let r1 = made_rule(w, n!("TFTAddAllAlliesTargetRule"), &[("bIncludeSource", b(r.get_n(crate::n!("bIncludeSource")).truthy())), ("bIncludeDead", b(r.get_n(crate::n!("bIncludeDead")).truthy()))]);
        evaluate_rule(w, &dv, &Value::Obj(r1));
        let r2 = made_rule(
            w,
            n!("TFTRemoveIfNotSpecifiedChampionTargetRule"),
            &[("ChampDataAsset", r.get_n(crate::n!("ChampDataAsset"))), ("bUseBaseData", b(r.get_n(crate::n!("bUseBaseData")).truthy()))],
        );
        evaluate_rule(w, &dv, &Value::Obj(r2));
    });
    // ---- remove rules
    rule(w, &["TFTRemoveSourceTargetRule"], |_, data, _| {
        let s = data.source.clone();
        keep(data, |x| !is(x, &s));
    });
    rule(w, &["TFTRemoveIfAllyTargetRule"], |_, data, _| {
        if let Some(src) = src_of(data) {
            let t = team(&src);
            keep_live(data, |x| x_team(x) != Some(t));
        }
    });
    rule(w, &["TFTRemoveIfEnemyTargetRule"], |w, data, _| {
        if let Some(src) = src_of(data) {
            if army_of(w, &src).is_some() {
                let t = team(&src);
                keep_live(data, |x| x_team(x) == Some(t));
            }
        }
    });
    // Set 19 (Rakan's clones, Ocean Song's instruments, Demon Vision): the source must be an unpooled TFTCharacter on a
    // grid; each of the grid's slots in its list order, unpooled, droppable for the source's player (the slot's row <=
    // (GridRows - 1) / 2 and the grid's owner that player) and with no occupant, or a pooled one, is added. The engine's
    // grid: a fight's board is the home player's (team 0; the away team finds none), a planning world's board the army's own.
    rule(w, &["TFTAddDroppableUnoccupiedHexesTargetRule"], |w, data, _| {
        let Some(src) = src_of(data) else { return };
        let Some(board) = actor(&src).and_then(|e| act!(e).board()) else { return };
        let own = team(&src) == 0 || army_of(w, &src).is_some_and(|a| army_entries(&a).is_some());
        if !own {
            return;
        }
        let taken: Vec<Pt> = board.alive().iter().filter_map(coord).collect();
        let mut out = Vec::new();
        for r in 0..=((w.grid.rows - 1) / 2) {
            for c in 0..w.grid.cols {
                if !taken.contains(&(r, c)) {
                    if let Some(s) = slot_at(w, Some(&board), (r, c)) {
                        out.push(s);
                    }
                }
            }
        }
        add_objs(data, out);
    });
    // Set 19 (Strange Duet): while targets are left, the last one starts a group (without a grid it leaves the list); every
    // target at hex distance 1 from a group member joins it; a group of fewer than MinGroupSize or more than MaxGroupSize
    // leaves the target data.
    rule(w, &["TFTRemoveIfNotInGroupTargetRule"], |_, data, r| {
        let (lo, hi) = (r.get_n(crate::n!("MinGroupSize")).i(), r.get_n(crate::n!("MaxGroupSize")).i());
        let mut left: Vec<(Value, Option<Pt>)> = data.actors.borrow().iter().map(|x| (x.clone(), coord_of(x))).collect();
        let mut gone: Vec<Value> = Vec::new();
        while let Some((seed, at)) = left.pop() {
            let Some(at) = at else { continue };
            let mut group: Vec<(Value, Pt)> = vec![(seed, at)];
            let mut k = 0;
            while k < group.len() {
                let here = group[k].1;
                let (near, far): (Vec<_>, Vec<_>) = left.drain(..).partition(|(_, c)| c.is_some_and(|c| crate::board::hexdist(here, c) == 1));
                left = far;
                group.extend(near.into_iter().map(|(v, c)| (v, c.unwrap())));
                k += 1;
            }
            let n = group.len() as i64;
            if n < lo || hi < n {
                gone.extend(group.into_iter().map(|(v, _)| v));
            }
        }
        if !gone.is_empty() {
            // (only live, unpooled members are looked for: a pooled one of a bad group stays)
            keep_live(data, |x| !gone.iter().any(|g| is(g, x)));
        }
    });
    // Set 19 (Aim High): each target: an actor with a player, its shop subsystem and its data (any missing: kept); the
    // data's shop cost when the shop has one for it: removed when below CostRangeMinimum or above CostRangeMaximum; no cost:
    // removed. The cost is the data's base cost: its ShopComponent's CostAmount at level 1, no player's modifier:
    // tables::shop_cost.
    rule(w, &["TFTRemoveIfCostNotInRangeTargetRule"], |w, data, r| {
        let (lo, hi) = (r.get_n(crate::n!("CostRangeMinimum")).i() as f32, r.get_n(crate::n!("CostRangeMaximum")).i() as f32);
        keep_live(data, |x| {
            let Some(d) = x.as_obj().and_then(actor).and_then(|e| act!(e).data.borrow().clone()) else { return true };
            match crate::tables::shop_cost(w, &d) {
                Some((c, _)) => {
                    let c = c as f32;
                    !(c < lo || hi < c)
                }
                None => false,
            }
        });
    });
    // Set 19: a target that is a TFTActor whose data is in ActorDataArray goes (Evelynn's passive, Dr. Mundo's data). That
    // data is the BASE data (natives_more::base_data), not a form pushed over it; an entry that is no actor has none
    rule(w, &["TFTRemoveMatchingActorDataTargetRule"], |_, data, r| {
        let want = r.get_n(crate::n!("ActorDataArray")).items();
        keep(data, |x| !in_datas(&base_of(x), &want));
    });
    // Set 19: each target's active effects whose class is GameplayEffect. One without any before one with (after it when
    // bHighestDurationsFirst). Both with: each one's remaining time, in single precision, duration - (now - start) (an
    // infinite effect's -1: -1), the least of them (from FLT_MAX) or with bAggregateActiveEffectsDurations their sum (from
    // 0); a < b, or with bHighestDurationsFirst a > b. Renata's spell, Thresh's passive.
    rule(w, &["TFTSortByRemainingEffectDurationTargetRule"], |w, data, r| {
        let cls = r.get_n(crate::n!("GameplayEffect")).class_name();
        let highest = r.get_n(crate::n!("bHighestDurationsFirst")).truthy();
        let sum = r.get_n(crate::n!("bAggregateActiveEffectsDurations")).truthy();
        let now = w.now.get() as f32;
        let left = |x: &Value| -> Option<f32> {
            let s = x_asc(x)?;
            let effs: Vec<Rc<crate::asc::Eff>> = s.effects.borrow().values().filter(|e| !e.removed.get() && Some(e.spec.cls) == cls).cloned().collect();
            if effs.is_empty() {
                return None;
            }
            let one = |e: &Rc<crate::asc::Eff>| {
                let d = if crate::asc::fnum(&e.spec.defn, crate::n!("DurationPolicy"), 0.0) as i64 == crate::asc::INFINITE { -1.0 } else { e.duration.get() as f32 };
                if d == -1.0 {
                    -1.0
                } else {
                    d - (now - e.start.get() as f32)
                }
            };
            Some(if sum { effs.iter().map(one).sum() } else { effs.iter().map(one).fold(f32::MAX, |m, v| if m <= v { m } else { v }) })
        };
        let mut v: Vec<(Value, Option<f32>)> = data.actors.borrow().iter().map(|x| (x.clone(), left(x))).collect();
        stable_sort(&mut v, |a, b| match (a.1, b.1) {
            (None, None) => highest,
            (None, Some(_)) => !highest,
            (Some(_), None) => highest,
            (Some(fa), Some(fb)) => {
                if highest {
                    fa != fb && fa >= fb
                } else {
                    fa < fb
                }
            }
        });
        *data.actors.borrow_mut() = v.into_iter().map(|x| x.0).collect();
    });
    rule(w, &["TFTRemoveIfHasTagTargetRule"], |_, data, r| {
        let t = T::name_of(&r.get_n(crate::n!("TagToRemove")));
        keep(data, |x| !x_asc(x).map_or(false, |a| a.tags.has(t)));
    });
    rule(w, &["TFTRemoveIfNotHasTagTargetRule"], |_, data, r| {
        let t = T::name_of(&r.get_n(crate::n!("TagToCheck")));
        keep_live(data, |x| x_asc(x).map_or(true, |a| a.tags.has(t)));
    });
    rule(w, &["TFTRemoveAlliesWithTagTargetRule"], |_, data, r| {
        remove_allies_with_tag(data, T::name_of(&r.get_n(crate::n!("TagToCheck"))));
    });
    rule(w, &["TFTRemoveEnemiesWithTagTargetRule"], |_, data, r| {
        let (src, t) = (src_of(data), T::name_of(&r.get_n(crate::n!("TagToCheck"))));
        let st_ = src.as_ref().map(team);
        keep_live(data, |x| !(is_actor_v(x) && st_.is_some() && x_team(x) != st_ && x_asc(x).map_or(false, |a| a.tags.has(t))));
    });
    rule(w, &["TFTRemoveIfMatchesTagRequirements"], |_, data, r| {
        let req = r.get_n(crate::n!("TagRequirements"));
        keep(data, |x| !x_asc(x).map_or(false, |a| meets(&a, &req)));
    });
    rule(w, &["TFTRemoveIfNotMatchesTagRequirements"], |_, data, r| {
        let req = r.get_n(crate::n!("TagRequirements"));
        keep(data, |x| x_asc(x).map_or(false, |a| meets(&a, &req)));
    });
    rule(w, &["TFTRemoveIfDistanceGreaterThanTargetRule", "TFTRemoveIfDistanceLessThanTargetRule"], |w, data, r| {
        let src = src_of(data);
        let lo = r.get_n(crate::n!("LocationOverride"));
        let origin = if has_override(&lo) {
            pos_of(&lo).unwrap_or((0.0, 0.0))
        } else {
            src.as_ref().and_then(|s| pos_of(&Value::Obj(s.clone()))).unwrap_or((0.0, 0.0))
        };
        let limit = f32r(getf(&Value::Obj(r.clone()), "Distance", 0.0));
        let greater = w.image.is_a(r.cls, n!("TFTRemoveIfDistanceGreaterThanTargetRule"));
        keep_live(data, |x| {
            // squares on the ground in doubles; below 0 everything is farther
            let q = pos_of(x).unwrap_or((0.0, 0.0));
            let d = (origin.0 - q.0) * (origin.0 - q.0) + (origin.1 - q.1) * (origin.1 - q.1);
            if greater {
                !(limit < 0.0 || limit * limit < d)
            } else {
                !(limit >= 0.0 && d < limit * limit)
            }
        });
    });
    // (no 19.2 script or object uses it): Direction made a unit vector (one with no part above 1e-4, a Length not above 0 or
    // an Angle outside 0 .. 180: nothing removed); an entry farther than Length goes, one at Origin stays, one behind goes,
    // else dot * dot < cos * cos * d2 in floats goes
    rule(w, &["TFTRemoveIfNotInConeTargetRule"], |_, data, r| {
        let rv = Value::Obj(r.clone());
        let (from, dir) = (v3(&r.get_n(crate::n!("Origin"))), unit_vector(v3(&r.get_n(crate::n!("Direction")))));
        let (length, angle) = (getf(&rv, "Length", 0.0) as f32, getf(&rv, "Angle", 0.0) as f32);
        if dir.iter().all(|c| c.abs() <= 9.999999747378752e-05) || length <= 0.0 || angle <= 0.0 || angle >= 180.0 {
            return;
        }
        let edge = cosf(angle * 0.5 * 0.017453292);
        keep_live(data, |x| {
            let p = root_place(x);
            let (dx, dy, dz) = (p[0] - from[0], p[1] - from[1], p[2] - from[2]);
            let d2 = ((dx * dx + dy * dy) + dz * dz) as f32;
            if length * length < d2 {
                return false;
            }
            if d2 <= 9.999999e-9 {
                return true;
            }
            let dot = ((dx * dir[0] + dy * dir[1]) + dz * dir[2]) as f32;
            dot >= 0.0 && dot * dot >= edge * edge * d2
        });
    });
    // measured from the source's hex, or when it stands on none from the nearest slot nobody stands on; from the place
    // named, its nearest slot; an entry on no hex counts as at (-1, -1), so it stays only near the corner (0, 0)
    fn within(data: &Rc<TargetData>, r: &ObjRef, centre: Pt) {
        let limit = r.get_n(crate::n!("MaxHexDistance")).i() as i32;
        keep_live(data, |x| hexdist(centre, coord_of(x).unwrap_or((-1, -1))) <= limit);
    }
    rule(w, &["TFTRemoveIfHexDistanceFromUnitGreaterThanTargetRule"], |w, data, r| {
        let Some((bd, here, at)) = source_stand(data) else { return };
        let centre = here.or_else(|| {
            let taken: Vec<Pt> = bd.alive().iter().filter_map(coord).collect();
            nearest_slot(w, Some(at), &taken)
        });
        if let Some(centre) = centre {
            within(data, r, centre);
        }
    });
    rule(w, &["TFTRemoveIfNotMatchesCostTargetRule"], |w, data, r| {
        let want = r.get_n(crate::n!("Cost")).i() as f64;
        let currency = attr_name(&r.get_n(crate::n!("Currency")));
        keep_live(data, |x| {
            let Some(o) = x.as_obj().filter(|o| is_actor(o)) else { return true };
            // (an entry without data stays)
            let Some(d) = actor(o).and_then(|e| act!(e).data.borrow().clone()).map(Value::Obj) else { return true };
            match base_cost(w, &d) {
                Some((c, cur)) => cur == currency && f32r(c) == f32r(want),
                None => false,
            }
        });
    });
    rule(w, &["TFTRemoveIfHexDistanceFromLocationGreaterThanTargetRule"], |w, data, r| {
        // the grid of the source's combat (the unit on a combat's list or among those who left it, not one waiting to join),
        // with bFallbackToArmyBoard else its army's; none: nothing goes
        let fights = src_of(data).is_some_and(|s| actor(&s).and_then(|e| act!(e).board()).is_some_and(|b| b.state.get() != 0 && !b.off_list(&s)));
        if !fights && !r.get_n(crate::n!("bFallbackToArmyBoard")).truthy() {
            return;
        }
        match nearest_slot(w, pos_of(&r.get_n(crate::n!("TargetLocation"))), &[]) {
            Some(centre) => within(data, r, centre),
            None => keep_live(data, |_| false),
        }
    });
    rule(w, &["TFTRemoveIfNotWithinAttackableRangeTargetRule"], |w, data, _| {
        let src = src_of(data);
        keep_live(data, |x| match (x.as_obj().filter(|o| is_actor(o)), &src) {
            (Some(o), Some(s)) => in_reach(w, s, Some(o)),
            _ => false,
        });
    });
    // the class's own filter, or the four that fill it (their numbers at level 0; no 19.2 data or script names the
    // not-equals rule's number)
    let of_filter = ["TFTRemoveIfMatchingAttributeFilter", "TFTRemoveIfAttributeLessThan", "TFTRemoveIfAttributeGreaterThan", "TFTRemoveIfAttributeOutsideRange", "TFTRemoveIfAttributeNotEquals"];
    rule(w, &of_filter, |w, data, r| {
        let f = r.get_n(crate::n!("Filter"));
        let (mut name, mut op) = (attr_name(&f.get(crate::n!("Attribute"))), match f.get(crate::n!("Operation")) {
            Value::None => 0,
            v => v.i(),
        });
        let (mut lo, mut hi, mut eq) = (getf(&f, "MinValue", 0.0), getf(&f, "MaxValue", 0.0), getf(&f, "EqualValue", 0.0));
        if r.cls == n!("TFTRemoveIfAttributeOutsideRange") {
            name = attr_name(&r.get_n(crate::n!("Attribute")));
            op = if r.get_n(crate::n!("bInclusive")).truthy() { 8 } else { 9 };
            (lo, hi) = (scalable(w, &r.get_n(crate::n!("MinValue")), 0.0), scalable(w, &r.get_n(crate::n!("MaxValue")), 0.0));
        } else if r.cls == n!("TFTRemoveIfAttributeNotEquals") {
            name = attr_name(&r.get_n(crate::n!("Attribute")));
            op = 1;
            eq = scalable(w, &r.get_n(crate::n!("Value")), 0.0);
        } else if w.image.is_a(r.cls, n!("TFTRemoveIfAttributeGreaterThan")) {
            name = attr_name(&r.get_n(crate::n!("Attribute")));
            op = if r.get_n(crate::n!("bInclusive")).truthy() { 3 } else { 2 };
            lo = scalable(w, &r.get_n(crate::n!("MinValue")), 0.0);
        } else if w.image.is_a(r.cls, n!("TFTRemoveIfAttributeLessThan")) {
            name = attr_name(&r.get_n(crate::n!("Attribute")));
            op = if r.get_n(crate::n!("bInclusive")).truthy() { 5 } else { 4 };
            hi = scalable(w, &r.get_n(crate::n!("MaxValue")), 0.0);
        }
        let Some(name) = name.filter(|n| !n.as_str().is_empty() && n.as_str() != "None") else { return };
        keep_live(data, |x| !x_asc(x).map_or(false, |a| filter_passes(op, a.value(name), lo, hi, eq)));
    });
    rule(w, &["TFTRemoveIfIsClassTargetRule"], |_, data, r| {
        let classes: Vec<Name> = r.get_n(crate::n!("ClassesToRemove")).items().iter().filter_map(|c| c.class_name()).collect();
        keep_live(data, |x| !x.as_obj().map_or(false, |o| classes.contains(&o.cls)));
    });
    rule(w, &["TFTRemoveIfNotInArmy"], |w, data, _| {
        // the source's army's entries at ANY location (board, bench, off the grid), live and unpooled. An army with its own
        // list: that list. A fight world's armies hold none: the fight's units of the team, the fallen and what stands off the
        // grid included, but for what a script took out of the army (TFTArmy::RemoveActor: Jhin's passive, Dummify), which
        // still stands
        let Some(src) = src_of(data) else { return };
        let Some(army) = army_of(w, &src) else { return };
        let mine: Vec<ObjRef> = match army_entries(&army) {
            Some(own) => own.into_iter().map(|t| t.0).collect(),
            None => {
                let Some(b) = actor(&src).and_then(|e| act!(e).board()) else { return };
                let t = team(&src);
                b.all_units().into_iter().filter(|v| team(v) == t && !crate::natives_more::pooled(v) && v.props().get(&n!("@out_of_army")).is_none()).collect()
            }
        };
        keep_live(data, |x| x.as_obj().map_or(false, |o| mine.iter().any(|m| Rc::ptr_eq(m, o))));
    });
    // an entry that is no actor goes; else its data - with bUseBaseData its base data (natives_more::base_data: under a
    // pushed form such as Sona's, Seraphine's or K/DA's Star Power), else its live data - must be ChampDataAsset
    rule(w, &["TFTRemoveIfNotSpecifiedChampionTargetRule"], |_, data, r| {
        let want = r.get_n(crate::n!("ChampDataAsset"));
        let use_base = r.get_n(crate::n!("bUseBaseData")).truthy();
        keep_live(data, |x| {
            x.as_obj().and_then(|o| actor(o).map(|e| (o, e))).map_or(false, |(o, e)| {
                let d = if use_base { crate::natives_more::base_data(o) } else { act!(e).data.borrow().clone() };
                match (&d, &want) {
                    (Some(d), Value::Obj(wn)) => Rc::ptr_eq(&crate::data_modifiers::asset(d), wn),
                    (None, Value::None) => true,
                    _ => false,
                }
            })
        });
    });
    // (the base data too; an entry that is no actor goes)
    rule(w, &["TFTRemoveNonmatchingActorDataTargetRule"], |_, data, r| {
        let want = r.get_n(crate::n!("ActorDataArray")).items();
        keep(data, |x| x.as_obj().is_some_and(is_actor) && in_datas(&base_of(x), &want));
    });
    // (the actors of the other data, through the library's array remove)
    rule(w, &["TFTRemoveSpecifiedListTargetRule"], |_, data, r| remove_actors(data, &targets_of(&r.get_n(crate::n!("ActorsToRemove")))));
    rule(w, &["TFTRemoveActorsByCoordsRule"], |_, data, r| {
        let listed: Vec<Pt> = r.get_n(crate::n!("Coordinates")).items().iter().map(coord_tuple).collect();
        let on_them = r.get_n(crate::n!("RemovalMode")).i() == 1;
        keep_live(data, |x| coord_of(x).map_or(false, |c| listed.contains(&c)) != on_them);
    });
    // the first live, unpooled entry of each BASE data stays (an entry that is no actor: none); a gone or pooled one is not
    // asked, stays, and its data is not noted. An actor that stands twice goes whole: its second entry finds its data noted
    rule(w, &["TFTRemoveIfNotUniqueActorData"], |_, data, _| {
        let mut seen: Vec<Option<ObjRef>> = Vec::new();
        let mut out: Vec<Value> = Vec::new();
        for x in data.actors.borrow().iter().filter(|x| td_valid(x)) {
            let d = base_of(x);
            let dup = seen.iter().any(|s| match (s, &d) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            });
            if dup {
                out.push(x.clone());
            } else {
                seen.push(d);
            }
        }
        keep_live(data, |x| !out.iter().any(|y| is(x, y)));
    });
    // an entry on its own army's bench goes; one without an army stays
    rule(w, &["TFTRemoveBenchUnitsTargetRule"], |w, data, _| {
        keep_live(data, |x| {
            let own = x.as_obj().filter(|o| is_actor(o)).and_then(|o| army_of(w, o)).and_then(|a| army_entries(&a));
            !own.is_some_and(|l| l.iter().any(|(u, place, _)| *place == BENCH && x.as_obj().is_some_and(|o| Rc::ptr_eq(o, u))))
        });
    });
    // a slot goes when "the source's army owns its grid" and "it lies in the grid's first half" differ: the owner keeps the
    // first half, a visitor the other (team 1: the engine's one board holds both armies, the home player's is the owner's);
    // what is no slot stays
    rule(w, &["TFTRemoveNonFirstHalfSlotsTargetRule"], |w, data, _| {
        let half = w.grid.rows / 2;
        let t = data.source.as_obj().map_or(0, team);
        keep_live(data, |x| x.as_obj().and_then(slot_of).is_none_or(|s| if t == 1 { s.coord.0 >= w.grid.rows - half } else { s.coord.0 < half }));
    });
    // ---- the classes no 19.2 script or object uses
    // who fights in a running combat goes
    rule(w, &["TFTRemoveInCombatActorTargetRule"], |_, data, _| keep_live(data, |x| !in_combat(x)));
    // who stands on a slot with an active modifier of that data goes (no data: with any modifier)
    rule(w, &["TFTRemoveIfOnSlotWithModifierTargetRule"], |w, data, r| {
        let want = r.get_n(crate::n!("ModifierData"));
        let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| is_army(o) && !crate::natives_more::pooled(o)).cloned().collect();
        let on: Vec<(Value, Value)> = armies.iter().flat_map(|a| slot_modifiers(a).borrow().clone()).map(|m| (m.get(crate::n!("on")), m.get(crate::n!("SlotModifierData")))).collect();
        keep_live(data, |x| {
            let slot = match x.as_obj() {
                Some(o) if slot_of(o).is_some() => Some(o.clone()),
                Some(_) => coord_of(x).and_then(|c| slot_at(w, board_of(x).as_ref(), c)),
                None => None,
            };
            !slot.is_some_and(|s| on.iter().any(|(at, d)| is(at, &Value::Obj(s.clone())) && (want.is_none() || is(d, &want))))
        });
    });
    // an entry whose place on the source's grid holds a live, unpooled occupant goes
    rule(w, &["TFTRemoveOccupiedHexesTargetRule"], |_, data, _| {
        let taken: Vec<Pt> = board_of(&data.source).map(|b| b.alive().iter().filter_map(coord).collect()).unwrap_or_default();
        keep_live(data, |x| !coord_of(x).is_some_and(|c| taken.contains(&c)));
    });
    // the four corners right and left of the start, left and right of the end, on the ground; an entry goes when it lies on
    // the right of any side. The corners run clockwise, so everybody inside goes too, and in practice nobody stays: the
    // game's own fault, kept
    rule(w, &["TFTRemoveIfNotInTrapezoidTargetRule"], |_, data, r| {
        let rv = Value::Obj(r.clone());
        let (s, e) = (v3(&r.get_n(crate::n!("StartPoint"))), v3(&r.get_n(crate::n!("EndPoint"))));
        let (dx, dy) = (e[0] - s[0], e[1] - s[1]);
        let sq = dx * dx + dy * dy;
        let (ux, uy) = if sq > 9.99999993922529e-09 { (dx * (1.0 / sq.sqrt()), dy * (1.0 / sq.sqrt())) } else { (0.0, 0.0) };
        if uy.abs() <= 9.999999747378752e-05 && ux.abs() <= 9.999999747378752e-05 {
            return;
        }
        let side = |k: &str| {
            let wide = f32r(getf(&rv, k, 0.0));
            (uy * wide * 0.5, -(ux * wide) * 0.5)
        };
        let ((ax, ay), (bx, by)) = (side("StartWidth"), side("EndWidth"));
        let c = [(s[0] + ax, s[1] + ay), (s[0] - ax, s[1] - ay), (e[0] - bx, e[1] - by), (e[0] + bx, e[1] + by)];
        keep_live(data, |x| {
            let p = root_place(x);
            (0..4).all(|i| {
                let (a, b) = (c[i], c[(i + 1) % 4]);
                (b.0 - a.0) * (p[1] - a.1) - (b.1 - a.1) * (p[0] - a.0) >= 0.0
            })
        });
    });
    // who has already one of the traits that the item the rule belongs to (its outer) grants goes
    rule(w, &["TFTRemoveIfAlreadyHasGrantedTraitTargetRule"], |w, data, r| {
        let Some(item) = r.outer() else { return };
        let granted: Vec<Value> = crate::tables::granted_traits(w, &item).into_iter().map(Value::Obj).collect();
        keep_live(data, |x| !granted.iter().any(|t| crate::traits::has_trait_itself(w, x, t)));
    });
    // only live, unpooled entries are counted; those counted from NumToPick on go, every entry of the actor (one inside the
    // first N too); gone and pooled ones stay
    rule(w, &["TFTPickFirstNTargetRule"], |_, data, r| {
        let n = r.get_n(crate::n!("NumToPick")).i().max(0) as usize;
        let past: Vec<Value> = data.actors.borrow().iter().filter(|x| td_valid(x)).skip(n).cloned().collect();
        keep_live(data, |x| !past.iter().any(|y| is(x, y)));
    });
    // the candidates are the entries that can still be reached (a pooled one too), read once in list order; until min(count,
    // max(NumToPick, 0)) are left, i = min(trunc(draw x n), n - 1) over the n left (the draw a float, 0 to 1) leaves them;
    // then all drawn ones go out of the data at once (live, unpooled ones only, every entry of the actor)
    rule(w, &["TFTPickRandomNTargetRule"], |w, data, r| {
        let mut left: Vec<Value> = data.actors.borrow().iter().filter(|x| x.as_obj().is_some_and(|o| !o.is_garbage())).cloned().collect();
        let stay = (left.len() as i64).min(r.get_n(crate::n!("NumToPick")).i()).max(0);
        let mut drawn: Vec<Value> = Vec::new();
        while left.len() as i64 > stay {
            let len = left.len() as i64;
            // given draws (DrawScript) are keyed by the first candidate left; a board slot first, or a unit of a class of its
            // own (a skin's or an instrument's), goes by the source below
            let first = left.first().and_then(|a| a.as_obj().filter(|o| o.cls != n!("TFTGridSlot")).and_then(crate::asc::asc_of)).filter(|s| {
                let script = w.part::<crate::natives_kismet::DrawScript>("draw script");
                let no_record = script.0.borrow().is_empty();
                no_record || s.owner_key().as_str().starts_with("TFTCharacter_")
            });
            let i = match first {
                Some(s) => {
                    let d = crate::asc::draw_of(w, &s, crate::asc::DRAW_PICK);
                    (((d * len as f32) as f64).trunc() as i64).min(len - 1).max(0) as usize
                }
                // a first candidate with no such key (a board slot): the draw is keyed by the target data's source
                // ("source|pick")
                None => {
                    let src = data.source.as_obj().and_then(|o| crate::asc::actor_ext(o).and_then(|e| e.actor().map(|a| a.key)));
                    let rec = src.and_then(|s| {
                        let key = (Name::new(&format!("{s}|pick")), crate::asc::DRAW_PICK);
                        let script = w.part::<crate::natives_kismet::DrawScript>("draw script");
                        let mut m = script.0.borrow_mut();
                        (w.draw_strict.get() || m.contains_key(&key)).then(|| crate::draw_audit::take(w, "draw", key, m.get_mut(&key).map(|(l, u)| (&*l, u)))).flatten()
                    });
                    match rec {
                        Some(d) => {
                            let d = (d & 0xFF_FFFF) as f32 / 16_777_215.0f32;
                            (((d * len as f32) as f64).trunc() as i64).min(len - 1).max(0) as usize
                        }
                        None => {
                            w.note_draw("TFTPickRandomNTargetRule");
                            w.rand_helper(len) as usize
                        }
                    }
                }
            };
            drawn.push(left.remove(i));
        }
        keep_live(data, |x| !drawn.iter().any(|y| is(x, y)));
    });
    rule(w, &["TFTShuffleTargetRule"], |w, data, _| {
        let n = data.actors.borrow().len();
        for i in 0..n.saturating_sub(1) {
            w.note_draw("TFTShuffleTargetRule");
            let k = w.rand_helper((n - i) as i64) as usize;
            if k != 0 {
                data.actors.borrow_mut().swap(i, i + k);
            }
        }
    });
    // ---- sort rules
    // from LocationOverride unless its three parts are 0, else from the source's root, or with bUseHexLocation from its
    // slot's place (no slot: every comparison answers no); each entry's root, or its slot's place (none: the zero vector, so
    // farther than every slot)
    rule(w, &["TFTSortByDistanceTargetRule"], |w, data, r| {
        if !td_valid(&data.source) {
            return;
        }
        let on_hex = r.get_n(crate::n!("bUseHexLocation")).truthy();
        let lo = r.get_n(crate::n!("LocationOverride"));
        let from = if has_override(&lo) {
            v3(&lo)
        } else if on_hex {
            match slot_place(w, &data.source) {
                Some(p) => p,
                None => return,
            }
        } else {
            root_place(&data.source)
        };
        let far = r.get_n(crate::n!("bFarthestFirst")).truthy();
        if on_hex {
            sort_by_squared(w, data, |x| slot_place(w, x).map_or(f64::INFINITY, |p| squared(p, from)), far, true);
        } else {
            sort_by_squared(w, data, |x| squared(root_place(x), from), far, true);
        }
    });
    // the same from the middle of all entries' places; bUseHexLocation takes the slot of an entry that stands on one. It asks
    // no entry whether it is live. (No 19.2 script or object uses it.)
    rule(w, &["TFTSortByDistanceFromClumpCenterTargetRule"], |w, data, r| {
        let on_hex = r.get_n(crate::n!("bUseHexLocation")).truthy();
        let place = |x: &Value| if on_hex { slot_place(w, x).unwrap_or_else(|| root_place(x)) } else { root_place(x) };
        let all: Vec<[f64; 3]> = data.actors.borrow().iter().map(place).collect();
        if all.is_empty() {
            return;
        }
        let k = 1.0 / all.len() as f64;
        let centre = [0, 1, 2].map(|i| all.iter().fold(0.0, |s, p| s + p[i]) * k);
        sort_by_squared(w, data, |x| squared(place(x), centre), r.get_n(crate::n!("bFarthestFirst")).truthy(), false);
    });
    rule(w, &["TFTSortByAttributeTargetRule"], |_, data, r| sort_by_attribute(data, attr_name(&r.get_n(crate::n!("Attribute"))), r.get_n(crate::n!("bHighestFirst")).truthy()));
    // the entries whose BASE data is in ActorDataArray before the others, else equal; a gone, a pooled and a dataless entry
    // is not in it
    rule(w, &["TFTSortByActorDataTargetRule"], |_, data, r| {
        let first = r.get_n(crate::n!("ActorDataArray")).items();
        let listed = |x: &Value| td_valid(x) && base_of(x).is_some_and(|d| in_datas(&Some(d), &first));
        let mut v: Vec<(Value, bool)> = data.actors.borrow().iter().map(|x| (x.clone(), listed(x))).collect();
        stable_sort(&mut v, |x, y| x.1 && !y.1);
        *data.actors.borrow_mut() = v.into_iter().map(|x| x.0).collect();
    });
    // an attribute's share of its most: 0 without either, or with a most not above 0
    fn share(x: &Value, now: Name, most: Name) -> f64 {
        let Some(a) = x_asc(x).filter(|a| a.has_attr(now) && a.has_attr(most)) else { return 0.0 };
        let top = f32r(a.value(most));
        if top > 0.0 {
            f32r(a.value(now)) / top
        } else {
            0.0
        }
    }
    rule(w, &["TFTSortByPercentHealthTargetRule"], |_, data, r| sort_by(data, |x| share(x, n!("Health"), n!("HealthMax")), r.get_n(crate::n!("bHighestFirst")).truthy()));
    // (no 19.2 script or object uses it)
    rule(w, &["TFTSortByPercentManaTargetRule"], |_, data, r| sort_by(data, |x| share(x, n!("Mana"), n!("ManaMax")), r.get_n(crate::n!("bHighestFirst")).truthy()));
    rule(w, &["TFTSortByDamageDealtTargetRule"], |_, data, r| {
        sort_by(
            data,
            |x| {
                let v = x_asc(x).filter(|a| a.has_attr(n!("TotalDamageDealtThisCombat"))).map_or(0.0, |a| a.value(n!("TotalDamageDealtThisCombat")));
                if v >= 0.0 {
                    v
                } else {
                    0.0
                }
            },
            r.get_n(crate::n!("bHighestFirst")).truthy(),
        );
    });
    rule(w, &["TFTSortByFieldedTimeTargetRule"], |_, data, r| sort_by_fielded(data, r.get_n(crate::n!("bLatestFieldedFirst")).truthy()));
    // The lines through the source, shared by both rules below. The start S is the source's place (StartingLocation with
    // bOverrideStartingPosition); a line runs from S toward every slot of the board's grid (not the source's own hex), slot by
    // slot; it holds an enemy whose place relative to S, r, has back <= f32(dir.r) <= LineLength and |f32(dir x r)| <=
    // LineWidth / 2 (back -LineLength with bExtendsBehindSource, else 0). The auto-attack target is a fresh
    // TFTAutoAttackTargetRule's first actor, not the unit's current target; the enemies are a fresh
    // TFTAddAllEnemiesTargetRule's less ActorsToIgnore.
    // Every line gets an offset: with an auto-attack target among the enemies, |f32(dir x r_aa)| (whether or not the line
    // holds it); without one, |f32(dir x r)| of the enemy in the line nearest the start (f32 squared distance, the first of
    // equals; none in the line: FLT_MAX).
    // The lines are sorted (Unreal's stable sort): holding the auto-attack target first (bMustIncludeAutoAttackTarget), then
    // more enemies, then, when the offsets differ by more than 1e-4, the SMALLER offset, then the nearer slot
    // (bFarthestFirstOnTie: the farther).
    // TFTAddMostEnemiesInLineThroughSourceSortedTargetRule adds the first line's enemies, nearest first (by the squared
    // distance as a float, ue_sort); its parent TFTAddHexesWithMostEnemiesInLineThroughSourceSortedTargetRule adds every
    // line's slot in that order (Ashe's rift aims at the first one's place).
    fn best_lines(w: &World, data: &Rc<TargetData>, r: &ObjRef) -> Option<(Vec<(Pt, (f64, f64))>, Vec<(ObjRef, (f64, f64))>, f64, f64, f64)> {
        let src = src_of(data)?;
        // the grid is the source's (finds_board), with bFallbackToArmyBoard also its army's deployed board; none: no line
        if !finds_board(w, &src, coord(&src)) && !r.get_n(crate::n!("bFallbackToArmyBoard")).truthy() {
            return None;
        }
        let rv = Value::Obj(r.clone());
        let length = f32r(getf(&rv, "LineLength", 0.0)).max(0.0);
        let half = f32r(f32r(getf(&rv, "LineWidth", 0.0)).max(0.0) * 0.5);
        let back = if r.get_n(crate::n!("bExtendsBehindSource")).truthy() { -length } else { 0.0 };
        let s = if r.get_n(crate::n!("bOverrideStartingPosition")).truthy() {
            pos_of(&r.get_n(crate::n!("StartingLocation"))).unwrap_or((0.0, 0.0))
        } else {
            pos_of(&Value::Obj(src.clone())).unwrap_or((0.0, 0.0))
        };
        let ignore = r.get_n(crate::n!("EnemiesToIgnore")).items();
        let foes: Vec<(ObjRef, (f64, f64))> = in_slot_order(enemies(&src), w)
            .into_iter()
            .filter(|v| !ignore.iter().any(|x| same_obj(x, &Value::Obj(v.clone()))))
            .map(|v| {
                let p = pos_of(&Value::Obj(v.clone())).unwrap_or((0.0, 0.0));
                (v, (p.0 - s.0, p.1 - s.1))
            })
            .collect();
        let inside = |dir: (f64, f64), rel: (f64, f64)| {
            let t = f32r(dir.0 * rel.0 + dir.1 * rel.1);
            back <= t && t <= length && f32r(dir.0 * rel.1 - dir.1 * rel.0).abs() <= half
        };
        let aa = if r.get_n(crate::n!("bMustIncludeAutoAttackTarget")).truthy() {
            aa_rule_target(w, &src, false).and_then(|t| foes.iter().position(|(v, _)| Rc::ptr_eq(v, &t)))
        } else {
            None
        };
        let offset = |dir: (f64, f64), rel: (f64, f64)| f32r(dir.0 * rel.1 - dir.1 * rel.0).abs();
        // the line's offset (see above)
        let line_offset = |dir: (f64, f64)| -> f64 {
            if let Some(i) = aa {
                return offset(dir, foes[i].1);
            }
            let mut best = f32::MAX as f64;
            let mut at: Option<usize> = None;
            for (k, (_, rel)) in foes.iter().enumerate() {
                let d2 = f32r(rel.0 * rel.0 + rel.1 * rel.1);
                if d2 < best && inside(dir, *rel) {
                    best = d2;
                    at = Some(k);
                }
            }
            at.map_or(f32::MAX as f64, |k| offset(dir, foes[k].1))
        };
        // (slot, direction, holds the auto-attack target, enemies held, squared distance, offset)
        let mut lines: Vec<(Pt, (f64, f64), bool, usize, f64, f64)> = Vec::new();
        let here = coord(&src);
        let own = actor(&src).and_then(|e| act!(e).board());
        for c in w.slots.iter() {
            if Some(*c) == here {
                continue;
            }
            let p = w.centre_for(own.as_ref(), *c);
            let (dx, dy) = (p.0 - s.0, p.1 - s.1);
            let d2 = dx * dx + dy * dy;
            if d2 <= 1e-8 {
                continue;
            }
            let dir = (dx * (1.0 / d2.sqrt()), dy * (1.0 / d2.sqrt()));
            let holds_aa = aa.map_or(false, |i| inside(dir, foes[i].1));
            let n = foes.iter().filter(|(_, rel)| inside(dir, *rel)).count();
            lines.push((*c, dir, holds_aa, n, f32r(d2), line_offset(dir)));
        }
        let farthest = r.get_n(crate::n!("bFarthestFirstOnTie")).truthy();
        stable_sort(&mut lines, |a, b| {
            if a.2 != b.2 {
                return a.2;
            }
            if a.3 != b.3 {
                return a.3 > b.3;
            }
            // f32 arithmetic (FLT_MAX - FLT_MAX is 0: a tie)
            if (a.5 as f32 - b.5 as f32).abs() > 1.0e-4_f32 {
                return (a.5 as f32) < (b.5 as f32);
            }
            if farthest {
                a.4 > b.4
            } else {
                a.4 < b.4
            }
        });
        Some((lines.into_iter().map(|l| (l.0, l.1)).collect(), foes, length, half, back))
    }
    rule(w, &["TFTAddMostEnemiesInLineThroughSourceSortedTargetRule"], |w, data, r| {
        let Some((lines, foes, length, half, back)) = best_lines(w, data, r) else { return };
        let Some(best) = lines.first() else { return };
        let dir = best.1;
        let inside = |rel: (f64, f64)| {
            let t = f32r(dir.0 * rel.0 + dir.1 * rel.1);
            back <= t && t <= length && f32r(dir.0 * rel.1 - dir.1 * rel.0).abs() <= half
        };
        let mut hit: Vec<(ObjRef, f64)> = foes.iter().filter(|(_, rel)| inside(*rel)).map(|(v, rel)| (v.clone(), f32r(rel.0 * rel.0 + rel.1 * rel.1))).collect();
        ue_sort(&mut hit, |a, b| (a.1 as f32) < (b.1 as f32)); // Unreal's IntroSort, float keys
        add_objs(data, hit.into_iter().map(|x| x.0).collect());
    });
    rule(w, &["TFTAddHexesWithMostEnemiesInLineThroughSourceSortedTargetRule"], |w, data, r| {
        let Some((lines, _, _, _, _)) = best_lines(w, data, r) else { return };
        let Some(src) = src_of(data) else { return };
        let board = actor(&src).and_then(|e| act!(e).board());
        let slots: Vec<ObjRef> = lines.iter().filter_map(|(c, _)| slot_at(w, board.as_ref(), *c)).collect();
        add_objs(data, slots);
    });
    // the direction End - Start (3-D) gives a rotation (yaw and pitch); each unit's root (3-D) less the middle (Start + (End -
    // Start) x 0.5) is turned into that frame; it stays when -L <= along <= L and -W <= across <= W, L = float(the 2-D length x
    // 0.5 + ExtraLength), W = float(RectangleWidth x 0.5). A tilted rectangle (a start or end off the board) is shorter along
    // the ground.
    rule(w, &["TFTRemoveIfNotInRectangleTargetRule"], |w, data, r| {
        let (sv, ev) = (r.get_n(crate::n!("StartPoint")), r.get_n(crate::n!("Endpoint")));
        let (Some(a), Some(bb)) = (pos_of(&sv), pos_of(&ev)) else { return };
        let (az, bz) = (getf(&sv, "Z", BOARD_Z), getf(&ev, "Z", BOARD_Z));
        let (dx, dy, dz) = (bb.0 - a.0, bb.1 - a.1, bz - az);
        let flat = (dx * dx + dy * dy).sqrt();
        let full = (flat * flat + dz * dz).sqrt();
        // the frame: forward = the 3-D direction, right = the yaw's right (no roll)
        let (fx, fy, fz) = if full > 0.0 { (dx / full, dy / full, dz / full) } else { (1.0, 0.0, 0.0) };
        let (rx, ry) = if flat > 0.0 { (-dy / flat, dx / flat) } else { (0.0, 1.0) };
        let mid = (a.0 + dx * 0.5, a.1 + dy * 0.5, az + dz * 0.5);
        let rv = Value::Obj(r.clone());
        let half_long = f32r(flat * 0.5 + f32r(getf(&rv, "ExtraLength", 0.0)));
        let half_wide = f32r(f32r(getf(&rv, "RectangleWidth", 0.0)) * 0.5);
        keep_live(data, |x| {
            let q = pos_of(x).unwrap_or((0.0, 0.0));
            let qz = BOARD_Z + x.as_obj().and_then(actor).map_or(0.0, |e| act!(e).pos_z.get());
            let (px, py, pz) = (q.0 - mid.0, q.1 - mid.1, qz - mid.2);
            let along = px * fx + py * fy + pz * fz;
            let across = px * rx + py * ry;
            let ok = -half_long <= along && along <= half_long && -half_wide <= across && across <= half_wide;
            // FE_RECT=1: each rectangle test (a diagnostic)
            if crate::env_once!("FE_RECT").is_some() {
                let k = x.as_obj().and_then(actor).map(|e| act!(e).key.as_str().to_string()).unwrap_or_default();
                eprintln!("RECT t {:.4} start ({:.2},{:.2},{:.2}) end ({:.2},{:.2},{:.2}) hl {:.2} hw {:.2} {} at ({:.2},{:.2},{:.2}) along {:.2} across {:.2} in {}", w.now.get(), a.0, a.1, az, bb.0, bb.1, bz, half_long, half_wide, k, q.0, q.1, qz, along, across, ok);
            }
            ok
        });
    });

}

/// A new target data (CreateTargetData): its source only when it passes the validity test.
pub fn new_td(source: Value) -> Value {
    TargetData::new(if td_valid(&source) { source } else { Value::None }, Vec::new(), Vec::new())
}

/// The library's remove: a valid actor only; every entry naming it goes.
pub fn remove_actor(data: &Rc<TargetData>, x: &Value) {
    if td_valid(x) {
        keep(data, |y| !is(y, x));
    }
}

/// The library's array remove: only the live, unpooled actors of the array are looked for; every entry equal to one of them
/// goes. A pooled actor or a none in the array takes nothing out.
fn remove_actors(data: &Rc<TargetData>, list: &[Value]) {
    let drop: Vec<&Value> = list.iter().filter(|x| td_valid(x)).collect();
    keep(data, |y| !drop.iter().any(|x| is(y, x)));
}

/// An evaluated rule is marked garbage: IsValid false from then on.
fn mark_garbage(w: &World, r: &Value) {
    if let Value::Obj(o) = r {
        o.set(n!("@destroyed"), Value::Bool(true));
        o.mark_garbage(w.collections.get());
    }
}

fn empty_td() -> Value {
    TargetData::new(Value::None, Vec::new(), Vec::new())
}

fn td_or_new(v: &Value) -> Value {
    if target_data(v).is_some() {
        v.clone()
    } else {
        empty_td()
    }
}

// ---------------------------------------------------------------- natives
pub fn register(w: &mut World) {
    register_rules(w);
    crate::target_apply::register(w);
    // The single apply (EvaluateTargetRuleDestructive(WithOutArray)): the rule evaluated even when garbage, then marked
    // garbage (IsValid false afterwards, and a rule list skips it). Every script call evaluates a fresh CreateTargetRule
    // result, so the mark shows only to a script that keeps the rule.
    reg(w, &["TFTTargetLibrary::EvaluateTargetRuleDestructiveWithOutArray", "TFTTargetLibrary::EvaluateTargetRuleDestructive"], |w, _, a| {
        let o = evaluate_rule(w, &td_or_new(&arg(a, 0)), &arg(a, 1));
        mark_garbage(w, &arg(a, 1));
        if let Some(td) = target_data(&o) {
            out(a, 2, Value::new_list(td.actors.borrow().clone()));
        }
        o
    });
    // A rule list (EvaluateTargets, CreateTargetDataAndApplyRules, GetTargetActorsFromSourceAndTargetRules): the rules in
    // order, each not null and not garbage, with no mark after
    reg(w, &["TFTTargetLibrary::EvaluateTargets", "TFTTargetLibrary::EvaluateTargetRulesDestructive"], |w, _, a| {
        let mut o = td_or_new(&arg(a, 0));
        for r in arg(a, 1).items().into_iter().filter(td_valid) {
            o = evaluate_rule(w, &o, &r);
        }
        o
    });
    reg(w, &["TFTTargetLibrary::CreateTargetDataAndApplyRules"], |w, _, a| {
        let mut o = new_td(arg(a, 0));
        for r in arg(a, 1).items().into_iter().filter(td_valid) {
            o = evaluate_rule(w, &o, &r);
        }
        o
    });
    // CreateTargetDataWithActors: CreateTargetData(source), then each actor through the add (valid, once): a pooled actor or
    // a second copy is not added
    reg(w, &["TFTTargetLibrary::CreateTargetDataWithActors"], |_, _, a| {
        let o = new_td(arg(a, 0));
        add(&target_data(&o).unwrap(), &arg(a, 1).items());
        o
    });
    reg(w, &["TFTTargetLibrary::CopyTargetData"], |_, _, a| match target_data(&arg(a, 0)) {
        Some(d) => TargetData::new(d.source.clone(), d.actors.borrow().clone(), d.locations.borrow().clone()),
        None => empty_td(),
    });
    // the source read: null when it fails the validity test
    reg(w, &["TFTTargetLibrary::GetSourceActorFromTargetData"], |_, _, a| target_data(&arg(a, 0)).map(|d| d.source.clone()).filter(td_valid).unwrap_or(Value::None));
    reg(w, &["TFTTargetLibrary::AddActorToTargetData"], |_, _, a| {
        if let Some(d) = target_data(&arg(a, 0)) {
            if !arg(a, 1).is_none() {
                add(&d, &[arg(a, 1)]);
            }
        }
        Value::None
    });
    reg(w, &["TFTTargetLibrary::AddActorsToTargetData"], |_, _, a| {
        if let Some(d) = target_data(&arg(a, 0)) {
            add(&d, &arg(a, 1).items());
        }
        Value::None
    });
    reg(w, &["TFTTargetLibrary::AddTargetDataToTargetData"], |_, _, a| {
        if let (Some(d), Some(m)) = (target_data(&arg(a, 0)), target_data(&arg(a, 1))) {
            let items = m.actors.borrow().clone();
            add(&d, &items);
        }
        Value::None
    });
    // RemoveActorFromTargetData: a valid actor only (a pooled one stays), every entry naming it
    reg(w, &["TFTTargetLibrary::RemoveActorFromTargetData"], |_, _, a| {
        if let Some(d) = target_data(&arg(a, 0)) {
            remove_actor(&d, &arg(a, 1));
        }
        arg(a, 0)
    });
    // TFTTargetLibrary::IntersectTargetData(TargetData, ToIntersect): in place, in order, TargetData keeps the actors
    // ToIntersect holds; either one invalid: nothing (Draven's rift)
    reg(w, &["TFTTargetLibrary::IntersectTargetData"], |_, _, a| {
        if let (Some(d), Some(other)) = (target_data(&arg(a, 0)), target_data(&arg(a, 1))) {
            let theirs = other.actors.borrow().clone();
            keep(&d, |y| theirs.iter().any(|x| is(y, x)));
        }
        Value::None
    });
    // RemoveActorsFromTargetData
    reg(w, &["TFTTargetLibrary::RemoveActorsFromTargetData"], |_, _, a| {
        if let Some(d) = target_data(&arg(a, 0)) {
            remove_actors(&d, &arg(a, 1).items());
        }
        Value::None
    });
    // the data object, shared with the variable, has its actor list emptied; the object stays, so later adds land
    reg(w, &["TFTTargetLibrary::ClearTargetData"], |_, _, a| {
        if let Some(d) = target_data(&arg(a, 0)) {
            d.actors.borrow_mut().clear();
            d.locations.borrow_mut().clear();
        }
        Value::None
    });
    // TargetDataContainsActor: false for an actor failing the validity test
    reg(w, &["TFTTargetLibrary::TargetDataContainsActor"], |_, _, a| {
        let x = arg(a, 1);
        b(td_valid(&x) && target_data(&arg(a, 0)).map_or(false, |d| d.actors.borrow().iter().any(|y| is(y, &x))))
    });
    // the root's place of the data's first actor, its height too (a lifted unit's, a bench slot's); no actor, or one without a
    // root: the zero vector
    reg(w, &["TFTTargetLibrary::GetFirstLocationFromTargetData"], |_, _, a| {
        let first = target_data(&arg(a, 0)).and_then(|d| d.actors.borrow().first().cloned());
        let p = first.map_or([0.0; 3], |x| root_place(&x));
        vec3(p[0], p[1], p[2])
    });
    // the root's place of the data's SOURCE; none, or one that is back in its pool: the zero vector. TR_Add_UnitsInXShape_C
    // (Pyke's slam) centres its two rectangles there when it is given no place of its own.
    reg(w, &["TFTTargetLibrary::GetSourceLocationFromTargetData"], |_, _, a| {
        let source = target_data(&arg(a, 0)).map(|d| d.source.clone()).filter(td_valid);
        let p = source.map_or([0.0; 3], |x| root_place(&x));
        vec3(p[0], p[1], p[2])
    });
    reg(w, &["TFTTargetLibrary::GetRepeatingListFromTargetData"], |_, _, a| {
        let t = targets_of(&arg(a, 0));
        if t.is_empty() {
            return Value::new_list(Vec::new());
        }
        Value::new_list((0..arg(a, 1).i().max(0) as usize).map(|i| t[i % t.len()].clone()).collect())
    });
    // The delegate is asked (the data's Source, B, A) for B before A, as every sorting delegate declares it (Source, First,
    // Second; TR_Add_MostEnemiesInLineFromSourceSorted / TR_Add_HexesWithMostEnemiesInLineFromSourceSorted's
    // TR_Get_SortMostEnemiesInRectangle), First and Second swapped with bReverse, through Unreal's stable sort (stable_sort
    // above); the list itself is not turned round.
    reg(w, &["TFTTargetLibrary::SortTargetData"], |w, _, a| {
        let (Some(d), Value::Delegate(Some(obj), func)) = (target_data(&arg(a, 0)), arg(a, 1)) else { return Value::None };
        let reverse = opt(a, 2, b(false)).truthy();
        let src = d.source.clone();
        let mut v = d.actors.borrow().clone();
        stable_sort(&mut v, |x, y| {
            let (first, second) = if reverse { (y, x) } else { (x, y) };
            w.call(&obj, func.as_str(), vec![src.clone(), first.clone(), second.clone()]).truthy()
        });
        *d.actors.borrow_mut() = v;
        Value::None
    });
    reg(w, &["TFTTargetLibrary::FilterTargetData"], |w, _, a| {
        if let (Some(d), Value::Delegate(Some(obj), func)) = (target_data(&arg(a, 0)), arg(a, 1)) {
            let src = d.source.clone();
            let items = d.actors.borrow().clone();
            let mut kept = Vec::new();
            for x in items {
                if !w.call(&obj, func.as_str(), vec![src.clone(), x.clone()]).truthy() {
                    kept.push(x);
                }
            }
            *d.actors.borrow_mut() = kept;
        }
        Value::None
    });
    // GetActorTargetingComponent: an actor failing the validity test gives null
    reg(w, &["TFTTargetLibrary::GetActorTargetingComponent"], |w, _, a| {
        if !td_valid(&arg(a, 0)) {
            return Value::None;
        }
        let Some(u) = arg(a, 0).as_obj().filter(|o| is_actor(o)).cloned() else { return Value::None };
        if let Some(c) = u.props().get(&n!("@targeting")).cloned() {
            if !c.is_none() {
                return c;
            }
        }
        let comp = w.make_obj(n!("TFTTargetingComponent"), n!("TargetingComponent"), Rc::new(IndexMap::default()), Some(u.clone()));
        u.set(n!("@targeting"), Value::Obj(comp.clone()));
        Value::Obj(comp)
    });
    // FaceTarget (no parameters; script GA_FaceAATarget): the component's face-target turn to its
    // current target (natives_tft face_target: a rotation layer, priority 3); none valid: its face move is cancelled.
    // StopFaceTarget: the request the component keeps is cancelled.
    reg(w, &["TFTTargetingComponent::FaceTarget"], |w, c, _| {
        if let Some(u) = c.obj.as_ref().and_then(|o| o.outer()).filter(is_actor) {
            let e = actor(&u).unwrap();
            match act!(e).target().filter(|t| actor(t).is_some_and(|x| !act!(x).destroyed.get())) {
                Some(t) => crate::natives_tft::face_target(w, &u, &t),
                None => {
                    let a = act!(e);
                    let id = a.face_move.replace(0);
                    if id != 0 {
                        crate::world::cancel_rotation(a, w.now.get(), id, false);
                    }
                }
            }
        }
        Value::None
    });
    // StopFaceTarget's cancel is not immediate: the face layer goes to Complete and, with no blend-out, is gone unless a
    // newer layer of its priority or above is blending in
    reg(w, &["TFTTargetingComponent::StopFaceTarget"], |w, c, _| {
        if let Some(u) = c.obj.as_ref().and_then(|o| o.outer()).filter(is_actor) {
            let e = actor(&u).unwrap();
            let a = act!(e);
            let id = a.face_move.replace(0);
            if id != 0 {
                crate::world::cancel_rotation(a, w.now.get(), id, false);
            }
        }
        Value::None
    });
    // TFTTargetingComponent::SetCurrentCharacterTarget: a script's own target
    fn set_character_target(w: &World, u: Option<ObjRef>, target: Value, keep: bool, flag: bool) {
        let mut target = target;
        if let Some(d) = target_data(&target) {
            target = d.actors.borrow().first().cloned().unwrap_or(Value::None);
        }
        if let Value::Struct(_) = target {
            target = target.get(crate::n!("TargetActor"));
        }
        if let Some(u) = u.filter(is_actor) {
            let e = actor(&u).unwrap();
            if keep {
                if let Some(cur) = act!(e).target() {
                    if targetable(&u, &cur) {
                        target = Value::Obj(cur);
                    }
                }
            }
            save_target(w, &u, target.as_obj().cloned(), flag);
        }
    }
    reg(w, &["TFTTargetingComponent::SetCurrentCharacterTarget"], |w, c, a| {
        let u = c.obj.as_ref().and_then(|o| o.outer());
        set_character_target(w, u, arg(a, 0), opt(a, 1, b(false)).truthy(), opt(a, 2, b(true)).truthy());
        Value::None
    });
    // TFTTargetSubsystem::SetSavedActorTarget(Actor, TargetData, bKeepExisting, b): a live actor (not pending kill, not
    // pooled), its targeting component, then that component's SetCurrentCharacterTarget with the target data and the two
    // flags. Annie's hero augment (GA_Annie19_HeroAugment_SetAATarget_Override_C) gives her the auto-attack target of her
    // strongest Tibbers this way.
    reg(w, &["TFTTargetSubsystem::SetSavedActorTarget"], |w, _, a| {
        set_character_target(w, arg(a, 0).as_obj().cloned(), arg(a, 1), opt(a, 2, b(false)).truthy(), opt(a, 3, b(true)).truthy());
        Value::None
    });
    reg(w, &["TFTTargetSubsystem::IsValidCombatTargetForActor"], |_, _, a| match (arg(a, 0).as_obj(), arg(a, 1).as_obj()) {
        (Some(s), Some(t)) if is_actor(s) && is_actor(t) => b(crate::natives_tft::combat_targetable(s, t)),
        _ => b(false),
    });
    fn sub_out(a: &[Value], data: &Value) {
        out(a, 2, data.clone());
        if let Some(d) = target_data(data) {
            out(a, 3, Value::new_list(d.actors.borrow().clone()));
        }
    }
    reg(w, &["TFTTargetSubsystem::AddActorToTargetData"], |_, _, a| {
        let data = td_or_new(&arg(a, 0));
        add(&target_data(&data).unwrap(), &[arg(a, 1)]);
        sub_out(a, &data);
        Value::None
    });
    reg(w, &["TFTTargetSubsystem::AddActorsToTargetData"], |_, _, a| {
        let data = td_or_new(&arg(a, 0));
        add(&target_data(&data).unwrap(), &arg(a, 1).items());
        sub_out(a, &data);
        Value::None
    });
    // the subsystem's add / remove: the library's add, remove and array remove, the data and its actors out
    reg(w, &["TFTTargetSubsystem::RemoveActorFromTargetData"], |_, _, a| {
        let data = td_or_new(&arg(a, 0));
        remove_actor(&target_data(&data).unwrap(), &arg(a, 1));
        sub_out(a, &data);
        Value::None
    });
    reg(w, &["TFTTargetSubsystem::RemoveActorsFromTargetData"], |_, _, a| {
        let data = td_or_new(&arg(a, 0));
        remove_actors(&target_data(&data).unwrap(), &arg(a, 1).items());
        sub_out(a, &data);
        Value::None
    });
    reg(w, &["TFTTargetSubsystem::GetAllActorsFromTargetDataByClass"], |w, _, a| {
        let cls = arg(a, 1).class_name();
        Value::new_list(targets_of(&arg(a, 0)).into_iter().filter(|x| cls.map_or(false, |c| x.as_obj().map_or(false, |o| w.image.is_a(o.cls, c)))).collect())
    });

    // ---------------------------------------------------------------- grid
    reg(w, &["TFTGridLibrary::GetGridForActor", "TFTGridSubsystem::GetGridForActor"], |w, _, a| grid_of(w, board_of(&arg(a, 0)).as_ref()).map(Value::Obj).unwrap_or(Value::None));
    reg(w, &["TFTGridLibrary::GetGridCoordForActor", "TFTGridSubsystem::GetCoordForActor"], |_, _, a| coord_struct(coord_of(&arg(a, 0))));
    reg(w, &["TFTGridLibrary::GetLocationForCoord", "TFTGrid::GetSlotPosition"], |w, c, a| {
        let (bd, i) = if c.name == n!("GetSlotPosition") {
            (c.obj.as_ref().and_then(|o| board_of(&Value::Obj(o.clone()))), 0)
        } else {
            (board_of(&arg(a, 0)), 1)
        };
        let t = coord_tuple(&arg(a, i));
        vec2(if on_grid(w, t) { Some(w.centre_for(bd.as_ref(), t)) } else { None })
    });
    reg(w, &["TFTGridLibrary::GetGridSlotForCoord"], |w, _, a| {
        let t = coord_tuple(&arg(a, 1));
        // a home bench (natives_gaps.rs GetHomeBench): its 1 x BENCH_SLOTS slots, one object per slot
        if let Some(g) = arg(a, 0).as_obj().filter(|g| g.get(n!("@bench_of")).is_some()).cloned() {
            if t.0 != 0 || t.1 < 0 || t.1 >= BENCH_SLOTS {
                return Value::None;
            }
            return Value::Obj(home_bench_slot(w, &g, t.1));
        }
        // the away team's trait setup (OwnRows): its own board's coordinate, where the fight puts it (row 7 - r,
        // column 6 - c, as the fight's setup places the away army)
        let t = if w.part::<OwnRows>("own rows").0.get() { (w.grid.rows - 1 - t.0, w.grid.cols - 1 - t.1) } else { t };
        if on_grid(w, t) {
            slot_at(w, board_of(&arg(a, 0)).as_ref(), t).map(Value::Obj).unwrap_or(Value::None)
        } else {
            Value::None
        }
    });
    // GetNearestCoordToPosition(Grid, Position, unoccupied) and GetNearestCoordToActor(Grid, Actor, unoccupied) (the actor's
    // root location): see nearest_slot. With `unoccupied` a slot of the grid holding an actor is skipped: the asking actor's
    // own slot too.
    reg(w, &["TFTGridLibrary::GetNearestCoordToPosition"], |w, _, a| {
        let bd = board_of(&arg(a, 0));
        let taken: Vec<Pt> = if opt(a, 2, b(false)).truthy() { bd.map(|b| b.alive().iter().filter_map(coord).collect()).unwrap_or_default() } else { Vec::new() };
        coord_struct(nearest_slot(w, pos_of(&arg(a, 1)), &taken))
    });
    reg(w, &["TFTGridLibrary::GetNearestCoordToActor"], |w, _, a| {
        let bd = board_of(&arg(a, 0));
        let me = arg(a, 1);
        let taken: Vec<Pt> = if opt(a, 2, b(false)).truthy() { bd.map(|b| b.alive().iter().filter_map(coord).collect()).unwrap_or_default() } else { Vec::new() };
        coord_struct(nearest_slot(w, pos_of(&me), &taken))
    });
    reg(w, &["TFTGridLibrary::GetMirroredGridCoord"], |w, _, a| coord_struct(Some(w.grid.mirror(coord_tuple(&arg(a, 1))))));
    reg(w, &["TFTGridLibrary::GetSlotSize"], |w, _, _| fl(f32r(w.grid.slot_size)));
    reg(w, &["TFTGridLibrary::Conv_GridSlotToIndex"], |w, _, a| match arg(a, 0).as_obj().and_then(slot_of) {
        Some(s) => int((s.coord.0 * w.grid.cols + s.coord.1) as i64),
        None => int(-1),
    });
    reg(w, &["TFTGrid::GetGridCenter"], |w, c, _| {
        if let Some(v) = c.obj.as_ref().and_then(|o| o.props().get(&n!("@bench_center")).cloned()) {
            return v;
        }
        let bd = c.obj.as_ref().and_then(|o| board_of(&Value::Obj(o.clone()))); // the grid's own arena (a round's boards share the world)
        grid_center(w, |c| w.centre_for(bd.as_ref(), c))
    });
    // Which: the current slot, the previous one (the slot held before the last change: ActorN::prev_coord), or the last valid
    // one (the current one, else the previous). A dead unit is off the grid before the death listeners run: its hex is its
    // previous slot (the Virtuosos' statue: GA_Classical19_CombatAugment_C.SpawnStatue). An actor back in its pool is refused
    // by all three, and the end of its game life empties its component's current and previous slot.
    fn grid_slot(w: &World, a: &[Value], which: u8) -> Value {
        let x = arg(a, 0);
        if x.as_obj().is_some_and(crate::natives_more::pooled) {
            out(a, 1, int(1));
            return Value::None;
        }
        // a grid slot is an actor in the game (TFTGridSlot) standing on its own coordinate: it is its own slot.
        // GA_Locke19_Spell's final throw takes a hex next to its target (TFTAddHexesWithinHexRangeTargetRule), asks for that
        // hex's slot, and Locke teleports there
        let own = x.as_obj().filter(|o| slot_of(o).is_some()).cloned();
        let anvil = x.as_obj().filter(|u| u.props().contains_key(&n!("@spot")));
        let s = match (own, x.as_obj().and_then(actor)) {
            (Some(slot), _) => Some(slot),
            // an anvil stands on one bench spot from its joining to its end: that slot, before and after it is opened
            _ if anvil.is_some() => anvil.and_then(|u| {
                let army = u.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())?;
                let k = i32::try_from(u.get_n(n!("@spot")).i()).ok().filter(|k| *k >= 0)?;
                Some(home_bench_slot(w, &crate::natives_gaps::home_bench_of(w, &army)?, k))
            }),
            (None, Some(e)) => {
                let (now, before) = (act!(e).coord.get(), act!(e).prev_coord.get());
                let c = match which {
                    0 => now,
                    1 => before,
                    _ => now.or(before),
                };
                let hex = c.and_then(|c| slot_at(w, board_of(&x).as_ref(), c));
                if which != 1 && now.is_none() {
                    x.as_obj().and_then(|u| bench_slot_of(w, u)).or(hex) // on the bench: its slot there
                } else {
                    hex
                }
            }
            _ => None,
        };
        out(a, 1, int(if s.is_some() { 0 } else { 1 }));
        s.map(Value::Obj).unwrap_or(Value::None)
    }
    // TFTGridSubsystem::GetGridSlotAtAxialOffset(Source, OffsetQ, OffsetR, FindResult, bIsMirrored): from the actor's hex (a
    // pooled one or none on a hex: none) the ROW moves by OffsetR, the COLUMN by OffsetQ and by the change of the rows' half
    // shifts, (row + (row & 1)) >> 1, both offsets negated when mirrored; the grid's slot there, FindResult 0, else none, 1.
    // Ocean Song's instruments, Droppable slots in hex offsets.
    reg(w, &["TFTGridSubsystem::GetGridSlotAtAxialOffset"], |w, _, a| {
        let x = arg(a, 0);
        let from = x.as_obj().filter(|o| !crate::natives_more::pooled(o)).and_then(|_| coord_of(&x));
        let sign = if opt(a, 4, b(false)).truthy() { -1 } else { 1 };
        let (q, r) = (sign * arg(a, 1).i() as i32, sign * arg(a, 2).i() as i32);
        let shift = |row: i32| (row + (row & 1)) >> 1;
        let slot = from.and_then(|(row, col)| {
            let to = row + r;
            let c = (to, col + q - shift(row) + shift(to));
            on_grid(w, c).then(|| slot_at(w, board_of(&x).as_ref(), c)).flatten()
        });
        out(a, 3, int(if slot.is_some() { 0 } else { 1 }));
        slot.map_or(Value::None, Value::Obj)
    });
    reg(w, &["TFTGridSubsystem::GetGridSlotForActor"], |w, _, a| grid_slot(w, a, 0));
    reg(w, &["TFTGridSubsystem::GetPreviousGridSlotForActor"], |w, _, a| grid_slot(w, a, 1));
    reg(w, &["TFTGridSubsystem::GetLastValidGridSlotForActor"], |w, _, a| grid_slot(w, a, 2));
    reg(w, &["TFTGridSubsystem::GetActorOccupyingGridSlot"], |w, _, a| {
        let mut u = None;
        // a home bench's slot: the army's unit on that bench spot (the match's bench, charms_match.rs bench_actor)
        if let Some(Value::Int(col)) = arg(a, 0).as_obj().and_then(|s| s.get(n!("@bench_col"))) {
            // (whose bench it is a slot of; a slot that does not say: the player's in whose name the script runs)
            let of = arg(a, 0).as_obj().and_then(|s| s.get(n!("@bench_of"))).and_then(|id| crate::natives_gaps::army_of_player_id(w, id.i()));
            let shop = of.and_then(|a| crate::natives_shop::shop_of_army(w, &a)).or_else(|| crate::natives_shop::shop(w));
            u = shop.and_then(|s| s.bench_actor(col));
        } else if let Some(s) = arg(a, 0).as_obj().and_then(slot_of) {
            if let Some(bd) = s.board.as_ref().and_then(|b| b.upgrade()) {
                u = bd.alive().into_iter().find(|v| coord(v) == Some(s.coord));
            }
        }
        out(a, 1, int(if u.is_some() { 0 } else { 1 }));
        u.map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTGridSubsystem::GetGridSlotAtOffset"], |w, _, a| {
        let src = arg(a, 0);
        let s = match (src.as_obj().and_then(actor), coord_of(&src)) {
            (Some(e), Some(c)) => slot_at(w, act!(e).board().as_ref(), (c.0 + arg(a, 1).i() as i32, c.1 + arg(a, 2).i() as i32)),
            _ => None,
        };
        out(a, 3, int(if s.is_some() { 0 } else { 1 }));
        s.map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTGridSubsystem::GridCoordsEqual"], |_, _, a| b(coord_tuple(&arg(a, 0)) == coord_tuple(&arg(a, 1))));
    reg(w, &["TFTGridSubsystem::SetCoordDontMoveOnCurrentGrid"], |w, _, a| match arg(a, 0).as_obj().filter(|o| is_actor(o)) {
        Some(u) => int(place(w, u, coord_tuple(&arg(a, 1)), false)),
        None => int(1),
    });
    // the coord is taken and a teleport-type move request (Priority 4) goes through the grid component's move handle, as
    // ResetLocationToCurrentCoord's: the place is hidden while a live higher layer holds the unit (grid_teleport). K'Sante's
    // charge ends (MovementComplete) with this call under his run's move (Priority 9, persisting); his script then reads
    // his place at the charge's end, finds the hex his knocked-back target left (>= 100 away) and runs there.
    reg(w, &["TFTGridSubsystem::SetCoordTeleportOnCurrentGrid"], |w, _, a| match arg(a, 0).as_obj().filter(|o| is_actor(o)) {
        Some(u) => {
            let c = coord_tuple(&arg(a, 1));
            let r = place(w, u, c, false);
            if r == 0 {
                grid_teleport(w, u, c);
            }
            int(r)
        }
        None => int(1),
    });
    // the same grid teleport request (Priority 4 through the grid component's move handle) as SetCoordTeleportOnCurrentGrid, so
    // the place is hidden while a live higher layer holds the unit (grid_teleport).
    reg(w, &["TFTGridSubsystem::SetCoordTeleport", "TFTGridSubsystem::SetCoordDontMove"], |w, c, a| match arg(a, 0).as_obj().filter(|o| is_actor(o)) {
        Some(u) => {
            let to = coord_tuple(&arg(a, 2));
            if c.name != n!("SetCoordTeleport") {
                return int(place(w, u, to, false));
            }
            let r = place(w, u, to, false);
            if r == 0 {
                grid_teleport(w, u, to);
            }
            int(r)
        }
        None => int(1),
    });
    reg(w, &["TFTGridSubsystem::SetGridSlotTeleport", "TFTGridSubsystem::SetGridSlotDontMove"], |w, c, a| {
        match (arg(a, 0).as_obj().filter(|o| is_actor(o)), arg(a, 1).as_obj().and_then(slot_of)) {
            (Some(u), Some(s)) => {
                if c.name != n!("SetGridSlotTeleport") {
                    return int(place(w, u, s.coord, false));
                }
                let r = place(w, u, s.coord, false);
                if r == 0 {
                    grid_teleport(w, u, s.coord);
                }
                int(r)
            }
            _ => int(1),
        }
    });
    // a grid move to the actor's own coord (a teleport-type request, Priority 4, location only) made through the grid
    // component's move handle, the handle a step's move holds: the reset replaces a running step (its move cancelled;
    // natives_tft.rs MoveToCoord). The wolves' GA_Minion_Wolf19_CombatPassive leap ends with this reset.
    reg(w, &["TFTGridSubsystem::ResetLocationToCurrentCoord"], |w, _, a| {
        if let Some(u) = arg(a, 0).as_obj().filter(|o| is_actor(o)) {
            let e = actor(u).unwrap();
            let (place, z) = match own_slot_place(w, u) {
                Ok(p) => p,
                Err(r) => return int(r),
            };
            {
                // the request adds the teleport, which arrives in the call, and evaluates the component (the location layers
                // blended in order, priority then age, each pulling the place to its own by its weight; the actor's transform
                // written at once), then cancels the handle's old move (the running step: natives_tft::cancel_step). The
                // teleport's layer persists, so a live higher layer (a timeline move, Priority 9) hides its place until it
                // goes, and a step asked later through the same handle (a newer layer of the same priority) replaces it: a
                // wolf whose next step is asked in the same frame as its EndLeap reset walks from its landing spot, one with
                // no step after it is put on its hex.
                let _ = e;
                grid_teleport_to(w, u, place, z);
                return int(0);
            }
        }
        int(4) // no live unit
    });
    // TFTMovementLibrary::SetLocation: a teleport request (Priority 4) through the grid component's move handle, Duration 0,
    // its arrival inside the call (events::teleport).
    reg(w, &["TFTMovementLibrary::SetLocation", "TFTMovementSubsystem::SetLocation"], |w, _, a| {
        let u = a.iter().find_map(|v| v.as_obj().filter(|o| is_actor(o)).cloned());
        let loc = a.iter().find(|v| matches!(v, Value::Struct(s) if s.borrow().contains_key(&n!("X")))).cloned();
        if let (Some(u), Some(loc)) = (u, loc) {
            set_location(w, &u, &loc);
        }
        Value::None
    });
    /// A place given by a script (SetLocation, SetLocationAndRotation): one request of priority 4 on the unit's main handle.
    fn set_location(w: &World, u: &ObjRef, loc: &Value) {
        {
            // the move on the grid handle is cancelled first (the running step or roam ends in the call:
            // natives_tft::cancel_step, roaming::interrupt), every persisting Priority-4 instance retired, then a teleport
            // persisting its location: the lowest layer (natives_tft::grid_moved). A live timeline move hides it; it shows
            // when that goes.
            act!(actor(u).unwrap()).loc_live.set(true);
            crate::events::teleport(w.now.get(), act!(actor(u).unwrap()).key.as_str());
            crate::world::turns_in_call(w, u);
            crate::natives_tft::cancel_step(w, u);
            crate::roaming::interrupt(w, u);
            crate::world::retire_steps(act!(actor(u).unwrap()), w.now.get());
            u.props_mut().shift_remove(&n!("@pending_teleport"));
            // The whole 3-D place (every script of 19.2 hands bSnapToNavigation false): a unit that dies in the air stays
            // there (GA_Death: SetLocation to where it is), the one that leaps on it lands up there and comes down after.
            let at = (getf(loc, "X", 0.0), getf(loc, "Y", 0.0));
            crate::natives_tft::grid_moved_to(w, u, at, getf(loc, "Z", BOARD_Z) - BOARD_Z);
            // (Pyke hangs on his target a frame behind it; his own SetLocation has him where it stands now)
            crate::natives_tft::moves_in_call(w, u);
        }
    }
    // Unreal's AActor::K2_GetActorLocation: the root's world location, its height included. A unit in the air (a knock-up:
    // TFTFixedTimeKnockupMovement, pos_z) stands above BOARD_Z. TR_Sort_ByRowDistanceFromUnitTiebrokenAbsolute breaks its row
    // ties by Vector_Distance (3-D) between such locations: Gnar's Trickshot bounce from a unit knocked up goes to another
    // airborne unit before a grounded one as far away on the board.
    reg(w, &["Actor::K2_GetActorLocation"], |_, c, _| {
        let z = c.obj.as_ref().map_or(BOARD_Z, root_z);
        // a flight's own height too (Miss Fortune's pinball, Zoe's overkill ball), one on a circle at its centre's: Ahri's
        // GA_19_Ahri_Spell_C fires each fox-fire shot (CD_Ahri19_FoxFireAtTarget, a 3-D speed-based flight) from an orbiting
        // fox-fire's place (CD_Ahri19_FoxFireRotating: Target Position Z 70)
        match c.obj.clone().and_then(|o| pos_of(&Value::Obj(o))) {
            Some(p) => vec3(p.0, p.1, z),
            None => vec3(0.0, 0.0, 0.0),
        }
    });
    // Unreal's own: AActor::GetActorRightVector and GetActorUpVector, the root's Y and Z axes. A tilted unit's (a leap, a drag:
    // capsule.rs) are its rotation's, a flight's up leans with its pitch; for a yaw only the first is the forward turned +90 degrees,
    // (-forward.Y, forward.X, 0), the second (0, 0, 1). GA_Viego19_Spell sets his swords in a circle round his target's up vector.
    fn tilt_axis(c: &Ctx, axis: [f64; 3]) -> Option<Value> {
        let q = c.obj.as_ref().and_then(actor).and_then(|e| act!(e).tilt.get())?;
        let v = crate::rotation::turned_place(q, axis);
        Some(vec3(v[0], v[1], v[2]))
    }
    reg(w, &["Actor::GetActorUpVector"], |_, c, _| {
        if let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<crate::natives_tft::ProjectileN>()) {
            let f = p.forward();
            let flat = f.0.hypot(f.1);
            return if flat > 0.0 { vec3(-f.2 * f.0 / flat, -f.2 * f.1 / flat, flat) } else { vec3(0.0, 0.0, 1.0) };
        }
        tilt_axis(c, [0.0, 0.0, 1.0]).unwrap_or_else(|| vec3(0.0, 0.0, 1.0))
    });
    reg(w, &["Actor::GetActorRightVector"], |_, c, _| {
        if let Some(v) = tilt_axis(c, [0.0, 1.0, 0.0]) {
            return v;
        }
        let f = c.obj.as_ref().and_then(actor).map(|e| act!(e).forward.get()).unwrap_or((1.0, 0.0, 0.0));
        vec3(-f.1, f.0, 0.0)
    });
    // Unreal's own: UGameplayStatics::ObjectIsA(Object, ObjectClass): Object && Object->IsA(ObjectClass)
    reg(w, &["GameplayStatics::ObjectIsA"], |w, _, a| {
        let cls = arg(a, 1).class_name();
        b(arg(a, 0).as_obj().zip(cls).is_some_and(|(o, c)| w.image.is_a(o.cls, c)))
    });
    reg(w, &["Actor::GetActorForwardVector"], |_, c, _| {
        let f = c.obj.as_ref().map_or([1.0, 0.0, 0.0], forward_of);
        vec3(f[0], f[1], f[2])
    });
    // Actor::GetTransform (Unreal's AActor::GetTransform = ActorToWorld: the root's world transform): the actor's place (as
    // K2_GetActorLocation), its rotation (as K2_GetActorRotation, a rotator, the form MakeTransform and BreakTransform carry)
    // and scale: 1, a unit's root is never scaled, only what is drawn (chrono.rs TFTChronoModuleScale). (GA_Yasuo19_Spell_C,
    // GA_Smeech19_Spell_C, GA_Teemo19_ViralOnDeath_C.)
    reg(w, &["Actor::GetTransform"], |_, c, _| {
        let Some(o) = c.obj.clone().filter(|o| actor(o).is_some()) else { return st(&[("Translation", vec3(0.0, 0.0, 0.0)), ("Rotation", st(&[("Pitch", fl(0.0)), ("Yaw", fl(0.0)), ("Roll", fl(0.0))])), ("Scale3D", vec3(1.0, 1.0, 1.0))]) };
        let (pitch, yaw) = actor(&o).map_or((0.0, 0.0), |e| act!(e).rotator());
        let p = root_place(&Value::Obj(o.clone()));
        st(&[("Translation", vec3(p[0], p[1], p[2])), ("Rotation", st(&[("Pitch", fl(pitch)), ("Yaw", fl(yaw)), ("Roll", fl(0.0))])), ("Scale3D", vec3(1.0, 1.0, 1.0))])
    });
    reg(w, &["Actor::K2_GetActorRotation"], |_, c, _| {
        if let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<crate::natives_tft::ProjectileN>()) {
            let f = p.forward();
            return st(&[("Pitch", fl(f.2.atan2(py_hypot(f.0, f.1)).to_degrees())), ("Yaw", fl(f.1.atan2(f.0).to_degrees())), ("Roll", fl(0.0))]);
        }
        let (pitch, yaw) = c.obj.as_ref().and_then(actor).map_or((0.0, 0.0), |e| act!(e).rotator());
        st(&[("Pitch", fl(pitch)), ("Yaw", fl(yaw)), ("Roll", fl(0.0))])
    });
    // GetDotProductTo(OtherActor): the actor's forward vector on the way from its place to the other's, in space, made of
    // length 1 (a square under 1e-8: the zero vector, so 0), as a float; no other actor: -2. TR_Remove_IfBehindSource_C takes
    // out what lies behind (below 0): Mordekaiser's spell throws nobody to a hex behind him.
    reg(w, &["Actor::GetDotProductTo"], |_, c, a| {
        let other = arg(a, 0);
        let (Some(me), Value::Obj(_)) = (c.obj.clone(), &other) else { return fl(-2.0) };
        let f = forward_of(&me);
        let (p, q) = (root_place(&other), root_place(&Value::Obj(me)));
        let [dx, dy, dz] = [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
        let square = dy * dy + dx * dx + dz * dz;
        let n = match square {
            1.0 => [dx, dy, dz],
            s if s < 9.99999993922529e-09 => [0.0; 3],
            s => {
                let k = 1.0 / s.sqrt();
                [dx * k, dy * k, dz * k]
            }
        };
        fl(f32r(f[2] * n[2] + f[1] * n[1] + f[0] * n[0]))
    });
    // from root to root in space, one root of the doubles' sum: a unit in the air is farther off; no other actor: 0
    reg(w, &["Actor::GetDistanceTo"], |_, c, a| {
        let other = arg(a, 0);
        let (Some(me), Value::Obj(_)) = (c.obj.clone(), &other) else { return fl(0.0) };
        let (p, q) = (root_place(&Value::Obj(me)), root_place(&other));
        let [dx, dy, dz] = [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
        fl(f32r((dy * dy + dx * dx + dz * dz).sqrt()))
    });

    // ---------------------------------------------------------------- armies
    reg(w, &["TFTArmyFunctionLibrary::GetArmyForActor", "TFTArmySubsystem::GetActorArmy"], |w, _, a| {
        arg(a, 0).as_obj().and_then(|o| army_of(w, o)).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTArmyFunctionLibrary::GetArmyForAbility"], |w, _, a| {
        match arg(a, 0).as_obj().and_then(ability_of) {
            Some(ab) => army_of(w, &ab.asc().owner()).map(Value::Obj).unwrap_or(Value::None),
            None => Value::None,
        }
    });
    reg(w, &["TFTArmySubsystem::AreEnemyActors"], |_, _, a| match (x_team(&arg(a, 0)), x_team(&arg(a, 1))) {
        (Some(x), Some(y)) => b(x != y),
        _ => b(false),
    });
    reg(w, &["TFTArmySubsystem::AreAllyActors"], |_, _, a| match (x_team(&arg(a, 0)), x_team(&arg(a, 1))) {
        (Some(x), Some(y)) => b(x == y),
        _ => b(false),
    });
    // AreAllyArmies: either army invalid or pooled -> false; both armies' Owners valid -> the two Owners are the same object;
    // else -> the two armies are the same object. An army's Owner is its player (a ghost army has none:
    // natives_more::player_of).
    reg(w, &["TFTArmySubsystem::AreAllyArmies"], |w, _, a| match (arg(a, 0).as_obj().filter(|o| is_army(o)).cloned(), arg(a, 1).as_obj().filter(|o| is_army(o)).cloned()) {
        (Some(x), Some(y)) => {
            if [&x, &y].iter().any(|o| actor(o).map_or(true, |e| act!(e).destroyed.get())) {
                return b(false);
            }
            match (crate::natives_more::player_of(w, &x), crate::natives_more::player_of(w, &y)) {
                (Some(p), Some(q)) => b(Rc::ptr_eq(&p, &q)),
                _ => b(Rc::ptr_eq(&x, &y)),
            }
        }
        _ => b(false),
    });
    reg(w, &["TFTArmySubsystem::GetOpponentArmy", "TFTArmySubsystem::GetEnemyArmy"], |w, _, a| {
        let Some(army) = arg(a, 0).as_obj().filter(|o| is_army(o)).cloned() else { return Value::None };
        let Some(bd) = actor(&army).and_then(|e| act!(e).board()) else { return w.raise("an army with no board") };
        let t = team(&army);
        match bd.all_units().iter().find(|u| team(u) != t) {
            Some(o) => army_of(w, o).map(Value::Obj).unwrap_or(Value::None),
            None => Value::None,
        }
    });
    // ETFTArmyStreakType LossStreak 0 / WinStreak 2 sets that streak to the count, NoStreak 1 both to 0; a non-zero new streak
    // clears the other
    reg(w, &["TFTArmySubsystem::SetArmyStreakTypeAndCount"], |w, _, a| {
        let Some(army) = arg(a, 0).as_obj().filter(|o| is_army(o)).cloned() else { return Value::None };
        let Some(s) = asc_of(&army) else { return Value::None };
        let kind = opt(a, 1, int(1)).i();
        let n = opt(a, 2, int(0)).i() as f64;
        if kind == 1 {
            s.set_base(w, n!("WinStreak"), 0.0);
            s.set_base(w, n!("LossStreak"), 0.0);
        } else if kind == 0 || kind == 2 {
            let (mine, other) = if kind == 0 { (n!("LossStreak"), n!("WinStreak")) } else { (n!("WinStreak"), n!("LossStreak")) };
            s.set_base(w, mine, n);
            if n != 0.0 && s.value(other) != 0.0 {
                s.set_base(w, other, 0.0);
            }
        }
        Value::None
    });
    reg(w, &["TFTArmy::GetBoardActors"], |_, c, _| {
        let Some(army) = army_c(c) else { return Value::new_list(Vec::new()) };
        if let Some(own) = army_entries(&army) {
            return Value::new_list(own.into_iter().filter(|t| t.1 == BOARD).map(|t| Value::Obj(t.0)).collect());
        }
        match actor(&army).and_then(|e| act!(e).board()) {
            // the army's Board entries by the target rules' own walk: the fallen of a fight are among them, its augment prop is not
            Some(_) => Value::new_list(army_units(&army).into_iter().map(Value::Obj).collect()),
            None => Value::new_list(Vec::new()),
        }
    });
    reg(w, &["TFTArmy::GetBenchActors"], |_, c, _| match c.obj.as_ref().and_then(army_entries) {
        Some(own) => Value::new_list(own.into_iter().filter(|t| t.1 == BENCH).map(|t| Value::Obj(t.0)).collect()),
        None => Value::new_list(Vec::new()),
    });
    // ETFTArmyLocation of one of the army's actors (0 None, 1 Board, 2 Bench, 4 OffGrid, 8 Sideboard): army_place.
    // (Taric is tethered by it to the ally he protects.)
    reg(w, &["TFTArmy::GetActorLocation"], |_, c, a| {
        let (Some(army), Some(x)) = (army_c(c), arg(a, 0).as_obj().cloned()) else { return int(0) };
        int(army_place(&army, &x))
    });
    reg(w, &["TFTArmy::GetBenchCount"], |_, c, _| int(c.obj.as_ref().and_then(army_entries).map_or(0, |own| own.iter().filter(|t| t.1 == BENCH).count() as i64)));
    // TFTArmy::IsBenchFull: the army's entries on the bench are at least its BenchCapacity: 9, changed by nothing.
    reg(w, &["TFTArmy::IsBenchFull"], |_, c, _| b(c.obj.as_ref().and_then(army_entries).map_or(0, |own| own.iter().filter(|t| t.1 == BENCH).count() as i32) >= BENCH_SLOTS));
    // TFTGridSubsystem::GridCoordIsValid(Coord): neither Row nor Col below 0 (no upper bound)
    reg(w, &["TFTGridSubsystem::GridCoordIsValid"], |_, _, a| {
        let t = coord_tuple(&arg(a, 0));
        b(t.0 >= 0 && t.1 >= 0)
    });
    // TFTAbilitySubsystem::ActorMatchesTagRequirements(Actor, Requirements): a live (not pooled) actor with an ability
    // system whose tags meet the requirements; otherwise false.
    reg(w, &["TFTAbilitySubsystem::ActorMatchesTagRequirements"], |_, _, a| {
        let alive = arg(a, 0).as_obj().and_then(actor).is_none_or(|e| !act!(e).destroyed.get());
        match arg(a, 0).as_obj().filter(|_| alive).and_then(crate::asc::asc_of) {
            Some(s) => b(meets(&s, &arg(a, 1))),
            None => b(false),
        }
    });
    reg(w, &["TFTArmySubsystem::GetArmyStreakTypeAndCount"], |w, _, a| {
        let x = arg(a, 0);
        let army = match x.as_obj() {
            Some(o) if is_army(o) => Some(o.clone()),
            Some(o) => army_of(w, o),
            None => None,
        };
        let Some(army) = army else { return Value::None };
        let s = asc::asc_of(&army).unwrap();
        let (win, loss) = (f32r(s.value(n!("WinStreak"))), f32r(s.value(n!("LossStreak"))));
        let (t, nn) = if win == 0.0 && loss == 0.0 {
            (1, 0)
        } else if win > 0.0 {
            (2, win.trunc() as i64)
        } else {
            (0, loss.trunc() as i64)
        };
        out(a, 1, int(t));
        out(a, 2, int(nn));
        Value::None
    });
    reg(w, &["TFTArmySubsystem::GetLastFieldedCharacterRecords"], |w, _, a| {
        let x = arg(a, 0);
        let army = match x.as_obj() {
            Some(o) if is_army(o) => Some(o.clone()),
            Some(o) => army_of(w, o),
            None => None,
        };
        match army {
            Some(ar) => Value::new_list(ar.props().get(&n!("@last_fielded")).cloned().unwrap_or(Value::None).items().iter().map(copy_value).collect()),
            None => Value::new_list(Vec::new()),
        }
    });
    reg(w, &["TFTActorSubsystem::FindChildrenWithClass"], |w, _, a| {
        let name = arg(a, 1).class_name();
        let recurse = opt(a, 2, b(false)).truthy();
        let mut outv = Vec::new();
        fn walk(w: &World, x: &ObjRef, name: Option<Name>, recurse: bool, out: &mut Vec<Value>) {
            for child in children_of(w, x) {
                if name.map_or(true, |n| w.image.is_a(child.cls, n)) {
                    out.push(Value::Obj(child.clone()));
                }
                if recurse {
                    walk(w, &child, name, recurse, out);
                }
            }
        }
        if let Some(x) = arg(a, 0).as_obj().filter(|o| is_actor(o)) {
            walk(w, x, name, recurse, &mut outv);
        }
        Value::new_list(outv)
    });
    reg(w, &["TFTRoundSubsystem::GetElapsedTime"], |w, _, _| fl(pmax(w.now.get() - w.phase_start.get(), 0.0)));
    reg(w, &["TFTRoundSubsystem::GetCurrentRoundType"], |w, _, _| int(w.part::<RoundType>("round type").0.get().unwrap_or(3)));
    // (as IsActorOnBench and IsActorOffGrid: the army's location of it is Board (1), fallen or not)
    reg(w, &["TFTArmySubsystem::IsActorOnBoard"], |w, _, a| b(at_army_location(w, &arg(a, 0), BOARD)));
    // IsActorOnBench(Actor): the actor valid and not pooled, its owning army valid and not pooled, and the army's location of
    // it (TFTArmy::GetActorLocation) is Bench (2). A fight world's armies hold no entries: never on a bench there.
    reg(w, &["TFTArmySubsystem::IsActorOnBench"], |w, _, a| {
        let Some(u) = arg(a, 0).as_obj().filter(|o| is_actor(o) && !crate::natives_more::pooled(o)).cloned() else { return b(false) };
        let Some(army) = army_of(w, &u).filter(|x| !crate::natives_more::pooled(x)) else { return b(false) };
        b(army_entries(&army).is_some_and(|own| own.iter().any(|t| Rc::ptr_eq(&t.0, &u) && t.1 == BENCH)))
    });
    // IsActorAtArmyLocation(Actor, Location) and IsActorOffGrid(Actor): as IsActorOnBench above: the actor valid and not
    // pooled, its owning army valid and not pooled, and the army's location of it (army_place) the one asked. (GA_Celebration_C
    // and GA_MadScience_C ask IsActorOffGrid.)
    reg(w, &["TFTArmySubsystem::IsActorOffGrid"], |w, _, a| b(at_army_location(w, &arg(a, 0), OFF_GRID)));
    reg(w, &["TFTArmySubsystem::IsActorAtArmyLocation"], |w, _, a| b(at_army_location(w, &arg(a, 0), opt(a, 1, int(0)).i())));

    // ---------------------------------------------------------------- damage and combat helpers
    reg(w, &["TFTDamageFunctionLibrary::IsActorDead"], |_, _, a| b(arg(a, 0).as_obj().and_then(actor).map_or(false, |e| act!(e).dead())));
    reg(w, &["TFTDamageFunctionLibrary::ExecuteActor"], |w, _, a| {
        let Some(u) = arg(a, 0).as_obj().filter(|o| is_actor(o)).cloned() else { return b(false) };
        let e = actor(&u).unwrap();
        if act!(e).dead() {
            return b(false);
        }
        if let Some(h) = act!(e).asc.attrs.borrow_mut().get_mut(&n!("Health")) {
            h[0] = 0.0;
            h[1] = 0.0;
        }
        die(w, &u);
        b(true)
    });
    reg(w, &["TFTCombatSubsystem::IsActorInCombat"], |_, _, a| b(in_combat(&arg(a, 0))));
    reg(w, &["TFTCombatSubsystem::IsWithinAttackableRange"], |w, _, a| match (arg(a, 0).as_obj(), arg(a, 1).as_obj()) {
        (Some(x), Some(y)) if is_actor(x) && is_actor(y) => b(in_reach(w, x, Some(y))),
        _ => b(false),
    });
    reg(w, &["TFTCombatSubsystem::MakeDebuffGameplayEffectSpecHandle"], |w, _, a| {
        let (Some(s), Some(cls)) = (asc_v(&arg(a, 0)), arg(a, 1).class_name()) else { return Value::None };
        let spec = s.make_spec(w, cls, opt(a, 2, fl(1.0)).f(), None);
        // (the caller number alone; the effect's own duration asks for it, asc.rs duration_magnitude)
        spec.set_by_caller.borrow_mut().insert(n!("Debuff.SetDuration"), f32r(opt(a, 3, fl(0.0)).f()));
        Value::Ext(spec)
    });
    // (a pooled actor's Level is not found: the actor's own answer, 1)
    reg(w, &["TFTAbilitySubsystem::GetActorLevel"], |_, _, a| {
        let s = asc_v(&arg(a, 0)).filter(|s| !crate::natives_more::pooled(&s.owner()));
        int(s.map_or(1, |s| s.value_or(n!("Level"), 1.0) as i64))
    });
    reg(w, &["TFTAbilitySubsystem::SetActorLevel"], |w, _, a| {
        if let Some(s) = asc_v(&arg(a, 0)) {
            s.set_base(w, n!("Level"), arg(a, 1).f());
        }
        Value::None
    });
    reg(w, &["TFTActor::GetBaseActorData"], |_, c, _| c.obj.as_ref().and_then(crate::natives_more::base_data).map(Value::Obj).unwrap_or(Value::None));
    // GetActorData: the stack's top entry, or the actor's default data on an empty stack
    reg(w, &["TFTActor::GetActorData", "TFTCharacter::GetCharacterData"], |_, c, _| {
        c.obj.as_ref().and_then(actor).and_then(|e| act!(e).data.borrow().clone()).map(|d| Value::Obj(crate::data_modifiers::asset(&d))).unwrap_or(Value::None)
    });
    reg(w, &["TFTActor::GetActorId"], |_, c, _| int(c.obj.as_ref().and_then(actor).map_or(0, |e| act!(e).actor_id.get())));
    reg(w, &["ActorComponent::GetOwner"], |_, c, _| c.obj.as_ref().and_then(|o| o.outer()).map(Value::Obj).unwrap_or(Value::None));

    // ---------------------------------------------------------------- more
    // a place's height: a vector's Z, an actor's root
    fn z_of(v: &Value) -> f64 {
        match v {
            Value::Struct(_) => getf(v, "Z", 0.0),
            _ => BOARD_Z + v.as_obj().and_then(actor).map_or(0.0, |e| act!(e).pos_z.get()),
        }
    }
    // ProjectDistanceThroughTarget and OffsetDistanceBehindTarget: the same way on from the Source or from the Target
    fn along_the_way(w: &World, a: &[Value], from_target: bool) -> Value {
        let (src, tgt) = (arg(a, 0), arg(a, 1));
        let (Some(p), Some(q)) = (pos_of(&src), pos_of(&tgt)) else { return w.raise("a distance through a target without places") };
        // Source + GetSafeNormal(Target - Source) x Distance in 3-D (a squared length of 1 kept; below 1e-8 the zero vector,
        // so the Source itself). A place's height: a vector's Z, an actor's root (the board's height plus its lift, as
        // K2_GetActorLocation). Jax's EDM lasers start at his place mid-slam (EDMLaserStartPos, GA_Jax19_Spell_C).
        let (pz, qz) = (z_of(&src), z_of(&tgt));
        let (dx, dy, dz) = (q.0 - p.0, q.1 - p.1, qz - pz);
        let sq = dx * dx + dy * dy + dz * dz;
        let d = arg(a, 2).f();
        let (ux, uy, uz) = if sq == 1.0 {
            (dx, dy, dz)
        } else if sq < 9.99999993922529e-09 {
            (0.0, 0.0, 0.0)
        } else {
            let k = 1.0 / sq.sqrt();
            (dx * k, dy * k, dz * k)
        };
        // OffsetDistanceBehindTarget: Target + the same x Distance. Qiyana's wave thrown while she is knocked up goes down
        // through the board.
        let (bx, by, bz) = if from_target { (q.0, q.1, qz) } else { (p.0, p.1, pz) };
        vec3(bx + ux * d, by + uy * d, bz + uz * d)
    }
    reg(w, &["TFTMathSubsystem::ProjectDistanceThroughTarget", "TFTMathFunctionLibrary::ProjectDistanceThroughTarget"], |w, _, a| along_the_way(w, a, false));
    reg(w, &["TFTMathSubsystem::OffsetDistanceBehindTarget", "TFTMathFunctionLibrary::OffsetDistanceBehindTarget"], |w, _, a| along_the_way(w, a, true));
    // TFTMathSubsystem::FindRectangleRotationFromLocationToHitActorsWithRequired(Location, Length, Width, Actors,
    // RequiredActor, out OutHitActors, out OutRectangleCenter, NumAngleSamples, FacingDirection, FacingAngle, bDrawDebug)
    // -> Rotator: the candidates are Actors and RequiredActor; none or NumAngleSamples < 1: no search (zero rotator, the
    // centre the location). The samples: a FacingDirection of zero (2D) -> 360/N apart from yaw 0; else around its yaw,
    // FacingAngle clamped to [0, 360]: 360 -> 360/N apart from yaw - 180, else FacingAngle/(N-1) apart from yaw -
    // FacingAngle/2 (one sample: the yaw). Each sample (single floats): a box Length x Width from the location along the
    // yaw, its centre at Length/2, overlapped with the units' capsules (UNIT_RADIUS); the candidates it overlaps are its
    // hits. A sample counts only if RequiredActor is none or among its hits; the best has more hits, ties (with a
    // RequiredActor) to the sample nearest the direction to RequiredActor (the larger dot product). Out: the best's hits,
    // its centre, its yaw. Bard's and Mordekaiser's spells. The overlap is the box against each living unit's capsule in 2D
    // (rounded corners). The hits come in the candidates' order, not in the physics query's (overlap_tree): none of its
    // three users asks for it (Bard's and Mordekaiser's hit each, Sett's takes the centre and the yaw).
    // The plain form is the same body without a required actor: its arguments miss that one, and among samples that hit as
    // many the FIRST stays, the one furthest to the negative side of the facing. Sett's hero augment throws his dead target
    // along the box found.
    // The centre stands at the Location's own height, the board's only for one who stands on it (Sett can throw from the air).
    // (k: the place of OutHitActors)
    fn rectangle_rotation(c: &Ctx, a: &[Value], required: Option<ObjRef>, k: usize) -> Value {
        let rot = |yaw: f64| st(&[("Pitch", fl(0.0)), ("Yaw", fl(yaw)), ("Roll", fl(0.0))]);
        let Some(loc) = pos_of(&arg(a, 0)) else { return rot(0.0) };
        let height = z_of(&arg(a, 0));
        let (len, width) = (arg(a, 1).f() as f32, arg(a, 2).f() as f32);
        let mut cands: Vec<ObjRef> = arg(a, 3).items().iter().filter_map(|v| v.as_obj().cloned()).collect();
        if let Some(r) = &required {
            if !cands.iter().any(|x| Rc::ptr_eq(x, r)) {
                cands.push(r.clone());
            }
        }
        let n = arg(a, k + 2).i();
        let centre = |yaw: f32| {
            let (s, co) = (yaw * 0.017453292f32).sin_cos();
            vec3(loc.0 + (len * 0.5) as f64 * co as f64, loc.1 + (len * 0.5) as f64 * s as f64, height)
        };
        out(a, k, Value::new_list(Vec::new()));
        out(a, k + 1, vec3(loc.0, loc.1, height));
        if n < 1 || cands.is_empty() {
            return rot(0.0);
        }
        // the direction to RequiredActor (2D, normalized; none: zero)
        let to_req = required.as_ref().and_then(|r| pos_of(&Value::Obj(r.clone()))).map(|q| (q.0 - loc.0, q.1 - loc.1)).map_or((0.0, 0.0), |(dx, dy)| {
            let l2 = dx * dx + dy * dy;
            if l2 < 9.99999993922529e-09 { (0.0, 0.0) } else { (dx / l2.sqrt(), dy / l2.sqrt()) }
        });
        let fd = arg(a, k + 3);
        let (fx, fy) = (getf(&fd, "X", 0.0), getf(&fd, "Y", 0.0));
        let fl2 = fx * fx + fy * fy;
        let (mut best_yaw, step, start): (f32, f32, f32);
        if fl2 < 9.99999993922529e-09 {
            best_yaw = 0.0;
            step = 360.0 / n as f32;
            start = 0.0;
        } else {
            let yaw = fy.atan2(fx).to_degrees() as f32;
            best_yaw = yaw;
            let cone = (arg(a, k + 4).f() as f32).clamp(0.0, 360.0);
            if cone >= 360.0 {
                step = 360.0 / n as f32;
                start = yaw - 180.0;
            } else if n - 1 == 0 {
                step = 0.0;
                start = yaw;
            } else {
                step = cone / (n - 1) as f32;
                start = yaw - cone * 0.5;
            }
        }
        let bd = c.obj.clone().and_then(|o| board_of(&Value::Obj(o))).or_else(|| cands.iter().find_map(|x| board_of(&Value::Obj(x.clone()))));
        let alive: Vec<ObjRef> = bd.map(|b| b.alive()).unwrap_or_default();
        let (hl, hw) = ((len * 0.5) as f64, (width * 0.5) as f64);
        let (mut best_n, mut best_dot, mut best_hits) = (0usize, f64::from(-f32::MAX), Vec::new());
        for i in 0..n.max(1) {
            let ang = start + step * i as f32;
            let (s, co) = (ang * 0.017453292f32).sin_cos();
            let (dx, dy) = (co as f64, s as f64);
            let cen = (loc.0 + hl * dx, loc.1 + hl * dy);
            // r: the unit's capsule, 55 for every unit: a scale widens what is drawn alone
            let inside = |p: (f64, f64), r: f64| {
                let (px, py_) = (p.0 - cen.0, p.1 - cen.1);
                let along = (px * dx + py_ * dy).abs();
                let across = (px * -dy + py_ * dx).abs();
                let (oa, oc) = ((along - hl).max(0.0), (across - hw).max(0.0));
                // an overlap query's edge grows by 1e-6 x its longest side, here the box's height of 20000: nearer than 55.02
                oa * oa + oc * oc < (r + 0.02) * (r + 0.02)
            };
            let hits: Vec<ObjRef> = cands.iter().filter(|x| alive.iter().any(|v| Rc::ptr_eq(v, x)) && pos_of(&Value::Obj((*x).clone())).is_some_and(|p| inside(p, crate::natives_tft::UNIT_RADIUS))).cloned().collect();
            let req_hit = required.as_ref().is_none_or(|q| hits.iter().any(|x| Rc::ptr_eq(x, q)));
            if !req_hit {
                continue;
            }
            let dot = to_req.0 * dx + to_req.1 * dy;
            if best_n < hits.len() || (required.is_some() && hits.len() == best_n && best_dot < dot) {
                best_n = hits.len();
                best_dot = dot;
                best_yaw = ang;
                best_hits = hits;
            }
        }
        out(a, k, Value::new_list(best_hits.into_iter().map(Value::Obj).collect()));
        out(a, k + 1, centre(best_yaw));
        rot(best_yaw as f64)
    }
    reg(w, &["TFTMathSubsystem::FindRectangleRotationFromLocationToHitActorsWithRequired"], |_, c, a| rectangle_rotation(c, a, arg(a, 4).as_obj().cloned(), 5));
    reg(w, &["TFTMathSubsystem::FindRectangleRotationFromLocationToHitActors"], |_, c, a| rectangle_rotation(c, a, None, 4));
    reg(w, &["TFTMathSubsystem::GetEquidistantPointsOnCirclePerimeter"], |w, _, a| {
        let Some(p) = pos_of(&arg(a, 0)) else { return w.raise("a circle without a centre") };
        let z = if matches!(arg(a, 0), Value::Struct(_)) { getf(&arg(a, 0), "Z", 0.0) } else { BOARD_Z };
        let radius = arg(a, 1).f();
        let facing = opt(a, 4, Value::None);
        let mut base = if matches!(facing, Value::Struct(_)) && (facing.get(crate::n!("X")).truthy() || facing.get(crate::n!("Y")).truthy()) {
            getf(&facing, "Y", 0.0).atan2(getf(&facing, "X", 1.0))
        } else {
            0.0
        };
        base += opt(a, 3, fl(0.0)).f().to_radians();
        let nn = arg(a, 2).i().max(0);
        let tau = 2.0 * std::f64::consts::PI;
        Value::new_list(
            (0..nn)
                .map(|i| {
                    let ang = base + tau * i as f64 / nn as f64;
                    vec3(p.0 + radius * ang.cos(), p.1 + radius * ang.sin(), z)
                })
                .collect(),
        )
    });
    // the sums of the live actors' root places (X, Y and Z, from 0 in the array's order), each times 1.0 / count; none
    // counted: the zero vector
    reg(w, &["GameplayStatics::GetActorArrayAverageLocation"], |_, _, a| {
        let (mut n, mut s) = (0usize, [0.0f64; 3]);
        for v in arg(a, 0).items() {
            let Some(p) = pos_of(&v) else { continue };
            let z = BOARD_Z + v.as_obj().and_then(actor).map_or(0.0, |e| act!(e).pos_z.get());
            n += 1;
            s = [s[0] + p.0, s[1] + p.1, s[2] + z];
        }
        if n == 0 {
            return vec3(0.0, 0.0, 0.0);
        }
        let r = 1.0 / n as f64;
        vec3(r * s[0], r * s[1], r * s[2])
    });
    reg(w, &["TFTGrid::GetHexDistance"], |_, _, a| int(hexdist(coord_tuple(&arg(a, 0)), coord_tuple(&arg(a, 1))) as i64));
    reg(w, &["TFTGrid::ConvertHexDistanceToWorldDistance"], |w, _, a| fl(f32r(arg(a, 0).f() * w.grid.slot_size)));
    reg(w, &["TFTGrid::ConvertWorldDistanceToHexDistance"], |w, _, a| fl(f32r(arg(a, 0).f() / w.grid.slot_size)));
    reg(w, &["TFTGrid::GetAllGridCoords"], |w, _, a| {
        out(a, 0, Value::new_list(w.slots.iter().map(|c| coord_struct(Some(*c))).collect()));
        Value::None
    });
    // TFTGrid::GetGridCoordsInRow / GetGridCoordsInCol: every coord of the row (cols 0..GridCols) or the column (rows
    // 0..GridRows), in order, that passes the query, appended to OutCoords. ETFTGridCoordQueryType: 0 occupied (inside the
    // grid and its slot has an occupant), 1 free (inside, no occupant), 2 inside. The wolves' leap
    // (GA_Minion_Wolf19_CombatPassive GetEndLocation): their column's free coords, the last in the grid's first half, else
    // the first.
    fn coord_query(w: &World, bd: Option<&Rc<Board>>, t: (i32, i32), query: i64) -> bool {
        let inside = 0 <= t.0 && t.0 < w.grid.rows && 0 <= t.1 && t.1 < w.grid.cols;
        let held = || bd.is_some_and(|b| b.alive().iter().any(|v| coord(v) == Some(t)));
        match query {
            0 => inside && held(),
            1 => inside && !held(),
            2 => inside,
            _ => false,
        }
    }
    fn coords_in_line(w: &World, obj: Option<ObjRef>, a: &[Value], by_row: bool) -> Value {
        let bd = obj.and_then(|o| board_of(&Value::Obj(o)));
        let at = opt(a, 0, int(0)).i() as i32;
        let query = opt(a, 1, int(0)).i();
        let mut got: Vec<Value> = match a.get(2) {
            Some(Value::Place(p)) => p.get().items(),
            _ => Vec::new(),
        };
        let n = if by_row { w.grid.cols } else { w.grid.rows };
        for k in 0..n {
            let t = if by_row { (at, k) } else { (k, at) };
            if coord_query(w, bd.as_ref(), t, query) {
                got.push(coord_struct(Some(t)));
            }
        }
        let v = Value::new_list(got);
        out(a, 2, v.clone());
        v
    }
    reg(w, &["TFTGrid::GetGridCoordsInRow"], |w, c, a| coords_in_line(w, c.obj.clone(), a, true));
    reg(w, &["TFTGrid::GetGridCoordsInCol"], |w, c, a| coords_in_line(w, c.obj.clone(), a, false));
    // TFTGrid::IsFirstHalf(Coord): Row <= (GridRows - 1) >> 1 (GridRows 0: Row <= 0)
    reg(w, &["TFTGrid::IsFirstHalf"], |w, _, a| {
        let r = w.grid.rows;
        b(coord_tuple(&arg(a, 0)).0 <= (if r > 0 { r - 1 } else { r }) >> 1)
    });
    reg(w, &["TFTGrid::IsCoordUnoccupied"], |w, c, a| {
        let bd = c.obj.clone().and_then(|o| board_of(&Value::Obj(o)));
        let t = coord_tuple(&arg(a, 0));
        b(on_grid(w, t) && !bd.map_or(false, |b| b.alive().iter().any(|v| coord(v) == Some(t))))
    });
    reg(w, &["TFTGrid::GetSlotForCoord"], |w, _, a| {
        let t = coord_tuple(&arg(a, 0));
        int(if on_grid(w, t) { (t.0 * w.grid.cols + t.1) as i64 } else { -1 })
    });
    // GetGridCols and GetSlotOccupantByCoord(Coord): the actor on the grid's slot of that row and column; none when there is
    // no such slot or it is empty. TR_Sort_BySafetyScore_C puts a corner boxed in by allies last with them.
    reg(w, &["TFTGrid::GetGridCols"], |w, c, _| int(if c.obj.as_ref().is_some_and(|g| g.get(n!("@bench_center")).is_some()) { BENCH_SLOTS as i64 } else { w.grid.cols as i64 }));
    reg(w, &["TFTGrid::GetSlotOccupantByCoord"], |w, c, a| {
        let t = coord_tuple(&arg(a, 0));
        let bd = c.obj.clone().and_then(|o| board_of(&Value::Obj(o))).filter(|_| on_grid(w, t));
        bd.and_then(|b| b.alive().into_iter().find(|u| coord(u) == Some(t))).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTGrid::GetGridMeshForGridCoord"], |w, c, a| {
        let bd = c.obj.clone().and_then(|o| board_of(&Value::Obj(o)));
        slot_at(w, bd.as_ref(), coord_tuple(&arg(a, 0))).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTGrid::GetSlotForComponent"], |_, _, a| match arg(a, 0).as_obj().filter(|o| slot_of(o).is_some()) {
        Some(o) => int(o.get_n(crate::n!("Index")).i()),
        None => int(-1),
    });
    // The bench of the board the army is deployed on (1 x 9 slots): the home team's behind row 0, the visitors' beyond row
    // 7, at BENCHES' places. Its centre (GetGridCenter) is 3-star Zeri's cast place (GA_Zeri19_Spell_C takes its X) and the
    // chair of Renekton's hero augment (GA_Renekton19_HeroAugment_Passive_C: its X, his own Y); Treetop Archers shoot from
    // it. Its Slots: GA_Virtuoso19_TrackCaptivatedDeaths_C throws a captivated enemy's gold to
    // Slots[GetAvailableBenchSlot()] (or the last slot) with CD_Virtuoso19_ThrowGoldToBench and waits for its
    // "CaptivatedLoot" projectile to arrive there. The bench is made once per army and board (scripts keep and compare its
    // slots); a slot's Coord is (Row 0, Col k) of the bench's own grid, so the board's hex natives do not take it for a hex.
    reg(w, &["TFTArmy::GetDeployedBench"], |w, c, _| {
        let Some(ar) = army_c(c) else { return Value::None };
        let board = actor(&ar).and_then(|e| act!(e).board());
        if let Some(Value::Obj(g)) = ar.props().get(&n!("@deployed_bench")).cloned() {
            let same = match (g.props().get(&n!("@bench_board")).cloned(), board.as_ref()) {
                (Some(Value::Int(p)), Some(bd)) => p == bd.number as i64,
                (None, None) => true,
                _ => false,
            };
            if same {
                return Value::Obj(g);
            }
        }
        let home = actor(&ar).map_or(true, |e| act!(e).team.get() == 0);
        let g = w.make_obj(n!("TFTGrid"), n!("Bench"), w.image.class_defaults(n!("TFTGrid")), None);
        let hex_zero = w.centre_for(board.as_ref(), (0, 0));
        g.set(n!("@bench_center"), bench_center(hex_zero, home));
        let slots: Vec<Value> = (0..BENCH_SLOTS).map(|k| Value::Obj(make_bench_slot(w, k, bench_place(hex_zero, home, k)))).collect();
        g.set(n!("Slots"), Value::new_list(slots));
        if let Some(bd) = board.as_ref() {
            // the board's number, not its address: a new board can stand at a freed one's address
            g.set(n!("@bench_board"), int(bd.number as i64));
        }
        ar.set(n!("@deployed_bench"), Value::Obj(g.clone()));
        Value::Obj(g)
    });
    // TFTArmy::GetAvailableBenchSlot: BenchSize below 1: -1; else the first k in 0..BenchSize that no entry of the army holds
    // at location Bench with slot k; all held: -1. BenchSize is 9. The armies of a fight on its own hold no entries: 0 there.
    // In a match the entries' slots are the bench slots.
    reg(w, &["TFTArmy::GetAvailableBenchSlot"], |_, c, _| {
        let own = c.obj.as_ref().and_then(army_entries).unwrap_or_default();
        int((0..BENCH_SLOTS as i64).find(|k| !own.iter().any(|t| t.1 == BENCH && t.2 == *k)).unwrap_or(-1))
    });
    reg(w, &["TFTArmy::GetDeployedBoard"], |w, c, _| army_c(c).map_or(Value::None, |ar| deployed_board(w, &ar)));
    reg(w, &["TFTArmy::GetHomeGrid"], |w, c, _| army_c(c).map_or(Value::None, |ar| home_grid(w, &ar)));
    reg(w, &["TFTTeamSubsystem::IsActorOnHomeGrid"], |_, _, a| b(x_team(&arg(a, 0)) == Some(0)));
    // the unit's attack reach in cm, as a float (TR_Add_SafestHexesWithinHexRange's "in range of the current target" test
    // asks it), in float32 throughout: r = the AttackRange attribute; r > 0 and a buffer list: r +=
    // buffers[min(floor(r + 0.5), n) - 1]; the result SlotSize x r. An invalid actor: 0.
    reg(w, &["TFTCombatSubsystem::GetAttackRangeWorldSpace"], |w, _, a| {
        let range = arg(a, 0).as_obj().and_then(asc::asc_of).map_or(0.0, |s| s.value(crate::n!("AttackRange")));
        let mut r = range as f32;
        let bufs = &w.grid.buffers;
        if r > 0.0 && !bufs.is_empty() {
            let i = ((r + 0.5).floor() as i64).min(bufs.len() as i64);
            let k = if i - 1 < 0 { (bufs.len() as i64 + i - 1) as usize } else { (i - 1) as usize };
            r += bufs[k] as f32;
        }
        fl((w.grid.slot_size as f32 * r) as f64)
    });
    // on Current or on a round given (natives_gas.rs round_is_pvp, round_is_pve)
    reg(w, &["TFTRoundSubsystem::GetIsCurrentRoundPVPCombat"], |w, _, _| b(crate::natives_gas::round_is_pvp(w, &Value::None)));
    reg(w, &["TFTRoundSubsystem::GetIsRoundPVPCombat"], |w, _, a| b(crate::natives_gas::round_is_pvp(w, &arg(a, 0))));
    reg(w, &["TFTRoundSubsystem::GetIsCurrentRoundPVECombat"], |w, _, _| b(crate::natives_gas::round_is_pve(w, &Value::None)));
    reg(w, &["TFTRoundSubsystem::GetCurrentPhase"], |w, _, _| int(w.phase.get()));
    reg(w, &["TFTRoundSubsystem::GetCurrentStageNumber"], |w, _, _| int(w.stage.get()));
    // IsChampion: the actor's data is a TFTChampionData. IsChampionGameplay: that, and its ABILITY SYSTEM (none: true) has not
    // the tag Champion.DoesNotCountAsGameplayChampion: from its data's GameplayTagsComponent (Meeps, Baron Nashor's
    // instruments, the idols, Pentakill's ghouls and maidens ...) or from an effect on it
    // (GE_DoesNotCountAsChampionGameplay, Rakan's clones, Hold The Line's backliners, the Virtuosos' statue). Dr. Mundo's
    // contract counts only such a takedown.
    // TFTChampionLibrary::MatchesChampionData(Actor, ChampionData): a valid ChampionData that is the actor's current champion
    // data; an actor that is no character, or whose data is no champion's, matches nothing.
    reg(w, &["TFTChampionLibrary::MatchesChampionData"], |_, _, a| {
        let want = arg(a, 1);
        let Some(want) = want.as_obj() else { return b(false) };
        b(champion_data(&arg(a, 0)).map_or(false, |d| Rc::ptr_eq(&d, want)))
    });
    reg(w, &["TFTChampionSubsystem::IsChampion"], |_, _, a| b(champion_data(&arg(a, 0)).is_some()));
    // IsRegisteredChampion(data): the subsystem's list holds the data: the champion table's rows with the table modifiers
    // registered for it, only TFTChampionData, each once, in row order: tables::table_datas.
    reg(w, &["TFTChampionSubsystem::IsRegisteredChampion"], |w, _, a| {
        let Some(d) = arg(a, 0).as_obj().cloned() else { return b(false) };
        let t = w.part::<crate::natives_shop::ChampionTable>("champion table").0.borrow().clone();
        let table = match t {
            Some(Value::Obj(o)) => Some(o),
            _ => w.image.object_str(*crate::natives_shop::CHAMPION_TABLE),
        };
        b(table.map_or(false, |t| crate::tables::table_datas(w, &t).iter().any(|x| Rc::ptr_eq(x, &d))))
    });
    // GetAllChampionDataWithTrait(Trait): empty for an invalid trait; else the registered champions (the list of
    // IsRegisteredChampion) whose trait component holds the trait. Caller: GA_KDA19_StarPower_C.HandleStarUp.
    reg(w, &["TFTChampionSubsystem::GetAllChampionDataWithTrait"], |w, _, a| {
        let trait_data = arg(a, 0);
        if trait_data.as_obj().is_none() {
            return Value::new_list(Vec::new());
        }
        let t = w.part::<crate::natives_shop::ChampionTable>("champion table").0.borrow().clone();
        let table = match t {
            Some(Value::Obj(o)) => Some(o),
            _ => w.image.object_str(*crate::natives_shop::CHAMPION_TABLE),
        };
        let datas = table.map(|t| crate::tables::table_datas(w, &t)).unwrap_or_default();
        Value::new_list(
            datas
                .into_iter()
                .filter(|d| crate::variation::of(w).component(d, n!("TraitComponent")).get(n!("ContributionEntries")).items().iter().any(|e| is(&e.get(n!("TraitData")), &trait_data)))
                .map(Value::Obj)
                .collect(),
        )
    });
    reg(w, &["TFTChampionSubsystem::IsChampionGameplay"], |_, _, a| {
        let x = arg(a, 0);
        b(champion_data(&x).is_some() && !x_asc(&x).is_some_and(|s| s.tags.has(n!("Champion.DoesNotCountAsGameplayChampion"))))
    });
    reg(
        w,
        &[
            "GameplayStatics::PlaySound2D",
            "GameplayStatics::PlaySoundAtLocation",
            "GameplayStatics::SpawnEmitterAtLocation",
        ],
        |_, _, _| Value::None,
    );
    reg(w, &["GameplayStatics::SpawnObject"], |w, _, a| match arg(a, 0).class_name() {
        Some(c) => Value::Obj(w.new_obj(c, c, arg(a, 1).as_obj().cloned())),
        None => Value::None,
    });
    // RGIPoolingLibrary::GetFromPoolOrInstantiate_BP(WorldContext, ObjectClass, Outer, Name) (Set 19 scripts): a new object of
    // the class, as SpawnObject. A pooled one's leftover fields cannot matter: its one user hands it to
    // GrantAndTryActivateAbility, whose instance is a duplicate of it, and nothing ever writes the object itself.
    reg(w, &["RGIPoolingLibrary::GetFromPoolOrInstantiate_BP"], |w, _, a| match arg(a, 1).class_name() {
        Some(c) => Value::Obj(w.new_obj(c, c, arg(a, 2).as_obj().cloned())),
        None => Value::None,
    });
    // TFTFloatingLabelPlayerSubsystem::AddFloatingLabelsToActor: the UI's floating labels (no rule reads them): nothing made,
    // false.
    reg(w, &["TFTFloatingLabelPlayerSubsystem::AddFloatingLabelsToActor"], |_, _, _| Value::Bool(false));
    // the same UI labels: nothing made (no rule reads them)
    reg(w, &["TFTFloatingLabelPlayerSubsystem::AddFloatingLabelsToActorWithData", "TFTFloatingLabelPlayerSubsystem::RemoveFloatingLabels"], |_, _, _| Value::None);
    // TFTMovementSubsystem::SetLocationAndRotation(Actor, Location, Rotation, bSnapToNavigation, Instigator) -> bool
    // (Heavenscale's ultimatum placing units at offsets from the board's centre): the held move is cancelled and a Duration 0
    // move affecting and persisting place and rotation is made in the call: an instant place and facing. The snap onto
    // navigation leaves a point on the board where it is. The cancel is SetLocation's: the running step or roam ends in the
    // call and a held grid move (PendingTeleport, on the same handle) goes.
    reg(w, &["TFTMovementSubsystem::SetLocationAndRotation"], |w, _, a| {
        let Some(e) = arg(a, 0).as_obj().and_then(actor) else { return Value::Bool(false) };
        // the same request as SetLocation's (cancel, then a request of priority 4 in the call), with a rotation beside the
        // place: what the unit's other moves do in a request they do in this one too
        let loc = arg(a, 1);
        if let (Some(u), Value::Struct(_)) = (arg(a, 0).as_obj(), &loc) {
            set_location(w, u, &loc);
        }
        let yaw = getf(&arg(a, 2), "Yaw", 0.0).to_radians();
        crate::world::main_turn_layer(act!(e), w.now.get(), yaw);
        Value::Bool(true)
    });
    // TFTMovementLibrary::SetRotation(Actor, Rotation, Instigator) -> bool: the rotation handle's move cancelled, then a
    // persisting rotation-only teleport of priority 1: the lowest layer, seen at once by an actor without a higher one, under a
    // face move (3), a step (4) or a timeline's part (9) later.
    reg(w, &["TFTMovementLibrary::SetRotation"], |w, _, a| {
        let Some(e) = arg(a, 0).as_obj().and_then(actor) else { return Value::Bool(false) };
        crate::world::turn_layer(act!(e), w.now.get(), 1, getf(&arg(a, 1), "Yaw", 0.0).to_radians());
        Value::Bool(true)
    });
    reg(w, &["TFTArmySubsystem::GetGhostArmy"], |w, _, _| ghost_army(w).map(Value::Obj).unwrap_or(Value::None));
    // TFTArmySubsystem::GetGhostArmySourcePlayer: the player of the ghost army's clone source (engine_match.rs
    // create_ghost_army links it); none without a ghost
    reg(w, &["TFTArmySubsystem::GetGhostArmySourcePlayer"], |w, _, _| {
        let src = ghost_army(w).and_then(|g| g.props().get(&n!("CloneSource")).and_then(|v| v.as_obj().cloned()));
        src.and_then(|a| crate::natives_more::player_of(w, &a)).map(Value::Obj).unwrap_or(Value::None)
    });
    // TFTGrid::GetGridBoundingBox: the grid's first slot's place and its last's; with SlotSize (214.0): Min = first's x less
    // half a slot, y less a whole slot, z less 2^42; Max = last's x plus half a slot, y plus a whole slot, z plus 2^42;
    // IsValid 1. (Bard's meep wave, Lux's ability, Draven, Thief's Gloves' dash.)
    reg(w, &["TFTGrid::GetGridBoundingBox"], |w, c, _| {
        let s = w.grid.slot_size;
        let (rows, cols) = (w.grid.rows, w.grid.cols);
        let own = c.obj.as_ref().and_then(|o| board_of(&Value::Obj(o.clone())));
        let first = w.centre_for(own.as_ref(), (0, 0));
        let last = w.centre_for(own.as_ref(), (rows - 1, cols - 1));
        let big = (2.0f64).powi(42);
        st(&[("Min", crate::vm::xyz(first.0 - s * 0.5, first.1 - s, BOARD_Z - big)), ("Max", crate::vm::xyz(last.0 + s * 0.5, last.1 + s, BOARD_Z + big)), ("IsValid", int(1))])
    });
    // TFTGrid::IsCoordValid(Coord) -> bool: 0 <= Row < the grid's row count and 0 <= Col < its column count.
    // GA_RoamingMovement's GetNearestCoordForStun calls it.
    reg(w, &["TFTGrid::IsCoordValid"], |w, _, a| {
        let (r, c) = coord_tuple(&arg(a, 0));
        b(r >= 0 && (r as i64) < w.grid.rows as i64 && c >= 0 && (c as i64) < w.grid.cols as i64)
    });
    // TFTMathSubsystem::GetPointOnBoxFromRay(RayOrigin, RayDirection, BoundingBox, ExtraDistance, out OutPoint) -> bool:
    // OutPoint the origin; a valid box and a direction (normalized in 3D) with a component over 1e-4: Unreal's slab test per
    // axis (a near-zero component: the origin within that slab, else none); entry > exit: none; an exit at 0 or more:
    // OutPoint = origin + dir x (exit + ExtraDistance), true. (Bard's spell: the meep's line from one side of the grid to the
    // other.)
    reg(w, &["TFTMathSubsystem::GetPointOnBoxFromRay"], |_, _, a| {
        let o = arg(a, 0);
        let org = [getf(&o, "X", 0.0), getf(&o, "Y", 0.0), getf(&o, "Z", 0.0)];
        out(a, 4, crate::vm::xyz(org[0], org[1], org[2]));
        let bx = arg(a, 2);
        if !bx.get(n!("IsValid")).truthy() {
            return b(false);
        }
        let dv = arg(a, 1);
        let mut d = [getf(&dv, "X", 0.0), getf(&dv, "Y", 0.0), getf(&dv, "Z", 0.0)];
        let l2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
        if l2 != 1.0 {
            if l2 < 9.99999993922529e-09 {
                d = [0.0; 3];
            } else {
                let k = 1.0 / l2.sqrt();
                d = [d[0] * k, d[1] * k, d[2] * k];
            }
        }
        if !d.iter().any(|x| x.abs() > 9.999999747378752e-05) {
            return b(false);
        }
        let (mn, mx) = (bx.get(n!("Min")), bx.get(n!("Max")));
        let lo = [vnum(&mn, n!("X"), 0.0), vnum(&mn, n!("Y"), 0.0), vnum(&mn, n!("Z"), 0.0)];
        let hi = [vnum(&mx, n!("X"), 0.0), vnum(&mx, n!("Y"), 0.0), vnum(&mx, n!("Z"), 0.0)];
        let (mut t0, mut t1) = (-3.4028234663852886e+38f64, 3.4028234663852886e+38f64);
        for k in 0..3 {
            if d[k].abs() >= 9.99999993922529e-09 {
                let (mut a0, mut a1) = ((1.0 / d[k]) * (lo[k] - org[k]), (1.0 / d[k]) * (hi[k] - org[k]));
                if a0 > a1 {
                    std::mem::swap(&mut a0, &mut a1);
                }
                t0 = t0.max(a0);
                t1 = t1.min(a1);
                if t1 < t0 {
                    return b(false);
                }
            } else if org[k] < lo[k] || hi[k] < org[k] {
                return b(false);
            }
        }
        if t1 < 0.0 {
            return b(false);
        }
        let t = t1 + arg(a, 3).f() as f32 as f64;
        out(a, 4, crate::vm::xyz(d[0] * t + org[0], d[1] * t + org[1], d[2] * t + org[2]));
        b(true)
    });
    // TFTMathFunctionLibrary::GetExpandedBox(Box, ExpandBy): each axis by itself Min - E to Max + E, both the given box's
    // middle when that turned it round (an equal pair stays); the box valid. (Zeri, Sona, Vi, Ionic Spark.)
    reg(w, &["TFTMathFunctionLibrary::GetExpandedBox"], |_, _, a| {
        let (bx, e) = (arg(a, 0), v3(&arg(a, 1)));
        let (mn, mx) = (v3(&bx.get(n!("Min"))), v3(&bx.get(n!("Max"))));
        let (mut lo, mut hi) = ([0.0; 3], [0.0; 3]);
        for i in 0..3 {
            (lo[i], hi[i]) = (mn[i] - e[i], mx[i] + e[i]);
            if hi[i] < lo[i] {
                lo[i] = (mn[i] + mx[i]) * 0.5;
                hi[i] = lo[i];
            }
        }
        st(&[("Min", vec3(lo[0], lo[1], lo[2])), ("Max", vec3(hi[0], hi[1], hi[2])), ("IsValid", b(true))])
    });
    // Unreal's own: KismetMathLibrary::Box_IsPointInside(Box, Point) = Box.IsInsideOrOn(Point); RandomUnitVector =
    // FMath::VRand (natives_kismet::unit_vector_of). (Baron, Nidalee; Nidalee, augments.)
    reg(w, &["KismetMathLibrary::Box_IsPointInside"], |_, _, a| {
        let (bx, p) = (arg(a, 0), arg(a, 1));
        let (mn, mx) = (bx.get(n!("Min")), bx.get(n!("Max")));
        b([n!("X"), n!("Y"), n!("Z")].iter().all(|k| vnum(&mn, *k, 0.0) <= vnum(&p, *k, 0.0) && vnum(&p, *k, 0.0) <= vnum(&mx, *k, 0.0)))
    });
    reg(w, &["KismetMathLibrary::RandomUnitVector"], |w, c, _| {
        // a given call: the queue's numbers through the game's own loop (natives_kismet::unit_vector_of)
        if let Some(vals) = crate::natives_kismet::queue_of(w, c, crate::natives_kismet::QUEUE_VECTOR) {
            let mut used = 0;
            let p = crate::natives_kismet::unit_vector_of(|| crate::natives_kismet::next_of(w, &vals, &mut used, "RandomUnitVector"));
            crate::draw_audit::left_in_call(w, "RandomUnitVector", vals.len(), used);
            return crate::vm::xyz(p[0], p[1], p[2]);
        }
        // no given call: the world's own draws through the same loop
        // (on a tape: x, y and z are drawn at three places of the game's loop)
        let (mut k, who) = (0, c.caller.as_ref().map_or("", |o| o.cls.as_str()).to_owned());
        let p = crate::natives_kismet::unit_vector_of(|| {
            tft_rng::tape::say(["RandomUnitVector", "RandomUnitVector y", "RandomUnitVector z"][k % 3], || who.clone());
            k += 1;
            w.rand_raw()
        });
        crate::vm::xyz(p[0], p[1], p[2])
    });
    // Unreal's FBox::GetCenter: (Min + Max) / 2
    reg(w, &["KismetMathLibrary::GetBoxCenter"], |_, _, a| {
        let bx = arg(a, 0);
        let (mn, mx) = (bx.get(n!("Min")), bx.get(n!("Max")));
        let c = |k: Name| (vnum(&mn, k, 0.0) + vnum(&mx, k, 0.0)) * 0.5;
        crate::vm::xyz(c(n!("X")), c(n!("Y")), c(n!("Z")))
    });
    // TFTMathSubsystem::GetEquidistantPointsOnBoxPerimeter(Box, N): none for N <= 0; else for i in 0..N the point at t = (1 / N)
    // * i (float32) of the box's x-y perimeter p = 2(w + h), walked d = p t up the Min.x side (Min.x, Min.y + d), along Max.y,
    // down Max.x, back along Min.y; z = (Min.z + Max.z) * 0.5. Draven.
    reg(w, &["TFTMathSubsystem::GetEquidistantPointsOnBoxPerimeter"], |_, _, a| {
        let bx = arg(a, 0);
        let n = arg(a, 1).i();
        if n <= 0 {
            return Value::new_list(Vec::new());
        }
        let (mn, mx) = (bx.get(n!("Min")), bx.get(n!("Max")));
        let (x0, y0, x1, y1) = (vnum(&mn, n!("X"), 0.0), vnum(&mn, n!("Y"), 0.0), vnum(&mx, n!("X"), 0.0), vnum(&mx, n!("Y"), 0.0));
        let z = (vnum(&mn, n!("Z"), 0.0) + vnum(&mx, n!("Z"), 0.0)) * 0.5;
        let (wd, ht) = (x1 - x0, y1 - y0);
        let half = wd + ht;
        let step = 1.0f32 / n as f32;
        let pts = (0..n)
            .map(|i| {
                let t = (step * i as f32) as f64;
                let d = (half + half) * t;
                let (x, y) = if d < ht {
                    (x0, y0 + d)
                } else if d < half {
                    (x0 + (d - ht), y1)
                } else if d < wd + ht + ht {
                    (x1, y1 - (d - half))
                } else {
                    (x1 - (d - (wd + ht + ht)), y0)
                };
                crate::vm::xyz(x, y, z)
            })
            .collect();
        Value::new_list(pts)
    });
    reg(w, &["GameplayStatics::GetGameState"], |w, _, _| Value::Obj(w.subsystem(n!("TFTGameState"))));
    // the match's game mode (BP_Mode_Standard_18_C, a TFTMatchGameMode): one per world. Augments bind its OnCombatResolved (the
    // delegate WaitForRoundResult's tasks hear too: natives_results.rs round_result fires both): Resource Rich, Sapling
    // Friends.
    reg(w, &["GameplayStatics::GetGameMode", "TFTWorldSubsystem::GetGameMode"], |w, _, _| Value::Obj(w.subsystem(crate::value::Name::new(tft_match::set_name("BP_Mode_Standard_18_C")))));
    reg(w, &["TFTAbilityTask_WaitForGridSlotOccupation::WaitForGridSlotOccupation"], |w, _, a| {
        let ability = arg(a, 0);
        let slot = match arg(a, 1) {
            Value::Obj(o) if slot_of(&o).is_some() => Some(o),
            _ => {
                let owner = ability.as_obj().and_then(asc::ability_of).map(|ab| ab.asc().owner());
                match owner {
                    Some(o) if slot_of(&o).is_some() => Some(o),
                    Some(o) => actor(&o).and_then(|e| match (act!(e).board(), act!(e).coord.get()) {
                        (Some(bd), Some(c)) => slot_at(w, Some(&bd), c),
                        _ => None,
                    }),
                    None => None,
                }
            }
        };
        let (o, _) = crate::natives_gas::new_task(w, n!("TFTAbilityTask_WaitForGridSlotOccupation"), &ability, |base| WaitSlotOccupation {
            base,
            slot,
            occ: RefCell::new(None),
            unocc: RefCell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTArmy::AddGridSlotModifier"], |w, c, a| {
        let params = arg(a, 0);
        let (Some(army), Value::Struct(p)) = (army_c(c), &params) else { return st(&[("GridSlotModifierId", int(0))]) };
        let ids = w.part::<SlotModifierIds>("slot modifier ids");
        ids.0.set(ids.0.get() + 1);
        let mut m: Fields = p.borrow().clone();
        m.insert(n!("bActive"), b(true));
        m.insert(n!("ActiveSlotModifierHandle"), st(&[("GridSlotModifierId", int(ids.0.get()))]));
        m.insert(n!("on"), Value::None);
        m.insert(n!("granted"), Value::new_list(Vec::new()));
        let mv = Value::new_struct(m);
        slot_modifiers(&army).borrow_mut().push(mv.clone());
        give_slot_modifier(w, &army, &mv);
        copy_value(&mv.get(crate::n!("ActiveSlotModifierHandle")))
    });
    reg(w, &["TFTArmy::ChangeGridSlotModifiersActivationBySourceAndCoordinate"], |w, c, a| {
        let Some(army) = army_c(c) else { return Value::None };
        let (source, coordv, active) = (arg(a, 0), arg(a, 1), opt(a, 2, b(true)).truthy());
        let mods = slot_modifiers(&army).borrow().clone();
        for m in mods {
            // (a coordinate a script made can carry its struct's name: the row and the column are compared)
            let at = |c: &Value| (getf(c, "Row", 0.0) as i64, getf(c, "Col", 0.0) as i64);
            if is(&m.get(crate::n!("SourceActor")), &source) && at(&m.get(crate::n!("Coord"))) == at(&coordv) {
                set_field(&m, "bActive", b(active));
                if active {
                    give_slot_modifier(w, &army, &m);
                } else {
                    take_slot_modifier(w, &m);
                }
            }
        }
        Value::None
    });
    reg(w, &["TFTArmy::RemoveGridSlotModifiersBySource"], |w, c, a| {
        let Some(army) = army_c(c) else { return Value::None };
        let source = arg(a, 0);
        drop_slot_modifiers(w, &army, |m| is(&m.get(crate::n!("SourceActor")), &source));
        Value::None
    });
    // RemoveGridSlotModifiersBySlotData(Coord, ModifierData): the entries at that coordinate with that slot data (Ionic
    // Spark's fan sign takes the hex it had off so)
    reg(w, &["TFTArmy::RemoveGridSlotModifiersBySlotData"], |w, c, a| {
        let Some(army) = army_c(c) else { return Value::None };
        let (at, data) = (coord_tuple(&arg(a, 0)), arg(a, 1));
        drop_slot_modifiers(w, &army, |m| coord_tuple(&m.get(crate::n!("Coord"))) == at && is(&m.get(crate::n!("SlotModifierData")), &data));
        Value::None
    });
    reg(w, &["TFTArmy::GetGridSlotModifiersBySource"], |_, c, a| {
        let source = arg(a, 0);
        let found: Vec<Value> = match army_c(c) {
            Some(army) => slot_modifiers(&army)
                .borrow()
                .iter()
                .filter(|m| is(&m.get(crate::n!("SourceActor")), &source))
                .map(|m| {
                    let f: Fields = m.as_struct().unwrap().borrow().iter().filter(|(k, _)| k.as_str() != "on" && k.as_str() != "granted").map(|(k, v)| (*k, v.clone())).collect();
                    Value::new_struct(f)
                })
                .collect(),
            None => Vec::new(),
        };
        out(a, 1, Value::new_list(found));
        Value::None
    });
    // Actor::GetOverlappingActors(out OverlappingActors, ClassFilter) (stock Unreal): the actors the actor's shapes overlap, in
    // the shape's own list (ProjectileN::overlap_order), each owner once. Its one user asks a flight:
    // GA_IonicSpark19_WaveOfFans_C, at an enemy's OnPreDeath, whether a wave holds the dying one (whose collision goes off
    // later). A flight that is over has no overlaps; of other actors the engine keeps no such list.
    reg(w, &["Actor::GetOverlappingActors"], |w, c, a| {
        let mut found: Vec<ObjRef> = Vec::new();
        if let Some(p) = c.obj.as_ref().and_then(|o| o.ext::<crate::natives_tft::ProjectileN>()).filter(|p| !p.a.destroyed.get()) {
            p.take_flickers(w);
            for u in p.game_order(w).unwrap_or_else(|| p.overlap_order.borrow().clone()) {
                let kind = match arg(a, 1) {
                    Value::Class(cls) => w.image.is_a(u.cls, cls),
                    _ => true,
                };
                if kind && !found.iter().any(|x| Rc::ptr_eq(x, &u)) {
                    found.push(u);
                }
            }
        }
        out(a, 0, Value::new_list(found.into_iter().map(Value::Obj).collect()));
        Value::None
    });
    // Actor::GetComponentByClass(Class) (stock Unreal): the actor's first component of the class: of those the engine keeps,
    // its item holder, its item converter and its ability system; any other class: none. TR_Remove_IfNoOpenItemSlots_C (Ionic
    // Spark's fan quest) reaches the holder through it.
    reg(w, &["Actor::GetComponentByClass"], |w, c, a| {
        let (Some(o), Value::Class(cls)) = (c.obj.as_ref().filter(|o| is_actor(o)).cloned(), arg(a, 0)) else { return Value::None };
        let has = |k: &str| w.image.classes.contains_key(&cls) && w.image.is_a(Name::new(k), cls) || Name::new(k) == cls;
        let holds = actor(&o).and_then(|e| act!(e).data.borrow().clone()).is_some_and(|d| !d.get_n(n!("ItemHolderDataComponent")).is_none());
        if holds && has("TFTItemHolderComponent") {
            return Value::Obj(crate::items::holder_component(w, &o));
        }
        if has("TFTItemConverterComponent") {
            return crate::item_converter::converter_of(w, &o).map_or(Value::None, Value::Obj);
        }
        if has("TFTAbilitySystemComponent") {
            return asc::asc_of(&o).map_or(Value::None, |s| Value::Obj(s.obj()));
        }
        Value::None
    });
    // TFTItemHolderComponent::GetRemainingItemCapacity: the holder's capacity (its data's DefaultTotalItemCapacity) less the
    // slots its items take: an item whose own system holds Item.Equippable.IgnoreItemCapacity counts nothing; the rest by
    // data: ItemSlotsTaken (1 when the holder's tags hold Item.Holder.AllItemsUseOneCapacity) x ceil(count / StackLimit), a
    // StackLimit of 0 or less: none.
    reg(w, &["TFTItemHolderComponent::GetRemainingItemCapacity"], |_, c, _| {
        let Some(u) = c.obj.as_ref().and_then(|o| o.outer()) else { return int(0) };
        let Some(holder) = actor(&u).and_then(|e| act!(e).data.borrow().clone()).map(|d| d.get_n(n!("ItemHolderDataComponent"))) else { return int(0) };
        let one = T::has(&T::names(&holder.get(n!("DefaultItemHolderTags"))), n!("Item.Holder.AllItemsUseOneCapacity"), false);
        let mut groups: Vec<(ObjRef, i64)> = Vec::new();
        for i in crate::items::items_of(&Value::Obj(u.clone())) {
            if crate::natives_more::pooled(&i) || asc::asc_of(&i).is_some_and(|s| s.tags.has(n!("Item.Equippable.IgnoreItemCapacity"))) {
                continue;
            }
            let Some(d) = actor(&i).and_then(|e| act!(e).data.borrow().clone()).map(|d| crate::data_modifiers::asset(&d)) else { continue };
            match groups.iter_mut().find(|g| Rc::ptr_eq(&g.0, &d)) {
                Some(g) => g.1 += 1,
                None => groups.push((d, 1)),
            }
        }
        let used: i64 = groups
            .iter()
            .map(|(d, k)| {
                let per = if one { 1 } else { d.get_n(n!("ItemSlotsTaken")).i() };
                let stack = d.get_n(n!("StackLimit")).i();
                per * if stack > 0 { (k + stack - 1) / stack } else { 0 }
            })
            .sum();
        int(holder.get(n!("DefaultTotalItemCapacity")).i() - used)
    });
    let _ = handle_struct;
}
