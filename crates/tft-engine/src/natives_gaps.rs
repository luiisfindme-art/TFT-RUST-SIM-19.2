//! Assorted native functions the scripts call: players and rounds, abilities, armies and grids, items, data and shop
//! odds.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_board::{army_of, is_army};
use crate::natives_gas::{asc_v, new_task, told, Pvp};
use crate::py::*;
use crate::tags as T;
use crate::value::*;
use crate::world::World;

/// The kind of round the world is in (ETFTRoundType's name), when the match tells it; a world that is not told has
/// combat rounds only.
#[derive(Default)]
pub struct RoundKind(pub RefCell<Option<Name>>);

/// The match's seats as its worlds know them (charms_match.rs sync, engine_match.rs): who is out, in the seats' order
/// (PlayerId - 1). Empty in a world without a match (a fight played alone).
#[derive(Default)]
pub struct Seats {
    pub out: RefCell<Vec<bool>>,
    /// how many of them people hold, when it is not all of them (a match of bots: 0)
    pub people: Cell<Option<i64>>,
}

/// The match tells a world of its seats.
pub fn seat_players(w: &World, m: &tft_match::frame::Match) {
    *w.part::<Seats>("seats").out.borrow_mut() = m.players.iter().map(|p| p.eliminated).collect();
}

fn counted(w: &World, key: &str) {
    w.count_missing(key);
}

fn is_ability_class(w: &World, v: &Value) -> Option<Name> {
    v.class_name().filter(|c| w.image.is_a_str(*c, "GameplayAbility"))
}

pub fn alive_actor(o: &ObjRef) -> bool {
    actor_ext(o).map_or(false, |e| !e.actor().unwrap().destroyed.get())
}

/// Is a player out of the match, or none at all (IsPlayerEliminated, below).
pub fn player_out(w: &World, p: Option<&ObjRef>) -> bool {
    let Some(p) = p.filter(|p| actor_ext(p).is_none() || alive_actor(p)) else { return true };
    let seat = p.get_n(n!("PlayerId")).i() - 1;
    usize::try_from(seat).ok().and_then(|i| w.part::<Seats>("seats").out.borrow().get(i).copied()).unwrap_or(false)
}

/// The PlayerId of a player object.
pub fn player_id(p: &Value) -> i64 {
    let Value::Obj(p) = p else { return 0 };
    let pid = p.get_n(n!("PlayerId"));
    if pid.truthy() {
        return pid.i();
    }
    // the players of a fight played alone are made per army (natives_more.player_of) and have no PlayerId: their army's
    // side + 1. A match's have their seat + 1.
    let army = p.n.borrow().get(n!("army"));
    match army {
        Value::Obj(a) => actor_ext(&a).map_or(0, |e| e.actor().unwrap().team.get() + 1),
        _ => 0,
    }
}

fn player_of_v(w: &World, o: &ObjRef) -> Value {
    crate::natives_more::player_of(w, o).map(Value::Obj).unwrap_or(Value::None)
}

/// The task that waits for a number of rounds to pass.
pub struct WaitRoundsPassed {
    base: TaskBase,
    trigger: i64,
    advance: i64,
    delay: i64,
    current: bool,
    pve: bool,
    non_combat: bool,
    repeats: bool,
    count: Cell<i64>,
    listen: RefCell<Option<Rc<dyn Fn(&World, i64, i64)>>>,
    countdown: RefCell<Value>,
    counts_up: Cell<bool>,
}
crate::task_obj!(WaitRoundsPassed, "WaitRoundsPassed");

impl WaitRoundsPassed {
    /// Counts a round that qualifies, and triggers at the end of the count.
    fn update_countdown(&self, w: &World) {
        let name = attr_name(&self.countdown.borrow());
        if let (Some(name), Some(asc)) = (name, self.base.ability_asc()) {
            if asc.has_attr(name) {
                let v = if self.counts_up.get() { self.count.get() } else { self.delay - self.count.get() };
                asc.set_base(w, name, v as f64);
            }
        }
    }

    fn phase_entered(self: &Rc<Self>, w: &World, phase: i64) {
        if phase == self.advance {
            // a world that is not told its round's kind (a fight played alone, a test) has combat rounds only;
            // matchmade is world.pvp. A match tells both.
            let kind: Option<Name> = *w.part::<RoundKind>("round kind").0.borrow();
            let combat = kind.map_or(true, |k| k == n!("Combat"));
            let matchmade = w.part::<Pvp>("pvp").0.get().unwrap_or(true);
            if !(self.non_combat || (combat && matchmade) || (self.pve && combat && !matchmade)) {
                return; // a round that does not count leaves the handler at once
            }
            self.count.set(self.count.get() + 1);
            told(w, &self.base, &format!("counted {}", self.count.get()), None, None);
            self.update_countdown(w);
        }
        if (phase == self.advance || phase == self.trigger) && self.count.get() >= self.delay && phase == self.trigger {
            told(w, &self.base, "RoundsPassed", None, None);
            self.base.fire(w, n!("RoundsPassed"), &[]);
            if self.repeats {
                self.count.set(0);
            } else {
                task_end(w, &**self);
            }
        }
    }
}

impl Task for WaitRoundsPassed {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        let me = Rc::downgrade(&self);
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, _old: i64, new: i64| {
            let Some(t) = me.upgrade() else { return };
            if !t.base.ended.get() {
                t.phase_entered(w, new);
            }
        });
        // the phase-ENTERED delegate of PhaseToAdvanceCounter, and of PhaseToTrigger when it is another phase
        w.listen_phase(crate::world::DELEGATE_PHASE_ENTERED + self.advance, &f);
        if self.trigger != self.advance {
            w.listen_phase(crate::world::DELEGATE_PHASE_ENTERED + self.trigger, &f);
        }
        *self.listen.borrow_mut() = Some(f);
        if self.current {
            self.count.set(self.count.get() + 1);
            told(w, &self.base, &format!("counted {}", self.count.get()), None, None);
            if self.count.get() >= self.delay && w.phase.get() == self.trigger {
                told(w, &self.base, "RoundsPassed", None, None);
                self.base.fire(w, n!("RoundsPassed"), &[]);
            }
        }
    }
    fn cleanup(&self, w: &World) {
        if let Some(f) = self.listen.borrow().as_ref() {
            w.unlisten_phase(f);
        }
    }
}

pub fn register(w: &mut World) {
    register_ability_natives(w);
    register_set18_misc(w);
    // ------------------------------------------------------------------------------------------ abilities
    reg(w, &["AbilitySystemComponent::K2_GiveAbility"], |w, c, a| {
        let asc = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        let (Some(asc), Some(cls)) = (asc, is_ability_class(w, &arg(a, 0))) else { return st(&[("Handle", int(-1))]) };
        let lv = arg(a, 1);
        let level = if lv.truthy() { lv.i() } else { 0 };
        let h = asc.give_ability(w, cls, level, None, None).map_or(-1, |s| s.handle);
        st(&[("Handle", int(h))])
    });
    // K2_GiveAbilityAndActivateOnce (Unreal's own: the ability is given, activated once, and taken away when its run
    // ends). Flash Fire.
    reg(w, &["AbilitySystemComponent::K2_GiveAbilityAndActivateOnce"], |w, c, a| {
        let asc = c.obj.clone().and_then(|o| asc_v(&Value::Obj(o)));
        let (Some(asc), Some(cls)) = (asc, is_ability_class(w, &arg(a, 0))) else { return st(&[("Handle", int(-1))]) };
        let lv = arg(a, 1);
        let level = if lv.truthy() { lv.i() } else { 0 };
        let h = asc.give_once(w, cls, level, None, None).map_or(-1, |s| s.handle);
        st(&[("Handle", int(h))])
    });
    reg(w, &["TFTAbilitySubsystem::TryFindAbilitySpecOfClass"], |w, _, a| {
        let Some(cls) = is_ability_class(w, &arg(a, 0)) else { return b(false) };
        let asc = match arg(a, 1) {
            Value::Obj(o) if is_actor(&o) => asc_v(&Value::Obj(o)),
            _ => None,
        };
        let Some(asc) = asc else { return b(false) };
        let found = asc.specs.borrow().iter().find(|s| s.cls == cls).map(|s| s.handle);
        match found {
            Some(h) => {
                out(a, 2, st(&[("Handle", int(h))]));
                b(true)
            }
            None => b(false),
        }
    });
    reg(w, &["TFTAbilitySubsystem::SetTaskPersistsThroughDormant"], |_, _, a| {
        // the task goes into (or out of) its ability's list of tasks that persist while it is dormant
        // (asc::make_dormant ends the tasks not in it): the task's persist mark
        if let Value::Obj(t) = arg(a, 0) {
            t.set(n!("@persists_through_dormant"), b(arg(a, 1).truthy()));
            if let Some(task) = t.ext_ref().and_then(|e| e.as_task()) {
                task.base().persist.set(arg(a, 1).truthy());
            }
        }
        Value::None
    });
    reg(w, &["RGICompositionLibrary::GetClassDefaultObject"], |w, _, a| match arg(a, 0).class_name() {
        Some(cls) => w.image.cdo(cls).map(Value::Obj).unwrap_or(Value::None),
        None => Value::None,
    });
    reg(w, &["TFTAbilitySubsystem::GetGameplayTagsGrantedByEffect"], |w, _, a| {
        let mut found: Vec<Name> = Vec::new();
        if let Value::Obj(effect) = arg(a, 0) {
            for comp in effect.get_n(n!("GEComponents")).items() {
                let Value::Obj(comp) = comp else { continue };
                if w.image.is_a_str(comp.cls, "TargetTagsGameplayEffectComponent") {
                    for t in T::names(&comp.get_n(n!("InheritableGrantedTagsContainer")).get(n!("Added"))) {
                        if !found.contains(&t) {
                            found.push(t);
                        }
                    }
                }
            }
        }
        T::container(found)
    });
    reg(w, &["TFTTraitSubsystem::GetTraitDatasGrantedByEffect"], |w, _, a| {
        let mut found = Vec::new();
        if let Value::Obj(effect) = arg(a, 0) {
            for comp in effect.get_n(n!("GEComponents")).items() {
                let Value::Obj(comp) = comp else { continue };
                if w.image.is_a_str(comp.cls, "TFTTraitEffectComponent") {
                    found.push(comp.get_n(n!("Trait")));
                }
            }
        }
        Value::new_list(found)
    });

    // ------------------------------------------------------------------------------------------ the world's actors
    reg(w, &["GameplayStatics::GetAllActorsOfClass"], |w, _, a| {
        let mut found = Vec::new();
        // Unreal's GetAllActorsOfClass has no defined order; here it is the order the world made them.
        if let Some(cls) = arg(a, 1).class_name() {
            let all = w.actors.borrow().clone();
            for o in all {
                if alive_actor(&o) && w.image.is_a(crate::units::actor_class(&o), cls) {
                    found.push(Value::Obj(o));
                }
            }
        }
        out(a, 2, Value::new_list(found));
        Value::None
    });
    reg(w, &["TFTArmySubsystem::GetAllArmies"], |w, _, _| {
        // a copy of the list of armies, in the order the world made them. A board's army not made yet (the engine makes
        // a side's army on first use) is made first, by side.
        let boards = w.boards.borrow().clone();
        for board in &boards {
            let mut seen: Vec<i64> = Vec::new();
            let units = board.units.borrow().clone();
            for u in units {
                let team = actor_ext(&u).map_or(0, |e| e.actor().unwrap().team.get());
                if !seen.contains(&team) {
                    seen.push(team);
                    army_of(w, &u);
                }
            }
        }
        let found: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| is_army(o) && alive_actor(o)).cloned().collect();
        Value::new_list(found.into_iter().map(Value::Obj).collect())
    });

    // ------------------------------------------------------------------------------------------ players
    reg(w, &["PlayerState::GetPlayerId"], |_, c, _| int(player_id(&c.obj.clone().map(Value::Obj).unwrap_or(Value::None))));
    // GameplayStatics::GetNumPlayerControllers: one controller for each person connected: every seat of the simulator's
    // match is a player, unless the match says how many are people. Glitter Bomb credits every takedown with fewer than
    // two, else only champions' in player rounds.
    reg(w, &["GameplayStatics::GetNumPlayerControllers"], |w, _, _| {
        let seats = w.part::<Seats>("seats");
        let n = seats.out.borrow().len() as i64;
        int(seats.people.get().unwrap_or(n))
    });
    // TFTEliminationSubsystem: IsPlayerEliminated(Player): an invalid or pooled player yes, else whether he is out;
    // GetAlivePlayerCount: the players not eliminated. Pyramid Scheme, Warpath.
    reg(w, &["TFTEliminationSubsystem::IsPlayerEliminated"], |w, _, a| b(player_out(w, arg(a, 0).as_obj())));
    reg(w, &["TFTEliminationSubsystem::GetAlivePlayerCount"], |w, _, _| {
        let seats = w.part::<Seats>("seats");
        let out = seats.out.borrow();
        if !out.is_empty() {
            return int(out.iter().filter(|o| !**o).count() as i64);
        }
        let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| is_army(o) && alive_actor(o)).cloned().collect();
        int(armies.iter().filter(|a| crate::natives_more::player_of(w, a).is_some()).count() as i64)
    });
    reg(w, &["TFTArmy::GetDeployedPlayer"], |w, c, _| match c.obj.clone() {
        Some(o) if is_army(&o) => player_of_v(w, &o),
        _ => Value::None,
    });
    // TFTArenaSubsystem::GetHomeBench(PlayerId): the bench of the player's own arena. The engine's bench is the match's
    // (bench spots, Unit::bench_slot): in the player's army world, a grid object for the army's bench (one per army)
    // whose slots (natives_board.rs GetGridSlotForCoord) name the spots and whose occupants are the match's units on
    // them (GetActorOccupyingGridSlot). A fight world holds no bench: None there. GA_Expedition_C takes its slot (0,
    // TotalBenchSlots - NumBenchSlots).
    reg(w, &["TFTArenaSubsystem::GetHomeBench"], |w, _, a| {
        let pid = arg(a, 0);
        home_bench(w, if pid.truthy() { pid.i() } else { 0 })
    });
    reg(w, &["TFTArenaSubsystem::GetGameBoard"], |w, _, a| {
        let pid = arg(a, 0);
        game_board(w, if pid.truthy() { pid.i() } else { 0 })
    });
    // TFTArmy::GetGridForLocation(Player, Location): an invalid or destroyed player: None; Board: the player's game
    // board; Bench: the player's bench (the engine keeps one per army); any other location: None. (Elderwood's
    // one-round summon finds its board so.)
    reg(w, &["TFTArmy::GetGridForLocation"], |w, _, a| {
        let Some(p) = arg(a, 0).as_obj().cloned() else { return Value::None };
        let pid = player_id(&Value::Obj(p));
        match opt(a, 1, int(0)).i() {
            1 => game_board(w, pid),
            2 => home_bench(w, pid),
            _ => Value::None,
        }
    });

    // ------------------------------------------------------------------------------------------ data
    reg(w, &["TFTItemSubsystem::GetItemDataTable"], |w, _, _| {
        if !crate::natives_shop::has_shops(w) {
            counted(w, "TFTItemSubsystem::GetItemDataTable");
            return Value::None;
        }
        w.image.object_str(*crate::loot::ITEMS_TABLE).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTDataSubsystem::PickSingleRowFromDataTable"], |w, c, a| {
        let p = arg(a, 0);
        let Value::Obj(table) = p.get(n!("Table")) else { return Value::None };
        let strategy = match p.get(n!("TablePickStrategy")) {
            v if v.truthy() => v.i(),
            _ => crate::tables::NORMAL,
        };
        let count = match p.get(n!("PickCount")) {
            Value::None => 1,
            v if !v.truthy() => 0,
            v => v.i(),
        };
        let picked = crate::tables::pick_from_table_recorded(
            w,
            c,
            crate::natives_kismet::QUEUE_PICK_SINGLE_ROW,
            &table,
            strategy,
            count,
            p.get(n!("DataFilters")).items(),
            p.get(n!("ContextComponents")).items(),
            p.get(n!("ExcludeResults")).items(),
            arg(a, 1).class_name(),
        );
        picked.into_iter().next().unwrap_or(Value::None)
    });

    // ------------------------------------------------------------------------------------------ tasks
    reg(w, &["TFTAbilityTask_WaitForNumRoundsPassed::WaitForNumRoundsPassed"], |w, _, a| {
        let ability = arg(a, 0);
        if ability.is_none() {
            return Value::None;
        }
        let iv = |i: usize, d: i64| {
            let v = opt(a, i, int(d));
            if v.truthy() {
                v.i()
            } else {
                0
            }
        };
        let (trigger, delay, advance) = (iv(1, 5), iv(2, 0), iv(6, 5));
        let (current, pve, non_combat, repeats) = (arg(a, 3).truthy(), arg(a, 4).truthy(), arg(a, 5).truthy(), arg(a, 7).truthy());
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForNumRoundsPassed"), &ability, |base| WaitRoundsPassed {
            base,
            trigger,
            advance,
            delay,
            current,
            pve,
            non_combat,
            repeats,
            count: Cell::new(0),
            listen: RefCell::new(None),
            countdown: RefCell::new(Value::None),
            counts_up: Cell::new(false),
        });
        for (k, v) in [
            ("PhaseToTrigger", int(trigger)),
            ("PhaseToAdvanceCounter", int(advance)),
            ("RoundDelay", int(delay)),
            ("bIncludeCurrentRound", b(current)),
            ("bIncludePVERounds", b(pve)),
            ("bIncludeNonCombatRounds", b(non_combat)),
            ("bRepeats", b(repeats)),
        ] {
            o.set(Name::new(k), v);
        }
        Value::Obj(o)
    });
    reg(w, &["TFTAbilityTask_WaitForNumRoundsPassed::RegisterCountdownAttribute"], |w, c, a| {
        let Some(o) = c.obj.clone() else { return Value::None };
        let Some(t) = o.ext::<WaitRoundsPassed>() else { return Value::None };
        *t.countdown.borrow_mut() = arg(a, 0);
        t.counts_up.set(arg(a, 1).truthy());
        o.set(n!("StoreCountdownInAttribute"), arg(a, 0));
        o.set(n!("bAttributeCountsUp"), b(arg(a, 1).truthy()));
        t.update_countdown(w);
        Value::None
    });
}

/// More native functions: granted effects, players, clones, slots, handles, grids, data names and shop odds.
fn register_ability_natives(w: &mut World) {
    // TFTGameplayAbility::GetGrantedByEffectHandle: the handle of the first active effect, in the ability system's
    // order, whose granted abilities hold the ability's spec (no system: -1). GA_Consumable_RemoveIfBaseActorChange
    // removes that effect.
    reg(w, &["TFTGameplayAbility::GetGrantedByEffectHandle"], |_, c, _| {
        let Some((_, ab)) = crate::natives_gas::ability_c(c) else { return crate::natives_gas::handle_struct(-1) };
        let asc = ab.asc();
        let h = asc
            .effects
            .borrow()
            .values()
            .find(|e| !e.removed.get() && e.granted.borrow().iter().any(|g| Rc::ptr_eq(g, &ab.spec)))
            .map_or(-1, |e| e.handle);
        crate::natives_gas::handle_struct(h)
    });
    // TFTGameState::GetPlayers: the players in the order they joined. The engine makes a player per army
    // (natives_more::player_of): the armies' players in the order the world made the armies.
    reg(w, &["TFTGameState::GetPlayers"], |w, _, _| {
        let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| is_army(o) && alive_actor(o)).cloned().collect();
        Value::new_list(armies.iter().filter_map(|a| crate::natives_more::player_of(w, a)).map(Value::Obj).collect())
    });
    // TFTActor::GetCloneSource: the actor's clone source (natives_clone.rs links "CloneSource"); an actor that is no
    // clone has none. GA_TrueDamage19_SideManager, GA_ThiefsGloves and GA_IonicSpark19_ForeverBurningBrighter ask it.
    reg(w, &["TFTActor::GetCloneSource"], |_, c, _| match c.obj.as_ref().and_then(|o| o.props().get(&n!("CloneSource")).cloned()) {
        Some(Value::Obj(src)) if alive_actor(&src) => Value::Obj(src),
        _ => Value::None,
    });
    // TFTArmy::GetSlotOccupant(Location, Slot): the first of the army's actors with that location and slot; else none.
    // A fight world's army has no list of its own: its team's units on the board (location 1) by their army slot
    // (home_slot).
    reg(w, &["TFTArmy::GetSlotOccupant"], |_, c, a| {
        let Some(army) = c.obj.as_ref().filter(|o| is_army(o)).cloned() else { return Value::None };
        let (loc, slot) = (arg(a, 0).i(), arg(a, 1).i());
        if let Some(own) = crate::natives_board::army_entries(&army) {
            return own.into_iter().find(|(_, l, s)| *l == loc && *s == slot).map_or(Value::None, |(u, _, _)| Value::Obj(u));
        }
        if loc != 1 {
            return Value::None;
        }
        let Some(e) = actor_ext(&army) else { return Value::None };
        let ea = e.actor().unwrap();
        let t = ea.team.get();
        ea.board()
            .and_then(|bd| {
                bd.alive().into_iter().find(|u| {
                    actor_ext(u).map_or(false, |x| {
                        let x = x.actor().unwrap();
                        x.team.get() == t && x.coord.get().is_some() && x.home_slot.get() == slot && !x.destroyed.get()
                    })
                })
            })
            .map_or(Value::None, Value::Obj)
    });
    // TFTActorLibrary::IsActorHandleValid(Handle, ResolvePolicy): is the handle's actor alive? The engine's handle is
    // the actor itself (Conv_ActorToTFTActorHandle): valid while the actor is not destroyed (pooled).
    reg(w, &["TFTActorLibrary::IsActorHandleValid"], |_, _, a| b(arg(a, 0).as_obj().map_or(false, |o| actor_ext(o).is_some() && alive_actor(o))));
    // TFTActorSubsystem::GetActorMaybeNull(Handle, out bSucceeded, ResolvePolicy): the handle resolved as in
    // IsActorHandleValid; bSucceeded = found; the actor or None.
    reg(w, &["TFTActorSubsystem::GetActorMaybeNull"], |_, _, a| {
        let got = arg(a, 0).as_obj().filter(|o| actor_ext(o).is_some() && alive_actor(o)).cloned();
        out(a, 1, b(got.is_some()));
        got.map_or(Value::None, Value::Obj)
    });
    // TFTActorSubsystem::DestroyActorFromHandle(Handle): the handle resolved, then the actor goes, as a sale returns
    // its unit. An army actor's match unit goes with it, its copies back to the pool (charms_match.rs unit_left).
    reg(w, &["TFTActorSubsystem::DestroyActorFromHandle"], |w, _, a| {
        if let Some(o) = arg(a, 0).as_obj().filter(|o| actor_ext(o).is_some() && alive_actor(o)).cloned() {
            crate::natives_more::leaves_match(w, &o, true);
            crate::natives_more::destroy(w, &o);
        }
        Value::None
    });
    // Actor::K2_GetRootComponent (Unreal: the actor's RootComponent): a scene component whose owner (its outer) is the
    // actor (made at each call: kept on the actor it would hold the actor through its outer). GA_ThiefsGloves asks it
    // of the item's holder only to reach the holder again (GetOwner, then a cast to TFTCharacter).
    reg(w, &["Actor::K2_GetRootComponent"], |w, c, _| {
        let Some(o) = c.obj.clone() else { return Value::None };
        Value::Obj(w.make_obj(n!("SceneComponent"), Name::new(&format!("{}.RootComponent", o.name)), w.image.class_defaults(n!("SceneComponent")), Some(o)))
    });
    // TFTGridSubsystem::RemoveSlotModifierByHandle(Handle): every slot modifier with that id goes. The engine keeps the
    // modifiers per army: the one holding the id loses it.
    reg(w, &["TFTGridSubsystem::RemoveSlotModifierByHandle"], |w, _, a| {
        let id = arg(a, 0).get(n!("GridSlotModifierId")).i();
        let armies: Vec<ObjRef> = w.actors.borrow().iter().filter(|o| is_army(o)).cloned().collect();
        for army in armies {
            crate::natives_board::remove_slot_modifier(w, &army, id);
        }
        Value::None
    });
    // TFTGridSubsystem::GetOffsetFromGridCenterForArmy(Army, Offset, bShouldMirrorOnAwayBoard): the centre of the
    // army's deployed board plus the offset, the offset negated with bShouldMirrorOnAwayBoard when the board's owner is
    // not the army's player (a visit: the engine's side 1); an invalid or pooled army, or none deployed: the zero
    // vector.
    reg(w, &["TFTGridSubsystem::GetOffsetFromGridCenterForArmy"], |w, _, a| {
        let Some(army) = arg(a, 0).as_obj().filter(|o| is_army(o) && alive_actor(o)).cloned() else { return vec3(0.0, 0.0, 0.0) };
        let bd = actor_ext(&army).and_then(|e| e.actor().unwrap().board());
        let mid = crate::natives_board::grid_center(w, |c| w.centre_for(bd.as_ref(), c));
        let off = arg(a, 1);
        let (mut ox, mut oy, oz) = (off.get(n!("X")).f(), off.get(n!("Y")).f(), off.get(n!("Z")).f());
        let away = actor_ext(&army).map_or(false, |e| e.actor().unwrap().team.get() != 0);
        if opt(a, 2, b(false)).truthy() && away {
            ox = -ox;
            oy = -oy;
        }
        vec3(mid.get(n!("X")).f() + ox, mid.get(n!("Y")).f() + oy, mid.get(n!("Z")).f() + oz)
    });
    // TFTDataSubsystem::GetIdentifierSafe(DataOwner): the ID string of the data's identifier component; none: "". The
    // Double Rainbow augment asks whether it holds "Lux".
    reg(w, &["TFTDataSubsystem::GetIdentifierSafe"], |_, _, a| {
        let id = match arg(a, 0) {
            Value::Obj(d) => d.get_n(n!("IdentifierComponent")).get(n!("ID")),
            _ => Value::None,
        };
        match id {
            Value::Str(s) => Value::Str(s),
            _ => Value::Str(Name::new("")),
        }
    });
    // TFTDataSubsystem::GetNameSafe(DataOwner): the shown name of a data (or of an actor's), empty without one. The
    // shown names are not in the image (NameComponent.Name): the identifier without its prefix and set number stands
    // for it ("DA_Ziggs19" -> "Ziggs"). Glitter Bomb picks its hype animation by it (Ziggs, Kobuko, Tristana, Lulu,
    // Teemo); every other use is a tooltip.
    reg(w, &["TFTDataSubsystem::GetNameSafe"], |_, _, a| {
        let Value::Obj(o) = arg(a, 0) else { return Value::Str(Name::new("")) };
        let data = match actor_ext(&o) {
            Some(e) => e.actor().unwrap().data.borrow().clone(),
            None => Some(o),
        };
        let id = data.map(|d| d.get_n(n!("IdentifierComponent")).get(n!("ID")));
        let Some(Value::Str(id)) = id else { return Value::Str(Name::new("")) };
        let id = id.as_str();
        let bare = id.strip_prefix("DA_").or_else(|| id.strip_prefix("TFT").and_then(|x| x.split_once('_')).map(|x| x.1)).unwrap_or(id);
        let name = bare.split(|c: char| c.is_ascii_digit() || c == '_').next().unwrap_or("");
        Value::Str(Name::new(if name == "KSante" { "K'Sante" } else { name }))
    });
    // TFTGrid::Remove(Actor) -> Bool: the grid's removal, as TFTGridSubsystem::RemoveActorFromGrid.
    reg(w, &["TFTGrid::Remove"], |w, _, a| {
        let Some(u) = arg(a, 0).as_obj().filter(|o| actor_ext(o).is_some()).cloned() else { return b(false) };
        let e = actor_ext(&u).unwrap();
        let x = e.actor().unwrap();
        if x.coord.get().is_none() {
            return b(false);
        }
        x.set_coord(w, None);
        b(true)
    });
    // TFTShopPoolSubsystem::GetActorCurrentPoolProportionForArmy(ActorData, Army) -> float: the chance, among the units
    // of the data's own shop tier (its shop data's ShopTier), that the shop's draw for the army gives this unit, from
    // the pool's current counts (charms_match.rs pool_proportion). GA_PandorasBench_C adds it to its bad-luck weights.
    // No match army behind the world: 0, counted.
    reg(w, &["TFTShopPoolSubsystem::GetActorCurrentPoolProportionForArmy"], |w, _, a| {
        let Some(data) = arg(a, 0).as_obj().cloned() else { return fl(0.0) };
        let tier = crate::natives_more::shop_tier(&Value::Obj(data.clone()));
        let army = arg(a, 1).as_obj().cloned();
        let shop = army.and_then(|x| crate::natives_shop::shop_of_army(w, &x)).or_else(|| crate::natives_shop::shop(w));
        let got = shop.and_then(|s| s.pool_proportion(&data, tier));
        if got.is_none() {
            w.count_missing("TFTShopPoolSubsystem::GetActorCurrentPoolProportionForArmy");
        }
        fl(got.unwrap_or(0.0) as f32 as f64)
    });
}

/// TFTArenaSubsystem::GetHomeBench for a player id (see its registration).
fn home_bench(w: &World, pid: i64) -> Value {
    if !crate::natives_shop::has_shops(w) {
        return Value::None;
    }
    army_of_player_id(w, pid).and_then(|o| home_bench_of(w, &o)).map_or(Value::None, Value::Obj)
}

/// The army of the player with this id.
pub(crate) fn army_of_player_id(w: &World, pid: i64) -> Option<ObjRef> {
    let all = w.actors.borrow().clone();
    all.into_iter().find(|o| is_army(o) && alive_actor(o) && player_id(&player_of_v(w, o)) == pid)
}

/// The home bench of an army's player (one grid object per army); none without a player.
pub fn home_bench_of(w: &World, army: &ObjRef) -> Option<ObjRef> {
    if let Some(Value::Obj(g)) = army.get(n!("@home_bench")) {
        return Some(g);
    }
    let pid = player_id(&Value::Obj(crate::natives_more::player_of(w, army)?));
    let g = w.make_obj(n!("TFTGrid"), n!("HomeBench"), w.image.class_defaults(n!("TFTGrid")), None);
    g.set(n!("@bench_of"), int(pid)); // the player id (no reference: the army holds the grid)
    g.set(n!("@bench_center"), crate::natives_board::home_bench_center(w, pid));
    army.set(n!("@home_bench"), Value::Obj(g.clone()));
    Some(g)
}

/// The board of the arena that the player with this id owns, wherever his army stands (natives_board::home_grid); none
/// for an id without an army.
fn game_board(w: &World, pid: i64) -> Value {
    let all = w.actors.borrow().clone();
    for o in all {
        if is_army(&o) && alive_actor(&o) && player_id(&player_of_v(w, &o)) == pid {
            return crate::natives_board::home_grid(w, &o);
        }
    }
    Value::None
}

/// The task that waits for an army actor to be deployed. For an army: its own deploys and extracts; with
/// bIncludeAlreadyDeployed and the army not deployed, OnExtracted at once. For another actor: those of its owning army
/// (none: the task ends); with the flag it hears OnDeployed at once when its army is deployed and OnExtracted at once
/// when it is not.
/// Every army is deployed on its own board at the entry of phase 4 (PlanningArrival), an army that plays away is taken
/// off at phase 7, every army is deployed at phase 8 (one at home stands there already and is told again) and taken off
/// at phase 12. Set 19's four callers act on OnDeployed only.
pub struct WaitArmyActorDeployed {
    base: TaskBase,
    actor: ObjRef,
    already: bool,
    listen: RefCell<Option<Rc<dyn Fn(&World, i64, i64)>>>,
}
crate::task_obj!(WaitArmyActorDeployed, "WaitArmyActorDeployed");

/// Whether an army stands on a board in a phase; `away`: the fight's visitor (in a match's world an army is the visitor
/// from the fight's making on, just before phase 8: at phase 7 the world does not know it yet).
fn deployed_phase(p: i64, away: bool) -> bool {
    matches!(p, 4..=6 | 8..=11) || (p == crate::world::PHASE_DEPARTURE && !away)
}

impl WaitArmyActorDeployed {
    fn army(&self, w: &World) -> Option<ObjRef> {
        if is_army(&self.actor) {
            Some(self.actor.clone())
        } else {
            army_of(w, &self.actor)
        }
    }
    fn deployed(&self, w: &World) {
        let Some(army) = self.army(w) else { return };
        let e = actor_ext(&army).unwrap();
        let x = e.actor().unwrap();
        let grid = crate::natives_board::deployed_board(w, &army);
        told(w, &self.base, "OnDeployed", None, None);
        self.base.fire(w, n!("OnDeployed"), &[Value::Obj(army.clone()), grid, b(x.team.get() == 1)]);
    }
    fn extracted(&self, w: &World) {
        let Some(army) = self.army(w) else { return };
        told(w, &self.base, "OnExtracted", None, None);
        self.base.fire(w, n!("OnExtracted"), &[Value::Obj(army)]);
    }
    fn away(&self, w: &World) -> bool {
        self.army(w).and_then(|a| actor_ext(&a).map(|e| e.actor().unwrap().team.get())).is_some_and(|t| t != 0)
    }
}

impl Task for WaitArmyActorDeployed {
    fn base(&self) -> &TaskBase {
        &self.base
    }
    fn activate(self: Rc<Self>, w: &World) {
        if self.army(w).is_none() {
            told(w, &self.base, "no owning army", None, None);
            task_end(w, &*self);
            return;
        }
        let me = Rc::downgrade(&self);
        let f: Rc<dyn Fn(&World, i64, i64)> = Rc::new(move |w: &World, old: i64, new: i64| {
            let Some(t) = me.upgrade() else { return };
            if t.base.ended.get() || old == new {
                return;
            }
            let away = t.away(w);
            if new == 4 || new == crate::world::PHASE_ARRIVAL {
                t.deployed(w);
            } else if deployed_phase(old, away) && !deployed_phase(new, away) {
                t.extracted(w);
            }
        });
        w.listen_phase(crate::world::DELEGATE_CHANGE, &f);
        *self.listen.borrow_mut() = Some(f);
        if self.already {
            // with the flag an actor hears OnDeployed at once when its army is deployed and OnExtracted at once when it
            // is not, as an army does
            if deployed_phase(w.phase.get(), self.away(w)) {
                self.deployed(w);
            } else {
                self.extracted(w);
            }
        }
    }
    fn cleanup(&self, w: &World) {
        if let Some(f) = self.listen.borrow().as_ref() {
            w.unlisten_phase(f);
        }
    }
}

fn register_set18_misc(w: &mut World) {
    reg(w, &["TFTAbilityTask_WaitForArmyActorDeployed::WaitForArmyActorDeployed"], |w, _, a| {
        let ability = arg(a, 0);
        let Some(actor) = arg(a, 1).as_obj().cloned() else { return Value::None };
        if ability.is_none() {
            return Value::None;
        }
        let already = arg(a, 2).truthy();
        let (o, _) = new_task(w, n!("TFTAbilityTask_WaitForArmyActorDeployed"), &ability, |base| WaitArmyActorDeployed { base, actor, already, listen: RefCell::new(None) });
        Value::Obj(o)
    });
    // TFTTeamSubsystem::GetTeamForActor(Actor): the actor's owner of class TFTTeam, valid and not pooled; else None. An
    // army's owner is its team; a standard match gives each player a team of its own (GetTeammatesOfArmy,
    // natives_more.rs): one team object per army, the same for the army's actors. (Final Showdown counts the teams
    // still alive.)
    reg(w, &["TFTTeamSubsystem::GetTeamForActor"], |w, _, a| {
        let Some(x) = arg(a, 0).as_obj().filter(|o| alive_actor(o)).cloned() else { return Value::None };
        let army = if is_army(&x) { Some(x) } else { army_of(w, &x) };
        let Some(army) = army else { return Value::None };
        if let Some(Value::Obj(t)) = army.get(n!("@team")) {
            return Value::Obj(t);
        }
        let t = w.make_obj(n!("TFTTeam"), Name::new(&format!("TFTTeam_{}", w.handle())), w.image.class_defaults(n!("TFTTeam")), None);
        army.set(n!("@team"), Value::Obj(t.clone()));
        Value::Obj(t)
    });
    // TFTArenaSubsystem::GetArenaPosition(PlayerId): the location of the player's arena. The engine keeps no arenas:
    // the origin. Only a place: Fae's fairies start their coins there (SpawnGoldCoins counts the gold, not the place).
    reg(w, &["TFTArenaSubsystem::GetArenaPosition"], |_, _, _| crate::py::vec3(0.0, 0.0, 0.0));
    // TFTItemSubsystem::GetAllCompleteItemDataFromComponent(ComponentData): every row of the item table whose first
    // CreationRecipes entry has the data as Component1 or Component2, in the table's order. (Idle Craftsman completes a
    // component on the bench into one of them.)
    reg(w, &["TFTItemSubsystem::GetAllCompleteItemDataFromComponent"], |w, _, a| {
        let Some(comp) = arg(a, 0).as_obj().cloned() else { return Value::new_list(Vec::new()) };
        let Some(table) = w.image.object_str(*crate::loot::ITEMS_TABLE) else { return Value::new_list(Vec::new()) };
        let rows = crate::tables::pick_from_table(w, &table, crate::tables::ALL, 1, Vec::new(), Vec::new(), Vec::new(), Some(n!("TFTItemData")));
        let is_comp = |v: &Value| crate::tables::loaded(w, v).map_or(false, |o| Rc::ptr_eq(&o, &comp));
        let out: Vec<Value> = rows
            .into_iter()
            .filter(|d| {
                let first = d.as_obj().and_then(|o| o.get_n(n!("CreationRecipes")).items().into_iter().next());
                first.map_or(false, |r| is_comp(&r.get(n!("Component1"))) || is_comp(&r.get(n!("Component2"))))
            })
            .collect();
        Value::new_list(out)
    });
}
