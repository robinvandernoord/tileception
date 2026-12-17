//! A credential-free stdio MCP launcher plugin. Try `echo hello` in the
//! launcher. Its "Call remember tool" action keeps the text on a card under
//! the launcher, with buttons to copy and to forget it; "Try a prompt" shows
//! a prompt. Its page in Settings, "Echo example", has a field of each kind,
//! a switch and buttons, and says what is wrong with a field.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = std::io::stdin();
    // Not held locked: the prompt's wait answers from another thread.
    let mut output = std::io::stdout();
    // What the remember tool was last given: the card under the launcher.
    let mut remembered: Option<String> = None;
    // What the Settings page saved.
    let mut saved = Saved::default();
    for line in input.lock().lines() {
        let request: Value = serde_json::from_str(&line?)?;
        let Some(request_id) = request.get("id") else {
            continue;
        };
        let arguments = &request["params"]["arguments"];
        let result = match request["method"].as_str().unwrap_or_default() {
            "initialize" => {
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{},"resources":{"subscribe":true}},"serverInfo":{"name":"launcher-example","version":"1.0.0"}})
            }
            "ping" => json!({}),
            "tools/list" => json!({"tools":[
                {"name":"launcher_info","description":"Launcher metadata","inputSchema":{"type":"object"}},
                {"name":"launcher_search","description":"Echo the query with several actions","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"prefix":{"type":"string"}},"required":["query","prefix"]}},
                {"name":"remember","description":"Keep a text on a card under the launcher","inputSchema":{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}},
                {"name":"forget","description":"Remove the card","inputSchema":{"type":"object"}},
                {"name":"pretend_key","description":"Pretend to wait for a security key","inputSchema":{"type":"object"}},
                {"name":"echo_form","description":"Echo a prompt's fields","inputSchema":{"type":"object","properties":{"name":{"type":"string"},"secret":{"type":"string"}}}},
                {"name":"save","description":"Save the example's settings","inputSchema":{"type":"object","properties":{"greeting":{"type":"string"},"token":{"type":"string"},"language":{"type":"string"}}}},
                {"name":"test","description":"Check the example's token","inputSchema":{"type":"object","properties":{"token":{"type":"string"}}}},
                {"name":"shout","description":"Switch shouting on or off","inputSchema":{"type":"object"}}
            ]}),
            "resources/list" => {
                json!({"resources":[
                    {"uri":CARDS,"name":"Launcher cards","mimeType":"application/json"},
                    {"uri":PAGE,"name":"Settings page","mimeType":"application/json"}
                ]})
            }
            "resources/subscribe" => json!({}),
            "resources/read" if request["params"]["uri"] == PAGE => {
                json!({"contents":[{"uri":PAGE,"mimeType":"application/json","text":page(&saved).to_string()}]})
            }
            "resources/read" => {
                let cards: Vec<Value> = remembered.iter().map(|text| card(text)).collect();
                json!({"contents":[{"uri":CARDS,"mimeType":"application/json","text":json!({"cards":cards}).to_string()}]})
            }
            "tools/call" => match request["params"]["name"].as_str().unwrap_or_default() {
                "launcher_info" => tool(
                    json!({"name":"Echo example","description":"Copy text, open documentation, run printf or call a plugin tool","icon":"edit-copy","prefixes":["echo"]}),
                ),
                "launcher_search" => {
                    let query = arguments["query"].as_str().unwrap_or_default();
                    tool(
                        json!({"rows":[{"title":if query.is_empty() { "Type after echo" } else { query },"detail":"Copy text, uppercase it, or try the other example actions","icon":"edit-copy","actions":[
                            {"title":"Copy text","type":"copy","text":query},
                            {"title":"Copy uppercase","type":"copy","text":query.to_uppercase()},
                            {"title":"Open MCP documentation","type":"open","target":"https://modelcontextprotocol.io/"},
                            {"title":"Run printf","type":"run","command":"printf","args":["%s\\n",query]},
                            {"title":"Call remember tool","type":"tool","name":"remember","arguments":{"text":query}},
                            {"title":"Try a prompt","type":"prompt","prompt":prompt()}
                        ]}]}),
                    )
                }
                name @ ("remember" | "forget") => {
                    remembered = (name == "remember")
                        .then(|| request["params"]["arguments"]["text"].as_str().unwrap_or_default().to_string());
                    // Answer first, then say the card changed: Tileception reads it again.
                    let answer = json!({"jsonrpc":"2.0","id":request_id,"result":tool(json!({"ok":true}))});
                    let changed =
                        json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":CARDS}});
                    writeln!(output, "{answer}\n{changed}")?;
                    output.flush()?;
                    continue;
                }
                // The Settings page's buttons get every field by its id.
                "save" => {
                    let greeting = arguments["greeting"].as_str().unwrap_or_default().trim();
                    let token = arguments["token"].as_str().unwrap_or_default();
                    let mut errors = serde_json::Map::new();
                    if greeting.is_empty() {
                        errors.insert("greeting".into(), json!("Type a greeting to save"));
                    }
                    if token == "wrong" {
                        errors.insert("token".into(), json!("This token was refused; try another"));
                    }
                    if !errors.is_empty() {
                        tool(json!({"errors":errors,"status":"Nothing saved: check the fields","good":false}))
                    } else {
                        saved.greeting = greeting.to_string();
                        saved.language = arguments["language"].as_str().unwrap_or("en").to_string();
                        // An empty secret keeps the token saved before.
                        if !token.is_empty() {
                            saved.token = true;
                        }
                        let answer = json!({"jsonrpc":"2.0","id":request_id,"result":tool(json!({"status":"Saved"}))});
                        let changed =
                            json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":PAGE}});
                        writeln!(output, "{answer}\n{changed}")?;
                        output.flush()?;
                        continue;
                    }
                }
                "test" => match arguments["token"].as_str().unwrap_or_default() {
                    "" if saved.token => tool(json!({"status":"The saved token works"})),
                    "" => tool(json!({"errors":{"token":"Type a token to test"}})),
                    "wrong" => {
                        tool(json!({"errors":{"token":"This token was refused"},"status":"Test failed","good":false}))
                    }
                    _ => tool(json!({"status":"This token works; save to keep it"})),
                },
                "shout" => {
                    saved.shout = !saved.shout;
                    let answer = json!({"jsonrpc":"2.0","id":request_id,"result":tool(json!({}))});
                    let changed =
                        json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":PAGE}});
                    writeln!(output, "{answer}\n{changed}")?;
                    output.flush()?;
                    continue;
                }
                // Answers later, from another thread, so the plugin keeps
                // listening meanwhile. A cancelled wait is answered anyway;
                // Tileception ignores the late answer.
                "pretend_key" => {
                    let request_id = request_id.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        let result = tool(json!({"step":"form","text":"No security key found; type instead"}));
                        let _ =
                            writeln!(std::io::stdout(), "{}", json!({"jsonrpc":"2.0","id":request_id,"result":result}));
                    });
                    continue;
                }
                "echo_form" => {
                    let name = arguments["name"].as_str().unwrap_or_default();
                    let secret = arguments["secret"].as_str().unwrap_or_default();
                    match secret {
                        "" | "wrong" => error("Wrong secret; try another"),
                        // Any other answer closes the prompt and searches again.
                        "done" => tool(json!({"ok":true})),
                        _ => {
                            tool(json!({"action":{"type":"copy","text":format!("{name}: {secret}"),"sensitive":true}}))
                        }
                    }
                }
                _ => error("Unknown tool"),
            },
            _ => {
                writeln!(
                    output,
                    "{}",
                    json!({"jsonrpc":"2.0","id":request_id,"error":{"code":-32601,"message":"Method not found"}})
                )?;
                output.flush()?;
                continue;
            }
        };
        writeln!(output, "{}", json!({"jsonrpc":"2.0","id":request_id,"result":result}))?;
        output.flush()?;
    }
    Ok(())
}

/// Waits for a pretend security key, which is never found, then asks for a
/// name and a secret and copies them as a sensitive copy.
fn prompt() -> Value {
    json!({"title":"Example prompt","detail":"Nothing here is stored","icon":"glyph:lock","steps":[
        {"id":"key","kind":"wait","text":"Pretending to wait for a security key","tool":"pretend_key","timeout":10,
         "alternate":{"title":"Type instead","step":"form"}},
        {"id":"form","kind":"fields","text":"The secret wrong fails; done closes the prompt; anything else is copied.",
         "fields":[{"name":"name","label":"Name"},{"name":"secret","label":"Secret","secret":true}],
         "submit":"Copy","tool":"echo_form","alternate":{"title":"Wait for the key","step":"key"}}
    ]})
}

/// What the example's Settings page saved.
#[derive(Default)]
struct Saved {
    greeting: String,
    language: String,
    /// A token was saved; it is never sent back.
    token: bool,
    shout: bool,
}

/// The resource holding the plugin's page in Settings.
const PAGE: &str = "tileception://settings";

/// The page: a field of each kind, a switch and buttons, in the panel
/// block's format. The footer's text is the page's status line.
fn page(saved: &Saved) -> Value {
    let language = if saved.language.is_empty() { "en" } else { saved.language.as_str() };
    let status = if saved.greeting.is_empty() {
        "Not saved yet".to_string()
    } else {
        format!("Saved greeting: {}", saved.greeting)
    };
    json!({"title":"Echo example","icon":"glyph:chat","summary":"What the echo example says",
      "views":[{"items":[
        {"type":"text","text":"Nothing here leaves this machine. Saving needs a greeting; the token wrong is refused."},
        {"type":"field","id":"greeting","label":"Greeting","detail":"Shown before what you echo.",
         "placeholder":"Hello","value":saved.greeting},
        {"type":"field","id":"language","label":"Language","value":language,
         "options":[{"title":"English","value":"en"},{"title":"Nederlands","value":"nl"},{"title":"Deutsch","value":"de"}]},
        {"type":"group","title":"Account","items":[
          {"type":"field","id":"token","label":"Token","secret":true,
           "placeholder":if saved.token { "Saved; type to replace it" } else { "Not set" }},
          {"type":"row","id":"shout","title":"Shout","detail":"Echo in capitals","enabled":true,
           "switch":{"on":saved.shout,"action":{"type":"tool","name":"shout"}}},
          {"type":"buttons","buttons":[{"title":"Test token","enabled":true,"action":{"type":"tool","name":"test"}}]}
        ]}
      ]}],
      "footer":{"text":status,"good":!saved.greeting.is_empty(),
        "actions":[{"title":"Save","primary":true,"enabled":true,"action":{"type":"tool","name":"save"}}]}})
}

/// The resource holding the cards under the launcher.
const CARDS: &str = "tileception://launcher";

fn card(text: &str) -> Value {
    json!({"id":"remembered","title":text,"detail":"Remembered by the echo example","icon":"glyph:copy",
    "tint":"accent","enabled":true,"buttons":[
        {"title":"Copy","icon":"glyph:copy","enabled":true,"action":{"type":"copy","text":text}},
        {"title":"Forget","icon":"glyph:close","enabled":true,"action":{"type":"tool","name":"forget"}}
    ]})
}

fn tool(value: Value) -> Value {
    json!({"structuredContent":value,"content":[{"type":"text","text":value.to_string()}]})
}

fn error(message: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":message}]})
}
