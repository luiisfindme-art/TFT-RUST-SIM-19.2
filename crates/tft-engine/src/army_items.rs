//! The army world's item bench and anvils: what a player's army holds off its units, mirrored from the match
//! (tft-match shop.rs Army.item_bench, Army.armory_keys) into the player's army world (charms_match.rs ArmyWorld),
//! and what the world's scripts did to the bench taken back into the match.
//!
//! An item granted to an army lies on its item bench, and the scripts reach those items as the army's own; an anvil
//! is a bench actor of the army. The match's list is the truth and the army world holds a copy, made again at every
//! take: an item that stays on the match's bench keeps its actor, and an anvil keeps its actor the same way.
//!
//! What the world's scripts did since the last take goes back to the match first: an item actor of the copy gone
//! (destroyed or unequipped) takes its item off the match's bench, an item a script put on the army (GrantItem) is
//! put on it after the others (the match keeps its items in the order they came, every grant at the end). The anvils
//! are not taken back (no script of the set removes or makes one: the match's list is theirs); each stands on its own
//! bench spot, in the army's list where it joined. An item keeps its actor when the match moves it (`loose`: from a
//! unit to the bench here, from the bench to a unit in items.rs sync_unit_items): one item actor changes its holder.

use std::rc::Rc;

use crate::asc::{actor_ext, ActorN};
use crate::items::{hold_item, items_of, onto_bench};
use crate::n;
use crate::value::*;
use crate::world::World;

fn alive(o: &ObjRef) -> bool {
    actor_ext(o).map_or(false, |e| !e.actor().unwrap().destroyed.get())
}

fn data_name(o: &ObjRef) -> Option<Name> {
    actor_ext(o).and_then(|e| e.actor().unwrap().data.borrow().as_ref().map(|d| d.name))
}

/// The world's scripts' changes to the army's item bench into `bench` (the match's list, changed in place), then the
/// army's copy of it and of the anvils made again. (items given, items taken away) by the scripts, and the actors
/// made for the items a grant gave (`granted`, the match's list of them, emptied: every bench item without an actor
/// gets one here), to be told as granted by the caller.
pub fn take_bench(w: &World, army: &ObjRef, bench: &mut Vec<Name>, anvils: &[(Name, Option<u32>, usize)], granted: &mut Vec<Name>, loose: &mut Vec<(Name, ObjRef)>) -> (usize, usize, Vec<ObjRef>) {
    let mut mirror: Vec<(Name, Option<ObjRef>)> = army
        .props()
        .get(&n!("@bench_items"))
        .cloned()
        .unwrap_or(Value::None)
        .items()
        .iter()
        .filter_map(|e| {
            let l = e.items();
            Some((l.first()?.name()?, l.get(1).and_then(|v| v.as_obj().cloned())))
        })
        .collect();
    // a script changed an item's data where it lay: the match's entry takes the new name
    for (k, (n, a)) in mirror.iter_mut().enumerate() {
        if let Some(now) = a.as_ref().filter(|a| alive(a)).and_then(data_name).filter(|d| d != n) {
            if let Some(x) = bench.get_mut(k).filter(|x| **x == *n) {
                *x = now;
                *n = now;
            }
        }
    }
    let held: Vec<ObjRef> = items_of(&Value::Obj(army.clone())).into_iter().filter(alive).collect();
    let in_held = |a: &ObjRef| held.iter().any(|h| Rc::ptr_eq(h, a));
    let kept: Vec<(Name, ObjRef)> =
        mirror.iter().filter_map(|(n, a)| a.as_ref().filter(|a| alive(a) && in_held(a)).map(|a| (*n, a.clone()))).collect();
    let gone: Vec<(usize, Name)> =
        mirror.iter().enumerate().filter(|(_, (_, a))| a.as_ref().map_or(false, |a| !alive(a) || !in_held(a))).map(|(k, (n, _))| (k, *n)).collect();
    let new: Vec<ObjRef> =
        held.iter().filter(|h| !mirror.iter().any(|(_, a)| a.as_ref().map_or(false, |a| Rc::ptr_eq(a, h)))).cloned().collect();
    // by its place in the copy, which is the match's list's
    let mut taken = vec![false; bench.len()];
    let mut n_taken = 0;
    for (k, name) in &gone {
        if *k < bench.len() && bench[*k] == *name && !taken[*k] {
            taken[*k] = true;
            n_taken += 1;
            continue;
        }
        if let Some(j) = (0..bench.len()).find(|&i| bench[i] == *name && !taken[i]) {
            taken[j] = true;
            n_taken += 1;
        }
    }
    if n_taken > 0 {
        let mut i = 0;
        bench.retain(|_| {
            let keep = !taken[i];
            i += 1;
            keep
        });
    }
    for h in &new {
        if let Some(d) = data_name(h) {
            bench.push(d);
        }
    }
    // the copy made again: an item that stays keeps its actor, in the match's order
    let mut pool: Vec<(Name, ObjRef)> = kept;
    pool.extend(new.iter().filter_map(|h| data_name(h).map(|d| (d, h.clone()))));
    let mut used = vec![false; pool.len()];
    let mut copy: Vec<(Name, Option<ObjRef>)> = Vec::new();
    let mut told: Vec<ObjRef> = Vec::new();
    // the actors whose item left the match's bench in this step: a new item two of them make was joined by the player
    let mut stays: Vec<Name> = bench.clone();
    let mut left: Vec<usize> = (0..pool.len())
        .filter(|&i| match stays.iter().position(|n| *n == pool[i].0) {
            Some(k) => {
                stays.swap_remove(k);
                false
            }
            None => true,
        })
        .collect();
    let recipes = (!left.is_empty()).then(|| crate::items::recipes(&w.image));
    for name in bench.iter() {
        match (0..pool.len()).find(|&i| !used[i] && pool[i].0 == *name) {
            Some(j) => {
                used[j] = true;
                copy.push((pool[j].0, Some(pool[j].1.clone())));
            }
            None => {
                let moved = loose.iter().position(|(n, _)| n == name).map(|j| loose.remove(j).1);
                if let Some(x) = &moved {
                    onto_bench(w, x, army);
                }
                let joined = || {
                    let r = recipes.as_ref().filter(|_| !granted.contains(name))?;
                    let i = left.iter().position(|&i| {
                        left.iter().any(|&j| i != j && r.combine(pool[i].0, pool[j].0) == Some(*name)) || loose.iter().any(|(y, _)| r.combine(pool[i].0, *y) == Some(*name))
                    })?;
                    let i = left.remove(i);
                    used[i] = true;
                    let other = match left.iter().position(|&j| r.combine(pool[i].0, pool[j].0) == Some(*name)) {
                        Some(j) => {
                            let j = left.remove(j);
                            used[j] = true;
                            pool[j].1.clone()
                        }
                        None => loose.iter().position(|(y, _)| r.combine(pool[i].0, *y) == Some(*name)).map(|j| loose.remove(j).1)?,
                    };
                    crate::items::made_for_bench(w, army, *name, [&pool[i].1, &other])
                };
                let a = moved.or_else(joined).or_else(|| hold_item(w, army, *name));
                // an item a grant gave: its actor is told as granted
                if let (Some(a), Some(g)) = (&a, granted.iter().position(|g| g == name)) {
                    granted.remove(g);
                    told.push(a.clone());
                }
                copy.push((*name, a))
            }
        }
    }
    for (i, (_, a)) in pool.iter().enumerate() {
        if !used[i] {
            // off the match's bench: put on a unit (its sync takes it), or used up
            loose.push((pool[i].0, a.clone()));
        }
    }
    let mine: Vec<ObjRef> = copy.iter().filter_map(|(_, a)| a.clone()).collect();
    let others: Vec<ObjRef> =
        items_of(&Value::Obj(army.clone())).into_iter().filter(|i| alive(i) && !mine.iter().any(|m| Rc::ptr_eq(m, i))).collect();
    army.set(n!("@items"), Value::new_list(mine.iter().chain(others.iter()).map(|i| Value::Obj(i.clone())).collect()));
    army.set(
        n!("@bench_items"),
        Value::new_list(copy.iter().map(|(n, a)| Value::new_list(vec![Value::Str(*n), a.clone().map(Value::Obj).unwrap_or(Value::None)])).collect()),
    );
    take_anvils(w, army, anvils);
    granted.clear(); // a granted item no longer on the bench (used or sold before its actor was made) is not told
    (new.len(), n_taken, told)
}

/// The army's copy of the item bench is the match's: the same items in the same order, each with the data its actor
/// holds, and nothing beside them that a script gave the army. False: the next take_bench has something to do, and an
/// item that lies there works from then on.
pub fn bench_followed(army: &ObjRef, bench: &[Name]) -> bool {
    let copy = army.props().get(&n!("@bench_items")).cloned().unwrap_or(Value::None).items();
    let held = items_of(&Value::Obj(army.clone())).into_iter().filter(alive).count();
    let mut actors = 0;
    copy.len() == bench.len()
        && copy.iter().zip(bench).all(|(e, n)| {
            let l = e.items();
            let actor = l.get(1).and_then(|v| v.as_obj().cloned());
            actors += actor.is_some() as usize;
            l.first().and_then(|v| v.name()) == Some(*n) && actor.is_none_or(|a| alive(&a) && data_name(&a) == Some(*n))
        })
        && held == actors
}

/// The anvils as TFTArmoryKey actors of the army (army props "@anvils"), in the match's order, each with its bench
/// spot ("@spot"; -1 off the grid) and the number of units before it in the army's one list ("@after"):
/// natives_board.rs army_entries.
fn take_anvils(w: &World, army: &ObjRef, anvils: &[(Name, Option<u32>, usize)]) {
    let mut fresh: Vec<ObjRef> = Vec::new();
    let old: Vec<ObjRef> = army.props().get(&n!("@anvils")).cloned().unwrap_or(Value::None).items().iter().filter_map(|v| v.as_obj().cloned()).collect();
    let mut used = vec![false; old.len()];
    let ae = actor_ext(army).unwrap();
    let (key, team) = (ae.actor().unwrap().key, ae.actor().unwrap().team.get());
    let mut out: Vec<Value> = Vec::new();
    // (two of a kind: the one on that spot)
    let spot_of = |s: &Option<u32>| s.map_or(-1, |s| s as i64);
    let stays = |i: usize| anvils.iter().any(|(n, s, _)| data_name(&old[i]) == Some(*n) && old[i].get_n(n!("@spot")).i() == spot_of(s));
    for (name, spot, after) in anvils {
        let is_it = |i: usize| data_name(&old[i]) == Some(*name);
        let there = (0..old.len()).find(|&i| !used[i] && is_it(i) && old[i].get_n(n!("@spot")).i() == spot_of(spot));
        let a = match there.or_else(|| (0..old.len()).find(|&i| !used[i] && is_it(i) && !stays(i))) {
            Some(j) => {
                used[j] = true;
                old[j].clone()
            }
            None => {
                let Some(data) = crate::armory::key_data(w, *name) else { continue };
                let (obj, x) = ActorN::make(w, n!("TFTArmoryKey"), Name::new(&format!("{}@{}", name.as_str(), key.as_str())));
                *x.data.borrow_mut() = Some(data);
                x.team.set(team);
                x.coord.set(None);
                x.left.set(true);
                obj.set_ext(Rc::new(x));
                obj.set(n!("@army"), Value::Obj(army.clone()));
                w.actors.borrow_mut().push(obj.clone());
                fresh.push(obj.clone());
                obj
            }
        };
        a.set(n!("@spot"), Value::Int(spot.map_or(-1, |s| s as i64)));
        a.set(n!("@after"), Value::Int(*after as i64));
        out.push(Value::Obj(a));
    }
    army.set(n!("@anvils"), Value::new_list(out));
    // an anvil is an actor of the army like a unit, and opening it sells it: the army subsystem tells its joining and
    // its leaving. The team size, the traits and the sales count the match's units and none of these. (The copy is
    // whole before the first event: a script may add an anvil in it.)
    use crate::army_events as AE;
    let me = Value::Obj(army.clone());
    for x in old.iter().zip(&used).filter(|(x, used)| !**used && alive(x)).map(|(x, _)| x) {
        x.set(n!("@out_of_army"), Value::Bool(true));
        AE::army_unbinds(w, x);
        AE::broadcast(w, AE::REMOVED_FROM_ARMY, &[me.clone(), Value::Obj(x.clone())]);
        w.refresh_army(army);
        if alive(x) {
            crate::charms_match::end_actor(w, x);
        }
    }
    for x in fresh {
        anvil_joined(w, army, &x);
    }
}

/// The add's events, its location's tag and the army's refresh for an anvil that joined.
fn anvil_joined(w: &World, army: &ObjRef, x: &ObjRef) {
    use crate::army_events as AE;
    let to = if x.get_n(n!("@spot")).i() < 0 { crate::natives_board::OFF_GRID } else { crate::natives_board::BENCH };
    let (me, it) = (Value::Obj(army.clone()), Value::Obj(x.clone()));
    AE::broadcast(w, AE::ADDED_TO_ARMY, &[me.clone(), it.clone()]);
    AE::broadcast(w, AE::LOCATION_CHANGED, &[me, it, Value::Int(0), Value::Int(to)]);
    w.refresh_army(army);
    crate::units::set_army_location(w, x, to);
}

/// AddActor of an anvil a script spawned; the answer: 0 added, 4 a full bench, 3 a location its data bars (the four
/// anvil datas stand on the bench only, charms_armory.rs give_anvil).
pub fn add_anvil(w: &World, army: &ObjRef, x: &ObjRef, location: i64, slot: i64) -> i64 {
    if location != crate::natives_board::BENCH {
        return 3;
    }
    let (Some(shop), Some(name)) = (crate::natives_shop::shop_of_army(w, army), data_name(x)) else { return 1 };
    let Some(spot) = shop.anvil_added(name, slot) else { return 4 };
    let after = crate::natives_board::army_entries(army).map_or(0, |l| l.iter().filter(|e| !e.0.props().contains_key(&n!("@spot"))).count());
    x.set(n!("@army"), Value::Obj(army.clone()));
    x.set(n!("@spot"), Value::Int(spot as i64));
    x.set(n!("@after"), Value::Int(after as i64));
    let mut all = army.props().get(&n!("@anvils")).cloned().unwrap_or(Value::None).items();
    all.push(Value::Obj(x.clone()));
    army.set(n!("@anvils"), Value::new_list(all));
    anvil_joined(w, army, x);
    0
}
