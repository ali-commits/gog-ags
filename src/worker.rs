//! `--job <spec>`: one store job, run by AGS under its guardian with the data folder as the
//! working directory. Progress goes to `AGS_JOB_PROGRESS_FD` as JSON lines; gogdl's own
//! output goes to stderr (the AGS log), without lines that mention tokens.
use crate::files;
use crate::store::gogdl;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

type Failed = (&'static str, String);

struct Progress(fs::File, Option<u64>);

impl Progress {
    fn line(&mut self, v: &Value) {
        let _ = writeln!(self.0, "{v}");
    }

    /// A percentage from gogdl, as bytes of the planned size when it is known.
    fn percent(&mut self, pct: f64) {
        let pct = pct.clamp(0.0, 100.0);
        match self.1.filter(|t| *t > 0) {
            Some(total) => {
                let done = (total as f64 * pct / 100.0) as u64;
                self.line(&json!({"step": 0, "done": done, "total": total, "unit": "bytes"}));
            }
            None => self.line(&json!({"step": 0, "done": (pct * 10.0) as u64, "total": 1000})),
        }
    }
}

/// The percentage in a gogdl progress line (`... Progress: 25.00 1/4, ...`).
fn percent(line: &str) -> Option<f64> {
    line.split_once("Progress: ")?
        .1
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn gogdl_run(args: &[&str], progress: &mut Progress) -> Result<(), Failed> {
    let mut child = Command::new(gogdl())
        .arg("--auth-config-path")
        .arg(files::auth_file())
        .args(args)
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| ("internal", format!("gogdl could not start: {e}")))?;
    for line in BufReader::new(child.stderr.take().expect("piped"))
        .lines()
        .map_while(Result::ok)
    {
        match percent(&line) {
            Some(p) => progress.percent(p),
            None if !line.to_lowercase().contains("token") => eprintln!("gogdl: {line}"),
            None => {}
        }
    }
    let status = child.wait().map_err(|e| ("internal", e.to_string()))?;
    if status.success() {
        Ok(())
    } else {
        Err((
            "temporary",
            "GOG could not finish this job. Try again".into(),
        ))
    }
}

fn record_path(game: &str) -> Result<(Value, PathBuf), Failed> {
    let record = files::record(game).ok_or(("storage", "The game is not installed".to_owned()))?;
    let path = PathBuf::from(record["path"].as_str().unwrap_or(""));
    // Never act on a path that is not a game folder AGS could have chosen.
    if !path.is_absolute() || path.components().count() < 3 {
        return Err((
            "integrity",
            "The installed record names no game folder".into(),
        ));
    }
    Ok((record, path))
}

fn save(game: &str, record: Value) -> Result<(), Failed> {
    files::set_record(game, Some(record)).map_err(|(_, m)| ("storage", m))
}

fn moved(from: &Path, to: &Path) -> Result<(), Failed> {
    if to.exists() {
        return Err(("conflict", "A folder of that name is already there".into()));
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // Another disk: copy, then remove the source only after the copy finished.
    let copied = Command::new("cp").arg("-a").arg(from).arg(to).status();
    if !copied.is_ok_and(|s| s.success()) {
        let _ = fs::remove_dir_all(to);
        return Err(("storage", "The game could not be copied there".into()));
    }
    fs::remove_dir_all(from).map_err(|e| ("storage", e.to_string()))
}

fn run(spec: &Value, progress: &mut Progress) -> Result<(), Failed> {
    let game = spec["game"].as_str().unwrap_or("");
    let payload = &spec["payload"];
    let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
    let location = spec["location"].as_str().map(PathBuf::from);
    let folder = text(&payload["folder"]);
    match spec["action"].as_str().unwrap_or("") {
        "download" => {
            let location = location.ok_or(("storage", "No game location".to_owned()))?;
            fs::create_dir_all(&location).map_err(|e| ("storage", e.to_string()))?;
            let (platform, lang) = (text(&payload["platform"]), text(&payload["lang"]));
            let support = std::env::current_dir()
                .unwrap_or_default()
                .join("support")
                .join(game);
            let mut args = vec!["download", game, "--platform", &platform, "--skip-dlcs"];
            let (path, support) = (location.to_string_lossy(), support.to_string_lossy());
            args.extend(["--path", &path, "--support", &support]);
            if lang != "*" {
                args.extend(["--lang", &lang]);
            }
            let dir = location.join(&folder);
            let marker = files::partial(game);
            if folder.is_empty() {
                return Err(("internal", "The plan named no game folder".into()));
            }
            // A folder this job did not start is not downloaded over, nor removed on cancel.
            if dir.exists() && !marker.exists() {
                return Err(("conflict", "A folder of that name is already there".into()));
            }
            files::write(&marker, &json!({"path": dir})).map_err(|(_, m)| ("storage", m))?;
            gogdl_run(&args, progress)?;
            if !dir.is_dir() {
                return Err(("internal", "gogdl finished without the game folder".into()));
            }
            save(
                game,
                json!({"path": dir, "platform": platform, "lang": lang,
                "build": payload["build"], "title": payload["title"], "bytes": payload["bytes"]}),
            )?;
            let _ = fs::remove_file(marker);
            Ok(())
        }
        action @ ("update" | "verify" | "repair") => {
            let (mut record, path) = record_path(game)?;
            let platform = text(&record["platform"]);
            let path_text = path.to_string_lossy();
            let command = if action == "update" {
                "update"
            } else {
                "repair"
            };
            gogdl_run(
                &[command, game, "--platform", &platform, "--path", &path_text],
                progress,
            )?;
            if action == "update" && !payload["build"].is_null() {
                record["build"] = payload["build"].clone();
                save(game, record)?;
            }
            Ok(())
        }
        "move" => {
            let (mut record, from) = record_path(game)?;
            let location = location.ok_or(("storage", "No game location".to_owned()))?;
            fs::create_dir_all(&location).map_err(|e| ("storage", e.to_string()))?;
            let to = location.join(from.file_name().unwrap_or_default());
            progress.percent(0.0);
            moved(&from, &to)?;
            record["path"] = json!(to);
            save(game, record)
        }
        "uninstall" => {
            let (_, path) = record_path(game)?;
            match fs::remove_dir_all(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(("storage", e.to_string()));
                }
                _ => {}
            }
            let _ = fs::remove_dir_all(Path::new("support").join(game));
            files::set_record(game, None).map_err(|(_, m)| ("storage", m))
        }
        "import" => {
            let source = PathBuf::from(text(&payload["source"]));
            let out = Command::new(gogdl())
                .arg("--auth-config-path")
                .arg(files::auth_file())
                .arg("import")
                .arg(&source)
                .output()
                .map_err(|e| ("internal", e.to_string()))?;
            let found: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
            if !out.status.success() || found["appName"] != game {
                return Err(("integrity", "This folder does not hold this game".into()));
            }
            save(
                game,
                json!({"path": source, "platform": found["platform"],
                "lang": found["installedLanguage"], "build": found["buildId"],
                "title": payload["title"]}),
            )
        }
        "cleanup-download" => {
            // A cancelled download without its data: remove only the folder this job started.
            let marker = files::partial(game);
            if !marker.exists() || files::record(game).is_some() {
                return Ok(());
            }
            if let Some(location) = location.filter(|_| !folder.is_empty()) {
                match fs::remove_dir_all(location.join(&folder)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(("storage", e.to_string()));
                    }
                    _ => {}
                }
            }
            let _ = fs::remove_file(marker);
            Ok(())
        }
        a if a.starts_with("cleanup-") => Ok(()),
        _ => Err(("unsupported", "GOG has no such job".into())),
    }
}

pub fn main(spec: &str) {
    let fd: i32 = std::env::var("AGS_JOB_PROGRESS_FD")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|fd| *fd >= 3)
        .expect("AGS_JOB_PROGRESS_FD");
    // Safety: the guardian hands this worker sole use of the inherited pipe end.
    let file = unsafe { fs::File::from_raw_fd(fd) };
    let spec: Value = serde_json::from_str(spec).unwrap_or_default();
    let mut progress = Progress(file, spec["payload"]["bytes"].as_u64());
    match run(&spec, &mut progress) {
        Ok(()) => progress.line(&json!({"outcome": "completed"})),
        Err((category, message)) => {
            eprintln!("job {}: {message}", spec["action"]);
            progress.line(&json!({"error": {"category": category, "message": message}}));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn progress_lines_give_their_percentage() {
        let line = "[PROGRESS] INFO: = Progress: 25.00 1/4, Running for 00:00:01, ETA: 00:00:03";
        assert_eq!(super::percent(line), Some(25.0));
        assert_eq!(
            super::percent("[PROGRESS] INFO: = Downloaded: 0.50 MiB"),
            None
        );
    }
}
