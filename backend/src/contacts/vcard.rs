//! vCards (RFC 6350, and 2426's 3.0) of CardDAV address books: what Rave
//! reads of them, surgical edits and new cards.
//!
//! - **Reading** ([`parse`]): the first `VCARD` of an object; its name (`FN`,
//!   else `N`), addresses (`EMAIL`, the preferred one first), phones (`TEL`),
//!   postal addresses (`ADR`, with their kinds as phones),
//!   the first `ORG` component, `NOTE`, `BDAY` (a date, with or without the
//!   year: vCard 4.0's `--MMDD`, Apple's `X-APPLE-OMIT-YEAR`), `UID` and whether it is a group
//!   (`KIND:group`, Apple's `X-ADDRESSBOOKSERVER-KIND`). Folded lines are unfolded,
//!   values unescaped. Addresses and phones have their kinds: the `TYPE`s Rave
//!   knows (`HOME`, `WORK`, `CELL`/`IPHONE`, `MAIN`, `FAX`, `PAGER`; vCard
//!   2.1's bare `;CELL` too) and their group's `X-ABLABEL` (Apple's own
//!   labels, `_$!<Mobile>!$_`, read as types, others kept as the label).
//! - **Photos** (`PHOTO`, the first one that is an image Rave shows): inline
//!   base64 (vCard 3.0's `ENCODING=b`, 2.1's `BASE64`, 4.0's `data:` URIs),
//!   JPEG, PNG, GIF or WebP by their first bytes, at most [`MAX_PHOTO_BYTES`].
//!   Photos at a URL are not fetched (the server would see when a contact is
//!   looked at).
//! - **Edits** ([`edit`]) touch only what changed: `FN` and `N` for the name,
//!   `EMAIL` and `TEL` lines (lines whose value and kind stay are kept as
//!   written, with their groups and other parameters; new ones and ones of
//!   another kind are written where the first one was, a label in a new
//!   `itemN` group; the label of a line not kept goes with it), `ADR` lines
//!   the same way, `ORG`,
//!   `NOTE`, `BDAY` (without a year: `--MMDD` in vCard 4.0, Apple's
//!   `X-APPLE-OMIT-YEAR=1604` in 3.0), and `REV`. Everything else (photos, postal
//!   addresses, birthdays, other apps' X- properties, other cards in the
//!   object) stays as the server sent it, and so do entries Rave does not
//!   read (beyond the caps, below) and a long note that was not changed.
//! - **New cards** ([`new_card`]) are vCard 3.0, which every CardDAV server
//!   accepts, with `PRODID:-//Rave//EN` and the given `UID`.
//! - Lines written are folded at 75 octets, on character boundaries, with CRLF.

use std::collections::HashSet;

pub use crate::db::contacts::{Entry, Kind, PostalAddress};

/// What Rave reads of a vCard.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Card {
    pub uid: Option<String>,
    pub fields: Fields,
    pub photo: Option<Photo>,
    /// A contact group, not a person (`KIND:group`, Apple's
    /// `X-ADDRESSBOOKSERVER-KIND:group`): no contact is made from it.
    pub is_group: bool,
}

/// Largest photo shown.
pub const MAX_PHOTO_BYTES: usize = 1024 * 1024;

/// A contact's photo, as the card holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct Photo {
    /// `image/jpeg`, `image/png`, `image/gif` or `image/webp`, from its first bytes.
    pub mime: &'static str,
    pub data: Vec<u8>,
}

impl Photo {
    /// Changes with the photo (part of its URL, so a browser may keep it).
    pub fn version(&self) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(&self.data).iter().take(8).map(|b| format!("{b:02x}")).collect()
    }

    /// An image Rave shows (by its first bytes), at most [`MAX_PHOTO_BYTES`].
    pub fn of_bytes(data: Vec<u8>) -> Option<Photo> {
        let mime = image_type(&data)?;
        (data.len() <= MAX_PHOTO_BYTES).then_some(Photo { mime, data })
    }
}

/// `card` (one made by [`new_card`]) with `photo` inline (`PHOTO;ENCODING=b`,
/// as vCard 3.0 writes it) before its `END`.
pub fn with_photo(card: &str, photo: &Photo) -> String {
    use base64::Engine;
    let kind = photo.mime.strip_prefix("image/").unwrap_or("jpeg").to_ascii_uppercase();
    let line = fold(&format!("PHOTO;ENCODING=b;TYPE={kind}:{}", base64::engine::general_purpose::STANDARD.encode(&photo.data)));
    match card.rfind("END:VCARD") {
        Some(at) => format!("{}{line}\r\n{}", &card[..at], &card[at..]),
        None => card.to_string(),
    }
}

/// An image type Rave shows, from its first bytes (never SVG).
fn image_type(data: &[u8]) -> Option<&'static str> {
    match data {
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// The photo of a `PHOTO` line, when it is inline and an image Rave shows.
fn photo_of(l: &Line) -> Option<Photo> {
    use base64::Engine;
    let value = l.value.trim();
    let encoded = if let Some(rest) = value.strip_prefix("data:").or_else(|| value.strip_prefix("DATA:")) {
        let (head, data) = rest.split_once(',')?;
        if !head.to_ascii_lowercase().ends_with(";base64") {
            return None;
        }
        data
    } else if l.params.iter().any(|p| p == "ENCODING=B" || p == "ENCODING=BASE64" || p == "BASE64") {
        value
    } else {
        return None;
    };
    let clean: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
    if clean.len() > MAX_PHOTO_BYTES / 3 * 4 + 4 {
        return None;
    }
    let engine = base64::engine::general_purpose::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new().with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    );
    let data = engine.decode(clean.as_bytes()).ok()?;
    let mime = image_type(&data)?;
    (data.len() <= MAX_PHOTO_BYTES).then_some(Photo { mime, data })
}

/// The parts of a contact Rave shows and changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields {
    pub name: String,
    /// The preferred address first.
    pub emails: Vec<Entry>,
    pub phones: Vec<Entry>,
    pub company: String,
    pub notes: String,
    /// `YYYY-MM-DD`, `--MM-DD` without the year, or empty.
    pub birthday: String,
    pub addresses: Vec<PostalAddress>,
}

/// A postal address from an `ADR` value (post-office box, extended
/// address, street, locality, region, postal code, country), each part
/// clipped.
fn postal_of(l: &Line, body: &[Line]) -> PostalAddress {
    let c = components(&l.value);
    let part = |i: usize| c.get(i).map(|s| clip(s, MAX_ADDRESS_PART_CHARS)).unwrap_or_default();
    let street = [part(0), part(1), part(2)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n");
    PostalAddress { street, city: part(3), region: part(4), postal_code: part(5), country: part(6), kind: kind_of(l, body) }.cleaned()
}

/// The `ADR` value of a postal address.
fn postal_value(a: &PostalAddress) -> String {
    [String::new(), String::new(), escape(&a.street), escape(&a.city), escape(&a.region), escape(&a.postal_code), escape(&a.country)].join(";")
}

/// A birthday as Rave keeps it (`YYYY-MM-DD`, or `--MM-DD` without the year)
/// from the forms vCards and the contact form write it in (`YYYYMMDD`,
/// `--MMDD`, a time after the date); empty when it is not a date.
pub fn normalize_birthday(v: &str) -> String {
    let v = v.trim();
    let v = v.split('T').next().unwrap_or_default();
    let digits: String = v.chars().filter(|c| *c != '-').collect();
    // Digits alone before any slicing ("1.Mär90" is 8 bytes, its 'ä' is
    // not on a char boundary).
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    let (year, rest) = if v.starts_with("--") {
        (None, digits.as_str())
    } else if digits.len() == 8 {
        (digits[..4].parse::<i32>().ok(), &digits[4..])
    } else {
        return String::new();
    };
    if rest.len() != 4 || (v.starts_with("--") && v.len() > 7) {
        return String::new();
    }
    let (month, day): (u32, u32) = (rest[..2].parse().unwrap_or(0), rest[2..].parse().unwrap_or(0));
    // Without a year, 29 February is a date (2000 was a leap year).
    if chrono::NaiveDate::from_ymd_opt(year.unwrap_or(2000), month, day).is_none() {
        return String::new();
    }
    match year {
        Some(y) if y > 0 => format!("{y:04}-{month:02}-{day:02}"),
        Some(_) => String::new(),
        None => format!("--{month:02}-{day:02}"),
    }
}

/// The `BDAY` line for a birthday (none when empty).
fn birthday_line(birthday: &str, v4: bool) -> Option<String> {
    if let Some(md) = birthday.strip_prefix("--") {
        let md = md.replace('-', "");
        return Some(if v4 { format!("BDAY:--{md}") } else { format!("BDAY;X-APPLE-OMIT-YEAR=1604:1604-{}-{}", &md[..2], &md[2..]) });
    }
    (!birthday.is_empty()).then(|| if v4 { format!("BDAY:{}", birthday.replace('-', "")) } else { format!("BDAY:{birthday}") })
}

// What Rave reads of a card ([`parse`]) is capped; what the user types is
// not ([`Fields::cleaned`]): a contact of Rave's own keeps a long note as it
// did before address books (the request body limit bounds it), and a card
// written from the form holds what was typed. A card's entries and values
// beyond the caps stay on the server as they are when the contact is
// changed in Rave ([`edit`]): a field the user did not change is not
// written. One they did change (a note read clipped, edited) is written as
// they saved it, without what was beyond the clip.

/// Most email addresses, phone numbers and postal addresses read of a card.
pub const MAX_ENTRIES: usize = 50;
/// Longest note, and name or company, read of a card (characters; clipped).
pub const MAX_NOTE_CHARS: usize = 10_000;
pub const MAX_TEXT_CHARS: usize = 500;
/// Longest email address read of a card (longer ones are not read).
pub const MAX_EMAIL_CHARS: usize = 320;
/// Longest phone number, and each part of a postal address, read of a card (clipped).
pub const MAX_PHONE_CHARS: usize = 64;
pub const MAX_ADDRESS_PART_CHARS: usize = 200;

/// A value of a card clipped to `max` characters, trimmed before and after
/// (so clipping it again changes nothing).
fn clip(v: &str, max: usize) -> String {
    crate::calendar::ics::clip_chars(v.trim(), max).trim_end().to_string()
}

/// A phone number of a card as Rave reads it.
fn card_phone(v: &str) -> String {
    clip(&phone(v), MAX_PHONE_CHARS)
}

impl Fields {
    /// Whether there is nothing to know the contact by: no name, address,
    /// phone number or company. A contact needs one of them (an address is
    /// not required: a phone number or a name is enough).
    pub fn is_blank(&self) -> bool {
        self.name.trim().is_empty() && self.company.trim().is_empty() && self.emails.iter().all(|e| e.value.trim().is_empty()) && self.phones.iter().all(|p| p.value.trim().is_empty())
    }

    /// What a card's `FN` shows: the name, else the first address, the
    /// company or the first phone number (a contact without an address).
    pub fn shown_name(&self) -> String {
        [Some(&self.name), self.emails.first().map(|e| &e.value), Some(&self.company), self.phones.first().map(|p| &p.value)]
            .into_iter()
            .flatten()
            .find(|s| !s.trim().is_empty())
            .cloned()
            .unwrap_or_default()
    }

    /// `base` with what changed from `had` to `self` (field by field): a
    /// change written on a card that was changed elsewhere meanwhile keeps
    /// the other changes there.
    pub fn changes_onto(&self, had: &Fields, base: &Fields) -> Fields {
        fn pick<T: Clone + PartialEq>(wanted: &T, had: &T, base: &T) -> T {
            if wanted != had { wanted.clone() } else { base.clone() }
        }
        Fields {
            name: pick(&self.name, &had.name, &base.name),
            emails: pick(&self.emails, &had.emails, &base.emails),
            phones: pick(&self.phones, &had.phones, &base.phones),
            company: pick(&self.company, &had.company, &base.company),
            notes: pick(&self.notes, &had.notes, &base.notes),
            birthday: pick(&self.birthday, &had.birthday, &base.birthday),
            addresses: pick(&self.addresses, &had.addresses, &base.addresses),
        }
    }

    /// Addresses that differ from one of `had`'s in case only spelled as in
    /// `had`: a case-only difference is no change to write (a contact a card
    /// took over keeps its own spelling of the card's address).
    pub fn spelled_as(mut self, had: &Fields) -> Self {
        for w in &mut self.emails {
            if let Some(h) = had.emails.iter().find(|h| h.value.eq_ignore_ascii_case(&w.value)) {
                w.value = h.value.clone();
            }
        }
        self
    }

    /// The addresses in `had`'s order (those it has, then the new ones): an
    /// address book's order (Google's primary first) stays when Rave showed
    /// them in another (a taken-over contact's own address first).
    pub fn in_order_of(mut self, had: &Fields) -> Self {
        let mut rest = std::mem::take(&mut self.emails);
        for h in &had.emails {
            if let Some(i) = rest.iter().position(|w| w.value.eq_ignore_ascii_case(&h.value)) {
                self.emails.push(rest.remove(i));
            }
        }
        self.emails.extend(rest);
        self
    }

    /// Trimmed, empty entries and repeated addresses (case-insensitive)
    /// dropped. Not capped: the caps are on what is read of a card.
    pub fn cleaned(mut self) -> Self {
        self.name = self.name.trim().to_string();
        self.company = self.company.trim().to_string();
        self.notes = self.notes.trim().to_string();
        self.birthday = normalize_birthday(&self.birthday);
        let mut seen = HashSet::new();
        self.addresses = self.addresses.into_iter().map(PostalAddress::cleaned).filter(|a| !a.is_empty() && seen.insert(a.clone())).collect();
        let tidy = |e: Entry| Entry { value: e.value.trim().to_string(), kind: e.kind.cleaned() };
        let mut seen = HashSet::new();
        self.emails = self.emails.into_iter().map(tidy).filter(|e| !e.value.is_empty() && seen.insert(e.value.to_lowercase())).collect();
        let mut seen = HashSet::new();
        self.phones = self.phones.into_iter().map(tidy).filter(|p| !p.value.is_empty() && seen.insert(p.value.clone())).collect();
        self
    }
}

/// One content line, unfolded.
#[derive(Debug, Clone)]
struct Line {
    /// As it came (unfolded), written back unchanged unless replaced.
    text: String,
    /// Upper-case group (`ITEM1` of `item1.EMAIL`), or empty.
    group: String,
    /// Upper-case property name without its group.
    name: String,
    /// Upper-case parameters (`TYPE=WORK,PREF`), raw.
    params: Vec<String>,
    value: String,
}

fn unfold(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in raw.split('\n') {
        let l = l.strip_suffix('\r').unwrap_or(l);
        if (l.starts_with(' ') || l.starts_with('\t')) && !out.is_empty() {
            out.last_mut().unwrap().push_str(&l[1..]);
        } else {
            out.push(l.to_string());
        }
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

/// Split at the first `:` outside a quoted parameter value.
fn split_line(text: &str) -> Option<(&str, &str)> {
    let mut quoted = false;
    for (i, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some((&text[..i], &text[i + 1..])),
            _ => {}
        }
    }
    None
}

fn read_line(text: &str) -> Line {
    let Some((head, value)) = split_line(text) else {
        return Line { text: text.to_string(), group: String::new(), name: String::new(), params: Vec::new(), value: String::new() };
    };
    let mut parts = head.split(';');
    let full = parts.next().unwrap_or_default();
    let (group, name) = full.rsplit_once('.').unwrap_or(("", full));
    Line {
        text: text.to_string(),
        group: group.to_ascii_uppercase(),
        name: name.to_ascii_uppercase(),
        params: parts.map(|p| p.to_ascii_uppercase()).collect(),
        value: value.to_string(),
    }
}

/// A text value unescaped (`\n`, `\,`, `\;`, `\\`).
pub fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// A text value escaped for writing.
pub fn escape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// The components of a structured value (split at unescaped `;`), unescaped.
fn components(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                cur.push('\\');
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ';' => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out.into_iter().map(|c| unescape(&c)).collect()
}

fn is_pref(l: &Line) -> bool {
    l.params.iter().any(|p| {
        let p = p.trim();
        p == "PREF" || p.starts_with("PREF=") || p.strip_prefix("TYPE=").is_some_and(|t| t.split(',').any(|t| t.trim_matches('"') == "PREF"))
    })
}

/// An address as written in a vCard (`mailto:` of vCard 4 URIs dropped).
fn address(v: &str) -> String {
    let v = unescape(v.trim());
    v.strip_prefix("mailto:").or_else(|| v.strip_prefix("MAILTO:")).unwrap_or(&v).trim().to_string()
}

/// A phone number as written (`tel:` URIs of vCard 4 read as the number).
fn phone(v: &str) -> String {
    let v = unescape(v.trim());
    v.strip_prefix("tel:").unwrap_or(&v).trim().to_string()
}

/// Apple's own labels (`_$!<Mobile>!$_`) as types; `None`: not one of them.
fn apple_label(v: &str) -> Option<&'static [&'static str]> {
    let inner = v.strip_prefix("_$!<")?.strip_suffix(">!$_")?;
    Some(match inner.to_ascii_lowercase().as_str() {
        "mobile" | "iphone" => &["cell"],
        "home" => &["home"],
        "work" => &["work"],
        "main" => &["main"],
        "homefax" => &["home", "fax"],
        "workfax" => &["work", "fax"],
        "otherfax" => &["fax"],
        "pager" => &["pager"],
        _ => &[],
    })
}

/// The kind of an `EMAIL` or `TEL` line of `body`: its types (`TYPE=a,b`,
/// repeated, or bare as in vCard 2.1) and its group's label.
fn kind_of(l: &Line, body: &[Line]) -> Kind {
    let mut types: Vec<String> = Vec::new();
    for p in &l.params {
        let list = match p.split_once('=') {
            Some(("TYPE", v)) => v,
            Some(_) => continue,
            None => p.as_str(),
        };
        for t in list.split(',') {
            match t.trim().trim_matches('"').to_ascii_lowercase().as_str() {
                "iphone" | "mobile" => types.push("cell".into()),
                t => types.push(t.to_string()),
            }
        }
    }
    let mut label = String::new();
    if let Some(x) = (!l.group.is_empty()).then(|| body.iter().find(|o| o.group == l.group && o.name == "X-ABLABEL")).flatten() {
        let v = unescape(x.value.trim());
        match apple_label(&v) {
            Some(known) => types.extend(known.iter().map(|t| t.to_string())),
            None => label = v,
        }
    }
    Kind { types, label }.cleaned()
}

/// The lines of the first VCARD: (start, end) indexes, END excluded.
fn first_card(lines: &[Line]) -> Option<(usize, usize)> {
    let start = lines.iter().position(|l| l.name == "BEGIN" && l.value.trim().eq_ignore_ascii_case("VCARD"))?;
    let end = lines[start + 1..].iter().position(|l| l.name == "END" && l.value.trim().eq_ignore_ascii_case("VCARD"))? + start + 1;
    Some((start, end))
}

fn read_card(lines: &[Line]) -> Card {
    let mut card = Card::default();
    let mut n_name = String::new();
    let mut emails: Vec<(bool, Entry)> = Vec::new();
    for l in lines {
        match l.name.as_str() {
            "FN" if card.fields.name.is_empty() => card.fields.name = clip(&unescape(l.value.trim()), MAX_TEXT_CHARS),
            "N" if n_name.is_empty() => {
                let c = components(&l.value);
                let (family, given) = (c.first().map(|s| s.trim()).unwrap_or(""), c.get(1).map(|s| s.trim()).unwrap_or(""));
                n_name = clip(&format!("{given} {family}"), MAX_TEXT_CHARS);
            }
            "EMAIL" => {
                let a = address(&l.value);
                if !a.is_empty() && a.chars().count() <= MAX_EMAIL_CHARS {
                    emails.push((is_pref(l), Entry { value: a, kind: kind_of(l, lines) }));
                }
            }
            "TEL" => {
                let p = card_phone(&l.value);
                if !p.is_empty() {
                    card.fields.phones.push(Entry { value: p, kind: kind_of(l, lines) });
                }
            }
            "ORG" if card.fields.company.is_empty() => card.fields.company = clip(&components(&l.value).into_iter().next().unwrap_or_default(), MAX_TEXT_CHARS),
            "NOTE" if card.fields.notes.is_empty() => card.fields.notes = clip(&unescape(&l.value), MAX_NOTE_CHARS),
            "PHOTO" if card.photo.is_none() => card.photo = photo_of(l),
            "ADR" => card.fields.addresses.push(postal_of(l, lines)),
            "BDAY" if card.fields.birthday.is_empty() && !l.params.iter().any(|p| p == "VALUE=TEXT") => {
                let omit_year = l.params.iter().any(|p| p.starts_with("X-APPLE-OMIT-YEAR"));
                let date = normalize_birthday(&unescape(l.value.trim()));
                card.fields.birthday = match date.get(4..) {
                    Some(md) if omit_year && !date.starts_with("--") => format!("-{md}"),
                    _ => date,
                };
            }
            "UID" if card.uid.is_none() => card.uid = Some(unescape(l.value.trim())).filter(|u| !u.is_empty()),
            "KIND" | "X-ADDRESSBOOKSERVER-KIND" if unescape(l.value.trim()).eq_ignore_ascii_case("group") => card.is_group = true,
            _ => {}
        }
    }
    let from_fn = !card.fields.name.is_empty();
    if card.fields.name.is_empty() {
        card.fields.name = n_name.clone();
    }
    // The preferred address first, the others in their order.
    emails.sort_by_key(|(pref, _)| !*pref);
    card.fields.emails = emails.into_iter().map(|(_, a)| a).collect();
    let mut f = std::mem::take(&mut card.fields).cleaned();
    // A card without a name has its address, company or phone as `FN` (as
    // Rave writes one): that is no name.
    if from_fn && n_name.is_empty() && f.name == (Fields { name: String::new(), ..f.clone() }).shown_name().trim() {
        f.name.clear();
    }
    // A card with absurdly many: the first ones ([`edit`] keeps the rest).
    f.emails.truncate(MAX_ENTRIES);
    f.phones.truncate(MAX_ENTRIES);
    f.addresses.truncate(MAX_ENTRIES);
    card.fields = f;
    card
}

/// What Rave reads of the first vCard in `raw`; `None`: there is none.
pub fn parse(raw: &str) -> Option<Card> {
    let lines: Vec<Line> = unfold(raw).iter().map(|l| read_line(l)).collect();
    let (start, end) = first_card(&lines)?;
    Some(read_card(&lines[start + 1..end]))
}

/// Whether `raw` holds a vCard (a GET's body, before it is stored).
pub fn looks_like_vcard(raw: &str) -> bool {
    parse(raw).is_some()
}

/// A content line folded at 75 octets (continuations start with a space).
fn fold(line: &str) -> String {
    if line.len() <= 75 {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + line.len() / 74 * 3);
    let mut width = 0;
    for c in line.chars() {
        let n = c.len_utf8();
        if width + n > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += n;
    }
    out
}

fn join(lines: &[String]) -> String {
    let mut out = String::new();
    for l in lines {
        out.push_str(&fold(l));
        out.push_str("\r\n");
    }
    out
}

/// `N` from a full name: the last word the family name, the rest given names.
fn n_value(name: &str) -> String {
    let name = name.trim();
    match name.rsplit_once(char::is_whitespace) {
        Some((given, family)) => format!("{};{};;;", escape(family.trim()), escape(given.trim())),
        None => format!("{};;;;", escape(name)),
    }
}

/// `REV` now, as vCard 3.0 and 4.0 both read it.
fn rev(now: chrono::DateTime<chrono::Utc>) -> String {
    format!("REV:{}", now.format("%Y%m%dT%H%M%SZ"))
}

/// A parameter list without any preference (`PREF`, `PREF=n`, `TYPE=...,pref`).
fn without_pref(text: &str) -> String {
    let Some((head, value)) = split_line(text) else { return text.to_string() };
    let mut parts = head.split(';');
    let mut out = parts.next().unwrap_or_default().to_string();
    for p in parts {
        let upper = p.to_ascii_uppercase();
        if upper == "PREF" || upper.starts_with("PREF=") {
            continue;
        }
        if p.len() >= 5 && p.is_char_boundary(5) && p[..5].eq_ignore_ascii_case("TYPE=") {
            let kept: Vec<&str> = p[5..].split(',').filter(|t| !t.trim_matches('"').eq_ignore_ascii_case("pref")).collect();
            if kept.is_empty() {
                continue;
            }
            out.push(';');
            out.push_str(&p[..5]);
            out.push_str(&kept.join(","));
            continue;
        }
        out.push(';');
        out.push_str(p);
    }
    format!("{out}:{value}")
}

/// The first `itemN` group number not taken in `body`.
fn free_item(body: &[Line]) -> usize {
    body.iter().filter_map(|l| l.group.strip_prefix("ITEM")?.parse::<usize>().ok()).max().unwrap_or(0) + 1
}

/// The lines of a new `EMAIL` or `TEL` entry: its types as `TYPE` (vCard
/// 3.0 upper-case, addresses `INTERNET` too), a label in group `itemN`
/// (`next` moves on).
fn entry_lines(prop: &str, e: &Entry, v4: bool, next: &mut usize) -> Vec<String> {
    let mut types: Vec<String> = e.kind.types.iter().map(|t| if v4 { t.clone() } else { t.to_ascii_uppercase() }).collect();
    let mut head = prop.to_string();
    match (prop, v4) {
        ("TEL", true) => head.push_str(";VALUE=TEXT"),
        ("EMAIL", false) => types.insert(0, "INTERNET".into()),
        _ => {}
    }
    if !types.is_empty() {
        head.push_str(";TYPE=");
        head.push_str(&types.join(","));
    }
    let line = format!("{head}:{}", escape(&e.value));
    if e.kind.label.is_empty() {
        return vec![line];
    }
    let group = format!("item{next}");
    *next += 1;
    vec![format!("{group}.{line}"), format!("{group}.X-ABLABEL:{}", escape(&e.kind.label))]
}

/// The `prop` lines (`EMAIL`, `TEL`) of `body` changed from `shown` to
/// `want`: a line whose value and kind stay is kept as written (`keep` may
/// change it), the others are written new; labels of lines not kept are
/// removed. Lines not `shown` stay ([`set_lines`]).
fn set_entries(body: &mut Vec<Line>, prop: &str, (shown, want): (&[Entry], &[Entry]), v4: bool, value_of: fn(&str) -> String, keep: &dyn Fn(&Line) -> String) {
    let same = |a: &Entry, b: &Entry| a.kind == b.kind && if prop == "EMAIL" { a.value.eq_ignore_ascii_case(&b.value) } else { a.value == b.value };
    let read = |l: &Line, body: &[Line]| Entry { value: value_of(&l.value), kind: kind_of(l, body) };
    set_lines(body, prop, (shown, want), &read, &same, &|e, next| entry_lines(prop, e, v4, next), keep);
}

/// The lines of a new `ADR`: its kind as `TYPE`, a label in group `itemN`.
fn postal_lines(a: &PostalAddress, v4: bool, next: &mut usize) -> Vec<String> {
    let types: Vec<String> = a.kind.types.iter().map(|t| if v4 { t.clone() } else { t.to_ascii_uppercase() }).collect();
    let head = if types.is_empty() { "ADR".to_string() } else { format!("ADR;TYPE={}", types.join(",")) };
    let line = format!("{head}:{}", postal_value(a));
    if a.kind.label.is_empty() {
        return vec![line];
    }
    let group = format!("item{next}");
    *next += 1;
    vec![format!("{group}.{line}"), format!("{group}.X-ABLABEL:{}", escape(&a.kind.label))]
}

/// The `prop` lines of `body` changed from `shown` (what Rave read of them)
/// to `want`: a line read (`read`) the same (`same`) as a wanted one is kept
/// as written (`keep` may change it), with its label; the others are written
/// new (`write`); labels of lines not kept are removed. Lines Rave did not
/// show (beyond [`MAX_ENTRIES`], an address too long to read, an empty one)
/// are not the user's to remove: they stay as written, after the others.
#[allow(clippy::type_complexity)]
fn set_lines<T>(
    body: &mut Vec<Line>,
    prop: &str,
    (shown, want): (&[T], &[T]),
    read: &dyn Fn(&Line, &[Line]) -> T,
    same: &dyn Fn(&T, &T) -> bool,
    write: &dyn Fn(&T, &mut usize) -> Vec<String>,
    keep: &dyn Fn(&Line) -> String,
) {
    let old: Vec<(Line, T)> = body.iter().filter(|l| l.name == prop).map(|l| (l.clone(), read(l, body))).collect();
    let label_of = |group: &str| body.iter().find(|l| !group.is_empty() && l.group == group && l.name == "X-ABLABEL").map(|l| l.text.clone());
    let mut next = free_item(body);
    let mut kept = HashSet::new();
    let mut new = Vec::new();
    for e in want {
        match old.iter().enumerate().find(|(i, (_, o))| !kept.contains(i) && same(o, e)) {
            Some((i, (l, _))) => {
                kept.insert(i);
                new.push(keep(l));
                new.extend(label_of(&l.group));
            }
            None => new.extend(write(e, &mut next)),
        }
    }
    for (i, (l, o)) in old.iter().enumerate() {
        if !kept.contains(&i) && !shown.iter().any(|s| same(s, o)) {
            new.push(keep(l));
            new.extend(label_of(&l.group));
        }
    }
    // Labels move with their lines (kept) or go with them.
    let groups: HashSet<String> = old.iter().map(|(l, _)| l.group.clone()).filter(|g| !g.is_empty()).collect();
    body.retain(|l| !(l.name == "X-ABLABEL" && groups.contains(&l.group)));
    replace_all(body, prop, new);
}

/// Replace every line named `name` by `new` (in order, at the first one's
/// place; appended before `END` when there was none).
fn replace_all(body: &mut Vec<Line>, name: &str, new: Vec<String>) {
    let first = body.iter().position(|l| l.name == name);
    body.retain(|l| l.name != name);
    let at = first.unwrap_or(body.len()).min(body.len());
    for (i, text) in new.into_iter().enumerate() {
        body.insert(at + i, read_line(&text));
    }
}

/// `raw` with the first vCard changed to `want` (only what differs from what
/// it holds); `None` when nothing changes.
pub fn edit(raw: &str, want: &Fields, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let want = want.clone().cleaned();
    let lines: Vec<Line> = unfold(raw).iter().map(|l| read_line(l)).collect();
    let (start, end) = first_card(&lines)?;
    let mut body: Vec<Line> = lines[start + 1..end].to_vec();
    let have = read_card(&body).fields;
    if have == want {
        return None;
    }
    let v4 = body.iter().any(|l| l.name == "VERSION" && l.value.trim() == "4.0");

    if have.name != want.name {
        replace_all(&mut body, "FN", vec![format!("FN:{}", escape(&want.shown_name()))]);
        if !want.name.is_empty() || body.iter().any(|l| l.name == "N") {
            replace_all(&mut body, "N", vec![format!("N:{}", n_value(&want.name))]);
        }
    }
    if have.emails != want.emails {
        // Kept lines lose their preference when there are several, so the
        // first one is the first read.
        let several = body.iter().filter(|l| l.name == "EMAIL").count() > 1 || want.emails.len() > 1;
        set_entries(&mut body, "EMAIL", (&have.emails, &want.emails), v4, address, &|l| if several { without_pref(&l.text) } else { l.text.clone() });
    }
    if have.phones != want.phones {
        set_entries(&mut body, "TEL", (&have.phones, &want.phones), v4, card_phone, &|l| l.text.clone());
    }
    if have.company != want.company {
        let new = if want.company.is_empty() { vec![] } else { vec![format!("ORG:{}", escape(&want.company))] };
        replace_all(&mut body, "ORG", new);
    }
    if have.notes != want.notes {
        let new = if want.notes.is_empty() { vec![] } else { vec![format!("NOTE:{}", escape(&want.notes))] };
        replace_all(&mut body, "NOTE", new);
    }
    if have.addresses != want.addresses {
        set_lines(&mut body, "ADR", (&have.addresses, &want.addresses), &postal_of, &|a, b| a == b, &|a, next| postal_lines(a, v4, next), &|l| l.text.clone());
    }
    if have.birthday != want.birthday {
        replace_all(&mut body, "BDAY", birthday_line(&want.birthday, v4).into_iter().collect());
    }
    replace_all(&mut body, "REV", vec![rev(now)]);

    let mut out: Vec<String> = lines[..=start].iter().map(|l| l.text.clone()).collect();
    out.extend(body.into_iter().map(|l| l.text));
    out.extend(lines[end..].iter().map(|l| l.text.clone()));
    Some(join(&out))
}

/// A new vCard 3.0 with `uid` and `fields`.
pub fn new_card(uid: &str, fields: &Fields, now: chrono::DateTime<chrono::Utc>) -> String {
    let f = fields.clone().cleaned();
    let shown = f.shown_name();
    let mut lines = vec![
        "BEGIN:VCARD".to_string(),
        "VERSION:3.0".to_string(),
        "PRODID:-//Rave//EN".to_string(),
        format!("UID:{}", escape(uid)),
        format!("FN:{}", escape(&shown)),
        format!("N:{}", n_value(&f.name)),
    ];
    let mut next = 1;
    for e in &f.emails {
        lines.extend(entry_lines("EMAIL", e, false, &mut next));
    }
    for p in &f.phones {
        lines.extend(entry_lines("TEL", p, false, &mut next));
    }
    if !f.company.is_empty() {
        lines.push(format!("ORG:{}", escape(&f.company)));
    }
    if !f.notes.is_empty() {
        lines.push(format!("NOTE:{}", escape(&f.notes)));
    }
    for a in &f.addresses {
        lines.extend(postal_lines(a, false, &mut next));
    }
    lines.extend(birthday_line(&f.birthday, false));
    lines.push(rev(now));
    lines.push("END:VCARD".to_string());
    join(&lines)
}

/// Properties Rave reads or writes itself, or that make a card the card it
/// is (its sync ids, a group's members): a merge does not carry them from
/// one card to another.
const READ_PROPS: &[&str] = &[
    "BEGIN", "END", "VERSION", "PRODID", "REV", "UID", "FN", "N", "EMAIL", "TEL", "ORG", "NOTE", "BDAY", "ADR", "PHOTO", "KIND", "X-ADDRESSBOOKSERVER-KIND",
    "X-ADDRESSBOOKSERVER-MEMBER", "LABEL", "X-ABLABEL", "X-ABSHOWAS", "X-ABUID", "CLIENTPIDMAP", "MEMBER",
];

/// Properties a card has once at most: carried only to a card without one.
const SINGLE_PROPS: &[&str] = &[
    "GENDER", "ANNIVERSARY", "SORT-STRING", "X-PHONETIC-FIRST-NAME", "X-PHONETIC-MIDDLE-NAME", "X-PHONETIC-LAST-NAME", "X-PHONETIC-ORG", "X-MAIDENNAME",
];

/// A line's text without its group (`URL:…` of `item1.URL:…`).
fn ungrouped(l: &Line) -> &str {
    if l.group.is_empty() { &l.text } else { &l.text[l.group.len() + 1..] }
}

/// A line's text without `PID` parameters (they name the card's own sync
/// ids, meaningless on another card).
fn without_pid(text: &str) -> String {
    let Some((head, value)) = split_line(text) else { return text.to_string() };
    let kept: Vec<&str> = head.split(';').filter(|p| !p.to_ascii_uppercase().starts_with("PID=")).collect();
    format!("{}:{value}", kept.join(";"))
}

/// The body of the first vCard in `raw`: all its lines, and where it starts and ends.
fn card_lines(raw: &str) -> Option<(Vec<Line>, usize, usize)> {
    let lines: Vec<Line> = unfold(raw).iter().map(|l| read_line(l)).collect();
    let (start, end) = first_card(&lines)?;
    Some((lines, start, end))
}

/// A card's body in items: each line without a group, each group with all
/// its lines (their indexes in `body`).
fn items_of(body: &[Line]) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut groups: Vec<&str> = Vec::new();
    for (i, l) in body.iter().enumerate() {
        if l.name.is_empty() {
            continue;
        }
        if l.group.is_empty() {
            out.push(vec![i]);
        } else if !groups.contains(&l.group.as_str()) {
            groups.push(&l.group);
            out.push((0..body.len()).filter(|j| body[*j].group == l.group).collect());
        }
    }
    out
}

/// An item's main property (not its label).
fn main_prop<'a>(lines: &[&'a Line]) -> &'a str {
    lines.iter().find(|l| l.name != "X-ABLABEL").map(|l| l.name.as_str()).unwrap_or("")
}

/// What Rave does not read of `raw`'s first vCard (a URL, a nickname, an
/// IM handle, categories, a related person, a job title...), one item per
/// property: its line, or the lines of its group (`item1.URL` and its
/// `item1.X-ABLabel`), without `PID` parameters. A group with something
/// Rave reads (an address's label) is not one of them.
pub fn unread_lines(raw: &str) -> Vec<Vec<String>> {
    let Some((lines, start, end)) = card_lines(raw) else { return Vec::new() };
    let body = &lines[start + 1..end];
    items_of(body)
        .into_iter()
        .filter_map(|item| {
            let members: Vec<&Line> = item.iter().map(|i| &body[*i]).collect();
            let read = members.iter().any(|m| m.name != "X-ABLABEL" && READ_PROPS.contains(&m.name.as_str()));
            (!read && !main_prop(&members).is_empty()).then(|| members.iter().map(|m| without_pid(&m.text)).collect())
        })
        .collect()
}

/// An item as compared: its lines without their group or `PID` parameters
/// (a server or a phone renumbers groups and sync ids when it saves).
fn item_key(lines: &[&Line]) -> Vec<String> {
    let mut k: Vec<String> = lines.iter().map(|l| read_line(&without_pid(ungrouped(l)))).map(|l| format!("{};{}:{}", l.name, l.params.join(";"), l.value)).collect();
    k.sort();
    k
}

fn key_of(item: &[String]) -> Vec<String> {
    let lines: Vec<Line> = item.iter().map(|t| read_line(t)).collect();
    item_key(&lines.iter().collect::<Vec<_>>())
}

/// The `items` (another card's [`unread_lines`]) that `raw` lacks: those
/// it has (by content) are left out, and a property a card has once at
/// most when `raw` has it already.
pub fn lacking_lines(raw: &str, items: &[Vec<String>]) -> Vec<Vec<String>> {
    let Some((lines, start, end)) = card_lines(raw) else { return Vec::new() };
    let body = &lines[start + 1..end];
    let mut have: Vec<Vec<String>> = items_of(body).iter().map(|i| item_key(&i.iter().map(|n| &body[*n]).collect::<Vec<_>>())).collect();
    let mut out = Vec::new();
    for item in items {
        let parsed: Vec<Line> = item.iter().map(|t| read_line(t)).collect();
        let main = main_prop(&parsed.iter().collect::<Vec<_>>()).to_string();
        let key = key_of(item);
        if key.is_empty() || have.contains(&key) || (SINGLE_PROPS.contains(&main.as_str()) && body.iter().any(|l| l.name == main)) {
            continue;
        }
        have.push(key);
        out.push(item.clone());
    }
    out
}

/// `raw` with the `items` it lacks ([`lacking_lines`]) added, each group
/// under a free `itemN`; `None` when it has them all.
pub fn with_lines(raw: &str, items: &[Vec<String>]) -> Option<String> {
    let add = lacking_lines(raw, items);
    if add.is_empty() {
        return None;
    }
    let (lines, start, end) = card_lines(raw)?;
    let mut next = free_item(&lines[start + 1..end]);
    let mut added = Vec::new();
    for item in &add {
        let parsed: Vec<Line> = item.iter().map(|t| read_line(t)).collect();
        if parsed.iter().any(|l| !l.group.is_empty()) {
            added.extend(parsed.iter().map(|l| format!("item{next}.{}", ungrouped(l))));
            next += 1;
        } else {
            added.extend(item.iter().cloned());
        }
    }
    let mut out: Vec<String> = lines[..end].iter().map(|l| l.text.clone()).collect();
    out.extend(added);
    out.extend(lines[end..].iter().map(|l| l.text.clone()));
    Some(join(&out))
}

/// `raw` without the `items` ([`with_lines`] added them), matched by
/// content whatever their group is called now: a group goes only when all
/// of it matches one. `None` when it has none of them.
pub fn without_lines(raw: &str, items: &[Vec<String>]) -> Option<String> {
    let (all, start, end) = card_lines(raw)?;
    let body = &all[start + 1..end];
    let mut units: Vec<(Vec<String>, Vec<usize>)> = items_of(body).into_iter().map(|i| (item_key(&i.iter().map(|n| &body[*n]).collect::<Vec<_>>()), i)).collect();
    let mut gone: Vec<usize> = Vec::new();
    for item in items {
        let key = key_of(item);
        if let Some(n) = units.iter().position(|(k, _)| *k == key) {
            gone.extend(units.remove(n).1.into_iter().map(|i| i + start + 1));
        }
    }
    if gone.is_empty() {
        return None;
    }
    let out: Vec<String> = (0..all.len()).filter(|n| !gone.contains(n)).map(|n| all[n].text.clone()).collect();
    Some(join(&out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::contacts::values;

    fn now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2027-03-01T12:00:00Z").unwrap().with_timezone(&chrono::Utc)
    }

    const APPLE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Apple Inc.//iOS 17//EN\r\nN:Andersson;Anna;;;\r\nFN:Anna Andersson\r\n\
ORG:Example AB;Sales;\r\nitem1.EMAIL;type=INTERNET;type=HOME:anna@home.example\r\nitem1.X-ABLABEL:_$!<Home>!$_\r\n\
EMAIL;type=INTERNET;type=WORK;type=pref:anna@work.example\r\nTEL;type=CELL;type=VOICE;type=pref:+46 70 123 45 67\r\n\
ADR;type=HOME:;;Storgatan 1;Stockholm;;111 22;Sweden\r\nNOTE:Met at the fair\\, 2026\\nCall in March\r\nPHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEx\r\n \
 8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDQ\r\nUID:ABC-123\r\nEND:VCARD\r\n";

    #[test]
    fn reads_name_addresses_preferred_first_phones_company_and_notes() {
        let c = parse(APPLE).unwrap();
        assert_eq!(c.uid.as_deref(), Some("ABC-123"));
        assert_eq!(c.fields.name, "Anna Andersson");
        assert_eq!(c.fields.emails, [Entry::new("anna@work.example", &["work"]), Entry::new("anna@home.example", &["home"])]);
        assert_eq!(c.fields.phones, [Entry::new("+46 70 123 45 67", &["cell"])]);
        assert_eq!(c.fields.company, "Example AB");
        assert_eq!(c.fields.notes, "Met at the fair, 2026\nCall in March");
    }

    #[test]
    fn reads_vcard4_uris_and_n_without_fn() {
        let raw = "BEGIN:VCARD\nVERSION:4.0\nN:Berg;Bo;;;\nEMAIL;PREF=1:mailto:bo@example.com\nTEL;VALUE=uri:tel:+1-555-0100\nEND:VCARD\n";
        let c = parse(raw).unwrap();
        assert_eq!(c.fields.name, "Bo Berg");
        assert_eq!(values(&c.fields.emails), ["bo@example.com"]);
        assert_eq!(values(&c.fields.phones), ["+1-555-0100"]);
        assert!(parse("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n").is_none());
    }

    #[test]
    fn an_edit_changes_only_what_changed() {
        let mut want = parse(APPLE).unwrap().fields;
        assert_eq!(edit(APPLE, &want, now()), None, "nothing changed, nothing written");
        want.phones.push("+46 8 123 456".into());
        let out = edit(APPLE, &want, now()).unwrap();
        // Untouched lines as they were: photo (refolded), address, grouped labels, UID.
        for kept in ["ADR;type=HOME:;;Storgatan 1;Stockholm;;111 22;Sweden", "item1.X-ABLABEL:_$!<Home>!$_", "UID:ABC-123", "ORG:Example AB;Sales;", "FN:Anna Andersson"] {
            assert!(out.contains(kept), "{kept} kept in {out}");
        }
        assert_eq!(values(&parse(&out).unwrap().fields.phones), ["+46 70 123 45 67", "+46 8 123 456"]);
        assert!(out.contains("TEL;type=CELL;type=VOICE;type=pref:+46 70 123 45 67\r\nTEL:+46 8 123 456\r\n"));
        assert!(out.contains("REV:20270301T120000Z"));
        let photo: String = out.split("\r\n").skip_while(|l| !l.starts_with("PHOTO")).take_while(|l| !l.starts_with("UID")).map(|l| l.trim_start()).collect();
        assert!(photo.ends_with("8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2wBDAQkJCQwLDBgNDQ"));
        assert!(out.lines().all(|l| l.len() <= 76));
    }

    #[test]
    fn a_new_first_address_loses_the_old_preference_and_keeps_its_group() {
        let mut want = parse(APPLE).unwrap().fields;
        want.emails = vec![Entry::new("anna@home.example", &["home"]), "anna@new.example".into()];
        want.name = "Anna Berg".into();
        want.company = String::new();
        want.notes = "Moved".into();
        let out = edit(APPLE, &want, now()).unwrap();
        let back = parse(&out).unwrap().fields;
        assert_eq!(back, want.clone().cleaned());
        assert!(out.contains("item1.EMAIL;type=INTERNET;type=HOME:anna@home.example\r\nitem1.X-ABLABEL:_$!<Home>!$_\r\nEMAIL;TYPE=INTERNET:anna@new.example"));
        assert!(!out.contains("anna@work.example"));
        assert!(out.contains("N:Berg;Anna;;;") && out.contains("FN:Anna Berg") && !out.contains("ORG:"));
    }

    #[test]
    fn new_cards_read_back() {
        let f = Fields { name: "Cecilia Dahl".into(), emails: vec!["c@example.com".into(), "C@example.com".into()], phones: vec!["123".into()], company: "Acme; Inc".into(), notes: "a, b".into(), ..Default::default() };
        let raw = new_card("u-1", &f, now());
        assert!(raw.starts_with("BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Rave//EN\r\nUID:u-1\r\n"));
        let c = parse(&raw).unwrap();
        assert_eq!(c.uid.as_deref(), Some("u-1"));
        assert_eq!(values(&c.fields.emails), ["c@example.com"]);
        assert_eq!(c.fields.company, "Acme; Inc");
        assert_eq!(c.fields.notes, "a, b");
        assert!(raw.contains("N:Dahl;Cecilia;;;"));
    }

    #[test]
    fn cards_without_an_address_are_read_and_written_and_groups_are_known() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:p\r\nFN:The Plumber\r\nTEL;TYPE=WORK:+46 8 555\r\nEND:VCARD\r\n";
        let c = parse(raw).unwrap();
        assert!(c.fields.emails.is_empty() && !c.fields.is_blank() && !c.is_group);
        assert_eq!(values(&c.fields.phones), ["+46 8 555"]);
        // FN falls back to the company, then the first phone.
        let f = Fields { phones: vec!["+46 8 555".into()], ..Default::default() };
        let out = new_card("u", &f, now());
        assert!(out.contains("FN:+46 8 555\r\n") && !out.contains("EMAIL"), "{out}");
        assert_eq!(parse(&out).unwrap().fields.phones, f.phones);
        assert_eq!(parse(&out).unwrap().fields.name, "", "the phone in FN is no name");
        let f = Fields { company: "Rör AB".into(), phones: vec!["1".into()], ..Default::default() };
        assert!(new_card("u", &f, now()).contains("FN:Rör AB\r\n"));
        assert_eq!(parse(&new_card("u", &f, now())).unwrap().fields, f.clone().cleaned(), "read back the same, without a name");
        let f = Fields { emails: vec!["x@example.com".into()], ..Default::default() };
        assert_eq!(parse(&new_card("u", &f, now())).unwrap().fields.name, "");
        // A card's own FN that is not the fallback, or one with a name in N, stays.
        let named = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:AB;Rör;;;\r\nFN:Rör AB\r\nORG:Rör AB\r\nEND:VCARD\r\n";
        assert_eq!(parse(named).unwrap().fields.name, "Rör AB");
        // Its name cleared in an edit: FN shows the phone.
        let mut want = parse(raw).unwrap().fields;
        want.name = String::new();
        assert!(edit(raw, &want, now()).unwrap().contains("FN:+46 8 555\r\n"));
        assert!(Fields { notes: "only a note".into(), ..Default::default() }.is_blank());
        for group in ["X-ADDRESSBOOKSERVER-KIND:group", "KIND:group"] {
            let g = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Family\r\n{group}\r\nEND:VCARD\r\n");
            assert!(parse(&g).unwrap().is_group, "{group}");
        }
    }

    #[test]
    fn kinds_from_types_bare_parameters_and_labels() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:K\r\nEMAIL;TYPE=INTERNET,WORK:k@work.example\r\n\
TEL;TYPE=IPHONE;TYPE=VOICE:1\r\nTEL;CELL;HOME:2\r\nitem1.TEL:3\r\nitem1.X-ABLABEL:_$!<WorkFAX>!$_\r\n\
item2.TEL;TYPE=VOICE:4\r\nitem2.X-ABLABEL:Grandma\r\nTEL;TYPE=\"pager,text\":5\r\nitem3.TEL:6\r\nitem3.X-ABLABEL:_$!<Other>!$_\r\nEND:VCARD\r\n";
        let f = parse(raw).unwrap().fields;
        assert_eq!(f.emails, [Entry::new("k@work.example", &["work"])]);
        let kinds: Vec<(&str, Vec<&str>, &str)> =
            f.phones.iter().map(|p| (p.value.as_str(), p.kind.types.iter().map(String::as_str).collect(), p.kind.label.as_str())).collect();
        assert_eq!(
            kinds,
            [("1", vec!["cell"], ""), ("2", vec!["home", "cell"], ""), ("3", vec!["work", "fax"], ""), ("4", vec![], "Grandma"), ("5", vec!["pager"], ""), ("6", vec![], "")]
        );
    }

    #[test]
    fn another_kind_rewrites_the_line_and_its_label_goes() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:K\r\nEMAIL:k@example.com\r\nitem1.TEL;TYPE=VOICE:1\r\nitem1.X-ABLABEL:Grandma\r\n\
item2.TEL:2\r\nitem2.X-ABLABEL:_$!<Mobile>!$_\r\nEND:VCARD\r\n";
        let mut want = parse(raw).unwrap().fields;
        want.phones[0].kind = Kind::of(&["home"]);
        want.phones.push(Entry { value: "3".into(), kind: Kind { types: vec![], label: "Boat".into() } });
        let out = edit(raw, &want, now()).unwrap();
        assert!(out.contains("TEL;TYPE=HOME:1\r\nitem2.TEL:2\r\nitem2.X-ABLABEL:_$!<Mobile>!$_\r\nitem3.TEL:3\r\nitem3.X-ABLABEL:Boat\r\n"), "{out}");
        assert!(!out.contains("Grandma"));
        assert_eq!(parse(&out).unwrap().fields, want.cleaned());

        // vCard 4: lower-case types, addresses without INTERNET.
        let v4 = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:K\r\nEMAIL:k@example.com\r\nEND:VCARD\r\n";
        let mut want = parse(v4).unwrap().fields;
        want.emails[0].kind = Kind::of(&["work"]);
        want.phones = vec![Entry::new("+1 555", &["work", "fax"])];
        let out = edit(v4, &want, now()).unwrap();
        assert!(out.contains("EMAIL;TYPE=work:k@example.com\r\nTEL;VALUE=TEXT;TYPE=work,fax:+1 555\r\n"), "{out}");
    }

    #[test]
    fn new_cards_have_kinds_and_labels() {
        let f = Fields {
            name: "K".into(),
            emails: vec![Entry::new("k@example.com", &["home"])],
            phones: vec![Entry::new("1", &["cell"]), Entry { value: "2".into(), kind: Kind { types: vec!["pager".into()], label: "Night".into() } }],
            ..Default::default()
        };
        let raw = new_card("u", &f, now());
        assert!(raw.contains("EMAIL;TYPE=INTERNET,HOME:k@example.com\r\nTEL;TYPE=CELL:1\r\nitem1.TEL;TYPE=PAGER:2\r\nitem1.X-ABLABEL:Night\r\n"), "{raw}");
        assert_eq!(parse(&raw).unwrap().fields, f.cleaned());
    }

    #[test]
    fn entries_read_from_plain_strings_and_objects() {
        let e: Vec<Entry> = serde_json::from_str(r#"["1", {"value":"2","types":["CELL","voice","cell"]}, {"value":"3","label":" Boat "}]"#).unwrap();
        assert_eq!(e, [Entry::new("1", &[]), Entry::new("2", &["cell"]), Entry { value: "3".into(), kind: Kind { types: vec![], label: "Boat".into() } }]);
        assert_eq!(serde_json::to_string(&e[1]).unwrap(), r#"{"value":"2","types":["cell"]}"#);
    }

    #[test]
    fn photos_inline_in_each_version_and_none_at_a_url_or_not_an_image() {
        use base64::Engine;
        let png = [&[0x89u8, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], &[0u8; 40][..]].concat();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let (head, tail) = b64.split_at(20);
        let v3 = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:P\r\nPHOTO;ENCODING=b;TYPE=PNG:{head}\r\n {tail}\r\nEND:VCARD\r\n");
        let p = parse(&v3).unwrap().photo.unwrap();
        assert_eq!((p.mime, p.data.as_slice()), ("image/png", png.as_slice()));
        assert_eq!(p.version().len(), 16);
        let v4 = format!("BEGIN:VCARD\r\nVERSION:4.0\r\nFN:P\r\nPHOTO:data:image/png;base64,{}\r\nEND:VCARD\r\n", b64.trim_end_matches('='));
        assert_eq!(parse(&v4).unwrap().photo, Some(p.clone()));
        let v21 = format!("BEGIN:VCARD\r\nVERSION:2.1\r\nFN:P\r\nPHOTO;PNG;BASE64:{b64}\r\nEND:VCARD\r\n");
        assert_eq!(parse(&v21).unwrap().photo, Some(p));
        for none in [
            "PHOTO;VALUE=uri:https://example.com/p.jpg".to_string(),
            format!("PHOTO;ENCODING=b;TYPE=SVG:{}", base64::engine::general_purpose::STANDARD.encode("<svg onload=alert(1)>")),
            "PHOTO;ENCODING=b:not base64!".to_string(),
        ] {
            let raw = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:P\r\n{none}\r\nEND:VCARD\r\n");
            assert_eq!(parse(&raw).unwrap().photo, None, "{none}");
        }
        // The test card's photo is a JPEG.
        assert_eq!(parse(APPLE).unwrap().photo.map(|p| p.mime), Some("image/jpeg"));
    }

    #[test]
    fn absurd_cards_are_read_capped_and_left_as_they_are_where_unchanged() {
        let mails: String = (0..60).map(|i| format!("EMAIL:u{i}@example.com\r\n")).collect();
        let note = "n".repeat(20_000);
        let raw = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Many\r\n{mails}NOTE:{note}\r\nEND:VCARD\r\n");
        let f = parse(&raw).unwrap().fields;
        assert_eq!((f.emails.len(), f.notes.chars().count()), (MAX_ENTRIES, MAX_NOTE_CHARS));
        // Only the name changed: the long note and every address stay on the card.
        let mut want = f.clone();
        want.name = "Fewer".into();
        let out = edit(&raw, &want, now()).unwrap();
        let unfolded = out.replace("\r\n ", "");
        assert!(unfolded.contains(&format!("NOTE:{note}\r\n")) && out.contains("EMAIL:u59@example.com") && out.contains("FN:Fewer"));
    }

    #[test]
    fn entries_beyond_the_caps_stay_when_a_shown_one_is_removed() {
        let mails: String = (0..60).map(|i| format!("EMAIL:u{i}@example.com\r\n")).collect();
        let tels: String = (0..60).map(|i| format!("item{i}.TEL:{i}\r\nitem{i}.X-ABLABEL:L{i}\r\n")).collect();
        let adrs: String = (0..60).map(|i| format!("ADR:;;Gatan {i};Ort;;;\r\n")).collect();
        let raw = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Many\r\n{mails}{tels}{adrs}END:VCARD\r\n");
        let f = parse(&raw).unwrap().fields;
        assert_eq!((f.emails.len(), f.phones.len(), f.addresses.len()), (MAX_ENTRIES, MAX_ENTRIES, MAX_ENTRIES));
        let mut want = f.clone();
        want.emails.remove(3);
        want.phones.remove(3);
        want.addresses.remove(3);
        let out = edit(&raw, &want, now()).unwrap();
        let count = |p: &str| out.lines().filter(|l| l.contains(p)).count();
        assert_eq!((count("EMAIL:"), count(".TEL:"), count("ADR:"), count("X-ABLABEL")), (59, 59, 59, 59), "{out}");
        assert!(!out.contains("u3@example.com") && !out.contains("item3.") && !out.contains("Gatan 3;"));
        assert!(out.contains("EMAIL:u59@example.com\r\n") && out.contains("item59.TEL:59\r\nitem59.X-ABLABEL:L59\r\n") && out.contains("ADR:;;Gatan 59;Ort;;;\r\n"));
        // What is read stays the first ones.
        assert_eq!(parse(&out).unwrap().fields.emails[3].value, "u4@example.com");
    }

    #[test]
    fn a_note_clipped_at_whitespace_reads_the_same_each_time() {
        let note = format!("{} {}", "n".repeat(MAX_NOTE_CHARS - 1), "m".repeat(500));
        let raw = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Long\r\nEMAIL:l@example.com\r\nNOTE:{note}\r\nEND:VCARD\r\n");
        let f = parse(&raw).unwrap().fields;
        assert_eq!(f.notes.chars().count(), MAX_NOTE_CHARS - 1);
        assert_eq!(f.clone().cleaned(), f, "cleaning again changes nothing");
        assert_eq!(edit(&raw, &f, now()), None);
        let mut want = f;
        want.name = "Longer".into();
        let out = edit(&raw, &want, now()).unwrap().replace("\r\n ", "");
        assert!(out.contains(&format!("NOTE:{note}\r\n")), "the whole note stays");
    }

    #[test]
    fn what_the_user_types_is_not_capped() {
        let f = Fields { notes: "n".repeat(MAX_NOTE_CHARS + 10), phones: (0..60).map(|i| Entry::from(i.to_string().as_str())).collect(), ..Default::default() };
        let c = f.cleaned();
        assert_eq!((c.notes.chars().count(), c.phones.len()), (MAX_NOTE_CHARS + 10, 60));
    }

    #[test]
    fn long_values_of_cards_are_clipped_or_not_read_and_stay_as_written() {
        let long_mail = format!("{}@example.com", "a".repeat(MAX_EMAIL_CHARS));
        let long_tel = "1".repeat(100);
        let long_street = "s".repeat(300);
        let raw = format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:L\r\nEMAIL:{long_mail}\r\nEMAIL:ok@example.com\r\nTEL:{long_tel}\r\nADR:;;{long_street};Ort;;;\r\nitem1.TEL:2\r\nitem1.X-ABLABEL:{}\r\nEND:VCARD\r\n",
            "x".repeat(100)
        );
        let f = parse(&raw).unwrap().fields;
        assert_eq!(values(&f.emails), ["ok@example.com"], "too long to be an address");
        assert_eq!(f.phones[0].value.len(), MAX_PHONE_CHARS);
        assert_eq!(f.phones[1].kind.label.chars().count(), 60);
        assert_eq!(f.addresses[0].street.len(), MAX_ADDRESS_PART_CHARS);
        // Something else changed in each list: the long ones stay as written.
        let mut want = f.clone();
        want.emails.push("new@example.com".into());
        want.phones.push("3".into());
        want.addresses.push(PostalAddress { city: "Lund".into(), ..Default::default() });
        let out = edit(&raw, &want, now()).unwrap().replace("\r\n ", "");
        for kept in [format!("EMAIL:{long_mail}\r\n"), format!("TEL:{long_tel}\r\n"), format!("ADR:;;{long_street};Ort;;;\r\n"), "new@example.com".into(), "TEL:3\r\n".into()] {
            assert!(out.contains(&kept), "{kept} in {out}");
        }
        assert_eq!(parse(&out).unwrap().fields, want.cleaned());
    }

    #[test]
    fn birthdays_with_and_without_the_year() {
        for (raw, want) in [
            ("1985-04-12", "1985-04-12"),
            ("19850412", "1985-04-12"),
            ("1985-04-12T00:00:00Z", "1985-04-12"),
            ("--0412", "--04-12"),
            ("--04-12", "--04-12"),
            ("--0229", "--02-29"),
            ("1985-02-30", ""),
            ("April", ""),
            ("", ""),
            // Not digits: nothing (8 bytes with a multibyte char once panicked).
            ("1.Mär90", ""),
            ("--Mä12", ""),
            ("1.2.1990", ""),
            ("１９８５０４１２", ""),
        ] {
            assert_eq!(normalize_birthday(raw), want, "{raw}");
        }
        let card = |v: &str, bday: &str| format!("BEGIN:VCARD\r\nVERSION:{v}\r\nFN:B\r\n{bday}\r\nEND:VCARD\r\n");
        assert_eq!(parse(&card("3.0", "BDAY;X-APPLE-OMIT-YEAR=1604:1604-04-12")).unwrap().fields.birthday, "--04-12");
        assert_eq!(parse(&card("3.0", "BDAY;VALUE=date:1985-04-12")).unwrap().fields.birthday, "1985-04-12");
        assert_eq!(parse(&card("4.0", "BDAY:--0412")).unwrap().fields.birthday, "--04-12");
        assert_eq!(parse(&card("4.0", "BDAY;VALUE=text:circa 1800")).unwrap().fields.birthday, "");
        assert_eq!(parse(&card("3.0", "BDAY:1.Mär90")).unwrap().fields.birthday, "");

        // Written as each version reads it; removed when cleared.
        let v3 = card("3.0", "BDAY:1985-04-12");
        let mut want = parse(&v3).unwrap().fields;
        want.birthday = "--04-12".into();
        let out = edit(&v3, &want, now()).unwrap();
        assert!(out.contains("BDAY;X-APPLE-OMIT-YEAR=1604:1604-04-12\r\n") && !out.contains("1985"), "{out}");
        assert_eq!(parse(&out).unwrap().fields.birthday, "--04-12");
        let v4 = card("4.0", "NOTE:x");
        let mut want = parse(&v4).unwrap().fields;
        want.birthday = "1985-04-12".into();
        assert!(edit(&v4, &want, now()).unwrap().contains("BDAY:19850412\r\n"));
        want.birthday = "--04-12".into();
        assert!(edit(&v4, &want, now()).unwrap().contains("BDAY:--0412\r\n"));
        let mut want = parse(&v3).unwrap().fields;
        want.birthday = String::new();
        assert!(!edit(&v3, &want, now()).unwrap().contains("BDAY"));
        let f = Fields { name: "B".into(), birthday: "2001-12-24".into(), ..Default::default() };
        assert!(new_card("u", &f, now()).contains("BDAY:2001-12-24\r\n"));
    }

    #[test]
    fn postal_addresses_with_kinds_kept_and_written() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:A\r\nitem1.ADR;type=HOME:;Apt 2;Storgatan 1\\nBack door;Stockholm;;111 22;Sweden\r\n\
item1.X-ABADR:se\r\nADR;TYPE=WORK:PO Box 7;;Kungsgatan 3;Uppsala;Uppland;753 21;\r\nEND:VCARD\r\n";
        let f = parse(raw).unwrap().fields;
        assert_eq!(
            f.addresses,
            [
                PostalAddress {
                    street: "Apt 2\nStorgatan 1\nBack door".into(),
                    city: "Stockholm".into(),
                    postal_code: "111 22".into(),
                    country: "Sweden".into(),
                    kind: Kind::of(&["home"]),
                    ..Default::default()
                },
                PostalAddress {
                    street: "PO Box 7\nKungsgatan 3".into(),
                    city: "Uppsala".into(),
                    region: "Uppland".into(),
                    postal_code: "753 21".into(),
                    kind: Kind::of(&["work"]),
                    ..Default::default()
                },
            ]
        );
        // The home address kept as written; the work one changed and rewritten.
        let mut want = f.clone();
        want.addresses[1].city = "Gävle".into();
        want.addresses.push(PostalAddress { street: "Ny väg 5; uppg. B".into(), city: "Lund".into(), ..Default::default() });
        let out = edit(raw, &want, now()).unwrap();
        assert!(out.contains("item1.ADR;type=HOME:;Apt 2;Storgatan 1\\nBack door;Stockholm;;111 22;Sweden\r\n"), "{out}");
        assert!(out.contains("ADR;TYPE=WORK:;;PO Box 7\\nKungsgatan 3;Gävle;Uppland;753 21;\r\nADR:;;Ny väg 5\\; uppg. B;Lund;;;\r\n"), "{out}");
        assert_eq!(parse(&out).unwrap().fields.addresses, want.clone().cleaned().addresses);
        assert!(new_card("u", &want, now()).contains("ADR;TYPE=HOME:;;Apt 2\\nStorgatan 1\\nBack door;Stockholm;;111 22;Sweden\r\n"));
    }

    #[test]
    fn what_rave_does_not_read_is_carried_in_groups_and_taken_out_again() {
        let from = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Alice Example\r\nEMAIL:alice@example.com\r\nNICKNAME;PID=1.1:Ali\r\nitem1.URL:https://alice.example\r\n\
item1.X-ABLabel:_$!<HomePage>!$_\r\nitem2.ADR:;;Storgatan 1;Stockholm;;;\r\nitem2.X-ABLabel:Summer\r\nCATEGORIES:Friends\r\nGENDER:F\r\n\
CLIENTPIDMAP:1;urn:uuid:3df403f4-5924-4bb7-b077-3c711d9eb34b\r\nX-SOCIALPROFILE;TYPE=mastodon:https://social.example/@alice\r\nEND:VCARD\r\n";
        let items = unread_lines(from);
        assert_eq!(
            items,
            vec![
                vec!["NICKNAME:Ali".to_string()],
                vec!["item1.URL:https://alice.example".to_string(), "item1.X-ABLabel:_$!<HomePage>!$_".to_string()],
                vec!["CATEGORIES:Friends".to_string()],
                vec!["GENDER:F".to_string()],
                vec!["X-SOCIALPROFILE;TYPE=mastodon:https://social.example/@alice".to_string()],
            ],
            "an address's group is Rave's; sync ids are the card's own"
        );
        // The card that stays has a group of its own, the categories and a gender already.
        let into = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Alice Example\r\nitem1.TEL:+46 70 111 11 11\r\nitem1.X-ABLabel:Boat\r\nitem2.URL:https://blog.example\r\n\
item2.X-ABLabel:_$!<HomePage>!$_\r\nCATEGORIES:Friends\r\nGENDER:M\r\nEND:VCARD\r\n";
        let planned = lacking_lines(into, &items);
        assert_eq!(planned.len(), 3, "{planned:?}");
        let merged = with_lines(into, &planned).unwrap();
        assert!(merged.contains("item3.URL:https://alice.example\r\nitem3.X-ABLabel:_$!<HomePage>!$_"), "{merged}");
        assert_eq!(merged.matches("GENDER").count(), 1);
        assert_eq!(parse(&merged).unwrap().fields, parse(into).unwrap().fields, "what Rave reads is as it was");
        assert!(with_lines(&merged, &planned).is_none(), "nothing twice");
        assert_eq!(without_lines(&merged, &planned).unwrap(), into);
        assert!(without_lines(into, &planned).is_none());
        // A phone saved it with its groups renumbered: the carried group is
        // found by what it holds, and the card's own homepage stays labelled.
        let renumbered = merged.replace("item3.", "item9.").replace("item2.", "item3.");
        let back = without_lines(&renumbered, &planned).unwrap();
        assert!(back.contains("item3.URL:https://blog.example\r\nitem3.X-ABLabel:_$!<HomePage>!$_"), "{back}");
        assert!(!back.contains("alice.example") && !back.contains("NICKNAME") && !back.contains("social.example"), "{back}");
    }
}
