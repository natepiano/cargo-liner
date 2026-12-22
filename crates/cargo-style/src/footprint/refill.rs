//! Read footprint inputs and publish proofs on the caller's ledger connection.

use std::collections::BTreeSet;
use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::cells;
use super::cells::Publication;
use super::paths::FootprintPaths;
use super::store::WriteError;

#[derive(Deserialize)]
struct FindingSources {
    finding:       String,
    ticket:        String,
    rule_blob:     String,
    build_tickets: Vec<String>,
    rule:          String,
    built:         bool,
}

fn edges(request: &str) -> Result<Value, WriteError> {
    let (sources, searches): (Vec<FindingSources>, BTreeSet<[String; 2]>) =
        serde_json::from_str(request)?;
    let mut rows = Vec::new();
    for source in sources {
        rows.push(("held_findings", source.finding, ""));
        rows.push(("tickets", source.ticket, ""));
        rows.push(("rule_texts", source.rule_blob, ""));
        for ticket in source.build_tickets {
            rows.push(("tickets", ticket, ""));
        }
        if !source.built {
            let base = source
                .rule
                .strip_suffix("#uncovered")
                .unwrap_or(&source.rule)
                .to_owned();
            rows.push(("judgment_rule", source.rule, ""));
            rows.push(("judgment_rule", base, ""));
            rows.push(("built_membership", "built".to_owned(), ""));
        }
    }
    let mut seen = HashSet::new();
    rows.retain(|row| seen.insert(row.clone()));
    let mut result = json!(rows);
    if let Value::Array(items) = &mut result {
        for [group, commit] in searches {
            items.push(json!(["search_domain", group, commit]));
        }
    }
    Ok(result)
}

#[derive(Deserialize)]
struct Declaration {
    keyword: String,
    name:    String,
    owner:   Value,
}

fn candidates(request: &str) -> Result<Value, WriteError> {
    let (target, old, items): (Declaration, Declaration, Vec<Declaration>) =
        serde_json::from_str(request)?;
    let mut rows = Vec::new();
    for (index, item) in items.iter().enumerate() {
        if item.keyword != target.keyword || item.name == old.name {
            continue;
        }
        if item.owner == target.owner {
            rows.push((index, if target.owner == old.owner { "type" } else { "trait" }));
        } else if item.owner == old.owner {
            rows.push((index, "wrong"));
        }
    }
    Ok(json!(rows))
}

fn outside_result(request: &str) -> Result<Value, WriteError> {
    let (paths, checks): (Vec<String>, Vec<Vec<String>>) = serde_json::from_str(request)?;
    let mut failures = Vec::new();
    if paths.iter().collect::<HashSet<_>>().len() > 1 {
        failures.push("several passing files".to_owned());
    } else if paths.len() > 1 {
        failures.push("ambiguous destination items".to_owned());
    } else if paths.is_empty() {
        failures.push("zero passing files".to_owned());
        for check in checks.into_iter().flatten() {
            if !failures.contains(&check) {
                failures.push(check);
            }
        }
    }
    Ok(json!(failures))
}

#[derive(Deserialize)]
struct Competition {
    filed:       bool,
    present:     bool,
    home:        String,
    module:      String,
    membership:  String,
    declaration: Declaration,
    targets:     Vec<(Declaration, Vec<String>)>,
    renames:     Vec<(String, String, String, Value)>,
    proven:      bool,
    reasons:     Vec<String>,
}

fn outside_outcome(request: &str) -> Result<Value, WriteError> {
    let [plan]: [Competition; 1] = serde_json::from_str(request)?;
    let keep = plan.filed && plan.present;
    let mut approvals = Vec::new();
    if keep {
        let old = &plan.declaration;
        for (index, (home, before, after, scope)) in plan.renames.iter().enumerate() {
            if home == &plan.home && before == &old.name
                && (scope.get("module").is_some() || scope.get("type_name").is_some())
            {
                let competes = plan.targets.iter().any(|(target, failures)| {
                    target.keyword == old.keyword && target.owner == old.owner && target.name == *after
                        && !failures.iter().any(|failure| failure == "declaration not gained")
                });
                approvals.push((index, competes));
            }
        }
        if plan.proven {
            for (index, (home, before, after, scope)) in plan.renames.iter().enumerate() {
                if home == &plan.home {
                    continue;
                }
                let qualified = if let Some(module) = scope.get("module") {
                    module == &plan.module
                } else if let Some(name) = scope.get("type_name") {
                    old.owner.get("name").is_some_and(|owner| owner == name || name == &plan.membership)
                } else {
                    true
                };
                let competes = qualified && before == &old.name
                    && plan.targets.first().is_some_and(|(target, _)| after == &target.name);
                approvals.push((index, competes));
            }
        }
    }
    let outcome = if plan.proven {
        "moved"
    } else if !plan.reasons.iter().any(|reason| reason == "old name still declared in crate") {
        "unresolved"
    } else if keep {
        "gone"
    } else {
        "removed"
    };
    Ok(json!([outcome, approvals]))
}

fn original_scope(request: &str) -> Result<Value, WriteError> {
    let (rule, file, inactive, local, rows): (String, String, bool, bool, Vec<[String; 3]>) =
        serde_json::from_str(request)?;
    let contextual = matches!(
        rule.as_str(),
        "global:rust/no-duplicate-implementations.md"
            | "global:rust/one-mechanism-per-behavior.md"
            | "global:rust/crate-apis-expose-behavior.md"
            | "global:rust/behavior-lives-in-its-most-cohesive-crate.md"
    );
    let mut longest = 0;
    let mut result = json!(["missing", 0, "file", !inactive && local && !contextual]);
    for (index, [path, declared, input]) in rows.iter().enumerate() {
        let prefix = path.trim_end_matches('/');
        if path != "." && path != &file && !file.strip_prefix(prefix).is_some_and(|s| s.starts_with('/')) {
            continue;
        }
        let length = path.chars().count();
        if length <= longest {
            continue;
        }
        longest = length;
        let scope = if declared == "file" { "file" } else { input.as_str() };
        let whole = contextual || matches!(input.as_str(), "crate" | "manifest");
        let mode = if whole { "whole" } else if local { "line" } else { "context" };
        result = json!([mode, index, scope, false]);
    }
    Ok(result)
}

fn declaration_unread(db: &Connection, request: &str) -> Result<Value, WriteError> {
    let [state, path, ticket]: [String; 3] = serde_json::from_str(request)?;
    let file = path.rsplit('/').next().unwrap_or_default();
    if !file.ends_with(".rs") || file == ".rs" {
        return Ok(json!(true));
    }
    match state.as_str() {
        "Filed" => Ok(json!(false)),
        "Unfiled" => {
            let active = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tickets WHERE id=? AND state IN ('assigned','checkpointed'))",
                [ticket],
                |row| row.get::<_, bool>(0),
            )?;
            Ok(json!(active))
        },
        _ => Ok(json!(true)),
    }
}

fn site_line(request: &str) -> Result<Value, WriteError> {
    let ([before, after], number, count, line, text, kind): ([String; 2], i64, i64, String, String, String) =
        serde_json::from_str(request)?;
    Ok(json!(if !after.is_empty() && before == after {
        "unchanged"
    } else if !(1..=count).contains(&number) {
        "old source coordinate unreadable"
    } else if line.is_empty() || line != text {
        "finding text is not its old source line"
    } else if kind == "type" {
        "subject"
    } else {
        "map"
    }))
}

fn evidence(request: &str) -> Result<Value, WriteError> {
    let (outcome, summary, history): (String, bool, bool) = serde_json::from_str(request)?;
    Ok(json!(match outcome.as_str() {
        "DeclarationNotRead" | "DeclarationInPlace" if summary => "publish",
        "FindingSite" => "site",
        "DeclarationMoved" => "moved",
        "DeclarationRemoved" => "no source site after proved declaration removal",
        "DeclarationNotRead" if !history => "filing",
        "DeclarationNotRead" | "DeclarationInPlace" => "proof",
        _ => "existing declaration proof refused this transition",
    }))
}

fn word(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|character| character == '_' || character.is_alphanumeric())
}

fn inventory(patterns: &[String]) -> &'static str {
    match patterns {
        [rust] if rust == "*.rs" => "rust",
        [rust, markdown] if rust == "*.rs" && markdown == "*.md" => "rust_and_markdown",
        _ => "custom",
    }
}

fn search_plan(request: &str) -> Result<Value, WriteError> {
    let (name, patterns, maintain, cached, reader): (String, Vec<String>, bool, bool, bool) =
        serde_json::from_str(request)?;
    let indexed = inventory(&patterns) != "custom" && word(&name);
    let action = if cached {
        "cached"
    } else if maintain && indexed && !reader {
        "refill"
    } else if indexed && (maintain || name.is_ascii()) {
        "reader"
    } else {
        "grep"
    };
    Ok(json!([action, maintain]))
}

fn domain_paths(request: &str) -> Result<Value, WriteError> {
    let (files, entries): (String, Vec<(String, String, bool)>) = serde_json::from_str(request)?;
    let mut selected = BTreeSet::new();
    for (path, mode, custom_match) in entries {
        if !matches!(mode.as_str(), "100644" | "100755") {
            continue;
        }
        let include = match files.as_str() {
            "rust" => path.ends_with(".rs"),
            "rust_and_markdown" => path.ends_with(".rs") || path.ends_with(".md"),
            _ => custom_match,
        };
        if include {
            selected.insert(path);
        }
    }
    Ok(json!(selected))
}

pub(super) fn read(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-search-plan" => search_plan(request),
        "decide-search-references" => {
            let [names]: [Vec<(String, bool)>; 1] = serde_json::from_str(request)?;
            let missing = names.into_iter().filter_map(|(name, cached)| {
                (!cached && name.is_ascii() && word(&name)).then_some(name)
            });
            Ok(json!(missing.collect::<BTreeSet<_>>()))
        },
        "decide-search-domain" => {
            let (patterns, locked, publishing, maintain, follow): (Vec<String>, bool, bool, bool, bool) =
                serde_json::from_str(request)?;
            let files = inventory(&patterns);
            let snapshot = !locked && !publishing && !maintain && !follow && files != "custom";
            Ok(json!([files, snapshot]))
        },
        "decide-search-paths" => domain_paths(request),
        "decide-search-matches" => {
            let (paths, missing): (BTreeSet<String>, BTreeSet<String>) = serde_json::from_str(request)?;
            if paths.is_empty() && let Some(blob) = missing.first() {
                return Ok(json!([blob, paths]));
            }
            Ok(json!(["", paths]))
        },
        "decide-search-declarations" => {
            let (expected, items): (Value, Vec<Value>) = serde_json::from_str(request)?;
            let matches = items.iter().enumerate().filter_map(|(index, item)| {
                (item == &expected).then_some(index)
            });
            Ok(json!(matches.collect::<Vec<_>>()))
        },
        "decide-search-traits" => {
            let ([left, right], [first, second]): ([Vec<String>; 2], [Vec<String>; 2]) =
                serde_json::from_str(request)?;
            Ok(json!(if left.is_empty() || right.is_empty() {
                "uncertain"
            } else if first != second || left.last() != right.last() {
                "different"
            } else if left == right {
                "same"
            } else {
                "modules"
            }))
        },
        "decide-search-modules" => {
            let [(left, count), (right, other)]: [(String, i64); 2] = serde_json::from_str(request)?;
            Ok(json!(if count < 0 || other < 0 {
                "uncertain"
            } else if left != right {
                "different"
            } else if count == 1 && other == 1 {
                "same"
            } else {
                "uncertain"
            }))
        },
        "decide-search-owner" => {
            let (name, items): (String, Vec<[String; 2]>) = serde_json::from_str(request)?;
            let mut owners = items.iter().enumerate().filter_map(|(index, [keyword, item])| {
                (name == *item && matches!(keyword.as_str(), "struct" | "enum" | "union" | "trait"))
                    .then_some(index)
            });
            let first = owners.next();
            Ok(json!(first.filter(|_| owners.next().is_none())))
        },
        "decide-search-candidates" => candidates(request),
        "decide-search-outside" => outside_result(request),
        "decide-search-membership" => {
            let [left, right]: [String; 2] = serde_json::from_str(request)?;
            Ok(json!(if left == "unknown" || right == "unknown" {
                "uncertain"
            } else if left != right {
                "different"
            } else if left == "none" {
                "same"
            } else {
                "imports"
            }))
        },
        "decide-search-binding" => {
            let (owners, original, bindings): (usize, Value, Vec<Value>) = serde_json::from_str(request)?;
            Ok(json!(owners == 1 && bindings == [original]))
        },
        "decide-search-scope" => original_scope(request),
        "decide-search-unread" => declaration_unread(db, request),
        "decide-search-line" => site_line(request),
        "decide-search-evidence" => evidence(request),
        "decide-search-reader" => {
            let (operation, locked, publishing, reader, maintain, depth):
                (String, bool, bool, bool, bool, usize) = serde_json::from_str(request)?;
            let enabled = match operation.as_str() {
                "sites" => reader,
                "outside" => !maintain,
                _ => reader || !maintain || depth != 0,
            };
            Ok(json!(!locked && !publishing && enabled))
        },
        "decide-search-open" => {
            let (state, path, inactive, holding): (String, String, bool, bool) = serde_json::from_str(request)?;
            Ok(json!(if !matches!(state.as_str(), "Filed" | "Unfiled") || !path.ends_with(".rs") {
                "not an open Rust finding"
            } else if inactive && !holding {
                "judgment belongs to an inactive rule generation"
            } else {
                ""
            }))
        },
        "decide-search-family" => {
            let (family, modes): (String, Vec<String>) = serde_json::from_str(request)?;
            if modes.iter().any(|mode| !matches!(mode.as_str(), "100644" | "100755")) {
                return Ok(json!("not a regular source file"));
            }
            Ok(json!(match family.as_str() {
                "names" | "values" => "line",
                "types" | "modules" => "item",
                _ => "pinned rule family unreadable",
            }))
        },
        "decide-search-context" => {
            let (mode, path, mut old, mut new): (String, String, Value, Value) = serde_json::from_str(request)?;
            if mode == "context" {
                for inputs in [&mut old, &mut new] {
                    if let Value::Object(map) = inputs {
                        map.remove(&path);
                    }
                }
            }
            Ok(json!(old == new))
        },
        "decide-search-mapped" => {
            let (line, mapped, owner, local, item): (String, String, bool, bool, bool) =
                serde_json::from_str(request)?;
            Ok(json!(if !owner || line != mapped {
                "unchanged source site not proved"
            } else if local || item {
                "unchanged"
            } else {
                "enclosing item, owner, imports or original inputs changed"
            }))
        },
        "decide-search-gained" => {
            let (filed, home, gains): (bool, String, Vec<(String, usize)>) = serde_json::from_str(request)?;
            Ok(json!(match gains.as_slice() {
                [] => "rename",
                [(destination, 1)] if filed && destination != &home => "crate",
                [(_, 1)] => "moved",
                _ => "several",
            }))
        },
        "decide-search-build" => {
            let [state]: [String; 1] = serde_json::from_str(request)?;
            Ok(json!(!matches!(state.as_str(), "merged" | "dropped")))
        },
        "decide-search-outcome" => outside_outcome(request),
        "decide-search-destinations" => {
            let (source, include, names): (String, bool, Vec<(String, bool, bool)>) = serde_json::from_str(request)?;
            let paths = names.into_iter().filter_map(|(name, rust, changed)| {
                let eligible = if name == source { include } else { rust && changed };
                eligible.then_some(name)
            });
            Ok(json!(paths.collect::<Vec<_>>()))
        },
        "decide-search-after-build" => {
            let (filed, present, rust, kind, declaration, invalid, missing):
                (bool, bool, bool, String, [String; 2], Vec<[String; 2]>, bool) = serde_json::from_str(request)?;
            let keep = filed && present;
            let blocked = matches!(kind.as_str(), "RenamedByBuilds" | "RefusedBuiltRename")
                || invalid.contains(&declaration);
            Ok(json!(if keep && (!rust || blocked) {
                "gone"
            } else if blocked {
                "removed"
            } else if missing {
                "missing"
            } else {
                "outside"
            }))
        },
        "decide-search-source" => {
            let (kind, paths): (String, Vec<(String, bool)>) = serde_json::from_str(request)?;
            Ok(json!(paths.into_iter().find_map(|(path, present)| {
                (kind == "rename" && !present).then_some(path)
            })))
        },
        "decide-search-ancestry" => {
            let [original, current, active, retained]: [bool; 4] = serde_json::from_str(request)?;
            Ok(json!(original && current && active && retained))
        },
        "decide-search-roots" => {
            let [paths]: [Vec<String>; 1] = serde_json::from_str(request)?;
            let mut roots = BTreeSet::new();
            for path in paths {
                if path.ends_with(".rs") {
                    roots.insert(".".to_owned());
                    for (index, _) in path.match_indices('/') {
                        roots.insert(path[..index].to_owned());
                    }
                }
            }
            Ok(json!(roots))
        },
        "decide-search-filed" => {
            let (filed, kind, old, new, declaration): (bool, String, String, String, String) =
                serde_json::from_str(request)?;
            let mut bytes = new.strip_prefix("r#").unwrap_or(&new).bytes();
            let identifier = bytes.next().is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
                && bytes.all(|next| next.is_ascii_alphanumeric() || next == b'_');
            Ok(json!(filed && kind == "rename" && old == declaration && old != new && identifier))
        },
        "decide-search-body" => {
            let (count, old, new): (usize, Vec<String>, Vec<String>) = serde_json::from_str(request)?;
            let mut lengths = vec![0usize; new.len() + 1];
            for line in old {
                let mut previous = 0;
                for (index, other) in new.iter().enumerate() {
                    let saved = lengths[index + 1];
                    lengths[index + 1] = if &line == other {
                        previous + 1
                    } else {
                        lengths[index].max(saved)
                    };
                    previous = saved;
                }
            }
            let unchanged = lengths[new.len()];
            let failure = if count == 0 || new.is_empty() {
                "body unreadable or empty"
            } else if unchanged * 2 < count {
                "body check failed"
            } else {
                ""
            };
            Ok(json!([unchanged, failure]))
        },
        "decide-search-chain" => {
            let (names, proposals): (Vec<String>, BTreeSet<String>) = serde_json::from_str(request)?;
            Ok(json!(proposals.first().filter(|name| proposals.len() == 1 && !names.contains(name))))
        },
        "decide-search-qualifier" => {
            let [scope, module, home]: [String; 3] = serde_json::from_str(request)?;
            Ok(json!(scope == "UnqualifiedName" || (scope == "ModuleQualified" && module == home)))
        },
        "decide-search-maintain" => {
            let (enabled, locked, depth): (bool, bool, usize) = serde_json::from_str(request)?;
            Ok(json!(enabled && !locked && depth == 0))
        },
        "decide-search-identity" => {
            let ([finding, path, kind, before, after, inputs], locale): ([String; 6], [String; 3]) =
                serde_json::from_str(request)?;
            let mut query = db.prepare(
                "SELECT path FROM finding_needs WHERE finding_id=?1
                UNION SELECT path FROM blocked_finding_needs WHERE finding_id=?1 ORDER BY path",
            )?;
            let paths = query.query_map([finding], |row| row.get::<_, String>(0))?;
            let needs = paths.collect::<Result<Vec<_>, _>>()?;
            Ok(json!([path, kind, before, after, needs, inputs, locale]))
        },
        "lookup-footprint-dependencies" => {
            let [objects]: [Vec<(String, bool)>; 1] = serde_json::from_str(request)?;
            if objects.iter().any(|(_, available)| !available) {
                return Ok(Value::Null);
            }
            Ok(json!(objects.into_iter().map(|(id, _)| id).collect::<BTreeSet<_>>()))
        },
        "lookup-footprint-valid" => {
            let (available, approvals): (bool, Vec<[bool; 2]>) = serde_json::from_str(request)?;
            Ok(json!(available && approvals.iter().all(|[old, new]| old == new)))
        },
        "lookup-footprint-edges" => edges(request),
        "lookup-footprint-paths" => {
            let (finding, computed): (String, Vec<String>) = serde_json::from_str(request)?;
            let mut files = FootprintPaths::default();
            for path in computed {
                files.add(&path);
            }
            let mut query = db.prepare(
                "SELECT path FROM finding_needs WHERE finding_id=?1
                UNION SELECT path FROM blocked_finding_needs WHERE finding_id=?1 ORDER BY path",
            )?;
            for path in query.query_map([finding], |row| row.get::<_, String>(0))? {
                files.add(&path?);
            }
            Ok(json!(files.paths))
        },
        "lookup-footprint-objects" => {
            let [catalog]: [String; 1] = serde_json::from_str(request)?;
            let mut query = db.prepare(
                "SELECT DISTINCT objects.value FROM refill_findings f,json_each(f.objects) objects
                WHERE f.catalog=? AND f.view LIKE 'footprint:%'",
            )?;
            let objects = query.query_map([catalog], |row| row.get::<_, String>(0))?;
            Ok(json!(objects.collect::<Result<Vec<_>, _>>()?))
        },
        "lookup-footprint" | "lookup-footprint-follow-outcome" => {
            let key: [String; 2] = serde_json::from_str(request)?;
            // The stored proofs use the original Python type names.
            let projection = if action == "lookup-footprint-follow-outcome" {
                "CASE json_extract(r.result,'$.tuple[0].type')
                 WHEN 'scripts.style.style_ledger.DeclarationInPlace' THEN 'in_place'
                 WHEN 'scripts.style.style_ledger.DeclarationNotRead' THEN 'not_read'
                 ELSE json_extract(r.result,'$.tuple[0]') END"
            } else {
                "r.result"
            };
            let proof = db
                .query_row(
                    &format!("SELECT {projection},f.objects,f.approvals FROM refill_findings f
                JOIN refill_finding_results r ON r.digest=f.result
                WHERE f.consumer_key=? AND f.input_identity=? AND f.dirty_version=0"),
                    key,
                    |row| Ok([row.get::<_, String>(0)?, row.get(1)?, row.get(2)?]),
                )
                .optional()?;
            Ok(json!(proof))
        },
        _ => Err(WriteError::Refused("unknown footprint lookup".into())),
    }
}

pub(super) fn save(db: &Connection, request: &str) -> Result<(), WriteError> {
    let (mut publication, encoded): (Publication, String) = serde_json::from_str(request)?;
    if cells::versions(db)? != publication.versions {
        return Ok(());
    }
    let field = |name: &str| {
        publication
            .values
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| WriteError::Refused(format!("missing footprint {name}")))
    };
    let key = field("consumer_key")?;
    let digest = field("result")?;
    let finding = field("finding_id")?;
    publication.edges.insert(
        0,
        ["finding_needs_membership".into(), finding, String::new()],
    );
    let previous = db
        .query_row(
            "SELECT result FROM refill_findings WHERE consumer_key=?",
            [key],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    db.execute(
        "INSERT OR IGNORE INTO refill_finding_results VALUES (?,?)",
        [&digest, &encoded],
    )?;
    cells::replace(db, "refill_findings", publication)?;
    if let Some(old) = previous.filter(|old| *old != digest) {
        db.execute(
            "DELETE FROM refill_finding_results WHERE digest=?1
            AND NOT EXISTS (SELECT 1 FROM refill_findings WHERE result=?1)",
            [old],
        )?;
    }
    Ok(())
}
