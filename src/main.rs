//! The AGS protocol 3 adapter of the GOG store. It answers AGS over stdin and stdout, keeps
//! the account's refresh token in AGS's Secret Service (`secret.*`) and drives the pinned
//! gogdl beside it. Run with `--job <spec>` it is the worker of one store job.
mod files;
mod gog;
mod rpc;
mod store;
mod worker;

use serde_json::json;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--job") {
        return worker::main(args.get(2).map_or("", String::as_str));
    }
    let mut io = rpc::Io::new();
    let mut adapter = store::Adapter::new();
    while let Some(msg) = io.next_request() {
        // A notice without an id gets no answer.
        let Some(id) = msg.get("id").cloned() else {
            continue;
        };
        let method = msg["method"].as_str().unwrap_or("").to_owned();
        let reply = match adapter.handle(&mut io, &method, &msg["params"]) {
            Ok(result) => json!({"id": id, "result": result}),
            Err((code, message)) => json!({"id": id, "error": {"code": code, "message": message}}),
        };
        io.send(&reply);
    }
}
