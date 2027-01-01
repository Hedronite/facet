//! Small safe string helpers shared by Facet commands.

/// The first `max_bytes` bytes of `text` when that is a character boundary,
/// or all of `text` when it is shorter or the prefix would split a character.
pub(crate) fn prefix(text: &str, max_bytes: usize) -> &str {
    text.get(..max_bytes).unwrap_or(text)
}

/// A short hash display form: the first twelve bytes plus an ellipsis.
pub(crate) fn short_hash(hash: &str) -> String {
    format!("{}…", prefix(hash, 12))
}

#[cfg(test)]
mod tests {
    use super::{prefix, short_hash};

    #[test]
    fn prefix_respects_length_and_char_boundaries() {
        assert_eq!(prefix("abcdef", 3), "abc");
        assert_eq!(prefix("abc", 10), "abc");
        assert_eq!(prefix("éclair", 1), "éclair");
        assert_eq!(short_hash("0123456789abcdef"), "0123456789ab…");
    }
}
