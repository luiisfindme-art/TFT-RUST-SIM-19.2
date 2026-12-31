//! Who stands before whom in the movement list, for a fight whose order is given from outside.
//!
//! A mover keeps the slot it took at its join until it goes (World::move_slots), and the walk takes the slots from first to last.
//! So two movers' order in one frame is their order for as long as both stand in the list, and what holds between A and B and
//! between B and C holds between A and C, whenever each was seen. A whole copy of the list says all of it; where there is none,
//! or it is cut short, the rows a walk leaves still say it for every pair that arrives in one frame.

use std::collections::{HashMap, HashSet};

use crate::value::Name;

/// A mover: a flight, by its actor's id and the number of that actor's life, or a unit.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Mover {
    Flight(u64, usize),
    Unit(Name),
    /// an actor the pool gave out again in the fight, by the number of that life: it has left the list in between and joined it
    /// anew (ToldOrder::unit)
    Again(Name, usize),
}

#[derive(Default)]
pub struct ToldOrder {
    /// by name, the frames of the fight a unit's actor was given out in, on whichever board
    lives: HashMap<Name, Vec<i64>>,
    /// by id, the frames its actor was given out in
    given_out: HashMap<u64, Vec<i64>>,
    nodes: HashMap<Mover, usize>,
    /// by node, a bit for each node before it, and for each after it
    before: Vec<Vec<u64>>,
    after: Vec<Vec<u64>>,
    /// orders told that others told before gainsay
    pub gainsaid: usize,
}

fn has(bits: &[u64], i: usize) -> bool {
    bits.get(i / 64).is_some_and(|w| w >> (i % 64) & 1 == 1)
}

fn put(bits: &mut Vec<u64>, i: usize) {
    if bits.len() <= i / 64 {
        bits.resize(i / 64 + 1, 0);
    }
    bits[i / 64] |= 1 << (i % 64);
}

fn join(bits: &mut Vec<u64>, more: &[u64]) {
    if bits.len() < more.len() {
        bits.resize(more.len(), 0);
    }
    bits.iter_mut().zip(more).for_each(|(a, b)| *a |= b);
}

fn members(bits: &[u64]) -> Vec<usize> {
    (0..bits.len() * 64).filter(|i| has(bits, *i)).collect()
}

impl ToldOrder {
    /// `given_out`: each id with the frames a flight was spawned under it, on whichever board.
    pub fn new(given_out: impl Iterator<Item = (u64, i64)>) -> ToldOrder {
        let mut o = ToldOrder::default();
        for (id, f) in given_out {
            o.given_out.entry(id).or_default().push(f);
        }
        o.given_out.values_mut().for_each(|l| l.sort());
        o
    }

    /// `lives`: each unit's name with the frames of the fight its actor was given out in.
    pub fn with_lives(mut self, lives: impl Iterator<Item = (Name, i64)>) -> ToldOrder {
        for (k, f) in lives {
            self.lives.entry(k).or_default().push(f);
        }
        self
    }

    /// The unit of this name in this frame: one name is several units one after the other, on several boards.
    pub fn unit(&self, k: Name, frame: i64) -> Mover {
        match self.lives.get(&k).map_or(0, |l| l.iter().filter(|f| **f <= frame).count()) {
            0 => Mover::Unit(k),
            n => Mover::Again(k, n),
        }
    }

    /// The flight of this id in this frame.
    pub fn flight(&self, id: u64, frame: i64) -> Mover {
        Mover::Flight(id, self.given_out.get(&id).map_or(0, |l| l.partition_point(|f| *f <= frame)))
    }

    /// Was it spawned in this frame or the one before? (Its first step is no part of the walk.)
    pub fn is_new(&self, id: u64, frame: i64) -> bool {
        self.given_out.get(&id).is_some_and(|l| l.iter().any(|f| *f == frame || *f + 1 == frame))
    }

    fn node(&mut self, m: Mover) -> usize {
        let next = self.nodes.len();
        *self.nodes.entry(m).or_insert_with(|| {
            self.before.push(Vec::new());
            self.after.push(Vec::new());
            next
        })
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Movers told in this order in one walk.
    pub fn tell(&mut self, line: &[Mover]) {
        for p in line.windows(2).filter(|p| p[0] != p[1]) {
            let (a, b) = (self.node(p[0]), self.node(p[1]));
            if has(&self.before[b], a) {
                continue;
            }
            if has(&self.before[a], b) {
                self.gainsaid += 1;
                continue;
            }
            let (mut early, mut late) = (self.before[a].clone(), self.after[b].clone());
            put(&mut early, a);
            put(&mut late, b);
            for x in members(&late) {
                join(&mut self.before[x], &early);
            }
            for x in members(&early) {
                join(&mut self.after[x], &late);
            }
        }
    }

    pub fn names(&self, m: Mover) -> bool {
        self.nodes.contains_key(&m)
    }

    /// Does the first stand before the second?
    pub fn precedes(&self, a: Mover, b: Mover) -> bool {
        matches!((self.nodes.get(&a), self.nodes.get(&b)), (Some(a), Some(b)) if has(&self.before[*b], *a))
    }

    /// Whole copies of the list, one after the other, each as its frame ends. A mover missing from one has left the list: whoever
    /// stands under its name later is another (an actor given to another board's flight), and is passed over.
    pub fn tell_lists(&mut self, lists: impl Iterator<Item = Vec<Mover>>) {
        let (mut here, mut gone): (HashSet<Mover>, HashSet<Mover>) = Default::default();
        for list in lists {
            let now: HashSet<Mover> = list.iter().copied().collect();
            gone.extend(here.difference(&now));
            let line: Vec<Mover> = list.into_iter().filter(|m| !gone.contains(m)).collect();
            self.tell(&line);
            here = now;
        }
    }

    /// `list` in an order that gainsays nothing told, by how sure the places in it are (`sure`): one that stands before another
    /// told to stand before it goes behind that one, unless its own place is the surer of the two: then the other goes before it.
    pub fn arrange<T>(&self, list: Vec<T>, mover: impl Fn(&T) -> Option<Mover>, sure: impl Fn(&T) -> u8) -> Vec<T> {
        let first = |x: &T, y: &T| matches!((mover(x), mover(y)), (Some(a), Some(b)) if self.precedes(a, b));
        let mut out: Vec<T> = Vec::with_capacity(list.len());
        // (from the last to the first, so that all who stand behind are in `out` when one is placed; `out` is the end of the list)
        for x in list.into_iter().rev() {
            let behind = out.iter().rposition(|y| sure(y) >= sure(&x) && first(y, &x));
            out.insert(behind.map_or(0, |i| i + 1), x);
        }
        let mut at = 0;
        while at < out.len() {
            for i in at + 1..out.len() {
                if sure(&out[i]) < sure(&out[at]) && first(&out[i], &out[at]) {
                    out[at..=i].rotate_right(1);
                    at += 1;
                }
            }
            at += 1;
        }
        out
    }
}

/// The waits for a later time of the combat (WaitOnTimePassedInPhase) and what is seen as they end: all that end at one time end
/// in one walk of the switched-on ability systems, and the effects their abilities give there stand in its order.
#[derive(Default)]
pub struct WaitsTold {
    /// by the fight's time, who gives which effect before the frame's combat update, in order
    pub rows: Vec<(f64, Vec<(Name, Name)>)>,
    /// who waits, for which time, in which ability
    pub waits: Vec<(Name, f64, Name)>,
}

impl WaitsTold {
    /// Those of a row whose wait ends in it, in its order. `gives`: does the ability name the effect?
    pub fn line(&self, row: usize, gives: impl Fn(Name, Name) -> bool) -> Vec<Mover> {
        let (t, givers) = &self.rows[row];
        let mut line: Vec<Mover> = Vec::new();
        for &(u, e) in givers {
            let over = self.waits.iter().any(|&(k, at, ab)| k == u && (t - at).abs() < 0.1 && gives(ab, e));
            if over && !line.contains(&Mover::Unit(u)) {
                line.push(Mover::Unit(u));
            }
        }
        line
    }
}

/// Those of the set that the order names take the places they have among themselves in that order; the others keep theirs.
pub fn arrange_places<T>(places: &mut [Option<T>], told: &ToldOrder, mover: impl Fn(&T) -> Option<Mover>) {
    let who = |k: &Option<T>| k.as_ref().and_then(&mover);
    let at: Vec<usize> = (0..places.len()).filter(|&i| who(&places[i]).is_some_and(|m| told.names(m))).collect();
    let named: Vec<Option<T>> = at.iter().map(|&i| places[i].take()).collect();
    for (i, k) in at.into_iter().zip(told.arrange(named, who, |_| 0)) {
        places[i] = k;
    }
}

/// A walk's row: a flight's id, the actor it touched, '+' met, '-' left; '*' its arrival (no actor); '@' the turn of a unit by
/// the move it asked after its own arrival (id 0). And where the flight stood as it was told: 'o' at its old place, which it
/// leaves in this walk, 'n' at its new one, 's' at the one it keeps; '?' not known.
pub type Row = (u64, Name, char, char);

/// Whose turn came first, a flight's (true) or the actor's it touched, where the actor's own place as it was told says it: `at`,
/// where the flight stood (Row's last), `stood`, where the actor did, and the ends of the frames two before, one before, this one
/// and the next. A flight still at its old place touched him at his new one: his turn is over, its own is to come. A flight at
/// its new place touched him at his old one: its turn came first, but that is sure of one in a steady walk alone (the same step
/// in the frame before or after), whom nobody's turn but his own moves on.
pub fn by_place(at: char, stood: [f64; 2], ends: [Option<[f64; 2]>; 4]) -> Option<bool> {
    let [before, was, is, next] = ends;
    let (was, is) = (was?, is?);
    let near = |a: [f64; 2], b: [f64; 2], by: f64| (a[0] - b[0]).abs() < by && (a[1] - b[1]).abs() < by;
    let step = |a: [f64; 2], b: [f64; 2]| [b[0] - a[0], b[1] - a[1]];
    let own = step(was, is);
    if near(was, is, 1e-3) {
        return None;
    }
    let as_ever = |s: Option<[f64; 2]>| s.is_some_and(|s| near(s, own, 0.02));
    let steady = own[0].hypot(own[1]) > 1.0 && (as_ever(before.map(|b| step(b, was))) || as_ever(next.map(|n| step(is, n))));
    match at {
        'o' if near(stood, is, 1e-3) => Some(false),
        'n' if near(stood, was, 1e-3) && steady => Some(true),
        _ => None,
    }
}

/// What a frame's rows may show of whose turn came when.
#[derive(Clone, Debug, PartialEq)]
pub enum Turn {
    /// a flight that arrived: its own
    Arrived(u64),
    /// a flight that began to overlap these at its new place: its own, unless each of them moved onto it afterwards, which is
    /// rare. So it is told too, but only after all that is sure
    Met(u64, Vec<Name>),
    /// a unit's own
    Unit(Name),
    /// a flight touched at its old place: its turn is still to come
    Ahead(u64),
    /// a flight touched at its new place: its turn is over
    Behind(u64),
}

/// The turns a frame's rows may show, in their order. A unit's turn is not to be had from who touches it at a flight's old place:
/// it is moved in others' turns too, by what an arrival's script does.
pub fn turns(rows: &[Row]) -> Vec<Turn> {
    let mut out = Vec::new();
    for run in rows.chunk_by(|a, b| a.0 == b.0 && a.0 != 0) {
        let id = run[0].0;
        if run[0].2 == '@' {
            out.push(Turn::Unit(run[0].1));
        } else if run.iter().any(|r| r.2 == '*') {
            out.push(Turn::Arrived(id));
        } else {
            out.extend(run.iter().any(|r| r.3 == 'o').then_some(Turn::Ahead(id)));
            let begun: Vec<Name> = run.iter().filter(|r| (r.2, r.3) == ('+', 'n')).map(|r| r.1).collect();
            if !begun.is_empty() {
                out.push(Turn::Met(id, begun));
            }
            out.extend(run.iter().any(|r| r.3 == 'n').then_some(Turn::Behind(id)));
        }
    }
    out
}

/// Who stood before whom, two by two, by a frame's turns: `whose` turn it was then (None: not sure), and which mover a flight is
/// (None: not to be told). Whose turn is over stands before the one whose turn it is, and before those whose turn is to come.
pub fn orders(turns: &[Turn], whose: impl Fn(&Turn) -> Option<Mover>, flight: impl Fn(u64) -> Option<Mover>) -> Vec<[Mover; 2]> {
    let mut out: Vec<[Mover; 2]> = Vec::new();
    let mut over: Vec<Mover> = Vec::new();
    for t in turns {
        if let Some(m) = whose(t) {
            out.extend(over.drain(..).filter(|x| *x != m).map(|x| [x, m]));
            over.push(m);
        }
        match t {
            Turn::Ahead(id) => out.extend(flight(*id).into_iter().flat_map(|m| over.iter().filter(move |x| **x != m).map(move |x| [*x, m]))),
            Turn::Behind(id) => over.extend(flight(*id).filter(|m| !over.contains(m))),
            _ => {}
        }
    }
    out
}

/// The flights that met an actor and lost it again later in one walk, and whose turn came first: the flight's (true) or the
/// actor's. A flight told both at its new place has moved before both: it came to him in its own turn, and he left in his. One
/// that was met at its old place, in his turn, and left at its new one, in its own, moved behind him. Not what stands in one run
/// of his rows (a jump tilts his capsule for a moment, all in his turn), nor a flight that arrived in the frame, whose end lets
/// everybody go; and only while both `go_on` after the frame: a flight given back to its pool and an actor that dies lose all
/// they touch.
pub fn crossed(rows: &[Row], go_on: impl Fn(u64, Name) -> bool) -> Vec<(u64, Name, bool)> {
    let mut out = Vec::new();
    for (i, r) in rows.iter().enumerate().filter(|(_, r)| r.2 == '+' && matches!(r.3, 'o' | 'n')) {
        let Some(n) = rows[i..].iter().position(|x| *x == (r.0, r.1, '-', 'n')) else { continue };
        let between = &rows[i..i + n];
        let one_turn = between.iter().all(|x| x.1 == r.1) || between.iter().all(|x| x.0 == r.0);
        if !one_turn && go_on(r.0, r.1) && !rows.iter().any(|x| x.0 == r.0 && x.2 == '*') {
            out.push((r.0, r.1, r.3 == 'n'));
        }
    }
    out
}

/// The timelines' turns, for a fight whose given list of them is cut short: (frame, sure, units in turn). A unit is on the list
/// while a timeline lives on it and takes the first free slot when it comes back (World::chrono_register), so an order is good
/// for the frame that shows it and no other.
#[derive(Default)]
pub struct TimelinesTold {
    pub lines: std::cell::RefCell<Vec<(i64, bool, Vec<Name>)>>,
    /// the list is given in part alone
    pub cut: std::cell::Cell<bool>,
}

impl TimelinesTold {
    /// The units of `run` that `of` names put as the frame's own lines have them, in the places they hold among themselves: the sure line
    /// first, the other where it does not gainsay it; two that no line sets apart stay as they stand.
    pub fn arrange(&self, run: &mut [Name], of: &[Name], frame: i64) {
        let lines = self.lines.borrow();
        let mut lines: Vec<_> = lines.iter().filter(|l| l.0 == frame).collect();
        if lines.is_empty() {
            return;
        }
        lines.sort_by_key(|l| !l.1);
        let places: Vec<usize> = (0..run.len()).filter(|&i| of.contains(&run[i])).collect();
        let units: Vec<Name> = places.iter().map(|&i| run[i]).collect();
        // (by unit, those that come after it)
        let mut after: Vec<HashSet<usize>> = vec![HashSet::new(); units.len()];
        for l in lines {
            let line: Vec<usize> = l.2.iter().filter_map(|k| units.iter().position(|u| u == k)).collect();
            for w in line.windows(2) {
                let (a, b) = (w[0], w[1]);
                if after[b].contains(&a) {
                    continue;
                }
                let mut more = after[b].clone();
                more.insert(b);
                for x in 0..units.len() {
                    if x == a || after[x].contains(&a) {
                        after[x].extend(more.iter().copied());
                    }
                }
            }
        }
        let mut left: Vec<usize> = (0..units.len()).collect();
        for i in places {
            let k = left.iter().position(|x| !left.iter().any(|y| after[*y].contains(x))).unwrap_or(0);
            run[i] = units[left.remove(k)];
        }
    }
}

#[cfg(test)]
mod timelines_told {
    use super::*;

    #[test]
    fn a_frames_own_lines_tell() {
        let n = |l: &[&str]| -> Vec<Name> { l.iter().map(|x| Name::new(x)).collect() };
        let t = TimelinesTold::default();
        let arranged = |t: &TimelinesTold, f: i64| {
            let mut run = n(&["x", "a", "b", "y", "c"]);
            t.arrange(&mut run, &n(&["a", "b", "c"]), f);
            run
        };
        assert_eq!(arranged(&t, 5), n(&["x", "a", "b", "y", "c"]), "nothing told");
        *t.lines.borrow_mut() = vec![(5, false, n(&["a", "b", "x"])), (5, true, n(&["c", "b", "a"])), (7, false, n(&["b", "a"]))];
        assert_eq!(arranged(&t, 5), n(&["x", "c", "b", "y", "a"]), "in the places the three hold, the sure line first");
        assert_eq!(arranged(&t, 7), n(&["x", "b", "a", "y", "c"]));
        assert_eq!(arranged(&t, 6), n(&["x", "a", "b", "y", "c"]), "no word for another frame");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Mover {
        Mover::Unit(Name::new(s))
    }

    fn line(s: &str) -> Vec<Mover> {
        s.chars().map(|c| u(&c.to_string())).collect()
    }

    #[test]
    fn what_holds_in_one_frame_holds_in_all() {
        let mut o = ToldOrder::default();
        o.tell(&line("ab"));
        o.tell(&line("cd"));
        o.tell(&line("bc"));
        assert!(o.precedes(u("a"), u("d")) && !o.precedes(u("d"), u("a")) && !o.precedes(u("a"), u("x")));
        // what was told first stands
        o.tell(&line("da"));
        assert!(o.gainsaid == 1 && o.precedes(u("a"), u("d")));
        // capitals: places known; x, y, z: nobody the order knows
        let put = |s: &str| {
            let l = o.arrange(s.chars().collect(), |c| Some(u(&c.to_ascii_lowercase().to_string())), |c| c.is_ascii_uppercase() as u8);
            l.into_iter().collect::<String>()
        };
        assert_eq!(put("axbycd"), "axbycd");
        // d waits for a; where d's place is known, a and b go before it, in their order; of two known ones the first waits
        assert_eq!((put("dxa"), put("xDyazb"), put("DxA")), ("xad".into(), "xabDyz".into(), "xAD".into()));
    }

    #[test]
    fn a_name_given_out_again_is_another_unit() {
        // the first list has the name before the flight, the one after its next life behind it
        let g = Name::new("Ghoul");
        let mut o = ToldOrder::new([].into_iter()).with_lives([(g, 5)].into_iter());
        assert_eq!((o.unit(g, 4), o.unit(g, 5), o.unit(Name::new("V"), 9)), (Mover::Unit(g), Mover::Again(g, 1), Mover::Unit(Name::new("V"))));
        let f = o.flight(7, 0);
        o.tell_lists([vec![o.unit(g, 1), f], vec![f, o.unit(g, 6)]].into_iter());
        assert!(o.precedes(f, o.unit(g, 6)) && o.precedes(o.unit(g, 1), f));
        assert_eq!(o.gainsaid, 0);
    }

    #[test]
    fn an_address_given_out_again_is_another_flight() {
        let o = ToldOrder::new([(7, 5), (7, 0)].into_iter());
        assert_eq!((o.flight(7, 4), o.flight(7, 5), o.flight(8, 5)), (Mover::Flight(7, 1), Mover::Flight(7, 2), Mover::Flight(8, 0)));
        assert!(o.is_new(7, 6) && !o.is_new(7, 7) && !o.is_new(8, 0));
        // one that has left the list is another when it stands there again
        let mut o = ToldOrder::default();
        o.tell_lists([line("abc"), line("ac"), line("cba")].into_iter());
        assert!(o.gainsaid == 1 && o.precedes(u("a"), u("b")) && !o.precedes(u("c"), u("b")));
    }

    fn row(id: u64, a: &str, s: char) -> Row {
        (id, Name::new(a), s, 'n')
    }

    fn old(id: u64, a: &str, s: char) -> Row {
        (id, Name::new(a), s, 'o')
    }

    #[test]
    fn a_frames_rows_show_whose_turn_it_was() {
        let n = Name::new;
        let rows = [row(1, "a", '+'), old(2, "c", '-'), row(2, "", '*'), row(2, "a", '-'), row(3, "a", '+'), row(3, "b", '-'), old(4, "a", '-'), row(4, "b", '-'), row(1, "c", '+'), row(1, "", '*')];
        // 1 and 3 may have been met by a, which moved, but have moved themselves by then; 2 has arrived, and so does 1 in the end
        assert_eq!(turns(&rows), [Turn::Met(1, vec![n("a")]), Turn::Behind(1), Turn::Arrived(2), Turn::Met(3, vec![n("a")]), Turn::Behind(3), Turn::Ahead(4), Turn::Behind(4), Turn::Arrived(1)]);
        assert_eq!(turns(&[row(0, "u", '@'), row(0, "v", '@')]), [Turn::Unit(n("u")), Turn::Unit(n("v"))]);
        // 7's arrival, before 1's turn; those of 2 and 3 came before 5's, nobody knows in which order, nor 1's against theirs
        let rows = [row(7, "", '*'), old(1, "a", '-'), row(2, "a", '-'), row(3, "a", '+'), row(5, "", '*')];
        let all = turns(&rows);
        assert_eq!(all, [Turn::Arrived(7), Turn::Ahead(1), Turn::Behind(2), Turn::Met(3, vec![n("a")]), Turn::Behind(3), Turn::Arrived(5)]);
        let f = |id: u64| Mover::Flight(id, 0);
        let told = orders(&all, |t| if let Turn::Arrived(id) = t { Some(f(*id)) } else { None }, |id| Some(f(id)));
        assert_eq!(told, [[f(7), f(1)], [f(7), f(5)], [f(2), f(5)], [f(3), f(5)]]);
        // one that is over stands before one that is still to come
        assert_eq!(orders(&turns(&[row(1, "a", '+'), old(2, "b", '+')]), |_| None, |id| Some(f(id))), [[f(1), f(2)]]);
    }

    #[test]
    fn an_actors_own_place_shows_whose_turn_came_first() {
        // a flight has moved on and meets a unit where it stood as the frame began; the unit walks on in its own turn, as in the
        // frames before
        let walk = [[79675.965, -109.318], [79639.970, -88.485], [79603.886, -67.651], [79567.801, -46.818]].map(Some);
        let ends = |i: usize| [walk[i], walk[i + 1], walk.get(i + 2).copied().flatten(), walk.get(i + 3).copied().flatten()];
        assert_eq!(by_place('n', walk[2].unwrap(), ends(1)), Some(true));
        assert_eq!((by_place('o', walk[3].unwrap(), ends(1)), by_place('o', walk[2].unwrap(), ends(1))), (Some(false), None));
        assert_eq!((by_place('n', walk[3].unwrap(), ends(1)), by_place('?', walk[2].unwrap(), ends(1))), (None, None));
        // one who stood still is put 10 aside in another's turn: nothing is known of his
        let [a, b] = [[100.0, 0.0], [110.0, 0.0]];
        assert_eq!(by_place('n', a, [Some(a), Some(a), Some(b), Some(b)]), None);
        assert_eq!(by_place('o', b, [Some(a), Some(a), Some(b), Some(b)]), Some(false), "it stands there already: his turn is over");
        assert_eq!(by_place('o', b, [None, None, Some(b), None]), None);
    }

    #[test]
    fn a_wait_that_starts_in_the_fight_is_told_too() {
        // Focused Fire's wait begins in the first frame's combat update, five seconds later its effects show who stands before
        // whom; a wait for another time, and an effect its ability does not name, say nothing
        let [a, b, c, d] = ["a", "b", "c", "d"].map(Name::new);
        let (fire, other, gives) = (Name::new("GA_FocusedFire_C"), Name::new("GA_Other_C"), Name::new("GE_FocusedFire_Stacking_C"));
        let mut w = WaitsTold { rows: vec![(1.0, vec![(a, gives)]), (5.0, vec![(c, gives), (d, gives), (a, gives), (c, gives)])], waits: vec![(a, 5.0, fire)] };
        let names = |ab: Name, e: Name| ab == fire && e == gives;
        assert_eq!(w.line(1, names), [Mover::Unit(a)]);
        w.waits.extend([(c, 5.0, fire), (d, 5.0, other)]);
        assert_eq!(w.line(1, names), [Mover::Unit(c), Mover::Unit(a)]);
        assert!(w.line(0, names).is_empty());
        let mut told = ToldOrder::default();
        told.tell(&w.line(1, names));
        let mut places = [Some(a), None, Some(b), Some(c)];
        arrange_places(&mut places, &told, |k| Some(Mover::Unit(*k)));
        assert_eq!(places, [Some(c), None, Some(b), Some(a)], "b, whom nothing names, and the free place stay");
    }

    #[test]
    fn a_unit_met_and_lost_in_one_walk_shows_who_came_first() {
        let n = Name::new("a");
        let rows = |met: Row| [met, row(2, "b", '+'), row(1, "a", '-')];
        assert_eq!(crossed(&rows(row(1, "a", '+')), |_, _| true), [(1, n, true)]);
        assert_eq!(crossed(&rows(old(1, "a", '+')), |_, _| true), [(1, n, false)]);
        assert!(crossed(&rows((1, n, '+', '?')), |_, _| true).is_empty());
        // one that dies in the frame loses everything it touches, and so does a flight that is given back
        let r = rows(row(1, "a", '+'));
        assert!(crossed(&r, |_, u| u != n).is_empty() && crossed(&r, |id, _| id != 1).is_empty());
        // it flew past, it arrived, it left the unit first; the unit's own turn began and ended both
        let l = [[row(1, "a", '+'), row(1, "a", '-'), row(2, "b", '+')], [row(1, "a", '+'), row(2, "b", '+'), row(1, "a", '-')], [row(1, "a", '-'), row(2, "b", '+'), row(1, "a", '+')], [row(1, "a", '+'), row(2, "a", '+'), row(1, "a", '-')]];
        assert!(l.iter().enumerate().all(|(i, l)| crossed(&[&l[..], &[row(1, "", '*')][..(i == 1) as usize]].concat(), |_, _| true).is_empty()));
    }
}
