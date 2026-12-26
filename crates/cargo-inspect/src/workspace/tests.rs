use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::num::NonZeroUsize;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;

use cargo_metadata::Metadata;
use serde_json::json;
use tempfile::TempDir;

use super::DevTable;
use super::DevUse;
use super::Platform;
use super::WorkspaceFacts;
use super::environment;
use super::manifest::Checkout;
use crate::call::OneOrMore;
use crate::cargo_command;
use crate::cargo_command::DevFeatureUse;
use crate::cargo_command::Inputs;
use crate::cargo_command::TestOptions;
use crate::cli::tests;
use crate::constants::EXPIRING_LIMIT;
use crate::constants::HANG_GUARD;

type TestResult = Result<(), Box<dyn Error>>;

#[test]
fn opened_workspace_keeps_the_manifest_values() -> TestResult {
    let dir = TempDir::new()?;
    let root = dir.path();
    let manifest = root.join("Cargo.toml");
    fs::write(&manifest, "workspace.metadata.dev.features=['trace']")?;
    let opened = super::OpenedWorkspace::read(root, root.to_owned(), DevUse::Features)?;
    fs::write(manifest, "workspace.metadata.dev.features=['log']")?;
    assert_eq!(opened.dev.features, ["trace"]);
    Ok(())
}

#[test]
fn manifest_values() -> TestResult {
    let text = r"
        [workspace.metadata.dev]
        features = ['trace', 'b/log']
        claude_checkout = { variable = '_TOOLS2', packages = ['a-one','b_2'] }
        prebuild.tool = { target='guest', env='BIN', for=['b_2'] }
    ";
    let dev = DevTable::parse(text, DevUse::Tests)?;
    assert_eq!(dev.features, ["trace", "b/log"]);
    let Checkout::Required { variable, packages } = dev.checkout else {
        return Err("expected a tools checkout".into());
    };
    assert_eq!(variable.as_ref(), "_TOOLS2");
    let names: Vec<_> = packages.iter().map(AsRef::as_ref).collect();
    assert_eq!(names, ["a-one", "b_2"]);
    let [build] = dev.prebuilds.as_slice() else {
        return Err("expected one prebuild".into());
    };
    assert_eq!(
        build.for_packages(),
        &OneOrMore::new("b_2".to_owned(), vec![])
    );
    assert_eq!(
        build.platforms(),
        &OneOrMore::new(Platform::Linux, vec![Platform::Macos])
    );
    for manifest in [
        "",
        "workspace.metadata.dev.claude_checkout = 1",
        "workspace.metadata.dev.prebuild = false",
    ] {
        let dev = DevTable::parse(manifest, DevUse::Features)?;
        assert_eq!(dev.features, Vec::<String>::new());
        assert_eq!(dev.checkout, Checkout::None);
        assert_eq!(dev.prebuilds.len(), 0);
    }
    Ok(())
}

#[test]
fn invalid_features_take_priority() {
    for text in [
        "[broken",
        "workspace = 1",
        "workspace.metadata = false",
        "workspace.metadata.dev = []",
        "workspace.metadata.dev.features = 'x'",
        "[workspace.metadata.dev]\nfeatures=['x',2]\nclaude_checkout=0",
    ] {
        for usage in [DevUse::Features, DevUse::Tests] {
            assert_eq!(
                DevTable::parse(text, usage)
                    .map_err(|error| error.to_string())
                    .err()
                    .as_deref(),
                Some("verify.sh: workspace.metadata.dev.features must be a list of strings"),
                "{text}"
            );
        }
    }
}

#[test]
fn invalid_checkout() {
    for value in [
        "false",
        "{ variable='TOOLS' }",
        "{ variable='1A', packages=['a'] }",
        "{ variable='TOOLS', packages=[] }",
        "{ variable='TOOLS', packages=['a/b'] }",
        "{ variable='TOOLS', packages=[1] }",
        "{ variable='TOOLS', packages=['a'], extra=1 }",
    ] {
        let text = format!("workspace.metadata.dev.claude_checkout = {value}");
        assert_eq!(
            DevTable::parse(&text, DevUse::Tests)
                .map_err(|error| error.to_string())
                .err()
                .as_deref(),
            Some(
                "verify.sh: workspace.metadata.dev.claude_checkout must be a table with a variable name and a list of package names"
            ),
            "{value}"
        );
    }
}

#[test]
fn invalid_prebuild() {
    for (entry, error) in [
        (" = []", " must be a table"),
        (".a = 1", ".a must be a table"),
        (".a.more = false", ".a: unknown key more"),
        (".a = {}", ".a.env must be a non-empty string"),
        (".a.env='X-Y'", ".a.env must be a variable name"),
        (
            ".a.env='COPIES_MIRROR_LEASE_FDS'",
            ".a.env: the runner sets COPIES_MIRROR_LEASE_FDS.",
        ),
        (
            ".a={env='X',for=[]}",
            ".a.for must be a non-empty list of package names",
        ),
        (".a={env='X',for=[1]}", ".a.for must be a non-empty string"),
        (
            ".a={env='X',for=['a'],target=''}",
            ".a.target must be a non-empty string",
        ),
        (
            ".a={env='X',for=['a'],platforms=['win']}",
            ".a.platforms must be a non-empty list of linux and macos",
        ),
        (
            ".a={env='X',for=['a'],platforms=[]}",
            ".a.platforms must be a non-empty list of linux and macos",
        ),
    ] {
        let text = format!("workspace.metadata.dev.prebuild{entry}");
        assert_eq!(
            DevTable::parse(&text, DevUse::Tests)
                .map_err(|error| error.to_string())
                .err()
                .as_deref(),
            Some(format!("workspace.metadata.dev.prebuild{error}").as_str()),
            "{text}"
        );
    }
}

fn examples(root: &Path) -> serde_json::Result<WorkspaceFacts> {
    let data = json!({
        "packages":[
            {"name":"a","id":"a","version":"1.0.0","dependencies":[],"features":{},
             "manifest_path":root.join("a/Cargo.toml"), "targets":[
                {"name":"clean","kind":["example"],"src_path":root.join("a/examples/clean.rs"),"test":false}
             ]},
            {"name":"b","id":"b","version":"1.0.0","dependencies":[],"features":{},
             "manifest_path":root.join("b/Cargo.toml"),"targets":[
                {"name":"demo","kind":["example"],"src_path":root.join("b/examples/demo/main.rs"),"test":true},
                {"name":"alpha","kind":["example"],"src_path":root.join("b/examples/alpha.rs"),"test":false}
             ]}
        ],
        "workspace_members":["a","b"],"workspace_root":root,"target_directory":root.join("out"),"version":1
    });
    Ok(WorkspaceFacts::from(serde_json::from_value::<Metadata>(
        data,
    )?))
}

#[test]
fn example_scope_and_fault_order() -> TestResult {
    let dir = TempDir::new()?;
    let root = dir.path();
    let demo = root.join("b/examples/demo");
    fs::create_dir_all(demo.join("inner"))?;
    fs::create_dir_all(root.join("a/examples"))?;
    fs::write(
        root.join("a/examples/clean.rs"),
        "// #[test]\nfn main() { let s = \"#[test]\"; }",
    )?;
    fs::write(demo.join("main.rs"), "#[test]")?;
    fs::write(demo.join("first.txt"), "#[test]")?;
    fs::write(
        demo.join("inner/check.rs"),
        "// #[test]\n  #[rt::test]\n#[test]",
    )?;
    fs::write(root.join("b/examples/alpha.rs"), "#[cfg(test)]\n#[test]")?;
    let facts = examples(root)?;
    let member = facts.member(&tests::package("b")?)?;
    assert_eq!(
        member.manifest_path.as_std_path(),
        root.join("b/Cargo.toml")
    );
    for line in [
        "test a",
        "test b --filter x",
        "test b --test api",
        "test b --run-ignored only",
        "check b",
    ] {
        facts.check_examples(&tests::command(line)?)?;
    }
    let path = root.display();
    let errors = format!(
        "example demo holds a test: {path}/b/examples/demo/inner/check.rs:2 has #[rt::test], and examples carry no tests.\n\
         move it into b's src/ or tests/, or delete it.\n\n\
         example demo sets test = true in {path}/b/Cargo.toml, and examples carry no tests.\n\
         remove test = true from its [[example]] entry.\n\n\
         example alpha holds a test: {path}/b/examples/alpha.rs:1 has #[cfg(test)], and examples carry no tests.\n\
         move it into b's src/ or tests/, or delete it."
    );
    for line in [
        "test",
        "test b --features fast --gpu-tests only",
        "test a,b",
        "final a",
    ] {
        let result = facts.check_examples(&tests::command(line)?);
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            Some(errors.as_str()),
            "{line}"
        );
    }
    fs::write(root.join("a/examples/clean.rs"), "  #[test]")?;
    assert_eq!(
        facts
            .check_examples(&tests::command("test a")?)
            .err()
            .map(|error| error.to_string()),
        Some(format!(
            "example clean holds a test: {path}/a/examples/clean.rs:1 has #[test], and examples carry no tests.\nmove it into a's src/ or tests/, or delete it."
        ))
    );
    Ok(())
}

#[test]
fn unknown_examples_and_build_targets() -> TestResult {
    let dir = TempDir::new()?;
    let facts = examples(dir.path())?;
    let dev = DevTable::parse("", DevUse::Features)?;
    let options = Inputs {
        doc_jobs: NonZeroUsize::MIN,
        tests:    TestOptions {
            gpu_filter:   "test(draw)",
            platform:     Platform::Linux,
            dev_features: DevFeatureUse::CommandAndTargets,
        },
    };
    for (line, expected) in [
        (
            "example a --name demo",
            "verify.sh: example demo not found in package a",
        ),
        (
            "example --name absent",
            "verify.sh: example absent not found in workspace",
        ),
        ("build a --bin app", "verify.sh: package a has no bin app"),
        (
            "build --example absent",
            "verify.sh: workspace has no example absent",
        ),
        (
            "build a",
            "verify.sh: package a has no binary; name an example with --example <name>",
        ),
        (
            "build",
            "verify.sh: workspace has no binary; name an example with --example <name>",
        ),
    ] {
        let result = cargo_command::commands(&tests::command(line)?, &facts, &dev, &options);
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            Some(expected),
            "{line}"
        );
    }
    Ok(())
}

type Shell = BTreeMap<String, String>;

fn fake_direnv(home: &Path, folder: &Path) -> std::io::Result<Shell> {
    fs::create_dir_all(folder)?;
    symlink("/bin/sh", folder.join("direnv"))?;
    fs::write(folder.join("calls"), "")?;
    fs::write(
        folder.join("show_dump"),
        r#"printf 'show_dump\n' >> calls
[ "$1" = "bad data" ] && exit 1
printf '%s\n' "$1"
"#,
    )?;
    fs::write(
        folder.join("status"),
        r#"printf 'status %s\n' "$1" >> calls
printf '%s\n' "$STATUS_JSON"
"#,
    )?;
    fs::write(folder.join("allow"), r#"printf 'allow %s\n' "$1" >> calls"#)?;
    fs::write(
        folder.join("export"),
        r#"printf 'export %s\n' "$1" >> calls
printf '%s\n' "$EXPORT_JSON"
"#,
    )?;
    Ok(BTreeMap::from([
        ("PATH".into(), folder.display().to_string()),
        ("HOME".into(), home.display().to_string()),
        (
            "EXPORT_JSON".into(),
            r#"{"IN_NIX_SHELL":"new","OLD":null,"NEW":"added"}"#.into(),
        ),
        ("OLD".into(), "remove".into()),
    ]))
}

#[test]
fn shell_choice() -> TestResult {
    let dir = TempDir::new()?;
    let home = dir.path().canonicalize()?;
    let folder = home.join("project/member");
    let mut base = fake_direnv(&home, &folder)?;
    let load = |base: &Shell| environment(&folder, base, &[], "work-", HANG_GUARD);
    assert_eq!(load(&base)?, base);
    let mut stale = base.clone();
    stale.insert("NIX_ENV_ENVRC".into(), "previous".into());
    assert_eq!(load(&stale)?, base);
    fs::write(home.join(".envrc"), "")?;
    let nearest = home.join("project/.envrc");
    fs::write(&nearest, "")?;
    base.insert("IN_NIX_SHELL".into(), "old".into());
    assert_eq!(load(&base)?, base);
    assert_eq!(fs::read_to_string(folder.join("calls"))?, "");
    base.remove("IN_NIX_SHELL");
    let loaded = load(&base)?;
    assert_eq!(loaded["IN_NIX_SHELL"], "new");
    assert_eq!(loaded["NEW"], "added");
    assert_eq!(loaded.get("OLD"), None);
    assert_eq!(loaded["HOME"], base["HOME"]);
    assert_eq!(loaded["NIX_ENV_ENVRC"], nearest.display().to_string());
    assert_eq!(fs::read_to_string(folder.join("calls"))?, "export json\n");
    fs::write(folder.join("flake.nix"), "")?;
    assert_eq!(
        load(&base).err().map(|error| error.to_string()),
        Some(format!(
            "nix_env: {}: the flake requires a worktree .envrc",
            folder.display()
        ))
    );
    Ok(())
}

#[test]
fn stale_flake_shell() -> TestResult {
    let dir = TempDir::new()?;
    let folder = dir.path().canonicalize()?;
    let mut base = fake_direnv(&folder, &folder)?;
    fs::write(folder.join("flake.nix"), "")?;
    fs::write(folder.join(".envrc"), "")?;
    base.insert("IN_NIX_SHELL".into(), "old".into());
    base.insert(
        "DIRENV_FILE".into(),
        folder.join(".envrc").display().to_string(),
    );
    base.insert("DIRENV_WATCHES".into(), "invalid".into());
    base.insert("NIX_DIRENV_DID_FALLBACK".into(), "1".into());
    fs::write(
        folder.join("export"),
        r#"
if [ -n "$DIRENV_WATCHES$IN_NIX_SHELL$NIX_DIRENV_DID_FALLBACK" ]; then exit 9; fi
printf '%s\n' "$EXPORT_JSON"
"#,
    )?;
    let load = |base: &Shell| environment(&folder, base, &[], "work-", HANG_GUARD);
    assert_eq!(load(&base)?["IN_NIX_SHELL"], "new");
    base.insert(
        "EXPORT_JSON".into(),
        r#"{"IN_NIX_SHELL":"new","NIX_DIRENV_DID_FALLBACK":"1"}"#.into(),
    );
    assert_eq!(
        load(&base).err().map(|error| error.to_string()),
        Some(format!(
            "nix_env: {}: direnv loaded an older nix shell",
            folder.display()
        ))
    );
    Ok(())
}

#[test]
fn trusted_shell_files() -> TestResult {
    let dir = TempDir::new()?;
    let home = dir.path().canonicalize()?;
    let trusted = home.join("projects");
    let entry = trusted.join("source/.git/worktrees/linked");
    fs::create_dir_all(&entry)?;
    fs::write(entry.join("commondir"), "../..\n")?;
    fs::write(entry.join("HEAD"), "ref: refs/heads/topic\n")?;
    fs::write(
        entry.join("gitdir"),
        format!("{}/linked/.git\n", home.display()),
    )?;
    fs::create_dir(home.join("linked"))?;
    fs::write(
        home.join("linked/.git"),
        format!("gitdir: {}\n", entry.display()),
    )?;
    let alias = home.join("alias");
    symlink(&home, &alias)?;
    for (name, shell_home) in [
        ("projects/app", &home),
        ("work-demo", &home),
        ("linked", &home),
        ("work-other", &alias),
    ] {
        let folder = home.join(name);
        let envrc = folder.join(".envrc");
        let mut base = fake_direnv(shell_home, &folder)?;
        fs::write(&envrc, "")?;
        let calls = folder.join("calls");
        let load = |base: &Shell| {
            environment(
                &folder,
                base,
                std::slice::from_ref(&trusted),
                "work-",
                HANG_GUARD,
            )
        };
        load(&base)?;
        assert_eq!(
            fs::read_to_string(&calls)?,
            format!("status --json\nallow {}\nexport json\n", envrc.display()),
            "{name}"
        );
        fs::write(&calls, "")?;
        base.insert(
            "STATUS_JSON".into(),
            json!({"state":{"foundRC":{"path":envrc,"allowed":0}}}).to_string(),
        );
        load(&base)?;
        assert_eq!(
            fs::read_to_string(calls)?,
            "status --json\nexport json\n",
            "{name}"
        );
    }
    Ok(())
}

#[test]
fn untrusted_shell_file() -> TestResult {
    let dir = TempDir::new()?;
    let home = dir.path().canonicalize()?;
    let trusted = home.join("projects");
    let folder = trusted.join("app directory");
    let base = fake_direnv(&home, &folder)?;
    let envrc = folder.join(".envrc");
    fs::write(home.join("outside"), "")?;
    symlink(home.join("outside"), &envrc)?;
    fs::write(
        folder.join("export"),
        "printf 'info\\nblocked\\n' >&2\nexit 1\n",
    )?;
    let result = environment(&folder, &base, &[trusted], "work-", HANG_GUARD);
    assert_eq!(
        result.err().map(|error| error.to_string()),
        Some(format!(
            "nix_env: {}: blocked; run direnv allow '{}'",
            folder.display(),
            envrc.display()
        ))
    );
    assert_eq!(fs::read_to_string(folder.join("calls"))?, "");
    Ok(())
}

#[test]
fn direnv_errors() -> TestResult {
    let dir = TempDir::new()?;
    let folder = dir.path().canonicalize()?;
    let mut base = fake_direnv(&folder, &folder)?;
    fs::write(folder.join(".envrc"), "")?;
    let load = |base: &Shell, limit| {
        environment(&folder, base, &[], "work-", limit)
            .err()
            .map(|error| error.to_string())
    };
    for (diff, reason) in [
        ("[]", "direnv export is not a JSON object"),
        (
            r#"{"X=Y":"no"}"#,
            "direnv export has an invalid variable name",
        ),
        (r#"{"X":42}"#, "direnv export has an invalid value for X"),
        (
            r#"{"X":"a\u0000b"}"#,
            "direnv export has an invalid value for X",
        ),
        ("", ".envrc loaded but no nix shell (IN_NIX_SHELL unset)"),
    ] {
        base.insert("EXPORT_JSON".into(), diff.into());
        assert_eq!(
            load(&base, HANG_GUARD),
            Some(format!("nix_env: {}: {}", folder.display(), reason)),
            "{diff}"
        );
    }
    let fifo = folder.join("gate");
    // `rustix` has no `mkfifoat` on macOS.
    let output = Command::new("mkfifo").arg(&fifo).output()?;
    assert!(output.status.success(), "{output:?}");
    let gate = fs::OpenOptions::new().read(true).write(true).open(&fifo)?;
    for (script, limit, reason) in [
        ("exit 7\n", HANG_GUARD, "direnv exit 7"),
        (
            "exec 1>&- 2>&-\nkill -STOP $$\n",
            EXPIRING_LIMIT,
            "direnv timed out after 0.02 s",
        ),
        (
            "exec 3<gate\nread -r line <&3 &\nexit 0\n",
            EXPIRING_LIMIT,
            "direnv timed out after 0.02 s",
        ),
        (
            "kill -STOP $$\n",
            EXPIRING_LIMIT,
            "direnv timed out after 0.02 s",
        ),
    ] {
        fs::write(folder.join("export"), script)?;
        assert_eq!(
            load(&base, limit),
            Some(format!("nix_env: {}: {reason}", folder.display())),
            "{script}"
        );
    }
    fs::remove_file(fifo)?;
    drop(gate);
    fs::write(folder.join("calls"), "")?;
    fs::write(
        folder.join("export"),
        "printf 'export %s\\n' \"$1\" >> calls\n",
    )?;
    fs::write(
        folder.join("status"),
        "printf 'status %s\\n' \"$1\" >> calls\nkill -STOP $$\n",
    )?;
    let result = environment(
        &folder,
        &base,
        std::slice::from_ref(&folder),
        "work-",
        EXPIRING_LIMIT,
    );
    assert_eq!(
        result.err().map(|error| error.to_string()),
        Some(format!(
            "nix_env: {}: direnv timed out after 0.02 s",
            folder.display()
        ))
    );
    // The limit can end before the script writes its call.
    let calls = fs::read_to_string(folder.join("calls"))?;
    assert!(["", "status --json\n"].contains(&calls.as_str()), "{calls}");
    Ok(())
}

#[test]
fn inherited_flake_requires_current_watches() -> TestResult {
    let dir = TempDir::new()?;
    let root = dir.path().canonicalize()?;
    let mut base = fake_direnv(&root, &root)?;
    base.insert("IN_NIX_SHELL".into(), "original".into());
    base.insert(
        "DIRENV_FILE".into(),
        root.join(".envrc").display().to_string(),
    );
    let mut records = Vec::new();
    for name in [".envrc", "flake.nix", "flake.lock", "extra"] {
        let file = root.join(name);
        fs::write(&file, "")?;
        let seconds = file
            .metadata()?
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        records.push(json!({"path":file,"modtime":seconds,"exists":true}));
    }
    let load = |base: &Shell| environment(&root, base, &[], "work-", HANG_GUARD);
    base.insert("DIRENV_WATCHES".into(), serde_json::to_string(&records)?);
    assert_eq!(load(&base)?, base);
    assert_eq!(fs::read_to_string(root.join("calls"))?, "show_dump\n");
    for (key, value) in [
        (
            "DIRENV_FILE",
            root.join("other/.envrc").display().to_string(),
        ),
        ("NIX_DIRENV_DID_FALLBACK", "1".into()),
        ("DIRENV_WATCHES", serde_json::to_string(&records[..2])?),
        ("DIRENV_WATCHES", "bad data".into()),
    ] {
        let mut stale = base.clone();
        stale.insert(key.into(), value);
        assert_eq!(load(&stale)?["IN_NIX_SHELL"], "new", "{key}");
    }
    for index in 0..records.len() {
        let mut stale = records.clone();
        stale[index]["modtime"] = json!(0);
        base.insert("DIRENV_WATCHES".into(), serde_json::to_string(&stale)?);
        assert_eq!(load(&base)?["IN_NIX_SHELL"], "new", "{index}");
    }
    base.insert("DIRENV_WATCHES".into(), serde_json::to_string(&records)?);
    fs::remove_file(root.join("direnv"))?;
    assert_eq!(
        load(&base).err().map(|error| error.to_string()),
        Some(format!(
            "nix_env: {}: [Errno 2] No such file or directory: 'direnv'",
            root.display()
        ))
    );
    Ok(())
}
