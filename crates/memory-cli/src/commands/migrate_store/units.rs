use memory_core::namespaces::encode_namespace;
use memory_service::vector_store::SIDECAR;

use super::side::{Side, TOKENS, render_sidecar};

const CHUNK: usize = 1 << 20;
const BATCH: usize = 500;

#[derive(Clone, Copy, Debug, Default)]
pub struct Opts {
    pub fail_after: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    pub memories: usize,
    pub keys: usize,
    pub vectors: usize,
}

struct Steps {
    n: usize,
    limit: Option<usize>,
}

impl Steps {
    fn tick(&mut self) -> Result<(), String> {
        self.n += 1;
        if self.limit.is_some_and(|l| self.n > l) {
            return Err(format!("interrupted after {} writes", self.n - 1));
        }
        Ok(())
    }
}

/// Line-aligned pieces of about `CHUNK` bytes; a longer line stays whole.
#[must_use]
pub fn chunks(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        if rest.len() <= CHUNK {
            out.push(rest);
            break;
        }
        let b = rest.as_bytes();
        let cut = b[..CHUNK]
            .iter()
            .rposition(|c| *c == b'\n')
            .or_else(|| {
                b[CHUNK..]
                    .iter()
                    .position(|c| *c == b'\n')
                    .map(|i| CHUNK + i)
            })
            .map_or(rest.len(), |i| i + 1);
        out.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    out
}

fn journal(key: &str) -> bool {
    key.ends_with(".jsonl")
}

async fn is_empty(dst: &Side) -> Result<bool, String> {
    Ok(dst.memories().await?.is_empty()
        && dst.keys().await?.into_iter().all(|k| k == TOKENS)
        && dst.vector_layout().await?.is_empty())
}

/// Refuses what would lose or mix data before anything is written.
pub async fn preflight(src: &Side, dst: &Side, resume: bool) -> Result<(), String> {
    if !resume && !is_empty(dst).await? {
        return Err(format!(
            "the destination ({}) already holds data; empty it, pick another location, or pass --resume to continue an interrupted run",
            dst.label
        ));
    }
    if dst.vectors.is_none() {
        let layout = src.vector_layout().await?;
        for (ns, _) in &layout {
            let n = layout.iter().filter(|(x, _)| x == ns).count();
            if n > 1 {
                return Err(format!(
                    "namespace {ns} holds vectors in {n} embedding spaces; a {SIDECAR} sidecar holds one. Re-embed or forget the stale space first"
                ));
            }
        }
    }
    if let Some(p) = &dst.tokens
        && p.is_file()
        && let Some(want) = src.read(TOKENS).await?
        && dst.read(TOKENS).await?.as_deref() != Some(want.as_str())
    {
        return Err(format!(
            "{} already exists and differs from the source's token store; move it aside first",
            p.display()
        ));
    }
    Ok(())
}

pub async fn copy(src: &Side, dst: &Side, opts: Opts) -> Result<Copied, String> {
    let mut steps = Steps {
        n: 0,
        limit: opts.fail_after,
    };
    let mut c = Copied::default();
    for f in src.memories().await? {
        steps.tick()?;
        dst.put(&f).await?;
        c.memories += 1;
    }
    for k in src.keys().await? {
        let Some(body) = src.read(&k).await? else {
            continue;
        };
        if journal(&k) {
            let have = dst.read(&k).await?.unwrap_or_default();
            let Some(rest) = body.strip_prefix(have.as_str()) else {
                return Err(format!(
                    "state: {k} in the destination is not a prefix of the source; it was changed outside this migration"
                ));
            };
            for piece in chunks(rest) {
                steps.tick()?;
                dst.append(&k, piece).await?;
            }
        } else {
            steps.tick()?;
            dst.write(&k, &body).await?;
        }
        c.keys += 1;
    }
    for (ns, space) in src.vector_layout().await? {
        let rows = src.vector_rows(&ns, &space.id).await?;
        c.vectors += rows.len();
        match &dst.vectors {
            Some(v) => {
                for batch in rows.chunks(BATCH) {
                    steps.tick()?;
                    v.upsert(&space, batch.to_vec())
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            None => {
                steps.tick()?;
                let key = format!("{}/{SIDECAR}", encode_namespace(&ns));
                dst.state
                    .write(&key, &render_sidecar(&space, &rows))
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_cut_after_a_newline_and_cover_the_body() {
        let line = format!("{}\n", "x".repeat(400_000));
        let body = line.repeat(6);
        let parts = chunks(&body);
        assert_eq!(parts.concat(), body);
        assert!(parts.iter().all(|p| p.ends_with('\n') && p.len() <= CHUNK));
        assert_eq!(parts.len(), 3);
        let long = "y".repeat(CHUNK + 10);
        assert_eq!(chunks(&long), vec![long.as_str()]);
        assert!(chunks("").is_empty());
    }

    #[test]
    fn chunks_survive_a_multibyte_char_across_the_limit() {
        let body = format!("{}\u{e9}\n{}\n", "x".repeat(CHUNK - 1), "y".repeat(10));
        assert!(!body.is_char_boundary(CHUNK));
        let parts = chunks(&body);
        assert_eq!(parts.concat(), body);
        assert_eq!(parts.len(), 2);
        let wide = format!("{}\n", "\u{1f600}".repeat(CHUNK / 3));
        assert_eq!(chunks(&wide.repeat(2)).concat(), wide.repeat(2));
    }
}
