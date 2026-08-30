# uberstat

Fast status for all your [Jujutsu](https://jj-vcs.dev/) repos.

```text
sharplay*  (undescribed)                         ↑3     13:52
             M device/nfc_tv_daemon.py
   sharpi   Validate Workspace creation commits  ↑2 ≠2 ↓4  13:48
```

- `*` — working copy has changes
- `↑3` — three unpublished changes
- `≠2` — two divergent changes
- `↓4` — four changes behind the primary remote's `main`
- `!` — conflict
- `fetch!` — the remote could not be fetched

## Install

```sh
nix profile install .
```

For development, run `nix develop`, or install directly with Cargo:

```sh
cargo install --path .
```

## Use

```sh
uberstat ~/code
```

Set `UBERSTAT_ROOT` to omit the path. Run `uberstat --help` for options.
Uberstat fetches `origin` (or the first configured remote) by default; pass
`--no-fetch` to use cached remote state.

Uberstat uses `jj-lib` directly, runs repos in parallel, and spawns no `jj` processes.

Inspired by [superstat](https://github.com/thesephist/superstat). MIT licensed.
