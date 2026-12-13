use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Statement, params};
use serde_json::Value;

pub struct DbWindow {
    pub session_id: String,
    pub session_key: String,
    pub is_group: bool,
}

fn zstd_text(buf: &[u8]) -> Result<String, String> {
    let mut out = String::new();
    ruzstd::decoding::StreamingDecoder::new(buf)
        .map_err(|e| e.to_string())?
        .read_to_string(&mut out)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |_| Ok(()),
    )
    .optional()
    .map(|r| r.is_some())
}

fn read_cold_archive(
    src: impl Read,
    name: &str,
    events: &mut BTreeMap<i64, String>,
    warnings: &mut Vec<String>,
) {
    let dec = match ruzstd::decoding::StreamingDecoder::new(src) {
        Ok(d) => d,
        Err(e) => {
            warnings.push(format!("could not decompress cold archive {name}: {e}"));
            return;
        }
    };
    let mut found = BTreeMap::new();
    for line in BufReader::new(dec).lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                warnings.push(format!("could not decompress cold archive {name}: {e}"));
                return;
            }
        };
        let Ok(rec) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if rec.get("kind").and_then(Value::as_str) != Some("event") {
            continue;
        }
        if let Some(seq) = rec.pointer("/row/seq").and_then(Value::as_i64)
            && let Some(json) = rec.pointer("/row/event_json").and_then(Value::as_str)
        {
            found.entry(seq).or_insert_with(|| json.to_owned());
        }
    }
    for (seq, json) in found {
        events.entry(seq).or_insert(json);
    }
}

fn read_cold(
    session_id: &str,
    cold_dir: &Path,
    archive_stmt: &mut Statement<'_>,
    chunk_stmt: Option<&mut Statement<'_>>,
    events: &mut BTreeMap<i64, String>,
    warnings: &mut Vec<String>,
) -> rusqlite::Result<()> {
    let Some((storage, name, blob)) = archive_stmt
        .query_row(params![session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<Vec<u8>>>(2)?,
            ))
        })
        .optional()?
    else {
        return Ok(());
    };
    let read = |name: &str, blob: Option<Vec<u8>>, events: &mut _, warnings: &mut Vec<String>| {
        match blob {
            Some(b) if storage == "sqlite" => read_cold_archive(&b[..], name, events, warnings),
            _ => match std::fs::File::open(cold_dir.join(name)) {
                Ok(f) => read_cold_archive(f, name, events, warnings),
                Err(e) => warnings.push(format!(
                    "could not read cold archive {}: {e}",
                    cold_dir.join(name).display()
                )),
            },
        }
    };
    let mut chunked = false;
    if let Some(stmt) = chunk_stmt {
        let rows = stmt.query_map(params![session_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
        })?;
        for row in rows {
            let (name, blob) = row?;
            chunked = true;
            read(&name, blob, events, warnings);
        }
    }
    if !chunked {
        read(&name, blob, events, warnings);
    }
    Ok(())
}

pub fn for_each_window(
    db: &Path,
    cold_dir: &Path,
    only: Option<&str>,
    warnings: &mut Vec<String>,
    errors: &mut Vec<(String, String)>,
    mut f: impl FnMut(&DbWindow, &mut dyn Iterator<Item = String>),
) -> Result<(), String> {
    let sql_err = |e: rusqlite::Error| format!("could not read {}: {e}", db.display());
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sql_err)?;

    let windows = conn
        .prepare(
            "SELECT session_id, session_key, chat_type, session_scope FROM session_windows \
             ORDER BY session_key, created_at, session_id",
        )
        .and_then(|mut stmt| {
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map_err(sql_err)?;

    let mut events_stmt = conn
        .prepare(
            "SELECT seq, event_json, event_zstd FROM transcript_events \
             WHERE session_id = ?1 ORDER BY seq",
        )
        .map_err(sql_err)?;
    let mut archive_stmt =
        if has_table(&conn, "session_transcript_cold_archives").map_err(sql_err)? {
            Some(
                conn.prepare(
                    "SELECT storage, archive_name, archive_blob \
                 FROM session_transcript_cold_archives WHERE session_id = ?1",
                )
                .map_err(sql_err)?,
            )
        } else {
            None
        };
    let mut chunk_stmt =
        if has_table(&conn, "session_transcript_cold_archive_chunks").map_err(sql_err)? {
            Some(
                conn.prepare(
                    "SELECT archive_name, archive_blob FROM session_transcript_cold_archive_chunks \
                     WHERE session_id = ?1 ORDER BY chunk_index",
                )
                .map_err(sql_err)?,
            )
        } else {
            None
        };

    for (session_id, session_key, chat_type, scope) in windows {
        if only.is_some_and(|id| id != session_id) {
            continue;
        }
        let win_err = |sid: &str, e: rusqlite::Error| {
            format!("could not read session {sid} in {}: {e}", db.display())
        };
        let mut events: BTreeMap<i64, String> = BTreeMap::new();
        if let Some(stmt) = archive_stmt.as_mut()
            && let Err(e) = read_cold(
                &session_id,
                cold_dir,
                stmt,
                chunk_stmt.as_mut(),
                &mut events,
                warnings,
            )
        {
            let msg = win_err(&session_id, e);
            errors.push((session_id, msg));
            continue;
        }
        let is_group = matches!(chat_type.as_deref(), Some("group" | "channel"))
            || matches!(scope.as_str(), "group" | "channel");
        let w = DbWindow {
            session_id,
            session_key,
            is_group,
        };
        let mut err = None;
        let rows = match events_stmt.query_map(params![w.session_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<Vec<u8>>>(2)?,
            ))
        }) {
            Ok(rows) => rows,
            Err(e) => {
                errors.push((w.session_id.clone(), win_err(&w.session_id, e)));
                continue;
            }
        };
        let mut live = rows
            .map_while(|row| row.map_err(|e| err = Some(e)).ok())
            .filter_map(|(seq, json, zstd)| match (json, zstd) {
                (Some(j), _) => Some((seq, j)),
                (None, Some(b)) => match zstd_text(&b) {
                    Ok(t) => Some((seq, t)),
                    Err(e) => {
                        warnings.push(format!(
                            "could not decompress event {seq} of session {}: {e}",
                            w.session_id
                        ));
                        None
                    }
                },
                (None, None) => None,
            })
            .peekable();
        let mut cold = events.into_iter().peekable();
        let mut iter = std::iter::from_fn(|| {
            let l = live.peek().map(|(seq, _)| *seq);
            if cold.peek().is_some_and(|(c, _)| Some(*c) == l) {
                cold.next();
            }
            match (cold.peek(), l) {
                (Some((c, _)), Some(l)) if *c < l => cold.next(),
                (_, Some(_)) => live.next(),
                _ => cold.next(),
            }
            .map(|(_, v)| v)
        });
        f(&w, &mut iter);
        if let Some(e) = err {
            errors.push((w.session_id.clone(), win_err(&w.session_id, e)));
        }
    }
    Ok(())
}
