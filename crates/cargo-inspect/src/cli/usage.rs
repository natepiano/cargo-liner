use crate::call::HelpTopic;

const USAGE: &str = "Usage:
  verify <command> [<package>] [flags]
  verify test,lint,doc [<package>] [--gpu-tests only|none]
  verify check + lint + test <package> + doc

A verb list accepts test, lint, and doc once each, in any order.
Give one package or omit it for the workspace.
A lone + separates check, test, lint, and doc steps unless it is a flag value.
Each step has its own package and flags. Verify checks all arguments first.
On Linux, both lists share one run identity. The first failure ends the list.
No flag names a machine. Only a producer's permission pins a run to a machine.

Commands:
  check [<package>]      check every workspace target, test code included
  test [<package>[,<package>...]]  run package or workspace tests
  lint [<package>]       repair and format code; check TOML and run Clippy
  doc [<package>]        document the staged workspace; deny warnings
  example [<package>]    run Clippy on examples on an eligible target
  build [<package>]      build binaries on an eligible target; print paths
  final [<package>]      check workspace targets; run tests on natedev
  help <command>       show details for one command

Flags:
  --test <name>        test: select one integration target
  --name <name>        example: select one example
  --check              lint: report findings without repairs
  --saved              final: read a saved workspace pass
  --tree <tree>        final --saved: select a tree
  --filter <name>      test: select names; repeat to select more names
  --gpu-tests only|none  test, final: select Hana GPU tests or all other tests
  --run-ignored only   test: run only ignored tests, with optional filters
  --features <list>    check, test, doc, build: enable Cargo features
  --no-cache           test, lint: ignore saved results
  --replace <run number>  Take the place of a waiting run. Repeat for each run.
  --attached           build: stay in the foreground; never detach
  --linux-only         build: the output must be Linux
  --item LNNNN        name the List item for all steps
  --env <name>         Mac pin: forward a variable; repeat for more
  --fetch <folder>     Mac pin: retrieve one ignored folder from the Mac
  --session-dir <dir>  use a worker session; put this before the command";

const CHECK: &str = "Usage: verify check [<package>] [--keep-going] [--features <list>]

Check every workspace target without producing executables: libraries,
binaries, tests, examples and benches.
A named package must exist. Cargo resolves features for the whole workspace.
--keep-going continues after a crate fails.
Names without a slash in --features belong to the named package.
Without a package, pass feature names unchanged.
Add workspace.metadata.dev.features to the requested features.
Try eligible targets in config/build_targets.conf order.
A producer's pin moves movable steps to one target.
Always run this check; do not reuse a saved result.";

const TEST: &str = r#"Usage: verify test [<package>[,<package>...]] [--test <name>] [flags]

Single package: verify test [<package>] [--test <name>]
Separate package names with commas. Omit names for the workspace.
One nextest call runs all named packages.
For several packages, use package/feature and omit --test.
The nextest Summary line gives the total for all selected packages.
Try eligible targets in config/build_targets.conf order.
The default order is Mac, natedev, then AWS.
A busy or unavailable Mac allows natedev to run the tests.
A test that requires Linux does not run on the Mac.
A waiting local test can retry on the Mac.

--test <name> runs one integration test target.
Repeat --filter <name> to select tests that contain any named text.
--gpu-tests only selects Hana GPU tests and uses only GPU targets.
--gpu-tests none selects all other tests.
The GPU selection also applies to any name, target, or ignored-test selection.
--run-ignored only selects ignored tests; with no package, all packages.
Do not combine an integration test target with --filter.
--features <list> enables features for the package.
Also add workspace.metadata.dev.features.
Cargo builds the package's test targets and workspace libraries as needed.
A full package run refuses examples that contain tests or set test = true.

A producer's Mac pin waits for the Mac without a local fallback.
With a Mac pin, repeat --env NAME to forward named environment variables.
--fetch <folder> retrieves one ignored folder from the Mac.
A producer's natedev pin runs on natedev.
A producer's pin to another target waits for that target without a fallback.
With a hana-gpu pin, --outside-daily-limit "<nate's words>" puts the run
outside daily_limit_usd.

A manual run without a worker session always runs the tests.
UNIT_RUN_DIR, UNIT_SESSION_DIR or --session-dir enables saved results.
In that session, reuse a pass only when the tree and inputs still match.
Filtered runs have separate results. Failed tests always run again.
A run that a signal or a hold stop ends saves no pass.
Test keys include configured result variables and each --env value.
Tests use fixed terminal values from direct.conf on every target.
The listed packages can use a tools checkout for tests.
The checkout uses the commit of verify.sh.
--no-cache ignores saved results. A pin to a named target also ignores them."#;

const LINT: &str = "Usage: verify lint [<package>] [--check]

Run mend repairs, nightly rustfmt, Taplo, then Clippy judgment.
Mend and Clippy cover the workspace. Clippy checks all targets and features.
Deny Clippy warnings. A clean judgment needs no Clippy repairs.
Status 101 permits Clippy repairs unless a kill or a hold prevents repairs.
Format after repairs, then judge again.
config/lint.conf selects mend, rustfmt and Clippy. Taplo always runs.

Format the named package and members that differ from HEAD.
No package formats all members.
--check reports findings without applying fixes.
With no change in a tracked file at the start, lint fails if it changes one.
In a list of commands, the start is before the first command.
The last lines name each changed file. Commit the repaired files.
With a change in a tracked file, lint judges the repaired files.
Tree writes stay on natedev under every routing flag.
Judgment uses the configured target order, or the pinned target.

A manual run without a worker session always runs lint.
UNIT_RUN_DIR, UNIT_SESSION_DIR or --session-dir enables saved results.
In that session, reuse a pass or failure when the tree and inputs match.
A workspace lint pass also answers each package.
A package lint result answers only that package.
Do not save a result if edits change the tree after judgment.
Do not save a result from a run that a signal or a hold stop ends.
--no-cache ignores saved results.";

const DOC: &str = "Usage: verify doc [<package>] [--features <list>]

Document the staged workspace with rustdoc. Deny warnings.
`copies.py hold` locks a standing checkout under the configured copies root.
Fill that checkout from the staged index. Exclude unstaged and untracked files.
Keep the real index unchanged.
Always run rustdoc, even with doc=off in config/lint.conf.
Try eligible targets in config/build_targets.conf order.
A producer's pin moves movable steps to one target.
A named package owns feature names without a slash.
Also add workspace.metadata.dev.features.

A Rust checkpoint requires a pass for its exact staged tree.
Save a pass under ~/.local/state/verify/doc_pass/<tree>.json.
A changed staged tree records no pass. Keep records across worker sessions.
Remove records older than 14 days when writing a record.";

const EXAMPLE: &str = "Usage: verify example [<package>] [--name <name>]

Run Clippy on examples on the first eligible target. Deny warnings.
A producer's pin moves movable steps to one target.
Without --name, check all examples in the selection.
Enable the example's required features for the named package.
Cargo resolves features for the whole workspace.
config/lint.conf can disable Clippy. Do not reuse a saved result.
Examples contain no tests. Use test for unit and integration tests.";

const BUILD: &str = "Usage: verify build [<package>] [--bin <name> | --example <name>]
                    [--release] [--features <list>] [--attached] [--linux-only]

Build binaries on an eligible target. A producer's pin moves the step.
--linux-only: the output must be Linux. The queue picks a Linux machine.
--bin selects one binary. --example selects one example.
Enable the example's required features when building an example.
--release selects the release profile.
Names without a slash in --features belong to the named package.
Without a package, pass feature names unchanged.
For a debug build, also add workspace.metadata.dev.features.
Cargo resolves features for the whole workspace.
Print local executables as binary: <path>.
Print remote executables as binary: <target>:<path>.
A Codex worker's call detaches and sends these lines as a message later.
--attached keeps the call in the foreground, so its caller reads them inline.
Always build; do not reuse a saved result.";

const FINAL: &str = "Usage: verify final [<package>] [--saved] [--tree <tree>]

Check all workspace targets, then run selected tests with nextest on natedev.
Add workspace.metadata.dev.features to both steps.
--gpu-tests only selects Hana GPU tests and uses only GPU targets for nextest.
--gpu-tests none selects all other tests.
Both modes keep the check step and save passes by test selection.
Check examples, but do not link them in nextest.
Refuse examples that contain tests or set test = true.
Run the full check and tests every time. Do not run lint or formatting.
The unit director uses this command for the final workspace gate.
A clean, unchanged workspace gets a saved pass when both steps succeed.
A named package runs its tests and saves no pass.
A producer's pin moves both steps and saves no pass.
A pinned final still requires a clean tree.
--saved reads a saved workspace pass; --tree selects its tree.
Return 0 for a matching pass, or 1 when the pass is absent or differs.
Save it under ~/.local/state/verify/final_pass/<tree>.json.
VERIFY_STATE_DIR changes the state folder.
Remove records older than 14 days when writing a record.";

const EXAMPLE_TEST: &str = "Usage: verify example-test

This command was removed. Examples contain no tests.
Use verify test [<package>[,<package>...]] for unit and integration tests.";

const HELP: &str = "Usage: verify help <command>

Print details for one command without starting verification.
-h and --help print short usage and return 0.
No arguments print short usage to stderr and return 2.
A missing or unknown help command prints short usage to stderr and returns 2.";

impl HelpTopic {
    pub(crate) const fn text(self) -> &'static str {
        match self {
            Self::Usage => USAGE,
            Self::Check => CHECK,
            Self::Test => TEST,
            Self::Lint => LINT,
            Self::Doc => DOC,
            Self::Example => EXAMPLE,
            Self::Build => BUILD,
            Self::Final => FINAL,
            Self::ExampleTest => EXAMPLE_TEST,
            Self::Help => HELP,
        }
    }
}
