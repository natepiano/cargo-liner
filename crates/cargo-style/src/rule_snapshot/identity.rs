//! Compute the judged identity of validated rule text.

use std::sync::LazyLock;

use regex::Error;
use regex::Regex;
use sha2::Digest as _;
use sha2::Sha256;

use crate::source_lines;
use crate::support::digest_encoding;

struct AdministrativeFields {
    line: Regex,
    tags: Regex,
    item: Regex,
}

static ADMIN_FIELDS: LazyLock<Result<AdministrativeFields, Error>> = LazyLock::new(|| {
    Ok(AdministrativeFields {
        line: Regex::new(concat!(
            r#"\A(?:approval: always|tags: \[[a-z0-9_-]+(?:, [a-z0-9_-]+)*\]"#,
            r#"|date_(?:created|modified): (?:\[\[[0-9]{4}-[0-9]{2}-[0-9]{2}\]\]"#,
            r#"|'\[\[[0-9]{4}-[0-9]{2}-[0-9]{2}\]\]'|"\[\[[0-9]{4}-[0-9]{2}-[0-9]{2}\]\]"))"#,
            r#"(?: #[^\r\n]*)?\z"#,
        ))?,
        tags: Regex::new(r"\Atags:(?: #[^\r\n]*)?\z")?,
        item: Regex::new(r"\A(?:  )?- [a-z0-9_-]+(?: #[^\r\n]*)?\z")?,
    })
});

pub(crate) fn judgment_identity(text: &str) -> Result<String, &'static Error> {
    if text.contains([
        '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
    ]) {
        return Ok(String::new());
    }
    let mut lines = source_lines::split_lines(text);
    let mut fields = Vec::new();
    let body = if let Some(opening) = lines.next().filter(|line| content(line) == "---") {
        let Some(closing) = lines.find(|line| {
            if content(line) == "---" {
                return true;
            }
            fields.push(*line);
            false
        }) else {
            return Ok(String::new());
        };
        let body_start =
            opening.len() + fields.iter().map(|line| line.len()).sum::<usize>() + closing.len();
        &text[body_start..]
    } else {
        text
    };
    let header = if fields.iter().any(|line| {
        line.starts_with("tags:")
            || line.starts_with("date_created:")
            || line.starts_with("date_modified:")
            || line.starts_with("approval:")
    }) {
        retained_header(&fields, ADMIN_FIELDS.as_ref()?)
    } else {
        fields.concat()
    };
    let mut digest = Sha256::new();
    digest.update((header.len() as u64).to_be_bytes());
    digest.update(header);
    digest.update(body.as_bytes());
    Ok(digest_encoding::hexadecimal(&digest.finalize()))
}

fn retained_header(lines: &[&str], fields: &AdministrativeFields) -> String {
    let mut header = String::new();
    let mut index = 0;
    while let Some(&line) = lines.get(index) {
        index += 1;
        if fields.tags.is_match(content(line)) {
            let start = index;
            let mut trivia = String::new();
            let mut removable = true;
            while let Some(&item) = lines.get(index) {
                let stripped = item.trim();
                if stripped.is_empty() || stripped.starts_with('#') {
                    trivia.push_str(item);
                } else if stripped.starts_with("- ") {
                    removable &= fields.item.is_match(content(item));
                } else {
                    break;
                }
                index += 1;
            }
            if removable {
                header.push_str(&trivia);
            } else {
                header.push_str(line);
                header.extend(lines[start..index].iter().copied());
            }
        } else if !fields.line.is_match(content(line)) {
            header.push_str(line);
        }
    }
    header
}

fn content(line: &str) -> &str { line.trim_end_matches(['\r', '\n']) }
