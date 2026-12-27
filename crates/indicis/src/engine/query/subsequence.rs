use super::{Evidence, Span, Weights};

// Greedy alignment gives the first possible scalar at each step. It is linear
// and cannot strand a later match by choosing an earlier occurrence.
pub(super) fn evaluate(query: &str, text: &str, w: &Weights, highlight: bool) -> Option<Evidence> {
    #[cfg(feature = "segments")]
    if !crate::CandidateQuery::Subsequence(query).matcher()(text) {
        return None;
    }
    let visible = highlight
        && w.policy
            .as_ref()
            .is_none_or(|p| p.get("text").is_some_and(|f| f.highlight));
    let mut out = Evidence::default();
    let mut chars = text.char_indices().peekable();
    let mut prev = None::<char>;
    let mut exact = true;
    for (i, needle) in query.chars().enumerate() {
        let mut gap = 0_u32;
        loop {
            let (start, c) = chars.next()?;
            let before = prev.replace(c);
            if c.to_lowercase().next() != needle.to_lowercase().next() {
                gap += 1;
                continue;
            }
            exact &= gap == 0;
            let boundary = before.is_none_or(|p| {
                !p.is_alphanumeric()
                    || c.is_uppercase()
                        && (p.is_lowercase() || chars.peek().is_some_and(|(_, n)| n.is_lowercase()))
            });
            out.score += f64::from(8 * u8::from(boundary) + 4 * u8::from(i > 0 && gap == 0))
                + 1. / (1. + f64::from(gap));
            if visible {
                out.spans.push(Span {
                    field: "text".into(),
                    start,
                    end: start + c.len_utf8(),
                });
            }
            break;
        }
    }
    // The query budget is 4096 bytes and each match contributes at most 13.
    if exact && chars.next().is_none() {
        out.score += 65536.;
    }
    out.score *= w.fields.get("text")?;
    Some(out)
}
