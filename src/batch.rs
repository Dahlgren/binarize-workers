//! Groups small files, so that binarize's startup time is not paid for each of them.
//!
//! binarize takes a folder, not a list of files. A batch is therefore run on the whole
//! source folder, with a list that excludes every file outside the batch.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::discover::{Found, Job};

const MB: u64 = 1024 * 1024;
/// Small enough to spread the work, large enough to make up for the startup time.
const MIN_BATCH: u64 = 4 * MB;
/// Limits how much is repeated when a file in the batch fails.
const MAX_BATCH: u64 = 32 * MB;
/// Added to the size of each file, as even an empty one takes some time.
const FILE_OVERHEAD: u64 = MB / 16;

/// Splits jobs into batches, largest first so that a big one is not left running
/// alone at the end.
pub fn plan(mut jobs: Vec<Job>, workers: usize, batching: bool) -> Vec<Vec<Job>> {
    let weight = |job: &Job| job.size + FILE_OVERHEAD;
    let total: u64 = jobs.iter().map(weight).sum();
    let limit = (total / (workers as u64 * 4)).clamp(MIN_BATCH, MAX_BATCH);
    // Files in the same folder tend to share materials, which binarize then loads once.
    jobs.sort_by(|a, b| a.file.cmp(&b.file));

    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut batch_weight = 0;
    for job in jobs {
        let weight = weight(&job);
        // Terrains take far longer than their size suggests.
        let is_terrain = job
            .file
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("wrp"));
        if !batching || is_terrain || weight >= limit {
            batches.push((if is_terrain { u64::MAX } else { weight }, vec![job]));
            continue;
        }
        if batch_weight + weight > limit {
            batches.push((batch_weight, std::mem::take(&mut batch)));
            batch_weight = 0;
        }
        batch_weight += weight;
        batch.push(job);
    }
    if !batch.is_empty() {
        batches.push((batch_weight, batch));
    }
    batches.sort_by_key(|(weight, _)| std::cmp::Reverse(*weight));
    batches.into_iter().map(|(_, batch)| batch).collect()
}

/// Writes the lists of files to leave out of a batch.
pub struct ExcludeLists {
    folder: PathBuf,
    /// Everything binarize could pick up in the source folder.
    entries: Vec<PathBuf>,
}

impl ExcludeLists {
    /// Returns `None` if the source can't be processed in batches.
    pub fn new(source: &Path, found: &Found) -> io::Result<Option<Self>> {
        let entries: Vec<PathBuf> = found
            .jobs
            .iter()
            .map(|job| &job.file)
            .chain(&found.others)
            .cloned()
            .collect();
        // The encoding binarize expects in the list is unknown. A drive root has no
        // file name, and binarize may spell the paths below it differently.
        let is_ascii = entries
            .iter()
            .all(|e| e.to_str().is_some_and(str::is_ascii));
        if found.jobs.len() < 2 || !is_ascii || source.file_name().is_none() {
            return Ok(None);
        }
        let folder = std::env::temp_dir().join(format!("binarize-workers-{}", std::process::id()));
        fs::create_dir_all(&folder)?;
        Ok(Some(Self { folder, entries }))
    }

    /// Returns the option that restricts binarize to `batch`.
    pub fn option(&self, batch: &[Job], worker: usize) -> io::Result<OsString> {
        let batch: HashSet<&Path> = batch.iter().map(|job| job.file.as_path()).collect();
        let list: String = self
            .entries
            .iter()
            .filter(|entry| !batch.contains(entry.as_path()))
            .map(|entry| format!("{}\r\n", entry.display()))
            .collect();
        let path = self.folder.join(format!("{worker}.lst"));
        fs::write(&path, list)?;
        let mut option = OsString::from("-exclude=");
        option.push(path);
        Ok(option)
    }
}

impl Drop for ExcludeLists {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(file: &str, size: u64) -> Job {
        Job {
            file: file.into(),
            out_dir: "out".into(),
            size,
        }
    }

    fn names(batches: &[Vec<Job>]) -> Vec<Vec<&str>> {
        let name = |job: &Job| -> &str { job.file.to_str().unwrap().to_owned().leak() };
        batches
            .iter()
            .map(|batch| batch.iter().map(name).collect())
            .collect()
    }

    #[test]
    fn groups_small_files_only() {
        let jobs = || {
            vec![
                job("b.p3d", MB),
                job("big.p3d", 20 * MB),
                job("map.wrp", 10),
                job("a.rtm", 2 * MB),
                job("c.p3d", 3 * MB),
            ]
        };
        assert_eq!(
            names(&plan(jobs(), 8, true)),
            [
                vec!["map.wrp"],
                vec!["big.p3d"],
                vec!["a.rtm", "b.p3d"],
                vec!["c.p3d"]
            ]
        );
        assert!(plan(jobs(), 8, false).iter().all(|batch| batch.len() == 1));
    }

    #[test]
    fn excludes_everything_else() {
        let found = Found {
            jobs: vec![job(r"m\a.p3d", 1), job(r"m\b.p3d", 1)],
            others: vec![r"m\out\*".into()],
        };
        let lists = ExcludeLists::new(Path::new("m"), &found).unwrap().unwrap();
        let option = lists.option(&found.jobs[..1], 0).unwrap();
        let path = option.to_str().unwrap().strip_prefix("-exclude=").unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "m\\b.p3d\r\nm\\out\\*\r\n"
        );
        assert!(
            ExcludeLists::new(Path::new(r"P:\"), &found)
                .unwrap()
                .is_none()
        );
    }
}
