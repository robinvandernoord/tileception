//! Example stdio MCP launcher plugin that needs no credentials. Type `echo hello` in the launcher.
//! Select "Call remember tool" to show the text on a card below the launcher. Use the card
//! buttons to copy or forget the text. Select "Try a prompt" to open a prompt. In Settings, the
//! "Echo example" page demonstrates each field type, a switch, buttons and inline field errors.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = std::io::stdin();
    // Not held locked: the prompt's wait answers from another thread.
    let mut output = std::io::stdout();
    // What the remember tool was last given: the card under the launcher.
    let mut remembered: Option<String> = None;
    // Values saved by the Settings page.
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
                {"name":"shout","description":"Toggle uppercase output","inputSchema":{"type":"object"}}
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
                // Settings button actions receive every field value by ID.
                "save" => {
                    let greeting = arguments["greeting"].as_str().unwrap_or_default().trim();
                    let token = arguments["token"].as_str().unwrap_or_default();
                    let mut errors = serde_json::Map::new();
                    if greeting.is_empty() {
                        errors.insert("greeting".into(), json!("Enter a greeting before saving"));
                    }
                    if token == "wrong" {
                        errors.insert("token".into(), json!("Token rejected. Try another."));
                    }
                    if !errors.is_empty() {
                        tool(
                            json!({"errors":errors,"status":"Changes weren't saved. Check the fields below.","good":false}),
                        )
                    } else {
                        saved.greeting = greeting.to_string();
                        saved.language = arguments["language"].as_str().unwrap_or("en").to_string();
                        // Keep the saved token if the submitted secret is empty.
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
                    "" => tool(json!({"errors":{"token":"Enter a token to test it"}})),
                    "wrong" => tool(json!({"errors":{"token":"Token rejected"},"status":"Test failed","good":false})),
                    _ => tool(json!({"status":"Token works. Click Save to keep it."})),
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

/// Values saved by the example's Settings page.
#[derive(Default)]
struct Saved {
    greeting: String,
    language: String,
    /// Whether the plugin saved a token. The plugin never sends the token back to Settings.
    token: bool,
    shout: bool,
}

/// Resource URI for the plugin's Settings page.
const PAGE: &str = "tileception://settings";

/// Builds a panel block with one field of each kind, a switch and buttons. The footer text supplies
/// the Settings status line.
fn page(saved: &Saved) -> Value {
    let language = if saved.language.is_empty() { "en" } else { saved.language.as_str() };
    let status = if saved.greeting.is_empty() {
        "Not saved yet".to_string()
    } else {
        format!("Saved greeting: {}", saved.greeting)
    };
    json!({"title":"Echo example","icon":"glyph:chat","summary":"Echo settings",
      "views":[{"items":[
        {"type":"text","text":"These settings stay on this machine. Enter a greeting before saving. Use 'wrong' as the token to see a field error."},
        {"type":"field","id":"greeting","label":"Greeting","detail":"Shown before the echoed text.",
         "placeholder":"Hello","value":saved.greeting},
        {"type":"field","id":"language","label":"Language","value":language,
         "options":[{"title":"English","value":"en"},{"title":"Nederlands","value":"nl"},{"title":"Deutsch","value":"de"}]},
        {"type":"group","title":"Account","items":[
          {"type":"field","id":"token","label":"Token","secret":true,"saved":saved.token,
           "placeholder":"Not set"},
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
