//! AGS adapter framing (a 4-byte big-endian length, then JSON) and adapter-to-host calls.
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{Read, Write};

/// An error for AGS: a contract code and a sentence for the owner.
pub type Fail = (&'static str, String);

pub fn fail(code: &'static str, message: impl Into<String>) -> Fail {
    (code, message.into())
}

const MAX: usize = 1 << 20;

pub fn read(r: &mut impl Read) -> Option<Value> {
    let mut header = [0; 4];
    r.read_exact(&mut header).ok()?;
    let n = u32::from_be_bytes(header) as usize;
    if n > MAX {
        return None;
    }
    let mut body = vec![0; n];
    r.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

pub fn write(w: &mut impl Write, v: &Value) {
    let body = serde_json::to_vec(v).expect("JSON");
    let _ = w.write_all(&(body.len() as u32).to_be_bytes());
    let _ = w.write_all(&body);
    let _ = w.flush();
}

pub struct Io {
    input: std::io::Stdin,
    out: std::io::Stdout,
    /// Requests from AGS that arrived while this adapter waited for a host reply.
    queued: VecDeque<Value>,
    next: u64,
}

impl Io {
    pub fn new() -> Self {
        Self {
            input: std::io::stdin(),
            out: std::io::stdout(),
            queued: VecDeque::new(),
            next: 0,
        }
    }

    pub fn next_request(&mut self) -> Option<Value> {
        self.queued
            .pop_front()
            .or_else(|| read(&mut self.input.lock()))
    }

    pub fn send(&mut self, v: &Value) {
        write(&mut self.out.lock(), v);
    }

    /// A call to the host (`secret.get`, `secret.set`); waits for its reply.
    fn host(&mut self, method: &str, params: Value) -> Result<Value, Fail> {
        self.next += 1;
        let id = format!("h{}", self.next);
        self.send(&json!({"id": id, "method": method, "params": params}));
        loop {
            let m = read(&mut self.input.lock())
                .ok_or_else(|| fail("store-failed", "AGS closed the connection"))?;
            if m.get("method").is_some() {
                self.queued.push_back(m);
            } else if m["id"] == id.as_str() {
                return match m.get("error") {
                    Some(_) => Err(fail("keyring-locked", "Unlock your keyring")),
                    None => Ok(m["result"].clone()),
                };
            }
        }
    }

    pub fn secret(&mut self, key: &str) -> Result<Option<String>, Fail> {
        Ok(self.host("secret.get", json!({"key": key}))?["value"]
            .as_str()
            .map(str::to_owned))
    }

    pub fn set_secret(&mut self, key: &str, value: Option<&str>) -> Result<(), Fail> {
        self.host("secret.set", json!({"key": key, "value": value}))
            .map(drop)
    }
}
