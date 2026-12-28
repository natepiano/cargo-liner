//! Restore a recorded history into an existing test fixture.
use std::path::Path;

use crate::fixtures;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::LedgerTemplate;

/// Restore a recorded history into an existing fixture with renewed owners.
pub(crate) fn restore(template: LedgerTemplate, root: &Path) {
    if !root.as_os_str().as_encoded_bytes().contains(&b'\\') {
        template.restore_into(root);
        return;
    }
    let source = template.instantiate();
    DirectorySnapshot::capture(source.path()).restore(root);
    fixtures::relocate_tree(
        root,
        &[(
            source.path().to_string_lossy().into_owned(),
            root.to_string_lossy().into_owned(),
        )],
    );
}
