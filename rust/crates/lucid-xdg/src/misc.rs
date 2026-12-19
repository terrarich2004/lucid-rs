//! Fast native replacements for small startup/UI helpers (`i18n-list`, `user-themes-list`, `keymap`).

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::fs;
use std::path::Path;
use std::ptr;

/// Entrypoint for `lucid-rs i18n-list <shipped_dir> <user_dir>`.
pub fn run_i18n_list(args: &[String]) -> i32 {
    let mut out: BTreeMap<String, Value> = BTreeMap::new();
    let user_dir = args.get(1).map(String::as_str).unwrap_or("");
    for (idx, dir_str) in args.iter().enumerate() {
        let dir = Path::new(dir_str);
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .collect();
        files.sort();
        let is_user = idx == 1 && dir_str == user_dir;
        for f in files {
            let Ok(text) = fs::read_to_string(&f) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let meta = val.get("_meta").and_then(Value::as_object);
            let Some(fname) = f.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let code = fname.strip_suffix(".json").unwrap_or(fname).to_string();
            let name = meta
                .and_then(|m| m.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(&code)
                .to_string();
            let locale = meta
                .and_then(|m| m.get("locale"))
                .and_then(Value::as_str)
                .unwrap_or(&code)
                .to_string();
            out.insert(
                code.clone(),
                json!({
                    "code": code,
                    "name": name,
                    "locale": locale,
                    "path": f.to_string_lossy(),
                    "user": is_user,
                }),
            );
        }
    }
    let arr: Vec<Value> = out.into_values().collect();
    println!("{}", Value::Array(arr));
    0
}

/// Entrypoint for `lucid-rs user-themes-list`.
pub fn run_user_themes_list() -> i32 {
    let base = crate::home_dir().join(".config/lucid/themes");
    let mut meta_files = Vec::new();
    if let Ok(entries) = fs::read_dir(&base) {
        for entry in entries.flatten() {
            let p = entry.path().join("meta.json");
            if p.is_file() {
                meta_files.push(p);
            }
        }
    }
    meta_files.sort();
    let mut out = Vec::with_capacity(meta_files.len());
    for p in meta_files {
        let Ok(text) = fs::read_to_string(&p) else {
            return 1;
        };
        let Ok(val) = serde_json::from_str::<Value>(&text) else {
            return 1;
        };
        out.push(val);
    }
    println!("{}", Value::Array(out));
    0
}

#[repr(C)]
struct XkbRuleNames {
    rules: *const c_char,
    model: *const c_char,
    layout: *const c_char,
    variant: *const c_char,
    options: *const c_char,
}

const _: () =
    assert!(std::mem::size_of::<XkbRuleNames>() == 5 * std::mem::size_of::<*const c_char>());
const _: () =
    assert!(std::mem::align_of::<XkbRuleNames>() == std::mem::align_of::<*const c_char>());

const XKB_KEYCODE_INVALID: u32 = u32::MAX;

fn dead_key_info(sym_name: &str) -> Option<(&'static str, &'static str)> {
    match sym_name {
        "dead_grave" => Some(("`", "\u{0300}")),
        "dead_acute" => Some(("\u{00b4}", "\u{0301}")),
        "dead_circumflex" => Some(("^", "\u{0302}")),
        "dead_tilde" => Some(("~", "\u{0303}")),
        "dead_macron" => Some(("\u{00af}", "\u{0304}")),
        "dead_breve" => Some(("\u{02d8}", "\u{0306}")),
        "dead_abovedot" => Some(("\u{02d9}", "\u{0307}")),
        "dead_diaeresis" => Some(("\u{00a8}", "\u{0308}")),
        "dead_abovering" => Some(("\u{00b0}", "\u{030a}")),
        "dead_doubleacute" => Some(("\u{02dd}", "\u{030b}")),
        "dead_caron" => Some(("\u{02c7}", "\u{030c}")),
        "dead_cedilla" => Some(("\u{00b8}", "\u{0327}")),
        "dead_ogonek" => Some(("\u{02db}", "\u{0328}")),
        _ => None,
    }
}

fn build_key_names() -> Vec<String> {
    let mut keys = vec!["TLDE".to_string(), "LSGT".to_string(), "BKSL".to_string()];
    for i in 1..=12 {
        keys.push(format!("AE{i:02}"));
    }
    for i in 1..=12 {
        keys.push(format!("AD{i:02}"));
    }
    for i in 1..=11 {
        keys.push(format!("AC{i:02}"));
    }
    for i in 1..=10 {
        keys.push(format!("AB{i:02}"));
    }
    keys
}

struct DlHandle(*mut c_void);

impl Drop for DlHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was returned by `dlopen` and is closed once on drop.
            unsafe { libc::dlclose(self.0) };
        }
    }
}

struct XkbLib {
    _dl: DlHandle,
    context_new: unsafe extern "C" fn(c_int) -> *mut c_void,
    context_unref: unsafe extern "C" fn(*mut c_void),
    keymap_new_from_names:
        unsafe extern "C" fn(*mut c_void, *const XkbRuleNames, c_int) -> *mut c_void,
    keymap_unref: unsafe extern "C" fn(*mut c_void),
    keymap_key_by_name: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
    keymap_num_layouts: unsafe extern "C" fn(*mut c_void) -> u32,
    keymap_layout_get_name: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
    keymap_key_get_syms_by_level:
        unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut *const u32) -> c_int,
    keysym_to_utf32: unsafe extern "C" fn(u32) -> u32,
    keysym_get_name: unsafe extern "C" fn(u32, *mut c_char, usize) -> c_int,
}

unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &CStr) -> Option<T> {
    // SAFETY: Caller passes a valid `dlopen` handle and NUL-terminated `&CStr` symbol name,
    // and `T` is a C function pointer matching libxkbcommon's ABI.
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `dlsym` returned a non-null symbol address for the matching C ABI signature `T`.
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

impl XkbLib {
    fn open() -> Option<Self> {
        // SAFETY: `c"libxkbcommon.so.0"` is a valid NUL-terminated string; `RTLD_LAZY` loads the library.
        let handle = unsafe { libc::dlopen(c"libxkbcommon.so.0".as_ptr(), libc::RTLD_LAZY) };
        if handle.is_null() {
            return None;
        }
        // RAII guard ensures `dlclose(handle)` runs if any `load_sym` fails below.
        let dl = DlHandle(handle);
        // SAFETY: All loaded symbols match the stable `libxkbcommon.so.0` C API.
        unsafe {
            Some(Self {
                _dl: dl,
                context_new: load_sym(handle, c"xkb_context_new")?,
                context_unref: load_sym(handle, c"xkb_context_unref")?,
                keymap_new_from_names: load_sym(handle, c"xkb_keymap_new_from_names")?,
                keymap_unref: load_sym(handle, c"xkb_keymap_unref")?,
                keymap_key_by_name: load_sym(handle, c"xkb_keymap_key_by_name")?,
                keymap_num_layouts: load_sym(handle, c"xkb_keymap_num_layouts")?,
                keymap_layout_get_name: load_sym(handle, c"xkb_keymap_layout_get_name")?,
                keymap_key_get_syms_by_level: load_sym(
                    handle,
                    c"xkb_keymap_key_get_syms_by_level",
                )?,
                keysym_to_utf32: load_sym(handle, c"xkb_keysym_to_utf32")?,
                keysym_get_name: load_sym(handle, c"xkb_keysym_get_name")?,
            })
        }
    }
}

/// Compile XKB layouts via `libxkbcommon.so.0`, matching `lucidkeys/keymap.py`.
pub fn run_keymap(args: &[String]) -> i32 {
    let Some(xkb) = XkbLib::open() else {
        eprintln!("no libxkbcommon.so.0");
        return 1;
    };
    let mut padded = [
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    ];
    for (dst, src) in padded.iter_mut().zip(args.iter()) {
        *dst = src.clone();
    }

    let c_opt = |s: &str| -> Option<CString> {
        if s.is_empty() {
            None
        } else {
            CString::new(s).ok()
        }
    };
    let c_rules = c_opt(&padded[0]);
    let c_model = c_opt(&padded[1]);
    let c_layout = c_opt(&padded[2]);
    let c_variant = c_opt(&padded[3]);
    let c_options = c_opt(&padded[4]);

    let rule_names = XkbRuleNames {
        rules: c_rules.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        model: c_model.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        layout: c_layout.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        variant: c_variant.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        options: c_options.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
    };

    // SAFETY: `ctx` is created via `xkb_context_new(0)` and unreferenced before exit.
    let ctx = unsafe { (xkb.context_new)(0) };
    if ctx.is_null() {
        eprintln!("no xkb context");
        return 1;
    }
    // SAFETY: `ctx` is non-null and `rule_names` pointers outlive this call.
    let km = unsafe { (xkb.keymap_new_from_names)(ctx, &rule_names, 0) };
    if km.is_null() {
        // SAFETY: `ctx` is valid and non-null.
        unsafe { (xkb.context_unref)(ctx) };
        eprintln!("the keymap does not compile");
        return 1;
    }

    let codes: Vec<String> = if padded[2].is_empty() {
        vec!["us".to_string()]
    } else {
        padded[2].split(',').map(|c| c.trim().to_string()).collect()
    };
    let key_names = build_key_names();
    let key_cnames: Vec<(String, CString)> = key_names
        .into_iter()
        .filter_map(|k| CString::new(k.as_str()).ok().map(|cs| (k, cs)))
        .collect();

    // SAFETY: `km` is valid and non-null.
    let num_layouts = unsafe { (xkb.keymap_num_layouts)(km) };
    let mut layouts_out = Vec::with_capacity(num_layouts as usize);
    let mut name_buf = [0u8; 64];

    for li in 0..num_layouts {
        let mut keys_map = Map::new();
        for (kname, kc_str) in &key_cnames {
            // SAFETY: `km` and `kc_str` are valid.
            let kc: c_uint = unsafe { (xkb.keymap_key_by_name)(km, kc_str.as_ptr()) };
            if kc == XKB_KEYCODE_INVALID || kc == 0 {
                continue;
            }
            let mut levels = Vec::with_capacity(4);
            let mut any_present = false;
            for lv in 0..4u32 {
                let mut syms: *const u32 = ptr::null();
                // SAFETY: `km` is valid and `syms` receives a pointer owned by `km`.
                let n = unsafe { (xkb.keymap_key_get_syms_by_level)(km, kc, li, lv, &mut syms) };
                if n < 1 || syms.is_null() {
                    levels.push(Value::Null);
                    continue;
                }
                // SAFETY: `n >= 1` guarantees `syms` points to at least one `xkb_keysym_t`.
                let sym = unsafe { *syms };
                // SAFETY: `name_buf` has 64 writable bytes.
                let name_len = unsafe {
                    (xkb.keysym_get_name)(
                        sym,
                        name_buf.as_mut_ptr().cast::<c_char>(),
                        name_buf.len(),
                    )
                };
                let sname = if name_len > 0 && (name_len as usize) < name_buf.len() {
                    // SAFETY: `xkb_keysym_get_name` wrote `name_len` bytes + NUL inside `name_buf`.
                    unsafe { CStr::from_ptr(name_buf.as_ptr().cast::<c_char>()) }
                        .to_string_lossy()
                        .into_owned()
                } else {
                    String::new()
                };
                if let Some((dc, dm)) = dead_key_info(&sname) {
                    any_present = true;
                    levels.push(json!({ "c": dc, "n": sname, "m": dm }));
                    continue;
                }
                // SAFETY: Pure lookup function in `libxkbcommon`.
                let cp = unsafe { (xkb.keysym_to_utf32)(sym) };
                if cp >= 0x20
                    && cp != 0x7f
                    && let Some(ch) = char::from_u32(cp)
                {
                    any_present = true;
                    levels.push(json!({ "c": ch.to_string(), "n": sname }));
                } else {
                    levels.push(Value::Null);
                }
            }
            if any_present {
                keys_map.insert(kname.clone(), Value::Array(levels));
            }
        }
        // SAFETY: `km` is valid and `li < num_layouts`.
        let lname_ptr = unsafe { (xkb.keymap_layout_get_name)(km, li) };
        let lname = if lname_ptr.is_null() {
            String::new()
        } else {
            // SAFETY: `xkb_keymap_layout_get_name` returns a NUL-terminated string owned by `km`.
            unsafe { CStr::from_ptr(lname_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        layouts_out.push(json!({
            "code": codes.get(li as usize).cloned().unwrap_or_default(),
            "name": lname,
            "keys": Value::Object(keys_map),
        }));
    }

    // SAFETY: `km` and `ctx` are non-null and no longer needed.
    unsafe {
        (xkb.keymap_unref)(km);
        (xkb.context_unref)(ctx);
    }

    println!("{}", json!({ "layouts": layouts_out }));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_list_count() {
        // 3 + 12 + 12 + 11 + 10 = 48 keys
        assert_eq!(build_key_names().len(), 48);
        assert!(dead_key_info("dead_acute").is_some());
    }

    #[test]
    fn dl_guard_and_load_sym_missing_symbol() {
        // SAFETY: `dlopen(NULL, RTLD_LAZY)` opens the main program handle safely.
        let handle = unsafe { libc::dlopen(ptr::null(), libc::RTLD_LAZY) };
        assert!(!handle.is_null());
        let _guard = DlHandle(handle);
        // SAFETY: `handle` is valid and symbol name is a NUL-terminated `&CStr`.
        let missing: Option<unsafe extern "C" fn()> =
            unsafe { load_sym(handle, c"lucid_nonexistent_xkb_symbol_xyz") };
        assert!(missing.is_none());
    }
}
