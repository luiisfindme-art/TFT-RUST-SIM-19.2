# Setup guide

**Read this first.** This is only the program. The game's data belongs to Riot Games, so it is not here.
Without data the program starts, tells you which files are missing, and stops.

The steps are for Windows. Do them in order.

## Step 1: Install Rust

Rust is the free tool that builds the program.

1. Go to <https://rustup.rs>.
2. Download `rustup-init.exe` and open it.
3. Press Enter each time it asks something. If it offers to install Visual Studio C++ tools, say yes.
4. When it is done, restart your PC.

## Step 2: Download the program

1. On this page, click the green **Code** button, then **Download ZIP**.
2. Right-click the ZIP file and choose **Extract All**.
3. Open the new folder. Keep going in until you see a file called `Cargo.toml`.

## Step 3: Check that it starts

1. In that folder, click the address bar at the top, type `powershell` and press Enter. A blue or black window opens.
2. Copy this line into it and press Enter:

```powershell
cargo run --release --bin match-runner
```

The first time is slow. You may see yellow warnings: ignore them.

At the end you should see `The game data is not here yet` and a list of files. **That is good.** The program works. Now it needs data.

## Step 4: Get data

We cannot give you Riot's data. Pick one way:

- **Make your own.** This is the safest way. Read numbers like health, cost and shop odds in the game or in Riot's patch notes, and type them in. Write the abilities yourself. This is a lot of work. Start small.
- **Ask Riot.** To use the game's own data you need Riot's written permission. Start at <https://developer.riotgames.com>. Dump the game's memory while you are in a match **only if you have Riot's written permission**.
- **Use data you already have**, if you are allowed to use it.

[FORMAT.md](FORMAT.md) shows how each file must look.

Riot's [terms](https://www.riotgames.com/en/terms-of-service) do not allow taking the game apart, or copying or sharing its files, without a signed contract. So this guide does not show how to do that. Please do not ask for game files here, and do not post them.

## Step 5: Put the files in the `data` folder

The names must be exactly like this:

```text
data
├── action_times_set19.json          (already there)
├── augment_tables_set19.json
├── board_set19.json
├── data_component_tags_set19.json
├── encounters_set19.json
├── rules_set19.json
├── shop_set19.json
├── units_set19.json
└── image
    ├── curves.json.gz
    ├── objects.json.gz
    └── scripts.json.gz
```

Is your data in another folder? Then type this first, with your own folder:

```powershell
$env:TFT_DATA = "C:\my-data"
```

That folder needs all the files, `action_times_set19.json` too.

## Step 6: Play a match

```powershell
cargo run --release --bin match-runner -- 1 1 8 1
```

The four numbers are: how many matches, how many threads, how many players, and the seed. The same seed plays the same match again.

It worked if you see a line like `1 matches of 8 players on 1 threads: ...`.

## If something goes wrong

| You see | Do this |
|---|---|
| `cargo` is not recognized | Do step 1 again, then restart your PC. |
| `could not find Cargo.toml` | You are in the wrong folder. Do step 2, part 3 again. |
| `link.exe not found` | Install "Desktop development with C++" from the Visual Studio Build Tools. |
| `The game data is not here yet` | Look at the list. Those files are missing or have the wrong name. |
| `panicked at` and a file name | That file is not written the right way. Look it up in [FORMAT.md](FORMAT.md). |

## Rules

- Never upload Riot's data, here or in your own copy. Git is set to skip the `data` folder. Leave it that way.
- This is for research. Do not use it to cheat.

This is a fan project. Riot Games does not endorse or sponsor it. Teamfight Tactics belongs to Riot Games.
