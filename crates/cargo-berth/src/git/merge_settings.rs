//! The settings of one checkout that can change the answer of a merge.
//!
//! [`MergeSettings`] holds each input that can change the answer, with the [`AnswerForm`] of this
//! program. If one of them has no cheap and certain value, the read gives [`UncertainSetting`].

use std::collections::BTreeSet;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::fs::Metadata;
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
use gix::config::Source;
use gix::config::file::SectionRef;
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
use super::constants::UNUSED_LOG_OVERRIDES;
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
    let mut inputs = SettingInputs::for_log();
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

#[derive(Default, Eq, PartialEq)]
enum AnswerKind {
    #[default]
    Merge,
    Log,
}

/// The name and the content of each setting, in one stable order.
#[derive(Default)]
struct SettingInputs {
    entries: Vec<(PathBuf, BString)>,
    kind:    AnswerKind,
}

impl SettingInputs {
    const fn for_log() -> Self {
        Self {
            entries: Vec::new(),
            kind:    AnswerKind::Log,
        }
    }

    fn digest(&self) -> [u8; 32] { Sha256::digest(format!("{:?}", self.entries).as_bytes()).into() }

    fn add(&mut self, name: impl Into<PathBuf>, content: impl Into<Vec<u8>>) {
        self.entries.push((name.into(), content.into().into()));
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
        self.add_program(&program)?;
        Ok(program)
    }

    fn add_program(&mut self, path: &Path) -> Result<(), UncertainSetting> {
        let program = GitProgram::resolve(path)?;
        let identity = match self.kind {
            AnswerKind::Merge => program,
            AnswerKind::Log => program.log_identity(),
        };
        let metadata = identity.metadata;
        self.add(
            identity.resolved,
            format!(
                "{} {} {} {}",
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec()
            ),
        );
        Ok(())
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
            if UNRELATED_SECTIONS.contains(&name.as_str()) {
                continue;
            }
            if self.kind == AnswerKind::Log && section.meta().source == Source::EnvOverride {
                self.log_override(&name, &section)?;
            } else {
                self.add(name, section.to_bstring());
            }
        }
        if uses_git_dir {
            // Older versions could save a linked worktree answer with the same sections.
            self.add("includeIf gitdir", "main checkout");
        }
        Ok(())
    }

    fn log_override(
        &mut self,
        name: &str,
        section: &SectionRef<'_>,
    ) -> Result<(), UncertainSetting> {
        let subsection = section
            .header()
            .subsection_name()
            .map(|value| value.to_str())
            .transpose()
            .map_err(|_| UncertainSetting)?;
        if !UNUSED_LOG_OVERRIDES
            .iter()
            .any(|&(group, sub, _)| group == name && sub == subsection)
        {
            self.add(name, section.to_bstring());
            return Ok(());
        }
        // gix escapes newlines in values. Keep each original line with its comment and spacing.
        let bytes = section.to_bstring();
        let mut lines = bytes.as_slice().split_inclusive(|&byte| byte == b'\n');
        let header = lines.next().ok_or(UncertainSetting)?;
        let mut kept = Vec::new();
        for key in section.body().value_names() {
            let line = lines.next().ok_or(UncertainSetting)?;
            if !UNUSED_LOG_OVERRIDES.contains(&(name, subsection, key.as_str())) {
                if kept.is_empty() {
                    kept.extend_from_slice(header);
                }
                kept.extend_from_slice(line);
            }
        }
        if lines.next().is_some() {
            return Err(UncertainSetting);
        }
        if !kept.is_empty() {
            self.add(name, kept);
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

fn check_binary(path: &Path) -> Result<(), UncertainSetting> {
    let mut start = [0; SCRIPT_START.len()];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .map_err(|_| UncertainSetting)?;
    if start == SCRIPT_START {
        return Err(UncertainSetting);
    }
    Ok(())
}

struct GitProgram {
    resolved: PathBuf,
    metadata: Metadata,
}

impl GitProgram {
    fn resolve(path: &Path) -> Result<Self, UncertainSetting> {
        let resolved = fs::canonicalize(path).map_err(|_| UncertainSetting)?;
        check_binary(&resolved)?;
        let metadata = fs::metadata(&resolved).map_err(|_| UncertainSetting)?;
        Ok(Self { resolved, metadata })
    }

    /// Git puts its own command directory first in PATH for a hook.
    fn log_identity(self) -> Self {
        if self.resolved.ends_with("libexec/git-core/git")
            && let Some(prefix) = self.resolved.ancestors().nth(3)
            && let Ok(resolved) = fs::canonicalize(prefix.join("bin/git"))
            && let Ok(metadata) = fs::metadata(&resolved)
            && metadata.is_file()
            && metadata.len() == self.metadata.len()
            && metadata.mtime() == self.metadata.mtime()
            && metadata.mtime_nsec() == self.metadata.mtime_nsec()
            && check_binary(&resolved).is_ok()
        {
            return Self { resolved, metadata };
        }
        self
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
    use std::env;
    use std::fmt::Write as _;
    use std::fs;
    use std::fs::File;
    use std::os::unix::fs as unix_fs;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::Path;
    use std::path::PathBuf;
    use std::time::Duration;
    use std::time::SystemTime;

    use gix::bstr::BString;
    use gix::bstr::ByteSlice as _;
    use sha2::Digest as _;
    use sha2::Sha256;

    use super::AnswerForm;
    use super::MergeSettings;
    use super::SettingInputs;
    use super::UNRELATED_SECTIONS;
    use super::UncertainSetting;
    use super::read;
    use super::read::RepositoryRead;
    use crate::git::constants::EXECUTE_PERMISSION_BITS;
    use crate::git::constants::GIT_BINARY;
    use crate::git::constants::HISTORY_LOG_DIRECTORY;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::reachability::MergeTreeMessages;
    use crate::git::saved_log::SavedLog;
    use crate::git::saved_log::SavedReply;
    use crate::git::slow_log_fixture;
    use crate::git::timing::LogSave;

    #[test]
    fn hook_and_agent_share_only_the_log_name() -> FixtureResult {
        const NAME: &str = "hook_and_agent_share_only_the_log_name";
        const ROOT: &str = "CARGO_BERTH_LOG_CHECKOUT";
        const OVERRIDES: [(&str, &str); 10] = [
            ("GIT_AUTHOR_NAME", "Hook"),
            ("GIT_AUTHOR_EMAIL", "hook@example.com"),
            ("GIT_COMMITTER_NAME", "Writer"),
            ("GIT_COMMITTER_EMAIL", "writer@example.com"),
            ("GIT_AUTHOR_DATE", "2024-01-01T00:00:00Z"),
            ("GIT_COMMITTER_DATE", "2024-01-02T00:00:00Z"),
            ("GIT_EDITOR", "vi"),
            ("EDITOR", "ed"),
            ("VISUAL", "vim"),
            ("TERM", "xterm"),
        ];
        slow_log_fixture::with_slow_logs(NAME, || {
            let Some(path) = env::var_os(ROOT) else {
                let fixture = PatchEquivalenceFixture::new()?;
                for count in [0, 1, OVERRIDES.len()] {
                    slow_log_fixture::run_child(NAME, |command| {
                        command
                            .env(ROOT, fixture.root())
                            .env("GIT_SSH_COMMAND", "ssh");
                        for (index, (key, value)) in OVERRIDES.into_iter().enumerate() {
                            if index < count {
                                command.env(key, value);
                            } else {
                                command.env_remove(key);
                            }
                        }
                    })?;
                }
                return Ok(());
            };
            let root = PathBuf::from(path);
            let arguments = ["log", "--format=%H", "refs/heads/main", "--"].map(str::to_owned);
            let log = SavedLog::prepare(&root, &arguments).ok_or("no log name")?;
            let merge = MergeSettings::present(&root).map_err(|_| "no merge name")?;
            if env::var_os("GIT_AUTHOR_NAME").is_none() {
                assert!(matches!(log.save(&merge.0), LogSave::Saved));
            } else {
                let SavedReply::Found(reply) = log.reply(&root) else {
                    return Err("the hook selected another log name".into());
                };
                assert_ne!(reply.output.stdout, merge.0);
            }
            check_original_names(&root, &merge)
        })
    }

    // Rebuild the original entries without the program selector or digest under test.
    fn check_original_names(root: &Path, merge: &MergeSettings) -> FixtureResult {
        let RepositoryRead::InProcess(repository) = read::open(root)? else {
            return Err("no repository".into());
        };
        let program = env::split_paths(&env::var_os("PATH").ok_or("no PATH")?)
            .map(|directory| directory.join(GIT_BINARY))
            .find(|path| {
                path.metadata()
                    .is_ok_and(|file| file.is_file() && file.mode() & EXECUTE_PERMISSION_BITS != 0)
            })
            .ok_or("no Git program")?;
        let resolved = program.canonicalize()?;
        let file = resolved.metadata()?;
        let identity = format!(
            "{} {} {} {}",
            file.ino(),
            file.len(),
            file.mtime(),
            file.mtime_nsec()
        );
        let mut entries = vec![(resolved, BString::from(identity))];
        for section in repository.config_snapshot().plumbing().sections() {
            let name = section.header().name().to_str()?.to_ascii_lowercase();
            if !UNRELATED_SECTIONS.contains(&name.as_str()) {
                entries.push((name.into(), section.to_bstring()));
            }
        }
        if env::var_os("GIT_AUTHOR_NAME").is_none() {
            let mut question = Sha256::new();
            question.update(1_u32.to_le_bytes());
            question.update(Sha256::digest(format!("{entries:?}")));
            let head = repository.head_id()?.to_string();
            for argument in ["log", "--format=%H", &head, "--"] {
                question.update(argument.len().to_le_bytes());
                question.update(argument.as_bytes());
            }
            let mut name = String::new();
            for byte in question.finalize() {
                write!(name, "{byte:02x}")?;
            }
            assert!(
                repository
                    .common_dir()
                    .join(HISTORY_LOG_DIRECTORY)
                    .join(name)
                    .is_file()
            );
        }

        let form = AnswerForm::PRESENT;
        let mut original = vec![
            (
                PathBuf::from("answer version"),
                BString::from(form.version.to_string()),
            ),
            (
                PathBuf::from("arguments"),
                BString::from(form.arguments.join(" ")),
            ),
        ];
        original.extend(entries);
        // The fixture has no attributes in its index or checkout.
        let user = super::user_attributes().ok_or("user attributes")?;
        for path in super::installation_directories(&program)
            .into_iter()
            .map(|directory| directory.join("etc/gitattributes"))
            .chain([user, repository.common_dir().join("info/attributes")])
        {
            if path.try_exists()? {
                let bytes = fs::read(&path)?;
                original.push((path, bytes.into()));
            }
        }
        let digest: [u8; 32] = Sha256::digest(format!("{original:?}")).into();
        assert_eq!(merge, &MergeSettings(digest));
        Ok(())
    }

    #[test]
    fn only_matching_installed_binaries_share_the_log_name() -> FixtureResult {
        let folder = tempfile::tempdir()?;
        let root = folder.path().canonicalize()?;
        fs::create_dir(root.join("bin"))?;
        fs::create_dir_all(root.join("libexec/git-core"))?;
        let binary = root.join("bin/git");
        let hook = root.join("libexec/git-core/git");
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(100);
        fs::write(&hook, b"data")?;
        File::open(&hook)?.set_modified(time)?;
        let name = |path: &Path| -> FixtureResult<[u8; 32]> {
            let mut inputs = SettingInputs::for_log();
            inputs.add_program(path).map_err(|_| "no Git program")?;
            Ok(inputs.digest())
        };
        let original = name(&hook)?;
        fs::copy(&hook, &binary)?;
        File::open(&binary)?.set_modified(time)?;
        let installed = name(&binary)?;
        assert_ne!(original, installed);
        assert_eq!(name(&hook)?, installed);
        let mut merge = SettingInputs::default();
        merge.add_program(&hook).map_err(|_| "no hook program")?;
        assert_eq!(merge.digest(), original);
        let target = root.join("installed-git");
        fs::rename(&binary, &target)?;
        unix_fs::symlink(&target, &binary)?;
        assert_eq!(name(&hook)?, name(&target)?);
        File::open(&binary)?.set_modified(time + Duration::from_secs(1))?;
        assert_eq!(name(&hook)?, original);
        let precise = time + Duration::from_nanos(1);
        File::open(&binary)?.set_modified(precise)?;
        if binary.metadata()?.modified()? == precise {
            assert_eq!(name(&hook)?, original);
        }
        for bytes in [b"extra".as_slice(), b"#!sh"] {
            fs::write(&binary, bytes)?;
            File::open(&binary)?.set_modified(time)?;
            assert_eq!(name(&hook)?, original);
        }
        fs::remove_file(binary)?;
        assert_eq!(name(&hook)?, original);
        Ok(())
    }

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
