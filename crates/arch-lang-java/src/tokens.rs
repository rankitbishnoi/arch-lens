//! Signatures and body hashes, built from tokens so that whitespace and comments never matter.

/// Node kinds whose whole text is one token: literals keep their inner whitespace.
pub(crate) const ATOMIC: [&str; 3] = ["string_literal", "character_literal", "text_block"];

/// Comment node kinds, left out of signatures and hashes.
pub(crate) const COMMENTS: [&str; 2] = ["line_comment", "block_comment"];

/// A signature being written: tokens joined with one fixed spacing.
#[derive(Debug, Default)]
pub(crate) struct Signature {
    text: String,
    previous: Option<String>,
}

impl Signature {
    /// Appends `token`. `opens_type_parameters` is true for the `<` that opens a declaration's
    /// type parameters, which stands apart from the word before it (`public <T> T m()`), unlike
    /// the `<` of type arguments (`List<String>`).
    pub(crate) fn push(&mut self, token: &str, opens_type_parameters: bool) {
        if token == ";" {
            return;
        }
        if let Some(previous) = &self.previous
            && space_between(previous, token, opens_type_parameters)
        {
            self.text.push(' ');
        }
        self.text.push_str(token);
        self.previous = Some(token.to_owned());
    }

    /// The signature written so far.
    pub(crate) fn finish(self) -> String {
        self.text
    }
}

/// Whether one space goes between `previous` and `next`.
fn space_between(previous: &str, next: &str, opens_type_parameters: bool) -> bool {
    if previous == "," {
        return true;
    }
    if matches!(previous, "(" | "[" | "@" | "." | "<") {
        return false;
    }
    if next == "<" {
        return opens_type_parameters;
    }
    !matches!(next, "(" | ")" | "[" | "]" | "," | "." | "..." | ">")
}

/// A body being hashed: its tokens, each after its length, so that two different token lists
/// never give the same bytes.
#[derive(Debug, Default)]
pub(crate) struct Body {
    bytes: Vec<u8>,
}

impl Body {
    /// Appends one token.
    pub(crate) fn push(&mut self, token: &[u8]) {
        self.bytes
            .extend_from_slice(&(token.len() as u64).to_le_bytes());
        self.bytes.extend_from_slice(token);
    }

    /// The bytes to hash.
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::Signature;

    fn sign(tokens: &[(&str, bool)]) -> String {
        let mut s = Signature::default();
        for (t, open) in tokens {
            s.push(t, *open);
        }
        s.finish()
    }

    #[test]
    fn spacing_matches_the_documented_examples() {
        let generic = [
            ("public", false),
            ("<", true),
            ("T", false),
            ("extends", false),
            ("Article", false),
            (">", false),
            ("T", false),
            ("newer", false),
            ("(", false),
            ("T", false),
            ("first", false),
            (",", false),
            ("T", false),
            ("second", false),
            (")", false),
        ];
        assert_eq!(
            sign(&generic),
            "public <T extends Article> T newer(T first, T second)"
        );
        let varargs = [
            ("List", false),
            ("<", false),
            ("Article", false),
            (">", false),
            ("tagged", false),
            ("(", false),
            ("String", false),
            ("...", false),
            ("tags", false),
            (")", false),
            (";", false),
        ];
        assert_eq!(sign(&varargs), "List<Article> tagged(String... tags)");
        let annotated = [
            ("@", false),
            ("GetMapping", false),
            ("(", false),
            ("\"/a\"", false),
            (")", false),
            ("int", false),
            ("[", false),
            ("]", false),
            ("n", false),
            ("(", false),
            (")", false),
        ];
        assert_eq!(sign(&annotated), "@GetMapping(\"/a\") int[] n()");
    }
}
