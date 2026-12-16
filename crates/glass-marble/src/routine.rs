//! Routines: the work the assistant does without being asked.
//!
//! A routine is a saved prompt plus a durable schedule, event triggers, or
//! both. Marble's scheduler wakes up, finds the routines that are due, and
//! admits them through the same queue and control layer as a typed message, so
//! an unattended run is never a different permission path.

use crate::notify::QuietHours;
use chrono::{Datelike, Duration, NaiveDateTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Routines one instance keeps.
pub const ROUTINE_LIMIT: usize = 64;
/// Fastest interval Marble accepts, so a routine cannot become a busy loop.
pub const MIN_INTERVAL_SECS: u64 = 60;
/// Exact whole reply a routine uses when there is nothing worth posting.
pub const NO_RESULT_SENTINEL: &str = "MARBLE_ROUTINE_NO_RESULT";

/// Host-only delivery instruction for an `on_result` routine turn.
pub fn no_result_instruction() -> String {
    format!(
        "This is a scheduled routine result check. If there is no substantive new result worth sending to the person, reply with exactly {NO_RESULT_SENTINEL} and nothing else: no greeting, explanation, markdown, attachments, or extra whitespace. If there is a substantive result, answer normally and never include that sentinel. Errors and approval requests are substantive and must be surfaced."
    )
}
/// A cron schedule is never scanned beyond four leap-sized years. That covers
/// 29 February while keeping a typo such as 31 April bounded.
const CRON_SCAN_MINUTES: usize = 4 * 366 * 24 * 60;

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_default()
}

fn next_id(prefix: &str) -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{:x}-{sequence:x}", now_millis())
}

/// How a routine's result reaches the chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    /// Post every completed run. This is the legacy behavior and the migration
    /// default for routines saved before delivery modes existed.
    #[default]
    Always,
    /// Post only when the run reports a substantive result.
    OnResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineDelivery {
    #[serde(default)]
    pub mode: DeliveryMode,
    #[serde(default)]
    pub message_when_no_result: bool,
}

impl Default for RoutineDelivery {
    fn default() -> Self {
        Self {
            mode: DeliveryMode::Always,
            message_when_no_result: true,
        }
    }
}

impl RoutineDelivery {
    pub fn on_result() -> Self {
        Self {
            mode: DeliveryMode::OnResult,
            message_when_no_result: false,
        }
    }

    pub fn posts_only_results(&self) -> bool {
        self.mode == DeliveryMode::OnResult && !self.message_when_no_result
    }
}

/// How often a routine runs. The serialized shape is the tagged object in the
/// Marble parity contract; deserialization also accepts the legacy string form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub enum Schedule {
    #[serde(rename = "interval")]
    Interval {
        #[serde(rename = "everySeconds")]
        every_seconds: u64,
        #[serde(rename = "startAt", default, skip_serializing_if = "is_zero")]
        start_at: u64,
        #[serde(rename = "endAt", default, skip_serializing_if = "is_zero")]
        end_at: u64,
    },
    #[serde(rename = "cron")]
    Cron {
        expression: String,
        #[serde(default = "local_timezone")]
        timezone: String,
    },
    #[serde(rename = "once")]
    Once {
        #[serde(rename = "runAt")]
        run_at: u64,
        #[serde(rename = "expiresAt")]
        expires_at: u64,
    },
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn local_timezone() -> String {
    "local".into()
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum ScheduleWire {
    #[serde(rename_all = "camelCase")]
    Interval {
        every_seconds: u64,
        // State saved by the first routines build wrote snake_case keys; the
        // alias keeps those bounds readable instead of silently dropping them.
        #[serde(default, alias = "start_at")]
        start_at: u64,
        #[serde(default, alias = "end_at")]
        end_at: u64,
    },
    #[serde(rename_all = "camelCase")]
    Cron {
        expression: String,
        #[serde(default = "local_timezone")]
        timezone: String,
    },
    #[serde(rename_all = "camelCase")]
    Once { run_at: u64, expires_at: u64 },
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        if let Some(spec) = value.as_str() {
            return parse_schedule(spec).ok_or_else(|| {
                serde::de::Error::custom(
                    "use every:<n>m|h|d, daily:HH:MM, cron:<five fields>, or a tagged schedule object",
                )
            });
        }
        let wire: ScheduleWire = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        let schedule = match wire {
            ScheduleWire::Interval {
                every_seconds,
                start_at,
                end_at,
            } => Schedule::Interval {
                every_seconds,
                start_at,
                end_at,
            },
            ScheduleWire::Cron {
                expression,
                timezone,
            } => Schedule::Cron {
                expression,
                timezone,
            },
            ScheduleWire::Once { run_at, expires_at } => Schedule::Once { run_at, expires_at },
        };
        if schedule.validate().is_ok() {
            Ok(schedule)
        } else {
            Err(serde::de::Error::custom(
                schedule
                    .validate()
                    .err()
                    .unwrap_or_else(|| "invalid schedule".into()),
            ))
        }
    }
}

/// Parse a schedule supplied either as a legacy string or as the tagged object.
pub fn parse_schedule_value(value: &Value) -> Option<Schedule> {
    serde_json::from_value::<Schedule>(value.clone()).ok()
}

/// Parse `every:15m`, `every:2h`, `every:1d`, `daily:09:30`, or
/// `cron:<five fields>`.
pub fn parse_schedule(spec: &str) -> Option<Schedule> {
    let spec = spec.trim();
    let lower = spec.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("every:") {
        let rest = rest.trim();
        let (digits, unit) = rest.split_at(rest.len().saturating_sub(1));
        let count: u64 = digits.trim().parse().ok()?;
        if count == 0 {
            return None;
        }
        let seconds = match unit {
            "s" => count,
            "m" => count.checked_mul(60)?,
            "h" => count.checked_mul(3600)?,
            "d" => count.checked_mul(86_400)?,
            _ => return None,
        };
        return Some(Schedule::Interval {
            every_seconds: seconds.max(MIN_INTERVAL_SECS),
            start_at: 0,
            end_at: 0,
        });
    }
    if let Some(rest) = lower.strip_prefix("daily:") {
        let (hours, minutes) = rest.trim().split_once(':')?;
        let hours: u64 = hours.trim().parse().ok()?;
        let minutes: u64 = minutes.trim().parse().ok()?;
        if hours > 23 || minutes > 59 {
            return None;
        }
        return Some(Schedule::Cron {
            expression: format!("{minutes} {hours} * * *"),
            timezone: local_timezone(),
        });
    }
    if let Some(rest) = spec.strip_prefix("cron:") {
        let schedule = Schedule::Cron {
            expression: rest.trim().to_string(),
            timezone: local_timezone(),
        };
        return schedule.validate().ok().map(|_| schedule);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CronFields {
    minutes: Vec<bool>,
    hours: Vec<bool>,
    days: Vec<bool>,
    months: Vec<bool>,
    weekdays: Vec<bool>,
    any_day: bool,
    any_weekday: bool,
}

fn parse_cron_number(
    token: &str,
    min: usize,
    max: usize,
    names: &[(&str, usize)],
) -> Option<usize> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let upper = token.to_ascii_uppercase();
    if let Some((_, value)) = names.iter().find(|(name, _)| *name == upper) {
        return Some(*value);
    }
    let value: usize = token.parse().ok()?;
    // Weekday 7 stays 7 here: cron accepts both 0 and 7 for Sunday, and
    // remapping before the range check would reject a range ending in 7 such
    // as `5-7`. The bit for 7 is folded onto 0 after the field is filled.
    (min..=max).contains(&value).then_some(value)
}

fn fill_cron_range(
    values: &mut [bool],
    min: usize,
    max: usize,
    from: usize,
    to: usize,
    step: usize,
) {
    let mut value = from;
    while value <= to {
        if (min..=max).contains(&value) {
            values[value] = true;
        }
        value = value.saturating_add(step);
        if step == 0 {
            break;
        }
    }
}

fn parse_cron_field(
    spec: &str,
    min: usize,
    max: usize,
    names: &[(&str, usize)],
) -> Option<(Vec<bool>, bool)> {
    let mut values = vec![false; max + 1];
    if max == 0 && min == 0 {
        values = vec![false];
    }
    let mut any = false;
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step = step.trim().parse::<usize>().ok()?;
                if step == 0 {
                    return None;
                }
                (range.trim(), step)
            }
            None => (part, 1),
        };
        let (from, to) = if range == "*" || range == "?" {
            any = true;
            (min, max)
        } else if let Some((left, right)) = range.split_once('-') {
            let from = parse_cron_number(left, min, max, names)?;
            let to = parse_cron_number(right, min, max, names)?;
            if from > to {
                return None;
            }
            (from, to)
        } else {
            let from = parse_cron_number(range, min, max, names)?;
            let to = if part.contains('/') { max } else { from };
            (from, to)
        };
        fill_cron_range(&mut values, min, max, from, to, step);
    }
    if max == 7 && values.len() > 7 && values[7] {
        // Sunday is 0 or 7 in cron; matching only ever reads indices 0..=6.
        values[0] = true;
    }
    if values.iter().all(|value| !value) {
        return None;
    }
    Some((values, any))
}

fn parse_cron(expression: &str) -> Option<CronFields> {
    let fields = expression.split_whitespace().collect::<Vec<_>>();
    if fields.len() != 5 {
        return None;
    }
    let (minutes, _) = parse_cron_field(fields[0], 0, 59, &[])?;
    let (hours, _) = parse_cron_field(fields[1], 0, 23, &[])?;
    let (days, any_day) = parse_cron_field(fields[2], 1, 31, &[])?;
    let month_names = [
        ("JAN", 1),
        ("FEB", 2),
        ("MAR", 3),
        ("APR", 4),
        ("MAY", 5),
        ("JUN", 6),
        ("JUL", 7),
        ("AUG", 8),
        ("SEP", 9),
        ("OCT", 10),
        ("NOV", 11),
        ("DEC", 12),
    ];
    let (months, _) = parse_cron_field(fields[3], 1, 12, &month_names)?;
    let weekday_names = [
        ("SUN", 0),
        ("MON", 1),
        ("TUE", 2),
        ("WED", 3),
        ("THU", 4),
        ("FRI", 5),
        ("SAT", 6),
    ];
    let (weekdays, any_weekday) = parse_cron_field(fields[4], 0, 7, &weekday_names)?;
    Some(CronFields {
        minutes,
        hours,
        days,
        months,
        weekdays,
        any_day,
        any_weekday,
    })
}

fn cron_matches(fields: &CronFields, local: &NaiveDateTime) -> bool {
    let minute = local.minute() as usize;
    let hour = local.hour() as usize;
    let day = local.day() as usize;
    let month = local.month() as usize;
    let weekday = local.weekday().num_days_from_sunday() as usize;
    if !fields.minutes[minute] || !fields.hours[hour] || !fields.months[month] {
        return false;
    }
    let day_matches = fields.days[day];
    let weekday_matches = fields.weekdays[weekday];
    match (fields.any_day, fields.any_weekday) {
        (true, true) => true,
        (true, false) => weekday_matches,
        (false, true) => day_matches,
        // cron's traditional DOM/DOW rule: when both are restricted, either
        // match is enough. This is what system cron users expect.
        (false, false) => day_matches || weekday_matches,
    }
}

fn cron_timezone(timezone: &str) -> Option<chrono_tz::Tz> {
    let timezone = timezone.trim();
    if timezone.is_empty() || timezone.eq_ignore_ascii_case("local") {
        // `local` is the surface's configured civil offset. It deliberately
        // stays independent of the host kernel timezone because phones travel.
        return Some(chrono_tz::UTC);
    }
    chrono_tz::Tz::from_str(timezone).ok()
}

fn next_cron_in<Tz: TimeZone>(
    fields: &CronFields,
    timezone: &Tz,
    now: u64,
    local_offset: i32,
) -> Option<u64> {
    let _ = local_offset;
    let now = (now / 1000) as i64;
    let current = timezone.timestamp_opt(now, 0).single()?;
    let mut candidate =
        current.naive_local().with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
    for _ in 0..CRON_SCAN_MINUTES {
        if cron_matches(fields, &candidate) {
            match timezone.from_local_datetime(&candidate) {
                chrono::LocalResult::Single(instant) => {
                    return Some((instant.timestamp().max(0) as u64) * 1000);
                }
                chrono::LocalResult::Ambiguous(first, _) => {
                    return Some((first.timestamp().max(0) as u64) * 1000);
                }
                chrono::LocalResult::None => {
                    // The matching minute does not exist because the clock
                    // sprang forward over it. Returning `None` here used to
                    // kill the whole schedule: the routine's next run became
                    // 0 and it never fired again. Instead the firing rolls
                    // forward to the first minute that exists, the same
                    // recovery a system cron applies to a gap. Gaps are an
                    // hour in practice; the scan is capped so a pathological
                    // timezone table cannot spin the scheduler.
                    let mut rolled = candidate;
                    for _ in 0..180 {
                        rolled += Duration::minutes(1);
                        if let chrono::LocalResult::Single(instant) =
                            timezone.from_local_datetime(&rolled)
                        {
                            return Some((instant.timestamp().max(0) as u64) * 1000);
                        }
                        if let chrono::LocalResult::Ambiguous(first, _) =
                            timezone.from_local_datetime(&rolled)
                        {
                            return Some((first.timestamp().max(0) as u64) * 1000);
                        }
                    }
                    // No valid minute within three hours: skip this
                    // occurrence and keep scanning rather than dying.
                }
            }
        }
        candidate += Duration::minutes(1);
    }
    None
}

fn fixed_datetime(now: u64, offset_minutes: i32) -> NaiveDateTime {
    let seconds = (now / 1000) as i64 + i64::from(offset_minutes.clamp(-840, 840)) * 60;
    chrono::DateTime::from_timestamp(seconds, 0)
        .unwrap_or_default()
        .naive_utc()
}

fn fixed_instant(local: NaiveDateTime, offset_minutes: i32) -> u64 {
    let utc = local
        .and_utc()
        .timestamp()
        .saturating_sub(i64::from(offset_minutes.clamp(-840, 840)) * 60);
    (utc.max(0) as u64) * 1000
}

fn next_cron_fixed(fields: &CronFields, now: u64, offset_minutes: i32) -> Option<u64> {
    let local = fixed_datetime(now, offset_minutes);
    let mut candidate = local.with_second(0)?.with_nanosecond(0)? + Duration::minutes(1);
    for _ in 0..CRON_SCAN_MINUTES {
        if cron_matches(fields, &candidate) {
            return Some(fixed_instant(candidate, offset_minutes));
        }
        candidate += Duration::minutes(1);
    }
    None
}

impl Schedule {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Interval {
                every_seconds,
                end_at,
                ..
            } => {
                if *every_seconds < MIN_INTERVAL_SECS {
                    return Err(format!(
                        "an interval schedule is at least {MIN_INTERVAL_SECS} seconds"
                    ));
                }
                if *end_at != 0 && *end_at < 86_400_000 {
                    return Err("an interval endAt must be a Unix millisecond timestamp".into());
                }
                Ok(())
            }
            Self::Cron {
                expression,
                timezone,
            } => {
                if expression.split_whitespace().count() != 5 {
                    return Err("a cron schedule needs exactly five fields".into());
                }
                parse_cron(expression)
                    .ok_or_else(|| "invalid five-field cron expression".to_string())?;
                if !timezone.trim().is_empty()
                    && !timezone.eq_ignore_ascii_case("local")
                    && chrono_tz::Tz::from_str(timezone.trim()).is_err()
                {
                    return Err("timezone must be local or an IANA timezone name".into());
                }
                Ok(())
            }
            Self::Once { run_at, expires_at } => {
                if *run_at == 0 {
                    return Err("a one-off schedule needs runAt".into());
                }
                if *expires_at == 0 || *expires_at < *run_at {
                    return Err("a one-off schedule needs expiresAt at or after runAt".into());
                }
                Ok(())
            }
        }
    }

    /// First fire time when the schedule is created or reset.
    pub fn initial_next(&self, now: u64, offset_minutes: i32) -> u64 {
        match self {
            Self::Once { run_at, expires_at } => {
                if now <= *expires_at {
                    *run_at
                } else {
                    0
                }
            }
            _ => self.next_after_offset(now, offset_minutes),
        }
    }

    /// Next recurring run after `now` in UTC, strictly in the future. `0`
    /// means the schedule has no future occurrence.
    pub fn next_after(&self, now: u64) -> u64 {
        self.next_after_offset(now, 0)
    }

    /// Next run after `now`. `local` cron times use the host surface's
    /// configured offset; named IANA timezones use their real DST rules.
    pub fn next_after_offset(&self, now: u64, offset_minutes: i32) -> u64 {
        let now_secs = now / 1000;
        match self {
            Self::Interval {
                every_seconds,
                start_at,
                end_at,
            } => {
                let every = (*every_seconds).max(MIN_INTERVAL_SECS);
                let next = if *start_at != 0 {
                    let start = *start_at / 1000;
                    if now_secs < start {
                        start
                    } else {
                        start + ((now_secs.saturating_sub(start) / every) + 1) * every
                    }
                } else {
                    now_secs + every
                };
                let next_ms = next.saturating_mul(1000);
                if *end_at != 0 && next_ms > *end_at {
                    0
                } else {
                    next_ms
                }
            }
            Self::Cron {
                expression,
                timezone,
            } => {
                let Some(fields) = parse_cron(expression) else {
                    return 0;
                };
                if timezone.trim().is_empty() || timezone.eq_ignore_ascii_case("local") {
                    next_cron_fixed(&fields, now, offset_minutes).unwrap_or(0)
                } else if let Some(zone) = cron_timezone(timezone) {
                    next_cron_in(&fields, &zone, now, offset_minutes).unwrap_or(0)
                } else {
                    0
                }
            }
            Self::Once { .. } => 0,
        }
    }

    pub fn expiry(&self) -> u64 {
        match self {
            Self::Interval { end_at, .. } => *end_at,
            Self::Once { expires_at, .. } => *expires_at,
            Self::Cron { .. } => 0,
        }
    }

    /// Human label used by product surfaces.
    pub fn label(&self) -> String {
        match self {
            Self::Interval { every_seconds, .. } if every_seconds % 86_400 == 0 => {
                format!("every {}d", every_seconds / 86_400)
            }
            Self::Interval { every_seconds, .. } if every_seconds % 3600 == 0 => {
                format!("every {}h", every_seconds / 3600)
            }
            Self::Interval { every_seconds, .. } if every_seconds % 60 == 0 => {
                format!("every {}m", every_seconds / 60)
            }
            Self::Interval { every_seconds, .. } => format!("every {every_seconds}s"),
            Self::Cron {
                expression,
                timezone,
            } => {
                if timezone.eq_ignore_ascii_case("local") {
                    format!("cron {expression} (local)")
                } else {
                    format!("cron {expression} ({timezone})")
                }
            }
            Self::Once { run_at, .. } => format!("once at {run_at}"),
        }
    }
}

/// One saved prompt on a schedule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Routine {
    pub id: String,
    #[serde(default = "default_marble")]
    pub marble_id: String,
    #[serde(default)]
    pub title: String,
    pub prompt: String,
    /// Tagged schedule object. Legacy documents carry a string; the custom
    /// schedule deserializer normalizes those strings in place. Trigger-only
    /// routines omit the schedule entirely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<Schedule>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default = "enabled_by_default")]
    pub catch_up: bool,
    #[serde(default)]
    pub delivery: RoutineDelivery,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub last_run_at: u64,
    #[serde(default)]
    pub next_run_at: u64,
    #[serde(default)]
    pub expires_at: u64,
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub last_task_id: String,
    #[serde(default)]
    pub last_status: String,
    /// Occurrences that passed while Marble was not running, cumulatively.
    #[serde(default)]
    pub missed_runs: u64,
    /// Occurrences missed in the most recent gap.
    #[serde(default)]
    pub missed_last_gap: u64,
    #[serde(default)]
    pub last_missed_at: u64,
    /// Host-managed maintenance routines run inside the quiet window because
    /// they belong to the night itself. Every other routine keeps waiting for
    /// morning exactly as before; nothing about the admission path differs.
    #[serde(default)]
    pub quiet_exempt: bool,
}

fn enabled_by_default() -> bool {
    true
}

fn default_marble() -> String {
    "marble".into()
}

impl Routine {
    /// Validated schedule, or `None` for a trigger-only routine or when the
    /// stored object no longer parses.
    pub fn parsed_schedule(&self) -> Option<Schedule> {
        self.schedule
            .as_ref()
            .and_then(|schedule| schedule.validate().ok().map(|_| schedule.clone()))
    }

    /// Human label for the schedule.
    pub fn schedule_label(&self) -> String {
        match &self.schedule {
            None => "not scheduled".into(),
            Some(_) => self
                .parsed_schedule()
                .map(|schedule| schedule.label())
                .unwrap_or_else(|| "invalid schedule".into()),
        }
    }

    /// One line describing what happened while Marble was away.
    pub fn missed_label(&self) -> String {
        match self.missed_last_gap {
            0 => "on schedule".to_string(),
            1 => "1 run missed, caught up".to_string(),
            count => format!("{count} runs missed, caught up"),
        }
    }

    fn expired_without_run(&self, now: u64) -> bool {
        match self.schedule.as_ref() {
            Some(Schedule::Once { expires_at, .. }) => self.runs == 0 && now > *expires_at,
            Some(Schedule::Interval { end_at, .. }) => *end_at != 0 && now > *end_at,
            Some(Schedule::Cron { .. }) | None => false,
        }
    }
}

/// How many occurrences of `schedule` passed between `scheduled` and `now`.
/// The occurrence that is due right now is not counted as missed.
fn missed_occurrences(schedule: &Schedule, scheduled: u64, now: u64, offset: i32) -> u64 {
    let elapsed = now.saturating_sub(scheduled);
    match schedule {
        Schedule::Interval { every_seconds, .. } => {
            elapsed / (every_seconds.max(&MIN_INTERVAL_SECS) * 1000)
        }
        Schedule::Cron { .. } => {
            // Cron gaps are irregular. Walk occurrences, but cap the count so a
            // months-long outage cannot turn startup into a scan of centuries.
            let mut count = 0u64;
            let mut cursor = scheduled;
            while count < 10_000 {
                let next = schedule.next_after_offset(cursor, offset);
                if next == 0 || next >= now {
                    break;
                }
                count += 1;
                cursor = next;
            }
            count
        }
        Schedule::Once { .. } => 0,
    }
}

/// Writable routine fields accepted by the HTTP route and the agent tool.
#[derive(Debug, Clone, Default)]
pub struct RoutinePatch {
    pub marble_id: Option<String>,
    pub title: Option<String>,
    pub prompt: Option<String>,
    /// `None` leaves the schedule untouched; `Some(None)` removes it so the
    /// routine is trigger-only; `Some(Some(_))` replaces the clock schedule.
    pub schedule: Option<Option<Schedule>>,
    pub conversation_id: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub catch_up: Option<bool>,
    pub delivery: Option<RoutineDelivery>,
}

/// Durable routine document.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineState {
    #[serde(default)]
    pub routines: Vec<Routine>,
    /// Durable event triggers belonging to those routines.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<crate::triggers::RoutineTrigger>,
    /// Minutes east of UTC used to interpret `local` schedules supplied by the
    /// surface that saved the routine.
    #[serde(default)]
    pub offset_minutes: i32,
    /// Window in which scheduled work waits for the person to be awake.
    #[serde(default)]
    pub quiet_hours: QuietHours,
}

impl RoutineState {
    /// Save one legacy-string routine. Kept for compatibility with the older
    /// HTTP surface and tests; new callers use [`RoutineState::add_schedule`].
    pub fn add(
        &mut self,
        title: &str,
        prompt: &str,
        schedule: &str,
        conversation_id: Option<String>,
    ) -> Result<Routine, String> {
        let parsed = parse_schedule(schedule)
            .ok_or_else(|| "use every:<n>m, every:<n>h, every:<n>d, daily:HH:MM, cron:<five fields>, or a tagged schedule object".to_string())?;
        self.add_schedule(
            "marble",
            title,
            prompt,
            parsed,
            conversation_id,
            RoutineDelivery::default(),
            true,
        )
    }

    /// Save one clock-scheduled routine. The schedule is validated here so a
    /// broken spec never reaches the scheduler.
    #[allow(clippy::too_many_arguments)]
    pub fn add_schedule(
        &mut self,
        marble_id: &str,
        title: &str,
        prompt: &str,
        schedule: Schedule,
        conversation_id: Option<String>,
        delivery: RoutineDelivery,
        catch_up: bool,
    ) -> Result<Routine, String> {
        self.add_with_optional_schedule(
            marble_id,
            title,
            prompt,
            Some(schedule),
            conversation_id,
            delivery,
            catch_up,
        )
    }

    /// Save one routine. `None` is a trigger-only routine: it never appears in
    /// the clock scheduler, but event triggers can still admit it through the
    /// same control path.
    #[allow(clippy::too_many_arguments)]
    pub fn add_with_optional_schedule(
        &mut self,
        marble_id: &str,
        title: &str,
        prompt: &str,
        schedule: Option<Schedule>,
        conversation_id: Option<String>,
        delivery: RoutineDelivery,
        catch_up: bool,
    ) -> Result<Routine, String> {
        let prompt = prompt.trim();
        if prompt.is_empty() {
            return Err("a routine needs a prompt".into());
        }
        if prompt.chars().count() > 4000 {
            return Err("a routine prompt is at most 4000 characters".into());
        }
        if let Some(schedule) = schedule.as_ref() {
            schedule.validate()?;
        }
        if self.routines.len() >= ROUTINE_LIMIT {
            return Err(format!(
                "marble keeps at most {ROUTINE_LIMIT} routines; remove one first"
            ));
        }
        let now = now_millis();
        let title = title.trim();
        let has_schedule = schedule.is_some();
        let routine = Routine {
            id: next_id("routine"),
            marble_id: if marble_id.trim().is_empty() {
                default_marble()
            } else {
                marble_id.trim().chars().take(80).collect()
            },
            title: if title.is_empty() {
                prompt.chars().take(64).collect()
            } else {
                title.chars().take(80).collect()
            },
            prompt: prompt.to_string(),
            expires_at: schedule.as_ref().map(Schedule::expiry).unwrap_or(0),
            next_run_at: schedule
                .as_ref()
                .map(|schedule| schedule.initial_next(now, self.offset_minutes))
                .unwrap_or(0),
            schedule,
            conversation_id,
            enabled: true,
            catch_up,
            delivery,
            created_at: now,
            updated_at: now,
            last_run_at: 0,
            runs: 0,
            last_task_id: String::new(),
            last_status: if has_schedule { "scheduled" } else { "armed" }.into(),
            missed_runs: 0,
            missed_last_gap: 0,
            last_missed_at: 0,
            quiet_exempt: false,
        };
        self.routines.push(routine.clone());
        Ok(routine)
    }

    /// Update writable fields on one routine.
    pub fn update(&mut self, id: &str, patch: RoutinePatch) -> Result<Routine, String> {
        let now = now_millis();
        let offset = self.offset_minutes;
        let Some(routine) = self.routines.iter_mut().find(|routine| routine.id == id) else {
            return Err("unknown routine".into());
        };
        let mut schedule_changed = false;
        if let Some(marble_id) = patch.marble_id {
            if marble_id.trim().is_empty() {
                return Err("a routine needs a marble".into());
            }
            routine.marble_id = marble_id.trim().chars().take(80).collect();
        }
        if let Some(title) = patch.title {
            if title.trim().is_empty() {
                return Err("a routine title cannot be empty".into());
            }
            routine.title = title.trim().chars().take(80).collect();
        }
        if let Some(prompt) = patch.prompt {
            let prompt = prompt.trim();
            if prompt.is_empty() {
                return Err("a routine needs a prompt".into());
            }
            if prompt.chars().count() > 4000 {
                return Err("a routine prompt is at most 4000 characters".into());
            }
            routine.prompt = prompt.to_string();
        }
        if let Some(schedule) = patch.schedule {
            match schedule {
                Some(schedule) => {
                    schedule.validate()?;
                    // Surfaces send the full object on every save, so an edit that
                    // never touched the schedule still carries one. Resetting
                    // next_run_at for an unchanged schedule would throw away the
                    // cadence the routine already settled into.
                    if routine.schedule.as_ref() != Some(&schedule) {
                        routine.expires_at = schedule.expiry();
                        routine.schedule = Some(schedule);
                        schedule_changed = true;
                    }
                }
                None => {
                    if routine.schedule.is_some() {
                        routine.expires_at = 0;
                        routine.schedule = None;
                        schedule_changed = true;
                    }
                }
            }
        }
        if let Some(conversation_id) = patch.conversation_id {
            routine.conversation_id = conversation_id;
        }
        if let Some(catch_up) = patch.catch_up {
            routine.catch_up = catch_up;
        }
        if let Some(delivery) = patch.delivery {
            routine.delivery = delivery;
        }
        if let Some(enabled) = patch.enabled {
            // Surfaces send the full object on every save, enabled included.
            // Only a real flip reschedules: an edit that leaves the state
            // untouched must not throw away the cadence the routine already
            // settled into.
            if enabled != routine.enabled {
                routine.enabled = enabled;
                routine.last_status = if enabled { "scheduled" } else { "paused" }.into();
                schedule_changed = true;
            }
        }
        if schedule_changed {
            routine.next_run_at = if routine.enabled {
                if matches!(routine.schedule, Some(Schedule::Once { .. })) && routine.runs > 0 {
                    0
                } else {
                    routine
                        .schedule
                        .as_ref()
                        .map(|schedule| schedule.initial_next(now, offset))
                        .unwrap_or(0)
                }
            } else {
                routine.next_run_at
            };
        }
        routine.updated_at = now;
        Ok(routine.clone())
    }

    /// Remove one routine and the triggers that belong to it; returns whether
    /// the routine existed.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.routines.len();
        self.routines.retain(|routine| routine.id != id);
        let removed = self.routines.len() != before;
        if removed {
            self.triggers.retain(|trigger| trigger.routine_id != id);
        }
        removed
    }

    /// Remove every routine owned by one Marble; returns their ids.
    pub fn remove_owner(&mut self, marble_id: &str) -> Vec<String> {
        let removed = self
            .routines
            .iter()
            .filter(|routine| routine.marble_id == marble_id)
            .map(|routine| routine.id.clone())
            .collect::<Vec<_>>();
        if !removed.is_empty() {
            self.routines
                .retain(|routine| routine.marble_id != marble_id);
            self.triggers
                .retain(|trigger| !removed.contains(&trigger.routine_id));
        }
        removed
    }

    /// Choose whether the first tick after a gap runs the missed occurrence.
    pub fn set_catch_up(&mut self, id: &str, catch_up: bool) -> bool {
        let Some(routine) = self.routines.iter_mut().find(|routine| routine.id == id) else {
            return false;
        };
        routine.catch_up = catch_up;
        routine.updated_at = now_millis();
        true
    }

    /// Enable or disable one routine, recomputing its next run when enabled.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let now = now_millis();
        let offset = self.offset_minutes;
        let Some(routine) = self.routines.iter_mut().find(|routine| routine.id == id) else {
            return false;
        };
        routine.enabled = enabled;
        routine.last_status = if enabled {
            if routine.schedule.is_some() {
                "scheduled"
            } else {
                "armed"
            }
            .to_string()
        } else {
            "paused".to_string()
        };
        if enabled {
            if matches!(routine.schedule, Some(Schedule::Once { .. })) && routine.runs > 0 {
                routine.next_run_at = 0;
            } else {
                routine.next_run_at = routine
                    .schedule
                    .as_ref()
                    .map(|schedule| schedule.initial_next(now, offset))
                    .unwrap_or(0);
            }
        }
        routine.updated_at = now;
        true
    }

    /// Set the offset used for `local` schedules and recompute their next runs,
    /// so changing timezones takes effect immediately.
    pub fn set_offset(&mut self, offset_minutes: i32) -> bool {
        let offset = offset_minutes.clamp(-840, 840);
        if offset == self.offset_minutes {
            return false;
        }
        self.offset_minutes = offset;
        let now = now_millis();
        for routine in &mut self.routines {
            if matches!(routine.schedule, Some(Schedule::Cron { .. })) && routine.enabled {
                routine.next_run_at = routine
                    .schedule
                    .as_ref()
                    .map(|schedule| schedule.next_after_offset(now, offset))
                    .unwrap_or(0);
                routine.updated_at = now;
            }
        }
        true
    }

    /// Replace the quiet window; returns whether anything changed.
    pub fn set_quiet(&mut self, quiet: QuietHours) -> bool {
        if self.quiet_hours == quiet {
            return false;
        }
        self.quiet_hours = quiet;
        true
    }

    /// Whether a schedule firing right now would interrupt the quiet window.
    pub fn quiet_now(&self, now: u64) -> bool {
        self.quiet_hours.enabled
            && !self
                .quiet_hours
                .allows_minute(self.quiet_hours.local_minute(now))
    }

    /// Record that one routine was admitted for a task.
    pub fn note_run(&mut self, id: &str, task_id: &str, now: u64) {
        let offset = self.offset_minutes;
        let Some(routine) = self.routines.iter_mut().find(|routine| routine.id == id) else {
            return;
        };
        routine.last_run_at = now;
        routine.runs = routine.runs.saturating_add(1);
        routine.last_task_id = task_id.to_string();
        routine.last_status = "running".to_string();
        routine.updated_at = now;
        routine.next_run_at = match routine.schedule.as_ref() {
            None | Some(Schedule::Once { .. }) => 0,
            Some(schedule) => schedule.next_after_offset(now, offset),
        };
    }

    /// Record one event-triggered run. Event firings count as routine runs,
    /// but they must not move the clock schedule: a webhook at 09:59 does not
    /// make a 10:00 cron routine wait until 10:00 tomorrow.
    pub fn note_event_run(&mut self, id: &str, task_id: &str, now: u64) {
        let Some(routine) = self.routines.iter_mut().find(|routine| routine.id == id) else {
            return;
        };
        routine.last_run_at = now;
        routine.runs = routine.runs.saturating_add(1);
        routine.last_task_id = task_id.to_string();
        routine.last_status = "running".to_string();
        routine.updated_at = now;
    }

    /// Record the task carrying a firing whose run was already counted while
    /// admission held it, without touching the run counters or the schedule.
    pub fn note_admitted(&mut self, id: &str, task_id: &str) {
        let Some(routine) = self.routines.iter_mut().find(|routine| routine.id == id) else {
            return;
        };
        routine.last_task_id = task_id.to_string();
        routine.last_status = "running".to_string();
        routine.updated_at = now_millis();
    }

    /// Record the settlement of one routine's task.
    pub fn note_settled(&mut self, task_id: &str, status: &str) {
        if let Some(routine) = self
            .routines
            .iter_mut()
            .find(|routine| !task_id.is_empty() && routine.last_task_id == task_id)
        {
            routine.last_status = status.to_string();
            routine.updated_at = now_millis();
        }
    }

    /// Set the visible status without touching counters or the schedule.
    pub fn note_status(&mut self, id: &str, status: &str) {
        if let Some(routine) = self.routines.iter_mut().find(|routine| routine.id == id) {
            routine.last_status = status.to_string();
            routine.updated_at = now_millis();
        }
    }

    /// Mark bounded schedules that can no longer run. The scheduler turns the
    /// returned rows into `routine.expired` events once, because their status
    /// is durable after the transition.
    pub fn expire_due(&mut self, now: u64) -> Vec<Routine> {
        let mut expired = Vec::new();
        for routine in self.routines.iter_mut() {
            if routine.last_status != "expired" && routine.expired_without_run(now) {
                routine.last_status = "expired".into();
                routine.next_run_at = 0;
                routine.updated_at = now;
                expired.push(routine.clone());
            }
        }
        expired
    }

    /// Routines whose next run has arrived. Every returned routine has already
    /// been advanced, so a second call in the same tick returns nothing.
    pub fn due(&mut self, now: u64) -> Vec<Routine> {
        self.due_within(now, false)
    }

    /// Routines whose next run has arrived, with quiet-window admission.
    ///
    /// When `quiet` is true the window is holding scheduled work: routines that
    /// are not exempt are skipped before anything about them is touched, so
    /// they keep their overdue `next_run_at` and fire once when the window
    /// ends, exactly as if this scan had never looked at them. Exempt routines
    /// are admitted, advanced, and counted the same way as a daytime firing.
    pub fn due_within(&mut self, now: u64, quiet: bool) -> Vec<Routine> {
        let mut due = Vec::new();
        let offset = self.offset_minutes;
        for routine in self.routines.iter_mut() {
            if quiet && !routine.quiet_exempt {
                continue;
            }
            if !routine.enabled || routine.next_run_at == 0 {
                continue;
            }
            if routine.expired_without_run(now) {
                routine.next_run_at = 0;
                routine.last_status = "expired".into();
                routine.updated_at = now;
                continue;
            }
            if routine.next_run_at > now {
                continue;
            }
            let Some(schedule) = routine.schedule.clone() else {
                routine.next_run_at = 0;
                continue;
            };
            if schedule.validate().is_err() {
                routine.enabled = false;
                routine.last_status = "invalid schedule".into();
                routine.updated_at = now;
                continue;
            }
            let missed = missed_occurrences(&schedule, routine.next_run_at, now, offset);
            routine.missed_last_gap = missed;
            if missed > 0 {
                routine.missed_runs = routine.missed_runs.saturating_add(missed);
                routine.last_missed_at = now;
                if !routine.catch_up {
                    routine.next_run_at = schedule.next_after_offset(now, offset);
                    routine.last_status = format!("missed {missed}");
                    routine.updated_at = now;
                    continue;
                }
            }
            if !matches!(schedule, Schedule::Once { .. }) {
                routine.next_run_at = schedule.next_after_offset(now, offset);
            } else {
                routine.next_run_at = 0;
            }
            routine.updated_at = now;
            due.push(routine.clone());
        }
        due
    }

    /// Find one routine by id.
    pub fn get(&self, id: &str) -> Option<&Routine> {
        self.routines.iter().find(|routine| routine.id == id)
    }

    /// Find one trigger by id.
    pub fn trigger(&self, id: &str) -> Option<&crate::triggers::RoutineTrigger> {
        self.triggers.iter().find(|trigger| trigger.id == id)
    }

    /// Mutable access to one trigger for poller bookkeeping.
    pub fn trigger_mut(&mut self, id: &str) -> Option<&mut crate::triggers::RoutineTrigger> {
        self.triggers.iter_mut().find(|trigger| trigger.id == id)
    }

    /// Triggers owned by one routine, in creation order.
    pub fn triggers_for_routine(&self, routine_id: &str) -> Vec<crate::triggers::RoutineTrigger> {
        self.triggers
            .iter()
            .filter(|trigger| trigger.routine_id == routine_id)
            .cloned()
            .collect()
    }

    /// Attach one validated trigger to an existing routine.
    pub fn add_trigger(
        &mut self,
        trigger: crate::triggers::RoutineTrigger,
    ) -> Result<crate::triggers::RoutineTrigger, String> {
        if self.get(&trigger.routine_id).is_none() {
            return Err("unknown routine".into());
        }
        let existing = self
            .triggers
            .iter()
            .filter(|existing| existing.routine_id == trigger.routine_id)
            .count();
        if existing >= crate::triggers::TRIGGER_LIMIT_PER_ROUTINE {
            return Err(format!(
                "a routine keeps at most {} triggers",
                crate::triggers::TRIGGER_LIMIT_PER_ROUTINE
            ));
        }
        self.triggers.push(trigger.clone());
        Ok(trigger)
    }

    /// Update one trigger. Changing the event source resets the poller cursor
    /// so the new shape establishes a fresh baseline; changing only the poll
    /// interval keeps the cursor because it describes the same source.
    pub fn update_trigger(
        &mut self,
        id: &str,
        enabled: Option<bool>,
        config: Option<Value>,
    ) -> Result<crate::triggers::RoutineTrigger, String> {
        let now = now_millis();
        let Some(trigger) = self.triggers.iter_mut().find(|trigger| trigger.id == id) else {
            return Err("unknown trigger".into());
        };
        let mut changed = false;
        let mut reactivated = false;
        if let Some(enabled) = enabled
            && enabled != trigger.enabled
        {
            changed = true;
            reactivated = enabled && !trigger.enabled;
            if reactivated {
                trigger.next_poll_at = 0;
            }
            trigger.enabled = enabled;
        }
        if let Some(config) = config
            && config != trigger.config
        {
            changed = true;
            let mut old_source = trigger.config.clone();
            let mut new_source = config.clone();
            if let Some(map) = old_source.as_object_mut() {
                map.remove("intervalSeconds");
            }
            if let Some(map) = new_source.as_object_mut() {
                map.remove("intervalSeconds");
            }
            if old_source != new_source {
                trigger.cursor = Value::Null;
            }
            trigger.config = config;
            trigger.next_poll_at = 0;
            trigger.last_status = "armed".into();
            trigger.last_error.clear();
        } else if reactivated && trigger.last_status == "error" {
            trigger.last_status = "armed".into();
            trigger.last_error.clear();
        }
        if changed {
            trigger.updated_at = now;
        }
        Ok(trigger.clone())
    }

    /// Remove one trigger and return it so the host can delete vault material.
    pub fn remove_trigger(&mut self, id: &str) -> Option<crate::triggers::RoutineTrigger> {
        let index = self.triggers.iter().position(|trigger| trigger.id == id)?;
        Some(self.triggers.remove(index))
    }

    /// One routine detail response, including the triggers that belong to it.
    pub fn routine_document(&self, routine: &Routine) -> Value {
        let mut value = serde_json::to_value(routine).unwrap_or(Value::Null);
        value["triggers"] = json!(
            self.triggers_for_routine(&routine.id)
                .iter()
                .map(crate::triggers::RoutineTrigger::document)
                .collect::<Vec<_>>()
        );
        value
    }

    /// Product document with derived counts. Each routine detail carries its
    /// trigger objects as the parity contract requires.
    pub fn document(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Value::Object(ref mut map) = value {
            // Durable state needs one flat trigger table, but the API contract
            // exposes each trigger on its owning routine instead of duplicating
            // the whole table in every routine document.
            map.remove("triggers");
        }
        if let Some(routines) = value.get_mut("routines").and_then(Value::as_array_mut) {
            for routine in routines {
                let Some(id) = routine["id"].as_str().map(str::to_owned) else {
                    continue;
                };
                routine["triggers"] = json!(
                    self.triggers_for_routine(&id)
                        .iter()
                        .map(crate::triggers::RoutineTrigger::document)
                        .collect::<Vec<_>>()
                );
            }
        }
        if let Value::Object(ref mut map) = value {
            map.insert("count".into(), json!(self.routines.len()));
            map.insert("limit".into(), json!(ROUTINE_LIMIT));
            map.insert("offsetMinutes".into(), json!(self.offset_minutes));
            map.insert(
                "enabled".into(),
                json!(
                    self.routines
                        .iter()
                        .filter(|routine| routine.enabled)
                        .count()
                ),
            );
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interval(seconds: u64) -> Schedule {
        Schedule::Interval {
            every_seconds: seconds,
            start_at: 0,
            end_at: 0,
        }
    }

    #[test]
    fn schedules_parse_and_label_themselves() {
        assert_eq!(parse_schedule("every:15m"), Some(interval(900)));
        assert_eq!(parse_schedule("every:2h"), Some(interval(7200)));
        assert_eq!(parse_schedule("every:1d"), Some(interval(86_400)));
        assert_eq!(
            parse_schedule("daily:09:30"),
            Some(Schedule::Cron {
                expression: "30 9 * * *".into(),
                timezone: "local".into(),
            })
        );
        assert_eq!(parse_schedule("every:5s"), Some(interval(60)));
        assert_eq!(parse_schedule("daily:24:00"), None);
        assert_eq!(
            parse_schedule("cron:0 9 * * *"),
            Some(Schedule::Cron {
                expression: "0 9 * * *".into(),
                timezone: "local".into(),
            })
        );
        assert_eq!(parse_schedule("every:0m"), None);
        assert_eq!(interval(900).label(), "every 15m");
        assert!(
            parse_schedule("daily:09:30")
                .unwrap()
                .label()
                .contains("30 9 * * *")
        );
    }

    #[test]
    fn tagged_schedules_decode_and_validate() {
        let tagged_interval =
            parse_schedule_value(&json!({"kind":"interval","everySeconds":900})).unwrap();
        assert_eq!(tagged_interval, interval(900));
        let once = parse_schedule_value(&json!({
            "kind":"once",
            "runAt":1_767_220_000_000u64,
            "expiresAt":1_767_223_600_000u64
        }))
        .unwrap();
        assert_eq!(once.expiry(), 1_767_223_600_000);
        assert!(parse_schedule_value(&json!({"kind":"cron","expression":"0 9 * *"})).is_none());
        assert!(parse_schedule_value(&json!({"kind":"once","runAt":10,"expiresAt":0})).is_none());
    }

    #[test]
    fn cron_supports_ranges_steps_lists_names_and_timezone_rules() {
        let cron = Schedule::Cron {
            expression: "*/15 9-17 * JAN,MAR MON-FRI".into(),
            timezone: "Asia/Kuala_Lumpur".into(),
        };
        assert!(cron.validate().is_ok());
        let next = cron.next_after(1_767_225_600_000);
        assert!(next > 1_767_225_600_000);
        assert!(
            parse_cron("0 9 31 2 *").is_some(),
            "impossible dates are valid cron syntax but have no occurrence"
        );
    }

    #[test]
    fn cron_next_follows_the_supplied_fixed_offset() {
        // 2026-01-01T00:00:00Z
        let now = 1_767_225_600_000u64;
        let cron = Schedule::Cron {
            expression: "0 9 * * *".into(),
            timezone: "local".into(),
        };
        assert_eq!(
            cron.next_after_offset(now, 330),
            now + 3 * 3_600_000 + 30 * 60_000,
            "09:00 at +05:30 is 03:30 UTC"
        );
        assert_eq!(cron.next_after(now), now + 9 * 3_600_000);
        assert_eq!(
            cron.next_after_offset(now, -480),
            now + 17 * 3_600_000,
            "the next 09:00 at -08:00 is 17:00 UTC"
        );
    }

    #[test]
    fn changing_the_offset_moves_local_cron_routines_immediately() {
        let mut routines = RoutineState::default();
        let routine = routines
            .add("Digest", "summarize", "daily:09:00", None)
            .unwrap();
        let before = routine.next_run_at;
        assert!(routines.set_offset(330));
        assert!(!routines.set_offset(330));
        let after = routines.get(&routine.id).unwrap().next_run_at;
        assert_ne!(before, after);
        assert_eq!(routines.document()["offsetMinutes"], json!(330));
        let hourly = routines.add("Hourly", "tidy", "every:1h", None).unwrap();
        let hourly_next = hourly.next_run_at;
        routines.set_offset(-480);
        assert_eq!(routines.get(&hourly.id).unwrap().next_run_at, hourly_next);
    }

    #[test]
    fn next_run_is_strictly_in_the_future() {
        let now = 1_700_000_000_000;
        let every = interval(900).next_after(now);
        assert_eq!(every, now + 900_000);
        let daily = parse_schedule("daily:09:30").unwrap().next_after(now);
        assert!(daily > now);
        assert!(daily <= now + 86_400_000);
    }

    #[test]
    fn adding_validates_and_starts_scheduled() {
        let mut routines = RoutineState::default();
        assert!(routines.add("", "  ", "every:1h", None).is_err());
        assert!(
            routines
                .add("tidy", "tidy the notes", "sometimes", None)
                .is_err()
        );
        let routine = routines
            .add(
                "Tidy notes",
                "tidy the notes",
                "daily:09:00",
                Some("c1".into()),
            )
            .unwrap();
        assert!(routine.enabled);
        assert_eq!(routine.marble_id, "marble");
        assert_eq!(routine.title, "Tidy notes");
        assert!(routine.next_run_at > 0);
        assert_eq!(routines.document()["enabled"], json!(1));
        assert_eq!(routines.document()["limit"], json!(64));
    }

    #[test]
    fn update_recomputes_schedule_and_delivery() {
        let mut routines = RoutineState::default();
        let routine = routines.add("Tidy", "tidy", "every:1h", None).unwrap();
        let updated = routines
            .update(
                &routine.id,
                RoutinePatch {
                    title: Some("PR watch".into()),
                    schedule: Some(parse_schedule_value(&json!({
                        "kind":"cron","expression":"*/15 * * * *","timezone":"local"
                    }))),
                    delivery: Some(RoutineDelivery::on_result()),
                    ..RoutinePatch::default()
                },
            )
            .unwrap();
        assert_eq!(updated.title, "PR watch");
        assert!(updated.delivery.posts_only_results());
        assert!(routines.update("missing", RoutinePatch::default()).is_err());
    }

    #[test]
    fn update_recomputes_next_run_exactly_when_the_schedule_changes() {
        let mut routines = RoutineState::default();
        let routine = routines.add("Tidy", "tidy", "every:1h", None).unwrap();
        let run_at = crate::routine::now_millis() + 3_600_000;
        let updated = routines
            .update(
                &routine.id,
                RoutinePatch {
                    schedule: Some(parse_schedule_value(&json!({
                        "kind":"once","runAt":run_at,"expiresAt":run_at + 60_000
                    }))),
                    ..RoutinePatch::default()
                },
            )
            .unwrap();
        assert_eq!(
            updated.next_run_at, run_at,
            "a one-off schedule's next run is exactly its runAt"
        );
    }

    #[test]
    fn update_with_an_unchanged_schedule_keeps_the_settled_next_run() {
        let mut routines = RoutineState::default();
        let routine = routines.add("Tidy", "tidy", "every:1h", None).unwrap();
        // The routine has already fired once and advanced its cadence; a save
        // that posts the same schedule back must not throw that cadence away.
        let settled_next = routine.next_run_at + 42_000;
        routines
            .routines
            .iter_mut()
            .find(|entry| entry.id == routine.id)
            .unwrap()
            .next_run_at = settled_next;
        let same_schedule = serde_json::to_value(&routine.schedule).unwrap();
        let updated = routines
            .update(
                &routine.id,
                RoutinePatch {
                    title: Some("Renamed".into()),
                    schedule: Some(parse_schedule_value(&same_schedule)),
                    ..RoutinePatch::default()
                },
            )
            .unwrap();
        assert_eq!(
            updated.next_run_at, settled_next,
            "an unchanged schedule must not reset next_run_at"
        );
    }

    #[test]
    fn trigger_only_routines_have_no_clock_and_update_can_remove_a_schedule() {
        let mut routines = RoutineState::default();
        let trigger_only = routines
            .add_with_optional_schedule(
                "marble",
                "Deploy watch",
                "report events",
                None,
                None,
                RoutineDelivery::default(),
                true,
            )
            .unwrap();
        assert_eq!(trigger_only.next_run_at, 0);
        assert_eq!(trigger_only.last_status, "armed");
        assert!(trigger_only.schedule.is_none());
        assert!(routines.due(now_millis() + 86_400_000).is_empty());

        let scheduled = routines.add("Tidy", "tidy", "every:1h", None).unwrap();
        let updated = routines
            .update(
                &scheduled.id,
                RoutinePatch {
                    schedule: Some(None),
                    ..RoutinePatch::default()
                },
            )
            .unwrap();
        assert!(updated.schedule.is_none());
        assert_eq!(updated.next_run_at, 0);
        assert_eq!(updated.expires_at, 0);
    }

    #[test]
    fn trigger_interval_updates_keep_the_cursor_but_source_updates_reset_it() {
        let mut routines = RoutineState::default();
        let routine = routines
            .add_with_optional_schedule(
                "marble",
                "Deploy watch",
                "report events",
                None,
                None,
                RoutineDelivery::default(),
                true,
            )
            .unwrap();
        let trigger = routines
            .add_trigger(crate::triggers::RoutineTrigger::new(
                &routine.id,
                crate::triggers::TriggerType::GitHub,
                json!({"owner":"wanazhar","repo":"glass","events":["pull_request"],"intervalSeconds":300}),
                true,
                String::new(),
            ))
            .unwrap();
        routines.trigger_mut(&trigger.id).unwrap().cursor = json!({"initialized":true});
        let updated = routines
            .update_trigger(
                &trigger.id,
                None,
                Some(json!({"owner":"wanazhar","repo":"glass","events":["pull_request"],"intervalSeconds":600})),
            )
            .unwrap();
        assert_eq!(updated.cursor, json!({"initialized":true}));
        let updated = routines
            .update_trigger(
                &trigger.id,
                None,
                Some(json!({"owner":"wanazhar","repo":"glass","events":["merge"],"intervalSeconds":600})),
            )
            .unwrap();
        assert_eq!(updated.cursor, Value::Null);
    }

    #[test]
    fn resending_an_unchanged_enabled_state_keeps_the_settled_next_run() {
        let mut routines = RoutineState::default();
        let routine = routines.add("Tidy", "tidy", "every:1h", None).unwrap();
        // The routine settled into a cadence, then an edit arrives carrying
        // the same enabled=true the routine already has — surfaces always
        // send the full object. The cadence must survive.
        let settled_next = routine.next_run_at + 42_000;
        routines
            .routines
            .iter_mut()
            .find(|entry| entry.id == routine.id)
            .unwrap()
            .next_run_at = settled_next;
        let updated = routines
            .update(
                &routine.id,
                RoutinePatch {
                    enabled: Some(true),
                    ..RoutinePatch::default()
                },
            )
            .unwrap();
        assert_eq!(
            updated.next_run_at, settled_next,
            "re-saving the same enabled state must not reset next_run_at"
        );

        // A genuine flip pauses the routine and keeps next_run_at frozen —
        // and re-enabling recomputes the next run from now.
        let paused = routines
            .update(
                &routine.id,
                RoutinePatch {
                    enabled: Some(false),
                    ..RoutinePatch::default()
                },
            )
            .unwrap();
        assert_eq!(paused.next_run_at, settled_next);
        assert_eq!(paused.last_status, "paused");
        let resumed = routines
            .update(
                &routine.id,
                RoutinePatch {
                    enabled: Some(true),
                    ..RoutinePatch::default()
                },
            )
            .unwrap();
        assert_ne!(
            resumed.next_run_at, settled_next,
            "a real enable re-computes the next run"
        );
        assert!(resumed.next_run_at >= crate::routine::now_millis());
        assert_eq!(resumed.last_status, "scheduled");
    }

    #[test]
    fn interval_bounds_round_trip_in_camel_case() {
        let bounded = Schedule::Interval {
            every_seconds: 900,
            start_at: 1_767_000_000_000,
            end_at: 1_797_000_000_000,
        };
        let encoded = serde_json::to_value(&bounded).unwrap();
        assert_eq!(encoded["startAt"], json!(1_767_000_000_000u64));
        assert_eq!(encoded["endAt"], json!(1_797_000_000_000u64));
        assert!(encoded.get("start_at").is_none());
        assert!(encoded.get("end_at").is_none());
        let decoded: Schedule = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, bounded);
        // State written by the first routines build used snake_case keys; the
        // alias keeps those bounds instead of dropping them.
        let legacy: Schedule = serde_json::from_value(json!({
            "kind":"interval","everySeconds":900,
            "start_at":1_767_000_000_000u64,"end_at":1_797_000_000_000u64
        }))
        .unwrap();
        assert_eq!(legacy, bounded);
    }

    #[test]
    fn cron_weekday_ranges_may_end_in_seven() {
        let fields = parse_cron("0 9 * * 5-7").expect("Friday-through-Sunday is valid cron");
        assert!(fields.weekdays[5], "Friday is in the range");
        assert!(fields.weekdays[6], "Saturday is in the range");
        assert!(fields.weekdays[0], "Sunday is 7 folded onto 0");
        let sunday = parse_cron("0 9 * * 7").expect("a bare 7 is Sunday");
        assert!(sunday.weekdays[0]);
        assert!(parse_cron("0 9 * * 5-8").is_none(), "8 is out of range");
    }

    #[test]
    fn cron_in_a_spring_forward_gap_rolls_forward_instead_of_dying() {
        // America/New_York springs forward on 2026-03-08: local 02:00-02:59
        // do not exist. A 02:30 cron must fire at the first minute that does
        // exist, 03:00 EDT = 07:00 UTC, not return 0 and kill the routine.
        let cron = Schedule::Cron {
            expression: "30 2 8 3 *".into(),
            timezone: "America/New_York".into(),
        };
        let now = 1_772_884_800_000u64; // 2026-03-07T12:00:00Z
        let next = cron.next_after(now);
        assert_eq!(
            next, 1_772_953_200_000,
            "the gap firing rolls forward to 03:00 EDT"
        );
        // And the schedule keeps working after the gap.
        let following = cron.next_after(next);
        assert!(following > next, "the routine survives the gap");
    }

    #[test]
    fn due_routines_fire_once_and_advance() {
        let mut routines = RoutineState::default();
        let routine = routines
            .add("Tidy", "tidy the notes", "every:10m", None)
            .unwrap();
        let now = routine.next_run_at + 1000;
        let fired = routines.due(now);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].id, routine.id);
        assert!(routines.due(now).is_empty());
        routines.note_run(&routine.id, "task-1", now);
        assert_eq!(routines.routines[0].runs, 1);
        assert_eq!(routines.routines[0].last_task_id, "task-1");
        routines.note_settled("task-1", "completed");
        assert_eq!(routines.routines[0].last_status, "completed");
    }

    #[test]
    fn one_off_routines_expire_or_run_exactly_once() {
        let mut routines = RoutineState::default();
        let now = now_millis();
        let once = Schedule::Once {
            run_at: now + 1000,
            expires_at: now + 5000,
        };
        let routine = routines
            .add_schedule(
                "marble",
                "Once",
                "run once",
                once,
                None,
                RoutineDelivery::default(),
                true,
            )
            .unwrap();
        assert_eq!(routine.next_run_at, now + 1000);
        assert_eq!(routines.due(now + 2000).len(), 1);
        routines.note_run(&routine.id, "task-once", now + 2000);
        assert_eq!(routines.get(&routine.id).unwrap().next_run_at, 0);
        assert!(routines.due(now + 3000).is_empty());

        let mut expired = RoutineState::default();
        let expired_routine = expired
            .add_schedule(
                "marble",
                "Expired",
                "too late",
                Schedule::Once {
                    run_at: now + 1000,
                    expires_at: now + 2000,
                },
                None,
                RoutineDelivery::default(),
                true,
            )
            .unwrap();
        assert!(expired.due(now + 3000).is_empty());
        assert_eq!(
            expired.get(&expired_routine.id).unwrap().last_status,
            "expired"
        );
    }

    #[test]
    fn an_admitted_firing_records_its_task_without_counting_twice() {
        let mut routines = RoutineState::default();
        let routine = routines
            .add("Tidy", "tidy the notes", "every:10m", None)
            .unwrap();
        let now = routine.next_run_at + 1000;
        assert_eq!(routines.due(now).len(), 1);
        routines.note_run(&routine.id, "", now);
        routines.note_status(&routine.id, "queued");
        let runs = routines.routines[0].runs;
        let next_run_at = routines.routines[0].next_run_at;

        routines.note_admitted(&routine.id, "task-9");
        assert_eq!(routines.routines[0].runs, runs);
        assert_eq!(routines.routines[0].next_run_at, next_run_at);
        assert_eq!(routines.routines[0].last_task_id, "task-9");
        assert_eq!(routines.routines[0].last_status, "running");

        routines.note_settled("task-9", "completed");
        assert_eq!(routines.routines[0].last_status, "completed");
    }

    #[test]
    fn a_gap_is_counted_and_caught_up_exactly_once() {
        let mut routines = RoutineState::default();
        let routine = routines
            .add("Daily digest", "summarize today", "every:1h", None)
            .unwrap();
        let now = routine.next_run_at + 3 * 3_600_000;
        let fired = routines.due(now);
        assert_eq!(fired.len(), 1);
        assert_eq!(fired[0].missed_last_gap, 3);
        assert_eq!(routines.routines[0].missed_runs, 3);
        assert_eq!(routines.routines[0].last_missed_at, now);
        assert_eq!(
            routines.routines[0].missed_label(),
            "3 runs missed, caught up"
        );
        assert!(routines.due(now + 1000).is_empty());
    }

    #[test]
    fn catch_up_can_be_turned_off_without_losing_the_count() {
        let mut routines = RoutineState::default();
        let routine = routines
            .add("Daily digest", "summarize today", "every:1h", None)
            .unwrap();
        assert!(routines.set_catch_up(&routine.id, false));
        let now = routine.next_run_at + 2 * 3_600_000;
        assert!(routines.due(now).is_empty());
        let stored = routines.get(&routine.id).unwrap();
        assert_eq!(stored.missed_runs, 2);
        assert_eq!(stored.last_status, "missed 2");
        assert!(stored.next_run_at > now);
        assert!(!routines.set_catch_up("missing", true));
    }

    #[test]
    fn disabled_routines_never_fire() {
        let mut routines = RoutineState::default();
        let routine = routines.add("Tidy", "tidy", "every:10m", None).unwrap();
        assert!(routines.set_enabled(&routine.id, false));
        let now = routine.next_run_at + 10_000;
        assert!(routines.due(now).is_empty());
        assert!(routines.set_enabled(&routine.id, true));
        assert_eq!(routines.due(now).len(), 1);
        assert!(routines.remove(&routine.id));
        assert!(routines.routines.is_empty());
    }

    #[test]
    fn a_quiet_window_holds_a_routine_until_morning() {
        let mut routines = RoutineState::default();
        let routine = routines
            .add("Digest", "summarize", "every:1h", None)
            .unwrap();
        assert!(!routines.quiet_now(routine.next_run_at));
        assert!(routines.set_quiet(QuietHours {
            enabled: true,
            start_minute: 22 * 60,
            end_minute: 7 * 60,
            offset_minutes: 0,
        }));
        assert!(!routines.set_quiet(routines.quiet_hours.clone()));
        let start_of_day = (routine.next_run_at / 86_400_000) * 86_400_000;
        assert!(routines.quiet_now(start_of_day + 23 * 3_600_000 + 30 * 60_000));
        assert!(!routines.quiet_now(start_of_day + 12 * 3_600_000));
        assert_eq!(
            routines.document()["quietHours"]["enabled"],
            json!(true),
            "the window is part of the routine document"
        );
    }

    #[test]
    fn legacy_documents_decode_with_no_routines() {
        let routines: RoutineState = serde_json::from_str("{}").unwrap();
        assert!(routines.routines.is_empty());
        assert_eq!(routines.document()["limit"], json!(ROUTINE_LIMIT));
    }

    #[test]
    fn legacy_string_routine_documents_decode_into_tagged_schedules() {
        let document = json!({
            "routines":[{
                "id":"routine-old",
                "title":"Old",
                "prompt":"tidy",
                "schedule":"every:1h",
                "enabled":true,
                "createdAt":1,
                "lastRunAt":0,
                "nextRunAt":2,
                "runs":0,
                "lastTaskId":"",
                "lastStatus":"scheduled",
                "missedRuns":0,
                "missedLastGap":0,
                "lastMissedAt":0,
                "catchUp":true
            }]
        });
        let routines: RoutineState = serde_json::from_value(document).unwrap();
        assert_eq!(routines.routines[0].marble_id, "marble");
        assert_eq!(routines.routines[0].schedule, Some(interval(3600)));
        assert_eq!(routines.routines[0].delivery.mode, DeliveryMode::Always);
    }
}
