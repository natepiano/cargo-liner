use serde::Deserialize;

use crate::project::OwnerRepo;
use crate::project::PullRequestHeadRepository;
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
pub(super) struct GqlPullRequestNode {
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

pub(super) fn pull_request_info_from_node(node: GqlPullRequestNode) -> PullRequestInfo {
    let pull_request_state = PullRequestState::from_github_status(
        node.is_draft,
        node.review_decision.as_deref(),
        node.merge_state_status.as_deref(),
    );
    PullRequestInfo {
        number:          node.number,
        title:           node.title,
        url:             node.url,
        state:           pull_request_state,
        head:            node.head_ref_name,
        head_repository: node
            .head_repository
            .map_or(PullRequestHeadRepository::Unavailable, |repo| {
                PullRequestHeadRepository::Known(OwnerRepo::new(repo.owner.login, repo.name))
            }),
        base:            node.base_ref_name,
    }
}
