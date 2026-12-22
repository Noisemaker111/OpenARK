//! The install's `ShooterGame/Content`, addressed by `/Game/...` paths, and Blueprint defaults
//! merged down their parent chain.

use crate::package::{ObjRef, Package, Props};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub struct Content {
    pub root: PathBuf,
    cache: std::sync::Mutex<HashMap<PathBuf, Arc<Package>>>,
}

/// A Blueprint's class defaults and default sub-objects, parents first.
#[derive(Default)]
pub struct Blueprint {
    pub defaults: Props,
    pub components: HashMap<String, Props>,
    /// Class names from the root parent down.
    pub chain: Vec<String>,
}

const ARK_DIRS: [&str; 3] = [
    "C:/Program Files (x86)/Steam/steamapps/common/ARK",
    "D:/SteamLibrary/steamapps/common/ARK",
    "C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)",
];

impl Content {
    pub fn new(root: PathBuf) -> Self {
        Self { root, cache: std::sync::Mutex::default() }
    }

    /// `ARK_DIR`, then the usual Steam folders: the first that holds creature content.
    pub fn find() -> Result<Self, String> {
        let env = std::env::var("ARK_DIR").ok();
        let dirs = env.iter().map(String::as_str).chain(ARK_DIRS);
        for dir in dirs {
            let root = PathBuf::from(dir).join("ShooterGame/Content");
            if root.join("PrimalEarth/Dinos").is_dir() {
                return Ok(Self::new(root));
            }
        }
        Err("no ARK install with creature content found (set ARK_DIR)".into())
    }

    /// `/Game/A/B.B`, `/Game/A/B.B_C` or `/Game/A/B` -> `<root>/A/B.uasset`.
    pub fn file(&self, game_path: &str) -> Result<PathBuf, String> {
        let rel = game_path.strip_prefix("/Game/").ok_or_else(|| format!("{game_path}: not a /Game/ path"))?;
        let stem = match rel.rfind('/') {
            Some(slash) => rel[slash..].find('.').map_or(rel, |dot| &rel[..slash + dot]),
            None => rel.split('.').next().unwrap_or(rel),
        };
        Ok(self.root.join(format!("{stem}.uasset")))
    }

    pub fn exists(&self, game_path: &str) -> bool {
        self.file(game_path).is_ok_and(|f| f.is_file())
    }

    pub fn package(&self, game_path: &str) -> Result<Arc<Package>, String> {
        let file = self.file(game_path)?;
        if let Some(p) = self.cache.lock().map_err(|_| "package cache poisoned")?.get(&file) {
            return Ok(Arc::clone(p));
        }
        let parsed = Arc::new(Package::read(&file)?);
        self.cache.lock().map_err(|_| "package cache poisoned")?.insert(file, Arc::clone(&parsed));
        Ok(parsed)
    }

    pub fn blueprint(&self, game_path: &str) -> Result<Blueprint, String> {
        self.blueprint_at(game_path, 0)
    }

    fn blueprint_at(&self, game_path: &str, depth: u32) -> Result<Blueprint, String> {
        if depth > 24 {
            return Err(format!("{game_path}: Blueprint parent chain too deep"));
        }
        let pkg = self.package(game_path)?;
        let cdo = pkg.exports.iter().position(|e| e.name.starts_with("Default__")).ok_or_else(|| format!("{game_path}: no class defaults"))?;
        let class = pkg.resolve(pkg.exports[cdo].class_index);
        let class_export = class.as_ref().and_then(|c| pkg.exports.get(c.export.checked_sub(1)?));
        let parent = class_export.and_then(|c| pkg.resolve(c.super_index)).filter(|p| p.package.starts_with("/Game/"));
        let mut bp = match parent {
            Some(p) if self.exists(&p.package) => self.blueprint_at(&p.package, depth + 1)?,
            _ => Blueprint::default(),
        };
        bp.chain.push(class.map(|c| c.name).unwrap_or_default());
        bp.defaults.overlay(pkg.properties(&pkg.exports[cdo])?.0);
        for e in &pkg.exports {
            if e.outer == cdo as i32 + 1
                && let Ok((props, _)) = pkg.properties(e)
            {
                bp.components.entry(e.name.clone()).or_default().overlay(props);
            }
        }
        Ok(bp)
    }

    /// The `/Game/...` package an object reference lives in.
    pub fn target<'a>(&self, r: &'a ObjRef) -> Option<&'a str> {
        r.package.starts_with("/Game/").then_some(r.package.as_str())
    }
}
