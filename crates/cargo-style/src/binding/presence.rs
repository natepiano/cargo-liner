//! Check if a current item can introduce or already uses the wanted name.

use std::collections::BTreeSet;

use super::constants::STANDARD_EXPRESSION_MACROS;
use super::patterns::BindingScope;
use super::patterns::IdentifierMatch;
use super::scan;
use super::scan::BindingScan;
use crate::enclosing_items::EnclosingItem;
use crate::enclosing_items::OwnerBody;
use crate::enclosing_items::OwnerHeader;
use crate::module_sites;
use crate::rename_admission::OuterBinding;
use crate::rename_admission::PolicyInput;
use crate::rename_admission::PolicyLoad;
use crate::rename_admission::RefusalCause;
use crate::rename_admission::RefusalLocation;
use crate::rename_admission::RenameRefusal;
use crate::tokenizer::TokenKind;
use crate::word_syntax;

pub(super) enum Presence {
    Clear,
    Refused(PresenceRefusal),
}

pub(crate) enum PresenceRefusal {
    Blocked(OuterBinding),
    Unproved(RenameRefusal),
    MissingPolicyFlag,
}

impl BindingScan {
    pub(super) fn presence(
        &self,
        scope: &BindingScope,
        name: &str,
        policy: &PolicyInput,
    ) -> Presence {
        let target = scope.declaration;
        let items = match self.items() {
            Ok(items) => items,
            Err(error) => return self.refuse_at(RefusalCause::ContainingItemUnread(error), target),
        };
        let enclosing = owners(items, target);
        let Some(item) = enclosing.last() else {
            return self.refuse_at(RefusalCause::ContainingItemMissing, target);
        };
        if !unique_owners(&enclosing, items) {
            return self.refuse_at(RefusalCause::ItemPathNotUnique, target);
        }
        let mut region: BTreeSet<_> = item.tokens.clone().collect();
        for owner in &enclosing {
            if matches!(owner.kind.as_str(), "impl" | "trait") {
                let OwnerHeader::Proved { end, .. } = owner.header_tokens else {
                    return Presence::Refused(PresenceRefusal::Unproved(RenameRefusal {
                        reason:   RefusalCause::ItemHeaderUnread,
                        location: RefusalLocation::Line(self.tokens[target].line),
                    }));
                };
                region.extend(owner.tokens.start..end);
            }
        }
        let supplied = match policy.load() {
            PolicyLoad::Read(policy) => policy,
            PolicyLoad::Unread(error) => {
                return Presence::Refused(PresenceRefusal::Unproved(RenameRefusal {
                    reason:   RefusalCause::PolicyUnread(error.clone()),
                    location: RefusalLocation::Absent,
                }));
            },
            PolicyLoad::MissingFlag => {
                return Presence::Refused(PresenceRefusal::MissingPolicyFlag);
            },
        };
        if let Some((token, name)) =
            self.unresolved_attribute(&enclosing, target, &region, &supplied.inert_attributes)
        {
            let reason = RefusalCause::AttributeMacro {
                name: name.to_owned(),
                line: self.tokens[token].line,
            };
            return self.refuse_at(reason, token);
        }
        if let Some((token, name)) = self.unresolved_macro(&region, &supplied.std_macros) {
            let reason = RefusalCause::BangMacro {
                name: name.to_owned(),
                line: self.tokens[token].line,
            };
            return self.refuse_at(reason, token);
        }
        match self.name_presence(&region, target, scan::plain(name)) {
            Presence::Clear
                if enclosing
                    .iter()
                    .any(|owner| matches!(owner.body, OwnerBody::Unproved(_))) =>
            {
                self.refuse_at(RefusalCause::ItemBodyUnread, target)
            },
            result => result,
        }
    }

    fn name_presence(&self, region: &BTreeSet<usize>, target: usize, wanted: &str) -> Presence {
        let mut first = None;
        for &index in region {
            let token = &self.tokens[index];
            if token.kind != TokenKind::Identifier || scan::plain(&token.value) != wanted {
                continue;
            }
            first.get_or_insert(index);
            let candidate = self.sites.iter().any(|site| {
                scan::contains(&site.ranges, target)
                    && self.binding_word(site, index, wanted, IdentifierMatch::WithoutRawPrefix)
            });
            if candidate
                && self
                    .scope_at(index)
                    .is_ok_and(|scope| scan::contains(&scope.ranges, target))
            {
                return Presence::Refused(PresenceRefusal::Blocked(OuterBinding::new(
                    wanted,
                    token.line,
                    self.line_text(token.line),
                )));
            }
        }
        first.map_or(Presence::Clear, |index| {
            let reason = RefusalCause::WantedNameUsed {
                name: wanted.to_owned(),
                line: self.tokens[index].line,
            };
            self.refuse_at(reason, index)
        })
    }

    fn unresolved_attribute<'a>(
        &'a self,
        enclosing: &[&EnclosingItem],
        target: usize,
        region: &BTreeSet<usize>,
        inert: &[String],
    ) -> Option<(usize, &'a str)> {
        let owners = word_syntax::attribute_owners(&self.words);
        for (&start, &finish) in &self.attributes {
            let inner = self.word(start + 1) == "!";
            let inherited = inner
                && self.parents.get(&start).is_none_or(|&parent| {
                    self.word(parent) == "{" && parent < target && target < self.ends[&parent]
                });
            let attached = owners.get(&start).is_some_and(|&owner| {
                enclosing.iter().any(|item| {
                    matches!(item.header_tokens, OwnerHeader::Proved { end, .. }
                    if item.tokens.start <= start && start <= owner && owner < end)
                })
            });
            if !inherited && !attached && !region.contains(&start) {
                continue;
            }
            let at = start + if inner { 3 } else { 2 };
            let name = if at < finish {
                scan::plain(self.word(at))
            } else {
                "<unread>"
            };
            if self.word(at + 1) == "::" || !inert.iter().any(|allowed| allowed == name) {
                return Some((start, name));
            }
        }
        None
    }

    fn unresolved_macro<'a>(
        &'a self,
        region: &BTreeSet<usize>,
        standard: &[String],
    ) -> Option<(usize, &'a str)> {
        let uncertain = self.uncertain_macro_origins();
        self.macros.iter().find_map(|&(bang, finish)| {
            if !region.contains(&bang) {
                return None;
            }
            let name = scan::plain(self.lead(bang));
            if uncertain.range(bang..finish).next().is_some()
                || !standard.iter().any(|allowed| allowed == name)
            {
                return Some((bang, name));
            }
            let words: Vec<_> = self.words[bang.saturating_sub(1)..finish]
                .iter()
                .map(|word| scan::plain(word))
                .collect();
            macro_refusal(&words, name).then_some((bang, name))
        })
    }

    pub(super) fn uncertain_macro_origins(&self) -> BTreeSet<usize> {
        if self.macros.is_empty() {
            return BTreeSet::new();
        }
        let all = || self.macros.iter().map(|&(bang, _)| bang).collect();
        if self
            .words
            .iter()
            .any(|word| matches!(scan::plain(word), "macro_rules" | "macro_use" | "macro"))
            || self.has_glob()
        {
            return all();
        }
        let bindings = self.macro_path_bindings();
        let functions: BTreeSet<_> = self
            .named_items
            .iter()
            .filter(|item| self.word(item.start) == "fn")
            .map(|item| item.end - 1)
            .collect();
        let mut uncertain = BTreeSet::new();
        for &(bang, _) in &self.macros {
            if uncertain.contains(&bang) {
                continue;
            }
            let name = bang.saturating_sub(1);
            let mut root = name;
            while root >= 2
                && self.lead(root) == "::"
                && matches!(
                    self.tokens[root - 2].kind,
                    TokenKind::Identifier | TokenKind::Literal
                )
            {
                root -= 2;
            }
            let qualifier = scan::plain(self.word(root));
            if root == name && self.lead(root) == "::"
                || root != name && (root + 2 != name || !matches!(qualifier, "std" | "core"))
            {
                uncertain.insert(bang);
            }
            if !self.words[root..=name]
                .iter()
                .any(|word| bindings.contains(scan::plain(word)))
            {
                continue;
            }
            // An imported macro can introduce another macro in its enclosing function or file.
            let mut parents =
                std::iter::successors(self.parents.get(&bang), |parent| self.parents.get(*parent));
            let Some(&start) = parents.find(|&parent| functions.contains(&self.ends[parent]))
            else {
                return all();
            };
            let end = self.ends[&start];
            let first = self.macros.partition_point(|&(call, _)| call < start);
            uncertain.extend(
                self.macros[first..]
                    .iter()
                    .map(|&(call, _)| call)
                    .take_while(|&call| call < end),
            );
        }
        uncertain
    }

    fn macro_path_bindings(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::from(["include".to_owned()]);
        let mut uses = BTreeSet::new();
        for (index, word) in self.words.iter().enumerate() {
            if word == "use" {
                uses.insert(index);
            }
            if word == "mod" && matches!(self.word(index + 2), ";" | "{") {
                names.insert(scan::plain(self.word(index + 1)).to_owned());
            }
            if word == "extern" && self.word(index + 1) == "crate" {
                let binding = if self.word(index + 3) == "as" {
                    index + 4
                } else {
                    index + 2
                };
                names.insert(scan::plain(self.word(binding)).to_owned());
            }
        }
        for (index, prefix) in module_sites::use_trees(&self.words, &uses).prefixes {
            let binding = match self.word(index + 1) {
                "as" => self.word(index + 2),
                "," | "}" | ";" if self.word(index) == "self" => {
                    prefix.last().map_or("self", String::as_str)
                },
                "," | "}" | ";" => self.word(index),
                _ => continue,
            };
            names.insert(scan::plain(binding).to_owned());
        }
        names
    }

    fn refuse_at(&self, reason: RefusalCause, token: usize) -> Presence {
        let line = self.tokens[token].line;
        Presence::Refused(PresenceRefusal::Unproved(RenameRefusal {
            reason,
            location: RefusalLocation::SourceLine {
                line,
                text: self.line_text(line).to_owned(),
            },
        }))
    }
}

fn macro_refusal(words: &[&str], name: &str) -> bool {
    for (index, &word) in words.iter().enumerate() {
        let following = words.get(index + 1).copied().unwrap_or("");
        // A number token can absorb both dots and the upper bound in 0..include.
        if word.ends_with("..include") {
            return true;
        }
        if word == "include" {
            let member = index >= 2 && words[index - 1] == "." && !words[index - 2].ends_with('.');
            if !member || following == "!" {
                return true;
            }
            continue;
        }
        if matches!(word, "macro" | "macro_rules") {
            return true;
        }
        if word != name || following == "::" {
            continue;
        }
        let qualified = index > 0 && words[index - 1] == "::";
        if following != "!" {
            if qualified
                || words[..index]
                    .iter()
                    .rev()
                    .take_while(|&&word| word != ";")
                    .any(|&word| word == "use")
            {
                return true;
            }
            continue;
        }
        if !matches!(words.get(index + 2), Some(&("(" | "[" | "{"))) {
            continue;
        }
        if !STANDARD_EXPRESSION_MACROS.contains(&word) {
            return true;
        }
    }
    false
}

pub(super) fn owners(items: &[EnclosingItem], index: usize) -> Vec<&EnclosingItem> {
    let mut owners: Vec<_> = items
        .iter()
        .filter(|item| item.tokens.contains(&index))
        .collect();
    owners.sort_by_key(|item| item.tokens.start);
    owners
}

pub(super) fn unique_owners(owners: &[&EnclosingItem], items: &[EnclosingItem]) -> bool {
    owners.iter().all(|owner| {
        items
            .iter()
            .filter(|item| item.identity == owner.identity)
            .take(2)
            .count()
            == 1
    })
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use super::BindingScan;
    use super::PolicyInput;
    use super::Presence;

    fn assertion_presence(argument: &str) -> Result<Presence, Box<dyn Error>> {
        let file = tempfile::NamedTempFile::new()?;
        fs::write(
            file.path(),
            "inert_attributes = []\nstd_macros = [\"assert_eq\", \"vec\"]\n",
        )?;
        let policy = PolicyInput::from(file.path().to_owned());
        let scan = BindingScan::read(format!(
            "fn sample() {{ let old = 1; assert_eq!(config.lint.include, {argument}); }}"
        ))?;
        let declaration = scan
            .words
            .iter()
            .position(|word| word == "old")
            .ok_or("missing old")?;
        let scope = scan.scope_at(declaration)?;
        Ok(scan.presence(&scope, "wanted", &policy))
    }

    #[test]
    fn assert_eq_accepts_the_include_field() -> Result<(), Box<dyn Error>> {
        assert!(matches!(assertion_presence("vec![1]")?, Presence::Clear));
        Ok(())
    }

    #[test]
    fn assert_eq_still_refuses_unsafe_arguments() -> Result<(), Box<dyn Error>> {
        for argument in [
            "custom!()",
            "other::vec![1]",
            r#"include!("items.rs")"#,
            "{ use std::include; 1 }",
            "other::include",
            "start..include",
            "0..include",
            "0. .include",
            "{ macro_rules! local { () => {} } 1 }",
            "{ let wanted = 1; wanted }",
        ] {
            assert!(
                matches!(assertion_presence(argument)?, Presence::Refused(_)),
                "Accepted {argument}"
            );
        }
        Ok(())
    }
}
