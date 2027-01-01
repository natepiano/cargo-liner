use std::fs;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use cargo_metadata::PackageId;
use cargo_metadata::TargetKind;
use cargo_metadata::semver::Version;
use crossterm::event::Event;
use crossterm::event::KeyCode;
use crossterm::event::KeyEvent;
use crossterm::event::KeyModifiers;
use ratatui::buffer::Buffer;
use tempfile::TempDir;
use tui_pane::ColorMode;

use crate::project::AbsolutePath;
use crate::project::Cargo;
use crate::project::ManifestDescription;
use crate::project::ManifestFingerprint;
use crate::project::ManifestHomepage;
use crate::project::ManifestLicense;
use crate::project::ManifestRepository;
use crate::project::Package;
use crate::project::PackageDeclaredName;
use crate::project::PackageRecord;
use crate::project::PublishPolicy;
use crate::project::RootItem;
use crate::project::RustProject;
use crate::project::TargetRecord;
use crate::project::TargetSizeMeasurement;
use crate::project::Visibility;
use crate::project::Workspace;
use crate::project::WorkspaceMetadata;
use crate::scan::BackgroundMsg;
use crate::tui::app::App;
use crate::tui::finder;
use crate::tui::finder::FinderTarget;
use crate::tui::input;
use crate::tui::keymap::FinderAction;
use crate::tui::keymap::TargetsAction;
use crate::tui::panes;
use crate::tui::panes::PaneId;
use crate::tui::state::inflight::OwnedRunActivity;
use crate::tui::terminal;
use crate::tui::test_support;

/// The bin targets a fixture package declares.
#[derive(Clone, Copy)]
pub(super) enum FixtureBinaries {
    /// One `src/main.rs` binary named for the package.
    PackageNamed,
    /// `src/bin/<name>.rs` binaries, none named for the package.
    Named(&'static [&'static str]),
}

pub(super) struct TargetFixture {
    pub(super) app:     App,
    pub(super) root:    PathBuf,
    pub(super) owners:  Vec<PathBuf>,
    pub(super) scratch: TempDir,
}

impl TargetFixture {
    pub(super) fn new(workspace: bool) -> anyhow::Result<Self> {
        Self::with_binaries(workspace, FixtureBinaries::PackageNamed)
    }

    pub(super) fn with_binaries(
        workspace: bool,
        binaries: FixtureBinaries,
    ) -> anyhow::Result<Self> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path().join("project");
        let names = if workspace {
            vec!["alpha", "zeta"]
        } else {
            vec!["demo"]
        };
        let owners: Vec<_> = names
            .iter()
            .map(|name| {
                if workspace {
                    root.join(name)
                } else {
                    root.clone()
                }
            })
            .collect();
        let records = owners
            .iter()
            .zip(&names)
            .map(|(path, name)| package_record_with_binaries(path, name, binaries))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let packages: Vec<_> = owners
            .iter()
            .zip(&records)
            .map(|(path, record)| package(path, record))
            .collect();
        let items = if workspace {
            fs::write(
                root.join("Cargo.toml"),
                "[workspace]\nmembers = [\"alpha\", \"zeta\"]\n",
            )?;
            let mut items = vec![RootItem::Rust(RustProject::Workspace(Workspace {
                path: AbsolutePath::from(root.as_path()),
                ..Workspace::default()
            }))];
            items.extend(
                packages
                    .into_iter()
                    .map(|package| RootItem::Rust(RustProject::Package(package))),
            );
            items
        } else {
            vec![RootItem::Rust(RustProject::Package(packages[0].clone()))]
        };
        let mut app = test_support::make_app(&items);
        app.scan
            .metadata_store_handle()
            .lock()
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .upsert(WorkspaceMetadata {
                declared_checkout_root:   AbsolutePath::from(root.as_path()),
                target_directory:         AbsolutePath::from(root.join("target")),
                packages:                 records
                    .into_iter()
                    .map(|record| {
                        (
                            PackageId {
                                repr: record.name.clone(),
                            },
                            record,
                        )
                    })
                    .collect(),
                fingerprint:              ManifestFingerprint::capture(&root)?,
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            });
        app.ensure_detail_cached();
        Ok(Self {
            app,
            root,
            owners,
            scratch,
        })
    }

    pub(super) fn disk_reply(&mut self, owner: usize, bytes: u64) -> anyhow::Result<()> {
        send(
            &mut self.app,
            BackgroundMsg::DiskUsage {
                path: AbsolutePath::from(self.owners[owner].as_path()),
                bytes,
            },
        )
    }

    pub(super) fn delete(&mut self, owner: usize) -> anyhow::Result<()> {
        fs::remove_dir_all(&self.owners[owner])?;
        self.disk_reply(owner, 0)
    }
}

pub(super) fn package_record(path: &Path, name: &str) -> anyhow::Result<PackageRecord> {
    package_record_with_binaries(path, name, FixtureBinaries::PackageNamed)
}

fn package_record_with_binaries(
    path: &Path,
    name: &str,
    binaries: FixtureBinaries,
) -> anyhow::Result<PackageRecord> {
    let targets = match binaries {
        FixtureBinaries::PackageNamed => {
            fs::create_dir_all(path.join("src"))?;
            fs::write(path.join("src/main.rs"), "fn main() {}")?;
            vec![(name.to_string(), path.join("src/main.rs"))]
        },
        FixtureBinaries::Named(binary_names) => {
            fs::create_dir_all(path.join("src/bin"))?;
            binary_names
                .iter()
                .map(|binary_name| {
                    let src_path = path.join(format!("src/bin/{binary_name}.rs"));
                    fs::write(&src_path, "fn main() {}")?;
                    Ok(((*binary_name).to_string(), src_path))
                })
                .collect::<anyhow::Result<Vec<_>>>()?
        },
    };
    fs::write(
        path.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
    )?;
    Ok(PackageRecord {
        name:          name.to_string(),
        version:       Version::new(0, 1, 0),
        edition:       "2024".to_string(),
        description:   ManifestDescription::Unreported,
        license:       ManifestLicense::Unreported,
        homepage:      ManifestHomepage::Unreported,
        repository:    ManifestRepository::Unreported,
        manifest_path: AbsolutePath::from(path.join("Cargo.toml")),
        targets:       targets
            .into_iter()
            .map(|(target_name, src_path)| TargetRecord {
                name:              target_name,
                kinds:             vec![TargetKind::Bin],
                src_path:          AbsolutePath::from(src_path),
                required_features: Vec::new(),
            })
            .collect(),
        publish:       PublishPolicy::Never,
    })
}

fn package(path: &Path, record: &PackageRecord) -> Package {
    let mut package = Package {
        path: AbsolutePath::from(path),
        name: PackageDeclaredName::Named(record.name.clone()),
        ..Package::default()
    };
    package.cargo = Cargo::from(record);
    package
}

pub(super) fn send(app: &mut App, message: BackgroundMsg) -> anyhow::Result<()> {
    app.background.background_sender().send(message)?;
    app.poll_background();
    Ok(())
}

pub(super) fn enter(app: &mut App) {
    input::handle_event(
        app,
        &Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    );
}

pub(super) fn target_text(app: &mut App) -> anyhow::Result<String> {
    Ok(test_support::rows(&test_support::draw_pane(app, PaneId::Targets, 70)?).join("\n"))
}

#[test]
fn a_queued_target_cannot_start_after_its_owner_becomes_deleted() -> anyhow::Result<()> {
    let mut fixture = TargetFixture::new(true)?;
    fixture.app.set_focus_to_pane(PaneId::Targets);
    let buffer = test_support::draw_ui(&mut fixture.app, 160)?;
    let targets = fixture.app.panes.tiled_layout.area(PaneId::Targets);
    test_support::find_text_cell(&buffer, targets, "alpha").context("live owner target")?;
    enter(&mut fixture.app);
    fixture
        .app
        .project_list
        .at_path_mut(&fixture.owners[0])
        .expect_found("the owning package")
        .visibility = Visibility::Deleted;
    terminal::start_queued_target_for_test(&mut fixture.app);
    assert_eq!(
        fixture.app.inflight.owned_run().activity(),
        OwnedRunActivity::Inactive
    );
    assert!(matches!(
        fixture.app.inflight.owned_run_termination(),
        crate::tui::state::OwnedRunTermination::NotRunning
    ));
    assert_eq!(
        fixture.app.inflight.example_output(),
        &["Failed to start: target owner is Deleted"]
    );
    assert!(matches!(
        fixture.app.inflight.begin_owned_run_launch(),
        crate::tui::state::OwnedRunLaunchStart::NotQueued
    ));
    Ok(())
}

#[test]
fn binaries_named_apart_from_the_package_draw_rows_and_run_by_name() -> anyhow::Result<()> {
    let mut fixture =
        TargetFixture::with_binaries(false, FixtureBinaries::Named(&["serve", "migrate"]))?;
    fixture.app.set_focus_to_pane(PaneId::Targets);
    let text = target_text(&mut fixture.app)?;
    assert!(!text.contains("No Targets"), "{text}");
    assert!(text.contains("migrate") && text.contains("serve"), "{text}");
    enter(&mut fixture.app);
    let pending_example_run = fixture
        .app
        .inflight
        .take_pending_example_run()
        .context("first binary run")?;
    assert_eq!(pending_example_run.target_name, "migrate");
    assert!(matches!(
        pending_example_run.run_target_kind,
        panes::RunTargetKind::Binary
    ));
    Ok(())
}

#[test]
fn finder_offers_each_binary_by_name_and_selects_its_row() -> anyhow::Result<()> {
    let mut fixture =
        TargetFixture::with_binaries(false, FixtureBinaries::Named(&["serve", "migrate"]))?;
    input::open_finder(&mut fixture.app);
    let binary_names: Vec<_> = fixture
        .app
        .project_list
        .finder
        .index
        .iter()
        .filter_map(|item| match &item.target {
            FinderTarget::Binary { name } => Some((item.display_name.as_str(), name.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(binary_names, [("migrate", "migrate"), ("serve", "serve")]);
    let item = fixture
        .app
        .project_list
        .finder
        .index
        .iter()
        .position(|item| matches!(&item.target, FinderTarget::Binary { name } if name == "serve"))
        .context("indexed serve binary")?;
    fixture.app.project_list.finder.results = vec![item];
    finder::dispatch_finder_action(FinderAction::Activate, &mut fixture.app);
    assert!(fixture.app.focus_is(PaneId::Targets));
    let text = target_text(&mut fixture.app)?;
    assert!(text.contains("migrate") && text.contains("serve"), "{text}");
    enter(&mut fixture.app);
    let pending_example_run = fixture
        .app
        .inflight
        .take_pending_example_run()
        .context("selected binary run")?;
    assert_eq!(pending_example_run.target_name, "serve");
    Ok(())
}

#[test]
fn finder_target_selection_uses_the_selected_owner_and_holds_deleted_targets() -> anyhow::Result<()>
{
    let mut fixture = TargetFixture::new(true)?;
    input::open_finder(&mut fixture.app);
    let item = fixture
        .app
        .project_list
        .finder
        .index
        .iter()
        .position(|item| matches!(&item.target, FinderTarget::Binary { name } if name == "zeta"))
        .context("indexed member target")?;
    fixture.app.project_list.finder.results = vec![item];
    finder::dispatch_finder_action(FinderAction::Activate, &mut fixture.app);
    let text = target_text(&mut fixture.app)?;
    assert!(text.contains("zeta"));
    assert!(!text.contains("alpha"));
    assert_eq!(
        fixture.app.project_list.selected_project_path(),
        Some(fixture.owners[1].as_path())
    );
    input::open_finder(&mut fixture.app);
    let item = fixture
        .app
        .project_list
        .finder
        .index
        .iter()
        .position(|item| matches!(&item.target, FinderTarget::Binary { name } if name == "zeta"))
        .context("saved member target")?;
    fixture.app.project_list.finder.results = vec![item];
    fixture.delete(1)?;
    finder::dispatch_finder_action(FinderAction::Activate, &mut fixture.app);
    assert!(!target_text(&mut fixture.app)?.contains("zeta"));
    assert!(!fixture.app.is_pane_tabbable(PaneId::Targets));
    panes::dispatch_targets_action(TargetsAction::ReleaseBuild, &mut fixture.app);
    assert!(fixture.app.inflight.take_pending_example_run().is_none());
    Ok(())
}

fn assert_one_focused_border(app: &App, buffer: &Buffer) {
    let focused = [
        PaneId::ProjectList,
        PaneId::Package,
        PaneId::Git,
        PaneId::Lang,
        PaneId::Cpu,
        PaneId::Targets,
        PaneId::Lints,
        PaneId::CiRuns,
        PaneId::Output,
    ]
    .into_iter()
    .filter(|pane| {
        let area = app.panes.tiled_layout.area(*pane);
        !area.is_empty() && (area.x..area.right()).any(|x| buffer[(x, area.y)].symbol() == "━")
    })
    .collect::<Vec<_>>();
    assert_eq!(focused, vec![app.focused_pane_id()]);
}

#[test]
fn deleting_the_last_target_moves_focus_to_a_drawn_pane() -> anyhow::Result<()> {
    let mut fixture = TargetFixture::new(false)?;
    fixture.app.framework.color_mode = ColorMode::NoColor;
    fixture.app.set_focus_to_pane(PaneId::Targets);
    test_support::draw_ui(&mut fixture.app, 160)?;
    fixture.delete(0)?;
    let buffer = test_support::draw_ui(&mut fixture.app, 160)?;
    assert_ne!(fixture.app.focused_pane_id(), PaneId::Targets);
    assert_one_focused_border(&fixture.app, &buffer);
    Ok(())
}

#[test]
fn hidden_output_with_no_target_moves_focus_to_a_drawn_pane() -> anyhow::Result<()> {
    let mut fixture = TargetFixture::new(false)?;
    fixture.app.framework.color_mode = ColorMode::NoColor;
    fixture.delete(0)?;
    fixture.app.set_focus_to_pane(PaneId::Output);
    let buffer = test_support::draw_ui(&mut fixture.app, 160)?;
    assert_ne!(fixture.app.focused_pane_id(), PaneId::Targets);
    assert_ne!(fixture.app.focused_pane_id(), PaneId::Output);
    assert_one_focused_border(&fixture.app, &buffer);
    Ok(())
}

#[test]
fn a_live_workspace_target_keeps_focus_after_another_owner_is_deleted() -> anyhow::Result<()> {
    let mut fixture = TargetFixture::new(true)?;
    fixture.app.framework.color_mode = ColorMode::NoColor;
    fixture.app.set_focus_to_pane(PaneId::Targets);
    test_support::draw_ui(&mut fixture.app, 160)?;
    fixture.delete(0)?;
    let buffer = test_support::draw_ui(&mut fixture.app, 160)?;
    assert_eq!(fixture.app.focused_pane_id(), PaneId::Targets);
    let area = fixture.app.panes.tiled_layout.area(PaneId::Targets);
    test_support::find_text_cell(&buffer, area, "zeta").context("live target")?;
    assert_one_focused_border(&fixture.app, &buffer);
    Ok(())
}
