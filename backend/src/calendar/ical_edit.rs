//! An iCalendar object changed line by line, for writing back to a CalDAV
//! server: whatever Rave does not touch stays byte for byte as the server
//! sent it (X- properties, attendees and their answers, alarms, other
//! components, line folding and line ends).
//!
//! - The text is read into content lines (folded lines kept with their
//!   property, exactly as written) and the top-level components of the
//!   VCALENDAR. A changed property is written anew (folded at 75 octets);
//!   every other line keeps its original bytes (line ends are CRLF, as
//!   RFC 5545 has them: calendar data read from XML arrives with LF).
//! - Date-times: [`Dt`] read with their TZID (IANA, Windows, a longer id,
//!   else the object's VTIMEZONE as `feed` reads it) and written back in the
//!   same shape (`TZID=`, UTC, floating or `VALUE=DATE`).
//! - New zones get a VTIMEZONE generated from chrono-tz's transitions
//!   ([`vtimezone`]); some servers (iCloud) refuse a TZID without one.

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use chrono_tz::{OffsetComponents, OffsetName, Tz};

use super::tz;

/// One content line: the text as written (folded, with its line ends) and
/// unfolded.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    raw: String,
    text: String,
}

impl Line {
    /// A new line from unfolded text.
    pub fn new(text: &str, eol: &str) -> Line {
        Line { raw: fold(text, eol), text: text.to_string() }
    }

    /// Index of the `:` that starts the value (quoted parameter values may
    /// hold one), and of the first `;` before it.
    fn split_points(&self) -> (usize, Option<usize>) {
        let mut quoted = false;
        let mut semi = None;
        for (i, c) in self.text.char_indices() {
            match c {
                '"' => quoted = !quoted,
                ';' if !quoted && semi.is_none() => semi = Some(i),
                ':' if !quoted => return (i, semi),
                _ => {}
            }
        }
        (self.text.len(), semi)
    }

    /// The property name, upper-cased.
    pub fn name(&self) -> String {
        let (colon, semi) = self.split_points();
        self.text[..semi.unwrap_or(colon).min(colon)].trim().to_ascii_uppercase()
    }

    pub fn value(&self) -> &str {
        let (colon, _) = self.split_points();
        self.text.get(colon + 1..).unwrap_or("")
    }

    /// Parameters as written: (upper-cased name, value with any quotes).
    fn raw_params(&self) -> Vec<(String, String)> {
        let (colon, semi) = self.split_points();
        let Some(semi) = semi.filter(|s| *s < colon) else { return Vec::new() };
        let mut out = Vec::new();
        let mut quoted = false;
        let mut start = semi + 1;
        let part = &self.text[..colon];
        let mut push = |seg: &str| {
            if let Some((k, v)) = seg.split_once('=') {
                out.push((k.trim().to_ascii_uppercase(), v.to_string()));
            } else if !seg.is_empty() {
                out.push((seg.trim().to_ascii_uppercase(), String::new()));
            }
        };
        for (i, c) in part.char_indices().skip_while(|(i, _)| *i <= semi) {
            match c {
                '"' => quoted = !quoted,
                ';' if !quoted => {
                    push(&part[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        push(&part[start..]);
        out
    }

    /// A parameter's value, unquoted.
    pub fn param(&self, name: &str) -> Option<String> {
        self.raw_params().into_iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim_matches('"').to_string())
    }

    /// The same property with one parameter set (or added), everything else
    /// as it was.
    pub fn with_param(&self, name: &str, value: &str) -> String {
        let mut params = self.raw_params();
        match params.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            Some(p) => p.1 = param_value(value),
            None => params.push((name.to_ascii_uppercase(), param_value(value))),
        }
        let (colon, semi) = self.split_points();
        let name_part = &self.text[..semi.unwrap_or(colon).min(colon)];
        let mut out = name_part.to_string();
        for (k, v) in params {
            out.push(';');
            out.push_str(&k);
            if !v.is_empty() {
                out.push('=');
                out.push_str(&v);
            }
        }
        out.push(':');
        out.push_str(self.value());
        out
    }

    /// The same property without these parameters (SCHEDULE-AGENT and the
    /// like, which RFC 6638 keeps out of iTIP messages).
    pub fn without_params(&self, names: &[&str]) -> String {
        let (colon, semi) = self.split_points();
        let mut out = self.text[..semi.unwrap_or(colon).min(colon)].to_string();
        for (k, v) in self.raw_params().into_iter().filter(|(k, _)| !names.iter().any(|n| n.eq_ignore_ascii_case(k))) {
            out.push(';');
            out.push_str(&k);
            if !v.is_empty() {
                out.push('=');
                out.push_str(&v);
            }
        }
        out.push(':');
        out.push_str(self.value());
        out
    }

    /// The unfolded text of the line.
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// A top-level component (VEVENT, VTIMEZONE...), its BEGIN and END lines included.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    lines: Vec<Line>,
    eol: String,
}

impl Component {
    /// A component from unfolded lines (BEGIN and END included).
    pub fn from_lines(lines: &[String], eol: &str) -> Component {
        Component { lines: lines.iter().map(|l| Line::new(l, eol)).collect(), eol: eol.to_string() }
    }

    pub fn kind(&self) -> String {
        self.lines.first().map(|l| l.value().trim().to_ascii_uppercase()).unwrap_or_default()
    }

    /// Indexes of the component's own properties (not those of an alarm in it).
    fn own(&self) -> Vec<usize> {
        let mut depth = 0usize;
        let mut out = Vec::new();
        for (i, l) in self.lines.iter().enumerate().take(self.lines.len().saturating_sub(1)).skip(1) {
            let name = l.name();
            if name == "BEGIN" {
                depth += 1;
            } else if name == "END" {
                depth = depth.saturating_sub(1);
            } else if depth == 0 {
                out.push(i);
            }
        }
        out
    }

    pub fn get(&self, name: &str) -> Option<&Line> {
        self.own().into_iter().map(|i| &self.lines[i]).find(|l| l.name() == name)
    }

    pub fn get_all(&self, name: &str) -> Vec<&Line> {
        self.own().into_iter().map(|i| &self.lines[i]).filter(|l| l.name() == name).collect()
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.get(name).map(Line::value)
    }

    /// Where a new property goes: before the first sub-component, else before END.
    fn insert_at(&self) -> usize {
        self.lines.iter().enumerate().skip(1).find(|(_, l)| l.name() == "BEGIN").map_or(self.lines.len().saturating_sub(1), |(i, _)| i)
    }

    /// Set a property: the first line of that name replaced (the others of
    /// that name removed), or the line added.
    pub fn set(&mut self, name: &str, text: &str) {
        let at: Vec<usize> = self.own().into_iter().filter(|i| self.lines[*i].name() == name).collect();
        let line = Line::new(text, &self.eol);
        match at.first() {
            Some(&first) => {
                if self.lines[first].text != text {
                    self.lines[first] = line;
                }
                for &i in at[1..].iter().rev() {
                    self.lines.remove(i);
                }
            }
            None => {
                let i = self.insert_at();
                self.lines.insert(i, line);
            }
        }
    }

    /// Add a property line (after any of the same name).
    pub fn add(&mut self, text: &str) {
        let line = Line::new(text, &self.eol);
        let name = line.name();
        let at = self.own().into_iter().rfind(|i| self.lines[*i].name() == name).map(|i| i + 1).unwrap_or_else(|| self.insert_at());
        self.lines.insert(at, line);
    }

    /// Remove the own properties of that name for which `keep` says no.
    pub fn retain(&mut self, name: &str, keep: impl Fn(&Line) -> bool) {
        let drop: Vec<usize> = self.own().into_iter().filter(|i| self.lines[*i].name() == name && !keep(&self.lines[*i])).collect();
        for i in drop.into_iter().rev() {
            self.lines.remove(i);
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.retain(name, |_| false);
    }

    /// Replace one own line (by its current text) with another.
    pub fn replace_line(&mut self, old: &Line, text: &str) {
        if let Some(i) = self.own().into_iter().find(|i| self.lines[*i] == *old) {
            self.lines[i] = Line::new(text, &self.eol);
        }
    }

    /// Whether it holds a sub-component of this kind (VALARM).
    pub fn has_sub(&self, kind: &str) -> bool {
        self.lines.iter().skip(1).any(|l| l.name() == "BEGIN" && l.value().trim().eq_ignore_ascii_case(kind))
    }

    /// Add a sub-component (unfolded lines, BEGIN and END included) before END.
    pub fn add_sub(&mut self, lines: &[String]) {
        let at = self.lines.len().saturating_sub(1);
        for (n, l) in lines.iter().enumerate() {
            self.lines.insert(at + n, Line::new(l, &self.eol));
        }
    }

    pub fn uid(&self) -> Option<&str> {
        self.value("UID").map(str::trim)
    }

    /// Remove every sub-component of this kind (the VALARMs of a task whose
    /// reminder the user changed).
    pub fn remove_subs(&mut self, kind: &str) {
        let mut out = Vec::with_capacity(self.lines.len());
        let mut skipping = 0usize;
        for (i, l) in self.lines.iter().enumerate() {
            let inner = i > 0 && i + 1 < self.lines.len();
            let name = l.name();
            if inner && skipping == 0 && name == "BEGIN" && l.value().trim().eq_ignore_ascii_case(kind) {
                skipping = 1;
                continue;
            }
            if skipping > 0 {
                match name.as_str() {
                    "BEGIN" => skipping += 1,
                    "END" => skipping -= 1,
                    _ => {}
                }
                continue;
            }
            out.push(l.clone());
        }
        self.lines = out;
    }

    /// The sub-components of this kind, each as unfolded lines (BEGIN and END included).
    pub fn subs(&self, kind: &str) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        let mut cur: Option<(Vec<String>, usize)> = None;
        for (i, l) in self.lines.iter().enumerate() {
            if i == 0 || i + 1 == self.lines.len() {
                continue;
            }
            let name = l.name();
            match &mut cur {
                None if name == "BEGIN" && l.value().trim().eq_ignore_ascii_case(kind) => cur = Some((vec![l.text.clone()], 1)),
                None => {}
                Some((lines, depth)) => {
                    lines.push(l.text.clone());
                    match name.as_str() {
                        "BEGIN" => *depth += 1,
                        "END" => *depth -= 1,
                        _ => {}
                    }
                    if *depth == 0 {
                        out.push(std::mem::take(lines));
                        cur = None;
                    }
                }
            }
        }
        out
    }

    /// The component as unfolded lines (for a copy).
    pub fn texts(&self) -> Vec<String> {
        self.lines.iter().map(|l| l.text.clone()).collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Item {
    Line(Line),
    Comp(Component),
}

/// A whole iCalendar object.
#[derive(Debug, Clone, PartialEq)]
pub struct Ical {
    items: Vec<Item>,
    eol: String,
    trailing: bool,
}

impl Ical {
    /// Read an object (a single VCALENDAR). `None`: not iCalendar.
    pub fn parse(text: &str) -> Option<Ical> {
        if !super::feed::looks_like_calendar(text) {
            return None;
        }
        // Written back with CRLF (RFC 5545), whatever arrived: calendar data
        // inside XML (multiget) comes with its line ends normalised to LF.
        let eol = "\r\n";
        let trailing = true;
        let mut lines: Vec<Line> = Vec::new();
        let body = text.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(text);
        for piece in body.split('\n') {
            let piece = piece.strip_suffix('\r').unwrap_or(piece);
            if piece.starts_with([' ', '\t'])
                && let Some(last) = lines.last_mut()
            {
                last.raw.push_str(eol);
                last.raw.push_str(piece);
                last.text.push_str(&piece[1..]);
                continue;
            }
            lines.push(Line { raw: piece.to_string(), text: piece.to_string() });
        }
        let mut items = Vec::new();
        let mut i = 0;
        let mut in_calendar = false;
        while i < lines.len() {
            let name = lines[i].name();
            let value = lines[i].value().trim().to_ascii_uppercase();
            if name == "BEGIN" && value == "VCALENDAR" {
                if in_calendar {
                    return None;
                }
                in_calendar = true;
            } else if name == "END" && value == "VCALENDAR" {
                in_calendar = false;
            } else if name == "BEGIN" && in_calendar {
                let mut depth = 0usize;
                let mut j = i;
                while j < lines.len() {
                    match lines[j].name().as_str() {
                        "BEGIN" => depth += 1,
                        "END" => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j >= lines.len() {
                    return None;
                }
                items.push(Item::Comp(Component { lines: lines[i..=j].to_vec(), eol: eol.to_string() }));
                i = j + 1;
                continue;
            }
            items.push(Item::Line(lines[i].clone()));
            i += 1;
        }
        Some(Ical { items, eol: eol.to_string(), trailing })
    }

    pub fn eol(&self) -> &str {
        &self.eol
    }

    /// The object as text.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut first = true;
        for item in &self.items {
            let lines: Vec<&Line> = match item {
                Item::Line(l) => vec![l],
                Item::Comp(c) => c.lines.iter().collect(),
            };
            for l in lines {
                if !first {
                    out.push_str(&self.eol);
                }
                out.push_str(&l.raw);
                first = false;
            }
        }
        if self.trailing {
            out.push_str(&self.eol);
        }
        out
    }

    pub fn components(&self) -> impl Iterator<Item = &Component> {
        self.items.iter().filter_map(|i| match i {
            Item::Comp(c) => Some(c),
            _ => None,
        })
    }

    pub fn components_mut(&mut self) -> impl Iterator<Item = &mut Component> {
        self.items.iter_mut().filter_map(|i| match i {
            Item::Comp(c) => Some(c),
            _ => None,
        })
    }

    /// The VEVENTs of one UID.
    pub fn events_of<'a>(&'a self, uid: &'a str) -> impl Iterator<Item = &'a Component> + 'a {
        self.components().filter(move |c| c.kind() == "VEVENT" && c.uid() == Some(uid))
    }

    pub fn events_of_mut<'a>(&'a mut self, uid: &'a str) -> impl Iterator<Item = &'a mut Component> + 'a {
        self.components_mut().filter(move |c| c.kind() == "VEVENT" && c.uid() == Some(uid))
    }

    /// Keep only the components for which `keep` says yes.
    pub fn retain_components(&mut self, keep: impl Fn(&Component) -> bool) {
        self.items.retain(|i| match i {
            Item::Comp(c) => keep(c),
            _ => true,
        });
    }

    /// Remove calendar-level properties of that name (METHOD in a stored copy).
    pub fn remove_property(&mut self, name: &str) {
        self.items.retain(|i| !matches!(i, Item::Line(l) if l.name() == name));
    }

    /// Set a calendar-level property (METHOD of an iTIP message): those of
    /// that name removed, the line added after the calendar's own lines.
    pub fn set_property(&mut self, name: &str, text: &str) {
        self.remove_property(name);
        let at = self
            .items
            .iter()
            .position(|i| matches!(i, Item::Comp(_)) || matches!(i, Item::Line(l) if l.name() == "END"))
            .unwrap_or(self.items.len());
        self.items.insert(at, Item::Line(Line::new(text, &self.eol)));
    }

    /// Add a component: a VTIMEZONE before the first other component, anything
    /// else at the end.
    pub fn add_component(&mut self, comp: Component) {
        let end = self.items.iter().rposition(|i| matches!(i, Item::Line(l) if l.name() == "END")).unwrap_or(self.items.len());
        let at = if comp.kind() == "VTIMEZONE" {
            self.items.iter().position(|i| matches!(i, Item::Comp(c) if c.kind() != "VTIMEZONE")).unwrap_or(end)
        } else {
            end
        };
        self.items.insert(at, Item::Comp(comp));
    }

    /// A new object holding nothing (VERSION, PRODID, CALSCALE).
    pub fn empty() -> Ical {
        let eol = "\r\n";
        let items = ["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//Rave//EN", "CALSCALE:GREGORIAN", "END:VCALENDAR"]
            .iter()
            .map(|l| Item::Line(Line::new(l, eol)))
            .collect();
        Ical { items, eol: eol.to_string(), trailing: true }
    }

    /// The calendar-level lines (VERSION, PRODID...) of this object with no
    /// components: the shell of a new object made from it.
    pub fn shell(&self) -> Ical {
        let mut c = self.clone();
        c.items.retain(|i| matches!(i, Item::Line(_)));
        c.remove_property("METHOD");
        c
    }

    fn vtimezone_for(&self, tzid: &str) -> Option<&Component> {
        self.components().find(|c| c.kind() == "VTIMEZONE" && c.value("TZID").map(str::trim) == Some(tzid))
    }

    pub fn has_vtimezone(&self, tzid: &str) -> bool {
        self.vtimezone_for(tzid).is_some()
    }

    /// The zone a TZID names (as `feed` reads it: name, else the object's
    /// VTIMEZONE, else UTC).
    pub fn zone(&self, tzid: &str) -> Tz {
        if let Some(z) = tz::resolve_tzid(tzid) {
            return z;
        }
        let vt = self.vtimezone_for(tzid).and_then(|c| {
            let text = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}\r\nEND:VCALENDAR\r\n", c.texts().join("\r\n"));
            ical::IcalParser::new(std::io::BufReader::new(text.as_bytes())).next()?.ok()?.timezones.into_iter().next()
        });
        tz::resolve(tzid, vt.as_ref(), None).zone()
    }

    /// A DATE or DATE-TIME property's value (the first one of a list).
    pub fn dt(&self, line: &Line) -> Option<DtProp> {
        let v = line.value().split(',').next()?.trim();
        DtProp::read(v, line, self)
    }

    /// All values of a list property (EXDATE, RDATE) on one line.
    pub fn dts(&self, line: &Line) -> Vec<DtProp> {
        line.value().split(',').filter_map(|v| DtProp::read(v.trim(), line, self)).collect()
    }

    /// All values of an RDATE line with the end of each PERIOD value
    /// (`start/end` or `start/duration`); `None` for a date or date-time.
    pub fn periods(&self, line: &Line) -> Vec<(DtProp, Option<PeriodEnd>)> {
        line.value()
            .split(',')
            .filter_map(|v| {
                let v = v.trim();
                let start = DtProp::read(v, line, self)?;
                let end = v.split_once('/').and_then(|(_, end)| {
                    let end = end.trim();
                    if end.trim_start_matches(['+', '-']).starts_with(['P', 'p']) {
                        super::ics::parse_duration_seconds(end).map(PeriodEnd::Seconds)
                    } else {
                        DtProp::read(end, line, self).map(|e| PeriodEnd::At(e.dt))
                    }
                });
                Some((start, end))
            })
            .collect()
    }
}

/// The end of an RDATE PERIOD value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PeriodEnd {
    /// `start/end`: the end as written (the line's TZID, or UTC).
    At(Dt),
    /// `start/duration`, in seconds.
    Seconds(i64),
}

/// A date or date-time as written.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dt {
    Date(NaiveDate),
    Utc(NaiveDateTime),
    /// Wall clock in a zone.
    Zoned(NaiveDateTime, Tz),
    Floating(NaiveDateTime),
}

impl Dt {
    pub fn wall(self) -> NaiveDateTime {
        match self {
            Dt::Date(d) => d.and_hms_opt(0, 0, 0).unwrap_or_default(),
            Dt::Utc(t) | Dt::Zoned(t, _) | Dt::Floating(t) => t,
        }
    }

    /// The instant (floating times and dates read as UTC: for ordering).
    pub fn instant(self) -> NaiveDateTime {
        match self {
            Dt::Zoned(t, z) => tz::to_utc(z, t).map_or(t, |d| d.naive_utc()),
            other => other.wall(),
        }
    }

    /// The occurrence name `feed` gives this start.
    pub fn key(self) -> String {
        let k = match self {
            Dt::Date(d) => super::feed::occurrence_key(Some(d), None, None),
            Dt::Utc(_) | Dt::Zoned(..) => super::feed::occurrence_key(None, Some(self.instant()), None),
            Dt::Floating(t) => super::feed::occurrence_key(None, None, Some(t)),
        };
        k.unwrap_or_default()
    }

    /// The same kind of time at another wall-clock time.
    pub fn with_wall(self, t: NaiveDateTime) -> Dt {
        match self {
            Dt::Date(_) => Dt::Date(t.date()),
            Dt::Utc(_) => Dt::Utc(t),
            Dt::Zoned(_, z) => Dt::Zoned(t, z),
            Dt::Floating(_) => Dt::Floating(t),
        }
    }

    /// An instant (or a floating time in `zone`) on this time's clock.
    pub fn at(self, instant: DateTime<Utc>, zone: Tz) -> Dt {
        match self {
            Dt::Date(_) => Dt::Date(instant.with_timezone(&zone).date_naive()),
            Dt::Utc(_) => Dt::Utc(instant.naive_utc()),
            Dt::Zoned(_, z) => Dt::Zoned(instant.with_timezone(&z).naive_local(), z),
            Dt::Floating(_) => Dt::Floating(instant.with_timezone(&zone).naive_local()),
        }
    }

    pub fn is_date(self) -> bool {
        matches!(self, Dt::Date(_))
    }
}

/// A date-time property value with the TZID it was written with.
#[derive(Debug, Clone, PartialEq)]
pub struct DtProp {
    pub dt: Dt,
    pub tzid: Option<String>,
}

impl DtProp {
    fn read(v: &str, line: &Line, cal: &Ical) -> Option<DtProp> {
        let v = v.split('/').next()?.trim();
        let date_only = line.param("VALUE").is_some_and(|x| x.eq_ignore_ascii_case("DATE")) || (v.len() == 8 && !v.contains('T'));
        if date_only {
            return Some(DtProp { dt: Dt::Date(NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok()?), tzid: None });
        }
        let (body, utc) = match v.strip_suffix(['Z', 'z']) {
            Some(b) => (b, true),
            None => (v, false),
        };
        let t = NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M%S").or_else(|_| NaiveDateTime::parse_from_str(body, "%Y%m%dT%H%M")).ok()?;
        if utc {
            return Some(DtProp { dt: Dt::Utc(t), tzid: None });
        }
        Some(match line.param("TZID") {
            Some(id) => DtProp { dt: Dt::Zoned(t, cal.zone(&id)), tzid: Some(id) },
            None => DtProp { dt: Dt::Floating(t), tzid: None },
        })
    }

    /// The same shape (TZID, UTC, date) at another time.
    pub fn with(&self, dt: Dt) -> DtProp {
        DtProp { dt, tzid: self.tzid.clone() }
    }

    /// The value as written after the property name and its parameters.
    fn value_text(&self) -> String {
        match self.dt {
            Dt::Date(d) => d.format("%Y%m%d").to_string(),
            Dt::Utc(t) => t.format("%Y%m%dT%H%M%SZ").to_string(),
            Dt::Zoned(t, _) | Dt::Floating(t) => t.format("%Y%m%dT%H%M%S").to_string(),
        }
    }

    fn params(&self) -> String {
        match (&self.dt, &self.tzid) {
            (Dt::Date(_), _) => ";VALUE=DATE".to_string(),
            (Dt::Zoned(_, z), tzid) => format!(";TZID={}", param_value(tzid.as_deref().unwrap_or(z.name()))),
            _ => String::new(),
        }
    }

    /// `NAME[;TZID=..|;VALUE=DATE]:value`.
    pub fn line(&self, name: &str) -> String {
        format!("{name}{}:{}", self.params(), self.value_text())
    }

    /// One line listing several values of this shape (EXDATE).
    pub fn list_line(name: &str, values: &[DtProp]) -> Option<String> {
        let first = values.first()?;
        Some(format!("{name}{}:{}", first.params(), values.iter().map(DtProp::value_text).collect::<Vec<_>>().join(",")))
    }

    /// The TZID written, for a zoned time.
    pub fn zone_id(&self) -> Option<String> {
        match self.dt {
            Dt::Zoned(_, z) => Some(self.tzid.clone().unwrap_or_else(|| z.name().to_string())),
            _ => None,
        }
    }
}

/// RFC 5545 TEXT escaping.
pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c if c.is_control() && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// A parameter value, quoted when it must be.
pub fn param_value(v: &str) -> String {
    let v = v.replace(['"', '\r', '\n'], "");
    if v.contains([',', ';', ':']) || v.contains(' ') { format!("\"{v}\"") } else { v }
}

/// A content line folded at 75 octets (RFC 5545 3.1), on character boundaries.
pub fn fold(line: &str, eol: &str) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    let mut width = 0;
    for c in line.chars() {
        let len = c.len_utf8();
        if width + len > 75 {
            out.push_str(eol);
            out.push(' ');
            width = 1;
        }
        out.push(c);
        width += len;
    }
    out
}

/// `±HHMM[SS]`.
fn offset_text(secs: i32) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let a = secs.unsigned_abs();
    let (h, m, s) = (a / 3600, (a % 3600) / 60, a % 60);
    if s == 0 { format!("{sign}{h:02}{m:02}") } else { format!("{sign}{h:02}{m:02}{s:02}") }
}

/// A VTIMEZONE for `zone` covering `[from, to]` (UTC): one STANDARD or
/// DAYLIGHT block for the offset at the start and one per transition,
/// found from chrono-tz's data (searched to the second).
pub fn vtimezone(zone: Tz, tzid: &str, from: NaiveDateTime, to: NaiveDateTime) -> Vec<String> {
    let offset_at = |t: NaiveDateTime| zone.offset_from_utc_datetime(&t);
    let secs = |t: NaiveDateTime| offset_at(t).fix().local_minus_utc();
    let block = |at_utc: NaiveDateTime, before: i32| -> Vec<String> {
        let off = offset_at(at_utc);
        let after = off.fix().local_minus_utc();
        let kind = if off.dst_offset().num_seconds() != 0 { "DAYLIGHT" } else { "STANDARD" };
        let local = at_utc + Duration::seconds(before as i64);
        let mut b = vec![
            format!("BEGIN:{kind}"),
            format!("DTSTART:{}", local.format("%Y%m%dT%H%M%S")),
            format!("TZOFFSETFROM:{}", offset_text(before)),
            format!("TZOFFSETTO:{}", offset_text(after)),
        ];
        let name = off.abbreviation();
        if !name.is_empty() && !name.starts_with(['+', '-']) {
            b.push(format!("TZNAME:{name}"));
        }
        b.push(format!("END:{kind}"));
        b
    };
    let mut out = vec!["BEGIN:VTIMEZONE".to_string(), format!("TZID:{tzid}")];
    let start = from.date().and_hms_opt(0, 0, 0).unwrap_or(from);
    out.extend(block(start, secs(start)));
    let step = Duration::hours(6);
    let mut t = start;
    let mut cur = secs(t);
    let mut transitions = 0;
    while t < to && transitions < 200 {
        let next = t + step;
        let n = secs(next);
        if n != cur {
            let (mut lo, mut hi) = (t, next);
            while hi - lo > Duration::seconds(1) {
                let mid = lo + (hi - lo) / 2;
                if secs(mid) == cur { lo = mid } else { hi = mid }
            }
            out.extend(block(hi, cur));
            transitions += 1;
            cur = n;
        }
        t = next;
    }
    out.push("END:VTIMEZONE".to_string());
    out
}

/// `YYYYMMDDTHHMMSSZ` for DTSTAMP and LAST-MODIFIED.
pub fn stamp(now: DateTime<Utc>) -> String {
    now.format("%Y%m%dT%H%M%SZ").to_string()
}

/// A wall-clock time in `zone` as an instant (a skipped time an hour later).
pub fn instant_in(zone: Tz, wall: NaiveDateTime) -> Option<DateTime<Utc>> {
    tz::to_utc(zone, wall)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OBJ: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//Test//EN\r\nX-WR-CALNAME:Kept\r\n\
BEGIN:VEVENT\r\nUID:a@example.com\r\nDTSTART;TZID=Europe/Stockholm:20270301T090000\r\nDTEND;TZID=Europe/Stockholm:20270301T100000\r\n\
SUMMARY:Planning\r\nX-CUSTOM;X-P=\"a:b\":keep me\r\nATTENDEE;CN=\"Long, Name\";PARTSTAT=NEEDS-ACTION:mailto:anna@example.com\r\n\
DESCRIPTION:A long description that goes on and on so that it has to be fol\r\n ded over two lines\r\n\
BEGIN:VALARM\r\nACTION:DISPLAY\r\nSUMMARY:not the event's\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn untouched_objects_come_back_byte_for_byte() {
        let cal = Ical::parse(OBJ).unwrap();
        assert_eq!(cal.text(), OBJ);
        let lf = OBJ.replace("\r\n", "\n");
        assert_eq!(Ical::parse(&lf).unwrap().text(), OBJ, "CRLF out");
        assert!(Ical::parse("<html>").is_none());
    }

    #[test]
    fn a_changed_property_is_the_only_change() {
        let mut cal = Ical::parse(OBJ).unwrap();
        let ev = cal.events_of_mut("a@example.com").next().unwrap();
        assert_eq!(ev.value("SUMMARY"), Some("Planning"));
        assert!(ev.value("DESCRIPTION").unwrap().contains("folded over"), "unfolded");
        // An alarm's SUMMARY is not the event's.
        assert_eq!(ev.get_all("SUMMARY").len(), 1);
        ev.set("SUMMARY", &format!("SUMMARY:{}", escape_text("Planning, v2; final")));
        ev.set("LOCATION", "LOCATION:Room 1");
        let out = cal.text();
        let want = OBJ
            .replace("SUMMARY:Planning\r\n", "SUMMARY:Planning\\, v2\\; final\r\n")
            .replace("BEGIN:VALARM", "LOCATION:Room 1\r\nBEGIN:VALARM");
        assert_eq!(out, want);
    }

    #[test]
    fn parameters_and_dates() {
        let cal = Ical::parse(OBJ).unwrap();
        let ev = cal.events_of("a@example.com").next().unwrap();
        let att = ev.get("ATTENDEE").unwrap();
        assert_eq!(att.param("CN").as_deref(), Some("Long, Name"));
        assert_eq!(att.value(), "mailto:anna@example.com");
        assert_eq!(
            att.with_param("PARTSTAT", "ACCEPTED"),
            "ATTENDEE;CN=\"Long, Name\";PARTSTAT=ACCEPTED:mailto:anna@example.com"
        );
        assert_eq!(ev.get("X-CUSTOM").unwrap().value(), "keep me");
        let start = cal.dt(ev.get("DTSTART").unwrap()).unwrap();
        assert_eq!(start.dt, Dt::Zoned(NaiveDateTime::parse_from_str("20270301T090000", "%Y%m%dT%H%M%S").unwrap(), chrono_tz::Europe::Stockholm));
        assert_eq!(start.dt.key(), "T20270301T080000");
        assert_eq!(start.line("RECURRENCE-ID"), "RECURRENCE-ID;TZID=Europe/Stockholm:20270301T090000");
        assert_eq!(DtProp { dt: Dt::Date(NaiveDate::from_ymd_opt(2027, 3, 1).unwrap()), tzid: None }.line("EXDATE"), "EXDATE;VALUE=DATE:20270301");
    }

    #[test]
    fn long_lines_are_folded_on_character_boundaries() {
        let text = format!("SUMMARY:{}", "å".repeat(60));
        let f = fold(&text, "\r\n");
        assert!(f.split("\r\n").all(|l| l.len() <= 75), "{f}");
        assert_eq!(f.replace("\r\n ", ""), text);
    }

    #[test]
    fn generated_time_zones_name_their_transitions() {
        let from = NaiveDateTime::parse_from_str("20270101T000000", "%Y%m%dT%H%M%S").unwrap();
        let to = NaiveDateTime::parse_from_str("20280101T000000", "%Y%m%dT%H%M%S").unwrap();
        let vt = vtimezone(chrono_tz::Europe::Stockholm, "Europe/Stockholm", from, to).join("\n");
        // 28 March 2027 02:00 CET -> CEST; 31 October 03:00 CEST -> CET.
        assert!(vt.contains("BEGIN:DAYLIGHT\nDTSTART:20270328T020000\nTZOFFSETFROM:+0100\nTZOFFSETTO:+0200\nTZNAME:CEST\nEND:DAYLIGHT"), "{vt}");
        assert!(vt.contains("BEGIN:STANDARD\nDTSTART:20271031T030000\nTZOFFSETFROM:+0200\nTZOFFSETTO:+0100\nTZNAME:CET\nEND:STANDARD"), "{vt}");
        let tokyo = vtimezone(chrono_tz::Asia::Tokyo, "Asia/Tokyo", from, to).join("\n");
        assert_eq!(tokyo.matches("BEGIN:STANDARD").count(), 1);
        assert!(tokyo.contains("TZOFFSETTO:+0900"));
        // The generated block reads back as the zone.
        let text = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}\r\nEND:VCALENDAR\r\n", vtimezone(chrono_tz::Europe::Stockholm, "Custom zone", from, to).join("\r\n"));
        let cal = Ical::parse(&text).unwrap();
        assert!(cal.has_vtimezone("Custom zone"));
    }
}
