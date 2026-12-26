//! Exercise ticket work requests with committed Git fixtures.

#[path = "../src/child_wait.rs"]
mod child_wait;
#[path = "support/git_command.rs"]
mod git_command;
#[path = "../src/test_process.rs"]
#[expect(dead_code, reason = "This test uses only part of the process runner.")]
mod test_process;
#[path = "support/test_result.rs"]
mod test_result;

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;
use serde_json::json;
use test_process::TestProcess;
use test_process::private_directory;
use test_result::TestResult;

#[test]
fn verifies_packages_in_stage_order_from_the_snapshot() -> TestResult<()> {
    let repository = private_directory("cargo-style-ticket-verify-");
    let repo = repository.path();
    git(repo, &["init", "--quiet"])?;
    fs::write(repo.join("Cargo.toml"), "[workspace]\n")?;
    write_package(repo, "lib", "zulu")?;
    write_package(repo, "lib/tools", "alpha")?;
    write_package(repo, "extra", "zulu")?;
    git(repo, &["add", "."])?;
    git(
        repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "Record manifests",
        ],
    )?;
    let snapshot = git(repo, &["rev-parse", "HEAD"])?;
    let tree = git(repo, &["rev-parse", concat!("HEAD^{", "tree}")])?;
    fs::write(
        repo.join("lib/tools/Cargo.toml"),
        "[package]\nname = 'dirty'\n",
    )?;

    let plan = verify_plan(
        repo,
        &snapshot,
        &["lib/tools/src/lib.rs", "extra/Cargo.lock", "README.md"],
    )?;
    assert_eq!(plan["tree"], tree);
    assert_eq!(
        plan["steps"],
        json!([
            {"stage": "check", "package": "alpha"},
            {"stage": "check", "package": "zulu"},
            {"stage": "lint", "package": "alpha"},
            {"stage": "lint", "package": "zulu"},
            {"stage": "test", "package": "alpha"},
            {"stage": "test", "package": "zulu"}
        ])
    );

    let workspace = verify_plan(repo, &snapshot, &["Cargo.lock", "lib/tools/Cargo.toml"])?;
    assert_eq!(
        workspace["steps"],
        json!([
            {"stage": "check", "package": ""},
            {"stage": "lint", "package": ""},
            {"stage": "test", "package": ""}
        ])
    );
    Ok(())
}

fn verify_plan(repo: &Path, snapshot: &str, changed: &[&str]) -> TestResult<Value> {
    let request = json!({
        "operation": "verify_plan",
        "repo": repo,
        "snapshot": snapshot,
        "crate": "lib",
        "changed": changed
    });
    ticket_work(&request)
}

fn ticket_work(request: &Value) -> TestResult<Value> {
    let output =
        TestProcess::start(Command::new(env!("CARGO_BIN_EXE_cargo-style")).arg("ticket-work"))?
            .output_with_input(&serde_json::to_vec(request)?)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn write_package(repo: &Path, folder: &str, name: &str) -> TestResult<()> {
    let directory = repo.join(folder);
    fs::create_dir_all(&directory)?;
    fs::write(
        directory.join("Cargo.toml"),
        format!("[package]\nname = {name:?}\n"),
    )?;
    Ok(())
}

fn git(repo: &Path, arguments: &[&str]) -> TestResult<String> {
    git_command::git_input(repo, arguments, &[])
}

#[test]
fn gate_checks_coverage_ancestry_and_limits_reference_edits() -> TestResult<()> {
    let repository = private_directory("cargo-style-ticket-gate-");
    let repo = repository.path();
    git(repo, &["init", "--quiet"])?;
    git(repo, &["config", "user.name", "Fixture"])?;
    git(repo, &["config", "user.email", "fixture@example.invalid"])?;
    fs::write(repo.join("lib.rs"), "mod old;\n")?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-qm", "Record the base"])?;
    let base = git(repo, &["rev-parse", "HEAD"])?;
    git(
        repo,
        &["commit", "--allow-empty", "-qm", "Import style work"],
    )?;
    let imported = git(repo, &["rev-parse", "HEAD"])?;
    let mut coverage = json!({
        "operation": "gate_plan", "origin": "coverage", "repo": repo,
        "recorded_base": base, "style_branch": imported, "source_base": "", "unjudged": []
    });
    assert_eq!(ticket_work(&coverage)?["base"], imported);
    coverage["style_branch"] = json!(base);
    coverage["recorded_base"] = json!(imported);
    assert_eq!(ticket_work(&coverage)?["base"], imported);
    coverage["source_base"] = json!(base);
    assert_eq!(ticket_work(&coverage)?["base"], base);
    coverage["unjudged"] = json!([["rule", "lib.rs"]]);
    assert_eq!(
        ticket_work(&coverage)?,
        json!({"next":"review", "messages":["unjudged: rule lib.rs"]})
    );

    fs::write(repo.join("lib.rs"), "mod new;\n")?;
    fs::create_dir(repo.join("old"))?;
    fs::write(repo.join("old/child.rs"), "")?;
    fs::write(repo.join("allowed.rs"), "")?;
    fs::write(repo.join("mechanical.rs"), "")?;
    let mut proposal = json!({
        "operation":"gate_plan", "origin":"proposal", "repo":repo,
        "allowed":["allowed.rs"], "widened":[], "mechanical":["mechanical.rs"],
        "references":["lib.rs", "old/child.rs"], "moves":[["old.rs","new.rs"]]
    });
    assert_eq!(
        ticket_work(&proposal)?["messages"],
        json!([
            "files outside approved findings: old/child.rs (in old/, the folder of a renamed module: a person moves it)"
        ])
    );
    proposal["widened"] = json!(["old/child.rs"]);
    let plan = ticket_work(&proposal)?;
    assert_eq!(plan["next"], "check_renames");
    assert_eq!(
        plan["changed"],
        json!(["allowed.rs", "lib.rs", "mechanical.rs", "old/child.rs"])
    );
    Ok(())
}

#[test]
fn recovery_resumes_after_the_ref_moves_and_requires_release_before_cleanup() -> TestResult<()> {
    let mut request = json!({
        "operation":"recover", "head":"before", "parent":"before",
        "commit":"after", "reservation":"active"
    });
    assert_eq!(
        ticket_work(&request)?["operations"],
        json!([
            "move_head",
            "update_index",
            "mark_committed",
            "checkpoint",
            "release",
            "require_released",
            "delete_publication_ref",
            "finish"
        ])
    );
    request["head"] = json!("after");
    request["reservation"] = json!("pending");
    assert_eq!(
        ticket_work(&request)?["operations"],
        json!([
            "update_index",
            "checkpoint",
            "release",
            "require_released",
            "delete_publication_ref",
            "finish"
        ])
    );
    request["reservation"] = json!("released");
    assert_eq!(
        ticket_work(&request)?["operations"],
        json!([
            "update_index",
            "checkpoint",
            "delete_publication_ref",
            "finish"
        ])
    );
    request["head"] = json!("unrelated");
    assert_eq!(ticket_work(&request)?, json!({"next":"refuse"}));
    Ok(())
}

#[test]
fn widen_repairs_missing_files_and_selects_the_latest_matching_dispatch() -> TestResult<()> {
    let mut request = json!({
        "operation":"widen", "status":"active", "ticket":"17",
        "widened":["new.rs", "src.rs", "new.rs"],
        "files":["peer.rs", "src.rs"],
        "manifests":[
            {"worker":"style-ticket-17", "round":10, "paths":["src.rs"]},
            {"worker":"style-ticket-18", "round":11, "paths":["peer.rs"]},
            {"worker":"style-ticket-17", "round":9, "paths":["stale.rs"]}
        ]
    });
    let update = ticket_work(&request)?;
    assert_eq!(
        update,
        json!({
            "next":"write", "files":["peer.rs", "src.rs", "new.rs"],
            "manifest":{"round":10, "paths":["src.rs", "new.rs"]},
            "ticket_paths":"src.rs\nnew.rs\n"
        })
    );
    request["manifests"][0]["paths"] = update["manifest"]["paths"].clone();
    request["files"] = update["files"].clone();
    assert_eq!(
        ticket_work(&request)?,
        json!({
            "next":"write", "files":null, "manifest":null, "ticket_paths":"src.rs\nnew.rs\n"
        })
    );
    request["ticket_paths"] = update["ticket_paths"].clone();
    assert_eq!(ticket_work(&request)?, json!({"next":"done"}));
    request["files"] = Value::Null;
    assert_eq!(ticket_work(&request)?["files"], json!(["src.rs", "new.rs"]));
    request["ticket"] = json!("19");
    assert_eq!(
        ticket_work(&request)?,
        json!({"next":"retry", "ticket":"19"})
    );
    Ok(())
}

#[test]
fn verification_excludes_imported_work_and_keeps_reverted_paths() -> TestResult<()> {
    let repository = private_directory("cargo-style-ticket-history-");
    let repo = repository.path();
    git(repo, &["init", "--quiet"])?;
    git(repo, &["config", "user.name", "Fixture"])?;
    git(repo, &["config", "user.email", "fixture@example.invalid"])?;
    for name in ["assigned", "style", "peer", "reverted", "pending"] {
        write_package(repo, name, name)?;
    }
    let commit = |message: &str| -> TestResult<String> {
        git(repo, &["add", "."])?;
        git(repo, &["commit", "-qm", message])?;
        git(repo, &["rev-parse", "HEAD"])
    };
    let base = commit("Record the packages")?;
    fs::write(repo.join("style/lib.rs"), "fn imported() {}\n")?;
    let style_tip = commit("Import style work")?;
    fs::write(repo.join("peer/lib.rs"), "fn peer() {}\n")?;
    let peer = commit("Checkpoint the peer")?;
    fs::write(repo.join("reverted/lib.rs"), "fn temporary() {}\n")?;
    commit("Add a temporary file")?;
    fs::remove_file(repo.join("reverted/lib.rs"))?;
    commit("Remove the temporary file")?;
    fs::write(repo.join("pending/lib.rs"), "fn pending() {}\n")?;
    let snapshot = commit("Capture the pending work")?;
    fs::write(repo.join("peer/later.rs"), "fn later() {}\n")?;
    let later = commit("Record a later checkpoint")?;
    let mut request = json!({
        "operation":"verify_plan", "repo":repo, "snapshot":snapshot, "crate":"assigned",
        "changed":{"base":base,"peers":[peer, later],"style_tip":style_tip}
    });
    let plan = ticket_work(&request)?;
    assert_eq!(plan["steps"][0]["package"], "assigned");
    assert_eq!(plan["steps"][1]["package"], "pending");
    assert_eq!(plan["steps"][2]["package"], "reverted");
    assert_eq!(plan["steps"][3]["stage"], "lint");
    request["changed"]["peers"] = json!([]);
    let without_peer = ticket_work(&request)?;
    assert_eq!(without_peer["steps"][1]["package"], "peer");
    assert_eq!(without_peer["steps"][4]["stage"], "lint");
    Ok(())
}

#[test]
fn coverage_maps_only_unchanged_documentation_lines() -> TestResult<()> {
    let repository = private_directory("cargo-style-gate-doc-");
    let repo = repository.path();
    git(repo, &["init", "--quiet"])?;
    git(repo, &["config", "user.name", "Fixture"])?;
    git(repo, &["config", "user.email", "fixture@example.invalid"])?;
    let original = "//! crate\n/** text\n  interior\n*/\nconst S: &str = \"/// value\";\n/// old\n";
    fs::write(repo.join("lib.rs"), original)?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-qm", "Record documentation"])?;
    let anchor = git(repo, &["rev-parse", "HEAD"])?;
    fs::write(
        repo.join("lib.rs"),
        format!("// header\n{}", original.replace("old", "new")),
    )?;
    git(repo, &["commit", "-qam", "Edit documentation"])?;
    let base = git(repo, &["rev-parse", "HEAD"])?;
    let documentation: Vec<_> = [1, 3, 5, 6]
        .map(|line| json!({"commit":anchor,"path":"lib.rs","line":line}))
        .into();
    let plan = ticket_work(
        &json!({"operation":"gate_plan","origin":"coverage","repo":repo,
        "recorded_base":base,"style_branch":"","source_base":"","unjudged":[],"documentation":documentation}),
    )?;
    assert_eq!(
        plan["sites"],
        json!([{"path":"lib.rs","line":2,"text":"//! crate"},
        {"path":"lib.rs","line":4,"text":"  interior"}])
    );
    Ok(())
}

#[test]
fn proposal_requires_new_copies_of_every_extracted_item_and_eligible_mechanical_edits()
-> TestResult<()> {
    let directory = private_directory("cargo-style-proposal-");
    let repo = directory.path();
    git(repo, &["init", "-q"])?;
    fs::write(repo.join("target.rs"), "fn item() {}")?;
    fs::write(repo.join("moved.rs"), "mod child;")?;
    let item = json!(["fn", "item", "(", ")", "{", "}"]);
    let mut request = json!({
        "operation":"gate_plan","origin":"proposal","repo":repo,
        "allowed":["target.rs"],"widened":[],"references":[],"moves":[["old.rs","new.rs"]],
        "extractions":[{"old":"old.rs","imports":[["library","item"]],"original":[item],
            "targets":[{"path":"target.rs","library":"library","name":"item","before":[],"after":[item]}]}],
        "evidence":{"rules":["module"],"classes":[{"proof":"item_move","rules":["module"]}],
                    "changes":[{"kind":"item_move","path":"moved.rs","before_spans":0,"after_spans":1}]}
    });
    let plan = ticket_work(&request)?;
    assert_eq!(plan["mechanical"], json!(["moved.rs"]));
    assert_eq!(plan["extracted"], json!(["old.rs"]));
    request["extractions"][0]["targets"][0]["before"] = json!([item]);
    assert_eq!(ticket_work(&request)?["extracted"], json!([]));
    request["evidence"]["rules"] = json!(["unrelated"]);
    assert_eq!(ticket_work(&request)?["next"], "review");
    Ok(())
}

#[test]
fn mechanical_proofs_exclude_unread_crates_and_partial_binding_edits() -> TestResult<()> {
    let directory = private_directory("cargo-style-mechanical-");
    let repo = directory.path();
    git(repo, &["init", "-q"])?;
    let request = json!({
        "operation":"gate_plan","origin":"proposal","repo":repo,
        "allowed":[],"widened":[],"references":[],"moves":[],
        "evidence":{"rules":["names","tests"],"classes":[
            {"proof":"binding_rename","rules":["names"]},{"proof":"lint_removal","rules":["tests"]}],
            "changes":[
                {"kind":"binding_rename","path":"ok.rs","explained":true,"applied":1},
                {"kind":"binding_rename","path":"extra.rs","explained":false,"applied":1},
                {"kind":"binding_rename","path":"none.rs","explained":true,"applied":0},
                {"kind":"lint_removal","path":"tests.rs","unread_crate":false,"stale_only":true},
                {"kind":"lint_removal","path":"macro.rs","unread_crate":true,"stale_only":true}
            ]}
    });
    assert_eq!(
        ticket_work(&request)?["mechanical"],
        json!(["ok.rs", "tests.rs"])
    );
    Ok(())
}

#[test]
fn filing_uses_the_deepest_member_and_keeps_the_judged_pin() -> TestResult<()> {
    let findings = ["held", "changed", "ready"].map(|id| {
        let current = if id == "changed" { "new" } else { "body" };
        json!({
            "id": id, "rule": "names#uncovered", "path": "lib/tools/src/lib.rs", "blob": "old",
            "judged_identity": "body", "current_identity": current
        })
    });
    let reply = ticket_work(&json!({
        "operation": "filing", "directories": [".", "lib", "lib/tools"], "waiting": ["held"],
        "findings": findings
    }))?;
    assert_eq!(reply["held"]["status"], "open_ticket");
    assert_eq!(reply["changed"]["status"], "changed_rule");
    assert_eq!(
        reply["ready"],
        json!({"status":"batch","rule":"names","member":"lib/tools","blob":"old"})
    );
    Ok(())
}

#[test]
fn proposal_effort_changes_only_at_batch_boundaries() -> TestResult<()> {
    for (count, effort) in [(3, "*"), (4, "**"), (15, "**"), (16, "***")] {
        let result = ticket_work(&json!({
            "operation": "priority", "star":"*", "goal":"one","rename":true,"count":count
        }))?;
        assert_eq!(
            result["ranking"],
            format!("goal one · alignment ** · impact * · urgency * · effort {effort}")
        );
    }
    Ok(())
}
