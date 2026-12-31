//! Interned names (unit data, charms, tags): a `Name` is a small number, compared and hashed for free; the
//! text is kept once for the whole process.
//!
//! The process-wide table sits behind a lock; every thread keeps its own copy of what it has asked for so far
//! (a text's number, a number's text), so a name asked for again costs one hash of its text and no lock.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::sync::{OnceLock, RwLock};

use crate::fx::FxBuild;

#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Name(pub u32);

struct Table {
    ids: HashMap<&'static str, u32, FxBuild>,
    texts: Vec<&'static str>,
}

fn table() -> &'static RwLock<Table> {
    static T: OnceLock<RwLock<Table>> = OnceLock::new();
    T.get_or_init(|| RwLock::new(Table { ids: HashMap::default(), texts: Vec::new() }))
}

const FAST: usize = 4096;

thread_local! {
    static IDS: RefCell<HashMap<&'static str, u32, FxBuild>> = RefCell::new(HashMap::default());
    static TEXTS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    /// the last name asked for by each text's address and length; always checked against the text itself, so a
    /// reused address with other text only falls through to the table
    static RECENT: RefCell<Vec<(usize, usize, u32)>> = const { RefCell::new(Vec::new()) };
}

impl Name {
    /// The name for a text, made the first time it is asked for.
    pub fn new(text: &str) -> Name {
        let at = text.as_ptr() as usize;
        let slot = ((at >> 3) ^ (at >> 15) ^ text.len()) & (FAST - 1);
        let hit = RECENT.with(|r| {
            let r = r.borrow();
            match r.get(slot) {
                Some(&(p, l, id)) if p == at && l == text.len() => Some(id),
                _ => None,
            }
        });
        if let Some(id) = hit {
            if Name(id).as_str() == text {
                return Name(id);
            }
        }
        let id = match IDS.with(|m| m.borrow().get(text).copied()) {
            Some(id) => id,
            None => {
                let (id, leaked) = Name::global(text);
                IDS.with(|m| m.borrow_mut().insert(leaked, id));
                id
            }
        };
        RECENT.with(|r| {
            let mut r = r.borrow_mut();
            if r.is_empty() {
                r.resize(FAST, (0, 0, 0));
            }
            r[slot] = (at, text.len(), id);
        });
        Name(id)
    }

    fn global(text: &str) -> (u32, &'static str) {
        {
            let t = table().read().unwrap();
            if let Some((&k, &id)) = t.ids.get_key_value(text) {
                return (id, k);
            }
        }
        let mut t = table().write().unwrap();
        if let Some((&k, &id)) = t.ids.get_key_value(text) {
            return (id, k);
        }
        let leaked: &'static str = Box::leak(text.to_owned().into_boxed_str());
        let id = t.texts.len() as u32;
        t.texts.push(leaked);
        t.ids.insert(leaked, id);
        (id, leaked)
    }

    pub fn as_str(self) -> &'static str {
        let i = self.0 as usize;
        if let Some(s) = TEXTS.with(|v| v.borrow().get(i).copied()) {
            return s;
        }
        let t = table().read().unwrap();
        let s = t.texts[i];
        TEXTS.with(|v| {
            let mut v = v.borrow_mut();
            let have = v.len();
            v.extend_from_slice(&t.texts[have..]);
        });
        s
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for Name {
    fn from(s: &str) -> Name {
        Name::new(s)
    }
}
