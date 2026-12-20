//! Output scaling: how many physical pixels one logical pixel takes.
//!
//! Everything in Tileception (the layout, the pointer, window sizes, the
//! interface) is in logical pixels. Clients are told the scale through
//! wl_surface's preferred buffer scale and wp-fractional-scale, and draw
//! sharp buffers for it; the compositor converts to physical pixels only
//! where it makes render elements, and rasterises its own text and icons at
//! the physical size. Xwayland clients draw at scale 1 and are enlarged.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};
use smithay::{
    backend::renderer::utils::RendererSurfaceStateUserData,
    delegate_fractional_scale, delegate_viewporter,
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::Transform,
    wayland::{
        compositor::{SurfaceData, TraversalAction, send_surface_state, with_states, with_surface_tree_downward},
        fractional_scale::{FractionalScaleHandler, with_fractional_scale},
    },
};

use crate::Tileception;

/// One screen's settings, under `[outputs."<connector>"]` or
/// `[outputs."<monitor identity>"]`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    pub enabled: bool,
    pub transform: TransformSetting,
    pub mode: ModeSetting,
    pub scale: ScaleSetting,
    /// Top-left corner in global logical pixels. Unset: automatic horizontal row.
    pub position: Option<[i32; 2]>,
    /// Side-by-side areas, each with its own tree and camera.
    pub split: Option<SplitSetting>,
    /// Shows this other screen instead of a desktop of its own, scaled to
    /// fit. Ignored while that screen is disabled or not connected.
    pub mirror: Option<String>,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            transform: Default::default(),
            mode: Default::default(),
            scale: Default::default(),
            position: None,
            split: None,
            mirror: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
pub enum TransformSetting {
    #[default]
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "90")]
    Rotate90,
    #[serde(rename = "180")]
    Rotate180,
    #[serde(rename = "270")]
    Rotate270,
    #[serde(rename = "flipped")]
    Flipped,
    #[serde(rename = "flipped-90")]
    Flipped90,
    #[serde(rename = "flipped-180")]
    Flipped180,
    #[serde(rename = "flipped-270")]
    Flipped270,
}

impl From<TransformSetting> for Transform {
    fn from(value: TransformSetting) -> Self {
        match value {
            TransformSetting::Normal => Self::Normal,
            TransformSetting::Rotate90 => Self::_90,
            TransformSetting::Rotate180 => Self::_180,
            TransformSetting::Rotate270 => Self::_270,
            TransformSetting::Flipped => Self::Flipped,
            TransformSetting::Flipped90 => Self::Flipped90,
            TransformSetting::Flipped180 => Self::Flipped180,
            TransformSetting::Flipped270 => Self::Flipped270,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct ModeSetting(pub String);

impl Default for ModeSetting {
    fn default() -> Self {
        Self("preferred".into())
    }
}

impl ModeSetting {
    /// Refresh is stored in millihertz, matching Wayland and DRM modes.
    pub fn parse(&self) -> Result<Option<smithay::output::Mode>, String> {
        if self.0 == "preferred" {
            return Ok(None);
        }
        let invalid = || format!("invalid output mode {:?}; expected preferred or WIDTHxHEIGHT@HZ", self.0);
        let (size, refresh) = self.0.split_once('@').ok_or_else(invalid)?;
        let (width, height) = size.split_once('x').ok_or_else(invalid)?;
        let width: i32 = width.parse().map_err(|_| invalid())?;
        let height: i32 = height.parse().map_err(|_| invalid())?;
        let refresh: f64 = refresh.parse().map_err(|_| invalid())?;
        if !(1..=16384).contains(&width)
            || !(1..=16384).contains(&height)
            || !refresh.is_finite()
            || refresh <= 0.0
            || refresh * 1000.0 > f64::from(i32::MAX)
            || (refresh * 1000.0).round() < 1.0
        {
            return Err(invalid());
        }
        Ok(Some(smithay::output::Mode { size: (width, height).into(), refresh: (refresh * 1000.0).round() as i32 }))
    }
}

/// A number of equal areas, or their relative widths.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SplitSetting {
    Count(u32),
    Widths(Vec<f64>),
}

/// The most areas one screen can be split into.
pub const MAX_AREAS: usize = 8;

impl SplitSetting {
    /// Each area's share of the width, left to right, adding up to 1.
    pub fn shares(&self) -> Vec<f64> {
        let widths = match self {
            Self::Count(count) => vec![1.0; (*count as usize).clamp(1, MAX_AREAS)],
            Self::Widths(widths) => widths.iter().copied().filter(|width| width.is_finite() && *width > 0.0).collect(),
        };
        let total: f64 = widths.iter().sum();
        if widths.is_empty() || total <= 0.0 {
            return vec![1.0];
        }
        widths.into_iter().take(MAX_AREAS).map(|width| width / total).collect()
    }
}

/// "auto", or a fixed scale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ScaleSetting {
    #[default]
    #[serde(deserialize_with = "auto")]
    Auto,
    Fixed(f64),
}

impl Serialize for ScaleSetting {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Auto => serializer.serialize_str("auto"),
            Self::Fixed(scale) => serializer.serialize_f64(*scale),
        }
    }
}

fn auto<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
    let word = String::deserialize(deserializer)?;
    if word == "auto" {
        Ok(())
    } else {
        Err(serde::de::Error::custom(format!("expected \"auto\" or a number, not {word:?}")))
    }
}

/// The smallest and largest scale accepted.
const MIN_SCALE: f64 = 0.5;
const MAX_SCALE: f64 = 4.0;

/// Checks `[outputs]`: scales must be numbers in range, splits sensible.
pub fn validate(outputs: &BTreeMap<String, OutputConfig>) -> Result<(), String> {
    for (name, output) in outputs {
        output.mode.parse().map_err(|error| format!("[outputs.{name:?}] {error}"))?;
        match &output.split {
            Some(SplitSetting::Count(count)) if !(1..=MAX_AREAS as u32).contains(count) => {
                return Err(format!("[outputs.{name:?}] split must be from 1 to {MAX_AREAS}, not {count}"));
            }
            Some(SplitSetting::Widths(widths))
                if widths.is_empty()
                    || widths.len() > MAX_AREAS
                    || widths.iter().any(|width| !width.is_finite() || *width <= 0.0) =>
            {
                return Err(format!(
                    "[outputs.{name:?}] split widths must be 1 to {MAX_AREAS} numbers above 0, not {widths:?}"
                ));
            }
            _ => {}
        }
        if output.split.is_some() && name == "*" {
            return Err("[outputs.\"*\"] cannot split; name the screen to split".into());
        }
        if let ScaleSetting::Fixed(scale) = output.scale
            && !(MIN_SCALE..=MAX_SCALE).contains(&scale)
        {
            return Err(format!("[outputs.{name:?}] scale must be from {MIN_SCALE} to {MAX_SCALE}, not {scale}"));
        }
        if let Some(source) = &output.mirror {
            if name == "*" {
                return Err("[outputs.\"*\"] cannot mirror; name the screen that shows the other".into());
            }
            if source.trim().is_empty() || source == "*" {
                return Err(format!("[outputs.{name:?}] mirror must name another screen, not {source:?}"));
            }
            if source == name {
                return Err(format!("[outputs.{name:?}] cannot mirror itself"));
            }
            if outputs.get(source).is_some_and(|other| other.mirror.is_some()) {
                return Err(format!(
                    "[outputs.{name:?}] mirrors {source:?}, which mirrors another screen itself; mirror that one instead"
                ));
            }
        }
    }
    Ok(())
}

/// Returns the most specific `[outputs]` key present for an output: monitor
/// identity first, then connector. Entries do not merge; `"*"` is only used
/// when neither exists (see [`entry`]).
pub fn own_key<'a>(has: impl Fn(&str) -> bool, connector: &'a str, identity: Option<&'a str>) -> Option<&'a str> {
    identity.filter(|key| has(key)).or_else(|| has(connector).then_some(connector))
}

/// Returns an output's explicit `[outputs]` entry (monitor identity, then connector).
pub fn own_entry<'a>(
    outputs: &'a BTreeMap<String, OutputConfig>,
    connector: &str,
    identity: Option<&str>,
) -> Option<&'a OutputConfig> {
    own_key(|key| outputs.contains_key(key), connector, identity).and_then(|key| outputs.get(key))
}

/// Returns the effective `[outputs]` entry for an output (own entry, else `"*"`).
pub fn entry<'a>(
    outputs: &'a BTreeMap<String, OutputConfig>,
    connector: &str,
    identity: Option<&str>,
) -> Option<&'a OutputConfig> {
    own_entry(outputs, connector, identity).or_else(|| outputs.get("*"))
}

/// Returns `identity` only if no other connected output has the same one;
/// identical monitors without serial numbers fall back to connector matching.
pub fn unique_identity(identity: Option<&str>, others: impl IntoIterator<Item = Option<String>>) -> Option<&str> {
    let identity = identity?;
    others.into_iter().all(|other| other.as_deref() != Some(identity)).then_some(identity)
}

/// Returns whether a config reference (e.g. `mirror`) matches `connector` or `identity`.
pub fn names(reference: &str, connector: &str, identity: Option<&str>) -> bool {
    reference == connector || identity == Some(reference)
}

/// A scale the fractional-scale protocol can say exactly (it counts in
/// 120ths), within range.
pub fn tidy(scale: f64) -> f64 {
    ((scale.clamp(MIN_SCALE, MAX_SCALE) * 120.0).round() / 120.0).clamp(MIN_SCALE, MAX_SCALE)
}

/// A scale for a screen of `size_mm` showing `mode` pixels: about 135 pixels
/// per inch on laptop-sized panels and 110 on monitors (read from further
/// away), in steps of a quarter, from 1 to 3, keeping at least 1024x640
/// logical pixels. It rounds down unless the next step is close, so common
/// 1080p laptops stay at 1. Screens that report no size, or a size that is only an
/// aspect ratio (projectors, some TVs), get 1.
pub fn guess(size_mm: (i32, i32), mode: (i32, i32)) -> f64 {
    let (wmm, hmm) = (f64::from(size_mm.0), f64::from(size_mm.1));
    let (width, height) = (f64::from(mode.0), f64::from(mode.1));
    if wmm <= 0.0 || hmm <= 0.0 || width <= 0.0 || height <= 0.0 {
        return 1.0;
    }
    let inches = wmm.hypot(hmm) / 25.4;
    // 16x9 or 160x90: an aspect ratio, not a size. Under 8 inches is not a
    // screen anyone runs a desktop on.
    if !(8.0..=120.0).contains(&inches) {
        return 1.0;
    }
    let dpi = width.hypot(height) / inches;
    let target = if inches < 20.0 { 135.0 } else { 110.0 };
    let mut scale = ((dpi / target) * 4.0 + 0.3).floor() / 4.0;
    scale = scale.clamp(1.0, 3.0);
    while scale > 1.0 && (width / scale < 1024.0 || height / scale < 640.0) {
        scale -= 0.25;
    }
    scale
}

impl Tileception {
    /// Target scale for `output`, in priority order: `TILECEPTION_SCALE`,
    /// its `[outputs]` entry (monitor or connector), `[outputs."*"]`, or a DPI guess.
    pub fn wanted_scale(&self, output: &Output) -> f64 {
        // A browser's page knows its own, unless its screen has an entry.
        if let Some(scale) = self.handoff.screens.scale_of(output) {
            let setting = self.output_entry(&self.config.file.outputs, output).map(|entry| entry.scale);
            return match setting {
                Some(ScaleSetting::Fixed(fixed)) => tidy(fixed),
                _ => scale,
            };
        }
        if let Some(scale) = std::env::var("TILECEPTION_SCALE").ok().and_then(|value| value.trim().parse::<f64>().ok())
        {
            return tidy(scale);
        }
        let setting =
            self.output_setting(&self.config.file.outputs, output).map(|output| output.scale).unwrap_or_default();
        match setting {
            ScaleSetting::Fixed(scale) => tidy(scale),
            ScaleSetting::Auto => {
                let size = output.physical_properties().size;
                let mode = output.current_mode().map(|mode| mode.size).unwrap_or_default();
                guess((size.w, size.h), (mode.w, mode.h))
            }
        }
    }

    /// Gives the output its scale and lays everything out again at the new
    /// logical size. Call after lighting an output, resizing it and
    /// reloading the config.
    pub fn apply_output_scale(&mut self) {
        let Some(output) = self.output.clone() else {
            self.apply_layout();
            return;
        };
        let scale = self.wanted_scale(&output);
        if output.current_scale().fractional_scale() != scale {
            let wl_scale = if scale.fract() == 0.0 {
                smithay::output::Scale::Integer(scale as i32)
            } else {
                smithay::output::Scale::Fractional(scale)
            };
            output.change_current_state(None, None, Some(wl_scale), None);
        }
        let changed = self.scale != scale;
        self.scale = scale;
        if changed {
            tracing::info!("{} at scale {scale}", output.name());
            self.text.borrow_mut().set_scale(scale as f32);
            self.glyphs.set_scale(scale);
            self.launcher.icons.set_scale(scale);
        }
        let screen = self.output_rect();
        // Laid out once, below, in the room the bars leave.
        self.place_areas(screen, false);
        self.pointer.x = self.pointer.x.clamp(screen.x, screen.right() - 1.0);
        self.pointer.y = self.pointer.y.clamp(screen.y, screen.bottom() - 1.0);
        self.update_usable_area();
        self.resize_lock_surface();
        self.lay_out_areas();
        if changed {
            self.send_scale_everywhere();
        }
        // Linked machines learn how much of their edge is left.
        self.share_edges();
        self.schedule_render();
    }

    /// The output's size in physical pixels.
    pub fn output_pixels(&self) -> (i32, i32) {
        let size = self
            .output
            .as_ref()
            .and_then(|output| output.current_mode().map(|mode| output.current_transform().transform_size(mode.size)))
            .unwrap_or_default();
        if size.w > 0 && size.h > 0 {
            (size.w, size.h)
        } else {
            let rect = self.world.screen();
            ((rect.w * self.scale).round() as i32, (rect.h * self.scale).round() as i32)
        }
    }

    /// Tells a surface and its subsurfaces about the output and its scale.
    pub fn send_scale(&self, surface: &WlSurface) {
        let output = self.output.clone();
        let scale = self.scale;
        with_surface_tree_downward(
            surface,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, states, _| {
                // The surface's states are locked here, so `has_buffer`
                // (which locks them again) would deadlock.
                if let Some(output) = &output
                    && buffered(states)
                {
                    output.enter(surface);
                }
                send_scale_state(surface, states, scale);
            },
            |_, _, _| true,
        );
    }

    /// Every window, popup, layer and lock surface, after the scale changed.
    fn send_scale_everywhere(&self) {
        let mut roots: Vec<WlSurface> = Vec::new();
        for (window_id, window) in &self.windows {
            if self.output_for_window(*window_id) != self.output {
                continue;
            }
            if let Some(toplevel) = window.toplevel() {
                roots.push(toplevel.wl_surface().clone());
                roots.extend(
                    smithay::desktop::PopupManager::popups_for_surface(toplevel.wl_surface())
                        .map(|(popup, _)| popup.wl_surface().clone()),
                );
            } else if let Some(surface) = window.x11_surface().and_then(|x11| x11.wl_surface()) {
                roots.push(surface);
            }
        }
        if let Some(output) = &self.output {
            let map = smithay::desktop::layer_map_for_output(output);
            roots.extend(map.layers().map(|layer| layer.wl_surface().clone()));
        }
        roots.extend(self.lock_surface().cloned());
        for surface in roots {
            self.send_scale(&surface);
        }
    }
}

/// Whether a surface has drawn something, so it may be told it is on the
/// output.
pub fn has_buffer(surface: &WlSurface) -> bool {
    with_states(surface, buffered)
}

/// `has_buffer`, given the surface's states.
fn buffered(states: &SurfaceData) -> bool {
    states
        .data_map
        .get::<RendererSurfaceStateUserData>()
        .is_some_and(|state| state.lock().is_ok_and(|state| state.buffer().is_some()))
}

/// The preferred buffer scale (rounded up, for clients without fractional
/// scaling) and the fractional scale.
pub fn send_scale_state(surface: &WlSurface, states: &SurfaceData, scale: f64) {
    send_surface_state(surface, states, scale.ceil() as i32, Transform::Normal);
    with_fractional_scale(states, |fractional| fractional.set_preferred_scale(scale));
}

impl FractionalScaleHandler for Tileception {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = self.scale;
        with_states(&surface, |states| send_scale_state(&surface, states, scale));
    }
}

delegate_fractional_scale!(Tileception);
delegate_viewporter!(Tileception);

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn splits_parse_and_check() {
        let parse = |text: &str| -> Result<(), String> {
            let outputs: std::collections::BTreeMap<String, OutputConfig> =
                toml::from_str(text).map_err(|err| err.to_string())?;
            validate(&outputs)
        };
        let shares = |text: &str| {
            let outputs: std::collections::BTreeMap<String, OutputConfig> = toml::from_str(text).unwrap();
            outputs["DP-2"].split.as_ref().unwrap().shares()
        };
        assert_eq!(shares("[DP-2]\nsplit = 2"), vec![0.5, 0.5]);
        assert_eq!(shares("[DP-2]\nsplit = [3, 1]"), vec![0.75, 0.25]);
        assert_eq!(shares("[DP-2]\nsplit = [0.6, 0.4]"), vec![0.6, 0.4]);
        assert!(parse("[DP-2]\nsplit = 0").is_err());
        assert!(parse("[DP-2]\nsplit = 9").is_err());
        assert!(parse("[DP-2]\nsplit = [0.5, 0]").is_err());
        assert!(parse("[DP-2]\nsplit = []").is_err());
        assert!(parse("[\"*\"]\nsplit = 2").is_err());
        assert!(parse("[DP-2]\nsplit = 1").is_ok());
    }

    #[test]
    fn mirrors_name_another_screen_that_mirrors_nothing() {
        let parse = |text: &str| -> Result<(), String> {
            let outputs: std::collections::BTreeMap<String, OutputConfig> =
                toml::from_str(text).map_err(|err| err.to_string())?;
            validate(&outputs)
        };
        assert!(parse("[HDMI-A-1]\nmirror = \"eDP-1\"").is_ok());
        // The source may be absent or disabled: the screen is then a desktop.
        assert!(parse("[HDMI-A-1]\nmirror = \"eDP-1\"\n[eDP-1]\nenabled = false").is_ok());
        assert!(parse("[HDMI-A-1]\nmirror = \"HDMI-A-1\"").is_err());
        assert!(parse("[HDMI-A-1]\nmirror = \"*\"").is_err());
        assert!(parse("[HDMI-A-1]\nmirror = \"\"").is_err());
        assert!(parse("[\"*\"]\nmirror = \"eDP-1\"").is_err());
        assert!(parse("[HDMI-A-1]\nmirror = \"DP-1\"\n[DP-1]\nmirror = \"eDP-1\"").is_err());
        assert!(parse("[HDMI-A-1]\nmirror = \"DP-1\"\n[DP-1]\nmirror = \"HDMI-A-1\"").is_err());
        assert!(parse("[HDMI-A-1]\nmirror = 3").is_err());
    }

    #[test]
    fn monitor_entries_win_over_connectors_and_wildcards() {
        let outputs: BTreeMap<String, OutputConfig> = toml::from_str(
            "[\"*\"]\nscale = 1.25\n\
             [DP-1]\nscale = 1.5\n\
             [\"DEL DELL U2720Q 8XYZ123\"]\nscale = 2\nposition = [0, 0]\n",
        )
        .unwrap();
        let scale =
            |connector: &str, identity: Option<&str>| entry(&outputs, connector, identity).map(|entry| entry.scale);
        let dell = Some("DEL DELL U2720Q 8XYZ123");
        // The monitor's entry wins, on its usual port or another.
        assert_eq!(scale("DP-1", dell), Some(ScaleSetting::Fixed(2.0)));
        assert_eq!(scale("HDMI-A-1", dell), Some(ScaleSetting::Fixed(2.0)));
        // Another monitor on the same port gets the port's settings.
        assert_eq!(scale("DP-1", Some("GSM LG HDR 4K 0x0001")), Some(ScaleSetting::Fixed(1.5)));
        // Output without an EDID uses the connector entry.
        assert_eq!(scale("DP-1", None), Some(ScaleSetting::Fixed(1.5)));
        // Neither monitor nor connector matches: falls back to "*".
        assert_eq!(scale("DP-2", Some("GSM LG HDR 4K")), Some(ScaleSetting::Fixed(1.25)));
        assert_eq!(scale("DP-2", None), Some(ScaleSetting::Fixed(1.25)));
        // Entries do not merge with connector or wildcard entries.
        let own = own_entry(&outputs, "DP-1", dell).unwrap();
        assert_eq!(own.position, Some([0, 0]));
        assert_eq!(own_entry(&outputs, "DP-2", None), None);
        assert_eq!(own_key(|key| outputs.contains_key(key), "DP-1", dell), dell);
        assert_eq!(own_key(|key| outputs.contains_key(key), "DP-1", Some("GSM LG HDR 4K")), Some("DP-1"));
        assert_eq!(own_key(|key| outputs.contains_key(key), "DP-3", None), None);
    }

    #[test]
    fn monitor_keys_that_look_like_connectors() {
        let outputs: BTreeMap<String, OutputConfig> =
            toml::from_str("[DP-1]\nscale = 1.5\n[DP-2]\nscale = 2\n").unwrap();
        // The identity is checked first, whatever it looks like.
        assert_eq!(own_entry(&outputs, "DP-2", Some("DP-1")).map(|entry| entry.scale), Some(ScaleSetting::Fixed(1.5)));
        assert_eq!(own_entry(&outputs, "DP-1", Some("DP-1")).map(|entry| entry.scale), Some(ScaleSetting::Fixed(1.5)));
        assert!(names("DP-1", "DP-2", Some("DP-1")));
    }

    #[test]
    fn identical_monitors_fall_back_to_connectors() {
        let lone = unique_identity(Some("GSM LG HDR 4K"), [None, Some("DEL DELL U2720Q 8XYZ123".to_string())]);
        assert_eq!(lone, Some("GSM LG HDR 4K"));
        // Two of the same monitor without serial numbers.
        let twin = unique_identity(Some("GSM LG HDR 4K"), [Some("GSM LG HDR 4K".to_string())]);
        assert_eq!(twin, None);
        assert_eq!(unique_identity(None, []), None);
        let outputs: BTreeMap<String, OutputConfig> =
            toml::from_str("[DP-1]\nscale = 1.5\n[\"GSM LG HDR 4K\"]\nscale = 2\n").unwrap();
        assert_eq!(entry(&outputs, "DP-1", twin).map(|entry| entry.scale), Some(ScaleSetting::Fixed(1.5)));
        assert_eq!(entry(&outputs, "DP-2", twin), None);
    }

    #[test]
    fn mirrors_may_name_a_monitor() {
        assert!(names("eDP-1", "eDP-1", Some("BOE 0x0BCA")));
        assert!(names("BOE 0x0BCA", "eDP-1", Some("BOE 0x0BCA")));
        assert!(!names("BOE 0x0BCA", "eDP-1", None));
        assert!(!names("DP-1", "eDP-1", Some("BOE 0x0BCA")));
        let parse = |text: &str| -> Result<(), String> {
            let outputs: BTreeMap<String, OutputConfig> = toml::from_str(text).map_err(|err| err.to_string())?;
            validate(&outputs)
        };
        assert!(parse("[HDMI-A-1]\nmirror = \"BOE 0x0BCA\"").is_ok());
        assert!(parse("[\"DEL DELL U2720Q 8XYZ123\"]\nmirror = \"eDP-1\"\nsplit = 2").is_ok());
        assert!(parse("[\"DEL DELL U2720Q 8XYZ123\"]\nmirror = \"DEL DELL U2720Q 8XYZ123\"").is_err());
    }

    #[test]
    fn guesses_from_size_and_resolution() {
        // 14" and 15.6" 1080p laptops and a 24" 1080p monitor: 1.
        assert_eq!(guess((310, 174), (1920, 1080)), 1.0);
        assert_eq!(guess((344, 194), (1920, 1080)), 1.0);
        assert_eq!(guess((531, 299), (1920, 1080)), 1.0);
        // A 15.6" 4K laptop: about 282 dpi.
        assert_eq!(guess((344, 194), (3840, 2160)), 2.0);
        // A 13.3" 2560x1600 laptop: about 227 dpi.
        assert_eq!(guess((286, 179), (2560, 1600)), 1.75);
        // A 27" 4K monitor: about 163 dpi.
        assert_eq!(guess((597, 336), (3840, 2160)), 1.5);
        // A 14" 2880x1800 panel.
        assert_eq!(guess((302, 189), (2880, 1800)), 1.75);
        // No size, or only an aspect ratio.
        assert_eq!(guess((0, 0), (3840, 2160)), 1.0);
        assert_eq!(guess((16, 9), (3840, 2160)), 1.0);
        assert_eq!(guess((160, 90), (3840, 2160)), 1.0);
        // Never so large that less than 1024x640 is left.
        assert_eq!(guess((120, 75), (1280, 800)), 1.0);
    }

    #[test]
    fn scales_are_tidied() {
        assert_eq!(tidy(1.5), 1.5);
        assert_eq!(tidy(1.333), 160.0 / 120.0);
        assert_eq!(tidy(9.0), MAX_SCALE);
        assert_eq!(tidy(0.1), MIN_SCALE);
    }

    #[test]
    fn config_takes_auto_or_a_number() {
        let parse = |text: &str| toml::from_str::<OutputConfig>(text).map(|output| output.scale);
        assert_eq!(parse("scale = \"auto\"").unwrap(), ScaleSetting::Auto);
        assert_eq!(parse("scale = 1.5").unwrap(), ScaleSetting::Fixed(1.5));
        assert_eq!(parse("scale = 2").unwrap(), ScaleSetting::Fixed(2.0));
        assert!(parse("scale = \"big\"").is_err());
        assert_eq!(parse("").unwrap(), ScaleSetting::Auto);
    }
}
