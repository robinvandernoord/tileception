//! What Tileception does with files outside the compositor: the catalog of
//! conversions, tools and file actions, the jobs that carry them out with
//! the helper programs a machine has, and sending and receiving over
//! LocalSend.
//!
//! The compositor links this for the catalog, which its drag reel lists,
//! and for the types below. The work itself runs in the `tileception-files`
//! program (`main.rs`), which the compositor starts for each job, so a
//! conversion that hangs or a device that misbehaves on the network stays
//! out of the process that draws the desktop. The same program works from
//! a shell, a script or a file manager's menu.

pub mod catalog;
pub mod helper;
pub mod jobs;
pub mod local_receive;
pub mod local_send;
pub mod media;
pub mod pdf_tables;
pub mod request;
pub mod video_region;

use std::path::Path;

/// A `file://` URI for a local path.
pub fn file_uri(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        let keep = byte.is_ascii_alphanumeric() || b"/-_.~".contains(byte);
        if keep {
            uri.push(char::from(*byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}
