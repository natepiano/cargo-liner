use std::collections::HashSet;
use std::path::Path;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use tui_pane::PERF_LOG_TARGET;
use tui_pane::TrackedItem;
use tui_pane::TrackedItemActivity;
use tui_pane::TrackedItemTiming;

use super::constants::PR_CHECK_POLL_SECS;
use crate::channel::Sender;
use crate::ci;
use crate::ci::OwnerRepo;
use crate::http::HttpClient;
use crate::http::PullRequestFetch;
use crate::http::RepoMetadataAvailability;
use crate::http::RepoMetadataDescription;
use crate::http::ServiceSignal;
use crate::project::AbsolutePath;
use crate::project::CheckoutInfo;
use crate::project::CommitDate;
use crate::project::Comparison;
use crate::project::CratesIoReleaseState;
use crate::project::EntryRepository;
use crate::project::FirstCommit;
use crate::project::GitRepo;
use crate::project::GitStatus;
use crate::project::GithubRunCount;
use crate::project::LocalGitState;
use crate::project::ProjectPrData;
use crate::project::ProjectPrInfo;
use crate::project::ProjectPrUnavailable;
use crate::project::PullRequestGoneReason;
use crate::project::PullRequestInfo;
use crate::project::PullRequestInfoAccess;
use crate::project::PullRequestObservationTime;
use crate::project::PullRequestState;
use crate::project::PullRequestUnavailableReason;
use crate::project::RepoInfo;
use crate::project::RepositoryProbe;
use crate::project::RootItem;
use crate::scan;
use crate::scan::BackgroundMsg;
use crate::scan::CachedRepoData;
use crate::scan::CiFetchResult;
use crate::scan::RepoCache;
use crate::scan::RepoCacheLookup;
use crate::scan::RepoMetaInfo;
use crate::scan::RepositoryDescription;
use crate::tui::app::App;
use crate::tui::app::tree_mutation::LeafReplacementOutcome;
use crate::tui::panes::DetailCacheState;
use crate::tui::project_list::ProjectPathLookup;
use crate::tui::project_list_state::SyncResolution;
use crate::tui::state;
use crate::tui::state::GitStatusObservation;
use crate::tui::state::GitStatusToastTracking;

impl App {
    pub(in crate::tui::app) fn spawn_repo_fetch_for_git_info(
        &mut self,
        path: &Path,
        repo_url: &str,
    ) {
        let Some(owner_repo) = ci::parse_owner_repo(repo_url) else {
            return;
        };
        // Dedup by `OwnerRepo`: a fetch for this repo is either already
        // running or queued. The `RepoFetchComplete` background message
        // removes the entry, so a later spawn after completion is not
        // blocked.
        if !self
            .net
            .github
            .repo_fetch_in_flight_mut()
            .insert(owner_repo.clone())
        {
            return;
        }
        let sender = self.background.background_sender();
        let client = self.net.http_client();
        let repo_cache = self.net.github.fetch_cache.clone();
        let path: AbsolutePath = AbsolutePath::from(path);
        let repo_url = repo_url.to_string();
        let ci_run_count = self.config.ci_run_count();
        thread::spawn(move || {
            let mut data = match scan::load_cached_repo_data(&repo_cache, &owner_repo) {
                RepoCacheLookup::Hit(data) => data,
                RepoCacheLookup::Miss | RepoCacheLookup::Poisoned => {
                    let _ = sender.send(BackgroundMsg::RepoFetchQueued {
                        repo: owner_repo.clone(),
                    });
                    let (ci_fetch_result, meta, signal) = scan::fetch_ci_runs_cached(
                        &client,
                        &repo_url,
                        owner_repo.owner(),
                        owner_repo.repo(),
                        ci_run_count,
                    );
                    if let Some(signal) = signal {
                        scan::emit_service_signal(&sender, signal);
                    }
                    let (runs, github_total) = match ci_fetch_result {
                        CiFetchResult::Loaded { runs, github_total } => {
                            (runs, GithubRunCount::Known(github_total))
                        },
                        CiFetchResult::CacheOnly(runs) => (runs, GithubRunCount::Unavailable),
                    };
                    let data = CachedRepoData {
                        runs,
                        meta,
                        github_total,
                        pr_data: ProjectPrData::Unfetched,
                    };
                    scan::store_cached_repo_data(&repo_cache, &owner_repo, data.clone());
                    data
                },
            };
            if data.pr_data.needs_fetch() {
                let _ = sender.send(BackgroundMsg::RepoFetchQueued {
                    repo: owner_repo.clone(),
                });
                let stale = match data.pr_data.info() {
                    PullRequestInfoAccess::Available(info) => Some(info.clone()),
                    PullRequestInfoAccess::NoCachedResult => None,
                };
                let _ = sender.send(BackgroundMsg::PullRequests {
                    repo: owner_repo.clone(),
                    data: ProjectPrData::Loading(stale.clone()),
                });
                let (pull_request_fetch, signal) =
                    client.fetch_open_pull_requests(owner_repo.clone());
                if let Some(signal) = signal {
                    scan::emit_service_signal(&sender, signal);
                }
                data.pr_data = match pull_request_fetch {
                    Some(PullRequestFetch::Loaded(project_pr_info)) => {
                        ProjectPrData::Loaded(project_pr_info)
                    },
                    Some(PullRequestFetch::Unavailable(reason)) => {
                        ProjectPrData::Unavailable(ProjectPrUnavailable {
                            reason,
                            stale,
                            fetched_at: PullRequestObservationTime::Unrecorded,
                        })
                    },
                    None => ProjectPrData::Unavailable(ProjectPrUnavailable {
                        reason: PullRequestUnavailableReason::Network,
                        stale,
                        fetched_at: PullRequestObservationTime::Unrecorded,
                    }),
                };
                scan::store_cached_repo_data(&repo_cache, &owner_repo, data.clone());
            }
            let _ = sender.send(BackgroundMsg::CiRuns {
                path:         path.clone(),
                runs:         data.runs,
                github_total: data.github_total,
            });
            let _ = sender.send(BackgroundMsg::PullRequests {
                repo: owner_repo.clone(),
                data: data.pr_data,
            });
            emit_repo_metadata(&sender, path, data.meta);
            // Send `BackgroundMsg::RepoFetchComplete` from the always-run tail so
            // `net.github.repo_fetch_in_flight_mut` clears on cache hits too. The startup toast
            // handling in `handle_repo_fetch_complete` is a no-op for repositories never queued.
            let _ = sender.send(BackgroundMsg::RepoFetchComplete { repo: owner_repo });
        });
    }
    /// Handle a per-checkout git state update. Writes to the
    /// `ProjectInfo.local_git_state` for `path`, runs startup tracking
    /// hooks, and triggers a repo-level fetch if applicable. The repo
    /// fetch trigger is here because either a `RepoInfo` or
    /// `CheckoutInfo` arrival can signal "this repo's state changed";
    /// the dedup set absorbs N attempts for the same `OwnerRepo`.
    pub(in crate::tui::app) fn handle_checkout_info(
        &mut self,
        path: &Path,
        checkout_info: CheckoutInfo,
    ) {
        tracing::trace!(
            target: PERF_LOG_TARGET,
            path = %path.display(),
            git_status = %checkout_info.status.label(),
            "checkout_info_applied"
        );
        let status = checkout_info.status;
        // Workspace members and vendored paths share an owning checkout: stores_own_git_state
        // prevents storing CheckoutInfo::status/branch/main_delta/tracked_ref into child
        // ProjectInfo::local_git_state; startup_git_directory_for_path and maybe_trigger_repo_fetch
        // still resolve path to its owner so bookkeeping counts toward the owner. Their path probes
        // resolve to the worktree's .git and report its state, which does not describe the child;
        // CI, branch and lint already resolve ownership to that checkout.
        let stores_own_git_state = !self.project_list.is_vendored_path(path)
            && !self.project_list.is_workspace_member_path(path);
        if stores_own_git_state {
            match self.project_list.at_path_mut(path) {
                ProjectPathLookup::Found(project) => {
                    project.local_git_state = LocalGitState::detected(checkout_info);
                },
                ProjectPathLookup::UnknownPath | ProjectPathLookup::StaleRoute => {},
            }
        }
        // `panes.clear_worktree_summary_cache` discards branch names read from
        // `ProjectInfo::local_git_state`, so worktree summary rows recompute from the
        // `CheckoutInfo` that just landed.
        self.panes.clear_worktree_summary_cache();
        // Detected `CheckoutInfo` implies the entry or submodule belongs to a Git repository.
        // `project_list.ensure_git_repo_for` ensures a slot for `path` so CI, GitHub metadata and
        // `RepoInfo` writes can be stored there.
        self.project_list.ensure_git_repo_for(path);
        if self.scan.is_complete() {
            let git_dir = self
                .startup_git_directory_for_path(path)
                .unwrap_or_else(|| AbsolutePath::from(path));
            self.startup.git.seen.insert(git_dir);
            self.maybe_log_startup_phase_completions();
        }
        self.record_git_status_observation(path, status);
        self.maybe_trigger_repo_fetch(path);
    }
    /// Diff the current `GitStatus` for `path` against the tracker's
    /// baseline; on transition, push or extend the "Git status changes"
    /// task toast.
    fn record_git_status_observation(&mut self, path: &Path, status: GitStatus) {
        let GitStatusObservation::Changed(git_status_transition) = self
            .git_status_tracker
            .observe(AbsolutePath::from(path), status)
        else {
            return;
        };
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_string();
        let label = state::format_git_status_transition(&name, &git_status_transition);
        let seq = self.git_status_tracker.next_item_seq();
        let key = format!("{}#{seq}", path.display());
        let tracked_item = TrackedItem {
            label,
            key: key.into(),
            timing: TrackedItemTiming::CompletedWithoutStart {
                completed_at: Instant::now(),
            },
            activity: TrackedItemActivity::Progressing,
        };
        let toast_id = match self.git_status_tracker.current_toast() {
            GitStatusToastTracking::Tracked(id)
                if self.framework.toasts.tracked_item_count(id) > 0 =>
            {
                id
            },
            GitStatusToastTracking::Tracked(_) | GitStatusToastTracking::Untracked => {
                let toast_task_id = self.framework.toasts.push_task("Git status changes", "", 1);
                self.git_status_tracker.set_current_toast(toast_task_id);
                toast_task_id
            },
        };
        self.framework
            .toasts
            .add_new_tracked_items(toast_id, &[tracked_item]);
    }
    /// Handle a per-repo git state update. Only the primary checkout
    /// writes `RepoInfo` (linked worktrees share the primary's
    /// `.git/config` by design; admitting last-writer-wins from any
    /// checkout would produce silent arbitration if they ever
    /// diverged). The `path` is the primary's path — the emitter is
    /// responsible for that contract.
    pub(in crate::tui::app) fn handle_repo_info(&mut self, path: &Path, mut info: RepoInfo) {
        // Preserve a fetched `RepoInfo::first_commit` across refresh: `RepoInfo::get` yields
        // `FirstCommit::AwaitingProbe`, while a prior `handle_git_first_commit` write or
        // `scan.pending_git_first_commit_mut()` may supply `FirstCommit::Probed`.
        let preserved_first_commit = self
            .project_list
            .repo_info_for(path)
            .map_or(FirstCommit::AwaitingProbe, |existing_repo_info| {
                existing_repo_info.first_commit.clone()
            });
        if matches!(info.first_commit, FirstCommit::AwaitingProbe) {
            info.first_commit = match preserved_first_commit {
                FirstCommit::Probed(date) => FirstCommit::Probed(date),
                FirstCommit::AwaitingProbe => self
                    .scan
                    .pending_git_first_commit_mut()
                    .remove(path)
                    .map_or(FirstCommit::AwaitingProbe, FirstCommit::Probed),
            };
        }
        // `fetch_head_advanced` compares incoming `RepoInfo::last_fetched` (the FETCH_HEAD mtime)
        // with the stored value before invalidating `net.github.fetch_cache`. Without this, every
        // watcher tick, commit or branch switch would invalidate the cache and trigger a refetch,
        // consuming REST quota. ISO 8601 strings compare lexically in chronological order, so `!=`
        // captures advancement reliably.
        let previous_last_fetched = self
            .project_list
            .repo_info_for(path)
            .and_then(|existing_repo_info| existing_repo_info.last_fetched.clone());
        let fetch_head_advanced =
            info.last_fetched.is_some() && info.last_fetched != previous_last_fetched;
        // `is_submodule_target` allows submodules to write their own `git_repo.repo_info`;
        // top-level entries still use the primary-only-write policy enforced below.
        let is_submodule_target = self.project_list.is_submodule_path(path);
        if is_submodule_target {
            if let Some(git_repo) = self.project_list.ensure_git_repo_for(path) {
                git_repo.repo_info = RepositoryProbe::Repository(info);
            }
        } else if let Some(entry) = self.project_list.entry_containing_mut(path) {
            if entry.root_item.path().as_path() != path {
                // Return when `entry.root_item.path()` differs from `path`, enforcing
                // `handle_repo_info`'s primary-only write policy.
                return;
            }
            let git_repo = entry.git_repo.associate();
            git_repo.repo_info = RepositoryProbe::Repository(info);
        }
        if fetch_head_advanced
            && self.scan.is_complete()
            && let Some(url) = self.project_list.fetch_url_for(path)
            && let Some(owner_repo) = ci::parse_owner_repo(&url)
            && !self.net.github.contains_in_flight(&owner_repo)
        {
            scan::invalidate_cached_repo_data(&self.net.github.fetch_cache, &owner_repo);
        }
        self.record_sync_observation(path);
        self.maybe_trigger_repo_fetch(path);
    }

    /// Store a completed probe outside Git without starting a remote fetch.
    pub(super) fn handle_no_repository(&mut self, path: &Path) {
        if self.project_list.is_submodule_path(path) {
            if let Some(repo) = self.project_list.ensure_git_repo_for(path) {
                *repo = GitRepo::without_repository();
            }
        } else if let Some(entry) = self.project_list.entry_containing_mut(path)
            && entry.root_item.path().as_path() == path
        {
            entry.git_repo = EntryRepository::Associated(Box::new(GitRepo::without_repository()));
        }
    }
    /// Diff the current sync state for `path` against the tracker's
    /// baseline; on transition, push or extend the "Sync changes" task
    /// toast.
    fn record_sync_observation(&mut self, path: &Path) {
        // Return unless `primary_sync_resolution` yields `SyncResolution::Resolved`; unresolved Git
        // state is not a real sync state and must not seed the `sync_tracker` baseline.
        let SyncResolution::Resolved(current) = self.project_list.primary_sync_resolution(path)
        else {
            return;
        };
        let current = match current {
            Comparison::Counted(ahead_behind) => Some((ahead_behind.ahead, ahead_behind.behind)),
            Comparison::NotCompared => None,
            Comparison::Unreadable => return,
        };
        let Some(sync_transition) = self.sync_tracker.observe(AbsolutePath::from(path), current)
        else {
            return;
        };
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_string();
        let label = state::format_sync_transition(&name, &sync_transition);
        let seq = self.sync_tracker.next_item_seq();
        let key = format!("{}#{seq}", path.display());
        let tracked_item = TrackedItem {
            label,
            key: key.into(),
            timing: TrackedItemTiming::CompletedWithoutStart {
                completed_at: Instant::now(),
            },
            activity: TrackedItemActivity::Progressing,
        };
        let reuse = self
            .sync_tracker
            .current_toast()
            .filter(|id| self.framework.toasts.tracked_item_count(*id) > 0);
        let toast_id = reuse.unwrap_or_else(|| {
            let toast_task_id = self.framework.toasts.push_task("Sync changes", "", 1);
            self.sync_tracker.set_current_toast(Some(toast_task_id));
            toast_task_id
        });
        self.framework
            .toasts
            .add_new_tracked_items(toast_id, &[tracked_item]);
    }
    /// Shared between `handle_repo_info` and `handle_checkout_info`:
    /// kick a GitHub fetch for this path's repo if we have a parseable
    /// remote URL. The dedup set in `App.net.github.repo_fetch_in_flight`
    /// keys on `OwnerRepo`, so a submodule sharing its `OwnerRepo` with
    /// the parent won't cause a duplicate fetch. Cache invalidation is
    /// gated inside `handle_repo_info` by `last_fetched` advance.
    pub(super) fn maybe_trigger_repo_fetch(&mut self, path: &Path) {
        let Some(url) = self.project_list.fetch_url_for(path) else {
            return;
        };
        self.spawn_repo_fetch_for_git_info(path, &url);
    }
    pub(super) fn handle_git_first_commit(&mut self, path: &Path, first_commit: CommitDate) {
        let applied = self
            .project_list
            .entry_containing_mut(path)
            .and_then(|entry| entry.git_repo.as_mut()?.repo_info.as_mut())
            .map(|repo| repo.first_commit = FirstCommit::Probed(first_commit.clone()))
            .is_some();
        if applied {
            self.scan.pending_git_first_commit_mut().remove(path);
        } else {
            self.scan
                .pending_git_first_commit_mut()
                .insert(AbsolutePath::from(path), first_commit);
        }
    }
    pub(super) fn handle_repo_fetch_queued(&mut self, repo: OwnerRepo) {
        // While startup.is_collecting, startup.repo.expected gains repo and seen/lifecycle are
        // reset even after local-git denominator stabilization, holding the GitHub row until
        // completion; after closure net.github_running_mut and sync_running_repo_fetch_toast drive
        // only the steady-state toast.
        if self.startup.is_collecting() {
            self.startup.repo.expected.insert(repo.clone());
            self.startup.repo.seen.remove(&repo);
            self.startup.repo.lifecycle.reopen();
        }
        self.net.github_running_mut().insert(repo, Instant::now());
        self.sync_running_repo_fetch_toast();
    }
    pub(super) fn handle_repo_fetch_complete(&mut self, repo: OwnerRepo) {
        self.net.github.repo_fetch_in_flight_mut().remove(&repo);
        self.net.github_running_mut().remove(&repo);
        self.mark_sync_eligible_for(&repo);
        self.startup.repo.seen.insert(repo);
        self.maybe_log_startup_phase_completions();
        self.sync_running_repo_fetch_toast();
    }
    pub(super) fn handle_pull_requests(&mut self, repo: &OwnerRepo, data: &ProjectPrData) {
        let prior_project_pr_info = self.project_list.pr_info_for_repo(repo).cloned();
        let data = preserve_live_pr_snapshot_while_loading(data, prior_project_pr_info.as_ref());
        let selected_matches = self.selected_repo_matches(repo);
        self.maybe_toast_deleted_pull_requests(repo, prior_project_pr_info.as_ref(), &data);
        self.project_list.replace_pr_data_for_repo(repo, &data);
        self.sync_pull_request_check_polls(repo, &data);
        if selected_matches {
            self.scan.bump_generation();
        }
    }
    pub(super) fn handle_pull_request_check_poll_stopped(&mut self, repo: &OwnerRepo, number: u32) {
        let removed = self.net.github.remove_pr_check_poll(repo, number);
        if removed && self.selected_repo_matches(repo) {
            self.scan.bump_generation();
        }
    }
    fn selected_repo_matches(&self, repo: &OwnerRepo) -> bool {
        self.project_list
            .selected_project_path()
            .and_then(|path| self.project_list.fetch_url_for(path))
            .and_then(|url| ci::parse_owner_repo(&url))
            .as_ref()
            == Some(repo)
    }
    fn sync_pull_request_check_polls(&mut self, repo: &OwnerRepo, data: &ProjectPrData) {
        let ProjectPrData::Loaded(project_pr_info) = data else {
            return;
        };
        let active = self.net.github.pr_check_poll_numbers(repo);
        let checking: HashSet<u32> = project_pr_info
            .open
            .iter()
            .filter(|pull_request| pull_request.state == PullRequestState::ChecksFailing)
            .map(|pull_request| pull_request.number)
            .collect();
        for pull_request in project_pr_info.open.iter().filter(|pull_request| {
            active.contains(&pull_request.number)
                && pull_request.state != PullRequestState::ChecksFailing
        }) {
            self.toast_pull_request_checks_finished(repo, pull_request);
        }
        self.net
            .github
            .retain_pr_check_polls_for_repo(repo, &checking);
        for number in checking {
            self.start_pull_request_check_poll(repo, number);
        }
    }
    fn toast_pull_request_checks_finished(
        &mut self,
        repo: &OwnerRepo,
        pull_request: &PullRequestInfo,
    ) {
        self.framework.toasts.push_status(
            "Pull request checks finished",
            format!(
                "{repo}: #{} {} is {}",
                pull_request.number,
                pull_request.title,
                pull_request.state.label()
            ),
        );
    }
    fn start_pull_request_check_poll(&mut self, repo: &OwnerRepo, number: u32) {
        if !self.net.github.insert_pr_check_poll(repo.clone(), number) {
            return;
        }
        let sender = self.background.background_sender();
        let client = self.net.http_client();
        let repo_cache = self.net.github.fetch_cache.clone();
        let repo = repo.clone();
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_secs(PR_CHECK_POLL_SECS));
                let (data, signal) =
                    fetch_pull_requests_for_check_poll(&client, &repo_cache, &repo);
                if let Some(signal) = signal {
                    scan::emit_service_signal(&sender, signal);
                }
                let Some(data) = data else {
                    continue;
                };
                let still_checking = pull_request_still_checking(&data, number);
                let _ = sender.send(BackgroundMsg::PullRequests {
                    repo: repo.clone(),
                    data,
                });
                if !still_checking {
                    break;
                }
            }
            let _ = sender.send(BackgroundMsg::PullRequestCheckPollStopped { repo, number });
        });
    }
    fn maybe_toast_deleted_pull_requests(
        &self,
        repo: &OwnerRepo,
        prior_project_pr_info: Option<&ProjectPrInfo>,
        data: &ProjectPrData,
    ) {
        let deleted = deleted_pull_requests(prior_project_pr_info, data);
        if deleted.is_empty() {
            return;
        }
        self.spawn_pull_request_disappearance_classification(repo.clone(), deleted);
    }
    fn spawn_pull_request_disappearance_classification(
        &self,
        repo: OwnerRepo,
        pull_requests: Vec<PullRequestInfo>,
    ) {
        let sender = self.background.background_sender();
        let client = self.net.http_client();
        thread::spawn(move || {
            for pull_request in pull_requests {
                let (reason, signal) =
                    client.fetch_pull_request_gone_reason(repo.clone(), pull_request.number);
                if let Some(signal) = signal {
                    scan::emit_service_signal(&sender, signal);
                }
                let _ = sender.send(BackgroundMsg::PullRequestDisappeared {
                    repo: repo.clone(),
                    pull_request,
                    reason: reason.unwrap_or(PullRequestGoneReason::Unknown),
                });
            }
        });
    }
    pub(super) fn handle_pull_request_disappeared(
        &mut self,
        repo: &OwnerRepo,
        pull_request: &PullRequestInfo,
        reason: &PullRequestGoneReason,
    ) {
        let (title, body) = pull_request_disappeared_toast(repo, pull_request, reason);
        self.framework.toasts.push_status(title, body);
    }
    /// Flip the sync-toast eligibility flag for every project that resolves
    /// to `repo` via its fetch URL. The baseline is only seeded from a
    /// fully-resolved ahead/behind value — if git info is still loading the
    /// project becomes eligible with no baseline, and the first resolved
    /// observation seeds it silently (so a startup race never toasts).
    fn mark_sync_eligible_for(&mut self, repo: &OwnerRepo) {
        let mut targets: Vec<(AbsolutePath, SyncResolution)> = Vec::new();
        self.project_list.for_each_leaf_path(|path, _| {
            let Some(url) = self.project_list.fetch_url_for(path) else {
                return;
            };
            if ci::parse_owner_repo(&url).as_ref() != Some(repo) {
                return;
            }
            targets.push((
                AbsolutePath::from(path),
                self.project_list.primary_sync_resolution(path),
            ));
        });
        for (path, sync_resolution) in targets {
            match sync_resolution {
                SyncResolution::Resolved(Comparison::Counted(ahead_behind)) => {
                    self.sync_tracker.seed_baseline(
                        path.clone(),
                        Some((ahead_behind.ahead, ahead_behind.behind)),
                    );
                },
                SyncResolution::Resolved(Comparison::NotCompared) => {
                    self.sync_tracker.seed_baseline(path.clone(), None);
                },
                SyncResolution::Resolved(Comparison::Unreadable) | SyncResolution::Unresolved => {},
            }
            self.sync_tracker.mark_eligible(path);
        }
    }
    pub(in crate::tui::app) fn handle_project_discovered(&mut self, item: RootItem) -> bool {
        let legacy_expansions = self.project_list.capture_legacy_root_expansions();
        let discovered_path = item.path().to_path_buf();
        let mut already_exists = false;
        self.project_list.for_each_leaf_path(|path, _| {
            if path == discovered_path {
                already_exists = true;
            }
        });
        if already_exists {
            return false;
        }
        let service_root_item = item.clone();
        // `tree.insert_into_hierarchy` inserts `item` under an existing parent workspace or as a
        // top-level peer; `regroup_members` reapplies `inline_dirs`.
        let discovered_path = item.path().to_path_buf();
        let inline_dirs = self.config.current().tui.inline_dirs.clone();
        let metadata_dispatch_context = self.metadata_dispatch();
        {
            let mut tree_mutation = self.mutate_tree();
            tree_mutation.insert_into_hierarchy(item, &metadata_dispatch_context);
            tree_mutation.regroup_members(&inline_dirs);
        }
        self.register_discovery_shimmer(discovered_path.as_path());
        if !legacy_expansions.is_empty() {
            self.project_list
                .migrate_legacy_root_expansions(&legacy_expansions);
            self.rebuild_visible_rows_now();
        }
        self.reload_lint_history(&discovered_path);
        self.background
            .register_item_background_services(&service_root_item);
        self.register_lint_project_if_eligible(&service_root_item);
        // Return `true` so `poll_background` batches `scan.bump_generation` and
        // `maybe_priority_fetch` across multiple `handle_project_discovered` results, refreshing
        // derived state and caches once.
        true
    }
    pub(in crate::tui::app) fn handle_project_refreshed(&mut self, item: RootItem) -> bool {
        let legacy_expansions = self.project_list.capture_legacy_root_expansions();
        let path = item.path().to_path_buf();
        let service_root_item = item.clone();
        // tree.replace_leaf_by_path replaces the project_list leaf and collect_project_info
        // transfers runtime state; preserve freshly probed ProjectInfo::worktree_health, while
        // worktree_status stays on Workspace/Package/NonRustProject and cannot be overwritten
        // through ProjectInfo.
        let inline_dirs = self.config.current().tui.inline_dirs.clone();
        let metadata_dispatch_context = self.metadata_dispatch();
        {
            let mut tree_mutation = self.mutate_tree();
            // The incoming probe leaf carries default Rust project state, so
            // `tree.replace_leaf_by_path` redispatches cargo metadata on each replacement.
            // `WorkspaceMetadataStore`'s per-root generation counter lets the second,
            // runtime-enriched replacement supersede the first transient extraction dispatch.
            let previous_root_item = match tree_mutation.replace_leaf_by_path(
                &path,
                item.clone(),
                &metadata_dispatch_context,
            ) {
                LeafReplacementOutcome::Replaced { previous } => *previous,
                LeafReplacementOutcome::NoCompatibleLeaf => return false,
            };
            let mut item = item;
            for (project_path, project_info) in previous_root_item.collect_project_info() {
                if let Some(project) = item.at_path_mut(&project_path) {
                    let fresh_worktree_health = project.worktree_health;
                    *project = project_info;
                    project.worktree_health = fresh_worktree_health;
                }
                transfer_lint_runs(&previous_root_item, &mut item, &project_path);
                // Crates.io version/downloads live on `RustInfo` /
                // `VendoredPackage`, not `ProjectInfo`, and are never persisted.
                // Re-fetching on every refresh would repeatedly call crates.io,
                // so transfer the values the old item already holds.
                transfer_crates_io(&previous_root_item, &mut item, &project_path);
            }
            // `tree.replace_leaf_by_path` reinstalls `item` after `transfer_lint_runs` and
            // `transfer_crates_io` enrich it with prior runtime state.
            tree_mutation.replace_leaf_by_path(&path, item, &metadata_dispatch_context);
            tree_mutation.regroup_members(&inline_dirs);
            tree_mutation.regroup_top_level_worktrees();
        }
        self.reload_lint_history(&path);
        if !legacy_expansions.is_empty() {
            self.project_list
                .migrate_legacy_root_expansions(&legacy_expansions);
            self.rebuild_visible_rows_now();
        }
        self.ci.clear_content();
        self.lint.clear_content();
        self.panes.clear_detail_data(DetailCacheState::Cleared);
        self.background
            .register_item_background_services(&service_root_item);
        self.register_lint_project_if_eligible(&service_root_item);
        // Return `true` so `poll_background` batches generation and detail refresh after
        // `handle_project_refreshed`.
        true
    }
    fn startup_git_directory_for_path(&self, path: &Path) -> Option<AbsolutePath> {
        self.project_list
            .iter()
            .find(|entry| entry.root_item.at_path(path).is_some())
            .and_then(|entry| entry.root_item.git_directory())
    }
}

fn emit_repo_metadata(
    sender: &Sender<BackgroundMsg>,
    path: AbsolutePath,
    metadata: RepoMetadataAvailability,
) {
    if let RepoMetadataAvailability::Loaded(RepoMetaInfo { stars, description }) = metadata {
        let description = match description {
            RepoMetadataDescription::NotProvided => RepositoryDescription::NotProvided,
            RepoMetadataDescription::Text(text) => RepositoryDescription::Text(text),
        };
        let _ = sender.send(BackgroundMsg::RepoMeta {
            path,
            stars,
            description,
        });
    }
}

fn transfer_lint_runs(old: &RootItem, item: &mut RootItem, path: &AbsolutePath) {
    if let Some(source) = old.lint_at_path(path.as_path()).cloned()
        && let Some(target) = item.lint_at_path_mut(path.as_path())
    {
        *target = source;
    }
}

/// Copy the complete crates.io release from `old` onto the freshly-scanned
/// `item` for the node at `path`. The node is either a `RustInfo` (workspace
/// root, member, or standalone package) or a `VendoredPackage`; both store the
/// values set by `BackgroundMsg::CratesIoVersion`.
fn transfer_crates_io(old: &RootItem, item: &mut RootItem, path: &AbsolutePath) {
    if let Some(source_rust_info) = old.rust_info_at_path(path)
        && let CratesIoReleaseState::Released(_) = &source_rust_info.crates_io
        && let Some(target_rust_info) = item.rust_info_at_path_mut(path)
    {
        target_rust_info.crates_io = source_rust_info.crates_io.clone();
    }
    if let Some(source_vendored_package) = old.vendored_at_path(path)
        && let CratesIoReleaseState::Released(_) = &source_vendored_package.crates_io
        && let Some(target_vendored_package) = item.vendored_at_path_mut(path)
    {
        target_vendored_package.crates_io = source_vendored_package.crates_io.clone();
    }
}

fn preserve_live_pr_snapshot_while_loading(
    data: &ProjectPrData,
    prior: Option<&ProjectPrInfo>,
) -> ProjectPrData {
    match (data, prior) {
        (ProjectPrData::Loading(None), Some(prior)) => ProjectPrData::Loading(Some(prior.clone())),
        _ => data.clone(),
    }
}
fn pull_request_disappeared_toast(
    repo: &OwnerRepo,
    pull_request: &PullRequestInfo,
    reason: &PullRequestGoneReason,
) -> (String, String) {
    let prefix = format!(
        "#{number} {title}",
        number = pull_request.number,
        title = pull_request.title
    );
    match reason {
        PullRequestGoneReason::Merged { base } => (
            "Pull request merged".to_string(),
            format!("{repo}: {prefix} merged into {base}"),
        ),
        PullRequestGoneReason::Closed => (
            "Pull request closed".to_string(),
            format!("{repo}: {prefix} closed"),
        ),
        PullRequestGoneReason::Missing | PullRequestGoneReason::Unknown => (
            "Pull request no longer open".to_string(),
            format!("{repo}: {prefix} is no longer open"),
        ),
    }
}
fn deleted_pull_requests(
    prior_project_pr_info: Option<&ProjectPrInfo>,
    data: &ProjectPrData,
) -> Vec<PullRequestInfo> {
    let Some(previous_project_pr_info) = prior_project_pr_info else {
        return Vec::new();
    };
    let ProjectPrData::Loaded(current_project_pr_info) = data else {
        return Vec::new();
    };
    if previous_project_pr_info.viewer_login != current_project_pr_info.viewer_login {
        return Vec::new();
    }
    let current_numbers: HashSet<u32> = current_project_pr_info
        .open
        .iter()
        .map(|pull_request| pull_request.number)
        .collect();
    previous_project_pr_info
        .open
        .iter()
        .filter(|pull_request| !current_numbers.contains(&pull_request.number))
        .cloned()
        .collect()
}
fn fetch_pull_requests_for_check_poll(
    client: &HttpClient,
    repo_cache: &RepoCache,
    repo: &OwnerRepo,
) -> (Option<ProjectPrData>, Option<ServiceSignal>) {
    let (pull_request_fetch, signal) = client.fetch_open_pull_requests(repo.clone());
    let data = match pull_request_fetch {
        Some(PullRequestFetch::Loaded(project_pr_info)) => ProjectPrData::Loaded(project_pr_info),
        Some(PullRequestFetch::Unavailable(_)) | None => return (None, signal),
    };
    store_polled_pull_request_data(repo_cache, repo, &data);
    (Some(data), signal)
}
fn store_polled_pull_request_data(repo_cache: &RepoCache, repo: &OwnerRepo, data: &ProjectPrData) {
    let RepoCacheLookup::Hit(mut cached_repo_data) = scan::load_cached_repo_data(repo_cache, repo)
    else {
        return;
    };
    cached_repo_data.pr_data = data.clone();
    scan::store_cached_repo_data(repo_cache, repo, cached_repo_data);
}
fn pull_request_still_checking(data: &ProjectPrData, number: u32) -> bool {
    let PullRequestInfoAccess::Available(project_pr_info) = data.info() else {
        return false;
    };
    project_pr_info.open.iter().any(|pull_request| {
        pull_request.number == number && pull_request.state == PullRequestState::ChecksFailing
    })
}
