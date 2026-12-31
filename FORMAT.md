# How the data files look

All files are JSON text. The three files in `image` are JSON packed with gzip (in 7-Zip: **Add to archive**, format **gzip**). The names in the examples are made up.

**Good to know:** the program looks for many class and field names, like `TFTChampionData`. Your files must use the same names. If a name is unknown to you, search for it in `crates`.

## The three files in `image`

### `scripts.json.gz`: what abilities do

```json
{
  "classes": {
    "GA_MyFireball_C": {
      "super": "TFTGameplayAbility",
      "native": false,
      "props": [["Damage", ["DoubleProperty"]]],
      "funcs": {
        "GetDamage": {
          "native": false,
          "params": [["Result", ["DoubleProperty"], 3]],
          "locals": [],
          "code": [
            [0, "Let", [], [[1, "LocalOutVariable", [["Result"]], []], [2, "InstanceVariable", [["Damage"]], []]]],
            [3, "Return", [], [[4, "Nothing", [], []]]],
            [5, "EndOfScript", [], []]
          ]
        }
      }
    }
  },
  "structs": {},
  "enums": {"EMyColor": {"0": "Red", "1": "Blue"}},
  "cdo": {"GA_MyFireball_C": "/My/GA_MyFireball.Default__GA_MyFireball_C"}
}
```

- `super`: the class it is built on. `props`: its fields, each a name and a type.
- `native`: `true` means the Rust code does the work, so there is no `code`.
- `params`: name, type, number. The number is 0 for something going in, 2 for something coming out, 3 for the answer. `locals`: name, type.
- `code`: a list of steps. Each step is `[number, what to do, [details], [steps inside it]]`. Jumps go to a step's number. All the words for "what to do" are in `fn compile` in `crates/tft-engine/src/vm.rs`.
- `cdo`: where in `objects.json.gz` the start values of a class are.

### `objects.json.gz`: things and their numbers

```json
{
  "objects": {
    "/My/GA_MyFireball.Default__GA_MyFireball_C": {
      "class": "GA_MyFireball_C",
      "outer": null,
      "props": {"Damage": 250.0}
    }
  }
}
```

A value can be a number, text, `true`, `false`, `null`, a list, or `{"field": value}`. Special values:

| Write | It means |
|---|---|
| `{"@o": "/My/Thing.Thing"}` | another object |
| `{"@c": "GA_MyFireball_C"}` | a class |
| `{"@soft": "/My/Thing.Thing"}` | the path of an object |
| `{"@map": [[key, value]]}` | a table of pairs |
| `{"@set": [value]}` | a set |

### `curves.json.gz`: numbers that change with level or star

```json
{"tables": {"/My/CT_Fireball.CT_Fireball": {"Damage": {"keys": [[1, 250], [2, 375]], "interp": 1}}}}
```

Each key is `[x, value]`. `interp` 1 jumps from one value to the next. Any other number draws a straight line between them.

## The other files

Put `19` in the file names. A curve here looks like `{"interp": "constant", "keys": [[1, 0.5], [2, 0.25]]}`: `constant` jumps, `linear` draws a straight line. `...` means "more of the same".

### `units_set19.json`

Only its name is used: it tells the program the set's number. `{}` is enough.

### `board_set19.json`: the board

```json
{
  "board": {"GridRows": {"value": 8}, "GridCols": {"value": 7}, "SlotSize": {"value": 200}},
  "attack_range": {"AttackRangeHexBufferPerRange": {"value": [10, 10, 10, 10]}},
  "movement": {"MoveSpeed": {"value": 500}},
  "arenas": {"board_slots": {"1": [[0, 0], [200, 0]]}}
}
```

`board_slots`: for each of the 8 boards, where the middle of every hex is, row by row. Leave `arenas` out and the program works the places out from `SlotSize`.

### `shop_set19.json`: shop, prices and pool

```json
{
  "config": {
    "reroll_cooldown_secs": 0.1,
    "shop_slots": 5,
    "default_filters": [],
    "luck_protection": {"struct": null, "switch_on": false, "threshold": 2, "threshold_setting_override": -1}
  },
  "odds": {"rows": {"OneCostOdds": {"interp": "constant", "keys": [[1, 1], [2, 0.5]]}}},
  "exp_per_level": {"rows": {"ExpBreakpoints": {"interp": "constant", "keys": [[1, 2], [2, 6]]}}},
  "unit_cost": {"rows": {"OneCost": {"interp": "constant", "keys": [[1, 1], [2, 3]]}}},
  "table": {
    "filters": [], "rows": [],
    "includes": [{
      "name": "MyChampions", "filters": [],
      "rows": [{
        "data": "DA_MyMage", "class": "TFTChampionData", "tier": 1, "pick_count": 1, "copies_to_star_up": 3, "filters": [],
        "weight": {"class": "TFTShopPoolTableWeightCalculation", "StartingPoolCount": 20, "bDisabled": false},
        "cost": {"value": 1, "curve": "OneCost"}
      }]
    }]
  },
  "army": {"bench_capacity": 9, "merged_champion_destroy_delay_secs": 1, "star_level_max_seen_on_units": [3]},
  "observed_army_attributes": {"Health": {"current": 100}}
}
```

- `odds` needs all five: `OneCostOdds`, `TwoCostOdds`, `ThreeCostOdds`, `FourCostOdds`, `FiveCostOdds`. Each key is `[player level, chance]`.
- `StartingPoolCount`: how many copies there are for all players.
- `unlock_config` is only needed if a row's `weight` has `modifiers`.

### `rules_set19.json`: rounds, gold and damage

```json
{
  "enums": {"ETFTPhaseType": {"5": "Planning"}},
  "rounds": {
    "expanded": {"rounds": [{"stage": 1, "round": 1, "index": 0, "data": "DA_MyRound", "matchmade": false}]},
    "round_assets": {"/My/DA_MyRound.DA_MyRound": {"Type": "Combat", "phases_asset": "/My/DA_MyPhases.DA_MyPhases", "army": "/My/DA_MyMonsters.DA_MyMonsters", "modifiers": []}},
    "phase_assets": {"/My/DA_MyPhases.DA_MyPhases": {"phases": [{"phase": "Planning", "Duration": 30}]}},
    "pve_armies": {"/My/DA_MyMonsters.DA_MyMonsters": {"units": [{"Actor": "/My/DA_MyWolf.DA_MyWolf", "Location": 1, "Slot": 16}]}}
  },
  "curves": {
    "CT_CalculateArmyPassiveIncome": {"rows": {"IncomeBasedOnRoundIndex": {"interp": "constant", "keys": [[0, 5]]}}},
    "CT_CalculateArmyWinStreakIncome": {"rows": {"WinStreakCount": {"interp": "constant", "keys": [[0, 0]]}}},
    "CT_CalculateArmyLossStreakIncome": {"rows": {"LossStreakCount": {"interp": "constant", "keys": [[0, 0]]}}},
    "CT_Round_MatchupScores": {"rows": {"ScoresPerRoundNotPlayed": {"interp": "constant", "keys": [[0, 0], [1, 1]]}}}
  },
  "player_damage": {
    "base_per_stage": {"value": [0, 0, 2, 4]},
    "remaining_units_deal_damage": {"value": true},
    "unit_values": [{"values": {"TeamSizeContribution": 1}, "data": ["/My/DA_MyMage.DA_MyMage"]}]
  },
  "matchmaking": {"MinPvPMatchupScore": 3, "max_score_probe_x": {"value": 1000}}
}
```

- `rounds.expanded` is the list of all rounds in order. `matchmade` is `true` when players fight each other.
- `Location` 1 is the board. `Slot` counts the hexes from 0, row by row.
- You may add `player_army`, `planning_grants` and `army_actor_data`. Without them the program uses its own start values.

### `encounters_set19.json`: the special start of a match

```json
{
  "table": {"rows": [{"data": "DA_MyEncounter", "weight": 1, "pick_count": 1}], "round_bounds": []},
  "encounters": {"DA_MyEncounter": {"tags": [], "parent_tags": [], "effects": [], "abilities": []}},
  "augment_rounds": {"count": 3},
  "gold_subscription": {"rows": [{"probability": 1, "gold_scalar": 1}]},
  "emblems": {"items": [{"data": "DA_MyEmblem", "origin": true, "class": false}]},
  "starting": {"table": "MyChampions", "strategy": 0, "count": 1, "filters": []}
}
```

You may also add these. The program runs without them, but some encounters then do less:

- `effects`: what an encounter changes for every player.
- `stage_modifier_lists`: rounds that an encounter swaps for others.
- `recommended_items`: which items fit which champion.
- a file `encounter_loot_chronos.json`: when loot drops.

### `data_component_tags_set19.json`

```json
{"tags": [{"tag": "Data.Component.MyPart", "class": "TFTMyPartDataComponent"}]}
```

### `augment_tables_set19.json`: which augments are offered

```json
{
  "tier_distribution": {"rows": [{"name": "Row1", "tiers": ["Augment.Tier.Silver", "Augment.Tier.Gold", "Augment.Tier.Prismatic"], "weight": 1}]},
  "category_limits": {"curve_table": "/My/CT_Limits.CT_Limits", "rows": [{"tag": "Augment.Category.MyKind", "curve_row": "MyKind"}]}
}
```

### `action_times_set19.json`

How many seconds each player action takes. This file is ours and is already there.
