//! Decide which findings leave a ticket before the writer takes its lock.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde_json::Value;
use serde_json::json;

use super::edits;
use super::yield_couplings;
use super::yield_path;
use super::yield_path::ProposalYield;
use super::yield_path::Ticket;
use super::yield_path::ticket;
use crate::finding_source;
use crate::finding_source::FindingSource;
use crate::footprint::FootprintBase;
use crate::footprint::FootprintReader;
use crate::ledger_read;
use crate::ledger_read::FindingEdit;
use crate::rename_classifiers::FindingChange;
use crate::rename_classifiers::RenameClassifiers;
use crate::tokenizer;
use crate::tokenizer::TokenKind;

pub(super) fn check_couplings(
    db: &Connection,
    source: &mut FindingSource<'_>,
    id: &str,
    proposal: ProposalYield,
) -> Result<Value, Box<dyn Error>> {
    let freed = yield_couplings::findings(db, &proposal.freed)?;
    let kept = yield_couplings::findings(db, &proposal.kept)?;
    let reasons = yield_couplings::reasons(source, &proposal.commit, &freed, &kept)?;
    let path = &proposal.path;
    if !reasons.is_empty() {
        return Err(format!("{id}: a kept finding can need a finding at {path}, so the ticket cannot yield it; drop the ticket instead: {}",reasons.join(" | ")).into());
    }
    let mut reply = serde_json::to_value(proposal)?;
    reply["status"] = json!("ready");
    Ok(reply)
}

pub(super) fn findings(
    db: &Connection,
    repo: &Path,
    id: &str,
    identities: &[String],
) -> Result<Value, Box<dyn Error>> {
    if identities.is_empty() {
        return Err(format!("{id}: name at least one finding to yield").into());
    }
    let ticket = ticket(db, id)?;
    let mut query = db.prepare("SELECT finding_id FROM ticket_finding_yields WHERE ticket=?")?;
    let mut recorded = query
        .query_map([id], |row| row.get::<_, String>(0))?
        .collect::<Result<HashSet<_>, _>>()?;
    let named = identities
        .iter()
        .filter(|name| recorded.insert((*name).clone()))
        .cloned()
        .collect::<Vec<_>>();
    if named.is_empty() {
        return Ok(json!({"status":"matching","freed":[],"kept":ticket.ids}));
    }
    if ticket.state != "assigned" || ticket.kind != "proposal" {
        return Err(format!("{id}: yielding findings requires an assigned proposal ticket").into());
    }
    let members = ticket.ids.iter().collect::<HashSet<_>>();
    for identity in &named {
        if !members.contains(identity) {
            return Err(format!("{identity}: finding does not belong to ticket {id}").into());
        }
    }
    let tip = yield_path::synced(db)?;
    let tree = format!("{tip}^{{tree}}");
    let status = finding_source::git(repo, "cat-file", &["-e", &tree])?.status;
    if !status.success() {
        return Err(format!(
            "git cat-file failed (exit {}) ('-e', '{tree}')",
            status.code().unwrap_or(-1)
        )
        .into());
    }
    let paths = edit_paths(db, repo, &ticket, &tip)?;
    let released = edits::closure(ticket.ids.iter().map(String::as_str), named.clone(), &paths)?;
    if released.len() == ticket.ids.len() {
        return Err(format!(
            "{id}: the yield frees every finding; drop the ticket with style_ledger.py ticket drop"
        )
        .into());
    }
    let ids = released
        .iter()
        .map(|(identity, _)| identity)
        .collect::<HashSet<_>>();
    let kept = ticket
        .ids
        .iter()
        .filter(|identity| !ids.contains(identity))
        .collect::<Vec<_>>();
    let freed = released
        .iter()
        .map(|(identity, reason)| json!({"finding_id":identity,"reason":reason}))
        .collect::<Vec<_>>();
    Ok(
        json!({"status":"ready","revision":ticket.revision,"tip":tip,"base":ticket.base,"named":named,"paths":paths,"freed":freed,"kept":kept}),
    )
}

fn edit_paths(
    db: &Connection,
    repo: &Path,
    ticket: &Ticket,
    tip: &str,
) -> Result<BTreeMap<String, Vec<String>>, Box<dyn Error>> {
    let mut query =
        db.prepare("SELECT path,kind,before,after FROM held_findings WHERE finding_id=?")?;
    let mut edits = Vec::new();
    for identity in &ticket.ids {
        let row = query
            .query_row([identity], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    FindingEdit {
                        kind:   row.get::<_, String>(1)?.into(),
                        before: row.get(2)?,
                        after:  row.get(3)?,
                    },
                ))
            })
            .optional()?
            .ok_or_else(|| format!("unknown held finding {identity}"))?;
        edits.push(row);
    }
    let base = if ticket.base.is_empty() {
        FootprintBase::SyncedOnly
    } else {
        FootprintBase::WithBase(ticket.base.clone())
    };
    let mut source = FindingSource::open(repo)?;
    let mut reader = FootprintReader::new(repo, tip.to_owned(), base)?;
    reader.prepare_edits(
        edits.iter().map(|(path, edit)| (path.as_str(), edit)),
        &mut source,
    )?;
    let mut paths = BTreeMap::new();
    let mut direct = HashSet::new();
    let mut seen = HashSet::new();
    let mut shared = HashSet::new();
    let classifiers = RenameClassifiers::new()?;
    for (identity, (path, edit)) in ticket.ids.iter().zip(edits) {
        let needs = ledger_read::read_needs(db, identity)?;
        let footprint = reader.edit_paths(&path, &edit, &needs, &mut source)?;
        direct.extend(needs);
        direct.extend(footprint.uncertain().iter().cloned());
        match classifiers.classify(&path, &edit)? {
            FindingChange::FileMoves(plan) => {
                for item in plan.moves() {
                    direct.insert(item.old.clone());
                    direct.insert(item.new.clone());
                }
            },
            FindingChange::ModuleOwners => {
                direct.extend(classifiers.split_destinations(&path, &edit)?);
            },
            FindingChange::QualifiedRename { .. } | FindingChange::RecordedPaths => {
                direct.extend(footprint.files().iter().cloned());
            },
        }
        direct.insert(path);
        for file in footprint.files() {
            if matches!(file.rsplit('/').next(), Some("mod.rs" | "lib.rs"))
                && !seen.insert(file.clone())
            {
                shared.insert(file.clone());
            }
        }
        paths.insert(identity.clone(), footprint.files().to_vec());
    }
    // Only the closure uses this map. The reservation still includes each retained owner.
    for owner in shared.difference(&direct) {
        if !ticket.base.is_empty()
            && module_list(&mut source, tip, owner)?
            && (ticket.base == tip
                || module_list(&mut source, &ticket.base, owner).unwrap_or(false))
        {
            for files in paths.values_mut() {
                files.retain(|file| file != owner);
            }
        }
    }
    Ok(paths)
}

/// Accept only a nonempty sequence of external module declarations.
fn module_list(
    source: &mut FindingSource<'_>,
    commit: &str,
    path: &str,
) -> Result<bool, Box<dyn Error>> {
    let Some(blob) = source.blob(commit, path)?.map(str::to_owned) else {
        return Ok(false);
    };
    let tokens = tokenizer::tokenize(&source.text(&blob)?.chars().collect::<Vec<_>>());
    let mut words = tokens.as_slice();
    while !words.is_empty() {
        if let [visibility, rest @ ..] = words
            && visibility.value == "pub"
        {
            words = rest;
            if let [open, scope, tail @ ..] = words
                && open.value == "("
            {
                words = tail;
                if scope.value == "in" {
                    if let [prefix, rest @ ..] = words
                        && prefix.value == "::"
                    {
                        words = rest;
                    }
                    loop {
                        let [part, separator, rest @ ..] = words else {
                            return Ok(false);
                        };
                        if part.kind != TokenKind::Identifier {
                            return Ok(false);
                        }
                        words = rest;
                        match separator.value.as_str() {
                            ")" => break,
                            "::" => {},
                            _ => return Ok(false),
                        }
                    }
                } else if let [close, rest @ ..] = words
                    && matches!(scope.value.as_str(), "crate" | "self" | "super")
                    && close.value == ")"
                {
                    words = rest;
                } else {
                    return Ok(false);
                }
            }
        }
        let [keyword, name, end, rest @ ..] = words else {
            return Ok(false);
        };
        if keyword.value != "mod" || name.kind != TokenKind::Identifier || end.value != ";" {
            return Ok(false);
        }
        words = rest;
    }
    Ok(!tokens.is_empty())
}
