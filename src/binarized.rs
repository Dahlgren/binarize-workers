//! Models that are already binarized for Arma 3. binarize can't read these: it stops at a
//! crash window, even with `-silent`. They are in their final form, so a copy will do.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;

use crate::discover::{Job, wildcard_match};

/// Copies a model to its output folder.
pub fn copy(job: &Job) -> io::Result<()> {
    fs::create_dir_all(&job.out_dir)?;
    let output = job.out_dir.join(job.file.file_name().unwrap_or_default());
    // Unlike fs::copy this leaves out attributes. A read-only output would fail to be
    // replaced by the next run.
    fs::write(output, fs::read(&job.file)?)
}

/// The files that the user's `-exclude` options leave out.
pub struct Excluded {
    lines: Vec<String>,
}

impl Excluded {
    pub fn new(options: &[OsString]) -> Self {
        let lists = options.iter().filter_map(|option| {
            let option = option.to_str()?;
            let (name, list) = option.split_once('=')?;
            // Like binarize, this ignores lists that don't exist. AddonBuilder always
            // passes one.
            let list = fs::read(list).ok()?;
            name.eq_ignore_ascii_case("-exclude")
                .then(|| String::from_utf8_lossy(&list).into_owned())
        });
        let lines = lists
            .flat_map(|list| list.lines().map(String::from).collect::<Vec<_>>())
            .filter(|line| !line.is_empty())
            .collect();
        Self { lines }
    }

    /// Whether `file` or a folder between it and `source` is on a list, either by name or
    /// by full path. The last part can have wildcards.
    pub fn contains(&self, file: &Path, source: &Path) -> bool {
        file.ancestors()
            .take_while(|path| *path != source)
            .any(|path| self.lines.iter().any(|line| matches(line, path)))
    }
}

fn matches(line: &str, path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let (folder, pattern) = match line.rsplit_once('\\') {
        Some((folder, pattern)) => (Some(folder), pattern),
        None => (None, line),
    };
    let in_folder = folder.is_none_or(|folder| {
        let parent = path.parent().unwrap_or(path).to_string_lossy();
        // The parent only ends with a backslash if it is a drive.
        parent.trim_end_matches('\\').to_lowercase() == folder.to_lowercase()
    });
    in_folder && wildcard_match(pattern, &name.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_the_same_files_as_binarize() {
        let source = Path::new(r"P:\mod\src");
        let files = ["a.p3d", "b.p3d", r"sub\a.p3d", r"sub\c.p3d"];
        // As observed with binarize itself.
        for (line, expected) in [
            (r"P:\mod\src\a.p3d", &files[..1]),
            (r"P:\MOD\SRC\A.P3D", &files[..1]),
            ("a.p3d", &["a.p3d", r"sub\a.p3d"]),
            ("*a.p3d", &["a.p3d", r"sub\a.p3d"]),
            ("*.p3d", &files),
            (r"P:\mod\src\sub", &files[2..]),
            (r"P:\mod\src\sub\*", &files[2..]),
            (r"P:\mod\src\sub\", &[]),
            (r"\mod\src\a.p3d", &[]),
            (r"sub\a.p3d", &[]),
            (r"*\sub\*", &[]),
            ("P:/mod/src/a.p3d", &[]),
            (r"  P:\mod\src\a.p3d", &[]),
            // Above the source.
            ("mod", &[]),
        ] {
            let excluded = Excluded {
                lines: vec![line.into()],
            };
            let left_out: Vec<&str> = files
                .into_iter()
                .filter(|file| excluded.contains(&source.join(file), source))
                .collect();
            assert_eq!(left_out, expected, "{line}");
        }
    }

    #[test]
    fn reads_exclude_options_and_copies() {
        let dir =
            std::env::temp_dir().join(format!("binarize-workers-copy-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let list = dir.join("exclude.lst");
        fs::write(&list, "a.p3d\r\n\r\nb.p3d").unwrap();
        let options = [
            OsString::from("-silent"),
            format!("-exclude={}", list.display()).into(),
            format!("-exclude={}", dir.join("missing.lst").display()).into(),
            // Not a list of files.
            format!("-textures={}", list.display()).into(),
        ];
        let lines = Excluded::new(&options).lines;

        let job = Job {
            file: list.clone(),
            out_dir: dir.join("new").join("folder"),
            size: 0,
            order: 0,
        };
        let copied = copy(&job).and_then(|()| fs::read(job.out_dir.join("exclude.lst")));
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(lines, ["a.p3d", "b.p3d"]);
        assert_eq!(copied.unwrap(), b"a.p3d\r\n\r\nb.p3d");
    }
}
