//! Read fields from the frontmatter of a proposal.

use std::collections::HashMap;

pub(crate) struct ProposalHeader<'a>(HashMap<&'a str, Vec<&'a str>>);

impl<'a> From<&'a str> for ProposalHeader<'a> {
    fn from(text: &'a str) -> Self {
        let mut lines = text.split(['\r', '\n']);
        if lines.next().is_none_or(|line| line.trim() != "---") {
            return Self(HashMap::new());
        }
        let mut fields = HashMap::<_, Vec<_>>::new();
        let mut field = "";
        for line in lines {
            if line.trim() == "---" {
                return Self(fields);
            }
            if !line.starts_with(char::is_whitespace) {
                if let Some((key, value)) = line.split_once(':')
                    && valid_key(key)
                {
                    field = key;
                    let _ = fields.insert(key, values(value));
                }
            } else if let Some(values_for_field) = fields.get_mut(field)
                && let Some(value) = line.trim_start().strip_prefix('-')
            {
                values_for_field.extend(values(value));
            }
        }
        Self(HashMap::new())
    }
}

impl<'a> From<&'a HashMap<String, Vec<String>>> for ProposalHeader<'a> {
    fn from(fields: &'a HashMap<String, Vec<String>>) -> Self {
        Self(
            fields
                .iter()
                .map(|(field, values)| {
                    let values = values
                        .iter()
                        .map(String::as_str)
                        .filter(|value| !value.is_empty())
                        .collect();
                    (field.as_str(), values)
                })
                .collect(),
        )
    }
}

impl<'a> ProposalHeader<'a> {
    pub(crate) fn values(&self, field: &str) -> &[&'a str] {
        self.0.get(field).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn value(&self, field: &str) -> &'a str {
        self.values(field).first().copied().unwrap_or_default()
    }
}

fn valid_key(key: &str) -> bool {
    key.starts_with(|character: char| character.is_ascii_alphabetic() || character == '_')
        && key
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '-' | '_'))
}

fn values(raw: &str) -> Vec<&str> {
    let text = raw.trim();
    if text.starts_with('[') && !text.starts_with("[[") {
        text.trim_matches(['[', ']'])
            .split(',')
            .map(plain)
            .filter(|item| !item.is_empty())
            .collect()
    } else {
        let item = plain(text);
        if item.is_empty() {
            Vec::new()
        } else {
            vec![item]
        }
    }
}

fn plain(raw: &str) -> &str {
    let mut text = raw.trim();
    if text.len() >= 2
        && text.starts_with(['"', '\''])
        && text.as_bytes().first() == text.as_bytes().last()
    {
        text = text[1..text.len() - 1].trim();
    }
    if let Some(link) = text
        .strip_prefix("[[")
        .and_then(|link| link.strip_suffix("]]"))
    {
        let (target, alias) = link.split_once('|').unwrap_or((link, ""));
        if !target.contains(']') && !alias.contains(']') {
            return if alias.is_empty() {
                target.trim()
            } else {
                alias.trim()
            };
        }
    }
    text
}
