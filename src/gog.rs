//! GOG's web API through curl. Tokens and codes go to curl in its config on stdin, never on
//! its command line.
use crate::rpc::{Fail, fail};
use serde_json::Value;
use std::io::Write;
use std::process::{Command, Stdio};

/// GOG Galaxy's public client, which gogdl's auth file is keyed by.
pub const CLIENT_ID: &str = "46899977096215655";
const CLIENT_SECRET: &str = "9d85c43b1482497dbbce61f6e4aa173a433796eeae2ca8c5f6129f2dc4de46d9";
const REDIRECT: &str = "https://embed.gog.com/on_login_success?origin=client";
pub const FINISH_PREFIX: &str = "https://embed.gog.com/on_login_success";

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

pub fn login_url() -> String {
    format!(
        "https://auth.gog.com/auth?client_id={CLIENT_ID}&redirect_uri={}&response_type=code&layout=galaxy",
        encode(REDIRECT)
    )
}

/// The authorization code in the address the sign-in page finished at.
pub fn code_from(finish: &str) -> Option<String> {
    let query = finish.strip_prefix(FINISH_PREFIX)?.split_once('?')?.1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("code="))
        .filter(|code| {
            !code.is_empty()
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
        })
        .map(str::to_owned)
}

fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// One GET: the HTTP status and the JSON body.
fn request(url: &str, bearer: Option<&str>, seconds: u32) -> Result<(u16, Value), Fail> {
    let offline = || fail("connection-required", "GOG could not be reached");
    let mut config = format!("url = \"{}\"\n", quoted(url));
    if let Some(token) = bearer {
        config += &format!("header = \"Authorization: Bearer {}\"\n", quoted(token));
    }
    let mut child = Command::new("curl")
        .args(["--silent", "--show-error", "--proto", "=https"])
        .args(["--max-time", &seconds.to_string()])
        .args(["--write-out", "\n%{http_code}", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| fail("connection-required", format!("curl could not start: {e}")))?;
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(config.as_bytes())
        .map_err(|_| offline())?;
    let out = child.wait_with_output().map_err(|_| offline())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (body, status) = text.rsplit_once('\n').ok_or_else(offline)?;
    let status: u16 = status.trim().parse().map_err(|_| offline())?;
    if status == 0 {
        return Err(offline());
    }
    let body = serde_json::from_str(body).unwrap_or(Value::Null);
    Ok((status, body))
}

/// A GET that must succeed.
pub fn get(url: &str, bearer: &str) -> Result<Value, Fail> {
    match request(url, Some(bearer), 15)? {
        (200..=299, body) => Ok(body),
        (401 | 403, _) => Err(fail("signin-expired", "Sign in to GOG again")),
        (429, _) => Err(fail("rate-limited", "GOG asks to wait a moment")),
        (status, _) => Err(fail("store-failed", format!("GOG answered {status}"))),
    }
}

fn token(grant: &str, rejected: Fail) -> Result<Value, Fail> {
    let url = format!(
        "https://auth.gog.com/token?client_id={CLIENT_ID}&client_secret={CLIENT_SECRET}&{grant}"
    );
    match request(&url, None, 5)? {
        (200..=299, body)
            if body["access_token"].is_string() && body["refresh_token"].is_string() =>
        {
            Ok(body)
        }
        (400 | 401 | 403, _) => Err(rejected),
        (status, _) => Err(fail("store-failed", format!("GOG answered {status}"))),
    }
}

/// Exchanges the sign-in page's code for tokens.
pub fn exchange(code: &str) -> Result<Value, Fail> {
    let grant = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}",
        encode(code),
        encode(REDIRECT)
    );
    token(
        &grant,
        fail(
            "signin-rejected",
            "GOG did not accept this sign in. Sign in again",
        ),
    )
}

pub fn refresh(refresh_token: &str) -> Result<Value, Fail> {
    let grant = format!(
        "grant_type=refresh_token&refresh_token={}",
        encode(refresh_token)
    );
    token(&grant, fail("signin-expired", "Sign in to GOG again"))
}

pub fn user_name(access: &str) -> Result<String, Fail> {
    Ok(
        get("https://embed.gog.com/userData.json", access)?["username"]
            .as_str()
            .unwrap_or("GOG")
            .to_owned(),
    )
}

/// The owned games AGS can run (a Linux or Windows build), from every page.
pub fn owned(access: &str) -> Result<Vec<Value>, Fail> {
    let mut games = Vec::new();
    let mut page = 1;
    loop {
        let url =
            format!("https://embed.gog.com/account/getFilteredProducts?mediaType=1&page={page}");
        let body = get(&url, access)?;
        for p in body["products"].as_array().into_iter().flatten() {
            let id = match &p["id"] {
                Value::Number(n) => n.to_string(),
                Value::String(s) => s.clone(),
                _ => continue,
            };
            let (linux, windows) = (
                p["worksOn"]["Linux"] == true,
                p["worksOn"]["Windows"] == true,
            );
            let title = p["title"].as_str().unwrap_or("").trim();
            if title.is_empty() || !(linux || windows) {
                continue;
            }
            games.push(
                serde_json::json!({"id": id, "title": title, "image": p["image"],
                "linux": linux, "windows": windows}),
            );
        }
        let pages = body["totalPages"].as_u64().unwrap_or(1);
        if page >= pages || page >= 100 {
            return Ok(games);
        }
        page += 1;
    }
}

/// A game's art from GOG's public games API, asked with no token: the box art (portrait),
/// the Galaxy background else the store background, the icon and the logo. `None` when GOG
/// could not answer, so the next sync asks again.
pub fn artwork(id: &str) -> Option<Value> {
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Some(serde_json::json!({}));
    }
    let (status, body) = request(&format!("https://api.gog.com/v2/games/{id}"), None, 15).ok()?;
    match status {
        200..=299 => {}
        404 => return Some(serde_json::json!({})),
        _ => return None,
    }
    let mut art = serde_json::Map::new();
    for (kind, links) in [
        ("cover", &["boxArtImage"][..]),
        ("hero", &["galaxyBackgroundImage", "backgroundImage"]),
        ("icon", &["icon"]),
        ("logo", &["logo"]),
    ] {
        let url = links.iter().find_map(|link| {
            body["_links"][link]["href"]
                .as_str()
                .filter(|url| url.starts_with("https://"))
        });
        if let Some(url) = url {
            art.insert(kind.into(), url.into());
        }
    }
    Some(Value::Object(art))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_is_read_only_from_the_finish_address() {
        let ok = "https://embed.gog.com/on_login_success?origin=client&code=ab-C_9";
        assert_eq!(code_from(ok).as_deref(), Some("ab-C_9"));
        assert_eq!(
            code_from("https://evil.example/on_login_success?code=x"),
            None
        );
        assert_eq!(
            code_from("https://embed.gog.com/on_login_success?origin=client"),
            None
        );
        assert_eq!(
            code_from("https://embed.gog.com/on_login_success?code=a%22b"),
            None
        );
    }

    #[test]
    fn the_login_page_returns_to_the_finish_prefix() {
        assert!(
            login_url().contains("redirect_uri=https%3A%2F%2Fembed.gog.com%2Fon_login_success")
        );
    }
}
