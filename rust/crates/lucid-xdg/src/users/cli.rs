use super::dbus::{
    OpErr, friendly_err, op_create, op_delete, op_set, probe_dbus, prop_bool, prop_i64, prop_str,
};
use super::nss::{
    ADMIN_GROUPS, NssPasswd, all_offer_groups, avatar_for, canon_shell, groups_of, read_nss_groups,
    read_nss_passwd, read_shells, readable_file, valid_username,
};
use image::imageops::FilterType;
use serde_json::{Map, Value, json};
use sha_crypt::{PasswordHasher, ShaCrypt};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use zbus::Connection;

const AVATAR_PX: u32 = 256;
const HISTORY_MAX: usize = 12;
const HISTORY_BYTES: u64 = 8 * 1024 * 1024;
const SYS_FACE_DIRS: [&str; 5] = [
    "/usr/share/sddm/faces",
    "/usr/share/pixmaps/faces",
    "/usr/share/plasma/avatars",
    "/usr/share/lightdm/avatars",
    "/usr/share/apps/kdm/pics/users",
];
const FACE_EXTS: [&str; 5] = [".png", ".jpg", ".jpeg", ".webp", ".icon"];

/// Entrypoint for `lucid-rs usertool-probe`.
pub fn run_usertool_probe() -> i32 {
    // SAFETY: `getuid()` cannot fail.
    let me = unsafe { libc::getuid() };
    let passwd = read_nss_passwd();
    let groups = read_nss_groups();

    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        println!(
            "{}",
            json!({"ok": false, "error": "failed to start async runtime", "kind": "error"})
        );
        return 0;
    };

    let (accounts, online_uids) = match rt.block_on(probe_dbus()) {
        Ok(res) => res,
        Err(err) => {
            let (kind, msg) = friendly_err(&err);
            println!("{}", json!({"ok": false, "error": msg, "kind": kind}));
            return 0;
        }
    };

    let pw_by_name: HashMap<&str, &NssPasswd> =
        passwd.iter().map(|p| (p.name.as_str(), p)).collect();
    let home_by_name: HashMap<&str, &str> = passwd
        .iter()
        .map(|p| (p.name.as_str(), p.dir.as_str()))
        .collect();
    let grp_by_gid: HashMap<u32, &str> = groups.iter().map(|g| (g.gid, g.name.as_str())).collect();
    let people: HashSet<&str> = passwd.iter().map(|p| p.name.as_str()).collect();

    let mut seen_uids: HashSet<u32> = HashSet::new();
    let mut users: Vec<(bool, u32, Value)> = Vec::new();

    for props in &accounts {
        if prop_bool(props, "SystemAccount") {
            continue;
        }
        let uid = prop_i64(props, "Uid", 0) as u32;
        let name = prop_str(props, "UserName");
        seen_uids.insert(uid);
        let is_me = uid == me;
        let mut obj = Map::new();
        obj.insert("uid".into(), json!(uid));
        obj.insert("name".into(), json!(name));
        obj.insert("realName".into(), json!(prop_str(props, "RealName")));
        obj.insert(
            "accountType".into(),
            json!(prop_i64(props, "AccountType", 0)),
        );
        obj.insert(
            "avatar".into(),
            json!(avatar_for(
                &name,
                &prop_str(props, "IconFile"),
                &home_by_name
            )),
        );
        obj.insert("locked".into(), json!(prop_bool(props, "Locked")));
        obj.insert(
            "shell".into(),
            json!(canon_shell(&prop_str(props, "Shell"))),
        );
        obj.insert("home".into(), json!(prop_str(props, "HomeDirectory")));
        obj.insert("email".into(), json!(prop_str(props, "Email")));
        obj.insert("location".into(), json!(prop_str(props, "Location")));
        obj.insert(
            "autoLogin".into(),
            json!(prop_bool(props, "AutomaticLogin")),
        );
        obj.insert(
            "passwordMode".into(),
            json!(prop_i64(props, "PasswordMode", 0)),
        );
        obj.insert(
            "passwordHint".into(),
            json!(prop_str(props, "PasswordHint")),
        );
        obj.insert("lastLogin".into(), json!(prop_i64(props, "LoginTime", 0)));
        obj.insert("logins".into(), json!(prop_i64(props, "LoginFrequency", 0)));
        obj.insert(
            "groups".into(),
            json!(groups_of(&name, &pw_by_name, &grp_by_gid, &groups)),
        );
        obj.insert("online".into(), json!(online_uids.contains(&uid)));
        obj.insert("isMe".into(), json!(is_me));
        users.push((!is_me, uid, Value::Object(obj)));
    }

    for pw in &passwd {
        if seen_uids.contains(&pw.uid) || pw.uid < 1000 || pw.uid >= 65534 {
            continue;
        }
        let u_groups = groups_of(&pw.name, &pw_by_name, &grp_by_gid, &groups);
        let acct_type = if u_groups.iter().any(|g| ADMIN_GROUPS.contains(&g.as_str())) {
            1
        } else {
            0
        };
        let real_name = pw.gecos.split(',').next().unwrap_or("");
        let is_me = pw.uid == me;
        let obj = json!({
            "uid": pw.uid,
            "name": pw.name,
            "realName": real_name,
            "accountType": acct_type,
            "avatar": avatar_for(&pw.name, "", &home_by_name),
            "locked": false,
            "shell": canon_shell(&pw.shell),
            "home": pw.dir,
            "email": "",
            "location": "",
            "autoLogin": false,
            "passwordMode": 0,
            "passwordHint": "",
            "lastLogin": 0,
            "logins": 0,
            "groups": u_groups,
            "online": online_uids.contains(&pw.uid),
            "isMe": is_me,
            "uncached": true,
        });
        users.push((!is_me, pw.uid, obj));
    }

    users.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let sorted_users: Vec<Value> = users.into_iter().map(|(_, _, v)| v).collect();

    let my_name = passwd
        .iter()
        .find(|p| p.uid == me)
        .map(|p| p.name.as_str())
        .unwrap_or("");
    let can_admin = if my_name.is_empty() {
        false
    } else {
        groups_of(my_name, &pw_by_name, &grp_by_gid, &groups)
            .iter()
            .any(|g| ADMIN_GROUPS.contains(&g.as_str()))
    };

    println!(
        "{}",
        json!({
            "ok": true,
            "me": me,
            "users": sorted_users,
            "shells": read_shells(),
            "groups": all_offer_groups(&groups, &people),
            "canAdmin": can_admin,
        })
    );
    0
}

fn fail_user(msg: &str, kind: &str) -> i32 {
    println!("{}", json!({ "ok": false, "error": msg, "kind": kind }));
    0
}

pub(super) fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = msg.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    format!(
        "{:08x}{:08x}{:08x}{:08x}{:08x}",
        h[0], h[1], h[2], h[3], h[4]
    )
}

fn cmd_faces() -> i32 {
    let mut dirs: Vec<PathBuf> = SYS_FACE_DIRS.iter().map(PathBuf::from).collect();
    dirs.push(crate::home_dir().join(".local/share/lucid/avatars"));
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        for f in names {
            if f.starts_with("root.") || f.starts_with('.') {
                continue;
            }
            let p = dir.join(&f);
            let p_str = p.to_string_lossy().into_owned();
            let low = f.to_ascii_lowercase();
            if readable_file(&p_str) && FACE_EXTS.iter().any(|ext| low.ends_with(ext)) {
                let stem = f.trim_start_matches('.').split('.').next().unwrap_or("");
                let label = if stem.is_empty() { "Default" } else { stem };
                out.push(json!({ "path": p_str, "name": label }));
            }
        }
    }
    println!("{}", json!({ "ok": true, "faces": out }));
    0
}

fn history_dir(uid: u32, make: bool) -> PathBuf {
    let d = crate::home_dir()
        .join(".local/share/lucid/avatars/history")
        .join(uid.to_string());
    if make {
        let _ = fs::create_dir_all(&d);
        let _ = fs::set_permissions(&d, fs::Permissions::from_mode(0o700));
    }
    d
}

fn history_items(uid: u32) -> Vec<(String, i64, u64)> {
    let d = history_dir(uid, false);
    let Ok(rd) = fs::read_dir(&d) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in rd.flatten() {
        let Ok(fname) = entry.file_name().into_string() else {
            continue;
        };
        if !fname.to_ascii_lowercase().ends_with(".png") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let when = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        items.push((path.to_string_lossy().into_owned(), when, meta.len()));
    }
    items.sort_by_key(|a| std::cmp::Reverse(a.1));
    items
}

fn history_trim(uid: u32) {
    let items = history_items(uid);
    let mut used = 0u64;
    for (n, (path, _, bytes)) in items.into_iter().enumerate() {
        used = used.saturating_add(bytes);
        if n < HISTORY_MAX && used <= HISTORY_BYTES {
            continue;
        }
        let _ = fs::remove_file(path);
    }
}

pub(super) fn encode_square_avatar_png(source: &str) -> Result<Vec<u8>, String> {
    let mut reader = image::ImageReader::open(source).map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| e.to_string())?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return Err("image has zero dimensions".to_owned());
    }
    let side = w.min(h);
    let cropped = img.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let final_img = if side != AVATAR_PX {
        cropped.resize_exact(AVATAR_PX, AVATAR_PX, FilterType::Triangle)
    } else {
        cropped
    };
    let mut out = Cursor::new(Vec::new());
    final_img
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

pub(super) fn history_push(uid: u32, source: &str) {
    if !readable_file(source) {
        return;
    }
    let Ok(data) = encode_square_avatar_png(source) else {
        return;
    };
    let d = history_dir(uid, true);
    let dest = d.join(format!("{}.png", sha1_hex(&data)));
    if dest.exists() {
        if let Ok(f) = OpenOptions::new().write(true).open(&dest) {
            let _ = f.set_modified(SystemTime::now());
        }
    } else if fs::write(&dest, &data).is_ok() {
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
    }
    history_trim(uid);
}

pub(super) fn stage_avatar_temp(png: &[u8]) -> Result<tempfile::NamedTempFile, String> {
    let mut tmp = tempfile::Builder::new()
        .prefix("lucid-avatar-")
        .suffix(".png")
        .tempfile()
        .map_err(|e| e.to_string())?;
    tmp.write_all(png).map_err(|e| e.to_string())?;
    tmp.flush().map_err(|e| e.to_string())?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())?;
    Ok(tmp)
}

pub(super) fn write_home_face(png: &[u8]) -> Result<(), String> {
    let home = crate::home_dir();
    let dest = home.join(".face");
    let mut tmp = tempfile::Builder::new()
        .prefix(".face.tmp-")
        .tempfile_in(&home)
        .map_err(|e| e.to_string())?;
    tmp.write_all(png).map_err(|e| e.to_string())?;
    tmp.as_file().sync_all().map_err(|e| e.to_string())?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o644))
        .map_err(|e| e.to_string())?;
    tmp.persist(&dest).map_err(|e| e.error.to_string())?;
    Ok(())
}

pub(super) fn cmd_uid_arg(cmd: &Value) -> Result<u32, String> {
    match cmd.get("uid") {
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(|x| u32::try_from(x).ok())
            .ok_or_else(|| "bad uid".to_owned()),
        Some(Value::String(s)) => s.parse::<u32>().map_err(|e| e.to_string()),
        _ => Err("missing uid".to_owned()),
    }
}

fn cmd_history(cmd: &Value) -> i32 {
    let Ok(uid) = cmd_uid_arg(cmd) else {
        return fail_user("The command could not be read.", "error");
    };
    let items: Vec<Value> = history_items(uid)
        .into_iter()
        .map(|(path, when, bytes)| json!({ "path": path, "when": when, "bytes": bytes }))
        .collect();
    println!("{}", json!({ "ok": true, "items": items }));
    0
}

fn cmd_history_clear(cmd: &Value) -> i32 {
    let Ok(uid) = cmd_uid_arg(cmd) else {
        return fail_user("The command could not be read.", "error");
    };
    let d = history_dir(uid, false);
    if let Ok(rd) = fs::read_dir(&d) {
        for entry in rd.flatten() {
            if let Ok(fname) = entry.file_name().into_string()
                && fname.to_ascii_lowercase().ends_with(".png")
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    println!("{}", json!({ "ok": true, "items": [] }));
    0
}

pub(super) fn hash_password(plain: &str) -> Result<String, OpErr> {
    if plain.is_empty() || plain.contains(['\n', '\0']) {
        return Err(OpErr::Msg(
            "error",
            "Password must not be empty or contain NUL or newline characters.".to_owned(),
        ));
    }
    let hash = ShaCrypt::SHA512
        .hash_password(plain.as_bytes())
        .map_err(|_| {
            OpErr::Msg(
                "error",
                "Could not hash the password on this machine.".to_owned(),
            )
        })?;
    let s = hash.as_str().to_owned();
    if !s.starts_with("$6$") {
        return Err(OpErr::Msg(
            "error",
            "Could not hash the password on this machine.".to_owned(),
        ));
    }
    Ok(s)
}

pub(super) fn set_groups_cli(name: &str, wanted_arr: &[Value]) -> Result<Vec<String>, OpErr> {
    if !valid_username(name) {
        return Err(OpErr::Msg("error", "Invalid username.".to_owned()));
    }
    let passwd = read_nss_passwd();
    let groups = read_nss_groups();
    let pw_by_name: HashMap<&str, &NssPasswd> =
        passwd.iter().map(|p| (p.name.as_str(), p)).collect();
    let grp_by_gid: HashMap<u32, &str> = groups.iter().map(|g| (g.gid, g.name.as_str())).collect();

    let have: HashSet<String> = groups_of(name, &pw_by_name, &grp_by_gid, &groups)
        .into_iter()
        .collect();
    let primary = pw_by_name
        .get(name)
        .and_then(|p| grp_by_gid.get(&p.gid).copied())
        .unwrap_or("");
    let known: HashSet<&str> = groups.iter().map(|g| g.name.as_str()).collect();
    let wanted: HashSet<String> = wanted_arr
        .iter()
        .filter_map(|v| v.as_str().map(ToOwned::to_owned))
        .collect();

    let eligible = |g: &str| known.contains(g) && g != primary && !ADMIN_GROUPS.contains(&g);
    let mut add: Vec<String> = wanted
        .difference(&have)
        .filter(|g| eligible(g))
        .cloned()
        .collect();
    let mut drop: Vec<String> = have
        .difference(&wanted)
        .filter(|g| eligible(g))
        .cloned()
        .collect();
    add.sort();
    drop.sort();
    if add.is_empty() && drop.is_empty() {
        return Ok(Vec::new());
    }

    let mut stmts = Vec::with_capacity(add.len() + drop.len());
    let mut sh_args: Vec<String> = Vec::with_capacity(1 + add.len() + drop.len());
    sh_args.push(name.to_owned());
    let mut idx = 2usize;
    for g in &add {
        stmts.push(format!("gpasswd -a -- \"$1\" \"${{{idx}}}\""));
        sh_args.push(g.clone());
        idx += 1;
    }
    for g in &drop {
        stmts.push(format!("gpasswd -d -- \"$1\" \"${{{idx}}}\""));
        sh_args.push(g.clone());
        idx += 1;
    }
    let script = format!("set -e && {}", stmts.join(" && "));
    let out = Command::new("pkexec")
        .args(["sh", "-c", &script, "--"])
        .args(&sh_args)
        .output()
        .map_err(|e| OpErr::Msg("error", e.to_string()))?;
    match out.status.code() {
        Some(0) => {
            let mut touched = add;
            touched.extend(drop);
            Ok(touched)
        }
        Some(126) => Err(OpErr::Msg("cancelled", "Cancelled.".to_owned())),
        Some(127) => Err(OpErr::Msg(
            "denied",
            "You were not authorised to change group membership.".to_owned(),
        )),
        _ => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let msg = stderr
                .trim()
                .lines()
                .last()
                .filter(|l| !l.is_empty())
                .unwrap_or("Group membership could not be changed.")
                .to_owned();
            Err(OpErr::Msg("error", msg))
        }
    }
}

pub(super) fn validate_deletable_uid(uid: u32, me: u32) -> Result<(), OpErr> {
    if uid == 0 || uid < 1000 {
        return Err(OpErr::Msg(
            "error",
            "System accounts cannot be deleted.".to_owned(),
        ));
    }
    if uid == me {
        return Err(OpErr::Msg(
            "error",
            "You cannot delete the account you are signed in to.".to_owned(),
        ));
    }
    Ok(())
}

/// Entrypoint for `lucid-rs usertool <probe|faces|history|history-clear|set|create|delete>`.
pub fn run_usertool(args: &[String]) -> i32 {
    let mode = args.first().map(String::as_str).unwrap_or("probe");
    match mode {
        "probe" => return run_usertool_probe(),
        "faces" => return cmd_faces(),
        _ => {}
    }

    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let cmd: Value = if raw.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(_) => return fail_user("The command could not be read.", "error"),
        }
    };

    match mode {
        "history" => return cmd_history(&cmd),
        "history-clear" => return cmd_history_clear(&cmd),
        "set" | "create" | "delete" => {}
        _ => return fail_user(&format!("Unknown mode “{mode}”."), "error"),
    }

    // SAFETY: `getuid()` cannot fail.
    let me = unsafe { libc::getuid() };
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return fail_user("failed to start async runtime", "error");
    };

    let res = rt.block_on(async {
        let conn = Connection::system().await?;
        match mode {
            "set" => op_set(&conn, &cmd, me).await,
            "create" => op_create(&conn, &cmd).await,
            "delete" => op_delete(&conn, &cmd, me).await,
            _ => unreachable!(),
        }
    });

    match res {
        Ok(val) => {
            println!("{val}");
            0
        }
        Err(OpErr::Dbus(e)) => {
            let (kind, msg) = friendly_err(&e);
            fail_user(&msg, kind)
        }
        Err(OpErr::Msg(kind, msg)) => fail_user(&msg, kind),
    }
}
