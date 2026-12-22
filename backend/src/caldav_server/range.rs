//! `calendar-query` with a VEVENT time-range (RFC 4791 §9.9): which
//! resources of a calendar have an occurrence in a range.
//!
//! A query only needs "does this series have any occurrence in the range?",
//! so each series is searched up to its first occurrence there, not
//! expanded. A client that syncs a window (DAVx⁵ with a past-event limit
//! asks a start-only range) deletes locally what a query leaves out, so the
//! answer is never too few: a series the search cannot settle within its
//! budget (iterations or time for the series, time for the whole query), or
//! whose rule cannot be read, is counted in.

use std::collections::{HashMap, HashSet};
use std::time::{Duration as StdDuration, Instant};

use chrono::{Datelike, Duration, NaiveDateTime};
use rusqlite::{Connection, params};

use crate::db::calendar::{self as cal, TimeForm, parse_stored_time};

/// Rule iterations and wall time for one series' search.
const MAX_SERIES_ITERATIONS: usize = 100_000;
const MAX_SERIES_TIME: StdDuration = StdDuration::from_millis(50);
/// Wall time for all series of one query; the series not searched by then are counted in.
pub const MAX_QUERY_TIME: StdDuration = StdDuration::from_secs(1);
/// Longest RRULE value searched (as the listing's expansion).
const MAX_RULE_LEN: usize = 1000;
/// Years a series may start in to be searched (as the listing's expansion).
const SERIES_YEARS: std::ops::RangeInclusive<i32> = 1900..=2200;

/// Whether a series has an occurrence in the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Yes,
    No,
    /// Not settled (budget spent, a rule that cannot be read): counted in.
    Unknown,
}

/// Long events are cut to a year for finding the ones that reach into the range.
fn reach(d: Duration) -> Duration {
    d.clamp(Duration::zero(), Duration::days(366))
}

/// The first occurrence of a rule in `[lo, hi]` (one that starts by `hi`
/// and lasts `own` into `lo`), skipping `skip` (removed and changed ones).
pub fn rule_hit(
    rule: &str,
    start: NaiveDateTime,
    form: TimeForm,
    own: Duration,
    (lo, hi): (NaiveDateTime, NaiveDateTime),
    skip: Option<&HashSet<NaiveDateTime>>,
    deadline: Instant,
) -> Hit {
    let rule = rule.trim();
    let rule = rule.strip_prefix("RRULE:").unwrap_or(rule);
    if rule.is_empty() || rule.len() > MAX_RULE_LEN || rule.contains(['\r', '\n']) || !SERIES_YEARS.contains(&start.year()) {
        return Hit::Unknown;
    }
    if Instant::now() > deadline {
        return Hit::Unknown;
    }
    // As the listing runs rules: every form in UTC, read back as wall-clock times.
    let dtstart = match form {
        TimeForm::Date => format!("DTSTART;VALUE=DATE:{}", start.format("%Y%m%d")),
        TimeForm::Floating | TimeForm::Utc => format!("DTSTART:{}", start.format("%Y%m%dT%H%M%SZ")),
    };
    let rule = cal::utc_until(rule);
    let Ok(set) = format!("{dtstart}\nRRULE:{rule}").parse::<rrule::RRuleSet>() else { return Hit::Unknown };
    let from = lo - reach(own);
    let started = Instant::now();
    for (i, dt) in set.limit().into_iter().enumerate() {
        let now = Instant::now();
        if i >= MAX_SERIES_ITERATIONS || now.duration_since(started) > MAX_SERIES_TIME || now > deadline {
            return Hit::Unknown;
        }
        let at = dt.naive_utc();
        let at = if form == TimeForm::Date { at.date().and_hms_opt(0, 0, 0).unwrap_or(at) } else { at };
        if at > hi {
            return Hit::No;
        }
        if at >= from && skip.is_none_or(|k| !k.contains(&at)) {
            return Hit::Yes;
        }
    }
    // The rule ran out: a COUNT or UNTIL ends it; without one the iterator
    // gave up (rrule's own loop limit), which settles nothing.
    let upper = rule.to_ascii_uppercase();
    if upper.split(';').any(|p| p.starts_with("COUNT=") || p.starts_with("UNTIL=")) { Hit::No } else { Hit::Unknown }
}

/// The removed (EXDATE) and changed (override rows) occurrences of the
/// calendar's series, by master id, as original starts.
fn exceptions(conn: &Connection, calendar: i64) -> Result<HashMap<String, HashSet<NaiveDateTime>>, String> {
    let mut st = conn
        .prepare(
            "SELECT series_id, recurrence_id, NULL FROM calendar_events WHERE calendar_id = ?1 AND series_id IS NOT NULL AND recurrence_id IS NOT NULL
             UNION ALL
             SELECT id, NULL, exdates FROM calendar_events WHERE calendar_id = ?1 AND series_id IS NULL AND exdates IS NOT NULL AND exdates != '[]'",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([calendar], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)))
        .map_err(|e| e.to_string())?;
    let mut out: HashMap<String, HashSet<NaiveDateTime>> = HashMap::new();
    for row in rows {
        let (series, rid, exdates) = row.map_err(|e| e.to_string())?;
        let times = rid.into_iter().chain(exdates.as_deref().map(cal::parse_exdates).unwrap_or_default());
        out.entry(series).or_default().extend(times.filter_map(|t| parse_stored_time(&t).map(|(t, _)| t)));
    }
    Ok(out)
}

/// Whether the master of a client's object has timing beyond one rule and
/// RDATEs (several RRULEs): not searched, counted in.
fn several_rules(raw: Option<&str>) -> bool {
    let Some(ical) = raw.and_then(crate::calendar::ical_edit::Ical::parse) else { return false };
    ical.components().find(|c| c.kind() == "VEVENT" && c.get("RECURRENCE-ID").is_none()).is_some_and(|m| m.get_all("RRULE").len() > 1)
}

/// Masters of `calendar` with an occurrence in `[lo, hi]` (stored-time
/// strings, compared as text as the listing does).
pub fn masters_in(conn: &Connection, calendar: i64, lo: &str, hi: &str, deadline: Instant) -> Result<HashSet<String>, String> {
    let window = parse_stored_time(lo).zip(parse_stored_time(hi)).map(|((l, _), (h, _))| (l, h)).ok_or("bad range")?;
    let mut st = conn
        .prepare(
            "SELECT id, series_id, start_time, end_time, recurrence_rule, raw_timing,
                    CASE WHEN raw_timing = 1 THEN raw_ical END
             FROM calendar_events
             WHERE calendar_id = ?1 AND start_time <= ?3
               AND (end_time >= ?2 OR (series_id IS NULL AND (recurrence_rule IS NOT NULL OR raw_timing = 1)))",
        )
        .map_err(|e| e.to_string())?;
    type Row = (String, Option<String>, String, String, Option<String>, bool, Option<String>);
    let rows: Vec<Row> = st
        .query_map(params![calendar, lo, hi], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get::<_, i64>(5)? != 0, r.get(6)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let skip = exceptions(conn, calendar)?;
    let rdates = cal::series_rdates(conn, Some(&[calendar]))?;
    let (lo_t, hi_t) = window;
    let mut out = HashSet::new();
    for (id, series, start, end, rule, raw_timing, raw) in rows {
        if let Some(master) = series {
            // A changed occurrence in the range (the SQL compared its own times).
            out.insert(master);
            continue;
        }
        if rule.is_none() && !raw_timing {
            out.insert(id);
            continue;
        }
        if out.contains(&id) {
            continue;
        }
        let master = Master { id: &id, start: &start, end: &end, rule: rule.as_deref(), raw: raw.as_deref() };
        let hit = series_hit(&master, &rdates, skip.get(&id), (lo_t, hi_t), deadline);
        if hit != Hit::No {
            out.insert(id);
        }
    }
    Ok(out)
}

/// The master row of a series, as stored.
struct Master<'a> {
    id: &'a str,
    start: &'a str,
    end: &'a str,
    rule: Option<&'a str>,
    /// The object a client stored, when it keeps timing the row does not.
    raw: Option<&'a str>,
}

/// [`Hit`] of one series: its RDATEs, its rule (or its own start without one).
fn series_hit(
    m: &Master,
    rdates: &cal::SeriesRdates,
    skip: Option<&HashSet<NaiveDateTime>>,
    (lo, hi): (NaiveDateTime, NaiveDateTime),
    deadline: Instant,
) -> Hit {
    let Some((s, form)) = parse_stored_time(m.start) else { return Hit::Unknown };
    if several_rules(m.raw) {
        return Hit::Unknown;
    }
    let own = parse_stored_time(m.end).map_or(Duration::zero(), |(e, _)| e - s);
    let reaches = |at: NaiveDateTime, d: Duration| at <= hi && at + reach(d) >= lo && skip.is_none_or(|k| !k.contains(&at));
    if rdates.get(m.id).is_some_and(|list| list.iter().any(|r| reaches(r.start, r.duration.unwrap_or(own)))) {
        return Hit::Yes;
    }
    match m.rule {
        Some(r) => rule_hit(r, s, form, own, (lo, hi), skip, deadline),
        None if reaches(s, own) => Hit::Yes,
        None => Hit::No,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> NaiveDateTime {
        parse_stored_time(s).unwrap().0
    }

    fn later() -> Instant {
        Instant::now() + StdDuration::from_secs(10)
    }

    #[test]
    fn the_first_occurrence_in_the_range_settles_a_series() {
        let range = (t("2026-12-01T00:00:00"), t("2200-12-31T23:59:59"));
        let h = Duration::hours(1);
        // Weekly from 1990, open end: found at once, not expanded to 2200.
        assert_eq!(rule_hit("FREQ=WEEKLY", t("1990-01-01T09:00:00"), TimeForm::Floating, h, range, None, later()), Hit::Yes);
        // Ended before the range.
        assert_eq!(rule_hit("FREQ=WEEKLY;COUNT=3", t("2020-01-01T09:00:00"), TimeForm::Floating, h, range, None, later()), Hit::No);
        assert_eq!(rule_hit("FREQ=DAILY;UNTIL=20201231T000000Z", t("2020-01-01T09:00:00"), TimeForm::Utc, h, range, None, later()), Hit::No);
        // Starts after the range.
        let short = (t("2026-12-01T00:00:00"), t("2026-12-31T00:00:00"));
        assert_eq!(rule_hit("FREQ=WEEKLY", t("2027-06-01T09:00:00"), TimeForm::Floating, h, short, None, later()), Hit::No);
        // The only occurrence in the range removed: none; one of two removed: the other.
        let one = (t("2026-12-07T00:00:00"), t("2026-12-07T23:59:59"));
        let skip: HashSet<NaiveDateTime> = [t("2026-12-07T09:00:00")].into();
        assert_eq!(rule_hit("FREQ=DAILY", t("2026-12-01T09:00:00"), TimeForm::Floating, h, one, Some(&skip), later()), Hit::No);
        let two = (t("2026-12-07T00:00:00"), t("2026-12-08T23:59:59"));
        assert_eq!(rule_hit("FREQ=DAILY", t("2026-12-01T09:00:00"), TimeForm::Floating, h, two, Some(&skip), later()), Hit::Yes);
    }

    #[test]
    fn a_search_that_runs_out_of_budget_counts_the_series_in() {
        let range = (t("2026-12-01T00:00:00"), t("2200-12-31T23:59:59"));
        let h = Duration::hours(1);
        // Hourly since 2000: over 200 000 iterations before the range.
        assert_eq!(rule_hit("FREQ=HOURLY", t("2000-01-01T00:00:00"), TimeForm::Utc, h, range, None, later()), Hit::Unknown);
        // The query's time is spent.
        let spent = Instant::now() - StdDuration::from_millis(1);
        assert_eq!(rule_hit("FREQ=WEEKLY", t("2026-01-01T09:00:00"), TimeForm::Floating, h, range, None, spent), Hit::Unknown);
        // A rule that cannot be read.
        assert_eq!(rule_hit("FREQ=NEVER", t("2026-01-01T09:00:00"), TimeForm::Floating, h, range, None, later()), Hit::Unknown);
    }
}
