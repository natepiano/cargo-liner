use std::collections::HashSet;
use std::thread;
use std::time::Duration;

use super::constants::PR_CHECK_POLL_SECS;
use crate::http::HttpClient;
use crate::http::ServiceSignal;
use crate::project;
use crate::project::OwnerRepo;
use crate::project::PriorPullRequestData;
use crate::project::ProjectPrData;
use crate::project::ProjectPrInfo;
use crate::project::PullRequestGoneReason;
use crate::project::PullRequestInfo;
use crate::project::PullRequestInfoAccess;
use crate::project::PullRequestState;
use crate::scan;
use crate::scan::BackgroundMsg;
use crate::scan::RepoCache;
use crate::tui::app::App;

enum PriorPullRequestSnapshot {
    Unavailable,
    Known(ProjectPrInfo),
}

enum PullRequestPollUpdate {
    Retry,
    Snapshot(ProjectPrData),
}

enum PullRequestPollReport {
    Silent,
    Signal(ServiceSignal),
}

impl App {
    pub(super) fn handle_pull_requests(&mut self, repo: &OwnerRepo, data: &ProjectPrData) {
        let prior_project_pr_info = self.project_list.pr_info_for_repo(repo).cloned().map_or(
            PriorPullRequestSnapshot::Unavailable,
            PriorPullRequestSnapshot::Known,
        );
        let data = preserve_live_pr_snapshot_while_loading(data, &prior_project_pr_info);
        let selected_matches = self.selected_repo_matches(repo);
        self.maybe_toast_deleted_pull_requests(repo, &prior_project_pr_info, &data);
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
            .and_then(|url| project::parse_owner_repo(&url))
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
                match signal {
                    PullRequestPollReport::Silent => {},
                    PullRequestPollReport::Signal(signal) => {
                        scan::emit_service_signal(&sender, signal);
                    },
                }
                let data = match data {
                    PullRequestPollUpdate::Retry => continue,
                    PullRequestPollUpdate::Snapshot(data) => data,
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
        prior_project_pr_info: &PriorPullRequestSnapshot,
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
}

fn preserve_live_pr_snapshot_while_loading(
    data: &ProjectPrData,
    prior: &PriorPullRequestSnapshot,
) -> ProjectPrData {
    match (data, prior) {
        (
            ProjectPrData::Loading(PriorPullRequestData::NoPriorResult),
            PriorPullRequestSnapshot::Known(prior),
        ) => ProjectPrData::Loading(PriorPullRequestData::LastKnown(prior.clone())),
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
    prior_project_pr_info: &PriorPullRequestSnapshot,
    data: &ProjectPrData,
) -> Vec<PullRequestInfo> {
    let PriorPullRequestSnapshot::Known(previous_project_pr_info) = prior_project_pr_info else {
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
) -> (PullRequestPollUpdate, PullRequestPollReport) {
    let (pull_request_fetch, signal) = client.fetch_open_pull_requests(repo.clone());
    let signal = signal.map_or(PullRequestPollReport::Silent, PullRequestPollReport::Signal);
    let data = match pull_request_fetch {
        Some(Ok(project_pr_info)) => ProjectPrData::Loaded(project_pr_info),
        Some(Err(_)) | None => return (PullRequestPollUpdate::Retry, signal),
    };
    scan::store_polled_pull_request_data(repo_cache, repo, &data);
    (PullRequestPollUpdate::Snapshot(data), signal)
}
fn pull_request_still_checking(data: &ProjectPrData, number: u32) -> bool {
    let PullRequestInfoAccess::Available(project_pr_info) = data.info() else {
        return false;
    };
    project_pr_info.open.iter().any(|pull_request| {
        pull_request.number == number && pull_request.state == PullRequestState::ChecksFailing
    })
}
