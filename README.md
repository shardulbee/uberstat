# uberstat

Status for every Jujutsu repository in a workspace.

## Install

```sh
nix profile install .
# or
cargo install --path .
```

## Use

```sh
uberstat ~/code
UBERSTAT_ROOT=~/code uberstat
```

Options: `--no-color`, `--no-files`, `--no-fetch`, `--verbose`.

## Check

```sh
make test
```
