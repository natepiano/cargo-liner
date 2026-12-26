# cargo-inspect

Check, test, lint, document and build a Cargo workspace.

## Install

1. Run `cargo install --path crates/cargo-inspect --locked` in this workspace.
2. Copy `config.toml` and set each key to the value of your machine.
3. Set `CARGO_INSPECT_SETTINGS` to the path of that copy.

If a key is missing, the program names the key and exits with status 2.
The key `verify_script` is temporary. It goes away when the program runs each step itself.

## Use

Use `cargo-inspect --help` for the command list.
Use `cargo-inspect help test` for test options.
Use `cargo-inspect check + test` to check the workspace before tests.

The parser checks all steps before it starts the script.
It asks Cargo for workspace members once if a step names a package.
Bash replaces the process and receives the original arguments.

## Measured values

These are median values of five calls on a Linux machine with a high load.
The new program is a debug build. The script is `verify.sh`.

| Call | Program | Elapsed time | Processor time | Memory | Processes |
| --- | --- | --- | --- | --- | --- |
| `help test` | `cargo-inspect` | 5 ms | 2 ms | 3 MB | 1 |
| `help test` | `verify.sh` | 24 ms | 9 ms | 4 MB | 2 |
| `test --test`, refused | `cargo-inspect` | 16 ms | 2 ms | 3 MB | 1 |
| `test --test`, refused | `verify.sh` | 7305 ms | 1329 ms | 174 MB | 62 |
| `check`, with a script that does nothing | `cargo-inspect` | 14 ms | 5 ms | 3 MB | 1 |
| `check <package>`, with a script that does nothing | `cargo-inspect` | 181 ms | 60 ms | 34 MB | 2 |

A call that names a package starts `cargo metadata`, which uses the 34 MB.
A valid call starts `verify.sh`, so the time of the script comes after these values.
