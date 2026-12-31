//! Armories: a few choices drawn from the game's tables (an anvil's items, an augment's, a trait's), one of which the player
//! takes.
//!
//! An ANVIL (TFTArmoryKeyData: DA_AnvilComponent, DA_AnvilCompletedItems, DA_AnvilArtifact) is a bench actor the loot gives
//! (match_loot.rs; tft-match Army.armory_keys); SOLD it opens its ArmoryData (priority Default, no timeout override,
//! LastChoice, TakeOne). A script's grant (GrantArmoryFromAsset ...: natives_armory.rs) opens one the same way. A grant makes
//! the instance (its handle the player's next) and puts it in the player's queue; with none open the waiting one of the highest
//! priority opens and a table armory's choices are drawn then; a choice is taken (its cost paid, its data granted; then
//! OnArmoryChoiceSelected) or a timeout takes one.
//!
//! In the match the player's armory is its army world's (charms_match.rs; the decisions in charms_armory.rs): the env's
//! OPEN_ANVIL k sells the k-th anvil held, PICK_ARMORY c takes a choice of the open armory. An armory nobody chooses from gives
//! its timeout choice: by its timer, or, in driver.rs, at the end of its player's turn.

use std::cell::RefCell;

use crate::fx::HashMap;
use crate::n;
use crate::py::*;
use crate::tables::{loaded, pick_from_table};
use crate::value::*;
use crate::world::World;

pub const TAKE_ONE: i64 = 0; // ETFTArmoryTakeMode
pub const TAKE_ALL: i64 = 1;
pub const LOW: i64 = 0; // ETFTArmoryPriority
pub const DEFAULT: i64 = 1;
pub const HIGH: i64 = 2;
pub const LAST_CHOICE: i64 = 0; // ETFTArmoryTimeoutSelection
pub const FIRST_CHOICE: i64 = 1;
pub const RANDOM_CHOICE: i64 = 2;
pub const SET_CHAMPION: i64 = 0; // ETFTArmorySetDataType
pub const SET_ITEM: i64 = 1;
pub static ITEMS_TABLE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Shared/DataTables/DA_18_ItemsTable.DA_18_ItemsTable"));
pub static CHAMPIONS_TABLE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Shared/DataTables/DT_18_ChampionsTable.DT_18_ChampionsTable"));
pub const SUBSYSTEM: &str = "TFTArmoryPlayerSubsystem";
/// the player subsystem's delegate (data, handle)
pub const SELECTED: &str = "OnArmoryChoiceSelected";
/// a choice costs something when |CostAmount| (a float) is above 1e-8
pub const COST_TOLERANCE: f64 = 1e-8;

/// The seconds an armory stays open from its opening, for every one that is not timerless and whose grant names none of its own
/// (SelectionTimeoutSecsOverride above 0).
pub const SELECTION_SECS: f64 = 30.0;

/// The instance's seconds: none when it is timerless, the grant's own when above 0, else SELECTION_SECS.
pub fn selection_secs(timerless: bool, own: f64) -> f64 {
    match () {
        _ if timerless => 0.0,
        _ if own > 0.0 => own,
        _ => SELECTION_SECS,
    }
}

/// How a choice's data is delivered: Destination Default (0), SlotIndex -1, FallbackPolicy None (0), no LootData,
/// CopiesAvailable 1.
pub fn realize_delivery() -> Value {
    st(&[("Destination", int(0)), ("SlotIndex", int(-1)), ("FallbackPolicy", int(0)), ("LootData", Value::None), ("CopiesAvailable", int(1))])
}

/// The TFTArmoryKeyData of that name (an anvil the army holds is kept by name).
pub fn key_data(w: &World, name: Name) -> Option<ObjRef> {
    let index = w.image.memo("armory keys", || {
        let mut c: HashMap<Name, Name> = HashMap::default();
        for path in &w.image.raw_order {
            if w.image.raw[path]["class"].as_str() == Some("TFTArmoryKeyData") && !path.as_str().contains("Default__") {
                c.insert(Name::new(path.as_str().rsplit('.').next().unwrap_or("")), *path);
            }
        }
        c
    });
    let path = index.get(&name).copied()?;
    w.image.object(path)
}

/// The table a choice with bUseSetDataTable picks from: the armory subsystem's RegisteredItemDataTable (Item) or
/// RegisteredChampionDataTable (Champion).
pub fn set_table(w: &World, kind: i64) -> Option<ObjRef> {
    w.image.object_str(if kind == SET_ITEM { *ITEMS_TABLE } else { *CHAMPIONS_TABLE })
}

/// A choice's CostAmount (a float of the data).
pub fn cost_of(choice: &Value) -> f64 {
    let v = choice.get(n!("CostAmount"));
    if v.truthy() {
        v.f() as f32 as f64
    } else {
        0.0
    }
}

/// TFTArmoryInstance: the armory data, its choices (ArmoryChoiceInstances' SelectedDataRow, in order) and what each
/// costs, the tables still to draw them from (ArmoryTables), how a timeout chooses, how many may be taken, its
/// priority in the queue, its handle, bIsTimerless and bDoNotGrantLoot.
#[derive(Clone)]
pub struct Armory {
    /// the armory data (None: a data set's armory, GrantArmoryFromDataSet)
    pub data: Option<ObjRef>,
    /// one that holds nothing (None) is a choice like any other (an entry of a data set may be empty); taken it gives nothing
    pub choices: Vec<Option<ObjRef>>,
    pub tables: Vec<Value>,
    pub timeout: i64,
    pub take: i64,
    pub priority: i64,
    pub costs: Vec<f64>,
    pub handle: i64,
    pub timerless: bool,
    pub no_loot: bool,
    /// how long it stays open (selection_secs; 0.0 when timerless)
    pub timeout_secs: f64,
    /// what a script's armory without a data is called for the player's view: the script's class, with ".Tables" when it was
    /// made from tables (natives_armory.rs). None: it has a data
    pub by: Option<Name>,
}

impl Armory {
    /// The choice its timer takes, from 0; None when it has no timer or draws one at random.
    pub fn timeout_choice(&self) -> Option<usize> {
        match self.timeout {
            _ if self.timerless || self.choices.is_empty() => None,
            FIRST_CHOICE => Some(0),
            RANDOM_CHOICE => None,
            _ => Some(self.choices.len() - 1),
        }
    }
}

/// The instance an armory data makes. A data-asset armory lists its choices at once (each with its CostAmount), shuffled with
/// bShuffleEntries; a table armory keeps its tables, drawn when it opens. TakeMode is the data's; TimeoutSelection and
/// bDoNotGrantLoot the grant's.
pub fn instance(w: &World, data: &ObjRef, priority: i64, timeout: i64, timerless: bool, no_loot: bool) -> Armory {
    let take = match data.get_n(n!("TakeMode")) {
        Value::None => TAKE_ONE,
        v => v.i(),
    };
    let timeout_secs = selection_secs(timerless, 0.0);
    if w.image.is_a(data.cls, n!("TFTDataAssetArmoryData")) {
        let mut listed: Vec<(ObjRef, f64)> = Vec::new();
        for c in data.get_n(n!("DataAssetChoices")).items() {
            if let Some(d) = loaded(w, &c.get(n!("Data"))) {
                listed.push((d, cost_of(&c)));
            }
        }
        if data.get_n(n!("bShuffleEntries")).truthy() {
            shuffle(w, &mut listed);
        }
        let costs = listed.iter().map(|x| x.1).collect();
        let choices = listed.into_iter().map(|x| Some(x.0)).collect();
        return Armory { data: Some(data.clone()), choices, tables: Vec::new(), timeout, take, priority, costs, handle: 0, timerless, no_loot, timeout_secs, by: None };
    }
    Armory { data: Some(data.clone()), choices: Vec::new(), tables: data.get_n(n!("DataTableChoices")).items(), timeout, take, priority, costs: Vec::new(), handle: 0, timerless, no_loot, timeout_secs, by: None }
}

/// GrantArmoryFromDataSet's instance: one with no armory data whose choices are the data set's entries in their order
/// (unshuffled), each costing nothing; TakeMode, TimeoutSelection, bDoNotGrantLoot and Priority the grant's.
pub fn data_set_instance(choices: Vec<Option<ObjRef>>, priority: i64, timeout: i64, take: i64, timerless: bool, no_loot: bool) -> Armory {
    let costs = vec![0.0; choices.len()];
    Armory { data: None, choices, tables: Vec::new(), timeout, take, priority, costs, handle: 0, timerless, no_loot, timeout_secs: selection_secs(timerless, 0.0), by: None }
}

/// ArmoryGrantOverrides: by armory data (none: for grants without one) what a script wants at the places of what the armory
/// will list. One entry a data (AddArmoryGrantOverrides keeps it so).
pub type Overrides = Vec<(Option<ObjRef>, std::collections::BTreeMap<usize, ObjRef>)>;

/// The use, each time a list of datas becomes choices: the last entry with the instance's armory data is taken out for good,
/// and where it names a place of the list (before the shuffle) its data stands there.
fn use_overrides(list: &mut Overrides, key: &Option<ObjRef>, mut put: impl FnMut(usize, &ObjRef)) {
    let same = |a: &Option<ObjRef>| match (a, key) {
        (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    if let Some(i) = list.iter().rposition(|(a, _)| same(a)) {
        for (place, d) in list.remove(i).1 {
            put(place, &d);
        }
    }
}

/// A table armory's choices. The tables are taken in order (shuffled with bShuffleEntries); each is picked from with its
/// strategy, count and filters (a set table: the registered one), everything drawn before excluded under bUniqueArmoryChoices;
/// what a table gave is appended in its order, shuffled too with bShuffleEntries, each with its table choice's CostAmount. The
/// context components are the caller's: a player's army world passes the army's (army_components). The player himself is not in
/// the context: no filter such a pick meets asks for him. The six armories have item tags, excluded items and
/// DF_RemoveItemsAfterRound_C (the round); the item table's own rows have the round (the Manager emblem) and
/// DF_GlitterbombEmblemFilter_C (the army).
pub fn roll(w: &World, a: &mut Armory, components: Vec<Value>, over: &mut Overrides) {
    let unique = a.data.as_ref().map_or(false, |d| d.get_n(n!("bUniqueArmoryChoices")).truthy());
    let shuffled = a.data.as_ref().map_or(false, |d| d.get_n(n!("bShuffleEntries")).truthy());
    let mut order: Vec<usize> = (0..a.tables.len()).collect();
    if shuffled {
        shuffle(w, &mut order);
    }
    let mut drawn: Vec<ObjRef> = Vec::new();
    let mut out: Vec<Option<ObjRef>> = Vec::new();
    let mut costs: Vec<f64> = Vec::new();
    for t in order {
        let c = &a.tables[t];
        let table = if c.get(n!("bUseSetDataTable")).truthy() { set_table(w, c.get(n!("SetDataTableType")).i()) } else { loaded(w, &c.get(n!("DataTable"))) };
        let Some(table) = table else { continue };
        let exclude: Vec<Value> = if unique { drawn.iter().map(|d| Value::Obj(d.clone())).collect() } else { Vec::new() };
        let count = match c.get(n!("PickCount")) {
            Value::None => 1,
            v => v.i(),
        };
        let mut got: Vec<ObjRef> = pick_from_table(w, &table, c.get(n!("TablePickStrategy")).i(), count, c.get(n!("TableFilters")).items(), components.clone(), exclude, None)
            .iter()
            .filter_map(|v| v.as_obj().cloned())
            .collect();
        drawn.extend(got.iter().cloned());
        if !got.is_empty() {
            use_overrides(over, &a.data, |i, d| if let Some(x) = got.get_mut(i) { *x = d.clone() });
        }
        let mut at: Vec<usize> = (0..got.len()).collect();
        if shuffled {
            shuffle(w, &mut at);
        }
        let cost = cost_of(c);
        for i in at {
            out.push(Some(got[i].clone()));
            costs.push(cost);
        }
    }
    a.choices = out;
    a.costs = costs;
}

/// The choices of an armory data, drawn as when it opens.
pub fn draw(w: &World, data: &ObjRef, components: Vec<Value>) -> Vec<ObjRef> {
    let mut a = instance(w, data, DEFAULT, LAST_CHOICE, false, false);
    if a.choices.is_empty() && !a.tables.is_empty() {
        roll(w, &mut a, components, &mut Vec::new());
    }
    a.choices.into_iter().flatten().collect()
}

/// For i from 0 to n-2, j = i + RandHelper(n - i), swapped when j != i, on the match's random numbers.
pub fn shuffle<T>(w: &World, xs: &mut [T]) {
    let n = xs.len() as i64;
    for i in 0..(n - 1).max(0) {
        tft_rng::tape::say("armory shuffle", String::new);
        let j = w.rand_range(i, n - 1);
        if j != i {
            xs.swap(i as usize, j as usize);
        }
    }
}

/// Which choice a timeout takes (LastChoice: the last; FirstChoice: the first; Random: RandHelper); -1:
/// none to take.
pub fn timeout_index(w: &World, a: &Armory) -> i64 {
    let n = a.choices.len() as i64;
    if n == 0 {
        return -1;
    }
    match a.timeout {
        FIRST_CHOICE => 0,
        RANDOM_CHOICE => {
            tft_rng::tape::say("armory timeout", String::new);
            w.rand_helper(n)
        }
        _ => n - 1,
    }
}

/// The army's Gold (None: no army, or none with the attribute).
pub fn gold_of(army: Option<&ObjRef>) -> Option<f64> {
    let s = crate::asc::asc_of(army?)?;
    if s.has_attr(n!("Gold")) {
        Some(s.value(n!("Gold")))
    } else {
        None
    }
}

/// Whether choice c can be realized: a choice that costs something needs an army that can pay it. Every cost of the image is in
/// Gold: the army's Gold covers it (what is left is >= 0).
/// `gold` None: no army (a draw outside a match), only a choice that costs nothing.
pub fn can_realize(a: &Armory, c: usize, gold: Option<f64>) -> bool {
    let cost = a.costs.get(c).copied().unwrap_or(0.0);
    if cost.abs() <= COST_TOLERANCE {
        return true;
    }
    matches!(gold, Some(g) if g >= cost)
}

/// Choice c realized: the cost paid first (the army's Gold less the amount), then, unless bDoNotGrantLoot, the choice's data
/// granted to the army with realize_delivery():
/// written down in the world's grants as the grant natives do ({"what": "content", ...}), which the match takes
/// (charms_match.rs take). None: it cannot be realized (a cost not covered).
pub fn realize(w: &World, a: &Armory, c: usize, army: Option<&ObjRef>) -> Option<Vec<ObjRef>> {
    if !can_realize(a, c, gold_of(army)) {
        return None;
    }
    let cost = a.costs.get(c).copied().unwrap_or(0.0);
    if cost.abs() > COST_TOLERANCE {
        let s = crate::asc::asc_of(army?)?;
        s.set_base(w, n!("Gold"), s.base(n!("Gold")) - cost);
    }
    if a.no_loot {
        return Some(Vec::new());
    }
    // (an empty choice gives nothing, and is taken all the same)
    let Some(d) = a.choices[c].clone() else { return Some(Vec::new()) };
    let g = st(&[
        ("what", s("content")),
        ("t", fl(w.now.get())),
        ("army", army.map(|x| Value::Obj(x.clone())).unwrap_or(Value::None)),
        ("data", Value::Obj(d.clone())),
        ("delivery", realize_delivery()),
        ("source", Value::None),
    ]);
    w.part::<crate::natives_shop::Grants>("grants").0.borrow_mut().push(g);
    Some(vec![d])
}

/// TFTArmoryPlayerSubsystem, one a player: the open armory, those waiting, the handles given so far.
#[derive(Clone, Default)]
pub struct PlayerArmory {
    pub active: Option<Armory>,
    pub pending: Vec<Armory>,
    pub handles: i64,
    /// DisableArmories' count: above 0 none of the waiting opens (an augment offer holds one)
    pub disabled: i64,
    /// the player's augment offer waits for the open armory's end: it opens before any of the waiting
    pub offer_waits: bool,
    /// what scripts fixed of armories to come
    pub overrides: Overrides,
    /// (handle, the world's time) when the open one's timer ends, from its opening on (schedule_timeout; written again when a
    /// waiting one opens)
    pub closes: Option<(i64, f64)>,
}

/// What a player sees of its open armory (env.rs observe "armory").
#[derive(Clone, Debug, PartialEq)]
pub struct ArmoryShown {
    /// its data's name, or the script's that opened one without a data (Armory::by)
    pub from: Name,
    /// its choices' names, in order; an empty one has no name
    pub choices: Vec<Name>,
    pub costs: Vec<f64>,
    /// how many armories wait behind it
    pub waiting: i64,
    /// the seconds its timer has left; None: it has none
    pub left: Option<f64>,
    /// the choice its timer takes, from 0; None: it has none, or draws one at random
    pub takes: Option<usize>,
}

impl ArmoryShown {
    pub fn to_json(&self) -> serde_json::Value {
        let names = |v: &[Name]| v.iter().map(|d| d.as_str()).collect::<Vec<_>>();
        serde_json::json!({"from": self.from.as_str(), "choices": names(&self.choices), "costs": self.costs, "waiting": self.waiting, "left": self.left, "takes": self.takes})
    }

    /// From observe()'s "armory" (null: None).
    pub fn from_json(j: &serde_json::Value) -> Option<ArmoryShown> {
        let a = j.as_object()?;
        let name = |x: Option<&serde_json::Value>| Name::new(x.and_then(|x| x.as_str()).unwrap_or(""));
        let list = |k: &str| a.get(k).and_then(|x| x.as_array()).cloned().unwrap_or_default();
        Some(ArmoryShown {
            from: name(a.get("from")),
            choices: list("choices").iter().map(|x| name(Some(x))).collect(),
            costs: list("costs").iter().map(|x| x.as_f64().unwrap_or(0.0)).collect(),
            waiting: a.get("waiting").and_then(|x| x.as_i64()).unwrap_or(0),
            left: a.get("left").and_then(|x| x.as_f64()),
            takes: a.get("takes").and_then(|x| x.as_u64()).map(|x| x as usize),
        })
    }
}

impl PlayerArmory {
    /// The seconds the open armory stays open; None when none is open or it has no timer.
    pub fn seconds_left(&self, now: f64) -> Option<f64> {
        let a = self.active.as_ref().filter(|a| !a.timerless)?;
        self.closes.filter(|c| c.0 == a.handle).map(|c| (c.1 - now).max(0.0))
    }

    pub fn choices(&self) -> &[Option<ObjRef>] {
        self.active.as_ref().map_or(&[][..], |a| a.choices.as_slice())
    }

    /// The instance (its handle the next of the player's) joins the queue when it has choices or tables; then the queue is
    /// looked at (update). The handle.
    pub fn grant(&mut self, w: &World, data: &ObjRef, components: Vec<Value>, priority: i64, timeout: i64, timerless: bool, no_loot: bool) -> i64 {
        let a = instance(w, data, priority, timeout, timerless, no_loot);
        self.queue(w, a, components)
    }

    /// An instance made (its handle the player's counter + 1) joins the queue when it has choices or tables, then the queue is
    /// looked at (update). The handle.
    pub fn queue(&mut self, w: &World, mut a: Armory, components: Vec<Value>) -> i64 {
        // fixed choices are listed at the grant, a data asset's one by one (so the first alone has a place), a set whole
        if a.tables.is_empty() && !a.choices.is_empty() {
            let places = if a.data.is_some() { 1 } else { a.choices.len() };
            let choices = &mut a.choices;
            use_overrides(&mut self.overrides, &a.data, |i, d| if i < places { choices[i] = Some(d.clone()) });
        }
        self.handles += 1;
        a.handle = self.handles;
        let handle = a.handle;
        if !a.choices.is_empty() || !a.tables.is_empty() {
            self.pending.push(a);
            self.update(w, components);
        }
        handle
    }

    /// With no armory open and none held back (`disabled`, `offer_waits`), the waiting one of the highest priority (the first
    /// of them) opens; its tables are drawn now. One with no choice at all is dropped and the next is not tried in the same
    /// call.
    pub fn update(&mut self, w: &World, components: Vec<Value>) {
        if self.disabled > 0 || self.offer_waits {
            return;
        }
        if self.active.is_none() && !self.pending.is_empty() {
            let mut best = 0;
            for i in 1..self.pending.len() {
                if self.pending[i].priority > self.pending[best].priority {
                    best = i;
                }
            }
            let mut a = self.pending.remove(best);
            if a.choices.is_empty() && !a.tables.is_empty() {
                roll(w, &mut a, components.clone(), &mut self.overrides);
            }
            if !a.choices.is_empty() {
                self.active = Some(a);
            }
        }
    }

    /// AddArmoryGrantOverrides(ArmoryData, Overrides, bReplaceExisting): an empty list does nothing;
    /// an element that is nothing leaves its place as it will be drawn; an entry of that data is replaced only when asked.
    pub fn add_overrides(&mut self, data: Option<ObjRef>, list: &[Option<ObjRef>], replace: bool) {
        if list.is_empty() {
            return;
        }
        let map = list.iter().enumerate().filter_map(|(i, d)| d.clone().map(|d| (i, d))).collect();
        let same = |a: &Option<ObjRef>| match (a, &data) {
            (Some(a), Some(b)) => std::rc::Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        match self.overrides.iter_mut().find(|(a, _)| same(a)) {
            Some(e) if replace => e.1 = map,
            Some(_) => {}
            None => self.overrides.push((data, map)),
        }
    }

    pub fn is_open(&self, handle: i64) -> bool {
        self.active.as_ref().map_or(false, |a| a.handle == handle)
    }

    pub fn is_queued(&self, handle: i64) -> bool {
        self.pending.iter().any(|a| a.handle == handle)
    }

    /// An anvil held is sold: the caller has taken it off the bench (its key, `key`) and its armory is granted with the default
    /// priority and the LastChoice timeout. Whether one was granted. (The key is taken out before the call, so no reference
    /// into the player's shop is held while the armory's grant runs script that reaches the shop through the bridge.)
    pub fn open_key(&mut self, w: &World, key: Name, components: Vec<Value>) -> bool {
        let key = key_data(w, key);
        match key.and_then(|key| loaded(w, &key.get_n(n!("ArmoryData")))) {
            Some(armory) => {
                self.grant(w, &armory, components, DEFAULT, LAST_CHOICE, false, false);
                true
            }
            None => false,
        }
    }

    /// Can the player take choice c of the open armory now (select would realize it).
    pub fn can_take(&self, c: usize, gold: Option<f64>) -> bool {
        match self.active.as_ref() {
            Some(a) => a.take == TAKE_ONE && c < a.choices.len() && can_realize(a, c, gold),
            None => false,
        }
    }
}

/// Choice c of a player's armory held in a RefCell is taken (the selected delegate's listeners may grant again: no borrow is
/// held while they run): TakeOne only, a choice there; realized; then OnArmoryChoiceSelected(data, handle) is sent (the armory
/// still open as its listeners hear it) and the armory is cleared. None: not taken (nothing changed). (A choice's tag
/// Armory.Choice.Dismiss is not asked for: no data of the image carries it.)
pub fn select(cell: &RefCell<PlayerArmory>, w: &World, c: i64, army: Option<&ObjRef>) -> Option<Vec<ObjRef>> {
    let (given, data, handle) = {
        let arm = cell.borrow();
        let a = arm.active.as_ref()?;
        if a.take != TAKE_ONE || c < 0 || c as usize >= a.choices.len() {
            return None;
        }
        let given = realize(w, a, c as usize, army)?;
        (given, a.choices[c as usize].clone(), a.handle)
    };
    let args = [data.map(Value::Obj).unwrap_or(Value::None), st(&[("ID", int(handle))])];
    let sub = w.subsystems.borrow().get(&n!(SUBSYSTEM)).cloned();
    if let Some(sub) = sub {
        let list = sub.get(n!(SELECTED)).unwrap_or(Value::None);
        w.fire(&list, &args);
    }
    // the selecting player's own listeners (every one when the army is not known: a one-army world)
    let mine: Vec<Value> = w
        .part::<SelectedListeners>("armory selected listeners")
        .0
        .borrow()
        .iter()
        .filter(|(a, _)| army.map_or(true, |x| std::rc::Rc::as_ptr(x) as usize == *a))
        .map(|(_, l)| l.clone())
        .collect();
    if !mine.is_empty() {
        w.fire(&Value::new_list(mine), &args);
    }
    let mut arm = cell.borrow_mut();
    if arm.active.as_ref().map_or(false, |a| a.handle == handle) {
        arm.active = None;
    }
    Some(given)
}

/// Choice c of the open armory is taken (select): what is given; the next waiting one opens (update).
pub fn pick(cell: &RefCell<PlayerArmory>, w: &World, c: i64, components: Vec<Value>, army: Option<&ObjRef>) -> Vec<ObjRef> {
    match select(cell, w, c, army) {
        Some(given) => {
            cell.borrow_mut().update(w, components);
            given
        }
        None => Vec::new(),
    }
}

/// The open armory's time is up (its timer, or the end of its player's turn in driver.rs): its timeout choice is given. A
/// timerless one stays open until the player chooses.
pub fn turn_ended(cell: &RefCell<PlayerArmory>, w: &World, components: Vec<Value>, army: Option<&ObjRef>) -> Vec<ObjRef> {
    if cell.borrow().active.as_ref().map_or(true, |a| a.timerless) {
        return Vec::new();
    }
    resolve(cell, w, components, army)
}

/// The open armory's timeout resolution, timerless or not (a script may ask it of either: TimeoutArmoryFromHandle): TakeAll
/// takes every choice in order; else the timeout's choice, and when it is refused the choices from the last down; none: the
/// armory is closed; then the next waiting one opens.
pub fn resolve(cell: &RefCell<PlayerArmory>, w: &World, components: Vec<Value>, army: Option<&ObjRef>) -> Vec<ObjRef> {
    let Some(a) = cell.borrow().active.clone() else { return Vec::new() };
    if a.take == TAKE_ALL {
        let mut given = Vec::new();
        for c in 0..a.choices.len() {
            given.extend(realize(w, &a, c, army).unwrap_or_default());
        }
        let mut arm = cell.borrow_mut();
        arm.active = None;
        arm.update(w, components);
        return given;
    }
    let i = timeout_index(w, &a);
    let mut got = if i >= 0 { select(cell, w, i, army) } else { None };
    let mut n = a.choices.len() as i64;
    while got.is_none() && n > 0 {
        n -= 1;
        got = select(cell, w, n, army);
    }
    let mut arm = cell.borrow_mut();
    if got.is_none() {
        arm.active = None;
    }
    arm.update(w, components);
    got.unwrap_or_default()
}

/// CancelArmoryFromHandle (natives_armory.rs): the armory of that handle, open or waiting, is taken
/// away without a choice; an open one lets the next open. Whether there was one.
pub fn cancel(cell: &RefCell<PlayerArmory>, w: &World, handle: i64, components: Vec<Value>) -> bool {
    let mut arm = cell.borrow_mut();
    if arm.active.as_ref().map_or(false, |a| a.handle == handle) {
        arm.active = None;
        arm.update(w, components);
        return true;
    }
    if let Some(i) = arm.pending.iter().position(|a| a.handle == handle) {
        arm.pending.remove(i);
        return true;
    }
    false
}

/// The player's armory a world holds (a player's army world: charms_match.rs puts it there); None in a fight's
/// world and a plain one.
#[derive(Default)]
pub struct ArmoryPart(pub RefCell<PlayerArmory>);

/// Per-army armory map in a shared match world.
#[derive(Default)]
pub struct ArmoryMap(pub RefCell<crate::fx::HashMap<usize, std::rc::Rc<ArmoryPart>>>);

pub fn register_armory(w: &World, army: &ObjRef, arm: std::rc::Rc<ArmoryPart>) {
    w.part::<ArmoryMap>("armory map").0.borrow_mut().insert(std::rc::Rc::as_ptr(army) as usize, arm);
}

/// Every player's armory with its army, in the army list's order (the armies as they were made): the walk of the calls that
/// know only a handle. A one-army world: its active army's.
pub fn all(w: &World) -> Vec<(Option<ObjRef>, std::rc::Rc<ArmoryPart>)> {
    let map = w.part::<ArmoryMap>("armory map");
    if map.0.borrow().is_empty() {
        return of_world(w).map(|x| (crate::natives_shop::active_army(w), x)).into_iter().collect();
    }
    let live = |o: &ObjRef| crate::natives_board::is_army(o) && o.ext_ref().is_some_and(|e| e.actor().is_some_and(|a| !a.destroyed.get()));
    let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| live(o)).cloned().collect();
    let map = map.0.borrow();
    armies.into_iter().filter_map(|a| map.get(&(std::rc::Rc::as_ptr(&a) as usize)).cloned().map(|x| (Some(a), x))).collect()
}

/// The armory of an army's player (one a player):
/// its own when the world registers armories by army; the world's one armory when it registers none (a one-army world);
/// None for an army with no armory of its own in a world that has them (a ghost army: no player).
pub fn of_army(w: &World, army: &ObjRef) -> Option<std::rc::Rc<ArmoryPart>> {
    let map = w.part::<ArmoryMap>("armory map");
    if let Some(arm) = map.0.borrow().get(&(std::rc::Rc::as_ptr(army) as usize)).cloned() {
        return Some(arm);
    }
    if !map.0.borrow().is_empty() {
        return None;
    }
    let got = w.parts.borrow().get("armory").cloned()?;
    got.downcast::<ArmoryPart>().ok()
}

/// The listeners of a player's OnArmoryChoiceSelected (one delegate a player): the WaitForArmoryLootSelection tasks, each with
/// the army it was made for. The handles are the player's own count, so another player's selection of the same handle must not
/// reach them.
#[derive(Default)]
pub struct SelectedListeners(pub RefCell<Vec<(usize, Value)>>);

pub fn of_world(w: &World) -> Option<std::rc::Rc<ArmoryPart>> {
    if let Some(a) = crate::natives_shop::active_army(w) {
        if let Some(arm) = w.part::<ArmoryMap>("armory map").0.borrow().get(&(std::rc::Rc::as_ptr(&a) as usize)).cloned() {
            return Some(arm);
        }
    }
    let got = w.parts.borrow().get("armory").cloned()?;
    got.downcast::<ArmoryPart>().ok()
}

/// Schedule a timeout timer on `w` for `arm`'s active armory (if non-timerless and `timeout_secs > 0.0`). When it fires, if the
/// same handle is still active, resolve its timeout choice via `turn_ended` and schedule the next opened armory's timer if any.
pub fn schedule_timeout(arm: &std::rc::Rc<ArmoryPart>, w: &World, army: Option<ObjRef>) {
    let info = {
        let x = arm.0.borrow();
        x.active.as_ref().and_then(|a| (!a.timerless && a.timeout_secs > 0.0).then_some((a.handle, a.timeout_secs)))
    };
    let Some((handle, secs)) = info else { return };
    {
        // (asked again while the same one stands open, its time goes on)
        let mut x = arm.0.borrow_mut();
        if x.closes.map(|c| c.0) != Some(handle) {
            x.closes = Some((handle, w.now.get() + secs));
        }
    }
    let arm_weak = std::rc::Rc::downgrade(arm);
    w.set_timer(
        secs,
        Box::new(move |w: &World| {
            let Some(arm) = arm_weak.upgrade() else { return };
            let still_open = arm.0.borrow().active.as_ref().map_or(false, |a| a.handle == handle && !a.timerless);
            if !still_open {
                return;
            }
            let components = army_components(w, army.as_ref());
            let _ = turn_ended(&arm.0, w, components, army.as_ref());
            schedule_timeout(&arm, w, army.clone());
        }),
        0.0,
    );
}

/// The draw's context components in a player's army world (one holding the army).
pub fn army_components(w: &World, army: Option<&ObjRef>) -> Vec<Value> {
    match army {
        Some(a) => vec![Value::Obj(crate::tables::army_context(w, &Value::Obj(a.clone())))],
        None => Vec::new(),
    }
}
