//! An interpreter for compiled Blueprint scripts (Unreal "Kismet" bytecode) as the image holds them. Statements are
//! compiled once into [`Node`] trees (offsets resolved, constants converted) and run with these semantics:
//! - a struct or array is copied when assigned, an object never is;
//! - "Context": the inner expression runs on another object; a null object yields the zero of the expected type;
//! - an event graph ("ubergraph") keeps its variables between runs, per object; an event enters it at an offset;
//! - a native function is looked up in the world's natives by "Class::Function".

use std::cell::{Cell, RefCell};
use crate::fx::HashMap;
use std::rc::Rc;

use crate::fx::IndexMap;
use serde_json::Value as J;

use crate::image::{FuncDef, Td};
use crate::value::*;
use crate::world::World;

/// What a native function gets besides its arguments: the object it is called on, the caller's object, its name.
pub struct Ctx {
    pub obj: Option<ObjRef>,
    pub caller: Option<ObjRef>,
    pub name: Name,
}

pub type NativeFn = fn(&World, &Ctx, &[Value]) -> Value;

/// A callable carried in a multicast delegate list by engine code.
pub struct Callback(pub Box<dyn Fn(&World, &[Value])>);
crate::ext_obj!(Callback, "callback");

#[derive(Debug)]
pub enum ScriptError {
    MissingNative(String),
    Error(String),
}

pub type VmResult<T> = Result<T, ScriptError>;

/// The deepest nesting of script calls before a call is refused as a runaway recursion (World::invoke)
pub const MAX_SCRIPT_DEPTH: usize = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LetKind {
    Copy,
    Plain,
}

#[derive(Debug)]
pub enum Op {
    Local(Name),
    /// a local variable by its number in the function's slots (every function but an event graph)
    Slot(usize, Name),
    Instance(Name),
    Default(Name),
    Let(LetKind),
    LetPersistent(Name),
    CallStatic(Name, Name),
    CallVirtual(Name),
    Context(Option<Name>),
    SelfRef,
    Int(i64),
    Float(f64),
    Bool(bool),
    NoneConst,
    Str(Name),
    ObjectConst(Value),
    StructMember(Name, Option<Name>),
    StructConst(Option<Name>),
    Cast(i64),
    DynamicCast(Option<Name>),
    MetaCast(Option<Name>),
    PassThrough,
    SetArray,
    ArrayConst,
    SetSet,
    SetMap,
    MapConst,
    SwitchValue(usize),
    ArrayGetByRef,
    BindDelegate(Name),
    InstanceDelegate(Name),
    AddMulticast,
    RemoveMulticast,
    ClearMulticast,
    CallMulticast,
    Vector([f64; 3]),
    Rotation([f64; 3]),
    Transform([f64; 10]),
    TextConst,
    SoftObjectConst,
    FieldPathConst,
    PropertyConst(Option<(Name, Name)>),
    Nop,
    Unknown,
    // control
    Jump(u32),
    JumpIfNot(u32),
    PushFlow(u32),
    PopFlow,
    PopFlowIfNot,
    ComputedJump,
    Return,
}

#[derive(Debug)]
pub struct Node {
    pub off: u32,
    pub op: Op,
    pub k: Vec<Node>,
    pub op_name: Name,
    /// a static call's function, looked up the first time the node runs (the image never changes)
    pub fcache: FnCache,
}

#[derive(Default)]
pub struct FnCache(std::cell::OnceCell<Option<Rc<FuncDef>>>);

impl std::fmt::Debug for FnCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FnCache")
    }
}

pub struct Code {
    pub stmts: Vec<Node>,
    pub index: HashMap<u32, usize>,
    /// the local variables' numbers (parameters first, in order); None for an event graph, whose variables
    /// live on in the object between runs and stay a table by name
    pub slots: Option<HashMap<Name, usize>>,
    pub nslots: usize,
}

type SlotMap = RefCell<IndexMap<Name, usize>>;

fn s0(a: &J) -> Name {
    Name::new(a[0][0].as_str().unwrap_or(""))
}

fn floats<const N: usize>(a: &J) -> [f64; N] {
    let mut out = [0.0; N];
    if let Some(v) = a[0].as_array() {
        for (i, x) in v.iter().take(N).enumerate() {
            out[i] = x.as_f64().unwrap_or(0.0);
        }
    }
    out
}

fn compile(w: &World, n: &J, slots: Option<&SlotMap>) -> Node {
    let off = n[0].as_u64().unwrap_or(0) as u32;
    let op_s = n[1].as_str().unwrap_or("");
    let a = &n[2];
    let k: Vec<Node> = n[3].as_array().map(|c| c.iter().map(|x| compile(w, x, slots)).collect()).unwrap_or_default();
    let op = match op_s {
        "LocalVariable" | "LocalOutVariable" => match slots {
            Some(sm) => {
                let name = s0(a);
                let len = sm.borrow().len();
                let i = *sm.borrow_mut().entry(name).or_insert(len);
                Op::Slot(i, name)
            }
            None => Op::Local(s0(a)),
        },
        "InstanceVariable" => Op::Instance(s0(a)),
        "DefaultVariable" => Op::Default(s0(a)),
        "Let" => Op::Let(LetKind::Copy),
        "LetBool" | "LetObj" | "LetWeakObjPtr" | "LetDelegate" | "LetMulticastDelegate" => Op::Let(LetKind::Plain),
        "LetValueOnPersistentFrame" => Op::LetPersistent(s0(a)),
        "FinalFunction" | "LocalFinalFunction" | "CallMath" => {
            Op::CallStatic(Name::new(a[0][0].as_str().unwrap_or("")), Name::new(a[0][1].as_str().unwrap_or("")))
        }
        "VirtualFunction" | "LocalVirtualFunction" => Op::CallVirtual(Name::new(a[0].as_str().unwrap_or(""))),
        "Context" | "Context_FailSilent" | "ClassContext" => {
            Op::Context(a.get(1).and_then(|p| p.get(1)).and_then(J::as_str).map(Name::new))
        }
        "Self" => Op::SelfRef,
        "IntConst" | "ByteConst" | "IntConstByte" | "Int64Const" | "UInt64Const" => Op::Int(a[0].as_i64().unwrap_or(0)),
        "FloatConst" | "DoubleConst" => Op::Float(a[0].as_f64().unwrap_or(0.0)),
        "True" => Op::Bool(true),
        // a bitfield bool's constant (EX_BitFieldConst: the property, then one byte; struct members such as
        // TFTProjectileParams.bReplicated are written so): its value is the byte != 0
        "BitFieldConst" => Op::Bool(a.get(1).and_then(|v| v.as_i64()).unwrap_or(0) != 0),
        "False" => Op::Bool(false),
        "IntZero" => Op::Int(0),
        "IntOne" => Op::Int(1),
        "NoObject" | "NoInterface" | "Nothing" => Op::NoneConst,
        "NameConst" | "StringConst" | "UnicodeStringConst" => Op::Str(Name::new(a[0].as_str().unwrap_or(""))),
        "ObjectConst" => Op::ObjectConst(w.image.conv(&a[0])),
        "StructMemberContext" => Op::StructMember(s0(a), a[0][2].as_str().map(Name::new)),
        "StructConst" => Op::StructConst(a[0].get("@struct").and_then(J::as_str).map(Name::new)),
        "Cast" => Op::Cast(a[0].as_i64().unwrap_or(0)),
        "DynamicCast" => Op::DynamicCast(a[0].get("@c").and_then(J::as_str).map(Name::new)),
        "MetaCast" => Op::MetaCast(a[0].get("@c").and_then(J::as_str).map(Name::new)),
        "ObjToInterfaceCast" | "CrossInterfaceCast" | "InterfaceToObjCast" | "InterfaceContext" | "Skip" => Op::PassThrough,
        "SetArray" => Op::SetArray,
        "ArrayConst" | "SetConst" => Op::ArrayConst,
        "SetSet" => Op::SetSet,
        "SetMap" => Op::SetMap,
        "MapConst" => Op::MapConst,
        "SwitchValue" => Op::SwitchValue(a[0].as_u64().unwrap_or(0) as usize),
        "ArrayGetByRef" => Op::ArrayGetByRef,
        "BindDelegate" => Op::BindDelegate(Name::new(a[0].as_str().unwrap_or(""))),
        "InstanceDelegate" => Op::InstanceDelegate(Name::new(a[0].as_str().unwrap_or(""))),
        "AddMulticastDelegate" => Op::AddMulticast,
        "RemoveMulticastDelegate" => Op::RemoveMulticast,
        "ClearMulticastDelegate" => Op::ClearMulticast,
        "CallMulticastDelegate" => Op::CallMulticast,
        "VectorConst" | "Vector3fConst" => Op::Vector(floats::<3>(a)),
        "RotationConst" => Op::Rotation(floats::<3>(a)),
        "TransformConst" => Op::Transform(floats::<10>(a)),
        "TextConst" => Op::TextConst,
        "SoftObjectConst" => Op::SoftObjectConst,
        "FieldPathConst" => Op::FieldPathConst,
        "PropertyConst" => Op::PropertyConst(
            a[0].as_array().map(|p| (Name::new(p[0].as_str().unwrap_or("")), Name::new(p[2].as_str().unwrap_or("")))),
        ),
        "SkipOffsetConst" => Op::Int(a[0].as_i64().unwrap_or(0)),
        "Assert" | "Tracepoint" | "WireTracepoint" | "Breakpoint" | "InstrumentationEvent" | "DeprecatedOp4A" => Op::Nop,
        "Jump" => Op::Jump(a[0].as_u64().unwrap_or(0) as u32),
        "JumpIfNot" => Op::JumpIfNot(a[0].as_u64().unwrap_or(0) as u32),
        "PushExecutionFlow" => Op::PushFlow(a[0].as_u64().unwrap_or(0) as u32),
        "PopExecutionFlow" => Op::PopFlow,
        "PopExecutionFlowIfNot" => Op::PopFlowIfNot,
        "ComputedJump" => Op::ComputedJump,
        "Return" | "EndOfScript" => Op::Return,
        _ => Op::Unknown,
    };
    Node { off, op, k, op_name: Name::new(op_s), fcache: FnCache::default() }
}

/// One statement or expression compiled on its own, its locals by name (as an event graph's): for checks that run
/// hand-written statements.
pub fn compile_json(w: &World, n: &J) -> Node {
    compile(w, n, None)
}

/// A running function's local variables: by number, or (an event graph's) a table by name.
#[derive(Clone)]
pub enum Locals {
    Map(StructRef),
    Slots(SlotsRef),
}

/// The place an assignment writes, found before its right side runs (World::target): a variable or object field, and
/// the way from it.
struct Target {
    root: Rc<Place>,
    steps: Vec<Step>,
}

enum Step {
    Member(Name, Option<Name>),
    Index(i64),
}

pub struct Frame {
    pub obj: Option<ObjRef>,
    pub cls: Name,
    pub fname: Name,
    pub fdef: Rc<FuncDef>,
    pub locals: Locals,
    pub flow: Vec<u32>,
}

/// FC_NOTHING=1 (stderr, a diagnostic): each place where a script asks something of nothing, once a thread. Scripts
/// hardly ever do so on purpose ("Accessed None" is an error to Unreal), so most of these places show a native that
/// wrongly answers nothing.
fn on_nothing(frame: &Frame, node: &Node) {
    thread_local!(static TOLD: RefCell<std::collections::HashSet<(Name, Name, u32)>> = RefCell::default());
    if TOLD.with(|t| t.borrow_mut().insert((frame.cls, frame.fname, node.off))) {
        let short = |n: &Node| format!("{:?}", n.op).chars().take(110).collect::<String>();
        eprintln!("NOTHING {}.{} 0x{:04x} | {} | {}", frame.cls, frame.fname, node.off, short(&node.k[0]), short(&node.k[1]));
    }
}

thread_local! {
    /// A call of a native by its place in a script (the caller, its function, the first argument's place, the native, which of its
    /// answers): how often it was made, how often the answer was nothing, and what it was asked with last.
    static ANSWERS: RefCell<std::collections::BTreeMap<(String, u32, Name, String), (u64, u64, String)>> = RefCell::default();
}

/// Nothing: no object, an empty list or text, a 0, a false.
fn is_nothing(v: &Value) -> bool {
    match v {
        Value::None => true,
        Value::List(_) => v.items().is_empty(),
        Value::Str(s) => s.as_str().is_empty() || s.as_str() == "None",
        Value::Int(i) => *i == 0,
        Value::Float(f) => *f == 0.0,
        Value::Bool(b) => !b,
        _ => false,
    }
}

fn answered(frame: &Frame, nodes: &[Node], fdef: &Rc<FuncDef>, facts: &Facts, values: &[Value], answer: &Value) {
    let what = |v: &Value| match v {
        Value::Obj(o) => format!("<{}>", o.cls),
        Value::Place(_) => "out".to_string(),
        other => format!("{other:?}").chars().take(40).collect(),
    };
    let asked = || values.iter().map(what).collect::<Vec<_>>().join(", ").chars().take(220).collect::<String>();
    let mut told = |which: String, v: &Value| {
        let at = (format!("{}.{}", frame.cls, frame.fname), nodes.first().map_or(0, |n| n.off), facts.key, which);
        ANSWERS.with(|a| {
            let mut a = a.borrow_mut();
            let e = a.entry(at).or_default();
            e.0 += 1;
            if is_nothing(v) {
                e.1 += 1;
                e.2 = asked();
            }
        });
    };
    if fdef.types.contains_key(&crate::n!("ReturnValue")) || !answer.is_none() {
        told("answer".to_string(), answer);
    }
    for (i, v) in values.iter().enumerate() {
        if let (Value::Place(p), true) = (v, facts.pure_out.get(i).copied().unwrap_or(false)) {
            told(format!("out {i}"), &p.get());
        }
    }
}

/// FC_NOTHING: the calls whose answer was nothing every time (stderr): "ALWAYS times | script | place | native | which | asked with".
/// Many are right (a target gone, a list that is empty before the fight); what a script goes on to use and never gets is a fault.
pub fn nothing_report() {
    ANSWERS.with(|a| {
        for ((script, off, native, which), (n, none, asked)) in a.borrow().iter() {
            eprintln!("{} {n} {none} | {script} | 0x{off:04x} | {native} | {which} | {asked}", if n == none { "ALWAYS" } else { "SOMETIMES" });
        }
    });
}

fn new_slots(n: usize) -> SlotsRef {
    Rc::new(RefCell::new(vec![None; n]))
}

/// A local variable of the frame by name (parameters, outputs, the return value at a call's edges).
fn read_local(code: &Code, locals: &Locals, name: Name) -> Option<Value> {
    match locals {
        Locals::Map(m) => m.borrow().get(&name).cloned(),
        Locals::Slots(t) => code.slots.as_ref().and_then(|sm| sm.get(&name)).and_then(|&i| t.borrow()[i].clone()),
    }
}

fn write_local(code: &Code, locals: &Locals, name: Name, v: Value) {
    match locals {
        Locals::Map(m) => {
            m.borrow_mut().insert(name, v);
        }
        Locals::Slots(t) => {
            if let Some(&i) = code.slots.as_ref().and_then(|sm| sm.get(&name)) {
                t.borrow_mut()[i] = Some(v);
            }
        }
    }
}

/// The call facts of a function, worked out once: its non-return parameters, which ones a native gets as a
/// place (pure outputs), the return parameter, the native's key, whether it is an event graph, the outputs.
pub struct Facts {
    pub params: Vec<(Name, u64)>,
    pub native: bool,
    pub pure_out: Vec<bool>,
    pub ret: Option<Name>,
    pub key: Name,
    pub uber: bool,
    pub outs: Vec<(Name, usize)>,
    /// a native that always writes its outputs (INIT_OUTS): the zero of each output's type goes in before the call
    pub init_outs: bool,
    /// a native that takes an actor back in its pool as none (pool_tested.rs)
    pub pool_tested: bool,
}

/// Natives whose outputs Unreal always writes: the value found, or else the output type's zero (InitializeValue): a
/// map key not found (GenericMap_Find), an index out of range (GenericArray_Get), an empty array
/// (GenericArray_Random's item). The interpreter puts the zero in before the call; the native writes over it when it
/// finds something. (A set's item of an index it has not stays as it was.)
const INIT_OUTS: [&str; 3] = [
    "BlueprintMapLibrary::Map_Find",
    "KismetArrayLibrary::Array_Get",
    "KismetArrayLibrary::Array_Random",
];

fn facts_of(f: &FuncDef) -> Facts {
    let params: Vec<(Name, u64)> = f.params.iter().filter(|p| p.flags & 1 == 0).map(|p| (p.name, p.flags)).collect();
    let pure_out = params.iter().map(|&(_, fl)| f.native && fl & 2 != 0 && fl & 4 == 0).collect();
    let ret = f.params.iter().find(|p| p.flags & 1 != 0).map(|p| p.name);
    let outs = params.iter().enumerate().filter(|(_, (_, fl))| fl & 2 != 0).map(|(i, (n, _))| (*n, i)).collect();
    let key = format!("{}::{}", f.class, f.name);
    Facts {
        pure_out,
        ret,
        init_outs: f.native && INIT_OUTS.contains(&key.as_str()),
        pool_tested: f.native && crate::pool_tested::pool_tested(&key),
        key: Name::new(&key),
        uber: f.name.as_str().starts_with("ExecuteUbergraph"),
        native: f.native,
        outs,
        params,
    }
}

/// A function call and nothing around it, on another object too
fn is_call(n: &Node) -> bool {
    match &n.op {
        Op::CallStatic(..) | Op::CallVirtual(_) => true,
        Op::Context(_) => n.k.get(1).is_some_and(is_call),
        _ => false,
    }
}

fn is_lvalue(op: &Op) -> bool {
    matches!(op, Op::Local(_) | Op::Slot(..) | Op::Instance(_) | Op::StructMember(..) | Op::ArrayGetByRef | Op::Context(_) | Op::Default(_))
}

fn new_locals() -> StructRef {
    Rc::new(RefCell::new(IndexMap::default()))
}


thread_local! {
    /// What the fights use: "kind, tab, name" -> uses. None (the default) counts nothing.
    pub static LIVE: RefCell<Option<std::collections::HashMap<String, usize>>> = const { RefCell::new(None) };
}

/// One use of something counted in LIVE, when it is on.
pub fn note_live(kind: &str, name: &str) {
    LIVE.with(|l| {
        if let Some(m) = l.borrow_mut().as_mut() {
            *m.entry(format!("{kind}	{name}")).or_insert(0) += 1;
        }
    });
}

pub struct VmState {
    pub strict: bool,
    pub missing: RefCell<IndexMap<String, usize>>,
    pub errors: RefCell<IndexMap<String, usize>>,
    pub where_: Cell<Name>,
    pub depth: Cell<usize>,
    /// the script functions running now, the outermost first; kept only under FUZZ_TRACE (a diagnostic)
    running: RefCell<Vec<(Name, Name)>>,
    /// the script function called last ended without setting its return value (Op::Let)
    unanswered: Cell<bool>,
    pub natives: HashMap<Name, NativeFn>,
    /// an error a native raised, taken up by the interpreter
    pub pending: RefCell<Option<String>>,
    iface: RefCell<HashMap<Name, Option<Rc<FuncDef>>>>,
}

impl VmState {
    /// The script functions running now, as CLASS.FUNCTION (FUZZ_TRACE).
    pub fn running(&self) -> String {
        self.running.borrow().iter().map(|(c, f)| format!("{c}.{f}")).collect::<Vec<_>>().join(" > ")
    }

    pub fn new(strict: bool) -> VmState {
        VmState {
            strict,
            missing: RefCell::new(IndexMap::default()),
            errors: RefCell::new(IndexMap::default()),
            where_: Cell::new(crate::n!("")),
            depth: Cell::new(0),
            running: RefCell::new(Vec::new()),
            unanswered: Cell::new(false),
            natives: HashMap::default(),
            pending: RefCell::new(None),
            iface: RefCell::new(HashMap::default()),
        }
    }
}

impl World {
    pub fn count_missing(&self, key: &str) {
        *self.vm.missing.borrow_mut().entry(key.to_owned()).or_insert(0) += 1;
    }

    /// A native's way of raising (the interpreter turns it into a script error after the native returns).
    pub fn raise(&self, msg: impl Into<String>) -> Value {
        let mut p = self.vm.pending.borrow_mut();
        if p.is_none() {
            *p = Some(msg.into());
        }
        Value::None
    }

    /// A native's call. A native that cannot do its work raises (World::raise) and the script goes on: the error is
    /// counted and the zero of the native's return type comes back (the strict mode stops there, as for a missing
    /// native). `pool_tested`: the native takes an actor back in its pool as none (pool_tested.rs): it is handed on
    /// as None here, once for all of them.
    fn native_call(&self, f: NativeFn, ctx: &Ctx, fdef: &FuncDef, values: &[Value], pool_tested: bool) -> VmResult<Value> {
        let gone = |v: &Value| matches!(v, Value::Obj(o) if crate::natives_more::pooled(o));
        let v = if pool_tested && (ctx.obj.as_ref().is_some_and(crate::natives_more::pooled) || values.iter().any(gone)) {
            let obj = ctx.obj.clone().filter(|o| !crate::natives_more::pooled(o));
            let live: Vec<Value> = values.iter().map(|v| if gone(v) { Value::None } else { v.clone() }).collect();
            f(self, &Ctx { obj, caller: ctx.caller.clone(), name: ctx.name }, &live)
        } else {
            f(self, ctx, values)
        };
        let raised = self.vm.pending.borrow_mut().take();
        let Some(e) = raised else { return Ok(v) };
        if self.vm.strict {
            return Err(ScriptError::Error(e));
        }
        let msg: String = e.chars().take(110).collect();
        let key = format!("ScriptError: {msg} | in {}::{}", fdef.class, fdef.name);
        *self.vm.errors.borrow_mut().entry(key).or_insert(0) += 1;
        Ok(self.return_zero(fdef))
    }

    /// The zero of a function's return type (none: nothing).
    fn return_zero(&self, fdef: &FuncDef) -> Value {
        match fdef.params.iter().find(|p| p.flags & 1 != 0) {
            Some(r) => self.image.default(r.td.as_ref()),
            None => Value::None,
        }
    }

    fn facts(&self, f: &Rc<FuncDef>) -> Rc<Facts> {
        if let Some(x) = f.facts.borrow().as_ref() {
            return x.clone();
        }
        let x = Rc::new(facts_of(f));
        *f.facts.borrow_mut() = Some(x.clone());
        x
    }

    fn code(&self, f: &Rc<FuncDef>) -> Rc<Code> {
        if let Some(c) = f.compiled.borrow().as_ref() {
            return c.clone();
        }
        let uber = f.name.as_str().starts_with("ExecuteUbergraph");
        let sm: SlotMap = RefCell::new(IndexMap::default());
        for p in &f.params {
            let len = sm.borrow().len();
            sm.borrow_mut().entry(p.name).or_insert(len);
        }
        let stmts: Vec<Node> = f.raw_code.as_array().map(|a| a.iter().map(|n| compile(self, n, if uber { None } else { Some(&sm) })).collect()).unwrap_or_default();
        let index = stmts.iter().enumerate().map(|(i, n)| (n.off, i)).collect();
        let (slots, nslots) = if uber {
            (None, 0)
        } else {
            let m = sm.into_inner();
            let n = m.len();
            (Some(m.into_iter().collect()), n)
        };
        let c = Rc::new(Code { stmts, index, slots, nslots });
        *f.compiled.borrow_mut() = Some(c.clone());
        c
    }

    // ---------------------------------------------------------------- calling
    /// Call a function by name on an object (the nearest declaration up its class chain). An error in the script is
    /// counted and the call gives None; in strict mode it panics.
    pub fn call(&self, obj: &ObjRef, fname: &str, args: Vec<Value>) -> Value {
        match self.call_res(obj, fname, args) {
            Ok(v) => v,
            Err(ScriptError::MissingNative(m)) => panic!("missing native {m}"),
            Err(ScriptError::Error(e)) => panic!("script error: {e}"),
        }
    }

    pub fn call_res(&self, obj: &ObjRef, fname: &str, args: Vec<Value>) -> VmResult<Value> {
        self.call_named(obj, Name::new(fname), args)
    }

    fn call_named(&self, obj: &ObjRef, fname: Name, args: Vec<Value>) -> VmResult<Value> {
        let Some(fdef) = self.image.find_function(obj.cls, fname) else { return Ok(Value::None) };
        let _his = crate::natives_shop::as_army_of(self, obj);
        if self.vm.strict {
            return self.invoke_values(obj, &fdef, args);
        }
        let depth = self.vm.depth.get();
        match self.invoke_values(obj, &fdef, args) {
            Ok(v) => Ok(v),
            Err(ScriptError::MissingNative(m)) => Err(ScriptError::MissingNative(m)),
            Err(ScriptError::Error(e)) => {
                self.vm.depth.set(depth);
                let msg: String = e.chars().take(110).collect();
                let key = format!("ScriptError: {msg} | in {} (entered at {}::{fname})", self.vm.where_.get(), fdef.class);
                *self.vm.errors.borrow_mut().entry(key).or_insert(0) += 1;
                Ok(Value::None)
            }
        }
    }

    pub fn has_script(&self, obj: &ObjRef, fname: &str) -> bool {
        match self.image.find_function(obj.cls, Name::new(fname)) {
            Some(f) => !f.native && f.raw_code.as_array().map_or(false, |a| !a.is_empty()),
            None => false,
        }
    }

    /// Call every bound function of a multicast delegate (a list of delegates or engine callbacks).
    pub fn fire(&self, delegates: &Value, args: &[Value]) {
        if let Err(e) = self.fire_res(delegates, args) {
            match e {
                ScriptError::MissingNative(m) => panic!("missing native {m}"),
                ScriptError::Error(e) => panic!("script error: {e}"),
            }
        }
    }

    pub fn fire_res(&self, delegates: &Value, args: &[Value]) -> VmResult<()> {
        let list: Vec<Value> = match delegates {
            Value::List(l) => l.borrow().clone(),
            _ => return Ok(()),
        };
        // a copy of the list is walked, first bound first; then the list itself is swept
        for d in list {
            match &d {
                Value::Delegate(Some(obj), func) => {
                    // a binding whose object is garbage is skipped
                    if obj.is_garbage() {
                        continue;
                    }
                    self.call_named(&obj.clone(), *func, args.to_vec())?;
                }
                Value::Ext(e) => {
                    if let Some(cb) = e.as_any().downcast_ref::<Callback>() {
                        (cb.0)(self, args);
                    }
                }
                _ => {}
            }
        }
        if let Value::List(l) = delegates {
            self.sweep_bindings(l);
        }
        Ok(())
    }

    /// A multicast list's sweep, after each broadcast, add and removal: a binding whose object the collector has
    /// taken gives its place to the LAST one, and the same place is looked at again. One whose object is only marked
    /// as garbage stays, silent.
    fn sweep_bindings(&self, l: &ListRef) {
        let runs = self.collections.get();
        if runs == 0 {
            return;
        }
        let mut l = l.borrow_mut();
        let mut i = 0;
        while i < l.len() {
            if matches!(&l[i], Value::Delegate(Some(o), _) if o.is_collected(runs)) {
                l.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }

    pub fn invoke_values(&self, obj: &ObjRef, fdef: &Rc<FuncDef>, values: Vec<Value>) -> VmResult<Value> {
        let _g = crate::prof::enter_with(|| self.facts(fdef).key);
        if fdef.native {
            let facts = self.facts(fdef);
            note_live("native", facts.key.as_str());
            return match self.vm.natives.get(&facts.key).copied() {
                Some(f) => self.native_call(f, &Ctx { obj: Some(obj.clone()), caller: None, name: fdef.name }, fdef, &values, facts.pool_tested),
                None => self.missing_native(fdef),
            };
        }
        let uber = fdef.name.as_str().starts_with("ExecuteUbergraph");
        let code = self.code(fdef);
        let local = if uber { Locals::Map(self.uber_of(obj)) } else { Locals::Slots(new_slots(code.nslots)) };
        for (p, v) in fdef.params.iter().filter(|p| p.flags & 1 == 0).zip(values.iter()) {
            write_local(&code, &local, p.name, v.clone());
        }
        let entry = if uber { values.first().map(|v| v.i()) } else { None };
        let mut frame = Frame { obj: Some(obj.clone()), cls: fdef.class, fname: fdef.name, fdef: fdef.clone(), locals: local.clone(), flow: Vec::new() };
        self.run(&mut frame, entry)?;
        let ret = fdef.params.iter().find(|p| p.flags & 1 != 0);
        Ok(ret.and_then(|r| read_local(&code, &local, r.name)).unwrap_or(Value::None))
    }

    fn uber_of(&self, obj: &ObjRef) -> StructRef {
        let mut u = obj.uber.borrow_mut();
        if u.is_none() {
            *u = Some(new_locals());
        }
        u.as_ref().unwrap().clone()
    }

    fn missing_native(&self, fdef: &FuncDef) -> VmResult<Value> {
        let key = format!("{}::{}", fdef.class, fdef.name);
        self.count_missing(&key);
        if self.vm.strict {
            return Err(ScriptError::MissingNative(key));
        }
        Ok(self.return_zero(fdef))
    }

    /// A call from a script: target object, the declaring function, the argument expressions.
    fn invoke(&self, target: Option<ObjRef>, fdef: &Rc<FuncDef>, nodes: &[Node], frame: &mut Frame) -> VmResult<Value> {
        let facts = self.facts(fdef);
        let n_params = facts.params.len();
        let caller_obj = frame.obj.clone();
        let mut values = Vec::with_capacity(nodes.len());
        for (i, node) in nodes.iter().enumerate() {
            if i < n_params && facts.pure_out[i] {
                let r = self.place(node, frame, caller_obj.as_ref())?;
                values.push(match r {
                    Some(p) => Value::Place(p),
                    None => Value::None,
                });
            } else {
                values.push(self.ev(node, frame, caller_obj.as_ref())?);
            }
        }
        if facts.init_outs {
            // the zero of each output's type first; a find writes over it (INIT_OUTS)
            for (i, node) in nodes.iter().enumerate().take(n_params) {
                if facts.pure_out[i] {
                    if let Value::Place(p) = &values[i] {
                        if let Some(d) = self.declared_default(node, frame, caller_obj.as_ref()) {
                            p.set(d);
                        }
                    }
                }
            }
        }
        self.vm.where_.set(facts.key);
        // a runaway recursion ends as a script error, not a stack overflow: MAX_SCRIPT_DEPTH is far above any depth a
        // script of the image reaches
        if self.vm.depth.get() >= MAX_SCRIPT_DEPTH {
            return Err(ScriptError::Error(format!("script call depth over {MAX_SCRIPT_DEPTH} (a runaway recursion) at {}", facts.key)));
        }
        self.vm.depth.set(self.vm.depth.get() + 1);
        self.vm.unanswered.set(false);
        let watched = (facts.native && crate::env_once!("FC_NOTHING").is_some()).then(|| values.clone());
        let out = self.invoke_inner(target, fdef, &facts, nodes, frame, &caller_obj, values);
        self.vm.depth.set(self.vm.depth.get() - 1);
        if let (Some(values), Ok(answer)) = (watched, &out) {
            answered(frame, nodes, fdef, &facts, &values, answer);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke_inner(
        &self,
        target: Option<ObjRef>,
        fdef: &Rc<FuncDef>,
        facts: &Facts,
        nodes: &[Node],
        frame: &mut Frame,
        caller_obj: &Option<ObjRef>,
        values: Vec<Value>,
    ) -> VmResult<Value> {
        let _g = crate::prof::enter(facts.key);
        if facts.native {
            note_live("native", facts.key.as_str());
            return match self.vm.natives.get(&facts.key).copied() {
                Some(f) => self.native_call(f, &Ctx { obj: target, caller: caller_obj.clone(), name: fdef.name }, fdef, &values, facts.pool_tested),
                None => self.missing_native(fdef),
            };
        }
        let code = self.code(fdef);
        let local = if facts.uber {
            match &target {
                Some(t) => Locals::Map(self.uber_of(t)),
                // called on no object: a warning, and the script goes on
                None => return Ok(Value::None),
            }
        } else {
            Locals::Slots(new_slots(code.nslots))
        };
        for ((pname, flags), v) in facts.params.iter().zip(values.iter()) {
            write_local(&code, &local, *pname, if flags & 4 != 0 { v.clone() } else { copy_value(v) });
        }
        let entry = if facts.uber { values.first().map(|v| v.i()) } else { None };
        let mut new = Frame { obj: target.clone(), cls: fdef.class, fname: fdef.name, fdef: fdef.clone(), locals: local.clone(), flow: Vec::new() };
        self.run(&mut new, entry)?;
        for &(pname, i) in &facts.outs {
            if i < nodes.len() && is_lvalue(&nodes[i].op) {
                if let Some(r) = self.place(&nodes[i], frame, caller_obj.as_ref())? {
                    let v = read_local(&code, &local, pname).unwrap_or(Value::None);
                    r.set(v);
                }
            }
        }
        let ret = facts.ret.and_then(|r| read_local(&code, &local, r));
        self.vm.unanswered.set(facts.ret.is_some() && ret.is_none());
        Ok(ret.unwrap_or(Value::None))
    }

    // ---------------------------------------------------------------- running a function
    /// A function run, its name on the event source stack while it runs (events::push_src; an event graph is named by
    /// the event function that entered it, so its ExecuteUbergraph frame adds nothing)
    fn run(&self, frame: &mut Frame, entry: Option<i64>) -> VmResult<()> {
        let pushed = if frame.fname.as_str().starts_with("ExecuteUbergraph") { false } else { crate::events::push_src(|| format!("{}.{}", frame.cls, frame.fname)) };
        let traced = crate::env_once!("FUZZ_TRACE").is_some();
        if traced {
            self.vm.running.borrow_mut().push((frame.cls, frame.fname));
        }
        let r = self.run_body(frame, entry);
        if traced {
            self.vm.running.borrow_mut().pop();
        }
        crate::events::pop_src(pushed);
        r
    }

    fn run_body(&self, frame: &mut Frame, entry: Option<i64>) -> VmResult<()> {
        let code = self.code(&frame.fdef);
        let n = code.stmts.len();
        let mut pc = 0usize;
        let _ = entry; // the event graph's entry offset is the first statement's own ComputedJump
        let mut steps = 0u32;
        // the frame's object never changes while it runs: taken once, lent to every statement
        let obj = frame.obj.clone();
        // FE_VMTRACE=TEXT (or FC_VMTRACE): each statement run by a class whose name holds TEXT (stderr).
        // TEXT:VAR,VAR: at each function's start those variables of the object that runs it, too.
        static TRACE: std::sync::OnceLock<Option<(String, Vec<Name>)>> = std::sync::OnceLock::new();
        let trace = TRACE
            .get_or_init(|| {
                let t = std::env::var("FE_VMTRACE").or_else(|_| std::env::var("FC_VMTRACE")).ok()?;
                let (class, vars) = t.split_once(':').unwrap_or((&t, ""));
                Some((class.to_string(), vars.split(',').filter(|v| !v.is_empty()).map(Name::new).collect()))
            })
            .as_ref()
            .filter(|t| frame.cls.as_str().contains(t.0.as_str()));
        if let (Some((_, vars)), Some(o)) = (trace.filter(|t| !t.1.is_empty()), obj.as_ref()) {
            let shown: Vec<String> = vars.iter().map(|v| format!("{v}={:?}", o.get(*v))).collect();
            eprintln!("VM {:.4} {} {} {}", self.now.get(), frame.cls, frame.fname, shown.join(" "));
        }
        let back: Option<HashMap<usize, u32>> = trace.map(|_| code.index.iter().map(|(o, i)| (*i, *o)).collect());
        let jump = |code: &Code, off: u32| -> VmResult<usize> {
            code.index.get(&off).copied().ok_or_else(|| ScriptError::Error(format!("no statement at offset {off:#x}")))
        };
        while pc < n {
            steps += 1;
            if steps > 200_000 {
                return Err(ScriptError::Error(format!("{}::{} does not end", frame.cls, frame.fname)));
            }
            let node = &code.stmts[pc];
            if let Some(b) = back.as_ref() {
                eprintln!("VM {:.4} {} {} {:#06x} {}", self.now.get(), frame.cls, frame.fname, b.get(&pc).copied().unwrap_or(0), obj.as_ref().map(|o| o.name.as_str().to_string()).unwrap_or_default());
            }
            match &node.op {
                Op::Jump(off) => {
                    pc = jump(&code, *off)?;
                    continue;
                }
                Op::JumpIfNot(off) => {
                    if !self.ev(&node.k[0], frame, obj.as_ref())?.truthy() {
                        pc = jump(&code, *off)?;
                        continue;
                    }
                }
                Op::PushFlow(off) => frame.flow.push(*off),
                Op::PopFlow => match frame.flow.pop() {
                    None => return Ok(()),
                    Some(off) => {
                        pc = jump(&code, off)?;
                        continue;
                    }
                },
                Op::PopFlowIfNot => {
                    if !self.ev(&node.k[0], frame, obj.as_ref())?.truthy() {
                        match frame.flow.pop() {
                            None => return Ok(()),
                            Some(off) => {
                                pc = jump(&code, off)?;
                                continue;
                            }
                        }
                    }
                }
                Op::ComputedJump => {
                    let off = self.ev(&node.k[0], frame, obj.as_ref())?.i();
                    pc = jump(&code, off as u32)?;
                    continue;
                }
                Op::Return => return Ok(()),
                _ => {
                    self.ev(node, frame, obj.as_ref())?;
                }
            }
            pc += 1;
        }
        Ok(())
    }

    /// The zero of the type a place expression was declared with (Unreal's InitializeValue of it); None when the type
    /// is not known here.
    fn declared_default(&self, node: &Node, frame: &Frame, ctx: Option<&ObjRef>) -> Option<Value> {
        match &node.op {
            Op::Slot(_, n) | Op::Local(n) => Some(self.image.default(frame.fdef.types.get(n).and_then(|t| t.as_ref()))),
            Op::Instance(n) => ctx.map(|c| self.image.default(self.image.prop_types(c.cls).get(n).and_then(|t| t.as_ref()))),
            Op::StructMember(member, sname) => Some(self.image.member_default(*sname, *member)),
            Op::Context(Some(kind)) if kind.as_str() == "StructProperty" => Some(Value::new_struct(IndexMap::default())),
            Op::Context(Some(kind)) => Some(self.image.default_of_kind(kind.as_str())),
            _ => None,
        }
    }

    // ---------------------------------------------------------------- places
    fn local_place(&self, name: Name, frame: &Frame) -> VmResult<Rc<Place>> {
        let Locals::Map(m) = &frame.locals else {
            return Err(ScriptError::Error(format!("local {name} by name in a function with numbered locals")));
        };
        let missing = !m.borrow().contains_key(&name);
        if missing {
            let d = self.image.default(frame.fdef.types.get(&name).and_then(|t| t.as_ref()));
            m.borrow_mut().insert(name, d);
        }
        Ok(Rc::new(Place::Field(m.clone(), name)))
    }

    /// A numbered local's place (made with its type's zero if it was not set yet).
    fn slot_place(&self, i: usize, name: Name, frame: &Frame) -> VmResult<Rc<Place>> {
        let Locals::Slots(t) = &frame.locals else {
            return Err(ScriptError::Error(format!("numbered local {name} in an event graph")));
        };
        let missing = t.borrow()[i].is_none();
        if missing {
            let d = self.image.default(frame.fdef.types.get(&name).and_then(|t| t.as_ref()));
            t.borrow_mut()[i] = Some(d);
        }
        Ok(Rc::new(Place::Slot(t.clone(), i)))
    }

    fn place(&self, node: &Node, frame: &mut Frame, ctx: Option<&ObjRef>) -> VmResult<Option<Rc<Place>>> {
        match &node.op {
            Op::Local(n) => Ok(Some(self.local_place(*n, frame)?)),
            Op::Slot(i, n) => Ok(Some(self.slot_place(*i, *n, frame)?)),
            Op::Instance(n) => {
                let Some(ctx) = ctx else { return Ok(None) };
                if !ctx.has(*n) {
                    let d = self.image.default(self.image.prop_types(ctx.cls).get(n).and_then(|t| t.as_ref()));
                    ctx.set(*n, d);
                } else if !ctx.has_own(*n) {
                    ctx.get(*n); // copies a list or struct default into the object
                }
                Ok(Some(Rc::new(Place::ObjField(ctx.clone(), *n))))
            }
            Op::Default(n) => {
                let cls = match ctx {
                    Some(o) => o.cls,
                    None => return Ok(None),
                };
                Ok(self.image.cdo(cls).map(|d| Rc::new(Place::ObjField(d, *n))))
            }
            Op::StructMember(member, sname) => {
                let parent = self.place(&node.k[0], frame, ctx)?;
                Ok(Some(self.member_place(parent, *member, *sname)))
            }
            Op::Context(_) => {
                let o = self.ev(&node.k[0], frame, ctx)?;
                let o = match o {
                    Value::None => return Ok(None),
                    Value::Class(c) => self.image.cdo(c),
                    // nothing is reached through a garbage object (ev's Context)
                    Value::Obj(o) if o.is_garbage() => return Ok(None),
                    Value::Obj(o) => Some(o),
                    // see ev's Context
                    Value::Soft(p) => match self.image.object(p) {
                        Some(o) => Some(o),
                        None => return Ok(None),
                    },
                    _ => return Ok(None),
                };
                self.place(&node.k[1], frame, o.as_ref())
            }
            Op::ArrayGetByRef => {
                let arr = self.ev(&node.k[0], frame, ctx)?;
                let i = self.ev(&node.k[1], frame, ctx)?.i();
                Ok(match arr {
                    Value::List(l) => Some(Rc::new(Place::List(l, i))),
                    _ => None,
                })
            }
            Op::PassThrough => self.place(&node.k[0], frame, ctx),
            _ => {
                let v = self.ev(node, frame, ctx)?;
                Ok(Some(Rc::new(Place::Temp(RefCell::new(v)))))
            }
        }
    }

    /// A struct's member as a place, the struct (and the member) made with its zero where it is not set yet.
    fn member_place(&self, parent: Option<Rc<Place>>, member: Name, sname: Option<Name>) -> Rc<Place> {
        let mut s = parent.as_ref().map(|p| p.get()).unwrap_or(Value::None);
        if !matches!(s, Value::Struct(_)) {
            s = Value::new_struct(IndexMap::default());
            if let Some(p) = &parent {
                p.set(s.clone());
            }
        }
        let st = s.as_struct().unwrap().clone();
        let has = st.borrow().contains_key(&member);
        if !has {
            let d = self.image.member_default(sname, member);
            st.borrow_mut().insert(member, d);
        }
        Rc::new(Place::Field(st, member))
    }

    /// Where an assignment writes, found before its right side runs (Op::Let): the variable or object field at the path's
    /// root, every object and index on the way already worked out, and the members left to walk. A struct variable is
    /// storage of its own (written anew it stays where it is), so its handle is taken only at the write (target_place).
    fn target(&self, node: &Node, frame: &mut Frame, ctx: Option<&ObjRef>) -> VmResult<Option<Target>> {
        match &node.op {
            Op::StructMember(member, sname) => Ok(self.target(&node.k[0], frame, ctx)?.map(|mut t| {
                t.steps.push(Step::Member(*member, *sname));
                t
            })),
            Op::ArrayGetByRef => {
                let arr = self.target(&node.k[0], frame, ctx)?;
                let i = self.ev(&node.k[1], frame, ctx)?.i();
                Ok(arr.map(|mut t| {
                    t.steps.push(Step::Index(i));
                    t
                }))
            }
            Op::Context(_) => {
                let o = match self.ev(&node.k[0], frame, ctx)? {
                    Value::Class(c) => self.image.cdo(c),
                    // a write through a garbage object is dropped (ev's Context)
                    Value::Obj(o) if o.is_garbage() => None,
                    Value::Obj(o) => Some(o),
                    // see ev's Context
                    Value::Soft(p) => self.image.object(p),
                    _ => None,
                };
                match o {
                    Some(o) => self.target(&node.k[1], frame, Some(&o)),
                    None => Ok(None),
                }
            }
            Op::PassThrough => self.target(&node.k[0], frame, ctx),
            _ => Ok(self.place(node, frame, ctx)?.map(|root| Target { root, steps: Vec::new() })),
        }
    }

    fn target_place(&self, t: Target) -> Option<Rc<Place>> {
        let mut at = t.root;
        for s in t.steps {
            at = match s {
                Step::Member(member, sname) => self.member_place(Some(at), member, sname),
                Step::Index(i) => match at.get() {
                    Value::List(l) => Rc::new(Place::List(l, i)),
                    _ => return None,
                },
            };
        }
        Some(at)
    }

    // ---------------------------------------------------------------- expressions
    pub fn ev(&self, node: &Node, frame: &mut Frame, ctx: Option<&ObjRef>) -> VmResult<Value> {
        crate::prof::count(node.op_name);
        match &node.op {
            Op::Slot(i, n) => {
                let Locals::Slots(t) = &frame.locals else {
                    return Err(ScriptError::Error(format!("numbered local {n} in an event graph")));
                };
                if let Some(v) = &t.borrow()[*i] {
                    return Ok(v.clone());
                }
                let d = self.image.default(frame.fdef.types.get(n).and_then(|t| t.as_ref()));
                t.borrow_mut()[*i] = Some(d.clone());
                Ok(d)
            }
            Op::Local(n) => {
                let Locals::Map(m) = &frame.locals else {
                    return Err(ScriptError::Error(format!("local {n} by name in a function with numbered locals")));
                };
                if let Some(v) = m.borrow().get(n) {
                    return Ok(v.clone());
                }
                let d = self.image.default(frame.fdef.types.get(n).and_then(|t| t.as_ref()));
                m.borrow_mut().insert(*n, d.clone());
                Ok(d)
            }
            Op::Instance(n) => {
                let Some(ctx) = ctx else { return Ok(Value::None) };
                match ctx.get(*n) {
                    Some(v) => Ok(v),
                    None => {
                        let d = self.image.default(self.image.prop_types(ctx.cls).get(n).and_then(|t| t.as_ref()));
                        ctx.set(*n, d.clone());
                        Ok(d)
                    }
                }
            }
            Op::Let(kind) => {
                // the target's place is found before the right side runs, so a right side that re-points the target's
                // own path (A.B = F() where F sets A) writes the old A's B; with no place the right side still runs.
                // A local or a field of the object itself cannot be re-pointed (below)
                let target = match &node.k[0].op {
                    Op::Slot(..) | Op::Local(_) | Op::Instance(_) => None,
                    _ => self.target(&node.k[0], frame, ctx)?,
                };
                let v = self.ev(&node.k[1], frame, ctx)?;
                // A script function's return value is the caller's variable itself, and nothing clears it before the
                // call: a function that ends without setting it leaves the variable as it was (Elise, with nobody
                // left to bite, leaps on toward her last place). Assignments of a bool or an object have a value of
                // their own first, so they are let alone. (the mark goes with every kind of assignment: the next
                // one's skipped call did not set it)
                if self.vm.unanswered.replace(false) && *kind == LetKind::Copy && is_call(&node.k[1]) {
                    return Ok(Value::None);
                }
                let v = if *kind == LetKind::Copy { copy_value(&v) } else { v };
                // a local or a field of the object: set at once (what place() would make first is overwritten)
                match &node.k[0].op {
                    Op::Slot(i, _) => match &frame.locals {
                        Locals::Slots(t) => t.borrow_mut()[*i] = Some(v),
                        Locals::Map(_) => return Err(ScriptError::Error("numbered local in an event graph".into())),
                    },
                    Op::Local(n) => match &frame.locals {
                        Locals::Map(m) => {
                            m.borrow_mut().insert(*n, v);
                        }
                        Locals::Slots(_) => return Err(ScriptError::Error(format!("local {n} by name in a function with numbered locals"))),
                    },
                    Op::Instance(n) => {
                        if let Some(c) = ctx {
                            c.set(*n, v);
                        }
                    }
                    _ => {
                        if let Some(r) = target.and_then(|t| self.target_place(t)) {
                            r.set(v);
                        }
                    }
                }
                Ok(Value::None)
            }
            Op::LetPersistent(n) => {
                let v = self.ev(&node.k[0], frame, ctx)?;
                if let Some(obj) = frame.obj.clone() {
                    let u = self.uber_of(&obj);
                    u.borrow_mut().insert(*n, copy_value(&v));
                }
                Ok(Value::None)
            }
            Op::CallStatic(cls, fname) => {
                let fdef = match node.fcache.0.get_or_init(|| self.image.function(*cls, *fname)).clone() {
                    Some(f) => f,
                    None => return Err(ScriptError::Error(format!("no function {cls}::{fname} in the image"))),
                };
                if !fdef.native && fdef.raw_code.as_array().map_or(true, |a| a.is_empty()) {
                    return Ok(Value::None);
                }
                self.invoke(ctx.cloned(), &fdef, &node.k, frame)
            }
            Op::CallVirtual(fname) => {
                let Some(target) = ctx else { return Ok(Value::None) };
                let fdef = match self.image.find_function(target.cls, *fname).or_else(|| self.interface_function(*fname)) {
                    Some(f) => f,
                    None => {
                        return Err(ScriptError::Error(format!(
                            "no function {fname} on {} ({}::{} at {:#x})",
                            target.cls, frame.cls, frame.fname, node.off
                        )))
                    }
                };
                // (another object's script: in its army's name; its own and the natives' go on in the name they have)
                let another = !fdef.native && !frame.obj.as_ref().is_some_and(|o| Rc::ptr_eq(o, target));
                let _his = another.then(|| crate::natives_shop::as_army_of(self, target));
                self.invoke(Some(target.clone()), &fdef, &node.k, frame)
            }
            Op::Context(fail) => {
                let o = self.ev(&node.k[0], frame, ctx)?;
                let o = match o {
                    Value::None => {
                        if crate::env_once!("FC_NOTHING").is_some() {
                            on_nothing(frame, node);
                        }
                        return Ok(match fail {
                            None => Value::None,
                            Some(kind) if kind.as_str() == "StructProperty" => Value::new_struct(IndexMap::default()),
                            Some(kind) => self.image.default_of_kind(kind.as_str()),
                        })
                    }
                    Value::Class(c) => self.image.cdo(c).unwrap_or_else(|| self.new_obj(c, crate::n!(""), None)),
                    // the context tests whether the object is garbage: the inner expression is skipped and the
                    // expected type's zero comes back, as for a null one. Garbage: an ended task, an ability made for
                    // one run after its run, an evaluated rule (Obj::is_garbage); a pooled actor is not (it is
                    // called). GA_Draven19_Spell's rift tick, its rift gone at Draven's death, falls back to
                    // AttachChrono.GetTargetActor(): its timeline task has ended, so this gives nothing and the tick
                    // hits nobody.
                    Value::Obj(o) if o.is_garbage() => {
                        return Ok(match fail {
                            None => Value::None,
                            Some(kind) if kind.as_str() == "StructProperty" => Value::new_struct(IndexMap::default()),
                            Some(kind) => self.image.default_of_kind(kind.as_str()),
                        });
                    }
                    Value::Obj(o) => o,
                    // a soft reference as a context is the object it names: the image keeps a reference to an object
                    // not loaded with it as a soft one (a script may take its shop entries' data out of such an
                    // array); not found: nothing
                    Value::Soft(p) => match self.image.object(p) {
                        Some(o) => o,
                        None => return Ok(Value::None),
                    },
                    _ => return Ok(Value::None),
                };
                self.ev(&node.k[1], frame, Some(&o))
            }
            Op::SelfRef => Ok(match ctx {
                Some(o) => Value::Obj(o.clone()),
                None => Value::None,
            }),
            Op::Int(i) => Ok(Value::Int(*i)),
            Op::Float(f) => Ok(Value::Float(*f)),
            Op::Bool(b) => Ok(Value::Bool(*b)),
            Op::NoneConst | Op::Nop | Op::Return => Ok(Value::None),
            Op::Str(s) => Ok(Value::Str(*s)),
            Op::ObjectConst(v) => Ok(match v {
                Value::Struct(_) | Value::List(_) | Value::Map(_) => copy_value(v),
                other => other.clone(),
            }),
            Op::StructMember(member, sname) => {
                let s = self.ev(&node.k[0], frame, ctx)?;
                match s {
                    Value::Struct(st) => {
                        let got = st.borrow().get(member).cloned();
                        match got {
                            Some(v) => Ok(v),
                            None => {
                                let d = self.image.member_default(*sname, *member);
                                st.borrow_mut().insert(*member, d.clone());
                                Ok(d)
                            }
                        }
                    }
                    _ => Ok(self.image.member_default(*sname, *member)),
                }
            }
            Op::StructConst(sname) => {
                let order = match sname {
                    Some(s) => self.image.struct_order(*s),
                    None => Rc::new(Vec::new()),
                };
                if node.k.len() > order.len() {
                    return Err(ScriptError::Error(format!(
                        "struct literal {:?}: {} values for {} fields",
                        sname,
                        node.k.len(),
                        order.len()
                    )));
                }
                let out = if node.k.len() < order.len() { self.image.struct_default(*sname) } else { Value::new_struct(IndexMap::default()) };
                let st = out.as_struct().unwrap().clone();
                for (fname, c) in order.iter().zip(node.k.iter()) {
                    let v = self.ev(c, frame, ctx)?;
                    st.borrow_mut().insert(*fname, v);
                }
                Ok(out)
            }
            Op::Cast(kind) => {
                let v = self.ev(&node.k[0], frame, ctx)?;
                Ok(match kind {
                    1 | 2 => Value::Bool(!v.is_none()),
                    3 => match v {
                        Value::None => Value::Float(0.0),
                        other => Value::Float(f32r(other.f())),
                    },
                    _ => v,
                })
            }
            Op::DynamicCast(want) => {
                let v = self.ev(&node.k[0], frame, ctx)?;
                let (Value::Obj(o), Some(want)) = (&v, want) else { return Ok(Value::None) };
                // (a character's blueprint class, which its data names: units.rs actor_class)
                let is_it = || crate::asc::is_actor(o) && self.image.is_a(crate::units::actor_class(o), *want);
                if self.image.is_a(o.cls, *want) || !self.image.classes.contains_key(want) || self.is_interface(*want) || is_it() {
                    Ok(v)
                } else {
                    Ok(Value::None)
                }
            }
            Op::MetaCast(want) => {
                let v = self.ev(&node.k[0], frame, ctx)?;
                Ok(match (&v, want) {
                    (Value::Class(c), Some(w)) if self.image.is_a(*c, *w) => v,
                    (Value::Class(_), None) => v,
                    _ => Value::None,
                })
            }
            Op::PassThrough => self.ev(&node.k[0], frame, ctx),
            Op::SetArray => {
                if let Some(r) = self.place(&node.k[0], frame, ctx)? {
                    let mut out = Vec::with_capacity(node.k.len().saturating_sub(1));
                    for c in &node.k[1..] {
                        out.push(copy_value(&self.ev(c, frame, ctx)?));
                    }
                    r.set(Value::new_list(out));
                }
                Ok(Value::None)
            }
            Op::ArrayConst => {
                let mut out = Vec::with_capacity(node.k.len());
                for c in &node.k {
                    out.push(self.ev(c, frame, ctx)?);
                }
                Ok(Value::new_list(out))
            }
            Op::SetSet => {
                let r = self.place(&node.k[0], frame, ctx)?;
                let mut out: Vec<Value> = Vec::new();
                for c in &node.k[1..] {
                    let v = self.ev(c, frame, ctx)?;
                    if !out.iter().any(|x| py_eq(x, &v)) {
                        out.push(v);
                    }
                }
                if let Some(r) = r {
                    r.set(Value::new_list(out));
                }
                Ok(Value::None)
            }
            Op::SetMap => {
                let r = self.place(&node.k[0], frame, ctx)?;
                let mut out = IndexMap::default();
                let mut i = 1;
                while i + 1 < node.k.len() {
                    let key = freeze(&self.ev(&node.k[i], frame, ctx)?);
                    let v = copy_value(&self.ev(&node.k[i + 1], frame, ctx)?);
                    out.insert(key, v);
                    i += 2;
                }
                if let Some(r) = r {
                    r.set(Value::new_map(out));
                }
                Ok(Value::None)
            }
            Op::MapConst => {
                let mut out = IndexMap::default();
                let mut i = 0;
                while i + 1 < node.k.len() {
                    let key = freeze(&self.ev(&node.k[i], frame, ctx)?);
                    let v = self.ev(&node.k[i + 1], frame, ctx)?;
                    out.insert(key, v);
                    i += 2;
                }
                Ok(Value::new_map(out))
            }
            Op::SwitchValue(n) => {
                let v = self.ev(&node.k[0], frame, ctx)?;
                for i in 0..*n {
                    let case = self.ev(&node.k[1 + 2 * i], frame, ctx)?;
                    if case.same(&v) {
                        return self.ev(&node.k[2 + 2 * i], frame, ctx);
                    }
                }
                self.ev(node.k.last().unwrap(), frame, ctx)
            }
            Op::ArrayGetByRef => {
                let arr = self.ev(&node.k[0], frame, ctx)?;
                let i = self.ev(&node.k[1], frame, ctx)?.i();
                Ok(match arr {
                    Value::List(l) => {
                        let l = l.borrow();
                        if i >= 0 && (i as usize) < l.len() {
                            l[i as usize].clone()
                        } else {
                            Value::None
                        }
                    }
                    _ => Value::None,
                })
            }
            Op::BindDelegate(fname) => {
                let r = self.place(&node.k[0], frame, ctx)?;
                if let Some(r) = r {
                    let o = self.ev(&node.k[1], frame, ctx)?;
                    r.set(Value::Delegate(o.as_obj().cloned(), *fname));
                }
                Ok(Value::None)
            }
            Op::InstanceDelegate(fname) => Ok(Value::Delegate(ctx.cloned(), *fname)),
            Op::AddMulticast => {
                if let Some(r) = self.place(&node.k[0], frame, ctx)? {
                    let mut lst = r.get();
                    if !matches!(lst, Value::List(_)) {
                        lst = Value::new_list(Vec::new());
                        r.set(lst.clone());
                    }
                    let d = self.ev(&node.k[1], frame, ctx)?;
                    let l = lst.as_list().unwrap();
                    if !d.is_none() && !l.borrow().iter().any(|x| py_eq(x, &d)) {
                        l.borrow_mut().push(d);
                    }
                    self.sweep_bindings(l);
                }
                Ok(Value::None)
            }
            Op::RemoveMulticast => {
                let r = self.place(&node.k[0], frame, ctx)?;
                let lst = r.map(|r| r.get()).unwrap_or(Value::None);
                let d = self.ev(&node.k[1], frame, ctx)?;
                if let Value::List(l) = lst {
                    // the last binding takes the removed one's place
                    let pos = l.borrow().iter().position(|x| py_eq(x, &d));
                    if let Some(p) = pos {
                        l.borrow_mut().swap_remove(p);
                    }
                    self.sweep_bindings(&l);
                }
                Ok(Value::None)
            }
            Op::ClearMulticast => {
                if let Some(r) = self.place(&node.k[0], frame, ctx)? {
                    r.set(Value::new_list(Vec::new()));
                }
                Ok(Value::None)
            }
            Op::CallMulticast => {
                let list = self.ev(&node.k[0], frame, ctx)?;
                let mut args = Vec::new();
                for c in &node.k[1..] {
                    let o = frame.obj.clone();
                    args.push(self.ev(c, frame, o.as_ref())?);
                }
                self.fire_res(&list, &args)?;
                Ok(Value::None)
            }
            Op::Default(_) => {
                let r = self.place(node, frame, ctx)?;
                Ok(r.map(|r| r.get()).unwrap_or(Value::None))
            }
            Op::Vector(v) => Ok(xyz(v[0], v[1], v[2])),
            Op::Rotation(v) => {
                let mut f = IndexMap::default();
                f.insert(crate::n!("Pitch"), Value::Float(v[0]));
                f.insert(crate::n!("Yaw"), Value::Float(v[1]));
                f.insert(crate::n!("Roll"), Value::Float(v[2]));
                Ok(Value::new_struct(f))
            }
            Op::Transform(v) => {
                let mut rot = IndexMap::default();
                for (i, k) in ["X", "Y", "Z", "W"].iter().enumerate() {
                    rot.insert(name(k), Value::Float(v[i]));
                }
                let mut f = IndexMap::default();
                f.insert(crate::n!("Rotation"), Value::new_struct(rot));
                f.insert(crate::n!("Translation"), xyz(v[4], v[5], v[6]));
                f.insert(crate::n!("Scale3D"), xyz(v[7], v[8], v[9]));
                Ok(Value::new_struct(f))
            }
            Op::TextConst => {
                let mut last = Value::str("");
                for c in &node.k {
                    let v = self.ev(c, frame, ctx)?;
                    if let Value::Str(_) = v {
                        last = v;
                    }
                }
                Ok(last)
            }
            Op::SoftObjectConst => {
                let v = self.ev(&node.k[0], frame, ctx)?;
                Ok(match v {
                    Value::Str(s) if !s.as_str().is_empty() => Value::Soft(s),
                    _ => Value::None,
                })
            }
            Op::FieldPathConst => self.ev(&node.k[0], frame, ctx),
            Op::PropertyConst(p) => Ok(match p {
                Some((n, owner)) => Value::Field(*owner, *n),
                None => Value::None,
            }),
            Op::Jump(_) | Op::JumpIfNot(_) | Op::PushFlow(_) | Op::PopFlow | Op::PopFlowIfNot | Op::ComputedJump | Op::Unknown => Err(
                ScriptError::Error(format!("operation {} is not handled ({}::{} at {:#x})", node.op_name, frame.cls, frame.fname, node.off)),
            ),
        }
    }

    /// A function an object answers through an interface: the declaration of that name on a class under Interface.
    fn interface_function(&self, fname: Name) -> Option<Rc<FuncDef>> {
        if let Some(f) = self.vm.iface.borrow().get(&fname) {
            return f.clone();
        }
        let mut found = None;
        // the classes in the image's order; the first interface declaring it wins
        for cname in &self.image.class_order {
            if let Some(f) = self.image.classes[cname].funcs.get(&fname) {
                if self.is_interface(*cname) {
                    found = Some(f.clone());
                    break;
                }
            }
        }
        self.vm.iface.borrow_mut().insert(fname, found.clone());
        found
    }

    pub fn is_interface(&self, cls: Name) -> bool {
        self.image.chain(cls).contains(&crate::n!("Interface"))
    }
}

pub fn xyz(x: f64, y: f64, z: f64) -> Value {
    let mut f = IndexMap::default();
    f.insert(crate::n!("X"), Value::Float(x));
    f.insert(crate::n!("Y"), Value::Float(y));
    f.insert(crate::n!("Z"), Value::Float(z));
    Value::new_struct(f)
}

#[allow(dead_code)]
fn td_kind(td: &Option<Td>) -> Option<Name> {
    td.as_ref().map(|t| t.kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mark of a function that set no return value goes with every kind of assignment: a skipped call after one writes its zero.
    #[test]
    fn the_mark_of_an_unset_return_goes_with_any_assignment() {
        let w = World::new(Rc::new(crate::image::Image::load_default()), Box::new(tft_rng::Fixed(0)), false);
        let int = |s: &str| (Name::new(s), Some(crate::image::Td { kind: Name::new("IntProperty"), sub: None }));
        let d: &'static crate::image::FuncData = Box::leak(Box::new(crate::image::FuncData {
            class: Name::new("T"),
            name: Name::new("ExecuteUbergraph_T"),
            native: false,
            params: vec![],
            locals: vec![],
            raw_code: J::Null,
            types: [int("X"), int("Y")].into_iter().collect(),
        }));
        let fdef = Rc::new(FuncDef { d, compiled: RefCell::new(None), facts: RefCell::new(None) });
        let locals: StructRef = Rc::new(RefCell::new(IndexMap::default()));
        let mut f = Frame { obj: None, cls: Name::new("T"), fname: d.name, fdef, locals: Locals::Map(locals.clone()), flow: vec![] };
        let set = |op: &str| compile_json(&w, &serde_json::json!([0, op, [0], [[0, "LocalVariable", [["X", "IntProperty", "T"]], []], [0, "IntConst", [1], []]]]));
        w.vm.unanswered.set(true);
        w.ev(&set("LetBool"), &mut f, None).ok().unwrap();
        assert!(!w.vm.unanswered.get());
        assert_eq!(locals.borrow()[&Name::new("X")].i(), 1);
    }
}
