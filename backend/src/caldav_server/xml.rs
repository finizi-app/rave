//! The XML of CalDAV requests (REPORT, PROPPATCH with values, MKCALENDAR,
//! extended MKCOL), read with the WebDAV server's `roxmltree` rules (no
//! DTDs, bodies capped before parsing, namespaces matched by URI), and the
//! names of the properties served.

use chrono::NaiveDateTime;

use crate::webdav::xml::{self as wx, Name, Propfind, MAX_PROPS};

pub const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
pub const CS: &str = "http://calendarserver.org/ns/";
pub const APPLE: &str = "http://apple.com/ns/ical/";

/// The start of a multistatus answer with the CalDAV namespaces bound.
pub const MULTISTATUS_OPEN: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\" xmlns:CS=\"http://calendarserver.org/ns/\" xmlns:A=\"http://apple.com/ns/ical/\">";

pub fn name(ns: &str, local: &str) -> Name {
    Name { ns: ns.into(), local: local.into() }
}

fn el_is(n: &roxmltree::Node, ns: &str, local: &str) -> bool {
    n.is_element() && n.tag_name().name() == local && n.tag_name().namespace() == Some(ns)
}

fn children<'a, 'i>(n: roxmltree::Node<'a, 'i>) -> impl Iterator<Item = roxmltree::Node<'a, 'i>> {
    n.children().filter(|c| c.is_element())
}

/// The properties a REPORT asks for (`prop`, `allprop`, `propname`; none: the ETag).
fn props_of(root: roxmltree::Node) -> Result<Propfind, BadXml> {
    for c in children(root) {
        if wx::is(&c, "allprop") {
            return Ok(Propfind::All(Vec::new()));
        }
        if wx::is(&c, "propname") {
            return Ok(Propfind::Names);
        }
        if wx::is(&c, "prop") {
            let list: Vec<Name> = children(c).map(wx::name_of).collect();
            if list.len() > MAX_PROPS {
                return Err(BadXml::Invalid);
            }
            return Ok(Propfind::Props(list));
        }
    }
    Ok(Propfind::Props(vec![Name::dav("getetag")]))
}

/// Why a request body is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadXml {
    /// Not what the method takes (400).
    Invalid,
    /// A calendar-query filter Rave does not evaluate (403 `CALDAV:supported-filter`).
    UnsupportedFilter,
}

/// A `text-match` on the UID (what clients look an event up by).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UidMatch {
    pub text: String,
    pub negate: bool,
    /// `i;ascii-casemap` (the default) rather than `i;octet`.
    pub caseless: bool,
}

impl UidMatch {
    pub fn matches(&self, uid: &str) -> bool {
        let hit = if self.caseless { uid.to_lowercase().contains(&self.text.to_lowercase()) } else { uid.contains(&self.text) };
        hit != self.negate
    }
}

/// A calendar-query filter as far as Rave evaluates it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filter {
    /// Matches no resource (a VTODO or VJOURNAL filter, or VEVENT is-not-defined).
    pub nothing: bool,
    /// VEVENTs with an occurrence in `[start, end)` (UTC; open ends).
    pub range: Option<(Option<NaiveDateTime>, Option<NaiveDateTime>)>,
    pub uid: Option<UidMatch>,
}

/// A REPORT body.
#[derive(Debug, Clone, PartialEq)]
pub enum Report {
    Multiget { props: Propfind, hrefs: Vec<String> },
    Query { props: Propfind, filter: Filter },
    Sync { props: Propfind, token: String, limit: Option<usize> },
    /// `free-busy-query` (RFC 4791 §7.10): busy time in `[start, end)` (UTC; open ends).
    FreeBusy { start: Option<NaiveDateTime>, end: Option<NaiveDateTime> },
    /// Another report (expand-property...): 403 `DAV:supported-report`.
    Other,
}

/// Most hrefs in one calendar-multiget.
pub const MAX_HREFS: usize = 1000;

/// `20261201T000000Z` as a UTC time.
fn utc_time(v: &str) -> Option<NaiveDateTime> {
    let v = v.trim().strip_suffix(['Z', 'z'])?;
    NaiveDateTime::parse_from_str(v, "%Y%m%dT%H%M%S").ok()
}

fn time_range(n: roxmltree::Node) -> Result<(Option<NaiveDateTime>, Option<NaiveDateTime>), BadXml> {
    let read = |a: &str| match n.attribute(a) {
        None => Ok(None),
        Some(v) => utc_time(v).map(Some).ok_or(BadXml::Invalid),
    };
    let (start, end) = (read("start")?, read("end")?);
    if start.is_none() && end.is_none() {
        return Err(BadXml::Invalid);
    }
    Ok((start, end))
}

/// The VEVENT level of a filter: time-range, is-not-defined, a UID prop-filter.
fn event_filter(n: roxmltree::Node, out: &mut Filter) -> Result<(), BadXml> {
    for c in children(n) {
        if el_is(&c, CALDAV, "time-range") {
            out.range = Some(time_range(c)?);
        } else if el_is(&c, CALDAV, "is-not-defined") {
            out.nothing = true;
        } else if el_is(&c, CALDAV, "prop-filter") && c.attribute("name").is_some_and(|p| p.eq_ignore_ascii_case("UID")) {
            let tm = children(c).find(|t| el_is(t, CALDAV, "text-match")).ok_or(BadXml::UnsupportedFilter)?;
            if children(c).any(|t| !el_is(&t, CALDAV, "text-match")) {
                return Err(BadXml::UnsupportedFilter);
            }
            let caseless = match tm.attribute("collation").unwrap_or("i;ascii-casemap") {
                "i;ascii-casemap" => true,
                "i;octet" => false,
                _ => return Err(BadXml::UnsupportedFilter),
            };
            let negate = tm.attribute("negate-condition").is_some_and(|v| v == "yes");
            out.uid = Some(UidMatch { text: tm.text().unwrap_or_default().to_string(), negate, caseless });
        } else {
            return Err(BadXml::UnsupportedFilter);
        }
    }
    Ok(())
}

fn filter(n: roxmltree::Node) -> Result<Filter, BadXml> {
    let mut out = Filter::default();
    let top = children(n).find(|c| el_is(c, CALDAV, "comp-filter")).ok_or(BadXml::Invalid)?;
    if !top.attribute("name").is_some_and(|v| v.eq_ignore_ascii_case("VCALENDAR")) {
        out.nothing = true;
        return Ok(out);
    }
    for c in children(top) {
        if el_is(&c, CALDAV, "comp-filter") {
            match c.attribute("name").map(str::to_ascii_uppercase).as_deref() {
                Some("VEVENT") => event_filter(c, &mut out)?,
                _ => out.nothing = true,
            }
        } else if el_is(&c, CALDAV, "is-not-defined") {
            out.nothing = true;
        } else {
            return Err(BadXml::UnsupportedFilter);
        }
    }
    Ok(out)
}

/// A REPORT body.
pub fn report(body: &[u8]) -> Result<Report, BadXml> {
    let doc = wx::parse(body).map_err(|_| BadXml::Invalid)?;
    let root = doc.root_element();
    if el_is(&root, CALDAV, "calendar-multiget") {
        let hrefs: Vec<String> = children(root).filter(|c| wx::is(c, "href")).map(|c| c.text().unwrap_or_default().trim().to_string()).collect();
        if hrefs.len() > MAX_HREFS {
            return Err(BadXml::Invalid);
        }
        return Ok(Report::Multiget { props: props_of(root)?, hrefs });
    }
    if el_is(&root, CALDAV, "calendar-query") {
        let f = children(root).find(|c| el_is(c, CALDAV, "filter")).ok_or(BadXml::Invalid)?;
        return Ok(Report::Query { props: props_of(root)?, filter: filter(f)? });
    }
    if el_is(&root, CALDAV, "free-busy-query") {
        let range = children(root).find(|c| el_is(c, CALDAV, "time-range")).ok_or(BadXml::Invalid)?;
        let (start, end) = time_range(range)?;
        return Ok(Report::FreeBusy { start, end });
    }
    if wx::is(&root, "sync-collection") {
        let token = children(root).find(|c| wx::is(c, "sync-token")).and_then(|c| c.text()).unwrap_or_default().trim().to_string();
        let limit = children(root)
            .find(|c| wx::is(c, "limit"))
            .and_then(|l| children(l).find(|c| wx::is(c, "nresults")))
            .map(|n| n.text().unwrap_or_default().trim().parse::<usize>().map_err(|_| BadXml::Invalid))
            .transpose()?;
        if let Some(level) = children(root).find(|c| wx::is(c, "sync-level"))
            && level.text().unwrap_or_default().trim() != "1"
        {
            return Err(BadXml::Invalid);
        }
        return Ok(Report::Sync { props: props_of(root)?, token, limit });
    }
    Ok(Report::Other)
}

/// One property a PROPPATCH (or MKCALENDAR) sets (`Some` value: its text)
/// or removes (`None`), in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetProp {
    pub name: Name,
    pub value: Option<String>,
    /// For `resourcetype`: whether it names a calendar.
    pub calendar: bool,
}

fn set_props(root: roxmltree::Node, out: &mut Vec<SetProp>) {
    for op in children(root).filter(|c| wx::is(c, "set") || wx::is(c, "remove")) {
        let set = wx::is(&op, "set");
        for prop in children(op).filter(|c| wx::is(c, "prop")) {
            for p in children(prop) {
                let calendar = children(p).any(|r| el_is(&r, CALDAV, "calendar"));
                out.push(SetProp { name: wx::name_of(p), value: set.then(|| p.text().unwrap_or_default().trim().to_string()), calendar });
            }
        }
    }
}

/// A PROPPATCH body.
pub fn proppatch(body: &[u8]) -> Result<Vec<SetProp>, BadXml> {
    let doc = wx::parse(body).map_err(|_| BadXml::Invalid)?;
    let root = doc.root_element();
    if !wx::is(&root, "propertyupdate") {
        return Err(BadXml::Invalid);
    }
    let mut out = Vec::new();
    set_props(root, &mut out);
    if out.len() > MAX_PROPS {
        return Err(BadXml::Invalid);
    }
    Ok(out)
}

/// A MKCALENDAR or extended MKCOL body (empty: nothing set), and whether
/// it asks for a calendar (MKCOL: `resourcetype` with `C:calendar`).
pub fn mkcalendar(body: &[u8]) -> Result<(Vec<SetProp>, bool), BadXml> {
    if wx::blank(body) {
        return Ok((Vec::new(), false));
    }
    let doc = wx::parse(body).map_err(|_| BadXml::Invalid)?;
    let root = doc.root_element();
    if !(el_is(&root, CALDAV, "mkcalendar") || wx::is(&root, "mkcol")) {
        return Err(BadXml::Invalid);
    }
    let mut out = Vec::new();
    set_props(root, &mut out);
    if out.len() > MAX_PROPS {
        return Err(BadXml::Invalid);
    }
    let calendar = out.iter().any(|p| p.name == Name::dav("resourcetype") && p.calendar);
    Ok((out, calendar))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_are_read() {
        let r = report(br#"<?xml version="1.0"?><C:calendar-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/><C:calendar-data/></D:prop><D:href>/dav/calendars/a/b/x.ics</D:href><D:href>/dav/calendars/a/b/y.ics</D:href></C:calendar-multiget>"#).unwrap();
        match r {
            Report::Multiget { props: Propfind::Props(p), hrefs } => {
                assert_eq!(p, vec![Name::dav("getetag"), name(CALDAV, "calendar-data")]);
                assert_eq!(hrefs.len(), 2);
            }
            other => panic!("{other:?}"),
        }
        let q = report(br#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="20261201T000000Z" end="20270101T000000Z"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#).unwrap();
        let Report::Query { filter, .. } = q else { panic!() };
        assert!(!filter.nothing);
        assert_eq!(filter.range.unwrap().0.unwrap().to_string(), "2026-12-01 00:00:00");
        let todo = report(br#"<c:calendar-query xmlns:c="urn:ietf:params:xml:ns:caldav"><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VTODO"/></c:comp-filter></c:filter></c:calendar-query>"#).unwrap();
        assert!(matches!(todo, Report::Query { filter: Filter { nothing: true, .. }, .. }));
        let uid = report(br#"<c:calendar-query xmlns:c="urn:ietf:params:xml:ns:caldav"><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:prop-filter name="UID"><c:text-match collation="i;octet">abc</c:text-match></c:prop-filter></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#).unwrap();
        let Report::Query { filter, .. } = uid else { panic!() };
        assert!(filter.uid.as_ref().unwrap().matches("xabcx") && !filter.uid.unwrap().matches("ABC"));
        let other = report(br#"<c:calendar-query xmlns:c="urn:ietf:params:xml:ns:caldav"><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:prop-filter name="SUMMARY"><c:text-match>x</c:text-match></c:prop-filter></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>"#);
        assert_eq!(other, Err(BadXml::UnsupportedFilter));
        let s = report(br#"<d:sync-collection xmlns:d="DAV:"><d:sync-token>https://rave/sync/x/5</d:sync-token><d:sync-level>1</d:sync-level><d:limit><d:nresults>10</d:nresults></d:limit><d:prop><d:getetag/></d:prop></d:sync-collection>"#).unwrap();
        assert_eq!(s, Report::Sync { props: Propfind::Props(vec![Name::dav("getetag")]), token: "https://rave/sync/x/5".into(), limit: Some(10) });
        assert_eq!(report(br#"<c:free-busy-query xmlns:c="urn:ietf:params:xml:ns:caldav"/>"#), Err(BadXml::Invalid));
        let fb = report(br#"<c:free-busy-query xmlns:c="urn:ietf:params:xml:ns:caldav"><c:time-range start="20261201T000000Z" end="20261202T000000Z"/></c:free-busy-query>"#).unwrap();
        let Report::FreeBusy { start, end } = fb else { panic!() };
        assert_eq!((start.unwrap().to_string(), end.unwrap().to_string()), ("2026-12-01 00:00:00".to_string(), "2026-12-02 00:00:00".to_string()));
        assert_eq!(report(br#"<d:expand-property xmlns:d="DAV:"/>"#), Ok(Report::Other));
        assert_eq!(report(b"<!DOCTYPE x [<!ENTITY a \"b\">]><x>&a;</x>"), Err(BadXml::Invalid));
        let many = format!(r#"<C:calendar-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">{}</C:calendar-multiget>"#, "<D:href>/x</D:href>".repeat(MAX_HREFS + 1));
        assert_eq!(report(many.as_bytes()), Err(BadXml::Invalid));
    }

    #[test]
    fn proppatch_and_mkcalendar_bodies() {
        let p = proppatch(br#"<D:propertyupdate xmlns:D="DAV:" xmlns:A="http://apple.com/ns/ical/"><D:set><D:prop><D:displayname>Work</D:displayname><A:calendar-color>#FF0000FF</A:calendar-color></D:prop></D:set><D:remove><D:prop><A:calendar-order/></D:prop></D:remove></D:propertyupdate>"#).unwrap();
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].value.as_deref(), Some("Work"));
        assert_eq!(p[1].name, name(APPLE, "calendar-color"));
        assert_eq!(p[2].value, None);
        let (props, cal) = mkcalendar(br#"<D:mkcol xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:set><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Trips</D:displayname></D:prop></D:set></D:mkcol>"#).unwrap();
        assert!(cal);
        assert_eq!(props[1].value.as_deref(), Some("Trips"));
        assert_eq!(mkcalendar(b"").unwrap(), (vec![], false));
        assert!(mkcalendar(b"<x/>").is_err());
    }
}
