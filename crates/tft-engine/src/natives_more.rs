//! More of the native layer the scripts ask for: units made in a fight (summons), shop tiers, players, waits for kills
//! and for abilities starting, the direct damage, executes.

use std::cell::RefCell;
use std::rc::Rc;

use crate::fx::IndexMap;

use crate::asc::{self, *};
use crate::n;
use crate::natives_board::{add, army_entries, army_of, is_army, keep, made_rule, pos_of, rule, slot_at, slot_of};
use crate::natives_gas::{asc_v, handle_of, idle_task, new_task, target_data, targets_of, TargetData};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::world::{DeathListener, World};

fn actor(o: &ObjRef) -> Option<ExtRef> {
    actor_ext(o)
}

macro_rules! act {
    ($e:expr) => {
        $e.actor().unwrap()
    };
}

/// A parameter passed by reference arrives as the place it lives in.
fn val(x: &Value) -> Value {
    match x {
        Value::Place(p) => p.get(),
        other => other.clone(),
    }
}

/// TFTShopWorldSubsystem::GetShopTier: the ShopTier of the data's shop component; 7 without one.
pub fn shop_tier(data: &Value) -> i64 {
    let Value::Obj(d) = data else { return 7 };
    match d.get_n(crate::n!("ShopComponent")) {
        Value::Obj(c) => c.get_n(crate::n!("ShopTier")).i(),
        _ => 7,
    }
}

fn income_amount(amount: f64, currency: Value) -> Value {
    st(&[("Currency", currency), ("Amount", fl(f32r(amount)))])
}

/// The actor's data: the asset (a data modifier's copy stands for it, data_modifiers::asset).
fn data_of(u: &ObjRef) -> Value {
    actor(u).and_then(|e| act!(e).data.borrow().clone()).map(|d| Value::Obj(crate::data_modifiers::asset(&d))).unwrap_or(Value::None)
}

/// The first unit of a fight's boards that belongs to `army` and holds `data` (its asset), in the boards' list order.
pub fn army_unit_of_data(w: &World, army: &ObjRef, data: &Value) -> Option<ObjRef> {
    let want = data.as_obj().map(|d| crate::data_modifiers::asset(d).name)?;
    let boards = w.boards.borrow().clone();
    boards.iter().flat_map(|b| b.all_units()).find(|u| {
        data_of(u).as_obj().is_some_and(|d| d.name == want) && crate::natives_board::army_of(w, u).is_some_and(|a| Rc::ptr_eq(&a, army))
    })
}

/// The player an army, or anything an army owns, belongs to (one made per army of a fight). A ghost army and everything
/// it owns have no player, whoever asks.
pub fn player_of(w: &World, x: &ObjRef) -> Option<ObjRef> {
    player_of_inner(w, x, false)
}

/// GetPlayerFromObject with bGetClonedPlayerIfGhost: a ghost army's (or its actor's) clone source's player; where the
/// source army is not in this world, a player made up for it.
pub fn cloned_player_of(w: &World, x: &ObjRef) -> Option<ObjRef> {
    player_of_inner(w, x, true)
}

fn player_of_inner(w: &World, x: &ObjRef, cloned: bool) -> Option<ObjRef> {
    let mut x = x.clone();
    let mut steps = 0;
    while !is_actor(&x) && ability_of(&x).is_none() && x.outer().is_some() && steps < 8 {
        x = x.outer().unwrap();
        steps += 1;
    }
    // a player owner a script set (TFTActor::SetPlayerOwner): that one, or none
    if is_actor(&x) {
        if let Some(p) = x.props().get(&n!("@player_owner")).cloned() {
            return p.as_obj().cloned();
        }
    }
    let army = if is_army(&x) {
        Some(x.clone())
    } else {
        let who = match ability_of(&x) {
            Some(ab) if !is_actor(&x) => ab.asc().owner(),
            _ => x.clone(),
        };
        army_of(w, &who)
    }?;
    // (a board from outside has none here either: what its scripts would hand its player is nobody's in the match)
    if army.props().get(&n!("@outside")).is_some_and(|v| v.truthy()) {
        return None;
    }
    if army.props().get(&n!("@ghost")).is_some_and(|v| v.truthy()) {
        if !cloned {
            // FC_GHOSTP (stderr, a diagnostic): each ask about a ghost's player
            if crate::env_once!("FC_GHOSTP").is_some() {
                eprintln!("GHOSTP none for {} (asked about {}) src {}", army.name, x.name, crate::events::src_now());
            }
            return None;
        }
        let source = army.props().get(&n!("CloneSource")).and_then(|v| v.as_obj().cloned());
        if let Some(s) = source.filter(|s| !Rc::ptr_eq(s, &army)) {
            return player_of(w, &s);
        }
    }
    let t = actor(&army).map_or(0, |e| act!(e).team.get());
    // the monsters' army of a PvE round has no player either: no tactician, so a 3-star Teemo's first cast at monsters
    // is his plain spell
    if !cloned && actor(&army).and_then(|e| act!(e).board()).is_some_and(|b| b.neutral.borrow().contains(&t)) {
        return None;
    }
    if let Value::Obj(p) = army.n.borrow().clone() {
        return Some(p);
    }
    // FC_PLAYEROF (stderr, a diagnostic): each player made up for an army that has none, with the asker
    if crate::env_once!("FC_PLAYEROF").is_some() {
        eprintln!("PLAYEROF made Player_{t} for {} (asked about {}) setup={} now={:.4}", army.name, x.name, w.replay_setup.get(), w.now.get());
    }
    let p = w.make_obj(n!("TFTPlayerState"), Name::new(&format!("Player_{t}")), w.image.class_defaults(n!("TFTPlayerState")), None);
    *p.n.borrow_mut() = st(&[("army", Value::Obj(army.clone()))]);
    // its own ability system, not its army's: what is sent to a player (Ionic Spark's cheers, True Damage's payload) is
    // heard by who waits on the player (Gwen's quest, Forever Burning Brighter), and by nobody who waits on the army
    p.set_ext(crate::natives_board::attach_slot_asc(w, &p));
    *army.n.borrow_mut() = Value::Obj(p.clone());
    Some(p)
}

/// A unit built from the data as a bought one is, at star level 1, standing nowhere yet.
pub fn spawn(w: &World, data: &Value, pos: Option<((f64, f64), f64)>, star: i64) -> Option<ObjRef> {
    spawn_owned(w, data, pos, star, &|_| ())
}

/// A script's spawn Location: its place and its height above the board. The height counts: Gwen's scissors are made
/// 3000 under the grid's centre (ScissorsSpawnOffset) and meet nobody until their timeline brings them up two frames
/// later.
fn spawn_location(v: &Value) -> Option<((f64, f64), f64)> {
    pos_of(v).map(|p| (p, crate::natives_tft::above_board(v)))
}

/// The same with an owner (units.rs build_unit). `pos`: its place and its height above the board.
pub(crate) fn spawn_owned(w: &World, data: &Value, pos: Option<((f64, f64), f64)>, star: i64, owned: &dyn Fn(&ObjRef)) -> Option<ObjRef> {
    let Value::Obj(d) = data else { return None };
    let nn = w.handle();
    // the given key for it, where the fight has one (World::spawn_keys): the order of the timeline pass goes by the
    // actors' keys, so the timelines Jhin's attacks start on his violins play in the next frame when the violins stand
    // before him in it. Without one: a made-up one.
    let recorded = {
        let mut keys = w.spawn_keys.borrow_mut();
        keys.iter_mut().find(|x| x.0 == d.name && !x.2).map(|x| {
            x.2 = true;
            x.1
        })
    };
    let key = recorded.map(|k| k.as_str().to_string()).unwrap_or_else(|| format!("{}#s{}", d.name, nn));
    // FC_SPAWN_LOG (stderr, a diagnostic): each spawn, its world time, data and the key it took
    if crate::env_once!("FC_SPAWN_LOG").is_some() {
        eprintln!("SPAWNED {:.4} {} {}", w.now.get(), d.name.as_str(), key);
    }
    // the given actor id with the given key: the target rule's last tie key (of two units level on every other key the
    // one with the higher id is taken). Without one the next of the world's one count: a unit made now has a higher
    // number than every unit on the board, unless its actor came back from the pool
    let id = recorded.and_then(|k| w.spawn_ids.borrow().get(&k).copied()).unwrap_or_else(|| {
        crate::charms_match::count_from(w);
        crate::charms_match::next_unit_id(w, crate::units::class_of(d))
    });
    let u = crate::units::build_unit(w, d, 0, None, star, &key, None, id, owned);
    let e = actor(&u).unwrap();
    let (place, lift) = pos.unwrap_or_default();
    act!(e).pos.set(place);
    act!(e).pos_z.set(lift);
    act!(e).left.set(true);
    crate::world::spawn_rotation(w, act!(e), 0.0); // (another Rotation of a script: spawned_place)
    // the capsule comes on, then the spawn place's own move is asked (priority 4, persisting)
    w.stands_loose(&u);
    if crate::world::is_loose(&u) {
        crate::events::teleport(w.now.get(), &key);
    }
    Some(u)
}

/// The slot of a board hex in an army's own orientation: an away army (team 1) holds its board mirrored, (r, c) ->
/// (rows - 1 - r, cols - 1 - c).
fn army_slot(w: &World, team: i64, c: (i32, i32)) -> i64 {
    let own = if team == 1 { (w.grid.rows - 1 - c.0, w.grid.cols - 1 - c.1) } else { c };
    (own.0 * w.grid.cols + own.1) as i64
}

/// The slots the army's Board entries hold, `but` one actor's: an entry keeps its slot while its unit walks in a fight,
/// and a fallen unit's entry still counts; a summon given back to its pool has left the list, and what stands off the
/// grid (location 4) holds no Board slot.
fn board_slots(w: &World, board: &Rc<crate::world::Board>, team: i64, but: &ObjRef) -> Vec<i64> {
    let fighting = board.state.get() == 1;
    let flag = |v: &ObjRef, k: Name| v.props().get(&k).is_some_and(|x| x.truthy());
    let mut held = Vec::new();
    for v in board.all_units() {
        if Rc::ptr_eq(&v, but) || pooled(&v) || flag(&v, n!("@off_grid")) || flag(&v, n!("@case_off_grid")) || flag(&v, n!("@out_of_army")) {
            continue;
        }
        let Some(e) = actor(&v) else { continue };
        let a = act!(e);
        if a.team.get() == team {
            held.push(match a.coord.get() {
                Some(c) if !fighting => army_slot(w, team, c),
                _ => a.home_slot.get(),
            });
        }
    }
    held
}

/// The entry's slot for a Board add: the asked one when no other entry holds it; held, with a CombatOnly lifetime (2)
/// the lowest of the army's 28 no entry holds, with any other lifetime none (the add is refused, 6). None asked: the
/// lowest one no entry holds whose own hex (in the army's frame) nobody stands on now, of either side: a slot that
/// fails only that is passed over. All of them fail: the lowest no entry holds (its hex is held then: the add is
/// refused, 6).
fn entry_slot(w: &World, board: &Rc<crate::world::Board>, army: &ObjRef, team: i64, u: &ObjRef, asked: Option<i64>, lifetime: i64) -> Option<i64> {
    let held = board_slots(w, board, team, u);
    let slots = 0..(w.grid.rows / 2 * w.grid.cols) as i64;
    let lowest = || slots.clone().find(|s| !held.contains(s));
    match asked {
        Some(s) if !held.contains(&s) => Some(s),
        Some(_) if lifetime != COMBAT_ONLY => None,
        Some(_) => lowest(),
        None => slots.clone().find(|s| !held.contains(s) && !stood_on(board, u, slot_hex(w, army, *s))).or_else(lowest),
    }
}

/// The hex of an army's Board slot, in its own orientation.
fn slot_hex(w: &World, army: &ObjRef, slot: i64) -> (i32, i32) {
    let c = ((slot / w.grid.cols as i64) as i32, (slot % w.grid.cols as i64) as i32);
    crate::natives_board::army_frame(army, c)
}

/// Another live unit holds the hex.
fn stood_on(board: &Rc<crate::world::Board>, u: &ObjRef, at: (i32, i32)) -> bool {
    board.alive().iter().any(|v| !Rc::ptr_eq(v, u) && actor(v).and_then(|e| act!(e).coord.get()) == Some(at))
}

/// A unit takes a hex of a board and a place at the end of the fight's list, with the hex's own slot in its army.
pub fn join(w: &World, board: &Rc<crate::world::Board>, u: &ObjRef, team: i64, coord: (i32, i32)) {
    join_slot(w, board, u, team, coord, army_slot(w, team, coord), false)
}

/// The team of an actor no army owns: no side's, so nobody's ally.
pub const NO_ARMY: i64 = -1;

/// `newcomer`: no army owned it until now.
fn join_slot(w: &World, board: &Rc<crate::world::Board>, u: &ObjRef, team: i64, coord: (i32, i32), slot: i64, newcomer: bool) {
    let e = actor(u).unwrap();
    let a = act!(e);
    a.team.set(team);
    *a.board.borrow_mut() = Some(Rc::downgrade(board));
    a.left.set(false);
    // no add or move turns a unit: one that joins a running fight keeps its spawn yaw until its first face move or a
    // timeline's facing part. The armies are turned once, where they are fielded (world.rs face_the_fight)
    let new_here = !board.all_units().iter().any(|v| Rc::ptr_eq(v, u));
    if new_here {
        a.list_index.set(board.units.borrow().len());
        board_push(board, u);
        board.joins(w, u);
    }
    a.set_coord(w, Some(coord));
    a.shown.set(Some(coord));
    a.pos.set(board.centre(w, coord));
    a.pos_z.set(0.0);
    // The combat walk sorts by the army's slot (AttackRange, then the slot's row higher first, then the slot).
    a.home_slot.set(slot);
    if board.state.get() == 1 {
        // The move to the slot, a teleport, comes before the unit's owner, lifetime and events: the unit stands there
        // and meets the flights there, even when the script puts it elsewhere in the next line (the ghoul's SetLocation
        // back to where its victim died).
        crate::events::teleport(w.now.get(), a.key.as_str());
        // A newcomer has no owner before that: who asks for his enemies there gets it, its own side too (an actor
        // without an army is nobody's ally).
        if newcomer {
            a.team.set(NO_ARMY);
        }
        crate::natives_tft::grid_moved(w, u, a.pos.get());
        a.team.set(team);
    }
    // (whatever the combat's state: one that joins a combat that is over gets Combat.InCombat too, until the combat is
    // taken apart; only the winners' marks ask whether it runs: Board::joined. One the end has let go has its entry
    // still: put on another hex it is given nothing)
    if crate::world::Board::refused(u) {
        crate::units::set_army_location(w, u, crate::natives_board::BOARD);
    } else if board.listed() && !board.is_pending(u) && (new_here || board.state.get() != 2) {
        crate::units::enter_combat(w, u);
        if new_here {
            board.joined(w, u);
        }
    }
    let k = a.key;
    if new_here {
        // the army counts its places again and flags who is over them, before the events
        u.set(onto_board(), Value::Float(w.now.get()));
        u.set(fielded(), Value::None);
        if let Some(army) = board.armies.borrow().get(&team).cloned() {
            recount_places(w, board, &army, team);
        }
    }
    // The add's events before its refresh; an army that keeps a list of its own (a match's) sends them in tell_match.
    // Pentakill's script waits for damage its army deals (WaitForAllyDealDamage) and binds a ghoul as the board event
    // names it.
    if new_here && board.state.get() == 1 {
        let army = board.armies.borrow().get(&team).cloned();
        if let Some(army) = army.filter(|x| army_entries(x).is_none()) {
            use crate::army_events as AE;
            let (who, me) = (Value::Obj(army), Value::Obj(u.clone()));
            if newcomer {
                AE::broadcast(w, AE::ADDED_TO_ARMY, &[who.clone(), me.clone()]);
            }
            AE::broadcast(w, AE::BOARD_CHANGED, &[who.clone(), me.clone(), Value::Bool(overflows(u)), Value::None]);
            let from = if newcomer { 0 } else { crate::natives_board::OFF_GRID };
            AE::broadcast(w, AE::LOCATION_CHANGED, &[who, me, int(from), int(crate::natives_board::BOARD)]);
        }
    }
    w.emit("joined", || serde_json::json!({"unit": k.as_str(), "team": team, "coord": [coord.0, coord.1]}));
    w.army_refreshed_at(board, team); // a unit takes a grid slot: the army refreshes
}

/// The board's list grows (a unit joins a fight under way).
fn board_push(board: &Rc<crate::world::Board>, u: &ObjRef) {
    board.units.borrow_mut().push(u.clone());
}

fn on_grid(w: &World, c: (i32, i32)) -> bool {
    c.0 >= 0 && c.0 < w.grid.rows && c.1 >= 0 && c.1 < w.grid.cols
}

/// An add with the Permanent lifetime (add_to_army_as).
pub fn add_to_army(w: &World, army: &Value, u: &Value, location: i64, coord: Option<(i32, i32)>) -> i64 {
    add_to_army_as(w, army, u, location, coord, PERMANENT)
}

/// The army's add-or-move: its result, 0 when it is done. On the Board the entry's slot (entry_slot) and the hex are
/// chosen apart: the unit goes to the hex asked for (`coord`) whatever slot its entry gets, and to its slot's own hex
/// when none is asked for; a hex a live unit holds is refused (6) and nothing moves.
pub fn add_to_army_as(w: &World, army: &Value, u: &Value, location: i64, coord: Option<(i32, i32)>, lifetime: i64) -> i64 {
    let (Some(army), Some(u)) = (army.as_obj().filter(|a| is_army(a)), u.as_obj().filter(|x| is_actor(x))) else { return 1 };
    let ea = actor(army).unwrap();
    let eu = actor(u).unwrap();
    let (ar, x) = (act!(ea), act!(eu));
    let newcomer = entry_of(u).is_none();
    let mut place = None;
    if location == crate::natives_board::BENCH && army_entries(army).is_some() && crate::natives_shop::shop_of_army(w, army).is_some_and(|s| !s.bench_takes(u)) {
        return 4; // a full bench refuses, nothing changed
    }
    if location == crate::natives_board::BOARD {
        let Some(board) = ar.board() else { return w.raise("an army with no board").i() };
        let team = ar.team.get();
        let Some(slot) = entry_slot(w, &board, army, team, u, coord.map(|c| army_slot(w, team, c)), lifetime) else { return 6 };
        let at = coord.unwrap_or_else(|| slot_hex(w, army, slot));
        // (a match player's army at home stands on its own four rows: the match's army holds no other hex; a home board has
        // one army, a fight's two, from before its first script on: a ghost Rakan's clones come before the fight begins)
        let own_rows = army_entries(army).is_none() || board.state.get() == 1 || board.armies.borrow().len() > 1 || at.0 < w.grid.rows / 2;
        if !on_grid(w, at) || !own_rows || stood_on(&board, u, at) {
            return 6;
        }
        place = Some((board, at, slot));
    }
    u.props_mut().shift_remove(&n!("@out_of_army"));
    for b in w.boards.borrow().iter() {
        b.taken(u);
    }
    x.team.set(ar.team.get());
    *x.board.borrow_mut() = ar.board.borrow().clone();
    if location == 4 {
        // an actor listed off the grid in this fight's setup joins the fight's list (Ionic Spark's fans)
        crate::augments::join_recorded_off_grid(w, ar.board(), u);
    }
    if location == 4 && crate::ride::put_off_grid(w, ar.board(), u) {
        return 0; // off the grid: a unit already fighting stays in its fight (ride.rs)
    }
    let Some((board, coord, slot)) = place else {
        x.left.set(true);
        x.set_coord(w, None);
        return 0;
    };
    let was_off = u.props().get(&n!("@off_grid")).map_or(false, |v| v.truthy());
    if was_off {
        crate::ride::back_on_grid(w, u);
    }
    join_slot(w, &board, u, ar.team.get(), coord, slot, newcomer);
    0
}

/// The property of a unit that holds when it came onto its army's board before the fight: a given time, or its place in
/// the match's own order (Army::board_times). One that has come onto it in the fight has onto_board alone, and is
/// later.
pub fn fielded() -> Name {
    n!("@fielded")
}

/// The property of a unit that holds the time it came onto its army's board in the fight.
pub fn onto_board() -> Name {
    n!("@onto_board")
}

/// The property that holds the greatest team size of an army that lives for one fight: a given one, or a ghost's, its
/// source's.
pub fn most_places() -> Name {
    n!("@most_places")
}

/// For an army that lives for one fight and for a ghost army (a match player's army: charms_match.rs reconcile): the
/// places the Board units take, the fallen ones' too, against the army's greatest team size. Over it are the units that
/// came onto the board last, those that take a place, until their number is the excess: each carries
/// Army.Actor.Overflow and counts for no trait. The units the fight began with fit, as the planning's end has seen to
/// it.
fn recount_places(w: &World, board: &Rc<crate::world::Board>, army: &ObjRef, team: i64) {
    let Some(most) = army.props().get(&most_places()).map(|v| v.i()) else { return };
    let takes = |u: &ObjRef| {
        let s = crate::asc::asc_of(u);
        s.filter(|s| s.has_attr(n!("TeamSizeContribution"))).map_or(1, |s| (s.value(n!("TeamSizeContribution")) + 0.5).floor() as i64)
    };
    let here = |u: &ObjRef| {
        let e = actor(u).unwrap();
        act!(e).team.get() == team && !act!(e).destroyed.get() && entry_of(u).is_some_and(|x| x.1 == crate::natives_board::BOARD)
    };
    let units: Vec<ObjRef> = board.all_units().into_iter().filter(|u| here(u)).collect();
    let excess = (units.iter().map(takes).sum::<i64>() - most).max(0) as usize;
    let came = |u: &ObjRef| u.props().get(&onto_board()).map(|v| v.f());
    let mut latest: Vec<ObjRef> = units.iter().filter(|u| came(u).is_some() && takes(u) > 0).cloned().collect();
    tft_match::uesort::ue_sort(&mut latest, |a, b| came(a) > came(b));
    latest.truncate(excess);
    let tag = n!("Army.Actor.Overflow");
    let mut changed = Vec::new();
    for u in &units {
        let over = latest.iter().any(|x| Rc::ptr_eq(x, u));
        // (a flag that was given stands on a unit the fight began with)
        if over == overflows(u) || (!over && came(u).is_none()) {
            continue;
        }
        let Some(s) = crate::asc::asc_of(u) else { continue };
        if over {
            s.tags.add1(w, tag);
        } else {
            s.tags.remove1(w, tag);
        }
        changed.push(u.clone());
    }
    if let Some(kept) = crate::traits::kept_of(w, army) {
        for u in changed {
            crate::traits::overflow_changed(w, &kept, army, &u, overflows(&u));
        }
    }
}

/// The unit is flagged as one over its army's team size.
pub fn overflows(u: &ObjRef) -> bool {
    crate::asc::asc_of(u).is_some_and(|s| s.tags.has_exact(n!("Army.Actor.Overflow")))
}

/// After a script's add-or-move in the army's world of a match player (an army with its own list of actors): the
/// match's army follows (natives_shop.rs army_placed) and the army's list has the actor at its new place. Nothing in
/// a fight. `from`: where its entry was before (place_in_army).
pub fn tell_match(w: &World, army: &Value, u: &Value, from: i64, location: i64, slot: i64, clone: Option<(&ObjRef, bool)>) {
    let (Some(army), Some(u)) = (army.as_obj().filter(|a| is_army(a)), u.as_obj().filter(|x| is_actor(x))) else { return };
    let Some(list) = army.props().get(&n!("@actors")).cloned() else {
        // an army that lives for one fight keeps no list: the entry's owner, and the refresh every change of location
        // starts (a Board add's was join_slot's)
        if location != crate::natives_board::BOARD {
            crate::asc::set_army(w, u, army);
            // the add's events, as for an army with a list below: each horse of a 3-star Rell, added off the grid,
            // makes Smeech's manager give him GE_Smeech19_ForceUpdateBeatReq_C
            use crate::army_events as AE;
            let (who, me) = (Value::Obj(army.clone()), Value::Obj(u.clone()));
            if from == 0 {
                AE::broadcast(w, AE::ADDED_TO_ARMY, &[who.clone(), me.clone()]);
            }
            if from == crate::natives_board::BOARD {
                AE::broadcast(w, AE::BOARD_CHANGED, &[who.clone(), Value::None, Value::None, me.clone()]);
            }
            AE::broadcast(w, AE::LOCATION_CHANGED, &[who, me, int(from), int(location)]);
            w.refresh_army(army);
        }
        crate::units::set_army_location(w, u, location);
        return;
    };
    let at = actor(u).and_then(|e| if act!(e).left.get() { None } else { act!(e).coord.get() });
    let loc = if location == crate::natives_board::BOARD && at.is_none() { 4 } else { location };
    if let Some(sh) = crate::natives_shop::shop_of_army(w, army) {
        sh.army_placed(u, loc, slot, at, clone);
    }
    if let Value::List(l) = list {
        let old = l.borrow().iter().find(|e| e.items().first().and_then(|x| x.as_obj().cloned()).map_or(false, |o| Rc::ptr_eq(&o, u))).cloned();
        let from = old.as_ref().and_then(|e| e.items().get(1).map(|v| v.i()));
        // the entry's Lifetime stays through a move (set by AddActor / UpdateActorLifetime: set_lifetime)
        let lifetime = old.as_ref().and_then(|e| e.items().get(3).map(|v| v.i())).unwrap_or(PERMANENT);
        // an entry keeps its place in the list, a new one stands at its end
        let place = l.borrow().iter().position(|e| e.items().first().and_then(|x| x.as_obj().cloned()).map_or(false, |o| Rc::ptr_eq(&o, u)));
        // (the hex's number in the army's own half, or the bench spot the match's unit took)
        let k = match (loc, at) {
            (crate::natives_board::BOARD, Some(c)) => (c.0 * w.grid.cols + c.1) as i64,
            (crate::natives_board::BENCH, _) => {
                let sh = crate::natives_shop::shop_of_army(w, army);
                (0..crate::natives_board::BENCH_SLOTS as i64).find(|k| sh.as_ref().and_then(|s| s.bench_actor(*k)).is_some_and(|x| Rc::ptr_eq(&x, u))).unwrap_or(slot)
            }
            _ => slot,
        };
        let entry = Value::new_list(vec![Value::Obj(u.clone()), int(loc), int(k), int(lifetime)]);
        match place {
            Some(i) => l.borrow_mut()[i] = entry,
            None => l.borrow_mut().push(entry),
        }
        crate::asc::set_army(w, u, army);
        if from.is_none() {
            // a new actor of the army: the army is queued for its star-ups, whatever actor was added, so a unit a
            // script spawned stars up with bought ones
            crate::natives_shop::queue_star_ups(w, army);
        }
        // the add-or-move's events, after the entry moved: added for a new actor; board changed when the Board is
        // entered or left (the traits count from it); location changed always. Before them the army counts its size
        // again and flags who is over it; the newcomer's flag goes with the event
        use crate::army_events as AE;
        let (who, me, from) = (Value::Obj(army.clone()), Value::Obj(u.clone()), from.unwrap_or(0));
        if (from == crate::natives_board::BOARD) != (loc == crate::natives_board::BOARD) {
            if let Some(sh) = crate::natives_shop::shop_of_army(w, army) {
                sh.counts_again();
            }
            // (a ghost's, no player's)
            if let Some((board, team)) = actor(army).and_then(|e| Some((act!(e).board()?, act!(e).team.get()))) {
                recount_places(w, &board, army, team);
            }
        }
        if from == 0 {
            AE::broadcast(w, AE::ADDED_TO_ARMY, &[who.clone(), me.clone()]);
        }
        if (from == crate::natives_board::BOARD) != (loc == crate::natives_board::BOARD) {
            let (on, off) = if loc == crate::natives_board::BOARD { (me.clone(), Value::None) } else { (Value::None, me.clone()) };
            let over = if loc == crate::natives_board::BOARD { Value::Bool(overflows(u)) } else { Value::None };
            AE::broadcast(w, AE::BOARD_CHANGED, &[who.clone(), on, over, off]);
        }
        AE::broadcast(w, AE::LOCATION_CHANGED, &[who, me, int(from), int(loc)]);
        // last the army's refresh, then the location's tags
        w.refresh_army(army);
        crate::units::set_army_location(w, u, loc);
        return;
    }
    crate::asc::set_army(w, u, army);
}

/// An army entry's lifetimes: Permanent 0, EndOfRound 1, CombatOnly 2.
pub const PERMANENT: i64 = 0;
pub const END_OF_ROUND: i64 = 1;
pub const COMBAT_ONLY: i64 = 2;

/// The army entry's Lifetime: AddActor writes its argument for every unit it takes, one already held included;
/// MoveActorToBoard / Bench keep the entry's; UpdateActorLifetime sets it alone.
fn lifetime_of(army: &Value, u: &Value) -> i64 {
    let (Some(army), Some(u)) = (army.as_obj(), u.as_obj()) else { return PERMANENT };
    let list = army.props().get(&n!("@actors")).cloned().unwrap_or(Value::None).items();
    let mine = list.iter().find(|e| e.items().first().and_then(|x| x.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, u)));
    mine.and_then(|e| e.items().get(3).map(|v| v.i())).unwrap_or(PERMANENT)
}

pub fn set_lifetime(army: &ObjRef, u: &ObjRef, lifetime: i64) {
    let Some(Value::List(l)) = army.props().get(&n!("@actors")).cloned() else { return };
    let mut l = l.borrow_mut();
    if let Some(e) = l.iter_mut().find(|e| e.items().first().and_then(|x| x.as_obj().cloned()).map_or(false, |o| Rc::ptr_eq(&o, u))) {
        let mut v = e.items();
        v.resize(4, int(PERMANENT));
        v[3] = int(lifetime);
        *e = Value::new_list(v);
    }
}

/// The lifetime step of a phase entry: entering any phase, 8 included, every actor of the army whose Lifetime is
/// EndOfRound (1) goes, and one whose Lifetime is CombatOnly (2) goes when the new phase is not 8 to 11; each goes back
/// to its pool. The grid slot modifiers go with it: natives_board::end_slot_modifiers. CombatOnly: GA_Rell19_Spell_C,
/// GA_BaronNashor19_Spell_C, GA_BaronNashor19_3Star5Cost_BonusInstruments_C, GA_Teemo19_ViralOnDeath_C,
/// GA_Pyke19_SpellNew, GA_Jhin19_Passive; EndOfRound: GA_Pentakill19_New_C's ghoul, GA_Classical19_CombatAugment_C's
/// statue.
pub fn army_lifetimes(w: &World, phase: i64) {
    let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| is_army(o)).cloned().collect();
    let round_changed = round_changed(w);
    for army in armies {
        army_lifetimes_of(w, &army, phase, round_changed);
    }
}

/// A phase entered, for each army in turn: the old phase was 9 (Combat): the gameplay event Round.Event.CombatEnd to
/// the army and then each of its actors; the new phase is 9 and the army stands on a board: Round.Event.CombatBegin the
/// same way; then the army's lifetimes (army_lifetimes_of). Nothing ends an ability on these events.
pub fn army_phase_entered(w: &World, old: i64, phase: i64) {
    let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| is_army(o)).cloned().collect();
    let round_changed = round_changed(w);
    for army in armies {
        let mut events = Vec::new();
        if old == 9 {
            events.push(n!("Round.Event.CombatEnd"));
        }
        if phase == 9 && actor(&army).is_some_and(|e| act!(e).board().is_some()) {
            events.push(n!("Round.Event.CombatBegin"));
        }
        for tag in events {
            let mut to = vec![army.clone()];
            if let Some(Value::List(l)) = army.props().get(&n!("@actors")).cloned() {
                to.extend(l.borrow().iter().filter_map(|e| e.items().first().and_then(|x| x.as_obj().cloned())).filter(|u| actor(u).is_some_and(|e| !act!(e).destroyed.get())));
            }
            for x in to {
                if let Some(s) = crate::asc::asc_of(&x) {
                    s.send_event(w, tag, None);
                }
            }
            *w.part::<RoundEventsSent>("round events sent").0.borrow_mut().entry(tag).or_insert(0) += 1;
        }
        army_lifetimes_of(w, &army, phase, round_changed);
    }
}

/// Whether the round at this phase entry is another one than at the last entry.
fn round_changed(w: &World) -> bool {
    let now = (w.stage.get(), w.round.get());
    w.part::<LastLifetimeRound>("last lifetime round").0.replace(Some(now)).is_some_and(|was| was != now)
}

/// The round (stage, round) at the last phase entry the armies' lifetimes heard.
#[derive(Default)]
pub struct LastLifetimeRound(pub std::cell::Cell<Option<(i64, i64)>>);

/// How many Round.Event.CombatBegin / CombatEnd sends (one per army) the world made (tests).
#[derive(Default)]
pub struct RoundEventsSent(pub RefCell<crate::fx::HashMap<Name, usize>>);

fn army_lifetimes_of(w: &World, army: &ObjRef, phase: i64, round_changed: bool) {
    let combat = (8..12).contains(&phase);
    // (taken out first: the ends below run scripts, which may write the army's own fields: World::army_refreshed_of)
    let actors = army.props().get(&n!("@actors")).cloned();
    if let Some(Value::List(l)) = actors {
        let going: Vec<ObjRef> = l
            .borrow()
            .iter()
            .filter(|e| {
                let lt = e.items().get(3).map_or(PERMANENT, |v| v.i());
                lt == END_OF_ROUND || (lt == COMBAT_ONLY && !combat)
            })
            .filter_map(|e| e.items().first().and_then(|x| x.as_obj().cloned()))
            .collect();
        for u in going {
            if actor(&u).is_some_and(|e| !act!(e).destroyed.get()) {
                // the army's own bridge (no army is active at a phase entry: natives_shop::shop_of_army)
                if let Some(s) = crate::natives_shop::shop_of_army(w, army) {
                    s.unit_left(&u, true);
                }
                destroy(w, &u); // (its entry leaves with it: out_of_army)
            }
            l.borrow_mut().retain(|e| !e.items().first().and_then(|x| x.as_obj().cloned()).map_or(false, |o| Rc::ptr_eq(&o, &u)));
        }
    }
    // (after the actors)
    crate::natives_board::end_slot_modifiers(w, army, combat, round_changed);
}

/// A unit taken out of its fight without dying: the army does not refresh here. A unit that also leaves its army
/// refreshes it (out_of_army).
pub fn leave(w: &World, u: &ObjRef) {
    off_the_lists(w, u);
    out_of_combat(w, u);
    if let Some(b) = actor(u).and_then(|e| act!(e).board()) {
        // the removal only marks the winners (Team.WinningTeam); the combat runs on until the end check after the
        // frame's walk (Board::step), as at a death
        b.on_death(w, u);
    }
}

/// The unit off its board and out of its fight's lists, and no more: a living one given back to its pool marks nobody,
/// the winners are marked in the combat's next update.
fn off_the_lists(w: &World, u: &ObjRef) {
    let e = actor(u).unwrap();
    let a = act!(e);
    a.left.set(true);
    a.set_coord(w, None);
    a.set_target(w, None);
}

/// It bears Combat.InCombat no more.
fn out_of_combat(w: &World, u: &ObjRef) {
    let e = actor(u).unwrap();
    let a = act!(e);
    if a.asc.tags.has_exact(n!("Combat.InCombat")) {
        a.asc.tags.remove1(w, n!("Combat.InCombat"));
        // once the unit is out of combat its face move ends: it stops turning where it is
        if !a.asc.tags.has_exact(n!("Combat.InCombat")) {
            crate::natives_tft::cancel_face(w, u);
        }
    }
}

/// Where an actor's army entry puts it (its location), 0: no army has it.
///
/// entry_of: the army that has an entry of this actor, and the entry's location. An army with a list of its own (a
/// match's): that list. An army that lives for one fight keeps none: the fight's units, the fallen and what stands off
/// the grid too. None: no army's actor, or one a script took out (TFTArmy::RemoveActor).
pub fn place_in_army(u: &Value) -> i64 {
    u.as_obj().filter(|x| is_actor(x)).and_then(entry_of).map_or(0, |x| x.1)
}

pub(crate) fn entry_of(u: &ObjRef) -> Option<(ObjRef, i64)> {
    if u.props().get(&n!("@out_of_army")).is_some() {
        return None;
    }
    let own = u.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned());
    let e = actor(u)?;
    let board = act!(e).board();
    let fights = board.as_ref().is_some_and(|b| b.all_units().iter().any(|v| Rc::ptr_eq(v, u)));
    let listed = own.is_some() || fights;
    let army = own.or_else(|| board.and_then(|b| b.armies.borrow().get(&act!(e).team.get()).cloned()))?;
    if let Some(Value::List(l)) = army.props().get(&n!("@actors")) {
        let l = l.borrow();
        let mine = l.iter().find(|e| e.items().first().and_then(|x| x.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, u)));
        return mine.map(|e| (army.clone(), e.items().get(1).map_or(0, |v| v.i())));
    }
    let flag = |k: Name| u.props().get(&k).is_some_and(|v| v.truthy());
    let off = flag(n!("@off_grid")) || flag(n!("@case_off_grid"));
    listed.then(|| (army, if off { crate::natives_board::OFF_GRID } else { crate::natives_board::BOARD }))
}

/// The match's unit behind an actor leaves with it, told to the shop of the army that has its entry, whichever army the
/// match is driving (in a fight that is none or another player's: 3-star Pyke's idols are ended by his own script). One
/// a script took out before (RemoveActor) has no entry, but its copies are its actor's until that ends
/// (removed_by_script): the shop of the army it was in (GA_Dummify_C ends its units so in a delay's next tick, where no
/// army is active). Any other actor of no army's list: the active army's shop.
pub fn leaves_match(w: &World, u: &ObjRef, destroyed: bool) {
    let shop = match entry_of(u) {
        Some((army, _)) => crate::natives_shop::shop_of_army(w, &army),
        None => {
            let was = u.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned()).filter(|_| u.props().get(&n!("@out_of_army")).is_some());
            was.and_then(|army| crate::natives_shop::shop_of_army(w, &army)).or_else(|| crate::natives_shop::shop(w))
        }
    };
    if let Some(s) = shop {
        s.unit_left(u, destroyed);
    }
}

/// An actor's entry leaves its army, by a script (RemoveActor) or by the actor's end whatever ends it: the entry goes
/// out of the list; every count of the loose tag Army.Actor.SkipOffGridCombatRegistration comes off the actor's ability
/// system (it keeps an actor moved OffGrid from joining the combat by itself); an entry of the Board tells the board
/// event (army, none, none, actor); every entry, wherever it stood, the removed-from-army event (army, actor), last
/// bound first. The army's refresh comes after the scripts' tasks, for this one army.
fn out_of_army(w: &World, army: &ObjRef, u: &ObjRef, from: i64) {
    use crate::army_events as AE;
    if let Some(Value::List(l)) = army.props().get(&n!("@actors")).cloned() {
        l.borrow_mut().retain(|e| !e.items().first().and_then(|x| x.as_obj().cloned()).is_some_and(|o| Rc::ptr_eq(&o, u)));
    }
    crate::army_events::army_unbinds(w, u);
    u.set(n!("@out_of_army"), b(true)); // an army's entry no more, though it may stand on (natives_board TFTRemoveIfNotInArmy)
    if let Some(s) = crate::asc::asc_of(u) {
        let t = n!("Army.Actor.SkipOffGridCombatRegistration");
        let k = s.tags.count.borrow().get(&t).copied().unwrap_or(0);
        if k > 0 {
            s.tags.remove(w, t, k);
        }
    }
    let (me, x) = (Value::Obj(army.clone()), Value::Obj(u.clone()));
    if from == crate::natives_board::BOARD {
        if let Some(e) = actor(u) {
            if let Some(board) = act!(e).board() {
                recount_places(w, &board, army, act!(e).team.get());
            }
        }
        AE::broadcast(w, AE::BOARD_CHANGED, &[me.clone(), Value::None, Value::None, x.clone()]);
    }
    AE::broadcast(w, AE::REMOVED_FROM_ARMY, &[me, x]);
    w.refresh_army(army);
}

/// The actors whose start is under way, and those of them destroyed inside it.
#[derive(Default)]
pub struct Starting {
    now: RefCell<Vec<ObjRef>>,
    ends: RefCell<Vec<ObjRef>>,
}

/// The actor's start (its data's sets, effects and abilities come on: units.rs build_unit): it is under way while `f` runs.
pub fn starting<R>(w: &World, u: &ObjRef, f: impl FnOnce() -> R) -> R {
    let s = w.part::<Starting>("actors starting");
    s.now.borrow_mut().push(u.clone());
    let out = f();
    s.now.borrow_mut().retain(|x| !Rc::ptr_eq(x, u));
    out
}

/// Who was destroyed inside his own start goes now, in the order asked; the set is taken whole, what is asked meanwhile
/// waits for the next tick.
pub fn end_the_waiting(w: &World) {
    let list = std::mem::take(&mut *w.part::<Starting>("actors starting").ends.borrow_mut());
    for u in list {
        destroy(w, &u);
    }
}

/// (also army_units.rs remake: the old actor of a re-made unit)
pub fn destroy(w: &World, u: &ObjRef) {
    if let Some(p) = crate::natives_tft::projectile_of(&Value::Obj(u.clone())) {
        p.destroy(w);
        return;
    }
    let Some(e) = actor(u) else { return };
    let a = act!(e);
    if a.destroyed.get() {
        return;
    }
    // inside its own start it only joins the waiting set, once
    let starts = w.part::<Starting>("actors starting");
    if starts.now.borrow().iter().any(|x| Rc::ptr_eq(x, u)) {
        let mut l = starts.ends.borrow_mut();
        if !l.iter().any(|x| Rc::ptr_eq(x, u)) {
            l.push(u.clone());
        }
        return;
    }
    a.destroyed.set(true);
    let entry = entry_of(u);
    // Every way out goes by its end of life (sold, destroyed by a script, let go with its board, or destroyed from
    // outside), in this order:
    // - who hangs on its end (the last bound first), in it its army: the unit leaves it, off its hex, and the combat's
    //   lists. A task that watched it since it had its entry is over by then and told of no removal;
    // - its components, the last made first: timelines, movement, items, the ability system's listeners;
    // - its own end: its data's gifts off, then the full reset (pool_reset).
    crate::army_events::end_told(w, u, &|| {
        if let Some((army, from)) = &entry {
            a.set_coord(w, None);
            out_of_army(w, army, u, *from);
        }
    });
    off_the_lists(w, u);
    w.timelines_end(a.key);
    // its movement component lets go of its moves and last puts the actor at the world's origin: the overlap update
    // there finds nothing, so every flight it stood in is told of the end, in its list's order, with its items,
    // abilities and effects still on it, and an area's effects refresh by it. From there on its place is the origin,
    // for whoever still asks: the natives that do not test the pool (pool_tested.rs) and a timeline whose Source or
    // Target it is. Who follows it stays at its last place: a flight, an area, a move, a facing and GetTargetLocation
    // test the pool.
    w.collision_off(u);
    w.move_unregister(a.key);
    if w.image.is_a(u.cls, n!("TFTCharacter")) {
        a.at_the_origin();
    }
    // its item holder ends before its abilities and effects do: every item still held is unequipped and destroyed, in
    // list order (an item given back to the player left before)
    crate::items::unequip_all(w, u);
    w.actors.borrow_mut().retain(|x| !Rc::ptr_eq(x, u));
    crate::units::data_gone(w, u);
    pool_reset(w, u, &a.asc);
    crate::charms_match::unit_returned(w, u);
}

/// The full reset of an actor that goes back to its pool, after what its data gave (units::data_gone): every ability
/// cleared, a running one ended by it, not cancelled, every active effect removed (from the last to the first), the
/// loose tags dropped, so that a script that still holds the actor finds nothing on it (IsActorDead and
/// ActorHasGameplayTag answer no).
fn pool_reset(w: &World, u: &ObjRef, s: &Rc<AscN>) {
    let specs: Vec<Rc<AbilitySpec>> = s.specs.borrow().clone();
    for spec in specs {
        s.remove_ability(w, &spec);
    }
    w.counters_end(s);
    {
        let _lock = s.scope_lock(); // (the array keeps its room: charms_match.rs UnitBack)
        let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for e in effs.iter().rev() {
            if !e.removed.get() {
                asc::remove_effect(w, e, false);
            }
        }
    }
    out_of_combat(w, u);
    s.tags.count.borrow_mut().clear();
    s.tags.under.borrow_mut().clear();
}

/// TFTAbilityTask_WaitForKill: a unit dies by the named killer's hand: OnKill(the dead).
pub struct WaitKill {
    base: TaskBase,
    killer: Option<ObjRef>,
}
crate::task_obj!(WaitKill, "WaitKill");

impl Task for WaitKill {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        w.death_listeners.borrow_mut().push(self.clone());
    }
    fn cleanup(&self, w: &World) {
        w.unbind_death_listener(self as *const WaitKill as *const ());
    }
}

impl DeathListener for WaitKill {
    fn works_for(&self) -> Option<(Name, ObjRef)> {
        self.base.unit_and_ability()
    }
    fn heard(&self, w: &World, dead: &ObjRef, killer: &Value) {
        if self.base.ended.get() {
            return;
        }
        if let (Some(k), Value::Obj(kv)) = (&self.killer, killer) {
            if Rc::ptr_eq(k, kv) {
                self.base.fire(w, n!("OnKill"), &[Value::Obj(dead.clone())]);
            }
        }
    }
}

type WhoFn = Box<dyn Fn(&World) -> Vec<Rc<AscN>>>;

/// An ability starting on a unit, or on any unit of an army.
pub struct WaitActivate {
    base: TaskBase,
    who: WhoFn,
    with_tag: Option<Name>,
    without_tag: Option<Name>,
    triggered: bool,
    once: bool,
    delegate: Name,
    with_actor: bool,
    f: RefCell<Option<ActivateListener>>,
    /// an army's task: it also binds every actor added to an army after its start, and unbinds one that leaves,
    /// whichever army. Its two bindings
    follows: bool,
    army_handles: std::cell::Cell<Option<(u64, u64)>>,
}
crate::task_obj!(WaitActivate, "WaitActivate");

impl WaitActivate {
    fn bind(&self, s: &Rc<AscN>) {
        let Some(f) = self.f.borrow().clone() else { return };
        let mut l = s.activate_listeners.borrow_mut();
        if !l.iter().any(|g| Rc::ptr_eq(g, &f)) {
            l.push(f);
        }
    }
    fn unbind(&self, s: &Rc<AscN>) {
        let Some(f) = self.f.borrow().clone() else { return };
        crate::natives_gas::leave_list(&mut s.activate_listeners.borrow_mut(), |g| Rc::ptr_eq(g, &f));
    }
}

impl Task for WaitActivate {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me = Rc::downgrade(&self);
        let f: ActivateListener = Rc::new(move |w: &World, inst: &ObjRef, by_event: bool| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() || t.base.ability.as_ref().map_or(false, |a| Rc::ptr_eq(a, inst)) {
                return;
            }
            if by_event && !t.triggered {
                return;
            }
            let Some(ab) = ability_of(inst) else { return };
            let tags = T::names(&fd(&ab.spec.defaults, n!("AbilityTags")));
            if let Some(wt) = t.with_tag {
                if !T::has(&tags, wt, false) {
                    return;
                }
            }
            if let Some(wo) = t.without_tag {
                if T::has(&tags, wo, false) {
                    return;
                }
            }
            if t.with_actor {
                t.base.fire(w, t.delegate, &[Value::Obj(ab.asc().owner()), Value::Obj(inst.clone())]);
            } else {
                t.base.fire(w, t.delegate, &[Value::Obj(inst.clone())]);
            }
            if t.once {
                task_end(w, &*t);
            }
        });
        *self.f.borrow_mut() = Some(f);
        if self.follows {
            use crate::army_events as AE;
            let hear = |added: bool| -> AE::Handler {
                let me = Rc::downgrade(&self);
                Rc::new(move |_: &World, a: &[Value]| {
                    if let (Some(t), Some(s)) = (me.upgrade(), a.get(1).and_then(|x| x.as_obj()).and_then(asc::asc_of)) {
                        if added {
                            t.bind(&s);
                        } else {
                            t.unbind(&s);
                        }
                    }
                })
            };
            self.army_handles.set(Some((AE::listen(w, AE::ADDED_TO_ARMY, hear(true)), AE::listen(w, AE::REMOVED_FROM_ARMY, hear(false)))));
        }
        for s in (self.who)(w) {
            self.bind(&s);
        }
    }
    fn cleanup(&self, w: &World) {
        if let Some((added, removed)) = self.army_handles.take() {
            crate::army_events::unlisten(w, crate::army_events::ADDED_TO_ARMY, added);
            crate::army_events::unlisten(w, crate::army_events::REMOVED_FROM_ARMY, removed);
        }
        if let Some(f) = self.f.borrow().as_ref() {
            for a in w.actors.borrow().iter() {
                if let Some(s) = asc::asc_of(a) {
                    crate::natives_gas::leave_list(&mut s.activate_listeners.borrow_mut(), |g| Rc::ptr_eq(g, f));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_activate(w: &World, cls: Name, ability: &Value, who: WhoFn, with_tag: &Value, without_tag: &Value, triggered: bool, once: bool, delegate: Name, with_actor: bool) -> Value {
    let (o, _) = new_task(w, cls, ability, |base| WaitActivate {
        base,
        who,
        with_tag: if T::valid(with_tag) { Some(T::name_of(with_tag)) } else { None },
        without_tag: if T::valid(without_tag) { Some(T::name_of(without_tag)) } else { None },
        triggered,
        once,
        delegate,
        with_actor,
        f: RefCell::new(None),
        follows: cls == n!("TFTAbilityTask_WaitForAbilityActivatedInArmy"),
        army_handles: Default::default(),
    });
    Value::Obj(o)
}

/// TFTAbilityTask_WaitForAnyGameplayTag: any of the tags added to the unit: OnTagCountChanged(tag, its count). It hears
/// any tag's change and fires for exactly a listed tag whose count is 1 now.
pub struct WaitAnyTag {
    base: TaskBase,
    tags: Vec<Name>,
    target: Option<Rc<AscN>>,
    once: bool,
    f: RefCell<Option<T::TagEvent>>,
}
crate::task_obj!(WaitAnyTag, "WaitAnyTag");

impl Task for WaitAnyTag {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, _w: &World) {
        let Some(s) = self.target.clone() else { return };
        let me = Rc::downgrade(&self);
        let f: T::TagEvent = Rc::new(move |w: &World, want: Name, count: i64| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() || count != 1 || !t.tags.contains(&want) {
                return;
            }
            t.base.fire(w, n!("OnTagCountChanged"), &[T::tag_struct(want), int(count)]);
            if t.once {
                task_end(w, &*t);
            }
        });
        s.tags.listen_any(&f);
        *self.f.borrow_mut() = Some(f);
    }
    fn cleanup(&self, _w: &World) {
        if let (Some(f), Some(s)) = (self.f.borrow().as_ref(), &self.target) {
            s.tags.unlisten_any(f);
        }
    }
}

/// TFTNumberOfEnemiesTargetingMagnitude: the enemies on the grid and alive whose saved target the unit is: an off-grid
/// unit (the Crimson Raptor's minis) counts for nothing.
fn enemies_targeting(_w: &World, _spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> Option<f64> {
    let Some(t) = target else { return Some(0.0) };
    let u = t.owner();
    if actor(&u).and_then(|e| act!(e).board()).is_none() {
        return Some(0.0);
    }
    let n = crate::natives_board::enemies(&u)
        .iter()
        .filter(|v| actor(v).and_then(|x| act!(x).target()).map_or(false, |tg| Rc::ptr_eq(&tg, &u)))
        .count();
    // a given fight's setup: the enemies of an earlier board that still target the unit (asc outside_targeters)
    let outside = actor(&u).map_or(0, |e| act!(e).outside_targeters.get());
    Some(f64::from((n as i32 + outside).max(0)))
}

/// TFTNumberOfAdjacentAlliesMagnitude: all allies, then those more than one hex away out.
fn adjacent_allies(w: &World, _spec: &Rc<SpecN>, target: Option<&Rc<AscN>>) -> Option<f64> {
    let Some(t) = target else { return Some(0.0) };
    let u = t.owner();
    if actor(&u).and_then(|e| act!(e).board()).is_none() {
        return Some(0.0);
    }
    let data = TargetData::new(Value::Obj(u), Vec::new(), Vec::new());
    let r1 = made_rule(w, n!("TFTAddAllAlliesTargetRule"), &[]);
    let data = crate::natives_board::evaluate_rule(w, &data, &Value::Obj(r1));
    let r2 = made_rule(w, n!("TFTRemoveIfHexDistanceFromUnitGreaterThanTargetRule"), &[("MaxHexDistance", int(1)), ("UseObjectLocation", b(false))]);
    let data = crate::natives_board::evaluate_rule(w, &data, &Value::Obj(r2));
    Some(target_data(&data).map_or(0, |d| d.actors.borrow().len()) as f64)
}

/// The direct damage (an execute's and a script's ApplyDamage): a new instant TFTGameplayEffect made at run time with
/// one damage component, which the target data's source applies at level 1 to every actor it holds, by the path of
/// every effect: it can be refused, and who waits for effects applied to the target, or by the source, hears it.
pub fn direct_damage(w: &World, damage: f64, damage_type: Value, damage_source: Value, crit_condition: Value, tags: Value, data: &Value) {
    let Some(td) = target_data(data) else { return };
    let Some(source) = asc_v(&td.source) else { return };
    let calc = st(&[
        ("Value", st(&[("MagnitudeCalculationType", int(0)), ("ScalableFloatMagnitude", st(&[("Value", fl(f32r(damage)))]))])),
        ("Operation", int(0)),
    ]);
    let app = st(&[
        ("DamageCalculation", Value::new_list(vec![calc])),
        ("DamageTags", tags),
        ("DamageType", damage_type),
        ("DamageSource", damage_source),
        ("DamageCritCondition", crit_condition),
    ]);
    let mut d = IndexMap::default();
    d.insert(n!("bDoTotalDamageOverDuration"), b(false));
    d.insert(n!("DamageApplications"), Value::new_list(vec![app]));
    let comp = w.make_obj(n!("TFTDamageEffectComponent"), n!("ApplyDamage"), Rc::new(d), None);
    let mut defn = IndexMap::default();
    defn.insert(n!("DurationPolicy"), int(asc::INSTANT));
    defn.insert(n!("GEComponents"), Value::new_list(vec![Value::Obj(comp)]));
    let defn = Rc::new(defn);
    for x in targets_of(data) {
        if let Some(target) = asc_v(&x) {
            let spec = asc::SpecN::with_defn(n!("TFTGameplayEffect"), defn.clone(), 1.0, Some(source.clone()), None);
            asc::apply_spec(w, &spec, Some(&target));
        }
    }
}

/// The actor a damage is credited to: the attribution map (one entry an actor) is asked once for the actor, when that
/// is live and unpooled itself, a live unpooled entry taking its place; from there up the owners (an item's holder,
/// anything else's army) the first live unpooled one whose data says DamageTracking 1 or 2 (champions 1, Pentakill's
/// and the K/DA trait 2, items and most summons 0); none: where the climb began. An owner that is gone ends the climb,
/// and so does the actor itself when it is back in the pool: it stays credited, and as the source of an execute or a
/// direct damage it deals nothing.
pub fn attributed(w: &World, who: &ObjRef) -> ObjRef {
    let live = |o: &ObjRef| actor(o).is_some_and(|e| !act!(e).destroyed.get());
    let entry = if live(who) { who.props().get(&n!("@damage_attribution")).and_then(|v| v.as_obj().cloned()) } else { None };
    let start = entry.filter(live).unwrap_or_else(|| who.clone());
    let mut at = Some(start.clone());
    for _ in 0..8 {
        let Some(x) = at.filter(live) else { break };
        let kind = data_of(&x).get(n!("DamageTrackingComponent")).get(n!("DamageTracking")).i();
        if kind == 1 || kind == 2 {
            return x;
        }
        at = if is_army(&x) { None } else { x.ext_ref().and_then(|e| e.holder()).or_else(|| army_of(w, &x)) };
    }
    start
}

/// TFTExecuteEffectComponent's own execution: with health and shield left, a True damage of their sum, whose source is
/// the credited actor of the instigator (omnivamp and on-hit work of the execute are that actor's), then the Health
/// base 0 whatever that damage did.
fn execute_component(w: &World, comp: &ObjRef, spec: &Rc<SpecN>, target: &Rc<AscN>) {
    if !target.has_attr(n!("Health")) || target.tags.has(n!("Damage.Status.Dead")) {
        return;
    }
    let unit = target.owner();
    if unit.props().get(&n!("@executing")).map_or(false, |v| v.truthy()) {
        return;
    }
    unit.set(n!("@executing"), b(true));
    let amount = f32r(f32r(target.value(n!("Health"))) + f32r(target.value(n!("Shield"))));
    if amount > f32r(0.0001) && comp.get_n(crate::n!("bApplyDamage")).truthy() {
        let mut who = spec.source.as_ref().map(|s| attributed(w, &s.owner()));
        if who.as_ref().and_then(actor).map_or(false, |e| act!(e).destroyed.get()) {
            who = None;
        }
        let data = TargetData::new(who.map(Value::Obj).unwrap_or(Value::None), vec![Value::Obj(unit.clone())], Vec::new());
        direct_damage(w, amount, st(&[("TagName", s("Damage.Type.True"))]), comp.get_n(crate::n!("DamageSource")), comp.get_n(crate::n!("DamageCritCondition")), comp.get_n(crate::n!("DamageTags")), &data);
    }
    target.set_base(w, n!("Health"), 0.0);
    unit.props_mut().shift_remove(&n!("@executing"));
}

fn attr_names(v: &Value) -> Vec<Name> {
    val(v).items().iter().filter_map(attr_name).collect()
}

/// An actor's data stack, (data, bIsBase) from the bottom: the actor's own data is its one base entry (the spawn), a
/// push is base only with bPushAsNewBase; an actor with no stack here has its data as its one base entry.
fn data_stack(u: &ObjRef) -> Vec<(ObjRef, bool)> {
    let got = u.props().get(&n!("@stack")).cloned();
    if let Some(Value::List(l)) = got {
        if !l.borrow().is_empty() {
            return l
                .borrow()
                .iter()
                .enumerate()
                .filter_map(|(i, r)| {
                    let base = match r.get(n!("base")) {
                        Value::None => i == 0,
                        v => v.truthy(),
                    };
                    r.get(n!("data")).as_obj().map(|d| (crate::data_modifiers::asset(d), base))
                })
                .collect();
        }
    }
    match data_of(u) {
        Value::Obj(d) => vec![(d, true)],
        _ => Vec::new(),
    }
}

/// TFTActor::GetBaseActorData: the stack's topmost entry flagged bIsBase, none when no entry is; as the asset
/// (data_modifiers::asset). GetActorData is the top entry whatever its flag.
pub fn base_data(u: &ObjRef) -> Option<ObjRef> {
    data_stack(u).into_iter().rev().find(|x| x.1).map(|x| crate::data_modifiers::asset(&x.0))
}

pub fn register(w: &mut World) {
    w.custom_magnitudes.borrow_mut().insert(n!("TFTNumberOfEnemiesTargetingMagnitude"), enemies_targeting);
    w.custom_magnitudes.borrow_mut().insert(n!("TFTNumberOfAdjacentAlliesMagnitude"), adjacent_allies);
    w.execute.borrow_mut().insert(n!("TFTExecuteEffectComponent"), execute_component);
    rule(w, &["TFTRemoveIfNotInShopTiers"], |_, data, r| {
        let tiers: Vec<i64> = r.get_n(crate::n!("ShopTierArray")).items().iter().map(|t| t.i()).collect();
        // the tier of the base data (the topmost entry marked as base); one without a shop component goes
        let tier = |o: &ObjRef| base_data(o).filter(|d| !d.get_n(crate::n!("ShopComponent")).is_none()).map(|d| shop_tier(&Value::Obj(d)));
        keep(data, |x| x.as_obj().filter(|o| is_actor(o)).and_then(tier).is_some_and(|t| tiers.contains(&t)));
    });

    reg(w, &["TFTDamageSubsystem::GetMitigatedDamage"], |_, _, a| {
        let inst = val(&arg(a, 0));
        if !matches!(inst, Value::Struct(_)) {
            return fl(0.0);
        }
        fl(f32r(f32r(getf(&inst, "PreMitigatedDamage", 0.0)) - f32r(getf(&inst, "PostMitigatedDamage", 0.0))))
    });
    // both actors live and unpooled, and two different ones; a second entry replaces the first
    reg(w, &["TFTDamageSubsystem::SetDamageTrackingAttributionActor"], |_, _, a| {
        let live = |v: Value| v.as_obj().filter(|o| actor(o).is_some_and(|e| !act!(e).destroyed.get())).cloned();
        if let (Some(s), Some(to)) = (live(arg(a, 0)), live(arg(a, 1))) {
            if !Rc::ptr_eq(&s, &to) {
                s.set(n!("@damage_attribution"), Value::Obj(to));
            }
        }
        Value::None
    });
    reg(w, &["TFTDamageSubsystem::ClearDamageTrackingAttribution"], |_, _, a| {
        if let Some(s) = arg(a, 0).as_obj().filter(|o| is_actor(o)) {
            s.props_mut().shift_remove(&n!("@damage_attribution"));
        }
        Value::None
    });
    // (the credited actor, the actor itself without an entry)
    reg(w, &["TFTDamageSubsystem::GetDamageTrackingAttributionActor"], |w, _, a| match arg(a, 0).as_obj().filter(|o| is_actor(o)) {
        Some(s) => Value::Obj(attributed(w, s)),
        None => Value::None,
    });
    reg(w, &["TFTShopWorldSubsystem::GetShopTier", "TFTShopPlayerSubsystem::GetShopTier", "TFTShopPoolSubsystem::GetTierFromData"], |_, _, a| int(shop_tier(&arg(a, 0))));
    reg(w, &["TFTShopWorldSubsystem::GetActorBaseCost", "TFTShopPlayerSubsystem::GetActorBaseCost"], |w, _, a| {
        let shop = match arg(a, 0) {
            Value::Obj(o) => o.get_n(crate::n!("ShopComponent")),
            _ => Value::None,
        };
        if shop.is_none() {
            return income_amount(0.0, Value::None);
        }
        income_amount(scalable(w, &shop.get(crate::n!("CostAmount")), 1.0), shop.get(crate::n!("CostCurrency")))
    });
    reg(w, &["TFTShopWorldSubsystem::GetActorSellCost"], |w, _, a| {
        let Some(u) = arg(a, 0).as_obj().filter(|o| is_actor(o)).cloned() else { return income_amount(0.0, Value::None) };
        let shop = data_of(&u).get(crate::n!("ShopComponent"));
        if shop.is_none() {
            return income_amount(0.0, Value::None);
        }
        let army = army_of(w, &u);
        let times = army.as_ref().and_then(asc::asc_of).filter(|s| s.has_attr(n!("ShopSellCostMultiplier"))).map_or(1.0, |s| s.value(n!("ShopSellCostMultiplier")));
        let star = actor(&u).map_or(1, |e| act!(e).star.get());
        let v = f32r(f32r(scalable(w, &shop.get(crate::n!("CostAmount")), if star != 0 { star } else { 1 } as f64)) * f32r(times));
        let whole = v.trunc();
        income_amount(if f32r(whole) < v { whole + 1.0 } else { whole }, shop.get(crate::n!("CostCurrency")))
    });
    reg(w, &["RGIGameplayTagsBlueprintLibrary::IsContainerEmpty"], |_, _, a| b(T::names(&arg(a, 0)).is_empty()));
    reg(w, &["TFTShopPoolSubsystem::GetTierFromActor"], |_, _, a| int(arg(a, 0).as_obj().filter(|o| is_actor(o)).map_or(7, |o| shop_tier(&data_of(o)))));
    reg(w, &["TFTDataSubsystem::GetDataFromObject"], |w, _, a| {
        let owner = arg(a, 0);
        let cls = arg(a, 1).class_name();
        let data = match owner.as_obj() {
            Some(o) if is_actor(o) => data_of(o),
            Some(o) if ability_of(o).is_some() => {
                let src = ability_of(o).unwrap().spec.source.clone();
                match src {
                    Some(s) if is_actor(&s) => data_of(&s),
                    Some(s) => Value::Obj(s),
                    None => Value::None,
                }
            }
            Some(o) if w.image.is_a(o.cls, n!("TFTData")) => owner.clone(),
            _ => Value::None,
        };
        if let (Value::Obj(d), Some(c)) = (&data, cls) {
            if !w.image.is_a(d.cls, c) {
                return Value::None;
            }
        }
        data
    });
    // GetPlayerFromObject: for an actor with bGetClonedPlayerIfGhost, the player of its clone source (a ghost army and
    // its units are clones of the source player's), else its own player owner.
    reg(w, &["TFTActorSubsystem::GetPlayerFromObject"], |w, _, a| {
        let cloned = |o: &ObjRef| -> Option<ObjRef> {
            let mut x = o.clone();
            for _ in 0..8 {
                let next = x.props().get(&n!("CloneSource")).cloned();
                match next {
                    Some(Value::Obj(src)) if is_actor(&x) => x = src,
                    _ => break,
                }
            }
            (!Rc::ptr_eq(&x, o)).then_some(x)
        };
        let p = arg(a, 0).as_obj().and_then(|o| {
            let src = if arg(a, 2).truthy() { cloned(o) } else { None };
            src.and_then(|s| player_of(w, &s)).or_else(|| if arg(a, 2).truthy() { cloned_player_of(w, o) } else { player_of(w, o) })
        });
        out(a, 1, int(if p.is_some() { 0 } else { 1 }));
        p.map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTArmySubsystem::GetPlayerArmy"], |_, _, a| match arg(a, 0).as_obj() {
        Some(p) => p.n.borrow().get(crate::n!("army")),
        None => Value::None,
    });
    reg(w, &["TFTShopPlayerSubsystem::GetShopSubsystem"], |w, _, a| {
        let army = arg(a, 0)
            .as_obj()
            .and_then(|o| crate::natives_shop::army_from_obj(w, o))
            .or_else(|| crate::natives_shop::active_army(w));
        Value::Obj(crate::natives_shop::shop_sub(w, army.as_ref()))
    });
    reg(w, &["TFTAugmentSubsystem::HasAugment"], |w, _, a| {
        let (army, aug) = (arg(a, 0), arg(a, 1));
        let Some(army) = army.as_obj().filter(|x| is_army(x)) else { return b(false) };
        let e = actor(army).unwrap();
        let Some(bd) = act!(e).board() else { return b(false) };
        let list = crate::augments::board_augments(w, &bd, act!(e).team.get());
        b(list.iter().any(|x| is(x, &aug)))
    });
    reg(w, &["BlueprintGameplayTagLibrary::GetOwnedGameplayTags"], |_, _, a| match asc_v(&arg(a, 0)) {
        Some(s) => T::container(s.tags.all()),
        None => T::container(Vec::<Name>::new()),
    });
    reg(w, &["AbilitySystemBlueprintLibrary::GetActorsFromTargetData"], |_, _, a| {
        Value::new_list(targets_of(&val(&arg(a, 0))).into_iter().filter(|x| x.as_obj().map_or(false, is_actor)).collect())
    });
    reg(w, &["AbilitySystemBlueprintLibrary::AbilityTargetDataFromActor"], |_, _, a| {
        let x = arg(a, 0);
        TargetData::new(Value::None, if x.is_none() { Vec::new() } else { vec![x] }, Vec::new())
    });
    // The delegate is asked (the data's Source, B, A) for B before A, as TR_Add_N_NearestEnemiesWithoutTags's
    // CompareTargetsForSelection declares it (Source, First, Second). N of 0 or less: no one. N of 1: the first best
    // (best = i where the delegate says a[i] before a[best], i from 1 up). More: a stable sort
    // (natives_board::stable_sort), then the first N.
    reg(w, &["TFTTargetSubsystem::SelectBestNTargetData"], |w, _, a| {
        let data = val(&arg(a, 0));
        let td = target_data(&data);
        let src = td.as_ref().map(|d| d.source.clone()).unwrap_or(Value::None);
        let mut actors: Vec<Value> = td.as_ref().map(|d| d.actors.borrow().clone()).unwrap_or_default();
        let n = arg(a, 1).i();
        if crate::env_once!("FC_SORTD").is_some() {
            eprintln!("SELECTN f{} n {} src {} list {}", w.frame.get(), n, src.as_obj().map(|o| o.name.as_str().to_string()).unwrap_or_default(), actors.iter().map(|x| x.as_obj().map(|o| o.name.as_str().to_string()).unwrap_or_default()).collect::<Vec<_>>().join(" "));
        }
        // The out handle is the input's first; no target data or, with N > 0 and a bound delegate, a Source that is no
        // valid actor (natives_board td_valid): nothing selected or trimmed.
        if td.is_none() {
            out(a, 3, data.clone());
            return Value::None;
        }
        if n > 0 && matches!(arg(a, 2), Value::Delegate(Some(_), _)) && !crate::natives_board::td_valid(&src) {
            out(a, 3, data.clone());
            return Value::None;
        }
        if n <= 0 {
            actors.clear();
        } else if let Value::Delegate(Some(obj), func) = arg(a, 2) {
            let before = |x: &Value, y: &Value| w.call(&obj, func.as_str(), vec![src.clone(), x.clone(), y.clone()]).truthy();
            if actors.len() >= 2 {
                if n == 1 {
                    let mut best = 0;
                    for i in 1..actors.len() {
                        if before(&actors[i], &actors[best]) {
                            best = i;
                        }
                    }
                    actors = vec![actors[best].clone()];
                } else {
                    crate::natives_board::stable_sort(&mut actors, |x, y| before(x, y));
                }
            }
            actors.truncate(n as usize);
        }
        // The out handle shares the input's target data and the selection sorts and trims that data in place, so the
        // caller's data is narrowed too: TR_Add_N_NearestEnemiesWithoutTags's AddTargets returns its TargetData
        // narrowed this way. An unbound delegate: the data as it was.
        match &td {
            Some(d) => {
                *d.actors.borrow_mut() = actors;
                out(a, 3, data.clone());
            }
            None => out(a, 3, TargetData::new(src, actors, Vec::new())),
        }
        Value::None
    });
    reg(w, &["TFTActorLibrary::SpawnActorFromData", "TFTActorSubsystem::SpawnActorFromData"], |w, _, a| {
        let Some(u) = spawn(w, &arg(a, 1), spawn_location(&arg(a, 2)), 1) else { return Value::None };
        spawned_place(w, &u, &arg(a, 3));
        Value::Obj(u)
    });
    // TFTActorLibrary::SpawnActorFromDataWithHandle(WorldContext, ActorData, Location, Rotation) -> its handle (here
    // the actor itself) and TFTActorSubsystem::SpawnActor(SpawnParams: Name, ActorData, Owner, Player, Location,
    // Rotation, flags): the actor is made at Location with Rotation, gets its Owner and, when given, its Player, and
    // its data is pushed; SpawnActorFromDataWithHandle has no Owner or Player. Users: Jhin's violin (DA_Jhin19_Violin),
    // Heavenscale's Ultimatum beast (DA_Chogath19, Owner the player's army, Player its player) and finale clones
    // (DA_LeeSin19). The Owner is the object's outer (an army owner also its "@army": natives_board::army_of), the
    // Player its "@player_owner".
    fn spawned_place(w: &World, u: &ObjRef, rotation: &Value) {
        if let Some(e) = actor(u) {
            crate::world::spawn_rotation(w, act!(e), getf(rotation, "Yaw", 0.0).to_radians());
        }
    }
    // (before its data is pushed: its scripts find both as they start)
    fn owned_by(u: &ObjRef, owner: &Value, player: &Value) {
        if let Some(o) = owner.as_obj() {
            *u.outer.borrow_mut() = Some(o.clone());
            if is_army(o) {
                u.set(n!("@army"), Value::Obj(o.clone()));
            }
        }
        if let Some(p) = player.as_obj() {
            u.set(n!("@player_owner"), Value::Obj(p.clone()));
        }
    }
    reg(w, &["TFTActorLibrary::SpawnActorFromDataWithHandle"], |w, _, a| match spawn(w, &arg(a, 1), spawn_location(&arg(a, 2)), 1) {
        Some(u) => {
            spawned_place(w, &u, &arg(a, 3));
            Value::Obj(u)
        }
        None => Value::None,
    });
    reg(w, &["TFTActorSubsystem::SpawnActor"], |w, _, a| {
        let p = arg(a, 0);
        let (owner, player) = (p.get(n!("Owner")), p.get(n!("Player")));
        match spawn_owned(w, &p.get(n!("ActorData")), spawn_location(&p.get(n!("Location"))), 1, &|u| owned_by(u, &owner, &player)) {
            Some(u) => {
                spawned_place(w, &u, &p.get(n!("Rotation")));
                Value::Obj(u)
            }
            None => Value::None,
        }
    });
    reg(w, &["TFTArmy::AddActor", "TFTArmy::AddActorToArmySlot"], |w, c, a| {
        let slot = opt(a, 3, int(-1));
        let cols = w.grid.cols as i64;
        let location = opt(a, 1, int(1)).i();
        let coord = if !slot.is_none() && slot.i() >= 0 && location == crate::natives_board::BOARD { Some((slot.i().div_euclid(cols) as i32, slot.i().rem_euclid(cols) as i32)) } else { None };
        let army = c.obj.clone().map(Value::Obj).unwrap_or(Value::None);
        // an anvil a script made (Nesting Anvils): of the match's anvils, not of its units
        if let (Some(ar), Some(x)) = (c.obj.as_ref().filter(|o| army_entries(o).is_some()), arg(a, 0).as_obj()) {
            if data_of(x).as_obj().is_some_and(|d| w.image.is_a(d.cls, n!("TFTArmoryKeyData"))) {
                return int(crate::army_items::add_anvil(w, ar, x, location, if slot.is_none() { -1 } else { slot.i() }));
            }
        }
        let from = place_in_army(&arg(a, 0));
        let r = add_to_army_as(w, &army, &arg(a, 0), location, coord, opt(a, 2, int(PERMANENT)).i());
        if r == 0 {
            tell_match(w, &army, &arg(a, 0), from, location, if slot.is_none() { -1 } else { slot.i() }, None);
            if let (Some(ar), Some(u)) = (army.as_obj(), arg(a, 0).as_obj()) {
                set_lifetime(ar, u, opt(a, 2, int(PERMANENT)).i());
            }
        }
        int(r)
    });
    // UpdateActorLifetime(Actor, NewLifetime): see set_lifetime.
    reg(w, &["TFTArmy::UpdateActorLifetime"], |_, c, a| {
        if let (Some(ar), Some(u)) = (c.obj.as_ref(), arg(a, 0).as_obj()) {
            set_lifetime(ar, u, arg(a, 1).i());
        }
        Value::None
    });
    reg(w, &["TFTArmy::AddActorToGridSlot"], |w, c, a| {
        // the slot's index in its grid; no slot: 6. A slot of the army's home bench: the Bench
        let slot = arg(a, 1).as_obj().cloned();
        let Some(coord) = slot.as_ref().and_then(slot_of).map(|s| s.coord) else { return int(6) };
        let coord = Some(coord);
        let army = c.obj.clone().map(Value::Obj).unwrap_or(Value::None);
        if let Some(Value::Int(col)) = slot.and_then(|s| s.get(n!("@bench_col"))) {
            let bench = crate::natives_board::BENCH;
            let from = place_in_army(&arg(a, 0));
            let r = add_to_army_as(w, &army, &arg(a, 0), bench, None, opt(a, 2, int(PERMANENT)).i());
            if r == 0 {
                tell_match(w, &army, &arg(a, 0), from, bench, col, None);
                if let (Some(ar), Some(u)) = (army.as_obj(), arg(a, 0).as_obj()) {
                    set_lifetime(ar, u, opt(a, 2, int(PERMANENT)).i());
                }
            }
            return int(r);
        }
        let from = place_in_army(&arg(a, 0));
        let r = add_to_army_as(w, &army, &arg(a, 0), 1, coord, opt(a, 2, int(PERMANENT)).i());
        if r == 0 {
            tell_match(w, &army, &arg(a, 0), from, crate::natives_board::BOARD, -1, None);
            // AddActorToGridSlot(Actor, GridSlot, Lifetime): the entry's Lifetime is written as AddActor's is
            // (set_lifetime)
            if let (Some(ar), Some(u)) = (army.as_obj(), arg(a, 0).as_obj()) {
                set_lifetime(ar, u, opt(a, 2, int(PERMANENT)).i());
            }
        }
        int(r)
    });
    reg(w, &["TFTArmy::MoveActorToBoard"], |w, c, a| {
        let slot = opt(a, 1, int(-1));
        let cols = w.grid.cols as i64;
        let coord = if !slot.is_none() && slot.i() >= 0 { Some((slot.i().div_euclid(cols) as i32, slot.i().rem_euclid(cols) as i32)) } else { None };
        let army = c.obj.clone().map(Value::Obj).unwrap_or(Value::None);
        // (the unit keeps its entry's lifetime)
        let from = place_in_army(&arg(a, 0));
        let r = add_to_army_as(w, &army, &arg(a, 0), 1, coord, lifetime_of(&army, &arg(a, 0)));
        if r == 0 {
            tell_match(w, &army, &arg(a, 0), from, crate::natives_board::BOARD, -1, None);
        }
        b(r == 0)
    });
    // SwapActors(Actor1, Actor2) -> result: an actor missing: 1; the same actor: 0; either not in the army: 1; either
    // at no location: 3; an actor going onto the board whose data's BoardExcludedTags another board actor (not the two)
    // has: 12; else the two trade location and slot, the events told (board change when one was on the board; each
    // moved), 0. The army's world of a match player tells the match (army_swapped).
    reg(w, &["TFTArmy::SwapActors"], |w, c, a| {
        let Some(army) = c.obj.clone().filter(|o| is_army(o)) else { return int(1) };
        let (Some(u1), Some(u2)) = (arg(a, 0).as_obj().filter(|o| is_actor(o)).cloned(), arg(a, 1).as_obj().filter(|o| is_actor(o)).cloned()) else { return int(1) };
        if Rc::ptr_eq(&u1, &u2) {
            return int(0);
        }
        let entries = army_entries(&army);
        let team = actor(&army).map_or(0, |e| act!(e).team.get());
        // (location, slot or hex)
        let place = |u: &ObjRef| -> Option<(i64, Option<(i32, i32)>, i64)> {
            match &entries {
                Some(list) => list.iter().find(|t| Rc::ptr_eq(&t.0, u)).map(|t| (t.1, actor(u).and_then(|e| act!(e).coord.get()), t.2)),
                None => {
                    let e = actor(u)?;
                    let x = act!(e);
                    if x.team.get() != team {
                        return None;
                    }
                    if u.props().get(&n!("@off_grid")).map_or(false, |v| v.truthy()) {
                        Some((4, None, -1))
                    } else if !x.left.get() && x.coord.get().is_some() {
                        Some((crate::natives_board::BOARD, x.coord.get(), -1))
                    } else {
                        Some((0, None, -1))
                    }
                }
            }
        };
        let (Some(p1), Some(p2)) = (place(&u1), place(&u2)) else { return int(1) };
        if p1.0 == 0 || p2.0 == 0 {
            return int(3);
        }
        let excluded = |incoming: &ObjRef| -> bool {
            let tags = T::names(&data_of(incoming).get(n!("ArmyActorComponent")).get(n!("BoardExcludedTags")));
            if tags.is_empty() {
                return false;
            }
            let Some(board) = actor(&army).and_then(|e| act!(e).board()) else { return false };
            board.alive().iter().any(|v| !Rc::ptr_eq(v, &u1) && !Rc::ptr_eq(v, &u2) && actor(v).map_or(false, |e| act!(e).team.get() == team) && asc::asc_of(v).map_or(false, |s| s.tags.has_any(&tags)))
        };
        if (p2.0 == crate::natives_board::BOARD && excluded(&u1)) || (p1.0 == crate::natives_board::BOARD && excluded(&u2)) {
            return int(12);
        }
        let board = actor(&army).and_then(|e| act!(e).board());
        // off its place first, then each onto the other's
        let lift = |u: &ObjRef, to: i64| {
            let e = actor(u).unwrap();
            if to == 4 {
                crate::ride::put_off_grid(w, board.clone(), u);
            } else {
                act!(e).coord.set(None);
            }
        };
        let land = |u: &ObjRef, p: (i64, Option<(i32, i32)>, i64)| {
            let e = actor(u).unwrap();
            if p.0 == crate::natives_board::BOARD {
                if u.props().get(&n!("@off_grid")).map_or(false, |v| v.truthy()) {
                    crate::ride::back_on_grid(w, u);
                }
                if let (Some(b), Some(cd)) = (board.as_ref(), p.1) {
                    join(w, b, u, team, cd);
                }
            } else if p.0 != 4 {
                act!(e).left.set(true);
                act!(e).coord.set(None);
            }
        };
        lift(&u1, p2.0);
        lift(&u2, p1.0);
        land(&u1, p2);
        land(&u2, p1);
        if let Some(list) = army.props().get(&n!("@actors")).cloned() {
            for e in list.items() {
                if let Value::List(l) = e {
                    let who = l.borrow().first().and_then(|x| x.as_obj().cloned());
                    let mut l = l.borrow_mut();
                    match who {
                        Some(o) if Rc::ptr_eq(&o, &u1) && l.len() >= 3 => {
                            l[1] = int(p2.0);
                            l[2] = int(p2.2);
                        }
                        Some(o) if Rc::ptr_eq(&o, &u2) && l.len() >= 3 => {
                            l[1] = int(p1.0);
                            l[2] = int(p1.2);
                        }
                        _ => {}
                    }
                }
            }
            let army = crate::natives_board::army_of(w, &u1);
            if let Some(sh) = army.and_then(|a| crate::natives_shop::shop_of_army(w, &a)).or_else(|| crate::natives_shop::shop(w)) {
                sh.army_swapped(&u1, &u2);
            }
        }
        use crate::army_events as AE;
        if p1.0 != p2.0 && (p1.0 == crate::natives_board::BOARD || p2.0 == crate::natives_board::BOARD) {
            let (on, off) = if p1.0 == crate::natives_board::BOARD { (&u2, &u1) } else { (&u1, &u2) };
            AE::broadcast(w, AE::BOARD_CHANGED, &[Value::Obj(army.clone()), Value::Obj(on.clone()), Value::None, Value::Obj(off.clone())]);
        }
        // each actor's location change, the first actor first
        AE::broadcast(w, AE::LOCATION_CHANGED, &[Value::Obj(army.clone()), Value::Obj(u1.clone()), int(p1.0), int(p2.0)]);
        crate::units::set_army_location(w, &u1, p2.0);
        AE::broadcast(w, AE::LOCATION_CHANGED, &[Value::Obj(army.clone()), Value::Obj(u2.clone()), int(p2.0), int(p1.0)]);
        crate::units::set_army_location(w, &u2, p1.0);
        int(0)
    });
    // MoveActorToBench(Actor, Slot) -> moved: to the Bench at Slot. A fight holds no bench (natives_gaps.rs
    // GetHomeBench): there the actor leaves the board.
    reg(w, &["TFTArmy::MoveActorToBench"], |w, c, a| {
        let slot = opt(a, 1, int(-1));
        let army = c.obj.clone().map(Value::Obj).unwrap_or(Value::None);
        let from = place_in_army(&arg(a, 0));
        let r = add_to_army(w, &army, &arg(a, 0), crate::natives_board::BENCH, None);
        if r == 0 {
            tell_match(w, &army, &arg(a, 0), from, crate::natives_board::BENCH, if slot.is_none() { -1 } else { slot.i() }, None);
        }
        b(r == 0)
    });
    // GetActorsByData(Data): the army's unit entries in order, every location, whose present data is Data; a destroyed
    // or pooled one is skipped. GetTeammatesOfArmy(Army): the other armies of the army's team. A standard match puts
    // each player in a team of its own: none. IsActorInPlayerArmy(Actor, PlayerState): both valid, the player's army
    // holds the actor (Combust, Nature's Ally).
    reg(w, &["TFTArmyFunctionLibrary::IsActorInPlayerArmy"], |w, _, a| {
        let (Some(u), Some(p)) = (arg(a, 0).as_obj().filter(|o| is_actor(o)).cloned(), arg(a, 1).as_obj().cloned()) else { return b(false) };
        let mine = army_of(w, &u);
        let theirs = p.n.borrow().get(n!("army")).as_obj().cloned();
        b(matches!((mine, theirs), (Some(x), Some(y)) if Rc::ptr_eq(&x, &y)))
    });
    // IsHomeGrid(Grid): the grid is the army's player's own board or bench grid. A fight's board is the home of team 0,
    // the visitor's away; an army world's board is its own. (Elderwood's summons, the Dummy charm.)
    reg(w, &["TFTArmy::IsHomeGrid"], |w, c, a| {
        let Some(army) = c.obj.as_ref().filter(|o| is_army(o)).cloned() else { return b(false) };
        let Value::Obj(grid) = arg(a, 0) else { return b(false) };
        let is = |g: Value| g.as_obj().is_some_and(|g| Rc::ptr_eq(g, &grid));
        b(is(crate::natives_board::home_grid(w, &army)) || is(army.get(n!("@home_bench")).unwrap_or(Value::None)))
    });
    reg(w, &["TFTTeamSubsystem::GetTeammatesOfArmy"], |_, _, _| Value::new_list(Vec::new()));
    // TFTActorLibrary::GetTFTActorsFromActors: the actors that are TFT actors (a cast each). Sunfire Sorcery, Tattered
    // Armor, the Riftbeast trait.
    reg(w, &["TFTActorLibrary::GetTFTActorsFromActors"], |_, _, a| Value::new_list(arg(a, 0).items().into_iter().filter(|x| x.as_obj().map_or(false, is_actor)).collect()));
    // TFTArmy::GetBoardCount: its units on the board (an army world's entries at the board location; a fight's team
    // still on the grid). Field Nine Units, Units Fielded.
    reg(w, &["TFTArmy::GetBoardCount"], |_, c, _| {
        let Some(army) = c.obj.as_ref().filter(|o| is_army(o)).cloned() else { return int(0) };
        if let Some(own) = army_entries(&army) {
            return int(own.iter().filter(|t| t.1 == crate::natives_board::BOARD).count() as i64);
        }
        // the entries at Board, live or not: the fallen of a fight count, its augment prop off the grid does not
        int(actor(&army).and_then(|e| act!(e).board()).map_or(0, |_| crate::natives_board::army_units(&army).len() as i64))
    });
    // TFTArmySubsystem::HasActorDataOnBoard(Army, ActorData): a unit of that data on its board. Pandora's Bench.
    reg(w, &["TFTArmySubsystem::HasActorDataOnBoard"], |_, _, a| {
        let Some(army) = arg(a, 0).as_obj().filter(|o| is_army(o)).cloned() else { return b(false) };
        let want = arg(a, 1);
        let on: Vec<ObjRef> = match army_entries(&army) {
            Some(own) => own.into_iter().filter(|t| t.1 == crate::natives_board::BOARD).map(|t| t.0).collect(),
            None if actor(&army).and_then(|e| act!(e).board()).is_none() => Vec::new(),
            None => crate::natives_board::army_units(&army),
        };
        b(on.iter().any(|u| is(&data_of(u), &want)))
    });
    reg(w, &["TFTArmy::GetActorsByData"], |_, c, a| {
        let want = arg(a, 0);
        let Some(army) = c.obj.as_ref().filter(|o| is_army(o)).cloned() else { return Value::new_list(Vec::new()) };
        let units: Vec<ObjRef> = match army_entries(&army) {
            Some(own) => own.into_iter().map(|t| t.0).collect(),
            None => {
                let e = actor(&army).unwrap();
                let t = act!(e).team.get();
                act!(e).board().map_or(Vec::new(), |bd| {
                    bd.all_units().into_iter().filter(|u| actor(u).map_or(false, |x| act!(x).team.get() == t && !act!(x).destroyed.get())).collect()
                })
            }
        };
        Value::new_list(units.into_iter().filter(|u| is(&data_of(u), &want)).map(Value::Obj).collect())
    });
    // TFTArmy::RemoveActor(Actor) -> removed: out of the army's own list (an army world's) and off the grid if still on
    // it, the events told; whether the army held it. Zyra's plant manager takes a plant out of combat
    // (RemoveActorFromCombat) and then out of the army; Dummify takes the unit out.
    reg(w, &["TFTArmy::RemoveActor"], |w, c, a| {
        let (Some(army), Some(u)) = (c.obj.as_ref().filter(|o| is_army(o)).cloned(), arg(a, 0).as_obj().filter(|o| is_actor(o)).cloned()) else { return b(false) };
        // an actor with no entry in this army: false, and nothing is told
        let Some((_, from)) = entry_of(&u).filter(|(own, _)| Rc::ptr_eq(own, &army)) else { return b(false) };
        // off its hex (and out of its fight), then the entry and the events. From the Bench, outside the phases 8 to
        // 12, the units over the team size then take the freed place (shop.rs bench_left, frame.rs overflow_to_bench).
        if actor(&u).is_some_and(|e| !act!(e).left.get()) {
            leave(w, &u);
        }
        // the match's unit behind the actor leaves the army with it (charms_match.rs unit_left)
        leaves_match(w, &u, false);
        out_of_army(w, &army, &u, from);
        b(true)
    });
    // TFTChampionSubsystem::GetNumCopiesInArmy(ActorData, Army, bCheckBaseActorData): 0 unless the data is a
    // TFTChampionData and the army is valid; then over the army's entries, each unpooled TFTCharacter with champion
    // data whose data - its base data with bCheckBaseActorData, else its present data - is the one asked, and whose
    // star level is 1..4, adds the asked data's NumCopiesToStarUp to the power level - 1. Callers:
    // GA_KDA19_StarPower_C.HandleStarUp (the K/DA 2-star reward's pick among the trait's champions) and
    // WC_TwistedFate19_CopyCount_C.GetBaseWeight.
    reg(w, &["TFTChampionSubsystem::GetNumCopiesInArmy"], |w, _, a| {
        let Some(data) = arg(a, 0).as_obj().filter(|d| w.image.is_a(d.cls, n!("TFTChampionData"))).cloned() else { return int(0) };
        let Some(army) = arg(a, 1).as_obj().filter(|o| is_army(o)).cloned() else { return int(0) };
        let base = opt(a, 2, b(false)).truthy();
        let units: Vec<ObjRef> = match army_entries(&army) {
            Some(own) => own.into_iter().map(|t| t.0).collect(),
            None => {
                let e = actor(&army).unwrap();
                let t = act!(e).team.get();
                act!(e).board().map_or(Vec::new(), |bd| bd.all_units().into_iter().filter(|u| actor(u).map_or(false, |x| act!(x).team.get() == t)).collect())
            }
        };
        let per = data.get_n(n!("NumCopiesToStarUp")).i();
        let mut copies = 0i64;
        for u in units {
            if pooled(&u) || !w.image.is_a(u.cls, n!("TFTCharacter")) || !data_of(&u).as_obj().is_some_and(|d| w.image.is_a(d.cls, n!("TFTChampionData"))) {
                continue;
            }
            let d = if base { base_data(&u) } else { data_of(&u).as_obj().cloned() };
            if !d.is_some_and(|d| Rc::ptr_eq(&d, &data)) {
                continue;
            }
            let level = asc::asc_of(&u).map_or(1, |s| (s.value(n!("Level")) as f32 + 0.5).floor() as i64);
            if (1..=4).contains(&level) {
                copies += per.pow((level - 1) as u32);
            }
        }
        int(copies)
    });
    reg(w, &["TFTArmy::GetAllActors"], |_, c, _| {
        let Some(army) = c.obj.as_ref().filter(|o| is_army(o)).cloned() else { return Value::new_list(Vec::new()) };
        if let Some(own) = army_entries(&army) {
            return Value::new_list(own.into_iter().map(|t| Value::Obj(t.0)).collect());
        }
        let e = actor(&army).unwrap();
        let t = act!(e).team.get();
        match act!(e).board() {
            Some(bd) => Value::new_list(
                bd.all_units()
                    .into_iter()
                    .filter(|u| actor(u).map_or(false, |x| act!(x).team.get() == t && !act!(x).destroyed.get()))
                    .map(Value::Obj)
                    .collect(),
            ),
            None => Value::new_list(Vec::new()),
        }
    });
    reg(w, &["TFTCombatSubsystem::RemoveActorFromCombat", "TFTCombatBlueprintLibrary::RemoveActorFromCombat"], |w, _, a| {
        match arg(a, 0).as_obj().filter(|o| is_actor(o)) {
            Some(u) if !actor(u).map_or(true, |e| act!(e).left.get()) => {
                leave(w, u);
                // it is off the actors' list of every combat, one that is over too: the next combat takes it in
                // (Board::refused)
                let e = actor(u).unwrap();
                *act!(e).entry.borrow_mut() = None;
                *act!(e).old_entry.borrow_mut() = None;
                b(true)
            }
            _ => b(false),
        }
    });
    // a live actor's slot is cleared; nothing on the way refreshes the army: a unit off the grid keeps its trait
    // effects until the army's next refresh.
    reg(w, &["TFTGridSubsystem::RemoveActorFromGrid"], |w, _, a| {
        if let Some(u) = arg(a, 0).as_obj().filter(|o| actor(o).is_some_and(|e| !act!(e).destroyed.get())).cloned() {
            let e = actor(&u).unwrap();
            act!(e).set_coord(w, None);
        }
        Value::None
    });
    reg(w, &["Actor::K2_DestroyActor"], |w, c, _| {
        if let Some(u) = c.obj.clone() {
            if let Some(p) = crate::natives_tft::projectile_of(&Value::Obj(u.clone())) {
                p.external_end(w);
                return Value::None;
            }
            // (an army's unit leaves the match with it, as by DestroyActor: its end of life reaches the army:
            // GA_ZZrot_C's Void Spawn goes when the portal is taken off)
            if crate::natives_gaps::alive_actor(&u) {
                leaves_match(w, &u, true);
            }
            destroy(w, &u);
            u.set(n!("@destroyed"), b(true)); // Unreal's own: garbage, not back in a pool
        }
        Value::None
    });
    // World::collision_off: only GA_Death_C calls these (off at death). A dead unit holds no hex, so later overlap
    // updates skip it; the switch itself ends every overlap with it at once.
    reg(w, &["TFTActorSubsystem::ActorCollisionDisable"], |w, _, a| {
        if let Some(u) = arg(a, 0).as_obj().filter(|o| actor(o).is_some()) {
            w.collision_off(u);
        }
        Value::None
    });
    reg(w, &["TFTActorSubsystem::ActorCollisionEnable"], |w, _, a| {
        if let Some(u) = arg(a, 0).as_obj().filter(|o| actor(o).is_some()) {
            w.collision_on(u);
        }
        Value::None
    });
    // TFTActor::SetPlayerOwner(InPlayerOwner): the actor's player owner, as GetPlayerFromObject answers it from then on
    // (player_of). GA_Expedition_C clears it on the unit it sends away.
    reg(w, &["TFTActor::SetPlayerOwner"], |_, c, a| {
        if let Some(o) = c.obj.as_ref().filter(|o| is_actor(o)) {
            o.set(n!("@player_owner"), arg(a, 0).as_obj().cloned().map(Value::Obj).unwrap_or(Value::None));
        }
        Value::None
    });
    reg(w, &["TFTActorSubsystem::DestroyActor"], |w, _, a| {
        if let Some(u) = arg(a, 0).as_obj().cloned() {
            // an army actor's match unit goes with it, its copies back to the pool (charms_match.rs unit_left)
            if crate::natives_gaps::alive_actor(&u) {
                leaves_match(w, &u, true);
            }
            destroy(w, &u);
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_WaitForKill::WaitForKill"], |w, _, a| {
        let ability = arg(a, 0);
        let killer = match arg(a, 1).as_obj().filter(|o| is_actor(o)) {
            Some(k) => Some(k.clone()),
            None => ability.as_obj().and_then(ability_of).map(|x| x.asc().owner()),
        };
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForKill"), &ability, |base| WaitKill { base, killer });
        Value::Obj(o)
    });
    reg(w, &["AbilityTask_WaitAbilityActivate::WaitForAbilityActivate"], |w, _, a| {
        let ability = arg(a, 0);
        let s = ability.as_obj().and_then(ability_of).map(|x| x.asc());
        let who: WhoFn = Box::new(move |_w: &World| s.clone().into_iter().collect());
        wait_activate(w, n!("AbilityTask_WaitAbilityActivate"), &ability, who, &arg(a, 1), &arg(a, 2), opt(a, 3, b(true)).truthy(), opt(a, 4, b(true)).truthy(), n!("OnActivate"), false)
    });
    reg(w, &["TFTAbilityTask_WaitForAbilityActivateOnTarget::WaitForAbilityActivateOnTarget"], |w, _, a| {
        let ability = arg(a, 0);
        let s = asc_v(&arg(a, 1)).or_else(|| ability.as_obj().and_then(ability_of).map(|x| x.asc()));
        let who: WhoFn = Box::new(move |_w: &World| s.clone().into_iter().collect());
        wait_activate(
            w,
            n!("TFTAbilityTask_WaitForAbilityActivateOnTarget"),
            &ability,
            who,
            &arg(a, 2),
            &arg(a, 3),
            opt(a, 4, b(true)).truthy(),
            opt(a, 5, b(true)).truthy(),
            n!("OnActivate"),
            false,
        )
    });
    reg(w, &["TFTAbilityTask_WaitForAbilityActivatedInArmy::WaitForAbilityActivatedInArmy"], |w, _, a| {
        let ability = arg(a, 0);
        let army = arg(a, 1);
        let ab = ability.clone();
        let who: WhoFn = Box::new(move |w: &World| {
            let ar = match army.as_obj().filter(|x| is_army(x)) {
                Some(x) => Some(x.clone()),
                None => ab.as_obj().and_then(ability_of).and_then(|x| army_of(w, &x.asc().owner())),
            };
            let Some(ar) = ar else { return Vec::new() };
            // every actor of the army, wherever it stands; a fight's army has no list: its units there
            if let Some(own) = army_entries(&ar) {
                return own.iter().filter_map(|t| asc::asc_of(&t.0)).collect();
            }
            let e = actor(&ar).unwrap();
            let t = act!(e).team.get();
            match act!(e).board() {
                Some(bd) => bd.all_units().iter().filter(|u| actor(u).is_some_and(|x| act!(x).team.get() == t) && !pooled(u)).filter_map(asc::asc_of).collect(),
                None => Vec::new(),
            }
        });
        wait_activate(
            w,
            n!("TFTAbilityTask_WaitForAbilityActivatedInArmy"),
            &ability,
            who,
            &arg(a, 2),
            &arg(a, 3),
            opt(a, 4, b(true)).truthy(),
            opt(a, 5, b(true)).truthy(),
            n!("OnAbilityActivated"),
            true,
        )
    });
    reg(w, &["TFTAbilityTask_WaitForAnyGameplayTag::WaitForAnyGameplayTagAdded"], |w, _, a| {
        let ability = arg(a, 0);
        let tags: Vec<Name> = val(&arg(a, 1)).items().iter().filter(|x| T::valid(x)).map(T::name_of).collect();
        let target = asc_v(&arg(a, 2)).or_else(|| ability.as_obj().and_then(ability_of).map(|x| x.asc()));
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForAnyGameplayTag"), &ability, |base| WaitAnyTag {
            base,
            tags,
            target,
            once: opt(a, 3, b(false)).truthy(),
            f: RefCell::new(None),
        });
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForDragDrop::WaitForReceiveDrop", "TFTAbilityTask_WaitForDragDrop::WaitForDragDrop"], |w, _, a| {
        idle_task(w, n!("TFTAbilityTask_WaitForDragDrop"), &arg(a, 0))
    });
    reg(w, &["TFTAbilityTask_WaitForActorDataPushedToArmyActor::WaitForActorDataPushedToArmyActor"], |w, _, a| {
        idle_task(w, n!("TFTAbilityTask_WaitForActorDataPushedToArmyActor"), &arg(a, 0))
    });
    reg(w, &["TFTActor::GetPlayerOwner"], |w, c, _| match c.obj.as_ref().filter(|o| is_actor(o)) {
        Some(o) => player_of(w, o).map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    });
    reg(w, &["TFTAbilitySubsystem::GetGameplayTagsSafe"], |_, _, a| {
        let x = arg(a, 0);
        if let Some(s) = asc_v(&x) {
            return T::container(s.tags.all());
        }
        let comp = match x.as_obj() {
            Some(o) => {
                let g = o.get_n(crate::n!("GameplayTagsComponent"));
                if g.truthy() {
                    g
                } else {
                    o.get_n(crate::n!("TagsComponent"))
                }
            }
            None => Value::None,
        };
        if comp.is_none() {
            T::container(Vec::<Name>::new())
        } else {
            T::container(T::names(&comp.get(crate::n!("Tags"))))
        }
    });
    // TFTChampionSubsystem::GetRecommendedItems(ActorData) -> TFTDataTable: the data's own RecommendedItems table when
    // it names one, else its role data's (RoleDataComponent RoleData: DA_Role_MagicTank ...); none: none. Thief's
    // Gloves, Borrowed Gear, Hireling, Late Bloomer, Lucky Item Chest, Scrappy and Hero's Entrance pick from it. What
    // comes in is an actor or a data; an actor's components are its data's.
    reg(w, &["TFTChampionSubsystem::GetRecommendedItems"], |w, _, a| {
        let load = |v: Value| match v {
            Value::Soft(p) => w.image.object(p).map(Value::Obj).unwrap_or(Value::None),
            other => other,
        };
        let table_of = |d: &Value| load(d.get(crate::n!("RecommendedItemsComponent")).get(crate::n!("RecommendedItems")));
        let data = match load(arg(a, 0)) {
            Value::Obj(o) if is_actor(&o) => data_of(&o),
            other => other,
        };
        // the units of a fight set up from given data hold the items these picks gave already; a pick here would give a
        // second set
        if data.is_none() || w.part::<crate::fight_play::FromRecord>("from record").0.get() {
            return Value::None;
        }
        let own = table_of(&data);
        if !own.is_none() {
            return own;
        }
        let role = load(data.get(crate::n!("RoleDataComponent")).get(crate::n!("RoleData")));
        if role.is_none() {
            return Value::None;
        }
        table_of(&role)
    });
    reg(w, &["TFTRoleSubsystem::GetRoleTags"], |w, _, a| {
        let mut outv = Vec::new();
        let comp = match arg(a, 0) {
            Value::Obj(o) => o.get_n(crate::n!("RoleDataComponent")),
            _ => Value::None,
        };
        if !comp.is_none() {
            outv.extend(T::names(&comp.get(crate::n!("RoleTags"))));
            let mut role = comp.get(crate::n!("RoleData"));
            if let Value::Soft(p) = role {
                role = w.image.object(p).map(Value::Obj).unwrap_or(Value::None);
            }
            if !role.is_none() {
                outv.extend(T::names(&role.get(crate::n!("RoleTags"))));
            }
        }
        T::container(outv)
    });
    reg(w, &["TFTAbilitySystemComponent::GetAbilitiesOfClass"], |w, c, a| {
        let s = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        let (Some(s), Some(cls)) = (s, arg(a, 0).class_name()) else { return Value::new_list(Vec::new()) };
        let mut outv = Vec::new();
        let specs: Vec<_> = s.specs.borrow().iter().cloned().collect();
        for sp in specs.iter() {
            if w.image.is_a(sp.cls, cls) {
                // an InstancedPerActor ability has its instance from the moment it is given (Unreal's OnGiveAbility)
                if fnum(&sp.defaults, n!("InstancingPolicy"), 0.0) as i64 == 1 && sp.instances.borrow().is_empty() {
                    let inst = AbilityN::new(w, &s, sp);
                    sp.instances.borrow_mut().push(inst);
                }
                outv.extend(sp.instances.borrow().iter().cloned().map(Value::Obj));
            }
        }
        Value::new_list(outv)
    });
    reg(w, &["TFTArmySubsystem::GetArmyLevel"], |_, _, a| match arg(a, 0).as_obj().filter(|o| is_army(o)) {
        Some(army) => int(army_level(army)),
        None => int(0),
    });
    reg(w, &["TFTArmySubsystem::GetDeployedArmySlotForActor"], |w, _, a| {
        let Some(e) = arg(a, 0).as_obj().and_then(actor) else { return Value::None };
        match (act!(e).board(), act!(e).coord.get()) {
            (Some(bd), Some(c)) => slot_at(w, Some(&bd), c).map(Value::Obj).unwrap_or(Value::None),
            _ => Value::None,
        }
    });
    reg(w, &["AbilitySystemBlueprintLibrary::AddGameplayTags"], |w, _, a| {
        let Some(s) = asc_v(&arg(a, 0)) else { return b(false) };
        for t in T::names(&val(&arg(a, 1))) {
            s.tags.add1(w, t);
        }
        b(true)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::RemoveGameplayTags"], |w, _, a| {
        let Some(s) = asc_v(&arg(a, 0)) else { return b(false) };
        s.tags.remove_all(w, &T::names(&val(&arg(a, 1))));
        b(true)
    });
    reg(w, &["AbilitySystemBlueprintLibrary::MakeSpecHandleByClass"], |w, _, a| match (asc_v(&arg(a, 1)), arg(a, 0).class_name()) {
        (Some(s), Some(c)) => Value::Ext(s.make_spec(w, c, opt(a, 3, fl(1.0)).f(), None)),
        _ => Value::None,
    });
    reg(w, &["TFTAbilitySubsystem::RemoveGameplayEffectsFromActorWithAssetTags"], |w, _, a| {
        let want = T::names(&val(&arg(a, 1)));
        let Some(s) = asc_v(&arg(a, 0)) else { return Value::None };
        if want.is_empty() {
            return Value::None;
        }
        asc::remove_matching(w, &s, opt(a, 2, int(-1)).i(), &|e: &Rc<Eff>| T::has_any(&asc::all_asset_tags(e), &want, false));
        Value::None
    });
    reg(w, &["TFTActorLibrary::PushDataToActor", "TFTActorSubsystem::PushDataToActor"], |w, _, a| {
        if let (Value::Obj(d), Some(u)) = (arg(a, 0), arg(a, 1).as_obj().filter(|o| is_actor(o) && !pooled(o))) {
            if u.props().contains_key(&n!("@stack")) {
                crate::units::push_data(w, u, &d, &attr_names(&arg(a, 2)), opt(a, 3, b(false)).truthy());
            }
        }
        Value::None
    });
    // every entry of the data is taken out (a base one keeps the new entry base), then the data is put on top, base
    // with policy 2; a change of the top as a push.
    reg(w, &["TFTActorSubsystem::PushDataToTopOfActorStack"], |w, _, a| {
        if let (Value::Obj(d), Some(u)) = (arg(a, 0), arg(a, 1).as_obj().filter(|o| is_actor(o) && !pooled(o))) {
            if u.props().contains_key(&n!("@stack")) {
                let keep = attr_names(&arg(a, 2));
                let stack = data_stack(u);
                let was_base = stack.iter().any(|(x, base)| Rc::ptr_eq(x, &d) && *base);
                let top = stack.last().map_or(false, |(x, _)| Rc::ptr_eq(x, &d));
                if top && (stack.len() == 1 || stack.iter().rev().find(|x| x.1).map_or(false, |(x, _)| Rc::ptr_eq(x, &d)) && opt(a, 3, int(0)).i() | 2 == 2) {
                    return Value::None;
                }
                if stack.iter().any(|(x, _)| Rc::ptr_eq(x, &d)) {
                    crate::units::pop_data(w, u, &d, &keep);
                }
                crate::units::push_data(w, u, &d, &keep, was_base || opt(a, 3, int(0)).i() == 2);
            }
        }
        Value::None
    });
    reg(w, &["TFTActorLibrary::RemoveDataFromActor", "TFTActorSubsystem::RemoveDataFromActor"], |w, _, a| {
        if let (Value::Obj(d), Some(u)) = (arg(a, 0), arg(a, 1).as_obj().filter(|o| is_actor(o))) {
            if u.props().contains_key(&n!("@stack")) {
                crate::units::pop_data(w, u, &d, &attr_names(&arg(a, 2)));
            }
        }
        Value::None
    });
    // An actor's handle: here the actor itself, which is never used again once destroyed, so an old handle finds
    // nothing. GetActor: 0 found, 1 not.
    reg(w, &["TFTActorLibrary::Conv_ActorToTFTActorHandle"], |_, _, a| match arg(a, 0) {
        Value::Obj(o) if is_actor(&o) => Value::Obj(o),
        _ => Value::None,
    });
    // NotEqual_TFTActorHandle(&A, &B): the handle is the actor itself or None: equal are the same actor, or both None.
    // Caller: GA_Rakan19_UniqueTrait_SpawnClones_C.SetStrongestRakan (a new strongest Rakan).
    reg(w, &["TFTActorLibrary::NotEqual_TFTActorHandle"], |_, _, a| {
        let val = |x: Value| if let Value::Place(p) = &x { p.get() } else { x };
        b(!is(&val(arg(a, 0)), &val(arg(a, 1))))
    });
    reg(w, &["TFTActorLibrary::GetActor"], |_, _, a| {
        let found = arg(a, 0).as_obj().filter(|o| actor_ext(o).map_or(false, |e| !e.actor().unwrap().destroyed.get())).cloned();
        let ok = found.is_some();
        out(a, 1, found.map(Value::Obj).unwrap_or(Value::None));
        int(if ok { 0 } else { 1 })
    });
    // Does the actor's data stack hold the data? Every entry is looked at, each with its own base flag (the first is
    // base, a push only with mode 2).
    reg(w, &["TFTActorSubsystem::ActorHasData"], |_, _, a| {
        let (Value::Obj(data), Some(actor)) = (arg(a, 0), arg(a, 1).as_obj().cloned()) else { return b(false) };
        let Some(e) = actor_ext(&actor) else { return b(false) };
        if e.actor().map_or(true, |x| x.destroyed.get()) {
            return b(false);
        }
        let stack = data_stack(&actor);
        let (mut found, mut flag, mut bases) = (false, false, 0);
        let top = stack.last().map(|x| x.0.clone());
        let top_base = stack.iter().rev().find(|x| x.1).map(|x| x.0.clone());
        for (d, base) in &stack {
            if Rc::ptr_eq(d, &data) {
                found = true;
                flag = *base;
            }
            if *base {
                bases += 1;
            }
        }
        let is = |x: &Option<ObjRef>| x.as_ref().map_or(false, |o| Rc::ptr_eq(o, &data));
        out(a, 2, b(found && is(&top)));
        out(a, 3, b(found && is(&top_base)));
        out(a, 4, b(found && flag));
        out(a, 5, b(found && !(flag && bases == 1) && stack.len() > 1));
        b(found)
    });
    reg(w, &["TFTAbilityLibrary::GetEffectTargetActor"], |_, _, a| {
        let t = spec_of(&arg(a, 0)).and_then(|s| s.context.borrow().target.clone());
        out(a, 1, int(if t.is_some() { 0 } else { 1 }));
        t.map(|t| Value::Obj(t.owner())).unwrap_or(Value::None)
    });
    reg(w, &["TFTAbilitySubsystem::GetEffectLevel"], |_, _, a| fl(spec_of(&arg(a, 0)).map_or(0.0, |s| s.level.get())));
    reg(w, &["AbilitySystemComponent::RemoveActiveEffectsWithTags"], |w, c, a| {
        let want = T::names(&val(&arg(a, 0)));
        let Some(s) = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))) else { return int(0) };
        if want.is_empty() {
            return int(0);
        }
        int(asc::remove_matching(w, &s, -1, &|e: &Rc<Eff>| T::has_any(&asc::all_asset_tags(e), &want, false)))
    });
    reg(w, &["TFTDamageFunctionLibrary::ApplyDamage"], |w, _, a| {
        direct_damage(w, arg(a, 0).f(), val(&arg(a, 1)), val(&arg(a, 2)), val(&arg(a, 3)), val(&arg(a, 4)), &val(&arg(a, 5)));
        Value::None
    });
    reg(w, &["TFTAbilitySubsystem::CalculateAttributeValueIgnoringEffects"], |_, _, a| {
        let s = asc_v(&arg(a, 0));
        let name = s.as_ref().and_then(|s| asc::attr_on(s, &arg(a, 1)));
        let (Some(s), Some(name)) = (s, name) else {
            out(a, 3, fl(0.0));
            return b(false);
        };
        if !s.has_attr(name) {
            out(a, 3, fl(0.0));
            return b(false);
        }
        let skip: Vec<i64> = val(&arg(a, 2)).items().iter().map(handle_of).collect();
        out(a, 3, fl(f32r(s.clamp(name, s.evaluate(name, s.base(name), Some(&skip))))));
        b(true)
    });
    // GetChampion: the actor itself when its data is a TFTChampionData, else none. An army is no champion: Thief's
    // Gloves on the item bench roll nothing, the pair comes when a champion puts them on.
    reg(w, &["TFTChampionSubsystem::GetChampion"], |w, _, a| {
        let champion = |o: &&ObjRef| is_actor(o) && data_of(o).as_obj().is_some_and(|d| w.image.is_a(d.cls, n!("TFTChampionData")));
        arg(a, 0).as_obj().filter(champion).map_or(Value::None, |o| Value::Obj(o.clone()))
    });
    reg(w, &["AbilitySystemBlueprintLibrary::AddGrantedTag"], |_, _, a| {
        let name = T::name_of(&val(&arg(a, 1)));
        if let Some(sp) = spec_of(&arg(a, 0)) {
            if !name.as_str().is_empty() && name.as_str() != "None" && !sp.dynamic_granted.borrow().contains(&name) {
                sp.dynamic_granted.borrow_mut().push(name);
            }
        }
        arg(a, 0)
    });
    reg(w, &["AbilitySystemComponent::RemoveActiveEffectsWithGrantedTags"], |w, c, a| {
        let want = T::names(&val(&arg(a, 0)));
        let Some(s) = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o))) else { return int(0) };
        if want.is_empty() {
            return int(0);
        }
        int(asc::remove_matching(w, &s, -1, &|e: &Rc<Eff>| T::has_any(&asc::all_tags(e), &want, false)))
    });
    let _ = add;
}

/// An army's level: its ability system's Level (the match writes it there), else its units standing on the board (a
/// fight set up alone).
pub fn army_level(army: &ObjRef) -> i64 {
    if let Some(s) = crate::asc::asc_of(army).filter(|s| s.has_attr(n!("Level"))) {
        return s.value(n!("Level")) as i64;
    }
    if let Some(l) = army.props().get(&n!("@level")).cloned() {
        if !l.is_none() {
            return l.i();
        }
    }
    let e = actor(army).unwrap();
    let t = act!(e).team.get();
    act!(e).board().map_or(0, |bd| bd.all_units().iter().filter(|u| !crate::augments::at_off_grid(u) && actor(u).map_or(false, |x| act!(x).team.get() == t && !act!(x).left.get())).count() as i64)
}

/// An actor back in its pool: the engine's destroyed.
pub fn pooled(o: &ObjRef) -> bool {
    actor_ext(o).map_or(false, |e| e.actor().map_or(false, |a| a.destroyed.get()))
}
