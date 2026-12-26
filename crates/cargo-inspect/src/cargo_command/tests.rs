use std::error::Error;
use std::num::NonZeroUsize;
use std::path::Path;
use std::path::PathBuf;

use cargo_metadata::Metadata;
use serde_json::Value;
use serde_json::json;

use super::CargoCommand;
use super::DevFeatureUse;
use super::EnvironmentChange::Artifact;
use super::EnvironmentChange::Remove;
use super::EnvironmentChange::Set;
use super::LintPlan;
use super::TestOptions;
use super::WorkingTree;
use crate::call::Command;
use crate::cli::tests;
use crate::constants::CARGO;
use crate::constants::TAPLO;
use crate::workspace::DevTable;
use crate::workspace::DevUse;
use crate::workspace::Platform;
use crate::workspace::WorkspaceFacts;

type TestResult = Result<(), Box<dyn Error>>;

const DEV: &str = "[workspace.metadata.dev]\nfeatures = ['trace','b/log']";

const fn test_options() -> TestOptions<'static> {
    TestOptions {
        gpu_filter:   "test(draw) | test(render)",
        platform:     Platform::Linux,
        dev_features: DevFeatureUse::CommandAndTargets,
    }
}

fn workspace(a: &Value, b: &Value) -> serde_json::Result<WorkspaceFacts> {
    let metadata = json!({
        "packages": [
            {"name":"a","version":"1.0.0","id":"a","dependencies":[],"targets":a,
             "manifest_path":"/repo/a/Cargo.toml",
             "features":{"default":["base"],"base":["core"],"core":[],"extra":["net"],"net":[]}},
            {"name":"b","version":"1.0.0","id":"b","dependencies":[],"targets":b,
             "manifest_path":"/repo/b/Cargo.toml","features":{}}
        ],
        "workspace_members":["a","b"],"workspace_root":"/repo","target_directory":"/out","version":1
    });
    Ok(WorkspaceFacts::from(serde_json::from_value::<Metadata>(
        metadata,
    )?))
}

fn members() -> serde_json::Result<WorkspaceFacts> {
    workspace(
        &json!([
            {"name":"a","kind":["lib"],"src_path":"src/lib.rs"},
            {"name":"one","kind":["bin"],"src_path":"src/main.rs","test":false},
            {"name":"two","kind":["bin"],"src_path":"src/bin/two.rs"},
            {"name":"demo","kind":["example"],"src_path":"examples/demo.rs",
             "test":false,"required-features":["ui","b/log"]}
        ]),
        &json!([
            {"name":"b","kind":["proc-macro"],"src_path":"src/lib.rs"},
            {"name":"other","kind":["bin"],"src_path":"src/main.rs"}
        ]),
    )
}

impl CargoCommand {
    pub(crate) fn build_or_example(
        command: &Command,
        facts: &WorkspaceFacts,
        dev: &DevTable,
    ) -> Result<Self, Box<dyn Error>> {
        match command {
            Command::Build(step) => Ok(super::build(step, facts, dev)?),
            Command::Example(step) => Ok(super::example(step, facts, dev)?),
            _ => Err("expected build or example".into()),
        }
    }
}

fn compare(
    facts: &WorkspaceFacts,
    manifest: &str,
    options: &TestOptions<'_>,
    cases: impl IntoIterator<Item = (&'static str, Vec<CargoCommand>)>,
) -> TestResult {
    let dev = DevTable::parse(manifest, DevUse::Tests)?;
    for (line, expected) in cases {
        let actual = match &tests::command(line)? {
            Command::Check(step) => vec![super::check(step, facts, &dev)],
            step @ (Command::Build(_) | Command::Example(_)) => {
                vec![CargoCommand::build_or_example(step, facts, &dev)?]
            },
            Command::Test(step) => super::test(step, facts, &dev, options)?,
            Command::Final(step) => super::final_step(step, facts, &dev, options),
            Command::Lint(_) | Command::Doc(_) => return Err(line.into()),
        };
        assert_eq!(actual, expected, "{line}");
    }
    Ok(())
}

fn cargo(words: &str) -> CargoCommand {
    CargoCommand {
        program:  CARGO,
        args:     words.split_whitespace().map(String::from).collect(),
        env:      vec![],
        folder:   PathBuf::from("/repo"),
        binaries: vec![],
    }
}

#[test]
fn check() -> TestResult {
    compare(
        &members()?,
        "",
        &test_options(),
        [
            ("check", vec![cargo("check --workspace --all-targets")]),
            (
                "check a --features x,b/log --keep-going",
                vec![cargo(
                    "check --workspace --all-targets --keep-going --features a/x,b/log",
                )],
            ),
        ],
    )
}

#[test]
fn features() -> TestResult {
    let facts = members()?;
    let options = test_options();
    for (manifest, line, expected) in [
        (
            "",
            "check a --features x,,x,",
            "check --workspace --all-targets --features a/x,a/x",
        ),
        (
            DEV,
            "check a --features x,a/trace,x",
            "check --workspace --all-targets --features a/x,a/trace,b/log",
        ),
        (
            DEV,
            "check --features x",
            "check --workspace --all-targets --features x,trace,b/log",
        ),
        (
            "[workspace.metadata.dev]\nfeatures=['','']",
            "check a",
            "check --workspace --all-targets",
        ),
    ] {
        compare(&facts, manifest, &options, [(line, vec![cargo(expected)])])?;
    }
    let mut pinned = test_options();
    pinned.dev_features = DevFeatureUse::TargetsOnly;
    for (manifest, release, test) in [
        (
            DEV,
            "build --workspace --example demo --release --features a/ui,b/log",
            "nextest run --no-fail-fast --workspace --lib --bin one --bin two -E package(a) --features a/ui --no-tests=warn",
        ),
        (
            "",
            "build --workspace --example demo --release --features a/ui,a/ui,b/log",
            "nextest run --no-fail-fast --workspace --lib --bin one --bin two -E package(a) --features a/ui,a/ui --no-tests=warn",
        ),
    ] {
        let example = CargoCommand {
            binaries: vec![PathBuf::from("release/examples/demo")],
            ..cargo(release)
        };
        compare(
            &facts,
            manifest,
            &options,
            [(
                "build a --release --example demo --features ui",
                vec![example],
            )],
        )?;
        compare(
            &facts,
            manifest,
            &pinned,
            [("test a --features ui,ui", vec![cargo(test)])],
        )?;
    }
    Ok(())
}

#[test]
fn build() -> TestResult {
    let facts = members()?;
    let options = test_options();
    for (line, args, paths) in [
        (
            "build",
            "build --workspace --bin one --bin two --bin other --features trace,b/log",
            &["debug/one", "debug/two", "debug/other"][..],
        ),
        (
            "build a",
            "build --workspace --bin one --bin two --features a/trace,b/log",
            &["debug/one", "debug/two"],
        ),
        (
            "build a --release --bin two --features fast",
            "build --workspace --bin two --release --features a/fast",
            &["release/two"],
        ),
        (
            "build --example demo --release --features fast",
            "build --workspace --example demo --release --features fast,a/ui,b/log",
            &["release/examples/demo"],
        ),
        (
            "build a --example demo --features fast",
            "build --workspace --example demo --features a/fast,a/ui,b/log,a/trace",
            &["debug/examples/demo"],
        ),
    ] {
        let mut expected = cargo(args);
        expected.binaries = paths.iter().map(PathBuf::from).collect();
        compare(&facts, DEV, &options, [(line, vec![expected])])?;
    }
    Ok(())
}

#[test]
fn example() -> TestResult {
    compare(
        &members()?,
        DEV,
        &test_options(),
        [
            (
                "example",
                vec![cargo("clippy --examples --workspace -- -D warnings")],
            ),
            (
                "example a",
                vec![cargo("clippy --examples -p a -- -D warnings")],
            ),
            (
                "example --name demo",
                vec![cargo(
                    "clippy --workspace --example demo --features a/ui,b/log -- -D warnings",
                )],
            ),
            (
                "example a --name demo",
                vec![cargo(
                    "clippy --workspace --example demo --features a/ui,b/log -- -D warnings",
                )],
            ),
        ],
    )
}

fn private_jobs(words: &str) -> CargoCommand {
    let mut command = cargo(words);
    command.env = vec![
        Remove("CARGO_MAKEFLAGS".into()),
        Remove("MAKEFLAGS".into()),
        Remove("MFLAGS".into()),
    ];
    command
}

#[test]
fn doc() -> TestResult {
    let facts = members()?;
    let dev = DevTable::parse(DEV, DevUse::Tests)?;
    for (jobs, line, args) in [
        (
            8_usize,
            "doc",
            "doc --no-deps --jobs 8 --workspace --features trace,b/log",
        ),
        (
            2,
            "doc a --features more",
            "doc --no-deps --jobs 2 --workspace --features a/more,a/trace,b/log",
        ),
    ] {
        let Command::Doc(step) = tests::command(line)? else {
            return Err(line.into());
        };
        let actual = super::doc(&step, &facts, &dev, NonZeroUsize::try_from(jobs)?);
        let mut expected = private_jobs(args);
        expected
            .env
            .push(Set("RUSTDOCFLAGS".into(), "-D warnings".into()));
        assert_eq!(actual, expected, "{line}");
    }
    Ok(())
}

fn filtered(before: &str, filter: &str, after: &str) -> CargoCommand {
    let mut command = cargo(before);
    command.args.extend(["-E".into(), filter.into()]);
    command
        .args
        .extend(after.split_whitespace().map(String::from));
    command
}

#[test]
fn test_filters() -> TestResult {
    let facts = members()?;
    let mut options = test_options();
    compare(
        &facts,
        DEV,
        &options,
        [
            (
                "test a --test suite",
                vec![filtered(
                    "nextest run --no-fail-fast --workspace --test suite",
                    "package(a)",
                    "--features a/trace,b/log",
                )],
            ),
            (
                "test --filter small",
                vec![filtered(
                    "nextest run --no-fail-fast --workspace --lib --bins --tests",
                    "test(small)",
                    "--features trace,b/log",
                )],
            ),
            (
                "test a --filter x --filter m::y --gpu-tests none --features fast --run-ignored only",
                vec![filtered(
                    "nextest run --no-fail-fast --workspace --lib --bin one --bin two",
                    "package(a) & (test(x) | test(m::y)) & not (test(draw) | test(render))",
                    "--features a/fast,a/trace,b/log --run-ignored only",
                )],
            ),
            (
                "test --run-ignored only",
                vec![cargo(
                    "nextest run --no-fail-fast --workspace --lib --bins --tests --features trace,b/log --run-ignored only",
                )],
            ),
            (
                "test b,a --filter x --gpu-tests only",
                vec![filtered(
                    "nextest run --no-fail-fast --workspace --lib --bin other --bin one --bin two",
                    "(package(=b) | package(=a)) & test(x) & (test(draw) | test(render))",
                    "--features trace,b/log",
                )],
            ),
        ],
    )?;
    options.dev_features = DevFeatureUse::TargetsOnly;
    compare(
        &facts,
        DEV,
        &options,
        [(
            "test b --gpu-tests only --features fast",
            vec![filtered(
                "nextest run --no-fail-fast --workspace --lib --bin other",
                "package(b) & (test(draw) | test(render))",
                "--features b/fast --no-tests=warn",
            )],
        )],
    )
}

#[test]
fn test_targets() -> TestResult {
    let targets = json!([
        {"name":"app","kind":["bin"],"test":false,"src_path":"src/main.rs","required-features":["core"]},
        {"name":"api","kind":["test"],"src_path":"tests/api.rs","required-features":["net"]},
        {"name":"speed","kind":["bench"],"test":true,"src_path":"benches/speed.rs"},
        {"name":"skip","kind":["bench"],"test":false,"src_path":"benches/skip.rs"},
        {"name":"off","kind":["test"],"test":false,"src_path":"tests/off.rs"}
    ]);
    let facts = workspace(
        &targets,
        &json!([
            {"name":"app","kind":["test"],"src_path":"tests/app.rs"}
        ]),
    )?;
    let options = test_options();
    compare(
        &facts,
        "",
        &options,
        [
            (
                "test",
                vec![cargo(
                    "nextest run --no-fail-fast --workspace --bins --tests --no-tests=warn",
                )],
            ),
            (
                "test a",
                vec![cargo(
                    "nextest run --no-fail-fast --workspace --bins --tests -E package(a) --no-tests=warn",
                )],
            ),
            (
                "test a --features extra",
                vec![cargo(
                    "nextest run --no-fail-fast --workspace --bin app --test api --bench speed -E package(a) --features a/extra --no-tests=warn",
                )],
            ),
        ],
    )?;
    let mut metadata = facts.metadata().clone();
    metadata.workspace_members.retain(|id| id.repr != "b");
    let remaining = WorkspaceFacts::from(metadata);
    let dev = DevTable::parse("", DevUse::Tests)?;
    let Command::Test(step) = tests::command("test a,b")? else {
        return Err("expected test a,b".into());
    };
    let result = super::test(&step, &remaining, &dev, &options);
    assert_eq!(
        result.err().map(|error| error.to_string()).as_deref(),
        Some("verify.sh: package b not found in workspace")
    );
    let gated = workspace(
        &json!([
            {"name":"client","kind":["bin"],"src_path":"src/main.rs","required-features":["net"]}
        ]),
        &json!([]),
    )?;
    let mut pinned = test_options();
    pinned.dev_features = DevFeatureUse::TargetsOnly;
    compare(
        &gated,
        "[workspace.metadata.dev]\nfeatures = ['net']",
        &pinned,
        [(
            "test a",
            vec![cargo(
                "nextest run --no-fail-fast --workspace --bin client -E package(a) --no-tests=warn",
            )],
        )],
    )?;
    let shared = json!({"name":"api","kind":["test"],"src_path":"tests/api.rs"});
    let collision = workspace(
        &json!([{"name":"a","kind":["lib"],"src_path":"src/lib.rs"},shared]),
        &json!([shared]),
    )?;
    compare(
        &collision,
        "",
        &options,
        [(
            "test a,b",
            vec![filtered(
                "nextest run --no-fail-fast --workspace --lib --bins --tests",
                "(package(=a) | package(=b))",
                "--no-tests=warn",
            )],
        )],
    )
}

#[test]
fn final_commands() -> TestResult {
    let facts = members()?;
    let options = test_options();
    compare(
        &facts,
        "",
        &options,
        [(
            "final",
            vec![
                cargo("check --workspace --all-targets"),
                cargo("nextest run --workspace --tests"),
            ],
        )],
    )?;
    compare(
        &facts,
        DEV,
        &options,
        [
            (
                "final a",
                vec![
                    cargo("check --workspace --all-targets --features trace,b/log"),
                    cargo("nextest run --workspace --tests -E package(a) --features trace,b/log"),
                ],
            ),
            (
                "final b --gpu-tests none",
                vec![
                    cargo("check --workspace --all-targets --features trace,b/log"),
                    filtered(
                        "nextest run --workspace --tests",
                        "package(b) & not (test(draw) | test(render))",
                        "--features trace,b/log --no-tests=warn",
                    ),
                ],
            ),
        ],
    )
}

#[test]
fn prebuilds() -> TestResult {
    let manifest = r"
        [workspace.metadata.dev.prebuild]
        b = { env='B_BIN', target='host', for=['b'], platforms=['macos'] }
        a = { env='A_BIN', target='guest', for=['a'] }
    ";
    let facts = members()?;
    let mut options = test_options();
    let first = || CargoCommand {
        env: vec![Artifact("A_BIN".into())],
        ..cargo(
            "build --release --manifest-path /repo/Cargo.toml -p a --target guest --message-format=json-render-diagnostics",
        )
    };
    let second = CargoCommand {
        env: vec![Artifact("B_BIN".into())],
        ..cargo(
            "build --release --manifest-path /repo/Cargo.toml -p b --target host --message-format=json-render-diagnostics",
        )
    };
    compare(
        &facts,
        manifest,
        &options,
        [(
            "test b",
            vec![
                first(),
                cargo(
                    "nextest run --no-fail-fast --workspace --lib --bin other -E package(b) --no-tests=warn",
                ),
            ],
        )],
    )?;
    options.platform = Platform::Macos;
    compare(
        &facts,
        manifest,
        &options,
        [(
            "final a",
            vec![
                cargo("check --workspace --all-targets"),
                first(),
                second,
                cargo("nextest run --workspace --tests -E package(a)"),
            ],
        )],
    )
}

fn mend(words: &str) -> CargoCommand {
    CargoCommand {
        env: vec![Set("RUSTC_WRAPPER".into(), String::new())],
        ..cargo(words)
    }
}

fn taplo() -> CargoCommand {
    CargoCommand {
        program:  TAPLO,
        args:     [
            "fmt",
            "--check",
            "--",
            "Cargo.toml",
            "a b/[[]x[]][*][?].toml",
        ]
        .map(String::from)
        .into(),
        env:      vec![],
        folder:   PathBuf::from("/"),
        binaries: vec![],
    }
}

const TRACKED: &[&str] = &["Cargo.toml", "a b/[x]*?.toml"];

#[test]
fn lint_check() -> TestResult {
    let facts = members()?;
    let fmt = || cargo("+nightly fmt --all --check");
    let clippy = || cargo("clippy --workspace --all-targets --all-features -- -D warnings");
    for (line, tracked_toml, expected) in [
        ("lint --check", &[][..], vec![fmt(), clippy()]),
        ("lint a --check", TRACKED, vec![fmt(), taplo(), clippy()]),
    ] {
        let Command::Lint(step) = tests::command(line)? else {
            return Err(line.into());
        };
        let plan = LintPlan::new(&step, &facts);
        assert_eq!(
            plan.mend(),
            mend("mend --all-targets --workspace --fail-on-warn"),
            "{line}"
        );
        let tree = WorkingTree {
            git_root: Path::new("/"),
            tracked_toml,
            changed_members: &[],
        };
        assert_eq!(plan.judge(&tree), expected, "{line}");
        assert_eq!(
            plan.repair(&tree, NonZeroUsize::MIN),
            Vec::<CargoCommand>::new(),
            "{line}"
        );
    }
    Ok(())
}

#[test]
fn lint_repairs() -> TestResult {
    let facts = members()?;
    let jobs = NonZeroUsize::try_from(3_usize)?;
    let changed = [tests::package("a")?, tests::package("b")?];
    for (line, fmt) in [
        ("lint", "+nightly fmt --all"),
        ("lint a", "+nightly fmt -p a -p b"),
    ] {
        let Command::Lint(step) = tests::command(line)? else {
            return Err(line.into());
        };
        let plan = LintPlan::new(&step, &facts);
        assert_eq!(
            plan.mend(),
            mend("mend --all-targets --workspace --fix --fail-on-warn"),
            "{line}"
        );
        let tree = WorkingTree {
            git_root:        Path::new("/"),
            tracked_toml:    TRACKED,
            changed_members: &changed,
        };
        let judgment =
            || cargo("clippy --workspace --all-targets --all-features --keep-going -- -D warnings");
        assert_eq!(
            plan.judge(&tree),
            vec![cargo(fmt), taplo(), judgment()],
            "{line}"
        );
        let fix = private_jobs(
            "clippy --jobs 3 --fix --allow-dirty --allow-staged --allow-no-vcs --workspace --all-targets --all-features --keep-going -- -D warnings",
        );
        assert_eq!(
            plan.repair(&tree, jobs),
            vec![fix, cargo(fmt), judgment()],
            "{line}"
        );
    }
    Ok(())
}

#[test]
fn command_lines() {
    let mut doc = private_jobs("doc --no-deps --jobs 8 --workspace");
    doc.env
        .push(Set("RUSTDOCFLAGS".into(), "-D warnings".into()));
    let prebuild = CargoCommand {
        env: vec![Artifact("A_BIN".into())],
        ..cargo("build --release -p a --target guest")
    };
    for (command, expected) in [
        (
            cargo("check --workspace --all-targets"),
            "+ cargo check --workspace --all-targets\n",
        ),
        (
            private_jobs(
                "clippy --jobs 3 --fix --allow-dirty --allow-staged --allow-no-vcs --workspace --all-targets --all-features --keep-going -- -D warnings",
            ),
            "+ env -u CARGO_MAKEFLAGS -u MAKEFLAGS -u MFLAGS cargo clippy --jobs 3 --fix --allow-dirty --allow-staged --allow-no-vcs --workspace --all-targets --all-features --keep-going -- -D warnings\n",
        ),
        (
            mend("mend --all-targets --workspace --fix --fail-on-warn"),
            "+ env RUSTC_WRAPPER= cargo mend --all-targets --workspace --fix --fail-on-warn\n",
        ),
        (
            doc,
            "+ env -u CARGO_MAKEFLAGS -u MAKEFLAGS -u MFLAGS RUSTDOCFLAGS=-D warnings cargo doc --no-deps --jobs 8 --workspace\n",
        ),
        (prebuild, "+ cargo build --release -p a --target guest\n"),
    ] {
        assert_eq!(command.line(), expected);
    }
}
