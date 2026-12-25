//! Groups small files, so that binarize's startup time is not paid for each of them.
//!
//! binarize takes a folder, not a list of files. A batch is therefore run on the whole
//! source folder, with a list that excludes every file outside the batch.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::discover::{Found, Job};

const MB: u64 = 1024 * 1024;
/// Small enough to spread the work, large enough to make up for the startup time.
const MIN_BATCH: u64 = 4 * MB;
/// Limits how much is repeated when a file in the batch fails.
const MAX_BATCH: u64 = 32 * MB;
/// Added to the size of each file, as even an empty one takes some time.
const FILE_OVERHEAD: u64 = MB / 16;

/// What a batch has to hold at least if starting binarize is slow.
const MIN_SLOW_START_BATCH: u64 = 64 * MB;

/// How often a batch may crash again at the same place, until it is split up instead of
/// only leaving out one file.
const MAX_STUCK: u32 = 3;

/// How long binarize takes to start, which decides how large batches should be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Start {
    Fast,
    Slow,
    /// Models are converted without loading configs, and animations with only some.
    SkipConfigs {
        slow_animations: bool,
    },
}

/// Files to convert with one binarize process.
pub struct Batch {
    pub jobs: Vec<Job>,
    /// Number of files that were converted before the last crash, if there was one.
    crashed_at: Option<usize>,
    stuck: u32,
}

impl From<Vec<Job>> for Batch {
    fn from(jobs: Vec<Job>) -> Self {
        Self {
            jobs,
            crashed_at: None,
            stuck: 0,
        }
    }
}

/// Whether each binarize process first loads the configs of all addons. With a full
/// project drive that can take over a minute, far more than converting most batches.
pub fn starts_slowly(options: &[OsString]) -> bool {
    options.iter().any(|option| is_addon_option(option))
}

/// Whether this is `-addon=<folder>`, which has binarize load configs.
pub fn is_addon_option(option: &OsStr) -> bool {
    option
        .to_string_lossy()
        .split_once('=')
        .is_some_and(|(name, _)| name.eq_ignore_ascii_case("-addon"))
}

/// Options for `batch` when skipping configs. Terrains need all of them, models none, and
/// animations only those in `rtm_configs`.
pub fn skip_configs(options: &[OsString], batch: &[Job], rtm_configs: &str) -> Vec<OsString> {
    if batch.iter().any(is_terrain) {
        options.to_vec()
    } else if batch.iter().any(is_animation) {
        let limit =
            |option: &OsString| limit_configs(option, rtm_configs).unwrap_or(option.clone());
        options.iter().map(limit).collect()
    } else {
        let is_kept = |option: &&OsString| !is_addon_option(option);
        options.iter().filter(is_kept).cloned().collect()
    }
}

/// Whether animations still need a slow start when skipping configs.
pub fn has_slow_animations(options: &[OsString], rtm_configs: &str) -> bool {
    options
        .iter()
        .any(|option| is_addon_option(option) && limit_configs(option, rtm_configs).is_none())
}

pub fn is_terrain(job: &Job) -> bool {
    has_extension(job, "wrp")
}

pub fn is_animation(job: &Job) -> bool {
    has_extension(job, "rtm")
}

/// Turns `-addon=<project drive>` into one that only loads `rtm_configs`, which is a full
/// path or relative to that drive. Returns `None` for other options, and if there is no
/// config in it.
fn limit_configs(option: &OsStr, rtm_configs: &str) -> Option<OsString> {
    if !is_addon_option(option) {
        return None;
    }
    let (_, folder) = option.to_str()?.split_once('=')?;
    let slashes = ['\\', '/'];
    let limited = if Path::new(rtm_configs).is_absolute() {
        rtm_configs.trim_end_matches(slashes).to_string()
    } else {
        // Not joined as a path, as that would turn `P:` into the relative `P:a3`.
        let folder = folder.trim_end_matches(slashes);
        format!(r"{folder}\{}", rtm_configs.trim_matches(slashes))
    }
    // binarize fails on forward slashes.
    .replace('/', r"\");
    has_config(Path::new(&limited)).then(|| format!("-addon={limited}").into())
}

/// Whether there is a config in `folder` or below it, as binarize loads all of those.
fn has_config(folder: &Path) -> bool {
    if ["config.bin", "config.cpp"]
        .iter()
        .any(|name| folder.join(name).is_file())
    {
        return true;
    }
    fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_type().is_ok_and(|t| t.is_dir()) && has_config(&entry.path()))
    })
}

/// Splits jobs into batches, largest first so that a big one is not left running
/// alone at the end.
pub fn plan(jobs: Vec<Job>, workers: usize, batching: bool, start: Start) -> Vec<Vec<Job>> {
    let plan_group = |jobs, slow| {
        if batching && slow {
            plan_slow_start(jobs, workers)
        } else {
            plan_fast_start(jobs, workers, batching)
        }
    };
    let mut batches = match start {
        Start::Fast => plan_group(jobs, false),
        Start::Slow => plan_group(jobs, true),
        Start::SkipConfigs { slow_animations } => {
            // Kept apart, as they are converted with different options.
            let (animations, others) = jobs.into_iter().partition(is_animation);
            let mut batches = plan_group(animations, slow_animations);
            batches.extend(plan_group(others, false));
            batches
        }
    };
    batches.sort_by_key(|(weight, _)| std::cmp::Reverse(*weight));
    batches.into_iter().map(|(_, batch)| batch).collect()
}

/// What to run after binarize crashed on `batch`, which was started at `started`.
///
/// It converts files one by one, first all animations and then all models, so the first
/// file without new output is the one it crashed on. That one is then run by itself.
pub fn after_crash(
    batch: Batch,
    started: SystemTime,
    keep_converted: bool,
    parts: usize,
) -> Vec<Batch> {
    let is_converted = |job: &Job| {
        let output = job.out_dir.join(job.file.file_name().unwrap_or_default());
        fs::metadata(output)
            // The file it crashed on is left empty.
            .is_ok_and(|meta| meta.len() > 0 && meta.modified().is_ok_and(|time| time >= started))
    };
    let Batch {
        mut jobs,
        crashed_at,
        stuck,
    } = batch;
    jobs.sort_by_key(|job| (!has_extension(job, "rtm"), job.order));
    let converted: Vec<bool> = jobs.iter().map(is_converted).collect();
    let suspect = converted.iter().take_while(|done| **done).count();
    let as_expected = suspect < jobs.len() && !converted[suspect..].contains(&true);
    // The guess may be wrong if this keeps happening at the same place.
    let stuck = if crashed_at == Some(suspect) {
        stuck + 1
    } else {
        0
    };
    if !as_expected || stuck > MAX_STUCK {
        return split(jobs, parts);
    }
    let alone = vec![jobs.remove(suspect)];
    if !keep_converted {
        jobs.drain(..suspect);
    }
    let rest = Batch {
        jobs,
        crashed_at: Some(if keep_converted { suspect } else { 0 }),
        stuck,
    };
    [rest, alone.into()]
        .into_iter()
        .filter(|batch| !batch.jobs.is_empty())
        .collect()
}

fn split(mut jobs: Vec<Job>, parts: usize) -> Vec<Batch> {
    let size = jobs.len().div_ceil(parts.max(2));
    let mut split = Vec::new();
    while jobs.len() > size {
        split.push(jobs.split_off(jobs.len() - size).into());
    }
    split.push(jobs.into());
    split
}

fn weight(job: &Job) -> u64 {
    job.size + FILE_OVERHEAD
}

/// Terrains take far longer than their size suggests.
fn alone_weight(job: &Job) -> u64 {
    if has_extension(job, "wrp") {
        u64::MAX
    } else {
        weight(job)
    }
}

fn has_extension(job: &Job, extension: &str) -> bool {
    job.file
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(extension))
}

/// Starts binarize at most once per worker, with an equal share for each.
fn plan_slow_start(jobs: Vec<Job>, workers: usize) -> Vec<(u64, Vec<Job>)> {
    let (alone, mut jobs): (Vec<Job>, Vec<Job>) = jobs.into_iter().partition(is_terrain);
    let total: u64 = jobs.iter().map(weight).sum();
    let count = (total / MIN_SLOW_START_BATCH).clamp(1, workers.max(1) as u64);
    let mut batches: Vec<(u64, Vec<Job>)> = (0..count).map(|_| (0, Vec::new())).collect();
    jobs.sort_by_key(|job| std::cmp::Reverse(weight(job)));
    for job in jobs {
        let lightest = batches.iter_mut().min_by_key(|(weight, _)| *weight);
        let (batch_weight, batch) = lightest.expect("there is at least one batch");
        *batch_weight += weight(&job);
        batch.push(job);
    }
    batches.retain(|(_, batch)| !batch.is_empty());
    batches.extend(alone.into_iter().map(|job| (alone_weight(&job), vec![job])));
    batches
}

fn plan_fast_start(mut jobs: Vec<Job>, workers: usize, batching: bool) -> Vec<(u64, Vec<Job>)> {
    let total: u64 = jobs.iter().map(weight).sum();
    let limit = (total / (workers as u64 * 4)).clamp(MIN_BATCH, MAX_BATCH);
    // Files in the same folder tend to share materials, which binarize then loads once.
    jobs.sort_by(|a, b| a.file.cmp(&b.file));

    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut batch_weight = 0;
    for job in jobs {
        let weight = weight(&job);
        if !batching || is_terrain(&job) || weight >= limit {
            batches.push((alone_weight(&job), vec![job]));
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
    batches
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
            .chain(&found.binarized)
            .map(|job| &job.file)
            .chain(&found.others)
            .cloned()
            .collect();
        // The encoding binarize expects in the list is unknown. A drive root has no
        // file name, and binarize may spell the paths below it differently.
        let is_ascii = entries
            .iter()
            .all(|e| e.to_str().is_some_and(str::is_ascii));
        if !source.is_dir() || !is_ascii || source.file_name().is_none() {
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
            order: 0,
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
            names(&plan(jobs(), 8, true, Start::Fast)),
            [
                vec!["map.wrp"],
                vec!["big.p3d"],
                vec!["a.rtm", "b.p3d"],
                vec!["c.p3d"]
            ]
        );
        assert!(
            plan(jobs(), 8, false, Start::Slow)
                .iter()
                .all(|batch| batch.len() == 1)
        );
    }

    #[test]
    fn starts_once_per_worker_if_slow() {
        let options = |option: &str| [OsString::from("-always"), option.into()];
        assert!(starts_slowly(&options("-addon=P:")));
        assert!(!starts_slowly(&options("-silent")));
        assert!(is_addon_option(OsStr::new("-Addon=P:")));
        assert!(!is_addon_option(OsStr::new("-addons=P:")));

        let jobs = |size| {
            let mut jobs: Vec<Job> = (0..40).map(|i| job(&format!("{i}.p3d"), size)).collect();
            jobs.push(job("map.wrp", 10));
            jobs
        };
        let sizes = |size| -> Vec<usize> {
            let batches = plan(jobs(size), 4, true, Start::Slow);
            batches.iter().map(Vec::len).collect()
        };
        assert_eq!(sizes(10 * MB), [1, 10, 10, 10, 10]);
        assert_eq!(sizes(MB), [1, 40]);
    }

    #[test]
    fn keeps_models_apart_when_skipping_configs() {
        let jobs = || {
            vec![
                job("a.p3d", MB),
                job("a.rtm", MB),
                job("b.p3d", MB),
                job("b.rtm", MB),
                job("map.wrp", 10),
            ]
        };
        for slow_animations in [true, false] {
            let start = Start::SkipConfigs { slow_animations };
            assert_eq!(
                names(&plan(jobs(), 8, true, start)),
                [
                    vec!["map.wrp"],
                    vec!["a.rtm", "b.rtm"],
                    vec!["a.p3d", "b.p3d"]
                ]
            );
        }
        // Splitting up this little is not worth another slow start.
        let animations = || (0..10).map(|i| job(&format!("{i}.rtm"), 3 * MB)).collect();
        let count = |slow_animations| {
            plan(
                animations(),
                8,
                true,
                Start::SkipConfigs { slow_animations },
            )
            .len()
        };
        assert_eq!((count(true), count(false)), (1, 10));
    }

    #[test]
    fn skips_configs_by_file_type() {
        let drive =
            std::env::temp_dir().join(format!("binarize-workers-configs-{}", std::process::id()));
        let options = [
            OsString::from("-silent"),
            format!("-addon={}\\", drive.display()).into(),
        ];
        let run = |file, configs: &str| skip_configs(&options, &[job(file, 1)], configs);
        let limited = |folder: &str| {
            let addon = format!("-addon={}\\{folder}", drive.display());
            vec![options[0].clone(), addon.into()]
        };
        let skeletons = r"a3\characters_f";
        fs::create_dir_all(drive.join(skeletons)).unwrap();
        fs::create_dir_all(drive.join(r"mod\empty")).unwrap();
        fs::write(drive.join(skeletons).join("config.bin"), "").unwrap();
        let full_path = drive.join("a3").display().to_string();

        let animations = [
            (skeletons, limited(skeletons)),
            ("/a3/characters_f/", limited(skeletons)),
            // The config is in a subfolder.
            ("a3", limited("a3")),
            (&full_path, limited("a3")),
            // Without a config, animations keep loading everything.
            (r"mod\empty", options.to_vec()),
            ("missing", options.to_vec()),
        ]
        .map(|(configs, expected)| (configs, run("a.RTM", configs), expected));
        let slow = [skeletons, "missing"].map(|configs| has_slow_animations(&options, configs));
        fs::remove_dir_all(&drive).unwrap();

        for (configs, actual, expected) in animations {
            assert_eq!(actual, expected, "{configs}");
        }
        assert_eq!(slow, [false, true]);
        assert_eq!(run("a.wrp", skeletons), options);
        assert_eq!(run("a.p3d", skeletons), options[..1]);
    }

    #[test]
    fn splits_failed_batches() {
        let sizes = |files: usize, parts| -> Vec<usize> {
            let batch = (0..files).map(|_| job("a.p3d", 1)).collect();
            split(batch, parts).iter().map(|b| b.jobs.len()).collect()
        };
        assert_eq!(sizes(9, 4), [3, 3, 3]);
        assert_eq!(sizes(2, 32), [1, 1]);
        assert_eq!(sizes(5, 1), [3, 2]);
    }

    #[test]
    fn leaves_out_the_file_it_crashed_on() {
        let dir =
            std::env::temp_dir().join(format!("binarize-workers-crash-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Run on these files, with output for the first ones in binarize's order.
        let after =
            |files: &[&str], converted: &[&str], keep_converted, stuck| -> Vec<Vec<String>> {
                let started = SystemTime::now() - std::time::Duration::from_secs(5);
                for file in files {
                    // As left by a crash.
                    fs::write(dir.join(file), "").unwrap();
                }
                for file in converted {
                    fs::write(dir.join(file), "p3d").unwrap();
                }
                let jobs = files.iter().enumerate().map(|(order, file)| Job {
                    out_dir: dir.clone(),
                    order,
                    ..job(file, 1)
                });
                let mut batch = Batch::from(jobs.collect::<Vec<_>>());
                batch.crashed_at = Some(converted.len());
                batch.stuck = stuck;
                let batches = after_crash(batch, started, keep_converted, 2);
                let name = |job: &Job| job.file.display().to_string();
                batches
                    .iter()
                    .map(|b| b.jobs.iter().map(name).collect())
                    .collect()
            };
        let files = ["a.p3d", "b.p3d", "c.p3d", "z.rtm"];
        let textures = after(&files, &["z.rtm", "a.p3d"], true, 0);
        let models_only = after(&files, &["z.rtm", "a.p3d"], false, 0);
        let last = after(&files[..2], &["a.p3d"], false, 0);
        let odd = after(&files, &["b.p3d"], true, 0);
        let stuck = after(&files, &[], true, MAX_STUCK);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(textures, [vec!["z.rtm", "a.p3d", "c.p3d"], vec!["b.p3d"]]);
        assert_eq!(models_only, [vec!["c.p3d"], vec!["b.p3d"]]);
        assert_eq!(last, [vec!["b.p3d"]]);
        assert_eq!(odd, [vec!["b.p3d", "c.p3d"], vec!["z.rtm", "a.p3d"]]);
        assert_eq!(odd, stuck);
    }

    #[test]
    fn excludes_everything_else() {
        // Has to be a folder that exists, and "src" does when tests are run.
        let source = Path::new("src");
        let found = Found {
            jobs: vec![job(r"m\a.p3d", 1), job(r"m\b.p3d", 1)],
            binarized: vec![job(r"m\c.p3d", 1)],
            others: vec![r"m\out\*".into()],
        };
        let lists = ExcludeLists::new(source, &found).unwrap().unwrap();
        let option = lists.option(&found.jobs[..1], 0).unwrap();
        let path = option.to_str().unwrap().strip_prefix("-exclude=").unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "m\\b.p3d\r\nm\\c.p3d\r\nm\\out\\*\r\n"
        );
        assert!(
            ExcludeLists::new(Path::new(r"P:\"), &found)
                .unwrap()
                .is_none()
        );
    }
}
