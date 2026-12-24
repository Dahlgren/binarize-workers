# binarize-workers

Runs Bohemia Interactive's `binarize.exe` in parallel on the `.p3d`, `.rtm` and `.wrp` files in a folder.

## Usage

```
binarize-workers [--jobs=<n>] [--binarize=<exe>] [binarize options] source destination [wildcard]
```

```powershell
binarize-workers --jobs=16 -always -silent -addon=P:\my_mod -binpath=P:\ P:\my_mod P:\out\my_mod
```

- `source` is a folder or a single file. Subfolders are included unless `-norecurse` is given, and are mirrored in `destination`.
- `wildcard` limits which files are converted, for example `*.p3d`.
- `--jobs` defaults to the number of logical CPUs. Lower it if large terrains run out of memory.
- `--binarize` defaults to the `binarize.exe` registered by Arma 3 Tools. Point it at `binarize_x64.exe` to use the 64-bit version.
- Options starting with a single dash go to every binarize process unchanged.

The output of each process is printed in one piece when it finishes. The exit code is 0 if every file succeeded, otherwise that of the first process that failed; the remaining files are still converted.

## Environment variables

These set the wrapper's own options where its command line is out of your control, such as in AddonBuilder. An option on the command line takes priority, and an empty variable counts as unset.

| Variable | Option |
|---|---|
| `BINARIZE_WORKERS_JOBS` | `--jobs` |
| `BINARIZE_WORKERS_BINARIZE` | `--binarize` |

## AddonBuilder

Copy `binarize-workers.exe` next to `binarize.exe`, since AddonBuilder looks for binarize's `bin` folder there, and keep its name. Then pass its full path to AddonBuilder:

```powershell
$env:BINARIZE_WORKERS_JOBS = 8
& "<Arma 3 Tools>\AddonBuilder\AddonBuilder.exe" P:\my_mod P:\out -project=P:\ -temp=P:\temp -prefix=my_mod "-binarize=<Arma 3 Tools>\Binarize\binarize-workers.exe"
```

## Notes

- Pass `-silent` in scripts. Without it binarize may open a message box, which holds up that worker until it is closed.
- `-maxProcesses=<n>` applies to each binarize process, so it multiplies with `--jobs`.
- With `-textures=<folder>`, each worker collects textures in a temporary folder next to `<folder>`, and these are merged at the end. Several binarize processes writing to one folder can fail to copy a texture without reporting an error. If the run is interrupted, a `binarize-workers-<pid>.tmp` folder may be left behind and can be deleted.
- With `-texheader` (or `-texheaders`), binarize is run once for the whole source and no models are converted. It writes a single `texHeaders.bin` with texture paths relative to `source`, so run it as a second step, once per addon, with the addon root as `source`. `wildcard` has no effect on it.
- Small files are converted in batches, as starting binarize takes up to a few seconds with `-addon=P:\`. Terrains and large files get a process of their own. If a batch fails, it is split in half and retried until the failing file is found.
- Files binarize leaves out without an error, such as those in your own `-exclude` list, are reported as skipped.
- Batches are not used if the source is a drive root or a file path contains non-ASCII characters.
- binarize does not always produce the same bytes for the same model, with or without this wrapper, so comparing checksums between builds shows differences that are not real.

## Building

```powershell
cargo build --release
```
