//! Read-only Steam library scanner matching `steam-library.py`.

#![forbid(unsafe_code)]

use crate::parsers::{is_steam_tool, parse_vdf, vdf_dig, vdf_to_int};
use crate::{home_dir, which_exe};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const FLATPAK_ID: &str = "com.valvesoftware.Steam";

fn read_vdf(path: &Path) -> Value {
    fs::read(path)
        .map(|b| parse_vdf(&String::from_utf8_lossy(&b)))
        .unwrap_or_else(|_| json!({}))
}

fn find_root() -> Option<(PathBuf, bool)> {
    let home = home_dir();
    let roots = [
        (home.join(".local/share/Steam"), false),
        (home.join(".steam/steam"), false),
        (
            home.join(".var/app")
                .join(FLATPAK_ID)
                .join(".local/share/Steam"),
            true,
        ),
    ];
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for (path, flatpak) in roots {
        if !path.join("steamapps").is_dir() {
            continue;
        }
        let real = fs::canonicalize(&path).unwrap_or(path);
        if seen.insert(real.clone()) {
            return Some((real, flatpak));
        }
    }
    None
}

fn libraries(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    let mut seen: Vec<PathBuf> =
        vec![fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())];
    let vdf = read_vdf(&root.join("steamapps/libraryfolders.vdf"));
    if let Some(folders) = vdf_dig(Some(&vdf), &["libraryfolders"]).and_then(Value::as_object) {
        for entry in folders.values() {
            if let Some(p_str) = entry.get("path").and_then(Value::as_str)
                && !p_str.is_empty()
            {
                let p = PathBuf::from(p_str);
                let real = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                if !seen.contains(&real) {
                    seen.push(real);
                    out.push(p);
                }
            }
        }
    }
    out
}

fn history(root: &Path) -> HashMap<String, (i64, i64)> {
    let mut out: HashMap<String, (i64, i64)> = HashMap::new();
    let userdata = root.join("userdata");
    let Ok(rd) = fs::read_dir(&userdata) else {
        return out;
    };
    let mut cfgs: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    cfgs.sort();
    for cfg in cfgs {
        let vdf = read_vdf(&userdata.join(&cfg).join("config/localconfig.vdf"));
        let Some(apps) = vdf_dig(
            Some(&vdf),
            &["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"],
        )
        .and_then(Value::as_object) else {
            continue;
        };
        for (appid, info) in apps {
            if !info.is_object() {
                continue;
            }
            let last = vdf_to_int(info.get("lastplayed"));
            let prev_last = out.get(appid).map_or(0, |&(l, _)| l);
            if last >= prev_last {
                out.insert(appid.clone(), (last, vdf_to_int(info.get("playtime"))));
            }
        }
    }
    out
}

fn walk_collect(dir: &Path, found: &mut HashMap<String, PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    let mut subdirs = Vec::new();
    for entry in entries {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            subdirs.push(p);
        } else if ft.is_file()
            && let Ok(name) = entry.file_name().into_string()
        {
            found.entry(name).or_insert(p);
        }
    }
    for sub in subdirs {
        walk_collect(&sub, found);
    }
}

fn artwork(root: &Path, appid: &str) -> (String, String, String, String) {
    let cache = root.join("appcache/librarycache");
    let mut found = HashMap::new();
    let folder = cache.join(appid);
    if folder.is_dir() {
        walk_collect(&folder, &mut found);
    }
    let pick = |names: &[&str]| -> String {
        for &name in names {
            if let Some(p) = found.get(name) {
                return p.to_string_lossy().into_owned();
            }
            let flat = cache.join(format!("{appid}_{name}"));
            if flat.is_file() {
                return flat.to_string_lossy().into_owned();
            }
        }
        String::new()
    };
    (
        pick(&["library_600x900.jpg", "library_capsule.jpg"]),
        pick(&["library_header.jpg", "header.jpg"]),
        pick(&["library_hero.jpg"]),
        pick(&["logo.png"]),
    )
}

/// Entrypoint for `lucid-rs steam-library`.
pub fn run_steam_library() -> i32 {
    let Some((root, flatpak)) = find_root() else {
        println!("{}", json!({"found": false, "launch": [], "games": []}));
        return 0;
    };
    let played = history(&root);
    let mut games_map: HashMap<String, Value> = HashMap::new();
    let mut ordered_tuples: Vec<(i64, String, Value)> = Vec::new();

    for lib in libraries(&root) {
        let apps_dir = lib.join("steamapps");
        let Ok(rd) = fs::read_dir(&apps_dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !(name.starts_with("appmanifest_") && name.ends_with(".acf")) {
                continue;
            }
            let vdf = read_vdf(&entry.path());
            let Some(state) = vdf_dig(Some(&vdf), &["AppState"]).and_then(Value::as_object) else {
                continue;
            };
            let appid = state.get("appid").and_then(Value::as_str).unwrap_or("");
            let title = state.get("name").and_then(Value::as_str).unwrap_or("");
            if appid.is_empty()
                || title.is_empty()
                || (vdf_to_int(state.get("stateflags")) & 4) == 0
                || is_steam_tool(title)
                || games_map.contains_key(appid)
            {
                continue;
            }
            let (last, minutes) = played.get(appid).copied().unwrap_or((0, 0));
            let (capsule, header, hero, logo) = artwork(&root, appid);
            let game = json!({
                "id": appid,
                "name": title,
                "lastPlayed": last,
                "playtime": minutes,
                "size": vdf_to_int(state.get("sizeondisk")),
                "capsule": capsule,
                "header": header,
                "hero": hero,
                "logo": logo,
            });
            games_map.insert(appid.to_owned(), Value::Null);
            ordered_tuples.push((-last, title.to_lowercase(), game));
        }
    }

    ordered_tuples.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let ordered: Vec<Value> = ordered_tuples.into_iter().map(|(_, _, g)| g).collect();
    let launch: Vec<&str> = if flatpak {
        vec!["flatpak", "run", FLATPAK_ID]
    } else if which_exe("steam") {
        vec!["steam"]
    } else {
        vec!["xdg-open"]
    };

    println!(
        "{}",
        json!({"found": true, "launch": launch, "games": ordered})
    );
    0
}
