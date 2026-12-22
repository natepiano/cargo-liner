//! Decide which history belongs to a ticket on the caller's snapshot.
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use Failure::Refused;
use rusqlite::Connection;
use rusqlite::Error;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::peers;
use super::store::WriteError;

enum Failure {
    Refused(String),
    Git(Vec<String>, i32, String),
    Database(Error),
}
impl From<Error> for Failure {
    fn from(error: Error) -> Self { Self::Database(error) }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Gaps {
        tip:     String,
        cells:   Vec<(String, String, usize, usize, Vec<(String, u8, u8)>)>,
        present: HashSet<String>,
    },
    Progress(String, String, String, String, String),
    MergeBranch(String, String, String, bool),
    Surviving {
        tip:  String,
        rows: Vec<(String, bool)>,
    },
    Ancestor {
        store:  String,
        commit: String,
        tip:    String,
    },
    Changed {
        ticket: String,
        base:   String,
        end:    String,
        style:  StyleTip,
    },
    Deleted {
        ticket: String,
        base:   String,
        end:    String,
        path:   String,
    },
    Restamp(String, String),
    Carry {
        base:      String,
        end:       String,
        judgments: Vec<Latest>,
        removals:  Vec<(i64, String, String, String, String)>,
        state:     String,
        kind:      String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum StyleTip {
    Synced,
    Resolved(String),
}

#[derive(Deserialize)]
struct Latest {
    id:       i64,
    rule:     String,
    path:     String,
    commit:   String,
    verdict:  String,
    declared: String,
    reads:    Option<Vec<String>>,
}

struct Candidate {
    id:       i64,
    commit:   String,
    paths:    Vec<String>,
    removals: Vec<String>,
}

struct History<'a> {
    repo:    &'a Path,
    parents: HashMap<String, Vec<String>>,
}

pub(super) fn decide(db: &Connection, input: &str) -> Result<Value, WriteError> {
    let (repo, request): (String, Request) = serde_json::from_str(input)?;
    match read(db, &repo, request) {
        Ok(answer) => Ok(answer),
        Err(Failure::Database(error)) => Err(WriteError::Database(error)),
        Err(Refused(reason)) => Err(WriteError::Refused(reason)),
        Err(Failure::Git(args, status, stderr)) => {
            Ok(json!({"git":args,"status":status,"stderr":stderr}))
        },
    }
}

fn read(db: &Connection, repo: &str, request: Request) -> Result<Value, Failure> {
    let mut history = History {
        repo:    Path::new(repo),
        parents: HashMap::new(),
    };
    match request {
        Request::Progress(id, state, prior, commit, branch) => {
            if state == "checkpointed" && prior != commit {
                if !history.check_ancestor(&prior, &commit)? {
                    return Err(Refused(format!("{id}: checkpointed at {prior}")));
                }
                history.require_branch(&id, &commit, &branch)?;
            }
            Ok(Value::Null)
        },
        Request::MergeBranch(id, commit, branch, proven) => {
            if !proven {
                history.require_branch(&id, &commit, &branch)?;
            }
            Ok(Value::Null)
        },
        Request::Surviving { tip, rows } => Ok(json!(history.surviving(&tip, &rows)?)),
        Request::Gaps {
            tip,
            cells,
            present,
        } => {
            let mut gaps = Vec::new();
            let mut commit = String::new();
            for (rule, path, owned, removed, rows) in cells {
                let judged = if removed > 0 && present.contains(&path) {
                    if commit.is_empty() {
                        let resolved = history.git(&[
                            "rev-parse",
                            "--verify",
                            &format!("{tip}^{{commit}}"),
                        ])?;
                        commit = String::from_utf8_lossy(&resolved).trim().to_owned();
                    }
                    let evidence = rows
                        .iter()
                        .map(|(hash, gone, _)| (hash.clone(), *gone != 0))
                        .collect::<Vec<_>>();
                    history
                        .surviving(&commit, &evidence)?
                        .into_iter()
                        .any(|i| rows[i].1 == 0 && rows[i].2 != 0)
                } else {
                    owned != 0
                };
                if !judged {
                    gaps.push((rule, path));
                }
            }
            Ok(json!(gaps))
        },
        Request::Ancestor { store, commit, tip } => history.ancestor(db, &store, &commit, &tip),
        Request::Changed {
            ticket,
            base,
            end,
            style,
        } => {
            if base.is_empty() {
                return Err(Refused(format!(
                    "{ticket}: changed paths require a ticket base"
                )));
            }
            let linked = peers::checkpoints(&mut db.prepare(peers::CHECKPOINTS)?, &ticket)?;
            let style = match style {
                StyleTip::Resolved(commit) => commit,
                StyleTip::Synced => history.style_tip(db, linked.is_empty())?,
            };
            if !linked.is_empty() {
                let _ = history.load(&end, &base)?;
            }
            let mut excluded = BTreeSet::new();
            for peer in linked {
                if history.contains(&peer, &end)? {
                    excluded.insert(format!("^{peer}"));
                }
            }
            let start = format!("^{base}");
            let mut args = vec![
                "log",
                "--no-merges",
                "--name-only",
                "--no-renames",
                "-z",
                "--format=",
                &end,
                &start,
            ];
            args.extend(excluded.iter().map(String::as_str));
            let branch = format!("^{style}");
            if !style.is_empty() {
                args.push(&branch);
            }
            args.push("--");
            let paths = history.git(&args).map_err(|failure| {
                if style.ends_with("^{commit}") {
                    // Keep the Git diagnostic for a missing style branch.
                    if let Err(error) = history.git(&["rev-parse", "--verify", &style]) {
                        return error;
                    }
                }
                failure
            })?;
            if !paths.is_empty() && paths.last() != Some(&0) {
                return Err(Refused("unreadable changed paths".into()));
            }
            Ok(json!(
                paths
                    .split(|byte| *byte == 0)
                    .filter(|path| !path.is_empty())
                    .collect::<BTreeSet<_>>()
            ))
        },
        Request::Deleted {
            ticket,
            base,
            end,
            path,
        } => {
            if !history.check_ancestor(&base, &end)? {
                return Err(Refused(format!(
                    "{ticket}: {:.7} is not under the ticket's start {:.7}",
                    end, base
                )));
            }
            let start =
                history.git(&["--literal-pathspecs", "ls-tree", "-z", &base, "--", &path])?;
            if start.starts_with(b"040000 tree ") {
                return Err(Refused(format!(
                    "{path}: not a file at the ticket's start {:.7}",
                    base
                )));
            }
            let absent = start.is_empty() || start.starts_with(b"160000 commit ");
            let final_entry =
                history.git(&["--literal-pathspecs", "ls-tree", "-z", &end, "--", &path])?;
            if !final_entry.is_empty() && !final_entry.starts_with(b"160000 commit ") {
                return Err(Refused(format!("{path}: still in the tree at {:.7}", end)));
            }
            let output = history.git(&[
                "log",
                "--first-parent",
                "--diff-merges=first-parent",
                "--diff-filter=D",
                "--no-renames",
                "--no-patch",
                "--format=%H %P",
                "-n",
                "1",
                &end,
                &format!("^{base}"),
                "--",
                &path,
            ])?;
            let text = String::from_utf8_lossy(&output);
            let mut ids = text.split_whitespace();
            if let Some(id) = ids.next() {
                if ids.count() > 1 {
                    return Err(Refused(format!(
                        "{path}: merge {:.7} deletes it, not a commit of {ticket}'s own",
                        id
                    )));
                }
                return Ok(json!(id));
            }
            if !absent {
                return Err(Refused(format!(
                    "{path}: no commit of {ticket}'s own deletes it"
                )));
            }
            let prior = history.git(&[
                "log",
                "--diff-filter=D",
                "--no-renames",
                "--no-patch",
                "--format=%H",
                "-n",
                "1",
                &base,
                "--",
                &path,
            ])?;
            if prior.is_empty() {
                return Err(Refused(format!(
                    "{path}: not a file at the ticket's start {:.7}, and no commit deletes it",
                    base
                )));
            }
            Ok(json!(String::from_utf8_lossy(&prior).trim()))
        },
        Request::Restamp(base, end) => Ok(json!(
            !base.is_empty() && history.check_ancestor(&base, &end)?
        )),
        Request::Carry {
            base,
            end,
            judgments,
            removals,
            state,
            kind,
        } => {
            let mut boundaries = HashMap::<_, Vec<String>>::new();
            for (_, _, rule, path, commit) in removals {
                boundaries.entry((rule, path)).or_default().push(commit);
            }
            let mut candidates = Vec::new();
            for row in &judgments {
                if row.verdict == "removed" || row.commit == end {
                    continue;
                }
                let mut paths = vec![row.path.clone()];
                if let Some(reads) = &row.reads {
                    paths.extend_from_slice(reads);
                }
                candidates.push(Candidate {
                    id: row.id,
                    commit: row.commit.clone(),
                    paths,
                    removals: boundaries
                        .get(&(row.rule.clone(), row.path.clone()))
                        .cloned()
                        .unwrap_or_default(),
                });
            }
            let selected: HashSet<i64> = history
                .carry(&base, &end, candidates)?
                .into_iter()
                .collect();
            let inputs=judgments.iter().filter(|row|selected.contains(&row.id)).map(|row|
                json!({"id":row.id,"rule":row.rule,"path":row.path,"file":row.declared=="file","reads":row.reads})
            ).collect::<Vec<_>>();
            Ok(json!([
                inputs,
                state == "assigned" && matches!(kind.as_str(), "read" | "listed")
            ]))
        },
    }
}

impl History<'_> {
    fn surviving(&self, tip: &str, rows: &[(String, bool)]) -> Result<Vec<usize>, Failure> {
        let mut removals = BTreeSet::new();
        for (commit, removed) in rows {
            if *removed && self.check_ancestor(commit, tip)? {
                removals.insert(commit);
            }
        }
        let mut retained = Vec::new();
        'row: for (index, (commit, removed)) in rows.iter().enumerate() {
            if *removed && removals.contains(commit) {
                continue;
            }
            for removal in &removals {
                if !self.check_ancestor(removal, commit)? {
                    continue 'row;
                }
            }
            retained.push(index);
        }
        Ok(retained)
    }

    fn ancestor(
        &self,
        db: &Connection,
        store: &str,
        commit: &str,
        tip: &str,
    ) -> Result<Value, Failure> {
        let witness = db.query_row(
            "SELECT witness FROM refill_cell_ancestors WHERE object_store=? AND judgment_commit=?",
            [store, commit], |row| row.get::<_, String>(0),
        ).optional()?;
        if let Some(saved) = &witness
            && self.git(&["cat-file", "-e", commit]).is_ok()
            && self.check_ancestor(saved, tip).unwrap_or(false)
        {
            return Ok(json!([true, null]));
        }
        let answer = self.check_ancestor(commit, tip)?;
        let change = if answer {
            json!(["save-ancestor", tip])
        } else {
            json!(witness.map(|saved| ("save-removal", saved)))
        };
        Ok(json!([answer, change]))
    }

    fn style_tip(&self, db: &Connection, resolve_in_log: bool) -> Result<String, Failure> {
        let branch: String = db.query_row(
            "SELECT coalesce((SELECT style_branch FROM sync WHERE id=1),'')",
            [],
            |row| row.get(0),
        )?;
        if branch.is_empty() {
            return Ok(branch);
        }
        let revision = format!("{branch}^{{commit}}");
        if resolve_in_log && branch.starts_with("refs/heads/") {
            return Ok(revision);
        }
        let output = self.git(&["rev-parse", "--verify", &revision])?;
        Ok(String::from_utf8_lossy(&output).trim().to_owned())
    }

    fn git(&self, args: &[&str]) -> Result<Vec<u8>, Failure> {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.repo)
            .args(args)
            .output()
            .map_err(|error| Refused(error.to_string()))?;
        if output.status.success() {
            return Ok(output.stdout);
        }
        Err(Failure::Git(
            args.iter().map(|arg| (*arg).to_owned()).collect(),
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    fn load(&mut self, end: &str, base: &str) -> Result<HashSet<String>, Failure> {
        let mut boundary = HashSet::new();
        let output = self.git(&[
            "rev-list",
            "--parents",
            "--boundary",
            end,
            &format!("^{base}"),
        ])?;
        for line in String::from_utf8_lossy(&output).lines() {
            let mut words = line.split_whitespace();
            if let Some(id) = words.next() {
                if let Some(commit) = id.strip_prefix('-') {
                    boundary.insert(commit.to_owned());
                }
                self.parents.insert(
                    id.trim_start_matches('-').to_owned(),
                    words.map(str::to_owned).collect(),
                );
            }
        }
        Ok(boundary)
    }

    fn contains(&self, id: &str, end: &str) -> Result<bool, Failure> {
        if self.parents.contains_key(id) {
            return Ok(true);
        }
        self.check_ancestor(id, end)
    }

    fn require_branch(&self, id: &str, commit: &str, branch: &str) -> Result<(), Failure> {
        if !branch.is_empty() {
            let output = self.git(&["rev-parse", "--verify", &format!("{branch}^{{commit}}")])?;
            let tip = String::from_utf8_lossy(&output);
            if self.check_ancestor(commit, tip.trim_end())? {
                return Ok(());
            }
        }
        let name = if branch.is_empty() {
            "the style branch"
        } else {
            branch
        };
        Err(Refused(format!(
            "{id}: checkpoint {:.7} is not on {name}",
            commit
        )))
    }

    fn check_ancestor(&self, id: &str, end: &str) -> Result<bool, Failure> {
        match self.git(&["merge-base", "--is-ancestor", id, end]) {
            Ok(_) => Ok(true),
            Err(Failure::Git(_, 1, _)) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn carry(
        &mut self,
        base: &str,
        end: &str,
        judgments: Vec<Candidate>,
    ) -> Result<Vec<i64>, Failure> {
        if judgments.is_empty() {
            return Ok(Vec::new());
        }
        let boundary = self.load(end, base)?;
        let mut own = HashSet::new();
        let mut current = end;
        while !boundary.contains(current) {
            let Some(parents) = self.parents.get(current) else {
                break;
            };
            own.insert(current);
            let Some(first) = parents.first() else {
                break;
            };
            current = first;
        }
        let mut groups: HashMap<&str, Vec<&Candidate>> = HashMap::new();
        for row in &judgments {
            if !self.contains(&row.commit, end)? {
                continue;
            }
            let mut after = true;
            for removal in &row.removals {
                if self.contains(removal, end)? && !self.reaches(&row.commit, removal)? {
                    after = false;
                }
            }
            if after {
                groups.entry(&row.commit).or_default().push(row);
            }
        }
        let mut carried = Vec::new();
        for (commit, rows) in groups {
            // On a linear branch every change since the base belongs to the ticket.
            if commit == base
                && current == base
                && own.len() + boundary.len() == self.parents.len()
                && rows
                    .iter()
                    .flat_map(|row| &row.paths)
                    .all(|path| !path.is_empty() && !path.starts_with(':') && !path.contains(".."))
            {
                carried.extend(rows.iter().map(|row| row.id));
            } else {
                self.select(&own, end, commit, &rows, &mut carried)?;
            }
        }
        Ok(carried)
    }

    fn reaches(&self, commit: &str, ancestor: &str) -> Result<bool, Failure> {
        let mut todo = vec![commit];
        let mut seen = HashSet::new();
        while let Some(id) = todo.pop() {
            if id == ancestor {
                return Ok(true);
            }
            if seen.insert(id)
                && let Some(parents) = self.parents.get(id)
            {
                todo.extend(parents.iter().map(String::as_str));
            }
        }
        self.check_ancestor(ancestor, commit)
    }

    fn select(
        &self,
        own: &HashSet<&str>,
        end: &str,
        commit: &str,
        rows: &[&Candidate],
        carried: &mut Vec<i64>,
    ) -> Result<(), Failure> {
        if rows.len() > 1
            && rows
                .iter()
                .any(|row| row.paths.iter().any(|path| path.starts_with(':')))
        {
            for row in rows {
                self.select(own, end, commit, &[*row], carried)?;
            }
            return Ok(());
        }
        let excluded = format!("^{commit}");
        let mut args = vec!["rev-list", "--full-history", end, &excluded, "--"];
        args.extend(
            rows.iter()
                .flat_map(|row| row.paths.iter().map(String::as_str))
                .collect::<BTreeSet<_>>(),
        );
        let changes = self.git(&args)?;
        if String::from_utf8_lossy(&changes)
            .lines()
            .all(|id| own.contains(id))
        {
            carried.extend(rows.iter().map(|row| row.id));
        } else if rows.len() > 1 {
            // A foreign edit to one path must not exclude the other judgments.
            let (left, right) = rows.split_at(rows.len() / 2);
            self.select(own, end, commit, left, carried)?;
            self.select(own, end, commit, right, carried)?;
        }
        Ok(())
    }
}
