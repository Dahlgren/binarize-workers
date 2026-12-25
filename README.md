# binarize-workers

Runs Bohemia Interactive's `binarize.exe` in parallel on the `.p3d`, `.rtm` and `.wrp` files in a folder.

## Usage

```
binarize-workers [--jobs=<n>] [--binarize=<exe>] [--skip-model-configs=<0|1>] [--rtm-configs=<folder>] [binarize options] source destination [wildcard]
```

```powershell
binarize-workers --jobs=16 -always -silent -addon=P:\my_mod -binpath=P:\ P:\my_mod P:\out\my_mod
```

- `source` is a folder or a single file. Subfolders are included unless `-norecurse` is given, and are mirrored in `destination`.
- `wildcard` limits which files are converted, for example `*.p3d`.
- `--jobs` defaults to the number of logical CPUs. Lower it if large terrains run out of memory.
- `--binarize` defaults to the `binarize.exe` registered by Arma 3 Tools. Point it at `binarize_x64.exe` to use the 64-bit version. Its output is the same, but it takes about a third longer to load configs, which mostly affects terrains.
- `--skip-model-configs` is on by default: `-addon` is left out when converting `.p3d` files, and limited for `.rtm` files. Turn it off with `--skip-model-configs=0`. See [Skipping configs](#skipping-configs).
- `--rtm-configs` is the folder with the skeletons that `.rtm` files need, as a full path or relative to the folder in `-addon`. It defaults to `a3\characters_f`.
- `-binpath` is replaced with the folder of `binarize.exe` if the given folder has no `bin\config.bin` or `bin\config.cpp`.
- Apart from that, options starting with a single dash go to every binarize process unchanged.

The output of each process is printed in one piece when it finishes. The exit code is 0 if every file succeeded, otherwise that of the first process that failed; the remaining files are still converted.

## Environment variables

These set the wrapper's own options where its command line is out of your control, such as in AddonBuilder. An option on the command line takes priority, and an empty variable counts as unset.

| Variable | Option |
|---|---|
| `BINARIZE_WORKERS_JOBS` | `--jobs` |
| `BINARIZE_WORKERS_BINARIZE` | `--binarize` |
| `BINARIZE_WORKERS_SKIP_MODEL_CONFIGS` | `--skip-model-configs` (`0` or `1`) |
| `BINARIZE_WORKERS_RTM_CONFIGS` | `--rtm-configs` |

## AddonBuilder

Pass the full path of `binarize-workers.exe` to AddonBuilder. It can be in any folder, but keep its name:

```powershell
$env:BINARIZE_WORKERS_JOBS = 8
& "<Arma 3 Tools>\AddonBuilder\AddonBuilder.exe" P:\my_mod P:\out -project=P:\ -temp=P:\temp -prefix=my_mod "-binarize=C:\tools\binarize-workers.exe"
```

## Skipping configs

With `-addon=<folder>`, every binarize process first loads the configs of all addons in that folder, which can take over a minute on a project drive with the full game data. AddonBuilder always passes its project folder this way.

To avoid this, what is loaded depends on the file:

- Terrains (`.wrp`) need all configs, so nothing changes for them.
- Animations (`.rtm`) need the skeletons they are made for, so only `<folder>\a3\characters_f` is loaded, which takes less than a second. If there is no config in it or its subfolders, everything is loaded.
- Models (`.p3d`) are converted without any.

The animations and models this was tried on came out the same this way, but that does not prove it for every addon. Animations for a skeleton that is defined elsewhere may not: point `--rtm-configs` at a folder that has it. All configs below that folder are loaded, so it can be a parent folder of several addons. If a model or animation looks wrong, turn this off with `--skip-model-configs=0` or `BINARIZE_WORKERS_SKIP_MODEL_CONFIGS=0`, which loads all configs for every file like binarize itself does.

## Notes

- Pass `-silent` in scripts. Without it binarize may open a message box, which holds up that worker until it is closed.
- `-maxProcesses=<n>` applies to each binarize process, so it multiplies with `--jobs`.
- With `-textures=<folder>`, each worker collects textures in a temporary folder next to `<folder>`, and these are merged at the end. Several binarize processes writing to one folder can fail to copy a texture without reporting an error. The names of these folders are as long as that of `<folder>`, because binarize silently leaves out textures whose path gets too long for Windows (260 characters). They start with as much of `binarize-workers-` as fits, and can be deleted if a run is interrupted.
- With `-texheader` (or `-texheaders`), binarize is run once for the whole source and no models are converted. It writes a single `texHeaders.bin` with texture paths relative to `source`, so run it as a second step, once per addon, with the addon root as `source`. `wildcard` has no effect on it.
- Small files are converted in batches, to save on starting binarize. Terrains and large files get a process of their own. If binarize crashes on a file, the rest of the batch is run again without it.
- Terrains are converted after everything else, since binarize uses the converted models for them if they are in the `-textures` folder, as with AddonBuilder.
- Models that are already binarized for Arma 3 (ODOL version 73 or later) are copied unchanged, with a warning. binarize itself can't read them: it stops at a crash window, even with `-silent`. Older versions are left to binarize, which can convert at least version 58. Textures that only these models use are not collected for `-textures`.
- With `-addon=`, binarize is slow to start if it has to load all configs. It is then started at most once per worker, and less often if there is little to convert. By default this only applies to animations if there is no config in the `--rtm-configs` folder.
- Textures that binarize found but did not write are listed as warnings at the end, for example if `<folder>` itself makes their path too long.
- Files binarize leaves out without an error, such as those in your own `-exclude` list, are reported as skipped.
- Batches are not used if the source is a drive root or a file path contains non-ASCII characters.
- If there are no files to convert, binarize is run once for the whole source, since it may still have a `stringtable.xml` to convert.
- binarize carries some state from one file to the next, so a few files come out slightly different when they are not converted together with the rest of the addon.
- binarize does not always produce the same bytes for the same model, with or without this wrapper, so comparing checksums between builds shows differences that are not real.

## Building

```powershell
cargo build --release
```
