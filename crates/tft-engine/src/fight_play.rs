//! One fight played from its description (the "case", a JSON value): both boards are built as the case has them at the
//! fight's start, then the fight runs frame by frame.

use std::rc::Rc;

use serde_json::{json, Value as J};
use tft_rng::PyRandom;

use crate::asc::{asc_of, fd, periodic, set_period_timer, Eff};
use crate::image::Image;
use crate::n;
use crate::told_order::{crossed, orders, turns, Mover, Row, ToldOrder, Turn, WaitsTold};
use crate::units::{carry_tags, enter_combat, find_data, make_unit, set_recorded};
use crate::value::{Name, ObjRef, Value};
use crate::world::{Board, World};

/// A case built and ready to run: the world, the board, every unit with its entry of the case.
pub struct Fight {
    pub w: Rc<World>,
    pub board: Rc<Board>,
    pub units: Vec<(ObjRef, J)>,
}

/// Set in a world built from a case (setup): what the case already shows rolled (the items Thief's Gloves and its kind
/// picked) is not rolled again (natives_more.rs GetRecommendedItems).
#[derive(Default)]
pub struct FromRecord(pub std::cell::Cell<bool>);

/// A remade planning effect's replacement heard in the fight, after its start's work (`build`): decided at the frame's
/// end (settle_remade). It holds the unit's system, the remade copy, the engine's own instance, its class, and the
/// unit's list of remade copies still to replace.
type RemadeLeft = Rc<std::cell::RefCell<Vec<(Name, i64)>>>;
#[derive(Default)]
pub struct RemadePending(std::cell::RefCell<Vec<(std::rc::Weak<crate::asc::AscN>, i64, i64, Name, RemadeLeft)>>);

/// Settles this frame's replacements of remade copies (run calls it after every frame): an engine instance still on
/// takes its remade copy's place (the copy comes off). One already off again (a passing instance: Bramble Vest's
/// GE_BrambleVestRadiant_IncomingAttackDurability_C lasts for one hit only) leaves the copy on, and the copy waits for
/// the next instance of its class.
pub fn settle_remade(w: &World) {
    let list = std::mem::take(&mut *w.part::<RemadePending>("remade pending").0.borrow_mut());
    for (s, ours, theirs, cls, left) in list {
        let Some(s) = s.upgrade() else { continue };
        let on = |h: i64| s.effects.borrow().get(&h).is_some_and(|e| !e.removed.get());
        if on(theirs) {
            note(w, || format!("DEDUPE {} {cls}: the engine's own takes the place of the remade one, at {:.3}", s.owner_key(), w.now.get()));
            s.remove_effect(w, ours, 0);
        } else if on(ours) {
            if std::env::var("FE_REMADE").is_ok() {
                eprintln!("KEPT {} at {:.3}: the engine's {} went in its own frame; remade {} stays", cls, w.now.get(), theirs, ours);
            }
            left.borrow_mut().push((cls, ours));
        }
    }
}

/// The case built, with its given draws loaded first: start-of-combat activations draw in the fight's start frame, so
/// every draw this setup makes takes the given one of its owner. Loaded after the setup, a setup draw would leave the
/// given one for the owner's next call, and every later draw of that owner would be one behind. TFT_SETUP_DRAWS=late
/// loads them after the setup.
pub fn setup(image: &Rc<Image>, sc: &J, seed: u64) -> Fight {
    let late = std::env::var("TFT_SETUP_DRAWS").is_ok_and(|v| v == "late");
    build(image, sc, seed, !late)
}

/// The case built with the seed's own draws: none of the given draws are used.
pub fn setup_own_draws(image: &Rc<Image>, sc: &J, seed: u64) -> Fight {
    build(image, sc, seed, false)
}

/// An effect only a trait's prismatic tier makes, and that trait: a unit of a side holding it at the fight's start
/// shows that the side's army owns the trait's prismatic quest (`build`). K/DA's alone: its tier asks for the quest to
/// be owned (DF_PrismaticQuest_TraitPrismaticQuestObtained_C); the other four quest traits ask for it completed, which
/// their given Level shows (traits.rs recorded_level).
pub const PRISMATIC_SIGNS: [(&str, &str); 1] = [("GE_KDA19_4StarLevelUp_C", "DA_KDA19")];

fn build(image: &Rc<Image>, sc: &J, seed: u64, record_draws: bool) -> Fight {
    let w = World::new(image.clone(), Box::new(PyRandom::new(seed as u128)), false);
    // the match's Ocean Song pair, drawn at the match's start and given by the case ("ocean_song_variation"). None: no
    // side stood at 3, so nothing of the pair is in the fight
    let collab: Vec<&str> = sc["collab_champions"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
    let rows = crate::traits::set_record_variation(&w, sc["ocean_song_variation"].as_str(), &collab);
    if !collab.is_empty() && !rows.iter().any(|x| x.as_str().starts_with("DA_Collab")) {
        note(&w, || format!("COLLAB: no one group of the match's table holds {}: its champions have no Collab here", collab.join(", ")));
    }
    if record_draws {
        load_record_draws(&w, sc);
    }
    // The clocks at the case's own values ("clock": the board's start in the world's time, the timer manager's clock
    // then). The world clock is narrowed to a float in places (effect durations), so its magnitude matters; and the
    // timelines' stop test (stop time > 0) would miss a stop at time 0.
    // The setup's board.begin runs the arrival phase first (Board::arrive: round(arrival_length x 30) frames of 1/30
    // s), so the clocks start that much earlier and the fight begins at the given start.
    {
        let step = 1.0 / 30.0;
        let frames = crate::py_round(w.arrival_length / step) as i64;
        let (mut world_pre, mut timer_pre) = (0.0f64, 0.0f64);
        for _ in 0..frames {
            world_pre += step;
            timer_pre += step as f32 as f64;
        }
        if let Some(t) = sc["clock"]["world"].as_f64() {
            w.now.set(t - world_pre);
            w.phase_start.set(t - world_pre);
        }
        if let Some(t) = sc["clock"]["timer"].as_f64() {
            w.timer_clock.set(t - timer_pre);
        }
        w.recorded_start.set((sc["clock"]["world"].as_f64(), sc["clock"]["timer"].as_f64()));
        // the arrival's end as the case gives it (start state for the arrival: World::set_phase)
        w.recorded_arrival_end.set(sc["clock"]["arrival_end"].as_f64());
    }
    w.replay_setup.set(true);
    w.tie_salt.set(seed);
    // FE_LOG=TEXT[,TEXT...]: the world's events that hold one of the texts, from the setup on (stderr)
    if let Ok(pat) = std::env::var("FE_LOG") {
        *w.log.borrow_mut() = Some(Box::new(move |v: serde_json::Value| {
            let s = v.to_string();
            if pat.split(',').any(|p| s.contains(p)) {
                eprintln!("LOG {s}");
            }
        }));
    }
    w.part::<FromRecord>("from record").0.set(true);
    // the case's arena: a board named "... TFTPlayerState_N@..." stands on arena N (board.rs arena_slots)
    if crate::env_once!("FC_TREE").is_some() {
        eprintln!("TREE {:?} fight {}", std::thread::current().id(), sc["id"].as_str().unwrap_or(""));
    }
    if let Some(n) = sc["id"].as_str().and_then(|s| s.split("TFTPlayerState_").nth(1)).and_then(|s| s.split('@').next()).and_then(|s| s.parse::<usize>().ok()) {
        w.grid.arena.set(n);
        // the arenas stand at their places in the world (board.rs world_frame)
        w.grid.world_frame.set(true);
    }
    w.stage.set(sc["stage"].as_i64().unwrap_or(2));
    w.round.set(sc["round"].as_i64().unwrap_or(1));
    // the round's place in the match's own list, and its data
    if let Some(i) = sc["round_row"][0].as_i64() {
        w.part::<crate::tables::RoundIndex>("round index").0.set(Some(i));
        w.part::<crate::natives_gas::RoundData>("round data").0.set(sc["round_row"][1].as_str().map(Name::new));
    }
    let neutral: Vec<i64> = sc["neutral"].as_array().map(|a| a.iter().filter_map(|x| x.as_i64()).collect()).unwrap_or_default();
    w.part::<crate::natives_gas::Pvp>("pvp").0.set(Some(neutral.is_empty()));
    // each side's shop as the fight began ("shops"): a read-only shop for the side's team, in place before the units
    // are made (their abilities read it at their grant: GA_TwistedFate19_Passive's StoreShop)
    for (team, list) in sc["shops"].as_object().into_iter().flatten() {
        let Ok(t) = team.parse::<i64>() else { continue };
        let datas: Vec<Option<ObjRef>> = list.as_array().into_iter().flatten().map(|d| d.as_str().and_then(|n| find_data(&w, n))).collect();
        let shop: Rc<dyn crate::natives_shop::ShopBridge> = Rc::new(crate::natives_shop::FixedShop { datas });
        w.part::<crate::natives_shop::ShopPart>("shop").by_team.borrow_mut().insert(t, shop);
    }
    let mut units = Vec::new();
    for u in sc["units"].as_array().unwrap() {
        let name = u["data"].as_str().unwrap();
        if find_data(&w, name).is_none() {
            continue;
        }
        let hex = (u["hex"][0].as_i64().unwrap() as i32, u["hex"][1].as_i64().unwrap() as i32);
        let a = make_unit(&w, name, u["team"].as_i64().unwrap(), hex, u["star"].as_i64().unwrap_or(1), u["key"].as_str(), u["home_slot"].as_i64().or(Some(0)), u["actor_id"].as_i64().unwrap_or(0));
        if let Some(i) = u["army_index"].as_i64() {
            a.set(Name::new("@army_index"), Value::Int(i));
        }
        if let Some(f) = u["fielded"].as_f64() {
            a.set(Name::new("@fielded"), Value::Float(f));
        }
        faced(&w, &a, &u);
        let mut held: Vec<String> = Vec::new();
        for item in u["items"].as_array().cloned().unwrap_or_default() {
            if let Some(s) = item.as_str().filter(|s| !s.is_empty()) {
                crate::items::equip(&w, &a, &Value::Str(Name::new(s)));
                held.push(s.to_string());
            }
        }
        // Items the case shows by their effects at the fight's start and does not list (Thief's Gloves rolled again
        // late in the planning). An item's own numbers effect, GE_<X>_Stats_C or GE_<X>_Base_C, listed in the item
        // DA_<X>'s ItemEffectsComponent, stands for the item; unless the unit holds it (or its Radiant), it is
        // equipped.
        for k in u["state"]["fx"].as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
            let Some(base) = k.strip_prefix("GE_").and_then(|r| r.strip_suffix("_Stats_C").or_else(|| r.strip_suffix("_Base_C"))).filter(|b| !b.is_empty() && !b.contains('_')) else { continue };
            let cand = format!("DA_{base}");
            // a Radiant one (DA_<X>Radiant) may make the plain item's effect
            if held.iter().any(|h| h.starts_with(&cand)) {
                continue;
            }
            let Some(data) = crate::items::find_item(&w, &Value::Str(Name::new(&cand))) else { continue };
            if !data.get_n(crate::n!("ItemEffectsComponent")).get(crate::n!("ItemEffects")).items().iter().any(|e| e.get(crate::n!("Effect")).class_name().is_some_and(|n| n.as_str() == k)) {
                continue;
            }
            if std::env::var("FE_REMADE").is_ok() {
                eprintln!("ITEM {} on {} from {k}", cand, u["data"]);
            }
            crate::items::equip(&w, &a, &Value::Str(Name::new(&cand)));
            held.push(cand);
        }
        units.push((a, u.clone()));
    }
    let mut objs: Vec<_> = units.iter().map(|(a, _)| a.clone()).collect();
    // the fight list's augment props ("props"; augments.rs recorded_prop): each stands in the list before the unit the
    // case names after it. Each side's army takes its side's when it is made (augments.rs make_prop); a side the case
    // lists none for has none
    // the fight list's other off-grid actors ("off_grid": Ionic Spark's fans): the scripts make them in the setup. They
    // take the given keys by data in the given order, side 0's first (traits.rs setup_traits sets the sides up in that
    // order), and join the list where the case has them (augments.rs join_recorded_off_grid). World::spawn_keys is
    // cleared by use_record_spawns after the setup. Those of a ghost army that are clones ("clone") came with the army
    // and are made below: no script makes them.
    if let Some(list) = sc["off_grid"].as_array() {
        let part = w.part::<crate::augments::RecordedOffGrid>("recorded off grid");
        let mut keys = w.spawn_keys.borrow_mut();
        for side in [0i64, 1] {
            for e in list.iter().filter(|e| e["team"].as_i64() == Some(side)) {
                let (Some(k), Some(d)) = (e["key"].as_str(), e["data"].as_str()) else { continue };
                keys.push((Name::new(d), Name::new(k), false));
                part.0.borrow_mut().insert(Name::new(k), (side, e["before"].as_str().map(Name::new)));
            }
        }
        // (the clones' keys are no script's to take)
        keys.retain(|(_, k, _)| !list.iter().any(|e| e["clone"] == true && e["key"].as_str() == Some(k.as_str())));
    }
    // the fight list's trait props ("trait_props": True Damage's prop): the trait setup makes them
    // (natives_more::spawn), side 0 first; each takes the given key by data, as the off-grid actors above
    if let Some(list) = sc["trait_props"].as_array() {
        let mut keys = w.spawn_keys.borrow_mut();
        for side in [0i64, 1] {
            for e in list.iter().filter(|e| e["team"].as_i64() == Some(side)) {
                if let (Some(k), Some(d)) = (e["key"].as_str(), e["data"].as_str()) {
                    keys.push((Name::new(d), Name::new(k), false));
                }
            }
        }
    }
    if let Some(props) = sc["props"].as_array() {
        w.part::<crate::augments::RecordedProps>("recorded props").active.set(true);
        for p in props {
            let (Some(key), Some(team)) = (p["key"].as_str(), p["team"].as_i64()) else { continue };
            let Some(prop) = crate::augments::recorded_prop(&w, key, team, p["main"].as_bool().unwrap_or(true)) else { continue };
            let at = p["before"].as_str().and_then(|b| objs.iter().position(|o| crate::asc::actor_ext(o).is_some_and(|e| e.actor().unwrap().key.as_str() == b)));
            match at {
                Some(i) => objs.insert(i, prop),
                None => objs.push(prop),
            }
        }
    }
    let board = Board::new(&w, &objs, false);
    board.neutral.borrow_mut().extend(neutral.iter().copied());
    // each army's Level, before anything counts with it: without it the army's level would be the number of its board
    // units, props such as the Infernal Idol and the instruments among them
    for (team, l) in sc["army_level"].as_object().into_iter().flatten() {
        let (Ok(t), Some(l)) = (team.parse::<i64>(), l.as_f64()) else { continue };
        let Some(first) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(t)).map(|x| x.0.clone()) else { continue };
        if let Some(s) = crate::natives_board::army_of(&w, &first).and_then(|a| asc_of(&a)) {
            s.init_attr(n!("Level"), l, None);
        }
    }
    // its greatest team size
    for (team, l) in sc["army_places"].as_object().into_iter().flatten() {
        let (Ok(t), Some(most)) = (team.parse::<i64>(), l.as_f64()) else { continue };
        let Some(first) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(t)).map(|x| x.0.clone()) else { continue };
        if let Some(a) = crate::natives_board::army_of(&w, &first) {
            a.set(crate::natives_more::most_places(), Value::Int(most as i64));
        }
    }
    // and its Gold, maximum health and health, which the units' numbers are made of: the Gambler's Blade gives 1 %
    // attack speed for each gold, 30 at most, and Comeback Story gives attack speed and health for the health the army
    // misses. An ability counts with the health it was last told, so the value it holds goes before the army's own
    let heard = |team: &str, var: &str| {
        let rows = sc["carried"]["abilities"].as_array()?.iter().filter(|x| x[0].as_str().and_then(|h| h.rsplit_once('@')).is_some_and(|h| h.1 == team));
        rows.filter_map(|x| x[2][var].as_f64()).next()
    };
    let told = [("army_gold", "Gold", ""), ("army_health_max", "HealthMax", "Max_Army_HP"), ("army_health", "Health", "Current_Army_HP")];
    // (its experience, for a level won in the fight's last frame: natives_results.rs fight_result)
    for (key, attr, var) in told.into_iter().chain([("army_exp", "Exp", ""), ("army_exp_needed", "ExpPerLevel", "")]) {
        for (team, g) in sc[key].as_object().into_iter().flatten() {
            let (Ok(t), Some(g)) = (team.parse::<i64>(), heard(team, var).or(g.as_f64())) else { continue };
            let Some(first) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(t)).map(|x| x.0.clone()) else { continue };
            if let Some(s) = crate::natives_board::army_of(&w, &first).and_then(|a| asc_of(&a)) {
                s.init_attr(Name::new(attr), g, None);
            }
        }
    }
    for s in units.iter().filter_map(|(a, _)| asc_of(a)) {
        crate::asc::take_missed_captures(&w, &s);
    }
    // the benched units ("bench": [slot, actor name, data, star, team, x, y]) on their slots of the fight's arena: the
    // home bench (team 0) and the away bench (team 1) (natives_board)
    // FC_BENCH (stderr, a diagnostic): the case's benched units
    if std::env::var_os("FC_BENCH").is_some() {
        eprintln!("BENCH {} {} pooled {}", sc["id"].as_str().unwrap_or(""), sc["bench"], sc["pooled"]);
    }
    for b in sc["bench"].as_array().into_iter().flatten() {
        let (Some(slot), Some(key), Some(team)) = (b[0].as_i64(), b[1].as_str(), b[4].as_i64()) else { continue };
        let u = crate::natives_board::bench_actor(&w, &board, key, b[2].as_str().unwrap_or(""), b[3].as_i64().unwrap_or(1), team, slot as i32);
        let e = u.ext_ref().unwrap();
        let a = e.actor().unwrap();
        // (where the case has it when that is another place: whole units, another arena skin)
        if let (Some(x), Some(y)) = (b[5].as_f64(), b[6].as_f64()) {
            let p = a.pos.get();
            if (p.0 - x).abs() > 1.0 || (p.1 - y).abs() > 1.0 {
                a.pos.set((x, y));
            }
        }
    }
    // (The pooled characters of the arena, "pooled", are not put in: a sold or fallen unit's actor stays where it last
    // stood, but its collision is off, so no flight begins or ends an overlap with it.)
    if let Some(t) = sc["traits"].as_object() {
        let mut m = w.part::<crate::traits::TraitNumbers>("trait numbers").0.borrow_mut().clone();
        for (team, v) in t {
            m.insert(team.parse().unwrap_or(0), v.clone());
        }
        *w.part::<crate::traits::TraitNumbers>("trait numbers").0.borrow_mut() = m;
    }
    // the Riftbeast alpha: the beast that carries the selected mark at the start holds the trait's selector
    {
        let holders = w.part::<crate::items::ItemHolders>("item holders");
        for (a, u) in &units {
            let marked = u["state"]["fx"].as_object().map_or(false, |fx| {
                fx.keys().any(|k| k.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches('_') == "GE_Riftbeast18_GrantSelectedTag_C" || k == "GE_Riftbeast18_GrantSelectedTag_C")
            });
            if marked {
                let team = u["team"].as_i64().unwrap_or(0);
                for name in ["DA_Riftbeast18_Selector", "DA_Riftbeast18_Selector_TwoAlphaAugment"] {
                    holders.0.borrow_mut().entry((team, Name::new(name))).or_insert_with(|| a.clone());
                }
            }
        }
        // A visiting copy's side (all its units copies, all with effect lists in the case) where none holds the mark
        // has no alpha: a mark the trait actor gives there comes off. The original army's trait chose its alpha on its
        // own board, and the copy carries no mark. A real army with no mark on the board is left alone: its alpha may
        // be on the bench.
        for team in [0i64, 1] {
            let side: Vec<&(ObjRef, J)> = units.iter().filter(|(_, u)| u["team"].as_i64() == Some(team)).collect();
            // a ghost army (every unit a copy): the traits keep no entry of their own for it, so GetTraitLevelForArmy
            // answers 0 for it (traits.rs)
            if !side.is_empty() && side.iter().all(|(_, u)| u["copy"] == true) {
                if let Some(army) = crate::natives_board::army_of(&w, &side[0].0) {
                    army.set(n!("@ghost"), Value::Bool(true));
                }
                // (GetGhostArmy answers it; the monsters' side, copies too in the case, is no ghost army)
                if !board.neutral.borrow().contains(&team) {
                    board.ghost_team.set(Some(team));
                }
            }
            let listed = !side.is_empty() && side.iter().all(|(_, u)| u["state"]["fx"].is_object() && u["copy"] == true);
            if !listed || holders.0.borrow().contains_key(&(team, Name::new("DA_Riftbeast18_Selector"))) {
                continue;
            }
            for (a, _) in side {
                let s = asc_of(a).unwrap();
                let weak = Rc::downgrade(&s);
                let f: crate::asc::HeardListener = Rc::new(move |w: &World, h: &crate::asc::Heard| {
                    let crate::asc::Heard::Applied(spec, handle) = h else { return };
                    if *handle < 0 || spec.cls.as_str() != "GE_Riftbeast18_GrantSelectedTag_C" {
                        return;
                    }
                    if let Some(s) = weak.upgrade() {
                        if std::env::var("FE_REMADE").is_ok() {
                            eprintln!("NOALPHA mark off {}", s.owner_key());
                        }
                        s.remove_effect(w, *handle, 0);
                    }
                });
                s.heard.borrow_mut().entry("applied").or_default().push(f);
            }
        }
    }
    // the given Trait.DoNotContribute before the traits are counted (carry_tags comes later)
    for (a, u) in units.iter() {
        if u["state"]["tags"]["Trait.DoNotContribute"].as_f64().unwrap_or(0.0) > 0.0 {
            let s = asc_of(a).unwrap();
            if !s.tags.has(n!("Trait.DoNotContribute")) {
                s.tags.add1(&w, n!("Trait.DoNotContribute"));
            }
        }
    }
    // The units a script cloned (GE_Clone_C comes with a clone alone; the one script that clones is
    // GA_Rakan19_UniqueTrait_SpawnClones_C) stand on the board already. The script, which the trait's setup runs again,
    // gets these for the clones it asks for (natives_clone.rs), not new ones beside them: so it has its list, gives
    // them its effect with the ability that weakens their hits, and counts their damage for the one it cloned.
    for (a, u) in units.iter() {
        if u["state"]["fx"].get("GE_Clone_C").is_some() {
            let s = asc_of(a).unwrap();
            s.tags.add1(&w, n!("Actor.Clone"));
            s.apply_to_self(&w, n!("GE_Clone_C"), 1.0, 1, None);
            // (its own effect's tag, which comes after this: in a ghost army the script tells the clones by it)
            if u["state"]["fx"].get("GE_Rakan19_UniqueTrait_CloneEffects_C").is_some() {
                s.tags.add1(&w, n!("Set19.Unit.Rakan.Clone"));
            }
            w.part::<crate::natives_clone::RecordedClones>("recorded clones").0.borrow_mut().push(a.clone());
        }
    }
    // the lasting planning effects that count for a trait (an armory's or augment's TFTTraitEffectComponent: Kha'Zix's
    // evolution armory, Executioner +1), made again before the traits are counted (remake_planning_effects)
    let mut remade = remake_planning_effects(&w, &units, true, sc["clock"]["world"].as_f64(), sc);
    // The given trait count stands over the units' own: what the army's planning added to a count is game state a
    // fight's setup cannot make again, so each trait's count over the units' own is taken as the army's. Phantom Splash
    // raises random inactive traits of its army to their first level in the planning. A trait's own contribution
    // effects (a TFTTraitEffectComponent its members hold from the planning: GE_KDA19_StarLevelContribution_C, a unit's
    // star level less one) count too, also where the case lists no effects.
    if let Some(tn) = sc["traits"].as_object() {
        for team_s in tn.keys() {
            let team: i64 = team_s.parse().unwrap_or(0);
            let Some(rec) = tn.get(team_s).and_then(J::as_object) else { continue };
            let have = crate::traits::board_counts(&board, team);
            let Some(first) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(team)).map(|(a, _)| a) else { continue };
            let Some(army) = crate::natives_board::army_of(&w, first) else { continue };
            for (t, _) in have {
                // (the case has a player's whole list: a trait that is not in it, or stands there for its other numbers
                // alone, counts 0)
                let count = |v: &J| v.get("n").and_then(J::as_i64);
                if rec.values().any(|v| count(v).is_some()) {
                    crate::traits::count_as_recorded(&w, &army, &t, rec.get(t.name.as_str()).and_then(count).unwrap_or(0));
                }
            }
        }
    }
    // The off-grid actors a ghost army was cloned with (Ionic Spark's fans of its source; every unit of the source's
    // list is cloned, off the grid too, at its own location): there before the ghost's own scripts make theirs.
    for e in sc["off_grid"].as_array().into_iter().flatten().filter(|e| e["clone"] == true) {
        let (Some(k), Some(d), Some(team)) = (e["key"].as_str(), e["data"].as_str(), e["team"].as_i64()) else { continue };
        let Some(army) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(team)).and_then(|(a, _)| crate::natives_board::army_of(&w, a)) else { continue };
        let Some(data) = find_data(&w, d) else { continue };
        let others = std::mem::replace(&mut *w.spawn_keys.borrow_mut(), vec![(Name::new(d), Name::new(k), false)]);
        let made = crate::natives_more::spawn(&w, &Value::Obj(data), None, 1);
        *w.spawn_keys.borrow_mut() = others;
        let Some(u) = made else { continue };
        asc_of(&u).unwrap().tags.add1(&w, n!("Actor.Clone"));
        crate::natives_more::add_to_army(&w, &Value::Obj(army), &Value::Obj(u), crate::natives_board::OFF_GRID, None);
    }
    // A prismatic quest the army owns is game state the case does not carry, and a quest trait's prismatic tier is
    // locked without it (DF_PrismaticQuest_TraitPrismaticQuestObtained_C on K/DA's 21 tier: traits.rs tier_unlocked).
    // The prismatic tier's own effect shows it: GE_KDA19_4StarLevelUp_C is applied by GA_KDA19_PrismaticTrait_C alone
    // (every StarUpSecondsInterval from the combat's start), which only DA_KDA19's prismatic tier gives. A unit of the
    // side holding it at the fight's start marks its army's K/DA quest owned before the traits are set up, a ghost
    // army's too (it has a copy of its source's quests: traits.rs ghost_takes_traits).
    for (a, u) in units.iter() {
        let shown = |e: &str| u["fx_start"].as_array().is_some_and(|l| l.iter().any(|x| x.as_str() == Some(e))) || u["state"]["fx"].as_object().is_some_and(|f| f.contains_key(e));
        for (effect, trait_name) in PRISMATIC_SIGNS {
            if !shown(effect) {
                continue;
            }
            let Some(army) = crate::natives_board::army_of(&w, a) else { continue };
            let team = u["team"].as_i64().unwrap_or(0);
            if let Some((t, _)) = crate::traits::board_counts(&board, team).into_iter().find(|(t, _)| t.name.as_str() == trait_name) {
                crate::traits::prismatic_owned(&army, &t);
            }
        }
    }
    // the level each trait stood at says so of every quest trait, where the case has it
    for row in sc["carried"]["trait_levels"].as_array().into_iter().flatten() {
        let Some((name, team)) = row[0].as_str().and_then(|x| x.rsplit_once('@')).and_then(|(t, n)| Some((t, n.parse::<i64>().ok()?))) else { continue };
        let army = units.iter().find(|(_, u)| u["team"].as_i64() == Some(team)).and_then(|(a, _)| crate::natives_board::army_of(&w, a));
        let counted = crate::traits::board_counts(&board, team).into_iter().find(|(t, _)| t.name.as_str() == name);
        if let (Some(army), Some((t, _)), Some(level)) = (army, counted, row[1].as_i64()) {
            crate::traits::recorded_level(&w, &army, &t, level);
        }
    }
    // Trait abilities activated in the setup (e.g. GA_Pentakill19_New_C) belong to the planning, so their
    // DelayUntilNextTick runs before the combat phase begins and arms WaitOnTimePassedInPhase(Phase=9): the setup runs
    // the next-tick actions they queued. Only here: in a whole match the planning's own ticks run them, and running
    // them inside the trait setup would leave a loot grant waiting after a step.
    let latents_before = w.latents.borrow().made();
    // the innate effects of a trait the army has no unit of any more: the case shows them on its units
    let shown = |team: i64, e: Name| {
        units.iter().any(|(_, u)| u["team"].as_i64() == Some(team) && u["state"]["fx"].as_object().is_some_and(|f| f.contains_key(e.as_str())))
    };
    crate::traits::note_once_counted(&w, &shown);
    let start = sc["clock"]["world"].as_f64();
    let mut held = Vec::new();
    for (a, u) in &units {
        for (e, rows) in u["state"]["fxd"].as_object().into_iter().flatten() {
            if rows.as_array().into_iter().flatten().any(|r| r[2].as_f64().is_some_and(|d| d < 0.0) && began_before_start(r, start)) {
                held.push((u["team"].as_i64().unwrap_or(0), Name::new(e), a.clone()));
            }
        }
    }
    crate::target_effects::note_standing_picks(&w, held);
    let keys = |l: &J| l.as_array().into_iter().flatten().filter_map(|k| k.as_str()).map(Name::new).collect::<Vec<_>>();
    crate::target_effects::note_standing_order(&w, sc["standing_order"].as_array().into_iter().flatten().filter_map(|e| Some((Name::new(e[0].as_str()?), keys(&e[1])))));
    left_open(&w, sc);
    crate::traits::setup_traits(&w, &board, None);
    w.run_next_tick_latents_since(latents_before);
    // A charm that shows by its effect at the fight's start and that the case does not list: bought at the planning's
    // end and used at the fight's start. An effect new in the fight's first 0.5 s (fx_start, not in the state before)
    // whose asset sits in a charm's folder (/Set_18/Charms/<X>/) gives that folder's charm (its _Prismatic / _Upgrade
    // one for those effects) to the unit's team, when it lacks it.
    // Set 18 only: 19.2 has no asset under /Charms/ (its ten charm datas are Baron Nashor's instruments), so nothing is
    // added here.
    let mut charms_j = sc["charms"].clone();
    {
        let idx = charm_of_effect(&w);
        for (_, u) in &units {
            let team = u["team"].as_i64().unwrap_or(0).to_string();
            let before = u["state"]["fx"].as_object();
            for e in u["fx_start"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
                if before.is_some_and(|b| b.contains_key(e)) {
                    continue;
                }
                let Some(cs) = idx.get(&Name::new(e)) else { continue };
                // the variant the effect names (_Prismatic, _Upgrade, or the plain one)
                let variant = ["_Prismatic", "_Upgrade"].into_iter().find(|v| e.contains(v));
                let fits: Vec<&Name> = cs.iter().filter(|c| match variant { Some(v) => c.as_str().contains(v), None => !["_Prismatic", "_Upgrade"].iter().any(|v| c.as_str().contains(v)) }).collect();
                if fits.len() != 1 {
                    continue;
                }
                let c = fits[0].as_str();
                // a charm either side already holds explains the effect (Counterspell's on the enemies of its holder)
                let held = |j: &J| j.as_object().is_some_and(|o| o.values().any(|l| l.as_array().is_some_and(|l| l.iter().any(|x| x.as_str() == Some(c)))));
                if held(&charms_j) {
                    continue;
                }
                // an effect the charm puts on the enemies names the other team's charm: its name says so (Ironwood's),
                // its timeline is a debuff's (Counterspell's), or it lowers incoming shields or heals (Petrify Shields)
                let defn = w.image.class_defaults(Name::new(e));
                let debuff = e.contains("Debuff")
                    || enemy_charm_effects(&w).contains(&Name::new(e))
                    || crate::asc::comps_of(&defn).iter().any(|cm| format!("{:?}", cm.get_n(crate::n!("ChronoDef"))).contains("/Debuff/"))
                    || defn.get(&crate::n!("Modifiers")).map_or(false, |m| {
                        m.items().iter().any(|md| {
                            let at = crate::asc::attr_name(&md.get(crate::n!("Attribute"))).map(|n| n.as_str().to_string()).unwrap_or_default();
                            (at == "IncomingShieldMultiplier" || at == "IncomingHealMultiplier")
                                && md.get(crate::n!("ModifierMagnitude")).get(crate::n!("ScalableFloatMagnitude")).get(crate::n!("Value")).f() < 1.0
                        })
                    });
                let team = if debuff { (1 - u["team"].as_i64().unwrap_or(0)).to_string() } else { team.clone() };
                // a charm that picks one unit at random (Backrow Star) only where the case gives the picks (draws of
                // kind 4): else the engine's own pick would land elsewhere. A charm whose pick is sorted (Giant Growth:
                // by HealthMax, highest first, then the first N) is not random.
                let carriers = units.iter().filter(|(_, v)| v["team"] == u["team"] && v["fx_start"].as_array().is_some_and(|l| l.iter().any(|x| x.as_str() == Some(e)))).count();
                let mates = units.iter().filter(|(_, v)| v["team"] == u["team"]).count();
                let picks = sc["draws"].as_object().is_some_and(|o| o.values().any(|l| l.as_array().is_some_and(|l| l.iter().any(|d| d[1].as_u64() == Some(4)))));
                if !debuff && carriers == 1 && mates > 1 && !picks && random_charms(&w).contains(&Name::new(c)) {
                    continue;
                }
                if !charms_j.is_object() {
                    charms_j = serde_json::json!({});
                }
                let list = charms_j.as_object_mut().unwrap().entry(team.clone()).or_insert(serde_json::json!([]));
                if let Some(l) = list.as_array_mut() {
                    if !l.iter().any(|x| x.as_str() == Some(c)) {
                        if std::env::var("FE_REMADE").is_ok() {
                            eprintln!("CHARM {c} for team {team} from {e} on {}", u["data"]);
                        }
                        l.push(serde_json::json!(c));
                    }
                }
            }
        }
    }
    crate::carried::read(&w, sc);
    let latents_before = w.latents.borrow().made();
    for (key, f) in [("augments", 0), ("charms", 1)] {
        let src = if f == 1 { &charms_j } else { &sc[key] };
        if let Some(t) = src.as_object() {
            let mut teams: Vec<(i64, Vec<J>)> = t.iter().map(|(k, v)| (k.parse().unwrap_or(0), v.as_array().cloned().unwrap_or_default())).collect();
            teams.sort_by_key(|x| x.0);
            for (team, mut names) in teams {
                // (the case lists a side's augments newest first; a match gives them oldest first, and who came first
                // has its effects on the units, and its scripts' listeners there, before the others': a heal is told to
                // the last bound first, so of two Celestial Blessings the later one fills its shield first, then the
                // earlier one goes on)
                if f == 0 {
                    names.reverse();
                }
                for nm in names {
                    let v = Value::Str(Name::new(nm.as_str().unwrap_or("")));
                    if f == 0 {
                        // the fight's part only, as a match's fights take it (engine_match.rs): the army world's part
                        // ran at the pick, and what it left on the units is in their given numbers. With all of it, an
                        // army ability would run again in every fight (Magic Roll would roll its dice anew)
                        crate::augments::add_augment_part(&w, &board, team, &v, Some(crate::augments::Part::Fight));
                    } else {
                        crate::charms::add_charm(&w, &board, team, &v, None);
                    }
                }
            }
        }
    }
    // their abilities ran at the pick: what their next tick did is in the state the fight starts from (the Small Squad
    // augment's GE_Augment19_Heartsteel_SmallSquad_BonusIncrease on the Heartsteel trait, which K'Sante's selfless
    // armor reads)
    w.run_next_tick_latents_since(latents_before);
    // The abilities started here have lived through the rounds before: what one gave at its activation and the round's
    // end took off (TFTRestrictToPhaseGameplayEffectComponent LastPhaseBeforeUnapply 12) is not on the unit when the
    // fight begins. So an effect made by this setup that comes off at the round's end, and that neither the state
    // before the fight (its fx) nor the fight's first 0.5 s (fx_start) shows, is taken off. Soul Awakening's activation
    // adds its stacks before it knows their maximum (still 0), so "stacks >= maximum" holds and it gives its true
    // damage at once.
    // Before all that, what the arrival's entry does (asc::cancel_combat_abilities): an ability of the combat's trigger
    // groups that runs since its item's equip is cancelled, and the fight's walk starts it anew, after the unit's own
    // abilities. GA_KrakensFury_C alone has both triggers (Combat.Event.Passive, Item.Event.Equip); so it binds to the
    // attack last and hears it first.
    for (a, _) in units.iter() {
        crate::asc::cancel_combat_abilities(&w, a);
    }
    for (a, u) in units.iter() {
        let held = u["state"]["fx"].as_object();
        let s = asc_of(a).unwrap();
        let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for eff in effs {
            let shown = u["fx_start"].as_array().map_or(false, |l| l.iter().any(|x| x.as_str() == Some(eff.spec.cls.as_str())));
            if eff.removed.get() || shown || held.map_or(false, |m| m.contains_key(eff.spec.cls.as_str())) {
                continue;
            }
            let at_round_end = eff
                .spec
                .comps()
                .iter()
                .any(|c| c.cls == n!("TFTRestrictToPhaseGameplayEffectComponent") && c.get_n(n!("LastPhaseBeforeUnapply")).i() == 12);
            if at_round_end {
                crate::asc::remove_effect(&w, &eff, false);
            }
        }
    }
    renew_watchers(&w, &units, sc);
    for (a, u) in units.iter() {
        carry_combat_effects(&w, a, &u["state"], sc["clock"]["world"].as_f64(), &sc["fx_from"][u["key"].as_str().unwrap_or("")], sc);
    }
    // a sample from the fight phase's first frame shows the effects active in that phase only: the units' numbers are
    // matched with them on, else the engine's own entry into the phase would give them again (the Resistant charm's
    // FlatDamageBlock 10)
    let before = w.phase.get();
    let sample_phase = sc["state_phase"].as_f64().map(|p| p as i64);
    let in_fight = sample_phase == Some(crate::world::PHASE_COMBAT);
    let view_phase = sample_phase.filter(|&p| p != before);
    let phase_to = |p: i64| {
        w.set_phase_quiet(p);
        for (a, _) in units.iter() {
            asc_of(a).unwrap().tags_changed(&w);
        }
    };
    // Nothing runs in this look (the fight phase begins at Board::begin, through the phase delegates): an effect the
    // look puts in or out of force grants or takes no ability (asc::begin_phase_view). Else a combat-only
    // GE_Qiyana19_ApplyPassive_C would grant its roulette here, which would roll and leave a color the start's roll
    // then meets.
    // Also view at Arrival (phase 8) when state_phase is 8: effects active in phases 8..12 (e.g.
    // GE_Alistar19_UniqueTraitDR_C, ActivePhases 7936) are already in force in a phase-8 sample, not inhibited as in 7.
    if let Some(p) = view_phase {
        crate::asc::begin_phase_view(&w);
        phase_to(p);
    }
    // a charm that previews its effect in the planning and locks it in for the fight
    // (GA_PreviewEffectPlanningLockForCombat: Giant Growth, Hugify, Ironwood, Stand Alone ...) takes its planning
    // effects off as the fight phase begins and then picks its target anew. The given planning numbers hold the
    // preview: it is made again on the unit the case shows it on, so the numbers are set with it, and taken off as the
    // fight begins (Giant Growth's lock picks by health, which must not hold the preview's).
    let mut previews: Vec<(ObjRef, i64)> = Vec::new();
    if let Some(ch) = sc["charms"].as_object() {
        for (team_s, names) in ch {
            let team: i64 = team_s.parse().unwrap_or(0);
            for nm in names.as_array().cloned().unwrap_or_default() {
                let Some(data) = crate::charms::find_charm(&w, &Value::Str(Name::new(nm.as_str().unwrap_or("")))) else { continue };
                for r in data.get_n(n!("AbilityComponent")).get(n!("AbilitiesNewer")).items() {
                    let soft_tail = |v: Value| match v {
                        Value::Soft(p) => p.as_str().rsplit('.').next().map(str::to_string),
                        Value::Class(c) => Some(c.as_str().to_string()),
                        _ => None,
                    };
                    if soft_tail(r.get(n!("Ability"))).as_deref() != Some("GA_PreviewEffectPlanningLockForCombat_C") {
                        continue;
                    }
                    let Some(cls) = soft_tail(r.get(n!("Parameters")).get(n!("Effect"))) else { continue };
                    for (a, u) in units.iter().filter(|(_, u)| u["team"].as_i64() == Some(team)) {
                        let shows = u["state"]["fx"].as_object().map_or(false, |fx| {
                            fx.keys().any(|k| k == &cls || k.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches('_') == cls)
                        });
                        if shows {
                            let h = asc_of(a).unwrap().apply_to_self(&w, Name::new(&cls), 1.0, 1, None);
                            previews.push((a.clone(), h));
                        }
                    }
                }
            }
        }
    }
    // the rest (tags, listeners: nothing that makes abilities, items or numbers only), before the given numbers are
    // set, as they stood through the planning: a watched tag added later would fire its watcher in the fight
    crate::carried::older_choices(&w, &units);
    remade.extend(remake_planning_effects(&w, &units, false, sc["clock"]["world"].as_f64(), sc));
    note_unknown_effects(&w, &units);
    // The engine's own instance of a remade class, made from here to the fight's first second, takes the place of one
    // remade instance as it comes: the given count stays the count (otherwise Murkwolf's trait would give his crit
    // chance twice).
    // ... except an instance that goes again at once: a copy left over from an earlier fight stays beside the new
    // instances. A unit that dies to an attack between its Radiant Bramble Vest's PreCalculation (GA_BrambleVest
    // applies GE_BrambleVestRadiant_IncomingAttackDurability_C, keeps its handle) and its PostApply (removes it) keeps
    // the copy: the death ends the item's passive ability first, and the effect is infinite. In the fight (after its
    // start's work) the engine's instance therefore takes the copy's place only if it is still on at the frame's end
    // (settle_remade).
    // This is needed because the case gives the instances a unit held, not the running abilities that made them, and
    // the setup starts those abilities anew, which make theirs again. It can hide one application too many in the setup
    // and the fight's first second, so every such case is noted (SetupNotes: SURPLUS, DEDUPE).
    let until = Rc::new(std::cell::Cell::new(f64::INFINITY));
    let until2 = until.clone();
    let late = Rc::new(std::cell::Cell::new(false));
    let late2 = late.clone();
    let mut by_unit: Vec<(ObjRef, Vec<(Name, i64)>)> = Vec::new();
    for (a, cls, h) in remade {
        match by_unit.iter_mut().find(|(b, _)| Rc::ptr_eq(b, &a)) {
            Some((_, l)) => l.push((cls, h)),
            None => by_unit.push((a, vec![(cls, h)])),
        }
    }
    for (a, list) in by_unit {
        let s = asc_of(&a).unwrap();
        let left: RemadeLeft = Rc::new(std::cell::RefCell::new(list));
        let weak = Rc::downgrade(&s);
        let until = until2.clone();
        let late = late2.clone();
        let f: crate::asc::HeardListener = Rc::new(move |w: &World, h: &crate::asc::Heard| {
            let crate::asc::Heard::Applied(spec, handle) = h else { return };
            if w.now.get() > until.get() || *handle < 0 {
                return;
            }
            let mut l = left.borrow_mut();
            if l.iter().any(|(_, x)| x == handle) {
                return;
            }
            if let Some(i) = l.iter().position(|(c, _)| *c == spec.cls) {
                let (_, ours) = l.remove(i);
                drop(l);
                if late.get() {
                    w.part::<RemadePending>("remade pending").0.borrow_mut().push((weak.clone(), ours, *handle, spec.cls, left.clone()));
                    return;
                }
                if let Some(s) = weak.upgrade() {
                    note(w, || format!("DEDUPE {} {}: the engine's own takes the place of the remade one, at {:.3}", s.owner_key(), spec.cls, w.now.get()));
                    s.remove_effect(w, ours, 0);
                }
            }
        });
        s.heard.borrow_mut().entry("applied").or_default().push(f);
    }
    // An effect the fight's start puts on picked units (a random pick the case does not give: Booster Shot's, Backrow
    // Star's) goes where the case shows it: when the engine puts one on a unit that is not shown with it in the fight's
    // first 0.5 s while a unit of the same team that is shown with it lacks it, it moves there, from here to the
    // fight's first second. A charm's effects only (their source a TFTCharm): those of the fight's events land where
    // the events happen. Set 18 only: no charm of 19.2 puts an effect on a unit picked at random.
    if std::env::var("TFT_LANDING").map_or(true, |v| v != "off") {
        let mut carriers: crate::fx::HashMap<Name, Vec<(i64, ObjRef)>> = Default::default();
        // every unit shown with it in the fight's first 0.5 s (fx_start; the effect's own first sample can come a hair
        // before the fight's start)
        for (a, u) in units.iter() {
            for e in u["fx_start"].as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
                carriers.entry(Name::new(e)).or_default().push((u["team"].as_i64().unwrap_or(0), a.clone()));
            }
        }
        let carriers = Rc::new(carriers);
        for (a, u) in units.iter() {
            let s = asc_of(a).unwrap();
            let me = a.clone();
            let team = u["team"].as_i64().unwrap_or(0);
            let carriers = carriers.clone();
            let until = until2.clone();
            let f: crate::asc::HeardListener = Rc::new(move |w: &World, h: &crate::asc::Heard| {
                let crate::asc::Heard::Applied(spec, handle) = h else { return };
                if w.now.get() > until.get() || *handle < 0 {
                    return;
                }
                // a charm's pick only (its source a TFTCharm): effects of the fight's events land where those happen
                if !spec.source.as_ref().is_some_and(|x| x.owner().cls == crate::n!("TFTCharm")) {
                    return;
                }
                let Some(list) = carriers.get(&spec.cls) else { return };
                let mates: Vec<&ObjRef> = list.iter().filter(|(t, _)| *t == team).map(|(_, o)| o).collect();
                if mates.is_empty() || mates.iter().any(|o| Rc::ptr_eq(o, &me)) {
                    return;
                }
                let lacks = |o: &ObjRef| asc_of(o).is_some_and(|t| !t.effects.borrow().values().any(|e| !e.removed.get() && e.spec.cls == spec.cls));
                let Some(s) = asc_of(&me) else { return };
                // every unit shown with it has it already (the remade planning copy): this one is surplus
                let Some(to) = mates.into_iter().find(|o| lacks(o)) else {
                    if std::env::var("FE_REMADE").is_ok() {
                        eprintln!("LANDING {} off {}: its carriers have it", spec.cls, s.owner_key());
                    }
                    s.remove_effect(w, *handle, 0);
                    return;
                };
                let Some(t) = asc_of(to) else { return };
                if std::env::var("FE_REMADE").is_ok() {
                    eprintln!("LANDING {} from {} to {}", spec.cls, s.owner_key(), t.owner_key());
                }
                s.remove_effect(w, *handle, 0);
                let moved = crate::asc::SpecN::new(w, spec.cls, spec.level.get(), spec.source.clone(), spec.ability.clone());
                crate::asc::apply_spec(w, &moved, Some(&t));
            });
            s.heard.borrow_mut().entry("applied").or_default().push(f);
        }
    }
    // The target each unit holds as the fight begins ("target"), set in the arrival phase or saved in an earlier round
    // (asc.rs set_target: a stale target, whose holder is not told when it is left). Before the given numbers are set:
    // an effect that counts its holder's targeters (Gargoyle Stoneplate) holds that count, inside those numbers.
    // The enemies of other boards still in a unit's count ("targeted_from_outside"; below 0: units of this board that
    // are not in it) count in the same work-out, and only in it: the next recount counts the fight's own enemies (asc
    // outside_targeters).
    // A counting effect begun after the earlier round's fight (its given start, fxd) was worked out where it was
    // applied, on its holder's own board in planning, with no enemy there: the outside targeters are not in it.
    targeters_from_outside(&w, &units);
    for (a, u) in units.iter() {
        let Some(t) = u["target"].as_str() else { continue };
        let Some((o, _)) = units.iter().find(|(_, v)| v["key"].as_str() == Some(t)) else {
            if let Some(e) = crate::asc::actor_ext(a) {
                e.actor().unwrap().absent_target.set(Some(Name::new(t)));
            }
            continue;
        };
        if let Some(e) = crate::asc::actor_ext(a) {
            *e.actor().unwrap().target.borrow_mut() = Some(o.clone());
            e.actor().unwrap().target_round.set(i64::MIN);
            crate::asc::targeters_changed(&w, o);
        }
    }
    crate::carried::left_behind(&w, sc);
    // (first a unit whose numbers are of another phase than the sample's: it takes its form as the fight begins)
    let own_phase = |u: &J| u["state"]["phase"].as_i64().filter(|p| view_phase.is_some_and(|v| v != *p));
    for (a, u) in units.iter().filter(|x| own_phase(&x.1).is_some()).chain(units.iter().filter(|x| own_phase(&x.1).is_none())) {
        let own = own_phase(u);
        if let Some(p) = own {
            phase_to(p);
        }
        if let Some(st) = u.get("state").filter(|s| s.is_object()) {
            carry_tags(&w, a, st);
            // a state sampled in the fight phase's first frame holds the start instant's own work, which Board::begin
            // does again: its plain-modifier effects begun at the start instant (fxd start not before it,
            // began_before_start) are on the unit while the rest is found, then taken off, so the rest does not hold
            // them and the start adds them once (Submit to the Pit's first stack: GE_SubmitToThePit_C, AttackDamage
            // +0.03, at the combat phase's entry)
            let temp = if in_fight && own.is_none() { start_instant_mods(&w, a, st, sc["clock"]["world"].as_f64()) } else { Vec::new() };
            set_recorded(&w, a, st);
            take_off_start_instant(&w, a, temp);
        }
        if let (Some(_), Some(v)) = (own, view_phase) {
            phase_to(v);
        }
    }
    for (a, _) in units.iter() {
        if let Some(e) = crate::asc::actor_ext(a) {
            e.actor().unwrap().outside_targeters.set(0);
        }
    }
    if view_phase.is_some() {
        phase_to(before);
        crate::asc::end_phase_view(&w);
    }
    for (a, u) in units.iter() {
        // items handed out as the fight began: the given numbers were taken before them, so they are equipped on top of
        // those
        for item in u["items_given"].as_array().cloned().unwrap_or_default() {
            if let Some(s) = item.as_str().filter(|s| !s.is_empty()) {
                crate::items::equip(&w, a, &Value::Str(Name::new(s)));
            }
        }
        enter_combat(&w, a);
    }
    for (a, h) in &previews {
        asc_of(a).unwrap().remove_effect(&w, *h, 0);
    }
    for (a, u) in units.iter() {
        grant_history_order(a, &u["state"], sc["clock"]["world"].as_f64());
        listening_history_order(a, &u["state"], sc["clock"]["world"].as_f64(), &sc["fx_from"][u["key"].as_str().unwrap_or("")]);
        following_history_order(a, &u["state"], sc["clock"]["world"].as_f64(), &sc["fx_from"][u["key"].as_str().unwrap_or("")]);
        damage_history_order(&w, a, &u["state"], sc["clock"]["world"].as_f64(), &sc["told_hits"][u["key"].as_str().unwrap_or("")]);
    }
    w.part::<crate::natives_gas::DamageWaits>("damage waits").0.borrow_mut().clear();
    // the ability instance variables the units carry in from their earlier fights ("ability_vars": an InstancedPerActor
    // ability's one instance lives as long as the unit), and the armies' under "army:<team>"
    for (a, u) in units.iter() {
        let vars = &sc["ability_vars"][u["key"].as_str().unwrap_or("")];
        let Some(asc) = asc_of(a) else { continue };
        crate::carried::set_vars(&w, &asc, vars);
    }
    for (key, vars) in sc["ability_vars"].as_object().into_iter().flatten() {
        let Some(t) = key.strip_prefix("army:").and_then(|t| t.parse::<i64>().ok()) else { continue };
        let Some(first) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(t)).map(|x| x.0.clone()) else { continue };
        if let Some(asc) = crate::natives_board::army_of(&w, &first).and_then(|ar| asc_of(&ar)) {
            crate::carried::set_vars(&w, &asc, vars);
        }
    }
    crate::carried::after_setup(&w, sc);
    // the areas earlier rounds' zaps left on the units (natives_tft::stand_areas): where the units stand now
    if sc["standing_areas"].is_object() {
        let by_key = units.iter().filter_map(|(a, u)| Some((u["key"].as_str()?.to_string(), a.clone()))).collect();
        crate::natives_tft::stand_areas(&w, &by_key, &sc["standing_areas"]);
    }
    // each side's army attributes as the fight begins once more (set above, before the units' numbers), should a script
    // of the setup have moved one. The health without a word to anybody (what its listeners heard stands: above)
    for (key, attr) in [("army_gold", "Gold"), ("army_health_max", "HealthMax"), ("army_health", "Health")] {
        for (team, g) in sc[key].as_object().into_iter().flatten() {
            let (Ok(t), Some(g)) = (team.parse::<i64>(), g.as_f64()) else { continue };
            let Some(first) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(t)).map(|x| x.0.clone()) else { continue };
            if let Some(army) = crate::natives_board::army_of(&w, &first) {
                if let Some(s) = asc_of(&army) {
                    let name = Name::new(attr);
                    if !s.has_attr(name) || attr != "Gold" {
                        s.init_attr(name, g, None);
                    } else {
                        s.set_base(&w, name, g);
                    }
                }
            }
        }
    }
    // what the setup's scripts put on the grid stood there when both armies were turned
    crate::world::face_the_rest(&w, &board, &units.iter().map(|x| x.0.clone()).collect::<Vec<_>>());
    w.replay_setup.set(false);
    crate::traits::levels_told(&w, &board);
    // The fight's start at its own frame's clock (clock.combat_phase_start): a case that starts at a later moment runs
    // the phase change there, so the timers it sets run from that clock (GE_Nunu19_UniqueTrait_Heal, uninhibited by the
    // combat phase, PeriodicInhibitionPolicy 1, period 1.0, heals 30 frames after it). A case marked
    // first_update_in_start_frame keeps its start.
    let back = if sc["first_update_in_start_frame"].as_bool() != Some(true) {
        sc["clock"]["combat_phase_start"].as_f64().map(|t| sc["clock"]["world"].as_f64().unwrap_or(t) - t).filter(|d| *d > 1e-9 && *d < 0.2).unwrap_or(0.0)
    } else {
        0.0
    };
    for line in crate::traits::counts_below_units(&w) {
        note(&w, || line);
    }
    // (the armies get their overtime's ability as the fight begins)
    w.part::<crate::world::OvertimeFirst>("overtime first").0.set(sc["overtime_first"].as_i64());
    board.begin_back(&w, true, back);
    // The combat phase's start as the case gives it (clock.combat_phase_start: the start frame's clock, the frame
    // before the case's first). The time elapsed in the phase is read by GA_RoamingMovement_C's reset of its
    // combat-start moves (elapsed < 0.01), Protector's Vow's mana, and the TimeIntoPhase waits. A case marked
    // first_update_in_start_frame runs that frame's update at its start instant: its phase start stays there.
    if sc["first_update_in_start_frame"].as_bool() != Some(true) && w.phase.get() == crate::world::PHASE_COMBAT {
        if let Some(t) = sc["clock"]["combat_phase_start"].as_f64().filter(|t| *t <= w.now.get()) {
            // the phase's end from its start (end := start + duration)
            w.phase_end.set(w.phase_end.get() - (w.phase_start.get() - t));
            w.phase_start.set(t);
        }
    }
    until.set(w.now.get() + 1.0);
    late.set(true);
    period_phases(&w, &units, sc);
    if std::env::var("CENSUS_AB").is_ok() {
        for (a, u) in units.iter() {
            let Some(list) = u["abilities"].as_array() else { continue };
            let s = asc_of(a).unwrap();
            let have: Vec<String> = s.specs.borrow().iter().map(|x| x.cls.as_str().to_string()).collect();
            let miss: Vec<&str> = list.iter().filter_map(|x| x.as_str()).filter(|x| !have.iter().any(|h| h == x)).collect();
            let extra: Vec<&String> = have.iter().filter(|h| !list.iter().any(|x| x.as_str() == Some(h.as_str()))).collect();
            if !miss.is_empty() || !extra.is_empty() {
                eprintln!("CENSUS {} {} miss={:?} extra={:?}", u["key"].as_str().unwrap_or(""), u["data"].as_str().unwrap_or(""), miss, extra);
            }
        }
    }
    for (a, u) in units.iter() {
        timelines_run_on(&w, a, &u["state"], sc["clock"]["world"].as_f64());
    }
    let f = Fight { w: Rc::new(w), board, units };
    use_record_orders(&f, sc);
    f
}

/// A unit faces as the case has it at the fight's start, with the rotation layers that stood then.
fn faced(w: &World, a: &ObjRef, u: &J) {
    if let Some(y) = u["yaw"].as_f64() {
        let (r, a) = (y.to_radians(), a.ext_ref().unwrap());
        let a = a.actor().unwrap();
        // (the case has a yaw to a tenth of a degree; the turn before the fight is known to the last bit)
        match y {
            45.0 | -135.0 => crate::world::stand_arrived(a, y == 45.0),
            _ => a.forward.set((r.cos(), r.sin(), 0.0)),
        }
    }
    // A persisting move that arrived and was never ended keeps its rotation layer across rounds (a dash of the round
    // before can hold a unit's facing at the next start). The case gives the layers at the fight's start ("rot":
    // priority, sequence, yaw in degrees, weight); each is seeded arrived (state 2, persisting) at its yaw and weight,
    // in the order of priority, then sequence.
    // A priority-3 layer is the one a unit faces its target with, a priority-4 layer the movement's own (steps,
    // teleports); 1 and 2 (turns) and 9 (a timeline's facing part) stay until cancelled. The case has no blend-out
    // (world.rs seeded_blend_out).
    if let Some(ls) = u["rot"].as_array().filter(|l| !l.is_empty()) {
        let layers: Vec<(u8, u64, f64, f64)> = ls.iter().filter_map(|l| Some((l[0].as_u64()? as u8, l[1].as_u64()?, l[2].as_f64()?, l[3].as_f64()?))).collect();
        crate::world::seed_rotation(a.ext_ref().unwrap().actor().unwrap(), w.now.get(), &layers);
    }
}

/// How the units of a fight inside a match stand against the case BEFORE anything of the case is laid on them, a line
/// each:
/// - MISSING / BEYOND unit data effect CLASS: fewer or more of a class than the case has before the fight's start;
/// - LEVEL: as many, at other levels; FORCE: as many, but others are out of force (inhibited);
/// - MISSING / BEYOND unit data tag TAG; NUMBER: an attribute differs; LACKS: the unit has no such attribute.
/// Compared are Blueprint classes alone: what is made at run time (GE_MetaAttr_*, GE_Calculation*) has no lasting name.
/// A case has no stacks.
fn told_apart(f: &Fight, sc: &J) {
    let (w, units) = (&*f.w, &f.units);
    let start = sc["clock"]["world"].as_f64();
    let before = w.phase.get();
    let view = sc["state_phase"].as_f64().map(|p| p as i64).filter(|&p| p != before);
    let phase_to = |p: i64| {
        w.set_phase_quiet(p);
        units.iter().for_each(|(a, _)| asc_of(a).unwrap().tags_changed(w));
    };
    if let Some(p) = view {
        crate::asc::begin_phase_view(w);
        phase_to(p);
    }
    for (a, u) in units {
        let (s, st) = (asc_of(a).unwrap(), &u["state"]);
        let who = format!("{} {}", u["key"].as_str().unwrap_or(""), u["data"].as_str().unwrap_or(""));
        // (level, out of force) of each instance
        type Held = std::collections::BTreeMap<String, Vec<(i64, bool)>>;
        let (mut ours, mut theirs) = (Held::new(), Held::new());
        for e in s.effects.borrow().values().filter(|e| !e.removed.get() && e.spec.cls.as_str().ends_with("_C")) {
            ours.entry(e.spec.cls.as_str().to_owned()).or_default().push((e.spec.level.get().round() as i64, e.inhibited.get()));
        }
        for (c, n) in st["fx"].as_object().into_iter().flatten().filter(|x| x.0.ends_with("_C")) {
            let l: Vec<(i64, bool)> = match st["fxd"][c.as_str()].as_array() {
                Some(rows) => rows.iter().filter(|r| began_before_start(r, start)).map(|r| (r[1].as_f64().unwrap_or(-1.0).round() as i64, r[4].as_i64() == Some(1))).collect(),
                None => vec![(-1, false); n.as_u64().unwrap_or(1) as usize],
            };
            if !l.is_empty() {
                theirs.insert(c.clone(), l);
            }
        }
        for c in ours.keys().chain(theirs.keys()).collect::<std::collections::BTreeSet<_>>() {
            let (mut o, mut t) = (ours.get(c).cloned().unwrap_or_default(), theirs.get(c).cloned().unwrap_or_default());
            o.sort_unstable();
            t.sort_unstable();
            let levels = |l: &[(i64, bool)]| l.iter().map(|x| x.0).collect::<Vec<_>>();
            if o.len() != t.len() {
                let what = if o.len() < t.len() { "MISSING" } else { "BEYOND" };
                note(w, || format!("{what} {who} effect {c}: {} in the match, {} in the case, levels {:?} and {:?}", o.len(), t.len(), levels(&o), levels(&t)));
            } else if levels(&o) != levels(&t) {
                note(w, || format!("LEVEL {who} effect {c}: {:?} in the match, {:?} in the case", levels(&o), levels(&t)));
            } else if o != t {
                note(w, || format!("FORCE {who} effect {c}: out of force {} in the match, {} in the case", o.iter().filter(|x| x.1).count(), t.iter().filter(|x| x.1).count()));
            }
        }
        if let Some(tags) = st["tags"].as_object() {
            let mine: std::collections::BTreeSet<String> = s.tags.count.borrow().iter().filter(|x| *x.1 > 0).map(|x| x.0.as_str().to_owned()).collect();
            let rec: std::collections::BTreeSet<String> = tags.iter().filter(|x| x.1.as_f64().unwrap_or(0.0) > 0.0).map(|x| x.0.clone()).collect();
            for t in rec.difference(&mine) {
                note(w, || format!("MISSING {who} tag {t}"));
            }
            for t in mine.difference(&rec) {
                note(w, || format!("BEYOND {who} tag {t}"));
            }
        }
        for (k, v) in st.as_object().into_iter().flatten().filter(|x| !x.0.starts_with("b.") && !x.0.ends_with("ThisCombat")) {
            let (n, Some(v)) = (Name::new(k), v.as_f64()) else { continue };
            if st.get(format!("b.{k}")).is_none() {
                continue;
            }
            if !s.has_attr(n) {
                note(w, || format!("LACKS {who} attribute {k}: {v:.4} in the case"));
                continue;
            }
            let ours = s.value(n);
            if (ours - v).abs() > 1e-3 * v.abs().max(1.0) {
                note(w, || format!("NUMBER {who} {k}: {ours:.4} in the match, {v:.4} in the case"));
            }
        }
    }
    if view.is_some() {
        phase_to(before);
        crate::asc::end_phase_view(w);
    }
}

/// The enemies of other boards still in a unit's count of targeters, as its given numbers hold them (`build`).
fn targeters_from_outside(w: &World, units: &[(ObjRef, J)]) {
    for (a, u) in units.iter() {
        let since = u["outside_since"].as_f64().unwrap_or(f64::NEG_INFINITY);
        let fxd = &u["state"]["fxd"];
        let fresh = || {
            crate::asc::counting_effects(w, a).iter().any(|eff| {
                fxd[eff.spec.cls.as_str()].as_array().and_then(|l| l.iter().filter_map(|x| x[0].as_f64()).reduce(f64::min)).map_or(false, |t0| t0 > since)
            })
        };
        let by_rule = u["targeted_from_outside"].as_i64().filter(|_| !fresh()).unwrap_or(0) as i32;
        let mut n = by_rule;
        // (some who took it since its last fight have it no more: the fight's first recount can say that the numbers
        // hold them)
        if let Some((says, gone)) = u["first_recount"].as_array().and_then(|r| Some((first_held(w, a, r)?, r.get(6)?.as_i64()? as i32))).filter(|x| x.0 != by_rule) {
            let taken = recount_counts(says, by_rule, gone);
            let what = if taken { "COUNT" } else { "COUNT REFUSED" };
            note(w, || format!("{what} {}: {says} targeters beside its board's by the fight's first recount, {by_rule} by the rule, {gone} gone by the log", u["key"].as_str().unwrap_or("")));
            if taken {
                n = says;
            }
        }
        if n == 0 {
            continue;
        }
        if let Some(e) = crate::asc::actor_ext(a) {
            e.actor().unwrap().outside_targeters.set(n);
            crate::asc::targeters_changed(w, a);
        }
    }
}

/// The periodic effects the units carry into the fight tick in the case's own phase: each was given in a round before
/// it.
pub fn period_phases(w: &World, units: &[(ObjRef, J)], sc: &J) {
    // the mana tick's own phase, as the case has it
    for (a, u) in units.iter() {
        let Some(delay) = u["mana_tick"].as_f64() else { continue };
        let s = asc_of(a).unwrap();
        let effs: Vec<Rc<Eff>> = s.effects.borrow().values().cloned().collect();
        for eff in effs {
            if eff.spec.cls.as_str() == "GE_ManaPerSecond_C" && !eff.timers.borrow().is_empty() {
                let last = eff.timers.borrow().last().cloned().unwrap();
                last.dead.set(true);
                let e2 = eff.clone();
                let t = w.set_timer(delay, Box::new(move |w: &World| periodic(w, &e2)), eff.period.get());
                // its (owner, effect class) for the given tie order, as asc::set_period_timer names a period timer
                *t.key.borrow_mut() = Some((eff.target.owner_key(), eff.spec.cls));
                let mut ts = eff.timers.borrow_mut();
                let n = ts.len();
                ts[n - 1] = t;
            }
        }
    }
    // ... and every other periodic effect the unit carries in runs on from its own start: [class, first tick from now,
    // period], for a class the unit holds as many times as the case has rows of it (one row a copy, in the order the
    // copies began), each with that period and PeriodicInhibitionPolicy 0 (NeverReset; with 1, Gnar's rage and the
    // burns, the period starts with the fight). Copies of one class on one unit are alike (two Dragon's Claws' regens),
    // so which copy takes which row changes no number: the copies take the rows in the order they were made (their
    // handles).
    for (a, u) in units.iter() {
        let Some(rows) = u["periods"].as_array() else { continue };
        let s = asc_of(a).unwrap();
        let mut classes: Vec<&str> = rows.iter().filter_map(|r| r[0].as_str()).collect();
        classes.dedup();
        for cls in classes {
            let mine_rows: Vec<(f64, f64)> = rows.iter().filter(|r| r[0].as_str() == Some(cls)).filter_map(|r| Some((r[1].as_f64()?, r[2].as_f64()?))).collect();
            let mut mine: Vec<Rc<Eff>> = s.effects.borrow().values().filter(|e| e.spec.cls.as_str() == cls && !e.removed.get()).cloned().collect();
            mine.sort_by_key(|e| e.handle);
            let fits = !mine.is_empty()
                && mine.len() == mine_rows.len()
                && mine.iter().zip(&mine_rows).all(|(e, (_, period))| e.period.get() > 0.0 && (e.period.get() - period).abs() < 1e-6 && fd(&e.spec.defn, Name::new("PeriodicInhibitionPolicy")).i() == 0);
            if fits {
                for (e, (delay, _)) in mine.iter().zip(&mine_rows) {
                    set_period_timer(&w, e, *delay);
                }
            }
        }
    }
    // The periodic ticks' expiry to well under a frame, where the case names the ticks (periodic_order). Timers that
    // have run since long before the fight (GE_ManaPerSecond_C, GE_DragonsClaw_HPRegen_C, etc. with
    // PeriodicInhibitionPolicy 0) drift across frame edges when placed only from millisecond-rounded fxd start times.
    // A tick in frame i fired in that frame's timer pass: its expiry lay in [C(i-1), C(i)), C the timer clock as the
    // pass advances it (each frame's delta as a float). The n-th tick after the first is n periods on; the windows
    // intersect to the first expiry, taken at their middle.
    // (NO_MANA_PHASE: off)
    if let Some(rows) = sc["periodic_order"].as_array().filter(|r| !r.is_empty() && std::env::var("NO_MANA_PHASE").is_err()) {
        let frames: Vec<f64> = sc["frames"].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default();
        let mut clock = vec![w.timer_clock.get()];
        let mut at = 0.0;
        for &t in &frames {
            let c = *clock.last().unwrap() + (t - at) as f32 as f64;
            clock.push(c);
            at = t;
        }
        // clock[i + 1] is C(i), clock[i] is C(i - 1)
        let mut wins: Vec<(f64, f64, Rc<Eff>)> = Vec::new();
        for (a, u) in units.iter() {
            let key = u["key"].as_str().unwrap_or("");
            let s = asc_of(a).unwrap();
            let mut by_cls: crate::fx::IndexMap<Name, Vec<Rc<Eff>>> = crate::fx::IndexMap::default();
            for e in s.effects.borrow().values() {
                if !e.removed.get() && e.period.get() > 0.0 && fd(&e.spec.defn, n!("PeriodicInhibitionPolicy")).i() == 0 {
                    by_cls.entry(e.spec.cls).or_default().push(e.clone());
                }
            }
            for (cls, effs) in by_cls {
                let [eff] = effs.as_slice() else { continue };
                let cls_s = cls.as_str();
                let ticks: Vec<usize> = rows
                    .iter()
                    .filter(|e| e[1].as_str() == Some(key) && e[2].as_str() == Some(cls_s) && e[3].as_bool() != Some(true))
                    .filter_map(|e| e[0].as_u64().map(|i| i as usize))
                    .filter(|&i| i + 1 < clock.len())
                    .take(12)
                    .collect();
                let min_ticks = if cls_s == "GE_ManaPerSecond_C" { 2 } else { 1 };
                if ticks.len() < min_ticks {
                    continue;
                }
                let period = eff.period.get() as f32 as f64;
                let (c0, mut lo, mut hi) = (clock[ticks[0] + 1], f64::MIN, f64::MAX);
                for &i in &ticks {
                    let n = ((clock[i + 1] - c0) / period).round();
                    lo = lo.max(clock[i] - n * period);
                    hi = hi.min(clock[i + 1] - n * period);
                }
                if lo < hi {
                    wins.push((lo, hi, eff.clone()));
                }
            }
        }
        // the first named tick is the fight's first (a tick of the start frame runs before combat begins and gives
        // nothing: none is named there). Units whose windows overlap take one shared expiry, an exact tie, so the given
        // order of the frame's executions orders them (World::pop_tied); a point inside every window of the group, at
        // the middle of their common part.
        wins.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        let mut i = 0;
        while i < wins.len() {
            let (mut lo, mut hi, mut j) = (wins[i].0, wins[i].1, i + 1);
            while j < wins.len() && wins[j].0 < hi && wins[j].1 > lo.max(wins[j].0) {
                lo = lo.max(wins[j].0);
                hi = hi.min(wins[j].1);
                j += 1;
            }
            let first = (lo + hi) / 2.0;
            for (early, late, eff) in &wins[i..j] {
                for t in eff.timers.borrow().iter() {
                    t.dead.set(true);
                }
                let e2 = eff.clone();
                let t = w.set_timer_abs(first, Box::new(move |w: &World| periodic(w, &e2)), eff.period.get());
                *t.key.borrow_mut() = Some((eff.target.owner_key(), eff.spec.cls));
                // (its own stretch, not the part it shares)
                t.loose.set((early - first, late - first));
                *eff.ptimer.borrow_mut() = Some(t.clone());
                eff.timers.borrow_mut().push(t);
            }
            i = j;
        }
    }
}

/// A case's units as they stand in a match just before their fight, against the case's numbers: every attribute that
/// differs is noted (NUMBER lines). `hold`: then the case's are laid over them, as `build` does: the effects of earlier
/// rounds, the targets, the tags, the numbers, the ability variables, the order in which each heard what.
pub fn inside_numbers(f: &Fight, sc: &J, hold: bool) {
    let (w, units) = (&*f.w, &f.units);
    told_apart(f, sc);
    let start = sc["clock"]["world"].as_f64();
    let from = |u: &J| &sc["fx_from"][u["key"].as_str().unwrap_or("")];
    w.replay_setup.set(true);
    if hold {
        crate::carried::read(w, sc);
        for (a, u) in units {
            // (when it came onto the board: the last keys of a target's choice)
            for (k, v) in [("@army_index", u["army_index"].as_i64().map(Value::Int)), ("@fielded", u["fielded"].as_f64().map(Value::Float))] {
                if let Some(v) = v {
                    a.set(Name::new(k), v);
                }
            }
            if let (Some(y), Some(e)) = (u["yaw"].as_f64(), crate::asc::actor_ext(a)) {
                let n = e.actor().unwrap();
                let (f, by) = (n.forward.get(), y.to_radians());
                let off = (f.1.atan2(f.0) - by).sin().abs().atan2((f.1.atan2(f.0) - by).cos()).to_degrees();
                if off > 0.2 {
                    note(w, || format!("FACING {} {}: {:.1} in the match, {y:.1} in the case", u["key"].as_str().unwrap_or(""), u["data"].as_str().unwrap_or(""), f.1.atan2(f.0).to_degrees()));
                    n.rot_layers.borrow_mut().clear();
                    faced(w, a, u);
                }
            }
            carry_combat_effects(w, a, &u["state"], start, from(u), sc);
        }
        // (what augments and choices of rounds this match never played left on them)
        remake_planning_effects(w, units, false, start, sc);
        targeters_from_outside(w, units);
        for (a, u) in units {
            let Some(t) = u["target"].as_str() else { continue };
            let Some((o, _)) = units.iter().find(|(_, v)| v["key"].as_str() == Some(t)) else {
                if let Some(e) = crate::asc::actor_ext(a) {
                    e.actor().unwrap().absent_target.set(Some(Name::new(t)));
                }
                continue;
            };
            if let Some(e) = crate::asc::actor_ext(a) {
                *e.actor().unwrap().target.borrow_mut() = Some(o.clone());
                e.actor().unwrap().target_round.set(i64::MIN);
                crate::asc::targeters_changed(w, o);
            }
        }
    }
    let before = w.phase.get();
    let view = sc["state_phase"].as_f64().map(|p| p as i64).filter(|&p| p != before);
    let phase_to = |p: i64| {
        w.set_phase_quiet(p);
        units.iter().for_each(|(a, _)| asc_of(a).unwrap().tags_changed(w));
    };
    if let Some(p) = view {
        crate::asc::begin_phase_view(w);
        phase_to(p);
    }
    for (a, u) in units {
        if hold {
            carry_tags(w, a, &u["state"]);
            set_recorded(w, a, &u["state"]);
        }
    }
    if view.is_some() {
        phase_to(before);
        crate::asc::end_phase_view(w);
    }
    if hold {
        units.iter().filter_map(|(a, _)| crate::asc::actor_ext(a)).for_each(|e| e.actor().unwrap().outside_targeters.set(0));
        for (a, u) in units {
            grant_history_order(a, &u["state"], start);
            listening_history_order(a, &u["state"], start, from(u));
            following_history_order(a, &u["state"], start, from(u));
            damage_history_order(w, a, &u["state"], start, &sc["told_hits"][u["key"].as_str().unwrap_or("")]);
            if let Some(asc) = asc_of(a) {
                crate::carried::set_vars(w, &asc, &sc["ability_vars"][u["key"].as_str().unwrap_or("")]);
            }
            timelines_run_on(w, a, &u["state"], start);
        }
        // (as build: the armies' ability variables, what earlier rounds' areas left)
        for (key, vars) in sc["ability_vars"].as_object().into_iter().flatten() {
            let Some(t) = key.strip_prefix("army:").and_then(|t| t.parse::<i64>().ok()) else { continue };
            let Some((first, _)) = units.iter().find(|(_, u)| u["team"].as_i64() == Some(t)) else { continue };
            if let Some(asc) = crate::natives_board::army_of(w, first).and_then(|ar| asc_of(&ar)) {
                crate::carried::set_vars(w, &asc, vars);
            }
        }
        if sc["standing_areas"].is_object() {
            let by_key = units.iter().filter_map(|(a, u)| Some((u["key"].as_str()?.to_string(), a.clone()))).collect();
            crate::natives_tft::stand_areas(w, &by_key, &sc["standing_areas"]);
        }
    }
    w.replay_setup.set(false);
}

/// The case's order of who stands before whom in the world's lists as a fight begins, and the names of the actors it
/// makes.
pub fn use_record_orders(f: &Fight, sc: &J) {
    use_record_tick_order(f, sc);
    use_first_ticks(f, sc);
    let told = sc["combat_told_first"].as_array().into_iter().flatten().filter_map(J::as_str).map(Name::new).collect();
    crate::asc::note_combat_told_first(&f.w, told);
    use_record_move_order(f, sc);
    use_record_spawns(f, sc);
}

/// What the case gives of a fight's own course, frame by frame (the order of ties, whose flight is whose, the effects
/// that end, what came from outside the board), put into the world in which it is played; before the fight's first
/// frame.
pub fn record_rows(w: &World, sc: &J, record_frames: bool) {
    // the flights the case has begun in the start frame: the setup has fired them (start_flights_named below)
    let (mut start_rows, mut older): (Vec<(Name, u64)>, Vec<(Name, u64)>) = Default::default();
    // the given periodic executions by frame (periodic_order): the timer pass breaks exact ties by them
    {
        let order = w.part::<crate::world::TickOrder>("tick order");
        let mut by = order.by_frame.borrow_mut();
        by.clear();
        let mut ids = order.ids.borrow_mut();
        ids.clear();

        let mut refresh = order.refreshes.borrow_mut();
        refresh.clear();

        let mut begins = order.overlaps.borrow_mut();
        begins.clear();
        if record_frames {

            // the given projectile spawns (proj_spawns): a projectile takes its owner's next one
            let mut spawns = order.spawns.borrow_mut();
            spawns.clear();
            for e in sc["proj_spawns"].as_array().into_iter().flatten() {
                let (Some(i), Some(u), Some(x)) = (e[0].as_i64(), e[1].as_str(), e[2].as_str()) else { continue };
                let Ok(id) = u64::from_str_radix(x, 16) else { continue };
                spawns.entry(i).or_default().push((Name::new(u), id, std::cell::Cell::new(false)));
            }
            drop(spawns);
            start_rows = sc["proj_spawns"].as_array().into_iter().flatten().filter(|e| e[0].as_i64() == Some(0) && e[3].as_bool() == Some(true)).filter_map(|e| Some((Name::new(e[1].as_str()?), u64::from_str_radix(e[2].as_str()?, 16).ok()?))).collect();
            // those in the air since before the fight: a touch of theirs stands before any spawn under their id
            {
                let mut flown: std::collections::HashMap<u64, i64> = Default::default();
                for e in sc["proj_spawns"].as_array().into_iter().flatten() {
                    if let (Some(i), Some(id)) = (e[0].as_i64(), e[2].as_str().and_then(|x| u64::from_str_radix(x, 16).ok())) {
                        flown.entry(id).or_insert(i);
                    }
                }
                for e in sc["overlap_events"].as_array().into_iter().flatten() {
                    let (Some(i), Some(o), Some(x)) = (e[0].as_i64(), e[1].as_str(), e[2].as_str()) else { continue };
                    let Some(id) = x.split('|').next().and_then(|a| u64::from_str_radix(a, 16).ok()) else { continue };
                    if flown.get(&id).is_none_or(|f| i < *f) && !older.iter().any(|y| y.1 == id) {
                        older.push((Name::new(o), id));
                    }
                }
            }
            // each projectile id's name and the movement lists by frame (proj_names / move_lists): where a joining
            // projectile stands among the fight's movers (World::move_register_named)
            {
                let mut pn = order.proj_names.borrow_mut();
                pn.clear();
                for (a, n) in sc["proj_names"].as_object().into_iter().flatten() {
                    if let (Ok(id), Some(n)) = (u64::from_str_radix(a, 16), n.as_str()) {
                        pn.insert(id, Name::new(n));
                    }
                }
                let frames: Vec<f64> = sc["frames"].as_array().into_iter().flatten().filter_map(|x| x.as_f64()).collect();
                let mut ml = order.move_lists.borrow_mut();
                ml.clear();
                for e in sc["move_lists"].as_array().into_iter().flatten() {
                    let (Some(t), Some(l)) = (e[0].as_f64(), e[1].as_array()) else { continue };
                    // the frame whose time the sample's time reaches (a list taken after that frame's walk)
                    let fi = frames.iter().position(|x| *x >= t - 1e-6).unwrap_or(frames.len()) as i64;
                    ml.push((fi, l.iter().filter_map(|x| x.as_str()).map(Name::new).collect()));
                }
                // (taken after that frame's walk: it is the next frame's order)
                *order.system_order.borrow_mut() = sc["system_order"].as_array().into_iter().flatten().filter_map(|e| {
                    let t = e[0].as_f64()?;
                    let fi = if t < -1e-6 { -1 } else { frames.iter().position(|x| *x >= t - 1e-6).unwrap_or(frames.len()) as i64 };
                    Some((fi, e[1].as_array()?.iter().filter_map(|x| x.as_str()).map(Name::new).collect()))
                }).collect();
                order.rec_names.borrow_mut().clear();
                let mut by_frame: std::collections::BTreeMap<i64, Vec<Row>> = Default::default();
                let mut by_place: Vec<(i64, u64, Name, bool)> = Vec::new();
                for e in sc["walk_rows"].as_array().into_iter().flatten().filter(|e| e[3].as_bool() != Some(true)) {
                    let (Some(i), Some(x)) = (e[0].as_i64(), e[2].as_str()) else { continue };
                    let mut it = x.split('|');
                    let (Some(Ok(id)), Some(a), Some(s)) = (it.next().map(|a| u64::from_str_radix(a, 16)), it.next(), it.next()) else { continue };
                    let at = it.next().and_then(|x| x.chars().next()).unwrap_or('?');
                    by_place.extend(it.next().map(|x| (i, id, Name::new(a), x == "F")));
                    by_frame.entry(i).or_default().push((id, Name::new(a), s.chars().next().unwrap_or(' '), at));
                }
                // an actor met again later lives on; so does a flight with a row of its own before its id is given out
                // again
                let mut last_met: std::collections::HashMap<Name, i64> = Default::default();
                let mut told_in: std::collections::HashMap<u64, Vec<i64>> = Default::default();
                for (i, r) in &by_frame {
                    last_met.extend(r.iter().filter(|x| x.2 == '+').map(|x| (x.1, *i)));
                    r.iter().for_each(|x| told_in.entry(x.0).or_default().push(*i));
                }
                let spawns = order.spawns.borrow();
                let flies_on = |id: u64, i: i64| {
                    let next = told_in[&id].iter().find(|f| **f > i);
                    next.is_some_and(|f| !(i + 1..=*f).any(|g| spawns.get(&g).is_some_and(|l| l.iter().any(|x| x.1 == id))))
                };
                let go_on = |i: i64, id: u64, u: Name| last_met.get(&u).is_some_and(|f| *f > i) && flies_on(id, i);
                *order.crossed.borrow_mut() = by_frame.iter().map(|(i, r)| (*i, crossed(r, |id, u| go_on(*i, id, u)))).filter(|x| !x.1.is_empty()).collect();
                let bound: Vec<Name> = sc["bound_order"].as_array().into_iter().flatten().filter_map(|x| x.as_str()).map(Name::new).collect();
                crate::asc::bound_in_order(w, &bound);
                crate::asc::array_rooms(w, sc["array_rooms"].as_array().into_iter().flatten().filter_map(|x| Some((Name::new(x[0].as_str()?), x[1].as_u64()? as usize, x[2].as_u64()? as usize))));
                // who stands before whom (ToldOrder): the given lists first, then what each walk's rows are sure to
                // say: its arrivals and units' own turns, and the flights touched before or after theirs, but none of a
                // flight's first step; at last what the flights' begins say (Turn::Met)
                let given = sc["given_out"].as_array().into_iter().flatten().filter_map(|x| Some((u64::from_str_radix(x[1].as_str()?, 16).ok()?, x[0].as_i64()?)));
                let lives = sc["unit_lives"].as_array().into_iter().flatten().filter_map(|x| Some((Name::new(x[1].as_str()?), x[0].as_i64()?)));
                let mut told = ToldOrder::new(given).with_lives(lives);
                let names: std::collections::HashMap<Name, u64> = pn.iter().map(|(id, n)| (*n, *id)).collect();
                let lists: Vec<Vec<Mover>> = ml
                    .iter()
                    .map(|(f, l)| {
                        let ours = l.iter().filter(|n| !matches!(n.as_str(), "" | "~"));
                        ours.map(|n| names.get(n).map_or_else(|| told.unit(*n, *f), |id| told.flight(*id, *f))).collect()
                    })
                    .collect();
                told.tell_lists(lists.into_iter());
                let rows: std::collections::BTreeMap<i64, Vec<Turn>> =
                    by_frame.into_iter().map(|(i, r)| (i, turns(&r))).collect();
                for (i, id, u, flight_first) in by_place {
                    if told.is_new(id, i) {
                        continue;
                    }
                    let (f, u) = (told.flight(id, i), told.unit(u, i));
                    told.tell(&if flight_first { [f, u] } else { [u, f] });
                }
                for (met, (i, r)) in [false, true].into_iter().flat_map(|met| rows.iter().map(move |x| (met, x))) {
                    let flight = |id: u64| (!told.is_new(id, *i)).then(|| told.flight(id, *i));
                    let whose = |t: &Turn| match t {
                        Turn::Arrived(id) => flight(*id),
                        Turn::Met(id, _) if met => flight(*id),
                        Turn::Unit(u) => Some(told.unit(*u, *i)),
                        _ => None,
                    };
                    for x in orders(r, whose, flight) {
                        told.tell(&x);
                    }
                }
                if std::env::var_os("FC_MOVEPLACE").is_some() {
                    eprintln!("TOLD {} movers, {} orders gainsaid", told.len(), told.gainsaid);
                }
                *order.told.borrow_mut() = told;
                *order.turns.borrow_mut() = rows.into_iter().collect();
            }
            {
                let (mut ov, mut met, mut parted) = (order.ovl.borrow_mut(), order.meets.borrow_mut(), order.partings.borrow_mut());
                ov.clear();
                met.clear();
                parted.clear();
                // FC_NO_GAME_ORDER (a diagnostic): the engine's own list order instead
                if std::env::var_os("FC_NO_GAME_ORDER").is_none() {
                    for e in sc["overlap_events"].as_array().into_iter().flatten() {
                        let (Some(i), Some(x)) = (e[0].as_i64(), e[2].as_str()) else { continue };
                        let mut it = x.split('|');
                        let (Some(ad), Some(a), Some(s)) = (it.next(), it.next(), it.next()) else { continue };
                        let Ok(id) = u64::from_str_radix(ad, 16) else { continue };
                        // a row after its frame's combat update start counts from the next frame's timers on
                        let late = it.next() == Some("u");
                        let _ = late;
                        ov.entry(id).or_default().push((i, Name::new(a), s == "+"));
                        if s == "+" {
                            met.entry(i).or_default().push((id, Name::new(a), std::cell::Cell::new(false)));
                        } else {
                            parted.entry(i).or_default().push((id, Name::new(a)));
                        }
                    }
                }
                drop(ov);
                let mut fl = order.flickers.borrow_mut();
                fl.clear();
                if false {
                if std::env::var_os("FC_FLICKER").is_some() {
                    for e in sc["overlap_flickers"].as_array().into_iter().flatten() {
                        let (Some(i), Some(x), Some(a)) = (e[0].as_i64(), e[1].as_str(), e[2].as_str()) else { continue };
                        let Ok(id) = u64::from_str_radix(x, 16) else { continue };
                        fl.entry(i).or_default().push((id, Name::new(a)));
                    }
                }
                }
            }
            crate::carried::casts_elsewhere(&w, sc);
            // the armies refreshed from outside the fight (army_refreshes), at their frame's start
            for e in sc["army_refreshes"].as_array().into_iter().flatten() {
                let (Some(i), Some(t)) = (e[0].as_i64(), e[1].as_i64()) else { continue };
                refresh.entry(i).or_default().push(t);
            }
            // effects from outside the fight (foreign_effects), at their frame's start
            let mut foreign = order.foreign.borrow_mut();
            foreign.clear();
            for e in sc["foreign_effects"].as_array().into_iter().flatten() {
                let (Some(i), Some(u), Some(c), Some(l)) = (e[0].as_i64(), e[1].as_str(), e[2].as_str(), e[3].as_f64()) else { continue };
                foreign.entry(i).or_default().push((Name::new(u), Name::new(c), l));
            }
            let runs = sc["run_order"].as_array().filter(|a| !a.is_empty()).or(sc["periodic_order"].as_array());
            let mut targets = order.targets.borrow_mut();
            targets.clear();
            for e in runs.into_iter().flatten() {
                let (Some(i), Some(u), Some(c)) = (e[0].as_i64(), e[1].as_str(), e[2].as_str()) else { continue };
                targets.entry(i).or_default().push(Name::new(e[5].as_str().unwrap_or("")));
                by.entry(i).or_default().push((Name::new(u), Name::new(c), std::cell::Cell::new(false)));
                ids.entry(i).or_default().push(e[4].as_i64().unwrap_or(0));
            }

            // the given begin overlaps by frame: a projectile's begins found in one update go in their order
            // (TickOrder::order_begins)
            for e in sc["overlap_order"].as_array().into_iter().flatten() {
                let (Some(i), Some(o), Some(a)) = (e[0].as_i64(), e[1].as_str(), e[2].as_str()) else { continue };
                // FC_OVLROWS=A,B (stderr, a diagnostic): the given begin-overlap rows of frames A..B (owner, actor)
                if std::env::var("FC_OVLROWS").ok().and_then(|v| v.split_once(',').map(|(x, y)| (x.parse::<i64>().unwrap(), y.parse::<i64>().unwrap()))).map_or(false, |(x, y)| i >= x && i <= y) {
                    eprintln!("OVLROW f{} {} {} {}", i, o, a, sc["id"].as_str().unwrap_or(""));
                }
                begins.entry(i).or_default().push((Name::new(o), Name::new(a), std::cell::Cell::new(false)));
            }
        }
    }
    crate::natives_tft::start_flights_named(w, &start_rows, &older);
    // When this board was the last active combat of the round, the round goes from phase 9 into phase 10 (Ceremony)
    // right after the combat finishes, stripping all ActivePhases=512 / LastPhaseBeforeUnapply=9 effects (e.g.
    // GE_Thresh19_LowerMaxHealth_C, GE_Thresh19_GainMaxHealth_C, GE_OvertimeBuff_C, GE_OvertimeBuffCCImmune_C,
    // GE_Virtuosos19_Captivate_C, GE_Virtuosos19_ApplyTickDA_C). Boards that finish early stay in phase 9 while other
    // boards fight.
    if record_frames {
        crate::flights::flights(w).play_beside(w, &sc["flights_elsewhere"]);
        let ends = w.part::<crate::natives_tft::RecordedEnds>("recorded move ends");
        let mut ends = ends.0.borrow_mut();
        ends.clear();
        for e in sc["move_ends"].as_array().into_iter().flatten() {
            if let (Some(f), Some(k), Some(x), Some(y)) = (e[0].as_i64(), e[1].as_str(), e[2].as_f64(), e[3].as_f64()) {
                // (its height above the board, where the case has one)
                let z = e[4].as_f64().map(|z| z - crate::natives_board::BOARD_Z);
                ends.entry(Name::new(k)).or_default().push((f, (x, y), z));
            }
        }
    }
    if record_frames {
        let rows = sc["last_removals"].as_array().into_iter().flatten().filter_map(|e| Some((e[0].as_i64()?, Name::new(e[1].as_str()?), Name::new(e[2].as_str()?), e[3].as_u64().unwrap_or(0) as usize)));
        *w.part::<crate::world::PhaseEnds>("phase ends").0.borrow_mut() = rows.collect();
    }
    if record_frames {
        let named = |l: &J| l.as_array().into_iter().flatten().filter_map(|e| Some((Name::new(e[0].as_str()?), Name::new(e[1].as_str()?)))).collect();
        let rows = sc["death_rows"].as_array().into_iter().flatten().filter_map(|r| Some((r[0].as_i64()?, named(&r[1]))));
        *w.part::<crate::world::DeathRows>("death rows").0.borrow_mut() = rows.collect();
        let rows = sc["twin_rows"].as_array().into_iter().flatten().filter_map(|r| Some((r[0].as_i64()?, named(&r[1]))));
        *w.part::<crate::latent::TwinRows>("twin rows").0.borrow_mut() = rows.collect();
    }
}

/// Run the fight: the case's own frame times first when `record_frames`, then 1/30 s; `hook` after every frame. Stops
/// when the fight is over, at its time limit, or once `until` seconds have passed since its start.
pub fn run(f: &Fight, sc: &J, record_frames: bool, until: Option<f64>, hook: &mut dyn FnMut(&World, &Board)) {
    let (w, board) = (&f.w, &f.board);
    // a fight with a complete list of given draws also stops at the first draw that is not in it (draw_audit.rs)
    let past = |w: &World| until.is_some_and(|u| w.now.get() - board.start.get() >= u - 1e-9) || crate::draw_audit::stopped(w);
    // FE_STEP=f64 / f32 (a diagnostic): every frame 1/30 s (no given frame list), as a double or as a float
    static FE_STEP: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let forced = FE_STEP.get_or_init(|| std::env::var("FE_STEP").ok());
    let step = if forced.as_deref() == Some("f32") { (1.0f32 / 30.0) as f64 } else { 1.0 / 30.0 };
    let record_frames = record_frames && forced.is_none();
    // A case marked "first_update_in_start_frame" takes the start frame's combat update at the start instant, after the
    // setup, and every later frame runs the round's tick before the combat update. Without the mark the update comes
    // one frame later.
    w.round_tick_first.set(sc["first_update_in_start_frame"].as_bool() == Some(true));
    if w.round_tick_first.get() {
        w.start_frame_update(std::slice::from_ref(board));
    }
    let limit = ((w.phase_length + w.overtime_length) / step) as i64 + 2;
    let mut frames = 0;
    let own: Vec<f64> = if record_frames { sc["frames"].as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).collect()).unwrap_or_default() } else { Vec::new() };
    let mut at = 0.0;
    record_rows(w, sc, record_frames);
    let ends_phase = sc["record"]["ends_combat_phase"].as_bool() == Some(true);
    w.part::<crate::world::OthersFight>("others fight").0.set(!ends_phase);
    let resolved = std::cell::Cell::new(false);
    let maybe_exit_phase = |w: &World, board: &crate::world::Board| {
        if board.ended.get() && !resolved.replace(true) {
            let mut armies: Vec<(i64, ObjRef)> = board.armies.borrow().iter().map(|(t, a)| (*t, a.clone())).collect();
            armies.sort_by_key(|x| x.0);
            crate::natives_results::fight_result(w, &armies, board.winner.get());
        }
        if ends_phase && board.state.get() == 2 && w.phase.get() == crate::world::PHASE_COMBAT {
            let pass_before = crate::events::set_pass("phase exit");
            w.set_phase(crate::world::PHASE_CEREMONY); // (its end takes the board apart: World::end_all_combats)
            crate::events::set_pass(pass_before);
        }
    };
    maybe_exit_phase(w, board);
    for (k, &t) in own.iter().enumerate() {
        if board.state.get() != 1 || t > w.phase_length + w.overtime_length + 1.0 || past(w) {
            break;
        }
        if t > at {
            w.part::<crate::world::TickOrder>("tick order").cur.set(k as i64);
            w.tick(t - at);
            settle_remade(w);
            maybe_exit_phase(w, board);
            at = t;
            hook(w, board);
        }
    }
    while board.state.get() == 1 && frames < limit && (own.is_empty() || at + step * frames as f64 <= w.phase_length + w.overtime_length + 1.0) && !past(w) {
        w.tick(step);
        settle_remade(w);
        maybe_exit_phase(w, board);
        frames += 1;
        hook(w, board);
    }
}

/// [winner (0 the home side, 1, null), units left of side 0, of side 1, health left of side 0, of side 1, seconds]
pub fn outcome(f: &Fight) -> J {
    let (w, board, units) = (&f.w, &f.board, &f.units);
    let mut left = [0i64; 2];
    let mut health = [0f64; 2];
    for (a, u) in units.iter() {
        let x = a.ext_ref().unwrap();
        let act = x.actor().unwrap();
        let hp = asc_of(a).unwrap().value(Name::new("Health"));
        if !act.left.get() && hp > 0.0 {
            let side = (u["team"].as_i64().unwrap_or(0) as usize).min(1);
            left[side] += 1;
            health[side] += hp;
        }
    }
    let winner = if board.state.get() == 2 { board.winner.get() } else { None };
    json!([winner, left[0], left[1], health[0], health[1], w.now.get() - board.start.get()])
}


/// The case played to its end once with this seed (FRAMES=record: on the case's own frame times first).
pub fn play(image: &Rc<Image>, sc: &J, seed: u64) -> J {
    // RECORD_CRITS=1: the given draws; else the seed's
    let f = if std::env::var("RECORD_CRITS").map_or(false, |v| v == "1") {
        let f = setup(image, sc, seed);
        use_record_crits(&f, sc);
        f
    } else {
        setup_own_draws(image, sc, seed)
    };
    run(&f, sc, std::env::var("FRAMES").map_or(false, |v| v == "record"), None, &mut |_, _| {});
    if f.board.state.get() == 1 {
        f.board.force_resolve(&f.w);
    }
    outcome(&f)
}

/// The unit's abilities in the order they were given before the fight. An ability an effect grants is given at the
/// effect's add (TFTAbilitiesEffectComponent) and taken at its removal, and the trigger lists keep that order: the
/// order of the granting effects' latest applications, which the case's state holds as each instance's start (fxd
/// [start, ...]: a trait's effect is applied again as the trait count changes, an item's at its equip). The setup makes
/// them in its own order (items at the unit's make, traits, augments), so they are put in order here, for the combat
/// start's Combat.Event.Passive.
/// Key: the abilities no effect granted first (given at the unit's make), in their order; then each effect-granted one
/// by its effect's given start (the k-th live instance of a class takes the k-th earliest start); last those whose
/// effect the case does not hold before the start (made at the start or by the setup alone), in their order. One
/// effect's own abilities keep the order of its GrantAbilityConfigs; effects of one start keep the setup's order.
pub fn grant_history_order(a: &ObjRef, st: &J, start: Option<f64>) {
    let s = asc_of(a).unwrap();
    let mut effs: Vec<Rc<Eff>> = s.effects.borrow().values().filter(|e| !e.removed.get() && !e.granted.borrow().is_empty()).cloned().collect();
    if effs.is_empty() {
        return;
    }
    effs.sort_by_key(|e| e.handle);
    let mut taken: crate::fx::HashMap<Name, usize> = Default::default();
    let mut when: Vec<(Rc<crate::asc::AbilitySpec>, f64)> = Vec::new();
    for e in &effs {
        let mut starts: Vec<f64> = st["fxd"][e.spec.cls.as_str()]
            .as_array()
            .map(|r| r.iter().filter(|x| began_before_start(x, start)).filter_map(|x| x.get(0).and_then(|v| v.as_f64())).collect())
            .unwrap_or_default();
        starts.sort_by(f64::total_cmp);
        let k = taken.entry(e.spec.cls).or_insert(0);
        let mut t = starts.get(*k).copied().unwrap_or(f64::INFINITY);
        *k += 1;
        // an effect inhibited while Damage.Status.Dead (its OngoingTagRequirements ignore it: GE_Evenshroud_ApplyGA_C)
        // returns into force when the unit is revived and gives its abilities again then: the revival's moment
        // ("revived") is its key when later
        if let Some(r) = st.get("revived").and_then(|v| v.as_f64()) {
            if e.spec.requirements(crate::asc::REQ_ONGOING).1.contains(&n!("Damage.Status.Dead")) {
                t = t.max(r);
            }
        }
        for g in e.granted.borrow().iter() {
            when.push((g.clone(), t));
        }
    }
    let specs: Vec<Rc<crate::asc::AbilitySpec>> = s.specs.borrow().clone();
    let mut keyed: Vec<(f64, usize, Rc<crate::asc::AbilitySpec>)> = specs
        .into_iter()
        .enumerate()
        .map(|(i, sp)| (when.iter().find(|(g, _)| Rc::ptr_eq(g, &sp)).map_or(f64::NEG_INFINITY, |x| x.1), i, sp))
        .collect();
    keyed.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
    s.set_spec_order(keyed.into_iter().map(|x| x.2).collect());
}

/// The abilities that listen to a unit's damages hear one last bound first, and one that starts as it is granted or its
/// item is equipped binds then, for the unit's life: in the order of the starts the case's state holds, not in the
/// setup's (items, then traits). An ability given at the unit's make came first; an item's came with the first of the
/// item's effects on the unit. One that another event starts, or whose effect waits for a phase or a tag, keeps its
/// place.
/// The starts do not tell all: one that goes leaves its place to the last one bound (asc.rs Multicast), and who went
/// before the fight is in no row of its state. So where the fight's own hits always show two of them the other way
/// round (`told`), they stand so.
pub fn damage_history_order(w: &World, a: &ObjRef, st: &J, start: Option<f64>, told: &J) {
    let s = asc_of(a).unwrap();
    let waits: Vec<_> = w.part::<crate::natives_gas::DamageWaits>("damage waits").0.borrow().iter().filter_map(|x| x.upgrade()?.bound()).filter(|x| Rc::ptr_eq(&x.0, &s)).collect();
    if waits.len() < 2 {
        return;
    }
    let mut effs: Vec<Rc<Eff>> = s.effects.borrow().values().filter(|e| !e.removed.get()).cloned().collect();
    effs.sort_by_key(|e| e.handle);
    let mut taken: crate::fx::HashMap<Name, usize> = Default::default();
    let mut began: Vec<(Rc<Eff>, f64)> = Vec::new();
    for e in effs {
        let rows = st["fxd"][e.spec.cls.as_str()].as_array().into_iter().flatten().filter(|x| began_before_start(x, start));
        let mut starts: Vec<f64> = rows.filter_map(|x| x[0].as_f64()).collect();
        starts.sort_by(f64::total_cmp);
        let k = taken.entry(e.spec.cls).or_insert(0);
        began.extend(starts.get(*k).map(|t| (e.clone(), *t)));
        *k += 1;
    }
    let at_once = [n!("Ability.Event.Granted"), n!("Item.Event.Equip")];
    let gives: Vec<(crate::asc::DamageListener, Rc<std::collections::HashSet<Name>>)> = waits.iter().map(|(_, f, ab)| (f.clone(), w.image.named_classes(ab.spec.cls))).collect();
    let mut when: Vec<(crate::asc::DamageListener, f64)> = waits
        .into_iter()
        .filter_map(|(_, f, ability)| {
            let triggers = ability.spec.triggers.borrow();
            if triggers.is_empty() || !triggers.iter().all(|t| at_once.contains(t)) {
                return None;
            }
            let its = ability.asc();
            if !Rc::ptr_eq(&its, &s) {
                crate::items::item_of(&its.owner())?;
                let of_item = began.iter().filter(|x| x.0.spec.source.as_ref().is_some_and(|i| Rc::ptr_eq(i, &its)));
                return of_item.map(|x| x.1).min_by(f64::total_cmp).map(|t| (f, t));
            }
            let by = s.effects.borrow().values().find(|e| e.granted.borrow().iter().any(|g| Rc::ptr_eq(g, &ability.spec))).cloned();
            let Some(by) = by else { return Some((f, f64::NEG_INFINITY)) };
            let waits = by.spec.requirements(crate::asc::REQ_ONGOING);
            if !waits.0.is_empty() || !waits.1.is_empty() || by.spec.comps().iter().any(|c| c.cls == n!("TFTRestrictToPhaseGameplayEffectComponent")) {
                return None;
            }
            began.iter().find(|x| Rc::ptr_eq(&x.0, &by)).map(|x| (f, x.1))
        })
        .collect();
    when.sort_by(|x, y| x.1.total_cmp(&y.1));
    let told: Vec<(Name, Name)> = told.as_array().into_iter().flatten().filter_map(|p| Some((Name::new(p[0].as_str()?), Name::new(p[1].as_str()?)))).collect();
    let of = |f: &crate::asc::DamageListener| gives.iter().find(|x| Rc::ptr_eq(&x.0, f)).map(|x| x.1.clone()).unwrap_or_default();
    // (x is heard before y: each gives an effect the other does not, and x's always came first)
    let before = |x: &crate::asc::DamageListener, y: &crate::asc::DamageListener| {
        let (x, y) = (of(x), of(y));
        let only = |a: &std::collections::HashSet<Name>, b: &std::collections::HashSet<Name>, e: &Name| a.contains(e) && !b.contains(e);
        let says = |x, y| told.iter().any(|(a, b)| only(x, y, a) && only(y, x, b));
        says(&*x, &*y) && !says(&*y, &*x)
    };
    // the one heard first stands behind the other (the last bound is told first)
    for i in 1..when.len() {
        for j in (0..i).rev() {
            if before(&when[j].0, &when[i].0) {
                let x = when.remove(j);
                when.insert(i, x);
                break;
            }
        }
    }
    when.iter_mut().enumerate().for_each(|(i, x)| x.1 = i as f64);
    for side in ["deal", "take"] {
        s.damage_listeners.side(side).in_order(&|f| when.iter().find(|x| Rc::ptr_eq(&x.0, f)).map(|x| x.1));
    }
}

/// The unit's effects that watch tags hear a tag last bound first, and each binds as it is applied (bind_requirements):
/// in the order of the starts the case's state holds, as the abilities above. Those of one instant (what a unit takes
/// as it comes to the board) stand by their applications' places in the log (`from`, the unit's "fx_from").
pub fn listening_history_order(a: &ObjRef, st: &J, start: Option<f64>, from: &J) {
    let s = asc_of(a).unwrap();
    let applied = applied_in_the_match(&s, st, start, from, &|e| e.tag_bind.borrow().is_some());
    let when: Vec<(*const (), (f64, u64))> = applied.iter().filter_map(|(e, t)| Some((Rc::as_ptr(&e.tag_bind.borrow().as_ref()?.0) as *const (), *t))).collect();
    s.tags.bound_in_order(&|f| when.iter().find(|x| x.0 == Rc::as_ptr(f) as *const ()).map(|x| x.1));
}

/// The unit's effects that follow one of its attributes (their magnitudes capture it) are told of its change in the
/// order they registered, the first one first (asc::register_captures puts one at the end at each application): in the
/// order of the match's applications, as above, not in the setup's (items, then traits). One the case does not know
/// keeps its place.
pub fn following_history_order(a: &ObjRef, st: &J, start: Option<f64>, from: &J) {
    let s = asc_of(a).unwrap();
    let applied = applied_in_the_match(&s, st, start, from, &|e| !e.links.borrow().is_empty());
    let when = |e: &Rc<Eff>| applied.iter().find(|x| Rc::ptr_eq(&x.0, e)).map(|x| x.1);
    for list in s.dependents.borrow_mut().values_mut() {
        let slots: Vec<usize> = (0..list.len()).filter(|&i| when(&list[i]).is_some()).collect();
        let mut known: Vec<Rc<Eff>> = slots.iter().map(|&i| list[i].clone()).collect();
        known.sort_by(|x, y| when(x).partial_cmp(&when(y)).unwrap());
        for (i, e) in slots.into_iter().zip(known) {
            list[i] = e;
        }
    }
}

/// The unit's effects `of` this kind that the case's state holds since before the fight, each with the start it has
/// there and the place of its application in the log (0: none there).
fn applied_in_the_match(s: &Rc<crate::asc::AscN>, st: &J, start: Option<f64>, from: &J, of: &dyn Fn(&Rc<Eff>) -> bool) -> Vec<(Rc<Eff>, (f64, u64))> {
    let mut effs: Vec<Rc<Eff>> = s.effects.borrow().values().filter(|e| !e.removed.get() && of(e)).cloned().collect();
    effs.sort_by_key(|e| e.handle);
    let mut taken: crate::fx::HashMap<Name, usize> = Default::default();
    let mut when: Vec<(Rc<Eff>, (f64, u64))> = Vec::new();
    for e in &effs {
        let cls = e.spec.cls.as_str();
        let mut rows: Vec<&J> = st["fxd"][cls].as_array().into_iter().flatten().filter(|x| x[0].is_number() && began_before_start(x, start)).collect();
        rows.sort_by(|x, y| x[0].as_f64().unwrap_or(0.0).total_cmp(&y[0].as_f64().unwrap_or(0.0)));
        let k = taken.entry(e.spec.cls).or_insert(0);
        if let Some(t) = rows.get(*k).and_then(|x| x[0].as_f64()) {
            // (without its application in the log it stands where the setup has it: before those of its instant)
            let place = from[cls].as_array().and_then(|l| application_of(l, &rows, *k)).filter(|x| x.1).and_then(|x| x.0[2].as_u64());
            when.push((e.clone(), (t, place.unwrap_or(0))));
        }
        *k += 1;
    }
    when
}

/// The target effects a unit's passive registered at an earlier fight's start and holds still (Pyke's, Vladimir's and
/// K/DA Akali's: a script with a PassiveTargetRule and the handle it keeps, TargetEffectwithSpec). The registration
/// outlives the round: the next enemies take its effect as their army comes, and the passive takes it off everybody
/// when it registers anew at the fight's start (RemoveOldTargetEffectWithSpec). That works for Pyke's alone, one run
/// from its grant on: Vladimir's and Akali's run anew at each fight (Combat.Event.Passive) and are made anew for each
/// run (InstancingPolicy 2), so the handle they ask is empty (Akali's does not ask): theirs stay and add up, one more a
/// fight. A fight played alone has no earlier round: where the case shows such an effect on a unit before the fight,
/// its giver's registrations are made here as his script makes them, as many as one unit carries of him. Laid on
/// without them (carry_combat_effects), nothing would take the effects off again.
fn renew_watchers(w: &World, units: &[(ObjRef, J)], sc: &J) {
    let (rule, handle) = (n!("PassiveTargetRule"), n!("TargetEffectwithSpec"));
    let native = |name: &str, on: Option<&ObjRef>, args: &[Value]| {
        let name = Name::new(name);
        w.vm.natives.get(&name).map_or(Value::None, |f| f(w, &crate::vm::Ctx { obj: on.cloned(), caller: None, name }, args))
    };
    let start = sc["clock"]["world"].as_f64();
    let mut givers: Vec<(Name, Rc<crate::asc::AscN>, usize)> = Vec::new();
    for (a, u) in units {
        let Some(fxd) = u["state"]["fxd"].as_object() else { continue };
        for (cls, rows) in fxd.iter().filter(|x| x.0.ends_with("Watcher_C")) {
            let before: Vec<&J> = rows.as_array().into_iter().flatten().filter(|e| began_before_start(e, start)).collect();
            let mut here: Vec<Rc<crate::asc::AscN>> = Vec::new();
            for k in 0..before.len() {
                let Some(g) = giver_of(w, a, cls, &sc["fx_from"][u["key"].as_str().unwrap_or("")], sc, &before, k) else { continue };
                here.push(g.clone());
                let n = here.iter().filter(|x| Rc::ptr_eq(x, &g)).count();
                match givers.iter_mut().find(|(c, x, _)| c.as_str() == cls.as_str() && Rc::ptr_eq(x, &g)) {
                    Some(x) => x.2 = x.2.max(n),
                    None => givers.push((Name::new(cls), g, 1)),
                }
            }
        }
    }
    // (each giver's own: two Pykes of a side have one each)
    for (name, giver, n) in givers {
        // (the run of an earlier fight, for one made anew for each: its own object, gone since)
        let passive = giver.specs.borrow().iter().find(|x| x.defaults.contains_key(&rule) && x.defaults.contains_key(&handle)).cloned();
        let Some(passive) = passive else { continue };
        let level = passive.level.get();
        let running = passive.instances.borrow().first().cloned();
        let passive = running.unwrap_or_else(|| crate::asc::AbilityN::new(w, &giver, &passive));
        let owner = giver.owner();
        let Some(army) = crate::natives_board::army_of(w, &owner) else { continue };
        for _ in 0..n {
            let spec = native("GameplayAbility::MakeOutgoingGameplayEffectSpec", Some(&passive), &[Value::Class(name), Value::Float(level as f64)]);
            let made = native("TFTTargetLibrary::RegisterTargetEffectWithSpec", None, &[Value::Obj(army.clone()), Value::Obj(owner.clone()), passive.get_n(rule), spec]);
            if std::env::var("FE_REMADE").is_ok() {
                eprintln!("registered again {name} of {}: {}", unit_key(&giver.owner()), crate::py::pstr(&made));
            }
            passive.set(handle, made);
        }
    }
}

/// Effects a unit carries from earlier rounds that only count in combat: infinite, and limited by a
/// TFTRestrictToPhaseGameplayEffectComponent to phases other than the planning and arrival (7, 8), so the given numbers
/// before the fight do not show them and the setup does not make them (the Slayer emblem's 3% OutgoingDamageMultiplier
/// a stack, never taken off). As many instances as the case's list before the fight holds (its `fxd` entries: [start,
/// level, ...]) and the unit lacks, at their level, from who gave them (giver_of). Only instances begun before the
/// fight's start instant (began_before_start).
fn carry_combat_effects(w: &World, a: &ObjRef, st: &J, start: Option<f64>, from: &J, sc: &J) {
    let Some(fxd) = st.get("fxd").and_then(|v| v.as_object()) else { return };
    let s = asc_of(a).unwrap();
    for (cls, entries) in fxd {
        let Some(list) = entries.as_array() else { continue };
        let name = Name::new(cls);
        let defaults = w.image.class_defaults(name);
        if defaults.get(&n!("DurationPolicy")).map_or(0, |v| v.i()) != 1 {
            continue;
        }
        let comps = defaults.get(&n!("GEComponents")).map(|v| v.items()).unwrap_or_default();
        let combat_only = comps.iter().any(|c| {
            c.as_obj().map_or(false, |o| {
                o.cls == n!("TFTRestrictToPhaseGameplayEffectComponent") && {
                    let phases = o.get_n(n!("ActivePhases")).i();
                    phases != 0 && (phases >> crate::world::PHASE_DEPARTURE) & 1 == 0 && (phases >> crate::world::PHASE_ARRIVAL) & 1 == 0
                }
            })
        });
        if !combat_only {
            continue;
        }
        let before: Vec<&J> = list.iter().filter(|e| began_before_start(e, start)).collect();
        let have = s.effects.borrow().values().filter(|e| e.spec.cls == name && !e.removed.get()).count();
        for (k, e) in before.iter().enumerate().skip(have) {
            let level = e.get(1).and_then(|v| v.as_f64()).unwrap_or(1.0);
            match giver_of(w, a, cls, from, sc, &before, k) {
                Some(src) => {
                    let spec = src.make_spec(w, name, level, None);
                    crate::asc::apply_spec(w, &spec, Some(&s));
                }
                None => {
                    s.apply_to_self(w, name, level, 1, None);
                }
            }
        }
    }
}

/// Who gave the unit the k-th of the instances (`rows`) of an effect it carries into the fight (carry_combat_effects,
/// remake_planning_effects): the instigator of the application that made it (application_of), as the case names it
/// (fx_from): a unit of this fight, or a trait's or an augment's actor by its data (TFTTrait_N, TFTAugment_N) on the
/// side its army has (without a named army: the unit's own side first), or an army. The effect's granted abilities read
/// it (GetGrantedByEffectContext's instigator): Vladimir's GE_Vladimir19_EnemyShredWatcher_C on his enemies, whose
/// trackers send him EnemyShredded and he captivates. And an effect that captures an attribute of its source reads that
/// source's: GE_EarlyLearningsStacking_C's AbilityPower += source GenericCalc1, given to a Nasus by himself, would run
/// to infinity, since his GenericCalc1 = AbilityPower x SelfHPSAP. None, and the unit itself stands in, only where the
/// case lacks the giver: it is no actor of this fight (an item, a unit of an earlier one); each is noted ("GIVER",
/// SetupNotes).
fn giver_of(w: &World, a: &ObjRef, cls: &str, from: &J, sc: &J, rows: &[&J], k: usize) -> Option<Rc<crate::asc::AscN>> {
    let team_of = |o: &ObjRef| o.ext_ref().and_then(|x| x.actor().map(|e| e.team.get()));
    let team = team_of(a)?;
    let found = from[cls].as_array().and_then(|l| application_of(l, rows, k));
    let key = found.and_then(|x| x.0[0].as_str());
    if let (Some(k), Some((_, false))) = (key, found) {
        note(w, || format!("GIVER {} {cls}: the case has no application at the time it began; the giver of another one stands in, {k}", unit_key(a)));
    }
    let unit = key.and_then(|k| {
        let b = a.ext_ref().and_then(|x| x.actor().and_then(|e| e.board()))?;
        let u = b.all_units().into_iter().find(|u| asc_of(u).is_some_and(|t| t.owner_key().as_str() == k));
        u
    });
    if let Some(u) = unit {
        return asc_of(&u);
    }
    // a trait's or an augment's actor, or an army itself (the forms Sona's manager gives her), under its name in the
    // engine ("givers": "DA_X@side", "Army_side")
    if let Some(name) = key.and_then(|k| sc["givers"][k].as_str()) {
        let armies: Vec<ObjRef> = a.ext_ref().and_then(|x| x.actor().and_then(|e| e.board())).map(|b| b.armies.borrow().values().cloned().collect()).unwrap_or_default();
        let found = w.actors.borrow().iter().chain(armies.iter()).filter_map(asc_of).find(|s| s.owner_key().as_str() == name);
        if found.is_some() {
            return found;
        }
    }
    let of = |cls: Name| -> Vec<ObjRef> { w.actors.borrow().iter().filter(|o| o.cls == cls).cloned().collect() };
    if let Some(data) = key.and_then(|k| sc["holder_data"][k].as_str()) {
        let named = |o: &&ObjRef| o.ext_ref().is_some_and(|x| x.actor().is_some_and(|e| e.data.borrow().as_ref().is_some_and(|d| d.name.as_str() == data)));
        let list = of(if key.is_some_and(|k| k.starts_with("TFTTrait_")) { n!("TFTTrait") } else { n!("TFTAugment") });
        let mine = list.iter().filter(named).find(|o| team_of(o) == Some(team)).or_else(|| list.iter().find(named));
        if let Some(o) = mine {
            return asc_of(o);
        }
    }
    let by = if key.map_or(true, |k| k.starts_with("TFTAugment_")) { augment_by_name(&of(n!("TFTAugment")).into_iter().filter(|o| team_of(o) == Some(team)).collect::<Vec<_>>(), cls) } else { None };
    if by.is_none() {
        note(w, || format!("GIVER {} {cls}: the case has {}; the unit itself stands in", unit_key(a), key.unwrap_or("none")));
    }
    by
}

/// The application ([instigator, time]) that made the k-th of an effect's instances (rows [start, level, ...]): the
/// nearest to the time the instance began, the instances of one instant in their order; one that stacked onto an
/// instance later came after its start and is not it. The times can lie a frame or more off, so up to a quarter of a
/// second apart is the same. Without a time: the last as many applications as there are instances, in order. The same
/// with a time when none lies near it, but that is a guess: the flag is false then.
fn application_of<'a>(list: &'a [J], rows: &[&J], k: usize) -> Option<(&'a J, bool)> {
    let mut sure = true;
    if let Some(t) = rows.get(k).and_then(|r| r[0].as_f64()) {
        let best = list.iter().filter_map(|x| x[1].as_f64()).filter(|y| (y - t).abs() < 0.25).min_by(|x, y| (x - t).abs().total_cmp(&(y - t).abs()));
        let then: Vec<&J> = list.iter().filter(|x| best.is_some_and(|b| x[1].as_f64().is_some_and(|y| (y - b).abs() < 1.0 / 60.0))).collect();
        if !then.is_empty() {
            let same: Vec<usize> = (0..rows.len()).filter(|&i| rows[i][0].as_f64().is_some_and(|y| (y - t).abs() < 1.0 / 60.0)).collect();
            let place = same.iter().position(|&i| i == k).unwrap_or(0);
            return then.get((then.len() + place).saturating_sub(same.len())).copied().or(then.last().copied()).map(|x| (x, true));
        }
        sure = !list.iter().any(|x| x[1].is_number());
    }
    list.get((list.len() + k).checked_sub(rows.len())?).map(|x| (x, sure))
}

#[cfg(test)]
mod giver_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_instance_has_the_giver_of_the_time_it_began() {
        let who = |list: &J, rows: &J, k: usize| {
            let rows: Vec<&J> = rows.as_array().unwrap().iter().collect();
            application_of(list.as_array().unwrap(), &rows, k).map(|x| x.0[0].as_str().unwrap().to_string())
        };
        // applications with times, none near the instance's: another one's giver, and said so
        let (list, row) = (json!([["a", 10.0], ["b", 20.0]]), json!([15.0, 1.0]));
        assert_eq!(application_of(list.as_array().unwrap(), &[&row], 0).map(|x| (x.0[0].as_str().unwrap(), x.1)), Some(("b", false)));
        // three applications, the last one's instance is gone again: each of the two held has its own giver
        let list = json!([["a", 10.0], ["b", 20.0], ["c", 30.0]]);
        let rows = json!([[10.001, 1.0], [20.0, 1.0]]);
        assert_eq!((who(&list, &rows, 0).as_deref(), who(&list, &rows, 1).as_deref()), (Some("a"), Some("b")));
        // the clock a frame off
        let rows = json!([[9.967, 1.0], [19.967, 1.0]]);
        assert_eq!((who(&list, &rows, 0).as_deref(), who(&list, &rows, 1).as_deref()), (Some("a"), Some("b")));
        // two of one instant, in their order
        let list = json!([["a", 10.0], ["b", 10.0]]);
        let rows = json!([[10.0, 1.0], [10.0, 1.0]]);
        assert_eq!((who(&list, &rows, 0).as_deref(), who(&list, &rows, 1).as_deref()), (Some("a"), Some("b")));
        // no times: the last as many, in order; one that began before the first of the list has no giver
        let list = json!([["a", null], ["b", null], ["c", null]]);
        let rows = json!([[1.0, 1.0], [2.0, 1.0]]);
        assert_eq!((who(&list, &rows, 0).as_deref(), who(&list, &rows, 1).as_deref()), (Some("b"), Some("c")));
        let rows = json!([[1.0, 1.0], [2.0, 1.0], [3.0, 1.0], [4.0, 1.0]]);
        assert_eq!((who(&list, &rows, 0), who(&list, &rows, 3).as_deref()), (None, Some("c")));
    }
}

/// What the setup had to settle by itself, a line each, the unit's key and the effect's class first:
/// - SURPLUS: the setup made more instances of a class than the case holds before the fight, or a class it does not
/// hold;
/// - DEDUPE: an instance the engine made in the setup or the fight's first second took a remade one's place (the count
/// stays the given one, so one application too many shows nowhere else);
/// - LEFT OFF: a held effect that is not made again (it gives an ability that starts at its grant, or an item);
/// - GIVER: the case does not name who gave a held effect, or names nobody at the time it began;
/// - COUNT of a unit: how many the numbers hold that target it is taken from the fight's first recount (REFUSED: it
/// says a number the log does not bear out, and the rule's stands);
/// - COUNT of a trait: a trait's given count is below what the units on the board make (one put there after the
/// planning): the given one is played.
/// The numbers set_recorded puts right are not among them: patch_lines gives those. FE_REMADE=1: on stderr as they
/// come.
#[derive(Default)]
pub struct SetupNotes(pub std::cell::RefCell<Vec<String>>);

pub(crate) fn note(w: &World, text: impl FnOnce() -> String) {
    let t = text();
    if std::env::var("FE_REMADE").is_ok() {
        eprintln!("{t}");
    }
    w.part::<SetupNotes>("setup notes").0.borrow_mut().push(t);
}

/// The numbers the setup put right on a unit, because its effects as the engine made them did not give what the case
/// has: "PATCH unit attribute: ..." (units::RestPatches, its rounds added up). An effect too many or missing shows here
/// even when its class and count look right.
pub fn patch_lines(w: &World) -> Vec<String> {
    let mut sum: indexmap::IndexMap<(Name, Name), f64> = Default::default();
    for (u, a, d) in w.part::<crate::units::RestPatches>("rest patches").0.borrow().iter() {
        *sum.entry((*u, *a)).or_insert(0.0) += d;
    }
    let bases = w.part::<crate::units::BasePatches>("base patches");
    let bases = bases.0.borrow().iter().map(|(u, a, ours, rec)| format!("PATCH {u} base {a}: ours {}, the given {} written over it", *ours as f32, *rec as f32)).collect::<Vec<_>>();
    sum.into_iter().filter(|x| x.1.abs() > 1e-4).map(|((u, a), d)| format!("PATCH {u} {a}: the set-up's own effects leave it {} {}, put right by the case", d.abs() as f32, if d > 0.0 { "too low" } else { "too high" })).chain(bases).collect()
}

fn unit_key(a: &ObjRef) -> String {
    a.ext_ref().and_then(|x| x.actor().map(|e| e.key.to_string())).unwrap_or_default()
}

/// The effects a unit holds after the setup's remaking of which the case's state before the fight holds fewer, or none
/// (SURPLUS): counted here once for every class, whatever the remaking did with it (it passes over effects that give an
/// ability or an item, that raise the star, or whose numbers are worked out).
/// Left out: effects made at run time, which have no lasting class name, and those the fight phase takes off
/// (LastPhaseBeforeUnapply before it), which a sample of its first frame does not hold any more.
fn note_unknown_effects(w: &World, units: &[(ObjRef, J)]) {
    for (a, u) in units {
        let Some(fx) = u["state"]["fx"].as_object() else { continue };
        let mut made: Vec<(Name, usize)> = Vec::new();
        for e in asc_of(a).unwrap().effects.borrow().values().filter(|e| !e.removed.get()) {
            let c = e.spec.cls;
            let goes = || e.spec.components().iter().any(|c| c.cls.as_str() == "TFTRestrictToPhaseGameplayEffectComponent" && (1..crate::world::PHASE_COMBAT).contains(&c.get_n(n!("LastPhaseBeforeUnapply")).i()));
            if !c.as_str().ends_with("_C") || goes() {
                continue;
            }
            match made.iter_mut().find(|x| x.0 == c) {
                Some(x) => x.1 += 1,
                None => made.push((c, 1)),
            }
        }
        for (c, n) in made {
            // a row for each instance; without rows the class's count
            let rows = u["state"]["fxd"][c.as_str()].as_array().map_or(0, |r| r.len());
            let held = if rows > 0 { rows } else { fx.get(c.as_str()).map_or(0, |v| v.as_u64().unwrap_or(1) as usize) };
            if n > held {
                let held = if held == 0 { "none".to_string() } else { held.to_string() };
                note(w, || format!("SURPLUS {} {c}: the set-up made {n}, the case holds {held}", unit_key(a)));
            }
        }
    }
}

/// Where the case names no data for the augment that gave an effect: the side's one augment whose data name the
/// effect's class holds (DA_EarlyLearnings for GE_EarlyLearningsStacking_C); none or several: unknown.
fn augment_by_name(augments: &[ObjRef], cls: &str) -> Option<Rc<crate::asc::AscN>> {
    let found: Vec<&ObjRef> = augments.iter().filter(|o| o.name.as_str().split('@').next().and_then(|d| d.strip_prefix("DA_")).is_some_and(|stem| !stem.is_empty() && cls.contains(stem))).collect();
    match found.as_slice() {
        [o] => asc_of(o),
        _ => None,
    }
}

/// The given draws for a fight built by `setup`: they are in already (setup loads them first), so this does nothing
/// then; after `setup_own_draws` or with TFT_SETUP_DRAWS=late it loads them now.
pub fn use_record_crits(f: &Fight, sc: &J) {
    if f.w.part::<RecordDrawsLoaded>("record draws loaded").0.get() {
        return;
    }
    load_record_draws(&f.w, sc);
}

/// Set once the given draws are in the world (load_record_draws).
#[derive(Default)]
pub struct RecordDrawsLoaded(pub std::cell::Cell<bool>);

/// The case's draw queues into the world (crits, rolls, the damage code's draws, krands, wrolls, queue brackets,
/// random-group picks), and draw_strict for a complete list.
pub fn load_record_draws(w: &World, sc: &J) {
    w.part::<RecordDrawsLoaded>("record draws loaded").0.set(true);
    let script = w.part::<crate::natives_kismet::CritScript>("crit script");
    let plan: crate::fx::HashMap<Name, Vec<bool>> = sc["crits"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (Name::new(k), v.as_array().into_iter().flatten().map(|x| x.as_bool().unwrap_or(false)).collect()))
        .collect();
    *script.0.borrow_mut() = Some(plan);
    // the rolls themselves, where the case has them (crits_from), go call by call
    *script.1.borrow_mut() = (sc["crits_from"] == "game rolls").then(Default::default);
    // the damage code's own draws (spell crits), source by source
    let draws = w.part::<crate::natives_kismet::DrawScript>("draw script");
    let mut m: crate::fx::HashMap<(Name, u64), (Vec<u64>, usize)> = Default::default();
    // TFT_DRAWS=off: the world's own draws even where the case gives them
    let off = std::env::var("TFT_DRAWS").map_or(false, |v| v == "off");
    // a complete list ("draw_record"): every draw comes from it (draw_audit.rs); each entry's three numbers (its place,
    // its site and its frame) are kept for the log of draws taken
    w.draw_strict.set(!off && sc["draw_record"].as_str() == Some("complete"));
    let meta = w.part::<crate::draw_audit::DrawMeta>("draw meta");
    let mut mm = meta.0.borrow_mut();
    mm.clear();
    // A draw of the arrival, before the frame the fight begins in, is none of the fight's: what a script did there the
    // setup does without the given draws (draw_audit::planning_rebuild). GA_KDA19_C, for one, sets a timer in the
    // arrival and another at the fight's start: the second must not take the first one's draw.
    let begins = sc["frame_ids"][0].as_u64().map_or(0, |f| f.saturating_sub(1));
    let early = |frame: &J| frame.as_u64().is_some_and(|f| f != 0 && f < begins);
    for (unit, list) in sc["draws"].as_object().into_iter().flatten().filter(|_| !off) {
        for d in list.as_array().into_iter().flatten().filter(|d| !early(&d[4])) {
            let (v, k) = (d[0].as_u64().unwrap_or(0), d[1].as_u64().unwrap_or(0));
            m.entry((Name::new(unit), k)).or_default().0.push(v);
            mm.entry(("draw", Name::new(unit), k)).or_default().push([d[2].as_u64().unwrap_or(0), d[3].as_u64().unwrap_or(0), d[4].as_u64().unwrap_or(0)]);
        }
    }
    *draws.0.borrow_mut() = m;
    // the script library's random functions' results, owner by owner (TFT_DRAWS=off or TFT_KRANDS=off: the world's own)
    let ks = w.part::<crate::natives_kismet::KrandScript>("krand script");
    let mut m: crate::fx::HashMap<(Name, u64), (Vec<u64>, usize)> = Default::default();
    let koff = off || std::env::var("TFT_KRANDS").map_or(false, |v| v == "off");
    if koff {
        w.draw_strict.set(false);
    }
    for (unit, list) in sc["krands"].as_object().into_iter().flatten().filter(|_| !koff) {
        if unit == "@wrolls" {
            // the case carries other scripts' weighted rolls (natives_kismet KRAND_WROLL)
            m.entry((Name::new(unit), crate::natives_kismet::KRAND_WROLL)).or_default();
        }
        for d in list.as_array().into_iter().flatten().filter(|d| !early(&d[3])) {
            let (k, v) = (d[0].as_u64().unwrap_or(0), d[1].as_u64().unwrap_or(0));
            m.entry((Name::new(unit), k)).or_default().0.push(v);
            mm.entry(("krand", Name::new(unit), k)).or_default().push([d[2].as_u64().unwrap_or(0), 0, d[3].as_u64().unwrap_or(0)]);
        }
    }
    *ks.0.borrow_mut() = m;
    // the queue brackets' calls ("queues"), by "unit|script class" and kind: each call's random values in their order
    // (TFT_DRAWS=off or TFT_KRANDS=off: the world's own)
    let qs = w.part::<crate::natives_kismet::QueueScript>("queue script");
    let mut m: crate::fx::HashMap<(Name, u64), (Vec<Vec<u64>>, usize)> = Default::default();
    for (key, list) in sc["queues"].as_object().into_iter().flatten().filter(|_| !koff) {
        if key == "@rgroups" {
            // the case carries the timelines' random-group picks (natives_kismet QUEUE_RGROUP)
            m.entry((Name::new(key), crate::natives_kismet::QUEUE_RGROUP)).or_default();
        }
        for d in list.as_array().into_iter().flatten().filter(|d| !early(&d[3])) {
            let k = d[0].as_u64().unwrap_or(0);
            let vals: Vec<u64> = d[1].as_array().into_iter().flatten().filter_map(|v| v.as_u64()).collect();
            m.entry((Name::new(key), k)).or_default().0.push(vals);
            mm.entry(("queue", Name::new(key), k)).or_default().push([d[2].as_u64().unwrap_or(0), 0, d[3].as_u64().unwrap_or(0)]);
        }
    }
    *qs.0.borrow_mut() = m;
}

/// Is the number a fight's first recount says to be taken against the rule's? Only above it, and by no more than the
/// log shows to have taken the unit since its last fight and to have it no more: any other number is a real difference
/// and stays visible.
fn recount_counts(says: i32, by_rule: i32, gone: i32) -> bool {
    by_rule < says && says <= by_rule + gone
}

#[cfg(test)]
mod count_tests {
    #[test]
    fn the_first_recount_counts_no_more_than_are_gone() {
        let taken = |says, by_rule, gone| super::recount_counts(says, by_rule, gone);
        assert!(taken(1, 0, 1), "one more, and one is gone");
        assert!(taken(0, -1, 1) && taken(2, 0, 2));
        assert!(!taken(2, 0, 1), "more than are gone");
        assert!(!taken(0, 1, 3) && !taken(-1, 0, 3), "fewer than the rule says");
        assert!(!taken(1, 1, 1) && !taken(1, 0, 0));
    }
}

/// How many attackers the given numbers of a unit hold beside those of its own board (`in_fight`; below 0: so many of
/// these are not in them): the count at the fight's first recount less what that added ("first_recount": attackers
/// then, Armor before and after, MagicResist before and after, in_fight), one attacker being worth what the unit's own
/// effects make of one. None where Armor and MagicResist do not say the same whole number: something else changed them
/// in that frame.
fn first_held(w: &World, unit: &ObjRef, r: &[J]) -> Option<i32> {
    let n: Vec<f64> = r.iter().filter_map(J::as_f64).collect();
    let [now, a0, a1, m0, m1, in_fight, _gone] = n[..] else { return None };
    if crate::asc::counting_effects(w, unit).is_empty() {
        return None;
    }
    let (s, e) = (asc_of(unit)?, crate::asc::actor_ext(unit)?);
    let outside = &e.actor()?.outside_targeters;
    let was = outside.get();
    let at = |k: i32| {
        outside.set(k);
        crate::asc::targeters_changed(w, unit);
        (s.value(n!("Armor")), s.value(n!("MagicResist")))
    };
    let (none, one) = (at(0), at(1));
    at(was);
    let held = |before: f64, after: f64, worth: f64| Some(now - (after - before) / worth).filter(|h| worth > 0.0 && (h - h.round()).abs() < 1e-3).map(f64::round);
    let (a, m) = (held(a0, a1, one.0 - none.0)?, held(m0, m1, one.1 - none.1)?);
    (a == m && a >= 0.0).then(|| (a - in_fight) as i32)
}

/// The armories open as the fight began (natives_armory.rs LeftOpen), from what they gave then: an army's cast in the
/// start's frame of an ability that comes with a payload ("army_casts": the army's side, the ability, the effects the
/// army applied in that frame); the payload is the one whose parameters name such an effect. A Sona who came onto the
/// board shortly before the fight gets her Heartsteel form from her armory as it begins.
fn left_open(w: &World, sc: &J) {
    let Some(casts) = sc["army_casts"].as_array() else { return };
    let part = w.part::<crate::natives_armory::LeftOpen>("armories left open");
    for x in casts {
        let (Some(team), Some(cls), Some(effects)) = (x[0].as_i64(), x[1].as_str(), x[2].as_array()) else { continue };
        let names = |d: &ObjRef| {
            d.get_n(n!("Abilities")).items().iter().any(|r| {
                crate::units::ability_name(r).is_some_and(|c| c.as_str() == cls)
                    && crate::asc::reference_params(w, r).values().any(|v| v.class_name().is_some_and(|c| effects.iter().any(|e| e == c.as_str())))
            })
        };
        let payload = w.image.raw_order.iter().filter(|p| w.image.raw[*p]["class"].as_str() == Some("TFTGameplayAbilityPayloadData")).filter_map(|p| w.image.object(*p)).find(names);
        if let Some(d) = payload {
            part.0.borrow_mut().push((team, Some(d)));
        }
    }
}

/// The order the units' ability systems tick in, kept from the planning on. It is the match's history, which a case
/// does not hold; the fight's first frame shows it ("first_ticks": the givers of that frame's effects, in order): every
/// wait for the combat phase ends in it. The units it names take the places they have in that order; the others keep
/// theirs. A wait for a later time of the fight ends in the same walk, and the effects its ability gives then show the
/// order of whom the first frame does not name ("later_ticks"). A wait that starts in the fight itself is told as it
/// starts (World::wait_told): Focused Fire's own, in the first frame's combat update.
fn use_first_ticks(f: &Fight, sc: &J) {
    use crate::world::TickKey;
    let places = f.w.tick_places.borrow();
    let mut said = WaitsTold::default();
    for a in places.iter().filter_map(|k| if let Some(TickKey::Asc(a)) = k { Some(a) } else { None }) {
        let l = a.ticking.borrow();
        said.waits.extend(l.iter().filter_map(|t| Some((a.owner_key(), t.combat_time().filter(|x| *x > 0.0)? as f64, t.base().ability.as_ref()?.cls))));
    }
    let mut told = ToldOrder::default();
    let first: Vec<Mover> = sc["first_ticks"].as_array().into_iter().flatten().filter_map(J::as_str).map(|k| Mover::Unit(Name::new(k))).collect();
    told.tell(&first);
    for row in sc["later_ticks"].as_array().into_iter().flatten() {
        let Some(t) = row[0].as_u64().and_then(|i| sc["frames"][i as usize].as_f64()) else { continue };
        let givers = row[1].as_array().into_iter().flatten().filter_map(|x| Some((Name::new(x[0].as_str()?), Name::new(x[1].as_str()?)))).collect();
        said.rows.push((t, givers));
        told.tell(&said.line(said.rows.len() - 1, |ab, e| f.w.image.named_classes(ab).contains(&e)));
    }
    drop(places);
    f.w.arrange_systems(&told);
    *f.w.waits_told.borrow_mut() = Some(said);
}

/// The list of running timelines' owners as the fight begins, from the case ("tick_order"): the slots in its order
/// (World::chrono_slots). An empty name is an empty slot. A unit listed with no timeline leaves after its first update.
pub fn use_record_tick_order(f: &Fight, sc: &J) {
    // No given list (a made-up fight): the engine's own: a unit is on it while a timeline lives on it, in the slot that
    // was free when its first began (World::chrono_register, as the setup ran).
    let Some(list) = sc["tick_order"].as_array().filter(|l| !l.is_empty()) else { return };
    let mut s = f.w.chrono_slots.borrow_mut();
    s.clear();
    for k in list {
        let k = k.as_str().filter(|x| !x.is_empty()).map(Name::new);
        if k.is_some() && s.iter().any(|x| x.0 == k) {
            continue;
        }
        s.push((k, false));
    }
    let start = f.board.start.get();
    let names = |l: &J| -> Vec<Name> { l.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).filter(|x| !x.is_empty()).map(Name::new).collect()).unwrap_or_default() };
    let mut rec = vec![(f64::NEG_INFINITY, names(&sc["tick_order"]))];
    for c in sc["tick_changes"].as_array().into_iter().flatten() {
        rec.push((start + c[0].as_f64().unwrap_or(0.0), names(&c[1])));
    }
    *f.w.chrono_record.borrow_mut() = rec;
    // (a list known in part: the turns the log shows of the others)
    let line = |l: &J| Some((l[0].as_i64()?, l[1].as_bool()?, names(&l[2])));
    let told = f.w.part::<crate::told_order::TimelinesTold>("timelines told");
    *told.lines.borrow_mut() = sc["timeline_lines"].as_array().into_iter().flatten().filter_map(line).collect();
    told.cut.set(sc["timeline_lines"].is_array());
}

/// The actors spawned during the fight, from the case ("spawned": [seconds into the fight, the key, data], in the order
/// they were placed): natives_more::spawn gives an actor it makes of a data the next of these keys (World::spawn_keys).
pub fn use_record_spawns(f: &Fight, sc: &J) {
    let mut keys = f.w.spawn_keys.borrow_mut();
    keys.clear();
    f.w.spawn_ids.borrow_mut().clear();
    // FC_SPAWNS: the case's spawned list (stderr; a diagnostic)
    if std::env::var("FC_SPAWNS").is_ok() {
        eprintln!("SPAWNS {}: {}", sc["id"].as_str().unwrap_or(""), sc["spawned"]);
    }
    let spawned = || sc["spawned"].as_array().into_iter().flatten();
    crate::charms_match::still_listed_by_record(&f.w, spawned().filter_map(|e| Some((Name::new(e[2].as_str()?), Name::new(e[1].as_str()?), e[4] == true))));
    for e in spawned() {
        if let (Some(k), Some(d)) = (e[1].as_str(), e[2].as_str()) {
            keys.push((Name::new(d), Name::new(k), false));
            if let Some(id) = e.get(3).and_then(|v| v.as_i64()) {
                f.w.spawn_ids.borrow_mut().insert(Name::new(k), id);
            }
        }
    }
}

/// Did an instance of the case's state (an fxd row: [start, level, duration, period, ...]) begin before the fight's
/// start instant `start` (the board's start)? The state is sampled in the fight phase's first frame, after the phase
/// change, so an instance begun at the start instant is the start frame's own work, which Board::begin does itself;
/// made in the setup too, the start would meet it already there (Qiyana's start roll would find its own color in
/// force). The fxd start is rounded to the millisecond: an instance less than half a frame before the start is the
/// start's.
fn began_before_start(row: &J, start: Option<f64>) -> bool {
    match (start, row.get(0).and_then(|v| v.as_f64())) {
        (Some(s), Some(b)) => b < s - 1.0 / 60.0,
        _ => true,
    }
}

/// The timelines of the effects a unit carries into the fight (TFTChronoEffectComponent) run on from planning: each
/// one's first update came in the frame after its effect was applied, at the start the case holds (fxd; to 3 decimals,
/// on a frame, frames 1/30 s apart).
fn timelines_run_on(w: &World, a: &ObjRef, st: &J, start: Option<f64>) {
    let (Some(start), Some(s)) = (start, asc_of(a)) else { return };
    let mut effs: Vec<Rc<crate::asc::Eff>> = s.effects.borrow().values().filter(|e| !e.removed.get() && !e.chronos.borrow().is_empty()).cloned().collect();
    effs.sort_by_key(|e| e.handle);
    let mut taken: crate::fx::HashMap<Name, usize> = Default::default();
    for e in effs {
        let mut from: Vec<f64> = st["fxd"][e.spec.cls.as_str()].as_array().into_iter().flatten().filter(|x| began_before_start(x, Some(start))).filter_map(|x| x[0].as_f64()).collect();
        from.sort_by(f64::total_cmp);
        let k = taken.entry(e.spec.cls).or_insert(0);
        let Some(t0) = from.get(*k).copied() else { continue };
        *k += 1;
        let frames = ((start - t0) * 30.0).round() - 1.0;
        for p in e.chronos.borrow().iter() {
            p.run_since(w, frames / 30.0);
        }
    }
}

/// The plain modifiers of a unit's given effects begun at the fight's start instant (fxd rows not began_before_start,
/// lasting, level above 0, every modifier a plain scalable float), put on the unit (attribute, op, channel, magnitude
/// at the row's level; bFactorInStackCount ignored, one row one instance) for set_recorded to count;
/// take_off_start_instant removes them. Put in directly, not applied: the effect's own requirements (Submit to the
/// Pit's TargetTagRequirements) refuse it before the fight.
fn start_instant_mods(w: &World, a: &ObjRef, st: &J, start: Option<f64>) -> Vec<(Name, Rc<crate::asc::Eff>)> {
    let mut out = Vec::new();
    let (Some(fxd), Some(s)) = (st["fxd"].as_object(), asc_of(a)) else { return out };
    for (cls_s, rows) in fxd {
        let cls = Name::new(cls_s);
        if !cls_s.ends_with("_C") || !w.image.classes.contains_key(&cls) || !w.image.is_a_str(cls, "GameplayEffect") {
            continue;
        }
        let rows: Vec<&J> = rows.as_array().map(|r| r.iter().filter(|x| x[2].as_f64().is_some_and(|d| d < 0.0) && x[1].as_f64().is_some_and(|l| l > 0.0) && !began_before_start(x, start)).collect()).unwrap_or_default();
        if rows.is_empty() {
            continue;
        }
        let probe = s.make_spec(w, cls, 1.0, None);
        let mods = probe.defn.get(&n!("Modifiers")).map(|m| m.items()).unwrap_or_default();
        if mods.is_empty()
            || !mods.iter().all(|m| {
                let mm = m.get(n!("ModifierMagnitude"));
                let k = mm.get(n!("MagnitudeCalculationType")).i();
                k == 0
                    || (k == 1
                        && crate::asc::attr_name(&mm.get(n!("AttributeBasedMagnitude")).get(n!("BackingAttribute")).get(n!("AttributeToCapture")))
                            .is_some_and(|nm| s.has_attr(nm)))
            })
        {
            continue;
        }
        for row in rows {
            let level = row[1].as_f64().unwrap_or(1.0);
            let spec = s.make_spec(w, cls, level, None);
            let e = crate::asc::Eff::new(w.handle(), spec.clone(), s.clone());
            for m in &mods {
                let Some(attr) = crate::asc::attr_name(&m.get(n!("Attribute"))) else { continue };
                let Some(mag) = crate::asc::magnitude_or(w, &m.get(n!("ModifierMagnitude")), &spec, Some(&s), 0.0) else { continue };
                let code = crate::asc::mod_code(m.get(n!("ModifierOp")).i(), crate::asc::channel_of(m));
                s.mods.borrow_mut().entry(attr).or_default().push((Some(e.clone()), code, mag));
                out.push((attr, e.clone()));
            }
        }
    }
    out
}

/// start_instant_mods' modifiers taken off again, each attribute worked out anew.
fn take_off_start_instant(w: &World, a: &ObjRef, put: Vec<(Name, Rc<crate::asc::Eff>)>) {
    let Some(s) = asc_of(a) else { return };
    let mut attrs: Vec<Name> = Vec::new();
    for (attr, e) in &put {
        if let Some(l) = s.mods.borrow_mut().get_mut(attr) {
            l.retain(|(x, _, _)| !x.as_ref().is_some_and(|x| Rc::ptr_eq(x, e)));
        }
        if !attrs.contains(attr) {
            attrs.push(*attr);
        }
    }
    for attr in attrs {
        s.recompute(w, attr);
    }
}

/// Abilities granted on Ability.Event.Granted whose activation only sets its variables, sends events whose handlers
/// keep idempotent state, and arms waits: the planning's activation is still running at the fight's start, waiting;
/// made again at the setup, the activation puts it in the same state. Dr. Mundo's contract on its holder
/// (GA_DrMundo19_UniqueTrait_Headliner_C): it tells the trait that the contract started, then waits; a takedown of an
/// enemy adds a trait Stack and Mundo's GE_DrMundo19_UniqueTrait_Health_C, HealthMax +25.
/// The list is needed because a case holds no ability's inner state: one that acts as it starts (Cooking Pot's
/// GA_CookingPot_C throws) would act a second time. An effect that gives any other ability of that kind stays off
/// unless the setup makes it itself (traits, items, augments); it is noted ("LEFT OFF", SetupNotes).
const ARMS_ONLY_ON_GRANT: &[&str] = &[
    "GA_DrMundo19_UniqueTrait_Headliner_C",
    // waits for its trait actor's Level to change and for damage dealt by a unit
    "GA_TrueDamage19_DealBonusTD_C",
    // waits for damage dealt by a unit
    "GA_TrueDamage19_ExecuteEnemies_C",
    // reads its heal percentage and waits for damage dealt by an ally's spell
    "GA_19_Prodigy_AllyHeal_C",
    // Waits for damage dealt, then puts GE_DoesNotCountAsChampionGameplay_C on its owner, which the case holds too.
    // Where the clones' script has given its effect already, home army or ghost, the setup counts one and makes no
    // second.
    "GA_Rakan19_UniqueTrait_CloneEffect_C",
];

/// A fight's setup never sees the planning: the effects the planning left on a unit (augments, charms, armories,
/// consumables: We Stick Together, Bronze for Life, the Set 18 boosters, Cooking Pot, Kha'Zix's rival trait ...) are
/// not made by it, so their numbers would come from the case but their tags, abilities, listeners and trait counts
/// would not. Each lasting one (the case's fxd rows with duration -1) the unit holds in the case more times than in the
/// engine is made again on it at the given level, from who gave it (giver_of).
/// `traits`: only those with a TFTTraitEffectComponent (before the traits are counted), else only the others (before
/// the given numbers are set, which then hold them). Left: runtime effects (GE_MetaAttr_*, GE_Calculation*: not
/// Blueprint classes), level-0 rows, effects that grant abilities or items, numbers only, or are limited to phases the
/// fight is not among. Returns (unit, class, handle) of each made.
fn remake_planning_effects(w: &World, units: &[(ObjRef, J)], traits: bool, start: Option<f64>, sc: &J) -> Vec<(ObjRef, Name, i64)> {
    let mut made = Vec::new();
    for (a, u) in units {
        let st = &u["state"];
        let Some(fx) = st["fx"].as_object() else { continue };
        let s = asc_of(a).unwrap();
        for cls_s in fx.keys() {
            let cls = Name::new(cls_s);
            if !cls_s.ends_with("_C") || !w.image.classes.contains_key(&cls) || !w.image.is_a_str(cls, "GameplayEffect") {
                continue;
            }
            let mut rows: Vec<&J> = st["fxd"][cls_s.as_str()].as_array().map(|r| r.iter().filter(|x| x[2].as_f64().map_or(false, |d| d < 0.0) && x[1].is_number() && began_before_start(x, start)).collect()).unwrap_or_default();
            if rows.is_empty() {
                continue;
            }
            let probe = s.make_spec(w, cls, 1.0, None);
            let mods = probe.defn.get(&n!("Modifiers")).map(|m| m.items()).unwrap_or_default();
            let plain = !mods.is_empty() && mods.iter().all(|m| m.get(n!("ModifierMagnitude")).get(n!("MagnitudeCalculationType")).i() == 0);
            let lasting = probe.defn.get(&n!("DurationPolicy")).map_or(false, |d| d.i() == crate::asc::INFINITE);
            let periodic = probe.defn.get(&n!("Period")).map_or(false, |p| p.get(n!("Value")).f() > 0.0);
            // (one given at level 0 is taken for its plain numbers alone: the Magic Roll's health,
            // GE_MagicRollHugifiyGE_C, on channel 1. Left to the correction, what raises the maximum health by a share
            // in the fight would miss it)
            rows.retain(|x| x[1].as_f64().is_some_and(|l| l > 0.0) || plain && lasting && !periodic);
            if rows.is_empty() {
                continue;
            }
            let is_trait = probe.components().iter().any(|c| w.image.is_a_str(c.cls, "TFTTraitEffectComponent"));
            // an effect that grants abilities: made again, its abilities would run their grant again
            // (GE_CookingPot_Targeting_C, one per round, each its round's GA_CookingPot throw: all would throw at
            // once). Those abilities' fight part comes from the engine's own augments and charms.
            // ... or items (TFTItemEffectComponent: Bunch o' Belts hands out a Giant's Belt the unit's given items
            // already hold)
            // ... unless every ability it grants waits for a combat trigger (its AbilityTriggers, none of them
            // Ability.Event.Granted): made again, its grant starts nothing before the fight's own triggers do. Twisted
            // Fate's unique trait is one (GE_TwistedFate19_UniqueTrait_C, granting GA_TwistedFate19_UniqueTrait_C,
            // trigger Combat.Event.Passive: his Red Buff's burn and wound on his allies' unit damage).
            let grants_wait = |c: &ObjRef| -> bool {
                let cfgs = c.get_n(n!("GrantAbilityConfigs")).items();
                !cfgs.is_empty()
                    && cfgs.iter().all(|g| {
                        let Some(cls) = g.get(n!("Ability")).as_obj().map(|o| o.cls) else { return false };
                        if ARMS_ONLY_ON_GRANT.contains(&cls.as_str()) {
                            return true;
                        }
                        let trig = w.image.class_defaults(cls).get(&n!("AbilityTriggers")).map(|t| t.items()).unwrap_or_default();
                        !trig.is_empty() && trig.iter().all(|t| crate::tags::name_of(&t.get(n!("TriggerTag"))) != n!("Ability.Event.Granted"))
                    })
            };
            // FE_FORCE=CLASS,...: made again whatever it grants (to try one effect)
            let forced = std::env::var("FE_FORCE").map_or(false, |v| v.split(',').any(|x| x == cls_s.as_str()));
            let grants_ok = forced || probe.components().iter().all(|c| !w.image.is_a_str(c.cls, "TFTItemEffectComponent") && (!(w.image.is_a_str(c.cls, "AbilitiesGameplayEffectComponent") || w.image.is_a_str(c.cls, "TFTAbilitiesEffectComponent")) || grants_wait(c)));
            if !grants_ok && probe.components().iter().any(|c| ["AbilitiesGameplayEffectComponent", "TFTAbilitiesEffectComponent", "TFTItemEffectComponent"].iter().any(|k| w.image.is_a_str(c.cls, k))) {
                // ... but its modifiers are made, without its components, when every one is a plain number (a scalable
                // float, MagnitudeCalculationType 0): left to set_recorded they would become one add after every
                // channel, so a later multiplier on a lower channel would miss them. The Stats-on-Stats consumables
                // (GE_ArmorMRBooster_C, +Armor / MagicResist on channel 1, with a TFTAbilitiesEffectComponent) must be
                // under Last Whisper's sunder (GE_ArmorSunder_C, x0.7 on channel 2).
                let mods = probe.defn.get(&n!("Modifiers")).map(|m| m.items()).unwrap_or_default();
                let plain = !mods.is_empty() && mods.iter().all(|m| m.get(n!("ModifierMagnitude")).get(n!("MagnitudeCalculationType")).i() == 0);
                let lasting = probe.defn.get(&n!("DurationPolicy")).map_or(false, |d| d.i() == crate::asc::INFINITE);
                if plain && lasting && is_trait == traits {
                    let have = s.effects.borrow().values().filter(|e| !e.removed.get() && e.spec.cls == cls).count();
                    let mut d = (*probe.defn).clone();
                    d.insert(n!("GEComponents"), Value::new_list(Vec::new()));
                    let d = Rc::new(d);
                    for row in rows.iter().skip(have) {
                        let level = row[1].as_f64().unwrap_or(1.0);
                        let spec = crate::asc::SpecN::with_defn(cls, d.clone(), level, Some(s.clone()), None);
                        let h = crate::asc::apply_spec(w, &spec, Some(&s));
                        if std::env::var("FE_REMADE").is_ok() {
                            eprintln!("remade (modifiers only) {} {} level {level}", u["data"].as_str().unwrap_or(""), cls);
                        }
                        if s.effects.borrow().contains_key(&h) {
                            made.push((a.clone(), cls, h));
                        }
                    }
                }
                if is_trait == traits && !s.effects.borrow().values().any(|e| !e.removed.get() && e.spec.cls == cls) {
                    note(w, || format!("LEFT OFF {} {cls}: it gives an ability that starts at its grant, or an item", unit_key(a)));
                }
                continue;
            }
            // an effect of numbers only (its modifiers, a look, asset tags) adds nothing the given numbers lack; made
            // again, its modifiers would come twice
            // an effect that raises the star (Level: Moonlight Ritual's): the unit is built at the given Level, which
            // holds it; made again, the unit would star up twice
            let raises_level = probe.defn.get(&n!("Modifiers")).is_some_and(|m| m.items().iter().any(|md| crate::asc::attr_name(&md.get(n!("Attribute"))).is_some_and(|a| a.as_str() == "Level")));
            if raises_level {
                continue;
            }
            if cls_s.starts_with("GE_ForceSequentialAttack_Tag") {
                // GA_ForceSequentialAttack_C resets NumAttacksSoFar = 0 at Phase 9 and removes its PreviousAttackGE
                // before applying Tag1; a fresh fight-start ability has no handle to a remade Tag2..8, which would
                // leave both tags active at once.
                continue;
            }
            // FE_REMADE_SKIP=CLASS,...: not made again (to try one effect's part)
            if std::env::var("FE_REMADE_SKIP").map_or(false, |v| v.split(',').any(|x| x == cls_s.as_str())) {
                continue;
            }
            // limited to phases the fight is not among (Quicksilver's precombat form, ActivePhases 256): it came off as
            // the fight began (LastPhaseBeforeUnapply)
            if probe.components().iter().any(|c| c.cls.as_str() == "TFTRestrictToPhaseGameplayEffectComponent" && (c.get_n(n!("ActivePhases")).i() >> crate::world::PHASE_COMBAT) & 1 == 0) {
                continue;
            }
            let parts = probe.components().iter().any(|c| !["TFTChronoEffectComponent", "AssetTagsGameplayEffectComponent"].contains(&c.cls.as_str()));
            // an effect of numbers only is made too when its modifiers are plain numbers on a lasting, non-periodic
            // effect: left to set_recorded, its numbers would become one add after every channel and a later multiplier
            // on a lower channel would miss them (Zeke's Herald's GE_ZekesHerald_AllyStats_C, AttackSpeed x on channel
            // 1). set_recorded runs after this and makes up any rest.
            // So is an augment's whose numbers are the augment's own count (carried over: carried.rs), as long as the
            // case names the augment that gave it: No Scout No Pivot (GE_NoScoutNoPivot_StatBoost_C: HealthMax x (1 +
            // 0.01 x its Stack) on channel 1).
            let by_giver = lasting
                && !periodic
                && mods.iter().all(|m| {
                    let m = m.get(n!("ModifierMagnitude"));
                    let by = m.get(n!("AttributeBasedMagnitude")).get(n!("BackingAttribute"));
                    match m.get(n!("MagnitudeCalculationType")).i() {
                        0 => true,
                        1 => by.get(n!("AttributeSource")).i() == 0 && !by.get(n!("bSnapshot")).truthy(),
                        _ => false,
                    }
                });
            let augments_alone = !parts && !plain && by_giver;
            if !parts && !(plain && lasting && !periodic) && !augments_alone {
                continue;
            }
            if is_trait != traits {
                continue;
            }
            let have = s.effects.borrow().values().filter(|e| !e.removed.get() && e.spec.cls == cls).count();
            if rows.len() <= have {
                continue; // (more than the case holds: note_unknown_effects counts them once the setup is done)
            }
            for (k, row) in rows.iter().enumerate().skip(have) {
                let level = row[1].as_f64().unwrap_or(1.0);
                let giver = giver_of(w, a, cls_s, &sc["fx_from"][u["key"].as_str().unwrap_or("")], sc, &rows, k);
                if augments_alone && giver.as_ref().is_none_or(|s| s.owner().cls != n!("TFTAugment")) {
                    continue;
                }
                let h = match giver {
                    Some(src) => {
                        let spec = src.make_spec(w, cls, level, None);
                        crate::asc::apply_spec(w, &spec, Some(&s))
                    }
                    None => s.apply_to_self(w, cls, level, 1, None),
                };
                // FE_REMADE=1: name each effect made again (stderr)
                if std::env::var("FE_REMADE").is_ok() {
                    eprintln!("remade {} {} level {level}", u["data"].as_str().unwrap_or(""), cls);
                }
                if s.effects.borrow().contains_key(&h) {
                    made.push((a.clone(), cls, h));
                }
            }
        }
    }
    made
}

/// The effects a charm's ability puts on enemies only: its target rules (the ability ref's own, or those its script
/// makes) add enemies and never allies. Living Soil, for one, roots the enemies it picks.
fn enemy_charm_effects(w: &World) -> Rc<std::collections::HashSet<Name>> {
    fn classes_in(s: &str, prefix: &str) -> Vec<String> {
        s.split("\"@c\":\"").skip(1).filter_map(|x| x.split('"').next()).filter(|c| c.starts_with(prefix)).map(String::from).collect()
    }
    fn enemies_only(s: &str) -> bool {
        s.contains("Enemies") && !s.contains("Allies") && !s.contains("Ally")
    }
    w.image.memo("enemy charm effects", || {
        let mut out = std::collections::HashSet::new();
        for p in &w.image.raw_order {
            let s = p.as_str();
            if !s.contains("/Charms/") || w.image.raw[p]["class"].as_str() != Some("TFTGameplayAbilityRef") {
                continue;
            }
            let props = &w.image.raw[p]["props"];
            // the ref's own target rules (its subobjects) and effect
            let rules: String = w.image.raw_order.iter().filter(|q| q.as_str().starts_with(&format!("{s}."))).map(|q| w.image.raw[q]["class"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>().join(" ");
            if enemies_only(&rules) {
                if let Some(e) = props["Parameters"]["Effect"]["@soft"].as_str().and_then(|x| x.rsplit_once('.')) {
                    out.insert(Name::new(e.1));
                }
            }
            // the ability's script: the effects it names, when the rules it makes add enemies only
            let Some(ga) = props["Ability"]["@soft"].as_str().and_then(|x| x.rsplit_once('.')).map(|x| x.1) else { continue };
            let Some(cd) = w.image.class_data.get(&Name::new(ga)) else { continue };
            let code: String = cd.funcs.values().map(|f| f.raw_code.to_string()).collect::<Vec<_>>().join(" ");
            let made = classes_in(&code, "TFT").into_iter().filter(|c| c.ends_with("TargetRule")).collect::<Vec<_>>().join(" ");
            if enemies_only(&made) {
                for e in classes_in(&code, "GE_") {
                    out.insert(Name::new(&e));
                }
            }
        }
        out
    })
}

/// The charms whose abilities pick their units at random: a target rule of theirs is a random pick or a shuffle (its
/// class name says so).
fn random_charms(w: &World) -> Rc<std::collections::HashSet<Name>> {
    w.image.memo("random charms", || {
        let mut out = std::collections::HashSet::new();
        for p in &w.image.raw_order {
            let s = p.as_str();
            if !s.contains("/Charms/") {
                continue;
            }
            let cls = w.image.raw[p]["class"].as_str().unwrap_or("");
            if !(cls.contains("Random") || cls.contains("Shuffle")) {
                continue;
            }
            // the charm's own name: /Set_18/Charms/<folder>/DA_X.DA_X.<subobjects> gives DA_X
            let last = s.rsplit_once('/').map_or(s, |x| x.1);
            if let Some(name) = last.split('.').next() {
                out.insert(Name::new(name));
            }
        }
        out
    })
}

/// Effects whose asset sits in a charm's folder (/Set_18/Charms/<X>/), by class, to that folder's charms (setup: a
/// charm that shows only by its effect).
fn charm_of_effect(w: &World) -> Rc<crate::fx::HashMap<Name, Vec<Name>>> {
    w.image.memo("charm of effect", || {
        let mut folder_charms: crate::fx::HashMap<String, Vec<Name>> = Default::default();
        let mut eff_folder: Vec<(Name, String)> = Vec::new();
        for p in &w.image.raw_order {
            let s = p.as_str();
            if !s.contains("/Charms/") {
                continue;
            }
            let (path, last) = s.rsplit_once('.').unwrap_or((s, ""));
            let folder = path.rsplit_once('/').map_or(String::new(), |x| x.0.to_string());
            if w.image.raw[p]["class"].as_str() == Some("TFTCharmData") {
                folder_charms.entry(folder).or_default().push(Name::new(last));
            } else if let Some(d) = last.strip_prefix("Default__") {
                eff_folder.push((Name::new(d), folder));
            }
        }
        eff_folder.into_iter().filter_map(|(e, f)| folder_charms.get(&f).map(|c| (e, c.clone()))).collect()
    })
}

/// The list of the board's movers as the fight begins, from the case ("move_order"): the board's units take their slots
/// in its order (World::move_slots), the rest of the list's entries left out (only the order among this board's movers
/// counts). A unit stays in the list until its actor goes; a mover joining later (a projectile's flight) takes the end.
/// The order matters: who is walked first is tested for overlaps at the other's old place. No given list: the engine's
/// own registration order.
pub fn use_record_move_order(f: &Fight, sc: &J) {
    let Some(list) = sc["move_order"].as_array().filter(|l| !l.is_empty()) else { return };
    let ours: Vec<Name> = f.units.iter().filter_map(|(_, u)| u["key"].as_str().map(Name::new)).collect();
    let first: Vec<Name> = list.iter().filter_map(|x| x.as_str()).map(Name::new).filter(|k| ours.contains(k)).collect();
    f.w.move_order(&first);
}
