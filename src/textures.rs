//! Makes `-textures=<folder>` safe to use from several binarize processes.
//!
//! When two processes copy the same texture at once, one of the copies fails, yet
//! binarize still reports success. Each worker therefore gets a folder of its own,
//! and these are merged when all workers are done.
//!
//! binarize silently leaves out textures if their path gets longer than Windows allows.
//! The folders of the workers therefore have names as long as the requested one.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::discover::Job;

const OPTION: &str = "-textures=";

pub struct Staging {
    target: PathBuf,
    /// One for each worker.
    folders: Vec<PathBuf>,
}

impl Staging {
    /// Returns `None` if `options` don't ask for textures.
    pub fn new(options: &[OsString], workers: usize) -> io::Result<Option<Self>> {
        let Some(folder) = options.iter().rev().find_map(|o| textures_folder(o)) else {
            return Ok(None);
        };
        let target = std::path::absolute(folder)?;
        // Next to the target, so that merging only has to rename files.
        let parent = target.parent().unwrap_or(&target).to_path_buf();
        fs::create_dir_all(&parent)?;
        let length = target.file_name().map_or(0, |name| name.len());
        let mut names = (0..).map(|i| staging_name(i, length));
        let mut staging = Self {
            target,
            folders: Vec::new(),
        };
        while staging.folders.len() < workers {
            let folder = parent.join(names.next().expect("names don't run out"));
            // Skips what exists, such as folders of another run.
            match fs::create_dir(&folder) {
                Ok(()) => staging.folders.push(folder),
                Err(_) if folder.exists() => {}
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("{}: {e}", folder.display()),
                    ));
                }
            }
        }
        Ok(Some(staging))
    }

    /// `options` with the textures folder replaced by the one of this worker.
    pub fn worker_options(&self, options: &[OsString], worker: usize) -> Vec<OsString> {
        let mut replacement = OsString::from(OPTION);
        replacement.push(&self.folders[worker]);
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

    /// Returns the textures that binarize found, but did not write.
    pub fn lost(&self, jobs: &[Job]) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        for job in jobs {
            let mut name = job.file.file_name().unwrap_or_default().to_owned();
            name.push(".dep");
            // Not written for every kind of file.
            if let Ok(dep) = fs::read(job.out_dir.join(name)) {
                let dep = String::from_utf8_lossy(&dep);
                found.extend(dep.lines().filter_map(found_texture).map(str::to_lowercase));
            }
        }
        found.retain(|texture| {
            let mut folders = self.folders.iter().chain([&self.target]);
            !folders.any(|folder| folder.join(texture).exists())
        });
        found
    }

    /// Makes the converted models in the requested folder available to the first
    /// `workers`. binarize looks for them there when it converts a terrain, and otherwise
    /// uses the original ones, with a different result.
    pub fn share_models(&self, workers: usize) -> io::Result<()> {
        let mut models = Vec::new();
        find_models(&self.target, &mut models)?;
        for folder in self.folders.iter().take(workers) {
            for model in &models {
                let link = folder.join(model.strip_prefix(&self.target).unwrap_or(model));
                fs::create_dir_all(link.parent().unwrap_or(folder))?;
                // Not every file system has links.
                if fs::hard_link(model, &link).is_err() {
                    fs::copy(model, &link)?;
                }
            }
        }
        Ok(())
    }

    /// Moves the textures of all workers to the requested folder.
    pub fn merge(self) -> io::Result<()> {
        // Only there if they were shared, as binarize itself writes them elsewhere.
        let mut shared = Vec::new();
        for folder in &self.folders {
            find_models(folder, &mut shared)?;
        }
        for link in shared {
            fs::remove_file(link)?;
        }
        for folder in &self.folders {
            move_files(folder, &self.target)?;
        }
        Ok(())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        for folder in &self.folders {
            let _ = fs::remove_dir_all(folder);
        }
    }
}

/// The `index`th name to try, with `length` characters as long as there are enough.
fn staging_name(index: usize, length: usize) -> String {
    let mut digits = Vec::new();
    let mut rest = index;
    loop {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[rest % 36]);
        rest /= 36;
        if rest == 0 {
            break;
        }
    }
    digits.reverse();
    let digits = String::from_utf8(digits).expect("digits are ASCII");
    // Recognizable if there is room for it, in case a run is interrupted.
    let prefix = &"binarize-workers-"[..length.saturating_sub(digits.len()).min(17)];
    format!("{prefix}{digits}")
}

/// The texture in a line of a `.dep` file, if binarize found it, which it marks with `+`.
fn found_texture(line: &str) -> Option<&str> {
    let path = line.trim_end().strip_prefix('+')?;
    let extension = Path::new(path).extension()?;
    let is_texture = ["paa", "pac"]
        .iter()
        .any(|e| extension.eq_ignore_ascii_case(e));
    // Textures are written to their path below the drive.
    let path = path.split_once(":\\").map_or(path, |(_, path)| path);
    is_texture.then_some(path)
}

fn textures_folder(option: &OsStr) -> Option<PathBuf> {
    let option = option.to_string_lossy();
    let (name, folder) = option.split_at_checked(OPTION.len())?;
    (name.eq_ignore_ascii_case(OPTION) && !folder.is_empty()).then(|| folder.into())
}

fn find_models(folder: &Path, models: &mut Vec<PathBuf>) -> io::Result<()> {
    // Missing if nothing has been written to it yet.
    let Ok(entries) = fs::read_dir(folder) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            find_models(&path, models)?;
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("p3d"))
            // Left behind by a crash.
            && entry.metadata()?.len() > 0
        {
            models.push(path);
        }
    }
    Ok(())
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
    fn shares_models_until_merged() {
        let base =
            std::env::temp_dir().join(format!("binarize-workers-models-{}", std::process::id()));
        let target = base.join("temp");
        fs::create_dir_all(target.join("mod")).unwrap();
        fs::write(target.join("mod/a.P3D"), "ODOL").unwrap();
        fs::write(target.join("mod/crashed.p3d"), "").unwrap();
        fs::write(target.join("mod/a.rtm"), "RTM").unwrap();
        let options = [OsString::from(format!("-textures={}", target.display()))];
        let staging = Staging::new(&options, 2).unwrap().unwrap();
        staging.share_models(1).unwrap();
        let folders = staging.folders.clone();
        let shared = fs::read(folders[0].join("mod/a.P3D")).unwrap();
        let others = ["mod/crashed.p3d", "mod/a.rtm"].map(|f| folders[0].join(f).exists());
        let in_second = folders[1].join("mod").exists();
        fs::write(folders[0].join("mod/t.paa"), "paa").unwrap();
        staging.merge().unwrap();
        let model = fs::read(target.join("mod/a.P3D")).unwrap();
        let texture = target.join("mod/t.paa").exists();
        let left = folders.iter().any(|folder| folder.exists());
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(shared, b"ODOL");
        assert_eq!((others, in_second), ([false, false], false));
        assert_eq!(model, b"ODOL");
        assert_eq!((texture, left), (true, false));
    }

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
        let staging = Staging::new(&options, 2).unwrap().unwrap();
        for worker in 0..2 {
            let options = staging.worker_options(&options, worker);
            assert_eq!(options[0], "-always");
            let dir = textures_folder(&options[1]).unwrap();
            assert_eq!(dir.as_os_str().len(), target.as_os_str().len());
            let dir = dir.join("mod");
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
    fn finds_lost_textures() {
        let base =
            std::env::temp_dir().join(format!("binarize-workers-lost-{}", std::process::id()));
        let options = [OsString::from(format!(
            "-textures={}",
            base.join("t").display()
        ))];
        let staging = Staging::new(&options, 2).unwrap().unwrap();
        fs::create_dir_all(staging.folders[0].join("mod")).unwrap();
        fs::write(staging.folders[0].join("mod/a.paa"), "").unwrap();
        let job = |name: &str, dep: &str| {
            fs::write(base.join(format!("{name}.dep")), dep).unwrap();
            Job {
                file: Path::new("mod").join(name),
                out_dir: base.clone(),
                size: 1,
                order: 0,
            }
        };
        let jobs = [
            job(
                "ok.p3d",
                "+p:\\mod\\ok.p3d\r\n+p:\\mod\\A.paa\r\n-mod\\none.paa\r\n",
            ),
            job("lost.p3d", "+mod\\a.paa\r\n+mod\\b.paa\r\n"),
        ];
        let lost = staging.lost(&jobs);
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(Vec::from_iter(lost), [r"mod\b.paa"]);
    }

    #[test]
    fn names_staging_folders() {
        assert_eq!(staging_name(3, 1), "3");
        assert_eq!(staging_name(37, 4), "bi11");
        assert_eq!(staging_name(36, 1), "10");
        assert_eq!(staging_name(0, 30), "binarize-workers-0");
    }

    #[test]
    fn ignores_other_options() {
        assert!(
            Staging::new(&["-always".into(), "-textures=".into()], 2)
                .unwrap()
                .is_none()
        );
    }
}
