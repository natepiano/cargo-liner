"""Write all ticket states and one full reservation with the Python ledger."""

import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

from scripts.lib.git_test_support import commit_repository, fixture_git_environment
from scripts.lint.memory_test_support import config_environment
from scripts.style import rules, style_ledger, style_rules
from scripts.style.approved_renames import FileRename
from scripts.style.ledger_test_support import style_staff_fixture, ticket_owner_id
from scripts.style.style_ledger import ReservationRole, ReservedPath, TicketReservation


SOURCE_PATH = "crates/alpha/src/lib.rs"
OTHER_PATH = "crates/alpha/src/other.rs"


def write_ticket_states(ledger: style_ledger.Ledger, tip: str) -> None:
    rule = next(definition for definition in rules.load_rules(ledger.repo)
                if definition.rule_id == "global:rust/read.md")
    ledger.set_tip(tip, "main")
    names = ticket_owner_id("names")
    values = ticket_owner_id("values")
    for number, unit, path in (
        ("1", names, SOURCE_PATH),
        ("2", names, OTHER_PATH),
        ("3", values, SOURCE_PATH),
        ("4", names, SOURCE_PATH),
        ("5", names, SOURCE_PATH),
    ):
        ledger.ticket_add(number, unit, "read", "names", "crates/alpha", [path], [rule.rule_id])

    ledger.ticket_assign("4", "main")
    ledger.record(rule.rule_id, SOURCE_PATH, tip, rule.blob, "clean", ticket="4", worker="fixture",
                  input_scope=style_ledger.DeclaredInputScope.RULE)
    ledger.ticket_checkpoint("4", tip)
    _ = ledger.ticket_merge("4")
    ledger.ticket_drop("5")
    ledger.ticket_assign("2", "main")
    ledger.ticket_assign("3", "waiting")
    ledger.record(rule.rule_id, SOURCE_PATH, tip, rule.blob, "clean", ticket="3", worker="fixture",
                  input_scope=style_ledger.DeclaredInputScope.RULE)
    ledger.ticket_checkpoint("3", tip)


def save_full_reservation(ledger: style_ledger.Ledger, tip: str) -> None:
    role = ReservationRole
    plan = TicketReservation(
        entries=frozenset((
            ReservedPath("crates/alpha/src/z.rs", role.SOURCE),
            ReservedPath("crates/alpha/src/z_new.rs", role.EXISTING_DESTINATION),
            ReservedPath("crates/alpha/src/a.rs", role.SOURCE),
            ReservedPath("crates/alpha/src/a_new.rs", role.NEW_DESTINATION),
            ReservedPath("crates/alpha/src/guide.md", role.REFERENCE_UPDATE),
            ReservedPath("crates/alpha/src/extra.rs", role.NEED),
            ReservedPath("crates/alpha/src/extra.rs", role.CHECKPOINT_EDIT),
            ReservedPath('crates/alpha/src/réservé"😀.rs', role.WIDENED),
        )),
        base=tip,
        moves=(FileRename("crates/alpha/src/z.rs", "crates/alpha/src/z_new.rs"),
               FileRename("crates/alpha/src/a.rs", "crates/alpha/src/a_new.rs")),
        reference_names=frozenset(("𐐀", "éclair", "zeta")),
        scan_path_attributes=True,
        crate_roots=frozenset(("crates/α", "crates/zeta")),
    )
    with ledger._connection:
        ledger._save_reservation("5", plan)


def write_ledger(destination: Path, root: Path) -> None:
    repo = root / "repo"
    crate = repo / "crates/alpha"
    rule_root = root / "nate_style"
    (rule_root / "rust").mkdir(parents=True)
    _ = (rule_root / "rust/read.md").write_text(
        "---\ntier: C\nfamily: names\ninput_scope: file\n---\n# Read\n", encoding="utf-8")
    (crate / "src").mkdir(parents=True)
    _ = (repo / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/alpha"]\n')
    _ = (crate / "Cargo.toml").write_text('[package]\nname = "alpha"\nversion = "0.1.0"\n')
    _ = (repo / SOURCE_PATH).write_text("pub fn source() {}\n")
    _ = (repo / OTHER_PATH).write_text("pub fn other() {}\n")
    environment = {
        **fixture_git_environment(root), **config_environment(root / "config"),
        "SHUTDOWN_STATE_DIR": str(root / "shutdown"),
        "STYLE_HISTORY_NATE_STYLE_DIR": str(rule_root),
        # The Python ledger reads every style input itself.
        **{name: "python" for name in ("STYLE_TEST_READER_SOURCE", "STYLE_TEST_SELECTION_SOURCE",
                                       "STYLE_TEST_MEMBERSHIP_SOURCE")},
    }
    with (patch.dict(os.environ, environment, clear=True),
          patch.object(style_rules, "NATE_STYLE_DIR", rule_root)):
        _ = subprocess.run(["git", "init", "-q", "--initial-branch=main", "--object-format=sha1"],
                           cwd=repo, check=True, capture_output=True)
        tip = commit_repository(repo, "Write reservation fixture")
        _ = subprocess.run(["git", "branch", "waiting", tip], cwd=repo, check=True, capture_output=True)
        with style_staff_fixture(root, repo), style_ledger.Ledger(repo, destination) as ledger:
            write_ticket_states(ledger, tip)
            save_full_reservation(ledger, tip)


if __name__ == "__main__":
    # Keep the staff fixture outside the managed workspace when the gate puts TMPDIR there.
    with TemporaryDirectory(prefix="style-ticket-fixture-", dir="/tmp") as directory:
        write_ledger(Path(sys.argv[1]), Path(directory))
