mod cli;
mod discover;
mod textures;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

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
    let jobs = discover::find_jobs(
        &cli.source,
        &cli.destination,
        cli.wildcard.as_deref(),
        recurse,
    )
    .map_err(|e| format!("cannot read source: {e}"))?;
    if jobs.is_empty() {
        eprintln!("No p3d, rtm or wrp files found in {}", cli.source.display());
        return Ok(0);
    }

    let workers = cli
        .jobs
        .unwrap_or_else(|| thread::available_parallelism().map_or(1, usize::from))
        .min(jobs.len());
    eprintln!("Binarizing {} files with {workers} workers", jobs.len());

    let staging =
        Staging::new(&cli.options).map_err(|e| format!("cannot use the textures folder: {e}"))?;

    let started = Instant::now();
    let next = AtomicUsize::new(0);
    let progress = Mutex::new(Progress::default());
    thread::scope(|scope| {
        for worker in 0..workers {
            let mut options = match &staging {
                Some(staging) => staging.worker_options(&cli.options, worker),
                None => cli.options.clone(),
            };
            // Without this the file name would also match files in subfolders.
            if recurse {
                options.push("-norecurse".into());
            }
            let (exe, jobs, next, progress) = (&exe, &jobs, &next, &progress);
            scope.spawn(move || {
                while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let job_started = Instant::now();
                    let result = binarize(exe, &options, job);
                    let seconds = job_started.elapsed().as_secs_f32();
                    progress
                        .lock()
                        .unwrap()
                        .report(job, result, seconds, jobs.len());
                }
            });
        }
    });

    let merged = staging.map_or(Ok(()), Staging::merge);

    let failed = progress.into_inner().unwrap().failed;
    eprintln!(
        "Done in {:.1}s: {} succeeded, {} failed",
        started.elapsed().as_secs_f32(),
        jobs.len() - failed.len(),
        failed.len()
    );
    for (file, reason, _) in &failed {
        eprintln!("  {}: {reason}", file.display());
    }
    merged.map_err(|e| format!("cannot collect textures: {e}"))?;
    Ok(failed.first().map_or(0, |(_, _, code)| *code))
}

/// Converts one file, returning everything binarize printed.
fn binarize(exe: &Path, options: &[OsString], job: &Job) -> io::Result<process::Output> {
    Command::new(exe)
        .args(options)
        .arg(job.file.parent().unwrap_or(&job.file))
        .arg(&job.out_dir)
        .arg(job.file.file_name().unwrap_or_default())
        .stdin(Stdio::null())
        .output()
}

#[derive(Default)]
struct Progress {
    done: usize,
    /// File, reason and exit code.
    failed: Vec<(PathBuf, String, i32)>,
}

impl Progress {
    /// Prints a finished job in one piece, so output of parallel jobs is not mixed.
    fn report(
        &mut self,
        job: &Job,
        result: io::Result<process::Output>,
        seconds: f32,
        total: usize,
    ) {
        self.done += 1;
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
        let status = if failure.is_some() { "FAILED" } else { "ok" };
        eprintln!(
            "[{}/{total}] {status} {} ({seconds:.1}s)",
            self.done,
            job.file.display()
        );
        if let Some((reason, code)) = failure {
            self.failed.push((job.file.clone(), reason, code));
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
