//! The game's data tables in the engine: a pick out of a table, step by step as the game's rules have it.

use std::cell::{Cell, RefCell};
use crate::fx::HashMap;
use std::rc::Rc;

use serde_json::Value as J;

use crate::asc::{self, *};
use crate::n;
use crate::natives_board::{army_entries, base_cost, is_army, BENCH, BOARD};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::world::World;

pub const NORMAL: i64 = 0;
pub const ALL: i64 = 1;
pub const UNIQUE: i64 = 2;
pub const REPEAT: i64 = 3;

pub type TableFilter = fn(&World, &ObjRef, &ObjRef, &ObjRef) -> bool;

#[derive(Default)]
pub struct Tables {
    filters: RefCell<HashMap<Name, TableFilter>>,
    native_of: RefCell<HashMap<Name, Option<TableFilter>>>,
    only: RefCell<HashMap<Name, bool>>,
    table_only: RefCell<HashMap<(usize, Vec<Name>), bool>>,
    rounds: RefCell<Option<HashMap<(i64, i64), i64>>>,
    shop_cost: RefCell<HashMap<usize, Option<(f64, Option<Name>)>>>,
    round_window: RefCell<HashMap<(usize, usize, i64, i64), bool>>,
}

#[derive(Default)]
pub struct RoundIndex(pub Cell<Option<i64>>);

fn tables(w: &World) -> Rc<Tables> {
    w.part::<Tables>("tables")
}

fn key(o: &ObjRef) -> usize {
    Rc::as_ptr(o) as usize
}

/// The object a row's Data (or any reference of the image) names.
pub fn loaded(w: &World, r: &Value) -> Option<ObjRef> {
    match r {
        Value::Obj(o) => Some(o.clone()),
        Value::Soft(p) => w.image.object(*p),
        _ => None,
    }
}

/// A data object's own tags (its tags component).
pub fn data_tags(data: &ObjRef) -> Vec<Name> {
    T::names(&data.get_n(crate::n!("TagsComponent")).get(crate::n!("Tags")))
}

// ---------------------------------------------------------------------------------------------------- rounds
fn round_indexes(w: &World) -> HashMap<(i64, i64), i64> {
    let t = tables(w);
    if let Some(r) = t.rounds.borrow().as_ref() {
        return r.clone();
    }
    let path = tft_match::data_file("rules");
    let d: J = serde_json::from_str(&std::fs::read_to_string(path).expect("rules data")).unwrap();
    let mut m = HashMap::default();
    for r in d["rounds"]["expanded"]["rounds"].as_array().unwrap() {
        m.insert((r["stage"].as_i64().unwrap(), r["round"].as_i64().unwrap()), r["index"].as_i64().unwrap());
    }
    *t.rounds.borrow_mut() = Some(m.clone());
    m
}

/// TFTRoundSubsystem::GetRoundIndexFromStageAndRoundNumber: -1 for a round the match does not have.
pub fn round_index_of(w: &World, stage: i64, number: i64) -> i64 {
    round_indexes(w).get(&(stage, number)).copied().unwrap_or(-1)
}

pub fn current_round_index(w: &World) -> i64 {
    match w.part::<RoundIndex>("round index").0.get() {
        Some(i) => i,
        None => round_index_of(w, w.stage.get(), w.round.get()),
    }
}

// ---------------------------------------------------------------------------------------------------- the context
/// A TFTArmyContext: the army a pick is for, as its filters find it.
pub fn army_context(w: &World, army: &Value) -> ObjRef {
    let cls = n!("TFTArmyContext");
    let ctx = w.make_obj(cls, Name::new(&format!("TFTArmyContext_{}", w.handle())), w.image.class_defaults(cls), None);
    ctx.set(n!("Army"), army.clone());
    ctx
}

fn ctx_n(ctx: &ObjRef) -> Value {
    ctx.n.borrow().clone()
}

#[allow(clippy::too_many_arguments)]
pub fn make_context(w: &World, table: &ObjRef, strategy: i64, count: i64, filters: Vec<Value>, components: Vec<Value>, exclude: Vec<Value>) -> ObjRef {
    let cls = n!("TFTDataTableContext");
    let ctx = w.make_obj(cls, Name::new(&format!("TFTDataTableContext_{}", w.handle())), w.image.class_defaults(cls), None);
    // (what a filter's script asks the subsystems of: DF_RemoveItemsAfterRound)
    ctx.set(n!("World"), Value::Obj(w.subsystem(n!("World"))));
    ctx.set(n!("Table"), Value::Obj(table.clone()));
    ctx.set(n!("RowIndex"), int(-1));
    ctx.set(n!("PickStrategy"), int(strategy));
    ctx.set(n!("PickCount"), int(count));
    ctx.set(n!("ExcludeResults"), Value::new_list(exclude));
    ctx.set(n!("DataFilters"), Value::new_list(filters));
    ctx.set(n!("Components"), Value::new_list(components.into_iter().filter(|x| !x.is_none()).collect()));
    *ctx.n.borrow_mut() = st(&[("row", Value::None)]);
    ctx
}

fn num_or(v: &Value, k: &str, default: i64) -> i64 {
    match v.field(k) {
        Value::None => default,
        x => x.i(),
    }
}

/// The context for the table a drawn row names.
fn child_context(w: &World, ctx: &ObjRef, index: i64, row: &Value, inc: Option<&ObjRef>, table: &ObjRef) -> ObjRef {
    let outer = ctx.get_n(crate::n!("Table"));
    let mut filters = ctx.get_n(crate::n!("DataFilters")).items();
    filters.extend(outer.get(crate::n!("Filters")).items());
    filters.extend(row.get(crate::n!("DataFilters")).items());
    if let Some(inc) = inc {
        filters.extend(inc.get_n(crate::n!("Filters")).items());
    }
    let mut strategy = match row.get(crate::n!("TablePickStrategy")) {
        v if v.truthy() => v.i(),
        _ => NORMAL,
    };
    let mut count = num_or(row, "TablePickCount", 1);
    let over = num_or(&Value::Obj(ctx.clone()), "PickStrategy", NORMAL);
    if over == UNIQUE && strategy != ALL {
        strategy = UNIQUE;
    } else if over == REPEAT {
        count *= num_or(&Value::Obj(ctx.clone()), "PickCount", 1);
    }
    let child = make_context(w, table, strategy, count, filters, ctx.get_n(crate::n!("Components")).items(), ctx.get_n(crate::n!("ExcludeResults")).items());
    child.set(n!("RowIndex"), int(index));
    child.set(n!("bDoNotRecurseOnDataTableResults"), b(ctx.get_n(crate::n!("bDoNotRecurseOnDataTableResults")).truthy()));
    child
}

pub fn context_component(w: &World, ctx: &ObjRef, cls: Option<Name>) -> Option<ObjRef> {
    for comp in ctx.get_n(crate::n!("Components")).items() {
        if let Value::Obj(c) = comp {
            if cls.map_or(true, |n| w.image.is_a(c.cls, n)) {
                return Some(c);
            }
        }
    }
    None
}

pub fn context_army(w: &World, ctx: &ObjRef) -> Value {
    match context_component(w, ctx, Some(n!("TFTArmyContext"))) {
        Some(c) => c.get_n(crate::n!("Army")),
        None => Value::None,
    }
}

// ---------------------------------------------------------------------------------------------------- rows
/// (row, the included table it came from or None): the table's own rows, then each included table's own rows.
/// The data subsystem's active table modifiers (TFTDataTableModifier; a standard match's are DA_DataTableModifiers_Standard18:
/// DT_Shared_ChampionsTable <- DT_18_ChampionsTable, DT_Shared_ItemsTable <- DA_18_ItemsTable), for the worlds that turn them on
/// (the match's loot, and the players' army worlds, where the augments' and charms' scripts pick; the fights keep the tables
/// without them).
#[derive(Default)]
pub struct TableModifiers(pub RefCell<Vec<Value>>);

pub static STANDARD_MODIFIERS: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Config/DA_DataTableModifiers_Standard18.DA_DataTableModifiers_Standard18"));

/// Turn the standard match's table modifiers on in a world.
pub fn use_standard_modifiers(w: &World) {
    let mods = w.image.object_str(*STANDARD_MODIFIERS).map(|o| o.get_n(crate::n!("Modifiers")).items()).unwrap_or_default();
    *w.part::<TableModifiers>("table modifiers").0.borrow_mut() = mods;
}

fn targets(m: &Value, table: &ObjRef) -> bool {
    match m.get(crate::n!("TargetDataTable")) {
        Value::Obj(t) => Rc::ptr_eq(&t, table),
        Value::Soft(p) => table.path == Some(p),
        _ => false,
    }
}

/// The rows of a pick: the table's own and its includes', unless a modifier targeting it removes all original rows; then for each
/// modifier targeting it, in order, the rows of its TableToAdd and of the tables that one includes, and its RowsToAdd; at the end
/// every row whose data a modifier's DataToRemove names is taken out. Rows from a modifier are plain rows (the added table's own
/// filters are not asked).
fn gathered(w: &World, table: &ObjRef) -> Vec<(Value, Option<ObjRef>)> {
    let mods: Vec<Value> = w.part::<TableModifiers>("table modifiers").0.borrow().iter().filter(|m| targets(m, table)).cloned().collect();
    let mut out: Vec<(Value, Option<ObjRef>)> = Vec::new();
    if !mods.iter().any(|m| m.get(crate::n!("bRemoveAllOriginalRows")).truthy()) {
        out.extend(table.get_n(crate::n!("Rows")).items().into_iter().map(|r| (r, None)));
        for inc in table.get_n(crate::n!("TableIncludes")).items() {
            if let Value::Obj(inc) = inc {
                out.extend(inc.get_n(crate::n!("Rows")).items().into_iter().map(|r| (r, Some(inc.clone()))));
            }
        }
    }
    if mods.is_empty() {
        return out;
    }
    for m in &mods {
        if let Some(add) = loaded(w, &m.get(crate::n!("TableToAdd"))) {
            out.extend(add.get_n(crate::n!("Rows")).items().into_iter().map(|r| (r, None)));
            for inc in add.get_n(crate::n!("TableIncludes")).items() {
                if let Value::Obj(inc) = inc {
                    out.extend(inc.get_n(crate::n!("Rows")).items().into_iter().map(|r| (r, None)));
                }
            }
        }
        out.extend(m.get(crate::n!("RowsToAdd")).items().into_iter().map(|r| (r, None)));
    }
    let removed: Vec<ObjRef> = mods.iter().flat_map(|m| m.get(crate::n!("DataToRemove")).items()).filter_map(|d| loaded(w, &d)).collect();
    if !removed.is_empty() {
        out.retain(|(r, _)| loaded(w, &r.get(crate::n!("Data"))).map_or(true, |d| !removed.iter().any(|x| Rc::ptr_eq(x, &d))));
    }
    out
}

/// The datas a table holds: its rows' and its included tables' rows' Data, with the match's table modifiers on
/// (gathered). TFTChampionSubsystem::IsRegisteredChampion asks this of the subsystem's champion table.
pub fn table_datas(w: &World, table: &ObjRef) -> Vec<ObjRef> {
    gathered(w, table).iter().filter_map(|(r, _)| loaded(w, &r.get(crate::n!("Data")))).collect()
}

/// The player's loot item pool as an orb's pick sees it (TFTLootItemPoolWeightCalculation): item data name -> Count, set while an
/// orb's pick runs.
#[derive(Default)]
pub struct ItemPoolCounts(pub RefCell<Option<HashMap<Name, i64>>>);

fn native_filter(w: &World, cls: Name) -> Option<TableFilter> {
    let t = tables(w);
    if let Some(f) = t.native_of.borrow().get(&cls) {
        return *f;
    }
    let f = {
        let fl = t.filters.borrow();
        // a native class the image has no description of (TFTCustomDataTableFilter) is its own chain
        let chain = w.image.chain(cls);
        if chain.is_empty() {
            fl.get(&cls).copied()
        } else {
            chain.iter().find_map(|c| fl.get(c).copied())
        }
    };
    t.native_of.borrow_mut().insert(cls, f);
    f
}

/// One filter asked of one data in a pick's context.
pub fn asks(w: &World, flt: &Value, ctx: &ObjRef, data: &ObjRef) -> bool {
    filter_says(w, flt, ctx, data)
}

/// The same with the data as the row being asked about, which a filter's script reads.
pub fn ask_row(w: &World, flt: &Value, ctx: &ObjRef, data: &ObjRef) -> bool {
    ctx.set(n!("RowIndex"), int(0));
    set_field(&ctx_n(ctx), "row", Value::Obj(data.clone()));
    filter_says(w, flt, ctx, data)
}

fn filter_says(w: &World, flt: &Value, ctx: &ObjRef, data: &ObjRef) -> bool {
    let Value::Obj(flt) = flt else { return true };
    // a row that names a table passes every filter unasked: they are asked again for that table's rows
    if w.image.is_a(data.cls, n!("TFTDataTable")) {
        return true;
    }
    if let Some(f) = native_filter(w, flt.cls) {
        return f(w, flt, ctx, data);
    }
    if flt.cls.as_str().ends_with("_C") && w.has_script(flt, "Evaluate") {
        return w.call(flt, "Evaluate", vec![Value::Obj(ctx.clone())]).truthy();
    }
    // a filter class without a test of its own answers no
    w.count_missing(&format!("table filter {}", flt.cls));
    false
}

// ---------------------------------------------------------------------------------------- filters that only answer
const QUESTION_STARTS: [&str; 51] = [
    "Get", "Is", "Has", "Find", "Count", "Evaluate", "Create", "Make", "Conv", "Can", "Does", "Not_", "Boolean", "Add_", "Subtract_", "Multiply_", "Divide_",
    "Less", "Greater", "Equal", "NotEqual", "Max", "Min", "Abs", "FTrunc", "Round", "FFloor", "FCeil", "FClamp", "Clamp", "Percent", "Select",
    "SpawnObject", "ActorHasGameplayTag", "Array_Length", "Array_Get", "Array_Contains", "Array_LastIndex", "Array_IsEmpty", "Array_IsNotEmpty",
    "Array_Find", "Array_IsValidIndex", "Map_Keys", "Map_Values", "Map_Find", "Map_Contains", "Map_Length", "BreakStruct", "Break", "", "",
];
// (and every Set...PropertyByName: a field of a rule made in the function)
const LOCAL_CHANGERS: [&str; 14] = [
    "Array_Add",
    "Array_AddUnique",
    "Array_Append",
    "Array_RemoveItem",
    "Array_Remove",
    "Array_Clear",
    "Array_Insert",
    "Array_Set",
    "Array_Resize",
    "Map_Add",
    "Map_Remove",
    "Map_Clear",
    "Set_Add",
    "EvaluateTargetRuleDestructiveWithOutArray",
];
const CALL_OPS: [&str; 5] = ["FinalFunction", "VirtualFunction", "LocalVirtualFunction", "LocalFinalFunction", "CallMath"];

/// Every statement node of a script's code tree (a list [position, op, ...] and what lies under it).
fn nodes<'a>(x: &'a J, out: &mut Vec<&'a J>) {
    if let Some(a) = x.as_array() {
        if a.len() >= 2 && a[0].is_i64() && a[1].is_string() {
            out.push(x);
        }
        for v in a {
            nodes(v, out);
        }
    }
}

fn question(short: &str) -> bool {
    QUESTION_STARTS.iter().filter(|q| !q.is_empty()).any(|q| short.starts_with(q))
}

/// What the script of a class's function (and of the script functions it calls) does besides working out its answer.
pub fn script_effects(w: &World, cls: Name, fname: &str) -> Vec<String> {
    let Some(found) = w.image.find_function(cls, Name::new(fname)) else { return vec![format!("{cls}.{fname}: no script")] };
    if found.native || found.raw_code.as_array().map_or(true, |a| a.is_empty()) {
        return vec![format!("{cls}.{fname}: no script")];
    }
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut todo: Vec<(String, Rc<crate::image::FuncDef>)> = vec![(fname.to_owned(), found)];
    while let Some((name, fdef)) = todo.pop() {
        if seen.contains(&name) {
            continue;
        }
        seen.push(name.clone());
        let mut all = Vec::new();
        nodes(&fdef.raw_code, &mut all);
        let mut made: Vec<String> = Vec::new();
        for node in &all {
            let k = &node[3];
            if node[1].as_str() == Some("LetObj") && k.as_array().map_or(false, |a| a.len() == 2) && k[0][1].as_str() == Some("LocalVariable") && k[1][1].as_str() == Some("CallMath") {
                let t = &k[1][2][0];
                let last = t.as_array().and_then(|a| a.last()).and_then(|x| x.as_str()).unwrap_or("");
                if last == "SpawnObject" || last == "CreateTargetRule" {
                    if let Some(v) = k[0][2][0][0].as_str() {
                        made.push(v.to_owned());
                    }
                }
            }
        }
        for node in &all {
            let op = node[1].as_str().unwrap_or("");
            if CALL_OPS.contains(&op) {
                let target = &node[2][0];
                let short: String = match target.as_array() {
                    Some(a) => a.last().and_then(|x| x.as_str()).unwrap_or("").to_owned(),
                    None => target.as_str().map(|s| s.to_owned()).unwrap_or_else(|| target.to_string()),
                };
                if let Some(local) = w.image.find_function(cls, Name::new(&short)) {
                    if !local.native && local.raw_code.as_array().map_or(false, |a| !a.is_empty()) {
                        todo.push((short, local));
                        continue;
                    }
                }
                // a target rule's own function: it changes the target data it is given, one made in this function; two of the
                // rules draw
                let rule = target.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()).filter(|_| short.starts_with("Apply"));
                if let Some(rule) = rule.filter(|r| w.image.is_a(Name::new(r), n!("TFTTargetRule"))) {
                    if rule == "TFTPickRandomNTargetRule" || rule == "TFTShuffleTargetRule" {
                        out.push(format!("{cls}.{name}: draws a random number ({rule})"));
                    } else if node[3][0][1].as_str() != Some("LocalVariable") {
                        out.push(format!("{cls}.{name}: {rule} on a variable of the object"));
                    }
                    continue;
                }
                let low = short.to_lowercase();
                if low.contains("rand") || low.contains("shuffle") {
                    out.push(format!("{cls}.{name}: draws a random number ({short})"));
                } else if LOCAL_CHANGERS.contains(&short.as_str()) || (short.starts_with("Set") && short.ends_with("PropertyByName")) {
                    let mut under = Vec::new();
                    nodes(&node[3], &mut under);
                    if under.iter().any(|c| matches!(c[1].as_str(), Some("InstanceVariable") | Some("DefaultVariable"))) {
                        out.push(format!("{cls}.{name}: {short} on a variable of the object"));
                    }
                } else if !question(&short) {
                    out.push(format!("{cls}.{name}: calls {short}"));
                }
            } else if op.starts_with("Let") && node[3].as_array().map_or(false, |a| !a.is_empty() && a[0].is_array()) {
                let mut dest = &node[3][0];
                while dest[1].as_str() == Some("StructMemberContext") && dest[3].as_array().map_or(false, |a| !a.is_empty()) {
                    dest = &dest[3][0];
                }
                let d1 = dest[1].as_str().unwrap_or("");
                if d1 == "LocalVariable" || d1 == "LocalOutVariable" {
                    continue;
                }
                if d1 == "Context" && dest[3].as_array().map_or(false, |a| !a.is_empty()) && dest[3][0][1].as_str() == Some("LocalVariable") {
                    if let Some(v) = dest[3][0][2][0][0].as_str() {
                        if made.iter().any(|m| m == v) {
                            continue;
                        }
                    }
                }
                out.push(format!("{cls}.{name}: writes through {d1}"));
            }
        }
    }
    out
}

fn only_answers(w: &World, cls: Name) -> bool {
    let t = tables(w);
    if let Some(v) = t.only.borrow().get(&cls) {
        return *v;
    }
    let v = native_filter(w, cls).is_some() || script_effects(w, cls, "Evaluate").is_empty();
    t.only.borrow_mut().insert(cls, v);
    v
}

fn filter_classes(v: &Value) -> Vec<Name> {
    v.items().iter().filter_map(|f| f.as_obj().map(|o| o.cls)).collect()
}

/// True when every filter this pick can ask only answers.
fn table_only_answers(w: &World, ctx: &ObjRef, rows: &[(Value, Option<ObjRef>)]) -> bool {
    let table = ctx.get_n(crate::n!("Table")).as_obj().cloned().unwrap();
    let extra = filter_classes(&ctx.get_n(crate::n!("DataFilters")));
    let k = (table.path.map(|p| p.0 as usize).unwrap_or_else(|| key(&table)), extra.clone());
    let t = tables(w);
    if let Some(v) = t.table_only.borrow().get(&k) {
        return *v;
    }
    let mut classes: Vec<Name> = extra;
    classes.extend(filter_classes(&table.get_n(crate::n!("Filters"))));
    for (row, inc) in rows {
        classes.extend(filter_classes(&row.get(crate::n!("DataFilters"))));
        if let Some(inc) = inc {
            classes.extend(filter_classes(&inc.get_n(crate::n!("Filters"))));
        }
    }
    classes.sort();
    classes.dedup();
    let v = classes.iter().all(|c| only_answers(w, *c));
    t.table_only.borrow_mut().insert(k, v);
    v
}

#[allow(clippy::too_many_arguments)]
fn row_passes(w: &World, ctx: &ObjRef, index: usize, row: &Value, inc: Option<&ObjRef>, data_class: Option<Name>, quick: bool) -> bool {
    let Some(data) = loaded(w, &row.get(crate::n!("Data"))) else { return false };
    if ctx.get_n(crate::n!("ExcludeResults")).items().iter().any(|x| x.as_obj().map_or(false, |o| Rc::ptr_eq(o, &data))) {
        return false;
    }
    if let Some(dc) = data_class {
        if !w.image.is_a(data.cls, dc) {
            return false;
        }
    }
    ctx.set(n!("RowIndex"), int(index as i64));
    set_field(&ctx_n(ctx), "row", Value::Obj(data.clone()));
    let table = ctx.get_n(crate::n!("Table"));
    let upper: Vec<Value> = if w.image.is_a(data.cls, n!("TFTDataTable")) {
        Vec::new()
    } else {
        let mut v = table.get(crate::n!("Filters")).items();
        v.extend(ctx.get_n(crate::n!("DataFilters")).items());
        v
    };
    if quick {
        let mut asked = upper.clone();
        asked.extend(row.get(crate::n!("DataFilters")).items());
        if let Some(inc) = inc {
            asked.extend(inc.get_n(crate::n!("Filters")).items());
        }
        let mut scripts = Vec::new();
        for flt in &asked {
            if matches!(flt, Value::Obj(o) if native_filter(w, o.cls).is_none()) {
                scripts.push(flt.clone());
            } else if !filter_says(w, flt, ctx, &data) {
                return false;
            }
        }
        return scripts.iter().all(|f| filter_says(w, f, ctx, &data));
    }
    let mut ok = true;
    for flt in &upper {
        if !filter_says(w, flt, ctx, &data) {
            ok = false;
            break;
        }
    }
    for flt in row.get(crate::n!("DataFilters")).items() {
        if !filter_says(w, &flt, ctx, &data) {
            return false;
        }
    }
    if let Some(inc) = inc {
        for flt in inc.get_n(crate::n!("Filters")).items() {
            if !filter_says(w, &flt, ctx, &data) {
                return false;
            }
        }
    }
    ok
}

/// TFTShopPoolTableWeightCalculation.
fn pool_weight(w: &World, ctx: &ObjRef, row: &Value, calc: &ObjRef) -> f64 {
    if calc.get_n(crate::n!("bDisabled")).truthy() {
        return 0.0;
    }
    let mut count = calc.get_n(crate::n!("StartingPoolCount")).f().trunc() as i64;
    // (the shop of the army the pick is for, as the modifiers find it: by the pick's TFTArmyContext)
    let his = context_army(w, ctx).as_obj().and_then(|a| crate::natives_shop::shop_of_army(w, a));
    let Some(shop) = his.or_else(|| crate::natives_shop::shop(w)) else {
        w.count_missing("table weight TFTShopPoolTableWeightCalculation (no pool in this world)");
        return count as f64;
    };
    let data = loaded(w, &row.get(crate::n!("Data"))).filter(|d| w.image.is_a(d.cls, n!("TFTActorData")));
    if let Some(data) = &data {
        count += shop_pool_delta(&shop, data);
        count -= ctx_n(ctx).get(crate::n!("picked")).items().iter().filter(|p| p.as_obj().map_or(false, |o| Rc::ptr_eq(o, data))).count() as i64;
    }
    // GetWeight: the weight after the count, then each WeightModifier in order (the unlock ones: tft-match shop.rs
    // unlock_modified, through the player's shop)
    let modify = |weight: f64| -> f64 {
        let mods: Vec<tft_match::shop::WeightModifier> = calc
            .get_n(crate::n!("WeightModifiers"))
            .items()
            .iter()
            .filter_map(|m| match m.as_obj().map(|o| o.cls.as_str().to_string()).as_deref() {
                Some("TFTUnlockSkipUnlockWeightModifier") => Some(tft_match::shop::WeightModifier::UnlockSkip),
                Some("TFTUnlockNoncontestedOddsWeightModifier") => Some(tft_match::shop::WeightModifier::UnlockNoncontested),
                _ => None,
            })
            .collect();
        match &data {
            Some(d) if !mods.is_empty() => shop.unlock_weight(d, &mods, weight),
            _ => weight,
        }
    };
    if num_or(&Value::Obj(ctx.clone()), "PickStrategy", NORMAL) != REPEAT {
        return if count > 0 { modify(count as f64) } else { 0.0 };
    }
    let nn = num_or(&Value::Obj(ctx.clone()), "PickCount", 1);
    if count < nn {
        return 0.0;
    }
    let (mut product, mut k) = (count, count);
    for _ in 0..(nn - 1).max(0) {
        k -= 1;
        product *= k;
    }
    modify(product as f64)
}

/// The shared pool's change for a unit, from the match's shop bridge.
fn shop_pool_delta(shop: &Rc<dyn crate::natives_shop::ShopBridge>, data: &ObjRef) -> i64 {
    shop.pool_delta(data)
}

fn row_weight(w: &World, ctx: &ObjRef, row: &Value) -> f64 {
    let Value::Obj(calc) = row.get(crate::n!("WeightCalculation")) else { return 1.0 };
    if calc.cls == n!("TFTDefaultWeightCalculation") {
        return calc.get_n(crate::n!("Weight")).f();
    }
    if calc.cls == n!("TFTShopPoolTableWeightCalculation") {
        return pool_weight(w, ctx, row, &calc);
    }
    if calc.cls == n!("TFTLootItemPoolWeightCalculation") {
        // the row's item's Count in the pick's item pool; 1 with no pool, for a row that is no item, or an item
        // the pool does not hold
        let counts = w.part::<ItemPoolCounts>("item pool counts");
        let counts = counts.0.borrow();
        let Some(pool) = counts.as_ref() else {
            // no pool set (every world but a match's loot world): 1, as a pick with no item pool component in its context is
            // weighed (a script's pick, a loot with bTrackSystemRewards false: natives_lootbox.rs).
            return 1.0;
        };
        return match loaded(w, &row.get(crate::n!("Data"))) {
            Some(d) if w.image.is_a(d.cls, n!("TFTItemData")) => pool.get(&d.name).map_or(1.0, |&c| c as f64),
            _ => 1.0,
        };
    }
    // a script's weight (Set 19 has one, WC_TwistedFate19_CopyCount_C: 0 while the army holds 3 to 5 copies of Twisted Fate)
    if w.has_script(&calc, "GetBaseWeight") {
        return w.call(&calc, "GetBaseWeight", vec![Value::Obj(ctx.clone())]).f();
    }
    w.count_missing(&format!("table weight {}", calc.cls));
    1.0
}

/// TFTItemTagDataTableFilter: an item whose tags hold all of RequiredTags and none of ExcludedTags. The row's data must be a
/// TFTItemData (else the row fails); each RequiredTag is among the data's ItemTags or their parents
/// (FGameplayTagContainer::HasTag), and no ExcludedTag is.
fn item_tag_filter(w: &World, flt: &ObjRef, _ctx: &ObjRef, data: &ObjRef) -> bool {
    // A row whose data is a TABLE passes every filter unasked (the carousel's item tables put theirs on item table rows); the
    // filters are asked again for that table's own rows; any other row is put to the filter (its own test or the script's).
    if w.image.is_a(data.cls, n!("TFTDataTable")) {
        return true;
    }
    // an item's tags are its ItemTags; anything else's its tags component
    let tags = match data.get(crate::n!("ItemTags")) {
        Some(t) if !t.is_none() => T::names(&t),
        _ => data_tags(data),
    };
    let need = T::names(&flt.get_n(crate::n!("RequiredTags")));
    let without = T::names(&flt.get_n(crate::n!("ExcludedTags")));
    need.iter().all(|t| T::has(&tags, *t, false)) && !without.iter().any(|t| T::has(&tags, *t, false))
}

pub const QUICK: bool = true;

/// What the pick gives, in the order drawn.
pub fn pick(w: &World, ctx: &ObjRef, data_class: Option<Name>, so_far: Vec<Value>) -> Vec<Value> {
    let Value::Obj(table) = ctx.get_n(crate::n!("Table")) else { return so_far };
    let rows = gathered(w, &table);
    let strategy = num_or(&Value::Obj(ctx.clone()), "PickStrategy", NORMAL);
    let count = num_or(&Value::Obj(ctx.clone()), "PickCount", 1);
    let picked: ListRef = Rc::new(RefCell::new(so_far));
    set_field(&ctx_n(ctx), "picked", Value::List(picked.clone()));
    let quick = QUICK && table_only_answers(w, ctx, &rows);
    let times = if strategy == ALL || strategy == REPEAT { 1 } else { count.max(0) };
    for _ in 0..times {
        let cand: Vec<usize> = (0..rows.len()).filter(|i| row_passes(w, ctx, *i, &rows[*i].0, rows[*i].1.as_ref(), data_class, quick)).collect();
        let chosen: Vec<usize> = if strategy == ALL {
            cand.clone()
        } else {
            let mut chosen = Vec::new();
            let mut cumulative = Vec::new();
            let mut total = 0.0;
            for i in &cand {
                total += row_weight(w, ctx, &rows[*i].0);
                cumulative.push(total);
            }
            if !cand.is_empty() && total > 0.0 {
                // the weighted draw: the next number of a pick whose draws were given (TablePickDraws), else the world's
                let slot = w.part::<crate::natives_kismet::TablePickDraws>("table pick draws");
                let recorded = slot.0.borrow_mut().as_mut().map(|(vals, used)| crate::natives_kismet::next_of(w, vals, used, "PickDataTableResultFromDataTable"));
                let f = match recorded {
                    Some(r) => crate::natives_kismet::frand_of(r),
                    None => {
                        tft_rng::tape::say("table pick", String::new);
                        w.frand32()
                    }
                };
                let x = total * f as f64 + 0.0;
                let last = cand.len() - 1;
                for (k, c) in cumulative.iter().enumerate() {
                    if k == last || x <= *c {
                        chosen = vec![cand[k]];
                        break;
                    }
                }
            }
            chosen
        };
        for i in chosen {
            let row = &rows[i].0;
            let data = loaded(w, &row.get(crate::n!("Data"))).unwrap();
            if w.image.is_a(data.cls, n!("TFTDataTable")) && !ctx.get_n(crate::n!("bDoNotRecurseOnDataTableResults")).truthy() {
                let child = child_context(w, ctx, i as i64, row, rows[i].1.as_ref(), &data);
                let so: Vec<Value> = picked.borrow().clone();
                let got = pick(w, &child, data_class, so);
                *picked.borrow_mut() = got;
                ctx.set(n!("ExcludeResults"), Value::new_list(child.get_n(crate::n!("ExcludeResults")).items()));
                continue;
            }
            let nn = num_or(row, "PickCount", 1) * if strategy == REPEAT { count } else { 1 };
            for _ in 0..nn.max(0) {
                picked.borrow_mut().push(Value::Obj(data.clone()));
            }
            if strategy == UNIQUE {
                let mut ex = ctx.get_n(crate::n!("ExcludeResults")).items();
                ex.push(Value::Obj(data.clone()));
                ctx.set(n!("ExcludeResults"), Value::new_list(ex));
            }
        }
    }
    let out = picked.borrow().clone();
    out
}

/// GetWeightsFromDataTable: the context made as a pick's; each row that passes the filters is weighed as the pick weighs it, its
/// share weight / the total (0 when the total is not above 0) times the shares above it; a row whose data is a table goes down
/// into that table (its child context), any other gives (its data, its share).
/// TFTLootSubsystem::GetExpectedGoldValueFromLootTable reads it.
pub fn probabilities(w: &World, ctx: &ObjRef, above: f64, out: &mut Vec<(ObjRef, f64)>) {
    let Value::Obj(table) = ctx.get_n(crate::n!("Table")) else { return };
    let rows = gathered(w, &table);
    let quick = QUICK && table_only_answers(w, ctx, &rows);
    let cand: Vec<usize> = (0..rows.len()).filter(|i| row_passes(w, ctx, *i, &rows[*i].0, rows[*i].1.as_ref(), None, quick)).collect();
    let weights: Vec<f64> = cand.iter().map(|i| row_weight(w, ctx, &rows[*i].0)).collect();
    let total: f64 = weights.iter().sum();
    for (k, &i) in cand.iter().enumerate() {
        let share = if total > 0.0 { weights[k] / total } else { 0.0 };
        let row = &rows[i].0;
        let Some(data) = loaded(w, &row.get(crate::n!("Data"))) else { continue };
        if w.image.is_a(data.cls, n!("TFTDataTable")) {
            let child = child_context(w, ctx, i as i64, row, rows[i].1.as_ref(), &data);
            probabilities(w, &child, above * share, out);
        } else {
            out.push((data, above * share));
        }
    }
}

/// On a tape the pick's draws are told as the calling script's; what stood there, to be put back.
fn tape_by(c: &crate::vm::Ctx) -> Option<String> {
    tft_rng::tape::on().then(|| tft_rng::tape::by(c.caller.as_ref().map_or(String::new(), |o| o.cls.as_str().to_owned())))
}

#[allow(clippy::too_many_arguments)]
pub fn pick_from_table_recorded(w: &World, c: &crate::vm::Ctx, kind: u64, table: &ObjRef, strategy: i64, count: i64, filters: Vec<Value>, components: Vec<Value>, exclude: Vec<Value>, data_class: Option<Name>) -> Vec<Value> {
    let rec = crate::natives_kismet::queue_of(w, c, kind);
    let slot = w.part::<crate::natives_kismet::TablePickDraws>("table pick draws");
    let before = slot.0.replace(rec.map(|v| (v, 0)));
    let by = tape_by(c);
    let got = pick_from_table(w, table, strategy, count, filters, components, exclude, data_class);
    by.into_iter().for_each(|x| drop(tft_rng::tape::by(x)));
    if let Some((vals, used)) = slot.0.replace(before) {
        crate::draw_audit::left_in_call(w, if kind == crate::natives_kismet::QUEUE_PICK_SINGLE_ROW { "PickSingleRowFromDataTable" } else { "PickFromDataTable" }, vals.len(), used);
    }
    got
}

#[allow(clippy::too_many_arguments)]
pub fn pick_from_table(w: &World, table: &ObjRef, strategy: i64, count: i64, filters: Vec<Value>, components: Vec<Value>, exclude: Vec<Value>, data_class: Option<Name>) -> Vec<Value> {
    let ctx = make_context(w, table, strategy, count, filters, components, exclude);
    pick(w, &ctx, data_class, Vec::new())
}

/// A TFTDataTablePickData row's own pick, as the carousel's spawn does it: its Pick with the ExcludeResults handed in; when that
/// gives nothing, each of its FallbackPicks in turn until one gives something. A Pick whose table is missing gives nothing (no
/// fallback is tried); a fallback whose table is missing is passed over.
pub fn pick_data(w: &World, data: &ObjRef, exclude: Vec<Value>, components: Vec<Value>, data_class: Option<Name>) -> Vec<Value> {
    let first = data.get_n(crate::n!("Pick"));
    if loaded(w, &first.get(crate::n!("Table"))).is_none() {
        return Vec::new();
    }
    let mut picks = vec![first];
    picks.extend(data.get_n(crate::n!("FallbackPicks")).items());
    for p in picks {
        let Some(table) = loaded(w, &p.get(crate::n!("Table"))) else { continue };
        let strategy = match p.get(crate::n!("TablePickStrategy")) {
            v if v.truthy() => v.i(),
            _ => NORMAL,
        };
        let count = num_or(&p, "PickCount", 1);
        let got = pick_from_table(w, &table, strategy, count, p.get(crate::n!("DataFilters")).items(), components.clone(), exclude.clone(), data_class);
        if !got.is_empty() {
            return got;
        }
    }
    Vec::new()
}

// ---------------------------------------------------------------------------------------------------- native filters
pub fn shop_cost(w: &World, data: &ObjRef) -> Option<(f64, Option<Name>)> {
    let compute = || {
        let shop = data.get_n(crate::n!("ShopComponent"));
        if shop.is_none() { None } else { Some((scalable(w, &shop.get(crate::n!("CostAmount")), 1.0), attr_name(&shop.get(crate::n!("CostCurrency"))))) }
    };
    // only the image's assets are kept by pointer: a data modifier's copy (data_modifiers.rs) is short-lived and a later copy may
    // take its place in memory with another ShopComponent
    if !Rc::ptr_eq(&crate::data_modifiers::asset(data), data) {
        return compute();
    }
    let t = tables(w);
    let k = key(data);
    if let Some(v) = t.shop_cost.borrow().get(&k) {
        return v.clone();
    }
    let v = compute();
    t.shop_cost.borrow_mut().insert(k, v.clone());
    v
}

fn shop_tier_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let tiers: Vec<i64> = flt.get_n(crate::n!("RestrictToTiers")).items().iter().map(|x| x.i()).collect();
    let mut drawn: Option<i64> = None;
    for comp in ctx.get_n(crate::n!("Components")).items() {
        if let Value::Obj(c) = comp {
            if w.image.is_a(c.cls, n!("TFTShopContext")) {
                // with a TFTShopContext in the pick, the data's tier must be the context's ShopTier (Birthday Reunion's
                // GetShopTier makes one)
                if drawn.is_none() {
                    let t = c.get_n(crate::n!("ShopTier"));
                    drawn = Some(if t.truthy() { t.i() } else { 0 });
                }
            } else if c.cls.as_str().contains("Shop") {
                w.count_missing(&format!("shop tier filter with {}", c.cls));
            }
        }
    }
    // TFTShopTierDataTableFilter: with RestrictToTiers set, the data's shop component must exist and its ShopTier be one of them;
    // with a shop context in the pick, the data's shop component must exist and its ShopTier be the context's. Data with no shop
    // component (a coin) fails either. A row that names a table is never filtered: a silver orb's DT_Shared_ChampionsTable.
    if w.image.is_a(data.cls, n!("TFTDataTable")) {
        return true;
    }
    let shop = data.get_n(crate::n!("ShopComponent"));
    let tier = if shop.is_none() { None } else { Some(shop.get(crate::n!("ShopTier")).i()) };
    let tiers_ok = tiers.is_empty() || tier.map_or(false, |t| tiers.contains(&t));
    let ctx_ok = match drawn {
        None => true,
        Some(d) => tier == Some(d),
    };
    tiers_ok && ctx_ok
}

fn army_asc(army: &Value) -> Option<Rc<AscN>> {
    army.as_obj().and_then(asc::asc_of)
}

fn charm_cost_filter(w: &World, _flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let army = context_army(w, ctx);
    if army.is_none() || !w.image.is_a(data.cls, n!("TFTCharmData")) {
        return false;
    }
    let Some((cost, Some(cur))) = shop_cost(w, data) else { return false };
    let Some(s) = army_asc(&army) else { return false };
    if !s.has_attr(cur) {
        return false;
    }
    (cost as f32) <= (s.value(cur) as f32)
}

fn charm_round_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    if context_army(w, ctx).is_none() || !w.image.is_a(data.cls, n!("TFTCharmData")) {
        return false;
    }
    let (now, stage) = (current_round_index(w), w.stage.get());
    let memo = (key(flt), key(data), now, stage);
    let t = tables(w);
    if let Some(v) = t.round_window.borrow().get(&memo) {
        return *v;
    }
    let mut v = false;
    let tags = data_tags(data);
    if let Value::Map(m) = flt.get_n(crate::n!("TaggedRoundBounds")) {
        let entries: Vec<(Key, Value)> = m.borrow().iter().map(|(k, x)| (k.clone(), x.clone())).collect();
        for (k, bounds) in entries {
            let tag = T::name_of(&thaw(&k));
            let (first, last) = (bounds.get(crate::n!("StartStageRound")), bounds.get(crate::n!("EndStageRound")));
            let start = round_index_of(w, first.get(crate::n!("X")).i(), first.get(crate::n!("Y")).i());
            let end = round_index_of(w, last.get(crate::n!("X")).i(), last.get(crate::n!("Y")).i());
            if start == -1 || !T::valid_name(tag) || !T::has(&tags, tag, false) {
                continue;
            }
            if start <= now && (now <= end || stage < last.get(crate::n!("X")).i()) {
                v = true;
                break;
            }
        }
    }
    t.round_window.borrow_mut().insert(memo, v);
    v
}

fn own_units(army: &ObjRef) -> Vec<(ObjRef, i64)> {
    if let Some(own) = army_entries(army) {
        return own.into_iter().map(|(u, wh, _)| (u, wh)).collect();
    }
    let e = army.ext_ref().unwrap();
    let a = e.actor().unwrap();
    match a.board() {
        Some(b) => b
            .all_units()
            .into_iter()
            .filter(|u| actor_ext(u).map_or(false, |x| x.actor().unwrap().team.get() == a.team.get() && !x.actor().unwrap().destroyed.get()))
            .map(|u| (u, BOARD))
            .collect(),
        None => Vec::new(),
    }
}

fn army_units_of_costs_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, _data: &ObjRef) -> bool {
    let army = context_army(w, ctx);
    let Some(army) = army.as_obj().filter(|a| is_army(a)).cloned() else { return true };
    let own = own_units(&army);
    let mut places = Vec::new();
    if flt.get_n(crate::n!("bConsiderBoardActors")).truthy() {
        places.push(BOARD);
    }
    if flt.get_n(crate::n!("bConsiderBenchActors")).truthy() {
        places.push(BENCH);
    }
    let costs: Vec<f64> = flt.get_n(crate::n!("PossibleUnitCosts")).items().iter().map(|x| x.i() as f64).collect();
    let currency = attr_name(&flt.get_n(crate::n!("Currency")));
    let mut nn = 0;
    for place in places {
        for (u, wh) in &own {
            if *wh != place {
                continue;
            }
            let d = actor_ext(u).and_then(|e| e.actor().unwrap().data.borrow().clone()).map(Value::Obj).unwrap_or(Value::None);
            if let Some((c, cur)) = base_cost(w, &d) {
                if cur == currency && costs.iter().any(|x| (c as f32) == (*x as f32)) {
                    nn += 1;
                }
            }
        }
    }
    flt.get_n(crate::n!("NumUnitsRequired")).i() <= nn
}

fn exclude_data_filter(w: &World, flt: &ObjRef, _ctx: &ObjRef, data: &ObjRef) -> bool {
    !flt.get_n(crate::n!("DataToExclude")).items().iter().any(|x| loaded(w, x).map_or(false, |o| Rc::ptr_eq(&o, data)))
}

/// TFTIncludeDataDataTableFilter: the row's data must be one of DataToInclude (an empty list passes nothing; no data: fails).
fn include_data_filter(w: &World, flt: &ObjRef, _ctx: &ObjRef, data: &ObjRef) -> bool {
    flt.get_n(crate::n!("DataToInclude")).items().iter().any(|x| loaded(w, x).map_or(false, |o| Rc::ptr_eq(&o, data)))
}

/// A row whose data is no item passes; an item passes unless it is one of ItemsToExclude or of the ExcludedItems of the pick's
/// TFTExcludedItemsDataTableContextComponent (none, or an empty list: it passes).
fn exclude_items_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    if !w.image.is_a(data.cls, n!("TFTItemData")) {
        return true;
    }
    let is_it = |x: &Value| loaded(w, x).map_or(false, |o| Rc::ptr_eq(&o, data));
    if flt.get_n(crate::n!("ItemsToExclude")).items().iter().any(is_it) {
        return false;
    }
    match context_component(w, ctx, Some(n!("TFTExcludedItemsDataTableContextComponent"))) {
        None => true,
        Some(comp) => !comp.get_n(crate::n!("ExcludedItems")).items().iter().any(is_it),
    }
}

/// With the row's data there, the answer starts as the filter's bDefaultEvaluationResult, the filter's OnRowEvaluation delegate
/// is called and may change it. The scripts' async action makes such a filter (augments_rest.rs custom_rows); the Reforger's row
/// rule is bound here by the engine itself (consumables.rs reforge_row); a filter with nothing bound answers its default
/// (counted).
fn custom_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let default = flt.get_n(crate::n!("bDefaultEvaluationResult")).truthy();
    if !flt.n.borrow().get(crate::n!("action")).is_none() {
        return crate::augments_rest::custom_rows(w, flt, ctx, data); // made by a script (augments_rest.rs)
    }
    let rule = flt.n.borrow().get(crate::n!("reforge"));
    if rule.is_none() {
        w.count_missing("custom table filter with no row rule");
        return default;
    }
    crate::consumables::reforge_row(w, &rule, data, default)
}

fn army_actor_level_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let army = context_army(w, ctx);
    let Some(army) = army.as_obj().filter(|a| is_army(a)).cloned() else { return true };
    if !w.image.is_a(data.cls, n!("TFTActorData")) {
        return true;
    }
    let own = own_units(&army);
    let (required, excluded) = (flt.get_n(crate::n!("RequiredActorLevels")).items(), flt.get_n(crate::n!("ExcludedActorLevels")).items());
    let overrides = flt.get_n(crate::n!("TraitOverrides")).items();
    for (u, _) in own {
        let e = actor_ext(&u).unwrap();
        let a = e.actor().unwrap();
        if !a.data.borrow().as_ref().map_or(false, |d| Rc::ptr_eq(&crate::data_modifiers::asset(d), data)) {
            continue;
        }
        let (mut need, mut never) = (required.clone(), excluded.clone());
        for o in &overrides {
            let t = o.get(crate::n!("Trait"));
            if !t.is_none() && crate::traits::has_trait(w, &Value::Obj(u.clone()), &t) {
                need = o.get(crate::n!("RequiredActorLevels")).items();
                never = o.get(crate::n!("ExcludedActorLevels")).items();
                break;
            }
        }
        let level = a.asc.value_or(n!("Level"), 1.0) as i64;
        if !need.is_empty() && !need.iter().any(|x| x.i() == level) {
            return false;
        }
        if !never.is_empty() && never.iter().any(|x| x.i() == level) {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------- the army's traits, units and items
/// The traits a data grants: an item's, by its effects' TFTTraitEffectComponents.
pub(crate) fn granted_traits(w: &World, data: &ObjRef) -> Vec<ObjRef> {
    let mut out: Vec<ObjRef> = Vec::new();
    if !w.image.is_a(data.cls, n!("TFTItemData")) {
        return out;
    }
    for e in data.get_n(crate::n!("ItemEffectsComponent")).get(crate::n!("ItemEffects")).items() {
        let Some(cls) = e.get(crate::n!("Effect")).class_name() else { continue };
        for c in asc::fd(&w.image.class_defaults(cls), crate::n!("GEComponents")).items() {
            let Value::Obj(c) = c else { continue };
            if let (true, Value::Obj(t)) = (w.image.is_a(c.cls, n!("TFTTraitEffectComponent")), c.get_n(crate::n!("Trait"))) {
                if !out.iter().any(|x| Rc::ptr_eq(x, &t)) {
                    out.push(t);
                }
            }
        }
    }
    out
}

/// (count, level) of the army's trait (GetTraitCountAndLevelForArmy): 0, 0 without its actor.
fn trait_count_level(army: &Value, t: &ObjRef) -> (i64, i64) {
    match crate::traits::find_trait_actor(army, &Value::Obj(t.clone())) {
        Some(a) => (a.get_n(crate::n!("TraitCount")).i(), crate::traits::level_of(&a) as i64),
        None => (0, 0),
    }
}

/// TFTDataGrantsActiveTraitDataTableFilter: no army in the context: passes; a data that grants no trait fails; else whether a
/// granted trait is active in the army (level above 0) must be bRequireActiveTrait.
fn grants_active_trait_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let army = context_army(w, ctx);
    if army.as_obj().map_or(true, |a| !is_army(a)) {
        return true;
    }
    let granted = granted_traits(w, data);
    !granted.is_empty() && granted.iter().any(|t| trait_count_level(&army, t).1 > 0) == flt.get_n(crate::n!("bRequireActiveTrait")).truthy()
}

/// TFTDataGrantsActiveTraitWithNumOfAlliesDataTableFilter: the test above, then one of the granted traits must be (level above 0)
/// == bRequireActiveTrait with MinAllies <= count <= MaxAllies.
fn grants_active_trait_allies_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let army = context_army(w, ctx);
    if army.as_obj().map_or(true, |a| !is_army(a)) {
        return true;
    }
    if !grants_active_trait_filter(w, flt, ctx, data) {
        return false;
    }
    let active = flt.get_n(crate::n!("bRequireActiveTrait")).truthy();
    let (min, max) = (flt.get_n(crate::n!("MinAllies")).i(), flt.get_n(crate::n!("MaxAllies")).i());
    granted_traits(w, data).iter().any(|t| {
        let (count, level) = trait_count_level(&army, t);
        (level > 0) == active && min <= count && count <= max
    })
}

/// TFTActorDataOwnedByArmyDataTableFilter: no army: passes; a champion data is owned when the army has a unit whose BASE data it
/// is, an item data when the army's item bench or a unit of the army holds one; the row passes when owned differs from
/// bReturnUnowned.
fn owned_by_army_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let army = context_army(w, ctx);
    let Some(army) = army.as_obj().filter(|a| is_army(a)).cloned() else { return true };
    let own = own_units(&army);
    let owned = if w.image.is_a(data.cls, n!("TFTItemData")) {
        std::iter::once(army.clone()).chain(own.into_iter().map(|x| x.0)).any(|h| {
            crate::items::items_of(&Value::Obj(h)).iter().any(|i| {
                actor_ext(i).is_some_and(|e| {
                    let a = e.actor().unwrap();
                    let is_it = a.data.borrow().as_ref().map_or(false, |d| Rc::ptr_eq(&crate::data_modifiers::asset(d), data));
                    !a.destroyed.get() && is_it
                })
            })
        })
    } else {
        own.iter().any(|(u, _)| crate::natives_more::base_data(u).map_or(false, |d| Rc::ptr_eq(&d, data)))
    };
    owned != flt.get_n(crate::n!("bReturnUnowned")).truthy()
}

/// TFTChampionCopyCapDataTableFilter: MaxCopies above 0, an army and an actor data, else the row passes; with CappedCosts only a
/// data whose shop cost (rounded half up) is listed is counted. The copies: every living champion of the army (board, bench, off
/// the grid) whose data it is, at 1 to 4 stars: NumCopiesToStarUp ^ (star - 1); the row passes below MaxCopies.
fn copy_cap_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let cap = flt.get_n(crate::n!("MaxCopies")).i();
    let army = context_army(w, ctx);
    let Some(army) = army.as_obj().filter(|a| is_army(a)).cloned() else { return true };
    if cap <= 0 || !w.image.is_a(data.cls, n!("TFTActorData")) {
        return true;
    }
    let costs = flt.get_n(crate::n!("CappedCosts")).items();
    if !costs.is_empty() {
        let cost = (shop_cost(w, data).map_or(0.0, |c| c.0) + 0.5).floor() as i64;
        if !costs.iter().any(|c| c.i() == cost) {
            return true;
        }
    }
    let per_star = match data.get_n(crate::n!("NumCopiesToStarUp")) {
        v if v.truthy() => v.i(),
        _ => 3,
    };
    let copies: i64 = own_units(&army)
        .iter()
        .filter_map(|(u, _)| {
            let e = actor_ext(u)?;
            let a = e.actor()?;
            let is_it = a.data.borrow().as_ref().map_or(false, |d| Rc::ptr_eq(&crate::data_modifiers::asset(d), data));
            let star = a.asc.value_or(n!("Level"), 1.0) as i64;
            (is_it && (1..=4).contains(&star)).then(|| per_star.pow((star - 1) as u32))
        })
        .sum();
    copies < cap
}

/// TFTRoundStageDataTableFilter: the round now is at or after RoundBounds.StartStageRound (a round the match does not have: no),
/// and at or before EndStageRound or in a stage up to its stage. (RoundsToExclude is empty in every object of the set.)
fn round_stage_filter(w: &World, flt: &ObjRef, _ctx: &ObjRef, _data: &ObjRef) -> bool {
    let bounds = flt.get_n(crate::n!("RoundBounds"));
    let at = |v: &Value| (v.get(crate::n!("X")).i(), v.get(crate::n!("Y")).i());
    let (first, last) = (at(&bounds.get(crate::n!("StartStageRound"))), at(&bounds.get(crate::n!("EndStageRound"))));
    let (start, end) = (round_index_of(w, first.0, first.1), round_index_of(w, last.0, last.1));
    let now = current_round_index(w);
    start != -1 && start <= now && (now <= end || w.stage.get() <= last.0)
}

/// TFTLootBadLuckValueDataTableFilter: with a TFTLootBadLuckContext whose StackCount has reached StackThreshold (above 0), a loot
/// data passes only when its EquivalentGoldValue is the context's ExpectedGoldValue or more.
fn loot_bad_luck_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let threshold = flt.get_n(crate::n!("StackThreshold")).i();
    let Some(bad) = context_component(w, ctx, Some(n!("TFTLootBadLuckContext"))) else { return true };
    let num = |v: Value| if v.is_none() { 0.0 } else { v.f() };
    if threshold < 1 || bad.get_n(crate::n!("StackCount")).i() < threshold || !w.image.is_a(data.cls, n!("TFTLootData")) {
        return true;
    }
    num(bad.get_n(crate::n!("ExpectedGoldValue"))) as f32 <= num(data.get_n(crate::n!("EquivalentGoldValue"))) as f32
}

/// TFTLootDropViableDataTableFilter: a loot whose drop table can give something under the pick's own filters, the loot's
/// TableFilters and the pick's context: at least one row that passes (no draw), or, with bRequireAllRowsViable, one in EVERY
/// table the drop table's own rows name (each asked with the drop table's and the row's filters too).
fn loot_viable_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    if !w.image.is_a(data.cls, n!("TFTLootData")) {
        return true;
    }
    let Some(drop) = loaded(w, &data.get_n(crate::n!("DropDataTable"))) else { return true };
    let mut filters = ctx.get_n(crate::n!("DataFilters")).items();
    filters.extend(data.get_n(crate::n!("TableFilters")).items());
    let gives = |table: &ObjRef, filters: Vec<Value>| {
        let c = make_context(w, table, NORMAL, 1, filters, ctx.get_n(crate::n!("Components")).items(), Vec::new());
        let mut out = Vec::new();
        probabilities(w, &c, 1.0, &mut out);
        !out.is_empty()
    };
    if !flt.get_n(crate::n!("bRequireAllRowsViable")).truthy() {
        return gives(&drop, filters);
    }
    drop.get_n(crate::n!("Rows")).items().iter().all(|row| match loaded(w, &row.get(crate::n!("Data"))) {
        Some(t) if w.image.is_a(t.cls, n!("TFTDataTable")) => {
            let mut f = filters.clone();
            f.extend(drop.get_n(crate::n!("Filters")).items());
            f.extend(row.get(crate::n!("DataFilters")).items());
            gives(&t, f)
        }
        _ => true,
    })
}

/// TFTIsTraitAttributeInRangeDataTableFilter: the army's trait actor's attribute (a float) is at or above the lower bound and
/// below the upper: MinBound and MaxBound, or with TierValueCurveOverride the curve at them. No trait actor, trait or attribute:
/// the row passes.
fn trait_attribute_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, _data: &ObjRef) -> bool {
    let Some(attr) = attr_name(&flt.get_n(crate::n!("Attribute"))) else { return true };
    let Some(a) = crate::traits::find_trait_actor(&context_army(w, ctx), &flt.get_n(crate::n!("TraitData"))) else { return true };
    let Some(s) = asc::asc_of(&a) else { return true };
    let value = s.value(attr) as f32;
    let row = flt.get_n(crate::n!("TierValueCurveOverride")).get(crate::n!("RowHandle"));
    let table = row.get(crate::n!("CurveTable")).as_obj().and_then(|o| o.path);
    let name = row.get(crate::n!("RowName")).name();
    let bound = |k: Name| {
        let x = flt.get_n(k).i() as f64;
        match (table, name) {
            (Some(t), Some(r)) => w.image.curve(t, r.as_str(), x).unwrap_or(x) as f32,
            _ => x as f32,
        }
    };
    bound(n!("MinBound")) <= value && value < bound(n!("MaxBound"))
}

/// The charms offered to an army, oldest first (TFTArmyCharmData.OfferedCharmsHistory).
pub fn offered_charms(army: &ObjRef) -> ListRef {
    let got = army.props().get(&n!("@charms_offered")).cloned();
    match got {
        Some(Value::List(l)) => l,
        _ => {
            let l = Rc::new(RefCell::new(Vec::new()));
            army.set(n!("@charms_offered"), Value::List(l.clone()));
            l
        }
    }
}

fn charm_cooldown_filter(w: &World, flt: &ObjRef, ctx: &ObjRef, data: &ObjRef) -> bool {
    let army = context_army(w, ctx);
    let Some(army) = army.as_obj().cloned() else { return false };
    if !w.image.is_a(data.cls, n!("TFTCharmData")) {
        return false;
    }
    let history = offered_charms(&army).borrow().clone();
    let at = (0..history.len()).rev().find(|i| history[*i].as_obj().map_or(false, |o| Rc::ptr_eq(o, data)));
    let Some(at) = at else { return true };
    let tags = data_tags(data);
    let mut cooldown = flt.get_n(crate::n!("DefaultCooldown")).i();
    for entry in flt.get_n(crate::n!("AppearanceCooldowns")).items() {
        let tag = T::name_of(&entry.get(crate::n!("CharmTag")));
        if T::valid_name(tag) && T::has(&tags, tag, false) {
            cooldown = entry.get(crate::n!("Cooldown")).i();
            break;
        }
    }
    cooldown < (history.len() - at) as i64
}

/// A native table filter class of another module (augment_offers.rs), known to every world from its start.
pub fn add_filter(w: &World, cls: Name, f: TableFilter) {
    tables(w).filters.borrow_mut().insert(cls, f);
}

pub fn register(w: &mut World) {
    {
        let t = tables(w);
        let mut f = t.filters.borrow_mut();
        f.insert(n!("TFTShopTierDataTableFilter"), shop_tier_filter);
        f.insert(n!("TFTItemTagDataTableFilter"), item_tag_filter);
        f.insert(n!("TFTCharmCostDataTableFilter"), charm_cost_filter);
        f.insert(n!("TFTCharmRoundStageDataTableFilter"), charm_round_filter);
        f.insert(n!("TFTArmyHasNumUnitsOfCostsDataTableFilter"), army_units_of_costs_filter);
        f.insert(n!("TFTRegisteredChampionDataFilter"), |_, _, _, _| true);
        f.insert(n!("TFTExcludeDataDataTableFilter"), exclude_data_filter);
        f.insert(n!("TFTIncludeDataDataTableFilter"), include_data_filter);
        f.insert(n!("TFTArmyActorLevelDataTableFilter"), army_actor_level_filter);
        f.insert(n!("TFTCharmAppearanceCooldownDataTableFilter"), charm_cooldown_filter);
        f.insert(n!("TFTExcludeItemsDataTableFilter"), exclude_items_filter);
        f.insert(n!("TFTCustomDataTableFilter"), custom_filter);
        f.insert(n!("TFTDataGrantsActiveTraitDataTableFilter"), grants_active_trait_filter);
        f.insert(n!("TFTDataGrantsActiveTraitWithNumOfAlliesDataTableFilter"), grants_active_trait_allies_filter);
        f.insert(n!("TFTActorDataOwnedByArmyDataTableFilter"), owned_by_army_filter);
        f.insert(n!("TFTChampionCopyCapDataTableFilter"), copy_cap_filter);
        f.insert(n!("TFTRoundStageDataTableFilter"), round_stage_filter);
        f.insert(n!("TFTLootBadLuckValueDataTableFilter"), loot_bad_luck_filter);
        f.insert(n!("TFTLootDropViableDataTableFilter"), loot_viable_filter);
        f.insert(n!("TFTIsTraitAttributeInRangeDataTableFilter"), trait_attribute_filter);
    }
    reg(w, &["TFTRoundSubsystem::GetCurrentRoundIndex"], |w, _, _| int(current_round_index(w)));
    reg(w, &["TFTRoundSubsystem::GetRoundIndexFromStageAndRoundNumber"], |w, _, a| int(round_index_of(w, opt(a, 0, int(0)).i(), opt(a, 1, int(0)).i())));
    reg(w, &["TFTDataTableContext::GetContextComponent"], |w, c, a| match c.obj.as_ref() {
        Some(o) => context_component(w, o, arg(a, 0).class_name()).map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    });
    reg(w, &["TFTDataTableContext::GetTableRowData"], |_, c, _| match c.obj.as_ref() {
        Some(o) => o.n.borrow().get(crate::n!("row")),
        None => Value::None,
    });
    reg(w, &["TFTArmyContext::ConstructArmyContext"], |w, _, a| Value::Obj(army_context(w, &arg(a, 0))));
    reg(w, &["TFTArmyContext::ConstructArmyContextAsArray"], |w, _, a| Value::new_list(vec![Value::Obj(army_context(w, &arg(a, 0)))]));
    // PickDataTableResultFromDataTable: the same pick as PickFromDataTable's but for bDoNotRecurseOnDataTableResults: a picked
    // row that is a table is given as itself (Stimmy's loot tables)
    reg(w, &["TFTDataSubsystem::PickDataTableResultFromDataTable"], |w, c, a| {
        let p = arg(a, 0);
        let Value::Obj(table) = p.get(crate::n!("Table")) else { return Value::new_list(Vec::new()) };
        let strategy = match p.get(crate::n!("TablePickStrategy")) {
            v if v.truthy() => v.i(),
            _ => NORMAL,
        };
        let count = match p.get(crate::n!("PickCount")) {
            Value::None => 1,
            v if !v.truthy() => 0,
            v => v.i(),
        };
        let ctx = make_context(w, &table, strategy, count, p.get(crate::n!("DataFilters")).items(), p.get(crate::n!("ContextComponents")).items(), p.get(crate::n!("ExcludeResults")).items());
        ctx.set(n!("bDoNotRecurseOnDataTableResults"), Value::Bool(true));
        // where the call's draws were given beforehand, its weighted draws take those numbers, in order; else the world draws
        let rec = crate::natives_kismet::queue_of(w, c, crate::natives_kismet::QUEUE_TABLE_PICK);
        let slot = w.part::<crate::natives_kismet::TablePickDraws>("table pick draws");
        let before = slot.0.replace(rec.map(|v| (v, 0)));
        let by = tape_by(c);
        let got = pick(w, &ctx, arg(a, 1).class_name(), Vec::new());
        by.into_iter().for_each(|x| drop(tft_rng::tape::by(x)));
        if let Some((vals, used)) = slot.0.replace(before) {
            crate::draw_audit::left_in_call(w, "PickDataTableResultFromDataTable", vals.len(), used);
        }
        Value::new_list(got)
    });
    // TFTDataTable::ContainsData(Data): one of the table's own rows (not its includes, not a modifier's) holds that data
    reg(w, &["TFTDataTable::ContainsData"], |w, c, a| {
        let (Some(table), Value::Obj(d)) = (c.obj.clone(), arg(a, 0)) else { return b(false) };
        b(table.get_n(crate::n!("Rows")).items().iter().any(|r| loaded(w, &r.get(crate::n!("Data"))).is_some_and(|x| Rc::ptr_eq(&x, &d))))
    });
    reg(w, &["TFTDataSubsystem::PickFromDataTable"], |w, c, a| {
        // the units of a fight set up from given boards already hold the pair the gloves gave (natives_more.rs
        // GetRecommendedItems says the same for Lucky Gloves). Plain Thief's Gloves pick from their own LevelTables[TGLevel]: a
        // pick here would give a second, random pair
        if c.caller.as_ref().is_some_and(|o| o.cls.as_str().starts_with("GA_ThiefsGloves")) && w.part::<crate::fight_play::FromRecord>("from record").0.get() {
            return Value::new_list(Vec::new());
        }
        let p = arg(a, 0);
        let Value::Obj(table) = p.get(crate::n!("Table")) else { return Value::new_list(Vec::new()) };
        let strategy = match p.get(crate::n!("TablePickStrategy")) {
            v if v.truthy() => v.i(),
            _ => NORMAL,
        };
        let count = match p.get(crate::n!("PickCount")) {
            Value::None => 1,
            v if !v.truthy() => 0,
            v => v.i(),
        };
        Value::new_list(pick_from_table_recorded(
            w,
            c,
            crate::natives_kismet::QUEUE_PICK_FROM_TABLE,
            &table,
            strategy,
            count,
            p.get(crate::n!("DataFilters")).items(),
            p.get(crate::n!("ContextComponents")).items(),
            p.get(crate::n!("ExcludeResults")).items(),
            arg(a, 1).class_name(),
        ))
    });
}
