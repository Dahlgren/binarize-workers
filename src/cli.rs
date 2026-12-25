//! Command line parsing. The syntax is binarize's own, plus a few `--` options.

use std::ffi::OsString;
use std::path::PathBuf;

const JOBS_VARIABLE: &str = "BINARIZE_WORKERS_JOBS";
const BINARIZE_VARIABLE: &str = "BINARIZE_WORKERS_BINARIZE";
const SKIP_VARIABLE: &str = "BINARIZE_WORKERS_SKIP_MODEL_CONFIGS";
const RTM_CONFIGS_VARIABLE: &str = "BINARIZE_WORKERS_RTM_CONFIGS";

/// The folder with the config that defines the skeletons of people. Animations come out
/// the same with only this one loaded as with all of them.
pub const RTM_CONFIGS: &str = r"a3\characters_f";

pub const USAGE: &str = "\
Runs binarize.exe in parallel on the .p3d, .rtm and .wrp files in a folder.

Usage:
binarize-workers [--jobs=<n>] [--binarize=<exe>] [--skip-model-configs=<0|1>] [--rtm-configs=<folder>] [binarize options] source destination [wildcard]

	--jobs=<n> how many binarize processes to run at once (default: number of logical CPUs)
	--binarize=<exe> binarize executable to run (default: the one installed with Arma 3 Tools)
	--skip-model-configs=<0|1> whether to load no configs for .p3d files, and only those in
		--rtm-configs for .rtm files, which is much faster on a full project drive (default: 1)
	--rtm-configs=<folder> folder with the skeletons that .rtm files need, as a full path or
		relative to the folder in -addon (default: a3\\characters_f)
	--help show this text

Environment variables, used when the option is not given:
	BINARIZE_WORKERS_JOBS=<n> same as --jobs
	BINARIZE_WORKERS_BINARIZE=<exe> same as --binarize
	BINARIZE_WORKERS_SKIP_MODEL_CONFIGS=<0|1> same as --skip-model-configs
	BINARIZE_WORKERS_RTM_CONFIGS=<folder> same as --rtm-configs

source is a folder or a single file. All options starting with a single dash are
passed to every binarize process unchanged, except as described above, and that
-binpath is corrected if that folder has no bin\\config.bin or bin\\config.cpp.";

#[derive(Debug, Default, PartialEq)]
pub struct Cli {
    pub help: bool,
    pub jobs: Option<usize>,
    pub binarize: Option<PathBuf>,
    /// Whether to leave out `-addon` for models, and limit it for animations.
    pub skip_model_configs: bool,
    /// Folder that `-addon` is limited to for animations.
    pub rtm_configs: String,
    /// Options for binarize.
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
        let mut skip = None;

        for arg in args {
            let text = arg.to_string_lossy();
            if text == "--help" {
                cli.help = true;
                return Ok(cli);
            } else if let Some(n) = text.strip_prefix("--jobs=") {
                cli.jobs = Some(parse_jobs("--jobs", n)?);
            } else if let Some(exe) = text.strip_prefix("--binarize=") {
                cli.binarize = Some(exe.into());
            } else if text == "--skip-model-configs" {
                skip = Some(true);
            } else if let Some(value) = text.strip_prefix("--skip-model-configs=") {
                skip = Some(parse_switch("--skip-model-configs", value)?);
            } else if let Some(folder) = text.strip_prefix("--rtm-configs=") {
                if folder.is_empty() {
                    return Err("--rtm-configs needs a folder".into());
                }
                cli.rtm_configs = folder.into();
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
        if skip.is_none()
            && let Some(value) = variable(SKIP_VARIABLE)
        {
            skip = Some(parse_switch(SKIP_VARIABLE, &value.to_string_lossy())?);
        }
        cli.skip_model_configs = skip.unwrap_or(true);
        if cli.rtm_configs.is_empty() {
            cli.rtm_configs = variable(RTM_CONFIGS_VARIABLE)
                .map_or(RTM_CONFIGS.into(), |v| v.to_string_lossy().into_owned());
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

fn parse_switch(name: &str, value: &str) -> Result<bool, String> {
    match value.trim() {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(format!("{name} has to be 1 or 0, got '{value}'")),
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
    fn skips_model_configs_unless_turned_off() {
        let skips = |args: &[&str], value| {
            parse_with(args, &[(SKIP_VARIABLE, value)]).map(|cli| cli.skip_model_configs)
        };
        assert_eq!(skips(&["a", "b"], ""), Ok(true));
        assert_eq!(skips(&["a", "b"], "0"), Ok(false));
        assert_eq!(skips(&["a", "b"], "1"), Ok(true));
        assert_eq!(skips(&["--skip-model-configs=0", "a", "b"], "1"), Ok(false));
        assert_eq!(skips(&["--skip-model-configs=1", "a", "b"], "0"), Ok(true));
        assert_eq!(skips(&["--skip-model-configs", "a", "b"], "0"), Ok(true));
        assert!(skips(&["--skip-model-configs=no", "a", "b"], "").is_err());
        assert!(skips(&["a", "b"], "maybe").is_err());
    }

    #[test]
    fn rtm_configs_can_be_changed() {
        let folder = |args: &[&str], value| {
            parse_with(args, &[(RTM_CONFIGS_VARIABLE, value)]).map(|cli| cli.rtm_configs)
        };
        assert_eq!(folder(&["a", "b"], ""), Ok(RTM_CONFIGS.into()));
        assert_eq!(folder(&["a", "b"], r"my\mod"), Ok(r"my\mod".into()));
        let option = r"--rtm-configs=P:\x y";
        assert_eq!(folder(&[option, "a", "b"], "z"), Ok(r"P:\x y".into()));
        assert!(folder(&["--rtm-configs=", "a", "b"], "z").is_err());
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
