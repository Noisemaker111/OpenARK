//! One writer per save directory. Stage and sync every file, then publish the
//! world last. Keep the previous siblings until that final rename succeeds.
//! Individual renames are atomic, the set isn't. A killed writer or failed
//! rollback leaves the directory in place for inspection before reuse.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const PENDING: &str = ".openark-saving";

pub(crate) fn check_source(dir: &Path) -> Result<(), String> {
    let pending = dir.join(PENDING);
    match pending.try_exists() {
        Ok(false) => Ok(()),
        Ok(true) => Err(format!(
            "save in progress or interrupted at {}: check the previous files before loading",
            pending.display()
        )),
        Err(e) => Err(format!("inspect {}: {e}", pending.display())),
    }
}

struct Entry {
    dest: PathBuf,
    staged: PathBuf,
    previous: Option<PathBuf>,
}

pub(super) struct Batch {
    dir: PathBuf,
    pending: PathBuf,
    entries: Vec<Entry>,
    preserve: bool,
}

impl Batch {
    pub(super) fn new(dir: &Path) -> Result<Self, String> {
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let pending = dir.join(PENDING);
        fs::create_dir(&pending).map_err(|e| format!("begin save {}: {e}", pending.display()))?;
        let batch = Self {
            dir: dir.into(),
            pending,
            entries: Vec::new(),
            preserve: false,
        };
        for name in ["next", "previous"] {
            fs::create_dir(batch.pending.join(name))
                .map_err(|e| format!("create save staging area {}: {e}", batch.pending.display()))?;
        }
        Ok(batch)
    }

    pub(super) fn stage(&mut self, name: &Path, bytes: &[u8]) -> Result<(), String> {
        // The profile key may originate in an untrusted .arkprofile UniqueNetId.
        if name.file_name() != Some(name.as_os_str()) || name.to_string_lossy().contains([':', '/', '\\']) {
            return Err(format!("invalid save filename {}", name.display()));
        }
        let dest = self.dir.join(name);
        let staged = self.pending.join("next").join(name);
        File::create_new(&staged)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.sync_all()
            })
            .map_err(|e| format!("stage {}: {e}", dest.display()))?;
        self.entries.push(Entry {
            dest,
            staged,
            previous: None,
        });
        Ok(())
    }

    pub(super) fn publish(mut self) -> Result<usize, String> {
        let count = self.entries.len();
        for (i, entry) in self.entries.iter_mut().enumerate() {
            let dest = &entry.dest;
            match fs::symlink_metadata(dest) {
                Ok(meta) if !meta.is_file() => return Err(format!("refusing to replace non-file {}", dest.display())),
                // No operation after the final replacement can require undoing it.
                Ok(_) if i + 1 < count => {
                    let backup = self.pending.join("previous").join(dest.file_name().unwrap());
                    File::open(dest)
                        .and_then(|mut src| {
                            let mut previous = File::create_new(&backup)?;
                            io::copy(&mut src, &mut previous)?;
                            previous.sync_all()
                        })
                        .map_err(|e| format!("back up {}: {e}", dest.display()))?;
                    entry.previous = Some(backup);
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(format!("inspect {}: {e}", dest.display())),
            }
        }
        self.preserve = true;
        for (i, entry) in self.entries.iter().enumerate() {
            if let Err(e) = fs::rename(&entry.staged, &entry.dest) {
                let mut error = format!("replace {}: {e}", entry.dest.display());
                self.preserve = false;
                for old in self.entries[..i].iter().rev() {
                    let result = match &old.previous {
                        Some(path) => fs::rename(path, &old.dest),
                        None => fs::remove_file(&old.dest),
                    };
                    if let Err(e) = result {
                        self.preserve = true;
                        error.push_str(&format!(
                            "; rollback {}: {e}, retained {}",
                            old.dest.display(),
                            self.pending.display()
                        ));
                    }
                }
                return Err(error);
            }
        }
        self.preserve = false;
        Ok(count)
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        if !self.preserve
            && let Err(e) = fs::remove_dir_all(&self.pending)
        {
            eprintln!("save cleanup {}: {e}", self.pending.display());
        }
    }
}
