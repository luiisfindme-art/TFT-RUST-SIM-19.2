//! The board of a fight: hexes and their distances, how far an attack reaches, which enemy a unit picks for its basic
//! attack, the path it walks.

use crate::fx::HashSet;
use std::path::PathBuf;

pub type Pt = (i32, i32);

pub const INT_MAX: i64 = 0x7fff_ffff;

// ------------------------------------------------------------------ geometry
/// (r + (r & 1)) / 2 with C's truncating division (= ceil(r / 2)).
pub fn half_up(r: i32) -> i32 {
    let mut v = (r & 1) + r;
    if v < 0 {
        v += 1;
    }
    v >> 1
}

pub fn hexdist(a: Pt, b: Pt) -> i32 {
    let (r1, c1) = a;
    let (r2, c2) = b;
    let q1 = c1 - half_up(r1);
    let q2 = c2 - half_up(r2);
    ((r1 - r2).abs() + (q1 - q2).abs() + ((q1 + r1) - (q2 + r2)).abs()) >> 1
}

/// The six neighbours in the order the path search visits them.
pub fn neighbours(coord: Pt) -> [Pt; 6] {
    let (r, c) = coord;
    let mut out = [(0, 0); 6];
    let mut k = 0;
    for dq in -1..=1 {
        for dr in -1..=1 {
            if dq != dr {
                let r2 = r + dr;
                out[k] = (r2, c + dq - half_up(r) + half_up(r2));
                k += 1;
            }
        }
    }
    out
}

/// Position of a board slot relative to its grid.
pub fn slot_position(coord: Pt, slot_size: f64) -> (f64, f64) {
    let (r, c) = coord;
    (r as f64 * slot_size * 3f64.sqrt() / 2.0, c as f64 * slot_size - if r & 1 != 0 { slot_size / 2.0 } else { 0.0 })
}

// ------------------------------------------------------------------ hypot in extended precision
struct Dl {
    hi: f64,
    lo: f64,
}

fn dl_split(x: f64) -> Dl {
    let t = x * 134217729.0; // Veltkamp constant = 2**27 + 1
    let hi = t - (t - x);
    Dl { hi, lo: x - hi }
}

fn dl_mul(x: f64, y: f64) -> Dl {
    // Algorithm 3.5: error-free transformation of a product. Dekker's product gives the same exact error term as a
    // fused multiply-add and needs no fma call.
    dl_mul_dekker(x, y)
}

fn dl_mul_dekker(x: f64, y: f64) -> Dl {
    // Dekker (5.12) and mul12()
    let xx = dl_split(x);
    let yy = dl_split(y);
    let p = xx.hi * yy.hi;
    let q = xx.hi * yy.lo + xx.lo * yy.hi;
    let z = p + q;
    let zz = p - z + q + xx.lo * yy.lo;
    Dl { hi: z, lo: zz }
}

fn dl_fast_sum(a: f64, b: f64) -> Dl {
    let hi = a + b;
    Dl { hi, lo: (a - hi) + b }
}

fn frexp_e(x: f64) -> i32 {
    // the exponent e with x = m * 2**e, 0.5 <= |m| < 1 (x normal and not 0)
    let bits = x.to_bits();
    let e = ((bits >> 52) & 0x7ff) as i32;
    e - 1022
}

/// 2**k exactly, from the bits (what powi(2, k) gives, without a library call): a normal power of two directly,
/// any other as the product of two normal ones (exact: the result is a power of two, or 0 / inf as powi gives).
fn pow2(k: i32) -> f64 {
    let bits = |k: i32| f64::from_bits(((k + 1023) as u64) << 52);
    if (-1022..=1023).contains(&k) {
        bits(k)
    } else {
        let a = (k / 2).clamp(-1022, 1023);
        let b = (k - a).clamp(-1022, 1023);
        bits(a) * bits(b)
    }
}

fn vector_norm(vec: &mut [f64], max: f64, found_nan: bool) -> f64 {
    if max.is_infinite() {
        return max;
    }
    if found_nan {
        return f64::NAN;
    }
    if max == 0.0 || vec.len() <= 1 {
        return max;
    }
    if ((max.to_bits() >> 52) & 0x7ff) == 0 {
        // subnormal: scale up first
        for x in vec.iter_mut() {
            *x /= f64::MIN_POSITIVE;
        }
        return f64::MIN_POSITIVE * vector_norm(vec, max / f64::MIN_POSITIVE, found_nan);
    }
    let max_e = frexp_e(max);
    let scale = pow2(-max_e);
    let (mut csum, mut frac1, mut frac2) = (1.0f64, 0.0f64, 0.0f64);
    for &x0 in vec.iter() {
        let x = x0 * scale;
        let pr = dl_mul(x, x);
        let sm = dl_fast_sum(csum, pr.hi);
        csum = sm.hi;
        frac1 += pr.lo;
        frac2 += sm.lo;
    }
    let mut h = (csum - 1.0 + (frac1 + frac2)).sqrt();
    let pr = dl_mul(-h, h);
    let sm = dl_fast_sum(csum, pr.hi);
    csum = sm.hi;
    frac1 += pr.lo;
    frac2 += sm.lo;
    let x = csum - 1.0 + (frac1 + frac2);
    h += x / (2.0 * h);
    h / scale
}

/// The length of (x, y), summed in extended precision with one correction step.
pub fn py_hypot(x: f64, y: f64) -> f64 {
    let mut v = [x.abs(), y.abs()];
    let found_nan = x.is_nan() || y.is_nan();
    let max = if v[0].is_nan() || v[1].is_nan() { f64::NAN } else { v[0].max(v[1]) };
    if v[0].is_infinite() || v[1].is_infinite() {
        return f64::INFINITY;
    }
    vector_norm(&mut v, max, found_nan)
}

// ------------------------------------------------------------------ the path search (binary heap, min by distance)
struct Heap {
    a: Vec<usize>,
}

impl Heap {
    fn push(&mut self, x: usize, d: &[i64]) {
        // sift up while parent.dist > x.dist
        self.a.push(x);
        let mut i = self.a.len() - 1;
        while i > 0 {
            let p = (i - 1) >> 1;
            if d[self.a[p]] > d[x] {
                self.a[i] = self.a[p];
                i = p;
            } else {
                break;
            }
        }
        self.a[i] = x;
    }

    fn pop(&mut self, d: &[i64]) -> usize {
        // Floyd sift-down then sift-up
        let a = &mut self.a;
        let top = a[0];
        let n = a.len();
        if n > 1 {
            let mut hole = 0usize;
            loop {
                let mut c = 2 * hole + 1;
                if c + 1 < n && !(d[a[c]] <= d[a[c + 1]]) {
                    c += 1;
                }
                a[hole] = a[c];
                hole = c;
                if hole > (n - 2) >> 1 {
                    break;
                }
            }
            let last = n - 1;
            if hole == last {
                a[hole] = top;
            } else {
                a[hole] = a[last];
                a[last] = top;
                let x = a[hole];
                let mut i = hole;
                while i > 0 {
                    let p = (i - 1) >> 1;
                    if d[x] < d[a[p]] {
                        a[i] = a[p];
                        i = p;
                    } else {
                        break;
                    }
                }
                a[i] = x;
            }
        }
        a.pop();
        top
    }
}

/// The search over the grid's slots (index = row * columns + column; the start gets an index of its own when it is off
/// the grid). Returns (goals, dist, options), all by index.
fn search(grid: &BoardData, blocked: &HashSet<Pt>, start: Pt, is_goal: &dyn Fn(Pt) -> bool) -> (Vec<usize>, Vec<i64>, Vec<Vec<usize>>, Vec<Pt>) {
    let n = (grid.rows * grid.cols) as usize;
    let mut coords: Vec<Pt> = grid.slots();
    let on = |c: Pt| c.0 >= 0 && c.0 < grid.rows && c.1 >= 0 && c.1 < grid.cols;
    let s = if on(start) {
        (start.0 * grid.cols + start.1) as usize
    } else {
        coords.push(start);
        n
    };
    let m = coords.len();
    let mut dist = vec![INT_MAX; m];
    let mut options: Vec<Vec<usize>> = vec![Vec::new(); m];
    let mut visited = vec![false; m];
    dist[s] = 0;
    let mut heap = Heap { a: Vec::new() };
    heap.push(s, &dist);
    let mut best = INT_MAX;
    let mut goals = Vec::new();
    while !heap.a.is_empty() {
        let cur = heap.pop(&dist);
        if visited[cur] {
            continue;
        }
        visited[cur] = true;
        if is_goal(coords[cur]) && dist[cur] <= best {
            goals.push(cur);
            best = dist[cur];
        }
        for nb in neighbours(coords[cur]) {
            if !on(nb) || blocked.contains(&nb) {
                continue;
            }
            let ni = (nb.0 * grid.cols + nb.1) as usize;
            if dist[cur] < dist[ni] {
                if dist[cur] + 1 < dist[ni] {
                    options[ni].clear();
                }
                options[ni].push(cur);
                let old = dist[cur];
                dist[ni] = old + 1;
                if old < best {
                    heap.push(ni, &dist);
                }
            }
        }
    }
    let goals: Vec<usize> = goals.into_iter().filter(|g| dist[*g] <= best).collect();
    (goals, dist, options, coords)
}

/// The same search on fixed arrays (no allocation; grids up to 63 slots): the length of the shortest way to a goal,
/// or -1. Exactly what `search` finds, for the callers that want only the distance.
const SMALL: usize = 64;

fn search_distance(grid: &BoardData, blocked: &HashSet<Pt>, start: Pt, is_goal: &dyn Fn(Pt) -> bool) -> Option<i64> {
    let n = (grid.rows * grid.cols) as usize;
    if n + 1 > SMALL {
        return None;
    }
    let on = |c: Pt| c.0 >= 0 && c.0 < grid.rows && c.1 >= 0 && c.1 < grid.cols;
    let cols = grid.cols;
    let s = if on(start) { (start.0 * cols + start.1) as usize } else { n };
    let coord = |i: usize| if i < n { ((i as i32) / cols, (i as i32) % cols) } else { start };
    let mut dist = [INT_MAX; SMALL];
    let mut visited = [false; SMALL];
    HEAP.with(|h| {
        let mut heap = h.borrow_mut();
        heap.a.clear();
        dist[s] = 0;
        heap.push(s, &dist);
        let mut best = INT_MAX;
        let mut goals = [0usize; SMALL];
        let mut ng = 0usize;
        while !heap.a.is_empty() {
            let cur = heap.pop(&dist);
            if visited[cur] {
                continue;
            }
            visited[cur] = true;
            let cc = coord(cur);
            if is_goal(cc) && dist[cur] <= best {
                goals[ng] = cur;
                ng += 1;
                best = dist[cur];
            }
            for nb in neighbours(cc) {
                if !on(nb) || blocked.contains(&nb) {
                    continue;
                }
                let ni = (nb.0 * cols + nb.1) as usize;
                if dist[cur] < dist[ni] {
                    let old = dist[cur];
                    dist[ni] = old + 1;
                    if old < best {
                        heap.push(ni, &dist);
                    }
                }
            }
        }
        // as `search`: the goals still within the best distance, the first of them
        Some(goals[..ng].iter().find(|&&g| dist[g] <= best).map_or(-1, |&g| dist[g]))
    })
}

thread_local! {
    static HEAP: std::cell::RefCell<Heap> = const { std::cell::RefCell::new(Heap { a: Vec::new() }) };
}

/// find_path on fixed arrays (no allocation but the answer; grids up to 63 slots, at most six ways into a slot):
/// exactly what `search` + `first_steps` give. None when the board is too big for the arrays.
fn find_path_small(grid: &BoardData, blocked: &HashSet<Pt>, start: Pt, is_goal: &dyn Fn(Pt) -> bool) -> Option<(i64, Vec<Pt>)> {
    let n = (grid.rows * grid.cols) as usize;
    if n + 1 > SMALL {
        return None;
    }
    let on = |c: Pt| c.0 >= 0 && c.0 < grid.rows && c.1 >= 0 && c.1 < grid.cols;
    let cols = grid.cols;
    let s = if on(start) { (start.0 * cols + start.1) as usize } else { n };
    let coord = |i: usize| if i < n { ((i as i32) / cols, (i as i32) % cols) } else { start };
    let mut dist = [INT_MAX; SMALL];
    let mut visited = [false; SMALL];
    let mut opts = [[0u8; 6]; SMALL];
    let mut optn = [0u8; SMALL];
    let mut goals = [0usize; SMALL];
    let mut ng = 0usize;
    let mut best = INT_MAX;
    let ok = HEAP.with(|h| {
        let mut heap = h.borrow_mut();
        heap.a.clear();
        dist[s] = 0;
        heap.push(s, &dist);
        while !heap.a.is_empty() {
            let cur = heap.pop(&dist);
            if visited[cur] {
                continue;
            }
            visited[cur] = true;
            let cc = coord(cur);
            if is_goal(cc) && dist[cur] <= best {
                goals[ng] = cur;
                ng += 1;
                best = dist[cur];
            }
            for nb in neighbours(cc) {
                if !on(nb) || blocked.contains(&nb) {
                    continue;
                }
                let ni = (nb.0 * cols + nb.1) as usize;
                if dist[cur] < dist[ni] {
                    if dist[cur] + 1 < dist[ni] {
                        optn[ni] = 0;
                    }
                    if optn[ni] as usize >= 6 {
                        return false;
                    }
                    opts[ni][optn[ni] as usize] = cur as u8;
                    optn[ni] += 1;
                    let old = dist[cur];
                    dist[ni] = old + 1;
                    if old < best {
                        heap.push(ni, &dist);
                    }
                }
            }
        }
        true
    });
    if !ok {
        return None;
    }
    let mut kept = [0usize; SMALL];
    let mut nk = 0usize;
    for &g in &goals[..ng] {
        if dist[g] <= best {
            kept[nk] = g;
            nk += 1;
        }
    }
    if nk == 0 {
        return Some((-1, Vec::new()));
    }
    fn walk(start: usize, cur: Option<usize>, lst: &[usize], opts: &[[u8; 6]; SMALL], optn: &[u8; SMALL], out: &mut Vec<usize>) {
        for &x in lst {
            if cur.is_some() && x == start {
                out.push(cur.unwrap());
            } else {
                let mut next = [0usize; 6];
                let k = optn[x] as usize;
                for (i, o) in opts[x][..k].iter().enumerate() {
                    next[i] = *o as usize;
                }
                walk(start, Some(x), &next[..k], opts, optn, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(s, None, &kept[..nk], &opts, &optn, &mut out);
    Some((dist[kept[0]], out.into_iter().map(coord).collect()))
}

/// The distance part of find_path alone: -1 when no free slot near enough the target can be reached.
pub fn path_distance(grid: &BoardData, blocked: &HashSet<Pt>, start: Pt, target: Pt, radius: f64) -> i64 {
    let _g = crate::prof::enter(crate::n!("board: path_distance"));
    let tp = grid.position(target);
    let goal = |c: Pt| {
        let p = grid.position(c);
        py_hypot(p.0 - tp.0, p.1 - tp.1) <= radius
    };
    match search_distance(grid, blocked, start, &goal) {
        Some(d) => d,
        None => find_path(grid, blocked, start, target, radius).0,
    }
}

/// Walk back from the goals through every equal-length predecessor; collect the slot entered from the start (depth
/// first, in the order the lists hold them).
fn first_steps(start: usize, cur: Option<usize>, lst: &[usize], options: &[Vec<usize>], out: &mut Vec<usize>) {
    for &x in lst {
        if cur.is_some() && x == start {
            out.push(cur.unwrap());
        } else {
            first_steps(start, Some(x), &options[x], options, out);
        }
    }
}

/// (distance, [first steps]) to the nearest free slot whose 2-D distance to the target slot is <= radius.
pub fn find_path(grid: &BoardData, blocked: &HashSet<Pt>, start: Pt, target: Pt, radius: f64) -> (i64, Vec<Pt>) {
    let _g = crate::prof::enter(crate::n!("board: find_path"));
    let tp = grid.position(target);
    let goal = |c: Pt| {
        let p = grid.position(c);
        py_hypot(p.0 - tp.0, p.1 - tp.1) <= radius
    };
    if let Some(got) = find_path_small(grid, blocked, start, &goal) {
        return got;
    }
    let (goals, dist, options, coords) = search(grid, blocked, start, &goal);
    if goals.is_empty() {
        return (-1, Vec::new());
    }
    let s = coords.iter().position(|c| *c == start).unwrap();
    let mut out = Vec::new();
    first_steps(s, None, &goals, &options, &mut out);
    (dist[goals[0]], out.into_iter().map(|i| coords[i]).collect())
}

/// SlotSize * (AttackRange + buffers[min(floor(AttackRange + 0.5), len) - 1]); 0 if range <= 0.
pub fn range_world(attack_range: f64, slot_size: f64, buffers: &[f64]) -> f64 {
    // every number is a float
    let mut r = attack_range as f32;
    if r > 0.0 && !buffers.is_empty() {
        let i = ((r + 0.5).floor() as i64).min(buffers.len() as i64);
        // below half a hex the index is -1 (no unit has such a range): the last
        let k = if i - 1 < 0 { (buffers.len() as i64 + i - 1) as usize } else { (i - 1) as usize };
        r += buffers[k] as f32;
    }
    (slot_size as f32 * r) as f64
}

/// A unit's forward as the target rule uses it: `f`, the X axis of its rotation (rotation.rs), normalised with 1 / sqrt
/// when its square is above 1e-8.
pub fn game_forward(f: [f64; 3]) -> [f64; 3] {
    let [x, y, z] = f;
    let ss = x * x + y * y + z * z;
    if ss > 1e-8 {
        let inv = 1.0 / ss.sqrt();
        [x * inv, y * inv, z * inv]
    } else {
        [x, y, z]
    }
}

// ------------------------------------------------------------------ the basic-attack target rule
#[derive(Clone, Debug)]
pub struct Record {
    pub actor: usize,
    pub pd: i64,
    pub hd: i32,
    pub d3: f64,
    pub facing: f64,
    pub threat: f64,
    /// Combat.Status.UntargetableByEnemies
    pub untarget: bool,
    /// Combat.Status.DeprioritizedForAttacks
    pub deprior: bool,
    pub existing: bool,
    pub id: f64,
    pub coord: Pt,
}

/// The main comparison: +1 keeps a, -1 takes b.
pub fn compare_main(a: Option<&Record>, b: Option<&Record>) -> i32 {
    let Some(a) = a else { return -1 };
    let Some(b) = b else { return 1 };
    // the untargetable flag is the first key, then the deprioritized one: an untargetable enemy stays a candidate,
    // ranked after every targetable one
    if a.untarget != b.untarget {
        return if !a.untarget { 1 } else { -1 };
    }
    if a.deprior != b.deprior {
        return if !a.deprior { 1 } else { -1 };
    }
    if a.pd != b.pd {
        return if a.pd < b.pd { 1 } else { -1 };
    }
    if a.hd != b.hd {
        return if a.hd < b.hd { 1 } else { -1 };
    }
    if (a.d3 - b.d3).abs() > 10.0 {
        return if a.d3 < b.d3 { 1 } else { -1 };
    }
    if (a.threat - b.threat).abs() > 1e-8 {
        return if b.threat < a.threat { 1 } else { -1 };
    }
    if a.facing > 0.0 && b.facing < 0.0 {
        return 1;
    }
    if a.facing < 0.0 && b.facing > 0.0 {
        return -1;
    }
    if a.existing {
        return 1;
    }
    if b.existing {
        return -1;
    }
    if b.id < a.id {
        1
    } else {
        -1
    }
}

/// The comparison with a neighbour: the same keys, but threat and facing before the 3-D distance.
pub fn compare_neighbour(a: Option<&Record>, b: Option<&Record>) -> i32 {
    let Some(a) = a else { return -1 };
    let Some(b) = b else { return 1 };
    // the untargetable flag is the first key, then the deprioritized one: an untargetable enemy stays a candidate,
    // ranked after every targetable one
    if a.untarget != b.untarget {
        return if !a.untarget { 1 } else { -1 };
    }
    if a.deprior != b.deprior {
        return if !a.deprior { 1 } else { -1 };
    }
    if a.pd != b.pd {
        return if a.pd < b.pd { 1 } else { -1 };
    }
    if a.hd != b.hd {
        return if a.hd < b.hd { 1 } else { -1 };
    }
    if (a.threat - b.threat).abs() > 1e-8 {
        return if b.threat < a.threat { 1 } else { -1 };
    }
    if a.facing > 0.0 && b.facing < 0.0 {
        return 1;
    }
    if a.facing < 0.0 && b.facing > 0.0 {
        return -1;
    }
    if (a.d3 - b.d3).abs() > 10.0 {
        return if a.d3 < b.d3 { 1 } else { -1 };
    }
    if a.existing {
        return 1;
    }
    if b.existing {
        return -1;
    }
    if b.id < a.id {
        1
    } else {
        -1
    }
}

pub struct Src {
    pub range: f64,
    /// the slot it stands on; off its slot the slot it held last (none: both distances are 0)
    pub coord: Option<Pt>,
    /// it stands on a live slot. Off it no path is searched: the path length is the hex distance and no candidate is
    /// dropped for a blocked way
    pub on_slot: bool,
    pub loc: [f64; 3],
    pub forward: [f64; 3],
}

pub struct Cand {
    pub coord: Option<Pt>,
    pub loc: [f64; 3],
    pub threat: f64,
    pub untarget: bool,
    pub deprior: bool,
    pub id: f64,
    /// who it is (the caller's own number for it)
    pub key: usize,
}

thread_local! {
    /// When Some, choose_target appends every compare it makes: (site 1 main / 2 neighbour, result, best, candidate).
    pub static COMPARES: std::cell::RefCell<Option<Vec<(u8, i32, Option<Record>, Record)>>> = const { std::cell::RefCell::new(None) };
}

fn note_compare(site: u8, result: i32, best: Option<&Record>, cand: &Record) {
    COMPARES.with(|c| {
        if let Some(v) = c.borrow_mut().as_mut() {
            v.push((site, result, best.cloned(), cand.clone()));
        }
    });
}

/// One candidate's record at a search radius (None when it has no hex or no path within the radius). This rule never
/// marks a candidate as "existing".
pub fn cand_record(src: &Src, fwd: &[f64; 3], c: &Cand, grid: &BoardData, blocked: &HashSet<Pt>, rad: f64) -> Option<Record> {
    let coord = c.coord?;
    let hd = src.coord.map_or(0, |s| hexdist(s, coord));
    let pd = match src.coord {
        Some(s) if src.on_slot => path_distance(grid, blocked, s, coord, rad),
        _ => hd as i64,
    };
    if pd < 0 {
        return None;
    }
    let dx = [c.loc[0] - src.loc[0], c.loc[1] - src.loc[1], c.loc[2] - src.loc[2]];
    // the distance and the facing key are kept as 32-bit floats, their sums taken in this order of terms; the forward
    // is the source's, normalised (fwd = game_forward(src.forward))
    let f = fwd;
    Some(Record {
        actor: c.key,
        pd,
        hd,
        d3: ((dx[1] * dx[1] + dx[0] * dx[0]) + dx[2] * dx[2]).sqrt() as f32 as f64,
        facing: ((dx[2] * f[2] + dx[1] * f[1]) + dx[0] * f[0]) as f32 as f64,
        threat: c.threat,
        untarget: c.untarget,
        deprior: c.deprior,
        existing: false,
        id: c.id,
        coord,
    })
}

/// The first key on which compare_main (neighbour false) or compare_neighbour (true) decides between two records.
pub fn deciding_key(a: &Record, b: &Record, neighbour: bool) -> &'static str {
    if a.untarget != b.untarget {
        return "untargetable";
    }
    if a.deprior != b.deprior {
        return "deprioritized";
    }
    if a.pd != b.pd {
        return "path distance";
    }
    if a.hd != b.hd {
        return "hex distance";
    }
    let d3 = (a.d3 - b.d3).abs() > 10.0;
    let threat = (a.threat - b.threat).abs() > 1e-8;
    let facing = (a.facing > 0.0 && b.facing < 0.0) || (a.facing < 0.0 && b.facing > 0.0);
    let keys: [(&'static str, bool); 3] = if neighbour { [("threat", threat), ("facing", facing), ("3-D distance", d3)] } else { [("3-D distance", d3), ("threat", threat), ("facing", facing)] };
    for (k, on) in keys {
        if on {
            return k;
        }
    }
    if a.existing || b.existing {
        return "existing";
    }
    "actor id"
}

/// The search radius the rule starts at (the attack range's reach, at most the board's span) and the span.
pub fn search_radii(src: &Src, grid: &BoardData) -> (f64, f64) {
    let maxr = grid.slot_size * hexdist((0, 0), (grid.rows, grid.cols)) as f64;
    (range_world(src.range, grid.slot_size, &grid.buffers).min(maxr), maxr)
}

/// The basic attack's target: the chosen candidate's key or None, and the radius used. The search radius grows by a hex
/// until a candidate is found; then the best one's neighbours are compared once more. The step that keeps the current
/// target is not in here.
pub fn choose_target(src: &Src, cands: &[Cand], grid: &BoardData, blocked: &HashSet<Pt>) -> (Option<usize>, f64) {
    let _g = crate::prof::enter(crate::n!("board: choose_target"));
    let (mut radius, maxr) = search_radii(src, grid);
    let fwd = game_forward(src.forward);
    let record = |c: &Cand, rad: f64| cand_record(src, &fwd, c, grid, blocked, rad);
    let mut best: Option<Record> = None;
    while radius <= maxr {
        for c in cands {
            let Some(r) = record(c, radius) else { continue };
            let res = compare_main(best.as_ref(), Some(&r));
            note_compare(1, res, best.as_ref(), &r);
            if res < 0 {
                best = Some(r);
            }
        }
        if best.is_some() {
            break;
        }
        radius += grid.slot_size;
    }
    if crate::env_once!("FC_TCMP").is_some() {
        eprintln!("TCMP src at {:?} fwd {:?} radius {}", src.loc, fwd, radius);
        for c in cands {
            if let Some(r) = record(c, radius) {
                eprintln!("TCMP   #{} pd {} hd {} d3 {:?} facing {:?} threat {:?} untarget {:?} deprior {:?} id {:?} loc {:?}", r.actor, r.pd, r.hd, r.d3, r.facing, r.threat, r.untarget, r.deprior, r.id, c.loc);
            }
        }
        eprintln!("TCMP best {:?}", best.as_ref().map(|b| b.actor));
    }
    let Some(best) = best else { return (None, radius) };
    let mut chosen = best.clone();
    for c in cands {
        if c.key == best.actor {
            continue;
        }
        if let Some(r) = record(c, radius) {
            if hexdist(best.coord, r.coord) == 1 {
                let res = compare_neighbour(Some(&best), Some(&r));
                note_compare(2, res, Some(&best), &r);
                if res < 0 {
                    chosen = r;
                    break;
                }
            }
        }
    }
    (Some(chosen.actor), radius)
}

// ------------------------------------------------------------------ the board of one fight
/// The numbers of the board (the data folder's board_set19.json).
#[derive(Clone, Debug)]
pub struct BoardData {
    pub rows: i32,
    pub cols: i32,
    pub slot_size: f64,
    pub buffers: Vec<f64>,
    pub move_speed: f64,
    /// Each arena's board slots by their world X, Y in index order (board_set19.json arenas.board_slots). They carry
    /// the rounding of world coordinates, which decides comparisons at an exact distance: 2 hexes are 428, and 1x4 ->
    /// 3x5 is a hair above it on the formula and a hair below it on these places.
    pub arena_slots: Vec<Vec<(f64, f64)>>,
    /// the arenas at their world coordinates rather than each shifted to (0, 0)
    pub world_frame: std::cell::Cell<bool>,
    /// The arena the fight is on (1..8, its host's player number; 0: the formula).
    pub arena: std::cell::Cell<usize>,
}

pub fn default_board_path() -> PathBuf {
    tft_match::data_file("board")
}

impl BoardData {
    pub fn load_default() -> BoardData {
        BoardData::load(&default_board_path())
    }

    pub fn load(path: &std::path::Path) -> BoardData {
        let d: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).expect("board data")).unwrap();
        let num = |x: &serde_json::Value| x.as_f64().unwrap_or(0.0);
        BoardData {
            rows: num(&d["board"]["GridRows"]["value"]) as i32,
            cols: num(&d["board"]["GridCols"]["value"]) as i32,
            slot_size: num(&d["board"]["SlotSize"]["value"]),
            buffers: d["attack_range"]["AttackRangeHexBufferPerRange"]["value"].as_array().unwrap().iter().map(num).collect(),
            move_speed: num(&d["movement"]["MoveSpeed"]["value"]),
            arena_slots: (1..=8)
                .map(|a| {
                    let l: Vec<(f64, f64)> = d["arenas"]["board_slots"][a.to_string()]
                        .as_array()
                        .map(|v| v.iter().map(|p| (num(&p[0]), num(&p[1]))).collect())
                        .unwrap_or_default();
                    // the arena's hexes at their places in the world (arena n's hex (0, 0) at (39377.56 + 40000 (n -
                    // 1), -578.98)). A script can use the zero vector, the world origin, as a place (K'Sante's first
                    // cast runs from a zero CasterPreDashLocation to 40 short of his target), so with the hexes shifted
                    // to (0, 0) its line would run another way (world_frame)
                    l
                })
                .collect(),
            arena: std::cell::Cell::new(0),
            world_frame: std::cell::Cell::new(false),
        }
    }

    /// Every hex in the order of the grid's list (index = row * columns + column).
    pub fn slots(&self) -> Vec<Pt> {
        (0..self.rows).flat_map(|r| (0..self.cols).map(move |c| (r, c))).collect()
    }

    /// Where a visiting army's unit stands on the host's board.
    pub fn mirror(&self, coord: Pt) -> Pt {
        (self.rows - 1 - coord.0, self.cols - 1 - coord.1)
    }

    pub fn position(&self, coord: Pt) -> (f64, f64) {
        self.position_for(self.arena.get(), coord)
    }

    pub fn position_for(&self, arena: usize, coord: Pt) -> (f64, f64) {
        if arena >= 1 && coord.0 >= 0 && coord.0 < self.rows && coord.1 >= 0 && coord.1 < self.cols {
            if let Some(l) = self.arena_slots.get(arena - 1) {
                if let Some(p) = l.get((coord.0 * self.cols + coord.1) as usize) {
                    if self.world_frame.get() {
                        return *p;
                    }
                    let o = l.first().copied().unwrap_or((0.0, 0.0));
                    return (p.0 - o.0, p.1 - o.1);
                }
            }
        }
        slot_position(coord, self.slot_size)
    }

    /// How far an attack of that range reaches, in cm.
    pub fn reach(&self, attack_range: f64) -> f64 {
        range_world(attack_range, self.slot_size, &self.buffers)
    }

    /// The distance on the ground between the two places (a root of doubles, taken as a float) is below the reach, a
    /// float (strictly).
    pub fn in_reach(&self, a: (f64, f64), b: (f64, f64), attack_range: f64) -> bool {
        let (dx, dy) = (a.0 - b.0, a.1 - b.1);
        ((dx * dx + dy * dy).sqrt() as f32) < self.reach(attack_range) as f32
    }
}
