use unicode_normalization::UnicodeNormalization;

pub fn fold(value: &str) -> String {
    value.to_lowercase().nfc().collect()
}

pub fn tokens(value: &str) -> impl Iterator<Item = &str> + Clone {
    value
        .split(|ch: char| {
            !ch.is_alphanumeric() && !unicode_normalization::char::is_combining_mark(ch)
        })
        .filter(|token| !token.is_empty())
}
