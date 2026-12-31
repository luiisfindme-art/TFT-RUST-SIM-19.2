//! The order in which one overlap query finds several units: the walk of the physics scene's tree over the bodies on
//! the board.
//!
//! What a query finds is handled in the query's order, without a sort; a body found twice is kept at its first place.
//! The walk meets the bodies that have moved out of their leaf since the tree was made first, then the tree itself,
//! from the root, the second child before the first (a stack: the last pushed goes first), a leaf's bodies in their
//! order.
//!
//! The making: more than 5 bodies in a node are split at the mean of their boxes' middles on the axis on which these
//! vary most; those above the mean are the second child, the others the first; none on one side: the node stays a leaf.
//! A body that moves inside its leaf's box stays where it is, one that leaves it goes among the moved.
//!
//! The tree is of the moment it is asked for, made at most once a frame. Inside a leaf, and among the moved, the bodies
//! stand in the board's list order. Each board has a tree of its own.

use std::cell::Cell;
use std::rc::Rc;

use crate::asc::actor_ext;
use crate::fx::HashMap;
use crate::natives_board::{bench_slot_place, BENCH_SLOTS, BOARD_Z};
use crate::value::ObjRef;
use crate::world::{Board, World};

/// A body's box: its lowest and its highest corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub lo: [f64; 3],
    pub hi: [f64; 3],
}

impl Bounds {
    pub fn around(at: [f64; 3], half: [f64; 3]) -> Bounds {
        Bounds { lo: [0, 1, 2].map(|i| at[i] - half[i]), hi: [0, 1, 2].map(|i| at[i] + half[i]) }
    }

    fn middle(&self) -> [f64; 3] {
        [0, 1, 2].map(|i| self.lo[i] + (self.hi[i] - self.lo[i]) * 0.5)
    }

    fn holds(&self, b: &Bounds) -> bool {
        (0..3).all(|i| self.lo[i] <= b.lo[i] && b.hi[i] <= self.hi[i])
    }

    fn with(&self, b: &Bounds) -> Bounds {
        Bounds { lo: [0, 1, 2].map(|i| self.lo[i].min(b.lo[i])), hi: [0, 1, 2].map(|i| self.hi[i].max(b.hi[i])) }
    }
}

/// The most bodies of a leaf that is not split (MaxChildrenInLeaf) and the deepest node that is.
const IN_LEAF: usize = 5;
const DEPTH: usize = 200;

/// Some bodies on their way down, with the running mean and variation of their middles.
#[derive(Default)]
struct Node {
    bodies: Vec<usize>,
    mean: [f64; 3],
    vary: [f64; 3],
}

impl Node {
    fn add(&mut self, i: usize, b: &Bounds) {
        self.bodies.push(i);
        let (n, c) = (self.bodies.len() as f64, b.middle());
        for k in 0..3 {
            let d = c[k] - self.mean[k];
            self.mean[k] += d / n;
            self.vary[k] += d * (c[k] - self.mean[k]);
        }
    }

    /// The axis they vary most on.
    fn axis(&self) -> usize {
        let [x, y, z] = self.vary;
        if x <= y {
            if z < y { 1 } else { 2 }
        } else if x <= z {
            2
        } else {
            0
        }
    }
}

/// The tree, as its walk goes: each body's leaf, the first met first.
pub struct Tree {
    /// of each body: its leaf and its place in it
    at: Vec<(usize, usize)>,
    /// each leaf's box
    leaves: Vec<Bounds>,
}

impl Tree {
    pub fn of(bodies: &[Bounds]) -> Tree {
        let mut root = Node::default();
        bodies.iter().enumerate().for_each(|(i, b)| root.add(i, b));
        let mut t = Tree { at: vec![(0, 0); bodies.len()], leaves: Vec::new() };
        let mut open = vec![(root, 0)];
        while let Some((node, depth)) = open.pop() {
            if node.bodies.len() > IN_LEAF && depth < DEPTH {
                let k = node.axis();
                let mut parts = [Node::default(), Node::default()];
                for &i in &node.bodies {
                    parts[(bodies[i].middle()[k] > node.mean[k]) as usize].add(i, &bodies[i]);
                }
                if parts.iter().all(|p| !p.bodies.is_empty()) {
                    open.extend(parts.into_iter().map(|p| (p, depth + 1))); // (the second, on top, goes first)
                    continue;
                }
            }
            let Some((first, rest)) = node.bodies.split_first() else { continue };
            node.bodies.iter().enumerate().for_each(|(k, &i)| t.at[i] = (t.leaves.len(), k));
            t.leaves.push(rest.iter().fold(bodies[*first], |a, &i| a.with(&bodies[i])));
        }
        t
    }

    /// Where the walk meets body `i`, whose box is `now` by now: (0, ..) among those that moved out of their leaf, else (1 + its leaf, its
    /// place there).
    pub fn met(&self, i: usize, now: &Bounds) -> (usize, usize) {
        let (leaf, place) = self.at[i];
        if self.leaves[leaf].holds(now) { (1 + leaf, place) } else { (0, 0) }
    }
}

/// The half sizes of the bodies on a board: a hex's and a bench slot's drag box, a unit's capsule and its drag capsule
/// 100 above it, the team size's digits.
const HEX: [f64; 3] = [123.552956; 3];
const BENCH: [f64; 3] = [106.8098; 3];
const CAPSULE: [f64; 3] = [55.0, 55.0, 750.0];
const DRAG: [f64; 3] = [91.0, 91.0, 123.2];
const DRAG_UP: f64 = 100.0;
const DIGITS: ([f64; 3], [f64; 3]) = ([1058.46228, 570.0, 34.676553], [166.80002, 667.2, 0.0001]); // from hex (0, 0)
/// An augment prop's capsule stands at 108, its drag capsule at 100.
const PROP_Z: f64 = 108.0;

/// The body a flight's overlap finds: a unit's capsule, an augment prop's.
fn capsule_of(u: &ObjRef, prop: Option<(f64, f64)>) -> Option<Bounds> {
    let e = actor_ext(u)?;
    let a = e.actor()?;
    let (x, y) = prop.unwrap_or(a.pos.get());
    Some(Bounds::around([x, y, if prop.is_some() { PROP_Z } else { BOARD_Z + a.pos_z.get() }], CAPSULE))
}

/// A board's tree (Board::query_tree): the time it was made, the tree, and each capsule's number in it by its actor's address.
pub struct Kept(f64, Tree, HashMap<usize, usize>);

/// How many were made in this world (a count for the tests).
#[derive(Default)]
pub struct Made(pub Cell<u64>);

fn make(w: &World, board: &Rc<Board>) -> Kept {
    let mut bodies: Vec<Bounds> = Vec::with_capacity(140);
    let arena = board.arena.get();
    for (row, col) in (0..w.grid.rows).flat_map(|r| (0..w.grid.cols).map(move |c| (r, c))) {
        let p = w.grid.position_for(arena, (row, col));
        bodies.push(Bounds::around([p.0, p.1, BOARD_Z], HEX));
    }
    for (home, k) in [true, false].into_iter().flat_map(|h| (0..BENCH_SLOTS).map(move |k| (h, k))) {
        bodies.push(Bounds::around(bench_slot_place(w, arena, home, k), BENCH));
    }
    let zero = w.grid.position_for(arena, (0, 0));
    bodies.push(Bounds::around([zero.0 + DIGITS.0[0], zero.1 + DIGITS.0[1], DIGITS.0[2]], DIGITS.1));
    let mut number = HashMap::default();
    let mut two = |u: &ObjRef, capsule: Bounds, drag_z: f64| {
        number.insert(Rc::as_ptr(u) as usize, bodies.len());
        let m = capsule.middle();
        bodies.push(capsule);
        bodies.push(Bounds::around([m[0], m[1], drag_z], DRAG));
    };
    for (at, p) in crate::augments::board_props(w, board) {
        capsule_of(&p, Some(at)).into_iter().for_each(|c| two(&p, c, DRAG_UP));
    }
    for u in board.overlap_candidates(w).iter().filter(|u| crate::natives_tft::collides(u)) {
        capsule_of(u, None).into_iter().for_each(|c| two(u, c, c.middle()[2] + DRAG_UP));
    }
    let made = w.part::<Made>("overlap trees made");
    made.0.set(made.0.get() + 1);
    Kept(w.now.get(), Tree::of(&bodies), number)
}

/// The order in which a query that finds these actors of the board finds them: their positions in `found`.
pub fn order(w: &World, board: &Rc<Board>, found: &[&ObjRef]) -> Vec<usize> {
    let all: Vec<usize> = (0..found.len()).collect();
    if found.len() < 2 {
        return all;
    }
    let mut kept = board.query_tree.borrow_mut();
    if kept.as_ref().is_none_or(|t| t.0 != w.now.get()) {
        *kept = Some(make(w, board));
    }
    let Some(Kept(_, tree, number)) = kept.as_ref() else { return all };
    let props = crate::augments::board_props(w, board);
    let mut ranked: Vec<((usize, usize), usize)> = all
        .into_iter()
        .map(|i| {
            let prop = props.iter().find(|p| Rc::ptr_eq(&p.1, found[i])).map(|p| p.0);
            // (one that came onto the board after the tree was made is among the moved)
            let at = number.get(&(Rc::as_ptr(found[i]) as usize)).zip(capsule_of(found[i], prop)).map_or((0, 0), |(&n, b)| tree.met(n, &b));
            (at, i)
        })
        .collect();
    ranked.sort();
    ranked.into_iter().map(|x| x.1).collect()
}
