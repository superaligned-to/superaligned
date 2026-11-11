//! The ingest log and the recall log are streams of one line per row. A body
//! written whole is split back into rows when a store opens, a slice at a time.

pub const CHUNKED: [&str; 2] = ["/ingest-log.jsonl", "/recall-log.jsonl"];

pub const SLICE: usize = 8 * 1024 * 1024;
pub const BATCH_ROWS: usize = 2_000;

#[must_use]
pub fn is_chunked(key: &str) -> bool {
    CHUNKED.iter().any(|suffix| key.ends_with(suffix))
}

#[derive(Default)]
pub struct Lines {
    carry: Vec<u8>,
}

impl Lines {
    pub fn feed(&mut self, slice: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut rest = slice;
        while let Some(i) = rest.iter().position(|b| *b == b'\n') {
            self.carry.extend_from_slice(&rest[..i]);
            rest = &rest[i + 1..];
            if let Some(line) = self.take() {
                out.push(line);
            }
        }
        self.carry.extend_from_slice(rest);
        out
    }

    pub fn finish(&mut self) -> Option<Vec<u8>> {
        self.take()
    }

    fn take(&mut self) -> Option<Vec<u8>> {
        let blank = self.carry.iter().all(u8::is_ascii_whitespace);
        let mut line = std::mem::take(&mut self.carry);
        if blank {
            return None;
        }
        line.push(b'\n');
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_a_slice_cut_anywhere() {
        let body = b"{\"a\":1}\n\n{\"b\":22}\n   \n{\"c\":3}";
        for cut in 0..=body.len() {
            let mut lines = Lines::default();
            let mut got = lines.feed(&body[..cut]);
            got.extend(lines.feed(&body[cut..]));
            got.extend(lines.finish());
            assert_eq!(
                got,
                vec![
                    b"{\"a\":1}\n".to_vec(),
                    b"{\"b\":22}\n".to_vec(),
                    b"{\"c\":3}\n".to_vec()
                ],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn only_ingest_log_and_recall_log_keys_are_chunked() {
        assert!(is_chunked("team/ingest-log.jsonl"));
        assert!(is_chunked("a/recall-log.jsonl"));
        assert!(!is_chunked("team/aliases.jsonl"));
        assert!(!is_chunked("team/ingest-log-dropped.json"));
    }
}
