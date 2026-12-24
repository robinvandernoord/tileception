//! Commands for the plugin's `command` tool, typed or bound to keys (such as
//! `toggle Desk lamp`).

use crate::Change;

/// A change requested by a command.
#[derive(Debug, Clone, PartialEq)]
pub enum Wanted {
    Toggle,
    Change(Change),
}

/// Command parsed from `tileception msg plugin home command ...`.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Status,
    /// Why a device is unreachable, and what to check.
    Why(String),
    Set(String, Wanted),
    AllOff,
}

/// Parses a command's text. Device names may have spaces; a value comes
/// last.
pub fn parse(rest: &str) -> Result<Command, String> {
    let rest = rest.trim();
    let (sub, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let tail = tail.trim();
    let named = || if tail.is_empty() { Err(format!("{sub} needs a device name")) } else { Ok(tail.to_string()) };
    let valued = || -> Result<(String, String), String> {
        let (name, value) =
            tail.rsplit_once(char::is_whitespace).ok_or_else(|| format!("{sub} needs a device name and a value"))?;
        Ok((name.trim().to_string(), value.trim().to_string()))
    };
    let percent = |value: &str| {
        value
            .trim_end_matches('%')
            .parse::<u32>()
            .ok()
            .filter(|number| *number <= 100)
            .ok_or_else(|| format!("{value:?} is not a percentage"))
    };
    Ok(match sub {
        "" | "status" => Command::Status,
        "why" => Command::Why(named()?),
        "toggle" => Command::Set(named()?, Wanted::Toggle),
        "on" => Command::Set(named()?, Wanted::Change(Change::Switch(true))),
        "off" => Command::Set(named()?, Wanted::Change(Change::Switch(false))),
        "brightness" => {
            let (name, value) = valued()?;
            Command::Set(name, Wanted::Change(Change::Brightness(percent(&value)?.max(1))))
        }
        "colour" | "color" | "warmth" => {
            let (name, value) = valued()?;
            Command::Set(name, Wanted::Change(Change::ColourTemp(percent(&value)?)))
        }
        "target" => {
            let (name, value) = valued()?;
            let degrees = value
                .trim_end_matches('\u{b0}')
                .parse::<f64>()
                .map_err(|_| format!("{value:?} is not a temperature"))?;
            Command::Set(name, Wanted::Change(Change::Target(degrees)))
        }
        "mode" => {
            let (name, value) = valued()?;
            let mode = match value.to_lowercase().as_str() {
                "cool" => "cold".to_string(),
                "heat" => "hot".to_string(),
                "dry" => "wet".to_string(),
                "fan" => "wind".to_string(),
                other => other.to_string(),
            };
            Command::Set(name, Wanted::Change(Change::Mode(mode)))
        }
        "fan" => {
            let (name, value) = valued()?;
            let speed = match value.to_lowercase().as_str() {
                "mid" => "middle".to_string(),
                "quiet" => "mute".to_string(),
                other => other.to_string(),
            };
            Command::Set(name, Wanted::Change(Change::Fan(speed)))
        }
        "all-off" => Command::AllOff,
        "select" | "fold" | "unfold" | "rooms" | "all" => {
            return Err(format!("`{sub}` has moved. Use `tileception msg plugin home panel ...`."));
        }
        "enable" | "disable" => {
            return Err(format!(
                "to {sub} the smart home, run `tileception msg config set plugins.home.enabled {}`",
                sub == "enable"
            ));
        }
        other => return Err(format!("unknown home command {other:?}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        assert_eq!(parse(""), Ok(Command::Status));
        assert_eq!(parse("why Hallway spot"), Ok(Command::Why("Hallway spot".into())));
        for setting in ["enable", "disable"] {
            assert!(parse(setting).is_err_and(|error| error.contains("plugins.home.enabled")), "{setting}");
        }
        assert_eq!(parse("toggle Couch 2"), Ok(Command::Set("Couch 2".into(), Wanted::Toggle)));
        assert_eq!(
            parse("brightness Couch 2 40%"),
            Ok(Command::Set("Couch 2".into(), Wanted::Change(Change::Brightness(40))))
        );
        assert_eq!(
            parse("mode Airco cool"),
            Ok(Command::Set("Airco".into(), Wanted::Change(Change::Mode("cold".into()))))
        );
        assert_eq!(parse("target Airco 21.5"), Ok(Command::Set("Airco".into(), Wanted::Change(Change::Target(21.5)))));
        assert!(parse("brightness Couch 200").is_err());
        // The panel command handles folding, view changes and row selection.
        for moved in ["fold", "unfold", "rooms", "all", "select Couch"] {
            assert!(parse(moved).is_err_and(|error| error.contains("plugin home panel")), "{moved}");
        }
        assert!(parse("toggle").is_err());
    }
}
