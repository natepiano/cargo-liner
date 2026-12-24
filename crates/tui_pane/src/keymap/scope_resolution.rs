use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use crossterm::event::KeyCode;
use toml::Table;
use toml::Value;

use super::KeyBind;
use super::KeySequence;
use super::SingleKeyScope;
use super::VimMode;
use super::validate_vim_motion_bind;

/// The reason a configured binding failed.
pub enum ScopeBindingErrorReason {
    /// The binding syntax is invalid.
    Parse(String),
    /// Another action owns this key.
    ConflictWithinScope(String),
    /// Vim navigation reserves this key.
    ReservedForVimMode,
    /// The scope has no such action.
    UnknownAction,
}

impl Display for ScopeBindingErrorReason {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(msg) => write!(f, "parse error: {msg}"),
            Self::ConflictWithinScope(action) => write!(f, "conflicts with {action}"),
            Self::ReservedForVimMode => write!(f, "reserved for vim navigation"),
            Self::UnknownAction => write!(f, "unknown action (ignored)"),
        }
    }
}

/// A diagnostic for one binding.
pub struct ScopeBindingError {
    /// The scope name.
    pub scope:  String,
    /// The action name.
    pub action: String,
    /// The binding text.
    pub key:    String,
    /// The cause of the diagnostic.
    pub reason: ScopeBindingErrorReason,
}

impl Display for ScopeBindingError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}: \"{}\" — {}",
            self.scope, self.action, self.key, self.reason
        )
    }
}

/// Inputs and diagnostics for a set of single-key scopes.
pub struct ScopeResolveContext<'a> {
    /// The keymap document.
    pub table:           &'a Table,
    /// Errors that prevent binding.
    pub errors:          &'a mut Vec<ScopeBindingError>,
    /// Diagnostics for ignored secondary bindings.
    pub warnings:        &'a mut Vec<String>,
    /// Actions without a configured binding.
    pub missing_actions: &'a mut Vec<String>,
    /// The current navigation mode.
    pub vim_mode:        VimMode,
    /// The application key conversion.
    pub canonical_code:  fn(KeyCode) -> KeyCode,
}

struct ParsedActionBinds {
    binds:  Vec<KeyBind>,
    errors: Vec<String>,
}

enum ActionBindingEntry {
    Missing,
    Present(ParsedActionBinds),
}

enum ParsedSingleKeyBinding {
    EmptyBinding,
    Chord,
    Single(KeyBind),
}

/// Resolve a scope and report missing, invalid and conflicting bindings.
pub fn resolve_scope<A: Copy + Eq + std::hash::Hash>(
    ctx: &mut ScopeResolveContext<'_>,
    scope_name: &str,
    all_actions: &[A],
    from_toml_key: fn(&str) -> Option<A>,
    to_toml_key: fn(A) -> &'static str,
    defaults: &SingleKeyScope<A>,
    target: &mut SingleKeyScope<A>,
) {
    let scope_table = ctx.table.get(scope_name).and_then(toml::Value::as_table);

    // Report unknown keys in this scope.
    if let Some(st) = scope_table {
        for key in st.keys() {
            if from_toml_key(key).is_none() {
                ctx.errors.push(ScopeBindingError {
                    scope:  scope_name.to_string(),
                    action: key.clone(),
                    key:    st.get(key).map_or_else(String::new, keymap_value_string),
                    reason: ScopeBindingErrorReason::UnknownAction,
                });
            }
        }
    }

    // Resolve each action.
    for &action in all_actions {
        let toml_key = to_toml_key(action);
        let raw_value = scope_table.and_then(|st| st.get(toml_key));
        let bind_result = parse_action_binds(raw_value, ctx.canonical_code);

        let inserted = match bind_result {
            ActionBindingEntry::Present(parsed) => {
                let mut inserted = false;
                let mut action_errors = parsed
                    .errors
                    .into_iter()
                    .map(|e| {
                        keymap_error(
                            scope_name,
                            toml_key,
                            raw_value.map_or_else(String::new, keymap_value_string),
                            ScopeBindingErrorReason::Parse(e),
                        )
                    })
                    .collect::<Vec<_>>();
                for bind in parsed.binds {
                    if validate_vim_motion_bind(ctx.vim_mode, bind).is_err() {
                        action_errors.push(keymap_error(
                            scope_name,
                            toml_key,
                            bind.display(),
                            ScopeBindingErrorReason::ReservedForVimMode,
                        ));
                    } else {
                        match target.bind(bind, action) {
                            Ok(()) => inserted = true,
                            Err(conflict) => action_errors.push(keymap_error(
                                scope_name,
                                toml_key,
                                bind.display(),
                                ScopeBindingErrorReason::ConflictWithinScope(
                                    to_toml_key(conflict.existing_action).to_string(),
                                ),
                            )),
                        }
                    }
                }
                if inserted {
                    ctx.warnings
                        .extend(action_errors.iter().map(ignored_secondary_binding_warning));
                } else {
                    ctx.errors.extend(action_errors);
                }
                inserted
            },
            ActionBindingEntry::Missing => {
                // Record the missing action before trying its default binding.
                ctx.missing_actions.push(format!("{scope_name}.{toml_key}"));
                false
            },
        };

        // Fall back to a default only if its key is still free in this scope.
        if !inserted
            && let Some(default_bind) = defaults.key_for(action)
            && let Err(conflict) = target.bind(*default_bind, action)
        {
            ctx.errors.push(keymap_error(
                scope_name,
                toml_key,
                default_bind.display(),
                ScopeBindingErrorReason::ConflictWithinScope(
                    to_toml_key(conflict.existing_action).to_string(),
                ),
            ));
        }
    }
}

fn parse_action_binds(
    value: Option<&Value>,
    canonical_code: fn(KeyCode) -> KeyCode,
) -> ActionBindingEntry {
    let Some(value) = value else {
        return ActionBindingEntry::Missing;
    };
    match value {
        Value::String(s) => ActionBindingEntry::Present(parsed_action_bind(s, canonical_code)),
        Value::Array(items) => {
            let mut binds = Vec::with_capacity(items.len());
            let mut errors = Vec::new();
            for item in items {
                let Some(s) = item.as_str() else {
                    errors.push("array entries must be strings".to_string());
                    continue;
                };
                let parsed = parsed_action_bind(s, canonical_code);
                binds.extend(parsed.binds);
                errors.extend(parsed.errors);
            }
            ActionBindingEntry::Present(ParsedActionBinds { binds, errors })
        },
        _ => ActionBindingEntry::Present(ParsedActionBinds {
            binds:  Vec::new(),
            errors: vec!["expected string or array of strings".to_string()],
        }),
    }
}

fn parsed_action_bind(value: &str, canonical_code: fn(KeyCode) -> KeyCode) -> ParsedActionBinds {
    match parse_action_bind(value, canonical_code) {
        Ok(bind) => ParsedActionBinds {
            binds:  match bind {
                ParsedSingleKeyBinding::Single(key) => vec![key],
                ParsedSingleKeyBinding::EmptyBinding | ParsedSingleKeyBinding::Chord => Vec::new(),
            },
            errors: Vec::new(),
        },
        Err(err) => ParsedActionBinds {
            binds:  Vec::new(),
            errors: vec![err],
        },
    }
}

fn parse_action_bind(
    value: &str,
    canonical_code: fn(KeyCode) -> KeyCode,
) -> Result<ParsedSingleKeyBinding, String> {
    if value.is_empty() {
        return Ok(ParsedSingleKeyBinding::EmptyBinding);
    }
    KeySequence::parse(value)
        .map(|sequence| {
            sequence
                .single_key()
                .map_or(ParsedSingleKeyBinding::Chord, |kb| {
                    ParsedSingleKeyBinding::Single(kb.canonicalize_code(canonical_code))
                })
        })
        .map_err(|e| e.to_string())
}

fn keymap_error(
    scope: &str,
    action: &str,
    key: String,
    reason: ScopeBindingErrorReason,
) -> ScopeBindingError {
    ScopeBindingError {
        scope: scope.to_string(),
        action: action.to_string(),
        key,
        reason,
    }
}

fn ignored_secondary_binding_warning(err: &ScopeBindingError) -> String {
    let guidance = match err.reason {
        ScopeBindingErrorReason::ReservedForVimMode => {
            "Remove it from keymap.toml or disable vim navigation."
        },
        _ => "Remove or fix it in keymap.toml.",
    };
    format!("Ignored secondary binding {err}. {guidance}")
}

fn keymap_value_string(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use std::convert::identity;

    use super::*;

    #[test]
    fn only_absent_entries_are_missing() {
        assert!(matches!(
            parse_action_binds(None, identity),
            ActionBindingEntry::Missing
        ));
        for value in [
            Value::Array(Vec::new()),
            Value::String(String::new()),
            Value::String("g g".into()),
            Value::Integer(1),
        ] {
            assert!(matches!(
                parse_action_binds(Some(&value), identity),
                ActionBindingEntry::Present(_)
            ));
        }
    }

    #[test]
    fn empty_bindings_and_chords_skip_single_key_dispatch() {
        assert!(matches!(
            parse_action_bind("", identity),
            Ok(ParsedSingleKeyBinding::EmptyBinding)
        ));
        assert!(matches!(
            parse_action_bind("g g", identity),
            Ok(ParsedSingleKeyBinding::Chord)
        ));
        assert!(parse_action_bind(" ", identity).is_err());
        for input in ["", "g g"] {
            let parsed = parsed_action_bind(input, identity);
            assert_eq!(parsed.binds, [] as [KeyBind; 0]);
            assert_eq!(parsed.errors, [] as [String; 0]);
        }
    }
}
