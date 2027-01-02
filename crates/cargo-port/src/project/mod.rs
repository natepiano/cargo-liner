mod cargo;
mod ci_history;
mod constants;
mod disk_measurement;
mod entry;
mod git;
mod git_repo;
mod nodes;
mod non_rust;
mod paths;
mod pull_request_gone_reason;
mod pull_requests;
mod root_item;
mod status;
mod test_count_scan;
mod visibility;
mod worktree_group;
mod worktree_lookup;

// `cargo` re-exports Cargo parsing results and Rust project model types.
pub(crate) use cargo::CachedWorkspaceMetadata;
pub(crate) use cargo::Cargo;
#[cfg(test)]
pub(crate) use cargo::CargoParseResult;
pub(crate) use cargo::CheckoutMetadataCoverage;
pub(crate) use cargo::CratesIoRelease;
pub(crate) use cargo::CratesIoReleaseState;
pub(crate) use cargo::CratesIoVersion;
pub(crate) use cargo::DispatchFreshness;
#[cfg(test)]
pub(crate) use cargo::ExampleGroup;
#[cfg(test)]
pub(crate) use cargo::FINGERPRINT_CAPTURES;
// `FileStamp`, `ManifestFingerprint` and `ManifestTargets` describe metadata cache
// inputs and targets.
#[cfg(test)]
pub(crate) use cargo::FileStamp;
// `LibraryTargetKind` is the library target kind that `Cargo` stores.
pub(crate) use cargo::LibraryTargetKind;
pub(crate) use cargo::ManifestDescription;
pub(crate) use cargo::ManifestFingerprint;
pub(crate) use cargo::ManifestHomepage;
pub(crate) use cargo::ManifestLicense;
pub(crate) use cargo::ManifestRepository;
pub(crate) use cargo::ManifestTargets;
pub(crate) use cargo::MemberGroup;
pub(crate) use cargo::MetadataTargetDirectory;
// `Package`, `RustProject`, `Workspace` and related cargo types represent project-list nodes.
pub(crate) use cargo::Package;
pub(crate) use cargo::PackageDeclaredName;
pub(crate) use cargo::PackageMetadataLookup;
pub(crate) use cargo::PackageRecord;
pub(crate) use cargo::ProjectType;
#[cfg(test)]
pub(crate) use cargo::PublishPolicy;
pub(crate) use cargo::PublishStatus;
pub(crate) use cargo::RustInfo;
pub(crate) use cargo::RustProject;
#[cfg(test)]
pub(crate) use cargo::TargetRecord;
pub(crate) use cargo::TargetSizeMeasurement;
pub(crate) use cargo::TargetSizeUpdate;
pub(crate) use cargo::VendoredEntryName;
pub(crate) use cargo::VendoredPackage;
pub(crate) use cargo::Workspace;
pub(crate) use cargo::WorkspaceMetadata;
pub(crate) use cargo::WorkspaceMetadataStore;
pub(crate) use cargo::from_cargo_toml;
pub(crate) use cargo::manifest_targets;
pub(crate) use ci_history::CiPagination;
pub(crate) use ci_history::GithubRunCount;
pub(crate) use ci_history::ProjectCiData;
pub(crate) use ci_history::ProjectCiInfo;
pub(crate) use ci_history::ProjectCiInfoAccess;
pub(crate) use disk_measurement::DiskMeasurement;
pub(crate) use entry::EntryRepository;
pub(crate) use entry::ProjectEntry;
pub(crate) use git::AheadBehind;
// `git` re-exports repository, checkout and discovery APIs used by project consumers.
pub(crate) use git::BisectProgress;
#[cfg(test)]
pub(crate) use git::CheckoutBisect;
pub(crate) use git::CheckoutDetection;
pub(crate) use git::CheckoutEventVisibility;
pub(crate) use git::CheckoutGitDirectory;
pub(crate) use git::CheckoutInfo;
pub(crate) use git::CheckoutProbe;
pub(crate) use git::CheckoutRefs;
pub(crate) use git::CheckoutRetention;
pub(crate) use git::CommitDate;
pub(crate) use git::CommonGitDirectory;
pub(crate) use git::Comparison;
pub(crate) use git::FirstCommit;
#[cfg(test)]
pub(crate) use git::GIT_COMMAND_CHECK;
#[cfg(test)]
pub(crate) use git::GIT_COMMANDS;
pub(crate) use git::GitEventRefresh;
pub(crate) use git::GitOrigin;
pub(crate) use git::GitRefreshScope;
pub(crate) use git::GitRepoPresence;
pub(crate) use git::GitRepositoryRoot;
pub(crate) use git::GitStatus;
pub(crate) use git::HeadBranch;
pub(crate) use git::HeadState;
pub(crate) use git::LocalGitState;
pub(crate) use git::OwnerRepo;
pub(crate) use git::PrimaryRemoteUrl;
pub(crate) use git::PrimaryWorktreeIdentity;
pub(crate) use git::PushDisabledReason;
pub(crate) use git::PushState;
pub(crate) use git::RemoteFetchUrl;
#[cfg(test)]
pub(crate) use git::RemoteInfo;
pub(crate) use git::RemoteKind;
pub(crate) use git::RemoteList;
#[cfg(test)]
pub(crate) use git::RemoteOwnerName;
#[cfg(test)]
pub(crate) use git::RemoteRepositoryName;
pub(crate) use git::RepoInfo;
pub(crate) use git::ResolvedBranch;
// `TrackedRef` and the following `git` exports describe checkout state and discovery.
pub(crate) use git::TrackedRef;
#[cfg(test)]
pub(crate) use git::WorkflowPresence;
pub(crate) use git::WorktreeHealth;
pub(crate) use git::WorktreeStatus;
pub(crate) use git::get_first_commit;
pub(crate) use git::git_repo_root;
pub(crate) use git::parse_owner_repo;
pub(crate) use git::resolve_common_git_dir;
pub(crate) use git::resolve_git_dir;
pub(crate) use git_repo::GitHubDescription;
pub(crate) use git_repo::GitHubInfo;
pub(crate) use git_repo::GitRepo;
pub(crate) use git_repo::RepositoryProbe;
pub(crate) use nodes::CratesIoQuery;
pub(crate) use nodes::PinnedCommit;
pub(crate) use nodes::ProjectFields;
pub(crate) use nodes::ProjectInfo;
pub(crate) use nodes::ProjectLanguageScan;
pub(crate) use nodes::ProjectName;
pub(crate) use nodes::Submodule;
#[cfg(test)]
pub(crate) use nodes::SubmoduleRepoEnrichment;
pub(crate) use nodes::SubmoduleTrackingBranch;
pub(crate) use nodes::SubmoduleUrl;
pub(crate) use nodes::get_submodules;
pub(crate) use non_rust::NonRustProject;
pub(crate) use non_rust::from_git_dir;
// `paths` re-exports path wrappers and path-rendering helpers.
pub(crate) use paths::AbsolutePath;
pub(crate) use paths::DisplayPath;
pub(crate) use paths::home_relative_path;
#[cfg(test)]
pub(crate) use paths::normalize_test_path;
pub(crate) use pull_request_gone_reason::PullRequestGoneReason;
pub(crate) use pull_requests::PriorPullRequestData;
pub(crate) use pull_requests::ProjectPrData;
pub(crate) use pull_requests::ProjectPrInfo;
pub(crate) use pull_requests::ProjectPrUnavailable;
pub(crate) use pull_requests::PullRequestCompleteness;
pub(crate) use pull_requests::PullRequestHeadRepository;
pub(crate) use pull_requests::PullRequestInfo;
pub(crate) use pull_requests::PullRequestInfoAccess;
pub(crate) use pull_requests::PullRequestObservationTime;
pub(crate) use pull_requests::PullRequestState;
pub(crate) use pull_requests::PullRequestUnavailableReason;
pub(crate) use pull_requests::RepoPrFetchReadiness;
pub(crate) use root_item::RootCiDisplayStatus;
pub(crate) use root_item::RootCiPathStatus;
pub(crate) use root_item::RootItem;
#[cfg(test)]
pub(crate) use root_item::RootLintOwnerLookup;
pub(crate) use root_item::RootMemberSelection;
pub(crate) use root_item::RootProjectName;
#[cfg(test)]
pub(crate) use root_item::RootRustInfoLookup;
#[cfg(test)]
pub(crate) use root_item::RootVendoredPathLookup;
pub(crate) use root_item::RootVendoredSelection;
pub(crate) use root_item::WorktreeBadgeSuffix;
pub(crate) use root_item::strip_worktree_badge_suffix;
pub(crate) use status::LangEntry;
pub(crate) use status::LanguageStats;
pub(crate) use status::TestCounts;
pub(crate) use visibility::Visibility;
pub(crate) use worktree_group::LiveWorktreeSelection;
pub(crate) use worktree_group::WorktreeGroup;
pub(crate) use worktree_lookup::WorktreeEntryLookup;
pub(crate) use worktree_lookup::WorktreeMemberLookup;
pub(crate) use worktree_lookup::WorktreeMemberVendoredLookup;
pub(crate) use worktree_lookup::WorktreeVendoredLookup;
