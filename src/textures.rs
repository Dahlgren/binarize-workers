//! Makes `-textures=<folder>` safe to use from several binarize processes.
//!
//! When two processes copy the same texture at once, one of the copies fails, yet
//! binarize still reports success. Each worker therefore gets a folder of its own,
//! and these are merged when all workers are done.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const OPTION: &str = "-textures=";

pub struct Staging {
    target: PathBuf,
    root: PathBuf,
}

impl Staging {
    /// Returns `None` if `options` don't ask for textures.
    pub fn new(options: &[OsString]) -> io::Result<Option<Self>> {
        let Some(folder) = options.iter().rev().find_map(|o| textures_folder(o)) else {
            return Ok(None);
        };
        let target = std::path::absolute(folder)?;
        // Next to the target, so that merging only has to rename files.
        let name = format!("binarize-workers-{}.tmp", std::process::id());
        let root = target.parent().unwrap_or(&target).join(name);
        Ok(Some(Self { target, root }))
    }

    /// `options` with the textures folder replaced by the one of this worker.
    pub fn worker_options(&self, options: &[OsString], worker: usize) -> Vec<OsString> {
        let mut replacement = OsString::from(OPTION);
        replacement.push(self.root.join(worker.to_string()));
        options
            .iter()
            .map(|o| {
                if textures_folder(o).is_some() {
                    replacement.clone()
                } else {
                    o.clone()
                }
            })
            .collect()
    }

    /// Moves the textures of all workers to the requested folder.
    pub fn merge(self) -> io::Result<()> {
        if !self.root.exists() {
            return Ok(());
        }
        for worker in fs::read_dir(&self.root)? {
            move_files(&worker?.path(), &self.target)?;
        }
        fs::remove_dir_all(&self.root)
    }
}

fn textures_folder(option: &OsStr) -> Option<PathBuf> {
    let option = option.to_string_lossy();
    let (name, folder) = option.split_at_checked(OPTION.len())?;
    (name.eq_ignore_ascii_case(OPTION) && !folder.is_empty()).then(|| folder.into())
}

fn move_files(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type()?.is_dir() {
            move_files(&source, &target)?;
        } else if fs::rename(&source, &target).is_err() {
            // The target may be on another drive, through a junction.
            fs::copy(&source, &target)
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", target.display())))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_worker_folders() {
        let base =
            std::env::temp_dir().join(format!("binarize-workers-textures-{}", std::process::id()));
        let target = base.join("tex tures");
        fs::create_dir_all(target.join("mod")).unwrap();
        fs::write(target.join("mod/shared.paa"), "old").unwrap();
        fs::write(target.join("mod/kept.paa"), "kept").unwrap();

        let mut option = OsString::from("-Textures=");
        option.push(&target);
        let options = [OsString::from("-always"), option];
        let staging = Staging::new(&options).unwrap().unwrap();
        for worker in 0..2 {
            let options = staging.worker_options(&options, worker);
            assert_eq!(options[0], "-always");
            let dir = textures_folder(&options[1]).unwrap().join("mod");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("shared.paa"), "new").unwrap();
            fs::write(dir.join(format!("own{worker}.paa")), "own").unwrap();
        }
        staging.merge().unwrap();

        let read = |name: &str| fs::read_to_string(target.join("mod").join(name)).unwrap();
        let contents = ["shared.paa", "kept.paa", "own0.paa", "own1.paa"].map(read);
        let left = fs::read_dir(&base).unwrap().count();
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(contents, ["new", "kept", "own", "own"]);
        assert_eq!(left, 1, "staging folder was not removed");
    }

    #[test]
    fn ignores_other_options() {
        assert!(
            Staging::new(&["-always".into(), "-textures=".into()])
                .unwrap()
                .is_none()
        );
    }
}
