use std::collections::BTreeMap;
use std::collections::HashMap;

use super::App;
use crate::constants::GIT_DIR;
use crate::project::AbsolutePath;
use crate::project::CachedWorkspaceMetadata;
use crate::project::DispatchFreshness;
use crate::project::FileStamp;
use crate::project::ManifestFingerprint;
use crate::project::RootItem;
use crate::project::RustProject;
use crate::project::TargetSizeMeasurement;
use crate::project::Workspace;
use crate::project::WorkspaceMetadata;
use crate::scan::BackgroundMsg;
use crate::scan::ProjectGitLayout;
use crate::tui::test_support;

#[test]
fn repeated_rescans_release_the_previous_startup_toast() {
    let mut app = test_support::make_app(&[]);
    for _ in 0..128 {
        app.initialize_startup_phase_tracker();
        app.prepare_rescan();
        app.framework
            .toasts
            .prune(std::time::Instant::now() + std::time::Duration::from_secs(1));
    }
    assert_eq!(
        app.framework
            .toasts
            .active_now()
            .iter()
            .filter(|toast| toast.title() == "Startup")
            .count(),
        0,
        "a reset must release the startup surface it owned"
    );
}

fn metadata(root: &AbsolutePath) -> WorkspaceMetadata {
    WorkspaceMetadata {
        declared_checkout_root:   root.clone(),
        target_directory:         root.join("target").into(),
        packages:                 HashMap::new(),
        fingerprint:              ManifestFingerprint {
            manifest:       FileStamp {
                content_hash: [0; 32],
            },
            lockfile:       None,
            rust_toolchain: None,
            configs:        BTreeMap::new(),
        },
        out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
    }
}

fn replace_checkout(app: &mut App, root: &AbsolutePath) {
    app.handle_bg_msg(BackgroundMsg::ScanResult {
        projects:     vec![test_support::make_package("retention", root.as_path())],
        disk_entries: Vec::new(),
    });
}

#[test]
fn repeated_checkout_replacements_release_metadata() -> anyhow::Result<()> {
    let mut app = test_support::make_app(&[]);
    let store = app.scan.metadata_store_handle();
    let roots: Vec<_> = (0..16)
        .map(|index| AbsolutePath::from(format!("/tmp/test/metadata-retention/{index}")))
        .collect();
    for root in &roots {
        replace_checkout(&mut app, root);
        let mut guard = store.lock().map_err(|error| anyhow::anyhow!("{error}"))?;
        guard.next_generation(root);
        guard.upsert(metadata(root));
    }
    let guard = store.lock().map_err(|error| anyhow::anyhow!("{error}"))?;
    assert_eq!(
        roots
            .iter()
            .filter(|root| matches!(guard.get(root), CachedWorkspaceMetadata::Cached(_)))
            .count(),
        1,
        "only the current checkout owns cached metadata"
    );
    assert_eq!(
        guard.dispatch_generations.len(),
        1,
        "retired checkout generations must not accumulate"
    );
    drop(guard);
    Ok(())
}

#[test]
fn removed_checkout_reply_cannot_restore_metadata() -> anyhow::Result<()> {
    let mut app = test_support::make_app(&[]);
    let retired = AbsolutePath::from("/tmp/test/metadata-retention/retired");
    let current = AbsolutePath::from("/tmp/test/metadata-retention/current");
    replace_checkout(&mut app, &retired);
    replace_checkout(&mut app, &current);
    let store = app.scan.metadata_store_handle();
    // An older scan can still dispatch after its checkout leaves the new tree.
    let generation = store
        .lock()
        .map_err(|error| anyhow::anyhow!("{error}"))?
        .next_generation(&retired);
    let snapshot = metadata(&retired);
    app.handle_bg_msg(BackgroundMsg::CargoMetadata {
        workspace_root: retired.clone(),
        generation,
        result: Ok(snapshot),
    });
    let guard = store.lock().map_err(|error| anyhow::anyhow!("{error}"))?;
    assert!(
        matches!(guard.get(&retired), CachedWorkspaceMetadata::NotCached),
        "late replies cannot recreate an owner"
    );
    assert!(!guard.dispatch_generations.contains_key(&retired));
    drop(guard);
    Ok(())
}

#[test]
fn recreated_checkout_rejects_its_previous_lifetime_stamp() -> anyhow::Result<()> {
    let mut app = test_support::make_app(&[]);
    let root = AbsolutePath::from("/tmp/test/metadata-retention/recreated");
    let other = AbsolutePath::from("/tmp/test/metadata-retention/other");
    replace_checkout(&mut app, &root);
    let store = app.scan.metadata_store_handle();
    let old_generation = store
        .lock()
        .map_err(|error| anyhow::anyhow!("{error}"))?
        .next_generation(&root);
    replace_checkout(&mut app, &other);
    replace_checkout(&mut app, &root);
    let mut guard = store.lock().map_err(|error| anyhow::anyhow!("{error}"))?;
    let generation = guard.next_generation(&root);
    assert!(generation > old_generation);
    assert_eq!(
        guard.dispatch_freshness(&root, old_generation),
        DispatchFreshness::Stale
    );
    assert_eq!(
        guard.dispatch_freshness(&root, generation),
        DispatchFreshness::Current
    );
    assert!(
        matches!(guard.get(&root), CachedWorkspaceMetadata::NotCached),
        "recreated checkout has no metadata yet"
    );
    drop(guard);
    Ok(())
}

#[test]
fn rescans_keep_workspace_member_measurements_until_the_owner_leaves() {
    let root = AbsolutePath::from("/tmp/test/source-retention/workspace");
    let member = AbsolutePath::from("/tmp/test/source-retention/workspace/member");
    let workspace = RootItem::Rust(RustProject::Workspace(Workspace {
        path: root,
        groups: vec![crate::project::MemberGroup::Inline {
            members: vec![crate::project::Package {
                path: member.clone(),
                ..Default::default()
            }],
        }],
        ..Default::default()
    }));
    let mut app = test_support::make_app(std::slice::from_ref(&workspace));
    app.scan
        .source_measurements
        .observe_test_owner_for_test(&member);
    app.handle_bg_msg(BackgroundMsg::ScanResult {
        projects:     vec![workspace],
        disk_entries: Vec::new(),
    });
    assert!(
        app.scan
            .source_measurements
            .has_test_owner_for_test(&member),
        "workspace members still own their source counts after rescan"
    );
    app.handle_bg_msg(BackgroundMsg::ScanResult {
        projects:     Vec::new(),
        disk_entries: Vec::new(),
    });
    assert!(
        !app.scan
            .source_measurements
            .has_test_owner_for_test(&member)
    );
}

#[test]
fn rescans_keep_discovered_submodule_measurements_before_repo_info_arrives() {
    let root = AbsolutePath::from("/tmp/test/source-retention/parent");
    let submodule = AbsolutePath::from("/tmp/test/source-retention/parent/submodule");
    let project = test_support::make_package("parent", root.as_path());
    let mut app = test_support::make_app(std::slice::from_ref(&project));
    app.scan
        .source_measurements
        .observe_test_owner_for_test(&submodule);
    app.handle_bg_msg(BackgroundMsg::ScanResult {
        projects:     vec![project.clone()],
        disk_entries: vec![
            ("parent".to_string(), root.clone()),
            ("submodule".to_string(), submodule.clone()),
        ],
    });
    assert!(
        app.scan
            .source_measurements
            .has_test_owner_for_test(&submodule)
    );
    app.handle_bg_msg(BackgroundMsg::ScanResult {
        projects:     vec![project],
        disk_entries: vec![("parent".to_string(), root)],
    });
    assert!(
        !app.scan
            .source_measurements
            .has_test_owner_for_test(&submodule)
    );
}

#[test]
fn late_startup_layout_registers_no_submodules_for_a_removed_project() -> std::io::Result<()> {
    let scratch = tempfile::tempdir()?;
    std::fs::create_dir(scratch.path().join(GIT_DIR))?;
    std::fs::write(
        scratch.path().join(".gitmodules"),
        "[submodule \"child\"]\n\tpath = child\n\turl = https://example.com/child\n",
    )?;
    let removed = AbsolutePath::from(scratch.path());
    let child = AbsolutePath::from(scratch.path().join("child"));
    let layout = ProjectGitLayout::read(removed.as_path());
    let mut app = test_support::make_app(&[]);
    app.handle_bg_msg(BackgroundMsg::StartupGitLayouts {
        layouts: vec![(removed.clone(), layout)],
    });
    assert!(
        app.startup.details_declared.seen.contains(&removed),
        "a project that left the list must not hold startup open"
    );
    assert!(
        !app.scan
            .source_measurements
            .has_submodule_owner_for_test(&child),
        "a layout for a project that left the list must not restore its submodules"
    );
    Ok(())
}
