//! The shop as a script sees it: TFTShopPlayerSubsystem's functions answered through the world's shop bridge (a
//! planning world gets its player's shop from the match); a fight has none, and a call that needs one is counted as
//! missing and does nothing. Also the grants: what a script hands to an army is written down in order.

use std::cell::RefCell;
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_gas::new_task;
use crate::py::*;
use crate::value::*;
use crate::vm::{Callback, Ctx};
use crate::world::World;

pub static CHAMPION_TABLE: std::sync::LazyLock<&'static str> = std::sync::LazyLock::new(|| tft_match::set_name("/Set_18/Shared/DataTables/DT_18_ChampionsTable.DT_18_ChampionsTable"));
pub const SHOP: &str = "TFTShopPlayerSubsystem";

/// What the match hands a planning world for its player's shop.
pub trait ShopBridge {
    fn slots(&self) -> i64;
    fn roll(&self, w: &World, player_initiated: bool, price: f64, currency: Value);
    fn roll_slot(&self, w: &World, index: i64, player_initiated: bool);
    fn set_data(&self, w: &World, index: i64, data: Option<ObjRef>);
    /// RestoreActorInShopOrReroll's pick of a unit (tft_match Shop::restore_pick): true when it gives the unit back.
    /// A bridge with no shop table says yes (the data is set as before).
    fn restore_pick(&self, _w: &World, _index: i64, _data: &ObjRef) -> bool {
        true
    }
    fn data_at(&self, w: &World, index: i64) -> Value;
    fn actor_at(&self, w: &World, index: i64) -> Value;
    fn free_rerolls(&self, w: &World, count: i64, price: f64);
    /// ApplyRerollCostModifier: re-rolls at a price with an ETFTShopLifetime
    fn reroll_modifiers(&self, _w: &World, _count: i64, _price: f64, _lifetime: u8) {}
    fn locked(&self) -> bool;
    /// the shared pool's change for a unit (a copy taken counts -1)
    fn pool_delta(&self, data: &ObjRef) -> i64;
    /// The unlock weight modifiers on a pool row's weight for this player's shop (tft-match shop.rs unlock_modified).
    /// Default: no shop, the weight as it is.
    fn unlock_weight(&self, _data: &ObjRef, _mods: &[tft_match::shop::WeightModifier], weight: f64) -> f64 {
        weight
    }
    /// AddShopSlotCostModifier (shop_events.rs): false for an index out of range
    fn add_cost_modifier(&self, _index: i64, _mode: u8, _amount: f64, _lifetime: u8, _count: i64) -> bool {
        false
    }
    /// SetDisableTag / ClearDisableTag (shop_events.rs)
    fn set_disable_tag(&self, _tag: &str) -> bool {
        false
    }
    fn clear_disable_tag(&self, _tag: &str) {}
    /// SetRerollDisableTag / ClearRerollDisableTag (shop_events.rs)
    fn set_reroll_disable_tag(&self, _tag: &str) {}
    fn clear_reroll_disable_tag(&self, _tag: &str) {}
    /// SetShopLockState
    fn set_locked(&self, _locked: bool) {}
    /// every player's army in its world, in the match's order (the players whose army world exists):
    /// TFTAugmentSubsystem::GetAbilitiesOfClassForAllPlayers (augment_offers.rs)
    fn armies(&self) -> Vec<ObjRef> {
        Vec::new()
    }
    /// An anvil a script adds to the army's bench (TFTArmy::AddActor): the spot it stands on, None on a full bench.
    fn anvil_added(&self, _data: Name, _spot: i64) -> Option<u32> {
        None
    }
    /// TFTAbilitySubsystem::SetActorLevel on the actor of a unit of the match (army_units.rs)
    fn set_unit_level(&self, _w: &World, _actor: &ObjRef, _level: i64) {}
    /// TFTActorSubsystem::RecreateActorWithData on the actor of a unit of the army (army_units.rs): None when the
    /// actor stands for no unit of the army; else the new actor, or the reason it was not made (counted)
    fn recreate_unit(&self, _w: &World, _actor: &ObjRef, _data: &ObjRef, _persist: &Value) -> Option<Result<ObjRef, &'static str>> {
        None
    }
    /// The match's army counts its team size again and flags the units over it.
    fn counts_again(&self) {}
    /// TFTArmy::GetCurrentTeamSize / GetMaxTeamSize: (the board's team size count, the team size) of the match's army
    fn team_size(&self) -> Option<(i64, i64)> {
        None
    }
    /// The match's army's reforge history handed to `f` (false: no match army behind this world).
    fn with_reforge_history(&self, _f: &mut dyn FnMut(&mut Vec<Vec<Name>>)) -> bool {
        false
    }
    /// TFTShopPoolSubsystem::GetActorCurrentPoolProportionForArmy for the match's army: the chance the shop table's
    /// draw at `tier` gives `data` (None: no match army behind this world)
    fn pool_proportion(&self, _data: &ObjRef, _tier: i64) -> Option<f64> {
        None
    }
    /// The army world's actor of the match unit on bench spot `spot` (the home bench's slot (0, spot))
    fn bench_actor(&self, _spot: i64) -> Option<ObjRef> {
        None
    }
    /// Whether an actor a script adds may come onto the bench: there is room, or it is a champion whose star-ups leave
    /// no more units off the grid.
    fn bench_takes(&self, _actor: &ObjRef) -> bool {
        true
    }
    /// A script took an actor of the army out of it (`destroyed` false: TFTArmy::RemoveActor) or destroyed it: the
    /// match's unit behind it follows (Army::removed_by_script / destroyed_by_script)
    fn unit_left(&self, _actor: &ObjRef, _destroyed: bool) {}
    /// GetHighestShopTierPossible (None: no match shop behind this world)
    fn highest_tier(&self) -> Option<i64> {
        None
    }
    /// RollTier(LevelOffset): the shop's tier roll on the match's random numbers
    fn roll_tier(&self, _level_offset: i64) -> Option<i64> {
        None
    }
    /// TFTShopPoolSubsystem::GetPoolCountForActor on the match's shared pool
    fn pool_count(&self, _data: &ObjRef) -> Option<i64> {
        None
    }
    /// the copies the pool starts with (its row's StartingPoolCount); 0 without a pool row
    fn pool_start(&self, _data: &ObjRef) -> Option<i64> {
        None
    }
    /// AddShopDataTableFilterToSlotIndex / AddContextObjectToShopSlot / AddSpecialUIOverlayTagToShopSlot
    fn add_slot_filters(&self, _index: i64, _filters: Vec<tft_match::shop::Filter>, _lifetime: u8, _count: i64) -> bool {
        false
    }
    fn add_slot_context(&self, _index: i64, _context: tft_match::shop::SlotContext, _lifetime: u8, _count: i64) -> bool {
        false
    }
    fn add_overlay_tag(&self, _index: i64, _tag: &str, _lifetime: u8, _count: i64) -> bool {
        false
    }
    /// A script put an actor into the army, or moved one of it, in the army's world (AddActor, AddActorToArmySlot,
    /// AddActorToGridSlot, MoveActorToBoard, MoveActorToBench, AddActorClone): the match's army follows. `location`
    /// (ETFTArmyLocation), `slot` (the bench spot for the bench), `coord` (the hex the actor took on the board). An
    /// actor that stands for no unit of the match becomes one (`clone`: a clone's source and whether its items were
    /// cloned).
    fn army_placed(&self, _actor: &ObjRef, _location: i64, _slot: i64, _coord: Option<(i32, i32)>, _clone: Option<(&ObjRef, bool)>) {}
    /// GrantContentToArmy of a unit's data for this player's army, done at once: the unit placed, its actor made, the
    /// army's events told before it returns. (0, the actor) granted; (10, none) refused; (0, none) kept in its orb.
    /// None: no shop in reach or no champion data. `destination`: where it goes, `policy`: where it goes when there is
    /// no room.
    #[allow(clippy::too_many_arguments)]
    fn grant_now(&self, _w: &World, _army: &ObjRef, _data: &ObjRef, _star: i64, _destination: i64, _policy: i64, _source: &Value) -> Option<(i64, Option<ObjRef>)> {
        None
    }
    /// The army's star-ups run until nothing merges, the scripts that wait for a star-up told.
    fn settle_star_ups(&self, _w: &World, _army: &ObjRef) {}
    /// A script took an item off a unit of the army or put one on it (items.rs): the match's unit loses the first of
    /// this name, or holds it as its last.
    fn unit_item(&self, _actor: &ObjRef, _item: Name, _joined: bool) {}
    /// A script changed the data of an item a unit of the army holds (an upgrade, or back).
    fn unit_item_named(&self, _actor: &ObjRef, _was: Name, _now: Name) {}
    /// TFTArmy::SwapActors in the army's world: the two units of the match trade places (hex, bench spot, list)
    fn army_swapped(&self, _a: &ObjRef, _b: &ObjRef) {}
}

/// The include lists of the script's TFTIncludeDataDataTableFilter objects handed to a shop slot: the shop holds the
/// same list (Filter::Include), so AddDataToInclude / ClearIncludedData after the hand-over reach it.
#[derive(Default)]
pub struct IncludeLists(pub RefCell<Vec<(ObjRef, std::sync::Arc<std::sync::Mutex<Vec<tft_match::Name>>>)>>);

fn include_list(w: &World, flt: &ObjRef) -> std::sync::Arc<std::sync::Mutex<Vec<tft_match::Name>>> {
    let part = w.part::<IncludeLists>("include lists");
    if let Some((_, l)) = part.0.borrow().iter().find(|(o, _)| Rc::ptr_eq(o, flt)) {
        return l.clone();
    }
    let names = flt.get_n(n!("DataToInclude")).items().iter().filter_map(|d| d.as_obj().map(|o| tft_match::Name::new(o.name.as_str()))).collect();
    let l = std::sync::Arc::new(std::sync::Mutex::new(names));
    part.0.borrow_mut().push((flt.clone(), l.clone()));
    l
}

/// A script's data table filter object as the shop's filter: the tier filter and the include filter; any other passes,
/// counted as not answered.
fn slot_filter(w: &World, f: &Value) -> Option<tft_match::shop::Filter> {
    use tft_match::shop::Filter;
    let o = f.as_obj()?;
    if w.image.is_a(o.cls, n!("TFTIncludeDataDataTableFilter")) {
        return Some(Filter::Include(include_list(w, o)));
    }
    if w.image.is_a(o.cls, n!("TFTShopTierDataTableFilter")) {
        return Some(Filter::Tier { restrict: o.get_n(n!("RestrictToTiers")).items().iter().map(|t| t.i()).collect() });
    }
    w.count_missing(&format!("a shop slot filter of class {}", o.cls));
    Some(Filter::Pass(o.cls.as_str().to_owned()))
}

/// The lifetime enum (ETFTShopLifetime) and count of a slot call.
fn lifetime(a: &[Value], at: usize) -> (u8, i64) {
    (opt(a, at, int(0)).i().clamp(0, 255) as u8, opt(a, at + 1, int(0)).i())
}

/// A player's shop as it stood when a fight outside the match began: such a fight has no shop of its own, and scripts
/// read it in the fight (GA_TwistedFate19_Passive's StoreShop: GetAllActorDataFromShop -> his cards' costs). Read only:
/// a roll or a set changes nothing.
pub struct FixedShop {
    pub datas: Vec<Option<ObjRef>>,
}

impl ShopBridge for FixedShop {
    fn slots(&self) -> i64 {
        self.datas.len() as i64
    }
    fn roll(&self, _w: &World, _player_initiated: bool, _price: f64, _currency: Value) {}
    fn roll_slot(&self, _w: &World, _index: i64, _player_initiated: bool) {}
    fn set_data(&self, _w: &World, _index: i64, _data: Option<ObjRef>) {}
    fn data_at(&self, _w: &World, index: i64) -> Value {
        self.datas.get(index as usize).cloned().flatten().map(Value::Obj).unwrap_or(Value::None)
    }
    fn actor_at(&self, _w: &World, _index: i64) -> Value {
        Value::None
    }
    fn free_rerolls(&self, _w: &World, _count: i64, _price: f64) {}
    fn locked(&self) -> bool {
        false
    }
    fn pool_delta(&self, _data: &ObjRef) -> i64 {
        0
    }
}

#[derive(Default)]
pub struct ShopPart {
    pub current: RefCell<Option<Rc<dyn ShopBridge>>>,
    pub by_army: RefCell<crate::fx::HashMap<usize, Rc<dyn ShopBridge>>>,
    /// a fight's own shops by its armies' teams
    pub by_team: RefCell<crate::fx::HashMap<i64, Rc<dyn ShopBridge>>>,
}

/// The army currently being driven by the match loop in a shared match world.
#[derive(Default)]
pub struct ActiveArmy(pub RefCell<Option<ObjRef>>);

/// While it stands, the world runs in the name of the army it was made for (`as_army_of`); before: whoever's it ran in.
pub struct AsArmy<'a>(&'a World, Option<Option<ObjRef>>);

impl Drop for AsArmy<'_> {
    fn drop(&mut self) {
        if let Some(old) = self.1.take() {
            self.0.part::<ActiveArmy>("active army").0.replace(old);
        }
    }
}

/// Every actor finds its own player, whoever acts and whatever woke it. So whatever runs a script of an object (a call
/// by name, a bound event, a script that goes on after a delay, a timer: all of them World::call_named) runs it as the
/// army the object belongs to. An object of no army (a filter, a rule, the match's own) runs in the name it is asked
/// in.
pub fn as_army_of<'a>(w: &'a World, o: &ObjRef) -> AsArmy<'a> {
    let Some(a) = army_from_obj(w, o) else { return AsArmy(w, None) };
    let part = w.part::<ActiveArmy>("active army");
    if part.0.borrow().as_ref().is_some_and(|x| Rc::ptr_eq(x, &a)) {
        return AsArmy(w, None);
    }
    AsArmy(w, Some(part.0.replace(Some(a))))
}

/// How often a player's own thing (his shop, its events, a grant) was asked for in nobody's name, in a world whose
/// players have their own: a call that lost its army, a fault (Env::charm_stats).
#[derive(Default)]
pub struct Nobodys(pub std::cell::Cell<u64>);

fn in_nobodys_name(w: &World, what: &str) {
    if w.part::<ShopPart>("shop").by_army.borrow().is_empty() {
        return; // (a world of one army, or of none)
    }
    let n = w.part::<Nobodys>("asked in nobody's name");
    n.0.set(n.0.get() + 1);
    if crate::env_once!("FUZZ_TRACE").is_some() {
        println!("IN NOBODY'S NAME: {what}, {}-{} phase {} at {:.2} s, scripts {}: {}", w.stage.get(), w.round.get(), w.phase.get(), w.now.get(), w.vm.running(), std::backtrace::Backtrace::force_capture());
    }
}

/// The world has a shop, whoever's: a match's, not a fight's alone.
pub fn has_shops(w: &World) -> bool {
    let part = w.part::<ShopPart>("shop");
    let any = !part.by_army.borrow().is_empty() || part.current.borrow().is_some();
    any
}

pub fn active_army(w: &World) -> Option<ObjRef> {
    w.part::<ActiveArmy>("active army").0.borrow().clone()
}

/// Resolve the TFTArmy for any UE object (TFTArmy, TFTPlayerState, Ability, Task, or Actor on a board/army).
pub fn army_from_obj(w: &World, o: &ObjRef) -> Option<ObjRef> {
    if crate::natives_board::is_army(o) {
        return Some(o.clone());
    }
    if let Some(a) = o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned()) {
        return Some(a);
    }
    if let Some(a) = o.n.borrow().get(n!("army")).as_obj().cloned() {
        return Some(a);
    }
    if let Some(ab) = ability_of(o) {
        // (a slot modifier's ability is its grid slot's, which is nobody's: whose modifier it is, its source tells)
        let owner = crate::natives_board::army_of(w, &ab.asc().owner());
        return owner.or_else(|| ab.spec.source.as_ref().and_then(|s| crate::natives_board::army_of(w, s)));
    }
    if let Some(a) = crate::natives_board::army_of(w, o) {
        return Some(a);
    }
    crate::natives_more::player_of(w, o).and_then(|p| p.n.borrow().get(n!("army")).as_obj().cloned())
}

/// The army is a player's of the match (it has a shop of its own).
pub fn by_army(w: &World, army: &ObjRef) -> bool {
    w.part::<ShopPart>("shop").by_army.borrow().contains_key(&(Rc::as_ptr(army) as usize))
}

pub fn register_shop(w: &World, army: &ObjRef, bridge: Rc<dyn ShopBridge>) {
    w.part::<ShopPart>("shop").by_army.borrow_mut().insert(Rc::as_ptr(army) as usize, bridge);
}

/// The star-up queue: the armies a unit was put into, whose unit got another base data or another Level, each once, in
/// the order queued.
#[derive(Default)]
struct StarUpQueue(RefCell<Vec<ObjRef>>);

/// The armies whose star-ups are being run.
#[derive(Default)]
struct Settling(RefCell<Vec<ObjRef>>);

/// The army's star-ups begin or are over.
pub fn settling(w: &World, army: &ObjRef, on: bool) {
    let part = w.part::<Settling>("star-ups being settled");
    let mut l = part.0.borrow_mut();
    l.retain(|a| !Rc::ptr_eq(a, army));
    if on {
        l.push(army.clone());
    }
}

/// A unit of the army has another Level (or base data): the army is queued, but for one whose star-ups are being run,
/// whose next pass sees it (a unit put in queues it all the same).
pub fn unit_changed(w: &World, army: &ObjRef) {
    let busy = w.part::<Settling>("star-ups being settled").0.borrow().iter().any(|a| Rc::ptr_eq(a, army));
    if !busy {
        queue_star_ups(w, army);
    }
}

/// What keeps a unit out of the star-ups, and what keeps a whole army out.
pub const UNIT_SUPPRESSED: &str = "Champion.IsIneligibleForStarUp";
pub const ARMY_SUPPRESSED: &str = "Army.Actor.SuppressAllChampionStarups";

/// As the last tag that suppresses star-ups goes from a unit of an army, or from the army, that army's star-ups are run
/// at once, unless they are being run. Cloning's copy (GA_Cloning_C) holds the tag for the second its appearance takes,
/// and nothing else asks for its star-up then.
pub fn watch_suppression(x: &ObjRef) {
    let Some(s) = crate::asc::asc_of(x) else { return };
    let whole = crate::natives_board::is_army(x);
    let who = Rc::downgrade(x);
    let f: crate::tags::TagEvent = Rc::new(move |w: &World, _, count: i64| {
        let Some(x) = who.upgrade().filter(|_| count == 0) else { return };
        let Some(army) = crate::natives_board::army_of(w, &x) else { return };
        let there = whole || crate::natives_board::army_entries(&army).is_some_and(|l| l.iter().any(|e| Rc::ptr_eq(&e.0, &x)));
        let busy = w.part::<Settling>("star-ups being settled").0.borrow().iter().any(|a| Rc::ptr_eq(a, &army));
        if there && !busy {
            settle_star_ups(w, &army);
        }
    });
    s.tags.listen(Name::new(if whole { ARMY_SUPPRESSED } else { UNIT_SUPPRESSED }), crate::tags::TagKind::NewOrRemoved, &f);
}

pub fn queue_star_ups(w: &World, army: &ObjRef) {
    let q = w.part::<StarUpQueue>("star-up queue");
    let mut q = q.0.borrow_mut();
    if !q.iter().any(|a| Rc::ptr_eq(a, army)) {
        q.push(army.clone());
    }
}

/// The army leaves the queue; whether it stood there.
pub fn unqueue_star_ups(w: &World, army: &ObjRef) -> bool {
    let q = w.part::<StarUpQueue>("star-up queue");
    let mut q = q.0.borrow_mut();
    let n = q.len();
    q.retain(|a| !Rc::ptr_eq(a, army));
    q.len() < n
}

/// The queue is taken whole and each army's star-ups are run; what is queued meanwhile, or later in the frame, waits
/// for the next.
pub fn settle_queued(w: &World) {
    let q = w.part::<StarUpQueue>("star-up queue");
    let armies = std::mem::take(&mut *q.0.borrow_mut());
    for a in armies {
        settle_star_ups(w, &a);
    }
}

fn settle_star_ups(w: &World, army: &ObjRef) {
    if let Some(sh) = shop_of_army(w, army) {
        sh.settle_star_ups(w, army);
    }
}

#[derive(Default)]
pub struct ChampionTable(pub RefCell<Option<Value>>);

pub fn shop(w: &World) -> Option<Rc<dyn ShopBridge>> {
    let part = w.part::<ShopPart>("shop");
    match active_army(w) {
        Some(a) => {
            if let Some(b) = part.by_army.borrow().get(&(Rc::as_ptr(&a) as usize)).cloned() {
                return Some(b);
            }
        }
        None => in_nobodys_name(w, "a shop"),
    }
    let out = part.current.borrow().clone();
    out
}

/// The shop bridge of an army, found by the army itself (its own bridge, else its team's in a fight outside the match),
/// not by the army the match is driving: the armies' lifetimes run for every army at a phase entry (natives_more
/// army_lifetimes_of, from phase_all) with no active army. The world's one bridge when it registers none by army (a
/// one-army world).
pub fn shop_of_army(w: &World, army: &ObjRef) -> Option<Rc<dyn ShopBridge>> {
    let part = w.part::<ShopPart>("shop");
    if let Some(b) = part.by_army.borrow().get(&(Rc::as_ptr(army) as usize)).cloned() {
        return Some(b);
    }
    let team = crate::asc::actor_ext(army).and_then(|e| e.actor().map(|x| x.team.get()));
    if let Some(b) = team.and_then(|t| part.by_team.borrow().get(&t).cloned()) {
        return Some(b);
    }
    if part.by_army.borrow().is_empty() {
        return part.current.borrow().clone();
    }
    None
}

/// Resolve the shop bridge for a native call: prefer the callee object's army (a per-army TFTShopPlayerSubsystem or
/// TFTArmy), then the active army, then the world's current bridge.
pub fn shop_for(w: &World, c: &Ctx) -> Option<Rc<dyn ShopBridge>> {
    if let Some(o) = c.obj.as_ref() {
        let army = if crate::natives_board::is_army(o) {
            Some(o.clone())
        } else {
            o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())
        };
        if let Some(a) = army {
            if let Some(b) = w.part::<ShopPart>("shop").by_army.borrow().get(&(Rc::as_ptr(&a) as usize)).cloned() {
                return Some(b);
            }
            let team = crate::asc::actor_ext(&a).and_then(|e| e.actor().map(|x| x.team.get()));
            if let Some(b) = team.and_then(|t| w.part::<ShopPart>("shop").by_team.borrow().get(&t).cloned()) {
                return Some(b);
            }
        }
    }
    shop(w)
}

/// The world's shop, or None with the call counted as not answered.
pub(crate) fn shop_of(w: &World, c: &Ctx, what: &str) -> Option<Rc<dyn ShopBridge>> {
    let s = shop_for(w, c);
    if s.is_none() {
        w.count_missing(&format!("{SHOP}::{what}"));
    }
    s
}

/// Per-army TFTShopPlayerSubsystem (each player has its own shop subsystem; falls back to the world's singleton when no
/// army is known).
pub fn shop_sub(w: &World, army: Option<&ObjRef>) -> ObjRef {
    if let Some(a) = army {
        if let Some(Value::Obj(sub)) = a.props().get(&n!("@shop_sub")).cloned() {
            return sub;
        }
        let cls = n!(SHOP);
        let sub = w.make_obj(cls, Name::new(&format!("{SHOP}_{}", w.handle())), w.image.class_defaults(cls), None);
        sub.set(n!("@army"), Value::Obj(a.clone()));
        a.set(n!("@shop_sub"), Value::Obj(sub.clone()));
        return sub;
    }
    w.subsystem(n!(SHOP))
}

/// The player's own subsystem of a TFTPlayerSubsystem class: one instance per player and class. The shop, augment,
/// quest and unlock subsystems keep their own makers' keys (shop_sub, augment_offers augment_sub, quests quest_sub,
/// unlocks unlock_sub), so every path to a player's subsystem meets the same object.
pub fn player_sub(w: &World, army: &ObjRef, cls: Name) -> ObjRef {
    let key = match cls.as_str() {
        SHOP => n!("@shop_sub"),
        "TFTAugmentPlayerSubsystem" => n!("@augment_sub"),
        "TFTQuestPlayerSubsystem" => n!("@quest_sub"),
        "TFTUnlockPlayerSubsystem" => n!("@unlock_sub"),
        c => Name::new(&format!("@sub_{c}")),
    };
    if let Some(Value::Obj(sub)) = army.props().get(&key).cloned() {
        return sub;
    }
    let sub = w.make_obj(cls, Name::new(&format!("{}_{}", cls.as_str(), w.handle())), w.image.class_defaults(cls), None);
    sub.set(n!("@army"), Value::Obj(army.clone()));
    army.set(key, Value::Obj(sub.clone()));
    sub
}

/// A delegate of the player's shop is sent: what bound itself to it hears, in the order bound.
pub fn shop_event(w: &World, name: Name, args: &[Value]) {
    let army = active_army(w);
    shop_event_for(w, army.as_ref(), name, args);
}

pub fn shop_event_for(w: &World, army: Option<&ObjRef>, name: Name, args: &[Value]) {
    let sub = match army {
        Some(a) => match a.props().get(&n!("@shop_sub")).and_then(|v| v.as_obj().cloned()) {
            Some(s) => Some(s),
            None => None,
        },
        None => w.subsystems.borrow().get(&n!(SHOP)).cloned(),
    };
    if let Some(sub) = sub {
        let list = sub.get(name).unwrap_or(Value::None);
        w.fire(&list, args);
    }
}

pub fn listen(w: &World, name: Name, f: Value) {
    let army = active_army(w);
    if army.is_none() {
        in_nobodys_name(w, name.as_str());
    }
    listen_for(w, army.as_ref(), name, f);
}

pub fn listen_for(w: &World, army: Option<&ObjRef>, name: Name, f: Value) {
    let sub = shop_sub(w, army);
    match sub.get(name) {
        Some(Value::List(l)) => l.borrow_mut().push(f),
        _ => sub.set(name, Value::new_list(vec![f])),
    }
}

pub fn unlisten(w: &World, name: Name, f: &Value) {
    let army = active_army(w);
    unlisten_for(w, army.as_ref(), name, f);
}

pub fn unlisten_for(w: &World, army: Option<&ObjRef>, name: Name, f: &Value) {
    let sub = match army {
        Some(a) => a.props().get(&n!("@shop_sub")).and_then(|v| v.as_obj().cloned()),
        None => w.subsystems.borrow().get(&n!(SHOP)).cloned(),
    };
    if let Some(sub) = sub {
        if let Some(Value::List(l)) = sub.get(name) {
            let mut l = l.borrow_mut();
            if let Some(p) = l.iter().position(|x| is(x, f)) {
                l.swap_remove(p); // (the last one takes its place)
            }
        }
    }
}

/// {delegate: how many are bound} for the shop's delegates that have any.
pub fn listeners(w: &World) -> Vec<(Name, usize)> {
    let army = active_army(w);
    listeners_for(w, army.as_ref())
}

pub fn listeners_for(w: &World, army: Option<&ObjRef>) -> Vec<(Name, usize)> {
    let sub = match army {
        Some(a) => a.props().get(&n!("@shop_sub")).and_then(|v| v.as_obj().cloned()),
        None => w.subsystems.borrow().get(&n!(SHOP)).cloned(),
    };
    let Some(sub) = sub else { return Vec::new() };
    let props = sub.props();
    let out: Vec<(Name, usize)> =
        props.iter().filter(|(k, v)| k.as_str().starts_with("On") && matches!(v, Value::List(l) if !l.borrow().is_empty())).map(|(k, v)| (*k, v.items().len())).collect();
    out
}

fn index_ok(s: &Rc<dyn ShopBridge>, i: i64) -> bool {
    0 <= i && i < s.slots()
}

fn actor_of_slot(w: &World, s: &Rc<dyn ShopBridge>, i: i64) -> Value {
    let a = s.actor_at(w, i);
    if a.is_none() && !s.data_at(w, i).is_none() {
        w.count_missing("a shop slot's actor (a unit in the shop has none in the engine)");
    }
    a
}

/// TFTAbilityTask_WaitForShopRerolled.
pub struct WaitShopRerolled {
    base: TaskBase,
    player: Value,
    army: RefCell<Option<ObjRef>>,
    pre: RefCell<Option<Value>>,
    post: RefCell<Option<Value>>,
}
crate::task_obj!(WaitShopRerolled, "WaitShopRerolled");

impl Task for WaitShopRerolled {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let army = self.player.as_obj()
            .and_then(|p| p.n.borrow().get(n!("army")).as_obj().cloned())
            .or_else(|| self.base.ability.as_ref().and_then(ability_of).and_then(|ab| crate::natives_board::army_of(w, &ab.asc().owner())))
            .or_else(|| active_army(w));
        *self.army.borrow_mut() = army.clone();
        let (m1, m2) = (Rc::downgrade(&self), Rc::downgrade(&self));
        let pre = Value::Ext(Rc::new(Callback(Box::new(move |w: &World, a: &[Value]| {
            if let Some(t) = m1.upgrade() {
                t.base.fire(w, n!("ShopPreRerolled"), &[b(arg(a, 0).truthy()), arg(a, 1), arg(a, 2), t.player.clone()]);
            }
        }))));
        let post = Value::Ext(Rc::new(Callback(Box::new(move |w: &World, a: &[Value]| {
            if let Some(t) = m2.upgrade() {
                t.base.fire(w, n!("ShopRerolled"), &[b(arg(a, 0).truthy()), arg(a, 1), arg(a, 2), t.player.clone()]);
            }
        }))));
        listen_for(w, army.as_ref(), n!("OnShopPreRerolled"), pre.clone());
        listen_for(w, army.as_ref(), n!("OnShopRerolled"), post.clone());
        *self.pre.borrow_mut() = Some(pre);
        *self.post.borrow_mut() = Some(post);
    }
    fn cleanup(&self, w: &World) {
        let army = self.army.borrow().clone();
        if let Some(p) = self.pre.borrow().as_ref() {
            unlisten_for(w, army.as_ref(), n!("OnShopPreRerolled"), p);
        }
        if let Some(p) = self.post.borrow().as_ref() {
            unlisten_for(w, army.as_ref(), n!("OnShopRerolled"), p);
        }
    }
}

/// TFTAbilityTask_WaitForActorSold(OwningAbility, OptionalExternalActor, bTriggerForEntireArmy): the actor (the
/// external one, else the avatar) and its army's player; hears that player's OnActorSold; with bTriggerForEntireArmy,
/// or the sold actor being the task's actor, ActorSold(SoldActor, SellValue, SellCurrency). The match's sale sends
/// OnActorSold into the army's world (charms_match.rs PlayerHooks::sold).
pub struct WaitActorSold {
    base: TaskBase,
    actor: Value,
    all: bool,
    army: RefCell<Option<ObjRef>>,
    f: RefCell<Option<Value>>,
}
crate::task_obj!(WaitActorSold, "WaitActorSold");

impl Task for WaitActorSold {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let army = self.actor.as_obj()
            .and_then(|a| crate::natives_board::army_of(w, a))
            .or_else(|| self.base.ability.as_ref().and_then(ability_of).and_then(|ab| crate::natives_board::army_of(w, &ab.asc().owner())))
            .or_else(|| active_army(w));
        *self.army.borrow_mut() = army.clone();
        let me = Rc::downgrade(&self);
        let f = Value::Ext(Rc::new(Callback(Box::new(move |w: &World, a: &[Value]| {
            if let Some(t) = me.upgrade() {
                if !t.base.ended.get() && (t.all || (!arg(a, 0).is_none() && is(&arg(a, 0), &t.actor))) {
                    t.base.fire(w, n!("ActorSold"), &[arg(a, 0), arg(a, 1), arg(a, 2)]);
                }
            }
        }))));
        listen_for(w, army.as_ref(), n!("OnActorSold"), f.clone());
        *self.f.borrow_mut() = Some(f);
    }
    fn cleanup(&self, w: &World) {
        let army = self.army.borrow().clone();
        if let Some(f) = self.f.borrow().as_ref() {
            unlisten_for(w, army.as_ref(), n!("OnActorSold"), f);
        }
    }
}

// ---------------------------------------------------------------- grants
#[derive(Default)]
pub struct Grants(pub RefCell<Vec<Value>>);

pub fn note(w: &World, what: &str, more: &[(&str, Value)]) {
    let mut f: Vec<(&str, Value)> = vec![("what", s(what)), ("t", fl(w.now.get()))];
    let mut has_army = false;
    for (k, v) in more {
        if *k == "army" && !v.is_none() {
            has_army = true;
        }
        if *k == "army" && v.is_none() {
            if let Some(a) = active_army(w) {
                f.push(("army", Value::Obj(a)));
                has_army = true;
                continue;
            }
        }
        f.push((*k, v.clone()));
    }
    if !has_army {
        match active_army(w) {
            Some(a) => f.push(("army", Value::Obj(a))),
            None => in_nobodys_name(w, "a grant"),
        }
    }
    w.part::<Grants>("grants").0.borrow_mut().push(st(&f));
}

fn grant_ok() -> Value {
    st(&[("Result", int(0)), ("CreatedActor", Value::None)])
}

fn as_struct_or_none(v: Value) -> Value {
    if matches!(v, Value::Struct(_)) {
        v
    } else {
        Value::None
    }
}

fn amount(v: &Value) -> Value {
    int(if v.truthy() { v.i() } else { 0 })
}

pub fn register(w: &mut World) {
    reg(w, &["TFTShopPlayerSubsystem::RollShop"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "RollShop") {
            let cost = arg(a, 1);
            let cost = if matches!(cost, Value::Struct(_)) { cost } else { Value::new_struct(Default::default()) };
            let amt = cost.get(crate::n!("Amount"));
            sh.roll(w, opt(a, 0, b(false)).truthy(), f32r(if amt.truthy() { amt.f() } else { 0.0 }), cost.get(crate::n!("Currency")));
        }
        Value::None
    });
    reg(w, &["TFTShopPlayerSubsystem::RollShopSlot"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "RollShopSlot") {
            sh.roll_slot(w, opt(a, 0, int(0)).i(), opt(a, 1, b(false)).truthy());
        }
        Value::None
    });
    // RestoreActorInShopOrReroll(Index, ActorData): an index outside the slots: nothing; no data: the slot's roll, not
    // the player's; else a pick of one row from the slot's table with the fill's filters plus one that lets only this
    // data through (Shop::restore_pick): when it gives the data back, SetActorInShop, else the slot's roll. So the pick
    // draws once, and a unit the slot's filters refuse or whose pool is empty is rolled over, not put back. 3-star
    // Baron Nashor's bonus instruments put the saved shop back (GA_BaronNashor19_3Star5Cost_BonusInstruments_C
    // SavedShop).
    reg(w, &["TFTShopPlayerSubsystem::RestoreActorInShopOrReroll"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "RestoreActorInShopOrReroll") {
            let i = opt(a, 0, int(0)).i();
            if index_ok(&sh, i) {
                match crate::tables::loaded(w, &arg(a, 1)) {
                    Some(d) if sh.restore_pick(w, i, &d) => sh.set_data(w, i, Some(d)),
                    _ => sh.roll_slot(w, i, false),
                }
            }
        }
        Value::None
    });
    reg(w, &["TFTShopPlayerSubsystem::SetActorInShop"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "SetActorInShop") {
            let i = opt(a, 0, int(0)).i();
            if index_ok(&sh, i) {
                sh.set_data(w, i, arg(a, 1).as_obj().cloned());
            }
        }
        Value::None
    });
    reg(w, &["TFTShopPlayerSubsystem::GetActorDataFromShop"], |w, c, a| {
        let i = opt(a, 0, int(0)).i();
        match shop_of(w, c, "GetActorDataFromShop") {
            Some(sh) if index_ok(&sh, i) => sh.data_at(w, i),
            _ => Value::None,
        }
    });
    reg(w, &["TFTShopPlayerSubsystem::GetAllActorDataFromShop"], |w, c, _| {
        match shop_of(w, c, "GetAllActorDataFromShop") {
        Some(sh) => Value::new_list((0..sh.slots()).map(|i| sh.data_at(w, i)).collect()),
        None => Value::new_list(Vec::new()),
    }});
    reg(w, &["TFTShopPlayerSubsystem::GetActorFromShop"], |w, c, a| {
        let i = opt(a, 0, int(0)).i();
        match shop_of(w, c, "GetActorFromShop") {
            Some(sh) if index_ok(&sh, i) => actor_of_slot(w, &sh, i),
            _ => Value::None,
        }
    });
    // GetAllActorsFromShop: an entry a slot, None for an empty one. A fight's own world has no shop: the slots of an
    // empty one, not an empty list: TR_Add_AllAlliesOfSkinIncludingBenchAndShop_C hands over the army's champions only
    // when the list has an entry
    reg(w, &["TFTShopPlayerSubsystem::GetAllActorsFromShop"], |w, c, _| match shop_of(w, c, "GetAllActorsFromShop") {
        Some(sh) => Value::new_list((0..sh.slots()).map(|i| actor_of_slot(w, &sh, i)).collect()),
        None => Value::new_list(vec![Value::None; *w.image.memo("shop slots", || tft_match::shop::ShopData::load_default().slots)]),
    });
    reg(w, &["TFTShopPlayerSubsystem::GetShopSlotCount"], |w, c, _| int(shop_of(w, c, "GetShopSlotCount").map_or(0, |s| s.slots())));
    reg(w, &["TFTShopPlayerSubsystem::IsShopLocked"], |w, c, _| b(shop_of(w, c, "IsShopLocked").map_or(false, |s| s.locked())));
    // SetShopLockState(bLocked): the lock itself (Good FOURtune locks the shop 0.01 s before the end of phase 12 so
    // that the next planning's free roll leaves its five units there)
    reg(w, &["TFTShopPlayerSubsystem::SetShopLockState"], |w, c, a| {
        if let Some(s) = shop_of(w, c, "SetShopLockState") {
            s.set_locked(arg(a, 0).truthy());
        }
        Value::None
    });
    // GetHighestShopTierPossible: from 5 down, the first tier whose odds weight at the player's level is above 0; none:
    // 0 (Shop::highest_tier_possible).
    reg(w, &["TFTShopPlayerSubsystem::GetHighestShopTierPossible"], |w, c, _| {
        int(shop_of(w, c, "GetHighestShopTierPossible").and_then(|s| s.highest_tier()).unwrap_or(0))
    });
    // RollTier(LevelOffset): the shop's own tier roll (Shop::roll_tier), on the shop's random numbers.
    reg(w, &["TFTShopPlayerSubsystem::RollTier"], |w, c, a| {
        let off = opt(a, 0, int(0)).i();
        int(shop_of(w, c, "RollTier").and_then(|s| s.roll_tier(off)).unwrap_or(0))
    });
    // GetPoolCountForActor(ActorData): the shop table's row for the data; with a pool weight calculation that is not
    // disabled, its count (start + the pool's change), else 0; no table or no row: 0.
    reg(w, &["TFTShopPoolSubsystem::GetPoolCountForActor"], |w, _, a| {
        let Some(d) = arg(a, 0).as_obj().cloned() else { return int(0) };
        match shop(w) {
            Some(s) => int(s.pool_count(&d).unwrap_or(0)),
            None => {
                w.count_missing("TFTShopPoolSubsystem::GetPoolCountForActor");
                int(0)
            }
        }
    });
    // AddShopDataTableFilterToSlotIndex(Index, DataTableFilters, Lifetime, LifetimeCount): the slot keeps the filters
    // with the lifetime (a null filter is left out); no index check.
    reg(w, &["TFTShopPlayerSubsystem::AddShopDataTableFilterToSlotIndex"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "AddShopDataTableFilterToSlotIndex") {
            let fl: Vec<_> = arg(a, 1).items().iter().filter_map(|f| slot_filter(w, f)).collect();
            let (life, count) = lifetime(a, 2);
            sh.add_slot_filters(opt(a, 0, int(0)).i(), fl, life, count);
        }
        Value::None
    });
    // AddContextObjectToShopSlot(Index, ContextObject, Lifetime, LifetimeCount): the slot keeps the object with the
    // lifetime. The fill reads a TFTShopContext's ShopTier and a TFTShopLevelOffsetContext's LevelOffset; the scripts
    // set them before the call and never after.
    reg(w, &["TFTShopPlayerSubsystem::AddContextObjectToShopSlot"], |w, c, a| {
        use tft_match::shop::SlotContext;
        let Some(sh) = shop_of(w, c, "AddContextObjectToShopSlot") else { return Value::None };
        let Some(o) = arg(a, 1).as_obj().cloned() else { return Value::None };
        let ctx = if w.image.is_a(o.cls, n!("TFTShopContext")) {
            SlotContext::Shop { tier: o.get_n(n!("ShopTier")).i().clamp(0, 255) as u32 }
        } else if w.image.is_a(o.cls, n!("TFTShopLevelOffsetContext")) {
            SlotContext::LevelOffset(o.get_n(n!("LevelOffset")).i())
        } else {
            w.count_missing(&format!("a shop slot context of class {}", o.cls));
            return Value::None;
        };
        let (life, count) = lifetime(a, 2);
        sh.add_slot_context(opt(a, 0, int(0)).i(), ctx, life, count);
        Value::None
    });
    // AddShopLevelOffsetToShopSlot(Index, LevelOffset, Lifetime, LifetimeCount): an index out of range adds nothing;
    // else a new TFTShopLevelOffsetContext as with AddContextObjectToShopSlot.
    reg(w, &["TFTShopPlayerSubsystem::AddShopLevelOffsetToShopSlot"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "AddShopLevelOffsetToShopSlot") {
            let i = opt(a, 0, int(0)).i();
            if index_ok(&sh, i) {
                let (life, count) = lifetime(a, 2);
                sh.add_slot_context(i, tft_match::shop::SlotContext::LevelOffset(opt(a, 1, int(0)).i()), life, count);
            }
        }
        Value::None
    });
    // AddSpecialUIOverlayTagToShopSlot(Index, Tag, Lifetime, LifetimeCount): the slot's UI list; no rule reads it.
    reg(w, &["TFTShopPlayerSubsystem::AddSpecialUIOverlayTagToShopSlot"], |w, c, a| {
        if let Some(sh) = shop_of(w, c, "AddSpecialUIOverlayTagToShopSlot") {
            let tag = crate::tags::name_of(&arg(a, 1));
            let (life, count) = lifetime(a, 2);
            sh.add_overlay_tag(opt(a, 0, int(0)).i(), tag.as_str(), life, count);
        }
        Value::None
    });
    // TFTIncludeDataDataTableFilter::AddDataToInclude(Data): appended to DataToInclude, null too. ClearIncludedData:
    // the list emptied.
    reg(w, &["TFTIncludeDataDataTableFilter::AddDataToInclude"], |w, c, a| {
        let Some(o) = c.obj.clone() else { return Value::None };
        let d = arg(a, 0);
        match o.get_n(n!("DataToInclude")) {
            Value::List(l) => l.borrow_mut().push(d.clone()),
            _ => o.set(n!("DataToInclude"), Value::new_list(vec![d.clone()])),
        }
        let shared = w.part::<IncludeLists>("include lists").0.borrow().iter().find(|(x, _)| Rc::ptr_eq(x, &o)).map(|(_, l)| l.clone());
        if let (Some(l), Some(d)) = (shared, d.as_obj()) {
            if let Ok(mut l) = l.lock() {
                l.push(tft_match::Name::new(d.name.as_str()));
            }
        }
        Value::None
    });
    reg(w, &["TFTIncludeDataDataTableFilter::ClearIncludedData"], |w, c, _| {
        let Some(o) = c.obj.clone() else { return Value::None };
        o.set(n!("DataToInclude"), Value::new_list(Vec::new()));
        let shared = w.part::<IncludeLists>("include lists").0.borrow().iter().find(|(x, _)| Rc::ptr_eq(x, &o)).map(|(_, l)| l.clone());
        if let Some(l) = shared {
            if let Ok(mut l) = l.lock() {
                l.clear();
            }
        }
        Value::None
    });
    reg(w, &["TFTShopPlayerSubsystem::ApplyRerollCostMod"], |w, c, a| {
        let count = opt(a, 0, int(0)).i();
        let Some(sh) = shop_of(w, c, "ApplyRerollCostMod") else { return Value::new_list(Vec::new()) };
        if count < 1 {
            return Value::new_list(Vec::new());
        }
        let p = opt(a, 1, fl(0.0));
        sh.free_rerolls(w, count, f32r(if p.truthy() { p.f() } else { 0.0 }));
        Value::new_list((0..count).map(|_| int(w.handle())).collect())
    });
    // ApplyRerollCostModifier(NumRerolls, RerollCostOverride, Lifetime): below 1 nothing; no return value
    reg(w, &["TFTShopPlayerSubsystem::ApplyRerollCostModifier"], |w, c, a| {
        let count = opt(a, 0, int(0)).i();
        if let Some(sh) = shop_of(w, c, "ApplyRerollCostModifier").filter(|_| count >= 1) {
            sh.reroll_modifiers(w, count, f32r(opt(a, 1, fl(0.0)).f()), opt(a, 2, int(0)).i().clamp(0, 255) as u8);
        }
        Value::None
    });
    reg(w, &["TFTAbilityTask_WaitForShopRerolled::WaitForShopRerolled"], wait_for_shop_rerolled);
    reg(w, &["TFTAbilityTask_WaitForActorSold::WaitForActorSold"], |w, _, a| {
        let ability = arg(a, 0);
        let ab = ability.as_obj().and_then(crate::asc::ability_of);
        if ab.is_none() {
            return Value::None;
        }
        let actor = match arg(a, 1) {
            Value::None => Value::Obj(ab.unwrap().asc().owner()),
            v => v,
        };
        let all = arg(a, 2).truthy();
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForActorSold"), &ability, |base| WaitActorSold { base, actor, all, army: RefCell::new(None), f: RefCell::new(None) });
        Value::Obj(o)
    });
    // (a fight world's subsystem holds the same table as a planning world's)
    reg(w, &["TFTChampionSubsystem::GetChampionDataTable"], |w, _, _| {
        let t = w.part::<ChampionTable>("champion table").0.borrow().clone();
        match t {
            Some(v) if v.truthy() => v,
            _ => w.image.object_str(*CHAMPION_TABLE).map(Value::Obj).unwrap_or(Value::None),
        }
    });
    // MakeTFTItemTagDataTableFilter(OwningAbility, RequiredTags, ExcludedTags, OutNewFilter) -> result: no ability, 1;
    // else a new filter holding the two tag containers (tables.rs item_tag_filter reads them), 0. Phantom Emblem
    // filters its emblems so.
    reg(w, &["TFTItemTagDataTableFilter::MakeTFTItemTagDataTableFilter"], |w, _, a| {
        if arg(a, 0).is_none() {
            return int(1);
        }
        let cls = n!("TFTItemTagDataTableFilter");
        let flt = w.make_obj(cls, Name::new(&format!("{}_{}", cls, w.handle())), w.image.class_defaults(cls), None);
        flt.set(n!("RequiredTags"), arg(a, 1));
        flt.set(n!("ExcludedTags"), arg(a, 2));
        out(a, 3, Value::Obj(flt));
        int(0)
    });
    reg(w, &["TFTShopTierDataTableFilter::MakeTFTShopTierDataTableFilter"], |w, _, a| {
        if arg(a, 0).is_none() {
            return int(1);
        }
        let cls = n!("TFTShopTierDataTableFilter");
        let flt = w.make_obj(cls, Name::new(&format!("{}_{}", cls, w.handle())), w.image.class_defaults(cls), None);
        flt.set(n!("RestrictToTiers"), Value::new_list(arg(a, 1).items().iter().map(|t| int(t.i())).collect()));
        out(a, 2, Value::Obj(flt));
        int(0)
    });

    // ---------------------------------------------------------------- grants
    reg(w, &["TFTArmySubsystem::GrantContentToArmy"], |w, _, a| {
        note(w, "content", &[("army", arg(a, 0)), ("data", arg(a, 1)), ("delivery", as_struct_or_none(arg(a, 2))), ("source", arg(a, 3))]);
        grant_ok()
    });
    reg(w, &["TFTArmyFunctionLibrary::MakeArmyGrantRequestParams"], |_, _, a| match arg(a, 0) {
        Value::Struct(s) => Value::new_struct(s.borrow().clone()),
        _ => Value::new_struct(Default::default()),
    });
    reg(w, &["TFTGrantSubsystem::GrantDataToRecipient"], |w, _, a| {
        note(w, "data", &[("army", arg(a, 0)), ("data", arg(a, 1)), ("delivery", as_struct_or_none(arg(a, 3))), ("source", arg(a, 2))]);
        grant_ok()
    });
    reg(w, &["TFTLootBlueprintFunctionLibrary::SpawnGoldCoins"], |w, _, a| {
        note(w, "gold", &[("army", arg(a, 0)), ("amount", amount(&arg(a, 2))), ("timing", amount(&arg(a, 3)))]);
        Value::None
    });
    reg(w, &["TFTLootBlueprintFunctionLibrary::SpawnGoldCoinsAtBoardCenter"], |w, _, a| {
        note(w, "gold", &[("army", arg(a, 0)), ("amount", amount(&arg(a, 1))), ("timing", amount(&arg(a, 2)))]);
        Value::None
    });
    // SpawnGoldCoins: the coins are the loot subsystem's player's (player_sub's @army), else the active army's
    reg(w, &["TFTLootSubsystem::SpawnGoldCoins"], |w, c, a| {
        let army = c.obj.as_ref().and_then(|o| o.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())).map_or(Value::None, Value::Obj);
        note(w, "gold", &[("army", army), ("amount", amount(&arg(a, 0))), ("timing", amount(&arg(a, 2)))]);
        Value::None
    });
    // TFTArmy::GetCurrentTeamSize / GetMaxTeamSize: the match's numbers (ShopBridge::team_size; frame.rs board_count
    // and team_size). Outside a match not answered.
    reg(w, &["TFTArmy::GetCurrentTeamSize"], |w, c, _| match shop_for(w, c).and_then(|s| s.team_size()) {
        Some((count, _)) => int(count),
        None => {
            w.count_missing("TFTArmy::GetCurrentTeamSize");
            int(0)
        }
    });
    reg(w, &["TFTArmy::GetMaxTeamSize"], |w, c, _| match shop_for(w, c).and_then(|s| s.team_size()) {
        Some((_, team)) => int(team),
        None => {
            w.count_missing("TFTArmy::GetMaxTeamSize");
            int(0)
        }
    });
    // RequestStarUpSettle(Army): the star-ups are run in the call itself, before the script's next statement
    reg(w, &["TFTArmySubsystem::RequestStarUpSettle"], |w, _, a| {
        if let Some(army) = arg(a, 0).as_obj().filter(|o| crate::natives_board::is_army(o)) {
            settle_star_ups(w, army);
        }
        Value::None
    });
    reg(w, &["AbilitySystemBlueprintLibrary::Conv_ScalableFloatToFloat"], |w, _, a| {
        let lv = opt(a, 1, fl(0.0));
        fl(f32r(scalable(w, &arg(a, 0), if lv.truthy() { lv.f() } else { 0.0 })))
    });
}

fn wait_for_shop_rerolled(w: &World, _c: &Ctx, a: &[Value]) -> Value {
    let ability = arg(a, 0);
    let Some(ab) = ability.as_obj().cloned() else { return Value::None };
    let player = match arg(a, 1) {
        Value::Obj(p) => Some(p),
        _ => crate::natives_more::player_of(w, &ab),
    };
    let Some(player) = player else { return Value::None };
    let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForShopRerolled"), &ability, |base| WaitShopRerolled {
        base,
        player: Value::Obj(player.clone()),
        army: RefCell::new(None),
        pre: RefCell::new(None),
        post: RefCell::new(None),
    });
    o.set(n!("PlayerOwner"), Value::Obj(player));
    Value::Obj(o)
}
