//! Card order on a board: fractional index keys (docs/design/task-boards.md
//! §4.5), a port of rocicorp's `fractional-indexing` (base 62, CC0).
//!
//! A key sorts byte-wise; there is always a key between two others, so a
//! move writes one key, not the whole column. Keys are printable ASCII of at
//! most [`MAX_KEY_LEN`] characters (the rule of `m.space.child` `order`,
//! which a shared board's cards follow). Keys grow when cards keep landing in
//! the same gap: past the cap, [`place`] respaces the few cards around the
//! gap, and only when that cannot work the whole column.

/// The digits, in byte order.
const DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// Longest key kept.
pub const MAX_KEY_LEN: usize = 50;
/// Cards respaced on either side of a gap whose key would be too long.
const RESPACE_EACH_SIDE: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyError;

fn digit(c: u8) -> Option<usize> {
    DIGITS.iter().position(|&d| d == c)
}

/// The integer part's length from its head: `a`..`z` 2..27, `A`..`Z` 27..2.
fn integer_len(head: u8) -> Result<usize, KeyError> {
    match head {
        b'a'..=b'z' => Ok((head - b'a') as usize + 2),
        b'A'..=b'Z' => Ok((b'Z' - head) as usize + 2),
        _ => Err(KeyError),
    }
}

fn integer_part(key: &str) -> Result<&str, KeyError> {
    let n = integer_len(*key.as_bytes().first().ok_or(KeyError)?)?;
    key.get(..n).ok_or(KeyError)
}

const SMALLEST_INTEGER: &str = "A00000000000000000000000000";

/// A key this module can generate around: base-62 digits, a whole integer
/// part, no trailing zero.
pub fn is_valid(key: &str) -> bool {
    if key.is_empty() || key.len() > MAX_KEY_LEN || !key.bytes().all(|b| digit(b).is_some()) || key == SMALLEST_INTEGER {
        return false;
    }
    match integer_part(key) {
        Ok(i) => !key[i.len()..].ends_with('0'),
        Err(_) => false,
    }
}

/// A key a board sorts by: printable ASCII, 1 to [`MAX_KEY_LEN`]
/// characters (also keys from other clients that this module would not
/// write). Others sort after every such key.
pub fn sorts(key: &str) -> bool {
    !key.is_empty() && key.len() <= MAX_KEY_LEN && key.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

/// A fraction strictly between `a` and `b` (digits after the point; `b`
/// none: 1).
fn midpoint(a: &str, b: Option<&str>) -> Result<String, KeyError> {
    if b.is_some_and(|b| a >= b) || a.ends_with('0') || b.is_some_and(|b| b.ends_with('0')) {
        return Err(KeyError);
    }
    let ab = a.as_bytes();
    if let Some(b) = b {
        // The common prefix (a padded with zeros) stays.
        let bb = b.as_bytes();
        let mut n = 0;
        while n < bb.len() && ab.get(n).copied().unwrap_or(b'0') == bb[n] {
            n += 1;
        }
        if n > 0 {
            return Ok(format!("{}{}", &b[..n], midpoint(a.get(n..).unwrap_or(""), Some(&b[n..]))?));
        }
    }
    let da = match ab.first() {
        Some(&c) => digit(c).ok_or(KeyError)?,
        None => 0,
    };
    let db = match b {
        Some(b) => digit(*b.as_bytes().first().ok_or(KeyError)?).ok_or(KeyError)?,
        None => DIGITS.len(),
    };
    if db > da + 1 {
        return Ok((DIGITS[(da + db).div_ceil(2)] as char).to_string());
    }
    if let Some(b) = b
        && b.len() > 1
    {
        return Ok(b[..1].to_string());
    }
    Ok(format!("{}{}", DIGITS[da] as char, midpoint(a.get(1..).unwrap_or(""), None)?))
}

fn check_integer(x: &str) -> Result<(), KeyError> {
    if x.len() == integer_len(*x.as_bytes().first().ok_or(KeyError)?)? { Ok(()) } else { Err(KeyError) }
}

fn join(head: u8, digs: &[u8]) -> String {
    let mut s = String::with_capacity(digs.len() + 1);
    s.push(head as char);
    s.extend(digs.iter().map(|&d| d as char));
    s
}

/// The next integer; `None` past the largest.
fn increment_integer(x: &str) -> Result<Option<String>, KeyError> {
    check_integer(x)?;
    let head = x.as_bytes()[0];
    let mut digs = x.as_bytes()[1..].to_vec();
    let mut carry = true;
    for d in digs.iter_mut().rev() {
        let n = digit(*d).ok_or(KeyError)? + 1;
        if n == DIGITS.len() {
            *d = b'0';
        } else {
            *d = DIGITS[n];
            carry = false;
            break;
        }
    }
    if !carry {
        return Ok(Some(join(head, &digs)));
    }
    match head {
        b'Z' => Ok(Some("a0".to_string())),
        b'z' => Ok(None),
        _ => {
            let h = head + 1;
            if h > b'a' {
                digs.push(b'0');
            } else {
                digs.pop();
            }
            Ok(Some(join(h, &digs)))
        }
    }
}

/// The previous integer; `None` below the smallest.
fn decrement_integer(x: &str) -> Result<Option<String>, KeyError> {
    check_integer(x)?;
    let head = x.as_bytes()[0];
    let mut digs = x.as_bytes()[1..].to_vec();
    let mut borrow = true;
    for d in digs.iter_mut().rev() {
        let n = digit(*d).ok_or(KeyError)?;
        if n == 0 {
            *d = DIGITS[DIGITS.len() - 1];
        } else {
            *d = DIGITS[n - 1];
            borrow = false;
            break;
        }
    }
    if !borrow {
        return Ok(Some(join(head, &digs)));
    }
    match head {
        b'a' => Ok(Some(format!("Z{}", DIGITS[DIGITS.len() - 1] as char))),
        b'A' => Ok(None),
        _ => {
            let h = head - 1;
            if h < b'Z' {
                digs.push(DIGITS[DIGITS.len() - 1]);
            } else {
                digs.pop();
            }
            Ok(Some(join(h, &digs)))
        }
    }
}

/// A key after `a` and before `b` (none: no bound on that side). Both must
/// be [`is_valid`] and `a < b`.
pub fn key_between(a: Option<&str>, b: Option<&str>) -> Result<String, KeyError> {
    if [a, b].into_iter().flatten().any(|k| !is_valid(k)) {
        return Err(KeyError);
    }
    match (a, b) {
        (Some(a), Some(b)) if a >= b => Err(KeyError),
        (None, None) => Ok("a0".to_string()),
        (None, Some(b)) => {
            let ib = integer_part(b)?;
            let fb = &b[ib.len()..];
            if ib == SMALLEST_INTEGER {
                return Ok(format!("{ib}{}", midpoint("", Some(fb))?));
            }
            if ib < b {
                return Ok(ib.to_string());
            }
            decrement_integer(ib)?.ok_or(KeyError)
        }
        (Some(a), None) => {
            let ia = integer_part(a)?;
            let fa = &a[ia.len()..];
            match increment_integer(ia)? {
                Some(i) => Ok(i),
                None => Ok(format!("{ia}{}", midpoint(fa, None)?)),
            }
        }
        (Some(a), Some(b)) => {
            let (ia, ib) = (integer_part(a)?, integer_part(b)?);
            let (fa, fb) = (&a[ia.len()..], &b[ib.len()..]);
            if ia == ib {
                return Ok(format!("{ia}{}", midpoint(fa, Some(fb))?));
            }
            let i = increment_integer(ia)?.ok_or(KeyError)?;
            if i.as_str() < b { Ok(i) } else { Ok(format!("{ia}{}", midpoint(fa, None)?)) }
        }
    }
}

/// `n` keys in order between `a` and `b`, spread so that they stay short.
pub fn keys_between(a: Option<&str>, b: Option<&str>, n: usize) -> Result<Vec<String>, KeyError> {
    match n {
        0 => Ok(Vec::new()),
        1 => Ok(vec![key_between(a, b)?]),
        _ => match (a, b) {
            (_, None) => {
                let mut out = Vec::with_capacity(n);
                let mut c = key_between(a, None)?;
                out.push(c.clone());
                for _ in 1..n {
                    c = key_between(Some(&c), None)?;
                    out.push(c.clone());
                }
                Ok(out)
            }
            (None, Some(_)) => {
                let mut out = Vec::with_capacity(n);
                let mut c = key_between(None, b)?;
                out.push(c.clone());
                for _ in 1..n {
                    c = key_between(None, Some(&c))?;
                    out.push(c.clone());
                }
                out.reverse();
                Ok(out)
            }
            (Some(_), Some(_)) => {
                let mid = n / 2;
                let c = key_between(a, b)?;
                let mut out = keys_between(a, Some(&c), mid)?;
                out.push(c.clone());
                out.extend(keys_between(Some(&c), b, n - mid - 1)?);
                Ok(out)
            }
        },
    }
}

fn short(keys: Result<Vec<String>, KeyError>) -> Option<Vec<String>> {
    keys.ok().filter(|ks| ks.iter().all(|k| k.len() <= MAX_KEY_LEN))
}

/// The keys to write to put the card `moved` at `index` in a column (the
/// column's cards in board order, `moved` left out; `(card id, key)`).
/// Returns `(card id, new key)` pairs: the moved card's, and the cards
/// respaced or given a first key on the way. Cards without a key that
/// [`sorts`] are at the end of a column, in the list's own order: putting a
/// card among them gives a key to those above it first.
pub fn place(column: &[(String, String)], index: usize, moved: &str) -> Vec<(String, String)> {
    let index = index.min(column.len());
    // Keyed cards come first (the board sorts them so).
    let keyed = column.iter().take_while(|(_, k)| sorts(k)).count();
    let pair = |ids: Vec<&str>, keys: Vec<String>| ids.into_iter().map(str::to_string).zip(keys).collect::<Vec<_>>();
    if index > keyed {
        // Into the unkeyed tail: the unkeyed cards above get keys, in order.
        let mut ids: Vec<&str> = column[keyed..index].iter().map(|(id, _)| id.as_str()).collect();
        ids.push(moved);
        let lo = keyed.checked_sub(1).map(|i| column[i].1.as_str());
        if let Some(keys) = short(keys_between(lo, None, ids.len())) {
            return pair(ids, keys);
        }
        return respace_all(column, index, moved);
    }
    let lo = index.checked_sub(1).map(|i| column[i].1.as_str());
    let hi = (index < keyed).then(|| column[index].1.as_str());
    if let Ok(k) = key_between(lo, hi)
        && k.len() <= MAX_KEY_LEN
    {
        return vec![(moved.to_string(), k)];
    }
    // Respace the cards around the gap, between the keys just outside them.
    let start = index.saturating_sub(RESPACE_EACH_SIDE);
    let end = (index + RESPACE_EACH_SIDE).min(keyed);
    let lo = start.checked_sub(1).map(|i| column[i].1.as_str());
    let hi = (end < keyed).then(|| column[end].1.as_str());
    let mut ids: Vec<&str> = column[start..index].iter().map(|(id, _)| id.as_str()).collect();
    ids.push(moved);
    ids.extend(column[index..end].iter().map(|(id, _)| id.as_str()));
    if let Some(keys) = short(keys_between(lo, hi, ids.len())) {
        return pair(ids, keys);
    }
    respace_all(column, index, moved)
}

/// Every keyed card of the column (and the moved one) anew, from the start.
fn respace_all(column: &[(String, String)], index: usize, moved: &str) -> Vec<(String, String)> {
    let keyed = column.iter().take_while(|(_, k)| sorts(k)).count().max(index);
    let mut ids: Vec<&str> = column[..index].iter().map(|(id, _)| id.as_str()).collect();
    ids.push(moved);
    ids.extend(column[index..keyed].iter().map(|(id, _)| id.as_str()));
    let keys = keys_between(None, None, ids.len()).unwrap_or_default();
    ids.into_iter().map(str::to_string).zip(keys).collect()
}

#[cfg(test)]
#[path = "order_tests.rs"]
mod tests;
