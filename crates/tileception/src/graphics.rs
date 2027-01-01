//! Collects graphics card, driver, OpenGL and kernel details for feedback.
//! The collection excludes identifiers specific to the machine, including
//! serial numbers, UUIDs, bus addresses and output names.

use std::{ffi::CStr, fmt::Write as _, path::Path};

use smithay::backend::renderer::gles::{GlesRenderer, ffi};

/// Paths distributions use for the PCI device name database.
const PCI_IDS: [&str; 2] = ["/usr/share/misc/pci.ids", "/usr/share/hwdata/pci.ids"];

/// Longest value shown, in characters.
const LONGEST: usize = 120;

/// OpenGL renderer information collected once when the renderer is created.
#[derive(Debug, Default)]
pub struct Renderer {
    vendor: Option<String>,
    name: Option<String>,
    version: Option<String>,
    /// The device number (major, minor) of its card or render node, if known.
    device: Option<(u32, u32)>,
}

impl Renderer {
    /// `device` is the card or render node that `renderer` draws on.
    pub fn inspect(renderer: &mut GlesRenderer, device: Option<libc::dev_t>) -> Self {
        let strings =
            renderer.with_context(|opengl| [ffi::VENDOR, ffi::RENDERER, ffi::VERSION].map(|name| text(opengl, name)));
        let [vendor, name, version] = strings.unwrap_or_else(|error| {
            tracing::warn!("could not ask OpenGL about the renderer: {error}");
            [None, None, None]
        });
        Self { vendor, name, version, device: device.map(|device| (libc::major(device), libc::minor(device))) }
    }

    fn is_software(&self) -> bool {
        let name = self.name.as_deref().unwrap_or_default().to_lowercase();
        ["llvmpipe", "softpipe", "swrast", "software rasterizer"].iter().any(|software| name.contains(software))
    }

    /// The driver behind OpenGL with its version, such as "Mesa 25.0.7".
    fn driver(&self, sys: &Path) -> Option<String> {
        let version = self.version.as_deref()?;
        if let Some(start) = ["Mesa ", "NVIDIA "].iter().find_map(|name| version.find(name)) {
            return Some(version[start..].to_string());
        }
        if self.vendor.as_deref().is_some_and(|vendor| vendor.contains("NVIDIA"))
            && let Some(module) = read(&sys.join("module/nvidia/version"))
        {
            return Some(format!("NVIDIA {module}"));
        }
        Some(version.to_string())
    }
}

#[allow(unsafe_code, reason = "OpenGL hands out its description as C strings")]
fn text(opengl: &ffi::Gles2, name: ffi::types::GLenum) -> Option<String> {
    // SAFETY: The renderer's context is current inside `with_context`.
    let text = unsafe { opengl.GetString(name) };
    if text.is_null() {
        return None;
    }
    // SAFETY: A non-null result is a static, nul-terminated string.
    let text = unsafe { CStr::from_ptr(text.cast()) };
    field(&text.to_string_lossy())
}

/// Formats a value for one line of system details. Returns None if empty.
pub fn field(text: &str) -> Option<String> {
    let text: String = text.trim().chars().filter(|character| !character.is_control()).take(LONGEST).collect();
    (!text.is_empty()).then_some(text)
}

fn read(path: &Path) -> Option<String> {
    field(&std::fs::read_to_string(path).ok()?)
}

/// Lists the kernel, each graphics card and the OpenGL renderer on separate
/// lines. Omits unavailable details.
pub fn details(renderer: &Renderer) -> String {
    let ids = PCI_IDS.iter().find_map(|path| std::fs::read(path).ok()).unwrap_or_default();
    let mut details = String::new();
    if let Some(kernel) = read(Path::new("/proc/sys/kernel/osrelease")) {
        let _ = writeln!(details, "Kernel: {kernel}");
    }
    details + &describe(renderer, Path::new("/sys"), &String::from_utf8_lossy(&ids))
}

/// Lists graphics cards and their kernel drivers from the system under `root`.
pub fn cards(root: &Path) -> Vec<String> {
    let ids = PCI_IDS.iter().find_map(|path| std::fs::read(root.join(path.trim_start_matches('/'))).ok());
    gpus(&root.join("sys"), &String::from_utf8_lossy(&ids.unwrap_or_default()), None)
}

fn describe(renderer: &Renderer, sys: &Path, ids: &str) -> String {
    let software = renderer.is_software();
    let mut details = String::new();
    for (index, gpu) in gpus(sys, ids, renderer.device.filter(|_| !software)).iter().enumerate() {
        let _ = writeln!(details, "GPU {}: {gpu}", index + 1);
    }
    if let Some(name) = &renderer.name {
        let note = if software { " (software rendering)" } else { "" };
        let _ = writeln!(details, "OpenGL renderer: {name}{note}");
    }
    if let Some(driver) = renderer.driver(sys) {
        let _ = writeln!(details, "OpenGL driver: {driver}");
    }
    details
}

/// Describes each graphics card's model and kernel driver and marks the `used` device.
fn gpus(sys: &Path, ids: &str, used: Option<(u32, u32)>) -> Vec<String> {
    let mut cards: Vec<(u32, std::path::PathBuf)> = std::fs::read_dir(sys.join("class/drm"))
        .into_iter()
        .flatten()
        .flatten()
        // Connectors are named after their card: card0-DP-1.
        .filter_map(|entry| Some((entry.file_name().to_str()?.strip_prefix("card")?.parse().ok()?, entry.path())))
        .collect();
    cards.sort();
    cards
        .into_iter()
        .map(|(_, card)| {
            let device = card.join("device");
            let link = |name: &str| field(&std::fs::read_link(device.join(name)).ok()?.file_name()?.to_string_lossy());
            let driver = link("driver");
            // Other buses number their devices differently.
            let model = (link("subsystem").as_deref() == Some("pci")).then(|| model(&device, ids)).flatten();
            let mut text = match (model, driver) {
                (Some(model), Some(driver)) => format!("{model}, kernel driver {driver}"),
                (Some(model), None) => model,
                (None, Some(driver)) => format!("kernel driver {driver}"),
                (None, None) => "unknown".into(),
            };
            if used.is_some_and(|used| is_device(&card, used)) {
                text += ", in use";
            }
            text
        })
        .collect()
}

/// Checks whether the device number belongs to the card or one of its
/// other nodes, such as the render node.
fn is_device(card: &Path, (major, minor): (u32, u32)) -> bool {
    let number = format!("{major}:{minor}");
    let nodes = std::fs::read_dir(card.join("device/drm")).into_iter().flatten().flatten().map(|entry| entry.path());
    std::iter::once(card.to_path_buf()).chain(nodes).any(|node| read(&node.join("dev")).as_ref() == Some(&number))
}

/// Looks up the card name in the pci.ids text `ids` using the vendor and
/// device IDs.
fn model(device: &Path, ids: &str) -> Option<String> {
    let hex = |name: &str| u16::from_str_radix(read(&device.join(name))?.trim_start_matches("0x"), 16).ok();
    let (vendor, device) = (hex("vendor")?, hex("device")?);
    let numbers = format!("{vendor:04x}:{device:04x}");
    let Some((vendor, device)) = pci_names(ids, vendor, device) else { return Some(numbers) };
    field(&[Some(vendor), device].into_iter().flatten().collect::<Vec<_>>().join(" "))
        .map(|name| format!("{name} ({numbers})"))
}

/// Looks up the vendor name and the device name if listed.
fn pci_names(ids: &str, vendor: u16, device: u16) -> Option<(&str, Option<&str>)> {
    let (vendor, device) = (format!("{vendor:04x}  "), format!("\t{device:04x}  "));
    let mut lines = ids.lines();
    let vendor = lines.find_map(|line| line.strip_prefix(&vendor))?;
    // Its devices follow, indented, until the next vendor.
    let device = lines
        .take_while(|line| line.is_empty() || line.starts_with(['\t', '#']))
        .find_map(|line| line.strip_prefix(&device));
    Some((vendor, device))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::{os::unix::fs::symlink, path::PathBuf};

    use super::*;

    const IDS: &str = "# comment\n1002  AMD\n\t1586  Strix Halo\n\t\t1002 0001  Board\n\
                       10de  NVIDIA Corporation\n\t1586  Wrong vendor\n\t2684  AD102 [GeForce RTX 4090]\n";

    struct Sys(PathBuf);

    impl Sys {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("tileception-graphics-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("class/drm")).unwrap();
            Self(root)
        }

        fn card(&self, index: u32, bus: &str, driver: &str, ids: Option<(&str, &str)>) {
            let card = self.0.join(format!("class/drm/card{index}"));
            let device = card.join("device");
            let render = device.join(format!("drm/renderD{}", 128 + index));
            std::fs::create_dir_all(&render).unwrap();
            std::fs::create_dir_all(self.0.join(format!("class/drm/card{index}-DP-1"))).unwrap();
            std::fs::write(card.join("dev"), format!("226:{index}\n")).unwrap();
            std::fs::write(render.join("dev"), format!("226:{}\n", 128 + index)).unwrap();
            symlink(format!("../../bus/{bus}/drivers/{driver}"), device.join("driver")).unwrap();
            symlink(format!("../../bus/{bus}"), device.join("subsystem")).unwrap();
            std::fs::write(device.join("serial_number"), "SECRET").unwrap();
            if let Some((vendor, model)) = ids {
                std::fs::write(device.join("vendor"), format!("0x{vendor}\n")).unwrap();
                std::fs::write(device.join("device"), format!("0x{model}\n")).unwrap();
            }
        }
    }

    impl Drop for Sys {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mesa(device: Option<(u32, u32)>) -> Renderer {
        Renderer {
            vendor: Some("AMD".into()),
            name: Some("AMD Radeon Graphics (radeonsi)".into()),
            version: Some("OpenGL ES 3.2 Mesa 25.0.7-2".into()),
            device,
        }
    }

    #[test]
    fn describes_one_gpu() {
        let sys = Sys::new("one");
        sys.card(1, "pci", "amdgpu", Some(("1002", "1586")));
        let expected = "GPU 1: AMD Strix Halo (1002:1586), kernel driver amdgpu, in use\n\
                        OpenGL renderer: AMD Radeon Graphics (radeonsi)\nOpenGL driver: Mesa 25.0.7-2\n";
        // The card and its render node are the same GPU.
        assert_eq!(describe(&mesa(Some((226, 1))), &sys.0, IDS), expected);
        assert_eq!(describe(&mesa(Some((226, 129))), &sys.0, IDS), expected);
    }

    #[test]
    fn marks_the_one_in_use_of_two() {
        let sys = Sys::new("two");
        sys.card(10, "pci", "nvidia", Some(("10de", "2684")));
        sys.card(2, "pci", "amdgpu", Some(("1002", "1586")));
        let list = gpus(&sys.0, IDS, Some((226, 138)));
        assert_eq!(
            list,
            [
                "AMD Strix Halo (1002:1586), kernel driver amdgpu",
                "NVIDIA Corporation AD102 [GeForce RTX 4090] (10de:2684), kernel driver nvidia, in use"
            ]
        );
        assert!(gpus(&sys.0, IDS, None).iter().all(|gpu| !gpu.contains("in use")));
    }

    #[test]
    fn falls_back_to_numbers_and_drivers() {
        let sys = Sys::new("fallback");
        sys.card(0, "pci", "amdgpu", Some(("1002", "1586")));
        // Virtio numbers its devices itself, and boards have no numbers.
        sys.card(1, "virtio", "virtio_gpu", Some(("1002", "1586")));
        sys.card(2, "platform", "vc4-drm", None);
        assert_eq!(
            gpus(&sys.0, "", None),
            ["1002:1586, kernel driver amdgpu", "kernel driver virtio_gpu", "kernel driver vc4-drm"]
        );
        // A newer card than the list knows still has its vendor.
        assert_eq!(pci_names(IDS, 0x1002, 0x2684), Some(("AMD", None)));
    }

    #[test]
    fn says_when_software_draws() {
        let sys = Sys::new("software");
        sys.card(0, "pci", "amdgpu", Some(("1002", "1586")));
        let renderer = Renderer { name: Some("llvmpipe (LLVM 19.1.7, 256 bits)".into()), ..mesa(Some((226, 0))) };
        let text = describe(&renderer, &sys.0, IDS);
        assert!(text.contains("llvmpipe (LLVM 19.1.7, 256 bits) (software rendering)\n"));
        assert!(!text.contains("in use"));
    }

    #[test]
    fn leaves_out_what_is_unknown() {
        let sys = Sys::new("none");
        assert_eq!(describe(&Renderer::default(), &sys.0, IDS), "");
        assert_eq!(field("\u{1b}[31mred\n"), Some("[31mred".into()));
        assert_eq!(field(&"x".repeat(500)).unwrap().len(), LONGEST);
    }

    #[test]
    fn finds_the_driver_version() {
        let sys = Sys::new("versions");
        let driver = |vendor: &str, version: &str| {
            Renderer { vendor: Some(vendor.into()), version: Some(version.into()), ..Default::default() }.driver(&sys.0)
        };
        assert_eq!(driver("Intel", "OpenGL ES 3.2 Mesa 24.2.8-1ubuntu1").unwrap(), "Mesa 24.2.8-1ubuntu1");
        assert_eq!(driver("NVIDIA Corporation", "OpenGL ES 3.2 NVIDIA 580.95.05").unwrap(), "NVIDIA 580.95.05");
        assert_eq!(driver("NVIDIA Corporation", "OpenGL ES 3.2").unwrap(), "OpenGL ES 3.2");
        std::fs::create_dir_all(sys.0.join("module/nvidia")).unwrap();
        std::fs::write(sys.0.join("module/nvidia/version"), "580.95.05\n").unwrap();
        assert_eq!(driver("NVIDIA Corporation", "OpenGL ES 3.2").unwrap(), "NVIDIA 580.95.05");
    }
}
