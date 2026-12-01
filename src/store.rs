//! The protocol 3 store methods: account, library, install plans, job plans and launch plans.
use crate::files::{self, ACCOUNT, LIBRARY};
use crate::gog;
use crate::rpc::{Fail, Io, fail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CAPABILITIES: [&str; 9] = [
    "account",
    "download",
    "update",
    "verify",
    "repair",
    "move",
    "uninstall",
    "import",
    "launch",
];

/// The adapter's program and the pinned gogdl beside it (`<install>/tools/gogdl`).
pub fn exe() -> PathBuf {
    std::env::current_exe().expect("own path")
}

pub fn gogdl() -> PathBuf {
    exe()
        .parent()
        .and_then(Path::parent)
        .map(|install| install.join("tools/gogdl"))
        .expect("installed under bin/")
}

pub struct Adapter {
    /// The sign-in page was shown and its finish address is awaited.
    asked: bool,
}

impl Adapter {
    pub fn new() -> Self {
        Self { asked: false }
    }

    pub fn handle(&mut self, io: &mut Io, method: &str, p: &Value) -> Result<Value, Fail> {
        match method {
            "hello" => Ok(json!({
                "protocol": 3,
                "version": env!("CARGO_PKG_VERSION"),
                "roles": ["store"],
                "features": ["jobs", "store.route_facts"],
                "store": {"name": "GOG", "capabilities": CAPABILITIES, "cloud": "none"},
            })),
            "account.get" => account(io),
            "account.sign_in_step" => self.sign_in(io, &p["input"]),
            "account.sign_out" => {
                io.set_secret("refresh_token", None)?;
                for file in [files::auth_file(), ACCOUNT.into(), LIBRARY.into()] {
                    let _ = std::fs::remove_file(file);
                }
                Ok(json!({}))
            }
            "store.library" => library(io),
            "store.sync" => {
                if io.secret("refresh_token")?.is_some() {
                    owned(io, true)?;
                }
                Ok(json!({}))
            }
            "store.plan_install" => plan_install(io, &p["request"]),
            "job.plan" => job_plan(p),
            "job.finished" => {
                // gogdl may have refreshed the tokens in its own file during the job.
                if let Some(fresh) =
                    files::auth().and_then(|c| c["refresh_token"].as_str().map(str::to_owned))
                    && io
                        .secret("refresh_token")?
                        .is_some_and(|kept| kept != fresh)
                {
                    io.set_secret("refresh_token", Some(&fresh))?;
                }
                Ok(json!({}))
            }
            "store.route_facts" => route_facts(io, p["game"].as_str().unwrap_or("")),
            "launch.plan" => launch_plan(p["game"].as_str().unwrap_or("")),
            _ => Err(fail("unknown-method", format!("{method} is not known"))),
        }
    }

    fn sign_in(&mut self, io: &mut Io, input: &Value) -> Result<Value, Fail> {
        match input["input"].as_str().unwrap_or("") {
            "start" => {
                if io.secret("refresh_token")?.is_some() {
                    return Err(fail("already-signed-in", "Sign out of GOG first"));
                }
                self.asked = true;
                Ok(json!({"step": "web_page", "url": gog::login_url(),
                    "finish_prefix": gog::FINISH_PREFIX,
                    "navigation": {"allowed_origins": ["https://auth.gog.com", "https://login.gog.com",
                        "https://embed.gog.com", "https://www.gog.com"], "public_https": true,
                        // GOG's Google, Steam, Discord and Xbox buttons open their pop-up here first.
                        "popup_domains": ["external-accounts.gog.com"]}}))
            }
            "cancel" => {
                self.asked = false;
                Ok(json!({"step": "done", "account": account(io)?}))
            }
            "web_page" if self.asked => {
                let code = input["finish_url"]
                    .as_str()
                    .and_then(gog::code_from)
                    .ok_or_else(|| {
                        fail(
                            "signin-rejected",
                            "GOG sign in did not finish. Sign in again",
                        )
                    })?;
                let token = gog::exchange(&code)?;
                let name = gog::user_name(token["access_token"].as_str().unwrap_or(""))?;
                files::write_auth(&token)?;
                files::write(ACCOUNT, &json!({"name": name}))?;
                io.set_secret("refresh_token", token["refresh_token"].as_str())?;
                self.asked = false;
                Ok(json!({"step": "done", "account": account(io)?}))
            }
            _ => Err(fail("signin-out-of-order", "Start signing in first")),
        }
    }
}

fn account(io: &mut Io) -> Result<Value, Fail> {
    Ok(match io.secret("refresh_token")? {
        Some(_) => json!({"state": "connected",
            "name": files::read(ACCOUNT).and_then(|a| a["name"].as_str().map(str::to_owned))}),
        None => json!({"state": "signed_out"}),
    })
}

/// A fresh access token. gogdl's auth file is rebuilt from the kept refresh token when it is
/// missing (a new data folder) or expired.
fn access(io: &mut Io) -> Result<String, Fail> {
    if let Some(credentials) = files::auth().filter(|c| !files::expired(c)) {
        return Ok(credentials["access_token"]
            .as_str()
            .unwrap_or("")
            .to_owned());
    }
    let kept = match files::auth() {
        Some(c) => c["refresh_token"].as_str().map(str::to_owned),
        None => io.secret("refresh_token")?,
    }
    .ok_or_else(|| fail("signin-required", "Sign in to GOG first"))?;
    let token = gog::refresh(&kept)?;
    files::write_auth(&token)?;
    io.set_secret("refresh_token", token["refresh_token"].as_str())?;
    Ok(token["access_token"].as_str().unwrap_or("").to_owned())
}

/// The owned games, from the cache unless `fresh`; none while signed out.
fn owned(io: &mut Io, fresh: bool) -> Result<Vec<Value>, Fail> {
    if !fresh && let Some(Value::Array(games)) = files::read(LIBRARY) {
        return Ok(games);
    }
    if io.secret("refresh_token")?.is_none() {
        return Ok(Vec::new());
    }
    let mut games = gog::owned(&access(io)?)?;
    // Art a game already has is kept; the rest is asked for until the deadline, so a large
    // library stays inside the sync's time limit and gets the remainder on the next sync.
    let before: std::collections::HashMap<String, Value> = match files::read(LIBRARY) {
        Some(Value::Array(old)) => old
            .into_iter()
            .filter(|g| g["art"].is_object())
            .filter_map(|g| Some((g["id"].as_str()?.to_owned(), g["art"].clone())))
            .collect(),
        _ => Default::default(),
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    for game in &mut games {
        let id = game["id"].as_str().unwrap_or("").to_owned();
        let art = before.get(&id).cloned().or_else(|| {
            (std::time::Instant::now() < deadline)
                .then(|| gog::artwork(&id))
                .flatten()
        });
        if let Some(art) = art {
            game["art"] = art;
        }
    }
    files::write(LIBRARY, &json!(games))?;
    Ok(games)
}

fn platforms(game: &Value) -> Vec<&'static str> {
    [
        ("linux", game["linux"] == true),
        ("windows", game["windows"] == true),
    ]
    .into_iter()
    .filter_map(|(p, on)| on.then_some(p))
    .collect()
}

fn store_game(game: &Value, record: Option<&Value>) -> Value {
    let offered = platforms(game);
    let mut out = json!({"id": game["id"], "title": game["title"], "artwork": {},
        "platform": offered[0], "platforms": offered, "install": "not_installed",
        "ids": [{"scheme": "gog-product", "value": game["id"]}]});
    if let Some(art) = game["art"].as_object() {
        out["artwork"] = json!(art);
    }
    if let Some(r) = record {
        out["platform"] = r["platform"].clone();
        out["install"] = json!("installed");
        out["owner"] = json!({"owner": "ags"});
        out["build"] = r["build"].clone();
        out["installations"] = json!([{"id": "ags", "path": r["path"], "owner": {"owner": "ags"}}]);
    }
    out
}

fn library(io: &mut Io) -> Result<Value, Fail> {
    let mut installed = files::installed();
    let mut games: Vec<Value> = owned(io, false)?
        .iter()
        .map(|g| store_game(g, installed.remove(g["id"].as_str().unwrap_or("")).as_ref()))
        .collect();
    // Installed games stay listed after sign-out.
    for (id, r) in installed {
        let game = json!({"id": id, "title": r["title"], "linux": r["platform"] == "linux",
            "windows": r["platform"] == "windows"});
        games.push(store_game(&game, Some(&r)));
    }
    Ok(json!({ "games": games }))
}

fn find(io: &mut Io, id: &str) -> Result<Value, Fail> {
    if let Some(game) = owned(io, false)?.into_iter().find(|g| g["id"] == id) {
        return Ok(game);
    }
    files::record(id)
        .map(|r| {
            json!({"id": id, "title": r["title"], "linux": r["platform"] == "linux",
            "windows": r["platform"] == "windows"})
        })
        .ok_or_else(|| fail("game-unknown", "This game is not in your GOG library"))
}

/// `gogdl info`: the build's folder, sizes per language and build id.
fn info(io: &mut Io, game: &str, platform: &str) -> Result<Value, Fail> {
    access(io)?;
    let out = Command::new(gogdl())
        .arg("--auth-config-path")
        .arg(files::auth_file())
        .args(["info", game, "--os", platform])
        .output()
        .map_err(|e| fail("store-failed", format!("gogdl could not start: {e}")))?;
    if !out.status.success() {
        eprintln!(
            "gogdl info: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        return Err(fail("store-failed", "GOG could not describe this game"));
    }
    serde_json::from_slice(&out.stdout).map_err(|_| fail("store-failed", "gogdl answered no info"))
}

fn plan_install(io: &mut Io, r: &Value) -> Result<Value, Fail> {
    let id = r["game"].as_str().unwrap_or("");
    let action = r["action"].as_str().unwrap_or("");
    let game = find(io, id)?;
    let record = files::record(id);
    let location = r["location"].as_str().map(PathBuf::from);
    let need_record = || {
        record
            .clone()
            .ok_or_else(|| fail("not-installed", "Install the game first"))
    };
    let mut plan = json!({"game": id, "action": action, "title": game["title"], "locations": [],
        "languages": [], "transfer": "gogdl"});
    let mut payload = json!({"title": game["title"]});
    match action {
        "download" | "update" => {
            let platform = match (action, &record) {
                ("download", Some(_)) => {
                    return Err(fail("already-installed", "The game is installed"));
                }
                ("update", None) => return Err(need_record().unwrap_err()),
                ("update", Some(r)) => r["platform"].as_str().unwrap_or("windows").to_owned(),
                _ => match r["platform"].as_str() {
                    Some(p) if platforms(&game).contains(&p) => p.to_owned(),
                    Some(_) => {
                        return Err(fail(
                            "platform-unavailable",
                            "GOG has no build for this platform",
                        ));
                    }
                    None => platforms(&game)[0].to_owned(),
                },
            };
            let info = info(io, id, &platform)?;
            let wanted = r["languages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            let lang = wanted
                .chain(["en-US"])
                .find(|l| info["size"].get(*l).is_some())
                .unwrap_or("*");
            let size = info["size"].get(lang).unwrap_or(&info["size"]["*"]);
            let (download, disk) = (size["download_size"].as_u64(), size["disk_size"].as_u64());
            // gogdl names the install folder `folder_name`.
            let folder = info["folder_name"].as_str().unwrap_or("");
            if folder.is_empty() || folder.contains('/') || folder == "." || folder == ".." {
                return Err(fail("store-failed", "gogdl gave no install folder"));
            }
            let existing = location.as_ref().map(|l| l.join(folder));
            if record.is_none()
                && existing.is_some_and(|d| d.exists())
                && !files::partial(id).exists()
            {
                return Err(fail(
                    "already-installed",
                    "The game's folder is already there. Import it instead",
                ));
            }
            let target = match &record {
                Some(rec) => rec["path"]
                    .as_str()
                    .map(PathBuf::from)
                    .and_then(|p| p.parent().map(Path::to_path_buf)),
                None => location,
            };
            plan["locations"] = json!(
                target
                    .iter()
                    .map(|l| json!({"path": l,
                "bytes": if action == "download" { disk } else { download }}))
                    .collect::<Vec<_>>()
            );
            plan["download_bytes"] = json!(download);
            if lang != "*" {
                plan["languages"] = json!([lang]);
            }
            payload["platform"] = json!(platform);
            payload["folder"] = json!(folder);
            payload["lang"] = json!(lang);
            payload["bytes"] = json!(disk);
            payload["build"] = info["buildId"].clone();
        }
        "verify" | "repair" | "uninstall" => {
            need_record()?;
        }
        "move" => {
            let rec = need_record()?;
            let to =
                location.ok_or_else(|| fail("invalid-request", "Choose where to move the game"))?;
            plan["locations"] = json!([{"path": to, "bytes": rec["bytes"].as_u64().unwrap_or(0)}]);
        }
        "import" => {
            payload["source"] = r["source"].clone();
            if !r["source"].is_string() {
                return Err(fail("source-required", "Choose the folder of the game"));
            }
        }
        _ => return Err(fail("unsupported", "GOG has no such job")),
    }
    plan["payload"] = payload;
    Ok(plan)
}

fn job_plan(p: &Value) -> Result<Value, Fail> {
    let params = &p["params"];
    let action = params["action"].as_str().unwrap_or("");
    let (label, step) = match action {
        "download" => ("Install from GOG", "Downloading"),
        "update" => ("Update from GOG", "Updating"),
        "verify" => ("Check game files", "Checking"),
        "repair" => ("Repair game files", "Repairing"),
        "move" => ("Move the game", "Moving"),
        "uninstall" => ("Uninstall the game", "Removing"),
        "import" => ("Add the game", "Checking"),
        _ => return Err(fail("unsupported", "GOG has no such job")),
    };
    let cleanup = p["cleanup"] == true;
    let data = std::env::current_dir().map_err(|e| fail("storage", e.to_string()))?;
    let spec = json!({"action": if cleanup { format!("cleanup-{action}") } else { action.into() },
        "game": p["game"], "location": params["location"], "payload": params["payload"]});
    let mut writable = vec![json!(data)];
    if let Some(location) = params["location"].as_str() {
        writable.push(json!(location));
    }
    Ok(json!({
        "label": label,
        "steps": [step],
        "argv": [exe(), "--job", spec.to_string()],
        "cwd": data,
        "writable": writable,
        "admission": {},
        "changes_software": action != "verify",
        "resumable": matches!(action, "download" | "update"),
        "cleanup": action == "download",
    }))
}

/// The game's primary task from its `goggame-<id>.info`: program, arguments and folder.
fn primary_task(dir: &Path, game: &str) -> Option<(PathBuf, Vec<String>, PathBuf)> {
    let info = files::read(dir.join(format!("goggame-{game}.info")))?;
    let tasks = info["playTasks"].as_array()?;
    let task = tasks
        .iter()
        .find(|t| t["isPrimary"] == true && t["type"] == "FileTask")
        .or_else(|| tasks.iter().find(|t| t["type"] == "FileTask"))?;
    let inside = |rel: &str| {
        let rel = PathBuf::from(rel.replace('\\', "/"));
        rel.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            .then(|| dir.join(rel))
    };
    let program = inside(task["path"].as_str()?)?;
    let args = task["arguments"]
        .as_str()
        .unwrap_or("")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let cwd = match task["workingDir"].as_str().filter(|w| !w.is_empty()) {
        Some(w) => inside(w)?,
        None => program.parent()?.to_path_buf(),
    };
    Some((program, args, cwd))
}

fn launch_plan(game: &str) -> Result<Value, Fail> {
    let record =
        files::record(game).ok_or_else(|| fail("not-installed", "Install the game first"))?;
    let dir = PathBuf::from(record["path"].as_str().unwrap_or(""));
    let start = dir.join("start.sh");
    if record["platform"] == "linux" && start.is_file() {
        return Ok(json!({"argv": [start], "cwd": dir, "native_frames": false}));
    }
    let (program, args, cwd) = primary_task(&dir, game).ok_or_else(|| {
        fail(
            "not-installed",
            "The game's files are incomplete. Repair it",
        )
    })?;
    let mut argv = vec![program.to_string_lossy().into_owned()];
    argv.extend(args);
    let mut plan = json!({"argv": argv, "cwd": cwd, "native_frames": false});
    if record["platform"] != "linux" {
        plan["compat"] = json!({"kind": "proton"});
    }
    Ok(plan)
}

/// One route, Play; it is blocked until the game is installed.
fn route_facts(io: &mut Io, id: &str) -> Result<Value, Fail> {
    find(io, id)?;
    let record = files::record(id);
    let blockers = match record {
        Some(_) => json!([]),
        None => json!([{"code": "not-installed", "category": "storage",
            "message": "Install the game first"}]),
    };
    Ok(
        json!({"game": id, "build": record.as_ref().map(|r| &r["build"]), "preferred": "default",
        "routes": [{"id": "default", "label": "Play", "blockers": blockers}]}),
    )
}
