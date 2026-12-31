//! The latent actions (Delay, RetriggerableDelay, DelayUntilNextTick, DelayUntilNextFrame), kept and run as Unreal's
//! FLatentActionManager keeps and runs them. The world's tick runs one pass after its tick groups, before the timers
//! and the tickable objects. Every action belongs to the object that waits (its callback target) and has its node's
//! UUID; the objects and each object's actions stand in sparse arrays: a new one takes the place freed last, else a
//! place at the end.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::value::ObjRef;
use crate::world::{Callback0, World};

/// What an action waits for (asked once in each pass).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wait {
    /// the time left: the frame's delta off it, in floats; done at 0 or below
    Delay(f32),
    /// DelayUntilNextTick: done at its first pass
    NextTick,
    /// DelayUntilNextFrame: done in a pass of another frame than the one it was made in
    NextFrame,
}

pub struct LatentAction {
    uuid: i64,
    pub wait: Cell<Wait>,
    /// the frame it was made in
    frame: i64,
    /// its place among all the actions the world has made (Latents::made)
    made: u64,
    link: RefCell<Option<Callback0>>,
}

/// Unreal's sparse array: a removed item's place goes to the next new one, the last freed first.
struct Sparse<T> {
    items: Vec<Option<T>>,
    free: Vec<usize>,
}

impl<T> Default for Sparse<T> {
    fn default() -> Sparse<T> {
        Sparse { items: Vec::new(), free: Vec::new() }
    }
}

impl<T> Sparse<T> {
    fn add(&mut self, x: T) -> usize {
        match self.free.pop() {
            Some(i) => {
                self.items[i] = Some(x);
                i
            }
            None => {
                self.items.push(Some(x));
                self.items.len() - 1
            }
        }
    }
    fn remove(&mut self, i: usize) {
        if self.items[i].take().is_some() {
            self.free.push(i);
        }
    }
    fn iter(&self) -> impl Iterator<Item = &T> {
        self.items.iter().flatten()
    }
    fn is_empty(&self) -> bool {
        self.items.len() == self.free.len()
    }
}

/// The abilities whose waits for the next tick can stand side by side for two units, with the effect each gives first when it goes on.
pub const TWINS: [(&str, &str); 1] = [("GA_Gwen19_Spell_C", "GE_HideHealthBar_C")];

/// The effects of TWINS by frame, in their order: (who gives it, its class).
#[derive(Default)]
pub struct TwinRows(pub RefCell<crate::fx::HashMap<i64, Vec<(crate::value::Name, crate::value::Name)>>>);

struct Owner {
    /// None: an action of the engine's own, with an entry to itself
    obj: Option<ObjRef>,
    actions: Sparse<Rc<LatentAction>>,
    /// it ran in this frame's pass
    processed: bool,
}

impl Owner {
    fn take_out(&mut self, a: &Rc<LatentAction>) {
        if let Some(i) = self.actions.items.iter().position(|x| x.as_ref().is_some_and(|x| Rc::ptr_eq(x, a))) {
            self.actions.remove(i);
        }
    }
}

#[derive(Default)]
pub struct Latents {
    owners: Sparse<Owner>,
    /// the actions to be taken away at the next pass's start (remove_object only lists them)
    removals: Vec<(ObjRef, Rc<LatentAction>)>,
    made: u64,
    /// the place the pass is at (None: no pass runs)
    at: Option<usize>,
}

impl Latents {
    fn owner(&self, obj: &ObjRef) -> Option<usize> {
        self.owners.items.iter().position(|o| o.as_ref().and_then(|o| o.obj.as_ref()).is_some_and(|o| Rc::ptr_eq(o, obj)))
    }

    /// The action of that node waiting on the object, one asked to be taken away and not yet gone included.
    pub fn find(&self, obj: &ObjRef, uuid: i64) -> Option<Rc<LatentAction>> {
        let o = self.owners.items[self.owner(obj)?].as_ref()?;
        let found = o.actions.iter().find(|a| a.uuid == uuid).cloned();
        found
    }

    /// Has the object an action that waits?
    pub fn waits_for(&self, obj: &ObjRef) -> bool {
        self.owner(obj).is_some_and(|i| self.owners.items[i].as_ref().is_some_and(|o| o.actions.items.iter().any(|a| a.is_some())))
    }

    /// A new action of the object's (None: one of the engine's own).
    pub fn add(&mut self, obj: Option<&ObjRef>, uuid: i64, wait: Wait, frame: i64, link: Callback0) {
        self.made += 1;
        let a = Rc::new(LatentAction { uuid, wait: Cell::new(wait), frame, made: self.made, link: RefCell::new(Some(link)) });
        let i = match obj.and_then(|o| self.owner(o)) {
            Some(i) => i,
            None => self.owners.add(Owner { obj: obj.cloned(), actions: Sparse::default(), processed: false }),
        };
        self.owners.items[i].as_mut().unwrap().actions.add(a);
    }

    pub fn in_pass(&self) -> bool {
        self.at.is_some()
    }

    /// An object that got its first action from a callback of this pass runs in it when its place comes later, else
    /// in the next frame's. The place is the one freed last, and the list is the whole world's: all boards' abilities
    /// take and free places in it. For a world of one board the turn can be given here instead: with `now` it gets a
    /// place at the end, without it its turn is over for this frame.
    pub fn turn_by_record(&mut self, obj: &ObjRef, now: bool) {
        let (Some(at), Some(i)) = (self.at, self.owner(obj)) else { return };
        let o = self.owners.items[i].as_mut().unwrap();
        if o.processed || o.actions.iter().count() != 1 || (i > at) == now {
            return;
        }
        if now {
            let o = self.owners.items[i].take();
            self.owners.items.push(o);
            self.owners.free.push(i);
        } else {
            o.processed = true;
        }
    }

    /// Objects of one class that wait side by side trade their places so that they run in the order `turn` gives
    /// (None: it stays out): two 3-star Gwens, one on each side, each snip an enemy a tick (DelayUntilNextTick).
    pub fn order_twins(&mut self, turn: &dyn Fn(&ObjRef) -> Option<usize>) {
        let mut twins: Vec<(crate::value::Name, usize, usize)> = Vec::new();
        for (i, o) in self.owners.items.iter().enumerate() {
            let Some(o) = o.as_ref().filter(|o| !o.actions.is_empty()) else { continue };
            if let Some((obj, t)) = o.obj.as_ref().and_then(|x| Some((x, turn(x)?))) {
                twins.push((obj.cls, i, t));
            }
        }
        let mut done: Vec<crate::value::Name> = Vec::new();
        for k in 0..twins.len() {
            let cls = twins[k].0;
            if done.contains(&cls) {
                continue;
            }
            done.push(cls);
            let places: Vec<usize> = twins.iter().filter(|x| x.0 == cls).map(|x| x.1).collect();
            let mut by_turn: Vec<(usize, usize)> = twins.iter().filter(|x| x.0 == cls).map(|x| (x.2, x.1)).collect();
            by_turn.sort();
            let taken: Vec<Option<Owner>> = by_turn.iter().map(|x| self.owners.items[x.1].take()).collect();
            for (at, o) in places.into_iter().zip(taken) {
                self.owners.items[at] = o;
            }
        }
    }

    /// The actions the object has now go at the next pass's start.
    pub fn remove_object(&mut self, obj: &ObjRef) {
        let Some(i) = self.owner(obj) else { return };
        let all: Vec<_> = self.owners.items[i].as_ref().unwrap().actions.iter().map(|a| (obj.clone(), a.clone())).collect();
        self.removals.extend(all);
    }

    /// The removals asked for, done (at a pass's start).
    fn take_removals(&mut self) {
        for (obj, a) in std::mem::take(&mut self.removals) {
            if let Some(i) = self.owner(&obj) {
                self.owners.items[i].as_mut().unwrap().take_out(&a);
            }
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Rc<LatentAction>> {
        self.owners.iter().flat_map(|o| o.actions.iter())
    }

    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn is_empty(&self) -> bool {
        self.owners.is_empty()
    }

    /// How many actions the world has made so far.
    pub fn made(&self) -> u64 {
        self.made
    }

    /// Every action let go, its callback with it (each may hold what holds the world's objects).
    pub fn clear(&mut self) {
        for a in self.iter() {
            a.link.borrow_mut().take();
        }
        *self = Latents { made: self.made, ..Latents::default() };
    }
}

impl World {
    /// An action of the engine's own, on no object: a Delay of `delay` seconds, or with None a DelayUntilNextTick.
    pub fn set_latent(&self, delay: Option<f64>, f: Callback0) {
        let wait = delay.map_or(Wait::NextTick, |d| Wait::Delay(d as f32));
        self.latents.borrow_mut().add(None, -1, wait, self.frame.get(), f);
    }

    /// The latent pass: the removals asked for first; then the objects in the order of their places, the list read
    /// again at every step, so one that gets its first action from a callback of this pass runs in it when its place
    /// comes later. A garbage object's actions are dropped; an object runs once a frame; one left with no action
    /// gives its place up.
    pub fn process_latents(&self, dt: f64) {
        {
            let mut m = self.latents.borrow_mut();
            m.take_removals();
            // (a new frame: no object has run yet)
            m.owners.items.iter_mut().flatten().for_each(|o| o.processed = false);
        }
        self.twins_by_record();
        let mut i = 0;
        loop {
            let run = {
                let mut m = self.latents.borrow_mut();
                if i >= m.owners.items.len() {
                    m.at = None;
                    break;
                }
                m.at = Some(i);
                match m.owners.items[i].as_mut() {
                    None => false,
                    Some(o) if o.obj.as_ref().is_some_and(|x| x.is_garbage()) => {
                        o.actions = Sparse::default();
                        false
                    }
                    Some(o) => !std::mem::replace(&mut o.processed, true) && !o.actions.is_empty(),
                }
            };
            if run {
                self.run_latents_of(i, |a| match a.wait.get() {
                    Wait::Delay(r) => {
                        let r = r - dt as f32;
                        a.wait.set(Wait::Delay(r));
                        r <= 0.0
                    }
                    Wait::NextTick => true,
                    Wait::NextFrame => a.frame != self.frame.get(),
                });
            }
            let mut m = self.latents.borrow_mut();
            if m.owners.items[i].as_ref().is_some_and(|o| o.actions.is_empty()) {
                m.owners.remove(i);
            }
            i += 1;
        }
    }

    /// The order of the abilities of one class that wait for this pass (Latents::order_twins), by what each gives
    /// first in the frame (TwinRows).
    fn twins_by_record(&self) {
        let rows = self.part::<TwinRows>("twin rows");
        let rows = rows.0.borrow();
        let Some(row) = rows.get(&self.part::<crate::world::TickOrder>("tick order").cur.get()) else { return };
        self.latents.borrow_mut().order_twins(&|obj| {
            let gives = TWINS.iter().find(|x| obj.cls.as_str() == x.0)?.1;
            let unit = crate::asc::ability_of(obj)?.asc().owner_key();
            row.iter().position(|(who, what)| *who == unit && what.as_str() == gives)
        });
    }

    /// One object's actions: every one is updated, in the order of their places; the finished ones are taken out;
    /// only then their links run, in that order, so a callback that ends the ability does not stop the others of its
    /// frame.
    fn run_latents_of(&self, i: usize, done: impl Fn(&LatentAction) -> bool) {
        let all: Vec<Rc<LatentAction>> = self.latents.borrow().owners.items[i].iter().flat_map(|o| o.actions.iter().cloned()).collect();
        let finished: Vec<Rc<LatentAction>> = all.into_iter().filter(|a| done(a)).collect();
        if let Some(o) = self.latents.borrow_mut().owners.items[i].as_mut() {
            finished.iter().for_each(|a| o.take_out(a));
        }
        for a in finished {
            let f = a.link.borrow_mut().take();
            if let Some(mut f) = f {
                f(self);
            }
        }
    }

    /// The DelayUntilNextTick and DelayUntilNextFrame actions made after the `from`th (Latents::made) run now, as the
    /// passes would run them, and those their callbacks make, round after round (at most 8). For a fight's setup: the
    /// abilities of traits, augments and charms ran in the planning or at the pick, long before the fight, so what
    /// their next ticks and frames did is in the state the fight starts from (GA_Heartsteel19_BonusManager_C waits a
    /// frame, then twice more). Delays with a time wait for the fight's own passes.
    pub fn run_next_tick_latents_since(&self, from: u64) {
        let mut from = from;
        for _ in 0..8 {
            let (n, to) = {
                let mut m = self.latents.borrow_mut();
                m.take_removals();
                (m.owners.items.len(), m.made)
            };
            if to == from {
                break;
            }
            for i in 0..n {
                self.run_latents_of(i, |a| !matches!(a.wait.get(), Wait::Delay(_)) && a.made > from && a.made <= to);
            }
            from = to;
        }
    }

    /// Frames skipped while nothing ticks (charms_match run): the latent Delays count them down as the pass would (an
    /// action that waits for a tick or a frame lets none be skipped: next_timer_due), the timer manager's clock moves as
    /// its tick would, and the garbage collector's.
    pub fn skip_latents(&self, frames: i64, dt: f64) {
        for _ in 0..frames {
            self.timer_clock.set(self.timer_clock.get() + dt as f32 as f64);
            self.tick_collector(dt);
        }
        for a in self.latents.borrow().iter() {
            if let Wait::Delay(mut r) = a.wait.get() {
                for _ in 0..frames {
                    r -= dt as f32;
                }
                a.wait.set(Wait::Delay(r));
            }
        }
    }

    /// When the first latent action is due (None: none waits).
    pub(crate) fn next_latent_due(&self) -> Option<f64> {
        let left = |a: &Rc<LatentAction>| match a.wait.get() {
            Wait::Delay(r) => r.max(0.0) as f64,
            _ => 0.0,
        };
        self.latents.borrow().iter().map(|a| self.now.get() + left(a)).reduce(f64::min)
    }
}
