//! What each action of the player costs in time: the data folder's action_times file, one row an action kind, with a mark on the
//! rows whose time is only an assumption.

use std::sync::{Arc, OnceLock};

use serde_json::Value as J;

use crate::env::Action;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cost {
    pub seconds: f64,
    pub drag: bool,
    pub measured: bool,
}

/// The rows, by the names the file gives them.
pub const KINDS: [&str; 18] = [
    "ROLL", "LEVEL", "BUY", "SELL", "PLACE", "BENCH", "EQUIP", "PICK_AUGMENT", "REROLL_AUGMENT", "OPEN_ANVIL", "PICK_ARMORY", "LOCK", "MIX", "TRAIT_BUTTON",
    "CANCEL_CONVERSION", "COMBINE_ITEMS", "SWAP_ITEMS", "MOVE_BENCH",
];

#[derive(Clone, Debug)]
pub struct ActionTimes {
    rows: [Cost; KINDS.len()],
    first_tap: f64,
    first_drag: f64,
    /// FINAL_SCOUT: how long before the planning's end
    pub final_scout: f64,
}

/// The row of an action; None: a wait, or the carousel's pick, whose time is the carousel's own (carousel.rs).
fn row(a: Action) -> Option<usize> {
    Some(match a {
        Action::Roll => 0,
        Action::Level => 1,
        Action::Buy(_) => 2,
        Action::Sell(_) => 3,
        Action::Place(..) => 4,
        Action::Bench(_) => 5,
        Action::Equip(..) => 6,
        Action::PickAugment(_) => 7,
        Action::RerollAugment(_) => 8,
        Action::OpenAnvil(_) => 9,
        Action::PickArmory(_) => 10,
        Action::Lock => 11,
        Action::MixIn(_) | Action::MixOut(_) => 12,
        Action::TraitButton => 13,
        Action::CancelConversion => 14,
        Action::CombineItems(..) => 15,
        Action::SwapItems(..) => 16,
        Action::MoveBench(..) => 17,
        Action::EndTurn | Action::Wait(_) | Action::Carousel(_) | Action::Surrender => return None,
    })
}

impl ActionTimes {
    pub fn from_json(j: &J) -> ActionTimes {
        let secs = |v: &J, what: &str| v.as_f64().filter(|s| s.is_finite() && *s > 0.0).unwrap_or_else(|| panic!("action times: {what} has no time above 0"));
        let rows = KINDS.map(|k| {
            let r = &j["actions"][k];
            let drag = match r["touch"].as_str() {
                Some("tap") => false,
                Some("drag") => true,
                x => panic!("action times: {k}: touch {x:?}"),
            };
            Cost { seconds: secs(&r["seconds"], k), drag, measured: r["measured"].as_bool().unwrap_or_else(|| panic!("action times: {k}: measured?")) }
        });
        let first = |k: &str| secs(&j["first_of_planning"][k]["seconds"], k);
        ActionTimes { rows, first_tap: first("tap"), first_drag: first("drag"), final_scout: secs(&j["moments"]["FINAL_SCOUT"]["seconds_before_the_planning_ends"], "FINAL_SCOUT") }
    }

    /// The data folder's table, read once a process.
    pub fn shared() -> Arc<ActionTimes> {
        static T: OnceLock<Arc<ActionTimes>> = OnceLock::new();
        T.get_or_init(|| {
            let own = tft_match::data_file("action_times");
            let text = std::fs::read_to_string(&own).unwrap_or_else(|e| panic!("{}: {e}", own.display()));
            Arc::new(ActionTimes::from_json(&serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", own.display()))))
        })
        .clone()
    }

    pub fn cost(&self, a: Action) -> Option<Cost> {
        row(a).map(|k| self.rows[k])
    }

    /// The seconds until the player can act again; `first`: his first action of the planning.
    pub fn seconds(&self, a: Action, first: bool) -> f64 {
        match self.cost(a) {
            None => 0.0,
            Some(c) if first => c.seconds.max(if c.drag { self.first_drag } else { self.first_tap }),
            Some(c) => c.seconds,
        }
    }
}
