//! Steam as Tiny's origin.
//!
//! Tiny reads ASE bytes straight from Valve's SteamPipe CDN using the player's
//! own locally cached depot key and manifest: no login, no QR, no game bytes
//! hosted by OpenARK. The flow (proven live 2026-12-12 against depot 346111):
//!
//! 1. [`SteamRoot::discover`] finds the Steam client (registry `SteamPath`,
//!    fallback `C:\Program Files (x86)\Steam`), and the library that holds the app.
//! 2. [`SteamRoot::depot_key`] reads `config/config.vdf` `depots/<id>/DecryptionKey`
//!    into a [`DepotKey`] (zeroized on drop, never formatted).
//! 3. [`SteamRoot::installed_manifest_gid`] + [`SteamRoot::cached_manifest`] read
//!    `appmanifest_<app>.acf` and `depotcache/<depot>_<gid>.manifest`.
//! 4. [`Manifest::parse`] decodes the SteamPipe sections (143,696 files /
//!    296,584 chunks for ASE in ~1 s).
//! 5. [`Cdn::discover`] lists public hosts; chunk GETs are unauthenticated
//!    (`{host}/depot/{depot}/chunk/{sha1hex}`), and [`decrypt_chunk`] verifies
//!    length, SHA-1 of the plaintext and Adler-32 (seed 0) before returning bytes.
//!
//! Key bytes are never logged, formatted, or written anywhere by this crate.

pub mod a2s;
mod cdn;
pub mod cm;
pub mod modcache;
mod chunk;
mod key;
mod manifest;
mod steam;
pub mod steamcmd;
mod vdf;
mod workshop;

pub use cdn::{Cdn, FALLBACK_HOSTS};
pub use chunk::{decrypt_chunk, deflate_zlib, inflate_zlib, steam_adler32};
pub use cm::{AnonCmSession, PublishedFileDetail, fetch_workshop_depot_access, fetch_workshop_depot_key, get_published_file_details};
pub use key::DepotKey;
pub use manifest::{Chunk, Manifest, ManifestFile, chunks_for_range};
pub use steam::{AppState, SteamRoot};
pub use workshop::{parse_appworkshop, WorkshopItem, WORKSHOP_DEPOT_ID};

/// ARK: Survival Evolved app id and its single content depot.
pub const ASE_APP_ID: u32 = 346_110;
pub const ASE_DEPOT_ID: u32 = 346_111;

/// Every failure this crate reports. Messages never contain key material.
#[derive(Debug)]
pub enum Error {
    /// A local file could not be read or written.
    Io { path: String, source: std::io::Error },
    /// Steam is missing something we need (no key cached, app not installed, ...).
    NotFound(String),
    /// Bytes did not match the SteamPipe format.
    Format(String),
    /// Decrypted bytes failed a length / SHA-1 / Adler-32 / padding check.
    Verify(String),
    /// Every CDN host failed, or the server directory request failed.
    Network(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io { path, source } => write!(f, "{path}: {source}"),
            Error::NotFound(m) => write!(f, "not found: {m}"),
            Error::Format(m) => write!(f, "format: {m}"),
            Error::Verify(m) => write!(f, "verify: {m}"),
            Error::Network(m) => write!(f, "network: {m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn io_err(path: &std::path::Path, source: std::io::Error) -> Error {
    Error::Io {
        path: path.display().to_string(),
        source,
    }
}
