//! The night light: warmer screens in the evening. A schedule, fixed or from
//! sunset to sunrise, says how strong the tint is; `night-light` commands,
//! the launcher and the bar's chip switch or pause it until the schedule's
//! next change. The tint goes into each screen's gamma table (see
//! [`crate::gamma`]), never into what is rendered.
//!
//! Sunset and sunrise are worked out here, for a place given in the config
//! or the time zone's main city. Nothing is looked up online.

use std::{
    f64::consts::TAU,
    path::PathBuf,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use smithay::reexports::calloop::{
    RegistrationToken,
    timer::{TimeoutAction, Timer},
};

use crate::{
    Tileception,
    notification_mode::{End, describe},
    wake, zones,
};

/// The warmest and the neutral temperature, in kelvin. Below the first the
/// screen has next to no blue left.
pub const WARMEST: u32 = 2000;
pub const NEUTRAL: u32 = 6500;

/// How long a scheduled change takes, in seconds.
const FADE: i64 = 30 * 60;
/// How long any other change takes: switching, pausing, waking up later.
const QUICK_FADE: Duration = Duration::from_secs(1);
/// A change in strength larger than this, between two looks, is not the
/// schedule's own and gets the quick fade.
const JUMP: f64 = 0.02;
/// Time between looks at the clock, in a quick fade, a scheduled one and
/// otherwise. The last is short enough to notice a changed clock.
const QUICK_STEP: Duration = Duration::from_millis(40);
const SLOW_STEP: Duration = Duration::from_secs(5);
const CHECK: Duration = Duration::from_secs(15);

const DAY: i64 = 86_400;
/// Days ahead to look for the next sunset or sunrise: past a polar winter.
const DAYS_AHEAD: i64 = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    Always,
    /// From one time of day to another.
    Schedule,
    /// From sunset to sunrise.
    Sunset,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Always => "always",
            Mode::Schedule => "schedule",
            Mode::Sunset => "sunset",
        }
    }
}

/// `[night_light]`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct NightLightConfig {
    pub mode: Mode,
    /// In kelvin; lower is warmer.
    pub temperature: u32,
    /// When `mode = "schedule"` starts and ends, such as "20:00".
    #[serde(rename = "from")]
    pub starts: String,
    #[serde(rename = "to")]
    pub ends: String,
    /// The place for `mode = "sunset"`; the time zone's when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latitude: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longitude: Option<f64>,
}

impl Default for NightLightConfig {
    fn default() -> Self {
        NightLightConfig {
            mode: Mode::Off,
            temperature: 4000,
            starts: "20:00".into(),
            ends: "07:00".into(),
            latitude: None,
            longitude: None,
        }
    }
}

impl NightLightConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(WARMEST..=NEUTRAL).contains(&self.temperature) {
            return Err(format!("night_light.temperature must be between {WARMEST} and {NEUTRAL}"));
        }
        let clock = |key: &str, text: &str| {
            wake::clock(text.trim()).ok_or_else(|| format!("night_light.{key} must be a time such as \"20:00\""))
        };
        if clock("from", &self.starts)? == clock("to", &self.ends)? {
            return Err("night_light.from and night_light.to must differ; use mode = \"always\" to keep it on".into());
        }
        let within = |value: Option<f64>, most: f64| value.is_none_or(|value| (-most..=most).contains(&value));
        if !within(self.latitude, 90.0) {
            return Err("night_light.latitude must be between -90 and 90".into());
        }
        if !within(self.longitude, 180.0) {
            return Err("night_light.longitude must be between -180 and 180".into());
        }
        if self.latitude.is_some() != self.longitude.is_some() {
            return Err("night_light.latitude and night_light.longitude must be set together".into());
        }
        Ok(())
    }

    fn place(&self) -> Result<Place, String> {
        if let (Some(latitude), Some(longitude)) = (self.latitude, self.longitude) {
            return Ok(Place { latitude, longitude, zone: None });
        }
        let Some(zone) = zones::local_name() else { return Err("The time zone is unknown".into()) };
        match zones::coordinates(&zone) {
            Some((latitude, longitude)) => Ok(Place { latitude, longitude, zone: Some(zone) }),
            None => Err(format!("The time zone {zone} has no location")),
        }
    }

    /// What decides when it is on, in one line: a changed schedule ends what
    /// was switched by hand.
    fn schedule(&self) -> String {
        match self.mode {
            Mode::Off | Mode::Always => self.mode.name().into(),
            Mode::Schedule => format!("{} to {}", self.starts.trim(), self.ends.trim()),
            Mode::Sunset => format!("sunset {:?} {:?}", self.latitude, self.longitude),
        }
    }
}

/// Where the sun sets.
#[derive(Debug, Clone, PartialEq)]
struct Place {
    latitude: f64,
    longitude: f64,
    /// The time zone it was estimated from.
    zone: Option<String>,
}

/// The sun on one day at one place.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sun {
    Rises { rise: i64, set: i64 },
    NeverRises,
    NeverSets,
}

impl Place {
    /// Noon by the sun on a day since 1970, without the equation of time.
    fn mean_noon(&self, day: i64) -> f64 {
        (day * DAY + DAY / 2) as f64 - self.longitude * 240.0
    }

    /// The day whose solar noon is nearest to `when`.
    fn day_at(&self, when: i64) -> i64 {
        ((when as f64 + self.longitude * 240.0) / DAY as f64).floor() as i64
    }

    /// Sunrise and sunset by the sunrise equation, to within a few minutes.
    fn sun(&self, day: i64) -> Sun {
        let noon = self.mean_noon(day);
        // Days since noon on 1 January 2000.
        let since = noon / DAY as f64 - 10_957.5;
        let anomaly = (357.5291 + 0.985_600_28 * since).to_radians();
        let centre = 1.9148 * anomaly.sin() + 0.02 * (2.0 * anomaly).sin() + 0.0003 * (3.0 * anomaly).sin();
        let ecliptic = anomaly + (centre + 180.0 + 102.9372_f64).to_radians();
        let transit = noon + DAY as f64 * (0.0053 * anomaly.sin() - 0.0069 * (2.0 * ecliptic).sin());
        let declination = (ecliptic.sin() * 23.4397_f64.to_radians().sin()).asin();
        let latitude = self.latitude.to_radians();
        // The sun's upper edge at the horizon, through the air.
        let above = (-0.833_f64).to_radians().sin() - latitude.sin() * declination.sin();
        let reach = latitude.cos() * declination.cos();
        if above >= reach {
            return Sun::NeverRises;
        }
        if above <= -reach {
            return Sun::NeverSets;
        }
        let half_day = (above / reach).acos() / TAU * DAY as f64;
        Sun::Rises { rise: (transit - half_day).round() as i64, set: (transit + half_day).round() as i64 }
    }
}

/// When the night light is on, before anything is switched by hand.
#[derive(Debug, Clone, PartialEq)]
enum Plan {
    Off,
    Always,
    Clock { starts: (u32, u32), ends: (u32, u32) },
    Sun(Place),
}

impl Plan {
    fn new(config: &NightLightConfig) -> Plan {
        match config.mode {
            Mode::Off => Plan::Off,
            Mode::Always => Plan::Always,
            Mode::Schedule => match (wake::clock(config.starts.trim()), wake::clock(config.ends.trim())) {
                (Some(starts), Some(ends)) => Plan::Clock { starts, ends },
                _ => Plan::Off,
            },
            Mode::Sunset => config.place().map_or(Plan::Off, Plan::Sun),
        }
    }

    /// The changes around `now`, in order: when, and whether it is on from
    /// then. Some may repeat the state before them.
    fn changes(&self, now: i64) -> Box<dyn Iterator<Item = (i64, bool)> + '_> {
        match self {
            Plan::Off | Plan::Always => Box::new(std::iter::empty()),
            Plan::Clock { starts, ends } => {
                let mut changes: Vec<_> = (-2..=2)
                    .flat_map(|days| [(*starts, true, days), (*ends, false, days)])
                    .filter_map(|((hour, minute), lit, days)| Some((wake::at_clock(now, hour, minute, days)?, lit)))
                    .collect();
                changes.sort_unstable();
                Box::new(changes.into_iter())
            }
            Plan::Sun(place) => {
                let today = place.day_at(now);
                Box::new((today - 2..=today + DAYS_AHEAD).flat_map(|day| {
                    // A day without sunrise or sunset is on or off from
                    // solar midnight, which no sunset before it is later than.
                    let midnight = place.mean_noon(day) as i64 - DAY / 2;
                    match place.sun(day) {
                        Sun::Rises { rise, set } => vec![(rise, false), (set, true)],
                        Sun::NeverRises => vec![(midnight, true)],
                        Sun::NeverSets => vec![(midnight, false)],
                    }
                }))
            }
        }
    }

    fn moment(&self, now: i64) -> Moment {
        if matches!(self, Plan::Off | Plan::Always) {
            let lit = *self == Plan::Always;
            return Moment { lit, strength: f64::from(u8::from(lit)), next: None };
        }
        let mut state: Option<(bool, f64, i64)> = None;
        let faded = |(lit, strength, since): (bool, f64, i64), until: i64| {
            let step = (until - since).max(0) as f64 / FADE as f64;
            if lit { (strength + step).min(1.0) } else { (strength - step).max(0.0) }
        };
        let mut next = None;
        for (when, lit) in self.changes(now) {
            // Before the first change it was the other way, long enough.
            let before = state.unwrap_or((!lit, f64::from(u8::from(!lit)), when));
            if when > now {
                state = Some(before);
                if lit != before.0 {
                    next = Some(when);
                    break;
                }
                continue;
            }
            state = Some((lit, faded(before, when), when));
        }
        let Some(state) = state else { return Moment { lit: false, strength: 0.0, next: None } };
        Moment { lit: state.0, strength: faded(state, now), next }
    }
}

/// What the schedule says at one time.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Moment {
    lit: bool,
    /// From 0 to 1, part of the way during a scheduled fade.
    strength: f64,
    /// The next change, if it ever changes.
    next: Option<i64>,
}

/// How long something switched by hand lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Until {
    /// The scheduled change it is for; none when it lasts until undone.
    #[serde(skip_serializing_if = "Option::is_none")]
    change: Option<i64>,
    /// When it is dropped. After a change that fades from what it replaces
    /// (pausing ends when the night does), that is when the fade is over,
    /// so the tint does not come back for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    expires: Option<i64>,
}

impl Until {
    fn new(change: Option<i64>, fades: bool) -> Until {
        Until { change, expires: change.map(|when| if fades { when + FADE } else { when }) }
    }

    fn over(self, now: i64) -> bool {
        self.expires.is_some_and(|when| when <= now)
    }
}

/// What was switched by hand, as kept in the state folder.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Manual {
    /// [`NightLightConfig::schedule`] when it was switched.
    schedule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    lit: Option<Until>,
    #[serde(skip_serializing_if = "Option::is_none")]
    paused: Option<Until>,
}

impl Manual {
    /// Drops what is over, or was for another schedule.
    fn expire(&mut self, schedule: &str, now: i64) {
        if self.schedule != schedule {
            *self = Manual { schedule: schedule.into(), ..Manual::default() };
        }
        if self.paused.is_some_and(|until| until.over(now)) {
            *self = Manual { schedule: schedule.into(), ..Manual::default() };
        }
        if self.lit.is_some_and(|until| until.over(now)) {
            self.lit = None;
        }
    }

    fn strength(&self, moment: &Moment) -> f64 {
        match (self.paused, self.lit) {
            (Some(_), _) => 0.0,
            (None, Some(_)) => 1.0,
            (None, None) => moment.strength,
        }
    }

    /// Whether the screens are tinted, or would be if not paused.
    fn due(&self, moment: &Moment) -> bool {
        self.lit.is_some() || moment.strength > 0.0
    }

    fn run(&mut self, command: NightLightCommand, moment: &Moment) -> Result<(), String> {
        let pause = Until::new(moment.next, moment.lit);
        match command {
            NightLightCommand::Status => {}
            NightLightCommand::On => {
                self.paused = None;
                self.lit = (!moment.lit).then(|| Until::new(moment.next, true));
            }
            NightLightCommand::Off => {
                self.lit = None;
                self.paused = (moment.strength > 0.0).then_some(pause);
            }
            NightLightCommand::Toggle => {
                let lit = self.paused.is_none() && self.due(moment);
                return self.run(if lit { NightLightCommand::Off } else { NightLightCommand::On }, moment);
            }
            NightLightCommand::Pause if !self.due(moment) => {
                return Err("the night light is not on, so there is nothing to pause".into());
            }
            NightLightCommand::Pause => self.paused = self.paused.or(Some(pause)),
            NightLightCommand::Resume => self.paused = None,
        }
        Ok(())
    }
}

/// `tileception msg night-light ...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NightLightCommand {
    On,
    Off,
    Toggle,
    Pause,
    Resume,
    Status,
}

pub fn parse(args: &[&str]) -> Result<NightLightCommand, String> {
    match args {
        [] | ["toggle"] => Ok(NightLightCommand::Toggle),
        ["on"] => Ok(NightLightCommand::On),
        ["off"] => Ok(NightLightCommand::Off),
        ["pause"] => Ok(NightLightCommand::Pause),
        ["resume"] => Ok(NightLightCommand::Resume),
        ["status"] => Ok(NightLightCommand::Status),
        _ => Err("night-light takes on, off, toggle, pause, resume or status".into()),
    }
}

/// What red, green and blue are dimmed to for a white of this temperature,
/// where [`NEUTRAL`] leaves them alone.
fn white(temperature: u32) -> [f64; 3] {
    // The colour of a black body, by Kim et al.'s approximation, in linear sRGB.
    let linear = |temperature: u32| -> [f64; 3] {
        let kelvin = f64::from(temperature);
        let part = |cubed: f64, squared: f64, single: f64, rest: f64| {
            cubed * 1e9 / kelvin.powi(3) + squared * 1e6 / kelvin.powi(2) + single * 1e3 / kelvin + rest
        };
        let chroma_x = if kelvin < 4000.0 {
            part(-0.266_123_9, -0.234_358_9, 0.877_695_6, 0.179_91)
        } else {
            part(-3.025_846_9, 2.107_037_9, 0.222_634_7, 0.240_39)
        };
        let curve = |[cubed, squared, single, rest]: [f64; 4]| {
            ((cubed * chroma_x + squared) * chroma_x + single) * chroma_x + rest
        };
        let chroma_y = curve(if kelvin < 2222.0 {
            [-1.106_381_4, -1.348_110_2, 2.185_558_32, -0.202_196_83]
        } else if kelvin < 4000.0 {
            [-0.954_947_6, -1.374_185_93, 2.091_370_15, -0.167_488_67]
        } else {
            [3.081_758, -5.873_386_7, 3.751_129_97, -0.370_014_83]
        });
        let (big_x, big_z) = (chroma_x / chroma_y, (1.0 - chroma_x - chroma_y) / chroma_y);
        [
            3.240_454_2 * big_x - 1.537_138_5 - 0.498_531_4 * big_z,
            -0.969_266 * big_x + 1.876_010_8 + 0.041_556 * big_z,
            0.055_643_4 * big_x - 0.204_025_9 + 1.057_225_2 * big_z,
        ]
        .map(|level| level.max(0.0))
    };
    let (wanted, neutral) = (linear(temperature), linear(NEUTRAL));
    let levels: [f64; 3] = std::array::from_fn(|index| wanted[index] / neutral[index]);
    let brightest = levels.into_iter().fold(0.0, f64::max);
    // Gamma tables take levels as they are encoded, not as light.
    levels.map(|level| (level / brightest).powf(1.0 / 2.2))
}

/// The dimming for a temperature at part of its strength.
fn tint(temperature: u32, strength: f64) -> [f64; 3] {
    if strength <= 0.0 {
        return [1.0; 3];
    }
    white(temperature).map(|level| 1.0 + (level - 1.0) * strength.min(1.0))
}

#[derive(Default)]
pub struct NightLight {
    manual: Manual,
    /// What the schedule said at the last look.
    moment: Moment,
    /// Whether the bar showed the chip then.
    chip: bool,
    /// The strength shown now, and the one it should have.
    shown: f64,
    target: f64,
    /// A quick fade: the strength it started from, and when.
    fade: Option<(f64, Instant)>,
    timer: Option<RegistrationToken>,
}

impl NightLight {
    /// Moves towards `target`; returns how long until the next step.
    fn step(&mut self, target: f64, now: Instant) -> Duration {
        if (target - self.target).abs() > JUMP || (self.fade.is_none() && (target - self.shown).abs() > JUMP) {
            self.fade = Some((self.shown, now));
        }
        self.target = target;
        self.shown = target;
        if let Some((from, since)) = self.fade {
            let part = now.saturating_duration_since(since).as_secs_f64() / QUICK_FADE.as_secs_f64();
            if part < 1.0 {
                self.shown = from + (target - from) * part;
                return QUICK_STEP;
            }
            self.fade = None;
        }
        if target > 0.0 && target < 1.0 { SLOW_STEP } else { CHECK }
    }
}

fn state_file() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_STATE_HOME")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(root.join("tileception/night-light.toml"))
}

fn load() -> Manual {
    let Some(path) = state_file() else { return Manual::default() };
    let Ok(text) = std::fs::read_to_string(&path) else { return Manual::default() };
    toml::from_str(&text).unwrap_or_else(|error| {
        tracing::warn!("could not read {}: {error}", path.display());
        Manual::default()
    })
}

fn save(manual: &Manual) {
    let Some(path) = state_file() else { return };
    let result = (|| {
        let text = toml::to_string(manual).map_err(|error| error.to_string())?;
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
        }
        let partial = path.with_extension("toml.part");
        std::fs::write(&partial, text).map_err(|error| error.to_string())?;
        std::fs::rename(&partial, &path).map_err(|error| error.to_string())
    })();
    if let Err(error) = result {
        tracing::warn!("could not save the night light's state: {error}");
    }
}

/// "until 07:00", "until tomorrow 07:00"; "until you resume it" without a change.
fn until(change: Option<i64>, now: i64, without: &str) -> String {
    change.map_or_else(|| without.into(), |when| describe(End::Time(when), now))
}

/// The bar's chip: paused or tinting, and its tooltip.
pub(crate) struct Chip {
    pub paused: bool,
    pub title: String,
    pub body: String,
}

impl Tileception {
    /// Reads what was switched by hand in the last session and starts
    /// following the schedule.
    pub(crate) fn start_night_light(&mut self) {
        self.night_light.manual = load();
        self.refresh_night_light();
    }

    /// Looks at the clock and the config, moves the tint along and sets the
    /// timer for the next look.
    pub(crate) fn refresh_night_light(&mut self) {
        let wait = self.step_night_light();
        if let Some(timer) = self.night_light.timer.take() {
            self.loop_handle.remove(timer);
        }
        let timer = self.loop_handle.insert_source(Timer::from_duration(wait), |_, _, state| {
            TimeoutAction::ToDuration(state.step_night_light())
        });
        match timer {
            Ok(token) => self.night_light.timer = Some(token),
            Err(error) => tracing::error!("could not follow the night light's schedule: {error}"),
        }
    }

    fn step_night_light(&mut self) -> Duration {
        let now = wake::now();
        let config = &self.config.file.night_light;
        let (schedule, moment) = (config.schedule(), Plan::new(config).moment(now));
        let light = &mut self.night_light;
        let before = light.manual.clone();
        light.manual.expire(&schedule, now);
        light.moment = moment;
        if light.manual != before {
            save(&light.manual);
        }
        let wait = light.step(light.manual.strength(&moment), Instant::now());
        let chip = light.manual.paused.is_some() || light.manual.due(&moment);
        if std::mem::replace(&mut light.chip, chip) != chip {
            self.schedule_render();
        }
        self.apply_gamma();
        wait
    }

    /// What each screen's red, green and blue are dimmed to now.
    pub(crate) fn night_light_factors(&self) -> [f64; 3] {
        tint(self.config.file.night_light.temperature, self.night_light.shown)
    }

    pub(crate) fn night_light_command(&mut self, command: NightLightCommand) -> Result<String, String> {
        self.refresh_night_light();
        let moment = self.night_light.moment;
        self.night_light.manual.run(command, &moment)?;
        if command != NightLightCommand::Status {
            save(&self.night_light.manual);
            self.refresh_night_light();
            self.schedule_render();
        }
        Ok(self.night_light_status())
    }

    /// "off", "on", "paused until 07:00", for the launcher and the status.
    pub(crate) fn night_light_state(&self) -> String {
        match self.night_light.manual.paused {
            Some(pause) => format!("paused {}", until(pause.change, wake::now(), "until you resume it")),
            None if self.night_light.manual.due(&self.night_light.moment) => "on".into(),
            None => "off".into(),
        }
    }

    fn night_light_status(&self) -> String {
        let now = wake::now();
        let config = &self.config.file.night_light;
        let moment = self.night_light.moment;
        let mut lines = vec![
            format!("night light {}", self.night_light_state()),
            format!("mode {}", config.mode.name()),
            format!("temperature {} K", config.temperature),
            format!("strength {:.0}%", self.night_light.shown * 100.0),
        ];
        if let Some(when) = moment.next {
            let clock = describe(End::Time(when), now);
            let clock = clock.strip_prefix("until ").unwrap_or(&clock);
            lines.push(format!("next scheduled change: {} {clock}", if moment.lit { "off" } else { "on" }));
        }
        lines.extend(self.night_light_notes(config));
        lines.join("\n") + "\n"
    }

    /// What is good to know about these settings: today's sunset and
    /// sunrise, and the screens that cannot be tinted.
    pub(crate) fn night_light_notes(&self, config: &NightLightConfig) -> Vec<String> {
        let mut notes = Vec::new();
        if config.mode == Mode::Sunset {
            notes.push(match config.place() {
                Ok(place) => sun_today(&place, wake::now()),
                Err(error) => format!("{error}. Set a latitude and longitude to follow the sun."),
            });
        }
        let without = self.screens_without_gamma();
        if !without.is_empty() {
            notes.push(format!("No gamma control, so never tinted: {}", without.join(", ")));
        }
        notes
    }

    /// The bar's chip, while the night light tints the screen or is paused.
    pub(crate) fn night_light_chip(&self) -> Option<Chip> {
        if !self.night_light.chip {
            return None;
        }
        let moment = self.night_light.moment;
        let now = wake::now();
        let manual = &self.night_light.manual;
        Some(match manual.paused {
            Some(pause) => Chip {
                paused: true,
                title: format!("Night light paused {}", until(pause.change, now, "")).trim_end().into(),
                body: "Click to resume.".into(),
            },
            None => {
                let change = match manual.lit {
                    Some(lit) => lit.change,
                    None => moment.next.filter(|_| moment.lit),
                };
                let lasts = match change {
                    // Switched on early: the schedule takes over from there.
                    Some(_) if manual.lit.is_some() => "On early, then follows the schedule.".into(),
                    Some(when) => format!("On {}.", describe(End::Time(when), now)),
                    None if manual.lit.is_none() && !moment.lit => "Fading out.".into(),
                    None => "On until you switch it off.".into(),
                };
                Chip {
                    paused: false,
                    title: format!("Night light \u{b7} {} K", self.config.file.night_light.temperature),
                    body: format!("{lasts} Click to pause."),
                }
            }
        })
    }

    /// The chip was clicked.
    pub(crate) fn night_light_chip_clicked(&mut self) {
        let command =
            if self.night_light.manual.paused.is_some() { NightLightCommand::Resume } else { NightLightCommand::Pause };
        if let Err(error) = self.night_light_command(command) {
            tracing::debug!("{error}");
        }
    }
}

/// "Sunset 16:38, sunrise 08:50, estimated from the time zone Europe/Amsterdam".
fn sun_today(place: &Place, now: i64) -> String {
    let noon = wake::at_clock(now, 12, 0, 0).unwrap_or(now);
    let clock =
        |when: i64| wake::clock_at(when).map_or_else(String::new, |(hour, minute)| format!("{hour:02}:{minute:02}"));
    let times = match place.sun(place.day_at(noon)) {
        Sun::Rises { rise, set } => format!("Today's sunset is at {}, sunrise at {}", clock(set), clock(rise)),
        Sun::NeverRises => "The sun does not rise today".into(),
        Sun::NeverSets => "The sun does not set today".into(),
    };
    match &place.zone {
        Some(zone) => format!("{times}, estimated from the time zone {zone}."),
        None => format!("{times}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AMSTERDAM: (f64, f64) = (52.37, 4.9);
    const TROMSO: (f64, f64) = (69.65, 18.96);

    fn place((latitude, longitude): (f64, f64)) -> Place {
        Place { latitude, longitude, zone: None }
    }

    fn utc(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        zones::days_from_civil(year, month, day) * DAY + hour * 3600 + minute * 60
    }

    fn near(found: f64, wanted: f64) {
        assert!((found - wanted).abs() < 0.001, "{found} is not {wanted}");
    }

    #[test]
    fn the_sun_rises_and_sets_on_time() {
        // From published tables, in UTC.
        for (where_, date, rise, set) in [
            (AMSTERDAM, (2027, 1, 1), (7, 50), (15, 38)),
            (AMSTERDAM, (2027, 6, 21), (3, 18), (20, 6)),
            ((40.71, -74.01), (2027, 3, 20), (11, 0), (23, 9)),
            ((-33.87, 151.21), (2026, 12, 21), (-6, 41), (9, 5)),
        ] {
            let place = place(where_);
            let (year, month, day) = date;
            let Sun::Rises { rise: found_rise, set: found_set } = place.sun(zones::days_from_civil(year, month, day))
            else {
                panic!("the sun rises and sets at {where_:?}");
            };
            let off = |found: i64, (hour, minute): (i64, i64)| (found - utc(year, month, day, hour, minute)).abs();
            assert!(off(found_rise, rise) <= 4 * 60, "{where_:?} rises {found_rise}");
            assert!(off(found_set, set) <= 4 * 60, "{where_:?} sets {found_set}");
        }
    }

    #[test]
    fn polar_days_are_on_or_off_throughout() {
        let plan = Plan::Sun(place(TROMSO));
        for hour in 0..24 {
            let winter = plan.moment(utc(2026, 12, 21, hour, 0));
            assert_eq!((winter.lit, winter.strength), (true, 1.0), "{hour}");
            // The sun is back in the middle of January.
            let back = zones::civil_from_days(winter.next.expect("the sun comes back").div_euclid(DAY));
            assert_eq!((back.0, back.1), (2027, 1));
            let summer = plan.moment(utc(2027, 6, 21, hour, 0));
            assert_eq!((summer.lit, summer.strength), (false, 0.0), "{hour}");
            assert!(summer.next.is_some());
        }
        // The poles themselves, where a day has no length to divide by.
        assert_eq!(place((90.0, 0.0)).sun(zones::days_from_civil(2027, 6, 21)), Sun::NeverSets);
        assert_eq!(place((-90.0, 0.0)).sun(zones::days_from_civil(2027, 6, 21)), Sun::NeverRises);
        assert!(Plan::Sun(place((90.0, 0.0))).moment(utc(2027, 6, 21, 0, 0)).next.is_some());
    }

    #[test]
    fn sunset_starts_a_slow_fade() {
        let place = place(AMSTERDAM);
        let Sun::Rises { set, .. } = place.sun(zones::days_from_civil(2027, 1, 1)) else { panic!("it sets") };
        let plan = Plan::Sun(place);
        assert_eq!(plan.moment(set - 1), Moment { lit: false, strength: 0.0, next: Some(set) });
        near(plan.moment(set + FADE / 2).strength, 0.5);
        near(plan.moment(set + FADE).strength, 1.0);
        let sunrise = plan.moment(set + FADE).next.expect("the sun rises");
        near(plan.moment(sunrise + FADE / 4).strength, 0.75);
        assert!(!plan.moment(sunrise).lit);
    }

    fn clock(starts: (u32, u32), ends: (u32, u32)) -> Plan {
        Plan::Clock { starts, ends }
    }

    /// A local time in January, when no zone's clocks change.
    fn local(hour: u32, minute: u32) -> i64 {
        wake::at_clock(utc(2027, 1, 13, 12, 0), hour, minute, 0).expect("a local time")
    }

    #[test]
    fn a_schedule_crosses_midnight_or_not() {
        let night = clock((20, 0), (7, 0));
        assert_eq!(night.moment(local(19, 59)), Moment { lit: false, strength: 0.0, next: Some(local(20, 0)) });
        near(night.moment(local(20, 15)).strength, 0.5);
        for (hour, minute) in [(20, 30), (23, 59), (0, 0), (6, 59)] {
            assert_eq!(
                (night.moment(local(hour, minute)).lit, night.moment(local(hour, minute)).strength),
                (true, 1.0)
            );
        }
        assert_eq!(night.moment(local(0, 0)).next, Some(local(7, 0)));
        near(night.moment(local(7, 15)).strength, 0.5);
        assert_eq!(night.moment(local(12, 0)).strength, 0.0);
        let noon = clock((12, 0), (14, 0));
        assert_eq!((noon.moment(local(13, 0)).strength, noon.moment(local(15, 0)).strength), (1.0, 0.0));
    }

    #[test]
    fn a_short_schedule_never_jumps() {
        // Shorter on, and shorter off, than a fade takes.
        for plan in [clock((20, 0), (20, 10)), clock((20, 10), (20, 0))] {
            let mut before = plan.moment(local(19, 30)).strength;
            for minute in 31..=120 {
                let strength = plan.moment(local(19, 0) + minute * 60).strength;
                assert!((strength - before).abs() < 0.04, "{plan:?} at minute {minute}");
                before = strength;
            }
        }
        near(clock((20, 0), (20, 10)).moment(local(20, 10)).strength, 1.0 / 3.0);
    }

    /// Runs commands on a fresh state at one moment.
    fn after(commands: &[NightLightCommand], moment: &Moment) -> Manual {
        let mut manual = Manual::default();
        for command in commands {
            manual.run(*command, moment).expect("the command works");
        }
        manual
    }

    #[test]
    fn a_pause_lasts_until_the_schedules_change() {
        use NightLightCommand::{Pause, Resume};
        let plan = clock((20, 0), (7, 0));
        let evening = plan.moment(local(22, 0));
        let morning = evening.next.expect("the morning");
        let mut manual = after(&[Pause], &evening);
        assert_eq!(manual.paused.and_then(|pause| pause.change), Some(morning));
        // It stays untinted through the morning's fade, then is forgotten.
        for when in (local(22, 0)..morning + FADE).step_by(600) {
            manual.expire("", when);
            assert_eq!(manual.strength(&plan.moment(when)), 0.0);
        }
        manual.expire("", morning + FADE);
        assert_eq!(manual, Manual::default());
        assert_eq!(after(&[Pause, Resume], &evening).strength(&evening), 1.0);
        // Paused while fading out: over when the evening's fade starts.
        let fading = plan.moment(local(7, 10));
        let mut manual = after(&[Pause], &fading);
        manual.expire("", local(20, 0));
        assert_eq!(manual.paused, None);
        assert!(Manual::default().run(Pause, &plan.moment(local(12, 0))).is_err());
    }

    #[test]
    fn without_a_schedule_a_pause_waits_to_be_resumed() {
        use NightLightCommand::{Off, On, Pause, Toggle};
        let always = Plan::Always.moment(0);
        let mut manual = after(&[Pause], &always);
        manual.expire("", i64::MAX);
        assert_eq!(manual.strength(&always), 0.0);
        assert_eq!(after(&[Pause, Toggle], &always).strength(&always), 1.0);
        // Switched on with the mode off, it stays on, can pause, and goes off.
        let off = Plan::Off.moment(0);
        let mut manual = after(&[On], &off);
        manual.expire("", i64::MAX);
        assert_eq!(manual.strength(&off), 1.0);
        manual.run(Pause, &off).expect("it is on");
        assert!(manual.paused.is_some() && manual.due(&off));
        assert_eq!(after(&[On, Pause, Off], &off), Manual::default());
        assert_eq!(after(&[Toggle, Toggle], &off), Manual::default());
    }

    #[test]
    fn switched_on_early_it_stays_on_into_the_evening() {
        use NightLightCommand::{Off, On};
        let plan = clock((20, 0), (7, 0));
        let mut manual = after(&[On], &plan.moment(local(15, 0)));
        for when in (local(15, 0)..local(23, 0)).step_by(300) {
            manual.expire("", when);
            assert_eq!(manual.strength(&plan.moment(when)), 1.0);
        }
        assert_eq!(manual.lit, None);
        // Off in the afternoon leaves the evening alone.
        assert_eq!(after(&[On, Off], &plan.moment(local(15, 0))), Manual::default());
        // Off in the evening is off for the night.
        assert!(after(&[Off], &plan.moment(local(22, 0))).paused.is_some());
    }

    #[test]
    fn another_schedule_ends_what_was_switched_by_hand() {
        let mut config = NightLightConfig { mode: Mode::Always, ..NightLightConfig::default() };
        let mut manual =
            Manual { schedule: config.schedule(), ..after(&[NightLightCommand::Pause], &Plan::Always.moment(0)) };
        config.temperature = 3000;
        manual.expire(&config.schedule(), 0);
        assert!(manual.paused.is_some());
        config.mode = Mode::Schedule;
        manual.expire(&config.schedule(), 0);
        assert_eq!((manual.paused, manual.lit), (None, None));
    }

    #[test]
    fn the_state_survives_a_restart() {
        for until in [Until::new(Some(1_800_000_000), true), Until::new(None, true)] {
            let manual = Manual { schedule: "always".into(), lit: None, paused: Some(until) };
            let text = toml::to_string(&manual).expect("it can be written");
            assert_eq!(toml::from_str::<Manual>(&text), Ok(manual));
        }
        assert_eq!(toml::from_str::<Manual>(""), Ok(Manual::default()));
    }

    #[test]
    fn jumps_fade_and_the_schedule_does_not() {
        let mut light = NightLight::default();
        let start = Instant::now();
        assert_eq!(light.step(1.0, start), QUICK_STEP);
        near(light.shown, 0.0);
        light.step(1.0, start + QUICK_FADE / 2);
        near(light.shown, 0.5);
        // Paused halfway: it turns round from where it is.
        light.step(0.0, start + QUICK_FADE / 2);
        near(light.shown, 0.5);
        light.step(0.0, start + QUICK_FADE);
        near(light.shown, 0.25);
        assert_eq!(light.step(0.0, start + QUICK_FADE * 2), CHECK);
        near(light.shown, 0.0);
        // The schedule's small steps show as they are.
        assert_eq!(light.step(0.01, start + QUICK_FADE * 3), SLOW_STEP);
        near(light.shown, 0.01);
    }

    #[test]
    fn lower_temperatures_are_warmer() {
        for level in white(NEUTRAL) {
            near(level, 1.0);
        }
        let mut before = white(NEUTRAL);
        for temperature in (WARMEST..NEUTRAL).rev().step_by(50) {
            let levels = white(temperature);
            assert!((levels[0] - 1.0).abs() < 0.005, "{temperature}: {levels:?}");
            assert!(levels[1] <= before[1] + 0.001 && levels[2] <= before[2] + 0.001, "{temperature}: {levels:?}");
            assert!(levels[2] <= levels[1], "{temperature}: {levels:?}");
            before = levels;
        }
        let [_, green, blue] = white(4000);
        assert!((0.75..0.9).contains(&green) && (0.55..0.75).contains(&blue), "{green} {blue}");
        assert_eq!(tint(4000, 0.0), [1.0; 3]);
        near(tint(4000, 0.5)[2], (1.0 + blue) / 2.0);
    }

    #[test]
    fn mistakes_in_the_config_are_refused() {
        let fine = NightLightConfig::default();
        assert_eq!(fine.validate(), Ok(()));
        let both = NightLightConfig { latitude: Some(52.4), longitude: Some(4.9), ..fine.clone() };
        assert_eq!(both.validate(), Ok(()));
        for wrong in [
            NightLightConfig { temperature: 900, ..fine.clone() },
            NightLightConfig { temperature: 9000, ..fine.clone() },
            NightLightConfig { starts: "dusk".into(), ..fine.clone() },
            NightLightConfig { ends: "20:00".into(), ..fine.clone() },
            NightLightConfig { latitude: Some(52.4), ..fine.clone() },
            NightLightConfig { latitude: Some(f64::NAN), longitude: Some(0.0), ..fine.clone() },
            NightLightConfig { latitude: Some(0.0), longitude: Some(181.0), ..fine },
        ] {
            assert!(wrong.validate().is_err(), "{wrong:?}");
        }
    }
}
