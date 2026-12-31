//! Augments in a fight: what each player picked. An augment is an actor on its army's side with its own ability system; its
//! abilities are given and all started, its effects are target effects of the army.

use std::cell::RefCell;
use crate::fx::HashMap;
use std::rc::Rc;

use crate::asc::*;
use crate::n;
use crate::natives_board::{army_of, is_army};
use crate::py::*;
use crate::units::{apply_standing, raw_ability_props, raw_attributes, raw_meta_mods};
use crate::value::*;
use crate::world::{Board, World};

#[derive(Default)]
struct AugmentIndex(RefCell<HashMap<Name, Name>>);

/// The augments a side of a fight holds (their data objects).
pub fn board_augments(_w: &World, board: &Rc<Board>, team: i64) -> Vec<Value> {
    board.augments.borrow().get(&team).cloned().unwrap_or_default()
}

/// An augment's data by its name (DA_ElectrochargeII), or the data object itself.
pub fn find_augment(w: &World, name: &Value) -> Option<ObjRef> {
    match name {
        Value::Obj(o) => Some(o.clone()),
        Value::Str(_) => find_augment_in(&w.image, name.name()?),
        _ => None,
    }
}

/// An augment's data by its name, in an image.
pub fn find_augment_in(image: &crate::image::Image, name: Name) -> Option<ObjRef> {
    // the image's own data: made once for every world
    let idx = image.memo("augment index", || {
        let mut m = HashMap::default();
        for p in &image.raw_order {
            if image.raw[p]["class"].as_str() == Some("TFTAugmentData") {
                m.insert(Name::new(p.as_str().rsplit('.').next().unwrap_or("")), *p);
            }
        }
        AugmentIndex(RefCell::new(m))
    });
    let path = idx.0.borrow().get(&name).copied()?;
    image.object(path)
}

// ---------------------------------------------------------------------------------------------------- the two worlds
// The army/fight split, by ability class: ARMY = a match-level part only, FIGHT = a fight part only, BOTH = both (counters
// carried).
// In a match every ability of an augment runs once, in the match's one world (Part None). The split by class is for a fight that
// stands alone (one set up from given boards): there the pick's work is already in the units' numbers, so only the FIGHT and BOTH
// classes, and classes in no list, are given; of the AugmentEffects those whose rules begin with TFTAddOwnArmyTargetRule (army
// numbers, army tags) stay out.
pub const ARMY_CLASSES: &[&str] = &[
    "DONOTUSE_GA_GrantLootFromLootTable", "GA_18_BlossomTraitAugment", "GA_18_CaretakersAlly", "GA_18_DuoQueue", "GA_18_LuxAugment",
    "GA_18_OnesTwosThrees", "GA_18_WeightTheWorth", "GA_18_WispRebate", "GA_AdvancedLoan", "GA_AugmentedPower", "GA_BacklineBlueprint",
    "GA_BandOfThieves", "GA_BirthdayPresent", "GA_BirthdayReunion", "GA_BlackthornTraitAugment", "GA_BonusGift", "GA_BoosterPack",
    "GA_BuildABud", "GA_BuriedTreasures", "GA_CalculatedLoss", "GA_CallToChaos", "GA_CalledShot", "GA_CapitalGains", "GA_CaretakersFavor",
    "GA_ChampDelivery", "GA_ClearMind", "GA_ClutteredMind", "GA_CognitiveOverload", "GA_CognitiveTax", "GA_CommerceCore",
    "GA_ComponentBuffet", "GA_ComponentQuest", "GA_ConstructACompanion", "GA_CraftedCrafting", "GA_Destiny_GrantAugmentOfTier",
    "GA_Dummify", "GA_EpicRolldown", "GA_Epoch", "GA_ExpectedUnexpectedness", "GA_Expedition", "GA_ExplosiveGrowth", "GA_FeelingLucky",
    "GA_Flexible", "GA_ForgedInStrength", "GA_FrontlineFoundation", "GA_FutureFocused", "GA_GoingLong", "GA_GoldenEgg", "GA_GoldenGamble",
    "GA_GrantBundled_GoldAndItems", "GA_GrantCompletedItemsBasedOffComponent", "GA_GrantDataAsLootWithRoundDelay",
    "GA_GrantDataAsLoot", "GA_GrantDataFromTableAsLoot", "GA_GrantDataToBenchWithRoundDelay", "GA_GrantDataToBench",
    "GA_GrantGoldFromCurveTable", "GA_GrantPersistentFreeRerolls", "GA_HardBargain", "GA_HardCommit", "GA_HedgeFund", "GA_Hustler",
    "GA_Invested", "GA_KickStart", "GA_Kingslayer", "GA_LateGameSpecialist", "GA_LivingForge", "GA_LoadedDice", "GA_LuckyGloves",
    "GA_LuxurySubscription", "GA_MagicRoll", "GA_MaxBuild", "GA_Min_Max", "GA_MissedConnections", "GA_MoneyHungry", "GA_NestingAnvils",
    "GA_OneTwoFive", "GA_PandorasBench", "GA_PandorasItems", "GA_PatienceIsAVirtue", "GA_PatientStudy", "GA_PortableForge",
    "GA_PrismaticTicket", "GA_QuickStreaks", "GA_RadiantRelic", "GA_Recombobulator_RecombobulateAllUnitsOnBoard", "GA_Replication",
    "GA_SalvageBin", "GA_ShoppingSpree", "GA_Slammin", "GA_SliceOfLife", "GA_SlightlyMagicRoll", "GA_SpeedyDoubleKill",
    "GA_SpreadingRoots", "GA_TacticiansKitchen", "GA_TimeSkip", "GA_TradeSector", "GA_UpwardMobility", "GA_UrfsGrabBag", "GA_Warpath",
    "GA_WeStickTogether", "GA_WorththeWait", "GA_YoungAndWildAndFree",
    // Set 19: their activation acts on the army at the pick (GrantContentToArmy, GrantChampionToArmy, ReforgeItemsInHolder on the
    // army and every ally) and their waits are shop, purchase, star-up, round and planning-phase waits: no fight part. Others
    // only grant (GrantContentToArmy, GrantItem, GrantArmoryFromAsset, GrantDataToRecipient, loot, gold, income, shop reroll
    // cost) on round, phase and rounds-passed waits
    "GA_AimHigh", "GA_ChampionAirdrop", "GA_CheatCode", "GA_DoubleTrouble", "GA_DuoQueue", "GA_GoodFOURtune",
    "GA_GrantBoardOnlyUnit", "GA_PandorasBox_ReforgeItems", "GA_ReunionShow",
    "GA_ArmorStand", "GA_BlindBox", "GA_BundleOShrooms", "GA_CaretakersAlly", "GA_GrantArmoryGoldGenArtifacts",
    "GA_GrantDataTable", "GA_KeepingTempo", "GA_OneTwosThrees", "GA_PyramidScheme", "GA_Royalties", "GA_StarOfTheShow",
    "GA_StatsOnStats", "GA_ThreeStepsAhead", "GA_WorldTour",
    // GA_TheTower_Augment spawns DA_TheTower_TrainingDummy, places it on the board and applies the stage-scaled
    // GE_TheTower_HealthAndScale_C; its round wait acts only when the stage changes. The lightning strike in combat
    // (GA_TheTower_LightningStrike_C) lives on DA_TheTower_TrainingDummy itself, so GA_TheTower_Augment has no fight-time part.
    "GA_TheTower_Augment",
    // unlocks Evelynn at the pick; a fight has nothing of it
    "GA_19_HundredPercentChanceOfSlay_UnlockEvelynn",
    // Strange Duet's reminder, a message on the player's screen when too few units wear the duet (QueueToast); it changes no unit
    // and draws nothing
    "GA_PlayToastIfNotEnoughUnitsWithGE",
];
pub const FIGHT_CLASSES: &[&str] = &[
    "GA_18_FaeTraitAugment", "GA_18_RiftbeastTraitAugment", "GA_18_Sprykin_RideManager", "GA_ArcaneViktory",
    "GA_ClockworkAccelerator", "GA_ComebackStory", "GA_Corrosion", "GA_GlassCannon_Unit", "GA_GroupHug", "GA_HealingOrbs",
    "GA_ItsMeBaby_HexModifier", "GA_KnowYourEnemy", "GA_SoulAwakening", "GA_SpiritOfRedemption",
    // Set 19: effects on units, target effects, damage and combat target waits, effects at a time in the combat phase
    "GA_Annie19_HeroAugment_Manager", "GA_Augment19_Heartsteel_BigSolo", "GA_HeartOfSteel", "GA_MadScience", "GA_Omelas",
    "GA_SubmitToThePit", "GA_TheDrop",
];
pub const BOTH_CLASSES: &[&str] = &[
    "GA_18_FOURcing", "GA_18_ResidualMagic", "GA_18_SolarTraitAugment", "GA_BackupBows", "GA_BaronsLair", "GA_CarveAPath",
    "GA_CookingPot_Targeting", "GA_EarlyLearnings", "GA_ExtraBuckles", "GA_FlowingTears", "GA_GildedSteel", "GA_GoodForSomething",
    "GA_InfinityProtection", "GA_InvestmentStrategy", "GA_LateGameScaling", "GA_MaliciousMonetization", "GA_NoScoutNoPivot",
    "GA_Pilfer", "GA_SoloLeveling", "GA_TraitLadder", "GA_WovenMagic",
];

/// add_augment's parts: Army (the player's army world, at the pick), Fight (a match's fight); `None` is all of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Army,
    Fight,
}

/// "army", "fight" or "both" for an augment's ability class (GA_..._C or its name without _C).
pub fn class_part(cname: &str) -> &'static str {
    let base = cname.strip_suffix("_C").unwrap_or(cname);
    if ARMY_CLASSES.contains(&base) {
        "army"
    } else if BOTH_CLASSES.contains(&base) {
        "both"
    } else {
        "fight"
    }
}

/// Is an augment's ability of this class given in that part (None: in every part).
pub fn runs_in(part: Option<Part>, cname: &str) -> bool {
    match part {
        None => true,
        Some(p) => {
            let got = class_part(cname);
            got == "both" || (got == "army") == (p == Part::Army)
        }
    }
}

/// Is an AugmentEffects entry put on in that part: its first rule TFTAddOwnArmyTargetRule = the army world's.
pub fn effect_in(part: Option<Part>, te: &Value) -> bool {
    let Some(p) = part else { return true };
    let rules = te.get(n!("TargetRules")).items();
    let own = rules.first().and_then(|r| r.as_obj().map(|o| o.cls == n!("TFTAddOwnArmyTargetRule"))).unwrap_or(false);
    own == (p == Part::Army)
}

/// Give the army of `team` on this board an augment; the augment's actor, or None when the data is not there.
pub fn add_augment(w: &World, board: &Rc<Board>, team: i64, name: &Value) -> Option<ObjRef> {
    add_augment_part(w, board, team, name, None)
}

/// add_augment with an optional part filter (in the unified match world, `None` runs all abilities once).
/// The actor is spawned, and its abilities given with it: those with the trigger Ability.Event.Granted start there, when the
/// actor stands in no list yet. Then it joins the army's augments; its ability list is walked in give order and EVERY ability
/// that does not run is tried, whatever its triggers (no fight's walk ever meets an augment: Our Hearts Aligned and Quick Streaks
/// have triggers only a fight sends); and the data's AugmentEffects are registered as target effects (owner the army, source the
/// augment's actor), which look again at each refresh of the army: a unit that comes later takes them, one that goes loses them.
pub fn add_augment_part(w: &World, board: &Rc<Board>, team: i64, name: &Value, part: Option<Part>) -> Option<ObjRef> {
    let data = find_augment(w, name)?;
    let a = ActorN::new(w, n!("TFTAugment"), Name::new(&format!("{}@{}", data.name, team)));
    let e = a.ext_ref().unwrap();
    let x = e.actor().unwrap();
    *x.data.borrow_mut() = Some(data.clone());
    x.team.set(team);
    *x.board.borrow_mut() = Some(Rc::downgrade(board));
    x.coord.set(None);
    x.left.set(true);
    let s = x.asc.clone();
    crate::units::make_sets(w, &s, &data);
    let comp = data.get_n(crate::n!("AbilityComponent"));
    let raw = raw_ability_props(w, &comp);
    for (nm, v) in raw_attributes(&raw) {
        s.init_attr(nm, v, None);
    }
    s.init_attr(n!("Level"), 1.0, None);
    let mut mods = raw_meta_mods(w, &raw);
    mods.extend(data.get_n(crate::n!("CalcComponent")).get(crate::n!("Calculations")).items());
    if !mods.is_empty() {
        apply_standing(w, &s, 1.0, mods);
    }
    crate::carried::give(w, &a, &s);
    w.actors.borrow_mut().push(a.clone());
    for cls in comp.get(crate::n!("Effects")).items() {
        if let Some(c) = cls.class_name() {
            s.apply_to_self(w, c, 1.0, 1, None);
        }
    }
    // (their source object is the ability system's avatar, this actor, as a unit's)
    for ab in crate::data_abilities::of(w, &data).iter().filter(|ab| runs_in(part, ab.class.as_str())) {
        ab.give(w, &s, 1, Some(a.clone()));
    }
    board.augments.borrow_mut().entry(team).or_default().push(Value::Obj(data.clone()));
    board.augment_actors.borrow_mut().entry(team).or_default().push(a.clone());
    start_all(w, &s);
    crate::carried::totals(w, &a, &s);
    let army = army_of(w, &a).map_or(Value::None, Value::Obj);
    for te in data.get_n(crate::n!("AugmentEffects")).items() {
        if effect_in(part, &te) {
            crate::target_effects::register_data(w, &army, &Value::Obj(a.clone()), &te);
        }
    }
    Some(a)
}

/// A granted augment's or charm's abilities, each that does not run tried once in give order, its triggers not asked (over a copy
/// of the list).
pub(crate) fn start_all(w: &World, s: &Rc<AscN>) {
    let given: Vec<Rc<AbilitySpec>> = s.specs.borrow().clone();
    for spec in given.iter().filter(|x| x.active_count.get() == 0) {
        s.try_activate(w, spec, None);
    }
}

pub(crate) fn actors_of(army: &ObjRef) -> Vec<ObjRef> {
    if !is_army(army) {
        return Vec::new();
    }
    let e = army.ext_ref().unwrap();
    let x = e.actor().unwrap();
    match x.board() {
        Some(b) => b.augment_actors.borrow().get(&x.team.get()).cloned().unwrap_or_default(),
        None => Vec::new(),
    }
}

/// The army whose augments a script asks for; one that has ended, or is back in the pool, has none.
pub(crate) fn army_v(w: &World, v: &Value) -> Option<ObjRef> {
    army_of(w, v.as_obj()?).filter(crate::army_filters::lives)
}

/// The augment prop's two places on each arena (HomeAugmentPropStart and AwayAugmentPropStart of TFTArena): arena N, which stands
/// at (40000 N, 0, 0), has them at (40000 N + 86.420314, -782.117771, 0) and (40000 N - 36.420314, 782.117771, 0).
const PROP_HOME: (f64, f64) = (86.420314, -782.117771);
const PROP_AWAY: (f64, f64) = (-36.420314, 782.117771);

/// Where an army's augment prop stands, in the engine's frame. The prop's place follows the army's deployment: when the prop is
/// made, and again whenever the army is deployed, it is put at the deployed player's arena, at HomeAugmentPropStart or, when that
/// player is not the army's own, at AwayAugmentPropStart.
/// Home as TFTArmy::GetDeployedBench takes it here (natives_board.rs): an army with no board, or team 0 of a board.
pub fn prop_place(w: &World, board: Option<&Rc<Board>>, home: bool) -> (f64, f64) {
    let (dx, dy) = if home { PROP_HOME } else { PROP_AWAY };
    let arena = board.map_or(w.grid.arena.get(), |b| b.arena.get());
    let n = arena.max(1);
    let world = (40000.0 * n as f64 + dx, dy);
    if arena >= 1 && w.grid.world_frame.get() {
        return world;
    }
    // the board's own frame (board.rs position_for): hex (0, 0) at (0, 0), so the place less the arena's hex (0, 0)
    let o = w.grid.arena_slots.get(n - 1).and_then(|l| l.first().copied()).unwrap_or((40000.0 * n as f64 - 622.4355225826133, -578.9847415288032));
    (world.0 - o.0, world.1 - o.1)
}

fn prop_home(army: &ObjRef) -> bool {
    let x = army.ext_ref().unwrap();
    let a = x.actor().unwrap();
    a.board().is_none() || a.team.get() == 0
}

/// The army has come onto a board after its prop was made: the prop stands there with it.
pub(crate) fn prop_stands(w: &World, army: &ObjRef) {
    let Some(p) = prop_of(w, &Value::Obj(army.clone())) else { return };
    let e = p.ext_ref().unwrap();
    let a = e.actor().unwrap();
    *a.board.borrow_mut() = army.ext_ref().unwrap().actor().unwrap().board.borrow().clone();
    a.pos.set(prop_place(w, a.board().as_ref(), prop_home(army)));
}

/// The army's augment prop, made with the army (TFTAugmentSubsystem::OnArmyCreated): an actor of the prop data's class
/// (DA_Augment_Prop, named by BP_Config_Augment19's AugmentProp: BP_AugmentProp_C, a TFTCharacter), put in the army off its grid
/// (location 4, OffGrid) and placed (prop_place). A cloned army gets its own the same way. The prop's data gives it
/// GE_DoesNotBlockCombatResolution_C, GE_HideHealthBar_C and GE_DoesNotReinforce_C. An army's off-grid actors enter its fights'
/// actor lists (joins_off_grid), so the prop does too; a tactician is in no fight list.
/// An army without a player gets no prop: the army of a monster round has none, so no flight meets one there. A ghost army has no
/// player either, but it is a clone and gets its prop as one. The tag Augment.Disable on the army would stop it; only one round
/// modifier (TFTDisableAugmentsRoundModifier) gives that, and Set 19's data has no object of it.
/// The prop is also one of the army's actors (OffGrid); the engine's army lists leave it out, since no script that walks an
/// army's actors asks anything a prop could answer. A fight set up from a case holds the case's props in its list
/// (recorded_prop): a side's army takes its side's here, and a side the case lists none for (a minions' army) has none.
pub fn make_prop(w: &World, army: &ObjRef) -> Option<ObjRef> {
    if !is_army(army) {
        return None;
    }
    let data = w.image.object(Name::new("/Set_Shared/Augments/DA_Augment_Prop.DA_Augment_Prop"))?;
    let (team, board, army_key) = {
        let x = army.ext_ref().unwrap();
        let a = x.actor().unwrap();
        let fields = (a.team.get(), a.board.borrow().clone(), a.key);
        fields
    };
    let recorded = w.part::<RecordedProps>("recorded props");
    if let Some(bd) = board.as_ref().and_then(|b| b.upgrade()).filter(|_| recorded.active.get()) {
        let mine: Vec<(ObjRef, bool)> = recorded
            .list
            .borrow()
            .iter()
            .filter(|(t, p, _)| *t == team && !p.props().contains_key(&n!("@army")) && actor_ext(p).and_then(|e| e.actor().unwrap().board()).is_some_and(|b| Rc::ptr_eq(&b, &bd)))
            .map(|(_, p, main)| (p.clone(), *main))
            .collect();
        for (p, main) in &mine {
            p.set(n!("@army"), Value::Obj(army.clone()));
            if *main {
                army.set(n!("@augment_prop"), Value::Obj(p.clone()));
            }
        }
        return mine.into_iter().find(|x| x.1).map(|x| x.0);
    }
    if board.as_ref().and_then(|b| b.upgrade()).is_some_and(|b| b.neutral.borrow().contains(&team)) {
        return None;
    }
    // a key per army (the engine keys places, events and the timeline passes by actor key, and a team's armies share the army's
    // key: two boards, a match's planning armies, a clone army): the army's key and the count of props made in this world, made
    // up as a spawned actor's is when none is given (natives_more spawn: "#"). No handle is drawn, so the other handles do not
    // shift.
    let made = w.part::<PropsMade>("props made");
    made.0.set(made.0.get() + 1);
    let key = format!("BP_AugmentProp_C#{}#{}", army_key.as_str(), made.0.get());
    let (obj, a) = ActorN::make(w, n!("BP_AugmentProp_C"), Name::new(&key));
    a.team.set(team);
    *a.board.borrow_mut() = board;
    a.left.set(true);
    a.coord.set(None);
    *a.data.borrow_mut() = Some(data.clone());
    a.pos.set(prop_place(w, a.board().as_ref(), prop_home(army)));
    let s = a.asc.clone();
    obj.set_ext(Rc::new(a));
    obj.set(n!("@army"), Value::Obj(army.clone()));
    w.actors.borrow_mut().push(obj.clone());
    made.1.borrow_mut().push(obj.clone());
    for cls in data.get_n(n!("AbilityComponent")).get(n!("Effects")).items() {
        if let Some(c) = cls.class_name() {
            s.apply_to_self(w, c, 1.0, 1, None);
        }
    }
    army.set(n!("@augment_prop"), Value::Obj(obj.clone()));
    Some(obj)
}

/// The count of augment props made in a world (make_prop's keys).
#[derive(Default)]
pub struct PropsMade(pub std::cell::Cell<u64>, std::cell::RefCell<Vec<ObjRef>>);

/// The props standing at a board, by the armies deployed there, each with its place (those of a fight set up from a case stand in
/// the board's own list: recorded_prop).
pub fn board_props(w: &World, board: &Rc<Board>) -> Vec<((f64, f64), ObjRef)> {
    let made = w.part::<PropsMade>("props made");
    let props = made.1.borrow();
    let at = |p: &ObjRef| {
        let army = p.props().get(&n!("@army")).and_then(|v| v.as_obj().cloned())?;
        army.ext_ref()?.actor()?.board().filter(|b| Rc::ptr_eq(b, board))?;
        if case_off_grid(p) {
            return None; // (in the fight's own list: joins_off_grid)
        }
        Some((prop_place(w, Some(board), prop_home(&army)), p.clone()))
    };
    props.iter().filter_map(at).collect()
}

/// The augment props of a fight set up from a case (its "props"; fight_play makes them before the board): (team, prop, whether it
/// is its army's own). `active`: the case lists its board's props, so each side's army takes its side's (make_prop) and a side
/// with none has none.
#[derive(Default)]
pub struct RecordedProps {
    pub active: std::cell::Cell<bool>,
    pub list: RefCell<Vec<(i64, ObjRef, bool)>>,
}

/// An augment prop (BP_AugmentProp_C): no unit.
pub fn is_prop(o: &ObjRef) -> bool {
    o.cls == n!("BP_AugmentProp_C")
}

/// An actor a fight set up from a case holds in its list at the army's location 4 (OffGrid): an augment prop (recorded_prop) or a
/// script's off-grid actor (join_recorded_off_grid: Ionic Spark's fans).
pub fn case_off_grid(o: &ObjRef) -> bool {
    o.props().get(&n!("@case_off_grid")).is_some_and(|v| v.truthy())
}

/// An actor whose army has it at location 4 (OffGrid), from its case or put there in the fight (ride.rs put_off_grid): what walks
/// the army's Board entries passes it by (natives_board army_units, GetBoardActors; natives_more GetBoardCount,
/// HasActorDataOnBoard, army_level). Teemo's clone of a dead Kennen gets neither Arcanist's nor Frontman's effect for all allies,
/// the dead ones too; Pentakill's ghouls, on a hex, get them.
pub fn at_off_grid(o: &ObjRef) -> bool {
    case_off_grid(o) || o.props().get(&n!("@off_grid")).is_some_and(|v| v.truthy())
}

/// A fight case's off-grid actors with a unit row (its "off_grid": Ionic Spark's fans), by key: (team, the key of the next case
/// unit after it in the case's list). The scripts make them in the fight's setup (GA_IonicSpark19_FansManager_C::SpawnFanGroup:
/// SpawnActorFromData, then TFTArmy::AddActor(Location 4)); fight_play gives the spawns the case's keys (World::spawn_keys, by
/// data in the case's order) and AddActor puts each in the fight's list (join_recorded_off_grid).
#[derive(Default)]
pub struct RecordedOffGrid(pub RefCell<crate::fx::IndexMap<Name, (i64, Option<Name>)>>);

/// TFTArmy::AddActor(actor, Location 4) in a fight set up from a case: an actor the case lists in the fight at OffGrid joins the
/// fight's list there, before the unit the case lists after it. Every location-4 entry of an army enters its fight; in a match
/// the fans are in the army from an earlier planning, so they are in the list when the fight begins, while a fight that stands
/// alone makes them in its setup. Tags: Combat.InCombat and Army.Location.OffGrid with Animation.Group.Location.OffGrid (units.rs
/// set_army_location). A fan's GA_Role_Tank_ManaGain_C starts in the fight's walk, its GA_Celebration at the end; it is
/// untargetable, invulnerable and out of the end check by its data's tags, holds no hex and no trait.
pub fn join_recorded_off_grid(w: &World, board: Option<Rc<Board>>, u: &ObjRef) {
    let Some(board) = board else { return };
    let Some(e) = actor_ext(u) else { return };
    let a = e.actor().unwrap();
    let wanted = w.part::<RecordedOffGrid>("recorded off grid").0.borrow().get(&a.key).cloned();
    let Some((team, before)) = wanted else { return };
    if a.team.get() != team || a.destroyed.get() || board.all_units().iter().any(|v| Rc::ptr_eq(v, u)) {
        return;
    }
    a.left.set(false);
    {
        let mut list = board.units.borrow_mut();
        let at = before.and_then(|b| list.iter().position(|v| actor_ext(v).is_some_and(|x| x.actor().unwrap().key == b)));
        match at {
            Some(i) => list.insert(i, u.clone()),
            None => list.push(u.clone()),
        }
        for (i, v) in list.iter().enumerate() {
            if let Some(x) = actor_ext(v) {
                x.actor().unwrap().list_index.set(i);
            }
        }
    }
    board.joins(w, u); // as ride.rs put_off_grid
    u.set(n!("@case_off_grid"), Value::Bool(true));
    crate::units::set_army_location(w, u, crate::natives_board::OFF_GRID);
}

/// An entry of the army at location 4 as its army joins a fight: it enters the fight's list where the army's list has it, on no
/// hex (Ionic Spark's fans, a unit the full bench let go, the augment prop). One that holds
/// Army.Actor.SkipOffGridCombatRegistration (a grant's star-up that failed) stays out: false.
pub fn joins_off_grid(w: &World, u: &ObjRef, team: i64) -> bool {
    let Some(e) = actor_ext(u) else { return false };
    let a = e.actor().unwrap();
    if a.destroyed.get() || a.asc.tags.has(n!("Army.Actor.SkipOffGridCombatRegistration")) {
        return false;
    }
    a.team.set(team);
    a.left.set(false);
    a.set_coord(w, None);
    a.shown.set(None);
    if is_prop(u) {
        a.pos.set(prop_place(w, None, team == 0)); // (the arena its army is deployed to: the grid stands there now)
    }
    u.set(n!("@off_grid"), Value::Bool(true));
    u.set(n!("@case_off_grid"), Value::Bool(true));
    crate::units::set_army_location(w, u, crate::natives_board::OFF_GRID);
    true
}

/// It is out of the fight again, off its army's grid as before.
pub fn leaves_off_grid(u: &ObjRef, home: Option<&Rc<Board>>) {
    let Some(e) = actor_ext(u) else { return };
    let a = e.actor().unwrap();
    a.team.set(0);
    a.left.set(true);
    *a.board.borrow_mut() = home.map(Rc::downgrade);
    u.props_mut().shift_remove(&n!("@case_off_grid"));
    if is_prop(u) {
        u.props_mut().shift_remove(&n!("@off_grid"));
    }
}

/// An augment prop given by a fight case, as the fight's list holds it (the case's "props": its key, team and place in the list;
/// fight_play puts it in the board's list there). It is in the fight's list off the grid, as ride.rs's riders are: no hex (no
/// grid occupant: TFTAddAllEnemies / TFTAddAllAllies take the grid's occupants and never see it), home slot 0, OffGrid
/// (TFTArmySubsystem::IsActorOffGrid true). It holds no ability, so the fight's walk starts nothing on it; its
/// Combat.DoesNotBlockCombatResolution keeps it out of the end check; it is never a target. A flight meets it like any actor
/// (natives_tft.rs collides); none of the scripts' OnOverlap handlers acts on it (each asks a target rule, an enemy test or a tag
/// first).
/// Its tags: Combat.InCombat from the fight's start and the pair Army.Location.OffGrid, Animation.Group.Location.OffGrid, as for
/// every location-4 actor. Place: the deployed army's prop start (prop_place: team 0 home, team 1 away).
pub fn recorded_prop(w: &World, key: &str, team: i64, main: bool) -> Option<ObjRef> {
    let data = w.image.object(Name::new("/Set_Shared/Augments/DA_Augment_Prop.DA_Augment_Prop"))?;
    let (obj, a) = ActorN::make(w, n!("BP_AugmentProp_C"), Name::new(key));
    a.team.set(team);
    a.left.set(false);
    a.coord.set(None);
    a.home_slot.set(0); // a new army entry's slot is 0
    *a.data.borrow_mut() = Some(data.clone());
    a.pos.set(prop_place(w, None, team == 0));
    let s = a.asc.clone();
    obj.set_ext(Rc::new(a));
    obj.set(n!("@off_grid"), Value::Bool(true));
    obj.set(n!("@case_off_grid"), Value::Bool(true));
    w.actors.borrow_mut().push(obj.clone());
    for cls in data.get_n(n!("AbilityComponent")).get(n!("Effects")).items() {
        if let Some(c) = cls.class_name() {
            s.apply_to_self(w, c, 1.0, 1, None);
        }
    }
    crate::units::set_army_location(w, &obj, crate::natives_board::OFF_GRID);
    if !s.tags.has_exact(n!("Combat.InCombat")) {
        s.tags.add1(w, n!("Combat.InCombat"));
    }
    let rp = w.part::<RecordedProps>("recorded props");
    rp.active.set(true);
    rp.list.borrow_mut().push((team, obj.clone(), main));
    Some(obj)
}

/// The prop the augment subsystem keeps for the army (None for anything else), standing where the army is deployed.
pub fn prop_of(w: &World, army: &Value) -> Option<ObjRef> {
    let ar = army.as_obj().filter(|o| crate::army_filters::lives(o))?;
    let Some(Value::Obj(p)) = ar.props().get(&n!("@augment_prop")).cloned() else { return None };
    if let Some(e) = actor_ext(&p) {
        let a = e.actor().unwrap();
        let board = ar.ext_ref().unwrap().actor().unwrap().board();
        a.pos.set(prop_place(w, board.as_ref(), prop_home(ar)));
    }
    Some(p)
}

pub fn register(w: &mut World) {
    // The prop of the first entry whose army is the argument; none, or an army that has ended: null. Callers:
    // GA_Nunu19_Passive_C::IsActorEnemy (an overlap with the prop is no enemy), GA_KDA19_StarPower_C and
    // GA_Classical19_CombatAugment_C (CD_LootMissile flies from the prop to the granted actor), GA_Dummify_C, GA_Cloning_C,
    // GA_TheTower_Augment_C, GA_GrantDataToBench_C and more loot places.
    reg(w, &["TFTAugmentSubsystem::GetAugmentPropForArmy"], |w, _, a| prop_of(w, &arg(a, 0)).map(Value::Obj).unwrap_or(Value::None));
    // The place of the army's prop when it is valid, not pooled and has a root component; otherwise the zero vector. The place
    // coins and orbs fly from (E_LocationToSpawnLootFrom 1).
    reg(w, &["TFTAugmentSubsystem::GetAugmentPropLocationForArmy"], |w, _, a| match prop_of(w, &arg(a, 0)).filter(|p| crate::natives_gaps::alive_actor(p) && !crate::natives_more::pooled(p)) {
        Some(p) => {
            let at = actor_ext(&p).unwrap().actor().unwrap().pos.get();
            vec3(at.0, at.1, 0.0)
        }
        None => vec3(0.0, 0.0, 0.0),
    });
    reg(w, &["TFTAugment::GetAugmentData"], |_, c, _| {
        c.obj.as_ref().and_then(actor_ext).and_then(|e| e.actor().unwrap().data.borrow().clone()).map(Value::Obj).unwrap_or(Value::None)
    });
    reg(w, &["TFTAugmentSubsystem::GetAugmentsForArmy"], |w, _, a| match army_v(w, &arg(a, 0)) {
        Some(ar) => Value::new_list(actors_of(&ar).into_iter().map(Value::Obj).collect()),
        None => Value::new_list(Vec::new()),
    });
    reg(w, &["TFTAugmentSubsystem::GetAugmentActorForArmyFromData"], |w, _, a| {
        let d = arg(a, 1);
        let Some(ar) = army_v(w, &arg(a, 0)) else { return Value::None };
        actors_of(&ar)
            .into_iter()
            .find(|x| {
                let dd = x.ext_ref().and_then(|e| e.actor().unwrap().data.borrow().clone());
                match (&dd, &d) {
                    (Some(p), Value::Obj(q)) => Rc::ptr_eq(p, q),
                    (None, Value::None) => true,
                    _ => false,
                }
            })
            .map(Value::Obj)
            .unwrap_or(Value::None)
    });
}
