//! The simulator's match frame: the rules, the shop, the encounters and the order of a match.

pub mod curve;
pub mod encounters;
pub mod frame;
pub mod fx;
pub mod names;
pub mod pysort;
pub mod shop;
pub mod uesort;

pub use names::Name;

/// The default data folder (patch 19.2). The ONE place that names it: everything asks data_dir() or this name.
pub const DATA: &str = "data";

/// A folder of the repository by its name in it (an absolute path stays as it is).
pub fn repo_path(p: impl AsRef<std::path::Path>) -> std::path::PathBuf {
    let p = p.as_ref();
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        // TFT_ROOT: a program moved to another folder finds its data there.
        match std::env::var_os("TFT_ROOT") {
            Some(root) => std::path::PathBuf::from(root).join(p),
            None => std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p),
        }
    }
}

/// The game data the simulator loads: DATA, or the directory in TFT_DATA. Read once per load, so one process plays one data
/// folder.
pub fn data_dir() -> std::path::PathBuf {
    match std::env::var_os("TFT_DATA") {
        Some(d) => repo_path(std::path::PathBuf::from(d)),
        None => repo_path(DATA),
    }
}

/// The set the data folder holds (the N of its units_setN.json).
pub fn set_number() -> u32 {
    static N: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        let dir = data_dir();
        std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter_map(|n| n.strip_prefix("units_set")?.strip_suffix(".json")?.parse::<u32>().ok())
            .max()
            .unwrap_or_else(|| panic!("{}: no units_setN.json", dir.display()))
    })
}

/// An asset or class name written with Set 18's number ("/Set_18/Shared/DataTables/DA_18_ItemsTable...", "BP_Config_Items18_C")
/// for the loaded set: every "18" becomes the set's number. Only for the names that keep their shape from set to set (the
/// tables, configs, mode, set data, phases); leaked once per name, so the result lives for the process.
pub fn set_name(s: &'static str) -> &'static str {
    let n = set_number();
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<&'static str, &'static str>>> = std::sync::OnceLock::new();
    let mut c = CACHE.get_or_init(Default::default).lock().unwrap();
    c.entry(s).or_insert_with(|| Box::leak(s.replace("18", &n.to_string()).into_boxed_str()))
}

/// A data file of the loaded set: data_file("rules") = DATA/rules_setN.json.
pub fn data_file(kind: &str) -> std::path::PathBuf {
    data_dir().join(format!("{kind}_set{}.json", set_number()))
}

/// The files the data folder must hold and does not, each by its path. With no units_setN.json the names are Set 19's.
pub fn missing_files() -> Vec<std::path::PathBuf> {
    let dir = data_dir();
    let set = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_prefix("units_set")?.strip_suffix(".json")?.parse::<u32>().ok())
        .max()
        .unwrap_or(19);
    let of_set = ["action_times", "augment_tables", "board", "data_component_tags", "encounters", "rules", "shop", "units"];
    of_set
        .iter()
        .map(|kind| dir.join(format!("{kind}_set{set}.json")))
        .chain(["scripts", "objects", "curves"].iter().map(|kind| dir.join("image").join(format!("{kind}.json.gz"))))
        .filter(|p| !p.is_file())
        .collect()
}
