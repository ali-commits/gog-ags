//! The adapter over recorded fixtures: a fake curl answers with recorded GOG replies and a
//! fake gogdl plays back recorded gogdl output. No network, no real account.
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const BASS: &str = "1207658924";
const FOTAQ: &str = "1207664643";
const FINISH: &str = "https://embed.gog.com/on_login_success?origin=client&code=fixture-code";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A fresh folder under the system temp folder.
fn scratch() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ags-gog-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A package tree (adapter and fake gogdl) and an empty data folder.
struct Setup {
    root: PathBuf,
    pkg: PathBuf,
    data: PathBuf,
}

fn setup() -> Setup {
    let root = scratch();
    let pkg = root.join("pkg");
    fs::create_dir_all(pkg.join("bin")).unwrap();
    fs::create_dir_all(pkg.join("tools")).unwrap();
    fs::copy(
        env!("CARGO_BIN_EXE_ags-gog-adapter"),
        pkg.join("bin/ags-gog-adapter"),
    )
    .unwrap();
    fs::copy(
        repo().join("tests/fixtures/tools/gogdl"),
        pkg.join("tools/gogdl"),
    )
    .unwrap();
    let data = root.join("data");
    fs::create_dir_all(&data).unwrap();
    Setup { root, pkg, data }
}

fn test_path() -> String {
    format!(
        "{}:{}",
        repo().join("tests/fixtures/bin").display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

struct Adapter {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    secrets: BTreeMap<String, String>,
    next: u64,
}

impl Adapter {
    fn start(s: &Setup, secrets: BTreeMap<String, String>) -> Self {
        let mut command = Command::new(s.pkg.join("bin/ags-gog-adapter"));
        command
            .env_clear()
            .env("PATH", test_path())
            .env("HOME", &s.root)
            .env("LANG", "C.UTF-8")
            .current_dir(&s.data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // A copy made while another test thread forks can be busy for a moment.
        let mut child = (0..100)
            .find_map(|_| match command.spawn() {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    None
                }
                other => Some(other.unwrap()),
            })
            .expect("the adapter starts");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        Self {
            child,
            stdin,
            stdout,
            secrets,
            next: 0,
        }
    }

    fn send(&mut self, v: &Value) {
        let body = serde_json::to_vec(v).unwrap();
        self.stdin
            .write_all(&(body.len() as u32).to_be_bytes())
            .unwrap();
        self.stdin.write_all(&body).unwrap();
        self.stdin.flush().unwrap();
    }

    fn read(&mut self) -> Value {
        let mut header = [0; 4];
        self.stdout.read_exact(&mut header).unwrap();
        let mut body = vec![0; u32::from_be_bytes(header) as usize];
        self.stdout.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    /// One call; host calls the adapter makes meanwhile are answered from `secrets`.
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"id": id, "method": method, "params": params}));
        loop {
            let m = self.read();
            if let Some(host) = m["method"].as_str() {
                let key = m["params"]["key"].as_str().unwrap().to_owned();
                let result = match host {
                    "secret.get" => json!({"value": self.secrets.get(&key)}),
                    "secret.set" => {
                        match m["params"]["value"].as_str() {
                            Some(v) => self.secrets.insert(key, v.to_owned()),
                            None => self.secrets.remove(&key),
                        };
                        json!({})
                    }
                    other => panic!("unexpected host call {other}"),
                };
                self.send(&json!({"id": m["id"], "result": result}));
                continue;
            }
            assert_eq!(m["id"], id, "{m}");
            return match m.get("error") {
                Some(e) => Err(e["code"].as_str().unwrap().to_owned()),
                None => Ok(m["result"].clone()),
            };
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        self.call(method, params)
            .unwrap_or_else(|e| panic!("{method}: {e}"))
    }

    fn sign_in(&mut self) {
        let page = self.ok("account.sign_in_step", json!({"input": {"input": "start"}}));
        assert_eq!(page["step"], "web_page");
        // Google sign-in opens a pop-up; the app refuses pop-ups to unlisted domains.
        assert!(
            page["navigation"]["popup_domains"]
                .as_array()
                .unwrap()
                .contains(&json!("external-accounts.gog.com"))
        );
        let done = self.ok(
            "account.sign_in_step",
            json!({"input": {"input": "web_page", "finish_url": FINISH}}),
        );
        assert_eq!(done["step"], "done", "{done}");
        assert_eq!(done["account"]["state"], "connected", "{done}");
    }

    fn game(&mut self, id: &str) -> Value {
        let games = self.ok("store.library", json!({}));
        games["games"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} not in {games}"))
    }
}

impl Drop for Adapter {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Plans `action` for `game` and runs the planned worker as AGS would, with its progress on
/// fd 3. Returns the progress lines.
fn run_job(a: &mut Adapter, s: &Setup, game: &str, request: Value) -> Vec<Value> {
    let mut request = request;
    request["game"] = json!(game);
    let action = request["action"].clone();
    let plan = a.ok("store.plan_install", json!({"request": request}));
    assert_eq!(plan["game"], game);
    exec_job(
        a,
        s,
        game,
        &action,
        &request["location"],
        &plan["payload"],
        false,
    )
}

/// Runs the worker of a planned job (or its cleanup) as AGS would. Returns the progress lines.
fn exec_job(
    a: &mut Adapter,
    s: &Setup,
    game: &str,
    action: &Value,
    location: &Value,
    payload: &Value,
    cleanup: bool,
) -> Vec<Value> {
    let params = json!({"action": action, "location": location,
        "inputs": {}, "payload": payload, "device": null});
    let job = a.ok(
        "job.plan",
        json!({"job": action, "game": game, "params": params, "cleanup": cleanup, "resume": null}),
    );
    let argv: Vec<String> = serde_json::from_value(job["argv"].clone()).unwrap();
    assert!(Path::new(&argv[0]).starts_with(&s.pkg), "{argv:?}");
    let progress = s.root.join("progress");
    let status = Command::new("sh")
        .arg("-c")
        .arg("exec \"$@\" 3>\"$PROGRESS\"")
        .arg("sh")
        .args(&argv)
        .env_clear()
        .env("PATH", test_path())
        .env("HOME", &s.root)
        .env("PROGRESS", &progress)
        .env("AGS_JOB_PROGRESS_FD", "3")
        .env("AGS_JOB_ID", "00000000-0000-0000-0000-000000000001")
        .current_dir(job["cwd"].as_str().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    a.ok(
        "job.finished",
        json!({"job": action, "game": game, "outcome": "completed"}),
    );
    fs::read_to_string(progress)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn signed_in(s: &Setup) -> Adapter {
    let mut a = Adapter::start(s, BTreeMap::new());
    a.sign_in();
    a
}

#[test]
fn hello_is_a_protocol_3_store_with_the_manifest_version() {
    let s = setup();
    let mut a = Adapter::start(&s, BTreeMap::new());
    let hello = a.ok(
        "hello",
        json!({"protocol": 3, "roles_known": ["emulator", "launcher", "store"]}),
    );
    assert_eq!(hello["protocol"], 3);
    assert_eq!(hello["roles"], json!(["store"]));
    assert_eq!(hello["store"]["name"], "GOG");
    let manifest = fs::read_to_string(repo().join("ags-extension.toml")).unwrap();
    let version = format!("version = \"{}\"", hello["version"].as_str().unwrap());
    assert!(manifest.contains(&version), "{hello}");
    for word in [
        "account",
        "download",
        "update",
        "verify",
        "repair",
        "move",
        "uninstall",
        "import",
        "launch",
    ] {
        assert!(
            hello["store"]["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!(word)),
            "{word}"
        );
    }
}

#[test]
fn web_sign_in_keeps_the_refresh_token_in_the_host_and_writes_a_private_auth_file() {
    let s = setup();
    let mut a = Adapter::start(&s, BTreeMap::new());
    assert_eq!(a.ok("account.get", json!({}))["state"], "signed_out");
    let page = a.ok("account.sign_in_step", json!({"input": {"input": "start"}}));
    assert!(
        page["url"]
            .as_str()
            .unwrap()
            .starts_with("https://auth.gog.com/auth?"),
        "{page}"
    );
    assert_eq!(
        page["finish_prefix"],
        "https://embed.gog.com/on_login_success"
    );
    let done = a.ok(
        "account.sign_in_step",
        json!({"input": {"input": "web_page", "finish_url": FINISH}}),
    );
    assert_eq!(done["account"]["name"], "tester");
    assert_eq!(
        a.secrets.get("refresh_token").map(String::as_str),
        Some("fixture-refresh")
    );
    let auth = s.data.join("gogdl/auth.json");
    assert_eq!(
        fs::metadata(&auth).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let file: Value = serde_json::from_str(&fs::read_to_string(&auth).unwrap()).unwrap();
    assert_eq!(file["46899977096215655"]["access_token"], "fixture-access");
    // Only the tool's own auth file holds tokens.
    for entry in fs::read_dir(&s.data).unwrap().flatten() {
        if entry.path().is_file() {
            let text = fs::read_to_string(entry.path()).unwrap();
            assert!(
                !text.contains("fixture-refresh"),
                "{}",
                entry.path().display()
            );
        }
    }
    assert_eq!(a.ok("account.get", json!({}))["state"], "connected");
    a.ok("account.sign_out", json!({}));
    assert!(a.secrets.is_empty());
    assert!(!auth.exists());
    assert_eq!(a.ok("account.get", json!({}))["state"], "signed_out");
}

#[test]
fn a_rejected_code_fails_sign_in_and_stays_signed_out() {
    let s = setup();
    let mut a = Adapter::start(&s, BTreeMap::new());
    a.ok("account.sign_in_step", json!({"input": {"input": "start"}}));
    let wrong = FINISH.replace("fixture-code", "stale");
    let refused = a.call(
        "account.sign_in_step",
        json!({"input": {"input": "web_page", "finish_url": wrong}}),
    );
    assert_eq!(refused, Err("signin-rejected".into()));
    assert_eq!(a.ok("account.get", json!({}))["state"], "signed_out");
}

#[test]
fn a_code_before_start_is_out_of_order() {
    let s = setup();
    let mut a = Adapter::start(&s, BTreeMap::new());
    let early = a.call(
        "account.sign_in_step",
        json!({"input": {"input": "web_page", "finish_url": FINISH}}),
    );
    assert_eq!(early, Err("signin-out-of-order".into()));
    a.ok("account.sign_in_step", json!({"input": {"input": "start"}}));
    let cancelled = a.ok(
        "account.sign_in_step",
        json!({"input": {"input": "cancel"}}),
    );
    assert_eq!(cancelled["account"]["state"], "signed_out");
}

#[test]
fn the_library_lists_owned_games_from_every_page() {
    let s = setup();
    let mut a = signed_in(&s);
    let games = a.ok("store.library", json!({}))["games"].clone();
    let ids: Vec<&str> = games
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["id"].as_str().unwrap())
        .collect();
    // The Mac-only game has no build AGS can run.
    assert_eq!(ids, [BASS, FOTAQ]);
    let bass = a.game(BASS);
    assert_eq!(bass["title"], "Beneath a Steel Sky");
    assert_eq!(bass["platforms"], json!(["linux", "windows"]));
    assert_eq!(bass["platform"], "linux");
    assert_eq!(bass["install"], "not_installed");
    assert_eq!(
        bass["ids"],
        json!([{"scheme": "gog-product", "value": BASS}])
    );
    assert_eq!(a.game(FOTAQ)["platform"], "windows");
    // Art from GOG's public games API: the box art is the portrait cover, the Galaxy
    // background the hero, else the store background.
    let gog = "https://images.gog-statics.com/";
    assert_eq!(
        bass["artwork"],
        json!({
            "cover": format!("{gog}32385c2c39b8715a9ccfb159ed481b55503b96526b00866f75a4af48461615a5.jpg"),
            "hero": format!("{gog}46d5f76e789d0f335558b4ea79487ef7f1b2864ca67e77e127494882a3571751.jpg"),
            "icon": format!("{gog}82ecfe17e7c3fa7fe3252664927ba9b0014ca17039d8ec1b46275677ab7a7898.png"),
            "logo": format!("{gog}def9381ff2a8047fc343f023e3f976a65818f81381e616ac04094595cb1893a0.png"),
        })
    );
    assert_eq!(
        a.game(FOTAQ)["artwork"],
        json!({
            "cover": format!("{gog}dbe8b39edb1a21c095cfa8d2dcb4219236c1a13780e253ef75bbc394392a5369.jpg"),
            "hero": format!("{gog}7daed504f8a3796f2a033c9884b4530c4bd691dae46e6b97fa2143f5c62ce224.jpg"),
            "icon": format!("{gog}6ccb096ff339ade9164ce3c833578362e1ef475bdcd9301d31325c80e4209b9c.png"),
        })
    );
    a.ok("store.sync", json!({}));
    assert_eq!(a.ok("store.library", json!({}))["games"], games);
}

#[test]
fn the_auth_file_is_rewritten_from_the_secret_at_start() {
    let s = setup();
    let secrets = {
        let mut a = signed_in(&s);
        std::mem::take(&mut a.secrets)
    };
    fs::remove_dir_all(s.data.join("gogdl")).unwrap();
    let mut a = Adapter::start(&s, secrets);
    let plan = a.ok(
        "store.plan_install",
        json!({"request": {"game": BASS, "action": "download", "location": s.root.join("games")}}),
    );
    assert_eq!(plan["download_bytes"], 1048576);
    assert!(s.data.join("gogdl/auth.json").is_file());
}

#[test]
fn plan_install_reads_the_size_from_gogdl_info() {
    let s = setup();
    let mut a = signed_in(&s);
    let location = s.root.join("games");
    let plan = a.ok(
        "store.plan_install",
        json!({"request": {"game": BASS, "action": "download", "location": location,
            "languages": ["en-US"]}}),
    );
    assert_eq!(plan["action"], "download");
    assert_eq!(
        plan["locations"],
        json!([{"path": location, "bytes": 2097152}])
    );
    assert_eq!(plan["languages"], json!(["en-US"]));
    let unknown = a.call(
        "store.plan_install",
        json!({"request": {"game": "999", "action": "download", "location": location}}),
    );
    assert_eq!(unknown, Err("game-unknown".into()));
    let not_installed = a.call(
        "store.plan_install",
        json!({"request": {"game": BASS, "action": "uninstall"}}),
    );
    assert_eq!(not_installed, Err("not-installed".into()));
    let mac = a.call(
        "store.plan_install",
        json!({"request": {"game": FOTAQ, "action": "download", "location": location,
            "platform": "linux"}}),
    );
    assert_eq!(mac, Err("platform-unavailable".into()));
}

#[test]
fn a_download_installs_with_progress_and_a_linux_game_launches_directly() {
    let s = setup();
    let mut a = signed_in(&s);
    let location = s.root.join("games");
    let frames = run_job(
        &mut a,
        &s,
        BASS,
        json!({"action": "download", "location": location}),
    );
    assert!(
        frames
            .iter()
            .any(|f| f["done"] == 524288 && f["total"] == 2097152),
        "{frames:?}"
    );
    assert_eq!(frames.last().unwrap(), &json!({"outcome": "completed"}));
    let game = a.game(BASS);
    let dir = location.join("Beneath a Steel Sky");
    assert_eq!(game["install"], "installed");
    assert_eq!(game["owner"], json!({"owner": "ags"}));
    assert_eq!(game["installations"][0]["path"], json!(dir));
    let plan = a.ok(
        "launch.plan",
        json!({"game": BASS, "standard": {}, "values": {}}),
    );
    assert_eq!(plan["argv"], json!([dir.join("start.sh")]));
    assert_eq!(plan["cwd"], json!(dir));
    assert!(plan.get("compat").is_none(), "{plan}");
    let again = a.call(
        "store.plan_install",
        json!({"request": {"game": BASS, "action": "download", "location": location}}),
    );
    assert_eq!(again, Err("already-installed".into()));
}

#[test]
fn a_windows_game_launches_through_proton() {
    let s = setup();
    let mut a = signed_in(&s);
    let location = s.root.join("games");
    run_job(
        &mut a,
        &s,
        FOTAQ,
        json!({"action": "download", "location": location}),
    );
    let dir = location.join("Flight of the Amazon Queen");
    let plan = a.ok(
        "launch.plan",
        json!({"game": FOTAQ, "standard": {}, "values": {}}),
    );
    assert_eq!(
        plan["argv"],
        json!([dir.join("bin/game.exe"), "-fullscreen", "-lang", "en"])
    );
    assert_eq!(plan["cwd"], json!(dir.join("bin")));
    assert_eq!(plan["compat"], json!({"kind": "proton"}));
}

#[test]
fn a_failed_download_reports_an_error_and_installs_nothing() {
    let s = setup();
    let mut a = signed_in(&s);
    fs::write(s.data.join("gogdl-fail"), "").unwrap();
    let frames = run_job(
        &mut a,
        &s,
        BASS,
        json!({"action": "download", "location": s.root.join("games")}),
    );
    assert_eq!(
        frames.last().unwrap()["error"]["category"],
        "temporary",
        "{frames:?}"
    );
    assert_eq!(a.game(BASS)["install"], "not_installed");
}

#[test]
fn cancelling_a_download_removes_only_a_folder_the_job_created() {
    let s = setup();
    let mut a = signed_in(&s);
    let location = s.root.join("games");
    let dir = location.join("Beneath a Steel Sky");
    let request = json!({"request": {"game": BASS, "action": "download", "location": location}});
    let download = json!("download");
    // A game folder already there is not downloaded over: import adopts it.
    fs::create_dir_all(dir.join("saves")).unwrap();
    let refused = a.call("store.plan_install", request.clone());
    assert_eq!(refused, Err("already-installed".into()));
    // One that appears after planning is refused by the job and kept by its cleanup.
    fs::remove_dir_all(&dir).unwrap();
    let plan = a.ok("store.plan_install", request.clone());
    fs::create_dir_all(dir.join("saves")).unwrap();
    let loc = json!(location);
    let frames = exec_job(&mut a, &s, BASS, &download, &loc, &plan["payload"], false);
    assert_eq!(
        frames.last().unwrap()["error"]["category"],
        "conflict",
        "{frames:?}"
    );
    exec_job(&mut a, &s, BASS, &download, &loc, &plan["payload"], true);
    assert!(dir.join("saves").is_dir());
    // A partial folder the job made is removed by the cleanup, and can be planned again first.
    fs::remove_dir_all(&dir).unwrap();
    fs::write(s.data.join("gogdl-fail"), "").unwrap();
    let frames = exec_job(&mut a, &s, BASS, &download, &loc, &plan["payload"], false);
    assert_eq!(
        frames.last().unwrap()["error"]["category"],
        "temporary",
        "{frames:?}"
    );
    assert!(dir.is_dir());
    a.ok("store.plan_install", request);
    exec_job(&mut a, &s, BASS, &download, &loc, &plan["payload"], true);
    assert!(!dir.exists());
    assert!(!s.data.join("partial").join(BASS).exists());
}

#[test]
fn update_repair_move_and_uninstall_act_on_the_installed_folder() {
    let s = setup();
    let mut a = signed_in(&s);
    let location = s.root.join("games");
    run_job(
        &mut a,
        &s,
        BASS,
        json!({"action": "download", "location": location}),
    );
    let dir = location.join("Beneath a Steel Sky");
    for action in ["update", "repair"] {
        let frames = run_job(&mut a, &s, BASS, json!({"action": action}));
        assert_eq!(
            frames.last().unwrap(),
            &json!({"outcome": "completed"}),
            "{action}"
        );
    }
    assert!(dir.join(".update").exists() && dir.join(".repair").exists());
    let verify = run_job(&mut a, &s, BASS, json!({"action": "verify"}));
    assert_eq!(verify.last().unwrap(), &json!({"outcome": "completed"}));

    let other = s.root.join("other");
    run_job(
        &mut a,
        &s,
        BASS,
        json!({"action": "move", "location": other}),
    );
    let moved = other.join("Beneath a Steel Sky");
    assert!(moved.join("start.sh").is_file() && !dir.exists());
    assert_eq!(a.game(BASS)["installations"][0]["path"], json!(moved));

    run_job(&mut a, &s, BASS, json!({"action": "uninstall"}));
    assert!(!moved.exists());
    assert_eq!(a.game(BASS)["install"], "not_installed");
}

#[test]
fn import_adopts_a_folder_of_the_game() {
    let s = setup();
    let mut a = signed_in(&s);
    let source = s.root.join("copy");
    fs::create_dir_all(&source).unwrap();
    fs::write(
        source.join(format!("goggame-{FOTAQ}.info")),
        format!(r#"{{"gameId": "{FOTAQ}", "playTasks": [{{"isPrimary": true, "type": "FileTask", "path": "q.exe"}}]}}"#),
    )
    .unwrap();
    let missing = a.call(
        "store.plan_install",
        json!({"request": {"game": FOTAQ, "action": "import"}}),
    );
    assert_eq!(missing, Err("source-required".into()));
    run_job(
        &mut a,
        &s,
        FOTAQ,
        json!({"action": "import", "source": source}),
    );
    let game = a.game(FOTAQ);
    assert_eq!(game["install"], "installed");
    assert_eq!(game["installations"][0]["path"], json!(source));
    // The folder of another game is refused.
    let wrong = s.root.join("wrong");
    fs::create_dir_all(&wrong).unwrap();
    fs::copy(
        source.join(format!("goggame-{FOTAQ}.info")),
        wrong.join(format!("goggame-{FOTAQ}.info")),
    )
    .unwrap();
    let frames = run_job(
        &mut a,
        &s,
        BASS,
        json!({"action": "import", "source": wrong}),
    );
    assert_eq!(frames.last().unwrap()["error"]["category"], "integrity");
    assert_eq!(a.game(BASS)["install"], "not_installed");
}

#[test]
fn fetch_tools_installs_a_matching_file_and_refuses_a_mismatch() {
    let root = scratch();
    let tool = root.join("gogdl-release");
    fs::write(&tool, b"#!/bin/sh\necho gogdl\n").unwrap();
    let sum = String::from_utf8(
        Command::new("sha256sum")
            .arg(&tool)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .split_whitespace()
    .next()
    .unwrap()
    .to_owned();
    let arch = String::from_utf8(Command::new("uname").arg("-m").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_owned();
    let fetch = |lock_sum: &str, out: &Path| {
        let lock = root.join("tools.lock");
        fs::write(
            &lock,
            format!(
                "# test\ngogdl {arch} file://{} {lock_sum}\n",
                tool.display()
            ),
        )
        .unwrap();
        Command::new(repo().join("scripts/fetch-tools.sh"))
            .arg(&lock)
            .arg(out)
            .status()
            .unwrap()
            .success()
    };
    let bad = root.join("bad");
    assert!(!fetch(&"0".repeat(64), &bad));
    assert!(
        fs::read_dir(&bad).unwrap().next().is_none(),
        "nothing is installed"
    );
    let good = root.join("good");
    assert!(fetch(&sum, &good));
    let mode = fs::metadata(good.join("gogdl"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn the_lock_pins_gogdl_for_both_arches_by_https_url_and_sha256() {
    let lock = fs::read_to_string(repo().join("tools.lock")).unwrap();
    let pins: Vec<Vec<&str>> = lock
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| l.split_whitespace().collect())
        .collect();
    assert_eq!(pins.len(), 2);
    for pin in pins {
        assert_eq!(pin[0], "gogdl");
        assert!(pin[2].starts_with(
            "https://github.com/Heroic-Games-Launcher/heroic-gogdl/releases/download/"
        ));
        assert_eq!(pin[3].len(), 64);
        assert!(
            pin[3]
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }
}

#[test]
fn route_facts_name_the_play_route_and_refuse_unknown_games() {
    let s = setup();
    let mut a = signed_in(&s);
    let hello = a.ok("hello", json!({}));
    assert!(
        hello["features"]
            .as_array()
            .unwrap()
            .contains(&json!("store.route_facts"))
    );
    let facts = a.ok("store.route_facts", json!({"game": BASS}));
    assert_eq!(facts["game"], BASS);
    assert_eq!(facts["routes"][0]["id"], "default");
    assert_eq!(facts["routes"][0]["blockers"][0]["code"], "not-installed");
    assert_eq!(
        a.call("store.route_facts", json!({"game": "999"})),
        Err("game-unknown".into())
    );
    run_job(
        &mut a,
        &s,
        BASS,
        json!({"action": "download", "location": s.root.join("games")}),
    );
    let facts = a.ok("store.route_facts", json!({"game": BASS}));
    assert_eq!(facts["routes"][0]["blockers"], json!([]));
    assert_eq!(facts["build"], "56321497218372158");
}
