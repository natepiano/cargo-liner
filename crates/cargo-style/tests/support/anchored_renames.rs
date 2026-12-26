//! Check rename decisions against the recorded source and the current source.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::process::Output;

use rusqlite::Connection;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;

use self::ExpectedAdmission::LocalRefusal;
use self::ExpectedAdmission::Status;
use super::NAMES_CASE;
use super::commit_owner;
use super::commit_sources;
use super::copy_finding;
use super::finding_command;
use super::original_site_answers;
use super::site_reply_at;
use crate::support;
use crate::support::TestResult;
use crate::support::test_process;

const LOCAL: &str = "fn label() {\n    map(|g| g + 1)\n}\n";
const PARAMETER: &str = "fn label(checkout_info: usize) {\n    map(|g| g + 1)\n}\n";
const COMPANION: &str = "non_local_reference_companion";

struct RenameFixture<'a> {
    root: &'a Path,
    base: String,
    path: String,
    id:   String,
}

struct RecordedRename<'a> {
    id:     &'a str,
    path:   &'a str,
    judged: &'a str,
    line:   usize,
    text:   &'a str,
    old:    &'a str,
    new:    &'a str,
}

impl<'a> RenameFixture<'a> {
    fn prepare(root: &'a Path) -> TestResult<Self> {
        let oracle = original_site_answers(root)?;
        let case = oracle
            .cases
            .iter()
            .find(|case| case.name == NAMES_CASE)
            .ok_or("missing names fixture")?;
        std::fs::write(
            root.join("policy.toml"),
            b"inert_attributes = []\nstd_macros = []\n",
        )?;
        Ok(Self {
            root,
            base: oracle.synced_tip,
            path: case.answer["path"]
                .as_str()
                .ok_or("missing path")?
                .to_owned(),
            id: case.answer["id"].as_str().ok_or("missing id")?.to_owned(),
        })
    }

    fn check(&self, source: &str, current: &str, line: usize) -> TestResult<Value> {
        let batch = RenameBatch {
            findings: vec![RenameFinding {
                case: RenameCase::local(source, current, line, ExpectedAdmission::Blocked)?,
                id:   self.id.clone(),
                path: self.path.clone(),
            }],
        };
        Ok(batch.check(self)?.pop().ok_or("missing admission")?)
    }

    fn admissions<'b>(
        &self,
        tip: &str,
        ids: impl IntoIterator<Item = &'b String>,
    ) -> TestResult<Value> {
        let output = support::output_with_input(
            finding_command(self.root, "ledger.sqlite", "rules.json")
                .arg("--rename-policy")
                .arg(self.root.join("policy.toml"))
                .args(ids),
            &[],
        )?;
        site_reply_at(&output, tip, &self.root.join("ledger.sqlite"))
    }
}

impl RecordedRename<'_> {
    fn check(&self, result: &Value, source: &str, current: &str) -> TestResult<()> {
        let Self {
            judged,
            line,
            text,
            old,
            new,
            ..
        } = self;
        if result["status"] == "admitted" {
            let case = format!("{}: {source} -> {current} ({old} -> {new})", self.id);
            assert_eq!(
                result["anchor"],
                json!({"commit": judged,"path": self.path,"line":line}),
                "{case}"
            );
            assert_eq!(
                result["rename"],
                json!({"line":line,"text":text,"old":old,"new":new}),
                "{case}"
            );
            assert_eq!(result["current_path"], self.path, "{case}");
            let mut fingerprint = String::with_capacity(64);
            for byte in Sha256::digest(current) {
                write!(fingerprint, "{byte:02x}")?;
            }
            assert_eq!(result["source_fingerprint"], fingerprint, "{case}");
            let version = result["finding_version"]
                .as_str()
                .ok_or_else(|| format!("{case}: missing version"))?;
            assert!(version.starts_with(&format!("{}:", self.id)), "{case}");
        }
        Ok(())
    }
}

enum ExpectedAdmission {
    Status(&'static str),
    Blocked,
    LocalRefusal,
    UnreadBody,
    UnresolvedAttribute,
}

struct RenameCase {
    source:   String,
    current:  String,
    line:     usize,
    text:     String,
    old:      &'static str,
    new:      &'static str,
    expected: ExpectedAdmission,
}

impl RenameCase {
    fn local(
        source: &str,
        current: &str,
        line: usize,
        expected: ExpectedAdmission,
    ) -> TestResult<Self> {
        Ok(Self {
            source: source.to_owned(),
            current: current.to_owned(),
            line,
            text: source
                .lines()
                .nth(line - 1)
                .ok_or("missing target")?
                .to_owned(),
            old: "g",
            new: "checkout_info",
            expected,
        })
    }

    fn check(&self, result: &Value) -> TestResult<()> {
        let case = format!(
            "{} -> {} ({}, {} -> {})",
            self.source, self.current, self.text, self.old, self.new
        );
        match self.expected {
            Status(status) => assert_eq!(result["status"], status, "{case}: {result}"),
            ExpectedAdmission::Blocked => {
                assert_eq!(result["status"], "blocked", "{case}: {result}");
                assert_eq!(result["name"], "checkout_info", "{case}");
                assert_eq!(result["line"], 1, "{case}");
                assert_eq!(
                    result["text"],
                    self.current.lines().next().unwrap_or_default(),
                    "{case}"
                );
                assert_eq!(
                    result["reason"], "rename blocked by outer binding 'checkout_info' at line 1",
                    "{case}"
                );
            },
            LocalRefusal => assert!(
                matches!(result["status"].as_str(), Some("blocked" | "unproved")),
                "{case}: {result}"
            ),
            ExpectedAdmission::UnreadBody => {
                assert_eq!(result["status"], "unproved", "{case}: {result}");
                assert_eq!(result["reason"], "containing item body unread", "{case}");
            },
            ExpectedAdmission::UnresolvedAttribute => {
                assert_eq!(result["status"], "unproved", "{case}: {result}");
                let reason = result["reason"]
                    .as_str()
                    .ok_or_else(|| format!("{case}: missing reason"))?;
                assert!(
                    reason.contains("unresolved attribute macro 'inject'"),
                    "{case}: {reason}"
                );
            },
        }
        Ok(())
    }
}

struct RenameFinding {
    case: RenameCase,
    id:   String,
    path: String,
}

impl RenameFinding {
    fn rename<'a>(&'a self, judged: &'a str) -> RecordedRename<'a> {
        RecordedRename {
            id: &self.id,
            path: &self.path,
            judged,
            line: self.case.line,
            text: &self.case.text,
            old: self.case.old,
            new: self.case.new,
        }
    }
}

struct RenameCommits {
    judged: String,
    tip:    String,
}

struct RenameBatch {
    findings: Vec<RenameFinding>,
}

impl RenameBatch {
    fn new(cases: Vec<RenameCase>) -> Self {
        let findings = cases
            .into_iter()
            .enumerate()
            .map(|(index, case)| RenameFinding {
                case,
                id: format!("face{index:012x}"),
                path: format!("crates/alpha/src/owner_{index}.rs"),
            })
            .collect();
        Self { findings }
    }

    fn add_version_control(&mut self) -> TestResult<()> {
        self.findings.push(RenameFinding {
            case: RenameCase {
                new: "number",
                ..RenameCase::local(LOCAL, LOCAL, 2, Status("admitted"))?
            },
            id:   "feed000000000000".to_owned(),
            path: self.findings[0].path.clone(),
        });
        Ok(())
    }

    fn ids(&self) -> impl Iterator<Item = &String> {
        self.findings.iter().map(|finding| &finding.id)
    }

    fn check(&self, fixture: &RenameFixture<'_>) -> TestResult<Vec<Value>> {
        let commits = self.write_findings(fixture)?;
        self.check_admissions(fixture, &commits)
    }

    fn write_findings(&self, fixture: &RenameFixture<'_>) -> TestResult<RenameCommits> {
        let repo = fixture.root.join("repo");
        let judged = commit_sources(
            &repo,
            &fixture.base,
            self.findings
                .iter()
                .map(|finding| (finding.path.as_str(), finding.case.source.as_str())),
        )?;
        let mut edits = self
            .findings
            .iter()
            .filter(|finding| finding.case.current != finding.case.source)
            .map(|finding| (finding.path.as_str(), finding.case.current.as_str()))
            .peekable();
        let tip = if edits.peek().is_some() {
            commit_sources(&repo, &judged, edits)?
        } else {
            judged.clone()
        };
        let mut db = Connection::open(fixture.root.join("ledger.sqlite"))?;
        let transaction = db.transaction()?;
        for finding in &self.findings {
            let rename = finding.rename(&judged);
            if rename.id != fixture.id {
                copy_finding(
                    &transaction,
                    &fixture.id,
                    rename.id,
                    rename.path,
                    rename.line,
                    rename.text,
                    &judged,
                )?;
            }
            let count = transaction.execute(
                "UPDATE held_findings SET kind='rename', line=?1, text=?2, anchor_commit=?3, before=?4, after=?5 WHERE finding_id=?6",
                params![i64::try_from(rename.line)?, rename.text, judged, rename.old, rename.new, rename.id],
            )?;
            assert_eq!(count, 1, "{}", finding.case.source);
        }
        transaction.execute("UPDATE sync SET tip=?1", [&tip])?;
        transaction.commit()?;
        Ok(RenameCommits { judged, tip })
    }

    fn check_admissions(
        &self,
        fixture: &RenameFixture<'_>,
        commits: &RenameCommits,
    ) -> TestResult<Vec<Value>> {
        let mut reply = fixture.admissions(&commits.tip, self.ids())?;
        let rows = reply["findings"].as_array_mut().ok_or("missing findings")?;
        assert_eq!(rows.len(), self.findings.len());
        let mut results = Vec::new();
        for (finding, row) in self.findings.iter().zip(rows) {
            let case = &finding.case;
            assert_eq!(row["id"], finding.id, "{} -> {}", case.source, case.current);
            let result = row["rename_admission"].take();
            finding
                .rename(&commits.judged)
                .check(&result, &case.source, &case.current)?;
            case.check(&result)?;
            results.push(result);
        }
        Ok(results)
    }
}

fn apply_first(source: &str) -> String {
    source.replacen("|g| g", "|checkout_info| checkout_info", 1)
}

fn version_digest(result: &Value) -> TestResult<&str> {
    let version = result["finding_version"]
        .as_str()
        .ok_or("missing version")?;
    Ok(version.split_once(':').ok_or("missing version digest")?.1)
}

#[test]
fn only_current_parameters_block_the_recorded_local() -> TestResult<()> {
    let directory = test_process::private_directory("current-parameters-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let original = RenameCase::local(LOCAL, LOCAL, 2, Status("admitted"))?;
    let mut cases = vec![original];
    for (source, current) in [(PARAMETER, LOCAL), (LOCAL, LOCAL)] {
        for edited in [current, &apply_first(current)] {
            cases.push(RenameCase::local(source, edited, 2, Status("admitted"))?);
        }
    }
    let repeated = "fn first() {\n    map(|g| g + 1)\n}\nfn second() {\n    map(|g| g + 1)\n}\n";
    for source in [LOCAL, &LOCAL.replace("    ", ""), repeated] {
        let pending = source.replacen("()", "(checkout_info: usize)", 1);
        for current in [&pending, &apply_first(&pending)] {
            cases.push(RenameCase::local(
                source,
                current,
                2,
                ExpectedAdmission::Blocked,
            )?);
        }
    }
    let mut batch = RenameBatch::new(cases);
    // finding_version includes RenameFinding::path.
    // Use the same path, so that only the new name changes the digest.
    // Compare the digests in finding_version without the finding ids.
    batch.add_version_control()?;
    let results = batch.check(&fixture)?;
    let original = &results[0];
    let changed = results.last().ok_or("missing version control")?;
    assert_eq!(
        original["source_fingerprint"],
        changed["source_fingerprint"]
    );
    assert_ne!(
        version_digest(original)?,
        version_digest(changed)?,
        "checkout_info and number"
    );
    Ok(())
}

#[test]
fn unread_bodies_exempt_only_proved_item_names() -> TestResult<()> {
    let directory = test_process::private_directory("unread-body-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let mut cases = Vec::new();
    for expression in ["async move { 1 }", "|| -> usize { 1 }"] {
        let item = format!("// Header remains readable.\nfn g() {{ let task = {expression}; }}\n");
        cases.push(RenameCase::local(&item, &item, 2, Status(COMPANION))?);
        let source = item
            .replace("fn g()", "fn label()")
            .replace("; }", "; map(|g| g + 1) }");
        let pending = source.replace("label()", "label(extra: usize)");
        for current in [&source, &pending, &apply_first(&pending)] {
            cases.push(RenameCase::local(
                &source,
                current,
                2,
                ExpectedAdmission::UnreadBody,
            )?);
        }
    }
    let header = "fn g(value: impl Trait { fn hidden() {} }) {}\n";
    cases.push(RenameCase::local(header, header, 1, Status("unproved"))?);
    RenameBatch::new(cases).check(&fixture)?;
    Ok(())
}

#[test]
fn enclosing_inner_attributes_prevent_admission() -> TestResult<()> {
    let directory = test_process::private_directory("inner-attributes-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let mut cases = Vec::new();
    for source in [
        "impl X { #![inject] fn label() {\nmap(|g| g + 1)\n} }\n",
        "trait X { #![inject] fn label() {\nmap(|g| g + 1)\n} }\n",
        "fn label() { #![inject]\nmap(|g| g + 1)\n}\n",
        "fn label() { { #![inject]\nmap(|g| g + 1)\n} }\n",
    ] {
        for current in [source, &apply_first(source)] {
            cases.push(RenameCase::local(
                source,
                current,
                2,
                ExpectedAdmission::UnresolvedAttribute,
            )?);
        }
    }
    let batch = RenameBatch::new(cases);
    let results = batch.check(&fixture)?;
    let (result_pairs, remaining_results) = results.as_chunks::<2>();
    let (finding_pairs, remaining_findings) = batch.findings.as_chunks::<2>();
    assert_eq!(remaining_results, [] as [Value; 0]);
    assert!(remaining_findings.is_empty());
    assert_eq!(result_pairs.len(), finding_pairs.len());
    for ([original, renamed], [finding, _]) in result_pairs.iter().zip(finding_pairs) {
        assert_eq!(original, renamed, "{}", finding.case.source);
    }
    Ok(())
}

#[test]
fn only_true_fields_and_items_receive_the_exemption() -> TestResult<()> {
    let directory = test_process::private_directory("field-expressions-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let locals = [
        "fn label<const checkout_info: usize,\nconst g: usize>() {}\n",
        "impl<const checkout_info: usize,\nconst g: usize> X<checkout_info, g> {}\n",
        "struct X<const checkout_info: usize,\nconst g: usize> {}\n",
        "trait X<const checkout_info: usize,\nconst g: usize> {}\n",
        "struct X { f: [u8; { let checkout_info=2;\nlet g: usize=1; g }] }\n",
        "struct X { f: Value<{ let checkout_info=2;\nlet g: usize=1; g }> }\n",
        "enum X { V { f: [u8; { let checkout_info=2;\nlet g: usize=1; g }] } }\n",
        "struct X { f: [u8; { let checkout_info=2;\nmap(|g: usize| g + 1) }] }\n",
    ];
    let field = "struct X {\n    g: usize,\n}\n";
    let items = [
        "pub const g: usize = 1;\n",
        "#[allow(dead_code)] pub(crate) fn g() {}\n",
        "struct g;\n",
        "enum g {}\n",
        "union g { value: usize }\n",
        "trait g {}\n",
        "type g = usize;\n",
        "static mut g: usize = 1;\n",
        "mod g {}\n",
        "macro_rules! g { () => {} }\n",
        "fn outer() { const g: usize = 1; }\n",
        "mod outer { pub const g: usize = 1; }\n",
        "impl X { const g: usize = 1; }\n",
        "trait X { const g: usize = 1; }\n",
    ];
    let cases = locals
        .into_iter()
        .map(|source| (source, 2, LocalRefusal))
        .chain([(field, 2, Status(COMPANION))])
        .chain(
            items
                .into_iter()
                .map(|source| (source, 1, Status(COMPANION))),
        )
        .map(|(source, line, expected)| RenameCase::local(source, source, line, expected))
        .collect::<TestResult<Vec<_>>>()?;
    RenameBatch::new(cases).check(&fixture)?;
    Ok(())
}

#[test]
fn stale_local_text_still_requires_admission() -> TestResult<()> {
    let directory = test_process::private_directory("stale-locals-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let mut cases = Vec::new();
    for body in [
        "map(|g| g + 1);",
        "let g = input; consume(g);",
        "let (g, _) = input; consume(g);",
        "match input { Some(g) => consume(g), _ => () }",
        "for g in input { consume(g); }",
        "if let Some(g) = input { consume(g); }",
        "while let Some(g) = next() { consume(g); }",
    ] {
        let source = format!("fn label(checkout_info: usize) {{\n{body}\n}}\n");
        cases.push(RenameCase {
            text: format!("{body} // stale"),
            ..RenameCase::local(&source, &source, 2, LocalRefusal)?
        });
    }
    let source = "fn label(checkout_info: usize, g: usize) { consume(g); }";
    cases.push(RenameCase {
        text: format!("{source} // stale"),
        ..RenameCase::local(source, source, 1, LocalRefusal)?
    });
    RenameBatch::new(cases).check(&fixture)?;
    Ok(())
}

#[test]
fn stale_sites_preserve_blockers_and_companions() -> TestResult<()> {
    let directory = test_process::private_directory("stale-companions-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let mut cases = vec![RenameCase {
        text: "map(|g| g + 2)".to_owned(),
        ..RenameCase::local(PARAMETER, PARAMETER, 2, ExpectedAdmission::Blocked)?
    }];
    for (source, line, text, old, new, status) in [
        (
            "fn old() {}\n",
            1,
            "fn old() { changed(); }",
            "old",
            "fresh",
            COMPANION,
        ),
        (
            "struct Value { old: usize }\n",
            1,
            "struct Value { old: u8 }",
            "old",
            "fresh",
            COMPANION,
        ),
        (
            "enum Outcome { NewName }\n",
            2,
            "rename",
            "helper",
            "assistant",
            COMPANION,
        ),
        (
            PARAMETER,
            2,
            "map(|gone| gone + 1)",
            "gone",
            "fresh",
            "unproved",
        ),
        ("inject!();", 1, "rename", "g", "checkout_info", "unproved"),
    ] {
        cases.push(RenameCase {
            source: source.to_owned(),
            current: source.to_owned(),
            line,
            text: text.to_owned(),
            old,
            new,
            expected: Status(status),
        });
    }
    RenameBatch::new(cases).check(&fixture)?;
    Ok(())
}

#[test]
fn ticket_refuse_reads_current_blockers_without_a_build_base() -> TestResult<()> {
    let directory = test_process::private_directory("bulk-rename-");
    let root = directory.path();
    let fixture = RenameFixture::prepare(root)?;
    let database = root.join("ledger.sqlite");
    let db = Connection::open(&database)?;
    let cases = vec![
        RenameCase::local(LOCAL, PARAMETER, 2, ExpectedAdmission::Blocked)?,
        RenameCase::local(PARAMETER, LOCAL, 2, Status("admitted"))?,
        RenameCase::local(
            LOCAL,
            "#[inject] fn label() {\n    map(|g| g + 1)\n}\n",
            2,
            Status("unproved"),
        )?,
    ];
    let batch = RenameBatch::new(cases);
    let ids = batch.ids().collect::<Vec<_>>();
    db.execute("INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,branch,checkpoint,base,created_at,updated_at,finding_ids)
        VALUES ('bulk','unit','proposal','names','','.','[]','[]','[]','{}','assigned','main','','','','',?)",[json!(ids).to_string()])?;
    let commits = batch.write_findings(&fixture)?;
    for id in &ids {
        let count = db.execute(
            "UPDATE held_findings SET build_ticket='bulk',state='filed',proposal='decision.md' WHERE finding_id=?",
            [id],
        )?;
        assert_eq!(count, 1, "{id}");
    }
    let answers = batch.check_admissions(&fixture, &commits)?;
    std::fs::write(
        root.join("repo/.git/refs/heads/main"),
        format!("{}\n", commits.tip),
    )?;
    let request = json!({"operation":"ticket_refuse","id":"bulk","policy":root.join("policy.toml"),
            "findings":ids,"by":"person","reason":"execution failed"});
    let output = support::output_with_input(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .args(["ticket", "checkpoint", "--repo"])
            .arg(root.join("repo"))
            .arg("--ledger")
            .arg(&database),
        &serde_json::to_vec(&request)?,
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    let entries = reply["edit"]["entries"]
        .as_array()
        .ok_or("missing entries")?;
    assert_eq!(entries.len(), answers.len());
    for ((entry, expected), finding) in entries.iter().zip(answers).zip(&batch.findings) {
        let current = &finding.case.current;
        assert_eq!(entry["identity"], finding.id, "{current}");
        let disposition = &entry["disposition"];
        if expected["status"] == "admitted" {
            assert_eq!(disposition, &Value::Null, "{current}");
        } else {
            assert_eq!(disposition["kind"], expected["status"], "{current}");
            assert_eq!(disposition["reason"], expected["reason"], "{current}");
        }
    }
    Ok(())
}

#[test]
fn merged_recheck_requires_current_admission() -> TestResult<()> {
    let directory = test_process::private_directory("merged-rename-");
    let root = directory.path();
    let fixture = RenameFixture::prepare(root)?;
    let database = root.join("ledger.sqlite");
    let db = Connection::open(&database)?;
    let expected = fixture.check(LOCAL, PARAMETER, 2)?;
    assert_eq!(expected["status"], "blocked");
    db.execute("INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,branch,checkpoint,base,created_at,updated_at,finding_ids)
        VALUES ('checked','unit','proposal','names','','.','[]','[]','[]','{}','merged','main',(SELECT tip FROM sync),'','','',?)",[json!([fixture.id]).to_string()])?;
    db.execute(
        "UPDATE held_findings SET build_ticket='checked',state='filed' WHERE finding_id=?",
        [&fixture.id],
    )?;
    let request = json!({"operation":"recheck_merged","policy":root.join("policy.toml")});
    let output = support::output_with_input(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .args(["ticket", "checkpoint", "--repo"])
            .arg(root.join("repo"))
            .arg("--ledger")
            .arg(&database),
        &serde_json::to_vec(&request)?,
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        reply["failures"],
        json!([{"identity":fixture.id,"cause":expected}])
    );
    assert_eq!(
        reply["effect"]["recheck"][0]["outcome"]["blocked"]["kind"],
        "blocked"
    );
    Ok(())
}

impl RenameFixture<'_> {
    fn build_decision(&self, decision: &Value) -> TestResult<Output> {
        support::output_with_input(
            Command::new(env!("CARGO_BIN_EXE_cargo-style"))
                .args(["ticket", "checkpoint", "--repo"])
                .arg(self.root.join("repo"))
                .arg("--ledger")
                .arg(self.root.join("ledger.sqlite")),
            &serde_json::to_vec(&json!({"operation":"build","decision":decision}))?,
        )
    }

    fn at_merge(&self, merge: &str, by: Option<&str>) -> Value {
        json!({"mark_built_at_merge":{"merge":merge,"names":[self.id,self.id],"by":by,"policy":self.root.join("policy.toml")}})
    }

    fn build_refused(&self, decision: &Value, message: &str) -> TestResult<()> {
        let output = self.build_decision(decision)?;
        assert!(!output.status.success());
        assert_eq!(String::from_utf8(output.stderr)?.trim(), message);
        Ok(())
    }

    fn build_reply(&self, decision: &Value) -> TestResult<Value> {
        let output = self.build_decision(decision)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(serde_json::from_slice(&output.stdout)?)
    }
}

#[test]
fn build_checks_linked_and_judging_tickets() -> TestResult<()> {
    let directory = test_process::private_directory("linked-build-");
    let root = directory.path();
    let fixture = RenameFixture::prepare(root)?;
    fixture.check(LOCAL, PARAMETER, 2)?;
    let db = Connection::open(root.join("ledger.sqlite"))?;
    let id = &fixture.id;
    let base: String = db.query_row(
        "SELECT anchor_commit FROM held_findings WHERE finding_id=?",
        [id],
        |row| row.get(0),
    )?;
    let tip: String = db.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
    db.execute("UPDATE held_findings SET state='filed',kind='type',ticket='',build_ticket='' WHERE finding_id=?",[id])?;
    fixture.build_refused(&fixture.at_merge("absent", None), "absent: no such commit")?;
    db.execute("UPDATE sync SET tip=?", [&base])?;
    fixture.build_refused(
        &fixture.at_merge(&tip, None),
        &format!("{tip} is not on the synced branch at {base:.7}"),
    )?;
    db.execute("UPDATE sync SET tip=?", [&tip])?;
    db.execute("INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,branch,checkpoint,base,created_at,updated_at,finding_ids)
        VALUES ('linked','unit','proposal','names','','.','[]','[]','[]','{}','merged','main',?,'','','','[]')",[&tip])?;
    let decision = fixture.at_merge(&base, Some("ana"));
    let message = format!("{id}: {base} does not contain linked's checkpoint {tip:.7}");
    db.execute(
        "UPDATE held_findings SET build_ticket='linked' WHERE finding_id=?",
        [id],
    )?;
    fixture.build_refused(&decision, &message)?;
    db.execute(
        "UPDATE held_findings SET build_ticket='' WHERE finding_id=?",
        [id],
    )?;
    db.execute(
        "UPDATE tickets SET finding_ids=? WHERE id='linked'",
        [json!([id]).to_string()],
    )?;
    fixture.build_refused(&decision, &message)?;
    db.execute(
        "UPDATE held_findings SET ticket='linked' WHERE finding_id=?",
        [id],
    )?;
    fixture.build_refused(
        &decision,
        &format!("{id}: {base} is older than {tip:.7}, where the finding was judged"),
    )?;
    db.execute(
        "UPDATE held_findings SET ticket='' WHERE finding_id=?",
        [id],
    )?;
    db.execute("UPDATE tickets SET state='dropped' WHERE id='linked'", [])?;
    fixture.build_refused(
        &fixture.at_merge(&base, None),
        &format!("{id}: type has no applied check at {base}; pass --by after reading the code"),
    )?;
    assert_eq!(
        fixture.build_reply(&decision)?["effects"],
        json!([{"built":{"identity":id,"person":"ana"}}])
    );
    Ok(())
}

#[test]
fn build_checks_admission_at_the_requested_commit() -> TestResult<()> {
    let directory = test_process::private_directory("admission-build-");
    let root = directory.path();
    let fixture = RenameFixture::prepare(root)?;
    let expected = fixture.check(LOCAL, PARAMETER, 2)?;
    let db = Connection::open(root.join("ledger.sqlite"))?;
    let id = &fixture.id;
    db.execute(
        "UPDATE held_findings SET state='filed',ticket='',build_ticket='' WHERE finding_id=?",
        [id],
    )?;
    let tip: String = db.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
    let reply = fixture.build_reply(&fixture.at_merge(&tip, Some("ana")))?;
    assert_eq!(
        reply["effects"][0]["block"]["disposition"]["reason"],
        expected["reason"]
    );
    assert_eq!(
        reply["refusal"],
        format!("{id}: {}", expected["reason"].as_str().ok_or("no reason")?)
    );
    let base: String = db.query_row(
        "SELECT anchor_commit FROM held_findings WHERE finding_id=?",
        [id],
        |row| row.get(0),
    )?;
    db.execute("INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,branch,checkpoint,base,created_at,updated_at,finding_ids)
        VALUES ('build','unit','proposal','names','','.','[]','[]','[]','{}','merged','main',?1,?1,'','',?2)",params![base,json!([id]).to_string()])?;
    db.execute(
        "UPDATE held_findings SET build_ticket='build' WHERE finding_id=?",
        [id],
    )?;
    let decision = json!({"mark_built":{"id":id,"policy":root.join("policy.toml")}});
    fixture.build_refused(
        &decision,
        &format!(
            "{id}: rename not applied in {} at build checkpoint",
            fixture.path
        ),
    )?;
    fixture.build_refused(
        &fixture.at_merge(&base, Some("ana")),
        &format!("{id}: rename not applied in {} at {base}", fixture.path),
    )?;
    let edited = commit_owner(
        &root.join("repo"),
        &base,
        &fixture.path,
        &apply_first(LOCAL),
    )?;
    db.execute("UPDATE sync SET tip=?", [&edited])?;
    db.execute(
        "UPDATE tickets SET checkpoint=? WHERE id='build'",
        [&edited],
    )?;
    for request in [decision, fixture.at_merge(&edited, Some("ana"))] {
        assert_eq!(
            fixture.build_reply(&request)?["effects"],
            json!([{"built":{"identity":id,"person":""}}])
        );
    }
    Ok(())
}
