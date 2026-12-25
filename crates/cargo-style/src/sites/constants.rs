//! Named values of the `sites` command.

// allow attributes
pub(super) const BOILERPLATE_LINTS: &[(&str, &str)] = &[
    ("clippy::expect_used", ".expect("),
    ("clippy::unwrap_used", ".unwrap("),
    ("clippy::panic", "panic!"),
];

// command
/// The flag that lists every listing rule in one reply.
pub(super) const ALL_FLAG: &str = "--all";
pub(crate) const SITES_SUBCOMMAND: &str = "sites";
/// The flag that names the listed commit in place of the ledger's synced commit.
pub(super) const TIP_FLAG: &str = "--tip";

// protocol
pub(super) const SITES_REPLY_SCHEMA: u32 = 2;

// display text
/// The maximum number of characters that a site's display text keeps, from the start of the
/// stripped line.
pub(super) const DISPLAY_LIMIT: usize = 200;

// Python regex interpreter
/// The variable that names the first Python interpreter that `scripts/lib/py` tries.
pub(super) const CLAUDE_PYTHON: &str = "CLAUDE_PYTHON";
pub(super) const PYTHON_REGEX_SEARCH: &str = r#"
import json
import re
import sys
matches = []
for index, search in enumerate(json.load(sys.stdin)):
    try:
        matcher = re.compile(search["pattern"])
    except re.error as error:
        json.dump({"index": index, "diagnostic": str(error)}, sys.stdout)
        sys.exit(0)
    matches.extend(matcher.search(line) is not None for line in search["lines"])
json.dump(matches, sys.stdout)
"#;
/// The `python3` paths that `scripts/lib/py` tries after the per-user profile, in order.
pub(super) const PACKAGE_PYTHONS: [&str; 2] =
    ["/opt/homebrew/bin/python3", "/usr/local/bin/python3"];
/// The folder that holds each user's profile; `scripts/lib/py` tries `<folder>/$USER/bin/python3`.
pub(super) const PER_USER_PROFILES: &str = "/etc/profiles/per-user";
pub(super) const PROFILE_PYTHON: &str = "bin/python3";
/// The command name that `scripts/lib/py` looks up on `PATH`.
pub(super) const PYTHON_COMMAND: &str = "python3";
/// Exits 0 only on Python 3.12 or newer, the floor that `scripts/lib/py` sets.
pub(super) const PYTHON_VERSION_CHECK: &str =
    "import sys; sys.exit(0 if sys.version_info >= (3, 12) else 1)";
pub(super) const SYSTEM_PYTHON: &str = "/run/current-system/sw/bin/python3";

// literals
pub(super) const FIXED_SPELLINGS: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "mod.rs",
    "lib.rs",
    "main.rs",
    "crate",
    "super",
    "self",
    "src",
];
pub(super) const FORMAT_MACROS: &str = concat!(
    "format|print|println|eprint|eprintln|write|writeln|panic|assert|assert_eq|assert_ne|",
    "debug_assert|debug_assert_eq|debug_assert_ne|todo|unimplemented|unreachable|matches|vec",
);
pub(super) const IDENTITY_NUMERICS: &[&str] = &["0", "1", "0.0", "1.0"];
pub(super) const INCLUDE_MACROS: &str = "include_str|include_bytes|embedded_asset|env|concat";
pub(super) const LITERAL_EXEMPTIONS: [&str; 3] = ["examples", "benches", "build.rs"];
pub(super) const MIN_NUMERIC_LITERAL_DIGITS: usize = 2;
pub(super) const MIN_STRING_LITERAL_CHARACTERS: usize = 2;

// manifests
pub(super) const BEVY_DEPENDENCY: &str = "bevy";
/// The path that stands for the root of the committed tree in the site generators.
pub(super) const COMMITTED_TREE_ROOT: &str = "/export";
pub(super) const DEPENDENCY_SECTIONS: [&str; 3] =
    ["dependencies", "dev-dependencies", "build-dependencies"];
pub(super) const KANA_DEPENDENCY: &str = "hana_kana";
pub(super) const KANA_LEAK_TYPES: &str = "Position|Displacement|Velocity|ToF32|ToI32|ToU32|ToUsize";

// module structure
pub(super) const ANTI_PATTERN_MODULE_STEMS: &[&str] = &[
    "helpers", "utils", "util", "common", "misc", "types", "model",
];
pub(super) const MODULE_ROOT_ITEM_KINDS: &str =
    "fn|struct|enum|trait|impl|const|static|type|union|macro_rules!";
pub(super) const MODULE_ROOT_PREVIEW_LIMIT: usize = 6;

// observer guards
pub(super) const OBSERVER_BODY_WINDOW: usize = 6;

// source mask
/// The last character position that can close an escaped char literal.
pub(super) const ESCAPED_CHAR_LIMIT: usize = 12;

// test spans
pub(super) const CFG_TEST: &str = "#[cfg(test)]";

// type sites
pub(super) const UNIT_SUFFIXES: &[&str] = &[
    "bytes", "deg", "degrees", "hz", "micros", "millis", "ms", "nanos", "px", "rad", "radians",
    "seconds", "secs",
];
pub(super) const VISIBILITY_PATTERN: &str = r"(?:pub(?:\([^)]*\))?\s+)?";
