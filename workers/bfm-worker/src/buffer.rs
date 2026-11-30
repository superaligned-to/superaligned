use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const SPOOL: &str = "spool.jsonl";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    pub role: String,
    pub content: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Line {
    session: String,
    #[serde(flatten)]
    turn: Turn,
}

struct Pending {
    turns: Vec<Turn>,
    seen: Instant,
    ended: bool,
}

struct State {
    file: File,
    sessions: BTreeMap<String, Pending>,
}

pub struct Buffer {
    path: PathBuf,
    state: Mutex<State>,
}

fn append(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("open spool {}: {e}", path.display()))
}

fn encode(session: &str, turn: &Turn) -> Result<String, String> {
    serde_json::to_string(&Line {
        session: session.to_owned(),
        turn: turn.clone(),
    })
    .map_err(|e| format!("encode spool line: {e}"))
}

fn replay(path: &Path) -> Result<BTreeMap<String, Pending>, String> {
    let mut out: BTreeMap<String, Pending> = BTreeMap::new();
    let Ok(f) = File::open(path) else {
        return Ok(out);
    };
    let now = Instant::now();
    for raw in BufReader::new(f).lines() {
        let raw = raw.map_err(|e| format!("read spool {}: {e}", path.display()))?;
        let Ok(line) = serde_json::from_str::<Line>(&raw) else {
            continue;
        };
        out.entry(line.session)
            .or_insert_with(|| Pending {
                turns: Vec::new(),
                seen: now,
                ended: false,
            })
            .turns
            .push(line.turn);
    }
    Ok(out)
}

impl Buffer {
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let path = dir.join(SPOOL);
        let sessions = replay(&path)?;
        let buf = Self {
            state: Mutex::new(State {
                file: append(&path)?,
                sessions,
            }),
            path,
        };
        buf.rewrite(&mut buf.lock())?;
        Ok(buf)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn rewrite(&self, st: &mut State) -> Result<(), String> {
        let tmp = self.path.with_extension("jsonl.tmp");
        let mut body = String::new();
        for (s, p) in &st.sessions {
            for t in &p.turns {
                body.push_str(&encode(s, t)?);
                body.push('\n');
            }
        }
        std::fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("replace {}: {e}", self.path.display()))?;
        st.file = append(&self.path)?;
        Ok(())
    }

    pub fn push(&self, session: &str, turn: Turn) -> Result<(), String> {
        let line = encode(session, &turn)?;
        let mut st = self.lock();
        writeln!(st.file, "{line}")
            .and_then(|()| st.file.flush())
            .map_err(|e| format!("append spool: {e}"))?;
        let p = st.sessions.entry(session.to_owned()).or_insert(Pending {
            turns: Vec::new(),
            seen: Instant::now(),
            ended: false,
        });
        p.turns.push(turn);
        p.seen = Instant::now();
        Ok(())
    }

    pub fn end(&self, session: &str) {
        if let Some(p) = self.lock().sessions.get_mut(session) {
            p.ended = true;
        }
    }

    #[must_use]
    pub fn due(&self, idle: Duration) -> Vec<(String, Vec<Turn>)> {
        self.lock()
            .sessions
            .iter()
            .filter(|(_, p)| p.ended || p.seen.elapsed() >= idle)
            .map(|(s, p)| (s.clone(), p.turns.clone()))
            .collect()
    }

    pub fn done(&self, session: &str, n: usize) -> Result<(), String> {
        let mut st = self.lock();
        let empty = match st.sessions.get_mut(session) {
            Some(p) => {
                p.turns.drain(..n.min(p.turns.len()));
                p.turns.is_empty()
            }
            None => return Ok(()),
        };
        if empty {
            st.sessions.remove(session);
        }
        self.rewrite(&mut st)
    }

    #[must_use]
    pub fn pending(&self) -> usize {
        self.lock().sessions.values().map(|p| p.turns.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("bfm-worker-buf-{}", uuid::Uuid::new_v4().simple()))
    }

    fn turn(id: &str) -> Turn {
        Turn {
            id: id.to_owned(),
            role: "user".to_owned(),
            content: format!("turn {id}"),
            at: "2026-11-30T10:00:00Z".to_owned(),
            workspace: None,
        }
    }

    #[test]
    fn turns_survive_a_restart_and_a_flushed_session_leaves_the_spool() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        for (s, id) in [("a", "1"), ("b", "2"), ("a", "3")] {
            b.push(s, turn(id)).unwrap_or_else(|e| panic!("{e}"));
        }
        drop(b);

        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.pending(), 3);
        assert!(b.due(Duration::from_secs(60)).is_empty());
        b.end("a");
        let due = b.due(Duration::from_secs(60));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].0, "a");
        assert_eq!(
            due[0].1.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["1", "3"]
        );
        b.done("a", 2).unwrap_or_else(|e| panic!("{e}"));
        drop(b);

        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        let left = b.due(Duration::ZERO);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0, "b");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_turn_that_arrives_during_a_flush_stays_and_a_torn_line_is_skipped() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        b.push("s", turn("1")).unwrap_or_else(|e| panic!("{e}"));
        let n = b.due(Duration::ZERO)[0].1.len();
        b.push("s", turn("2")).unwrap_or_else(|e| panic!("{e}"));
        b.done("s", n).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.due(Duration::ZERO)[0].1, [turn("2")]);
        drop(b);

        let mut f = append(&d.join(SPOOL)).unwrap_or_else(|e| panic!("{e}"));
        f.write_all(b"{\"session\":\"s\",\"id\":")
            .unwrap_or_else(|e| panic!("{e}"));
        drop(f);
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.pending(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
