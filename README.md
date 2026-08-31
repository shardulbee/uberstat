# uberstat

Uberstat shows the state of every [Jujutsu](https://jj-vcs.dev/) repository in one workspace directory. It opens repositories through `jj-lib` and inspects them in parallel. It does not spawn `jj` processes.

```text
sharplay*  (undescribed)                         ↑3     13:52
             M device/nfc_tv_daemon.py
   sharpi   Validate Workspace creation commits  ↑2 ≠2 ↓4  13:48
```

The compact output marks:

- `*` for working-copy changes
- `↑3` for three unpublished changes authored with the email in the user's Jujutsu configuration
- `≠2` for two divergent changes
- `↓4` for four changes behind `main` on the primary remote
- `!` for a conflict
- `fetch!` when the remote fetch fails

Uberstat scans only immediate child directories of the workspace and reports directories without `.jj` as excluded. It sorts repositories by their latest Jujutsu operation time.

## Install

Install with Nix:

```sh
nix profile install .
```

For a source install, Rust 1.89 or newer is required:

```sh
cargo install --path .
```

Run `nix develop` to enter the pinned development shell.

## Use

Pass the directory that contains your repositories:

```sh
uberstat ~/code
```

Set `UBERSTAT_ROOT` to make the directory optional:

```sh
export UBERSTAT_ROOT=~/code
uberstat
```

Available options:

```text
-c, --no-color   Disable ANSI colors
-f, --no-files   Do not list working-copy changes
    --no-fetch   Use cached remote state
    --verbose    Show change IDs, bookmarks, and full timestamps
```

By default, Uberstat fetches `origin`, or the first configured Git remote if `origin` is absent. It disables terminal prompts during the fetch. Fetch failures appear in the report and do not stop inspection of other repositories.

The fetch and working-copy snapshot are transient. Uberstat does not publish imported refs, rewrite commits, update bookmarks, or add an operation to the repository log. New files larger than 10 MiB are not tracked by its snapshot.

## Develop

```sh
make build
make test
```

`make test` runs the Rust tests and Clippy with warnings treated as errors. `make install` builds a release binary and copies it to `~/.local/bin/uberstat`.

Uberstat is licensed under the [MIT License](LICENSE). It was inspired by [superstat](https://github.com/thesephist/superstat).
