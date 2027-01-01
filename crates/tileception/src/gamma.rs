//! A screen's gamma table: the tint of the night light, applied after
//! everything is drawn. What Tileception renders, and so screenshots, shared
//! screens and the colour picker, never has it.

use std::io;

use drm_ffi::drm_color_lut;
use smithay::{
    backend::drm::DrmDevice,
    reexports::{
        drm::control::{Device as _, crtc, property},
        rustix::fd::AsFd as _,
    },
};

/// Red, green and blue levels for each step from dark to bright.
#[derive(Debug, Clone, PartialEq)]
pub struct Ramp(Vec<[u16; 3]>);

impl Ramp {
    /// The ramp that changes nothing.
    pub fn identity(size: usize) -> Ramp {
        let last = size.saturating_sub(1).max(1) as f64;
        Ramp((0..size).map(|step| [(step as f64 / last * 65535.0).round() as u16; 3]).collect())
    }

    /// This ramp with each colour dimmed to its part in `factors`.
    fn scaled(&self, factors: [f64; 3]) -> Ramp {
        let scale = |level: u16, factor: f64| (f64::from(level) * factor.clamp(0.0, 1.0)).round() as u16;
        Ramp(self.0.iter().map(|levels| std::array::from_fn(|index| scale(levels[index], factors[index]))).collect())
    }

    /// Whether this is a night light's tint on an otherwise untouched
    /// screen, left by a compositor that crashed: straight lines with full
    /// red and clearly less blue. It is no ramp to go back to.
    fn left_over(&self) -> bool {
        // Drivers may round levels to 8 bits.
        const ROUNDING: f64 = 300.0;
        let Some(top) = self.0.last() else { return false };
        let last = self.0.len().saturating_sub(1).max(1) as f64;
        let straight = self.0.iter().enumerate().all(|(step, levels)| {
            (0..3)
                .all(|index| (f64::from(levels[index]) - f64::from(top[index]) * step as f64 / last).abs() <= ROUNDING)
        });
        straight && top[0] >= 65000 && top[2] <= top[1] && f64::from(top[2]) < f64::from(top[0]) * 0.93
    }

    /// Nothing but black, which a driver that never set its table reports.
    fn is_black(&self) -> bool {
        self.0.iter().all(|levels| *levels == [0; 3])
    }

    /// As the kernel's array of `drm_color_lut`.
    fn to_blob(&self) -> Vec<u8> {
        self.0.iter().flat_map(|[red, green, blue]| [*red, *green, *blue, 0]).flat_map(u16::to_ne_bytes).collect()
    }

    fn from_blob(data: &[u8]) -> Ramp {
        let (entries, _) = data.as_chunks::<{ size_of::<drm_color_lut>() }>();
        let level = |low: u8, high: u8| u16::from_ne_bytes([low, high]);
        Ramp(
            entries
                .iter()
                .map(|entry| [level(entry[0], entry[1]), level(entry[2], entry[3]), level(entry[4], entry[5])])
                .collect(),
        )
    }
}

/// How the driver takes a ramp.
#[derive(Debug)]
enum Control {
    /// The CRTC's `GAMMA_LUT` property, with the blob it was last given.
    Property { lut: property::Handle, size: usize, blob: Option<u64> },
    /// The older call, where the property is missing.
    Legacy { size: usize },
}

/// The gamma table of one screen's CRTC.
#[derive(Debug)]
pub struct Gamma {
    crtc: crtc::Handle,
    /// None when the driver has no gamma control, or refused to use it.
    control: Option<Control>,
    /// The ramp found on the screen, to go back to; none when it had none.
    original: Option<Ramp>,
    /// What each colour is dimmed to now, in 65535ths; none when unknown.
    applied: Option<[u16; 3]>,
    /// The ramp was changed, so the original has to be put back.
    changed: bool,
}

const FULL: [u16; 3] = [u16::MAX; 3];

impl Gamma {
    /// Reads what the screen has, without changing it.
    pub fn new(device: &DrmDevice, crtc: crtc::Handle) -> Gamma {
        let (control, original) = match property_control(device, crtc) {
            Some((control, original)) => (Some(control), original),
            None => match legacy_control(device, crtc) {
                Some((control, original)) => (Some(control), original),
                None => (None, None),
            },
        };
        let found_tint = original.as_ref().is_some_and(Ramp::left_over);
        let original = original.filter(|ramp| !ramp.left_over() && !ramp.is_black());
        // A tint left behind has to go even while the night light is off.
        Gamma { crtc, control, original, applied: (!found_tint).then_some(FULL), changed: found_tint }
    }

    pub fn supported(&self) -> bool {
        self.control.is_some()
    }

    /// Something else may have changed the table (another session, sleep):
    /// the next [`Gamma::apply`] writes it again.
    pub fn forget(&mut self) {
        if self.changed {
            self.applied = None;
        }
    }

    /// Dims red, green and blue to their part in `factors`, unless the
    /// screen has that already.
    pub fn apply(&mut self, device: &DrmDevice, name: &str, factors: [f64; 3]) {
        let wanted = factors.map(|factor| (factor.clamp(0.0, 1.0) * 65535.0).round() as u16);
        if self.applied == Some(wanted) {
            return;
        }
        while let Some(control) = &mut self.control {
            let result = control.set(device, self.crtc, self.original.as_ref(), (wanted != FULL).then_some(factors));
            let error = match result {
                Ok(()) => {
                    self.applied = Some(wanted);
                    self.changed = wanted != FULL;
                    return;
                }
                Err(error) => error,
            };
            if matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ResourceBusy | io::ErrorKind::Interrupted
            ) {
                // The next check tries again.
                tracing::debug!("{name}: could not set the gamma table now: {error}");
                return;
            }
            let older = match control {
                Control::Property { .. } => legacy_control(device, self.crtc).map(|(control, _)| control),
                Control::Legacy { .. } => None,
            };
            if older.is_none() {
                tracing::warn!("{name}: no night light, the driver refuses a gamma table: {error}");
            }
            self.control = older;
        }
    }

    /// Puts back the ramp the screen had.
    pub fn restore(&mut self, device: &DrmDevice, name: &str) {
        if self.changed {
            self.apply(device, name, [1.0; 3]);
        }
    }
}

impl Control {
    /// Sets the original ramp, dimmed by `factors`, or the original itself.
    fn set(
        &mut self,
        device: &DrmDevice,
        crtc: crtc::Handle,
        original: Option<&Ramp>,
        factors: Option<[f64; 3]>,
    ) -> io::Result<()> {
        let ramp = |size: usize| {
            let base = original.filter(|ramp| ramp.0.len() == size).cloned().unwrap_or_else(|| Ramp::identity(size));
            factors.map_or(base.clone(), |factors| base.scaled(factors))
        };
        match self {
            Control::Property { lut, size, blob } => {
                let fresh = if factors.is_none() && original.is_none() {
                    None
                } else {
                    let created = drm_ffi::mode::create_property_blob(device.as_fd(), &mut ramp(*size).to_blob())?;
                    Some(u64::from(created.blob_id))
                };
                if let Err(error) = device.set_property(crtc, *lut, fresh.unwrap_or(0)) {
                    if let Some(fresh) = fresh {
                        let _ = device.destroy_property_blob(fresh);
                    }
                    return Err(error);
                }
                if let Some(old) = std::mem::replace(blob, fresh) {
                    let _ = device.destroy_property_blob(old);
                }
                Ok(())
            }
            Control::Legacy { size } => {
                let ramp = ramp(*size);
                let channel = |index: usize| ramp.0.iter().map(|levels| levels[index]).collect::<Vec<_>>();
                device.set_gamma(crtc, &channel(0), &channel(1), &channel(2))
            }
        }
    }
}

/// The `GAMMA_LUT` property and the ramp it holds.
fn property_control(device: &DrmDevice, crtc: crtc::Handle) -> Option<(Control, Option<Ramp>)> {
    let properties = device.get_properties(crtc).ok()?;
    let (mut lut, mut size) = (None, 0);
    for (handle, value) in properties.iter() {
        let Ok(info) = device.get_property(*handle) else { continue };
        match info.name().to_bytes() {
            b"GAMMA_LUT" => lut = Some((*handle, *value)),
            b"GAMMA_LUT_SIZE" => size = usize::try_from(*value).ok()?,
            _ => {}
        }
    }
    let (lut, value) = lut.filter(|_| size > 1)?;
    let original = (value != 0)
        .then(|| device.get_property_blob(value).ok())
        .flatten()
        .map(|data| Ramp::from_blob(&data))
        .filter(|ramp| ramp.0.len() == size);
    Some((Control::Property { lut, size, blob: None }, original))
}

/// The older gamma call and the ramp it reports.
fn legacy_control(device: &DrmDevice, crtc: crtc::Handle) -> Option<(Control, Option<Ramp>)> {
    let size = device.get_crtc(crtc).ok()?.gamma_length() as usize;
    if size < 2 {
        return None;
    }
    let (mut red, mut green, mut blue) = (vec![0; size], vec![0; size], vec![0; size]);
    let original = device
        .get_gamma(crtc, &mut red, &mut green, &mut blue)
        .ok()
        .map(|()| Ramp(red.into_iter().zip(green).zip(blue).map(|((red, green), blue)| [red, green, blue]).collect()));
    Some((Control::Legacy { size }, original))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramps_keep_their_shape() {
        let identity = Ramp::identity(256);
        assert_eq!((identity.0[0], identity.0[255]), ([0; 3], [65535; 3]));
        let warm = identity.scaled([1.0, 0.8, 0.5]);
        assert_eq!(warm.0[255], [65535, 52428, 32768]);
        assert!(warm.0.windows(2).all(|pair| (0..3).all(|index| pair[0][index] <= pair[1][index])));
        // A calibrated screen keeps its own curve under the tint.
        let curve = Ramp(vec![[0; 3], [10_000, 12_000, 14_000], [60_000; 3]]);
        assert_eq!(curve.scaled([1.0, 0.5, 0.0]).0[1], [10_000, 6_000, 0]);
        assert_eq!(identity.scaled([1.0; 3]), identity);
    }

    #[test]
    fn a_blob_is_the_kernels_layout() {
        let ramp = Ramp(vec![[1, 2, 3], [4, 5, 6]]);
        let blob = ramp.to_blob();
        assert_eq!(blob.len(), 2 * size_of::<drm_color_lut>());
        assert_eq!(Ramp::from_blob(&blob), ramp);
    }

    #[test]
    fn only_a_left_over_tint_is_thrown_away() {
        let identity = Ramp::identity(1024);
        assert!(identity.scaled([1.0, 0.8, 0.6]).left_over());
        assert!(!identity.left_over());
        let calibrated =
            Ramp((0..256_u32).map(|step| [(step * step) as u16, step as u16 * 200, step as u16 * 180]).collect());
        assert!(!calibrated.left_over());
        assert!(!Ramp(Vec::new()).left_over());
    }
}
