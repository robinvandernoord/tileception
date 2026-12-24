//! Minimal MCP server over stdio for Tileception's plugin protocol:
//! newline-delimited JSON-RPC, tools and subscribable resources.

use std::{
    collections::HashSet,
    io::{BufRead, Write},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use serde_json::{Value, json};

/// Trait implemented by plugins; [`serve`] handles the MCP protocol.
pub trait Plugin {
    /// The `tools/list` entries.
    fn tools(&self) -> Value;
    /// Runs a tool and returns its structured result, or an error message.
    fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, String>;
    /// Returns the resources this plugin provides, as (uri, name) pairs.
    fn resources(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }
    /// A resource's content.
    fn read(&mut self, uri: &str) -> Result<Value, String> {
        Err(format!("no resource {uri}"))
    }
    /// Called once before serving with a [`Notifier`] for reporting resource
    /// changes.
    fn start(&mut self, _notifier: Notifier) {}
}

/// Notifies Tileception when subscribed resources change, coalescing rapid
/// updates.
#[derive(Clone)]
pub struct Notifier {
    sender: mpsc::Sender<String>,
}

impl Notifier {
    pub fn changed(&self, uri: &str) {
        let _ = self.sender.send(uri.to_string());
    }

    pub fn all_changed(&self, uris: &[&str]) {
        uris.iter().for_each(|uri| self.changed(uri));
    }
}

/// State shared between the request loop and the notifier thread.
struct Shared {
    output: Mutex<Box<dyn Write + Send>>,
    subscribed: Mutex<HashSet<String>>,
}

impl Shared {
    fn write(&self, message: &Value) -> Result<(), String> {
        let mut output = self.output.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        writeln!(output, "{message}").and_then(|()| output.flush()).map_err(|error| error.to_string())
    }
}

/// How long the notifier waits to coalesce changes before sending
/// notifications.
const SETTLE: Duration = Duration::from_millis(40);

/// Runs a minimal MCP server over stdio using newline-delimited JSON-RPC, tools
/// and subscribable resources.
pub fn serve(plugin: &mut dyn Plugin) -> Result<(), String> {
    let shared =
        Arc::new(Shared { output: Mutex::new(Box::new(std::io::stdout())), subscribed: Mutex::new(HashSet::new()) });
    let (sender, receiver) = mpsc::channel::<String>();
    let notifying = shared.clone();
    std::thread::Builder::new()
        .name("notifier".into())
        .spawn(move || {
            while let Ok(first) = receiver.recv() {
                std::thread::sleep(SETTLE);
                let mut changed: HashSet<String> = receiver.try_iter().collect();
                changed.insert(first);
                let subscribed = notifying.subscribed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                for uri in changed.intersection(&subscribed) {
                    let message = json!({ "jsonrpc": "2.0", "method": "notifications/resources/updated", "params": { "uri": uri } });
                    if notifying.write(&message).is_err() {
                        return;
                    }
                }
            }
        })
        .map_err(|error| error.to_string())?;
    plugin.start(Notifier { sender });
    let input = std::io::stdin();
    for line in input.lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let Some(response) = respond(plugin, &line, &shared.subscribed) else { continue };
        shared.write(&response)?;
    }
    Ok(())
}

/// Handles one JSON-RPC message and returns a response, or `None` for
/// notifications.
fn respond(plugin: &mut dyn Plugin, line: &str, subscribed: &Mutex<HashSet<String>>) -> Option<Value> {
    let request: Value = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(error) => {
            return Some(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":error.to_string()}}));
        }
    };
    let request_id = request.get("id")?.clone();
    let error = |code: i64, message: String| {
        Some(json!({ "jsonrpc": "2.0", "id": request_id, "error": { "code": code, "message": message } }))
    };
    let resources = plugin.resources();
    let uri = request["params"]["uri"].as_str().unwrap_or_default().to_string();
    let offered = resources.iter().any(|(offered, _)| *offered == uri);
    let result = match request["method"].as_str().unwrap_or_default() {
        "initialize" => {
            let mut capabilities = json!({ "tools": {} });
            if !resources.is_empty() {
                capabilities["resources"] = json!({ "subscribe": true });
            }
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": capabilities,
                "serverInfo": { "name": "tileception-home", "version": env!("CARGO_PKG_VERSION") }
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": plugin.tools() }),
        "tools/call" => {
            let name = request["params"]["name"].as_str().unwrap_or_default();
            let arguments = request["params"].get("arguments").cloned().unwrap_or_else(|| json!({}));
            match plugin.call(name, &arguments) {
                Ok(value) => {
                    json!({ "structuredContent": value, "content": [{ "type": "text", "text": value.to_string() }] })
                }
                Err(message) => json!({ "isError": true, "content": [{ "type": "text", "text": message }] }),
            }
        }
        "resources/list" if !resources.is_empty() => json!({
            "resources": resources
                .iter()
                .map(|(uri, name)| json!({ "uri": uri, "name": name, "mimeType": "application/json" }))
                .collect::<Vec<_>>()
        }),
        "resources/read" if offered => match plugin.read(&uri) {
            Ok(value) => {
                json!({ "contents": [{ "uri": uri, "mimeType": "application/json", "text": value.to_string() }] })
            }
            Err(message) => return error(-32603, message),
        },
        "resources/subscribe" | "resources/unsubscribe" if offered => {
            let mut subscribed = subscribed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if request["method"] == "resources/subscribe" {
                subscribed.insert(uri);
            } else {
                subscribed.remove(&uri);
            }
            json!({})
        }
        "resources/read" | "resources/subscribe" | "resources/unsubscribe" => {
            return error(-32002, format!("Resource not found: {uri}"));
        }
        _ => return error(-32601, "Method not found".into()),
    };
    Some(json!({ "jsonrpc": "2.0", "id": request_id, "result": result }))
}

/// Builds a `tools/list` entry for a tool that takes string arguments.
pub fn tool(name: &str, description: &str, arguments: &[&str]) -> Value {
    let properties: serde_json::Map<String, Value> =
        arguments.iter().map(|argument| ((*argument).to_string(), json!({ "type": "string" }))).collect();
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": arguments }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    struct Echo;

    impl Plugin for Echo {
        fn tools(&self) -> Value {
            json!([tool("echo", "Echo", &["text"])])
        }

        fn call(&mut self, name: &str, arguments: &Value) -> Result<Value, String> {
            match name {
                "echo" => Ok(json!({ "text": arguments["text"] })),
                _ => Err("Unknown tool".into()),
            }
        }

        fn resources(&self) -> Vec<(&'static str, &'static str)> {
            vec![("tileception://panel", "Panel")]
        }

        fn read(&mut self, _uri: &str) -> Result<Value, String> {
            Ok(json!({ "title": "Echo" }))
        }
    }

    fn ask(subscribed: &Mutex<HashSet<String>>, line: &str) -> Option<Value> {
        respond(&mut Echo, line, subscribed)
    }

    #[test]
    fn speaks_mcp_tools_and_resources() {
        let subscribed = Mutex::new(HashSet::new());
        let initialized = ask(&subscribed, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap();
        assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
        assert!(initialized["result"]["capabilities"]["tools"].is_object());
        assert_eq!(initialized["result"]["capabilities"]["resources"]["subscribe"], true);
        assert!(ask(&subscribed, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        let called = ask(
            &subscribed,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"echo","arguments":{"text":"hi"}}}"#,
        )
        .unwrap();
        assert_eq!(called["id"], 2);
        assert_eq!(called["result"]["structuredContent"]["text"], "hi");
        let failed =
            ask(&subscribed, r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nope"}}"#).unwrap();
        assert_eq!(failed["result"]["isError"], true);
        let listed = ask(&subscribed, r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#).unwrap();
        assert_eq!(listed["result"]["resources"][0]["uri"], "tileception://panel");
        ask(
            &subscribed,
            r#"{"jsonrpc":"2.0","id":5,"method":"resources/subscribe","params":{"uri":"tileception://panel"}}"#,
        )
        .unwrap();
        assert!(subscribed.lock().unwrap().contains("tileception://panel"));
        let read = ask(
            &subscribed,
            r#"{"jsonrpc":"2.0","id":6,"method":"resources/read","params":{"uri":"tileception://panel"}}"#,
        )
        .unwrap();
        assert_eq!(read["result"]["contents"][0]["text"], r#"{"title":"Echo"}"#);
        let missing = ask(
            &subscribed,
            r#"{"jsonrpc":"2.0","id":7,"method":"resources/read","params":{"uri":"tileception://other"}}"#,
        )
        .unwrap();
        assert_eq!(missing["error"]["code"], -32002);
        let unknown = ask(&subscribed, r#"{"jsonrpc":"2.0","id":8,"method":"prompts/list"}"#).unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }
}
