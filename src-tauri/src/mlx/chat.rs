//! Chat streaming: SSE line parsing.

/// Outcome of feeding one SSE line into the accumulator.
#[derive(Debug, PartialEq)]
pub(super) enum SseStep {
    Continue,
    Done,
}

/// Pure SSE line-parsing step extracted from the streaming read loop:
/// feed one raw line (newline included, exactly as `read_line` yields
/// it) and the assembled reply; appends any
/// `choices[0].delta.content` text to `full`. Callers detect appended
/// text by comparing `full`'s length across the call.
pub(super) fn feed_sse_line(line: &str, full: &mut String) -> Result<SseStep, String> {
    let l = line.trim_end();
    if l.is_empty() || l.starts_with(':') {
        return Ok(SseStep::Continue);
    }
    let Some(data) = l.strip_prefix("data: ") else {
        return Ok(SseStep::Continue);
    };
    if data.trim() == "[DONE]" {
        return Ok(SseStep::Done);
    }
    // Fixed string only: the raw line is model output, which under the
    // ask flow can echo retrieved mail — error strings must never
    // carry message-derived text.
    let v: serde_json::Value = serde_json::from_str(data).map_err(|_| "invalid SSE data")?;
    if let Some(piece) = v["choices"][0]["delta"]["content"].as_str() {
        if !piece.is_empty() {
            full.push_str(piece);
        }
    }
    Ok(SseStep::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- feed_sse_line ----

    #[test]
    fn sse_first_chunk_with_role_appends_content() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"1\"}}]}\n",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert_eq!(full, "1");
    }

    #[test]
    fn sse_mid_stream_chunk_with_content_and_role_appends() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\",\",\"role\":\"assistant\"}}]}",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert_eq!(full, ",");
    }

    #[test]
    fn sse_terminal_chunk_with_finish_reason_appends_nothing() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert!(full.is_empty());
    }

    #[test]
    fn sse_done_marker_stops_stream() {
        let mut full = String::new();
        assert_eq!(
            feed_sse_line("data: [DONE]\n", &mut full),
            Ok(SseStep::Done)
        );
        assert!(full.is_empty());
    }

    #[test]
    fn sse_empty_and_comment_lines_are_skipped() {
        let mut full = String::new();
        for l in ["", "\n", "\r\n", "   \n", ": keep-alive comment\n"] {
            assert_eq!(
                feed_sse_line(l, &mut full),
                Ok(SseStep::Continue),
                "line {l:?}"
            );
        }
        assert!(full.is_empty());
    }

    #[test]
    fn sse_data_without_space_is_skipped() {
        // Strict "data: " prefix (single space): "data:{...}" without the
        // space is skipped. WHATWG SSE also allows the no-space form;
        // this test pins the strict behavior.
        let mut full = String::new();
        let step = feed_sse_line("data:{\"no-space-prefix\":true}", &mut full);
        assert_eq!(step, Ok(SseStep::Continue));
        assert!(full.is_empty());
    }

    #[test]
    fn sse_invalid_json_is_fixed_error_without_raw_data() {
        let mut full = String::new();
        let err = feed_sse_line("data: {not json", &mut full).unwrap_err();
        // The raw line is model output and may echo retrieved mail —
        // the error must be a fixed string, never the data.
        assert_eq!(err, "invalid SSE data");
        assert!(full.is_empty());
    }

    #[test]
    fn sse_multi_token_accumulation() {
        let mut full = String::new();
        let lines = [
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"1\"}}]}\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\",\",\"role\":\"assistant\"}}]}\r\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" 2\"}}]}\n",
            "data: [DONE]\n",
        ];
        assert_eq!(feed_sse_line(lines[0], &mut full), Ok(SseStep::Continue));
        assert_eq!(feed_sse_line(lines[1], &mut full), Ok(SseStep::Continue));
        assert_eq!(feed_sse_line(lines[2], &mut full), Ok(SseStep::Continue));
        assert_eq!(feed_sse_line(lines[3], &mut full), Ok(SseStep::Done));
        assert_eq!(full, "1, 2");
    }

    #[test]
    fn sse_empty_content_delta_is_skipped() {
        let mut full = String::new();
        let step = feed_sse_line(
            "data: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}",
            &mut full,
        );
        assert_eq!(step, Ok(SseStep::Continue));
        assert!(full.is_empty());
    }
}
