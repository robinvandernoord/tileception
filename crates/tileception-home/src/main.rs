//! `tileception-home`: the smart home plugin for Tileception, and the
//! command line that imports Tuya devices. Tileception starts it as
//! `tileception-home serve` from its manifest and speaks MCP with it over
//! stdin and stdout.

mod cli;
mod plugin;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("serve") => {
            plugin::HomePlugin::new(&args[1..]).and_then(|mut plugin| tileception_plugin::serve::serve(&mut plugin))
        }
        _ => cli::run(&args),
    };
    if let Err(error) = result {
        eprintln!("tileception-home: {error}");
        std::process::exit(1);
    }
}
