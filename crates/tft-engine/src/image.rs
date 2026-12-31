//! The game's scripts and data (the data folder's image/), loaded for the engine: classes with their parents, fields and
//! functions; structs; enums; the default object of every class; the data objects; the curve tables.

use std::cell::RefCell;
use crate::fx::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use flate2::read::GzDecoder;
use crate::fx::IndexMap;
use serde_json::Value as J;

use crate::value::*;

/// A type descriptor of the image: ["StructProperty", "GameplayTag"], ["IntProperty"], ...
#[derive(Clone, Debug)]
pub struct Td {
    pub kind: Name,
    pub sub: Option<Name>,
}

impl Td {
    pub fn from_json(j: &J) -> Option<Td> {
        let a = j.as_array()?;
        let kind = a.first()?.as_str()?;
        Some(Td { kind: Name::new(kind), sub: a.get(1).and_then(J::as_str).map(Name::new) })
    }
}

/// A class as the image has it (shared by every thread: never written).
pub struct ClassData {
    pub name: Name,
    pub sup: Option<Name>,
    pub native: bool,
    pub props: Vec<(Name, Option<Td>)>,
    pub funcs: HashMap<Name, FuncData>,
}

/// A class for one thread's engine: the shared class with its functions as this thread runs them.
pub struct ClassDef {
    pub name: Name,
    pub sup: Option<Name>,
    pub native: bool,
    pub props: Vec<(Name, Option<Td>)>,
    pub funcs: HashMap<Name, Rc<FuncDef>>,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: Name,
    pub td: Option<Td>,
    pub flags: u64,
}

/// A function as the image has it (shared by every thread: never written).
pub struct FuncData {
    pub class: Name,
    pub name: Name,
    pub native: bool,
    pub params: Vec<Param>,
    pub locals: Vec<(Name, Option<Td>)>,
    /// the statements as stored: compiled by each thread's interpreter on first run
    pub raw_code: J,
    pub types: HashMap<Name, Option<Td>>,
}

/// A function for one thread's engine: the shared function, its compiled statements and call facts. Reads of the
/// shared fields (fdef.params, fdef.raw_code ...) go through to the image's data.
pub struct FuncDef {
    pub d: &'static FuncData,
    pub compiled: RefCell<Option<Rc<crate::vm::Code>>>,
    /// what the interpreter needs to know to call it, worked out on the first call
    pub facts: RefCell<Option<Rc<crate::vm::Facts>>>,
}

impl std::ops::Deref for FuncDef {
    type Target = FuncData;
    fn deref(&self) -> &FuncData {
        self.d
    }
}

pub struct StructDef {
    pub sup: Option<Name>,
    pub props: Vec<(Name, Option<Td>)>,
}

const INT_KINDS: [&str; 10] = [
    "IntProperty",
    "Int32Property",
    "UInt32Property",
    "Int64Property",
    "UInt64Property",
    "Int16Property",
    "UInt16Property",
    "Int8Property",
    "ByteProperty",
    "EnumProperty",
];

pub fn default_image_dir() -> PathBuf {
    tft_match::data_dir().join("image")
}

fn load_gz(path: &Path) -> J {
    let f = File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut s = String::new();
    GzDecoder::new(f).read_to_string(&mut s).expect("gzip");
    serde_json::from_str(&s).expect("image json")
}

/// The image's data: read from the files once a process and shared by every thread's engine (it is never
/// written; what a thread makes of it, its objects, compiled scripts and caches, is that thread's Image).
pub struct ImageData {
    pub class_data: HashMap<Name, ClassData>,
    /// The classes in the image's own order.
    pub class_order: Vec<Name>,
    pub structs: HashMap<Name, StructDef>,
    pub enums: HashMap<Name, IndexMap<String, String>>,
    pub enum_value: HashMap<Name, HashMap<String, i64>>,
    pub cdo_path: HashMap<Name, Name>,
    pub raw: HashMap<Name, J>,
    /// the data objects' paths in the image's own order
    pub raw_order: Vec<Name>,
    pub curves: HashMap<Name, J>,
    /// The classes whose name another class of the image answers (an item's Radiant copy of its plain ability), by their paths:
    /// "name", "class" (its scripts), "objects", and "own", the answering class. The engine runs none of them.
    pub twins: J,
}

/// One thread's view of the image: the shared data (reached through Deref: image.raw, image.curves ...), the
/// classes with this thread's functions, and the caches of what the engine made of the data.
pub struct Image {
    pub shared: &'static ImageData,
    pub classes: HashMap<Name, ClassDef>,
    objects: RefCell<HashMap<Name, ObjRef>>,
    chains: RefCell<HashMap<Name, Rc<Vec<Name>>>>,
    funcs: RefCell<HashMap<(Name, Name), Option<Rc<FuncDef>>>>,
    ptypes: RefCell<HashMap<Name, Rc<HashMap<Name, Option<Td>>>>>,
    stypes: RefCell<HashMap<Name, (Rc<HashMap<Name, Option<Td>>>, Rc<Vec<Name>>)>>,
    class_defaults: RefCell<HashMap<Name, Rc<Fields>>>,
    empty: Rc<Fields>,
    /// what is worked out from the image's own data once for every world (see `memo`)
    memo: RefCell<HashMap<&'static str, Rc<dyn std::any::Any>>>,
}

fn props_of(j: &J) -> Vec<(Name, Option<Td>)> {
    j.as_array()
        .map(|a| {
            a.iter()
                .map(|p| (Name::new(p[0].as_str().unwrap()), Td::from_json(&p[1])))
                .collect()
        })
        .unwrap_or_default()
}

/// Let go of what this view made. Its data objects name each other (a part's `outer` is its owner, whose fields hold
/// the part) and a world writes its own objects into them (written_objects): Rc circles that outlive the view. The shared
/// ImageData is not touched.
impl Drop for Image {
    fn drop(&mut self) {
        let objects = std::mem::take(&mut *self.objects.borrow_mut());
        for o in objects.values() {
            o.clear();
            o.set_defaults(self.empty.clone());
        }
        drop(objects);
        self.funcs.borrow_mut().clear();
        self.class_defaults.borrow_mut().clear();
        self.memo.borrow_mut().clear();
        self.chains.borrow_mut().clear();
        self.ptypes.borrow_mut().clear();
        self.stypes.borrow_mut().clear();
    }
}

impl std::ops::Deref for Image {
    type Target = ImageData;
    fn deref(&self) -> &ImageData {
        self.shared
    }
}

impl ImageData {
    /// The default image's data, read once for the whole process (every thread's engine shares it).
    pub fn shared_default() -> &'static ImageData {
        static D: std::sync::OnceLock<&'static ImageData> = std::sync::OnceLock::new();
        D.get_or_init(|| Box::leak(Box::new(ImageData::load(&default_image_dir()))))
    }

    pub fn load(folder: &Path) -> ImageData {
        let mut s = load_gz(&folder.join("scripts.json.gz"));
        let mut twins = s.get_mut("twins").map(J::take).unwrap_or(J::Null);
        for t in twins.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
            t["own"] = s["classes"][t["name"].as_str().unwrap_or("")].clone();
        }
        let mut classes = HashMap::default();
        let mut class_order = Vec::new();
        for (cname, c) in s["classes"].as_object().unwrap() {
            if c.is_null() || c.as_object().map_or(true, |o| o.is_empty()) {
                continue;
            }
            let name = Name::new(cname);
            let mut funcs = HashMap::default();
            if let Some(fs) = c["funcs"].as_object() {
                for (fname, f) in fs {
                    let params: Vec<Param> = f["params"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .map(|p| Param {
                                    name: Name::new(p[0].as_str().unwrap()),
                                    td: Td::from_json(&p[1]),
                                    flags: p[2].as_u64().unwrap_or(0),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let locals = props_of(&f["locals"]);
                    let mut types: HashMap<Name, Option<Td>> = HashMap::default();
                    for p in &params {
                        types.insert(p.name, p.td.clone());
                    }
                    for (n, td) in &locals {
                        types.insert(*n, td.clone());
                    }
                    funcs.insert(
                        Name::new(fname),
                        FuncData {
                            class: name,
                            name: Name::new(fname),
                            native: f["native"].as_bool().unwrap_or(false),
                            params,
                            locals,
                            raw_code: f.get("code").cloned().unwrap_or(J::Null),
                            types,
                        },
                    );
                }
            }
            class_order.push(name);
            classes.insert(
                name,
                ClassData {
                    name,
                    sup: c["super"].as_str().map(Name::new),
                    native: c["native"].as_bool().unwrap_or(false),
                    props: props_of(&c["props"]),
                    funcs,
                },
            );
        }
        // an anvil's class, which the image's class list leaves out: a character, so a script's cast of an anvil to TFTActor
        // holds (GA_NestingAnvils_C)
        let anvil = Name::new("TFTArmoryKey");
        if !classes.contains_key(&anvil) {
            class_order.push(anvil);
            classes.insert(anvil, ClassData { name: anvil, sup: Some(Name::new("TFTCharacter")), native: true, props: Vec::new(), funcs: HashMap::default() });
        }
        let mut structs = HashMap::default();
        for (sname, st) in s["structs"].as_object().unwrap() {
            if st.is_null() || st.as_object().map_or(true, |o| o.is_empty()) {
                continue;
            }
            structs.insert(Name::new(sname), StructDef { sup: st["super"].as_str().map(Name::new), props: props_of(&st["props"]) });
        }
        let mut enums = HashMap::default();
        let mut enum_value = HashMap::default();
        for (ename, table) in s["enums"].as_object().unwrap() {
            let t: IndexMap<String, String> =
                table.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_owned())).collect();
            enum_value.insert(Name::new(ename), t.iter().map(|(v, text)| (text.clone(), v.parse::<i64>().unwrap_or(0))).collect());
            enums.insert(Name::new(ename), t);
        }
        let cdo_path = s["cdo"].as_object().unwrap().iter().map(|(k, v)| (Name::new(k), Name::new(v.as_str().unwrap()))).collect();
        let objs = load_gz(&folder.join("objects.json.gz"));
        let mut raw_order: Vec<Name> = Vec::new();
        let raw: HashMap<Name, J> = match objs {
            J::Object(mut o) => match o.remove("objects") {
                Some(J::Object(m)) => m
                    .into_iter()
                    .map(|(k, v)| {
                        let n = Name::new(&k);
                        raw_order.push(n);
                        (n, v)
                    })
                    .collect(),
                _ => HashMap::default(),
            },
            _ => HashMap::default(),
        };
        let curves = match load_gz(&folder.join("curves.json.gz")) {
            J::Object(mut o) => match o.remove("tables") {
                Some(J::Object(m)) => m.into_iter().map(|(k, v)| (Name::new(&k), v)).collect(),
                _ => HashMap::default(),
            },
            _ => HashMap::default(),
        };
        ImageData { class_data: classes, class_order, structs, enums, enum_value, cdo_path, raw, raw_order, curves, twins }
    }
}

impl Image {
    /// The default image for this thread's engine: the process's shared data, read the first time any thread asks.
    pub fn load_default() -> Image {
        Image::from_shared(ImageData::shared_default())
    }

    /// An image read from a folder of its own (its data is kept for the rest of the process, read once a folder).
    pub fn load(folder: &Path) -> Image {
        static BY_FOLDER: std::sync::Mutex<Option<HashMap<std::path::PathBuf, &'static ImageData>>> = std::sync::Mutex::new(None);
        let key = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        let mut m = BY_FOLDER.lock().unwrap_or_else(|e| e.into_inner());
        let shared: &'static ImageData = *m.get_or_insert_with(HashMap::default).entry(key).or_insert_with(|| Box::leak(Box::new(ImageData::load(folder))));
        drop(m);
        Image::from_shared(shared)
    }

    pub fn from_shared(shared: &'static ImageData) -> Image {
        let classes = shared
            .class_data
            .iter()
            .map(|(n, c)| {
                let funcs = c.funcs.iter().map(|(f, d)| (*f, Rc::new(FuncDef { d, compiled: RefCell::new(None), facts: RefCell::new(None) }))).collect();
                (*n, ClassDef { name: c.name, sup: c.sup, native: c.native, props: c.props.clone(), funcs })
            })
            .collect();
        Image {
            shared,
            classes,
            objects: RefCell::new(HashMap::default()),
            chains: RefCell::new(HashMap::default()),
            funcs: RefCell::new(HashMap::default()),
            ptypes: RefCell::new(HashMap::default()),
            stypes: RefCell::new(HashMap::default()),
            class_defaults: RefCell::new(HashMap::default()),
            empty: Rc::new(IndexMap::default()),
            memo: RefCell::new(HashMap::default()),
        }
    }

    /// The classes a class's own scripts and defaults name (an ability: the effects it can apply, World::pop_tied).
    pub fn named_classes(&self, cls: Name) -> Rc<std::collections::HashSet<Name>> {
        fn walk(j: &J, out: &mut std::collections::HashSet<Name>) {
            match j {
                J::Array(a) => a.iter().for_each(|x| walk(x, out)),
                J::Object(o) => {
                    if let Some(c) = o.get("@c").and_then(J::as_str) {
                        out.insert(Name::new(c));
                    }
                    o.values().for_each(|x| walk(x, out));
                }
                _ => {}
            }
        }
        let known = self.memo("named classes", RefCell::<std::collections::HashMap<Name, Rc<std::collections::HashSet<Name>>>>::default);
        if let Some(x) = known.borrow().get(&cls) {
            return x.clone();
        }
        let mut out = Default::default();
        for c in self.chain(cls).iter() {
            for f in self.shared.class_data.get(c).into_iter().flat_map(|d| d.funcs.values()) {
                walk(&f.raw_code, &mut out);
            }
            if let Some(d) = self.shared.cdo_path.get(c).and_then(|p| self.shared.raw.get(p)) {
                walk(d, &mut out);
            }
        }
        let out = Rc::new(out);
        known.borrow_mut().insert(cls, out.clone());
        out
    }

    /// The units' data that bring this effect along (AbilityComponent.Effects: "DA_X"), when nothing else in the image names it:
    /// nobody else can have it. None: some other object or script names it, or no unit's data does.
    pub fn only_borne_by(&self, cls: Name) -> Option<Rc<std::collections::HashSet<String>>> {
        fn names(j: &J, cls: &str) -> bool {
            match j {
                J::Array(a) => a.iter().any(|x| names(x, cls)),
                J::Object(o) => o.get("@c").and_then(J::as_str) == Some(cls) || o.values().any(|x| names(x, cls)),
                _ => false,
            }
        }
        type Bearers = Option<Rc<std::collections::HashSet<String>>>;
        let known = self.memo("only borne by", RefCell::<std::collections::HashMap<Name, Bearers>>::default);
        if let Some(x) = known.borrow().get(&cls) {
            return x.clone();
        }
        let brings = |j: &J| j["class"] == "TFTAbilityDataComponent" && names(&j["props"]["Effects"], cls.as_str());
        let asset = |p: &Name| p.as_str().rsplit('/').next().and_then(|x| x.split('.').next()).unwrap_or_default().to_string();
        let by: std::collections::HashSet<String> = self.shared.raw.iter().filter(|(_, j)| brings(j)).map(|(p, _)| asset(p)).collect();
        let elsewhere = || {
            self.shared.raw.values().any(|j| !brings(j) && names(&j["props"], cls.as_str()))
                || self.shared.class_data.iter().any(|(c, d)| *c != cls && d.funcs.values().any(|f| names(&f.raw_code, cls.as_str())))
        };
        let out = (!by.is_empty() && !elsewhere()).then(|| Rc::new(by));
        known.borrow_mut().insert(cls, out.clone());
        out
    }

    /// Something worked out from the image's data alone (the same for every world), made the first time it is
    /// asked for and kept: indexes of the data, lists the engine looks up again and again.
    pub fn memo<T: 'static>(&self, key: &'static str, make: impl FnOnce() -> T) -> Rc<T> {
        if let Some(p) = self.memo.borrow().get(key) {
            if let Ok(t) = p.clone().downcast::<T>() {
                return t;
            }
        }
        let t = Rc::new(make());
        self.memo.borrow_mut().insert(key, t.clone());
        t
    }

    // ---- classes
    /// The class and its parents, nearest first.
    pub fn chain(&self, cls: Name) -> Rc<Vec<Name>> {
        if let Some(c) = self.chains.borrow().get(&cls) {
            return c.clone();
        }
        let mut c = Vec::new();
        let mut x = Some(cls);
        while let Some(n) = x {
            if !self.classes.contains_key(&n) || c.contains(&n) {
                break;
            }
            c.push(n);
            x = self.classes[&n].sup;
        }
        let c = Rc::new(c);
        self.chains.borrow_mut().insert(cls, c.clone());
        c
    }

    pub fn is_a(&self, cls: Name, base: Name) -> bool {
        cls == base || self.chain(cls).contains(&base)
    }

    pub fn is_a_str(&self, cls: Name, base: &str) -> bool {
        self.is_a(cls, Name::new(base))
    }

    /// (declaring class, function) of the nearest declaration up the class chain.
    pub fn find_function(&self, cls: Name, fname: Name) -> Option<Rc<FuncDef>> {
        if let Some(f) = self.funcs.borrow().get(&(cls, fname)) {
            return f.clone();
        }
        let mut found = None;
        for c in self.chain(cls).iter() {
            if let Some(f) = self.classes[c].funcs.get(&fname) {
                found = Some(f.clone());
                break;
            }
        }
        self.funcs.borrow_mut().insert((cls, fname), found.clone());
        found
    }

    pub fn function(&self, cls: Name, fname: Name) -> Option<Rc<FuncDef>> {
        self.classes.get(&cls).and_then(|c| c.funcs.get(&fname).cloned())
    }

    /// The fields of a class, parents included, in their order (the base class's first, a field declared again keeping
    /// its first place).
    pub fn prop_order(&self, cls: Name) -> Vec<(Name, Option<Td>)> {
        let mut out: Vec<(Name, Option<Td>)> = Vec::new();
        for c in self.chain(cls).iter().rev() {
            for (n, td) in &self.classes[c].props {
                match out.iter_mut().find(|(m, _)| m == n) {
                    Some(x) => x.1 = td.clone(),
                    None => out.push((*n, td.clone())),
                }
            }
        }
        out
    }

    /// {field: type} of a class, parents included.
    pub fn prop_types(&self, cls: Name) -> Rc<HashMap<Name, Option<Td>>> {
        if let Some(t) = self.ptypes.borrow().get(&cls) {
            return t.clone();
        }
        let mut t = HashMap::default();
        for c in self.chain(cls).iter().rev() {
            for (n, td) in &self.classes[c].props {
                t.insert(*n, td.clone());
            }
        }
        let t = Rc::new(t);
        self.ptypes.borrow_mut().insert(cls, t.clone());
        t
    }

    fn struct_info(&self, sname: Name) -> (Rc<HashMap<Name, Option<Td>>>, Rc<Vec<Name>>) {
        if let Some(x) = self.stypes.borrow().get(&sname) {
            return x.clone();
        }
        let mut seen = Vec::new();
        let mut x = Some(sname);
        while let Some(n) = x {
            if !self.structs.contains_key(&n) || seen.contains(&n) {
                break;
            }
            seen.push(n);
            x = self.structs[&n].sup;
        }
        let mut t = HashMap::default();
        let mut order = Vec::new();
        for s in seen.iter().rev() {
            for (p, td) in &self.structs[s].props {
                t.insert(*p, td.clone());
                order.push(*p);
            }
        }
        let r = (Rc::new(t), Rc::new(order));
        self.stypes.borrow_mut().insert(sname, r.clone());
        r
    }

    pub fn struct_types(&self, sname: Name) -> Rc<HashMap<Name, Option<Td>>> {
        self.struct_info(sname).0
    }

    pub fn struct_order(&self, sname: Name) -> Rc<Vec<Name>> {
        self.struct_info(sname).1
    }

    // ---- default values by type
    pub fn default(&self, td: Option<&Td>) -> Value {
        let Some(td) = td else { return Value::None };
        let k = td.kind.as_str();
        match k {
            "BoolProperty" => Value::Bool(false),
            "FloatProperty" | "DoubleProperty" => Value::Float(0.0),
            "NameProperty" => Value::str("None"),
            "StrProperty" | "TextProperty" | "Utf8StrProperty" => Value::str(""),
            "ArrayProperty" | "SetProperty" | "MulticastInlineDelegateProperty" | "MulticastDelegateProperty"
            | "MulticastSparseDelegateProperty" => Value::new_list(Vec::new()),
            "MapProperty" => Value::new_map(IndexMap::default()),
            "StructProperty" => self.struct_default(td.sub),
            _ if INT_KINDS.contains(&k) => Value::Int(0),
            _ => Value::None,
        }
    }

    pub fn default_of_kind(&self, kind: &str) -> Value {
        self.default(Some(&Td { kind: Name::new(kind), sub: None }))
    }

    pub fn struct_default(&self, sname: Option<Name>) -> Value {
        let mut f: Fields = IndexMap::default();
        match sname.map(|n| n.as_str()) {
            Some("GameplayTag") => {
                f.insert(crate::n!("TagName"), Value::str("None"));
            }
            Some("GameplayTagContainer") => {
                f.insert(crate::n!("GameplayTags"), Value::new_list(vec![]));
                f.insert(crate::n!("ParentTags"), Value::new_list(vec![]));
            }
            Some(
                "Vector" | "Vector_NetQuantize" | "Vector_NetQuantize10" | "Vector_NetQuantize100"
                | "Vector_NetQuantizeNormal",
            ) => {
                f.insert(crate::n!("X"), Value::Float(0.0));
                f.insert(crate::n!("Y"), Value::Float(0.0));
                f.insert(crate::n!("Z"), Value::Float(0.0));
            }
            Some("Rotator") => {
                f.insert(crate::n!("Pitch"), Value::Float(0.0));
                f.insert(crate::n!("Yaw"), Value::Float(0.0));
                f.insert(crate::n!("Roll"), Value::Float(0.0));
            }
            Some("") | None => {}
            Some(s) => {
                f.insert(crate::n!("@s"), Value::str(s));
            }
        }
        Value::new_struct(f)
    }

    pub fn member_default(&self, sname: Option<Name>, member: Name) -> Value {
        match sname {
            Some(s) if !s.as_str().is_empty() => {
                let t = self.struct_types(s);
                self.default(t.get(&member).and_then(|x| x.as_ref()))
            }
            _ => Value::None,
        }
    }

    // ---- values of the image into values of the engine
    pub fn conv(&self, v: &J) -> Value {
        match v {
            J::Null => Value::None,
            J::Bool(b) => Value::Bool(*b),
            J::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Value::Int(i)
                } else if let Some(u) = n.as_u64() {
                    Value::Int(u as i64)
                } else {
                    Value::Float(n.as_f64().unwrap())
                }
            }
            J::String(s) => Value::str(s),
            J::Array(a) => Value::new_list(a.iter().map(|x| self.conv(x)).collect()),
            J::Object(o) => {
                if let Some(p) = o.get("@o") {
                    return match p.as_str().and_then(|p| self.object(Name::new(p))) {
                        Some(obj) => Value::Obj(obj),
                        None => Value::None,
                    };
                }
                if let Some(c) = o.get("@c") {
                    return Value::Class(Name::new(c.as_str().unwrap_or("")));
                }
                if let Some(s) = o.get("@soft") {
                    return Value::Soft(Name::new(s.as_str().unwrap_or("")));
                }
                if let Some(f) = o.get("@f") {
                    return Value::Field(Name::new(f[0].as_str().unwrap_or("")), Name::new(f[1].as_str().unwrap_or("")));
                }
                if let Some(m) = o.get("@map") {
                    let mut out = IndexMap::default();
                    for pair in m.as_array().unwrap() {
                        out.insert(freeze(&self.conv(&pair[0])), self.conv(&pair[1]));
                    }
                    return Value::new_map(out);
                }
                if let Some(s) = o.get("@set") {
                    return Value::new_list(s.as_array().unwrap().iter().map(|x| self.conv(x)).collect());
                }
                if let Some(s) = o.get("@struct") {
                    return Value::Class(Name::new(s.as_str().unwrap_or("")));
                }
                if let Some(f) = o.get("@func") {
                    return Value::Func(Name::new(f[0].as_str().unwrap_or("")), Name::new(f[1].as_str().unwrap_or("")));
                }
                Value::new_struct(o.iter().map(|(k, x)| (Name::new(k), self.conv(x))).collect())
            }
        }
    }

    /// The data object at a path of the image (made on first use, then shared).
    pub fn object(&self, path: Name) -> Option<ObjRef> {
        if let Some(o) = self.objects.borrow().get(&path) {
            return Some(o.clone());
        }
        let raw = self.raw.get(&path)?;
        let p = path.as_str();
        let short = p.rsplit('.').next().unwrap_or(p);
        let o = Obj::new(Name::new(raw["class"].as_str().unwrap_or("")), Name::new(short), self.empty.clone(), None, Some(path));
        self.objects.borrow_mut().insert(path, o.clone()); // before its fields: objects name each other
        let defaults: Fields = raw
            .get("props")
            .and_then(J::as_object)
            .map(|m| m.iter().map(|(k, x)| (Name::new(k), self.conv(x))).collect())
            .unwrap_or_default();
        o.set_defaults(Rc::new(defaults));
        if let Some(outer) = raw.get("outer").and_then(J::as_str) {
            let on = Name::new(outer);
            if self.raw.contains_key(&on) {
                *o.outer.borrow_mut() = self.object(on);
            }
        }
        Some(o)
    }

    /// The image's objects holding a world's own state (engine state, event-graph variables, or a field that holds an
    /// object with no image path, like an actor) (own fields set, engine state or event-graph variables): what
    /// a world leaves on the shared data, seen by the next world on the same image (a check of repeatability).
    pub fn written_objects(&self) -> Vec<(Name, Vec<Name>)> {
        let mut out: Vec<(Name, Vec<Name>)> = self
            .objects
            .borrow()
            .iter()
            .map(|(p, o)| {
                let d = o.defaults();
                // a field holding a world's object, an engine-own field, or a field no longer what its default is (a
                // list or struct read from the defaults is copied into the object's own fields, then changed in place)
                let odd = |k: &Name, v: &Value| holds_world_object(v, 0) || k.as_str().starts_with('@') || d.get(k).is_some_and(|dv| !deep_same(v, dv, 0));
                let keys: Vec<Name> = o.props().iter().filter(|(k, v)| odd(k, v)).map(|(k, _)| *k).collect();
                let state = (!o.n.borrow().is_none() && o.n.borrow().as_ext().and_then(crate::value::ext_as::<crate::chrono::Program>).is_none()) || o.uber.borrow().is_some();
                (*p, keys, state)
            })
            .filter(|(_, keys, state)| *state || !keys.is_empty())
            .map(|(p, keys, _)| (p, keys))
            .collect();
        out.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        out
    }

    pub fn object_str(&self, path: &str) -> Option<ObjRef> {
        self.object(Name::new(path))
    }

    /// The fields of the class's default object (shared: never written).
    pub fn class_defaults(&self, cls: Name) -> Rc<Fields> {
        if let Some(d) = self.class_defaults.borrow().get(&cls) {
            return d.clone();
        }
        let d = match self.cdo_path.get(&cls).and_then(|p| self.object(*p)) {
            Some(o) => o.defaults(),
            None => self.empty.clone(),
        };
        self.class_defaults.borrow_mut().insert(cls, d.clone());
        d
    }

    pub fn cdo(&self, cls: Name) -> Option<ObjRef> {
        self.cdo_path.get(&cls).and_then(|p| self.object(*p))
    }

    /// A new object of a class, with the class's default values behind it.
    pub fn new_obj(&self, cls: Name, oname: Name, outer: Option<ObjRef>) -> ObjRef {
        Obj::new(cls, oname, self.class_defaults(cls), outer, None)
    }

    // ---- curve tables
}

impl ImageData {
    /// A curve table's row at x (see `eval_curve`); None if no such row.
    pub fn curve(&self, table: Name, row: &str, x: f64) -> Option<f64> {
        let t = self.curves.get(&table)?;
        let r = t.get(row)?;
        let keys = r.get("keys")?.as_array()?;
        if keys.is_empty() {
            return None;
        }
        let k = |i: usize| (keys[i][0].as_f64().unwrap(), keys[i][1].as_f64().unwrap());
        Some(eval_curve(keys.len(), k, r.get("interp").and_then(J::as_i64) == Some(1), x))
    }
}

/// A curve row's n keys (time, value; 32-bit floats) at x: x as a 32-bit float; at or before the first key its value, at or
/// after the last key its value (every curve of the image extrapolates as a constant); between two keys the left
/// one's value when the row is stepped or the keys share a time, else in single precision, one rounding a step:
/// alpha = (x - x0) / (x1 - x0), y0 + alpha * (y1 - y0) (a multiply and an add, not fused); 0 added last.
pub fn eval_curve(n: usize, key: impl Fn(usize) -> (f64, f64), stepped: bool, x: f64) -> f64 {
    let x = f32r(x);
    let (x0, y0) = key(0);
    let last = key(n - 1);
    let v = if x <= x0 {
        y0
    } else if x >= last.0 {
        last.1
    } else {
        let mut v = last.1;
        for i in 0..n - 1 {
            let (x0, y0) = key(i);
            let (x1, y1) = key(i + 1);
            if x < x1 {
                let diff = f32r(x1 - x0);
                v = if stepped || !(diff > 0.0) {
                    y0
                } else {
                    let alpha = f32r(f32r(x - x0) / diff);
                    f32r(y0 + f32r(alpha * f32r(y1 - y0)))
                };
                break;
            }
        }
        v
    };
    v + 0.0
}

#[cfg(test)]
mod tests {
    use super::eval_curve;

    /// A rich curve with linear keys.
    const XAYAH: [(f64, f64); 3] = [(-1.899999976158142, 0.800000011920929), (1.0, 0.800000011920929), (5.099999904632568, 0.29999998211860657)];

    #[test]
    fn a_curve_is_worked_out_in_single_precision_as_the_game_does() {
        let k = |i: usize| XAYAH[i];
        // a double-precision line (multiply before divide) would give 0.714634120464325 here, one float step lower
        assert_eq!(eval_curve(3, k, false, 1.7000000476837158), 0.7146341800689697);
        assert_eq!(eval_curve(3, k, false, 1.7), 0.7146341800689697);
        assert_eq!(eval_curve(3, k, false, 1.5), 0.7390244007110596);
        assert_eq!(eval_curve(3, k, false, 0.5), 0.800000011920929);
        assert_eq!(eval_curve(3, k, false, 7.0), 0.29999998211860657);
        let eh = [(1.0, 100.0), (6.0, 95.0), (7.0, 90.0)];
        assert_eq!(eval_curve(3, |i| eh[i], true, 6.5), 95.0);
        assert_eq!(eval_curve(3, |i| eh[i], false, 6.5), 92.5);
    }
}

/// A value holds an object that is not the image's own (no path: a world's actor, ability, task ...).
fn holds_world_object(v: &Value, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }
    match v {
        Value::Obj(o) => o.path.is_none(),
        Value::List(l) => l.borrow().iter().any(|x| holds_world_object(x, depth + 1)),
        Value::Struct(s) => s.borrow().values().any(|x| holds_world_object(x, depth + 1)),
        Value::Map(m) => m.borrow().values().any(|x| holds_world_object(x, depth + 1)),
        Value::Delegate(Some(o), _) => o.path.is_none(),
        _ => false,
    }
}

/// Two values the same, lists, structs and maps item by item, objects by identity (a check of repeatability).
pub fn deep_same(a: &Value, b: &Value, depth: usize) -> bool {
    if depth > 8 {
        return true;
    }
    match (a, b) {
        (Value::List(x), Value::List(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| deep_same(p, q, depth + 1))
        }
        (Value::Struct(x), Value::Struct(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().all(|(k, p)| y.get(k).is_some_and(|q| deep_same(p, q, depth + 1)))
        }
        (Value::Map(x), Value::Map(y)) => {
            let (x, y) = (x.borrow(), y.borrow());
            x.len() == y.len() && x.iter().all(|(k, p)| y.get(k).is_some_and(|q| deep_same(p, q, depth + 1)))
        }
        (Value::Obj(x), Value::Obj(y)) => Rc::ptr_eq(x, y),
        (Value::Float(x), Value::Float(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => crate::py::same(a, b),
    }
}
