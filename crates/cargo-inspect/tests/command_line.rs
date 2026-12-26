//! Check the public command line in an isolated directory.

mod support;

use std::fs;
use std::io;

use support::SETTINGS;
use support::inspect;
use support::refusal;
use support::tool_directory;
use support::with_tools;
use tempfile::TempDir;

const COMMANDS: &[&str] = &[
    "check", "test", "lint", "doc", "example", "build", "final", "help",
];
const RUN: &str = "20261225T082204-1464073-96dd";
const RUN_WITH_STAFF_ID: &str = "20261225T095100-7-00a0@staff-7";
const FLAGS: &[&str] = &[
    "--test",
    "--name",
    "--check",
    "--saved",
    "--tree",
    "--filter",
    "--gpu-tests",
    "--run-ignored",
    "--features",
    "--no-cache",
    "--replace",
    "--attached",
    "--linux-only",
    "--item",
    "--env",
    "--fetch",
    "--session-dir",
];

fn help(dir: &TempDir, words: &[&str]) -> io::Result<String> {
    let output = inspect(dir).args(words).output()?;
    assert_eq!(output.status.code(), Some(0), "{words:?}: {output:?}");
    assert!(output.stderr.is_empty(), "{words:?}: {output:?}");
    let text = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    for line in text.lines() {
        assert!(line.chars().count() < 80, "{line}");
    }
    Ok(text)
}

#[test]
fn help_goes_to_stdout_and_needs_no_settings() -> io::Result<()> {
    let dir = TempDir::new()?;
    let usage = help(&dir, &["-h"])?;
    assert_eq!(usage, help(&dir, &["--help"])?);
    assert!(usage.starts_with("Usage:\n  verify <command> [<package>] [flags]\n"));
    for (heading, names) in [("Commands:", COMMANDS), ("Flags:", FLAGS)] {
        let listed: Vec<_> = usage
            .lines()
            .skip_while(|line| *line != heading)
            .skip(1)
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        assert_eq!(listed, names);
    }
    for command in COMMANDS.iter().copied().chain(["example-test"]) {
        let text = help(&dir, &["help", command])?;
        assert!(
            text.starts_with(&format!("Usage: verify {command}")),
            "{text}"
        );
        assert!(
            text.lines().count() > 3 && !text.contains("Commands:"),
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn usage_errors_print_the_usage() -> io::Result<()> {
    let dir = TempDir::new()?;
    let usage = help(&dir, &["--help"])?;
    for words in [
        &[][..],
        &["help"],
        &["help", "fmt"],
        &["help", "test", "a"],
        &["fmt", "a"],
        &["fmt", "--attached"],
        &["fmt", "--mac", "x"],
        &["fmt", "--env", "1x"],
        &["build", "a", "--bin", "--release"],
        &["check", "--features", ""],
        &["check", "a", "--session-dir"],
        &["final", "--saved", "--tree"],
        &["--session-dir", "d"],
        &["--session-dir", "d", "help"],
        &["--session-dir", "d", "-h"],
        &["example", "--saved"],
        &["example", "--tree", "x"],
    ] {
        assert_eq!(refusal(&mut inspect(&dir), words)?, usage, "{words:?}");
    }
    for (words, command) in [
        (&["test", "a", "--filter"][..], "test"),
        (&["check", "--features"], "check"),
        (&["check", "--bin"], "check"),
        (&["check", "a", "--session-dir", "x"], "check"),
        (&["final", "--session-dir"], "final"),
        (&["final", "--help"], "final"),
        (&["build", "--example"], "build"),
        (&["example", "a", "--box-type"], "example"),
        (&["lint", "--region"], "lint"),
        (&["test", "a", "--features", "--no-cache"], "test"),
        (&["test", "a", "--filter", "--no-cache"], "test"),
        (&["build", "a", "--features", "--linux-only"], "build"),
        (&["build", "a", "--features", "--no-cache"], "build"),
        (&["test", "a", "--features", "--gpu-tests", "only"], "test"),
        (&["build", "a", "--features", "--gpu-tests"], "build"),
        (&["final", "--saved", "--env", "NAME"], "final"),
        (&["final", "--saved", "--fetch", "t"], "final"),
        (&["final", "--saved", "--mac", "x"], "final"),
        (&["final", "--saved", "--outside-daily-limit", "x"], "final"),
        (&["final", "--saved", "--linux-only"], "final"),
        (&["final", "--saved", "--attached"], "final"),
    ] {
        let expected = help(&dir, &["help", command])?;
        assert_eq!(refusal(&mut inspect(&dir), words)?, expected, "{words:?}");
    }
    Ok(())
}

#[test]
fn removed_forms_name_the_new_form() -> io::Result<()> {
    let dir = TempDir::new()?;
    let final_usage = "Usage: verify final [<package>] [--saved] [--tree <tree>]";
    for (words, usage) in [
        (&["final-pass"][..], final_usage),
        (
            &["lint", "--workspace"],
            "Usage: verify lint [<package>] [--check]",
        ),
        (
            &["example", "a", "demo"],
            "Usage: verify example [<package>] [--name <name>]",
        ),
        (
            &["test", "a", "smoke"],
            "Usage: verify test [<package>[,<package>...]] [--test <name>] [flags]",
        ),
        (&["final", "--tree", "HEAD"], final_usage),
        (&["final", "--saved", "--no-cache"], final_usage),
        (
            &["example-test"],
            "verify.sh: example-test is removed: examples carry no tests (user, 2026-10-04).",
        ),
    ] {
        let message = refusal(&mut inspect(&dir), words)?;
        assert_eq!(message.lines().next(), Some(usage), "{words:?}");
    }
    Ok(())
}

const EMPTY_STEP: &str = "a step list requires a step on each side of +.";
const STEP_CASES: &[(&[&str], &str)] = &[
    (&["check", "+"], EMPTY_STEP),
    (
        &["fmt", "a", "+", "check"],
        "a step list accepts only check, test, lint, and doc (fmt).",
    ),
    (&["test,lint", "a", "+"], EMPTY_STEP),
    (&["+", "check"], EMPTY_STEP),
    (&["check", "+", "+", "test"], EMPTY_STEP),
    (
        &["check", "+", "build"],
        "a step list accepts only check, test, lint, and doc (build).",
    ),
    (
        &["test,lint", "a", "+", "check"],
        r"a step list accepts only check, test, lint, and doc (test\,lint).",
    ),
    (
        &["", "+", "check"],
        "a step list accepts only check, test, lint, and doc ('').",
    ),
    (
        &["help", "+", "check"],
        "a step list accepts only check, test, lint, and doc (help).",
    ),
    (
        &["-h", "+", "check"],
        "a step list accepts only check, test, lint, and doc (-h).",
    ),
    (
        &["final-pass", "+", "check"],
        "a step list accepts only check, test, lint, and doc (final-pass).",
    ),
    (
        &["example-test", "+", "check"],
        "a step list accepts only check, test, lint, and doc (example-test).",
    ),
];

fn assert_refusal(dir: &TempDir, words: &[&str], message: &str) -> io::Result<()> {
    assert_eq!(
        refusal(&mut inspect(dir), words)?,
        format!("verify.sh: {message}\n"),
        "{words:?}"
    );
    Ok(())
}

#[test]
fn refusals_print_one_exact_line_and_start_no_program() -> io::Result<()> {
    let dir = TempDir::new()?;
    let mac_error = "--mac refused: You may not ask for a machine; only a producer can authorize a named machine.";
    let local_error = "--local refused: You may not ask for a machine; only a producer can authorize a named machine.";
    let target_error = "--target refused: You may not ask for a machine; only a producer can authorize a named machine.";
    let env_error = "--env 1x: not a variable name.";
    let limit_error = "--outside-daily-limit needs a value.";
    let attached = "--attached is a build flag: verify.sh build <package> --attached.";
    let linux_only = "--linux-only is a build flag: verify.sh build <package> --linux-only.";
    let fetch = "--fetch needs a folder relative to the repository root, such as target/shots.";
    let qualified = "use --features package/feature for several packages.";
    let gpu_scope = "--gpu-tests applies only to test and final.";
    let gpu = "use --gpu-tests only or --gpu-tests none once.";
    let item = "Use --item L<number> to name the List item.";
    let ignored = "use test [<package>[,<package>...]] --run-ignored only, without --test.";
    let empty = "the package list contains an empty name.";
    let verbs = "a verb list accepts only test, lint, doc and one optional package. Use commas between verbs.";
    let cases = [
        (&["test", "--mac"][..], mac_error),
        (&["test", "a", "--mac", "x"], mac_error),
        (&["build", "a", "--features", "--mac"], mac_error),
        (&["example", "a", "--name", "--mac"], mac_error),
        (&["build", "a", "--example", "--mac", "x"], mac_error),
        (&["final", "--tree", "--saved", "--mac", "x"], mac_error),
        (&["fmt", "--gpu-tests", "only"], gpu_scope),
        (&["test", "--local"], local_error),
        (&["test", "a", "--local", "x"], local_error),
        (&["test", "--target"], target_error),
        (&["test", "a", "--target", "x"], target_error),
        (&["check", "a", "--gpu-tests", "only"], gpu_scope),
        (&["lint,doc", "--gpu-tests", "only"], gpu_scope),
        (&["test", "--gpu-tests"], gpu),
        (&["test", "--tree", "x", "--gpu-tests", "x"], gpu),
        (&["test", "--bogus", "--mac", "x"], mac_error),
        (&["check", "a", "b", "--env", "1x"], env_error),
        (&["test", "--run-ignored"], ignored),
        (&["test", "--env"], "--env : not a variable name."),
        (&["test", "--outside-daily-limit"], limit_error),
        (&["check", "a", "+", "test", "--gpu-tests", "bad"], gpu),
        (&["test", "--gpu-tests", "x"], gpu),
        (&["test", "--gpu-tests=only"], gpu),
        (&["test", "--gpu-tests", "only", "--gpu-tests", "none"], gpu),
        (&["test", "a", "--attached"], attached),
        (&["test", "a", "--filter", "--attached"], attached),
        (&["test", "a", "--linux-only"], linux_only),
        (&["test", "a", "--features", "--linux-only"], linux_only),
        (&["check", "--item", "12"], item),
        (&["check", "--item", "L0"], item),
        (&["check", "--item"], item),
        (&["test", "--run-ignored", "all"], ignored),
        (
            &["test", "a", "--test", "t", "--run-ignored", "only"],
            ignored,
        ),
        (&["test", ",a"], empty),
        (&["test", "a,"], empty),
        (&["test", "a,,b"], empty),
        (
            &["test", "a, b"],
            "use commas without spaces between package names.",
        ),
        (&["test", "a,b,a"], "repeated package: a"),
        (
            &["test", "a,b", "--test", "t"],
            "--test accepts only one package.",
        ),
        (&["test", "a,b", "--features", "x"], qualified),
        (&["test", "a,b", "--features", "a/x,,b/y"], qualified),
        (&["test", "a,b", "--features", ","], qualified),
        (&["test", "a,b", "--features", ",a/x"], qualified),
        (&["test,unknown"], verbs),
        (&["test,build"], verbs),
        (&["test,"], verbs),
        (&["test,,doc"], verbs),
        (&["test,lint", "--test", "one"], verbs),
        (&["test,lint", "+"], verbs),
        (&["test,lint", "a,b"], verbs),
        (&["test,test"], "repeated verb: test"),
        (&["test,lint,test"], "repeated verb: test"),
        (&["doc,lint,lint"], "repeated verb: lint"),
        (&["test", "--env", "1x"], env_error),
        (
            &["test", "--fetch", "target/a", "--fetch", "target/b"],
            "--fetch is given twice; name one folder.",
        ),
        (&["test", "--fetch"], fetch),
        (&["test", "a", "--filter", "--fetch"], fetch),
        (&["test", "--outside-daily-limit", ""], limit_error),
    ];
    for (words, message) in cases.into_iter().chain(STEP_CASES.iter().copied()) {
        assert_refusal(&dir, words, message)?;
    }
    Ok(())
}

#[test]
fn a_wrong_replace_prints_one_exact_line() -> io::Result<()> {
    let dir = TempDir::new()?;
    let not_a_number = |value: &str| {
        format!(
            "--replace {value} is not a run number. Use the number in the start message of the run, for example 20261225T082204-1464073-96dd. A run with no start message has no number"
        )
    };
    for value in [
        "12:34",
        "20261225T082204-1464073",
        "20261225T082204-1464073-96dd-1",
        "20261225T082204-1464073-96dd ",
        "20261225T082204-1464073-96DD",
        "20261225T082204-1464073-96d",
        "20261225T082204--96dd",
        "20261225T082204-+7-96dd",
        "2026122T0822041-1464073-96dd",
        "20261225082204-1464073-96dd",
        "20261225T082204-1464073-96dd@a\nb",
        "@20261225T082204-1464073-96dd",
        "--item",
    ] {
        assert_refusal(&dir, &["check", "--replace", value], &not_a_number(value))?;
    }
    let nothing = not_a_number("(nothing)");
    let wrong = not_a_number("x");
    let query = "--replace needs a run. A saved result query starts no run.";
    for (words, message) in [
        (&["check", "--replace"][..], nothing.as_str()),
        (&["check", "--replace", ""], &nothing),
        (
            &["check", "+", "--replace", "x", "test", "--mac", "x"],
            &wrong,
        ),
        (&["check", "--replace", RUN, "--replace", "x"], &wrong),
        (&["final", "--saved", "--replace", "x"], &wrong),
        (&["test,unknown", "--replace", "x"], &wrong),
        (&["--session-dir", "d", "--replace", "x"], &wrong),
        (&["--session-dir", "d", "help", "--replace", "x"], &wrong),
        (
            &["check", "--replace", "x", "--item", "12"],
            "Use --item L<number> to name the List item.",
        ),
        (&["check", "--replace", "x", "+"], EMPTY_STEP),
        (&["final", "--saved", "--replace", RUN], query),
        (&["--replace", RUN, "final", "--saved", "a"], query),
    ] {
        assert_refusal(&dir, words, message)?;
    }
    Ok(())
}

#[test]
fn words_that_verify_ignored_now_refuse() -> io::Result<()> {
    let dir = TempDir::new()?;
    for (words, word) in [
        (&["check", "--no-cache"][..], "--no-cache"),
        (&["build", "--no-cache"], "--no-cache"),
        (&["doc", "--no-cache"], "--no-cache"),
        (&["example", "--no-cache"], "--no-cache"),
        (&["final", "--no-cache"], "--no-cache"),
        (&["example", "a", "--features", "x"], "--features"),
        (&["example", "--session-dir"], "--session-dir"),
        (&["final", "--saved", "a"], "a"),
        (&["example", "--name", "x", "--name", "y"], "--name"),
        (
            &["final", "--saved", "--tree", "x", "--tree", "y"],
            "--tree",
        ),
        (&["check", "--item", "L1", "--item", "L2"], "--item"),
        (
            &["build", "--features", "x", "--features", "y"],
            "--features",
        ),
    ] {
        let message = refusal(&mut inspect(&dir), words)?;
        assert_eq!(message.lines().count(), 1, "{words:?}: {message}");
        assert!(message.starts_with("verify.sh:"), "{words:?}: {message}");
        assert!(
            message
                .split_whitespace()
                .any(|part| part.trim_matches(['.', ':', '\'', '`']) == word),
            "{words:?}: {message}"
        );
    }
    Ok(())
}

#[test]
fn a_missing_root_manifest_stops_before_metadata() -> io::Result<()> {
    let dir = tool_directory()?;
    let root = dir.path().canonicalize()?;
    fs::remove_file(root.join("Cargo.toml"))?;
    fs::create_dir_all(root.join("scripts/copies"))?;
    fs::write(root.join("scripts/copies/copies.py"), "")?;
    fs::write(root.join("flake.nix"), "")?;
    let child = root.join("member");
    fs::create_dir(&child)?;
    fs::write(child.join("Cargo.toml"), "[package]")?;
    std::os::unix::fs::symlink("/bin/sh", root.join("git"))?;
    fs::write(child.join("rev-parse"), "cd .. && pwd -P\n")?;
    fs::write(root.join("broken.toml"), "[broken")?;
    for (folder, words, settings) in [
        (&root, &["check"][..], "settings.toml"),
        (&child, &["test", "a"], "settings.toml"),
        (&root, &["test", "b"], "broken.toml"),
    ] {
        let mut command = with_tools(&dir)?;
        command
            .current_dir(folder)
            .env(SETTINGS, root.join(settings));
        let message = refusal(&mut command, words)?;
        assert_eq!(
            message,
            format!(
                "verify.sh: {} has no Cargo.toml; verify.sh checks Cargo repositories only\n",
                root.display()
            )
        );
        assert_eq!(fs::read_to_string(root.join("calls"))?, "");
    }
    Ok(())
}

#[test]
fn manifest_errors_stop_before_the_first_step() -> io::Result<()> {
    let dir = tool_directory()?;
    let manifest = dir.path().canonicalize()?.join("Cargo.toml");
    let prebuild = format!(
        "prebuild: {}: workspace.metadata.dev.prebuild.tool.env must be a variable name\n",
        manifest.display()
    );
    for (words, table, expected) in [
        (
            &["check", "a"][..],
            "features = 4",
            "verify.sh: workspace.metadata.dev.features must be a list of strings\n",
        ),
        (
            &["final", "a"],
            "claude_checkout = {}",
            "verify.sh: workspace.metadata.dev.claude_checkout must be a table with a variable name and a list of package names\n",
        ),
        (
            &["lint", "a", "+", "test", "b"],
            "prebuild.tool.env = '1x'",
            prebuild.as_str(),
        ),
    ] {
        fs::write(&manifest, format!("[workspace.metadata.dev]\n{table}"))?;
        assert_eq!(
            refusal(&mut with_tools(&dir)?, words)?,
            expected,
            "{words:?}"
        );
        assert_eq!(fs::read_to_string(dir.path().join("calls"))?, "");
    }
    Ok(())
}

#[test]
fn an_unknown_package_stops_before_the_first_step() -> io::Result<()> {
    let dir = tool_directory()?;
    for (words, package) in [
        (&["check", "missing"][..], "missing"),
        (&["test", "a,missing"], "missing"),
        (&["check", "a", "+", "lint", "missing"], "missing"),
        (&["check", "a,b"], "a,b"),
        (&["check", "a,b", "--features", "x"], "a,b"),
    ] {
        let message = refusal(&mut with_tools(&dir)?, words)?;
        assert_eq!(
            message,
            format!("verify.sh: package {package} not found in workspace\n"),
            "{words:?}"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("calls"))?,
            "metadata --no-deps --format-version 1\n",
            "{words:?}"
        );
    }
    Ok(())
}

#[test]
fn a_valid_call_goes_to_the_script_with_its_words() -> io::Result<()> {
    let named = "metadata --no-deps --format-version 1\nverify\n";
    let workspace = "verify\n";
    let dir = tool_directory()?;
    for (words, calls) in [
        (&["check"][..], workspace),
        (&["check", "+", "test", "+", "doc"], workspace),
        (&["check", "a", "+", "test", "b,a", "+", "doc", "b"], named),
        (
            &["test", "", "--outside-daily-limit", "approved run"],
            workspace,
        ),
        (&["test", "a", "+", "lint", "a", "--item", "L12"], named),
        (
            &[
                "--replace",
                RUN,
                "check",
                "+",
                "--replace",
                RUN_WITH_STAFF_ID,
                "doc",
            ],
            workspace,
        ),
        (&["--session-dir", "a folder", "lint", "--check"], workspace),
        (&["test", "a,b", "--features", "a/x , b/y"], named),
        (&["final", "--saved", "--tree", "HEAD"], workspace),
    ] {
        assert_forwarded(&dir, words, calls)?;
    }
    let manifest = dir.path().join("Cargo.toml");
    fs::remove_file(&manifest)?;
    let queries = [
        &["final", "--saved"][..],
        &["final", "--saved", "--gpu-tests", "only"],
    ];
    for words in queries {
        assert_forwarded(&dir, words, workspace)?;
    }
    fs::write(manifest, "[broken")?;
    for words in queries {
        assert_forwarded(&dir, words, workspace)?;
    }
    Ok(())
}

fn assert_forwarded(dir: &TempDir, words: &[&str], calls: &str) -> io::Result<()> {
    let output = with_tools(dir)?.args(words).output()?;
    assert!(output.stderr.is_empty(), "{words:?}: {output:?}");
    assert_eq!(output.status.code(), Some(37), "{words:?}: {output:?}");
    assert_eq!(
        output.stdout,
        format!("{}\0", words.join("\0")).as_bytes(),
        "{words:?}"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("calls"))?,
        calls,
        "{words:?}"
    );
    Ok(())
}

#[test]
fn a_wrong_setting_names_the_cause() -> io::Result<()> {
    let dir = TempDir::new()?;
    fs::write(dir.path().join("Cargo.toml"), "[workspace]\n")?;
    let mut command = inspect(&dir);
    command.arg("check");
    assert!(refusal(&mut command, &[])?.contains(SETTINGS));
    let file = dir.path().join("missing.toml");
    command.env(SETTINGS, &file);
    assert!(refusal(&mut command, &[])?.contains("missing.toml"));
    fs::write(&file, "")?;
    assert!(refusal(&mut command, &[])?.contains("verify_script"));
    fs::write(&file, "verify_script = 'absent.sh'")?;
    let message = refusal(&mut command, &[])?;
    assert!(
        message.contains("verify_script") && message.contains("absent.sh"),
        "{message}"
    );
    Ok(())
}

#[test]
fn faults_before_the_first_step_give_the_status_of_today() -> io::Result<()> {
    let dir = tool_directory()?;
    let root = dir.path();
    let missing = root.join("missing.toml");
    let invalid = root.join("invalid.toml");
    let directory = root.join("directory.toml");
    let settings = root.join("settings.toml");
    fs::write(&invalid, "[broken")?;
    fs::write(
        &directory,
        format!("verify_script = '{}'\n", root.display()),
    )?;
    fs::remove_file(root.join("bash"))?;
    let absent = io::Error::from_raw_os_error(2);
    for (path, status, message) in [
        (
            None,
            2,
            format!("verify.sh: set {SETTINGS} to the settings file\n"),
        ),
        (
            Some(&missing),
            2,
            format!("verify.sh: {}: {absent}\n", missing.display()),
        ),
        (
            Some(&invalid),
            2,
            format!("verify.sh: {}: TOML parse error", invalid.display()),
        ),
        (
            Some(&directory),
            2,
            format!(
                "verify.sh: verify_script is not a file: {}\n",
                root.display()
            ),
        ),
        (
            Some(&settings),
            1,
            format!("verify.sh: cannot start bash for verify_script: {absent}\n"),
        ),
    ] {
        let mut command = inspect(&dir);
        if let Some(file) = path {
            command.env(SETTINGS, file);
        }
        let output = command.arg("check").output()?;
        assert_eq!(output.status.code(), Some(status), "{path:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{path:?}: {output:?}");
        let stderr = String::from_utf8(output.stderr).map_err(io::Error::other)?;
        if path == Some(&invalid) {
            assert!(stderr.starts_with(&message), "{stderr}");
        } else {
            assert_eq!(stderr, message, "{path:?}");
        }
    }
    Ok(())
}

#[test]
fn metadata_runs_in_the_present_folder() -> io::Result<()> {
    let dir = tool_directory()?;
    let root = dir.path().canonicalize()?;
    let child = root.join("member");
    fs::create_dir(&child)?;
    std::os::unix::fs::symlink("/bin/sh", root.join("git"))?;
    fs::write(child.join("rev-parse"), "cd .. && pwd -P\n")?;
    fs::write(
        child.join("metadata"),
        "pwd -P > metadata-folder\n. ../metadata\n",
    )?;
    let output = with_tools(&dir)?
        .current_dir(&child)
        .args(["test", "a"])
        .output()?;
    assert_eq!(output.status.code(), Some(37), "{output:?}");
    assert_eq!(
        fs::read_to_string(child.join("metadata-folder"))?,
        format!("{}\n", child.display())
    );
    Ok(())
}
