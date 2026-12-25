mod batch;
mod binarized;
mod cli;
mod discover;
mod textures;

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Instant, SystemTime};

use batch::{Batch, ExcludeLists, Start};
use binarized::Excluded;
use cli::Cli;
use discover::Job;
use textures::Staging;
use winreg::RegKey;
use winreg::enums::HKEY_CURRENT_USER;

fn main() {
    let mut cli = Cli::parse(std::env::args_os().skip(1), |name| std::env::var_os(name))
        .unwrap_or_else(|e| {
            eprintln!("error: {e}\n\n{}", cli::USAGE);
            process::exit(1);
        });
    if cli.help {
        println!("{}", cli::USAGE);
        return;
    }
    cli.source = clean_path(&cli.source);
    cli.destination = clean_path(&cli.destination);
    let result = find_binarize(cli.binarize.as_deref()).and_then(|exe| {
        correct_binpath(&mut cli.options, &exe);
        run(&exe, &cli)
    });
    match result {
        Ok(code) => process::exit(code),
        Err(e) => {
            eprintln!("error: {e}");
            process::exit(1);
        }
    }
}

/// Rewrites a path into a form binarize can open: it fails on `.`, `..` and forward
/// slashes. Relative paths stay relative where possible, since they may be meant to
/// match in-game paths.
fn clean_path(path: &Path) -> PathBuf {
    let clean: PathBuf = path
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    let has_parent_dir = clean.components().any(|c| c == Component::ParentDir);
    // A file needs a folder in front of it, as binarize takes the two separately.
    let is_bare_file = clean.parent() == Some(Path::new("")) && clean.is_file();
    if has_parent_dir || is_bare_file || clean.as_os_str().is_empty() {
        std::path::absolute(path).unwrap_or(clean)
    } else {
        clean
    }
}

/// Returns the exit code: 0, or that of the first binarize process that failed.
fn run(exe: &Path, cli: &Cli) -> Result<i32, String> {
    // Texture headers are collected into one file per run, so it can't be split up.
    if cli.is_texheader() {
        return run_once(exe, cli);
    }

    let recurse = !cli.has_flag("-norecurse");
    let mut found = discover::find_jobs(
        &cli.source,
        &cli.destination,
        cli.wildcard.as_deref(),
        recurse,
    )
    .map_err(|e| format!("cannot read source: {e}"))?;
    let total = found.jobs.len() + found.binarized.len();
    if total == 0 {
        eprintln!("No p3d, rtm or wrp files found in {}", cli.source.display());
        // An addon without models can still have a stringtable for binarize to convert.
        return if cli.source.is_dir() {
            run_once(exe, cli)
        } else {
            Ok(0)
        };
    }

    let mut progress = Progress {
        total,
        ..Default::default()
    };
    progress.copy(&found.binarized, &Excluded::new(&cli.options), &cli.source);

    let exclude_lists = ExcludeLists::new(&cli.source, &found)
        .map_err(|e| format!("cannot use the temporary folder: {e}"))?;
    // Not limited to the number of batches, as failed ones are split up.
    let workers = cli
        .jobs
        .unwrap_or_else(|| thread::available_parallelism().map_or(1, usize::from))
        .clamp(1, found.jobs.len().max(1));
    let staging = Staging::new(&cli.options, workers)
        .map_err(|e| format!("cannot use the textures folder: {e}"))?;
    let start = match batch::starts_slowly(&cli.options) {
        false => Start::Fast,
        true if cli.skip_model_configs => Start::SkipConfigs {
            slow_animations: batch::has_slow_animations(&cli.options, &cli.rtm_configs),
        },
        true => Start::Slow,
    };
    let has_wrong_folder = start
        == Start::SkipConfigs {
            slow_animations: true,
        }
        && cli.rtm_configs != cli::RTM_CONFIGS;
    if has_wrong_folder && found.jobs.iter().any(batch::is_animation) {
        eprintln!(
            "warning: no config found in {}, so animations load all configs",
            cli.rtm_configs
        );
    }
    let mut batches = batch::plan(found.jobs.clone(), workers, exclude_lists.is_some(), start);
    if batches.is_empty() && exclude_lists.is_some() {
        // Everything was copied, but there can still be a stringtable to convert.
        batches.push(Vec::new());
    }
    eprintln!(
        "Binarizing {} files in {} batches with up to {workers} workers",
        found.jobs.len(),
        batches.len()
    );

    let started = Instant::now();
    let pool = |staging, workers| Pool {
        exe,
        cli,
        staging,
        exclude_lists: exclude_lists.as_ref(),
        workers,
        // Each round of narrowing down a failure costs a start.
        split_into: if start == Start::Slow { workers } else { 2 },
    };
    // Last, as binarize uses the converted models for terrains.
    let (terrains, models): (Vec<_>, Vec<_>) = batches
        .into_iter()
        .partition(|batch| batch.iter().any(batch::is_terrain));
    let mut progress = pool(staging.as_ref(), workers).run(models, progress);
    if !terrains.is_empty() {
        let workers = workers.min(terrains.len());
        if let Some(staging) = &staging {
            staging
                .share_models(workers)
                .map_err(|e| format!("cannot use the converted models: {e}"))?;
        }
        progress = pool(staging.as_ref(), workers).run(terrains, progress);
    }

    if let Some(staging) = &staging {
        found
            .jobs
            .retain(|job| !progress.failed.iter().any(|(file, ..)| *file == job.file));
        for texture in staging.lost(&found.jobs) {
            eprintln!("warning: binarize did not write the texture {texture}");
        }
    }

    let merged = staging.map_or(Ok(()), Staging::merge);

    let Progress {
        succeeded,
        failed,
        skipped,
        copied,
        ..
    } = progress;
    let count = |count, what| match count {
        0 => String::new(),
        _ => format!(", {count} {what}"),
    };
    eprintln!(
        "Done in {:.1}s: {succeeded} succeeded, {} failed{}{}",
        started.elapsed().as_secs_f32(),
        failed.len(),
        count(copied, "already binarized and copied"),
        count(skipped, "skipped by binarize"),
    );
    for (file, reason, _) in &failed {
        eprintln!("  {}: {reason}", file.display());
    }
    merged.map_err(|e| format!("cannot collect textures: {e}"))?;
    Ok(failed.first().map_or(0, |(_, _, code)| *code))
}

/// Runs binarize a single time on the whole source.
fn run_once(exe: &Path, cli: &Cli) -> Result<i32, String> {
    // binarize silently writes nothing if the folder is missing.
    std::fs::create_dir_all(&cli.destination)
        .map_err(|e| format!("cannot create {}: {e}", cli.destination.display()))?;
    let status = Command::new(exe)
        .args(
            cli.options
                .iter()
                .filter(|option| !(cli.skip_model_configs && batch::is_addon_option(option))),
        )
        .arg(&cli.source)
        .arg(&cli.destination)
        .args(&cli.wildcard)
        .status()
        .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
    Ok(status.code().unwrap_or(1))
}

/// Runs batches on several workers.
struct Pool<'a> {
    exe: &'a Path,
    cli: &'a Cli,
    staging: Option<&'a Staging>,
    exclude_lists: Option<&'a ExcludeLists>,
    workers: usize,
    /// Number of parts a failed batch is split into.
    split_into: usize,
}

impl Pool<'_> {
    /// Converts all `batches` and adds the results to `progress`.
    fn run(&self, batches: Vec<Vec<Job>>, progress: Progress) -> Progress {
        let queue = Mutex::new(Queue {
            waiting: batches.into_iter().map(Batch::from).collect(),
            running: 0,
        });
        let changed = Condvar::new();
        let progress = Mutex::new(progress);
        thread::scope(|scope| {
            for worker in 0..self.workers {
                let binarize = Binarize {
                    exe: self.exe,
                    cli: self.cli,
                    options: match self.staging {
                        Some(staging) => staging.worker_options(&self.cli.options, worker),
                        None => self.cli.options.clone(),
                    },
                    exclude_lists: self.exclude_lists,
                    worker,
                };
                let (queue, changed, progress) = (&queue, &changed, &progress);
                scope.spawn(move || {
                    while let Some(batch) = next_batch(queue, changed) {
                        let (started, start_time) = (Instant::now(), SystemTime::now());
                        let result = binarize.run(&batch.jobs);
                        let seconds = started.elapsed().as_secs_f32();
                        let failed = !result.as_ref().is_ok_and(|output| output.status.success());

                        let mut retry = Vec::new();
                        if failed && batch.jobs.len() > 1 {
                            // One bad file stops the whole batch.
                            let count = batch.jobs.len();
                            // Textures are only written after the last model.
                            let keep = self.staging.is_some();
                            retry = batch::after_crash(batch, start_time, keep, self.split_into);
                            eprintln!(
                                "A batch of {count} files failed, retrying in {} parts",
                                retry.len()
                            );
                        } else {
                            progress.lock().unwrap().report(
                                &batch.jobs,
                                result,
                                seconds,
                                &self.cli.source,
                            );
                        }
                        let mut queue = queue.lock().unwrap();
                        queue.waiting.extend(retry);
                        queue.running -= 1;
                        changed.notify_all();
                    }
                });
            }
        });
        progress.into_inner().unwrap()
    }
}

struct Queue {
    waiting: VecDeque<Batch>,
    running: usize,
}

/// Waits for a batch, or returns `None` once all are done. A running batch can still
/// add work, by failing.
fn next_batch(queue: &Mutex<Queue>, changed: &Condvar) -> Option<Batch> {
    let queue = queue.lock().unwrap();
    let mut queue = changed
        .wait_while(queue, |queue| queue.waiting.is_empty() && queue.running > 0)
        .unwrap();
    let batch = queue.waiting.pop_front()?;
    queue.running += 1;
    Some(batch)
}

/// Runs binarize for one worker.
struct Binarize<'a> {
    exe: &'a Path,
    cli: &'a Cli,
    options: Vec<OsString>,
    exclude_lists: Option<&'a ExcludeLists>,
    worker: usize,
}

impl Binarize<'_> {
    /// Converts the files in `batch`, returning everything binarize printed.
    fn run(&self, batch: &[Job]) -> io::Result<process::Output> {
        let mut command = Command::new(self.exe);
        if self.cli.skip_model_configs {
            command.args(batch::skip_configs(
                &self.options,
                batch,
                &self.cli.rtm_configs,
            ));
        } else {
            command.args(&self.options);
        }
        match self.exclude_lists {
            // Also for single files, as binarize only converts the stringtable of an
            // addon when it is run on the whole folder.
            Some(lists) => {
                command
                    .arg(lists.option(batch, self.worker)?)
                    .arg(&self.cli.source)
                    .arg(&self.cli.destination);
            }
            None => {
                let job = &batch[0];
                // Without this the file name would also match files in subfolders.
                if !self.cli.has_flag("-norecurse") {
                    command.arg("-norecurse");
                }
                command
                    .arg(job.file.parent().unwrap_or(&job.file))
                    .arg(&job.out_dir)
                    .arg(job.file.file_name().unwrap_or_default());
            }
        }
        command.stdin(Stdio::null()).output()
    }
}

#[derive(Default)]
struct Progress {
    total: usize,
    done: usize,
    succeeded: usize,
    /// Files binarize left out without an error, such as those in the user's `-exclude`.
    skipped: usize,
    /// Models that were already binarized.
    copied: usize,
    /// File, reason and exit code.
    failed: Vec<(PathBuf, String, i32)>,
}

impl Progress {
    /// Copies models that are already binarized, except for `excluded` ones.
    fn copy(&mut self, models: &[Job], excluded: &Excluded, source: &Path) {
        for job in models {
            self.done += 1;
            let (done, total, file) = (self.done, self.total, job.file.display());
            if excluded.contains(&job.file, source) {
                self.skipped += 1;
                eprintln!("[{done}/{total}] skipped {file}");
            } else if let Err(e) = binarized::copy(job) {
                self.failed
                    .push((job.file.clone(), format!("cannot copy: {e}"), 1));
                eprintln!("[{done}/{total}] FAILED {file}");
            } else {
                self.copied += 1;
                eprintln!("[{done}/{total}] copied {file}");
                eprintln!("warning: {file} is already binarized, so it was only copied");
            }
        }
    }

    /// Prints a finished batch in one piece, so output of parallel ones is not mixed.
    fn report(
        &mut self,
        batch: &[Job],
        result: io::Result<process::Output>,
        seconds: f32,
        source: &Path,
    ) {
        let failure = match &result {
            Ok(output) if output.status.success() => None,
            Ok(output) => Some((output.status.to_string(), output.status.code().unwrap_or(1))),
            Err(e) => Some((format!("cannot run binarize: {e}"), 1)),
        };
        if let Ok(output) = &result {
            // A closed pipe on our side should not stop the conversion.
            let _ = io::stdout().write_all(&output.stdout);
            let _ = io::stdout().flush();
            let _ = io::stderr().write_all(&output.stderr);
        }
        if let (true, Some((reason, code))) = (batch.is_empty(), &failure) {
            self.failed.push((source.into(), reason.clone(), *code));
        }
        let time = match batch.len() {
            1 => format!("{seconds:.1}s"),
            n => format!("batch of {n}, {seconds:.1}s"),
        };
        for job in batch {
            self.done += 1;
            let output = job.out_dir.join(job.file.file_name().unwrap_or_default());
            let status = if let Some((reason, code)) = &failure {
                self.failed.push((job.file.clone(), reason.clone(), *code));
                "FAILED"
            } else if output.exists() {
                self.succeeded += 1;
                "ok"
            } else {
                self.skipped += 1;
                "skipped"
            };
            eprintln!(
                "[{}/{}] {status} {} ({time})",
                self.done,
                self.total,
                job.file.display()
            );
        }
    }
}

fn find_binarize(explicit: Option<&Path>) -> Result<PathBuf, String> {
    let exe = match explicit {
        Some(exe) => exe.to_path_buf(),
        None => {
            let dir: OsString = RegKey::predef(HKEY_CURRENT_USER)
                .open_subkey(r"Software\Bohemia Interactive\binarize")
                .and_then(|key| key.get_value("path"))
                .map_err(|_| {
                    "binarize.exe not found: start Arma 3 Tools once so it registers itself, \
                     or use --binarize=<exe>"
                })?;
            // Not binarize_x64.exe, which takes about a third longer to load configs.
            Path::new(&dir).join("binarize.exe")
        }
    };
    if exe.is_file() {
        Ok(exe)
    } else {
        Err(format!("{} does not exist", exe.display()))
    }
}

/// Points `-binpath` at the folder of `exe` if the given one lacks binarize's own config.
/// AddonBuilder always passes the folder of the program it runs, which is the wrapper's.
fn correct_binpath(options: &mut [OsString], exe: &Path) {
    let has_config = |folder: &Path| {
        let bin = folder.join("bin");
        bin.join("config.bin").is_file() || bin.join("config.cpp").is_file()
    };
    let Some(folder) = std::path::absolute(exe)
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .filter(|folder| has_config(folder))
    else {
        return;
    };
    for option in options {
        let text = option.to_string_lossy();
        if let Some((name, value)) = text.split_once('=')
            && name.eq_ignore_ascii_case("-binpath")
            && !has_config(Path::new(value))
        {
            let mut corrected = OsString::from("-binpath=");
            corrected.push(&folder);
            *option = corrected;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrects_binpath_without_config() {
        let root = std::env::temp_dir().join(format!("binarize-workers-binpath-{}", process::id()));
        for folder in ["tools", "other"] {
            std::fs::create_dir_all(root.join(folder).join("bin")).unwrap();
            std::fs::write(root.join(folder).join(r"bin\config.cpp"), "").unwrap();
        }
        // A bin folder of something else.
        std::fs::create_dir_all(root.join(r"wrapper\bin")).unwrap();

        let option = |name: &str, folder: &str| {
            let mut option = OsString::from(name);
            option.push(root.join(folder));
            option
        };
        let corrected = |given: OsString, exe: &str| {
            let mut options = [OsString::from("-always"), given];
            correct_binpath(&mut options, &root.join(exe));
            assert_eq!(options[0], "-always");
            options[1].clone()
        };
        let exe = r"tools\binarize.exe";
        let tools = option("-binpath=", "tools");
        assert_eq!(corrected(option("-binpath=", "wrapper"), exe), tools);
        assert_eq!(corrected(option("-binPath=", "missing"), exe), tools);
        // Left alone: one that works, another option, and no config next to binarize.
        for (given, exe) in [
            (option("-binpath=", "other"), exe),
            (option("-addon=", "wrapper"), exe),
            (option("-binpath=", "wrapper"), r"empty\binarize.exe"),
        ] {
            assert_eq!(corrected(given.clone(), exe), given);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleans_paths() {
        let cwd = std::env::current_dir().unwrap();
        for (path, expected) in [
            (r"mod\models", PathBuf::from(r"mod\models")),
            (r".\mod\.\models\", PathBuf::from(r"mod\models")),
            ("mod/models", PathBuf::from(r"mod\models")),
            ("P:/mod", PathBuf::from(r"P:\mod")),
            (".", cwd.clone()),
            (r"..\mod", cwd.parent().unwrap().join("mod")),
            ("Cargo.toml", cwd.join("Cargo.toml")),
        ] {
            // Compared as text, because Path equality ignores separators.
            assert_eq!(
                clean_path(Path::new(path)).as_os_str(),
                expected.as_os_str(),
                "{path}"
            );
        }
    }
}
