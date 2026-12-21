//! Plan the approved edits in source order and check the bindings of each file together.
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use crate::binding::BindingProof;
use crate::binding::ComparisonSource;
use crate::module_sites;
use crate::module_sites::ModuleMove;
use crate::rename_admission::BindingRename;
use crate::rename_admission::OwnedRename;
use crate::rename_admission::PolicyInput;
use crate::rename_applied;
use crate::tokenizer;
use crate::word_syntax;

#[derive(Deserialize)]
pub(super) struct BindingEdits {
    path:   String,
    before: String,
    after:  String,
    pairs:  Vec<(usize, String, String, String)>,
    policy: PathBuf,
}

impl BindingEdits {
    pub(super) fn check(self) -> Result<Value, String> {
        let renames: Vec<_> = self
            .pairs
            .iter()
            .map(|(line, text, old, new)| BindingRename {
                line: *line,
                text,
                old,
                new,
            })
            .collect();
        let proof = BindingProof::read(
            ComparisonSource::Text(self.before),
            ComparisonSource::Text(self.after),
            &renames,
            &PolicyInput::from(self.policy),
        )
        .map_err(|error| error.to_string())?;
        let checks: Vec<_> = renames
            .iter()
            .map(|rename| {
                rename_applied::binding_result(&proof, &self.path, &OwnedRename::from(rename))
            })
            .collect();
        Ok(json!({"checks":checks}))
    }
}

#[derive(Deserialize)]
pub(super) struct ApprovedEdits {
    path:         String,
    source:       String,
    moves:        Vec<ModuleMove>,
    declarations: Vec<(Vec<String>, String, String, String)>,
    references:   Vec<(String, String, String)>,
}

impl ApprovedEdits {
    pub(super) fn plan(&self) -> Value {
        let text: Vec<_> = self.source.chars().collect();
        let tokens = tokenizer::read_with_comments(&text).tokens;
        let mut plan = match module_sites::edits(&text, &tokens, &self.path, &self.moves) {
            Ok(plan) => plan,
            Err(reason) => return json!({"refused":reason}),
        };
        let words: Vec<_> = tokens.into_iter().map(|token| token.value).collect();
        for (qualifier, parent, old, new) in &self.declarations {
            for index in rename_applied::declaration_sites(&words, &self.path, qualifier, parent) {
                if words.get(index) == Some(old) {
                    plan.words[index].clone_from(new);
                }
            }
        }
        let trees = module_sites::use_trees(&words, &word_syntax::code_item_starts(&words));
        for (index, word) in words.iter().enumerate() {
            let parent = if index >= 2 && words[index - 1] == "::" {
                Some(&words[index - 2])
            } else if index > 0
                && matches!(words[index - 1].as_str(), "{" | ",")
                && word_syntax::word(&words, index + 1) != "::"
            {
                trees.prefixes.get(&index).and_then(|prefix| prefix.last())
            } else {
                None
            };
            for (owner, old, new) in &self.references {
                if word == old && owner != "Self" && parent == Some(owner) {
                    plan.words[index].clone_from(new);
                }
            }
        }
        json!({"words":plan.words,"comments":plan.comments,"module_sites":plan.changed})
    }
}
