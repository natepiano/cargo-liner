//! The settings of one checkout that can change the answer of a merge.
//!
//! [`MergeSettings`] holds each input that can change the answer, with the [`AnswerForm`] of this
//! program. If one of them has no cheap and certain value, the read gives [`UncertainSetting`].

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::path::PathBuf;

use gix::Repository;
use gix::bstr::BString;
use gix::bstr::ByteSlice as _;
use gix::config::File;
use gix::index::entry::Mode;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;

use super::constants::ANSWER_VERSION;
use super::constants::ATTRIBUTES_FILE;
use super::constants::DEVELOPER_TOOLS_GIT;
use super::constants::EXECUTE_PERMISSION_BITS;
use super::constants::GIT_ATTRIBUTES_FILE_KEY;
use super::constants::GIT_ATTRIBUTES_TREE_KEY;
use super::constants::GIT_BINARY;
use super::constants::GIT_MERGE_RENORMALIZE_KEY;
use super::constants::LOG_PATHSPEC_ENVIRONMENT;
use super::constants::SCRIPT_START;
use super::constants::UNCERTAIN_ATTRIBUTE_ENVIRONMENT;
use super::constants::UNCERTAIN_ENVIRONMENT;
use super::constants::UNCERTAIN_LOG_ENVIRONMENT;
use super::constants::UNRELATED_SECTIONS;
use super::reachability::BranchMergeSession;
use super::read;
use super::read::RepositoryRead;

/// A setting has no cheap and certain value, so an answer that depends on it is not saved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct UncertainSetting;

/// A digest of the [`AnswerForm`], the Git program, the configuration and the attributes that one
/// checkout merges with.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(super) struct MergeSettings(pub(super) [u8; 32]);

impl MergeSettings {
    pub(super) fn present(checkout: &Path) -> Result<Self, UncertainSetting> {
        Self::read(checkout, AnswerForm::PRESENT)
    }

    fn read(checkout: &Path, answer_form: AnswerForm) -> Result<Self, UncertainSetting> {
        if UNCERTAIN_ENVIRONMENT
            .iter()
            .any(|name| env::var_os(name).is_some())
        {
            return Err(UncertainSetting);
        }
        let Ok(RepositoryRead::InProcess(repository)) = read::open(checkout) else {
            return Err(UncertainSetting);
        };
        // The shallow file and the graft file change the merge base and not the commits.
        let Ok(RepositoryRead::InProcess(())) = read::history_overrides(&repository) else {
            return Err(UncertainSetting);
        };
        let mut setting_inputs = SettingInputs::default();
        setting_inputs.answer_form(answer_form);
        let program = setting_inputs.git_program()?;
        setting_inputs.repository_configuration(&repository)?;
        for directory in installation_directories(&program) {
            let file = directory.join("etc/gitattributes");
            setting_inputs.attributes(&file, &file)?;
        }
        let file = user_attributes().ok_or(UncertainSetting)?;
        setting_inputs.attributes(&file, &file)?;
        let file = repository.common_dir().join("info/attributes");
        setting_inputs.attributes(&file, &file)?;
        let index = repository.index_or_empty().map_err(|_| UncertainSetting)?;
        let mut folders = BTreeSet::new();
        for entry in index.entries() {
            // A submodule merge reads another repository, and a sparse folder hides its files.
            if entry.mode == Mode::COMMIT || entry.mode == Mode::DIR {
                return Err(UncertainSetting);
            }
            let path = Path::new(OsStr::from_bytes(entry.path(&index)));
            if path.file_name() == Some(OsStr::new(ATTRIBUTES_FILE)) {
                setting_inputs.add(Path::new("/index").join(path), entry.id.as_bytes());
            }
            for folder in path.ancestors().skip(1) {
                if !folders.insert(folder) {
                    break;
                }
            }
        }
        for folder in folders {
            // The relative name lets two checkouts with the same settings share an answer.
            let file = folder.join(ATTRIBUTES_FILE);
            setting_inputs.attributes(&file, &checkout.join(&file))?;
        }
        Ok(Self(setting_inputs.digest()))
    }
}

/// A path log uses Git and its configuration without the merge drivers or their attributes.
pub(super) fn log_settings(repository: &Repository) -> Result<[u8; 32], UncertainSetting> {
    if UNCERTAIN_LOG_ENVIRONMENT
        .iter()
        .chain(&UNCERTAIN_ATTRIBUTE_ENVIRONMENT)
        .any(|name| env::var_os(name).is_some())
    {
        return Err(UncertainSetting);
    }
    let mut inputs = SettingInputs::default();
    inputs.git_program()?;
    inputs.repository_configuration(repository)?;
    for name in LOG_PATHSPEC_ENVIRONMENT {
        if let Some(value) = env::var_os(name) {
            inputs.add(name, value.as_bytes());
        }
    }
    Ok(inputs.digest())
}

/// How one version of cargo-berth asks for a merge and reads the answer.
#[derive(Clone, Copy)]
struct AnswerForm {
    arguments: [&'static str; 6],
    version:   u32,
}

impl AnswerForm {
    const PRESENT: Self = Self {
        arguments: BranchMergeSession::MESSAGES.arguments(),
        version:   ANSWER_VERSION,
    };
}

/// The name and the content of each setting, in one stable order.
#[derive(Default)]
struct SettingInputs(Vec<(PathBuf, BString)>);

impl SettingInputs {
    fn digest(&self) -> [u8; 32] { Sha256::digest(format!("{:?}", self.0).as_bytes()).into() }

    fn add(&mut self, name: impl Into<PathBuf>, content: impl Into<Vec<u8>>) {
        self.0.push((name.into(), content.into().into()));
    }

    fn answer_form(&mut self, answer_form: AnswerForm) {
        self.add("answer version", answer_form.version.to_string());
        self.add("arguments", answer_form.arguments.join(" "));
    }

    /// Find the Git program that a command starts, and use its file identity as the version.
    fn git_program(&mut self) -> Result<PathBuf, UncertainSetting> {
        let search_path = env::var_os("PATH").ok_or(UncertainSetting)?;
        let program = env::split_paths(&search_path)
            .map(|directory| directory.join(GIT_BINARY))
            .find(|program| {
                fs::metadata(program).is_ok_and(|metadata| {
                    metadata.is_file() && metadata.mode() & EXECUTE_PERMISSION_BITS != 0
                })
            })
            .ok_or(UncertainSetting)?;
        if !program.is_absolute()
            || (cfg!(target_os = "macos") && program == Path::new(DEVELOPER_TOOLS_GIT))
        {
            return Err(UncertainSetting);
        }
        let resolved = fs::canonicalize(&program).map_err(|_| UncertainSetting)?;
        let mut start = [0; SCRIPT_START.len()];
        fs::File::open(&resolved)
            .and_then(|mut file| file.read_exact(&mut start))
            .map_err(|_| UncertainSetting)?;
        if start == SCRIPT_START {
            return Err(UncertainSetting);
        }
        let metadata = fs::metadata(&resolved).map_err(|_| UncertainSetting)?;
        self.add(
            resolved,
            format!(
                "{} {} {} {}",
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec()
            ),
        );
        Ok(program)
    }

    fn repository_configuration(
        &mut self,
        repository: &Repository,
    ) -> Result<(), UncertainSetting> {
        self.configuration(
            repository.config_snapshot().plumbing(),
            repository.git_dir(),
            repository.common_dir(),
        )
    }

    /// Add each section that can change a merge or a path log.
    fn configuration(
        &mut self,
        configuration: &File,
        git_dir: &Path,
        common_dir: &Path,
    ) -> Result<(), UncertainSetting> {
        // `core.attributesFile` and `attr.tree` name content that can change alone, and
        // `merge.renormalize` starts the filter programs of the user.
        if configuration.string(GIT_ATTRIBUTES_FILE_KEY).is_some()
            || configuration.string(GIT_ATTRIBUTES_TREE_KEY).is_some()
            || configuration
                .boolean(GIT_MERGE_RENORMALIZE_KEY)
                .map_err(|_| UncertainSetting)?
                == Some(true)
        {
            return Err(UncertainSetting);
        }
        let mut uses_git_dir = false;
        for section in configuration.sections() {
            let header = section.header();
            let spelling = header.name().to_str().map_err(|_| UncertainSetting)?;
            let name = spelling.to_ascii_lowercase();
            // gix checks the exact spelling. Git can also find remote URLs in later files.
            if name == "include" && spelling != "include" {
                return Err(UncertainSetting);
            }
            if name == "includeif" {
                if spelling != "includeIf" {
                    return Err(UncertainSetting);
                }
                let condition = header.subsection_name().ok_or(UncertainSetting)?;
                if condition.starts_with(b"gitdir:") || condition.starts_with(b"gitdir/i:") {
                    // Git uses the private directory. gix uses the common directory.
                    if git_dir != common_dir {
                        return Err(UncertainSetting);
                    }
                    uses_git_dir = true;
                } else if !condition.starts_with(b"onbranch:") {
                    return Err(UncertainSetting);
                }
            }
            // A merge driver is a program of the user, and its answer can depend on anything.
            if name == "merge" && header.subsection_name().is_some() {
                return Err(UncertainSetting);
            }
            if !UNRELATED_SECTIONS.contains(&name.as_str()) {
                self.add(name, section.to_bstring());
            }
        }
        if uses_git_dir {
            // Older versions could save a linked worktree answer with the same sections.
            self.add("includeIf gitdir", "main checkout");
        }
        Ok(())
    }

    /// Add one attribute file. An absent file is one of the possible settings.
    fn attributes(&mut self, name: &Path, file: &Path) -> Result<(), UncertainSetting> {
        match fs::read(file) {
            Ok(content) => self.add(name, content),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {},
            Err(_) => return Err(UncertainSetting),
        }
        Ok(())
    }
}

/// The directories whose `etc` can hold the attribute file of the Git installation.
fn installation_directories(program: &Path) -> Vec<PathBuf> {
    let resolved = fs::canonicalize(program).unwrap_or_else(|_| program.to_owned());
    [program, &resolved]
        .into_iter()
        .filter_map(|program| program.parent()?.parent())
        .chain([Path::new("/")])
        .map(Path::to_owned)
        .collect()
}

/// The attribute file that Git reads for a user who names no other file.
fn user_attributes() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|directory| !directory.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|directory| directory.join("git/attributes"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::AnswerForm;
    use super::MergeSettings;
    use super::SettingInputs;
    use super::UncertainSetting;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::reachability::MergeTreeMessages;

    #[test]
    fn an_include_spelling_that_gix_skips_prevents_saving() -> FixtureResult {
        for section in [
            "Include",
            "includeif \"gitdir:/repo/\"",
            "includeIf \"unknown:main\"",
        ] {
            let config = format!("[{section}]\npath = settings\n").parse()?;
            assert_eq!(
                SettingInputs::default().configuration(
                    &config,
                    Path::new("/repo"),
                    Path::new("/repo")
                ),
                Err(UncertainSetting)
            );
        }
        Ok(())
    }

    #[test]
    fn an_include_that_depends_on_remote_urls_prevents_saving() -> FixtureResult {
        let config =
            "[includeIf \"hasconfig:remote.*.url:https://example.org/**\"]\npath = settings\n"
                .parse()?;
        assert_eq!(
            SettingInputs::default().configuration(&config, Path::new("/repo"), Path::new("/repo")),
            Err(UncertainSetting)
        );
        Ok(())
    }

    #[test]
    fn a_changed_call_or_reading_changes_the_settings() -> FixtureResult {
        let repository = PatchEquivalenceFixture::new()?;
        let root = repository.root();
        let present = MergeSettings::present(root);
        assert!(present.is_ok());
        for changed in [
            AnswerForm {
                arguments: MergeTreeMessages::Include.arguments(),
                ..AnswerForm::PRESENT
            },
            AnswerForm {
                version: AnswerForm::PRESENT.version + 1,
                ..AnswerForm::PRESENT
            },
        ] {
            let settings = MergeSettings::read(root, changed);
            assert!(settings.is_ok());
            assert_ne!(settings, present);
        }
        assert_eq!(MergeSettings::read(root, AnswerForm::PRESENT), present);
        Ok(())
    }
}
