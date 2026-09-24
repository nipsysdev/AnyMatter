//! Passage splitting for message embedding.

/// Window size in chars: ~400 tokens at e5's ~4 chars/token, well under the
/// 512-token ceiling where fastembed truncates silently.
const CHUNK_CHARS: usize = 1600;
/// Adjacent windows share a tail so a sentence split across a boundary stays
/// findable in both passages.
const CHUNK_OVERLAP_CHARS: usize = 240;
/// Upper bound on passages per email; long mail keeps its head embedded.
const MAX_PASSAGES: usize = 16;

/// Split one email into embedding passages. The first passage is the subject
/// joined to the body head (the subject is meaning-bearing); longer bodies
/// continue as overlapping windows of the combined text. Whitespace-only
/// subject and body yield no passages — callers skip the email entirely.
pub fn passages_for_email(subject: &str, body: &str) -> Vec<String> {
    let subject = subject.trim();
    let body = body.trim();
    if subject.is_empty() && body.is_empty() {
        return Vec::new();
    }
    let combined = if subject.is_empty() {
        body.to_string()
    } else if body.is_empty() {
        subject.to_string()
    } else {
        format!("{subject}\n\n{body}")
    };
    windowed_chunks(&combined)
}

fn windowed_chunks(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let step = CHUNK_CHARS - CHUNK_OVERLAP_CHARS;
    let mut chunks: Vec<String> = Vec::new();
    let mut start = 0;
    loop {
        let end = floor_char_boundary(text, (start + CHUNK_CHARS).min(text.len()));
        let chunk = text[start..end].trim_end();
        if !chunk.is_empty() {
            chunks.push(chunk.to_string());
        }
        if end == text.len() || chunks.len() == MAX_PASSAGES {
            break;
        }
        start = floor_char_boundary(text, start + step);
        if start >= text.len() {
            break;
        }
    }
    chunks
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut i = index.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_email_is_one_passage_with_subject() {
        let passages = passages_for_email("Quarterly report", "Numbers attached.");
        assert_eq!(passages, vec!["Quarterly report\n\nNumbers attached."]);
    }

    #[test]
    fn empty_subject_and_body_yield_no_passages() {
        assert!(passages_for_email("", "").is_empty());
        assert!(passages_for_email("   ", "\n\t  \n").is_empty());
    }

    #[test]
    fn subject_alone_still_embeds() {
        assert_eq!(passages_for_email("Lunch?", ""), vec!["Lunch?"]);
    }

    #[test]
    fn body_alone_skips_the_joiner() {
        assert_eq!(passages_for_email("", "Just a body."), vec!["Just a body."]);
    }

    #[test]
    fn long_body_caps_at_sixteen_passages() {
        let body: String = (0..30_000).map(|i| format!("t{i:05} ")).collect();
        let passages = passages_for_email("Big mail", &body);
        assert_eq!(passages.len(), MAX_PASSAGES);
        assert!(passages.iter().all(|p| p.len() <= CHUNK_CHARS));
    }

    #[test]
    fn consecutive_passages_overlap() {
        let body: String = (0..2_000).map(|i| format!("t{i:05}")).collect();
        let passages = passages_for_email("", &body);
        assert!(passages.len() > 1);
        for pair in passages.windows(2) {
            let tail = &pair[0][pair[0].len() - CHUNK_OVERLAP_CHARS..];
            assert!(
                pair[1].starts_with(tail),
                "adjacent passages must share a {}-char tail",
                CHUNK_OVERLAP_CHARS
            );
        }
    }

    #[test]
    fn splitting_is_deterministic() {
        let body: String = (0..5_000).map(|i| format!("t{i:05} ")).collect();
        assert_eq!(
            passages_for_email("Repeat", &body),
            passages_for_email("Repeat", &body)
        );
    }

    #[test]
    fn windows_never_cut_multibyte_characters() {
        let body = "é".repeat(4_000);
        for passage in passages_for_email("", &body) {
            assert!(passage.chars().all(|c| c == 'é'));
        }
    }
}
