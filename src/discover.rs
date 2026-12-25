//! Finds the files to binarize.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const EXTENSIONS: [&str; 3] = ["p3d", "rtm", "wrp"];

#[derive(Debug, Clone)]
pub struct Job {
    pub file: PathBuf,
    /// Folder the converted file is written to.
    pub out_dir: PathBuf,
    pub size: u64,
    /// Position in the order in which binarize visits files: subfolders come first.
    pub order: usize,
}

#[derive(Debug, Default)]
pub struct Found {
    pub jobs: Vec<Job>,
    /// Models that are already binarized, in a version that binarize can't read.
    pub binarized: Vec<Job>,
    /// Paths and patterns binarize would also pick up if run on the whole source.
    pub others: Vec<PathBuf>,
}

/// Finds the files that match `wildcard`.
pub fn find_jobs(
    source: &Path,
    destination: &Path,
    wildcard: Option<&str>,
    recurse: bool,
) -> io::Result<Found> {
    let mut found = Found::default();
    if source.is_file() {
        found.add(
            source.into(),
            destination,
            fs::metadata(source)?.len(),
            wildcard,
        );
        return Ok(found);
    }

    let walk = Walk {
        // Missing until the first run; there is nothing to skip in that case.
        skip: fs::canonicalize(destination).ok(),
        wildcard,
        recurse,
    };
    walk.visit(source, destination, &mut Vec::new(), &mut found)?;
    Ok(found)
}

impl Found {
    fn add(&mut self, file: PathBuf, out_dir: &Path, size: u64, wildcard: Option<&str>) {
        if !is_supported(&file) {
            return;
        }
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        if wildcard.is_none_or(|w| wildcard_match(w, &name)) {
            let jobs = if is_binarized(&file) {
                &mut self.binarized
            } else {
                &mut self.jobs
            };
            jobs.push(Job {
                file,
                out_dir: out_dir.into(),
                size,
                order: jobs.len(),
            });
        } else {
            self.others.push(file);
        }
    }
}

struct Walk<'a> {
    /// Destination folder, so that earlier output inside source is not picked up.
    skip: Option<PathBuf>,
    wildcard: Option<&'a str>,
    recurse: bool,
}

impl Walk<'_> {
    /// `ancestors` holds the real paths of the folders above `dir`. Junctions are
    /// common in mod folders and are followed, except when they form a cycle.
    fn visit(
        &self,
        dir: &Path,
        out_dir: &Path,
        ancestors: &mut Vec<PathBuf>,
        found: &mut Found,
    ) -> io::Result<()> {
        let with_path = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", dir.display()));

        let real = fs::canonicalize(dir).map_err(with_path)?;
        if ancestors.contains(&real) || (!ancestors.is_empty() && self.skip.as_ref() == Some(&real))
        {
            found.others.push(dir.join("*"));
            return Ok(());
        }
        ancestors.push(real);
        let mut files = Vec::new();
        for entry in fs::read_dir(dir).map_err(with_path)? {
            let entry = entry.map_err(with_path)?;
            let path = entry.path();
            // Unlike DirEntry::metadata this follows links; dangling ones are ignored.
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if self.recurse {
                    self.visit(&path, &out_dir.join(entry.file_name()), ancestors, found)?;
                }
            } else {
                files.push((path, meta.len()));
            }
        }
        for (path, size) in files {
            found.add(path, out_dir, size, self.wildcard);
        }
        ancestors.pop();
        Ok(())
    }
}

/// Whether a model is already binarized, in a version that binarize can't read. It does
/// convert old ones: 58 works and 73, that of Arma 3, does not. None in between were at
/// hand to try, so those are left to binarize.
fn is_binarized(file: &Path) -> bool {
    let mut header = [0; 8];
    fs::File::open(file).is_ok_and(|mut f| f.read_exact(&mut header).is_ok())
        && header.starts_with(b"ODOL")
        && u32::from_le_bytes([header[4], header[5], header[6], header[7]]) >= 73
}

fn is_supported(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| EXTENSIONS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// Case-insensitive match where `*` is any run of characters and `?` any single one.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n) = (0, 0);
    // Position after the last `*`, and where in the name it stopped matching.
    let mut star = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                p += 1;
                star = Some((p, n));
            }
            Some(&c) if c == '?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((after, matched)) => {
                    p = after;
                    n = matched + 1;
                    star = Some((after, n));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        for (pattern, name, expected) in [
            ("*", "a.p3d", true),
            ("*.P3D", "Tank.p3d", true),
            ("t?nk*.p3d", "tank_01.p3d", true),
            ("*a*b.p3d", "xaabab.p3d", true),
            ("a.p3d", "aa.p3d", false),
            ("*.rtm", "a.p3d", false),
            ("a?.p3d", "a.p3d", false),
        ] {
            assert_eq!(
                wildcard_match(pattern, name),
                expected,
                "{pattern} vs {name}"
            );
        }
    }

    #[test]
    fn only_recognizes_binarized_models_binarize_cannot_read() {
        let file =
            std::env::temp_dir().join(format!("binarize-workers-odol-{}.p3d", std::process::id()));
        for (content, expected) in [
            (&b"ODOL\x3a\0\0\0"[..], false), // 58
            (b"ODOL\x49\0\0\0", true),       // 73
            (b"ODOL\x4b\0\0\0", true),       // 75
            (b"MLOD\x49\0\0\0", false),
            (b"ODOL", false),
        ] {
            fs::write(&file, content).unwrap();
            assert_eq!(is_binarized(&file), expected, "{content:?}");
        }
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn finds_supported_files_and_mirrors_folders() {
        let root =
            std::env::temp_dir().join(format!("binarize-workers-test-{}", std::process::id()));
        let src = root.join("src");
        let out = src.join("out");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(src.join("a.P3D"), "1").unwrap();
        fs::write(src.join("sub/b.rtm"), "123").unwrap();
        fs::write(src.join("sub/c.wrp"), "12").unwrap();
        fs::write(src.join("sub/d.paa"), "12").unwrap();
        fs::write(out.join("a.p3d"), "old output").unwrap();
        fs::write(src.join("sub/e.p3d"), b"ODOL\x49\0\0\0...").unwrap();

        let found = |source: &Path, wildcard, recurse| -> Vec<(PathBuf, PathBuf)> {
            let jobs = find_jobs(source, &out, wildcard, recurse).unwrap();
            let mut jobs = jobs.jobs;
            jobs.sort_by_key(|job| std::cmp::Reverse(job.size));
            jobs.into_iter().map(|j| (j.file, j.out_dir)).collect()
        };
        let a = (src.join("a.P3D"), out.clone());
        let b = (src.join("sub").join("b.rtm"), out.join("sub"));
        let c = (src.join("sub").join("c.wrp"), out.join("sub"));
        let all = found(&src, None, true);
        let top = found(&src, None, false);
        let rtm = found(&src, Some("*.rtm"), true);
        let single = found(&a.0, None, true);
        let binarized = find_jobs(&src, &out, None, true).unwrap().binarized;
        fs::remove_dir_all(&root).unwrap();

        assert_eq!(all, [b.clone(), c, a.clone()]);
        assert_eq!(top, std::slice::from_ref(&a));
        assert_eq!(rtm, [b]);
        assert_eq!(single, [a]);
        assert_eq!(binarized.len(), 1);
        assert_eq!(binarized[0].file, src.join("sub").join("e.p3d"));
    }
}
