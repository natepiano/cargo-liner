//! Check the scope of each local rename before and after the edit.

use std::error::Error;

use serde_json::Value;

use super::AppliedCompanions;
use super::BindingOutcome;
use super::BindingProof;
use super::BindingScan;
use super::ComparisonSource;
use super::CurrentAdmission;
use super::Declaration;
use super::PresenceRefusal;
use super::alignment;
use crate::rename_admission::BindingRename;
use crate::rename_admission::OwnedRename;
use crate::rename_admission::PolicyInput;
use crate::rename_admission::RenameAdmission;
use crate::rename_admission::RenameRefusal;
use crate::test_process;

type TestResult<T> = Result<T, Box<dyn Error>>;

pub(super) fn admission(
    source: &str,
    current: &str,
    old: &str,
    new: &str,
    line: usize,
) -> TestResult<Value> {
    let directory = test_process::private_directory("rename-scope-");
    let path = directory.path().join("policy.toml");
    std::fs::write(
        &path,
        r#"inert_attributes = ["allow"]
std_macros = ["println", "assert_eq", "vec", "format"]
"#,
    )?;
    let policy = PolicyInput::from(path);
    let previous = BindingScan::read(source.to_owned())?;
    let text = source.lines().nth(line - 1).ok_or("missing rename line")?;
    let rename = BindingRename {
        line,
        text,
        old,
        new,
    };
    let refusal = match previous.declare(&rename) {
        Ok(Declaration::Local(scope)) => match alignment::map_current_rename(
            current,
            &rename,
            &previous,
            &scope,
            &policy,
            &AppliedCompanions::NoTicketProof,
        ) {
            CurrentAdmission::Mapped(_) => return Ok(serde_json::json!({"status":"admitted"})),
            CurrentAdmission::Refused(cause) => cause,
        },
        Ok(Declaration::NonLocal) => {
            return Err(format!("expected a local target in {source}").into());
        },
        Err(reason) => PresenceRefusal::Unproved(RenameRefusal::at_finding(reason, &rename)),
    };
    let result = match refusal {
        PresenceRefusal::Blocked(binding) => RenameAdmission::Blocked(binding),
        PresenceRefusal::Unproved(reason) => RenameAdmission::Unproved(reason),
        PresenceRefusal::MissingPolicyFlag => return Err("missing policy".into()),
    };
    Ok(serde_json::to_value(result)?)
}

fn local(source: &str, line: usize) -> TestResult<Value> {
    admission(source, source, "g", "checkout_info", line)
}

#[test]
fn file_and_module_attributes_affect_only_their_scope() -> TestResult<()> {
    for source in [
        "mod outer { #![inject] fn label() {\nmap(|g| g + 1)\n} }\n",
        "#![inject]\nfn label() { map(|g| g + 1) }\n",
        "mod outer { #![allow(dead_code)] mod inner { #![inject] fn label() {\nmap(|g| g + 1)\n} } }\n",
    ] {
        let result = local(source, 2)?;
        assert_eq!(result["status"], "unproved", "{source}: {result}");
        let reason = result["reason"].as_str().ok_or("missing reason")?;
        assert!(
            reason.contains("unresolved attribute macro 'inject'"),
            "{reason}"
        );
        let edited = source.replace("|g| g", "|checkout_info| checkout_info");
        assert_eq!(admission(source, &edited, "g", "checkout_info", 2)?, result);
    }
    for source in [
        "#![allow(dead_code)]\nfn label() { map(|g| g + 1) }\n",
        "mod sibling { #![inject] fn earlier() {} }\nfn label() { map(|g| g + 1) }\n",
    ] {
        assert_eq!(local(source, 2)?["status"], "admitted", "{source}");
    }
    Ok(())
}
#[test]
fn item_presence_refuses_unread_targets() -> TestResult<()> {
    for (source, line, expected) in [
        (
            "fn label(checkout_info: usize) {\nmap(|g| g + 1)\n}\n",
            2,
            "blocked",
        ),
        (
            "fn label() { loop { break |checkout_info: usize| {\n[1].map(|g| g + checkout_info)\n}; } }\n",
            2,
            "unproved",
        ),
        (
            "fn label() { loop { break |unused: usize, checkout_info: usize| {\n[1].map(|g| g + checkout_info)\n}; } }\n",
            2,
            "unproved",
        ),
        ("#[inject] fn label() {\nmap(|g| g + 1)\n}\n", 2, "unproved"),
        (
            "#[inject] mod outer { fn label() {\nmap(|g| g + 1)\n} }\n",
            2,
            "unproved",
        ),
        (
            "fn label() { inject!();\nmap(|g| g + 1)\n}\n",
            2,
            "unproved",
        ),
        (
            "fn label() { use dep::checkout_info;\nmap(|g| g + 1)\n}\n",
            2,
            "unproved",
        ),
        (
            "fn label() { consume(Value { checkout_info });\nmap(|g| g + 1)\n}\n",
            2,
            "unproved",
        ),
        (
            "impl<const checkout_info: usize> Value<checkout_info> { fn label() {\nmap(|g| g + 1)\n} }\n",
            2,
            "unproved",
        ),
        (
            "fn label() { loop {\nbreak |g: usize| g + 1;\n} }\n",
            2,
            "unproved",
        ),
        (
            "const VALUE: fn(usize) -> usize = { use dep::checkout_info;\n|g| g + 1\n};\n",
            2,
            "unproved",
        ),
        (
            "fn label() { if let Some(checkout_info) = if flag { value } else { other } {} else {\nmap(|g| g + 1)\n} }\n",
            2,
            "unproved",
        ),
    ] {
        let result = local(source, line)?;
        assert_eq!(result["status"], expected, "{source}: {result}");
    }
    Ok(())
}
const SCOPE_CASES: &[(&str, usize, &str)] = &[
    (
        "fn label() {\nlet flag = left < right;\nif let Some(checkout_info) = if flag { value } else { other } {\nmap(|g| g + 1)\n}\n}\n",
        4,
        "unproved",
    ),
    (
        "fn label() {\nlet flag = left < right; introduce!(checkout_info);\nmap(|g| g + 1)\n}\n",
        3,
        "unproved",
    ),
    (
        "fn label() {\nlet flag = left > right;\nmap(|g| g + 1)\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nif left < right {\nmap(|g| g + 1)\n}\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nif left > right {\nmap(|g| g + 1)\n}\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nconsume(left < right);\nmap(|g| g + 1)\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nconsume(left > right);\nmap(|g| g + 1)\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nconsume(left < right,\nmap(|g| g + 1)\n);\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nlet flag = left << right;\nmap(|g| g + 1)\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nlet value = value::<usize>();\nmap(|g| g + 1)\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nlet value = value::<{ 1 }>();\nmap(|g| g + 1)\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nlet value: Vec<Vec<usize>> = Vec::new();\nmap(|g| g + 1)\n}\n",
        3,
        "admitted",
    ),
    (
        "fn label() {\nif let Some(checkout_info) = value::<{ 1 }>() { consume(checkout_info); } else {\nmap(|g| g + 1)\n}\n}\n",
        3,
        "unproved",
    ),
    (
        "fn label() {\nwhile let Some(checkout_info) = value {\nmap(|g| g + 1)\n}\n}\n",
        3,
        "blocked",
    ),
    (
        "fn label() {\nwhile let Some(checkout_info) = value { consume(checkout_info); }\nmap(|g| g + 1)\n}\n",
        3,
        "unproved",
    ),
    (
        "fn label() {\nmatch value { Some(checkout_info) => {\nmap(|g| g + 1)\n}, _ => {} }\n}\n",
        3,
        "blocked",
    ),
    (
        "fn label() {\nmatch value { Some(checkout_info) => {}, _ => {\nmap(|g| g + 1)\n} }\n}\n",
        3,
        "unproved",
    ),
    (
        "fn label() {\nconsume(|checkout_info| {\nmap(|g| g + 1)\n});\n}\n",
        3,
        "blocked",
    ),
    (
        "fn label() {\nintroduce!(checkout_info);\nmap(|g| g + 1)\n}\n",
        3,
        "unproved",
    ),
    (
        "fn label() {\n{ introduce!(checkout_info); }\nmap(|g| g + 1)\n}\n",
        3,
        "unproved",
    ),
];

#[test]
fn enclosing_scope_distinguishes_operators_and_bindings() -> TestResult<()> {
    for &(source, line, expected) in SCOPE_CASES {
        let result = local(source, line)?;
        assert_eq!(result["status"], expected, "{source}: {result}");
    }
    Ok(())
}

#[test]
fn gql_check_run() -> TestResult<()> {
    let source = r#"pub(crate) fn build_ci_run(gh_run: &GhRun, check_runs: Vec<GqlCheckRun>, repo_url: &str) -> CiRun {
    let conclusion = ci::run_conclusion(&ci_jobs);

    CiRun {
        url: format!("{repo_url}/actions/runs/{}", gh_run.id),
        ci_status: conclusion,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn indexes_check_runs_by_database_id() -> anyhow::Result<()> {
        let jobs = decode_check_runs(&json!({
            "run_1": {"databaseId": 43, "checkSuite": null}
        }));
        Ok(())
    }
}
"#;
    let result = admission(source, source, "conclusion", "run_status", 2)?;
    assert_eq!(result["status"], "admitted", "{result}");
    Ok(())
}

#[test]
fn standard_macros_require_known_arguments() -> TestResult<()> {
    for (field, value, allowed) in [
        ("include", r#"vec!["~/rust/cargo-port_report"]"#, true),
        ("include", "expected", true),
        ("exclude", r#"vec!["~/rust/cargo-port_report"]"#, true),
        ("exclude", "custom!()", false),
        ("exclude", "other::vec![1]", false),
        ("exclude", r#"include!("items.rs")"#, false),
        (
            "exclude",
            "{ macro_rules! make { () => { 1 } } make!() }",
            false,
        ),
        ("exclude", "{ let temp_dir = 1; temp_dir }", false),
    ] {
        let source = if allowed {
            format!(
                "fn lint_commands_parse() {{\n    let dir = tempfile::tempdir().unwrap();\n    let path = dir.path();\n    assert_eq!(cargo_port_config.lint.{field}, {value});\n}}\n"
            )
        } else {
            format!(
                "fn f() {{\n    let dir = make_dir();\n    assert_eq!(config.lint.exclude, {value});\n}}\n"
            )
        };
        let result = admission(&source, &source, "dir", "temp_dir", 2)?;
        assert_eq!(
            result["status"] == "admitted",
            allowed,
            "{source}: {result}"
        );
    }
    Ok(())
}

#[test]
fn sibling_items_and_enclosing_expressions_have_different_scopes() -> TestResult<()> {
    for (source, line, expected) in [
        (
            "fn earlier() { if let Some(checkout_info) = value::<{ 1 }>() { consume(checkout_info); } }\nfn label() {\n    map(|g| g + 1)\n}\n",
            3,
            "admitted",
        ),
        (
            "fn earlier() { introduce!(checkout_info); }\nfn label() {\n    map(|g| g + 1)\n}\n",
            3,
            "admitted",
        ),
        (
            "fn earlier(checkout_info: usize) {\n    fn label() {\n        map(|g| g + 1)\n    }\n}\n",
            3,
            "admitted",
        ),
        (
            "fn label() {\n    if let Some(checkout_info) = value::<{ 1 }>() { consume(checkout_info); }\n    map(|g| g + 1)\n}\n",
            3,
            "unproved",
        ),
        (
            "fn label() { { introduce!(checkout_info); }\n    map(|g| g + 1)\n}\n",
            2,
            "unproved",
        ),
        (
            "fn label() { match value {\n    First => introduce!(checkout_info),\n    Second => map(|g| g + 1),\n} }\n",
            3,
            "unproved",
        ),
        (
            "fn label() { println!(\"earlier\");\n    map(|g| g + 1)\n}\n",
            2,
            "admitted",
        ),
    ] {
        let result = local(source, line)?;
        assert_eq!(result["status"], expected, "{source}: {result}");
    }
    Ok(())
}

#[test]
fn raw_names_and_same_line_bindings_block_the_plain_name() -> TestResult<()> {
    for header in [
        "fn label(checkout_info: usize) { let checkout_info = 1;",
        "fn label(r#checkout_info: usize) {",
        "fn label(checkout_info: usize) { let r#checkout_info = 1;",
    ] {
        let source = format!("{header}\n    map(|g| g + 1)\n}}\n");
        let result = local(&source, 2)?;
        assert_eq!(result["status"], "blocked", "{source}: {result}");
        assert_eq!(result["name"], "checkout_info");
        assert_eq!(result["line"], 1);
        assert_eq!(result["text"], header);
    }
    Ok(())
}

#[test]
fn unresolved_outer_names_report_their_origin() -> TestResult<()> {
    for (source, line, reason) in [
        (
            "fn label() { introduce!(checkout_info);\n    map(|g| g + 1)\n}\n",
            2,
            "unresolved bang macro 'introduce' at line 1",
        ),
        (
            "fn label() {\n    if let Some(checkout_info) = value::<{ 1 }>() {\n        map(|g| g + 1);\n    }\n}\n",
            3,
            "wanted name already used in this item: 'checkout_info' at line 2",
        ),
    ] {
        let result = local(source, line)?;
        assert_eq!(result["status"], "unproved", "{source}: {result}");
        assert_eq!(result["reason"], reason);
    }
    Ok(())
}

#[test]
fn shared_proof_reports_the_visible_outer_binding() -> TestResult<()> {
    let source = "fn label(checkout_info: usize) -> usize {\n    map(|g| g + 1)\n}\n";
    let directory = test_process::private_directory("shared-proof-");
    let path = directory.path().join("policy.toml");
    std::fs::write(&path, "inert_attributes = []\nstd_macros = []\n")?;
    let policy = PolicyInput::from(path);
    for new in ["checkout_info", "entry"] {
        let rename = BindingRename {
            line: 2,
            text: "    map(|g| g + 1)",
            old: "g",
            new,
        };
        let key = OwnedRename::from(&rename);
        let edited = if new == "entry" {
            source.replace("|g| g", "|entry| entry")
        } else {
            source.to_owned()
        };
        let proof = BindingProof::read(
            ComparisonSource::Text(source.to_owned()),
            ComparisonSource::Text(edited),
            &[rename],
            &policy,
        )?;
        let outcome = proof.check(&key);
        if new == "entry" {
            assert!(matches!(outcome, BindingOutcome::Applied));
        } else {
            let BindingOutcome::Blocked(binding) = outcome else {
                return Err("missing outer binding".into());
            };
            let result = serde_json::to_value(RenameAdmission::Blocked(binding))?;
            assert_eq!(result["name"], "checkout_info");
            assert_eq!(result["line"], 1);
            assert_eq!(result["text"], "fn label(checkout_info: usize) -> usize {");
            assert_eq!(result, local(source, 2)?);
        }
    }
    let nested = "fn outer(checkout_info: usize) {\n    fn inner(g: usize) -> usize { g }\n}\n";
    assert_eq!(local(nested, 2)?["status"], "admitted");
    Ok(())
}

#[test]
fn a_rename_that_wraps_a_call_is_admitted_and_applied() -> TestResult<()> {
    // Rustfmt adds the comma after the last argument when the longer name wraps the call.
    let durations = (
        r"fn durations(jobs: Vec<Job>) {
    jobs.into_iter().map(|job| {
        duration(job.started.as_ref(), job.completed.as_ref())
    });
}
",
        r"fn durations(jobs: Vec<Job>) {
    jobs.into_iter().map(|gql_check_run| {
        duration(
            gql_check_run.started.as_ref(),
            gql_check_run.completed.as_ref(),
        )
    });
}
",
        "job",
        "gql_check_run",
        2,
    );
    let active_config = (
        r"fn active_config() -> CargoPortConfig {
    active_config_cell()
        .read()
        .map_or_else(|_| CargoPortConfig::default(), |cfg| cfg.clone())
}
",
        r"fn active_config() -> CargoPortConfig {
    active_config_cell().read().map_or_else(
        |_| CargoPortConfig::default(),
        |cargo_port_config| cargo_port_config.clone(),
    )
}
",
        "cfg",
        "cargo_port_config",
        4,
    );
    for (source, edited, old, new, line) in [durations, active_config] {
        assert_eq!(
            admission(source, edited, old, new, line)?,
            serde_json::json!({"status":"admitted"})
        );

        let directory = test_process::private_directory("wrapped-call-");
        let path = directory.path().join("policy.toml");
        std::fs::write(&path, "inert_attributes = []\nstd_macros = []\n")?;
        let policy = PolicyInput::from(path);
        let text = source.lines().nth(line - 1).ok_or("missing rename line")?;
        let rename = BindingRename {
            line,
            text,
            old,
            new,
        };
        let key = OwnedRename::from(&rename);
        let proof = BindingProof::read(
            ComparisonSource::Text(source.to_owned()),
            ComparisonSource::Text(edited.to_owned()),
            &[rename],
            &policy,
        )?;
        assert!(matches!(proof.check(&key), BindingOutcome::Applied));
    }
    Ok(())
}
