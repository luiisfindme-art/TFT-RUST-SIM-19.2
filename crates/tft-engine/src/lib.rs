//! The fight engine: the game's Blueprint scripts run by an interpreter over a Rust version of the native layer under them.
// one macro of the crate walks its list a step an entry, which takes a deeper recursion than the default
#![recursion_limit = "512"]

/// Set by a program that must never reach the engine's raw-pointer code (the match side's shop context, the loot and carousel
/// pool pointers), such as one that runs single fights without a match. Those sites panic when it is set.
pub static NO_RAW_POINTERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Panics when NO_RAW_POINTERS is set: a raw-pointer site was reached.
pub fn raw_pointer_site(name: &str) {
    if NO_RAW_POINTERS.load(std::sync::atomic::Ordering::Relaxed) {
        panic!("raw-pointer site reached in a program that forbids it: {name}");
    }
}

pub mod action_times;
pub mod armory;
pub mod army_data;
pub mod army_events;
pub mod army_filters;
pub mod army_items;
pub mod army_units;
pub mod asc;
pub mod augment_offers;
pub mod augments;
pub mod augments_rest;
pub use tft_rng::tape;
pub mod capsule;
pub mod carousel;
pub mod carousel_events;
pub mod ceremony;
pub mod bionic;
mod bionic_tables;
pub mod board;
pub mod charms;
pub mod charms_match;
pub mod combinable;
pub mod commander;
pub mod consumables;
pub mod chrono;
pub mod driver;
mod effect_array;
pub mod engine_match;
pub mod events;
pub mod env;
pub mod fight_play;
pub mod flight_task;
pub mod flights;
pub mod fx;
pub mod image;
pub mod item_converter;
pub mod items;
pub mod overlap_tree;
pub mod latent;
pub mod loot;
pub mod luck;
pub mod loot_events;
pub mod match_loot;
pub mod natives;
pub mod carried;
pub mod carry;
pub mod collect;
pub mod natives_armory;
pub mod natives_board;
pub mod natives_clone;
pub mod natives_gaps;
pub mod natives_gas;
pub mod natives_kismet;
pub mod draw_audit;
pub mod natives_lootbox;
pub mod natives_more;
pub mod data_abilities;
pub mod data_modifiers;
pub mod quests;
pub mod roaming;
pub mod unlocks;
pub mod natives_results;
pub mod natives_shop;
pub mod natives_tft;
pub mod pool_alloc;
pub mod pool_tested;
pub mod printed;
pub mod prof;
pub mod py;
pub mod ride;
pub mod rotation;
pub mod shop_events;
pub mod shown;
pub mod row_told;
pub mod staged;
pub mod tables;
pub mod tags;
pub mod tactician;
pub mod told_order;
pub mod target_apply;
pub mod target_effects;
pub mod units;
pub mod traits;
pub mod value;
pub mod variation;
pub mod vm;
pub mod world;

/// Rounds a float to a whole number: halves go to the even neighbour.
pub fn py_round(x: f64) -> f64 {
    x.round_ties_even()
}
