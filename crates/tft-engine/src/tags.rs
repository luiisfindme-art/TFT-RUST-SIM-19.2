//! Gameplay tags as the engine holds them: a tag is its text; a tag struct of the scripts is {TagName: text}; a container is
//! {GameplayTags: [tag structs], ParentTags: [...]}.
//! A tag matches another when it is that tag or lies under it ("A.B.C" matches "A.B"); an exact match needs the same tag.

use std::cell::RefCell;
use crate::fx::HashMap;
use std::rc::Rc;

use crate::fx::IndexMap;

use crate::value::*;
use crate::world::World;

thread_local! {
    static CHAIN: RefCell<HashMap<Name, Rc<Vec<Name>>>> = RefCell::new(HashMap::default());
    static NONE: Name = crate::n!("None");
}

pub fn none() -> Name {
    NONE.with(|n| *n)
}

/// The text of a tag given as a struct, a text or nothing.
pub fn name_of(tag: &Value) -> Name {
    match tag {
        Value::Struct(s) => match s.borrow().get(&crate::n!("TagName")) {
            Some(Value::Str(n)) if !n.as_str().is_empty() => *n,
            _ => none(),
        },
        Value::Str(n) if !n.as_str().is_empty() => *n,
        _ => none(),
    }
}

pub fn valid_name(n: Name) -> bool {
    !n.as_str().is_empty() && n != none()
}

pub fn valid(tag: &Value) -> bool {
    valid_name(name_of(tag))
}

/// The tags of a container struct (or of a plain list of tags), as texts.
pub fn names(container: &Value) -> Vec<Name> {
    match container {
        Value::None => Vec::new(),
        Value::Struct(s) => {
            let l = s.borrow().get(&crate::n!("GameplayTags")).cloned();
            match l {
                Some(Value::List(l)) => l.borrow().iter().filter(|t| valid(t)).map(name_of).collect(),
                _ => Vec::new(),
            }
        }
        Value::List(l) => l.borrow().iter().filter(|t| valid(t)).map(name_of).collect(),
        _ => Vec::new(),
    }
}

pub fn tag_struct(n: Name) -> Value {
    let mut f = IndexMap::default();
    f.insert(crate::n!("TagName"), Value::Str(n));
    Value::new_struct(f)
}

pub fn parents(n: Name) -> Vec<Name> {
    let s = n.as_str();
    let parts: Vec<&str> = s.split('.').collect();
    (1..parts.len()).rev().map(|i| Name::new(&parts[..i].join("."))).collect()
}

/// Names in first-seen order without repeats.
pub fn unique(v: impl IntoIterator<Item = Name>) -> Vec<Name> {
    let mut out: Vec<Name> = Vec::new();
    for n in v {
        if !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

pub fn container(tag_names: impl IntoIterator<Item = Name>) -> Value {
    let tags: Vec<Name> = unique(tag_names).into_iter().filter(|t| valid_name(*t)).collect();
    let mut par: Vec<Name> = Vec::new();
    for t in &tags {
        for p in parents(*t) {
            if !par.contains(&p) {
                par.push(p);
            }
        }
    }
    let mut f = IndexMap::default();
    f.insert(crate::n!("GameplayTags"), Value::new_list(tags.into_iter().map(tag_struct).collect()));
    f.insert(crate::n!("ParentTags"), Value::new_list(par.into_iter().map(tag_struct).collect()));
    Value::new_struct(f)
}

/// tag is `other` or lies under it.
pub fn matches(tag: Name, other: Name) -> bool {
    if tag == other {
        return true;
    }
    let (t, o) = (tag.as_str(), other.as_str());
    t.len() > o.len() && t.starts_with(o) && t.as_bytes()[o.len()] == b'.'
}

pub fn has(owned: &[Name], tag: Name, exact: bool) -> bool {
    let _prof = crate::prof::enter(crate::n!("tags: has"));
    if !valid_name(tag) {
        return false;
    }
    if exact {
        return owned.contains(&tag);
    }
    owned.iter().any(|t| matches(*t, tag))
}

pub fn has_any(owned: &[Name], wanted: &[Name], exact: bool) -> bool {
    wanted.iter().any(|w| has(owned, *w, exact))
}

pub fn has_all(owned: &[Name], wanted: &[Name], exact: bool) -> bool {
    wanted.iter().all(|w| has(owned, *w, exact))
}

pub fn query_empty(q: &Value) -> bool {
    match q.get(crate::n!("QueryTokenStream")) {
        Value::List(l) => l.borrow().is_empty(),
        _ => true,
    }
}

/// A tag query's own list of tags, place by place (a token names a tag by its place).
pub fn query_tags(q: &Value) -> Vec<Name> {
    match q.get(crate::n!("TagDictionary")) {
        Value::List(l) => l.borrow().iter().map(name_of).collect(),
        _ => Vec::new(),
    }
}

/// Unreal's FGameplayTagQuery::Matches.
pub fn query_matches(q: &Value, owned: &[Name]) -> bool {
    let _prof = crate::prof::enter(crate::n!("tags: query_matches"));
    let stream: Vec<i64> = match q.get(crate::n!("QueryTokenStream")) {
        Value::List(l) => l.borrow().iter().map(|x| x.i()).collect(),
        _ => Vec::new(),
    };
    let listed = query_tags(q);
    let mut at = 0usize;
    fn token(stream: &[i64], at: &mut usize) -> i64 {
        let v = if *at < stream.len() { stream[*at] } else { 0 };
        *at += 1;
        v
    }
    fn expr(stream: &[i64], at: &mut usize, listed: &[Name], owned: &[Name], skip: bool) -> bool {
        let kind = token(stream, at);
        let n = token(stream, at);
        match kind {
            1 | 2 | 3 | 7 | 8 => {
                let exact = kind == 7 || kind == 8;
                let mut got = Vec::new();
                for _ in 0..n.max(0) {
                    let i = token(stream, at);
                    got.push(if i >= 0 && (i as usize) < listed.len() { has(owned, listed[i as usize], exact) } else { false });
                }
                if skip {
                    return false;
                }
                match kind {
                    1 | 7 => got.iter().any(|x| *x),
                    2 | 8 => got.iter().all(|x| *x),
                    _ => !got.iter().any(|x| *x),
                }
            }
            4 | 5 | 6 => {
                let (mut result, mut short) = (kind != 4, skip);
                for _ in 0..n.max(0) {
                    let r = expr(stream, at, listed, owned, short);
                    if short {
                        continue;
                    }
                    if kind == 4 && r {
                        result = true;
                        short = true;
                    } else if kind == 5 && !r {
                        result = false;
                        short = true;
                    } else if kind == 6 && r {
                        result = false;
                        short = true;
                    }
                }
                result
            }
            _ => false,
        }
    }
    if stream.len() < 2 {
        return false;
    }
    token(&stream, &mut at);
    if token(&stream, &mut at) != 0 {
        expr(&stream, &mut at, &listed, owned, false)
    } else {
        false
    }
}

/// A query of one expression over a list of tags, as Unreal builds it (MakeQuery_MatchAnyTags and its kin).
pub fn make_query(kind: i64, tag_names: impl IntoIterator<Item = Name>) -> Value {
    let tags: Vec<Name> = unique(tag_names).into_iter().filter(|t| valid_name(*t)).collect();
    let mut stream = vec![Value::Int(0), Value::Int(1), Value::Int(kind), Value::Int(tags.len() as i64)];
    stream.extend((0..tags.len()).map(|i| Value::Int(i as i64)));
    let mut f = IndexMap::default();
    f.insert(crate::n!("TokenStreamVersion"), Value::Int(0));
    f.insert(crate::n!("TagDictionary"), Value::new_list(tags.into_iter().map(tag_struct).collect()));
    f.insert(crate::n!("QueryTokenStream"), Value::new_list(stream));
    f.insert(crate::n!("UserDescription"), Value::str(""));
    f.insert(crate::n!("AutoDescription"), Value::str(""));
    Value::new_struct(f)
}

/// A tag and the tags it lies under: ("A.B.C", "A.B", "A"), worked out once.
pub fn chain(n: Name) -> Rc<Vec<Name>> {
    CHAIN.with(|c| {
        if let Some(x) = c.borrow().get(&n) {
            return x.clone();
        }
        let mut v = vec![n];
        v.extend(parents(n));
        let v = Rc::new(v);
        c.borrow_mut().insert(n, v.clone());
        v
    })
}

/// A listener of every tag (TagCounts::listeners): the tag as it is held, whether it came or went.
pub type TagListener = Rc<dyn Fn(&World, Option<Name>, Option<bool>)>;
/// A listener of one tag (RegisterGameplayTagEvent): the tag it watches, how many held tags are it or lie under it now
/// (each with its own count).
pub type TagEvent = Rc<dyn Fn(&World, Name, i64)>;

/// EGameplayTagEventType.
#[derive(Clone, Copy, PartialEq)]
pub enum TagKind {
    /// the tag (or the first tag under it) came, or the last one went
    NewOrRemoved,
    /// every change of its count
    AnyCount,
}

#[derive(Default)]
struct TagEvents {
    any_count: Vec<TagEvent>,
    new_or_removed: Vec<TagEvent>,
}

/// An ability system's tags with their counts (FGameplayTagCountContainer).
#[derive(Default)]
pub struct TagCounts {
    /// the tags held, each with its own count
    pub count: RefCell<IndexMap<Name, i64>>,
    /// for every held tag and every tag above it, the sum of the counts of the held tags that are it or lie under it
    pub under: RefCell<IndexMap<Name, i64>>,
    /// told of each tag that comes or goes (its own count from 0 to more or back)
    pub listeners: RefCell<Vec<TagListener>>,
    /// told of ANY tag that comes or goes, a parent too
    any_tag: RefCell<Vec<TagEvent>>,
    /// the listeners kept with the tag they watch, in the order they bound
    events: RefCell<HashMap<Name, TagEvents>>,
}

/// A gathered call, made after the counts moved.
type Call = Box<dyn FnOnce(&World)>;

impl TagCounts {
    /// RegisterGameplayTagEvent: `f` hears `tag`.
    pub fn listen(&self, tag: Name, kind: TagKind, f: &TagEvent) {
        let mut m = self.events.borrow_mut();
        let e = m.entry(tag).or_default();
        match kind {
            TagKind::NewOrRemoved => e.new_or_removed.push(f.clone()),
            TagKind::AnyCount => e.any_count.push(f.clone()),
        }
    }

    /// `f` hears every tag that comes or goes (RegisterGenericGameplayTagEvent).
    pub fn listen_any(&self, f: &TagEvent) {
        self.any_tag.borrow_mut().push(f.clone());
    }

    pub fn unlisten_any(&self, f: &TagEvent) {
        let mut l = self.any_tag.borrow_mut();
        if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, f)) {
            l.swap_remove(p);
        }
    }

    /// The binding taken off: the last one of the list moves into its place.
    pub fn unlisten(&self, tag: Name, kind: TagKind, f: &TagEvent) {
        if let Some(e) = self.events.borrow_mut().get_mut(&tag) {
            let l = match kind {
                TagKind::NewOrRemoved => &mut e.new_or_removed,
                TagKind::AnyCount => &mut e.any_count,
            };
            if let Some(p) = l.iter().position(|g| Rc::ptr_eq(g, f)) {
                l.swap_remove(p);
            }
        }
    }

    /// The listeners of a unit of a fight set up from given armies, in a given order: those `when` knows a time (and a place
    /// within it) of take each other's places, the earliest first; the others stand where they are.
    pub fn bound_in_order(&self, when: &dyn Fn(&TagEvent) -> Option<(f64, u64)>) {
        for e in self.events.borrow_mut().values_mut() {
            for l in [&mut e.any_count, &mut e.new_or_removed] {
                let mut known: Vec<(usize, (f64, u64))> = l.iter().enumerate().filter_map(|(i, f)| Some((i, when(f)?))).collect();
                let places: Vec<usize> = known.iter().map(|x| x.0).collect();
                known.sort_by(|a, b| a.1 .0.total_cmp(&b.1 .0).then(a.1 .1.cmp(&b.1 .1)));
                let told: Vec<TagEvent> = known.iter().map(|x| l[x.0].clone()).collect();
                for (i, f) in places.into_iter().zip(told) {
                    l[i] = f;
                }
            }
        }
    }

    pub fn clear_listeners(&self) {
        let _all = (std::mem::take(&mut *self.listeners.borrow_mut()), std::mem::take(&mut *self.any_tag.borrow_mut()), std::mem::take(&mut *self.events.borrow_mut()));
    }

    /// One tag's count moves by `delta` (never below 0), and the calls this makes are gathered: for the tag and then for each
    /// tag above it: when it came or went the list of any tag; at every change that tag's any-count list; when it came or went
    /// that tag's new-or-removed list. Each list is copied as it stands now with the count reached, and told from the last
    /// bound to the first.
    fn bump(&self, tag: Name, delta: i64, calls: &mut Vec<Call>) {
        let before = self.count.borrow().get(&tag).copied().unwrap_or(0);
        let after = (before + delta).max(0);
        let step = after - before;
        if step == 0 {
            return;
        }
        if after > 0 {
            self.count.borrow_mut().insert(tag, after);
        } else {
            self.count.borrow_mut().shift_remove(&tag);
        }
        let own = (before == 0) != (after == 0);
        for (i, p) in chain(tag).iter().enumerate() {
            let p = *p;
            let (old, now) = {
                let mut u = self.under.borrow_mut();
                let old = u.get(&p).copied().unwrap_or(0);
                let now = (old + step).max(0);
                if now > 0 {
                    u.insert(p, now);
                } else {
                    u.shift_remove(&p);
                }
                (old, now)
            };
            let came_or_went = (old == 0) != (now == 0);
            if came_or_went {
                for f in self.any_tag.borrow().iter().rev().cloned() {
                    calls.push(Box::new(move |w: &World| f(w, p, now)));
                }
            }
            if let Some(e) = self.events.borrow().get(&p) {
                for f in e.any_count.iter().rev().chain(e.new_or_removed.iter().rev().filter(|_| came_or_went)).cloned() {
                    calls.push(Box::new(move |w: &World| f(w, p, now)));
                }
            }
            if i == 0 && own {
                for f in self.listeners.borrow().iter().rev().cloned() {
                    calls.push(Box::new(move |w: &World| f(w, Some(tag), Some(after > 0))));
                }
            }
        }
    }

    pub fn add(&self, w: &World, tag: Name, n: i64) {
        let _prof = crate::prof::enter(crate::n!("tags: add"));
        if !valid_name(tag) || n <= 0 {
            return;
        }
        let mut calls = Vec::new();
        self.bump(tag, n, &mut calls);
        for c in calls {
            c(w);
        }
    }

    pub fn add1(&self, w: &World, tag: Name) {
        self.add(w, tag, 1)
    }

    pub fn remove(&self, w: &World, tag: Name, n: i64) {
        let _prof = crate::prof::enter(crate::n!("tags: remove"));
        if n <= 0 {
            return;
        }
        let mut calls = Vec::new();
        self.bump(tag, -n, &mut calls);
        for c in calls {
            c(w);
        }
    }

    /// A list of tags taken off, one count each: ALL of them are counted down first, then the gathered calls are made: a
    /// listener of one finds the others gone too. (Adding a list is one tag
    /// after the other, each told before the next: add1.)
    pub fn remove_all(&self, w: &World, tags: &[Name]) {
        let mut calls = Vec::new();
        for t in tags {
            self.bump(*t, -1, &mut calls);
        }
        for c in calls {
            c(w);
        }
    }

    pub fn remove1(&self, w: &World, tag: Name) {
        self.remove(w, tag, 1)
    }

    /// How many held tags are the tag or lie under it, each with its own count (GetTagCount).
    pub fn total(&self, tag: Name) -> i64 {
        self.under.borrow().get(&tag).copied().unwrap_or(0)
    }

    pub fn has(&self, tag: Name) -> bool {
        self.under.borrow().contains_key(&tag)
    }

    pub fn has_str(&self, tag: &str) -> bool {
        self.has(Name::new(tag))
    }

    pub fn has_exact(&self, tag: Name) -> bool {
        self.count.borrow().contains_key(&tag)
    }

    pub fn has_any(&self, wanted: &[Name]) -> bool {
        wanted.iter().any(|w| self.has(*w))
    }

    pub fn has_all(&self, wanted: &[Name]) -> bool {
        wanted.iter().all(|w| self.has(*w))
    }

    pub fn all(&self) -> Vec<Name> {
        self.count.borrow().keys().copied().collect()
    }
}
