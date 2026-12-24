"""Read rename results from the pinned Python ledger."""

from __future__ import annotations

import hashlib
import json
import sqlite3
import subprocess
import sys
from contextlib import closing
from dataclasses import asdict, dataclass, replace
from enum import Enum
from pathlib import Path

from scripts.style import approved_renames as renames
from scripts.style.style_ledger import Ledger, LedgerAccess, LedgerError


RULE = "global:rust/rename-applied.md"
RULES = json.dumps([RULE])
STAMP = "2026-01-01T00:00:00+00:00"
UNKNOWN = "f" * 16
LOCAL = "fn f() {\n    let old = input;\n    consume(old);\n}\n"
EDITED = LOCAL.replace("old", "fresh")
MISSING_BLOB_SOURCE = "// Unique source for the failed read.\n" + LOCAL
MISSING_BLOB_PATH = "src/failed-read.rs"
REVERTED_PATH = "src/reverted.rs"
INLINE_MODULE_RENAME = "inline module rename"


class Revision(Enum):
    """The revision a ticket records."""

    NONE = "no revision"
    EMPTY = "before the source files"
    BASE = "original source"
    CHECKPOINT = "previous checkpoint"
    BEFORE_REVERT = "checkpoint before the rename was reverted"
    TIP = "synced tip"


class AbsentSource(Enum):
    """The file is absent at this revision."""

    ABSENT = "absent"


@dataclass(frozen=True)
class Finding:
    """The stored site and pair for one case."""

    name: str
    path: str
    text: str
    expect: str
    line: int = 2
    before: str = "old"
    after: str = "fresh"
    kind: str = "rename"
    build_ticket: str = ""
    state: str = "unfiled"
    anchor: Revision = Revision.BASE


@dataclass(frozen=True)
class Ticket:
    """The exact ticket fields used to select proof members."""

    id: str
    members: tuple[str, ...] = ()
    state: str = "merged"
    base: Revision = Revision.BASE
    checkpoint: Revision = Revision.TIP
    branch: str = "work"
    rules: str = RULES
    batch: str = ""


class Cases:
    """Sources and saved evidence for all requests."""

    def __init__(self) -> None:
        self.base: dict[str, str | bytes] = {}
        self.tip: dict[str, str | bytes] = {}
        self.findings: dict[str, Finding] = {}
        self.tickets: list[Ticket] = []

    def add(self, finding: Finding) -> str:
        identity = f"{len(self.findings) + 1:016x}"
        self.findings[identity] = finding
        return identity

    def source(self, path: str, original: str | bytes | AbsentSource, edited: str | bytes | AbsentSource) -> None:
        if isinstance(original, str | bytes):
            self.base[path] = original
        if isinstance(edited, str | bytes):
            self.tip[path] = edited

    def binding(self, name: str, original: str | bytes | AbsentSource = LOCAL,
                edited: str | bytes | AbsentSource = EDITED,
                *, expect: str = "applied_in_code", line: int = 2, text: str = "",
                before: str = "old", after: str = "fresh", state: str = "unfiled") -> None:
        path = f"src/{name.replace(' ', '-')}.rs"
        self.source(path, original, edited)
        source = original.decode(errors="replace") if isinstance(original, bytes) else original
        if isinstance(source, AbsentSource):
            source = LOCAL
        ticket = f"direct-{len(self.findings):03d}"
        identity = self.add(Finding(name, path, text or source.splitlines()[line - 1], expect,
                                    line, before, after, build_ticket=ticket, state=state))
        self.tickets.append(Ticket(ticket, (identity,)))


def binding_rows(cases: Cases) -> None:
    """Vary the source evidence for a single local edit."""
    cases.binding("applied snippet", before="(old, old)", after="(fresh, fresh)")
    cases.binding("unchanged", edited=LOCAL, expect="not_applied")
    module = ("#[cfg(test)]\nmod crates_io_tests { pub fn run() {} }\n"
              "mod caller { use super::{crates_io_tests}; fn check() { crates_io_tests::run(); } }\n")
    cases.binding(INLINE_MODULE_RENAME, module, module.replace("crates_io_tests", "tests"),
                  before="crates_io_tests", after="tests", state="built")
    cases.binding("inline module rename with an old path", module, module.replace("mod crates_io_tests", "mod tests"),
                  before="crates_io_tests", after="tests", expect="no_applied_check", state="built")
    cases.binding("inline module rename with an old declaration", module,
                  module.replace("crates_io_tests", "tests").replace("mod tests", "mod crates_io_tests"),
                  before="crates_io_tests", after="tests", expect="not_applied", state="built")
    cases.binding("partial and missed use", edited=LOCAL.replace("let old", "let fresh"), expect="not_applied")
    cases.binding("unrelated token edit", edited=EDITED.replace("input", "value"), expect="unproved")
    shadow = LOCAL.replace("    consume", "    { let old = inner; consume(old); }\n    consume")
    cases.binding("shadowed binding", shadow, shadow.replace("let old = input", "let fresh = input")
                  .replace("    consume(old);", "    consume(fresh);"))
    shorthand = LOCAL.replace("consume(old)", "consume(Value { old })")
    cases.binding("shorthand expansion", shorthand, shorthand.replace("let old", "let fresh")
                  .replace("{ old }", "{ old: fresh }"), expect="applied_in_code")
    collapse = LOCAL.replace("consume(old)", "consume(Value { fresh: old })")
    cases.binding("shorthand collapse", collapse, collapse.replace("let old", "let fresh")
                  .replace("fresh: old", "fresh"), expect="unproved")
    capture = LOCAL.replace("consume(old)", 'println!("{old}")')
    cases.binding("format capture", capture, capture.replace("old", "fresh"))
    cases.binding("encoded capture", capture.replace("{old}", r"\x7bold}"),
                  capture.replace("{old}", r"\x7bfresh}").replace("let old", "let fresh"), expect="unproved")
    commented = LOCAL.replace("consume(old);", "consume(old); // Keep `old`")
    cases.binding("comment edit", commented, commented.replace("old", "fresh"))
    cases.binding("missing comment edit", commented, commented.replace("let old", "let fresh")
                  .replace("(old)", "(fresh)"), expect="no_applied_check")
    cases.binding("unexplained binding comment", commented, commented.replace("old", "fresh").replace("Keep", "Use"),
                  expect="no_applied_check")
    cases.binding("applied with unexplained file edit", "// Before\n" + LOCAL, "// After\n" + EDITED, line=3)
    cases.binding("absent finding text", text="let old = absent;", expect="unproved")
    tied = "fn f() {\n    let old = input;\n} fn g() {\n    let old = input;\n}\n"
    cases.binding("tied finding text", tied, tied.replace("old", "fresh"), line=3,
                  text="let old = input;", expect="unproved")
    cases.binding("nonbinding source line", line=3, expect="unproved")
    cases.binding("glob import", "use provider::*;\n" + LOCAL, "use provider::*;\n" + EDITED,
                  line=3, expect="no_applied_check")
    cases.binding("reused new name", LOCAL.replace("consume(old)", "consume(old, fresh)"), EDITED,
                  expect="unproved")
    cases.binding("old name is a type", "struct old;\n" + LOCAL, "struct old;\n" + EDITED,
                  line=3, expect="no_applied_check")
    cases.binding("raw pair", before="r#old", expect="no_applied_check")
    parameter = "fn f(old: T, fresh: T) { consume(old); }\n"
    cases.binding("parameter collision", parameter, parameter.replace("old", "fresh"), line=1, expect="unproved")
    compact = "fn normalize(old: &[Config]) -> usize {\n    old.len()\n}\n"
    wrapped = "fn normalize(\n    fresh: &[Config],\n) -> usize {\n    fresh.len()\n}\n"
    cases.binding("wrapped function parameter", compact, wrapped, line=1)
    cases.binding("wrapped function parameter changed type", compact, wrapped.replace("Config", "Other"),
                  line=1, expect="unproved")
    capture_collision = 'fn f() {\n    let old = input;\n    println!("{old} {fresh}");\n}\n'
    cases.binding("capture collision", capture_collision, capture_collision.replace("old", "fresh"),
                  expect="no_applied_check")
    uncertain = "use provider::println;\n" + capture
    cases.binding("uncertain macro origin", uncertain, uncertain.replace("old", "fresh"), line=3,
                  expect="unproved")
    cases.binding("blocked override", LOCAL.replace("f()", "f(fresh: T)"), EDITED.replace("f()", "f(fresh: T)"),
                  expect="blocked")
    attribute = "#[inject]\n" + LOCAL
    cases.binding("unproved override after edit proof", attribute, attribute.replace("old", "fresh"),
                  line=3, expect="unproved")
    cases.binding("base path missing", AbsentSource.ABSENT, EDITED, expect="unproved")
    cases.binding("target path missing", LOCAL, AbsentSource.ABSENT, expect="unproved")
    cases.binding("replacement decoding", b"// \xff\n" + LOCAL.encode(), b"// \xff\n" + EDITED.encode(), line=3)


def _field_values(cases: Cases) -> None:
    """Check the parameter in finding 779eafe9 and an explicit field value."""
    trigger = """impl DispatchedTrigger {
    /// Stamp a trigger when it is sent. A watcher event is sent after the
    /// change it reports.
    pub(super) fn now(event: LintTriggerEvent) -> Self {
        Self {
            event,
            requested_at: Local::now().fixed_offset(),
        }
    }
}
"""
    dispatched = trigger.replace("now(event:", "now(lint_trigger_event:").replace("event,", "event: lint_trigger_event,")
    cases.binding("dispatched trigger", trigger, dispatched, line=4, before="event", after="lint_trigger_event")
    field = "fn f(old: T) { consume(Record { old: old }); }\n"
    edited = field.replace("f(old:", "f(fresh:").replace("old: old", "old: fresh")
    cases.binding("explicit field", field, edited, line=1)


def ticket_rows(cases: Cases) -> None:
    """Change one condition at a time in the ticket selection."""
    for name, state, checkpoint, expect in (
        ("direct assigned", "assigned", Revision.NONE, "applied_in_code"),
        ("direct checkpointed at ancestor", "checkpointed", Revision.CHECKPOINT, "applied_in_code"),
        ("direct merged and finding built", "merged", Revision.TIP, "applied_in_code"),
        ("released at exact checkpoint", "merged", Revision.TIP, "applied_in_code"),
        ("released at descendant", "merged", Revision.CHECKPOINT, "no_applied_check"),
        ("released but checkpointed", "checkpointed", Revision.TIP, "no_applied_check"),
        ("released but assigned", "assigned", Revision.TIP, "no_applied_check"),
    ):
        path = f"src/{name.replace(' ', '-')}.rs"
        cases.source(path, LOCAL, EDITED)
        ticket = name
        build = ticket if name.startswith("direct") else ""
        finding_state = "built" if name.endswith("finding built") else "unfiled"
        identity = cases.add(Finding(name, path, LOCAL.splitlines()[1], expect, build_ticket=build,
                                     state=finding_state))
        cases.tickets.append(Ticket(ticket, (identity,), state=state, checkpoint=checkpoint))
    for name, first_base, second_base, direct, member, expect in (
        ("first eligible linked ticket wins", Revision.EMPTY, Revision.BASE, False, True, "unproved"),
        ("skip linked empty base", Revision.NONE, Revision.BASE, False, True, "applied_in_code"),
        ("direct ticket beats earlier linked ticket", Revision.EMPTY, Revision.BASE, True, True, "applied_in_code"),
        ("direct empty base ignores linked ticket", Revision.BASE, Revision.NONE, True, True, "no_applied_check"),
        ("direct missing member ignores linked ticket", Revision.BASE, Revision.BASE, True, False, "no_applied_check"),
    ):
        path = f"src/{name.replace(' ', '-')}.rs"
        cases.source(path, LOCAL, EDITED)
        first, second = f"{name}-1", f"{name}-2"
        direct_id = second if direct else ""
        identity = cases.add(Finding(name, path, LOCAL.splitlines()[1], expect, build_ticket=direct_id))
        cases.tickets.extend((Ticket(second, (identity,) if member else (), base=second_base),
                              Ticket(first, (identity,), base=first_base)))


def companion_rows(cases: Cases) -> tuple[str, str]:
    """Prove the scoped pair with the exact ticket membership."""
    source = "fn f(old: T, other: T) { consume(old); consume(other); }\n"
    edited = "\n" + source.replace("old", "fresh").replace("other", "second")
    path = "src/companions.rs"
    cases.source(path, source, edited)
    first = cases.add(Finding("companion changes and moves the same line", path, source.strip(), "applied_in_code",
                              line=1, build_ticket="companions"))
    second = cases.add(Finding("second approved companion", path, source.strip(), "applied_in_code",
                               line=1, before="other", after="second", build_ticket="companions"))
    cases.tickets.append(Ticket("companions", (first, second)))
    for name, line, text, member_path in (
        ("member with different line", 3, LOCAL.splitlines()[1], "src/member-with-different-line.rs"),
        ("member with different text", 2, "let old = missing;", "src/member-with-different-text.rs"),
        ("member on different path", 2, LOCAL.splitlines()[1], "src/other-member-path.rs"),
    ):
        path = f"src/{name.replace(' ', '-')}.rs"
        cases.source(path, LOCAL, EDITED)
        cases.add(Finding(name, path, LOCAL.splitlines()[1], "no_applied_check", build_ticket=name))
        member = cases.add(Finding(f"{name} companion", member_path, text, "unproved", line=line))
        cases.tickets.append(Ticket(name, (member,)))
    return first, second


def batch_rows(cases: Cases) -> None:
    """Include a batch member only when its saved fields match."""
    for name, changes in (
        ("matching checkpointed batch member", {"state": "checkpointed"}),
        ("matching merged batch member", {}),
        ("batch member with other batch", {"batch": "different"}),
        ("batch member with wrong state", {"state": "assigned"}),
        ("batch member with wrong base", {"base": Revision.CHECKPOINT}),
        ("batch member with wrong branch", {"branch": "other"}),
        ("batch member with wrong checkpoint", {"checkpoint": Revision.CHECKPOINT}),
        ("batch member with wrong rules", {"rules": json.dumps(["other:rule"])}),
        ("batch member with different serialized rules", {"rules": json.dumps([RULE], indent=2)}),
        ("batch root compares a descendant", {}),
    ):
        path = f"src/{name.replace(' ', '-')}.rs"
        cases.source(path, LOCAL, EDITED)
        root = f"{name}-root"
        checkpoint = Revision.CHECKPOINT if name == "batch root compares a descendant" else Revision.TIP
        expect = "applied_in_code" if name.startswith("matching") else "no_applied_check"
        identity = cases.add(Finding(name, path, LOCAL.splitlines()[1], expect, build_ticket=root))
        cases.tickets.append(Ticket(root, checkpoint=checkpoint, batch=root))
        cases.tickets.append(replace(Ticket(f"{name}-member", (identity,), batch=root), **changes))


def file_rows(cases: Cases) -> None:
    """Vary the file and child module entries at the target."""
    for name, has_old, has_new, folder, extra, expect in (
        ("only old file", True, False, "", "", "not_applied"),
        ("only new file", False, True, "", "", "applied_in_code"),
        ("both files", True, True, "", "", "no_applied_check"),
        ("neither file", False, False, "", "", "no_applied_check"),
        ("old stem child module", False, True, "old", "", "no_applied_check"),
        ("new stem child module", False, True, "fresh", "", "no_applied_check"),
        ("instructions name another change", False, True, "", " Then move the code to helper.rs.", "not_applied"),
        ("instructions use dotted capital I", False, True, "", " Then SPLİT the code.", "not_applied"),
        ("instructions separate a second file pair with U+001F", False, True, "",
         " Then rename other.rs\x1fto helper.rs.", "not_applied"),
        ("instructions use a decomposed accent", False, True, "", " No e\u0301 definitions move.", "not_applied"),
    ):
        directory = f"src/{name.replace(' ', '-')}"
        path = f"{directory}/old.rs"
        cases.base[path] = LOCAL
        if has_old:
            cases.tip[path] = LOCAL
        if has_new:
            cases.tip[f"{directory}/fresh.rs"] = LOCAL
        if folder:
            cases.tip[f"{directory}/{folder}/child.rs"] = "fn child() {}\n"
        cases.add(Finding(name, path, LOCAL.splitlines()[1], expect, before="",
                          after=f"Rename old.rs to fresh.rs.{extra}", build_ticket="missing-ticket"))
    cases.base["src/old.rs"] = LOCAL
    cases.tip["src/fresh.rs"] = LOCAL
    cases.add(Finding("empty tree at old stem", "src/old.rs", LOCAL.splitlines()[1], "applied_in_code",
                      before="", after="Rename old.rs to fresh.rs."))


def file_instruction_rows(cases: Cases) -> None:
    """Check complete instructions against the files at the target."""
    for name, instruction, extra_files, expect in (
        ("trailing sentence", "Rename old.rs to fresh.rs. Keep the rest.", (), "not_applied"),
        ("move verb", "Move old.rs to fresh.rs.", (), "not_applied"),
        ("quoted files", "Rename `old.rs` to `fresh.rs`.", (), "applied_in_code"),
        ("companion applied", "Rename old.rs to fresh.rs. Rename other.rs to helper.rs.",
         ("helper.rs",), "applied_in_code"),
        ("companion remains", "Rename old.rs to fresh.rs and other.rs to helper.rs.",
         ("other.rs",), "not_applied"),
        ("companion is the anchor", "Rename other.rs to helper.rs and rename old.rs to fresh.rs.",
         ("helper.rs",), "applied_in_code"),
        ("explicit source folder", "Rename {directory}/old.rs to fresh.rs.", (), "applied_in_code"),
        ("reference update", "Rename old.rs to fresh.rs. Update crate::split::Entry paths.",
         (), "applied_in_code"),
        ("rename description", "Rename the companion file old.rs to fresh.rs (the type it holds).",
         (), "applied_in_code"),
        ("reused path", "Rename `old.rs` to `fresh.rs` and `fresh.rs` to `helper.rs`.",
         ("helper.rs",), "not_applied"),
    ):
        directory = f"src/{name.replace(' ', '-')}"
        path = f"{directory}/old.rs"
        cases.base[path] = LOCAL
        for filename in ("fresh.rs", *extra_files):
            cases.tip[f"{directory}/{filename}"] = LOCAL
        cases.add(Finding(name, path, LOCAL.splitlines()[1], expect, before="",
                          after=instruction.format(directory=directory), build_ticket="missing-ticket"))


def parent_prefix_rows(cases: Cases) -> None:
    """Use the live wording from finding 387b2100a8fade29."""
    path = "crates/cargo-port/src/http/auth.rs"
    destination = "crates/cargo-port/src/http/github_auth.rs"
    before = "http/auth.rs contains GithubAuth and the construction, queries or helpers that serve that primary type."
    after = ("Rename auth.rs to github_auth.rs in the same directory (the parent already carries any dropped domain prefix); "
             "keep the GithubAuth cluster together and update mod declarations, use/pub use paths, tests, and "
             "documentation references crate-wide. Preserve any separately proposed extraction before selecting final imports.")
    with_move = after + " Move the tests into helper.rs."
    assert renames.classify_rename(path, before, after) == renames.FileRenamePlan(renames.FileRename(path, destination))
    assert isinstance(renames.classify_rename(path, before, with_move), renames.UnparsedFileRenames)
    source = "pub struct GithubAuth;\n"
    cases.base[path] = source
    cases.tip[destination] = source
    cases.add(Finding("parent prefix", path, source.strip(), "applied_in_code", line=1, before=before, after=after))
    cases.add(Finding("parent prefix with an extra move", path, source.strip(), "not_applied",
                      line=1, before=before, after=with_move))


def qualified_rows(cases: Cases) -> None:
    """Check which names the target parent declares."""
    for name, parent, source, expect in (
        ("inherent method", "Parent", "struct Parent; impl Parent { fn fresh() {} }", "applied_in_code"),
        ("trait method", "Parent", "trait Parent { fn fresh(); }", "applied_in_code"),
        ("field", "Parent", "struct Parent { fresh: usize }", "applied_in_code"),
        ("enum variant", "Parent", "enum Parent { fresh }", "applied_in_code"),
        ("module item", "parent", "mod parent { fn fresh() {} }", "applied_in_code"),
        ("old method remains", "Parent", "struct Parent; impl Parent { fn old() {} }", "not_applied"),
        ("both names present", "Parent", "trait Parent { fn old(); fn fresh(); }", "not_applied"),
        ("variant with old name outside the parent", "Parent", "enum Parent { fresh } enum Other { old }",
         "applied_in_code"),
        ("method with old name outside the parent", "Parent", "trait Parent { fn fresh(); } fn old() {}",
         "no_applied_check"),
        ("neither name present", "Parent", "trait Parent { fn other(); }", "no_applied_check"),
        ("reference without declaration", "Parent", "fn f() { Parent::fresh(); }", "no_applied_check"),
        ("ambiguous parents", "Parent", "mod a { struct Parent { fresh: usize } } mod b { struct Parent; }",
         "no_applied_check"),
        ("ambiguous impl", "Parent", "struct Parent; impl Other::Parent { fn fresh() {} }", "no_applied_check"),
        ("unsafe derive", "Parent", "#[derive(Custom)] struct Parent { fresh: usize }", "no_applied_check"),
        ("name macro", "Parent", "paste! { struct Parent { fresh: usize } }", "no_applied_check"),
        ("token paste", "Parent", "macro_rules! m { () => { [< fresh >] } } struct Parent { fresh: usize }",
         "no_applied_check"),
        ("qualified source missing", "Parent", AbsentSource.ABSENT, "no_applied_check"),
        ("other finding kind", "Parent", "struct Parent { fresh: usize }", "no_applied_check"),
    ):
        path = f"src/{name.replace(' ', '-')}.rs"
        old = f"struct {parent} {{ old: usize }}\n"
        cases.source(path, old, source)
        kind = "type" if name == "other finding kind" else "rename"
        cases.add(Finding(name, path, old.strip(), expect, line=1, before=f"{parent}::old",
                          after=f"{parent}::fresh", kind=kind, build_ticket="missing-ticket"))


def unparsed_rows(cases: Cases) -> None:
    """Check refusals for an incomplete instruction or an unreadable item pair."""
    for name, before, after in (
        ("file instruction without a verb", "", "old.rs to fresh.rs."),
        ("item target without a source name", "", "fresh"),
        ("item target after a name with a comment", "old /* comment */", "fresh"),
        ("prose changes one name", "keep the old name", "keep the fresh name"),
        ("snippet changes two names", "use_item(old, other);", "use_item(fresh, helper);"),
        ("same binding name", "old", "old"),
        ("keyword as item target", "old", "fn"),
    ):
        path = f"src/{name.replace(' ', '-')}/old.rs"
        cases.source(path, LOCAL, LOCAL)
        cases.add(Finding(name, path, LOCAL.splitlines()[1], "not_applied", before=before, after=after))


def git(repo: Path, *arguments: str, input_text: str = "") -> str:
    return subprocess.run(("git", "-C", str(repo), *arguments), capture_output=True,
                          input=input_text, check=True, text=True).stdout.strip()


def commit(repo: Path, name: str) -> str:
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", name, "--allow-empty")
    return git(repo, "rev-parse", "HEAD")


def write_files(repo: Path, files: dict[str, str | bytes]) -> None:
    for path, text in files.items():
        target = repo / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(text.encode() if isinstance(text, str) else text)


def commit_empty_stem_tree(repo: Path, parent: str) -> str:
    """Add an empty tree that the worktree index cannot store."""
    empty = git(repo, "mktree")
    entries = git(repo, "ls-tree", f"{parent}:src")
    source = git(repo, "mktree", input_text=f"{entries}\n040000 tree {empty}\told\n")
    root_entries = git(repo, "ls-tree", parent).splitlines()
    root_entries = [entry for entry in root_entries if not entry.endswith("\tsrc")]
    root_entries.append(f"040000 tree {source}\tsrc")
    root = git(repo, "mktree", input_text="\n".join(root_entries) + "\n")
    tip = git(repo, "commit-tree", root, "-p", parent, "-m", "Record an empty old stem tree")
    git(repo, "update-ref", "HEAD", tip, parent)
    return tip


def source_revisions(repo: Path, cases: Cases) -> dict[Revision, str]:
    for key, value in (("user.name", "Rename Applied Test"), ("user.email", "applied@example.invalid"),
                       ("commit.gpgsign", "false"), ("core.hooksPath", "/dev/null"), ("gc.auto", "0")):
        git(repo, "config", key, value)
    empty = commit(repo, "Create the repository")
    write_files(repo, cases.base)
    base = commit(repo, "Record source before the edits")
    checkpoint = commit(repo, "Record a separate checkpoint")
    write_files(repo, {REVERTED_PATH: EDITED})
    before_revert = commit(repo, "Apply the rename")
    for path in cases.base.keys() - cases.tip.keys():
        (repo / path).unlink()
    write_files(repo, cases.tip)
    tip = commit_empty_stem_tree(repo, commit(repo, "Sync the target source"))
    return {Revision.NONE: "", Revision.EMPTY: empty, Revision.BASE: base,
            Revision.CHECKPOINT: checkpoint, Revision.BEFORE_REVERT: before_revert, Revision.TIP: tip}


def seed_ledger(database: Path, revisions: dict[Revision, str], cases: Cases) -> None:
    with closing(sqlite3.connect(database)) as connection, connection:
        connection.execute("INSERT INTO sync (id, tip, synced_at) VALUES (1, ?, ?)", (revisions[Revision.TIP], STAMP))
        for ticket in (Ticket("judging"), *cases.tickets):
            connection.execute(
                """INSERT INTO tickets
                (id, unit, kind, family, rule, crate, files, sites, rules, rule_blobs, state, branch,
                 checkpoint, created_at, updated_at, base, finding_ids)
                 VALUES (?, ?, 'proposal', 'names', ?, '.', '[]', '[]', ?, '{}', ?, ?, ?, ?, ?, ?, ?)""",
                (ticket.id, ticket.id, RULE, ticket.rules, ticket.state, ticket.branch,
                 revisions[ticket.checkpoint], STAMP, STAMP, revisions[ticket.base], json.dumps(ticket.members)),
            )
            if ticket.batch:
                connection.execute("INSERT INTO bulk_workspace_tickets (ticket, batch) VALUES (?, ?)",
                                   (ticket.id, ticket.batch))
        for identity, row in cases.findings.items():
            connection.execute(
                """INSERT INTO held_findings
                (finding_id, rule, path, line, text, kind, before, after, rule_blob, ticket, state,
                 proposal, created_at, updated_at, anchor_commit, build_ticket)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'judging', ?, '', ?, ?, ?, ?)""",
                (identity, RULE, row.path, row.line, row.text, row.kind, row.before, row.after, "1" * 40,
                 row.state, STAMP, STAMP, revisions[row.anchor], row.build_ticket),
            )


def result_value(result: renames.AppliedCheck) -> dict[str, object]:
    if isinstance(result, renames.AppliedInlineModuleRename):
        return {"status": "applied_in_code", "inline_module": asdict(result)}
    if isinstance(result, renames.AppliedInCode):
        return {"status": "applied_in_code"}
    if isinstance(result, renames.RenameNotApplied):
        return {"status": "not_applied", **asdict(result)}
    if isinstance(result, renames.NoAppliedCheck):
        return {"status": "no_applied_check", **asdict(result)}
    if isinstance(result, renames.OuterBindingBlocked):
        return {"status": "blocked", **asdict(result)}
    return {"status": "unproved", **asdict(result)}


def companion_admissions(ledger: Ledger, tip: str, ids: tuple[str, ...]) -> dict[str, object]:
    """Project held built admission against the finding's recorded anchor."""
    answers: dict[str, object] = {}
    for identity in ids:
        evidence = ledger._built_check(ledger._held(identity), tip)
        admission = evidence.admission
        assert isinstance(evidence.outcome, renames.AppliedInCode), evidence
        assert isinstance(admission, renames.AdmittedLocalRename), admission
        fields = asdict(admission)
        fields["anchor"] = {"commit": admission.anchor.commit, "path": admission.anchor.path,
                            "line": admission.anchor.line}
        answers[identity] = {"status": "admitted", **fields}
    return answers


def assert_edit_proof(cases: Cases) -> None:
    """Check that the override and the whole-file result can change independently."""
    for name in ("applied with unexplained file edit", "unproved override after edit proof"):
        row = next(row for row in cases.findings.values() if row.name == name)
        pair = renames.binding_rename(row.kind, row.before, row.after, row.line, row.text)
        assert isinstance(pair, renames.BindingRename), row.name
        before, after = cases.base[row.path], cases.tip[row.path]
        assert isinstance(before, str) and isinstance(after, str), row.name
        proof = renames.binding_rename_check(row.path, before, after, (pair,))
        assert isinstance(proof.checks[pair], renames.AppliedInCode), (row.name, proof)
        assert proof.explained == (name == "unproved override after edit proof"), (row.name, proof)


def answers(ledger: Ledger, tip: str, cases: Cases, ids: list[str]) -> list[dict[str, object]]:
    readings: list[dict[str, object]] = []
    for identity in ids:
        if identity == UNKNOWN:
            readings.append({"name": "unknown finding", "id": UNKNOWN, "result": {"status": "unknown_finding"}})
            continue
        row = cases.findings[identity]
        proof = ledger.applied_check(ledger._held(identity), tip)
        if row.name == INLINE_MODULE_RENAME:
            assert isinstance(proof, renames.AppliedInlineModuleRename), proof
        result = result_value(proof)
        assert result["status"] == row.expect, (row.name, result, row.expect)
        readings.append({"name": row.name, "id": identity, "result": result})
    return readings


def python_failure(ledger: Ledger, tip: str, identity: str, expected: str) -> str:
    try:
        ledger.applied_check(ledger._held(identity), tip)
    except LedgerError as error:
        assert expected in str(error), str(error)
        return str(error)
    raise AssertionError(f"Python accepted {identity}")


def failure_rows(ledger: Ledger, repo: Path, revisions: dict[Revision, str],
                 missing_ticket: str, failed_read: str) -> list[dict[str, object]]:
    base, tip = revisions[Revision.BASE], revisions[Revision.TIP]
    ticket_error = python_failure(ledger, tip, missing_ticket, "unknown ticket missing-ticket")
    blob = git(repo, "rev-parse", f"{base}:{MISSING_BLOB_PATH}")
    (repo / ".git" / "objects" / blob[:2] / blob[2:]).unlink()
    python_failure(ledger, tip, failed_read, blob)
    return [
        {"name": "missing direct ticket", "id": missing_ticket, "diagnostics": [ticket_error]},
        {"name": "failed base source read", "id": failed_read,
         "diagnostics": ["rename applied", MISSING_BLOB_PATH, base, blob]},
    ]


def malformed_ticket_requests(root: Path, repo: Path, revisions: dict[Revision, str],
                              cases: Cases) -> list[dict[str, object]]:
    """Use a separate ledger for each malformed ticket field."""
    requests: list[dict[str, object]] = []
    ticket = "malformed-ticket"
    for fixture, source_case, name, claim, corrupt in (
        ("malformed_rules", "only new file", "file rename with malformed ticket rules", "",
         "UPDATE tickets SET rules = ? WHERE id = ?"),
        ("malformed_finding_ids", "field", "qualified rename with malformed ticket finding_ids", ticket,
         "UPDATE tickets SET finding_ids = ? WHERE id = ?"),
    ):
        source = next(row for row in cases.findings.values() if row.name == source_case)
        evidence = Cases()
        identity = evidence.add(replace(source, name=name, build_ticket=claim))
        evidence.tickets.append(Ticket(ticket, (identity,)))
        database = root / f"{fixture}.sqlite"
        with Ledger(repo, database):
            pass
        seed_ledger(database, revisions, evidence)
        with closing(sqlite3.connect(database)) as connection, connection:
            connection.execute(corrupt, ("[", ticket))
        with Ledger(repo, database, access=LedgerAccess.READ_ONLY) as ledger:
            readings = answers(ledger, revisions[Revision.TIP], evidence, [identity])
        requests.append({"ledger": fixture, "policy": "omitted", "cases": readings})
    return requests


def rename_without_synced_commit(root: Path, database: Path, checkpoint: str, identity: str) -> dict[str, object]:
    """Keep the checkpoint and record a synced commit absent from the checkout."""
    repo = root / "repo"
    missing_tip = "a" * 40
    absent = subprocess.run(("git", "-C", str(repo), "cat-file", "-e", f"{missing_tip}^{{commit}}"),
                            capture_output=True, check=False)
    assert absent.returncode != 0
    copy = root / "missing_synced_commit.sqlite"
    with (closing(sqlite3.connect(database)) as original,
          closing(sqlite3.connect(copy)) as target, target):
        original.backup(target)
        target.execute("UPDATE sync SET tip=? WHERE id=1", (missing_tip,))
    with Ledger(repo, copy, access=LedgerAccess.READ_ONLY) as ledger:
        evidence = ledger._built_check(ledger._held(identity), checkpoint)
        assert isinstance(evidence.outcome, renames.AppliedInCode), evidence
    return {"id": identity, "checkpoint": checkpoint, "synced_tip": missing_tip,
            "applied": result_value(evidence.outcome)}


def main(root: Path) -> None:
    repo, database = root / "repo", root / "ledger.sqlite"
    policy = root / "rename_policy.toml"
    policy.write_text('inert_attributes = ["allow"]\nstd_macros = ["println", "vec"]\n', encoding="utf-8")
    renames.__file__ = str(policy.with_name("approved_renames.py"))
    cases = Cases()
    binding_rows(cases)
    ticket_rows(cases)
    companion_ids = companion_rows(cases)
    batch_rows(cases)
    unparsed_rows(cases)
    first, *remaining = cases.findings
    policy_ids = [first, UNKNOWN, *reversed(remaining), first]
    file_rows(cases)
    file_instruction_rows(cases)
    parent_prefix_rows(cases)
    qualified_rows(cases)
    no_policy_ids = sorted(cases.findings.keys() - set(policy_ids), reverse=True)
    assert_edit_proof(cases)
    cases.source("src/missing-ticket.rs", LOCAL, EDITED)
    missing_ticket = cases.add(Finding("missing direct ticket", "src/missing-ticket.rs", LOCAL.splitlines()[1],
                                       "error", build_ticket="missing-ticket"))
    cases.source(MISSING_BLOB_PATH, MISSING_BLOB_SOURCE, LOCAL)
    failed_read = cases.add(Finding("failed base source read", MISSING_BLOB_PATH, LOCAL.splitlines()[1],
                                    "error", anchor=Revision.TIP, build_ticket="bad-source"))
    cases.tickets.append(Ticket("bad-source", (failed_read,)))
    cases.source(REVERTED_PATH, LOCAL, LOCAL)
    direct = cases.add(Finding("reverted direct rename", REVERTED_PATH, LOCAL.splitlines()[1],
                               "not_applied", build_ticket="reverted-direct"))
    linked = cases.add(Finding("reverted linked rename", REVERTED_PATH, LOCAL.splitlines()[1], "no_applied_check"))
    cases.tickets.extend((Ticket("reverted-direct", (direct,), checkpoint=Revision.BEFORE_REVERT),
                          Ticket("reverted-linked", (linked,), checkpoint=Revision.BEFORE_REVERT)))
    owner_path = "src/owner.rs"
    owner_source = "struct Owner { old: usize }"
    cases.source(owner_path, owner_source, owner_source.replace("old", "fresh"))
    owner = cases.add(Finding("qualified rename at checkpoint", owner_path, owner_source, "applied_in_code",
                              line=1, before="Owner::old", after="Owner::fresh", build_ticket="owner"))
    cases.tickets.append(Ticket("owner", (owner,), state="checkpointed"))
    # Keep the recorded IDs of the earlier findings.
    previous = set(cases.findings)
    _field_values(cases)
    policy_ids[2:2] = sorted(cases.findings.keys() - previous, reverse=True)
    revisions = source_revisions(repo, cases)
    with Ledger(repo, database):
        pass
    seed_ledger(database, revisions, cases)
    with (closing(sqlite3.connect(database)) as original,
          closing(sqlite3.connect(root / "before_sync.sqlite")) as before_sync, before_sync):
        original.backup(before_sync)
        before_sync.execute("DELETE FROM sync")
    tip = revisions[Revision.TIP]
    with Ledger(repo, database, access=LedgerAccess.READ_ONLY) as ledger:
        readings = answers(ledger, tip, cases, policy_ids)
        admissions = companion_admissions(ledger, tip, companion_ids)
        target = revisions[Revision.BEFORE_REVERT]
        targeted = [result_value(ledger.applied_check(ledger._held(identity), target)) for identity in (direct, linked)]
        assert [result["status"] for result in targeted] == ["applied_in_code", "applied_in_code"], targeted
        reverted = answers(ledger, tip, cases, [direct, linked])
    with Ledger(repo, database, access=LedgerAccess.READ_ONLY) as ledger:
        renames.__file__ = str(root / "absent" / "approved_renames.py")
        no_policy = answers(ledger, tip, cases, no_policy_ids)
    malformed = malformed_ticket_requests(root, repo, revisions, cases)
    renames.__file__ = str(policy.with_name("approved_renames.py"))
    with Ledger(repo, database, access=LedgerAccess.READ_ONLY) as ledger:
        failures = failure_rows(ledger, repo, revisions, missing_ticket, failed_read)
    requests = [{"ledger": "main", "policy": "supplied", "cases": readings},
                {"ledger": "main", "policy": "omitted", "cases": no_policy}, *malformed]
    proof_target = {"commit": target, "targeted": targeted, "reverted": reverted,
                    "target_fingerprint": hashlib.sha256(EDITED.encode()).hexdigest(),
                    "tip_fingerprint": hashlib.sha256(LOCAL.encode()).hexdigest()}
    missing_synced_commit = rename_without_synced_commit(root, database, tip, owner)
    print(json.dumps({"synced_tip": tip, "requests": requests, "failures": failures, "proof_target": proof_target,
                      "companion_admissions": admissions, "missing_synced_commit": missing_synced_commit},
                     sort_keys=True))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
