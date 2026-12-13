//! The player's local Steam client: where it lives, which library holds an app,
//! the cached depot key, the installed manifest gid, and the cached manifest bytes.
//! Everything here is read-only.

use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::vdf::{self, Value};
use crate::{DepotKey, Error, Result, io_err};

/// Default Steam install when the registry has no `SteamPath`.
const DEFAULT_STEAM_ROOT: &str = r"C:\Program Files (x86)\Steam";

/// A Steam client install (the folder holding `config/`, `depotcache/`, `steamapps/`).
#[derive(Debug, Clone)]
pub struct SteamRoot {
    root: PathBuf,
}

/// Install/update progress from `appmanifest_<app>.acf` (`AppState`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppState {
    /// Steam `StateFlags` bitmask; `4` alone means fully installed, other bits are
    /// update/validation/download states.
    pub state_flags: u32,
    pub bytes_downloaded: u64,
    pub bytes_to_download: u64,
    pub build_id: u64,
    /// `<library>/steamapps/common/<installdir>`.
    pub install_dir: PathBuf,
}

impl AppState {
    /// `StateFlags == 4` (FullyInstalled with no pending update).
    pub fn fully_installed(&self) -> bool {
        self.state_flags == 4
    }
}

impl SteamRoot {
    /// Find Steam: `HKCU\Software\Valve\Steam\SteamPath`, then the default install path.
    pub fn discover() -> Result<SteamRoot> {
        let mut tried = Vec::new();
        for cand in registry_steam_path()
            .into_iter()
            .chain([PathBuf::from(DEFAULT_STEAM_ROOT)])
        {
            if cand.join("steamapps").is_dir() || cand.join("config").is_dir() {
                return Ok(SteamRoot { root: cand });
            }
            tried.push(cand.display().to_string());
        }
        Err(Error::NotFound(format!("Steam install (tried {})", tried.join(", "))))
    }

    /// Use an explicit Steam folder (tests, or a user override).
    pub fn at(root: impl Into<PathBuf>) -> SteamRoot {
        SteamRoot { root: root.into() }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Every library folder: the Steam root first, then `libraryfolders.vdf` entries.
    pub fn library_dirs(&self) -> Vec<PathBuf> {
        let mut libs = vec![self.root.clone()];
        let lf = self.root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = std::fs::read_to_string(&lf)
            && let Ok(doc) = vdf::parse(&text)
        {
            let top = doc.get("libraryfolders").unwrap_or(&doc);
            for (_, entry) in top.children() {
                // New format: "0" { "path" "..." }; old format: "1" "D:\\Lib".
                let p = entry.get("path").and_then(Value::str).or_else(|| entry.str());
                if let Some(p) = p.filter(|p| Path::new(p).is_absolute()) {
                    let p = PathBuf::from(p);
                    let key = |x: &Path| {
                        x.to_string_lossy()
                            .replace('\\', "/")
                            .trim_end_matches('/')
                            .to_lowercase()
                    };
                    if !libs.iter().any(|l| key(l) == key(&p)) {
                        libs.push(p);
                    }
                }
            }
        }
        libs
    }

    /// `<library>/steamapps/appmanifest_<app>.acf` from whichever library holds the app.
    pub fn app_manifest_path(&self, app: u32) -> Result<PathBuf> {
        let name = format!("appmanifest_{app}.acf");
        self.library_dirs()
            .into_iter()
            .map(|l| l.join("steamapps").join(&name))
            .find(|p| p.is_file())
            .ok_or_else(|| Error::NotFound(format!("{name} in any Steam library (app {app} not installed)")))
    }

    /// The cached depot key from `config/config.vdf` (`depots/<id>/DecryptionKey`).
    /// The file text is zeroized after the key is pulled out.
    pub fn depot_key(&self, depot: u32) -> Result<DepotKey> {
        let path = self.root.join("config").join("config.vdf");
        let text = Zeroizing::new(std::fs::read_to_string(&path).map_err(|e| io_err(&path, e))?);
        let doc = vdf::parse(&text)?;
        let id = depot.to_string();
        let depots = doc
            .path(&["InstallConfigStore", "Software", "Valve", "Steam", "depots"])
            .or_else(|| doc.find_obj("depots"));
        let hex = depots
            .and_then(|d| d.path(&[&id, "DecryptionKey"]))
            .and_then(Value::str)
            .ok_or_else(|| Error::NotFound(format!("cached key for depot {depot} (Steam has never downloaded it)")))?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Format(format!(
                "depot {depot} DecryptionKey is not 64 hex digits"
            )));
        }
        DepotKey::from_hex(hex)
    }

    /// The player's Steam content cell (picks nearby download caches), from `config/config.vdf`.
    pub fn cell_id(&self) -> Option<u32> {
        let text = std::fs::read_to_string(self.root.join("config").join("config.vdf")).ok()?;
        ["\"CellIDServerOverride\"", "\"CurrentCellID\""].iter().find_map(|k| {
            let rest = &text[text.find(k)? + k.len()..];
            let v = rest.trim_start().strip_prefix('"')?;
            v[..v.find('"')?].parse().ok().filter(|c: &u32| *c != 0)
        })
    }

    /// Whether Steam holds a usable key for `depot`.
    pub fn has_key(&self, depot: u32) -> bool {
        self.depot_key(depot).is_ok()
    }

    /// `AppState/InstalledDepots/<depot>/manifest` from the app manifest.
    pub fn installed_manifest_gid(&self, app: u32, depot: u32) -> Result<u64> {
        let path = self.app_manifest_path(app)?;
        let text = std::fs::read_to_string(&path).map_err(|e| io_err(&path, e))?;
        let doc = vdf::parse(&text)?;
        let gid = doc
            .path(&["AppState", "InstalledDepots", &depot.to_string(), "manifest"])
            .and_then(Value::str)
            .ok_or_else(|| Error::NotFound(format!("installed manifest for depot {depot} in {}", path.display())))?;
        gid.parse()
            .map_err(|_| Error::Format(format!("manifest gid {gid:?} is not a u64")))
    }

    /// Raw bytes of `depotcache/<depot>_<gid>.manifest` (parse with `Manifest::parse`).
    pub fn cached_manifest(&self, depot: u32, gid: u64) -> Result<Vec<u8>> {
        let path = self.root.join("depotcache").join(format!("{depot}_{gid}.manifest"));
        if !path.is_file() {
            return Err(Error::NotFound(format!("cached manifest {}", path.display())));
        }
        std::fs::read(&path).map_err(|e| io_err(&path, e))
    }

    /// Install/update progress for the installer walkthrough.
    pub fn app_state(&self, app: u32) -> Result<AppState> {
        let path = self.app_manifest_path(app)?;
        let text = std::fs::read_to_string(&path).map_err(|e| io_err(&path, e))?;
        let doc = vdf::parse(&text)?;
        let st = doc
            .get("AppState")
            .ok_or_else(|| Error::Format(format!("no AppState in {}", path.display())))?;
        let num = |k: &str| {
            st.get(k)
                .and_then(Value::str)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let install = st.get("installdir").and_then(Value::str).unwrap_or_default();
        let common = path.parent().map(|p| p.join("common")).unwrap_or_default();
        Ok(AppState {
            state_flags: num("StateFlags") as u32,
            bytes_downloaded: num("BytesDownloaded"),
            bytes_to_download: num("BytesToDownload"),
            build_id: num("buildid"),
            install_dir: common.join(install),
        })
    }
}

#[cfg(windows)]
fn registry_steam_path() -> Option<PathBuf> {
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(
            hkey: isize,
            sub: *const u16,
            value: *const u16,
            flags: u32,
            ty: *mut u32,
            data: *mut u8,
            cb: *mut u32,
        ) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const RRF_RT_REG_SZ: u32 = 0x2;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (sub, val) = (wide(r"Software\Valve\Steam"), wide("SteamPath"));
    let mut buf = [0u16; 1024];
    let mut cb = (buf.len() * 2) as u32;
    // SAFETY: valid NUL-terminated strings; buf/cb describe a writable buffer of cb bytes.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut cb,
        )
    };
    if rc != 0 {
        return None;
    }
    let n = (cb as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    let s = s.trim_end_matches('\0');
    (!s.is_empty()).then(|| PathBuf::from(s.replace('/', "\\")))
}

#[cfg(not(windows))]
fn registry_steam_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".steam").join("steam"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, SteamRoot) {
        let dir = std::env::temp_dir().join(format!(
            "steam-content-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let lib2 = dir.join("lib2");
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::create_dir_all(dir.join("steamapps")).unwrap();
        std::fs::create_dir_all(dir.join("depotcache")).unwrap();
        std::fs::create_dir_all(lib2.join("steamapps")).unwrap();
        let key = "0123456789abcdef".repeat(4);
        std::fs::write(
            dir.join("config/config.vdf"),
            format!(
                "\"InstallConfigStore\"\n{{\n\t\"Software\"\n\t{{\n\t\t\"valve\"\n\t\t{{\n\t\t\t\"Steam\"\n\t\t\t{{\n\t\t\t\t\"depots\"\n\t\t\t\t{{\n\t\t\t\t\t\"346111\"\n\t\t\t\t\t{{\n\t\t\t\t\t\t\"DecryptionKey\"\t\t\"{key}\"\n\t\t\t\t\t}}\n\t\t\t\t}}\n\t\t\t}}\n\t\t}}\n\t}}\n}}\n"
            ),
        )
        .unwrap();
        let lib2_escaped = lib2.display().to_string().replace('\\', "\\\\");
        std::fs::write(
            dir.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} \"1\" {{ \"path\" \"{lib2_escaped}\" }} }}",
                dir.display().to_string().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        std::fs::write(
            lib2.join("steamapps/appmanifest_346110.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\"346110\"\n\t\"installdir\"\t\"ARK\"\n\t\"StateFlags\"\t\"1026\"\n\t\"buildid\"\t\"99\"\n\t\"BytesToDownload\"\t\"500\"\n\t\"BytesDownloaded\"\t\"200\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"346111\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"6154025194991279746\"\n\t\t\t\"size\"\t\t\"1\"\n\t\t}\n\t}\n}\n",
        )
        .unwrap();
        std::fs::write(dir.join("depotcache/346111_6154025194991279746.manifest"), b"bytes").unwrap();
        (dir.clone(), SteamRoot::at(dir))
    }

    #[test]
    fn reads_key_gid_manifest_and_state_across_libraries() {
        let (dir, steam) = fixture();
        assert!(steam.has_key(346_111));
        assert!(!steam.has_key(1));
        assert!(matches!(steam.depot_key(1), Err(Error::NotFound(_))));
        assert_eq!(steam.library_dirs().len(), 2);
        let gid = steam.installed_manifest_gid(346_110, 346_111).unwrap();
        assert_eq!(gid, 6_154_025_194_991_279_746);
        assert_eq!(steam.cached_manifest(346_111, gid).unwrap(), b"bytes");
        assert!(steam.cached_manifest(346_111, 1).is_err());
        let st = steam.app_state(346_110).unwrap();
        assert_eq!(
            (st.state_flags, st.bytes_downloaded, st.bytes_to_download, st.build_id),
            (1026, 200, 500, 99)
        );
        assert!(!st.fully_installed());
        assert!(st.install_dir.ends_with(Path::new("lib2/steamapps/common/ARK")));
        assert!(steam.app_state(1).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
