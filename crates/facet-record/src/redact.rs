//! One redactor for every surface that shows a run: stdout, stderr, MCP and
//! the Lattice store. It is built from the secret values a run knows (the
//! hydrated secrets, `--var` secrets, and any token the run sends) and
//! replaces each with `<redacted>`.
//!
//! - Values shorter than [`MIN_REDACT_LEN`] bytes are ignored: they would
//!   mangle unrelated text.
//! - Each value is matched exactly and in its URL-encoded forms: fully
//!   percent-encoded with `%20` or `+` for a space, in upper- or lower-case
//!   hex, and as a URL parser encodes it in a query or a path (only the
//!   bytes those parts cannot hold, so `/` stays).
//! - Headers named in `SENSITIVE_HEADERS` are masked whatever their value.
//! - Known values are held in [`Zeroizing`] and wiped on drop. `Debug` shows
//!   only how many there are.
//!
//! There is no streaming API: callers pass a whole rendered document.

use std::{borrow::Cow, fmt};

use zeroize::Zeroizing;

use crate::{MIN_REDACT_LEN, REDACTED, SENSITIVE_HEADERS};

/// Replaces known secret values, and the values of sensitive headers, with
/// `<redacted>`.
#[derive(Clone)]
pub struct Redactor {
    /// Each known value as given, for matching decoded query values.
    values: Vec<Zeroizing<String>>,
    /// Every value and its encoded forms, longest first, without repeats.
    patterns: Vec<Zeroizing<String>>,
    /// Fast one-byte membership flags for pattern leading bytes.
    first_byte_present: Zeroizing<[u8; 256]>,
    /// First-byte buckets `(start, end)` into `first_byte_order`.
    first_byte_buckets: Zeroizing<[(usize, usize); 256]>,
    /// Pattern indices grouped by leading byte in priority order.
    first_byte_order: Zeroizing<Vec<usize>>,
    /// Second-byte bitmasks per leading-byte bucket (four u64 words each).
    second_byte_masks: Zeroizing<[u64; 1024]>,
    /// True when a pattern can match inside or across the redaction marker,
    /// requiring exact sequential passes.
    sequential_only: bool,
}

impl Default for Redactor {
    fn default() -> Self {
        Self {
            values: Vec::new(),
            patterns: Vec::new(),
            first_byte_present: Zeroizing::new([0; 256]),
            first_byte_buckets: Zeroizing::new([(0, 0); 256]),
            first_byte_order: Zeroizing::new(Vec::new()),
            second_byte_masks: Zeroizing::new([0; 1024]),
            sequential_only: false,
        }
    }
}

impl fmt::Debug for Redactor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Redactor")
            .field("known", &self.values.len())
            .finish_non_exhaustive()
    }
}

impl Redactor {
    /// A redactor for `values`. Values shorter than [`MIN_REDACT_LEN`]
    /// bytes are dropped.
    #[must_use]
    pub fn new<I>(values: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<Zeroizing<String>>,
    {
        let mut redactor = Self::default();
        for value in values {
            redactor.add_known(value);
        }
        redactor
    }

    /// Adds `value` to the known values, with its URL-encoded forms. A value
    /// shorter than [`MIN_REDACT_LEN`] bytes, or one already known, is
    /// ignored.
    pub fn add_known(&mut self, value: impl Into<Zeroizing<String>>) {
        let value = value.into();
        if value.len() < MIN_REDACT_LEN || self.values.contains(&value) {
            return;
        }
        for pattern in encoded_forms(&value) {
            if !self.patterns.contains(&pattern) {
                self.patterns.push(pattern);
            }
        }
        self.patterns
            .sort_by_key(|pattern| std::cmp::Reverse(pattern.len()));
        self.values.push(value);
        self.rebuild_index();
    }

    /// Whether no value is known. Sensitive headers are still masked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// `text` with every known value replaced. Borrowed when nothing matched.
    #[must_use]
    pub fn text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.patterns.is_empty() {
            return Cow::Borrowed(text);
        }
        if self.sequential_only {
            return self.text_sequential(text);
        }
        let intervals = self.select_intervals(text.as_bytes());
        if intervals.is_empty() {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(replace_text(text, &intervals))
        }
    }

    /// `bytes` with every known value replaced. Borrowed when nothing
    /// matched.
    #[must_use]
    pub fn bytes<'a>(&self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        if self.patterns.is_empty() {
            return Cow::Borrowed(bytes);
        }
        if self.sequential_only {
            return self.bytes_sequential(bytes);
        }
        let intervals = self.select_intervals(bytes);
        if intervals.is_empty() {
            Cow::Borrowed(bytes)
        } else {
            Cow::Owned(replace_bytes_with_intervals(bytes, &intervals))
        }
    }

    fn text_sequential<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let mut out = Cow::Borrowed(text);
        for pattern in &self.patterns {
            if out.contains(pattern.as_str()) {
                out = Cow::Owned(out.replace(pattern.as_str(), REDACTED));
            }
        }
        out
    }

    fn bytes_sequential<'a>(&self, bytes: &'a [u8]) -> Cow<'a, [u8]> {
        let mut out = Cow::Borrowed(bytes);
        for pattern in &self.patterns {
            if let Some(replaced) = replace_bytes(&out, pattern.as_bytes()) {
                out = Cow::Owned(replaced);
            }
        }
        out
    }

    fn rebuild_index(&mut self) {
        self.sequential_only = self
            .patterns
            .iter()
            .any(|pattern| needs_sequential(pattern.as_str()));
        let counts = byte_counts(&self.patterns);
        let starts = byte_starts(&counts);
        self.first_byte_order = fill_order(&self.patterns, &starts);
        self.first_byte_present = byte_present(&counts);
        self.first_byte_buckets = byte_buckets(&starts);
        self.second_byte_masks = second_byte_masks(&self.patterns);
    }

    fn select_intervals(&self, haystack: &[u8]) -> Vec<(usize, usize)> {
        let mut candidates = self.collect_candidates(haystack);
        if candidates.is_empty() {
            return Vec::new();
        }
        candidates.sort_by_key(|candidate| (candidate.priority, candidate.start));
        let mut accepted = Vec::new();
        for candidate in candidates {
            if !overlaps(&accepted, candidate.start, candidate.end) {
                accepted.push((candidate.start, candidate.end));
            }
        }
        accepted.sort_unstable_by_key(|&(start, _)| start);
        accepted
    }

    fn collect_candidates(&self, haystack: &[u8]) -> Vec<TextMatch> {
        let buckets = &*self.first_byte_buckets;
        let masks = &*self.second_byte_masks;
        let mut candidates = Vec::new();
        let mut base = 0_usize;
        let mut tail = haystack;
        while let Some(offset) = self.next_first_byte(tail) {
            let index = base.saturating_add(offset);
            let bucket = usize::from(haystack.get(index).copied().unwrap_or_default());
            let second = usize::from(
                haystack
                    .get(index.saturating_add(1))
                    .copied()
                    .unwrap_or_default(),
            );
            let mask = masks
                .get(bucket.saturating_mul(4).saturating_add(second >> 6))
                .copied()
                .unwrap_or_default();
            if second_byte_matches(mask, second) {
                let (start, end) = buckets.get(bucket).copied().unwrap_or_default();
                self.push_candidates_at(haystack, index, start, end, &mut candidates);
            }
            let step = offset.saturating_add(1);
            tail = tail.get(step..).unwrap_or_default();
            base = index.saturating_add(1);
        }
        candidates
    }

    fn next_first_byte(&self, haystack: &[u8]) -> Option<usize> {
        let present = &*self.first_byte_present;
        haystack
            .iter()
            .position(|&byte| present.get(usize::from(byte)).copied().unwrap_or_default() != 0)
    }
    fn push_candidates_at(
        &self,
        haystack: &[u8],
        index: usize,
        start: usize,
        end: usize,
        candidates: &mut Vec<TextMatch>,
    ) {
        for slot in start..end {
            let priority = self.first_byte_order.get(slot).copied().unwrap_or_default();
            let pattern = self
                .patterns
                .get(priority)
                .map(|pattern| pattern.as_str())
                .unwrap_or_default();
            let bytes = pattern.as_bytes();
            let stop = index.saturating_add(bytes.len());
            if haystack.get(index..stop) == Some(bytes) {
                candidates.push(TextMatch {
                    start: index,
                    end: stop,
                    priority,
                });
            }
        }
    }

    /// `url` with any userinfo replaced by `<redacted>`, any query value
    /// that decodes to a known value replaced, and then every known value
    /// replaced wherever it appears.
    #[must_use]
    pub fn url(&self, url: &str) -> String {
        let url = strip_userinfo(url);
        let (before_fragment, fragment) = match url.split_once('#') {
            Some((head, fragment)) => (head, Some(fragment)),
            None => (url.as_ref(), None),
        };
        let mut out = match before_fragment.split_once('?') {
            Some((base, query)) => format!("{base}?{}", self.redact_query(query)),
            None => before_fragment.to_owned(),
        };
        if let Some(fragment) = fragment {
            out.push('#');
            out.push_str(fragment);
        }
        self.text(&out).into_owned()
    }

    fn redact_query(&self, query: &str) -> String {
        query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((name, value)) if self.decodes_to_known(value) => format!("{name}={REDACTED}"),
                _ => pair.to_owned(),
            })
            .collect::<Vec<_>>()
            .join("&")
    }

    /// The value to show for the header `name`: `<redacted>` for a sensitive
    /// header, else `value` with known values replaced.
    #[must_use]
    pub fn header<'a>(&self, name: &str, value: &'a str) -> Cow<'a, str> {
        if is_sensitive_header(name) {
            Cow::Borrowed(REDACTED)
        } else {
            self.text(value)
        }
    }

    /// [`Self::header`] over a whole header list, names kept, order kept.
    #[must_use]
    pub fn headers<'a, I>(&self, headers: I) -> Vec<(&'a str, Cow<'a, str>)>
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        headers
            .into_iter()
            .map(|(name, value)| (name, self.header(name, value)))
            .collect()
    }

    fn decodes_to_known(&self, raw: &str) -> bool {
        let decoded: Zeroizing<String> = Zeroizing::new(
            url::form_urlencoded::parse(format!("v={raw}").as_bytes())
                .next()
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default(),
        );
        self.values.iter().any(|value| **value == *decoded)
    }
}

/// One candidate pattern occurrence in a payload.
#[derive(Clone, Copy)]
struct TextMatch {
    start: usize,
    end: usize,
    priority: usize,
}

fn first_byte(pattern: &str) -> usize {
    usize::from(pattern.as_bytes().first().copied().unwrap_or_default())
}

#[inline]
fn second_byte_matches(mask: u64, second: usize) -> bool {
    mask & (1_u64 << (second & 63)) != 0
}

fn needs_sequential(pattern: &str) -> bool {
    pattern.contains('<') || pattern.contains('>') || REDACTED.contains(pattern)
}

fn byte_counts(patterns: &[Zeroizing<String>]) -> Zeroizing<[usize; 256]> {
    let mut counts = Zeroizing::new([0_usize; 256]);
    for pattern in patterns {
        if let Some(count) = counts.get_mut(first_byte(pattern.as_str())) {
            *count += 1;
        }
    }
    counts
}

fn byte_starts(counts: &[usize; 256]) -> Zeroizing<Vec<usize>> {
    let mut starts = Zeroizing::new(vec![0_usize; 257]);
    for (index, count) in counts.iter().copied().enumerate() {
        let previous = starts.get(index).copied().unwrap_or_default();
        if let Some(next) = starts.get_mut(index.saturating_add(1)) {
            *next = previous.saturating_add(count);
        }
    }
    starts
}

fn byte_present(counts: &[usize; 256]) -> Zeroizing<[u8; 256]> {
    Zeroizing::new(std::array::from_fn(|byte| {
        u8::from(counts.get(byte).copied().unwrap_or_default() > 0)
    }))
}

fn byte_buckets(starts: &[usize]) -> Zeroizing<[(usize, usize); 256]> {
    Zeroizing::new(std::array::from_fn(|byte| {
        let start = starts.get(byte).copied().unwrap_or_default();
        let end = starts.get(byte.saturating_add(1)).copied().unwrap_or(start);
        (start, end)
    }))
}

fn second_byte_masks(patterns: &[Zeroizing<String>]) -> Zeroizing<[u64; 1024]> {
    let mut masks = Zeroizing::new([0_u64; 1024]);
    for pattern in patterns {
        let bytes = pattern.as_bytes();
        let first = first_byte(pattern.as_str());
        let second = usize::from(bytes.get(1).copied().unwrap_or_default());
        let slot = first.saturating_mul(4).saturating_add(second >> 6);
        if let Some(mask) = masks.get_mut(slot) {
            *mask |= 1_u64 << (second & 63);
        }
    }
    masks
}

fn fill_order(patterns: &[Zeroizing<String>], starts: &[usize]) -> Zeroizing<Vec<usize>> {
    let mut cursor = Zeroizing::new(starts.iter().take(256).copied().collect::<Vec<_>>());
    let mut order = Zeroizing::new(vec![0_usize; patterns.len()]);
    for (priority, pattern) in patterns.iter().enumerate() {
        let first = first_byte(pattern.as_str());
        if let Some(position) = cursor.get_mut(first) {
            if let Some(entry) = order.get_mut(*position) {
                *entry = priority;
            }
            *position = position.saturating_add(1);
        }
    }
    order
}

fn overlaps(accepted: &[(usize, usize)], start: usize, end: usize) -> bool {
    accepted
        .iter()
        .any(|&(accepted_start, accepted_end)| start < accepted_end && accepted_start < end)
}

fn replace_text(text: &str, intervals: &[(usize, usize)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for &(start, end) in intervals {
        out.push_str(text.get(cursor..start).unwrap_or_default());
        out.push_str(REDACTED);
        cursor = end;
    }
    out.push_str(text.get(cursor..).unwrap_or_default());
    out
}

fn replace_bytes_with_intervals(haystack: &[u8], intervals: &[(usize, usize)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut cursor = 0;
    for &(start, end) in intervals {
        out.extend_from_slice(haystack.get(cursor..start).unwrap_or_default());
        out.extend_from_slice(REDACTED.as_bytes());
        cursor = end;
    }
    out.extend_from_slice(haystack.get(cursor..).unwrap_or_default());
    out
}

/// Whether the header `name` is never shown, whatever its value.
#[must_use]
pub fn is_sensitive_header(name: &str) -> bool {
    SENSITIVE_HEADERS
        .iter()
        .any(|sensitive| name.eq_ignore_ascii_case(sensitive))
}

fn push_unique(forms: &mut Vec<Zeroizing<String>>, candidate: Zeroizing<String>) {
    if !forms.contains(&candidate) {
        forms.push(candidate);
    }
}

/// `value`, then its percent-encoded and form-encoded forms in upper- and
/// lower-case hex, and its query and path forms, without repeats.
fn encoded_forms(value: &str) -> Vec<Zeroizing<String>> {
    let mut forms = vec![Zeroizing::new(value.to_owned())];
    for space in ["%20", "+"] {
        let upper = Zeroizing::new(percent_encode(value, space));
        let lower = Zeroizing::new(lower_hex(&upper));
        push_unique(&mut forms, upper);
        push_unique(&mut forms, lower);
    }
    let serialized: Zeroizing<String> =
        Zeroizing::new(url::form_urlencoded::byte_serialize(value.as_bytes()).collect());
    push_unique(&mut forms, serialized);
    for form in url_query_and_path_forms(value) {
        push_unique(&mut forms, form);
    }
    forms
}

fn url_query_and_path_forms(value: &str) -> Vec<Zeroizing<String>> {
    let Ok(mut parsed) = url::Url::parse("http://h/") else {
        return Vec::new();
    };
    parsed.set_query(Some(value));
    let query = Zeroizing::new(parsed.query().unwrap_or_default().to_owned());
    parsed.set_query(None);
    parsed.set_path(&format!("/{value}"));
    let path = Zeroizing::new(parsed.path().get(1..).unwrap_or_default().to_owned());
    vec![query, path]
}

/// Percent-encodes every byte outside RFC 3986 unreserved, with `space` for
/// a space.
fn percent_encode(value: &str, space: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' => out.push_str(space),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `encoded` with the two hex digits after each `%` lower-cased.
fn lower_hex(encoded: &str) -> String {
    let mut out = String::with_capacity(encoded.len());
    let mut hex_left = 0;
    for character in encoded.chars() {
        if hex_left > 0 {
            out.push(character.to_ascii_lowercase());
            hex_left -= 1;
        } else {
            if character == '%' {
                hex_left = 2;
            }
            out.push(character);
        }
    }
    out
}

/// `url` with `user[:password]@` in its authority replaced by `<redacted>@`.
fn strip_userinfo(url: &str) -> Cow<'_, str> {
    let Some(scheme_end) = url.find("://") else {
        return Cow::Borrowed(url);
    };
    let authority_start = scheme_end + 3;
    let rest = url.get(authority_start..).unwrap_or_default();
    let authority_end = rest
        .find(['/', '?', '#'])
        .map_or(url.len(), |offset| authority_start + offset);
    let authority = url.get(authority_start..authority_end).unwrap_or_default();
    let Some(at) = authority.rfind('@') else {
        return Cow::Borrowed(url);
    };
    let prefix = url.get(..authority_start).unwrap_or_default();
    let host = authority.get(at + 1..).unwrap_or_default();
    let suffix = url.get(authority_end..).unwrap_or_default();
    Cow::Owned(format!("{prefix}{REDACTED}@{host}{suffix}"))
}

/// `haystack` with every `needle` replaced by `REDACTED`, or `None` when
/// there is none.
fn replace_bytes(haystack: &[u8], needle: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut cursor = 0;
    let mut found = false;
    while let Some(relative) = haystack.get(cursor..).and_then(|tail| {
        tail.windows(needle.len())
            .position(|window| window == needle)
    }) {
        let index = cursor.saturating_add(relative);
        out.extend_from_slice(haystack.get(cursor..index).unwrap_or_default());
        out.extend_from_slice(REDACTED.as_bytes());
        cursor = index.saturating_add(needle.len());
        found = true;
    }
    found.then(|| {
        out.extend_from_slice(haystack.get(cursor..).unwrap_or_default());
        out
    })
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use zeroize::Zeroizing;

    use super::{Redactor, byte_present, is_sensitive_header, second_byte_matches};

    const SECRET: &str = "redact-canary value/1";

    fn redactor() -> Redactor {
        Redactor::new([SECRET.to_owned(), "ab".to_owned()])
    }

    #[test]
    fn text_replaces_exact_and_url_encoded_values() {
        let redactor = redactor();
        for text in [
            "x redact-canary value/1 y",
            "x redact-canary%20value%2F1 y",
            "x redact-canary+value%2F1 y",
            "x redact-canary%20value%2f1 y",
            "x redact-canary+value%2f1 y",
            "x redact-canary%20value/1 y",
        ] {
            assert_eq!(redactor.text(text), "x <redacted> y", "a form leaked");
        }
    }

    #[test]
    fn text_borrows_when_nothing_matches_and_ignores_short_values() {
        let redactor = redactor();
        assert!(matches!(redactor.text("plain ab text"), Cow::Borrowed(_)));
        assert!(matches!(redactor.bytes(b"plain ab"), Cow::Borrowed(_)));
        assert!(Redactor::new(["abc".to_owned()]).is_empty());
    }

    #[test]
    fn bytes_replaces_known_values_in_binary() {
        let redactor = redactor();
        let mut input = vec![0_u8, 159];
        input.extend_from_slice(SECRET.as_bytes());
        input.push(0);
        let mut expected = vec![0_u8, 159];
        expected.extend_from_slice(b"<redacted>");
        expected.push(0);
        assert_eq!(redactor.bytes(&input).as_ref(), expected.as_slice());
    }

    #[test]
    fn longer_values_are_replaced_before_their_prefixes() {
        let redactor = Redactor::new(["canary".to_owned(), "canary-longer".to_owned()]);
        assert_eq!(redactor.text("canary-longer"), "<redacted>");
    }

    #[test]
    fn url_strips_userinfo_and_known_query_values() {
        let redactor = redactor();
        assert_eq!(
            redactor.url("https://user:pw@api.example.com/v1?x=1"),
            "https://<redacted>@api.example.com/v1?x=1"
        );
        assert_eq!(
            redactor.url("http://h/p?t=redact-canary+value%2F1&keep=me#frag"),
            "http://h/p?t=<redacted>&keep=me#frag"
        );
        assert_eq!(
            redactor.url("http://h/redact-canary%20value%2F1?q=1"),
            "http://h/<redacted>?q=1"
        );
        assert_eq!(redactor.url("not a url"), "not a url");
    }

    #[test]
    fn headers_mask_sensitive_names_and_scrub_the_rest() {
        let redactor = redactor();
        let masked = redactor.headers([
            ("Set-Cookie", "sid=anything"),
            ("authorization", "Bearer anything"),
            ("X-Echo", "redact-canary value/1"),
            ("Accept", "application/json"),
        ]);
        let values: Vec<&str> = masked.iter().map(|(_, value)| value.as_ref()).collect();
        assert_eq!(
            values,
            ["<redacted>", "<redacted>", "<redacted>", "application/json"]
        );
        assert!(is_sensitive_header("PROXY-AUTHORIZATION"));
        assert!(!is_sensitive_header("x-request-id"));
    }

    #[test]
    fn add_known_takes_zeroizing_values_and_debug_hides_them() {
        let mut redactor = Redactor::default();
        redactor.add_known(Zeroizing::new(SECRET.to_owned()));
        redactor.add_known(SECRET.to_owned());
        assert!(!redactor.is_empty());
        assert_eq!(redactor.text(SECRET), "<redacted>");
        let debug = format!("{redactor:?}");
        assert!(!debug.contains("canary"), "Debug shows a value");
        assert!(debug.contains("known: 1"));
    }

    #[test]
    fn redact_query_catches_percent_encoded_unreserved_chars() {
        let r = Redactor::new(vec!["alpha-secret".to_owned()]);
        assert_eq!(
            r.url("https://api.test/p?k=%61lpha-secret&ok=1"),
            "https://api.test/p?k=<redacted>&ok=1"
        );
    }

    #[test]
    fn fast_path_preserves_overlapping_longest_first_semantics() {
        let prefix = Redactor::new(["abcd".to_owned(), "bcde".to_owned()]);
        assert_eq!(prefix.text("abcde"), "<redacted>e");
        assert_eq!(prefix.bytes(b"abcde").as_ref(), b"<redacted>e");
        let previous = Redactor::new(["abcd".to_owned(), "cdef".to_owned()]);
        assert_eq!(previous.text("abcdef"), "<redacted>ef");
        assert_eq!(previous.bytes(b"abcdef").as_ref(), b"<redacted>ef");
        let longer_later = Redactor::new(["abcd".to_owned(), "bcdef".to_owned()]);
        assert_eq!(longer_later.text("abcdef"), "a<redacted>");
        assert_eq!(longer_later.bytes(b"abcdef").as_ref(), b"a<redacted>");
    }

    #[test]
    fn byte_present_marks_only_leading_bytes() {
        let mut counts = [0_usize; 256];
        if let Some(count) = counts.get_mut(119) {
            *count = 2;
        }
        let present = byte_present(&counts);
        assert_eq!(present.get(119), Some(&1));
        assert_eq!(present.get(1), Some(&0));
        assert_eq!(present.iter().filter(|&&flag| flag != 0).count(), 1);
    }

    #[test]
    fn second_byte_masks_test_their_own_bits() {
        assert!(!second_byte_matches(0, 0));
        assert!(second_byte_matches(1, 0));
        assert!(!second_byte_matches(1, 1));
        assert!(second_byte_matches(1 << 1, 1));
        assert!(second_byte_matches(1, 64));
        assert!(!second_byte_matches(1, 63));
    }

    #[test]
    fn fast_path_rejects_mismatched_second_byte_and_covers_buckets() {
        let redactor = Redactor::new(["abcd".to_owned()]);
        assert_eq!(redactor.text("axcd abxd abcd"), "axcd abxd <redacted>");
        assert_eq!(
            redactor.bytes(b"axcd abxd abcd").as_ref(),
            b"axcd abxd <redacted>"
        );
    }

    #[test]
    fn sequential_flag_tracks_marker_interactions() {
        assert!(!Redactor::new(["safe-secret".to_owned()]).sequential_only);
        assert!(Redactor::new(["<token".to_owned()]).sequential_only);
        assert!(Redactor::new(["token>".to_owned()]).sequential_only);
        assert!(Redactor::new(["reda".to_owned()]).sequential_only);
    }

    #[test]
    fn fast_path_handles_adjacent_and_separate_matches() {
        let adjacent = Redactor::new(["abcd".to_owned(), "efgh".to_owned()]);
        assert_eq!(adjacent.text("abcdefgh"), "<redacted><redacted>");
        assert_eq!(
            adjacent.bytes(b"abcdefgh").as_ref(),
            b"<redacted><redacted>"
        );
        let reverse = Redactor::new(["efgh".to_owned(), "abcd".to_owned()]);
        assert_eq!(reverse.text("abcdefgh"), "<redacted><redacted>");
        let separated = Redactor::new(["abcd".to_owned(), "ijkl".to_owned()]);
        assert_eq!(separated.text("abcdefghijkl"), "<redacted>efgh<redacted>");
    }

    #[test]
    fn fallback_handles_marker_matches_and_empty_inputs() {
        let inside = Redactor::new(["longsecret".to_owned(), "reda".to_owned()]);
        assert_eq!(inside.text("longsecret"), "<<redacted>cted>");
        assert_eq!(inside.bytes(b"longsecret").as_ref(), b"<<redacted>cted>");
        let crossing = Redactor::new(["token".to_owned(), "x<re".to_owned()]);
        assert_eq!(crossing.text("xtoken"), "<redacted>dacted>");
        assert_eq!(crossing.bytes(b"xtoken").as_ref(), b"<redacted>dacted>");
        assert_eq!(inside.text("x"), "x");
        assert_eq!(inside.bytes(b"x").as_ref(), b"x");
        let empty = Redactor::default();
        assert!(matches!(empty.text("anything"), Cow::Borrowed("anything")));
        assert!(matches!(
            empty.bytes(b"anything"),
            Cow::Borrowed(b"anything")
        ));
        let unmatched = Redactor::new(["secret-one".to_owned()]);
        assert!(matches!(unmatched.text("x"), Cow::Borrowed("x")));
        assert!(matches!(unmatched.bytes(b"x"), Cow::Borrowed(b"x")));
    }
}
