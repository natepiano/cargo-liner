use crate::identity::MachineName;

pub(super) fn count(text: &str, max: u64) -> Result<u64, String> {
    let value = text
        .parse::<u64>()
        .map_err(|_| "expected a whole number".to_owned())?;
    if !(1..=max).contains(&value) {
        return Err(format!("expected 1 through {max}"));
    }
    Ok(value)
}

pub(super) fn names(text: &str) -> Result<Vec<MachineName>, String> {
    let names = text
        .split_ascii_whitespace()
        .map(MachineName::try_from)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    if names.is_empty() {
        return Err("expected at least one name".to_owned());
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::count;
    use super::names;

    #[test]
    fn counts_include_both_limits() {
        for value in ["0", "33", "1.5", "-1", ""] {
            assert!(count(value, 32).is_err());
        }
        assert_eq!(count("1", 32), Ok(1));
        assert_eq!(count("32", 32), Ok(32));
    }

    #[test]
    fn each_machine_needs_a_valid_name() {
        assert!(names("host-1 host.local").is_ok());
        for text in ["", "  ", "host /other", "host,other"] {
            assert!(names(text).is_err());
        }
    }
}
