//! The native functions the scripts call, by "Class::Function". A name registered again by a later module is the later
//! one's.

use crate::world::World;

pub fn register_all(w: &mut World) {
    crate::natives_armory::register(w);
    crate::natives_board::register(w);
    crate::natives_clone::register(w);
    crate::natives_gaps::register(w);
    crate::natives_gas::register(w);
    crate::natives_kismet::register(w);
    crate::natives_more::register(w);
    crate::data_modifiers::register(w);
    crate::quests::register(w);
    crate::unlocks::register(w);
    crate::roaming::register(w);
    crate::natives_results::register(w);
    crate::natives_shop::register(w);
    crate::natives_lootbox::register(w); // after natives_shop: its two grant natives are answered anew there
    crate::natives_tft::register(w);
    crate::flights::register(w);
    crate::flight_task::register(w);
    crate::traits::register(w);
    crate::items::register(w);
    crate::printed::register(w);
    crate::item_converter::register(w);
    crate::augments::register(w);
    crate::target_effects::register_natives(w);
    crate::tables::register(w);
    crate::augment_offers::register(w);
    crate::charms::register(w);
    crate::ride::register(w);
    crate::shop_events::register(w);
    crate::augments_rest::register(w); // the rest of the augments
    crate::tactician::register(w);
    crate::loot_events::register(w);
    crate::carousel_events::register(w);
    crate::army_events::register(w); // after shop_events: the army tasks replace the Idle ones of natives_gas, natives_more, items
    crate::army_units::register(w); // after shop_events: shop slots' unit actors, a unit's star level set by a script
}
