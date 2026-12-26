//! Check rename decisions against the recorded source and the current source.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Output;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;
use rusqlite::Connection;
use rusqlite::params;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;

use super::NAMES_CASE;
use super::commit_owner;
use super::finding_command;
use super::original_site_answers;
use super::site_reply_at;
use crate::support;
use crate::support::TestResult;
use crate::support::parity;

const LOCAL: &str = "fn label() {\n    map(|g| g + 1)\n}\n";
const PARAMETER: &str = "fn label(checkout_info: usize) {\n    map(|g| g + 1)\n}\n";
const COMPANION: &str = "non_local_reference_companion";

struct RenameFixture<'a> {
    root: &'a Path,
    base: String,
    path: String,
    id:   String,
}

impl<'a> RenameFixture<'a> {
    fn prepare(root: &'a Path) -> TestResult<Self> {
        let repo = root.join("repo");
        std::fs::create_dir(&repo)?;
        support::git(&repo, &["init", "-q", "--object-format=sha1"])?;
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
        let text = source.lines().nth(line - 1).ok_or("missing target")?;
        self.recorded(source, current, line, text, "g", "checkout_info")
    }

    fn recorded(
        &self,
        source: &str,
        current: &str,
        line: usize,
        text: &str,
        old: &str,
        new: &str,
    ) -> TestResult<Value> {
        let repo = self.root.join("repo");
        let judged = commit_owner(&repo, &self.base, &self.path, source)?;
        let tip = if current == source {
            judged.clone()
        } else {
            commit_owner(&repo, &judged, &self.path, current)?
        };
        let ledger = self.root.join("ledger.sqlite");
        let db = Connection::open(&ledger)?;
        let count = db.execute(
            "UPDATE held_findings SET kind='rename', line=?1, text=?2, anchor_commit=?3, before=?4, after=?5 WHERE finding_id=?6",
            params![i64::try_from(line)?, text, judged, old, new, self.id],
        )?;
        assert_eq!(count, 1);
        db.execute("UPDATE sync SET tip=?1", [&tip])?;
        let output = parity::output_with_input(
            finding_command(self.root, "ledger.sqlite", "rules.json")
                .arg("--rename-policy")
                .arg(self.root.join("policy.toml"))
                .arg(&self.id),
            &[],
        )?;
        let mut reply = site_reply_at(&output, &tip, &ledger)?;
        let result = reply["findings"][0]["rename_admission"].take();
        if result["status"] == "admitted" {
            assert_eq!(
                result["anchor"],
                json!({"commit": judged,"path": self.path,"line":line})
            );
            assert_eq!(
                result["rename"],
                json!({"line":line,"text":text,"old":old,"new":new})
            );
            assert_eq!(result["current_path"], self.path);
            let mut fingerprint = String::with_capacity(64);
            for byte in Sha256::digest(current) {
                write!(fingerprint, "{byte:02x}")?;
            }
            assert_eq!(result["source_fingerprint"], fingerprint);
            let version = result["finding_version"]
                .as_str()
                .ok_or("missing version")?;
            assert!(version.starts_with(&format!("{}:", self.id)));
        }
        Ok(result)
    }
}

fn apply_first(source: &str) -> String {
    source.replacen("|g| g", "|checkout_info| checkout_info", 1)
}

fn assert_blocked(result: &Value, current: &str) {
    assert_eq!(result["status"], "blocked", "{result}");
    assert_eq!(result["name"], "checkout_info");
    assert_eq!(result["line"], 1);
    assert_eq!(result["text"], current.lines().next().unwrap_or_default());
    assert_eq!(
        result["reason"],
        "rename blocked by outer binding 'checkout_info' at line 1"
    );
}

#[test]
fn only_current_parameters_block_the_recorded_local() -> TestResult<()> {
    let directory = fixture_tempdir("current-parameters-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let original = fixture.check(LOCAL, LOCAL, 2)?;
    let changed = fixture.recorded(LOCAL, LOCAL, 2, "    map(|g| g + 1)", "g", "number")?;
    assert_eq!(original["status"], "admitted");
    assert_eq!(changed["status"], "admitted");
    assert_ne!(original["finding_version"], changed["finding_version"]);
    assert_eq!(
        original["source_fingerprint"],
        changed["source_fingerprint"]
    );
    for (source, current) in [(PARAMETER, LOCAL), (LOCAL, LOCAL)] {
        for edited in [current, &apply_first(current)] {
            let result = fixture.check(source, edited, 2)?;
            assert_eq!(result["status"], "admitted", "{result}");
        }
    }
    let repeated = "fn first() {\n    map(|g| g + 1)\n}\nfn second() {\n    map(|g| g + 1)\n}\n";
    for source in [LOCAL, &LOCAL.replace("    ", ""), repeated] {
        let pending = source.replacen("()", "(checkout_info: usize)", 1);
        for current in [&pending, &apply_first(&pending)] {
            assert_blocked(&fixture.check(source, current, 2)?, current);
        }
    }
    Ok(())
}

#[test]
fn unread_bodies_exempt_only_proved_item_names() -> TestResult<()> {
    let directory = fixture_tempdir("unread-body-");
    let fixture = RenameFixture::prepare(directory.path())?;
    for expression in ["async move { 1 }", "|| -> usize { 1 }"] {
        let item = format!("// Header remains readable.\nfn g() {{ let task = {expression}; }}\n");
        assert_eq!(fixture.check(&item, &item, 2)?["status"], COMPANION);
        let source = item
            .replace("fn g()", "fn label()")
            .replace("; }", "; map(|g| g + 1) }");
        let pending = source.replace("label()", "label(extra: usize)");
        for current in [&source, &pending, &apply_first(&pending)] {
            let result = fixture.check(&source, current, 2)?;
            assert_eq!(result["status"], "unproved", "{result}");
            assert_eq!(result["reason"], "containing item body unread");
        }
    }
    let header = "fn g(value: impl Trait { fn hidden() {} }) {}\n";
    assert_eq!(fixture.check(header, header, 1)?["status"], "unproved");
    Ok(())
}

#[test]
fn enclosing_inner_attributes_prevent_admission() -> TestResult<()> {
    let directory = fixture_tempdir("inner-attributes-");
    let fixture = RenameFixture::prepare(directory.path())?;
    for source in [
        "impl X { #![inject] fn label() {\nmap(|g| g + 1)\n} }\n",
        "trait X { #![inject] fn label() {\nmap(|g| g + 1)\n} }\n",
        "fn label() { #![inject]\nmap(|g| g + 1)\n}\n",
        "fn label() { { #![inject]\nmap(|g| g + 1)\n} }\n",
    ] {
        let result = fixture.check(source, source, 2)?;
        assert_eq!(result["status"], "unproved", "{result}");
        let reason = result["reason"].as_str().ok_or("missing reason")?;
        assert!(
            reason.contains("unresolved attribute macro 'inject'"),
            "{reason}"
        );
        assert_eq!(fixture.check(source, &apply_first(source), 2)?, result);
    }
    Ok(())
}

#[test]
fn only_true_fields_and_items_receive_the_exemption() -> TestResult<()> {
    let directory = fixture_tempdir("field-expressions-");
    let fixture = RenameFixture::prepare(directory.path())?;
    for source in [
        "fn label<const checkout_info: usize,\nconst g: usize>() {}\n",
        "impl<const checkout_info: usize,\nconst g: usize> X<checkout_info, g> {}\n",
        "struct X<const checkout_info: usize,\nconst g: usize> {}\n",
        "trait X<const checkout_info: usize,\nconst g: usize> {}\n",
        "struct X { f: [u8; { let checkout_info=2;\nlet g: usize=1; g }] }\n",
        "struct X { f: Value<{ let checkout_info=2;\nlet g: usize=1; g }> }\n",
        "enum X { V { f: [u8; { let checkout_info=2;\nlet g: usize=1; g }] } }\n",
        "struct X { f: [u8; { let checkout_info=2;\nmap(|g: usize| g + 1) }] }\n",
    ] {
        assert_local_refusal(&fixture.check(source, source, 2)?, source);
    }
    let field = "struct X {\n    g: usize,\n}\n";
    assert_eq!(fixture.check(field, field, 2)?["status"], COMPANION);
    for source in [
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
    ] {
        assert_eq!(
            fixture.check(source, source, 1)?["status"],
            COMPANION,
            "{source}"
        );
    }
    Ok(())
}

fn assert_local_refusal(result: &Value, source: &str) {
    assert!(
        matches!(result["status"].as_str(), Some("blocked" | "unproved")),
        "{source}: {result}"
    );
}

#[test]
fn stale_local_text_still_requires_admission() -> TestResult<()> {
    let directory = fixture_tempdir("stale-locals-");
    let fixture = RenameFixture::prepare(directory.path())?;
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
        let result = fixture.recorded(
            &source,
            &source,
            2,
            &format!("{body} // stale"),
            "g",
            "checkout_info",
        )?;
        assert_local_refusal(&result, &source);
    }
    let source = "fn label(checkout_info: usize, g: usize) { consume(g); }";
    let result = fixture.recorded(
        source,
        source,
        1,
        &format!("{source} // stale"),
        "g",
        "checkout_info",
    )?;
    assert_local_refusal(&result, source);
    Ok(())
}

#[test]
fn stale_sites_preserve_blockers_and_companions() -> TestResult<()> {
    let directory = fixture_tempdir("stale-companions-");
    let fixture = RenameFixture::prepare(directory.path())?;
    let blocked = fixture.recorded(
        PARAMETER,
        PARAMETER,
        2,
        "map(|g| g + 2)",
        "g",
        "checkout_info",
    )?;
    assert_blocked(&blocked, PARAMETER);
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
        let result = fixture.recorded(source, source, line, text, old, new)?;
        assert_eq!(result["status"], status, "{source}: {result}");
    }
    Ok(())
}

#[test]
fn ticket_refuse_reads_current_blockers_without_a_build_base() -> TestResult<()> {
    let directory = fixture_tempdir("bulk-rename-");
    let root = directory.path();
    let fixture = RenameFixture::prepare(root)?;
    let database = root.join("ledger.sqlite");
    let db = Connection::open(&database)?;
    db.execute("INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,state,branch,checkpoint,base,created_at,updated_at,finding_ids)
        VALUES ('bulk','unit','proposal','names','','.','[]','[]','[]','{}','assigned','main','','','','',?)",[json!([fixture.id]).to_string()])?;
    db.execute("UPDATE held_findings SET build_ticket='bulk',state='filed',proposal='decision.md' WHERE finding_id=?",[&fixture.id])?;
    for (source, current) in [
        (LOCAL, PARAMETER),
        (PARAMETER, LOCAL),
        (LOCAL, "#[inject] fn label() {\n    map(|g| g + 1)\n}\n"),
    ] {
        let expected = fixture.check(source, current, 2)?;
        let tip: String = db.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
        support::git(&root.join("repo"), &["update-ref", "HEAD", &tip])?;
        let request = json!({"operation":"ticket_refuse","id":"bulk","policy":root.join("policy.toml"),
            "findings":[fixture.id],"by":"person","reason":"execution failed"});
        let output = parity::output_with_input(
            FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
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
        let disposition = &reply["edit"]["entries"][0]["disposition"];
        if expected["status"] == "admitted" {
            assert_eq!(disposition, &Value::Null);
        } else {
            assert_eq!(disposition["kind"], expected["status"]);
            assert_eq!(disposition["reason"], expected["reason"]);
        }
    }
    Ok(())
}

#[test]
fn merged_recheck_requires_current_admission() -> TestResult<()> {
    let directory = fixture_tempdir("merged-rename-");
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
    let output = parity::output_with_input(
        FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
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
        parity::output_with_input(
            FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"))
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
    let directory = fixture_tempdir("linked-build-");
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
    let directory = fixture_tempdir("admission-build-");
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
