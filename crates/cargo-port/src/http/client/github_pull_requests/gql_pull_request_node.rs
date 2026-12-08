use serde::Deserialize;

use crate::ci::OwnerRepo;
use crate::project::ProjectPrInfo;
use crate::project::PullRequestCompleteness;
use crate::project::PullRequestInfo;
use crate::project::PullRequestState;

#[derive(Deserialize)]
struct GqlRepositoryOwner {
    login: String,
}

#[derive(Deserialize)]
struct GqlPullRequestHeadRepository {
    name:  String,
    owner: GqlRepositoryOwner,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::http::client) struct GqlPullRequestNode {
    number:             u32,
    title:              String,
    url:                String,
    is_draft:           bool,
    review_decision:    Option<String>,
    merge_state_status: Option<String>,
    head_ref_name:      String,
    base_ref_name:      String,
    head_repository:    Option<GqlPullRequestHeadRepository>,
}

pub(in crate::http::client) fn build_project_pr_info(
    owner_repo: OwnerRepo,
    viewer_login: String,
    default_branch: String,
    gql_pull_request_nodes: Vec<GqlPullRequestNode>,
    pull_request_completeness: PullRequestCompleteness,
) -> ProjectPrInfo {
    ProjectPrInfo::new(
        gql_pull_request_nodes
            .into_iter()
            .map(pull_request_info_from_node)
            .collect(),
        default_branch,
        pull_request_completeness,
        viewer_login,
        owner_repo,
    )
}

fn pull_request_info_from_node(node: GqlPullRequestNode) -> PullRequestInfo {
    let pull_request_state = PullRequestState::from_github_status(
        node.is_draft,
        node.review_decision.as_deref(),
        node.merge_state_status.as_deref(),
    );
    PullRequestInfo {
        number:     node.number,
        title:      node.title,
        url:        node.url,
        state:      pull_request_state,
        head:       node.head_ref_name,
        head_owner: node
            .head_repository
            .as_ref()
            .map(|repo| repo.owner.login.clone()),
        head_repo:  node.head_repository.map(|repo| repo.name),
        base:       node.base_ref_name,
    }
}
