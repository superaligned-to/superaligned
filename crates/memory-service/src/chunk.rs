use memory_core::js_text::{is_js_whitespace, js_length, js_trim};

use crate::sha1::sha1_hex;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub index: usize,
    pub breadcrumb: Vec<String>,
    pub text: String,
    pub hash: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ChunkOptions {
    pub max_chars: Option<usize>,
    pub max_chunks: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkError(pub String);

impl std::fmt::Display for ChunkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ChunkError {}

const DEFAULT_MAX_CHARS: usize = 1500;
const DEFAULT_MAX_CHUNKS: usize = 400;

fn heading_of(line: &str) -> Option<(usize, &str)> {
    let depth = line.chars().take_while(|c| *c == '#').count();
    if depth == 0 || depth > 6 {
        return None;
    }
    let rest = &line[depth..];
    if !rest.starts_with(is_js_whitespace) {
        return None;
    }
    let title = js_trim(rest);
    if title.is_empty() || title.contains(['\r', '\u{2028}', '\u{2029}']) {
        return None;
    }
    Some((depth, title))
}

struct Section {
    breadcrumb: Vec<String>,
    lines: Vec<String>,
}

fn has_text(lines: &[String]) -> bool {
    lines.iter().any(|l| !js_trim(l).is_empty())
}

fn split_lines(text: &str) -> Vec<&str> {
    let parts: Vec<&str> = text.split('\n').collect();
    let last = parts.len() - 1;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            if i < last {
                p.strip_suffix('\r').unwrap_or(p)
            } else {
                p
            }
        })
        .collect()
}

fn sections(text: &str) -> Vec<Section> {
    let mut out = Vec::new();
    let mut path: Vec<Option<String>> = Vec::new();
    let mut cur = Section {
        breadcrumb: Vec::new(),
        lines: Vec::new(),
    };
    for line in split_lines(text) {
        let Some((depth, title)) = heading_of(line) else {
            cur.lines.push(line.to_owned());
            continue;
        };
        if has_text(&cur.lines) {
            out.push(cur);
        }
        path.truncate(depth - 1);
        while path.len() < depth - 1 {
            path.push(None);
        }
        path.push(Some(title.to_owned()));
        cur = Section {
            breadcrumb: path.iter().flatten().cloned().collect(),
            lines: Vec::new(),
        };
    }
    if has_text(&cur.lines) {
        out.push(cur);
    }
    out
}

fn split_paragraphs(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut run_start = 0;
    let mut run = 0;
    for (i, c) in text.char_indices() {
        if c == '\n' {
            if run == 0 {
                run_start = i;
            }
            run += 1;
            continue;
        }
        if run >= 2 {
            out.push(&text[start..run_start]);
            start = i;
        }
        run = 0;
    }
    if run >= 2 {
        out.push(&text[start..run_start]);
        start = text.len();
    }
    out.push(&text[start..]);
    out
}

fn pack(lines: &[String], max_chars: usize) -> Vec<String> {
    let joined = lines.join("\n");
    let paragraphs: Vec<&str> = split_paragraphs(&joined)
        .into_iter()
        .map(js_trim)
        .filter(|p| !p.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut buf = String::new();
    for p in paragraphs {
        if !buf.is_empty() && js_length(&buf) + js_length(p) + 2 > max_chars {
            out.push(std::mem::take(&mut buf));
            buf = p.to_owned();
            continue;
        }
        if buf.is_empty() {
            buf = p.to_owned();
        } else {
            buf = format!("{buf}\n\n{p}");
        }
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}

pub fn chunk_document(text: &str, opts: &ChunkOptions) -> Result<Vec<Chunk>, ChunkError> {
    let max_chars = opts.max_chars.unwrap_or(DEFAULT_MAX_CHARS);
    let max_chunks = opts.max_chunks.unwrap_or(DEFAULT_MAX_CHUNKS);
    if js_trim(text).is_empty() {
        return Ok(Vec::new());
    }
    let mut out: Vec<Chunk> = Vec::new();
    for section in sections(text) {
        for body in pack(&section.lines, max_chars) {
            let head = section
                .breadcrumb
                .iter()
                .enumerate()
                .map(|(i, c)| format!("{} {c}", "#".repeat(i + 1)))
                .collect::<Vec<_>>()
                .join("\n");
            let full = if head.is_empty() {
                body
            } else {
                format!("{head}\n\n{body}")
            };
            let hash = sha1_hex(full.as_bytes())[..16].to_owned();
            out.push(Chunk {
                index: out.len(),
                breadcrumb: section.breadcrumb.clone(),
                text: full,
                hash,
            });
            if out.len() > max_chunks {
                return Err(ChunkError(format!(
                    "document splits into more than {max_chunks} chunks; raise maxChunks or import it in parts"
                )));
            }
        }
    }
    Ok(out)
}
