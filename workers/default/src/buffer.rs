use std::collections::{BTreeMap, BTreeSet};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::cloud::{Cloud, Hold};

pub const SPOOL: &str = "spool.jsonl";
pub const FAILED: &str = "failed.jsonl";
pub const PROGRESS: &str = "learning.json";
pub const MAX_TRIES: u32 = 3;
const MAX_RETRIES: u32 = 3;
pub const MAX_HELD_BYTES: usize = 32 * 1024 * 1024;
const MIN_HOLD: Duration = Duration::from_secs(5);
const MAX_HOLD: Duration = Duration::from_secs(300);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
const RETRY_EVERY: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub id: String,
    pub role: String,
    pub content: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_group: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivered_playbook_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivered_playbook_summaries: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cloud: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub retries: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferStats {
    pub spool_sessions: usize,
    pub spool_turns: usize,
    pub failed_turns: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Requeued {
    pub turns: usize,
    pub sessions: usize,
    pub duplicates: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub at: String,
    pub message: String,
    #[serde(default)]
    pub provider: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub last_learned_at: Option<String>,
    pub last_problem: Option<Problem>,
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
    held: Option<Instant>,
    ended: bool,
    flush: bool,
    fails: u32,
}

impl Default for Pending {
    fn default() -> Self {
        Self {
            turns: Vec::new(),
            seen: Instant::now(),
            held: None,
            ended: false,
            flush: false,
            fails: 0,
        }
    }
}

struct Held {
    code: &'static str,
    wait: Duration,
    until: tokio::time::Instant,
}

struct State {
    file: Option<File>,
    sessions: BTreeMap<String, Pending>,
    held: Option<Held>,
    retried: Option<tokio::time::Instant>,
    progress: Progress,
}

pub struct Buffer {
    path: PathBuf,
    cloud: Option<Cloud>,
    state: Mutex<State>,
}

#[must_use]
pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.recursive(true).create(dir)
}

fn private_opts() -> OpenOptions {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.create(true);
    opts
}

fn make_private(path: &Path) {
    #[cfg(unix)]
    let _ = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    #[cfg(not(unix))]
    let _ = path;
}

pub(crate) fn create_private(path: &Path) -> std::io::Result<File> {
    let f = private_opts().write(true).truncate(true).open(path)?;
    make_private(path);
    Ok(f)
}

fn append(path: &Path) -> Result<File, String> {
    private_opts()
        .append(true)
        .open(path)
        .map_err(|e| format!("open spool {}: {e}", path.display()))
}

fn append_all(path: &Path, body: &str) -> Result<(), String> {
    let mut f = append(path)?;
    let len = f.metadata().map(|m| m.len());
    f.write_all(body.as_bytes()).map_err(|e| {
        if let Ok(len) = len {
            let _ = f.set_len(len);
        }
        format!("append {}: {e}", path.display())
    })
}

fn is_zero(n: &u32) -> bool {
    *n == 0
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
    for raw in lines(f) {
        let raw = raw.map_err(|e| format!("read spool {}: {e}", path.display()))?;
        let Ok(mut line) = serde_json::from_str::<Line>(&raw) else {
            continue;
        };
        line.turn.content = crate::scrub::scrub_text(&line.turn.content);
        for summary in &mut line.turn.delivered_playbook_summaries {
            *summary = crate::scrub::scrub_text(summary);
        }
        out.entry(line.session).or_default().turns.push(line.turn);
    }
    Ok(out)
}

fn lines(f: File) -> impl Iterator<Item = std::io::Result<String>> {
    BufReader::new(f)
        .split(b'\n')
        .map(|raw| raw.map(|b| String::from_utf8_lossy(&b).into_owned()))
}

fn next_batch(turns: &[Turn], cloud: bool) -> impl Fn(&Turn) -> bool + use<> {
    let batch = turns.iter().find_map(|t| t.batch.clone());
    move |t| !cloud || (t.cloud && t.batch == batch)
}

fn take(turns: &mut Vec<Turn>, mut n: usize, pick: impl Fn(&Turn) -> bool) -> Vec<Turn> {
    turns
        .extract_if(.., |t| {
            let hit = n > 0 && pick(t);
            n -= usize::from(hit);
            hit
        })
        .collect()
}

fn scrub_failed_file(path: &Path) -> Result<(), String> {
    let Ok(f) = File::open(path) else {
        return Ok(());
    };
    let mut kept = Vec::new();
    let mut changed = false;
    for raw in lines(f) {
        let raw = raw.map_err(|e| format!("read {}: {e}", path.display()))?;
        if let Ok(mut line) = serde_json::from_str::<Line>(&raw) {
            let scrubbed = crate::scrub::scrub_text(&line.turn.content);
            if scrubbed != line.turn.content {
                line.turn.content = scrubbed;
                kept.push(encode(&line.session, &line.turn)?);
                changed = true;
            } else {
                kept.push(raw);
            }
        } else {
            let scrubbed = crate::scrub::scrub_text(&raw);
            if scrubbed != raw {
                changed = true;
            }
            kept.push(scrubbed);
        }
    }
    if !changed {
        return Ok(());
    }
    let tmp = path.with_extension("jsonl.tmp");
    let mut body = kept.join("\n");
    if !body.is_empty() {
        body.push('\n');
    }
    let mut out = create_private(&tmp).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    out.write_all(body.as_bytes())
        .and_then(|()| out.sync_all())
        .map_err(|e| format!("write {}: {e}", tmp.display()))?;
    drop(out);
    if let Err(err) =
        std::fs::rename(&tmp, path).map_err(|e| format!("replace {}: {e}", path.display()))
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

impl Buffer {
    pub fn open(dir: &Path) -> Result<Self, String> {
        create_private_dir(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let path = dir.join(SPOOL);
        let sessions = replay(&path)?;
        let failed = dir.join(FAILED);
        scrub_failed_file(&failed)?;
        make_private(&failed);
        let progress = std::fs::read_to_string(dir.join(PROGRESS))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let buf = Self {
            state: Mutex::new(State {
                file: None,
                sessions,
                held: None,
                retried: None,
                progress,
            }),
            path,
            cloud: None,
        };
        buf.rewrite(&mut buf.lock())?;
        Ok(buf)
    }

    #[must_use]
    pub fn for_cloud(self, cloud: Option<Cloud>) -> Self {
        Self { cloud, ..self }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or(&self.path)
    }

    #[must_use]
    pub fn is_off(&self) -> bool {
        self.cloud.as_ref().is_some_and(Cloud::is_off)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ensure_file<'a>(&self, st: &'a mut State) -> Result<&'a mut File, String> {
        if st.file.is_none() {
            let file = append(&self.path)?;
            return Ok(st.file.insert(file));
        }
        st.file
            .as_mut()
            .ok_or_else(|| format!("open spool {}", self.path.display()))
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
        let mut f = create_private(&tmp).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.write_all(body.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        drop(f);
        st.file = None;
        if let Err(err) = std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("replace {}: {e}", self.path.display()))
        {
            let _ = std::fs::remove_file(&tmp);
            st.file = append(&self.path).ok();
            return Err(err);
        }
        st.file = Some(append(&self.path)?);
        Ok(())
    }

    pub fn push(&self, session: &str, mut turn: Turn) -> Result<(), String> {
        if self.is_off() {
            return Ok(());
        }
        turn.cloud = self.cloud.is_some();
        turn.content = crate::scrub::scrub_text(&turn.content);
        for summary in &mut turn.delivered_playbook_summaries {
            *summary = crate::scrub::scrub_text(summary);
        }
        let line = encode(session, &turn)?;
        let mut st = self.lock();
        let file = self.ensure_file(&mut st)?;
        writeln!(file, "{line}")
            .and_then(|()| file.flush())
            .map_err(|e| format!("append spool: {e}"))?;
        let p = st.sessions.entry(session.to_owned()).or_default();
        p.turns.push(turn);
        p.seen = Instant::now();
        Ok(())
    }

    pub fn record_playbooks_with_summaries(
        &self,
        session: &str,
        ids: &[String],
        summaries: &[String],
    ) -> Result<(), String> {
        if self.is_off() {
            return Ok(());
        }
        let mut clean_ids = Vec::new();
        for raw in ids {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !clean_ids.iter().any(|existing| existing == trimmed) {
                clean_ids.push(trimmed.to_owned());
            }
        }
        let mut clean_summaries = Vec::new();
        for raw in summaries {
            let scrubbed = crate::scrub::scrub_text(raw);
            let trimmed = scrubbed.trim();
            if !trimmed.is_empty() && !clean_summaries.iter().any(|existing| existing == trimmed) {
                clean_summaries.push(trimmed.to_owned());
            }
        }
        if clean_ids.is_empty() && clean_summaries.is_empty() {
            return Ok(());
        }
        let mut st = self.lock();
        let mut changed = false;
        if let Some(p) = st.sessions.get_mut(session)
            && let Some(last) = p.turns.last_mut()
            && last.cloud == self.cloud.is_some()
        {
            for id in clean_ids {
                if !last.delivered_playbook_ids.iter().any(|e| e == &id) {
                    last.delivered_playbook_ids.push(id);
                    changed = true;
                }
            }
            for summary in clean_summaries {
                if !last
                    .delivered_playbook_summaries
                    .iter()
                    .any(|e| e == &summary)
                {
                    last.delivered_playbook_summaries.push(summary);
                    changed = true;
                }
            }
        }
        if changed {
            self.rewrite(&mut st)?;
        }
        Ok(())
    }

    pub fn end(&self, session: &str) {
        if let Some(p) = self.lock().sessions.get_mut(session) {
            p.ended = true;
        }
    }

    pub fn flush_now(&self, session: &str) {
        if let Some(p) = self.lock().sessions.get_mut(session) {
            p.flush = true;
        }
    }

    #[must_use]
    pub fn due(&self, idle: Duration) -> Vec<(String, Vec<Turn>)> {
        let st = self.lock();
        let mut due: Vec<(&String, &Pending)> = st
            .sessions
            .iter()
            .filter(|(_, p)| p.ended || p.flush || p.seen.elapsed() >= idle)
            .collect();
        due.sort_by_key(|(_, p)| p.held.max(Some(p.seen)));
        due.into_iter()
            .map(|(s, p)| {
                let mut turns = p.turns.clone();
                turns.retain(next_batch(&p.turns, self.cloud.is_some()));
                (s.clone(), turns)
            })
            .filter(|(_, turns)| !turns.is_empty())
            .collect()
    }

    pub fn sending(&self, session: &str, turns: &[Turn]) -> Result<(), String> {
        let Some(first) = turns.first().filter(|t| t.batch.is_none()) else {
            return Ok(());
        };
        let mut st = self.lock();
        let Some(p) = st
            .sessions
            .get_mut(session)
            .filter(|_| self.cloud.is_some())
        else {
            return Ok(());
        };
        let fresh = p.turns.iter_mut().filter(|t| t.cloud && t.batch.is_none());
        for t in fresh.take(turns.len()) {
            t.batch = Some(first.id.clone());
        }
        self.rewrite(&mut st)
    }

    pub fn done(&self, session: &str, n: usize) -> Result<(), String> {
        let mut st = self.lock();
        let empty = match st.sessions.get_mut(session) {
            Some(p) => {
                let pick = next_batch(&p.turns, self.cloud.is_some());
                take(&mut p.turns, n, pick);
                p.held = None;
                p.flush = false;
                p.fails = 0;
                p.turns.is_empty()
            }
            None => return Ok(()),
        };
        if empty {
            st.sessions.remove(session);
        }
        self.rewrite(&mut st)
    }

    pub fn failed(&self, session: &str, n: usize) -> Result<bool, String> {
        let mut st = self.lock();
        let Some(p) = st.sessions.get_mut(session) else {
            return Ok(false);
        };
        p.fails += 1;
        p.ended = false;
        p.flush = false;
        p.seen = Instant::now();
        if p.fails < MAX_TRIES {
            return Ok(false);
        }
        let pick = next_batch(&p.turns, self.cloud.is_some());
        let mut body = String::new();
        for t in take(&mut p.turns.clone(), n, &pick) {
            body.push_str(&encode(session, &t)?);
            body.push('\n');
        }
        append_all(&self.path.with_file_name(FAILED), &body)?;
        take(&mut p.turns, n, pick);
        p.fails = 0;
        if p.turns.is_empty() {
            st.sessions.remove(session);
        }
        self.rewrite(&mut st)?;
        Ok(true)
    }

    pub fn requeue_failed(&self) -> Result<Requeued, String> {
        let mut st = self.lock();
        st.held = None;
        self.requeue(&mut st, None)
    }

    pub fn retry_failed(&self) -> Result<Requeued, String> {
        let mut st = self.lock();
        if self.cloud.is_some() || st.retried.is_some_and(|at| at.elapsed() < RETRY_EVERY) {
            return Ok(Requeued::default());
        }
        let out = self.requeue(&mut st, Some(MAX_RETRIES))?;
        if out.turns > 0 {
            st.retried = Some(tokio::time::Instant::now());
        }
        Ok(out)
    }

    fn requeue(&self, st: &mut State, limit: Option<u32>) -> Result<Requeued, String> {
        let path = self.path.with_file_name(FAILED);
        let Ok(f) = File::open(&path) else {
            return Ok(Requeued::default());
        };
        let mut seen: BTreeSet<(String, String)> = st
            .sessions
            .iter()
            .flat_map(|(s, p)| p.turns.iter().map(|t| (s.clone(), t.id.clone())))
            .collect();
        let waiting: BTreeSet<String> = limit
            .map(|_| st.sessions.keys().cloned().collect())
            .unwrap_or_default();
        let mut out = Requeued::default();
        let mut sessions = BTreeSet::new();
        let mut kept = String::new();
        for raw in lines(f) {
            let raw = raw.map_err(|e| format!("read {}: {e}", path.display()))?;
            let line = serde_json::from_str::<Line>(&raw).ok();
            let Some(mut line) = line.filter(|l| limit.is_none_or(|max| l.turn.retries < max))
            else {
                if limit.is_some() {
                    kept.push_str(&raw);
                    kept.push('\n');
                }
                continue;
            };
            if !seen.insert((line.session.clone(), line.turn.id.clone())) {
                out.duplicates += 1;
                continue;
            }
            if waiting.contains(&line.session) {
                kept.push_str(&raw);
                kept.push('\n');
                continue;
            }
            line.turn.retries = limit.map_or(0, |_| line.turn.retries + 1);
            let p = st.sessions.entry(line.session.clone()).or_default();
            p.flush = true;
            p.fails = 0;
            p.turns.push(line.turn);
            sessions.insert(line.session);
            out.turns += 1;
        }
        out.sessions = sessions.len();
        if out.turns > 0 {
            self.rewrite(st)?;
        }
        if limit.is_none() || out != Requeued::default() {
            aclp_hooks::files::write_atomic(&path, &kept, 0o600)
                .map_err(|e| format!("write {}: {e}", path.display()))?;
        }
        Ok(out)
    }

    fn save_progress(&self, st: &State) -> Result<(), String> {
        let path = self.path.with_file_name(PROGRESS);
        let body = serde_json::to_string(&st.progress)
            .map_err(|e| format!("encode {}: {e}", path.display()))?;
        aclp_hooks::files::write_atomic(&path, &body, 0o600)
            .map_err(|e| format!("write {}: {e}", path.display()))
    }

    pub fn learned(&self) -> Result<bool, String> {
        let mut st = self.lock();
        let resumed = st.held.take().is_some();
        st.progress.last_learned_at = Some(now());
        self.save_progress(&st)?;
        Ok(resumed)
    }

    pub fn problem(&self, provider: &str, message: &str) -> Result<(), String> {
        let mut st = self.lock();
        st.progress.last_problem = Some(Problem {
            at: now(),
            message: message.to_owned(),
            provider: provider.to_owned(),
        });
        self.save_progress(&st)
    }

    pub fn hold(&self, provider: &str, session: &str, hold: &Hold) -> Result<bool, String> {
        let mut st = self.lock();
        if let Some(p) = st.sessions.get_mut(session) {
            p.held = Some(Instant::now());
        }
        let prev = st.held.as_ref().filter(|h| h.code == hold.code);
        let changed = prev.is_none();
        let wait = match (prev, hold.retry_after) {
            (_, Some(after)) => after.clamp(MIN_HOLD, MAX_RETRY_AFTER),
            (Some(h), None) if h.until > tokio::time::Instant::now() => return Ok(false),
            (Some(h), None) => (h.wait * 2).min(MAX_HOLD),
            (None, None) => MIN_HOLD,
        };
        st.held = Some(Held {
            code: hold.code,
            wait,
            until: tokio::time::Instant::now() + wait,
        });
        if changed {
            st.progress.last_problem = Some(Problem {
                at: now(),
                message: hold.message.clone(),
                provider: provider.to_owned(),
            });
            self.save_progress(&st)?;
        }
        Ok(changed)
    }

    #[must_use]
    pub fn held(&self) -> bool {
        self.lock().held.is_some()
    }

    #[must_use]
    pub fn on_hold(&self) -> bool {
        self.lock()
            .held
            .as_ref()
            .is_some_and(|h| h.until > tokio::time::Instant::now())
    }

    pub fn drop_oldest(&self, max: usize) -> Result<usize, String> {
        let mut st = self.lock();
        let mut turns: Vec<(&str, &str, usize)> = st
            .sessions
            .iter()
            .flat_map(|(s, p)| {
                p.turns
                    .iter()
                    .filter(|t| t.cloud && t.batch.is_none())
                    .map(|t| (t.at.as_str(), s.as_str(), t.content.len()))
            })
            .collect();
        let mut size: usize = turns.iter().map(|(_, _, len)| len).sum();
        if size <= max {
            return Ok(0);
        }
        turns.sort_by_key(|(at, _, _)| *at);
        let mut dropped = 0;
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for (_, session, len) in turns {
            if size <= max / 10 * 9 {
                break;
            }
            size -= len;
            dropped += 1;
            *counts.entry(session.to_owned()).or_default() += 1;
        }
        for (session, n) in counts {
            if let Some(p) = st.sessions.get_mut(&session) {
                take(&mut p.turns, n, |t| t.cloud && t.batch.is_none());
            }
        }
        st.sessions.retain(|_, p| !p.turns.is_empty());
        self.rewrite(&mut st)?;
        Ok(dropped)
    }

    #[must_use]
    pub fn pending(&self) -> usize {
        self.lock().sessions.values().map(|p| p.turns.len()).sum()
    }

    #[must_use]
    pub fn stats(&self) -> BufferStats {
        let (spool_sessions, spool_turns) = {
            let st = self.lock();
            (
                st.sessions.len(),
                st.sessions.values().map(|p| p.turns.len()).sum(),
            )
        };
        let failed_path = self.path.with_file_name(FAILED);
        let failed_turns = File::open(&failed_path).map_or(0, |f| {
            lines(f)
                .map_while(Result::ok)
                .filter(|line| !line.trim().is_empty())
                .count()
        });
        BufferStats {
            spool_sessions,
            spool_turns,
            failed_turns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "superaligned-worker-buf-{}",
            uuid::Uuid::new_v4().simple()
        ))
    }

    fn turn(id: &str) -> Turn {
        Turn {
            id: id.to_owned(),
            role: "user".to_owned(),
            content: format!("turn {id}"),
            at: "2026-11-30T10:00:00Z".to_owned(),
            workspace: None,
            workspace_path: None,
            agent_id: None,
            harness: None,
            is_group: false,
            delivered_playbook_ids: Vec::new(),
            delivered_playbook_summaries: Vec::new(),
            cloud: false,
            batch: None,
            space: None,
            retries: 0,
        }
    }

    #[test]
    fn the_space_of_a_turn_survives_the_spool_and_the_failed_file() {
        let d = dir();
        let own = Turn {
            space: Some("A".to_owned()),
            ..turn("t1")
        };
        let turns = vec![own.clone(), turn("t2")];
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        for t in &turns {
            b.push("s1", t.clone()).unwrap_or_else(|e| panic!("{e}"));
        }
        let raw = std::fs::read_to_string(d.join(SPOOL)).unwrap_or_else(|e| panic!("{e}"));
        let general = r#"{"session":"s1","id":"t2","role":"user","content":"turn t2","at":"2026-11-30T10:00:00Z"}"#;
        assert_eq!(raw.lines().nth(1), Some(general));

        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.due(Duration::ZERO), [("s1".to_owned(), turns.clone())]);
        for _ in 0..MAX_TRIES {
            b.failed("s1", 2).unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(b.stats().failed_turns, 2);
        b.requeue_failed().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.due(Duration::ZERO), [("s1".to_owned(), turns)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn requeue_failed_moves_failed_turns_back_and_makes_them_due_now() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        b.push("a", turn("1")).unwrap_or_else(|e| panic!("{e}"));
        b.push("a", turn("2")).unwrap_or_else(|e| panic!("{e}"));
        for _ in 0..MAX_TRIES {
            b.failed("a", 2).unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(b.pending(), 0);
        assert_eq!(b.stats().failed_turns, 2);
        b.push("a", turn("2")).unwrap_or_else(|e| panic!("{e}"));

        let r = b.requeue_failed().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            r,
            Requeued {
                turns: 1,
                sessions: 1,
                duplicates: 1
            }
        );
        assert_eq!(b.stats().failed_turns, 0);
        let due = b.due(Duration::from_secs(3600));
        assert_eq!(due.len(), 1);
        assert_eq!(
            due[0].1.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            ["2", "1"]
        );
        drop(b);

        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.pending(), 2);
        assert_eq!(
            b.requeue_failed().unwrap_or_else(|e| panic!("{e}")),
            Requeued::default()
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    fn retried(id: &str, retries: u32) -> Turn {
        Turn {
            retries,
            ..turn(id)
        }
    }

    fn park(b: &Buffer, session: &str) {
        for i in 1..=MAX_TRIES {
            assert_eq!(b.failed(session, usize::MAX), Ok(i == MAX_TRIES));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failed_turns_come_back_once_an_hour_and_at_most_three_times() {
        let d = dir();
        let mut b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        b.push("a", turn("1")).unwrap_or_else(|e| panic!("{e}"));
        park(&b, "a");
        for round in 1..=MAX_RETRIES {
            let r = b.retry_failed().unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((r.turns, r.sessions), (1, 1), "round {round}");
            assert_eq!(b.stats().failed_turns, 0);
            assert_eq!(b.due(Duration::from_secs(60)).len(), 1);
            if round == 2 {
                b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
                b.state.lock().unwrap_or_else(|e| panic!("{e}")).retried =
                    Some(tokio::time::Instant::now());
            }
            park(&b, "a");
            let failed = std::fs::read_to_string(d.join(FAILED)).unwrap_or_default();
            assert!(
                failed.contains(&format!(r#""retries":{round}"#)),
                "{failed}"
            );
            assert_eq!(b.retry_failed(), Ok(Requeued::default()));
            tokio::time::advance(RETRY_EVERY).await;
        }
        assert_eq!(b.retry_failed(), Ok(Requeued::default()));
        assert_eq!(b.stats().failed_turns, 1);

        assert_eq!(b.requeue_failed().map(|r| r.turns), Ok(1));
        assert_eq!(b.stats().failed_turns, 0);
        let spool = std::fs::read_to_string(d.join(SPOOL)).unwrap_or_default();
        assert!(!spool.contains("retries"), "{spool}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn old_failed_turns_come_back_and_the_others_stay_in_the_file() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        let old = encode("old", &turn("1")).unwrap_or_else(|e| panic!("{e}"));
        let tried = encode("tried", &retried("2", MAX_RETRIES)).unwrap_or_else(|e| panic!("{e}"));
        let torn = r#"{"session":"torn"#;
        assert!(!old.contains("retries"), "{old}");
        std::fs::write(d.join(FAILED), format!("{old}\n{tried}\n{torn}\n"))
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(b.retry_failed().map(|r| r.turns), Ok(1));
        let due = b.due(Duration::from_secs(60));
        assert_eq!(due, [("old".to_owned(), vec![retried("1", 1)])]);
        let kept = std::fs::read_to_string(d.join(FAILED)).unwrap_or_default();
        assert_eq!(kept, format!("{tried}\n{torn}\n"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_turns_stay_in_the_file_while_their_session_has_newer_turns() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        for (s, id) in [("a", "1"), ("b", "2")] {
            b.push(s, turn(id)).unwrap_or_else(|e| panic!("{e}"));
            park(&b, s);
        }
        b.push("a", turn("3")).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(b.retry_failed().map(|r| r.turns), Ok(1));
        let due = b.due(Duration::from_secs(60));
        assert_eq!(due, [("b".to_owned(), vec![retried("2", 1)])]);
        assert_eq!(b.stats().failed_turns, 1);

        b.done("a", 1).unwrap_or_else(|e| panic!("{e}"));
        b.done("b", 1).unwrap_or_else(|e| panic!("{e}"));
        tokio::time::advance(RETRY_EVERY).await;
        assert_eq!(b.retry_failed().map(|r| r.turns), Ok(1));
        let due = b.due(Duration::from_secs(60));
        assert_eq!(due, [("a".to_owned(), vec![retried("1", 1)])]);
        assert_eq!(b.stats().failed_turns, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_turn_keeps_its_own_retries_beside_a_turn_in_its_last_round() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        let old = encode("a", &retried("1", MAX_RETRIES - 1)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(d.join(FAILED), format!("{old}\n")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.retry_failed().map(|r| r.turns), Ok(1));
        b.push("a", turn("2")).unwrap_or_else(|e| panic!("{e}"));
        park(&b, "a");
        assert_eq!(b.stats().failed_turns, 2);

        tokio::time::advance(RETRY_EVERY).await;
        assert_eq!(b.retry_failed().map(|r| r.turns), Ok(1));
        let due = b.due(Duration::from_secs(60));
        assert_eq!(due, [("a".to_owned(), vec![retried("2", 1)])]);
        let kept = std::fs::read_to_string(d.join(FAILED)).unwrap_or_default();
        let last = encode("a", &retried("1", MAX_RETRIES)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(kept, format!("{last}\n"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_cloud_decides_itself_when_failed_turns_are_sent_again() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        b.push("a", turn("1")).unwrap_or_else(|e| panic!("{e}"));
        park(&b, "a");
        let cloud = Cloud::new(
            "https://cloud.example",
            aclp_hooks::cloud::Bearer::None,
            None,
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let b = b.for_cloud(Some(cloud));
        assert_eq!(b.retry_failed(), Ok(Requeued::default()));
        assert_eq!(b.stats().failed_turns, 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_held_session_goes_behind_the_other_waiting_sessions() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        let order = || -> Vec<String> {
            std::thread::sleep(Duration::from_millis(1));
            b.due(Duration::ZERO).into_iter().map(|(s, _)| s).collect()
        };
        for s in ["c", "a", "b"] {
            b.push(s, turn(s)).unwrap_or_else(|e| panic!("{e}"));
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(order(), ["c", "a", "b"]);
        let hold = Hold {
            code: "unreachable",
            message: "away".to_owned(),
            retry_after: None,
        };
        b.hold("openai", "c", &hold)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(order(), ["a", "b", "c"]);
        b.hold("openai", "a", &hold)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(order(), ["b", "c", "a"]);
        let _ = std::fs::remove_dir_all(&d);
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

        for name in [SPOOL, FAILED] {
            let mut f = append(&d.join(name)).unwrap_or_else(|e| panic!("{e}"));
            f.write_all(b"{\"session\":\"s\",\"id\":\"3\",\"content\":\"caf\xc3")
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.pending(), 1);
        assert_eq!(b.requeue_failed(), Ok(Requeued::default()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_session_that_keeps_failing_moves_to_the_failed_file() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        b.push("s", turn("1")).unwrap_or_else(|e| panic!("{e}"));
        b.end("s");
        for _ in 1..MAX_TRIES {
            assert_eq!(b.failed("s", 1), Ok(false));
            assert!(b.due(Duration::from_secs(60)).is_empty());
        }
        assert_eq!(b.failed("s", 1), Ok(true));
        assert_eq!(b.pending(), 0);
        let kept = std::fs::read_to_string(d.join(FAILED)).unwrap_or_default();
        assert!(kept.contains("\"turn 1\""), "{kept}");
        drop(b);
        assert_eq!(Buffer::open(&d).map(|b| b.pending()), Ok(0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn turns_stay_pending_while_the_failed_file_cannot_be_written() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir(d.join(FAILED)).unwrap_or_else(|e| panic!("{e}"));
        b.push("s", turn("1")).unwrap_or_else(|e| panic!("{e}"));
        b.push("other", turn("2")).unwrap_or_else(|e| panic!("{e}"));
        for _ in 1..MAX_TRIES {
            assert_eq!(b.failed("s", 1), Ok(false));
        }
        assert!(b.failed("s", 1).is_err());
        assert_eq!(b.pending(), 2);
        b.done("other", 1).unwrap_or_else(|e| panic!("{e}"));
        let spool = std::fs::read_to_string(d.join(SPOOL)).unwrap_or_default();
        assert!(spool.contains("\"turn 1\""), "{spool}");

        std::fs::remove_dir(d.join(FAILED)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(b.failed("s", 1), Ok(true));
        assert_eq!(b.pending(), 0);
        let kept = std::fs::read_to_string(d.join(FAILED)).unwrap_or_default();
        assert!(kept.contains("\"turn 1\""), "{kept}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_spool_and_the_failed_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let d = dir();
        let mode = |name: &str| {
            std::fs::metadata(d.join(name)).map_or(0, |m| m.permissions().mode() & 0o777)
        };
        let open_to_all = |name: &str| {
            let path = d.join(name);
            std::fs::write(&path, "").unwrap_or_else(|e| panic!("{e}"));
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664))
                .unwrap_or_else(|e| panic!("{e}"));
        };
        let fail = |b: &Buffer, id: &str| {
            b.push("s", turn(id)).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(mode(SPOOL), 0o600);
            for _ in 0..MAX_TRIES {
                b.failed("s", 1).unwrap_or_else(|e| panic!("{e}"));
            }
            assert_eq!((mode(SPOOL), mode(FAILED)), (0o600, 0o600));
        };

        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(mode("."), 0o700);
        fail(&b, "1");
        drop(b);

        for name in [SPOOL, FAILED, "spool.jsonl.tmp"] {
            open_to_all(name);
        }
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((mode(SPOOL), mode(FAILED)), (0o600, 0o600));
        fail(&b, "2");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn flush_now_makes_a_session_due_without_ending_later_turns() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        b.push("s", turn("1")).unwrap_or_else(|e| panic!("{e}"));
        assert!(b.due(Duration::from_secs(60)).is_empty());
        b.flush_now("s");
        assert_eq!(b.due(Duration::from_secs(60)).len(), 1);
        b.push("s", turn("2")).unwrap_or_else(|e| panic!("{e}"));
        b.done("s", 1).unwrap_or_else(|e| panic!("{e}"));
        assert!(b.due(Duration::from_secs(60)).is_empty());
        assert_eq!(b.due(Duration::ZERO)[0].1, [turn("2")]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stats_track_sessions_turns_failed_turns_and_scope_metadata() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            b.stats(),
            BufferStats {
                spool_sessions: 0,
                spool_turns: 0,
                failed_turns: 0,
            }
        );
        let mut t = turn("1");
        t.agent_id = Some("work".to_owned());
        t.is_group = true;
        b.push("s1", t.clone()).unwrap_or_else(|e| panic!("{e}"));
        b.push("s2", turn("2")).unwrap_or_else(|e| panic!("{e}"));
        b.push("s2", turn("3")).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            b.stats(),
            BufferStats {
                spool_sessions: 2,
                spool_turns: 3,
                failed_turns: 0,
            }
        );
        drop(b);

        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        let replayed = b.due(Duration::ZERO);
        let s1_turn = replayed
            .iter()
            .find(|(s, _)| s == "s1")
            .and_then(|(_, ts)| ts.first())
            .unwrap_or_else(|| panic!("missing s1"));
        assert_eq!(s1_turn.agent_id.as_deref(), Some("work"));
        assert!(s1_turn.is_group);

        for _ in 0..MAX_TRIES {
            let _ = b.failed("s2", 2);
        }
        assert_eq!(
            b.stats(),
            BufferStats {
                spool_sessions: 1,
                spool_turns: 1,
                failed_turns: 2,
            }
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn buffer_redacts_secrets_before_spooling_and_failing_and_on_replay() {
        let d = dir();
        let b = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        let api_key = format!("{}{}", "sk-", "abcdefghij0123456789xy");
        let gh_tok = format!("{}{}", "ghp_", "0123456789abcdef0123");
        let db_val = "s3cret_db_val";
        let mut secret_turn = turn("sec-1");
        secret_turn.content = format!(
            "VARCO_MASTER_KEY=mk_live_9876543210 postgres://superaligned:{db_val}@db:5432/superaligned Authorization: Bearer tok-live-5555 {api_key}"
        );
        b.push("s-sec", secret_turn)
            .unwrap_or_else(|e| panic!("{e}"));

        let spooled = std::fs::read_to_string(d.join(SPOOL)).unwrap_or_default();
        for leaked in [
            "mk_live_9876543210",
            db_val,
            "tok-live-5555",
            api_key.as_str(),
        ] {
            assert!(
                !spooled.contains(leaked),
                "secret leaked to spool: {spooled}"
            );
        }
        assert!(spooled.contains("VARCO_MASTER_KEY=[REDACTED]"), "{spooled}");
        assert!(
            spooled.contains("postgres://superaligned:[REDACTED]@db:5432/superaligned"),
            "{spooled}"
        );
        assert!(
            spooled.contains("Authorization: Bearer [REDACTED]"),
            "{spooled}"
        );

        let due = b.due(Duration::ZERO);
        assert_eq!(due.len(), 1);
        assert!(!due[0].1[0].content.contains("mk_live_9876543210"));

        for _ in 0..MAX_TRIES {
            let _ = b.failed("s-sec", 1);
        }
        let failed = std::fs::read_to_string(d.join(FAILED)).unwrap_or_default();
        for leaked in [
            "mk_live_9876543210",
            db_val,
            "tok-live-5555",
            api_key.as_str(),
        ] {
            assert!(
                !failed.contains(leaked),
                "secret leaked to failed: {failed}"
            );
        }
        drop(b);

        let legacy_line = serde_json::json!({
            "session": "s-legacy",
            "id": "leg-1",
            "role": "user",
            "content": format!("legacy {gh_tok} token"),
            "at": "2026-12-09T10:00:00Z"
        })
        .to_string();
        std::fs::write(d.join(SPOOL), format!("{legacy_line}\n")).unwrap_or_else(|e| panic!("{e}"));
        let legacy_failed = serde_json::json!({
            "session": "s-legacy-failed",
            "id": "leg-fail-1",
            "role": "assistant",
            "content": format!("failed with VARCO_MASTER_KEY=mk_old_secret_123 and {gh_tok}"),
            "at": "2026-12-09T10:00:01Z"
        })
        .to_string();
        let clean_failed = serde_json::json!({
            "session": "s-legacy-clean",
            "id": "leg-fail-2",
            "role": "user",
            "content": "clean failed turn stays intact",
            "at": "2026-12-09T10:00:02Z"
        })
        .to_string();
        std::fs::write(d.join(FAILED), format!("{legacy_failed}\n{clean_failed}\n"))
            .unwrap_or_else(|e| panic!("{e}"));
        let replayed = Buffer::open(&d).unwrap_or_else(|e| panic!("{e}"));
        let rewritten = std::fs::read_to_string(d.join(SPOOL)).unwrap_or_default();
        assert!(!rewritten.contains(&gh_tok), "{rewritten}");
        assert!(rewritten.contains("[REDACTED]"), "{rewritten}");
        assert_eq!(replayed.pending(), 1);

        let rewritten_failed = std::fs::read_to_string(d.join(FAILED)).unwrap_or_default();
        assert!(
            !rewritten_failed.contains("mk_old_secret_123"),
            "{rewritten_failed}"
        );
        assert!(!rewritten_failed.contains(&gh_tok), "{rewritten_failed}");
        assert!(
            rewritten_failed.contains("VARCO_MASTER_KEY=[REDACTED]"),
            "{rewritten_failed}"
        );
        assert!(
            rewritten_failed.contains("clean failed turn stays intact"),
            "{rewritten_failed}"
        );
        assert_eq!(replayed.stats().failed_turns, 2);

        let _ = std::fs::remove_dir_all(&d);
    }
}
