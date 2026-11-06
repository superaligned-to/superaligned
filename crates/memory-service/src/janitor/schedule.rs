//! The janitor's clock, in-process (ported from
//! `apps/server/src/janitor-schedule.ts`).
//!
//! It ticks every minute and fires once per local calendar day, the first tick
//! at or past the stored time of day. The schedule and the posture are read
//! from the store on every tick, so an edit is honoured within a minute with
//! no subscription and no re-arm.
//!
//! The last fired day is seeded from the ledger so a restart after the run
//! does not fire the same day twice, and a server that was down at the stored
//! time still runs when it comes back, the way `Persistent=true` does for the
//! timer.
//!
//! The Node code carries its zone implicitly in `Date` and `Intl`; the port
//! takes the zone as a parameter, because a Rust process has no ambient IANA
//! zone. `default_zone` reads `TZ`, then the `/etc/localtime` link, and falls
//! back to UTC. The boot resolves it once and hands it in.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Datelike as _, Duration, Offset as _, Timelike as _, Utc};
use chrono_tz::Tz;
use memory_core::js_json::JsonValue;
use memory_store::port::StoreError;
use memory_store::registry::{read_state, state_resource, with_state_lock, write_state_file};

use crate::janitor::ledger::{LedgerEntry, read_ledger};
use crate::janitor_cron::{cron_slot, next_cron_runs};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// One namespace's run, behind whatever lock the manual route uses.
#[derive(Clone, Debug, PartialEq)]
pub struct JanitorRun {
    pub apply: bool,
    pub trigger: &'static str,
}

/// The clock's dependencies. Everything that would make a test wait is
/// injectable; what stays real is the decision.
pub struct JanitorPassDeps {
    pub data_dir: PathBuf,
    pub zone: Tz,
    /// The effective settings, read per tick and per namespace.
    pub settings: Arc<dyn Fn() -> JsonValue + Send + Sync>,
    /// The settings refresh a lock-coordinated run performs before re-reading.
    pub refresh: Option<Arc<dyn Fn() -> BoxFuture<()> + Send + Sync>>,
    pub run: Arc<dyn Fn(String, JanitorRun) -> BoxFuture<()> + Send + Sync>,
    pub now: Arc<dyn Fn() -> f64 + Send + Sync>,
    pub busy: Arc<dyn Fn() -> bool + Send + Sync>,
    /// The cron branch coordinates through the marker file; a filesystem state
    /// store runs directly, exactly as Node's `stateResource(...).store.kind`
    /// check does. Injectable so a test can force either path.
    pub marker_store_is_filesystem: bool,
}

/// The per-namespace runner the pass calls; the caller owns error handling,
/// the way Node's `try/catch` around each run does.
pub type JanitorRunner = Arc<dyn Fn(String, JanitorRun) -> BoxFuture<()> + Send + Sync>;

/// The pass state Node keeps in closures: seeded once, last fired day after.
#[derive(Debug, Default)]
pub struct JanitorPass {
    seeded: bool,
    last_fired: Option<String>,
}

impl JanitorPass {
    /// The seeding step: the ledger decides the last fired day, and an
    /// unreadable ledger starts unseeded but ready.
    pub async fn new(data_dir: &Path, zone: Tz) -> Self {
        match last_scheduled_day(data_dir, zone).await {
            Ok(day) => Self {
                seeded: true,
                last_fired: day,
            },
            Err(error) => {
                eprintln!("memory: janitor ledger unreadable, schedule starts unseeded: {error}");
                Self {
                    seeded: true,
                    last_fired: None,
                }
            }
        }
    }

    #[must_use]
    pub fn last_fired(&self) -> Option<&str> {
        self.last_fired.as_deref()
    }

    pub async fn tick(&mut self, deps: &JanitorPassDeps) {
        if !self.seeded {
            return;
        }
        let s = (deps.settings)();
        let schedule = schedule_of(&s);
        if !enabled(schedule) || s.get("janitorMode").and_then(JsonValue::as_str) == Some("off") {
            return;
        }
        let ms = (deps.now)();
        let today = match cron_of(schedule) {
            Some(cron) => {
                match cron_slot(cron, ms, window_minutes(schedule).unwrap_or(1.0), deps.zone) {
                    Some(slot) => slot,
                    None => return,
                }
            }
            None => match local_day(ms, deps.zone) {
                Some(day) => day,
                None => return,
            },
        };
        if self.last_fired.as_deref() == Some(today.as_str()) {
            return;
        }
        if !schedule_due(schedule, ms, deps.zone) {
            return;
        }
        if (deps.busy)() {
            eprintln!("memory: janitor run still in progress, skipping this tick");
            return;
        }
        let marker = deps.data_dir.join("state").join("scheduled-day");
        let direct = cron_of(schedule).is_none() && deps.marker_store_is_filesystem;
        if direct {
            self.last_fired = Some(today);
            run_all(deps, &s).await;
            return;
        }
        if let Some(refresh) = &deps.refresh {
            refresh().await;
        }
        let claimed = with_state_lock(&marker, || async {
            let current = (deps.settings)();
            let current_ms = (deps.now)();
            let current_schedule = schedule_of(&current);
            let current_slot = match cron_of(current_schedule) {
                Some(cron) => {
                    match cron_slot(
                        cron,
                        current_ms,
                        window_minutes(current_schedule).unwrap_or(1.0),
                        deps.zone,
                    ) {
                        Some(slot) => slot,
                        None => return Ok(None),
                    }
                }
                None => match local_day(current_ms, deps.zone) {
                    Some(day) => day,
                    None => return Ok(None),
                },
            };
            if current_slot != today
                || !schedule_due(current_schedule, current_ms, deps.zone)
                || marker_holds(&marker).await == Some(today.clone())
                || (deps.busy)()
            {
                return Ok(None);
            }
            write_state_file(&marker, &today).await?;
            Ok::<_, StoreError>(Some(current))
        })
        .await;
        match claimed {
            Ok(Some(current)) => {
                self.last_fired = Some(today);
                run_all(deps, &current).await;
            }
            Ok(None) => {}
            Err(err) => eprintln!("memory: janitor schedule marker failed: {err}"),
        }
    }
}

async fn marker_holds(marker: &Path) -> Option<String> {
    read_state(marker).await.ok().flatten()
}
/// The configured namespaces of the local engine.
fn configured_namespaces(settings: &JsonValue) -> Vec<String> {
    let default_namespace = settings
        .get("defaultNamespace")
        .and_then(JsonValue::as_str)
        .unwrap_or("main")
        .to_owned();
    let mut names = vec![default_namespace];
    if let Some(JsonValue::Array(namespaces)) = settings.get("namespaces") {
        names.extend(
            namespaces
                .iter()
                .filter_map(|item| item.get("name").and_then(JsonValue::as_str))
                .map(str::to_owned),
        );
    }
    names.sort_unstable();
    names.dedup();
    names
}

/// `runAll`: one run per configured engine namespace, applying unless the
/// posture is proposal-only and skipping namespaces filtered by the schedule.
async fn run_all(deps: &JanitorPassDeps, s: &JsonValue) {
    let apply = !maintenance_proposal_only(s);
    for namespace in configured_namespaces(s) {
        let current = (deps.settings)();
        let schedule = schedule_of(&current);
        if !enabled(schedule)
            || current.get("janitorMode").and_then(JsonValue::as_str) == Some("off")
        {
            break;
        }
        if let Some(JsonValue::Array(filter)) = schedule.get("namespaces")
            && !filter
                .iter()
                .any(|name| name.as_str() == Some(namespace.as_str()))
        {
            continue;
        }
        (deps.run)(
            namespace,
            JanitorRun {
                apply,
                trigger: "schedule",
            },
        )
        .await;
    }
}

// ---------------------------------------------------------------------------
// The schedule predicates.
// ---------------------------------------------------------------------------

/// The schedule member of an effective settings object.
#[must_use]
pub fn schedule_of(effective: &JsonValue) -> &JsonValue {
    effective.get("janitorSchedule").unwrap_or(&JsonValue::Null)
}

#[must_use]
pub fn enabled(schedule: &JsonValue) -> bool {
    matches!(schedule.get("enabled"), Some(JsonValue::Bool(true)))
}

#[must_use]
pub fn maintenance_proposal_only(effective: &JsonValue) -> bool {
    match effective.get("janitorMode").and_then(JsonValue::as_str) {
        Some(mode) => mode != "auto",
        None => {
            effective
                .get("maintenanceProposalOnly")
                .and_then(JsonValue::as_bool)
                == Some(true)
        }
    }
}

/// The cron member, when it is a non-empty string (Node's truthiness).
#[must_use]
pub fn cron_of(schedule: &JsonValue) -> Option<&str> {
    match schedule.get("cron") {
        Some(JsonValue::String(text)) if !text.is_empty() => Some(text.as_str()),
        _ => None,
    }
}

/// The window member, when it is a number.
#[must_use]
pub fn window_minutes(schedule: &JsonValue) -> Option<f64> {
    match schedule.get("windowMinutes") {
        Some(JsonValue::Number(minutes)) => Some(*minutes),
        _ => None,
    }
}

#[must_use]
pub fn time_of_day(schedule: &JsonValue) -> &str {
    match schedule.get("timeOfDay") {
        Some(JsonValue::String(text)) => text.as_str(),
        _ => "",
    }
}

/// `scheduleDue`: the cron slot, or the local day-of-week plus the time-of-day
/// window.
#[must_use]
pub fn schedule_due(schedule: &JsonValue, ms: f64, zone: Tz) -> bool {
    if !enabled(schedule) {
        return false;
    }
    if let Some(cron) = cron_of(schedule) {
        return cron_slot(cron, ms, window_minutes(schedule).unwrap_or(1.0), zone).is_some();
    }
    if let Some(JsonValue::Array(days)) = schedule.get("daysOfWeek") {
        let Some(day) = weekday_of(ms, zone) else {
            return false;
        };
        if !days
            .iter()
            .filter_map(JsonValue::as_f64)
            .any(|candidate| candidate == f64::from(day))
        {
            return false;
        }
    }
    let elapsed = match minutes_of_day(ms, zone) {
        Some(minutes) => minutes - parse_time_of_day(time_of_day(schedule)),
        None => return false,
    };
    match window_minutes(schedule) {
        Some(window) => elapsed >= 0.0 && elapsed < window,
        None => elapsed >= 0.0,
    }
}

/// `nextScheduledAt`: the next fire after `now`, except a day already fired.
#[must_use]
pub fn next_scheduled_at(
    schedule: &JsonValue,
    now_ms: f64,
    last_day: Option<&str>,
    zone: Tz,
) -> Option<String> {
    if !enabled(schedule) {
        return None;
    }
    if let Some(cron) = cron_of(schedule) {
        return next_cron_runs(cron, now_ms, 1, zone).into_iter().next();
    }
    let time = parse_time_of_day(time_of_day(schedule));
    if !time.is_finite() {
        return None;
    }
    let hours = (time / 60.0).floor();
    let minutes = time % 60.0;
    let local = instant(now_ms, zone)?;
    for offset in 0..8u64 {
        let date = local
            .date_naive()
            .checked_add_days(chrono::Days::new(offset))?;
        let naive = date.and_hms_opt(hours as u32, minutes as u32, 0)?;
        let Some(candidate) = js_local_ms(naive, zone) else {
            continue;
        };
        let candidate = candidate.max(now_ms);
        if local_day(candidate, zone).as_deref() != last_day
            && schedule_due(schedule, candidate, zone)
        {
            return crate::iso_instant(candidate);
        }
    }
    None
}

/// `lastScheduledDay`: the local day of the newest ledger run fired by the
/// schedule.
pub async fn last_scheduled_day(data_dir: &Path, zone: Tz) -> Result<Option<String>, StoreError> {
    let entries: Vec<LedgerEntry> = read_ledger(data_dir, usize::MAX, None).await?;
    let Some(newest) = entries
        .iter()
        .rev()
        .find(|entry| entry.trigger == "schedule")
    else {
        return Ok(None);
    };
    let Some(ms) = parse_ms(&newest.at) else {
        return Ok(None);
    };
    Ok(local_day(ms, zone))
}

/// `YYYY-MM-DD` in the zone, the day an operator's `timeOfDay` belongs to.
#[must_use]
pub fn local_day(ms: f64, zone: Tz) -> Option<String> {
    let at = instant(ms, zone)?;
    Some(at.format("%Y-%m-%d").to_string())
}

/// `Date.prototype.getDay`: Sunday is 0.
#[must_use]
pub fn weekday_of(ms: f64, zone: Tz) -> Option<u32> {
    let at = instant(ms, zone)?;
    Some(at.weekday().num_days_from_sunday())
}

/// `minutesOfDay`: the zone-local hour and minute as minutes.
#[must_use]
pub fn minutes_of_day(ms: f64, zone: Tz) -> Option<f64> {
    let at = instant(ms, zone)?;
    let hour = at.hour();
    let minute = at.minute();
    Some(f64::from(hour) * 60.0 + f64::from(minute))
}

/// `parseTimeOfDay`: `(hh ?? 0) * 60 + (mm ?? 0)`, with JavaScript's `Number`.
#[must_use]
pub fn parse_time_of_day(text: &str) -> f64 {
    let mut parts = text.split(':');
    let hours = parts.next().map(js_number).unwrap_or(0.0);
    let minutes = parts.next().map(js_number).unwrap_or(0.0);
    hours * 60.0 + minutes
}

/// `Number(text)`: trimmed; empty is zero; anything unparseable is NaN.
fn js_number(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    trimmed.parse::<f64>().unwrap_or(f64::NAN)
}

fn instant(ms: f64, zone: Tz) -> Option<DateTime<Tz>> {
    if !ms.is_finite() {
        return None;
    }
    DateTime::<Utc>::from_timestamp_millis(ms.floor() as i64).map(|utc| utc.with_timezone(&zone))
}

/// A wall-clock time resolved the way `new Date(...).setHours(...)` does:
/// the earliest instant of an ambiguous fold, and the pre-transition offset
/// for a time inside a spring-forward gap.
fn js_local_ms(naive: chrono::NaiveDateTime, zone: Tz) -> Option<f64> {
    use chrono::LocalResult;
    use chrono::TimeZone as _;
    match zone.from_local_datetime(&naive) {
        LocalResult::Single(at) => return Some(at.timestamp_millis() as f64),
        LocalResult::Ambiguous(earlier, _) => return Some(earlier.timestamp_millis() as f64),
        LocalResult::None => {}
    }
    // In a gap: the offset in effect before it is the one JavaScript applies.
    for back in 1..=(48 * 60) {
        let probe = naive - Duration::minutes(back);
        match zone.from_local_datetime(&probe) {
            LocalResult::Single(at) => {
                let offset = at.offset().fix().local_minus_utc();
                return Some(
                    naive.and_utc().timestamp_millis() as f64 - f64::from(offset) * 1000.0,
                );
            }
            LocalResult::Ambiguous(earlier, _) => {
                let offset = earlier.offset().fix().local_minus_utc();
                return Some(
                    naive.and_utc().timestamp_millis() as f64 - f64::from(offset) * 1000.0,
                );
            }
            LocalResult::None => {}
        }
    }
    None
}

/// The zone the process runs in: `TZ`, then the `/etc/localtime` link, then
/// UTC. The Node implementation reads `Intl.DateTimeFormat`'s resolved zone.
#[must_use]
pub fn default_zone() -> Tz {
    if let Ok(name) = std::env::var("TZ")
        && let Ok(zone) = name.parse::<Tz>()
    {
        return zone;
    }
    if let Ok(target) = std::fs::read_link("/etc/localtime")
        && let Some(name) = target
            .to_string_lossy()
            .split("zoneinfo/")
            .nth(1)
            .map(str::to_owned)
        && let Ok(zone) = name.parse::<Tz>()
    {
        return zone;
    }
    chrono_tz::UTC
}

/// The marker path is a state file the rest of the process also names.
#[must_use]
pub fn marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state").join("scheduled-day")
}

/// Whether the marker's state store is the filesystem backend, the check Node
/// spells `stateResource(marker).store.kind === "filesystem"`.
#[must_use]
pub fn marker_is_filesystem(data_dir: &Path) -> bool {
    let (store, _key) = state_resource(&marker_path(data_dir));
    store.kind() == memory_store::port::StateStoreKind::Filesystem
}

/// `Date.parse` for the timestamps the ledger writes.
pub fn parse_ms(text: &str) -> Option<f64> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.timestamp_millis() as f64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::America::New_York;

    fn schedule(json: &str) -> JsonValue {
        JsonValue::from_json_str(json).unwrap_or_else(|error| panic!("{error}"))
    }

    fn pass_deps(
        dir: &Path,
        lock: Arc<crate::janitor::admin::RunLock>,
        runs: Arc<std::sync::atomic::AtomicUsize>,
    ) -> JanitorPassDeps {
        let busy_lock = Arc::clone(&lock);
        JanitorPassDeps {
            data_dir: dir.to_owned(),
            zone: chrono_tz::UTC,
            settings: Arc::new(|| {
                schedule(
                    r#"{"defaultNamespace":"main","janitorSchedule":{"enabled":true,"timeOfDay":"03:00"}}"#,
                )
            }),
            refresh: None,
            busy: Arc::new(move || busy_lock.busy()),
            run: Arc::new(move |_, _| {
                let lock = Arc::clone(&lock);
                let runs = Arc::clone(&runs);
                Box::pin(async move {
                    let res = lock
                        .run(None, Some("main"), || async {
                            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            assert!(lock.run(None, Some("main"), || async {}).await.is_err());
                        })
                        .await;
                    assert!(res.is_ok());
                })
            }),
            now: Arc::new(|| parse_ms("2026-06-15T03:00:00.000Z").unwrap_or_default()),
            marker_store_is_filesystem: false,
        }
    }

    #[tokio::test]
    async fn a_manual_run_defers_the_scheduled_tick_without_stamping_the_day() {
        let dir = std::env::temp_dir().join(format!("nm-schedule-{}", uuid::Uuid::new_v4()));
        let lock = Arc::new(crate::janitor::admin::RunLock::new());
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let deps = pass_deps(&dir, Arc::clone(&lock), Arc::clone(&runs));
        let mut pass = JanitorPass::new(&dir, chrono_tz::UTC).await;
        lock.run(None, Some("main"), || async {
            pass.tick(&deps).await;
            assert_eq!(pass.last_fired(), None);
            assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert!(
                read_state(&marker_path(&dir))
                    .await
                    .unwrap_or_default()
                    .is_none()
            );
        })
        .await
        .unwrap_or_else(|err| panic!("{err}"));
        pass.tick(&deps).await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(pass.last_fired(), Some("2026-06-15"));
        pass.tick(&deps).await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_scheduled_run_refuses_a_manual_overlap_in_the_same_minute() {
        let dir = std::env::temp_dir().join(format!("nm-schedule-{}", uuid::Uuid::new_v4()));
        let lock = Arc::new(crate::janitor::admin::RunLock::new());
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let deps = pass_deps(&dir, Arc::clone(&lock), Arc::clone(&runs));
        let mut pass = JanitorPass::new(&dir, chrono_tz::UTC).await;
        pass.tick(&deps).await;
        pass.tick(&deps).await;
        assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!lock.busy());
        assert_eq!(pass.last_fired(), Some("2026-06-15"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn time_of_day_parses_like_number() {
        assert_eq!(parse_time_of_day("03:00"), 180.0);
        assert_eq!(parse_time_of_day("3"), 180.0);
        assert_eq!(parse_time_of_day("3:30"), 210.0);
        assert_eq!(parse_time_of_day(""), 0.0);
        assert!(parse_time_of_day("x:y").is_nan());
    }

    #[test]
    fn the_time_of_day_and_window_arm_the_due_check() {
        // 03:00 in New York is 07:00Z while EDT is in force.
        let s = schedule(r#"{"enabled":true,"timeOfDay":"03:00","windowMinutes":30}"#);
        let at = |iso: &str| parse_ms(iso).unwrap_or_default();
        assert!(!schedule_due(&s, at("2026-06-15T06:59:00.000Z"), New_York));
        assert!(schedule_due(&s, at("2026-06-15T07:00:00.000Z"), New_York));
        assert!(schedule_due(&s, at("2026-06-15T07:29:59.000Z"), New_York));
        assert!(!schedule_due(&s, at("2026-06-15T07:30:00.000Z"), New_York));
        let open = schedule(r#"{"enabled":true,"timeOfDay":"03:00"}"#);
        assert!(schedule_due(
            &open,
            at("2026-06-15T13:00:00.000Z"),
            New_York
        ));
        assert!(!schedule_due(
            &open,
            at("2026-06-15T06:00:00.000Z"),
            New_York
        ));
    }

    #[test]
    fn a_day_of_week_filter_is_local_to_the_zone() {
        // 2026-06-15 is a Monday; the schedule wants Mondays.
        let s = schedule(r#"{"enabled":true,"timeOfDay":"09:30","daysOfWeek":[1]}"#);
        let monday = parse_ms("2026-06-15T13:30:00.000Z").unwrap_or_default();
        assert!(schedule_due(&s, monday, New_York));
        let tuesday = parse_ms("2026-06-16T13:30:00.000Z").unwrap_or_default();
        assert!(!schedule_due(&s, tuesday, New_York));
    }
}
