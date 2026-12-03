//! Which monitor a screen is: make, model and serial number from its EDID,
//! so `[outputs]` can follow a monitor from port to port and tell two
//! monitors on the same port apart.
//!
//! The fields follow libdisplay-info, which sway and niri also read, except
//! that the make stays the three-letter manufacturer code (`DEL`, `GSM`,
//! `BOE`): naming the company needs a registry Tileception does not carry,
//! and a code never changes when such a registry is updated.

use smithay::output::Output;

/// What a monitor's EDID says it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The three-letter manufacturer code.
    pub make: String,
    /// The monitor's name, or its product code as `0x1234`.
    pub model: String,
    /// The serial number text, or the numeric serial as `0x0000ABCD`. None
    /// when the EDID has neither: identical monitors then look the same.
    pub serial: Option<String>,
}

impl Identity {
    /// The `[outputs]` key for this monitor: make, model and serial, each
    /// present one separated by a space, as `tileception msg outputs` shows it.
    pub fn key(&self) -> String {
        [Some(self.make.as_str()), Some(self.model.as_str()), self.serial.as_deref()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Reads an EDID's base block. None when it is not one.
    pub fn parse(edid: &[u8]) -> Option<Self> {
        const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
        if edid.len() < 128 || edid.get(..8)? != HEADER {
            return None;
        }
        let vendor = u16::from_be_bytes([edid[8], edid[9]]);
        let make: String = [10u16, 5, 0]
            .into_iter()
            .map(|shift| {
                let letter = (vendor >> shift) & 0x1f;
                (1..=26).contains(&letter).then(|| char::from(b'A' + letter as u8 - 1))
            })
            .collect::<Option<_>>()?;
        let product = u16::from_le_bytes([edid[10], edid[11]]);
        let number = u32::from_le_bytes([edid[12], edid[13], edid[14], edid[15]]);
        let mut name = None;
        let mut serial = None;
        for block in edid[54..126].as_chunks::<18>().0 {
            // Display descriptors start with three zero bytes, then a tag.
            if block[..3] != [0, 0, 0] {
                continue;
            }
            match block[3] {
                0xfc => name = descriptor_text(&block[5..]),
                0xff => serial = descriptor_text(&block[5..]),
                _ => {}
            }
        }
        Some(Self {
            make,
            model: name.unwrap_or_else(|| format!("0x{product:04X}")),
            serial: serial.or_else(|| (number != 0).then(|| format!("0x{number:08X}"))),
        })
    }

    /// For a headless screen: `MAKE/MODEL/SERIAL`, the serial optional.
    pub fn from_fields(text: &str) -> Option<Self> {
        let mut fields = text.split('/').map(str::trim);
        let make = fields.next().filter(|make| !make.is_empty())?.to_string();
        let model = fields.next().filter(|model| !model.is_empty())?.to_string();
        let serial = fields.next().filter(|serial| !serial.is_empty()).map(str::to_string);
        Some(Self { make, model, serial })
    }
}

/// A descriptor's 13 bytes of text: up to a newline, without the padding.
fn descriptor_text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|byte| *byte == b'\n').unwrap_or(bytes.len());
    let text: String =
        bytes[..end].iter().map(|byte| if byte.is_ascii_graphic() { char::from(*byte) } else { ' ' }).collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// Kept with each screen's `Output`.
struct MonitorKey(String);

/// Notes which monitor a screen is, before it is connected.
pub fn remember(output: &Output, identity: Option<&Identity>) {
    if let Some(identity) = identity {
        let key = identity.key();
        output.user_data().insert_if_missing_threadsafe(|| MonitorKey(key));
    }
}

/// The monitor identity of a screen, when its EDID gave one.
pub fn identity(output: &Output) -> Option<String> {
    output.user_data().get::<MonitorKey>().map(|key| key.0.clone())
}

/// Reads a connector's EDID property.
pub fn for_connector(
    device: &impl smithay::reexports::drm::control::Device,
    connector: smithay::reexports::drm::control::connector::Handle,
) -> Option<Identity> {
    let properties = device.get_properties(connector).ok()?;
    let (info, value) = properties
        .into_iter()
        .filter_map(|(handle, value)| Some((device.get_property(handle).ok()?, value)))
        .find(|(info, _)| info.name().to_str() == Ok("EDID"))?;
    let blob = info.value_type().convert_value(value).as_blob()?;
    let data = device.get_property_blob(blob).ok()?;
    Identity::parse(&data)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    /// A base block with the given manufacturer, product, numeric serial and
    /// descriptors.
    fn edid(make: &str, product: u16, number: u32, descriptors: &[(u8, &str)]) -> Vec<u8> {
        let mut bytes = vec![0u8; 128];
        bytes[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        let letters: Vec<u16> = make.bytes().map(|byte| u16::from(byte - b'A' + 1)).collect();
        let vendor = letters[0] << 10 | letters[1] << 5 | letters[2];
        bytes[8..10].copy_from_slice(&vendor.to_be_bytes());
        bytes[10..12].copy_from_slice(&product.to_le_bytes());
        bytes[12..16].copy_from_slice(&number.to_le_bytes());
        // The first descriptor is normally the preferred timing.
        bytes[54] = 0x01;
        for (slot, (tag, text)) in descriptors.iter().enumerate() {
            let start = 72 + slot * 18;
            bytes[start + 3] = *tag;
            let mut field = [b' '; 13];
            field[..text.len()].copy_from_slice(text.as_bytes());
            if text.len() < 13 {
                field[text.len()] = b'\n';
            }
            bytes[start + 5..start + 18].copy_from_slice(&field);
        }
        bytes
    }

    #[test]
    fn reads_make_model_and_serial() {
        let identity =
            Identity::parse(&edid("DEL", 0x41a8, 0x3141_5926, &[(0xfc, "DELL U2720Q"), (0xff, "8XYZ123")])).unwrap();
        assert_eq!(identity.make, "DEL");
        assert_eq!(identity.model, "DELL U2720Q");
        assert_eq!(identity.serial.as_deref(), Some("8XYZ123"));
        assert_eq!(identity.key(), "DEL DELL U2720Q 8XYZ123");
    }

    #[test]
    fn falls_back_to_numbers() {
        // A laptop panel: no name, no serial text, a numeric serial.
        let panel = Identity::parse(&edid("BOE", 0x0bca, 0xabcd, &[])).unwrap();
        assert_eq!(panel.key(), "BOE 0x0BCA 0x0000ABCD");
        // Nothing to tell identical monitors apart.
        let plain = Identity::parse(&edid("GSM", 0x5b09, 0, &[(0xfc, "LG HDR 4K")])).unwrap();
        assert_eq!(plain.serial, None);
        assert_eq!(plain.key(), "GSM LG HDR 4K");
    }

    #[test]
    fn rejects_what_is_not_an_edid() {
        assert_eq!(Identity::parse(&[0; 128]), None);
        assert_eq!(Identity::parse(&edid("DEL", 1, 1, &[])[..100]), None);
    }

    #[test]
    fn tidies_descriptor_text() {
        let identity = Identity::parse(&edid("AOC", 1, 0, &[(0xfc, "  Q27G2  G4 "), (0xff, "ABCDEFGHIJKLM")])).unwrap();
        assert_eq!(identity.model, "Q27G2 G4");
        assert_eq!(identity.serial.as_deref(), Some("ABCDEFGHIJKLM"));
    }

    #[test]
    fn headless_fields() {
        assert_eq!(Identity::from_fields("DEL/DELL U2720Q/8XYZ123").unwrap().key(), "DEL DELL U2720Q 8XYZ123");
        assert_eq!(Identity::from_fields("GSM/LG HDR 4K/").unwrap().key(), "GSM LG HDR 4K");
        assert_eq!(Identity::from_fields("GSM"), None);
        assert_eq!(Identity::from_fields(""), None);
    }
}
