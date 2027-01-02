//! Who has the displays. `mship-screen` is the one DRM master: it draws nothing but black, and lends each display whole
//! (connector, CRTC, plane) by a DRM lease to whoever is in front on it: the home screen, or a VM's presenter. Both are
//! borrowers alike, so there is one way to hand a display over and one way to recover: whoever ends, for whatever reason, closes
//! its connection and its lease, the owner puts black on the pipe and lends it to who comes next.
//!
//! - [`proto`]: the messages on its socket, and descriptors beside them
//! - [`client`]: the socket for who asks ([`client::Client`]) and who borrows ([`client::Borrower`])
//! - [`kms`]: atomic mode setting on a borrowed display
//! - [`owner`]: who gets what when (no kernel in it); [`card`]: the kernel's side of it
//! - [`note`]: letters for when nobody else can draw

pub mod card;
pub mod client;
pub mod kms;
pub mod owner;
pub mod note;
pub mod owner_keys;
pub mod proto;

/// The owner's socket: root and the session's group.
pub const SOCKET: &str = "/run/mothership/screen.sock";
/// The home screen's name among the borrowers; a VM's is its folder's name, which can't have a dot.
pub const UI: &str = ".home";

/// The socket, or a test's.
pub fn socket() -> std::path::PathBuf {
    std::env::var_os("MSHIP_SCREEN_SOCKET").map_or_else(|| SOCKET.into(), Into::into)
}
