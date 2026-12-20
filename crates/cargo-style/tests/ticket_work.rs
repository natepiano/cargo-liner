//! Exercise ticket work requests with committed Git fixtures.

#[path = "support/git_command.rs"]
mod git_command;
#[path = "support/process.rs"]
mod process;

use std::fs;
use std::path::Path;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use serde_json::Value;
use serde_json::json;

use crate::process::TestResult;

#[test]
fn verifies_packages_in_stage_order_from_the_snapshot() -> TestResult<()> {
    let repository = fixture_tempdir("cargo-style-ticket-verify-");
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
        process::start(FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style")).arg("ticket-work"))?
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
    let repository = fixture_tempdir("cargo-style-ticket-gate-");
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
fn checkpoint_stops_on_failure_or_drift_and_prepares_only_verified_paths() -> TestResult<()> {
    let repository = fixture_tempdir("cargo-style-checkpoint-");
    let repo = repository.path();
    git(repo, &["init", "--quiet"])?;
    git(repo, &["config", "user.name", "Fixture"])?;
    git(repo, &["config", "user.email", "fixture@example.invalid"])?;
    git(
        repo,
        &["commit", "--allow-empty", "-qm", "Start the ticket"],
    )?;
    let parent = git(repo, &["rev-parse", "HEAD"])?;
    write_package(repo, "lib", "package")?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "-qm", "Add the manifest"])?;
    let snapshot = git(repo, &["rev-parse", "HEAD"])?;
    let tree = git(repo, &["rev-parse", concat!("HEAD^{", "tree}")])?;
    git(repo, &["update-ref", "HEAD", &parent, &snapshot])?;
    let mut request = json!({
        "operation":"checkpoint", "parent":parent, "view":{"kind":"worktree"},
        "verification":{"repo":repo, "snapshot":snapshot, "crate":"lib", "changed":[]},
        "progress":{"stage":"gate"}
    });
    assert_eq!(
        ticket_work(&request)?,
        json!({"next":"gate", "source_base":""})
    );
    request["progress"] = json!({"stage":"verify", "gate_status":2, "completed":[]});
    assert_eq!(ticket_work(&request)?, json!({"next":"failed", "status":2}));
    request["progress"]["gate_status"] = json!(0);
    let steps = verify_plan(repo, &snapshot, &[])?;
    let mut completed = Vec::new();
    for step in steps["steps"].as_array().ok_or("missing steps")? {
        assert_eq!(
            ticket_work(&request)?,
            json!({"next":"verify", "step":step})
        );
        completed.push(json!({"step":step, "status":0, "tree":tree}));
        request["progress"]["completed"] = json!(completed);
    }
    assert_eq!(
        ticket_work(&request)?,
        json!({"next":"doc", "read_tree":snapshot})
    );
    request["progress"]["documentation"] = json!({"status":0, "current":snapshot});
    let plan = ticket_work(&request)?;
    assert_eq!(plan["next"], "prepare");
    assert_eq!(plan["paths"], json!(["lib/Cargo.toml"]));
    assert_eq!(plan["tree"], tree);
    request["view"] = json!({"kind":"isolated", "paths":["lib/Cargo.toml", "reserved.rs"]});
    assert_eq!(
        ticket_work(&request)?["paths"],
        json!(["lib/Cargo.toml", "reserved.rs"])
    );
    request["progress"]["documentation"]["current"] = json!(parent);
    assert_eq!(ticket_work(&request)?["next"], "repeat");
    request["progress"]["documentation"]["current"] = json!(snapshot);
    git(repo, &["update-ref", "HEAD", &snapshot, &parent])?;
    assert_eq!(ticket_work(&request)?["next"], "repeat");
    request["progress"]["completed"][0]["tree"] = json!("different");
    assert_eq!(
        ticket_work(&request)?["reason"],
        "tree changed during verification"
    );
    request["progress"]["completed"][0]["status"] = json!(42);
    assert_eq!(
        ticket_work(&request)?,
        json!({"next":"failed", "status":42})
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
fn dispatch_limits_reference_paths_to_proved_edits() -> TestResult<()> {
    let request = json!({
        "operation":"dispatch",
        "direct":["src.rs", "shared.rs"],
        "references":["shared.rs", "extra.rs", "ref.rs"],
        "edits":["ref.rs", "unreserved.rs"]
    });
    assert_eq!(
        ticket_work(&request)?,
        json!(["ref.rs", "shared.rs", "src.rs"])
    );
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
    assert_eq!(
        ticket_work(&json!({"operation":"widen","status":"inactive"}))?,
        json!({"next":"done"})
    );
    Ok(())
}

fn phase_request() -> Value {
    let pins = json!([{"rule":"names.md","blob":"a"}, {"rule":"other.md","blob":"b"}]);
    json!({
        "operation":"phase", "ticket":"17", "kind":"proposal", "family":"names",
        "files":["src.rs"],
        "selected":{
            "rule_texts":pins, "review_scope":"production",
            "held_findings":[{"finding_id":"first","kind":"rename","path":"src.rs","line":1}],
            "waived_findings":[{"finding_id":"second","kind":"rename","path":"lib.rs","line":2}]
        },
        "current":{
            "pins":pins, "widened":[], "saved_blobs":{"a":"a","b":"changed"},
            "findings":{"first":{"path":"src.rs","line":1},"second":{"path":"lib.rs","line":2}}
        },
        "plan":"## Phases\n\n## Notes\nKeep this.\n",
        "rendered":"### Phase 17 — 17  · status: todo\n\nNew body.\n\n"
    })
}

#[test]
fn phase_restores_only_todo_work_and_refuses_stale_sites_and_pins() -> TestResult<()> {
    let mut request = phase_request();
    let ready = ticket_work(&request)?;
    assert_eq!(ready["restore"], json!(["b"]));
    assert_eq!(ready["workers"], "writer");
    assert_eq!(
        ready["plan"],
        "## Phases\n\n### Phase 17 — 17  · status: todo\n\nNew body.\n\n## Notes\nKeep this.\n"
    );
    request["plan"] = ready["plan"].clone();
    assert_eq!(ticket_work(&request)?["plan"], Value::Null);
    request["plan"] = json!(
        "## Phases\n\n### Phase 17 — 17  · status: todo\nOld.\n\n### Phase 18 — 18  · status: active\nWork.\n"
    );
    assert_eq!(
        ticket_work(&request)?["plan"],
        "## Phases\n\n### Phase 17 — 17  · status: todo\n\nNew body.\n\n### Phase 18 — 18  · status: active\nWork.\n"
    );
    request["plan"] = json!("### Phase 17 — 17  · status: active\nKeep this.\n");
    assert_eq!(ticket_work(&request)?["plan"], Value::Null);
    request["plan"] = json!("## Notes\n");
    assert_eq!(ticket_work(&request)?["next"], "missing_heading");
    request["current"]["findings"]["second"]["line"] = json!(3);
    assert_eq!(
        ticket_work(&request)?,
        json!({"next":"stale_finding","finding_id":"second"})
    );
    request["current"]["findings"]["first"]["path"] = json!("moved.rs");
    assert_eq!(ticket_work(&request)?["finding_id"], "first");
    request["current"]["pins"] =
        json!([{"rule":"other.md","blob":"b"},{"rule":"names.md","blob":"a"}]);
    assert_eq!(ticket_work(&request)?["next"], "stale_pins");
    Ok(())
}

#[test]
fn phase_selects_workers_from_the_ticket_and_the_pinned_rules() -> TestResult<()> {
    let mut request = phase_request();
    request["current"]["widened"] = json!(["added.rs"]);
    assert_eq!(ticket_work(&request)?["workers"], "writer_and_tester");
    request["current"]["widened"] = json!([]);
    request["selected"]["held_findings"][0]["kind"] = json!("restructure");
    assert_eq!(ticket_work(&request)?["workers"], "writer_and_tester");
    request["selected"]["review_scope"] = json!("test-only");
    assert_eq!(ticket_work(&request)?["workers"], "writer");
    request["kind"] = json!("read");
    assert_eq!(ticket_work(&request)?["workers"], "two_judges");
    let rule = json!("rules/name-bindings-to-match-parameters.md#uncovered");
    request["current"]["pins"][0]["rule"] = rule.clone();
    request["selected"]["rule_texts"][0]["rule"] = rule;
    assert_eq!(ticket_work(&request)?["workers"], "writer_and_tester");
    request["files"] = json!(
        (1..=13)
            .map(|index| format!("source{index}.rs"))
            .collect::<Vec<_>>()
    );
    assert_eq!(ticket_work(&request)?["workers"], "two_writers");
    Ok(())
}

#[test]
fn formatting_uses_cargo_visits_and_groups_remaining_files_by_edition() -> TestResult<()> {
    let repository = fixture_tempdir("cargo-style-format-");
    let root = repository.path().canonicalize()?;
    git(&root, &["init", "--quiet"])?;
    fs::write(
        root.join("Cargo.toml"),
        "[workspace.package]\nedition = '2024'\n",
    )?;
    let mut request = json!({"operation":"format","repo":root});
    assert_eq!(ticket_work(&request)?["next"], "pass");
    write_package(&root, "old", "old")?;
    fs::create_dir(root.join("new"))?;
    fs::write(
        root.join("new/Cargo.toml"),
        "[package]\nedition.workspace = true\n",
    )?;
    for path in ["old/orphan.rs", "new/lib.rs", "new/skipped.rs"] {
        fs::write(root.join(path), "fn  changed() {}\n")?;
    }
    assert_eq!(ticket_work(&request)?["command"][0], "cargo");
    let lib = root.join("new/lib.rs");
    request["cargo"] = json!({
        "status":1, "stdout":format!("Formatting new/lib.rs\n{}\n", lib.display()), "stderr":"warning: old option"
    });
    assert_eq!(
        ticket_work(&request)?["command"],
        json!([
            "rustfmt",
            "+nightly",
            "--check",
            "--files-with-diff",
            "--edition",
            "2015",
            root.join("old/orphan.rs")
        ])
    );
    request["rustfmt"] = json!({"2015":{"status":0,"stdout":"notes","stderr":"info: nightly"}});
    let skipped = root.join("new/skipped.rs");
    assert_eq!(
        ticket_work(&request)?["command"],
        json!([
            "rustfmt",
            "+nightly",
            "--check",
            "--files-with-diff",
            "--edition",
            "2024",
            skipped
        ])
    );
    request["rustfmt"]["2024"] = json!({"status":1,"stdout":skipped,"stderr":""});
    assert_eq!(
        ticket_work(&request)?["messages"],
        json!([
            "review: not formatted (cargo +nightly fmt): new/lib.rs",
            "review: not formatted (rustfmt +nightly): new/skipped.rs"
        ])
    );
    Ok(())
}

#[test]
fn verification_excludes_imported_work_and_keeps_reverted_paths() -> TestResult<()> {
    let repository = fixture_tempdir("cargo-style-ticket-history-");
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
    let repository = fixture_tempdir("cargo-style-gate-doc-");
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
    let directory = fixture_tempdir("cargo-style-proposal-");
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
    let directory = fixture_tempdir("cargo-style-mechanical-");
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
