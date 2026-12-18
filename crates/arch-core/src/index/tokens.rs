//! The words a definition is found by in text search, and the words of a search.

/// Splits `text` into lowercase words: at every character that is not a letter or digit,
/// between a lowercase and an uppercase letter (`orderService` → `order`, `service`), and
/// between digits and other characters (`v2api` → `v`, `2`, `api`).
pub(crate) fn words(text: &str, out: &mut Vec<String>) {
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for c in text.chars() {
        if !c.is_alphanumeric() {
            flush(&mut current, out);
            previous = None;
            continue;
        }
        if let Some(p) = previous {
            let boundary = (p.is_lowercase() && c.is_uppercase())
                || (p.is_ascii_digit() != c.is_ascii_digit());
            if boundary {
                flush(&mut current, out);
            }
        }
        current.extend(c.to_lowercase());
        previous = Some(c);
    }
    flush(&mut current, out);
}

fn flush(current: &mut String, out: &mut Vec<String>) {
    if !current.is_empty() {
        out.push(std::mem::take(current));
    }
}

/// The words a definition is stored under: those of its id, then of its label.
pub(crate) fn definition_words(id: &str, label: &str) -> Vec<String> {
    let mut out = Vec::new();
    words(id, &mut out);
    words(label, &mut out);
    out
}

/// The FTS5 query for `words`: every word as a quoted prefix, all of them required. A word is
/// made of letters and digits (and what lowercasing them gives), never a double quote, so
/// nothing a caller types can leave the quotes and reach FTS5's query syntax.
pub(crate) fn match_expression(words: &[String]) -> String {
    words
        .iter()
        .map(|w| format!("\"{w}\"*"))
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Whether every search word starts one of the definition's words.
pub(crate) fn matches(search: &[String], definition: &[String]) -> bool {
    search
        .iter()
        .all(|s| definition.iter().any(|d| d.starts_with(s.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        words(text, &mut out);
        out
    }

    #[test]
    fn splits_at_case_digits_and_punctuation() {
        assert_eq!(
            split("java:com.acme.OrderService#placeOrder(int)"),
            [
                "java", "com", "acme", "order", "service", "place", "order", "int"
            ]
        );
        assert_eq!(split("v2api"), ["v", "2", "api"]);
        assert_eq!(split("HTTPServer"), ["httpserver"]);
        assert_eq!(split("Ärger_größe"), ["ärger", "größe"]);
        assert!(split(" \"*() ").is_empty());
    }

    #[test]
    fn match_expression_quotes_every_word() {
        let words = split("NEAR(a b) OR \"x\"*");
        assert_eq!(
            match_expression(&words),
            "\"near\"* AND \"a\"* AND \"b\"* AND \"or\"* AND \"x\"*"
        );
        assert!(words.iter().all(|w| w.chars().all(char::is_alphanumeric)));
    }
}
