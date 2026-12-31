//! What a match's world has done with, let go of while the match goes on (every 75 s, World::collections): an ended
//! task, an ability made for one run, a landed flight. Without it they stand in memory until the world's end, because
//! they refer to each other in circles (a flight and its ability system, a task and its ability).
//!
//! `collect` finds the objects that nothing outside such circles holds, and clears them. It counts, for every object
//! made for the world, for every list, struct and map in them and for every engine part behind them, the references it
//! can see (Tracer); one that has more owners than that is held by something it does not see, and lives, with all it
//! refers to. So a reference nobody told the tracer of costs memory and never a living object. Weak references do not
//! count. Armies, units (but those that only stood in a shop), traits, items and augments are never cleared here (the
//! fight's end lets its own go: asc::release_gone): some of the engine's lists know them by their address.

use std::cell::RefCell;
use std::rc::Rc;

use crate::fx::HashMap;
use crate::value::*;
use crate::world::World;

enum Node {
    Obj(ObjRef),
    Struct(StructRef),
    List(ListRef),
    Map(MapRef),
    Ext(ExtRef),
}

impl Node {
    /// Its owners without this node's own reference.
    fn owners(&self) -> usize {
        (match self {
            Node::Obj(x) => Rc::strong_count(x),
            Node::Struct(x) => Rc::strong_count(x),
            Node::List(x) => Rc::strong_count(x),
            Node::Map(x) => Rc::strong_count(x),
            Node::Ext(x) => Rc::strong_count(x),
        }) - 1
    }
}

/// The references seen so far. An engine part names each strong reference it holds, once (ExtObj::trace).
#[derive(Default)]
pub struct Tracer {
    nodes: Vec<Node>,
    at: HashMap<usize, u32>,
    seen: Vec<u32>,
    refs: Vec<Vec<u32>>,
    /// whose references are being named
    from: usize,
}

impl Tracer {
    fn node(&mut self, address: usize, make: impl FnOnce() -> Node) -> u32 {
        if let Some(&i) = self.at.get(&address) {
            return i;
        }
        let i = self.nodes.len() as u32;
        self.nodes.push(make());
        self.seen.push(0);
        self.refs.push(Vec::new());
        self.at.insert(address, i);
        i
    }

    fn edge(&mut self, to: u32) {
        self.seen[to as usize] += 1;
        self.refs[self.from].push(to);
    }

    /// An object: one of the world's own. The game's data is held by the image and by everybody.
    pub fn obj(&mut self, o: &ObjRef) {
        if let Some(&i) = self.at.get(&(Rc::as_ptr(o) as usize)) {
            self.edge(i);
        }
    }

    pub fn ext(&mut self, e: &ExtRef) {
        let i = self.node(Rc::as_ptr(e) as *const () as usize, || Node::Ext(e.clone()));
        self.edge(i);
    }

    pub fn value(&mut self, v: &Value) {
        match v {
            Value::Obj(o) | Value::Delegate(Some(o), _) => self.obj(o),
            Value::Struct(s) => {
                let i = self.node(Rc::as_ptr(s) as *const () as usize, || Node::Struct(s.clone()));
                self.edge(i);
            }
            Value::List(l) => {
                let i = self.node(Rc::as_ptr(l) as *const () as usize, || Node::List(l.clone()));
                self.edge(i);
            }
            Value::Map(m) => {
                let i = self.node(Rc::as_ptr(m) as *const () as usize, || Node::Map(m.clone()));
                self.edge(i);
            }
            Value::Ext(e) => self.ext(e),
            _ => {}
        }
    }

    pub fn held(&mut self, o: &RefCell<Option<ObjRef>>) {
        if let Some(o) = o.borrow().as_ref() {
            self.obj(o);
        }
    }

    /// The references of node i.
    fn follow(&mut self, i: usize) {
        self.from = i;
        match &self.nodes[i] {
            Node::Obj(o) => {
                let o = o.clone();
                o.trace(self);
                // a part that lives needs its object (its weak way back, TaskBase::me, is taken for granted): no owner of it, but
                // where the part lives the object does
                if let Some(e) = o.ext_ref() {
                    let k = self.node(Rc::as_ptr(&e) as *const () as usize, || Node::Ext(e.clone()));
                    self.refs[k as usize].push(i as u32);
                }
            }
            Node::Struct(s) => {
                let s = s.clone();
                s.borrow().values().for_each(|v| self.value(v));
            }
            Node::List(l) => {
                let l = l.clone();
                l.borrow().iter().for_each(|v| self.value(v));
            }
            Node::Map(m) => {
                let m = m.clone();
                m.borrow().values().for_each(|v| self.value(v));
            }
            Node::Ext(e) => {
                let e = e.clone();
                e.trace(self);
                if let Some(t) = e.clone().as_task() {
                    if let Some(a) = &t.base().ability {
                        self.obj(a);
                    }
                }
            }
        }
    }
}

/// May the object be cleared at all (see the head)?
fn may_go(o: &ObjRef) -> bool {
    match o.ext_ref() {
        Some(e) => e.actor().is_none() || e.type_name() == "projectile" || o.props().contains_key(&crate::n!("@shop_unit")),
        None => true,
    }
}

/// Clears the world's objects nothing alive holds; how many. Called between two rounds, when no script runs.
pub fn collect(w: &World) -> usize {
    let mut t = Tracer::default();
    let runs = w.collections.get();
    for o in w.made_alive() {
        if o.is_collected(runs) {
            if let Some(e) = o.ext_ref() {
                e.collected();
            }
        }
        t.node(Rc::as_ptr(&o) as usize, || Node::Obj(o.clone()));
    }
    let objects = t.nodes.len();
    let mut i = 0;
    while i < t.nodes.len() {
        t.follow(i);
        i += 1;
    }
    let mut lives = vec![false; t.nodes.len()];
    let mut todo: Vec<u32> = (0..t.nodes.len() as u32)
        .filter(|&i| {
            let n = &t.nodes[i as usize];
            n.owners() > t.seen[i as usize] as usize || matches!(n, Node::Obj(o) if !may_go(o))
        })
        .collect();
    todo.iter().for_each(|&i| lives[i as usize] = true);
    while let Some(i) = todo.pop() {
        for &k in &t.refs[i as usize] {
            if !std::mem::replace(&mut lives[k as usize], true) {
                todo.push(k);
            }
        }
    }
    let gone: Vec<ObjRef> = (0..objects).filter(|&i| !lives[i]).filter_map(|i| if let Node::Obj(o) = &t.nodes[i] { Some(o.clone()) } else { None }).collect();
    drop(t);
    for o in &gone {
        // an ability system first, as at the world's end
        if let Some(a) = crate::asc::asc_of(o) {
            crate::asc::release_asc(&a);
        }
    }
    gone.iter().for_each(|o| o.clear());
    gone.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::n;
    use crate::value::Name;
    use tft_rng::PyRandom;

    /// Two objects that hold each other go, with the list between them; the same two held by a third that something outside
    /// holds stay whole; so does what only a list somebody else holds refers to.
    #[test]
    fn only_what_nothing_alive_holds_goes() {
        let w = World::new(Rc::new(crate::image::Image::load_default()), Box::new(PyRandom::new(1)), false);
        let make = |s: &str| w.make_obj(n!("Object"), Name::new(s), Default::default(), None);
        let ring = || {
            let (a, b) = (make("a"), make("b"));
            a.set(n!("to"), Value::new_list(vec![Value::Obj(b.clone())]));
            b.set(n!("back"), Value::Obj(a.clone()));
            (a, b)
        };
        let (a, b) = ring();
        let lost = (Rc::downgrade(&a), Rc::downgrade(&b));
        drop((a, b));
        let (c, d) = ring();
        let holder = make("holder");
        holder.set(n!("c"), Value::Obj(c.clone()));
        let held = Rc::downgrade(&d);
        drop((c, d));
        let list = Value::new_list(vec![Value::Obj(make("listed"))]);
        let owner = make("owner");
        owner.set(n!("list"), list.clone());
        owner.set(n!("self"), Value::Obj(owner.clone()));
        let listed = Rc::downgrade(list.items()[0].as_obj().unwrap());
        drop(owner);

        collect(&w);
        assert!(lost.0.upgrade().is_none() && lost.1.upgrade().is_none(), "the circle nobody holds");
        assert!(held.upgrade().is_some_and(|d| d.get(n!("back")).is_some()), "the circle a live object holds");
        assert!(listed.upgrade().is_some(), "held through a list that somebody else holds");
        drop(holder);
        collect(&w);
        assert!(held.upgrade().is_none(), "its holder gone");
    }
}
