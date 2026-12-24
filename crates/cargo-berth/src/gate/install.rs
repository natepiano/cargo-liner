//! Idempotent installation of every git hook managed by this crate.

use std::env;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;

use super::REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT;
use super::constants::CREATE_CONTEXT_REPLACEMENT;
use super::constants::CREATE_HOOK_DIRECTORY;
use super::constants::CREATE_REPLACEMENT;
use super::constants::INSPECT_CONTEXT_REPLACEMENT;
use super::constants::INSPECT_HOOK;
use super::constants::INSPECT_REPLACEMENT;
use super::constants::READ_CONTEXT;
use super::constants::READ_HOOK;
use super::constants::REPLACE_CONTEXT;
use super::constants::REPLACE_HOOK;
use super::constants::SET_CONTEXT_REPLACEMENT;
use super::constants::SET_HOOK;
use super::constants::SET_REPLACEMENT;
use super::constants::SYNC_CONTEXT_REPLACEMENT;
use super::constants::SYNC_REPLACEMENT;
use super::constants::WRITE_CONTEXT_REPLACEMENT;
use super::constants::WRITE_REPLACEMENT;
use super::permit::PENDING_BYPASS_FILE_PREFIX;
use super::permit::PENDING_BYPASS_FILE_SUFFIX;
use crate::git;
use crate::git::EXECUTE_PERMISSION_BITS;
use crate::git::GitError;
use crate::ledger::FileOperationError;
use crate::ledger::GATE_TARGETS_FILE_NAME;

const EXECUTABLE_PERMISSIONS: u32 = 0o755;
const REFERENCE_TRANSACTION_CONTEXT_FILE_NAME: &str = "cargo-berth-hook-context";
const POST_COMMIT_HOOK_NAME: &str = "post-commit";
const POST_COMMIT_MARKER: &str = "# cargo-berth managed hook: post-commit";
const REFERENCE_TRANSACTION_HOOK_NAME: &str = "reference-transaction";
const REFERENCE_TRANSACTION_MARKER: &str = "# cargo-berth managed hook: reference-transaction";
/// Carries the fingerprint of the template a managed `reference-transaction` hook was rendered
/// from, exported by that hook to the binary it starts.
///
/// A binary that finds its own fingerprint there knows the hook is current without reading it;
/// any other value, or none, sends it to compare the hook file with the script it would write.
const TEMPLATE_ENVIRONMENT: &str = "CARGO_BERTH_REFERENCE_TRANSACTION_TEMPLATE";
const FINGERPRINT_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FINGERPRINT_PRIME: u64 = 0x0100_0000_01b3;
/// Names a specific `cargo-berth` for a managed hook, ahead of the installed one.
///
/// The generated shell carries this name as its own literal; tests reach for it
/// through this constant, which `executable_resolution_reads_the_override_it_documents`
/// holds to the same spelling.
#[cfg(test)]
pub(super) const EXECUTABLE_ENVIRONMENT: &str = "CARGO_BERTH_EXECUTABLE";
/// Shell that names the `cargo-berth` a managed hook runs.
///
/// A hook outlives the build that installed it and is read by every checkout
/// sharing the repository, so the path is resolved when the hook runs rather
/// than written into the script. Baking one in pins the gate to a single
/// machine, and to a build directory that `cargo clean` or a removed worktree
/// silently empties; every managed hook fails open, so the gate would then be
/// absent rather than noisy. `CARGO_BERTH_EXECUTABLE` names a specific binary
/// for anyone exercising a build that is not the installed one.
const EXECUTABLE_RESOLUTION: &str = r#"cargo_berth_executable="${CARGO_BERTH_EXECUTABLE:-}"
if [ -z "$cargo_berth_executable" ]; then
    cargo_berth_executable=$(command -v cargo-berth 2>/dev/null)
fi
if [ -z "$cargo_berth_executable" ]; then
    cargo_berth_executable="${CARGO_HOME:-$HOME/.cargo}/bin/cargo-berth"
fi"#;
/// One hook name paired with the complete script body owned by `cargo-berth`.
#[derive(Clone, Copy)]
struct ManagedHook {
    name:     &'static str,
    marker:   &'static str,
    dispatch: ManagedHookDispatch,
}

#[derive(Clone, Copy)]
enum ManagedHookDispatch {
    PostCommit,
    ReferenceTransaction,
}

/// The reference-transaction hook definition registered below.
const REFERENCE_TRANSACTION_HOOK: ManagedHook = ManagedHook {
    name:     REFERENCE_TRANSACTION_HOOK_NAME,
    marker:   REFERENCE_TRANSACTION_MARKER,
    dispatch: ManagedHookDispatch::ReferenceTransaction,
};
/// The post-commit drift-warning hook definition registered below.
const POST_COMMIT_HOOK: ManagedHook = ManagedHook {
    name:     POST_COMMIT_HOOK_NAME,
    marker:   POST_COMMIT_MARKER,
    dispatch: ManagedHookDispatch::PostCommit,
};
/// The complete managed hook registry extended by later hook-owning phases.
const MANAGED_HOOKS: &[ManagedHook] = &[REFERENCE_TRANSACTION_HOOK, POST_COMMIT_HOOK];

/// The activation outcome for one managed hook name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ManagedHookInstallation {
    name:       &'static str,
    verified:   bool,
    activation: ManagedHookActivationOutcome,
}

impl ManagedHookInstallation {
    /// Return the managed git hook name represented by this installation result.
    pub(crate) const fn name(&self) -> &'static str { self.name }

    /// Return whether the managed hook is active and how initialization reached that state.
    pub(crate) const fn activation(&self) -> &ManagedHookActivationOutcome { &self.activation }
}

/// Whether one managed hook will run after initialization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ManagedHookActivationOutcome {
    /// The managed hook is installed and executable.
    Active {
        /// Whether this call created or retained the managed hook.
        installation: ActiveManagedHookInstallation,
    },
    /// The managed hook is not in force.
    Inactive {
        /// Why initialization could not activate this hook.
        reason: ManagedHookInactivity,
    },
}

/// How an active managed hook reached its current state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ActiveManagedHookInstallation {
    /// The hook path did not exist and now contains the managed script.
    Installed,
    /// The existing managed script was already current or was refreshed in place.
    Current,
}

/// Why one managed hook is not in force after initialization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ManagedHookInactivity {
    /// An unrelated hook already owns this name and remains byte-identical.
    PreservedUnmanaged,
    /// The hook could not be inspected, written, or made executable.
    InstallationFailed {
        /// The filesystem or git diagnostic returned while installing the hook.
        diagnostic: String,
    },
}

/// Install or refresh each registered script without overwriting unrelated hooks.
pub(crate) fn install_managed_hooks(
    common_git_directory: &Path,
    policy_worktree: &Path,
    trunk_reference: &str,
) -> Vec<ManagedHookInstallation> {
    let setup = git::hooks_directory(policy_worktree)
        .map_err(|error| HookInstallationError::Git(policy_worktree.to_owned(), Box::new(error)))
        .and_then(|hooks_directory| {
            fs::create_dir_all(&hooks_directory).map_err(FileOperationError::at(
                CREATE_HOOK_DIRECTORY,
                &hooks_directory,
            ))?;
            Ok(hooks_directory)
        });
    let hooks_directory = match setup {
        Ok(hooks_directory) => hooks_directory,
        Err(error) => return failed_managed_hook_installations(&error),
    };
    let context = RepositoryHookContext::for_repository(
        common_git_directory,
        policy_worktree,
        trunk_reference,
    );
    install_scripts(&hooks_directory, &context)
}

fn install_scripts(
    hooks_directory: &Path,
    context: &RepositoryHookContext,
) -> Vec<ManagedHookInstallation> {
    MANAGED_HOOKS
        .iter()
        .map(|hook| {
            let activation = match install_managed_hook(hooks_directory, hook, context) {
                Ok(activation) => activation,
                Err(error) => ManagedHookActivationOutcome::Inactive {
                    reason: ManagedHookInactivity::InstallationFailed {
                        diagnostic: error.to_string(),
                    },
                },
            };
            let path = hooks_directory.join(hook.name);
            let verified = matches!(activation, ManagedHookActivationOutcome::Active { .. })
                && fs::read(&path).is_ok_and(|bytes| bytes == hook.shared_script().as_bytes())
                && fs::metadata(path).is_ok_and(|metadata| {
                    metadata.permissions().mode() & EXECUTE_PERMISSION_BITS != 0
                })
                && (matches!(hook.dispatch, ManagedHookDispatch::PostCommit)
                    || fs::read(hooks_directory.join(REFERENCE_TRANSACTION_CONTEXT_FILE_NAME))
                        .is_ok_and(|bytes| bytes == context.contents.as_bytes()));
            ManagedHookInstallation {
                name: hook.name,
                verified,
                activation,
            }
        })
        .collect()
}

/// Keep the installed policy worktree and any trunk rename that Git confirmed.
pub(crate) fn refresh_scripts(
    common: &Path,
    root: &Path,
    trunk: &str,
) -> Option<Vec<ManagedHookInstallation>> {
    let hooks = git::hooks_directory(root).ok()?;
    let path = hooks.join(REFERENCE_TRANSACTION_CONTEXT_FILE_NAME);
    let context = match read_hook(&path, READ_CONTEXT).ok()? {
        Some(bytes) => RepositoryHookContext {
            contents: String::from_utf8(bytes).ok()?,
        },
        None => RepositoryHookContext::for_repository(common, root, trunk),
    };
    fs::create_dir_all(&hooks).ok()?;
    Some(install_scripts(&hooks, &context))
}

pub(crate) fn verified(installations: &[ManagedHookInstallation]) -> bool {
    installations.len() == MANAGED_HOOKS.len() && installations.iter().all(|hook| hook.verified)
}

fn failed_managed_hook_installations(
    error: &HookInstallationError,
) -> Vec<ManagedHookInstallation> {
    let diagnostic = error.to_string();
    MANAGED_HOOKS
        .iter()
        .map(|hook| ManagedHookInstallation {
            name:       hook.name,
            verified:   false,
            activation: ManagedHookActivationOutcome::Inactive {
                reason: ManagedHookInactivity::InstallationFailed {
                    diagnostic: diagnostic.clone(),
                },
            },
        })
        .collect()
}

fn install_managed_hook(
    hooks_directory: &Path,
    hook: &ManagedHook,
    context: &RepositoryHookContext,
) -> Result<ManagedHookActivationOutcome, HookInstallationError> {
    let hook_path = hooks_directory.join(hook.name);
    let existing = read_hook(&hook_path, READ_HOOK)?;
    if existing
        .as_deref()
        .is_some_and(|contents| !hook.is_marked_in(contents))
    {
        return Ok(ManagedHookActivationOutcome::Inactive {
            reason: ManagedHookInactivity::PreservedUnmanaged,
        });
    }
    let was_present = existing.is_some();
    if matches!(hook.dispatch, ManagedHookDispatch::ReferenceTransaction) {
        context.install(hooks_directory)?;
    }
    let script = hook.shared_script();
    if existing.as_deref() == Some(script.as_bytes()) {
        let mut permissions = fs::metadata(&hook_path)
            .map_err(FileOperationError::at(INSPECT_HOOK, &hook_path))?
            .permissions();
        permissions.set_mode(EXECUTABLE_PERMISSIONS);
        fs::set_permissions(&hook_path, permissions)
            .map_err(FileOperationError::at(SET_HOOK, &hook_path))?;
    } else {
        PendingManagedHookReplacement::create(hooks_directory, hook.name)?
            .activate(&hook_path, script.as_bytes())?;
    }
    let _ = fs::File::open(hooks_directory).and_then(|directory| directory.sync_all());
    let installation = if was_present {
        ActiveManagedHookInstallation::Current
    } else {
        ActiveManagedHookInstallation::Installed
    };
    Ok(ManagedHookActivationOutcome::Active { installation })
}

/// Whether the managed `reference-transaction` hook that started this process was rendered
/// from this build's template.
pub(crate) fn issuing_hook_is_current() -> bool {
    env::var_os(TEMPLATE_ENVIRONMENT)
        .is_some_and(|fingerprint| fingerprint == *reference_transaction_template_fingerprint())
}

/// Replace a managed `reference-transaction` hook rendered from an earlier template.
///
/// The hook is rewritten only when it carries the managed marker, its script or private
/// context names `policy_worktree`, and its body differs from the current script. Context
/// is refreshed through the same atomic replacement installation uses. A
/// missing hook stays missing, an unmanaged one stays byte-identical, and one naming another
/// policy worktree keeps it; each is left to `cargo berth init`. A hook that cannot be located or
/// read is not identified as outdated, so only a failed rewrite is an error.
pub(crate) fn replace_outdated_reference_transaction_hook(
    common_git_directory: &Path,
    policy_worktree: &Path,
    trunk_reference: &str,
) -> Result<(), FileOperationError> {
    let hook = REFERENCE_TRANSACTION_HOOK;
    let Ok(hooks_directory) = git::hooks_directory(policy_worktree) else {
        return Ok(());
    };
    let hook_path = hooks_directory.join(hook.name);
    let Ok(Some(existing)) = read_hook(&hook_path, READ_HOOK) else {
        return Ok(());
    };
    let quoted_policy_worktree = shell_single_quoted(&policy_worktree.to_string_lossy());
    let context_path = hooks_directory.join(REFERENCE_TRANSACTION_CONTEXT_FILE_NAME);
    let context = read_hook(&context_path, READ_CONTEXT)?;
    let owns_policy = contains(&existing, quoted_policy_worktree.as_bytes())
        || context.as_deref().is_some_and(|contents| {
            contains(
                contents,
                format!("cargo_berth_policy_worktree={quoted_policy_worktree}\n").as_bytes(),
            )
        });
    if !hook.is_marked_in(&existing) || !owns_policy {
        return Ok(());
    }
    RepositoryHookContext::for_repository(common_git_directory, policy_worktree, trunk_reference)
        .install(&hooks_directory)?;
    let script = hook.shared_script();
    if existing == script.as_bytes() {
        return Ok(());
    }
    PendingManagedHookReplacement::create(&hooks_directory, hook.name)?
        .activate(&hook_path, script.as_bytes())?;
    let _ = fs::File::open(&hooks_directory).and_then(|directory| directory.sync_all());
    Ok(())
}

fn read_hook(
    hook_path: &Path,
    operation: &'static str,
) -> Result<Option<Vec<u8>>, FileOperationError> {
    match fs::read(hook_path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(FileOperationError::new(operation, hook_path, error)),
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

struct HookReplacementOperations {
    create:          &'static str,
    write:           &'static str,
    inspect:         &'static str,
    set_permissions: &'static str,
    sync:            &'static str,
    replace:         &'static str,
}

const HOOK_OPERATIONS: HookReplacementOperations = HookReplacementOperations {
    create:          CREATE_REPLACEMENT,
    write:           WRITE_REPLACEMENT,
    inspect:         INSPECT_REPLACEMENT,
    set_permissions: SET_REPLACEMENT,
    sync:            SYNC_REPLACEMENT,
    replace:         REPLACE_HOOK,
};

const CONTEXT_OPERATIONS: HookReplacementOperations = HookReplacementOperations {
    create:          CREATE_CONTEXT_REPLACEMENT,
    write:           WRITE_CONTEXT_REPLACEMENT,
    inspect:         INSPECT_CONTEXT_REPLACEMENT,
    set_permissions: SET_CONTEXT_REPLACEMENT,
    sync:            SYNC_CONTEXT_REPLACEMENT,
    replace:         REPLACE_CONTEXT,
};

/// A fully written replacement that is not visible at the managed hook path yet.
struct PendingManagedHookReplacement {
    path:        PathBuf,
    file:        File,
    operations:  &'static HookReplacementOperations,
    permissions: u32,
}

impl PendingManagedHookReplacement {
    fn create(hooks_directory: &Path, hook_name: &str) -> Result<Self, FileOperationError> {
        const MAXIMUM_CREATE_ATTEMPTS: u16 = 1_024;

        let operations = if hook_name == REFERENCE_TRANSACTION_CONTEXT_FILE_NAME {
            &CONTEXT_OPERATIONS
        } else {
            &HOOK_OPERATIONS
        };
        let mut attempt = 0;
        loop {
            let path = hooks_directory.join(format!(
                ".cargo-berth-{hook_name}-{}-{attempt}.tmp",
                std::process::id()
            ));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file,
                        operations,
                        permissions: EXECUTABLE_PERMISSIONS,
                    });
                },
                Err(error)
                    if error.kind() == ErrorKind::AlreadyExists
                        && attempt + 1 < MAXIMUM_CREATE_ATTEMPTS =>
                {
                    attempt += 1;
                },
                Err(error) => {
                    return Err(FileOperationError::new(operations.create, &path, error));
                },
            }
        }
    }

    fn activate(mut self, hook_path: &Path, script: &[u8]) -> Result<(), FileOperationError> {
        self.file
            .write_all(script)
            .map_err(FileOperationError::at(self.operations.write, &self.path))?;
        let mut permissions = self
            .file
            .metadata()
            .map_err(FileOperationError::at(self.operations.inspect, &self.path))?
            .permissions();
        permissions.set_mode(self.permissions);
        self.file
            .set_permissions(permissions)
            .map_err(FileOperationError::at(
                self.operations.set_permissions,
                &self.path,
            ))?;
        self.file
            .sync_all()
            .map_err(FileOperationError::at(self.operations.sync, &self.path))?;
        fs::rename(&self.path, hook_path)
            .map_err(FileOperationError::at(self.operations.replace, hook_path))
    }
}

impl Drop for PendingManagedHookReplacement {
    fn drop(&mut self) { let _ = fs::remove_file(&self.path); }
}

impl ManagedHook {
    /// The executable body is identical across repositories; only context is private.
    fn shared_script(&self) -> String {
        match self.dispatch {
            ManagedHookDispatch::PostCommit => self.script(Path::new(""), Path::new(""), ""),
            ManagedHookDispatch::ReferenceTransaction => {
                shared_reference_transaction_script(&reference_transaction_template_fingerprint())
            },
        }
    }

    /// Whether `contents` carries this hook's marker, which makes the file ours to rewrite.
    fn is_marked_in(&self, contents: &[u8]) -> bool { contains(contents, self.marker.as_bytes()) }

    fn script(
        &self,
        common_git_directory: &Path,
        policy_worktree: &Path,
        trunk_reference: &str,
    ) -> String {
        match self.dispatch {
            ManagedHookDispatch::PostCommit => format!(
                r#"#!/bin/sh
{POST_COMMIT_MARKER}
if [ "${{CARGO_BERTH_BYPASS:-}}" = "1" ]; then
    exit 0
fi
{EXECUTABLE_RESOLUTION}
if [ ! -x "$cargo_berth_executable" ]; then
    printf 'Post-commit drift could not execute %s. Run `cargo-berth drift --full` by hand. The commit remains in place.\n' "$cargo_berth_executable" >&2
    exit 0
fi
CARGO_BERTH_POST_COMMIT=1 "$cargo_berth_executable" drift --full
status=$?
if [ "$status" -eq 126 ] || [ "$status" -eq 127 ]; then
    printf 'Post-commit drift could not run %s (status %s). Run `cargo-berth drift --full` by hand. The commit remains in place.\n' "$cargo_berth_executable" "$status" >&2
fi
exit 0
"#
            ),
            ManagedHookDispatch::ReferenceTransaction => repository_reference_transaction_script(
                common_git_directory,
                policy_worktree,
                trunk_reference,
                &reference_transaction_template_fingerprint(),
            ),
        }
    }
}

/// Render the `reference-transaction` script for one repository.
fn repository_reference_transaction_script(
    common_git_directory: &Path,
    policy_worktree: &Path,
    trunk_reference: &str,
    template_fingerprint: &str,
) -> String {
    let pending_marker_prefix = shell_single_quoted(
        &common_git_directory
            .join(PENDING_BYPASS_FILE_PREFIX)
            .to_string_lossy(),
    );
    let pending_marker_suffix = shell_single_quoted(PENDING_BYPASS_FILE_SUFFIX);
    let policy_worktree = shell_single_quoted(&policy_worktree.to_string_lossy());
    let trunk_loose_reference =
        shell_single_quoted(&common_git_directory.join(trunk_reference).to_string_lossy());
    let trunk_reference = shell_single_quoted(trunk_reference);
    let gate_targets = shell_single_quoted(
        &common_git_directory
            .join("cargo-berth")
            .join(GATE_TARGETS_FILE_NAME)
            .to_string_lossy(),
    );
    reference_transaction_script(
        &pending_marker_prefix,
        &pending_marker_suffix,
        &policy_worktree,
        &trunk_reference,
        &trunk_loose_reference,
        &gate_targets,
        template_fingerprint,
    )
}

/// The managed `reference-transaction` hook.
///
/// It decides with shell builtins alone, so a transaction the binary has no use for starts no
/// process beyond the shell; the records it reads are replayed unchanged into the binary. A
/// `prepared` run that names no gated ref still asks whether the trunk ref exists: it reads the
/// loose trunk ref file, and starts `git show-ref` only when that file holds no object name,
/// as for a packed or reftable trunk. The byte scan runs under `LC_ALL=C`, restored before
/// anything else starts, because bash 3.2 matches bracket ranges by collation in other locales.
/// A shell drops NUL bytes as it reads, which costs nothing here: git writes ref names as C
/// strings, so its hook input holds none. Records are buffered in batches, because appending
/// each one to a single growing string costs quadratic time in the transaction's size. It
/// exports the fingerprint of this template, so the binary it starts can tell a hook an earlier
/// build wrote and replace it.
const REFERENCE_TRANSACTION_SCRIPT_TEMPLATE: &str = r#"#!/bin/sh
__REFERENCE_TRANSACTION_MARKER__
__ISSUING_DIRECTORY_ENVIRONMENT__=$PWD
export __ISSUING_DIRECTORY_ENVIRONMENT__
__TEMPLATE_ENVIRONMENT__=__TEMPLATE_FINGERPRINT__
export __TEMPLATE_ENVIRONMENT__
__REPOSITORY_CONTEXT__
case "${1:-}" in
    preparing|aborted) exit 0 ;;
    prepared|committed) ;;
    *) exit 0 ;;
esac

cargo_berth_newline='
'
cargo_berth_gated_references=''
if [ "$1" = "prepared" ]; then
    cargo_berth_gated_references=$cargo_berth_newline$cargo_berth_trunk_reference$cargo_berth_newline
    if [ -r "$cargo_berth_gate_targets" ]; then
        while IFS= read -r cargo_berth_target || [ -n "$cargo_berth_target" ]; do
            cargo_berth_gated_references=$cargo_berth_gated_references$cargo_berth_target$cargo_berth_newline
        done < "$cargo_berth_gate_targets"
    fi
fi

cargo_berth_full_ref() {
    case $1 in
        refs/?*) ;;
        *) return 1 ;;
    esac
    case $1 in
        *..*|*'@{'*|*.|*'~'*|*'^'*|*':'*|*'?'*|*'*'*|*'['*|*'\'*) return 1 ;;
    esac
    case ${1#refs/} in
        /*|*/|*//*|.*|*/.*|*.lock|*.lock/*) return 1 ;;
    esac
}

cargo_berth_object() {
    case $1 in
        ref:*) cargo_berth_full_ref "${1#ref:}" ;;
        *[!0123456789abcdef]*) return 1 ;;
        *) [ "${#1}" -eq 40 ] || [ "${#1}" -eq 64 ] ;;
    esac
}

cargo_berth_classify_record() {
    if [ "$#" -ne 3 ]; then
        cargo_berth_dispatch=1
        return
    fi
    case $3 in
        refs/heads/*)
            # Packing or verifying a ref can report its unchanged value. The binary's
            # ReferenceMovement classifies this as NoMove in either actionable phase.
            if cargo_berth_object "$1" && cargo_berth_object "$2" && cargo_berth_full_ref "$3" && [ "$1" = "$2" ]; then
                return
            fi
            if [ "$cargo_berth_phase" = "committed" ] || ! cargo_berth_object "$1" || ! cargo_berth_object "$2" || ! cargo_berth_full_ref "$3"; then
                cargo_berth_dispatch=1
            fi
            ;;
    esac
    case $cargo_berth_gated_references in
        *"$cargo_berth_newline$3$cargo_berth_newline"*) cargo_berth_dispatch=1 ;;
    esac
}

cargo_berth_trunk_exists() {
    if [ -f "$cargo_berth_trunk_loose_reference" ] && IFS= read -r cargo_berth_trunk_tip < "$cargo_berth_trunk_loose_reference"; then
        case $cargo_berth_trunk_tip in
            *[!0123456789abcdef]*) ;;
            *)
                if [ "${#cargo_berth_trunk_tip}" -eq 40 ] || [ "${#cargo_berth_trunk_tip}" -eq 64 ]; then
                    return 0
                fi
                ;;
        esac
    fi
    git show-ref --verify --quiet "$cargo_berth_trunk_reference" >/dev/null 2>&1
}

cargo_berth_phase=$1
cargo_berth_transaction=''
cargo_berth_batch=''
cargo_berth_batch_records=0
cargo_berth_dispatch=0
cargo_berth_locale=${LC_ALL-}
cargo_berth_locale_set=${LC_ALL+set}
LC_ALL=C
set -f
while :; do
    cargo_berth_terminator=$cargo_berth_newline
    if ! IFS= read -r cargo_berth_record; then
        [ -n "$cargo_berth_record" ] || break
        cargo_berth_terminator=''
    fi
    cargo_berth_batch=$cargo_berth_batch$cargo_berth_record$cargo_berth_terminator
    cargo_berth_batch_records=$((cargo_berth_batch_records + 1))
    if [ "$cargo_berth_batch_records" -eq 128 ]; then
        cargo_berth_transaction=$cargo_berth_transaction$cargo_berth_batch
        cargo_berth_batch=''
        cargo_berth_batch_records=0
    fi
    if [ "$cargo_berth_dispatch" -eq 0 ]; then
        case $cargo_berth_record in
            *[!'	 '!-~]*) cargo_berth_dispatch=1 ;;
            *) cargo_berth_classify_record $cargo_berth_record ;;
        esac
    fi
    [ -n "$cargo_berth_terminator" ] || break
done
cargo_berth_transaction=$cargo_berth_transaction$cargo_berth_batch
set +f
if [ "$cargo_berth_locale_set" = "set" ]; then
    LC_ALL=$cargo_berth_locale
else
    unset LC_ALL
fi
if [ "$cargo_berth_dispatch" -eq 0 ]; then
    if [ "$1" != "prepared" ] || cargo_berth_trunk_exists; then
        exit 0
    fi
fi

__EXECUTABLE_RESOLUTION__

bypassed_merge_id="${CARGO_BERTH_BYPASSED_MERGE_ID:-git-process-${PPID:-$$}}"
case "$bypassed_merge_id" in
    ''|*[!A-Za-z0-9_-]*) bypassed_merge_id="git-process-${PPID:-$$}" ;;
esac
if [ "${CARGO_BERTH_BYPASS:-}" = "1" ]; then
    if [ -x "$cargo_berth_executable" ]; then
        printf '%s' "$cargo_berth_transaction" | CARGO_BERTH_BYPASSED_MERGE_ID="$bypassed_merge_id" "$cargo_berth_executable" __reference-transaction "$@" "$cargo_berth_trunk_reference"
        status=$?
        if [ "$status" -eq 0 ]; then
            exit 0
        fi
        printf '%s could not record this bypass (status %s). The hook permits this ref transaction and writes a marker for a later report. Rerun cargo berth init after restoring cargo-berth. CARGO_BERTH_BYPASS=1 remains the explicit override.\n' "$cargo_berth_executable" "$status" >&2
    else
        printf 'cargo-berth trunk gate executable is unavailable at %s. The hook permits this ref transaction. Rerun cargo berth init after restoring cargo-berth. CARGO_BERTH_BYPASS=1 remains the explicit override.\n' "$cargo_berth_executable" >&2
    fi
    if [ "$1" = "prepared" ]; then
        if occurred_at=$(date -u '+%Y-%m-%dT%H:%M:%S.000Z' 2>/dev/null); then
            case "$occurred_at" in
                [0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T[0-9][0-9]:[0-9][0-9]:[0-9][0-9].[0-9][0-9][0-9]Z) marker_contents='{"cause":{"kind":"environment_override","bypassed_merge":"'"$bypassed_merge_id"'"},"occurrence_time":{"status":"known","at":"'"$occurred_at"'"}}' ;;
                *) marker_contents='{"cause":{"kind":"environment_override","bypassed_merge":"'"$bypassed_merge_id"'"},"occurrence_time":{"status":"unavailable"}}' ;;
            esac
        else
            marker_contents='{"cause":{"kind":"environment_override","bypassed_merge":"'"$bypassed_merge_id"'"},"occurrence_time":{"status":"unavailable"}}'
        fi
        marker_base=__PENDING_MARKER_PREFIX__"$$"
        marker="$marker_base"__PENDING_MARKER_SUFFIX__
        sequence=0
        while [ -e "$marker" ]; do
            sequence=$((sequence + 1))
            marker="$marker_base-$sequence"__PENDING_MARKER_SUFFIX__
        done
        (umask 077; set -C; printf '%s\n' "$marker_contents" > "$marker") 2>/dev/null || :
    fi
    exit 0
fi
if [ ! -x "$cargo_berth_executable" ]; then
    printf 'cargo-berth trunk gate executable is unavailable at %s. The hook permits this ref transaction. Rerun cargo berth init after restoring cargo-berth. CARGO_BERTH_BYPASS=1 remains the explicit override.\n' "$cargo_berth_executable" >&2
    exit 0
fi
printf '%s' "$cargo_berth_transaction" | "$cargo_berth_executable" __reference-transaction "$@" "$cargo_berth_trunk_reference"
status=$?
if [ "$status" -eq 126 ] || [ "$status" -eq 127 ]; then
    printf 'The trunk gate could not run %s (status %s). The hook permits this ref transaction. Rerun cargo berth init after restoring cargo-berth. CARGO_BERTH_BYPASS=1 remains the explicit override.\n' "$cargo_berth_executable" "$status" >&2
    exit 0
fi
exit "$status"
"#;

fn reference_transaction_script(
    pending_marker_prefix: &str,
    pending_marker_suffix: &str,
    policy_worktree: &str,
    trunk_reference: &str,
    trunk_loose_reference: &str,
    gate_targets: &str,
    template_fingerprint: &str,
) -> String {
    let context = format!(
        "if [ -d {policy_worktree} ]; then\n    cd {policy_worktree}\nfi\ncargo_berth_trunk_reference={trunk_reference}\ncargo_berth_gate_targets={gate_targets}\ncargo_berth_trunk_loose_reference={trunk_loose_reference}"
    );
    render_reference_transaction_template(&[
        ("__REPOSITORY_CONTEXT__", &context),
        (
            "__REFERENCE_TRANSACTION_MARKER__",
            REFERENCE_TRANSACTION_MARKER,
        ),
        (
            "__ISSUING_DIRECTORY_ENVIRONMENT__",
            REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT,
        ),
        ("__TEMPLATE_ENVIRONMENT__", TEMPLATE_ENVIRONMENT),
        ("__TEMPLATE_FINGERPRINT__", template_fingerprint),
        ("__POLICY_WORKTREE__", policy_worktree),
        ("__TRUNK_REFERENCE__", trunk_reference),
        ("__TRUNK_LOOSE_REFERENCE__", trunk_loose_reference),
        ("__GATE_TARGETS__", gate_targets),
        ("__EXECUTABLE_RESOLUTION__", EXECUTABLE_RESOLUTION),
        ("__PENDING_MARKER_PREFIX__", pending_marker_prefix),
        ("__PENDING_MARKER_SUFFIX__", pending_marker_suffix),
    ])
}

/// Read repository data with shell builtins, before changing the issuing directory.
const SHARED_REFERENCE_TRANSACTION_CONTEXT: &str = r#"case "${1:-}" in
    preparing|aborted) exit 0 ;;
esac
cargo_berth_context="${0%/*}/cargo-berth-hook-context"
if [ ! -r "$cargo_berth_context" ]; then
    printf '%s\n' 'cargo-berth hook context is unavailable; permitting this ref transaction. Rerun cargo berth init.' >&2
    exit 0
fi
. "$cargo_berth_context"
if [ -d "$cargo_berth_policy_worktree" ]; then
    cd "$cargo_berth_policy_worktree"
fi"#;

fn shared_reference_transaction_script(template_fingerprint: &str) -> String {
    render_reference_transaction_template(&[
        (
            "__REFERENCE_TRANSACTION_MARKER__",
            REFERENCE_TRANSACTION_MARKER,
        ),
        (
            "__ISSUING_DIRECTORY_ENVIRONMENT__",
            REFERENCE_TRANSACTION_ISSUING_DIRECTORY_ENVIRONMENT,
        ),
        ("__TEMPLATE_ENVIRONMENT__", TEMPLATE_ENVIRONMENT),
        ("__TEMPLATE_FINGERPRINT__", template_fingerprint),
        (
            "__REPOSITORY_CONTEXT__",
            SHARED_REFERENCE_TRANSACTION_CONTEXT,
        ),
        ("__EXECUTABLE_RESOLUTION__", EXECUTABLE_RESOLUTION),
        (
            "__PENDING_MARKER_PREFIX__",
            "\"$cargo_berth_pending_marker_prefix\"",
        ),
        (
            "__PENDING_MARKER_SUFFIX__",
            "\"$cargo_berth_pending_marker_suffix\"",
        ),
    ])
}

/// Private repository data sourced by the immutable managed reference hook.
struct RepositoryHookContext {
    contents: String,
}

impl RepositoryHookContext {
    fn for_repository(common: &Path, policy: &Path, trunk: &str) -> Self {
        let quoted = |path: &Path| shell_single_quoted(&path.to_string_lossy());
        Self {
            contents: format!(
                "cargo_berth_policy_worktree={}\ncargo_berth_trunk_reference={}\ncargo_berth_gate_targets={}\ncargo_berth_trunk_loose_reference={}\ncargo_berth_pending_marker_prefix={}\ncargo_berth_pending_marker_suffix={}\n",
                quoted(policy),
                shell_single_quoted(trunk),
                quoted(&common.join("cargo-berth").join(GATE_TARGETS_FILE_NAME)),
                quoted(&common.join(trunk)),
                quoted(&common.join(PENDING_BYPASS_FILE_PREFIX)),
                shell_single_quoted(PENDING_BYPASS_FILE_SUFFIX),
            ),
        }
    }

    fn install(&self, hooks: &Path) -> Result<(), FileOperationError> {
        let path = hooks.join(REFERENCE_TRANSACTION_CONTEXT_FILE_NAME);
        if read_hook(&path, READ_CONTEXT)?.as_deref() == Some(self.contents.as_bytes()) {
            return Ok(());
        }
        let mut pending_managed_hook_replacement =
            PendingManagedHookReplacement::create(hooks, REFERENCE_TRANSACTION_CONTEXT_FILE_NAME)?;
        pending_managed_hook_replacement.permissions = 0o644;
        pending_managed_hook_replacement.activate(&path, self.contents.as_bytes())
    }
}

/// FNV-1a over the shared script with an empty fingerprint, so any change to
/// the executable body or its context loader changes the issuing-build stamp.
fn reference_transaction_template_fingerprint() -> String {
    fingerprint(&shared_reference_transaction_script(""))
}

pub(crate) fn engine_fingerprint() -> String {
    format!(
        "{}-{}",
        reference_transaction_template_fingerprint(),
        fingerprint(&POST_COMMIT_HOOK.shared_script())
    )
}

fn fingerprint(script: &str) -> String {
    let fingerprint = script
        .bytes()
        .fold(FINGERPRINT_OFFSET_BASIS, |fingerprint, byte| {
            (fingerprint ^ u64::from(byte)).wrapping_mul(FINGERPRINT_PRIME)
        });
    format!("{fingerprint:016x}")
}

fn render_reference_transaction_template(substitutions: &[(&str, &str)]) -> String {
    let mut rendered = String::with_capacity(REFERENCE_TRANSACTION_SCRIPT_TEMPLATE.len());
    let mut remaining = REFERENCE_TRANSACTION_SCRIPT_TEMPLATE;
    while let Some((offset, placeholder, replacement)) = substitutions
        .iter()
        .filter_map(|(placeholder, replacement)| {
            remaining
                .find(*placeholder)
                .map(|offset| (offset, *placeholder, *replacement))
        })
        .min_by_key(|(offset, _, _)| *offset)
    {
        rendered.push_str(&remaining[..offset]);
        rendered.push_str(replacement);
        remaining = &remaining[offset + placeholder.len()..];
    }
    rendered.push_str(remaining);
    rendered
}

/// Render the reference-transaction script for the marker-writer agreement tests.
#[cfg(test)]
pub(super) fn reference_transaction_hook_script_for_test(
    common_git_directory: &Path,
    policy_worktree: &Path,
    trunk_reference: &str,
) -> String {
    REFERENCE_TRANSACTION_HOOK.script(common_git_directory, policy_worktree, trunk_reference)
}

fn shell_single_quoted(value: &str) -> String { format!("'{}'", value.replace('\'', "'\"'\"'")) }

/// A managed hook could not be inspected, written, or made executable.
#[derive(Debug)]
enum HookInstallationError {
    /// Filesystem access failed.
    Io(FileOperationError),
    /// Git could not resolve its effective hook directory.
    Git(PathBuf, Box<GitError>),
}

impl Display for HookInstallationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::Git(path, error) => write!(
                formatter,
                "Cannot resolve the hook directory for worktree {}: {error}",
                path.display()
            ),
        }
    }
}

impl Error for HookInstallationError {}

impl From<FileOperationError> for HookInstallationError {
    fn from(error: FileOperationError) -> Self { Self::Io(error) }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    use cargo_berth_test_support::ChildDeadlineExt as _;
    use cargo_berth_test_support::CommandDeadlineExt as _;
    use cargo_berth_test_support::FixtureCommand as Command;

    use super::EXECUTABLE_ENVIRONMENT;
    use super::EXECUTABLE_RESOLUTION;
    use super::EXECUTE_PERMISSION_BITS;
    use super::POST_COMMIT_HOOK;
    use super::REFERENCE_TRANSACTION_CONTEXT_FILE_NAME;
    use super::REFERENCE_TRANSACTION_HOOK;
    use super::install_managed_hook;
    use super::reference_transaction_script;

    #[test]
    fn reference_warnings_name_the_executable_and_status() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let executable = root.path().join("test cargo-berth");
        fs::write(&executable, "#!/bin/sh\nexit 127\n")?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let script = super::repository_reference_transaction_script(
            root.path(),
            root.path(),
            "refs/heads/main",
            "test",
        );
        for (bypass, expected) in [
            (
                "1",
                format!(
                    "{} could not record this bypass (status 127). The hook permits this ref transaction and writes a marker for a later report. Rerun cargo berth init after restoring cargo-berth. CARGO_BERTH_BYPASS=1 remains the explicit override.\n",
                    executable.display()
                ),
            ),
            (
                "0",
                format!(
                    "The trunk gate could not run {} (status 127). The hook permits this ref transaction. Rerun cargo berth init after restoring cargo-berth. CARGO_BERTH_BYPASS=1 remains the explicit override.\n",
                    executable.display()
                ),
            ),
        ] {
            let mut child = Command::new("sh")
                .args(["-c", &script, "hook", "prepared"])
                .current_dir(root.path())
                .env(EXECUTABLE_ENVIRONMENT, &executable)
                .env("CARGO_BERTH_BYPASS", bypass)
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            writeln!(
                child.stdin.take().expect("hook input"),
                "{} {} refs/heads/main",
                "0".repeat(40),
                "1".repeat(40)
            )?;
            let output = child
                .bounded_wait_with_output()
                .expect("hook should finish");
            assert!(output.status.success());
            assert_eq!(output.stderr, expected.as_bytes());
        }
        Ok(())
    }

    #[test]
    fn hook_directory_failure_names_the_worktree() {
        let error = super::HookInstallationError::Git(
            "/repo".into(),
            Box::new(super::GitError::Io(std::io::Error::other("denied"))),
        );
        assert_eq!(
            error.to_string(),
            "Cannot resolve the hook directory for worktree /repo: denied"
        );
    }

    #[test]
    fn hook_errors_name_the_operation_path_and_cause() {
        for (operation, expected) in [
            (
                super::CREATE_HOOK_DIRECTORY,
                "Cannot create the hook directory at /hooks/file: denied",
            ),
            (
                super::READ_CONTEXT,
                "Cannot read the hook context file at /hooks/file: denied",
            ),
            (
                super::REPLACE_CONTEXT,
                "Cannot replace the hook context file at /hooks/file: denied",
            ),
            (
                super::READ_HOOK,
                "Cannot read the hook file at /hooks/file: denied",
            ),
            (
                super::INSPECT_HOOK,
                "Cannot inspect the hook permissions at /hooks/file: denied",
            ),
            (
                super::SET_HOOK,
                "Cannot set the hook permissions at /hooks/file: denied",
            ),
            (
                super::CREATE_REPLACEMENT,
                "Cannot create the temporary hook file at /hooks/file: denied",
            ),
            (
                super::WRITE_REPLACEMENT,
                "Cannot write the temporary hook file at /hooks/file: denied",
            ),
            (
                super::INSPECT_REPLACEMENT,
                "Cannot inspect the temporary hook permissions at /hooks/file: denied",
            ),
            (
                super::SET_REPLACEMENT,
                "Cannot set the temporary hook permissions at /hooks/file: denied",
            ),
            (
                super::SYNC_REPLACEMENT,
                "Cannot sync the temporary hook file at /hooks/file: denied",
            ),
            (
                super::REPLACE_HOOK,
                "Cannot replace the hook file at /hooks/file: denied",
            ),
        ] {
            let error = super::HookInstallationError::from(super::FileOperationError::new(
                operation,
                super::Path::new("/hooks/file"),
                std::io::Error::other("denied"),
            ));
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn post_commit_warning_names_the_executable_and_status() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("test cargo-berth");
        for (expected_status, expected_description) in [
            (None, format!("could not execute {}", executable.display())),
            (
                Some(127),
                format!("could not run {} (status 127)", executable.display()),
            ),
        ] {
            if let Some(status) = expected_status {
                fs::write(&executable, format!("#!/bin/sh\nexit {status}\n"))?;
                fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
            }
            let output = Command::new("sh")
                .args(["-c", &POST_COMMIT_HOOK.shared_script()])
                .env(EXECUTABLE_ENVIRONMENT, &executable)
                .env_remove("CARGO_BERTH_BYPASS")
                .bounded_output()?;
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stderr).expect("warning should be UTF-8"),
                format!(
                    "Post-commit drift {expected_description}. Run `cargo-berth drift --full` by hand. The commit remains in place.\n"
                )
            );
        }
        Ok(())
    }

    /// The body can share an inode while execution still uses each repository's policy.
    #[test]
    fn shared_reference_body_dispatches_with_each_private_repository_context() {
        let parent_temp_dir = tempfile::tempdir().expect("context test parent should exist");
        let spy = parent_temp_dir.path().join("cargo-berth-spy");
        fs::write(&spy, "#!/bin/sh\nprintf '%s' \"$PWD\"\n")
            .expect("dispatch observer should write");
        fs::set_permissions(&spy, fs::Permissions::from_mode(0o755))
            .expect("dispatch observer should execute");
        let mut scripts = Vec::new();
        for name in ["first", "second"] {
            let policy = parent_temp_dir.path().join(name);
            let common = policy.join(".git");
            let hooks = common.join("hooks");
            fs::create_dir_all(&hooks).expect("repository hooks should exist");
            install_managed_hook(
                &hooks,
                &REFERENCE_TRANSACTION_HOOK,
                &super::RepositoryHookContext::for_repository(&common, &policy, "refs/heads/main"),
            )
            .expect("managed hook should install");
            let hook = hooks.join("reference-transaction");
            scripts.push(fs::read(&hook).expect("shared body should read"));
            assert_eq!(
                fs::metadata(hooks.join(REFERENCE_TRANSACTION_CONTEXT_FILE_NAME))
                    .expect("private context should exist")
                    .permissions()
                    .mode()
                    & EXECUTE_PERMISSION_BITS,
                0
            );
            let mut child = Command::new(&hook)
                .arg("prepared")
                .current_dir(parent_temp_dir.path())
                .env("CARGO_BERTH_EXECUTABLE", &spy)
                .env_remove("CARGO_BERTH_BYPASS")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("shared hook should execute");
            child
                .stdin
                .take()
                .expect("transaction input should exist")
                .write_all(
                    format!("{} {} refs/heads/main\n", "0".repeat(40), "1".repeat(40)).as_bytes(),
                )
                .expect("transaction should write");
            let output = child
                .bounded_wait_with_output()
                .expect("shared hook should finish");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8(output.stdout).expect("policy should be UTF-8"),
                policy.to_string_lossy()
            );
        }
        assert_eq!(
            scripts[0], scripts[1],
            "repository data must not enter the executable body"
        );
    }

    #[test]
    fn executable_resolution_reads_the_override_it_documents() {
        assert!(
            EXECUTABLE_RESOLUTION.contains(EXECUTABLE_ENVIRONMENT),
            "resolution shell must read {EXECUTABLE_ENVIRONMENT}"
        );
    }

    #[test]
    fn template_rendering_does_not_rescan_inserted_placeholder_text() {
        let values = [
            "'/bin/__TRUNK_REFERENCE__'",
            "'/git/__PENDING_MARKER_SUFFIX__'",
            "'.json.__POLICY_WORKTREE__'",
            "'refs/heads/__PENDING_MARKER_PREFIX__'",
            "'/git/refs/heads/__GATE_TARGETS__'",
        ];

        let script = reference_transaction_script(
            values[0], values[1], values[2], values[3], values[4], values[0], values[1],
        );

        for value in values {
            assert!(script.contains(value), "rendering changed {value}");
        }
    }
}
