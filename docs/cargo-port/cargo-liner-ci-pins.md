# ci-pins

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** The CI file of each of nate's Rust repos names one exact Rust release, one exact cargo-mend release and one dated rustfmt nightly, so a new Rust release changes no CI run until the repo moves its pin.

> **As-built disposition:** none — the comments in each repo's `rust-toolchain.toml` and CI file record the pins.

## Delegation Context

- **Project:** CI pins for nateroids, obsidian_knife, bevy_brp and cargo-liner — GitHub Actions workflow files only. No Rust source changes.
- **Stack:** GitHub Actions YAML; rustup (`rustup toolchain install` reads `rust-toolchain.toml`); Rust 1.100.1; cargo-mend 0.23.0 from crates.io; rustfmt from `nightly-2026-11-10`.
- **Layout:**
  - nateroids, obsidian_knife and bevy_brp phases edit a worktree of that repo, made by the director with `bash ~/.claude/scripts/worktree/make_worktree.sh <repo> ci-pins worktree`. The path is `/home/natepiano/worktrees/<repo>/ci-pins/worktree`.
  - The cargo-liner phase edits this unit's own worktree.
  - Each repo has one workflow file: `.github/workflows/ci.yml`.
- **Key files (line numbers are origin/main on 2026-12-03):**
  - `/home/natepiano/worktrees/nateroids/ci-pins/worktree/.github/workflows/ci.yml` — workflow `env:` (:11–16, `TAPLO_VERSION` :16), `format` job (:23–36, nightly step :29–33, fmt run :36), `mend` job (:152, install run :180).
  - `/home/natepiano/worktrees/obsidian_knife/ci-pins/worktree/.github/workflows/ci.yml` — workflow `env:` (:11–16, `TAPLO_VERSION` :16), `format` job (:23–36, nightly step :29–33, fmt run :36), `mend` job (:100, install run :115).
  - `/home/natepiano/worktrees/bevy_brp/ci-pins/worktree/.github/workflows/ci.yml` — workflow `env:` (:12–18, `CARGO_DENY_VERSION` :18), `format` job (:30–43, nightly step :36–40, fmt run :43), `mend` job (:215, install run :245).
  - `.github/workflows/ci.yml` (cargo-liner) — workflow `env:` (:14–19, `TAPLO_VERSION` :19), `format` job (:65–78, nightly step :71–75, fmt run :78), `mend_test` job (:240, nightly rustfmt step and its comment :254–259).
  - `/home/natepiano/rust/hana/.github/workflows/ci.yml` — the model: `FMT_NIGHTLY` and its comment (:274–277), `rustup toolchain install "$FMT_NIGHTLY" --profile minimal --component rustfmt` (:295), `cargo "+$FMT_NIGHTLY" fmt -- --check` (:302). Read origin/main: the local checkout is behind. Read only.
  - `crates/cargo-mend/src/fixes/runner/function_length/constants.rs` — `NIGHTLY_RUSTFMT_ARGUMENTS` (`rustup run nightly rustfmt`, :5) and `NIGHTLY_RUSTFMT_LOOKUP_ARGUMENTS` (`rustup which --toolchain nightly rustfmt`, :7). Read only: this is why the cargo-liner `mend_test` job needs a toolchain that answers to `nightly`.
- **Test lanes:** none. No phase touches a crate.
- **Build:** none. No phase changes Rust source.
- **Test:** none locally. The pushed CI run is the test.
- **Lint:** `taplo fmt --check` for TOML; no YAML linter is installed.
- **Done check** for one repo, run after its push (no output means pass):

  ```sh
  git -C <repo checkout> fetch origin
  git -C <repo checkout> show origin/main:.github/workflows/ci.yml \
    | grep -nE 'toolchain: *"?(stable|nightly)"? *$|rust-toolchain@(stable|nightly)|\+nightly( |$)|rustup .*[ =]nightly( |$)|cargo install cargo-mend *$'
  ```

  On 2026-12-03 this finds 3 lines in nateroids, 3 in obsidian_knife, 3 in bevy_brp, 3 in cargo-liner, and none in bevy_hana or hana.
- **Invariants:**
  - Rust 1.100.1 is the pin (user, List 2307). cargo-mend 0.23.0 was built with 1.100.1 (tag `cargo-mend-v0.23.0`, `rust-toolchain.toml`).
  - cargo-mend comes from crates.io as `cargo install cargo-mend --version 0.23.0 --locked` (user, List 2307: "Keep crates.io as the cargo-mend source"). Keep `RUSTC_BOOTSTRAP: 1` on that step.
  - `FMT_NIGHTLY` is `nightly-2026-11-10` in all four repos (unit decision). That build is rustfmt `ac8310ba6 2026-11-09`, which `cargo +nightly fmt` runs on natedev and the Mac today. All four repos pass `fmt --check` on it.
  - `FMT_NIGHTLY` sits in the workflow `env:` block after the last tool version, with hana's two-line comment (unit decision: cargo-liner needs it in two jobs, and the other repos keep tool versions there).
  - Out of scope (user, List 2307): the bevy and bevy-0.20.0 upstream clones, and `~/.claude` `rust_generate.sh` (sdlc owns it). hana is the model and does not change.
  - Each repo lands with `validate_and_push`. A session and its workers add one build-queue item at a time.
  - After each push, send the repo's pushed hash and its CI result to the showrunner.
- **State of the user's items on 2026-12-03 (origin/main):**
  - Item 1, toolchain part: done in nateroids (195a8ac94) and obsidian_knife (a23e6cdfa). Each has `rust-toolchain.toml` (channel 1.100.1), and each stable job runs `rustup toolchain install`. The cargo-mend part stays open.
  - Item 4, bevy_hana: done. `.github/workflows/ci.yml` (300ba42e3, CI green) has one `dtolnay/rust-toolchain` step, with `toolchain: "1.100.1"`. hana's `scripts/mirror.py` writes that file from hana's `rust-toolchain.toml`, so the next sync keeps the pin. bevy_hana gets no phase; the Phase 4 gate runs its done check.
  - Item 4, cargo-liner: each stable `dtolnay/rust-toolchain` step names `"1.100.1"`. Only the two nightly steps stay open (Phase 4).

## Phases

### Phase 1 — nateroids pins cargo-mend and the rustfmt nightly  · status: todo
**Depends on:** none

#### Work Order

**Goal:** nateroids CI installs cargo-mend 0.23.0 and checks formatting with `nightly-2026-11-10`, and the pushed CI run is green.

**Spec:**
Setup (director): make the worktree with `bash ~/.claude/scripts/worktree/make_worktree.sh nateroids ci-pins worktree`. Then run `git -C /home/natepiano/worktrees/nateroids/ci-pins/worktree fetch origin` and `git -C /home/natepiano/worktrees/nateroids/ci-pins/worktree merge --ff-only origin/main`. The local main checkout is 1 commit behind origin.

Edits in `.github/workflows/ci.yml`. Change no other line.

1. In the workflow `env:` block, after `TAPLO_VERSION: 0.10.0` (:16), add:

   ```yaml
     # rustfmt needs nightly. A dated nightly keeps CI on the formatter the
     # sessions run, so a new nightly never reformats code on its own.
     FMT_NIGHTLY: nightly-2026-11-10
   ```

2. In the `format` job, replace the `Install Rust nightly` step (:29–33, `dtolnay/rust-toolchain@master` with `toolchain: nightly` and `components: rustfmt`) with:

   ```yaml
         - name: Install Rust nightly rustfmt
           run: rustup toolchain install "$FMT_NIGHTLY" --profile minimal --component rustfmt
   ```

3. In the `format` job, change `run: cargo +nightly fmt -- --check` (:36) to `run: cargo "+$FMT_NIGHTLY" fmt -- --check`.
4. In the `mend` job, change `run: cargo install cargo-mend` (:180) to `run: cargo install cargo-mend --version 0.23.0 --locked`. Keep its `env:` with `RUSTC_BOOTSTRAP: 1`.

**Files:**
- `/home/natepiano/worktrees/nateroids/ci-pins/worktree/.github/workflows/ci.yml` — `FMT_NIGHTLY` env, `format` job steps, `mend` install line.

**Workers:** 1 writer — one workflow file; nothing splits.
- `impl` — `/home/natepiano/worktrees/nateroids/ci-pins/worktree/.github/workflows/ci.yml`

**State:** none

**Constraints from prior phases:**

**Acceptance gate:**
1. The Delegation Context done check, run on the worktree's `.github/workflows/ci.yml`, prints nothing.
2. `validate_and_push --to main` from the worktree passes and pushes.
3. The pushed CI run is green, with Format Check and Mend Check included.
4. The showrunner has the pushed hash.

### Phase 2 — obsidian_knife pins cargo-mend and the rustfmt nightly  · status: todo
**Depends on:** none

#### Work Order

**Goal:** obsidian_knife CI installs cargo-mend 0.23.0 and checks formatting with `nightly-2026-11-10`, and the pushed CI run is green.

**Spec:**
Setup (director): make the worktree with `bash ~/.claude/scripts/worktree/make_worktree.sh obsidian_knife ci-pins worktree`. Then run `git -C /home/natepiano/worktrees/obsidian_knife/ci-pins/worktree fetch origin` and `git -C /home/natepiano/worktrees/obsidian_knife/ci-pins/worktree merge --ff-only origin/main`. The local main checkout is 3 commits behind origin.

Edits in `.github/workflows/ci.yml`. Change no other line.

1. In the workflow `env:` block, after `TAPLO_VERSION: 0.10.0` (:16), add:

   ```yaml
     # rustfmt needs nightly. A dated nightly keeps CI on the formatter the
     # sessions run, so a new nightly never reformats code on its own.
     FMT_NIGHTLY: nightly-2026-11-10
   ```

2. In the `format` job, replace the `Install Rust nightly` step (:29–33, `dtolnay/rust-toolchain@master` with `toolchain: nightly` and `components: rustfmt`) with:

   ```yaml
         - name: Install Rust nightly rustfmt
           run: rustup toolchain install "$FMT_NIGHTLY" --profile minimal --component rustfmt
   ```

3. In the `format` job, change `run: cargo +nightly fmt --all --check` (:36) to `run: cargo "+$FMT_NIGHTLY" fmt --all --check`.
4. In the `mend` job, change `run: cargo install cargo-mend` (:115) to `run: cargo install cargo-mend --version 0.23.0 --locked`. Keep its `env:` with `RUSTC_BOOTSTRAP: 1`.

**Files:**
- `/home/natepiano/worktrees/obsidian_knife/ci-pins/worktree/.github/workflows/ci.yml` — `FMT_NIGHTLY` env, `format` job steps, `mend` install line.

**Workers:** 1 writer — one workflow file; nothing splits.
- `impl` — `/home/natepiano/worktrees/obsidian_knife/ci-pins/worktree/.github/workflows/ci.yml`

**State:** none

**Constraints from prior phases:** Phase 1 sets the same lines in nateroids. Use the same step name and comment text.

**Acceptance gate:**
1. The Delegation Context done check, run on the worktree's `.github/workflows/ci.yml`, prints nothing.
2. `validate_and_push --to main` from the worktree passes and pushes.
3. The pushed CI run is green, with Format Check and Mend Check included.
4. The showrunner has the pushed hash.

### Phase 3 — bevy_brp pins cargo-mend and the rustfmt nightly  · status: todo
**Depends on:** none

#### Work Order

**Goal:** bevy_brp CI installs cargo-mend 0.23.0 and checks formatting with `nightly-2026-11-10`, and the pushed CI run is green.

**Spec:**
Setup (director): make the worktree with `bash ~/.claude/scripts/worktree/make_worktree.sh bevy_brp ci-pins worktree`. Then run `git -C /home/natepiano/worktrees/bevy_brp/ci-pins/worktree fetch origin` and `git -C /home/natepiano/worktrees/bevy_brp/ci-pins/worktree merge --ff-only origin/main`.

Edits in `.github/workflows/ci.yml`. Change no other line.

1. In the workflow `env:` block, after `CARGO_DENY_VERSION: 0.19.6` (:18), add:

   ```yaml
     # rustfmt needs nightly. A dated nightly keeps CI on the formatter the
     # sessions run, so a new nightly never reformats code on its own.
     FMT_NIGHTLY: nightly-2026-11-10
   ```

2. In the `format` job, replace the `Install Rust nightly` step (:36–40, `dtolnay/rust-toolchain@master` with `toolchain: nightly` and `components: rustfmt`) with:

   ```yaml
         - name: Install Rust nightly rustfmt
           run: rustup toolchain install "$FMT_NIGHTLY" --profile minimal --component rustfmt
   ```

3. In the `format` job, change `run: cargo +nightly fmt -- --check` (:43) to `run: cargo "+$FMT_NIGHTLY" fmt -- --check`.
4. In the `mend` job, change `run: cargo install cargo-mend` (:245) to `run: cargo install cargo-mend --version 0.23.0 --locked`. Keep its `env:` with `RUSTC_BOOTSTRAP: 1`.

**Files:**
- `/home/natepiano/worktrees/bevy_brp/ci-pins/worktree/.github/workflows/ci.yml` — `FMT_NIGHTLY` env, `format` job steps, `mend` install line.

**Workers:** 1 writer — one workflow file; nothing splits.
- `impl` — `/home/natepiano/worktrees/bevy_brp/ci-pins/worktree/.github/workflows/ci.yml`

**State:** none

**Constraints from prior phases:** Phase 1 sets the same lines in nateroids. Use the same step name and comment text.

**Acceptance gate:**
1. The Delegation Context done check, run on the worktree's `.github/workflows/ci.yml`, prints nothing.
2. `validate_and_push --to main` from the worktree passes and pushes.
3. The pushed CI run is green, with Format Check and Mend Check included.
4. The showrunner has the pushed hash.

### Phase 4 — cargo-liner pins the rustfmt nightly  · status: todo
**Depends on:** none

#### Work Order

**Goal:** cargo-liner CI checks formatting with `nightly-2026-11-10`, the `mend_test` job gets the same nightly under the name `nightly`, and the pushed CI run is green.

**Spec:**
Edits in `.github/workflows/ci.yml`. Change no other line. A change to this file turns on every job filter, so the CI run proves each job.

1. In the workflow `env:` block, after `TAPLO_VERSION: 0.10.0` (:19), add:

   ```yaml
     # rustfmt needs nightly. A dated nightly keeps CI on the formatter the
     # sessions run, so a new nightly never reformats code on its own.
     FMT_NIGHTLY: nightly-2026-11-10
   ```

2. In the `format` job, replace the `Install Rust nightly` step (:71–75, `dtolnay/rust-toolchain@master` with `toolchain: nightly` and `components: rustfmt`) with:

   ```yaml
         - name: Install Rust nightly rustfmt
           run: rustup toolchain install "$FMT_NIGHTLY" --profile minimal --component rustfmt
   ```

3. In the `format` job, change `run: cargo +nightly fmt --all -- --check` (:78) to `run: cargo "+$FMT_NIGHTLY" fmt --all -- --check`.
4. In the `mend_test` job, replace the comment and the `Install Rust nightly rustfmt` step (:254–259) with the block below. cargo-mend runs `rustup run nightly rustfmt` and `rustup which --toolchain nightly rustfmt` (`constants.rs` :5, :7). `rustup toolchain link` refuses the name `nightly` ("invalid custom toolchain name"), so a directory link gives the dated toolchain that name. `ln -T` fails if a `nightly` toolchain is already present, so a runner change cannot hide behind the link.

   ```yaml
         # The formatter batch test runs nightly rustfmt, which cargo-mend prefers
         # when a user has it. cargo-mend asks rustup for the toolchain named
         # `nightly`, and rustup refuses to link a toolchain under that name, so a
         # directory link gives the dated nightly that name.
         - name: Install Rust nightly rustfmt
           run: |
             rustup toolchain install "$FMT_NIGHTLY" --profile minimal --component rustfmt
             toolchains="${RUSTUP_HOME:-$HOME/.rustup}/toolchains"
             ln -sT "$toolchains/$FMT_NIGHTLY-x86_64-unknown-linux-gnu" "$toolchains/nightly-x86_64-unknown-linux-gnu"
             "$toolchains/nightly-x86_64-unknown-linux-gnu/bin/rustfmt" --version
   ```

5. The `mend_test` job's first step (`dtolnay/rust-toolchain@master`, `toolchain: "1.100.1"`) stays. The job's default toolchain is then 1.100.1, as on natedev and the Mac. Before this change the second `dtolnay` step made the default the moving `nightly`.
6. The phase As-built carries this line under **Gotchas** (showrunner, 2026-12-03): "Root cause of the `nightly` link: cargo-mend runs `rustup run nightly rustfmt` with a fixed toolchain name."

**Files:**
- `.github/workflows/ci.yml` — `FMT_NIGHTLY` env, `format` job steps, `mend_test` nightly step.

**Workers:** 1 writer — one workflow file; nothing splits.
- `impl` — `.github/workflows/ci.yml`

**State:** none

**Constraints from prior phases:** Phase 1 sets the same `env:` and `format` lines in nateroids. Use the same step name and comment text.

**Acceptance gate:**
1. The Delegation Context done check, run on `.github/workflows/ci.yml`, prints nothing.
2. The bevy_hana done check (`/home/natepiano/rust/bevy_hana`, origin/main) prints nothing.
3. The phase checkpoint commits on this unit's branch. The showrunner merges it to main and pushes with `validate_and_push --to main`, by the production rule that only the showrunner pushes cargo-liner main.
4. The pushed CI run is green, with Format Check and cargo-mend Test Suite included.
5. The showrunner has the checkpoint hash.

## Source

2026-12-03 16:18 EST

List 2307 (nate, via bob; owner cargo-liner showrunner): Each CI file names its Rust toolchain version, so no repo expects a toolchain that does not exist. Done when each CI file in nate's repos names one exact Rust version, and a new stable Rust release changes no CI run until the repo moves its version. Work, one phase per repo, each pushed with validate_and_push: 1. nateroids and obsidian_knife: add rust-toolchain.toml (channel 1.100.1); change the toolchain: stable jobs to rustup toolchain install from that file (model: bevy_brp and hana CI); change 'cargo install cargo-mend' to 'cargo install cargo-mend --version 0.23.0 --locked'. 2. bevy_brp: name cargo-mend 0.23.0 the same way. 3. Each toolchain: nightly fmt job (nateroids, obsidian_knife, bevy_brp, cargo-liner) names a dated nightly, as hana does with FMT_NIGHTLY. 4. cargo-liner and bevy_hana: each dtolnay/rust-toolchain step names its version. Out of scope: bevy and bevy-0.20.0 (upstream clones); ~/.claude rust_generate.sh (sdlc does it). Keep crates.io as the cargo-mend source (nate's order). Done check: grep finds no 'toolchain: stable', no bare 'nightly' and no unversioned 'cargo install cargo-mend' in those workflow files, and CI is green in each repo. Due Dec 4 12:00 EST. Report each repo's pushed hash to the showrunner. This is nate's order after the pause, so it runs; other cargo-liner units stay paused.
