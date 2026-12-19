use super::cli::{
    cmd_uid_arg, encode_square_avatar_png, hash_password, history_push, set_groups_cli,
    stage_avatar_temp, validate_deletable_uid, write_home_face,
};
use super::nss::{avatar_for, passwd_has_user, read_nss_passwd, readable_file, valid_username};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::time::Duration;
use tokio::task::JoinSet;
use zbus::proxy::{CacheProperties, MethodFlags};
use zbus::{Connection, OwnedObjectPath, OwnedVariant as OwnedValue};

const ACCOUNTS_DEST: &str = "org.freedesktop.Accounts";
const ACCOUNTS_PATH: &str = "/org/freedesktop/Accounts";
const ACCOUNTS_IFACE: &str = "org.freedesktop.Accounts";
const USER_IFACE: &str = "org.freedesktop.Accounts.User";
const PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const LOGIND_DEST: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const LOGIND_IFACE: &str = "org.freedesktop.login1.Manager";
const AUTH_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub(super) enum OpErr {
    Dbus(zbus::Error),
    Msg(&'static str, String),
}

impl From<zbus::Error> for OpErr {
    fn from(e: zbus::Error) -> Self {
        Self::Dbus(e)
    }
}

pub(super) fn prop_str(props: &HashMap<String, OwnedValue>, key: &str) -> String {
    props
        .get(key)
        .and_then(lucid_core::dbus::val_str)
        .unwrap_or_default()
}

pub(super) fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> bool {
    props
        .get(key)
        .and_then(lucid_core::dbus::val_bool)
        .unwrap_or(false)
}

pub(super) fn prop_i64(props: &HashMap<String, OwnedValue>, key: &str, default: i64) -> i64 {
    props
        .get(key)
        .and_then(lucid_core::dbus::val_i64)
        .unwrap_or(default)
}

pub(super) fn friendly_err(err: &zbus::Error) -> (&'static str, String) {
    let text = err.to_string();
    if text.contains("Cancelled") || text.to_lowercase().contains("dismissed") {
        return ("cancelled", "Cancelled.".to_owned());
    }
    if text.contains("NotAuthorized")
        || text.contains("AccessDenied")
        || text.to_lowercase().contains("not authorized")
    {
        return (
            "denied",
            "Not authorised. The administrator password prompt was dismissed or not accepted — repeated wrong answers lock the account for a few minutes.".to_owned(),
        );
    }
    if text.contains("org.freedesktop.Accounts")
        && (text.contains("ServiceUnknown") || text.contains("not provided"))
    {
        return (
            "missing",
            "The accounts service is not available on this machine.".to_owned(),
        );
    }
    if let Some(tail) = text
        .rsplit(':')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return ("error", tail.to_owned());
    }
    ("error", text)
}

pub(super) async fn probe_dbus()
-> Result<(Vec<HashMap<String, OwnedValue>>, HashSet<u32>), zbus::Error> {
    let conn = Connection::system().await?;
    let reply = conn
        .call_method(
            Some(ACCOUNTS_DEST),
            ACCOUNTS_PATH,
            Some(ACCOUNTS_IFACE),
            "ListCachedUsers",
            &(),
        )
        .await?;
    let paths: Vec<OwnedObjectPath> = reply.body().deserialize()?;

    let mut set = JoinSet::new();
    for (idx, p) in paths.into_iter().enumerate() {
        let c = conn.clone();
        set.spawn(async move {
            let reply = c
                .call_method(
                    Some(ACCOUNTS_DEST),
                    p.as_str(),
                    Some(PROPS_IFACE),
                    "GetAll",
                    &(USER_IFACE,),
                )
                .await
                .ok()?;
            let props = reply
                .body()
                .deserialize::<HashMap<String, OwnedValue>>()
                .ok()?;
            Some((idx, props))
        });
    }

    let collect_accounts = async move {
        let mut indexed = Vec::new();
        while let Some(res) = set.join_next().await {
            if let Ok(Some(item)) = res {
                indexed.push(item);
            }
        }
        indexed.sort_by_key(|(idx, _)| *idx);
        indexed
            .into_iter()
            .map(|(_, props)| props)
            .collect::<Vec<_>>()
    };

    let fetch_logind = async {
        let mut online_uids = HashSet::new();
        if let Ok(reply) = conn
            .call_method(
                Some(LOGIND_DEST),
                LOGIND_PATH,
                Some(LOGIND_IFACE),
                "ListUsers",
                &(),
            )
            .await
            && let Ok(listed) = reply
                .body()
                .deserialize::<Vec<(u32, String, OwnedObjectPath)>>()
        {
            for (uid, _, _) in listed {
                online_uids.insert(uid);
            }
        }
        online_uids
    };

    let (accounts, online_uids) = tokio::join!(collect_accounts, fetch_logind);
    Ok((accounts, online_uids))
}

async fn call_auth<B, R>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<R, OpErr>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    let res = tokio::time::timeout(AUTH_TIMEOUT, async {
        let proxy = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
            .destination(ACCOUNTS_DEST)
            .path(path)
            .interface(iface)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        proxy
            .call_with_flags::<_, _, R>(method, MethodFlags::ALLOW_INTERACTIVE_AUTH, body)
            .await
    })
    .await
    .map_err(|_| OpErr::Msg("error", "Timed out waiting for authorisation.".to_owned()))??;
    res.ok_or_else(|| OpErr::Msg("error", "Empty D-Bus reply.".to_owned()))
}

async fn call_auth_void<B>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> Result<(), OpErr>
where
    B: serde::ser::Serialize + zbus::zvariant::DynamicType,
{
    tokio::time::timeout(AUTH_TIMEOUT, async {
        let proxy = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
            .destination(ACCOUNTS_DEST)
            .path(path)
            .interface(iface)
            .cache_properties(CacheProperties::No)
            .build()
            .await?;
        proxy
            .call_with_flags::<_, _, ()>(method, MethodFlags::ALLOW_INTERACTIVE_AUTH, body)
            .await
    })
    .await
    .map_err(|_| OpErr::Msg("error", "Timed out waiting for authorisation.".to_owned()))??;
    Ok(())
}

async fn user_path_by_uid(conn: &Connection, uid: u32) -> Result<String, OpErr> {
    let p: OwnedObjectPath = call_auth(
        conn,
        ACCOUNTS_PATH,
        ACCOUNTS_IFACE,
        "FindUserById",
        &(i64::from(uid),),
    )
    .await?;
    Ok(p.to_string())
}

async fn user_props(conn: &Connection, path: &str) -> Result<HashMap<String, OwnedValue>, OpErr> {
    call_auth(conn, path, PROPS_IFACE, "GetAll", &(USER_IFACE,)).await
}

pub(super) async fn op_set(conn: &Connection, cmd: &Value, me: u32) -> Result<Value, OpErr> {
    let uid = cmd_uid_arg(cmd)
        .map_err(|_| OpErr::Msg("error", "The command could not be read.".to_owned()))?;
    let path = user_path_by_uid(conn, uid).await?;
    let props = user_props(conn, &path).await?;
    let mut name = prop_str(&props, "UserName");
    let is_me = uid == me;
    let mut done: Vec<&'static str> = Vec::new();

    if let Some(rn) = cmd.get("realName").and_then(|v| v.as_str())
        && rn != prop_str(&props, "RealName")
    {
        call_auth_void(conn, &path, USER_IFACE, "SetRealName", &(rn,)).await?;
        done.push("realName");
    }
    if let Some(un) = cmd.get("userName").and_then(|v| v.as_str())
        && un != name
    {
        let want = un.trim();
        if !valid_username(want) {
            return Err(OpErr::Msg(
                "error",
                "A username must start with a letter and use only lowercase letters, digits, - and _.".to_owned(),
            ));
        }
        if passwd_has_user(want) {
            return Err(OpErr::Msg(
                "error",
                format!("There is already an account called “{want}”."),
            ));
        }
        call_auth_void(conn, &path, USER_IFACE, "SetUserName", &(want,)).await?;
        name = want.to_owned();
        done.push("userName");
    }
    if let Some(em) = cmd.get("email").and_then(|v| v.as_str())
        && em != prop_str(&props, "Email")
    {
        call_auth_void(conn, &path, USER_IFACE, "SetEmail", &(em,)).await?;
        done.push("email");
    }
    if let Some(loc) = cmd.get("location").and_then(|v| v.as_str())
        && loc != prop_str(&props, "Location")
    {
        call_auth_void(conn, &path, USER_IFACE, "SetLocation", &(loc,)).await?;
        done.push("location");
    }
    if let Some(sh) = cmd.get("shell").and_then(|v| v.as_str())
        && !sh.is_empty()
        && sh != prop_str(&props, "Shell")
    {
        call_auth_void(conn, &path, USER_IFACE, "SetShell", &(sh,)).await?;
        done.push("shell");
    }
    if let Some(at) = cmd.get("accountType").and_then(|v| v.as_i64())
        && at != prop_i64(&props, "AccountType", 0)
    {
        call_auth_void(conn, &path, USER_IFACE, "SetAccountType", &(at as i32,)).await?;
        done.push("accountType");
    }
    if let Some(ph) = cmd.get("passwordHint").and_then(|v| v.as_str())
        && ph != prop_str(&props, "PasswordHint")
    {
        call_auth_void(conn, &path, USER_IFACE, "SetPasswordHint", &(ph,)).await?;
        done.push("passwordHint");
    }
    if let Some(al) = cmd.get("autoLogin").and_then(|v| v.as_bool())
        && al != prop_bool(&props, "AutomaticLogin")
    {
        call_auth_void(conn, &path, USER_IFACE, "SetAutomaticLogin", &(al,)).await?;
        done.push("autoLogin");
    }

    if let Some(av) = cmd.get("avatar").and_then(|v| v.as_str()) {
        if !av.is_empty() && !readable_file(av) {
            return Err(OpErr::Msg(
                "error",
                "That image could not be read.".to_owned(),
            ));
        }
        let passwd = read_nss_passwd();
        let home_by_name: HashMap<&str, &str> = passwd
            .iter()
            .map(|p| (p.name.as_str(), p.dir.as_str()))
            .collect();
        let cur_av = avatar_for(&name, &prop_str(&props, "IconFile"), &home_by_name);
        history_push(uid, &cur_av);
        if av.is_empty() {
            call_auth_void(conn, &path, USER_IFACE, "SetIconFile", &("",)).await?;
            if is_me {
                let _ = fs::remove_file(crate::home_dir().join(".face"));
            }
        } else {
            let png = encode_square_avatar_png(av)
                .map_err(|e| OpErr::Msg("error", format!("That image could not be used: {e}")))?;
            let tmp = stage_avatar_temp(&png)
                .map_err(|e| OpErr::Msg("error", format!("That image could not be used: {e}")))?;
            let tmp_path = tmp.path().to_string_lossy().into_owned();
            call_auth_void(conn, &path, USER_IFACE, "SetIconFile", &(&tmp_path,)).await?;
            if is_me {
                write_home_face(&png).map_err(|e| {
                    OpErr::Msg("error", format!("That image could not be used: {e}"))
                })?;
            }
        }
        done.push("avatar");
    }

    if let Some(pw) = cmd.get("password").and_then(|v| v.as_str())
        && !pw.is_empty()
    {
        let hint = cmd
            .get("passwordHint")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| prop_str(&props, "PasswordHint"));
        let hashed = hash_password(pw)?;
        call_auth_void(conn, &path, USER_IFACE, "SetPassword", &(&hashed, &hint)).await?;
        done.push("password");
    }
    if let Some(pm) = cmd.get("passwordMode").and_then(|v| v.as_i64())
        && pm != prop_i64(&props, "PasswordMode", 0)
    {
        call_auth_void(conn, &path, USER_IFACE, "SetPasswordMode", &(pm as i32,)).await?;
        done.push("passwordMode");
    }
    if let Some(lk) = cmd.get("locked").and_then(|v| v.as_bool())
        && lk != prop_bool(&props, "Locked")
    {
        call_auth_void(conn, &path, USER_IFACE, "SetLocked", &(lk,)).await?;
        done.push("locked");
    }
    if let Some(grps) = cmd.get("groups").and_then(|v| v.as_array()) {
        let touched = set_groups_cli(&name, grps)?;
        if !touched.is_empty() {
            done.push("groups");
        }
    }
    Ok(json!({ "ok": true, "changed": done, "uid": uid }))
}

pub(super) async fn op_create(conn: &Connection, cmd: &Value) -> Result<Value, OpErr> {
    let name = cmd
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_owned();
    if !valid_username(&name) {
        return Err(OpErr::Msg(
            "error",
            "A username must start with a letter and use only lowercase letters, digits, - and _."
                .to_owned(),
        ));
    }
    if passwd_has_user(&name) {
        return Err(OpErr::Msg(
            "error",
            format!("There is already an account called “{name}”."),
        ));
    }
    let real_name = cmd.get("realName").and_then(|v| v.as_str()).unwrap_or("");
    let acct_type = cmd.get("accountType").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let obj_path: OwnedObjectPath = call_auth(
        conn,
        ACCOUNTS_PATH,
        ACCOUNTS_IFACE,
        "CreateUser",
        &(&name, real_name, acct_type),
    )
    .await?;
    let p_str = obj_path.to_string();
    let props = user_props(conn, &p_str).await?;
    let uid = prop_i64(&props, "Uid", 0);

    if let Some(pw) = cmd.get("password").and_then(|v| v.as_str())
        && !pw.is_empty()
    {
        let hint = cmd
            .get("passwordHint")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let hashed = hash_password(pw)?;
        call_auth_void(conn, &p_str, USER_IFACE, "SetPassword", &(&hashed, hint)).await?;
    } else if let Some(pm) = cmd.get("passwordMode").and_then(|v| v.as_i64()) {
        call_auth_void(conn, &p_str, USER_IFACE, "SetPasswordMode", &(pm as i32,)).await?;
    }
    if let Some(sh) = cmd.get("shell").and_then(|v| v.as_str())
        && !sh.is_empty()
    {
        call_auth_void(conn, &p_str, USER_IFACE, "SetShell", &(sh,)).await?;
    }
    if let Some(grps) = cmd.get("groups").and_then(|v| v.as_array())
        && !grps.is_empty()
    {
        let _ = set_groups_cli(&name, grps)?;
    }
    Ok(json!({ "ok": true, "uid": uid, "name": name }))
}

pub(super) async fn op_delete(conn: &Connection, cmd: &Value, me: u32) -> Result<Value, OpErr> {
    let uid = cmd_uid_arg(cmd)
        .map_err(|_| OpErr::Msg("error", "The command could not be read.".to_owned()))?;
    validate_deletable_uid(uid, me)?;
    let rm = cmd
        .get("removeFiles")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    call_auth_void(
        conn,
        ACCOUNTS_PATH,
        ACCOUNTS_IFACE,
        "DeleteUser",
        &(i64::from(uid), rm),
    )
    .await?;
    Ok(json!({ "ok": true, "uid": uid }))
}
