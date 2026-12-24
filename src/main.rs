mod batch;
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
use std::time::Instant;

use batch::ExcludeLists;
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
    match run(&cli) {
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
fn run(cli: &Cli) -> Result<i32, String> {
    let exe = find_binarize(cli.binarize.as_deref())?;

    // Texture headers are collected into one file per run, so it can't be split up.
    if cli.is_texheader() {
        // binarize silently writes nothing if the folder is missing.
        std::fs::create_dir_all(&cli.destination)
            .map_err(|e| format!("cannot create {}: {e}", cli.destination.display()))?;
        let status = Command::new(&exe)
            .args(&cli.options)
            .arg(&cli.source)
            .arg(&cli.destination)
            .args(&cli.wildcard)
            .status()
            .map_err(|e| format!("cannot run {}: {e}", exe.display()))?;
        return Ok(status.code().unwrap_or(1));
    }

    let recurse = !cli.has_flag("-norecurse");
    let found = discover::find_jobs(
        &cli.source,
        &cli.destination,
        cli.wildcard.as_deref(),
        recurse,
    )
    .map_err(|e| format!("cannot read source: {e}"))?;
    let total = found.jobs.len();
    if total == 0 {
        eprintln!("No p3d, rtm or wrp files found in {}", cli.source.display());
        return Ok(0);
    }

    let exclude_lists = ExcludeLists::new(&cli.source, &found)
        .map_err(|e| format!("cannot use the temporary folder: {e}"))?;
    let staging =
        Staging::new(&cli.options).map_err(|e| format!("cannot use the textures folder: {e}"))?;
    let workers = cli
        .jobs
        .unwrap_or_else(|| thread::available_parallelism().map_or(1, usize::from));
    let batches = batch::plan(found.jobs, workers, exclude_lists.is_some());
    // Not limited to the number of batches, as failed ones are split up.
    let workers = workers.min(total);
    eprintln!(
        "Binarizing {total} files in {} batches with up to {workers} workers",
        batches.len()
    );

    let started = Instant::now();
    let queue = Mutex::new(Queue {
        waiting: batches.into(),
        running: 0,
    });
    let changed = Condvar::new();
    let progress = Mutex::new(Progress {
        total,
        ..Default::default()
    });
    thread::scope(|scope| {
        for worker in 0..workers {
            let binarize = Binarize {
                exe: &exe,
                cli,
                options: match &staging {
                    Some(staging) => staging.worker_options(&cli.options, worker),
                    None => cli.options.clone(),
                },
                exclude_lists: exclude_lists.as_ref(),
                worker,
            };
            let (queue, changed, progress) = (&queue, &changed, &progress);
            scope.spawn(move || {
                while let Some(mut batch) = next_batch(queue, changed) {
                    let started = Instant::now();
                    let result = binarize.run(&batch);
                    let seconds = started.elapsed().as_secs_f32();
                    let failed = !result.as_ref().is_ok_and(|output| output.status.success());

                    let mut retry = Vec::new();
                    if failed && batch.len() > 1 {
                        // One bad file can stop the whole batch, so narrow it down.
                        eprintln!(
                            "A batch of {} files failed, retrying in two halves",
                            batch.len()
                        );
                        let half = batch.split_off(batch.len() / 2);
                        retry = vec![batch, half];
                    } else {
                        progress.lock().unwrap().report(&batch, result, seconds);
                    }
                    let mut queue = queue.lock().unwrap();
                    queue.waiting.extend(retry);
                    queue.running -= 1;
                    changed.notify_all();
                }
            });
        }
    });

    let merged = staging.map_or(Ok(()), Staging::merge);

    let Progress {
        failed, skipped, ..
    } = progress.into_inner().unwrap();
    eprintln!(
        "Done in {:.1}s: {} succeeded, {} failed{}",
        started.elapsed().as_secs_f32(),
        total - failed.len() - skipped,
        failed.len(),
        if skipped > 0 {
            format!(", {skipped} skipped by binarize")
        } else {
            String::new()
        }
    );
    for (file, reason, _) in &failed {
        eprintln!("  {}: {reason}", file.display());
    }
    merged.map_err(|e| format!("cannot collect textures: {e}"))?;
    Ok(failed.first().map_or(0, |(_, _, code)| *code))
}

struct Queue {
    waiting: VecDeque<Vec<Job>>,
    running: usize,
}

/// Waits for a batch, or returns `None` once all are done. A running batch can still
/// add work, by failing.
fn next_batch(queue: &Mutex<Queue>, changed: &Condvar) -> Option<Vec<Job>> {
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
        command.args(&self.options);
        match (batch, self.exclude_lists) {
            ([_, _, ..], Some(lists)) => {
                command
                    .arg(lists.option(batch, self.worker)?)
                    .arg(&self.cli.source)
                    .arg(&self.cli.destination);
            }
            _ => {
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
    /// Files binarize left out without an error, such as those in the user's `-exclude`.
    skipped: usize,
    /// File, reason and exit code.
    failed: Vec<(PathBuf, String, i32)>,
}

impl Progress {
    /// Prints a finished batch in one piece, so output of parallel ones is not mixed.
    fn report(&mut self, batch: &[Job], result: io::Result<process::Output>, seconds: f32) {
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
            Path::new(&dir).join("binarize.exe")
        }
    };
    if exe.is_file() {
        Ok(exe)
    } else {
        Err(format!("{} does not exist", exe.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
