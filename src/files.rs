//! The adapter's own files in its data folder (its working directory): the owned-games cache,
//! the installed records, the account name and gogdl's auth file. Written atomically, 0600.
use crate::gog::CLIENT_ID;
use crate::rpc::{Fail, fail};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const LIBRARY: &str = "library.json";
pub const INSTALLED: &str = "installed.json";
pub const ACCOUNT: &str = "account.json";

pub fn auth_file() -> PathBuf {
    PathBuf::from("gogdl/auth.json")
}

pub fn read(path: impl AsRef<Path>) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub fn write(path: impl AsRef<Path>, value: &Value) -> Result<(), Fail> {
    let path = path.as_ref();
    let storage = |e: std::io::Error| fail("storage", format!("{}: {e}", path.display()));
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(storage)?;
    }
    let tmp = path.with_extension("tmp");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(storage)?;
    f.write_all(value.to_string().as_bytes()).map_err(storage)?;
    f.sync_all().map_err(storage)?;
    fs::rename(&tmp, path).map_err(storage)
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Writes gogdl's auth file from a token reply, stamped with the time it was issued.
pub fn write_auth(token: &Value) -> Result<(), Fail> {
    let mut credentials = token.clone();
    credentials["loginTime"] = json!(now());
    write(auth_file(), &json!({ CLIENT_ID: credentials }))
}

/// The credentials in gogdl's auth file.
pub fn auth() -> Option<Value> {
    read(auth_file())
        .map(|f| f[CLIENT_ID].clone())
        .filter(|c| c["refresh_token"].is_string())
}

pub fn expired(credentials: &Value) -> bool {
    let issued = credentials["loginTime"].as_f64().unwrap_or(0.0);
    let lasts = credentials["expires_in"].as_f64().unwrap_or(0.0);
    now() > issued + lasts - 60.0
}

pub fn installed() -> Map<String, Value> {
    match read(INSTALLED) {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

pub fn record(game: &str) -> Option<Value> {
    installed().remove(game)
}

/// The marker a download job writes before it starts gogdl: its cleanup removes the game
/// folder only when this is there, so a folder the job did not create is never deleted.
pub fn partial(game: &str) -> PathBuf {
    Path::new("partial").join(game)
}

/// Sets (or with `None` drops) the installed record of `game`.
pub fn set_record(game: &str, record: Option<Value>) -> Result<(), Fail> {
    let mut all = installed();
    match record {
        Some(r) => all.insert(game.to_owned(), r),
        None => all.remove(game),
    };
    write(INSTALLED, &Value::Object(all))
}
