//! Parent links read from commit objects without a revision-walk child.

use std::collections::HashMap;
use std::path::Path;

use gix::ObjectId;

use super::constants::GIT_REV_LIST_COMMAND;
use super::error::GitError;
use super::error::GitOutputSource;
use super::object::CommitObjectResolution;
use super::read;
use super::read::CommitRepositoryReader;
use super::read::GitReadRequirement;
use super::read::RepositoryRead;
use crate::ids::GitObjectId;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// Each commit's parents, for every commit reachable from the walked tips.
pub(super) type ParentLinks = HashMap<GitObjectId, Vec<GitObjectId>>;

/// A resolved tip and all of its reachable parent links.
pub(super) struct CommitHistory {
    pub(super) target:  GitObjectId,
    pub(super) parents: ParentLinks,
}

/// Exact objects and ordinary refs use the same compatibility boundary as other reads.
pub(super) fn read(
    root: &Path,
    expression: &str,
) -> Result<RepositoryRead<CommitHistory>, GitError> {
    #[cfg(test)]
    test_work::record(Work::HistoryRead);
    let reader = CommitRepositoryReader::new(root);
    let target = match reader.commit(expression)? {
        RepositoryRead::InProcess(CommitObjectResolution::Resolved(target)) => target,
        RepositoryRead::InProcess(_) => {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::RevisionExpression,
            ));
        },
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    Ok(
        match walk_parents(&reader, vec![object_id(root, &target)?])? {
            RepositoryRead::InProcess(parents) => {
                RepositoryRead::InProcess(CommitHistory { target, parents })
            },
            RepositoryRead::GitRequired(reason) => RepositoryRead::GitRequired(reason),
        },
    )
}

/// Read the parent links reachable from exact commit tips. A missing tip is skipped, as
/// `rev-list --ignore-missing` skips it.
pub(super) fn read_tips(
    root: &Path,
    tips: &[&GitObjectId],
) -> Result<RepositoryRead<ParentLinks>, GitError> {
    #[cfg(test)]
    test_work::record(Work::HistoryRead);
    let reader = CommitRepositoryReader::new(root);
    let mut object_ids = Vec::with_capacity(tips.len());
    for tip in tips {
        match reader.commit(&tip.to_string())? {
            RepositoryRead::InProcess(CommitObjectResolution::Resolved(commit)) => {
                object_ids.push(object_id(root, &commit)?);
            },
            RepositoryRead::InProcess(CommitObjectResolution::Missing) => {},
            // Git reports a tip that names no commit; keep its error.
            RepositoryRead::InProcess(
                CommitObjectResolution::Ambiguous | CommitObjectResolution::WrongType { .. },
            ) => {
                return Ok(RepositoryRead::GitRequired(
                    GitReadRequirement::RevisionExpression,
                ));
            },
            RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
        }
    }
    walk_parents(&reader, object_ids)
}

fn object_id(root: &Path, commit: &GitObjectId) -> Result<ObjectId, GitError> {
    ObjectId::from_hex(commit.to_string().as_bytes())
        .map_err(|error| read::failure(root, "read history object id", error))
}

fn walk_parents(
    reader: &CommitRepositoryReader<'_>,
    object_ids: Vec<ObjectId>,
) -> Result<RepositoryRead<ParentLinks>, GitError> {
    let repository = match reader.repository()? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(*reason)),
    };
    if repository
        .is_shallow()
        .map_err(|error| read::failure(repository.git_dir(), "read shallow boundary", error))?
        || repository.common_dir().join("info/grafts").exists()
    {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::HistoryOverrides,
        ));
    }
    let walk = repository
        .rev_walk(object_ids)
        .all()
        .map_err(|error| read::failure(repository.git_dir(), "prepare history walk", error))?;
    let mut parents = HashMap::new();
    let source = GitOutputSource::InProcess(GIT_REV_LIST_COMMAND, repository.git_dir());
    for commit in walk {
        let commit = commit
            .map_err(|error| read::failure(repository.git_dir(), "read history parents", error))?;
        #[cfg(test)]
        if commit.generation.is_none() {
            test_work::record(Work::HistoryObjectDecode);
        }
        let id = source.object_id(&commit.id.to_string())?;
        let links = commit
            .parent_ids
            .iter()
            .map(|id| source.object_id(&id.to_string()))
            .collect::<Result<Vec<GitObjectId>, _>>()?;
        parents.insert(id, links);
    }
    Ok(RepositoryRead::InProcess(parents))
}

#[cfg(test)]
mod tests {
    use super::ParentLinks;
    use super::read;
    use super::read_tips;
    use crate::git::command;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::read::GitReadRequirement;
    use crate::git::read::RepositoryRead;
    use crate::ids::GitObjectId;

    #[test]
    fn history_walk_uses_existing_commit_graph_parent_links() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("second", "second commit\n")?;
        fixture.commit("second")?;
        fixture.git(&["commit-graph", "write", "--reachable"])?;
        let work = crate::test_work::WorkCounter::start();
        let RepositoryRead::InProcess(history) = read(fixture.root(), "HEAD")? else {
            return Err("ordinary commit history should use the in-process walk".into());
        };
        let counts = work.finish();
        assert!(history.parents.len() >= 2);
        assert_eq!(
            counts.history_object_decodes, 0,
            "a stored commit graph already contains every parent link"
        );
        assert_git_history(&fixture)?;
        Ok(())
    }

    #[test]
    fn object_history_preserves_merge_parent_order_and_replacement_links() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["checkout", "-b", "side"])?;
        fixture.write("side", "side\n")?;
        let side = fixture.commit("side")?;
        fixture.git(&["checkout", "main"])?;
        fixture.write("main", "main\n")?;
        fixture.commit("main")?;
        fixture.git(&["merge", "--no-ff", "--quiet", "-m", "merge", "side"])?;
        assert_git_history(&fixture)?;
        // Replacement objects alter ancestry without changing the ref's object ID.
        fixture.git(&["replace", "--graft", "HEAD", &side.to_string()])?;
        assert!(matches!(
            read(fixture.root(), "HEAD")?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        Ok(())
    }

    fn assert_git_history(fixture: &PatchEquivalenceFixture) -> FixtureResult {
        let RepositoryRead::InProcess(history) = read(fixture.root(), "HEAD")? else {
            return Err("ordinary commit history should need no Git child".into());
        };
        let output = command::git_output(fixture.root(), ["rev-list", "--parents", "HEAD"])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            history.parents,
            parent_links(&String::from_utf8(output.stdout)?)?
        );
        Ok(())
    }

    /// Parse `rev-list --parents` output into each commit's parents.
    fn parent_links(text: &str) -> FixtureResult<ParentLinks> {
        let mut links = ParentLinks::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let id = fields.next().ok_or("missing history object")?.parse()?;
            let parents = fields.map(str::parse).collect::<Result<Vec<_>, _>>()?;
            links.insert(id, parents);
        }
        Ok(links)
    }

    #[test]
    fn object_history_delegates_shallow_boundaries_and_legacy_grafts() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("later", "later\n")?;
        let later = fixture.commit("later")?;
        std::fs::write(fixture.root().join(".git/shallow"), format!("{later}\n"))?;
        assert!(matches!(
            read(fixture.root(), "HEAD")?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        std::fs::remove_file(fixture.root().join(".git/shallow"))?;
        std::fs::write(
            fixture.root().join(".git/info/grafts"),
            format!("{later}\n"),
        )?;
        assert!(matches!(
            read(fixture.root(), "HEAD")?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        Ok(())
    }

    #[test]
    fn tip_history_matches_git_and_skips_a_missing_tip() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.git(&["checkout", "--quiet", "-b", "side"])?;
        fixture.write("side", "side\n")?;
        let side = fixture.commit("side")?;
        fixture.git(&["checkout", "--quiet", "main"])?;
        fixture.write("main", "main\n")?;
        let main = fixture.commit("main")?;
        let missing = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let RepositoryRead::InProcess(parents) =
            read_tips(fixture.root(), &[&side, &missing, &main])?
        else {
            return Err("exact commit tips should use the in-process walk".into());
        };
        let arguments = ["rev-list", "--ignore-missing", "--parents", "--stdin"].map(String::from);
        let output = command::git_output_dynamic_with_input(
            fixture.root(),
            &arguments,
            format!("{side}\n{missing}\n{main}\n").as_bytes(),
        )?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(parents, parent_links(&String::from_utf8(output.stdout)?)?);
        assert!(parents.contains_key(&base));

        std::fs::write(fixture.root().join(".git/info/grafts"), format!("{main}\n"))?;
        assert!(matches!(
            read_tips(fixture.root(), &[&main])?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        Ok(())
    }
}
