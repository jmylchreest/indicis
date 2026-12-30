use serde::{Deserialize, Serialize};
use unicode_general_category::{GeneralCategory as C, get_general_category};
use zeroize::{Zeroize, Zeroizing};

/// A normalised term and its original UTF-8 byte interval.
pub struct Token {
    /// Searchable spelling.
    pub term: String,
    /// Inclusive start.
    pub start: usize,
    /// Exclusive end.
    pub end: usize,
}

/// Versioned tokenisation profiles.
#[derive(Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Analyser {
    /// Colophon simple-1.
    #[default]
    #[serde(rename = "simple-1")]
    Simple,
    /// Unicode 17 with NFC and simple case folding.
    #[serde(rename = "simple-2")]
    Simple2,
    /// Unicode 17 with NFC and full case folding, including expansions.
    #[serde(rename = "simple-2-full")]
    Simple2Full,
    /// Whole value.
    #[serde(rename = "keyword-1")]
    Keyword,
    /// Preserve punctuation.
    #[serde(rename = "whitespace-1")]
    Whitespace,
    /// Full argument plus components, without shell expansion.
    #[serde(rename = "shell-1")]
    Shell,
    /// Original path and components.
    #[serde(rename = "path-1")]
    Path,
    /// Split identifiers including acronyms.
    #[serde(rename = "identifier-1")]
    Identifier,
    /// Sliding windows in Unicode scalars.
    #[serde(rename = "ngram-1")]
    Ngram(std::num::NonZeroU8),
    /// Prefix windows up to the supplied length.
    #[serde(rename = "edge-1")]
    Edge(std::num::NonZeroU8),
}

#[must_use]
/// Simple lowercase mapping.
pub fn fold(s: &str) -> String {
    s.chars().filter_map(|c| c.to_lowercase().next()).collect()
}
fn word(c: char) -> bool {
    matches!(
        get_general_category(c),
        C::LowercaseLetter
            | C::UppercaseLetter
            | C::TitlecaseLetter
            | C::ModifierLetter
            | C::OtherLetter
            | C::DecimalNumber
            | C::LetterNumber
            | C::OtherNumber
    )
}
impl Analyser {
    /// Resolve a built-in static index analyser. Unknown names are not compatible.
    #[must_use]
    pub fn from_static_id(id: &str) -> Option<Self> {
        match id {
            "simple-1" => Some(Self::Simple),
            "identifier-1" => Some(Self::Identifier),
            "simple-2" => Some(Self::Simple2),
            "simple-2-full" => Some(Self::Simple2Full),
            _ => None,
        }
    }

    pub(crate) const fn unicode17(self) -> bool {
        matches!(self, Self::Simple2 | Self::Simple2Full)
    }

    pub(crate) fn normalise(self, text: &str) -> String {
        if self.unicode17() {
            crate::unicode17::fold(text, self == Self::Simple2Full)
        } else {
            fold(text)
        }
    }

    /// Produce terms without modifying the source.
    #[must_use]
    pub fn tokens(self, s: &str) -> Vec<Token> {
        let mut out = vec![];
        self.for_each_token(s, |token| out.push(token));
        out
    }

    // Streaming writers need the identical token boundaries and normalisation
    // without retaining an array proportional to the number of occurrences.
    pub(crate) fn for_each_token(self, s: &str, mut visit: impl FnMut(Token)) {
        let mut emit = |a: usize, b: usize| {
            if a < b {
                visit(Token {
                    term: fold(&s[a..b]),
                    start: a,
                    end: b,
                });
            }
        };
        match self {
            Self::Simple2 | Self::Simple2Full => {
                crate::unicode17::for_each_token(s, self == Self::Simple2Full, visit);
            }
            Self::Keyword => emit(0, s.len()),
            Self::Ngram(n) | Self::Edge(n) => {
                let n = usize::from(n.get());
                let offsets: Vec<_> = s.char_indices().map(|(i, _)| i).chain([s.len()]).collect();
                if matches!(self, Self::Edge(_)) {
                    for &end in offsets.iter().skip(1).take(n) {
                        emit(0, end);
                    }
                } else {
                    for w in offsets.windows(n + 1) {
                        emit(w[0], w[n]);
                    }
                }
            }
            Self::Whitespace | Self::Shell | Self::Path => {
                let mut start = 0;
                for (i, c) in s.char_indices().chain([(s.len(), ' ')]) {
                    if i == s.len() || (self != Self::Path && c.is_whitespace()) {
                        if i > start {
                            visit(Token {
                                term: fold(&s[start..i]),
                                start,
                                end: i,
                            });
                            if self != Self::Whitespace {
                                for mut t in Self::Simple.tokens(&s[start..i]) {
                                    t.start += start;
                                    t.end += start;
                                    if t.start != start || t.end != i {
                                        visit(t);
                                    }
                                }
                            }
                        }
                        start = i + c.len_utf8();
                    }
                }
            }
            Self::Simple | Self::Identifier => {
                let mut start = 0;
                let mut prev = ' ';
                let mut it = s.char_indices().peekable();
                while let Some((i, c)) = it.next() {
                    if !word(c) {
                        emit(start, i);
                        start = i + c.len_utf8();
                    } else if self == Self::Identifier
                        && c.is_uppercase()
                        && (prev.is_lowercase()
                            || prev.is_numeric()
                            || (prev.is_uppercase()
                                && it.peek().is_some_and(|(_, n)| n.is_lowercase())))
                    {
                        emit(start, i);
                        start = i;
                    }
                    prev = c;
                }
                emit(start, s.len());
            }
        }
    }
}

#[allow(clippy::many_single_char_names)]
#[must_use]
/// Prefix edit distance predicate.
pub fn fuzzy(q: &str, t: &str) -> bool {
    let m = q.chars().count();
    let k = if m <= 4 { 1 } else { 2 };
    let b = Zeroizing::new(t.chars().take(m + k).collect::<Vec<_>>());
    let mut row = Zeroizing::new((0..=b.len()).collect::<Vec<_>>());
    for (i, a) in q.chars().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, c) in b.iter().enumerate() {
            let next = (row[j] + 1)
                .min(row[j + 1] + 1)
                .min(diag + usize::from(a != *c));
            diag = row[j + 1];
            row[j + 1] = next;
        }
    }
    row.iter().any(|&x| x <= k)
}
impl Drop for Token {
    fn drop(&mut self) {
        self.term.zeroize();
    }
}
