//! Command line parsing. The syntax is binarize's own, plus a few `--` options.

use std::ffi::OsString;
use std::path::PathBuf;

const JOBS_VARIABLE: &str = "BINARIZE_WORKERS_JOBS";
const BINARIZE_VARIABLE: &str = "BINARIZE_WORKERS_BINARIZE";

pub const USAGE: &str = "\
Runs binarize.exe in parallel on the .p3d, .rtm and .wrp files in a folder.

Usage:
binarize-workers [--jobs=<n>] [--binarize=<exe>] [binarize options] source destination [wildcard]

	--jobs=<n> how many binarize processes to run at once (default: number of logical CPUs)
	--binarize=<exe> binarize executable to run (default: the one installed with Arma 3 Tools)
	--help show this text

Environment variables, used when the option is not given:
	BINARIZE_WORKERS_JOBS=<n> same as --jobs
	BINARIZE_WORKERS_BINARIZE=<exe> same as --binarize

source is a folder or a single file. All options starting with a single dash are
passed to every binarize process unchanged.";

#[derive(Debug, Default, PartialEq)]
pub struct Cli {
    pub help: bool,
    pub jobs: Option<usize>,
    pub binarize: Option<PathBuf>,
    /// Options handed to binarize unchanged.
    pub options: Vec<OsString>,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub wildcard: Option<String>,
}

impl Cli {
    /// `variable` looks up an environment variable.
    pub fn parse(
        args: impl IntoIterator<Item = OsString>,
        variable: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, String> {
        let mut cli = Cli::default();
        let mut positional = Vec::new();

        for arg in args {
            let text = arg.to_string_lossy();
            if text == "--help" {
                cli.help = true;
                return Ok(cli);
            } else if let Some(n) = text.strip_prefix("--jobs=") {
                cli.jobs = Some(parse_jobs("--jobs", n)?);
            } else if let Some(exe) = text.strip_prefix("--binarize=") {
                cli.binarize = Some(exe.into());
            } else if text.starts_with("--") {
                return Err(format!("unknown option '{text}'"));
            } else if text.starts_with('-') {
                cli.options.push(arg);
            } else {
                positional.push(arg);
            }
        }

        // An empty variable counts as unset, as that is how cmd.exe users clear one.
        let variable = |name| variable(name).filter(|value| !value.is_empty());
        if cli.jobs.is_none()
            && let Some(n) = variable(JOBS_VARIABLE)
        {
            cli.jobs = Some(parse_jobs(JOBS_VARIABLE, &n.to_string_lossy())?);
        }
        if cli.binarize.is_none() {
            cli.binarize = variable(BINARIZE_VARIABLE).map(PathBuf::from);
        }

        if !(2..=3).contains(&positional.len()) {
            return Err(format!(
                "expected source, destination and an optional wildcard, got {} path arguments",
                positional.len()
            ));
        }
        let mut positional = positional.into_iter();
        cli.source = positional.next().unwrap().into();
        cli.destination = positional.next().unwrap().into();
        cli.wildcard = positional.next().map(|w| w.to_string_lossy().into_owned());
        Ok(cli)
    }

    /// Whether only texture headers are requested. binarize documents `-texheader`,
    /// but also accepts `-texheaders`, which is what AddonBuilder uses.
    pub fn is_texheader(&self) -> bool {
        self.has_flag("-texheader") || self.has_flag("-texheaders")
    }

    /// Whether a valueless binarize option such as `-norecurse` was given.
    pub fn has_flag(&self, flag: &str) -> bool {
        self.options.iter().any(|o| o.eq_ignore_ascii_case(flag))
    }
}

fn parse_jobs(name: &str, value: &str) -> Result<usize, String> {
    match value.trim().parse() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err(format!("{name} needs a positive number, got '{value}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, String> {
        parse_with(args, &[])
    }

    fn parse_with(args: &[&str], variables: &[(&str, &str)]) -> Result<Cli, String> {
        Cli::parse(args.iter().map(OsString::from), |name| {
            let (_, value) = variables.iter().find(|(n, _)| *n == name)?;
            Some(value.into())
        })
    }

    #[test]
    fn environment_variables_are_defaults() {
        let set = [
            (JOBS_VARIABLE, "6"),
            (BINARIZE_VARIABLE, r"C:\my tools\b.exe"),
        ];
        let cli = parse_with(&["a", "b"], &set).unwrap();
        assert_eq!(cli.jobs, Some(6));
        assert_eq!(cli.binarize, Some(r"C:\my tools\b.exe".into()));

        let cli = parse_with(&["--jobs=2", "--binarize=c.exe", "a", "b"], &set).unwrap();
        assert_eq!(cli.jobs, Some(2));
        assert_eq!(cli.binarize, Some("c.exe".into()));

        let empty = [(JOBS_VARIABLE, ""), (BINARIZE_VARIABLE, "")];
        assert_eq!(parse_with(&["a", "b"], &empty), parse(&["a", "b"]));

        let error = parse_with(&["a", "b"], &[(JOBS_VARIABLE, "many")]).unwrap_err();
        assert!(error.contains(JOBS_VARIABLE), "{error}");
    }

    #[test]
    fn separates_own_options_from_binarize_options() {
        let cli = parse(&[
            "--jobs=4",
            "-always",
            "-addon=P:\\my mod",
            "src",
            "out",
            "*.p3d",
        ])
        .unwrap();
        assert_eq!(cli.jobs, Some(4));
        assert_eq!(cli.options, ["-always", "-addon=P:\\my mod"]);
        assert_eq!(cli.source, PathBuf::from("src"));
        assert_eq!(cli.destination, PathBuf::from("out"));
        assert_eq!(cli.wildcard.as_deref(), Some("*.p3d"));
        assert!(cli.has_flag("-ALWAYS"));
        assert!(!cli.has_flag("-norecurse"));
    }

    #[test]
    fn recognizes_both_texheader_spellings() {
        for (option, expected) in [
            ("-texheader", true),
            ("-texHeaders", true),
            ("-textures=x", false),
        ] {
            assert_eq!(
                parse(&[option, "a", "b"]).unwrap().is_texheader(),
                expected,
                "{option}"
            );
        }
    }

    #[test]
    fn rejects_bad_input() {
        for args in [
            &["src"][..],
            &["a", "b", "c", "d"],
            &["--jobs=0", "a", "b"],
            &["--nope", "a", "b"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }
}
