//! User choices shared by the Windows launcher and the in-game settings drawer.
//! Only the listed groups are configurable. Never enable experimental boot hooks here.
use std::{fs, io, path::PathBuf};

pub const OPTIONS: &[(&str, &[&str])] = &[
    ("FPS fixes", &["cpufix", "visfix", "vis_oracle"]),
    ("Graphics fixes", &["graphics"]),
    ("Faster loading", &["loadfix"]),
    ("Server browser fixes", &["browserfix"]),
    ("Dino collision", &["dino_collision"]),
    ("Arrow registration", &["hitreg"]),
    ("Building fixes", &["buildfix"]),
    ("Skip splash screen", &[]),
    ("Mod download panel", &[]),
    ("Live updates", &[]),
];
pub const SPLASH: usize = 7;
pub const MOD_PANEL: usize = 8;
/// A running game takes a newly published OpenARK release by itself (Stage 94, on by default).
pub const AUTO_UPDATE: usize = 9;

#[derive(Clone, Copy, Debug)]
pub struct Options(pub [bool; OPTIONS.len()]);

impl Default for Options {
    fn default() -> Self {
        Self([true; OPTIONS.len()])
    }
}

fn path() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|dir| PathBuf::from(dir).join("OpenARK/options.txt"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Local application data unavailable"))
}

impl Options {
    fn parse(text: &str) -> Self {
        let mut options = Self::default();
        for (i, (label, _)) in OPTIONS.iter().enumerate() {
            options.0[i] = !text.lines().any(|line| line == *label);
        }
        options
    }
    pub fn load() -> Self {
        path()
            .and_then(fs::read_to_string)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }
    pub fn toggle(&mut self, index: usize) -> io::Result<()> {
        let on = !Self::load().0.get(index).ok_or_else(|| io::Error::other("Unknown setting"))?;
        self.set(index, on)
    }
    pub fn set(&mut self, index: usize, on: bool) -> io::Result<()> {
        let mut updated = Self::load();
        let value = updated
            .0
            .get_mut(index)
            .ok_or_else(|| io::Error::other("Unknown setting"))?;
        *value = on;
        let file = path()?;
        fs::create_dir_all(file.parent().unwrap())?;
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        let text = OPTIONS
            .iter()
            .enumerate()
            .filter_map(|(i, (name, _))| (!updated.0[i]).then_some(*name))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&tmp, text)?;
        fs::rename(tmp, file)?;
        *self = updated;
        Ok(())
    }
    pub fn disabled_hooks(&self) -> impl Iterator<Item = String> + '_ {
        OPTIONS
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.0[*i])
            .flat_map(|(_, (_, ids))| ids.iter().map(|id| id.to_string()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn choices_are_independent() {
        let selected = Options::parse("FPS fixes\nSkip splash screen\nunknown");
        assert_eq!(
            selected.disabled_hooks().collect::<Vec<_>>(),
            ["cpufix", "visfix", "vis_oracle"]
        );
        assert!(!selected.0[SPLASH]);
        assert!(selected.0[1]);
    }
}
