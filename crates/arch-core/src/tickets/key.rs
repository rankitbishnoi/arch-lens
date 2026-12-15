//! Ticket keys: the configured pattern, and the file-name rule every key passes whatever the
//! pattern says.

use std::fmt;

use super::TicketError;

/// The longest key accepted, in characters.
pub const MAX_KEY_LEN: usize = 128;

/// The longest `tickets.keyPattern` accepted, in characters.
const MAX_PATTERN_LEN: usize = 1024;

/// The longest branch name searched for a key, in bytes. The search restarts after each match it
/// rejects, so its cost grows with the square of the name's length.
pub const MAX_BRANCH_LEN: usize = 255;

/// Windows device names, which cannot be file names there whatever the extension.
const DEVICE_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// The most memory a compiled key pattern may take, in bytes.
const PATTERN_SIZE_LIMIT: usize = 1 << 13;

/// A ticket key that is safe as a file name: one to 128 ASCII letters, digits, `-`, `_` or `.`,
/// starting with a letter or digit, not ending in `.`, and not a Windows device name (`CON`,
/// `NUL`, `COM1` and the like, before any `.`).
///
/// Only [`KeyPattern::validate`] and the store make one, so a key that reaches a file name has
/// always passed this rule.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TicketKey(String);

impl TicketKey {
    /// Checks only the file-name rule, not a pattern.
    pub(crate) fn from_file_name_rule(key: &str) -> Result<TicketKey, TicketError> {
        if let Some(reason) = file_name_problem(key) {
            return Err(TicketError::InvalidKey {
                key: key.to_owned(),
                reason: reason.to_owned(),
            });
        }
        Ok(TicketKey(key.to_owned()))
    }

    /// The key.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The record's file name, `<KEY>.json`.
    pub(crate) fn file_name(&self) -> String {
        format!("{}.json", self.0)
    }
}

impl fmt::Display for TicketKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for TicketKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Why `key` fails the file-name rule, or `None` when it passes.
fn file_name_problem(key: &str) -> Option<&'static str> {
    let Some(first) = key.chars().next() else {
        return Some("is empty");
    };
    if key.chars().count() > MAX_KEY_LEN {
        return Some("is longer than 128 characters");
    }
    if !key
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Some("may hold only ASCII letters, digits, '-', '_' and '.'");
    }
    if !first.is_ascii_alphanumeric() {
        return Some("must start with a letter or a digit");
    }
    if key.ends_with('.') {
        return Some("must not end with '.'");
    }
    let stem = key.split('.').next().unwrap_or(key);
    if DEVICE_NAMES.iter().any(|d| d.eq_ignore_ascii_case(stem)) {
        return Some("is a reserved device name on Windows");
    }
    None
}

/// `tickets.keyPattern`, compiled.
///
/// The pattern is a regular expression in the syntax of the `regex-lite` crate: no look-around,
/// no back-references, `\d` is `[0-9]`, and classes like `\p{L}` are not available. One match
/// takes time proportional to the pattern's size times the text's length, with no backtracking.
/// The compiled pattern is capped at 8 KiB, keys at 128 characters and branch names searched at
/// 255 bytes, which bounds the cost of a hostile pattern: in review the worst one tried took
/// about 0.1 s for one branch name (one machine, a handful of patterns).
#[derive(Clone, Debug)]
pub struct KeyPattern {
    source: String,
    whole: regex_lite::Regex,
    anywhere: regex_lite::Regex,
}

impl KeyPattern {
    /// Compiles `pattern`. An empty pattern, one that does not parse on its own, or one that is
    /// too large is an error naming it.
    pub fn new(pattern: &str) -> Result<KeyPattern, TicketError> {
        let invalid = |reason: String| TicketError::InvalidKeyPattern {
            pattern: pattern.to_owned(),
            reason,
        };
        if pattern.is_empty() {
            return Err(invalid("it is empty".to_owned()));
        }
        if pattern.chars().count() > MAX_PATTERN_LEN {
            return Err(invalid(format!(
                "it is longer than {MAX_PATTERN_LEN} characters"
            )));
        }
        let build = |text: &str| {
            regex_lite::RegexBuilder::new(text)
                .size_limit(PATTERN_SIZE_LIMIT)
                .build()
                .map_err(|e| invalid(e.to_string()))
        };
        // Alone first: `a)(b` is not a pattern, even though `^(?:a)(b)$` would compile.
        let anywhere = build(pattern)?;
        let whole = build(&format!("^(?:{pattern})$"))?;
        Ok(KeyPattern {
            source: pattern.to_owned(),
            whole,
            anywhere,
        })
    }

    /// The pattern as written.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// `key` as a [`TicketKey`] when the whole of it matches the pattern and it passes the
    /// file-name rule.
    pub fn validate(&self, key: &str) -> Result<TicketKey, TicketError> {
        let checked = TicketKey::from_file_name_rule(key)?;
        if !self.whole.is_match(key) {
            return Err(TicketError::InvalidKey {
                key: key.to_owned(),
                reason: format!("does not match the key pattern {}", self.source),
            });
        }
        Ok(checked)
    }

    /// The first key in a branch name: the leftmost match of the pattern with no ASCII letter
    /// or digit right before or after it, that passes the file-name rule. `feat/XAP-34-cache`
    /// gives `XAP-34`; `myXAP-34` and `feat/XAP-34x` give nothing.
    /// The pattern decides what counts: under the default one, `feat/UTF-8-support` gives
    /// `UTF-8`. A name longer than [`MAX_BRANCH_LEN`] bytes gives nothing.
    pub fn find_in_branch<'a>(&self, branch: &'a str) -> Option<&'a str> {
        if branch.len() > MAX_BRANCH_LEN {
            return None;
        }
        let mut start = 0;
        while start <= branch.len() {
            let found = self.anywhere.find_at(branch, start)?;
            let before = branch[..found.start()].chars().next_back();
            let after = branch[found.end()..].chars().next();
            let bounded = !before.is_some_and(|c| c.is_ascii_alphanumeric())
                && !after.is_some_and(|c| c.is_ascii_alphanumeric());
            if bounded && !found.is_empty() && file_name_problem(found.as_str()).is_none() {
                return Some(found.as_str());
            }
            // Try again from the next character after where this match started.
            start = found.start()
                + branch[found.start()..]
                    .chars()
                    .next()
                    .map_or(1, char::len_utf8);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::DEFAULT_KEY_PATTERN;

    fn default_pattern() -> KeyPattern {
        KeyPattern::new(DEFAULT_KEY_PATTERN).unwrap()
    }

    #[test]
    fn default_pattern_accepts_and_rejects() {
        let keys = default_pattern();
        for good in ["ABC-123", "A1-1", "XAP-34"] {
            assert_eq!(keys.validate(good).unwrap().as_str(), good);
        }
        for bad in [
            "abc-1",
            "ABC-",
            "ABC-12x",
            "A-1",
            "ABC-\u{0661}",
            " ABC-1",
            "ABC-1\n",
        ] {
            assert!(keys.validate(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn any_pattern_rejects_paths() {
        let keys = KeyPattern::new(".*").unwrap();
        let long = "a".repeat(MAX_KEY_LEN + 1);
        for bad in [
            "../x",
            "a/b",
            "a\\b",
            ".hidden",
            "x.",
            "CON",
            "aux",
            "nul.x",
            "Com1",
            "",
            "..",
            "-x",
            "a\0b",
            "é1",
            long.as_str(),
        ] {
            let error = keys.validate(bad).unwrap_err();
            assert!(
                matches!(error, TicketError::InvalidKey { .. }),
                "{bad:?}: {error}"
            );
        }
        let longest = "a".repeat(MAX_KEY_LEN);
        assert!(keys.validate(&longest).is_ok());
        assert!(keys.validate("a.b_c-1").is_ok());
    }

    #[test]
    fn bad_or_huge_pattern_is_an_error_naming_it() {
        let huge = format!("({})", "a{1000}".repeat(100));
        let too_long = "a".repeat(MAX_PATTERN_LEN + 1);
        for pattern in [
            "a)(b",
            "(",
            "[",
            "",
            "a{2,1}",
            huge.as_str(),
            too_long.as_str(),
        ] {
            let error = KeyPattern::new(pattern).unwrap_err();
            let TicketError::InvalidKeyPattern { pattern: named, .. } = &error else {
                panic!("{pattern:?}: {error:?}");
            };
            assert_eq!(named, pattern);
        }
    }

    #[test]
    fn compiled_size_is_capped_at_8_kib() {
        // 100 five-letter prefixes: well under 1024 characters, fine at 1 MiB, refused at 8 KiB.
        let prefixes: Vec<String> = (0..100u8)
            .map(|i| {
                let a = char::from(b'A' + i / 26);
                let b = char::from(b'A' + i % 26);
                format!("{a}{b}PRJ")
            })
            .collect();
        let pattern = format!(r"(?:{})-\d+", prefixes.join("|"));
        assert!(pattern.len() < 1024);
        assert!(
            regex_lite::RegexBuilder::new(&pattern)
                .size_limit(1 << 20)
                .build()
                .is_ok()
        );
        assert!(matches!(
            KeyPattern::new(&pattern),
            Err(TicketError::InvalidKeyPattern { .. })
        ));
        // A handful of prefixes is fine.
        assert!(KeyPattern::new(r"(?:XAP|ABC|DEF)-\d+").is_ok());
    }

    #[test]
    fn finds_key_in_branch() {
        let keys = default_pattern();
        let cases = [
            ("feat/XAP-34-cache", Some("XAP-34")),
            ("XAP-34", Some("XAP-34")),
            ("fix/XAP-1_typo", Some("XAP-1")),
            ("feat/XAP-34x-then-XAP-35", Some("XAP-35")),
            ("main", None),
            ("fix/xap-1", None),
            ("myXAP-34", None),
            ("feat/ABC-12x", None),
            ("", None),
        ];
        for (branch, expected) in cases {
            assert_eq!(keys.find_in_branch(branch), expected, "{branch:?}");
        }
        // The cap is 255 bytes: these lengths are literal, not taken from the constant.
        let at_limit = format!("feat/XAP-1-{}", "a".repeat(255 - "feat/XAP-1-".len()));
        assert_eq!(at_limit.len(), 255);
        assert_eq!(keys.find_in_branch(&at_limit), Some("XAP-1"));
        let over = format!("{at_limit}a");
        assert_eq!(over.len(), 256);
        assert_eq!(keys.find_in_branch(&over), None);
        let lower = KeyPattern::new(r"[a-z]+-\d+").unwrap();
        assert_eq!(lower.find_in_branch("feat/xap-7-thing"), Some("xap-7"));
        // A match that fails the file-name rule is skipped, and the search goes on from the
        // next character.
        let loose = KeyPattern::new(r"[a-z.]+-\d+").unwrap();
        assert_eq!(loose.find_in_branch("x/.hidden-1"), Some("hidden-1"));
    }
}
