use std::collections::BTreeMap;
use std::fmt;

use rusqlite::Connection;
use serde::{Deserialize, Deserializer, Serialize};

/// Why a change of the display preferences was refused or failed.
#[derive(Debug)]
pub enum PrefsError {
    /// A value that is not allowed: the field (for the translated message) and what was wrong.
    Invalid { field: &'static str, message: String },
    /// Reading or writing the database failed.
    Db(String),
}

impl PrefsError {
    fn invalid(field: &'static str, value: impl fmt::Display) -> Self {
        PrefsError::Invalid { field, message: format!("Invalid {field}: {value}") }
    }
}

impl fmt::Display for PrefsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrefsError::Invalid { message, .. } => f.write_str(message),
            PrefsError::Db(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for PrefsError {}

/// The shared database helpers still say what failed as text.
impl From<String> for PrefsError {
    fn from(message: String) -> Self {
        PrefsError::Db(message)
    }
}

/// For callers whose own errors are text.
impl From<PrefsError> for String {
    fn from(e: PrefsError) -> Self {
        e.to_string()
    }
}

/// What a swipe on a message row can do (Settings → Display, phones).
pub const SWIPE_ACTIONS: &[&str] = &["none", "archive", "delete", "read", "star", "spam", "snooze"];
pub const DEFAULT_SWIPE_RIGHT: &str = "read";
pub const DEFAULT_SWIPE_LEFT: &str = "archive";
/// What a swipe on an opened message can do (phones).
pub const READER_SWIPE_ACTIONS: &[&str] = &["none", "back", "previous", "next"];
pub const DEFAULT_READER_SWIPE_RIGHT: &str = "back";
pub const DEFAULT_READER_SWIPE_LEFT: &str = "next";
/// Interface languages: "auto" follows the browser (frontend lib/i18n/languages.ts).
pub const LANGUAGES: &[&str] = &["auto", "en", "sv", "da", "de", "es", "fi", "fr", "it", "nb", "nl", "pt", "ru"];
pub const DEFAULT_LANGUAGE: &str = "auto";
/// Keyboard shortcut sets (frontend lib/shortcuts/presets.ts); "off" turns them off.
pub const KEYBOARD_SHORTCUT_SETS: &[&str] = &["gmail", "outlook", "thunderbird", "off"];
pub const DEFAULT_KEYBOARD_SHORTCUTS: &str = "gmail";
/// The user's own keys on top of a shortcut set (issue #39): one `user_meta`
/// key per set, a JSON object of action → keys, so switching sets keeps each
/// set's changes. Actions and keys are the frontend's (lib/shortcuts); the
/// server checks only their shape and size.
const SHORTCUTS_PREFIX: &str = "display.shortcuts.";
/// The most actions changed in one set, keys for one action, characters in a
/// key ("Ctrl+Shift+ArrowDown") and chords in one (a sequence such as "g i").
pub const MAX_SHORTCUT_OVERRIDES: usize = 100;
pub const MAX_KEYS_PER_SHORTCUT: usize = 4;
const MAX_SHORTCUT_KEY_LEN: usize = 40;
const MAX_SHORTCUT_CHORDS: usize = 2;
/// Quick filter chips above the message list (frontend QuickFilterChips.tsx),
/// in the order they are shown.
pub const QUICK_FILTERS: &[&str] = &["unread", "flagged", "attachments"];

/// Where sender images come from, in the order they are tried (frontend
/// lib/senderImages.ts, backend crate::avatars). Stored in `user_meta`, not
/// in a column of display_preferences, so no migration is needed.
pub const SENDER_IMAGE_SOURCES: &[&str] = &["contacts", "bimi", "gravatar", "favicon"];
pub const DEFAULT_SENDER_IMAGES: &str = "contacts,bimi";
const META_SENDER_IMAGES: &str = "display.sender_images";
const META_LIST_AVATARS_PHONE: &str = "display.list_avatars_phone";
const META_LIST_AVATARS_WIDE: &str = "display.list_avatars_wide";
/// What the reader shows after Delete or Junk (Settings → Reading): the next
/// message ("next") or the message list ("list"). In `user_meta`.
pub const AFTER_DELETE_CHOICES: &[&str] = &["next", "list"];
pub const DEFAULT_AFTER_DELETE: &str = "next";
const META_AFTER_DELETE: &str = "display.after_delete";
/// The reading pane's action buttons (Settings → Appearance): text on Reply,
/// Reply all and Forward only ("auto"), on all of them ("text"), or icons only
/// ("icons"). In `user_meta`.
pub const READING_PANE_BUTTONS_CHOICES: &[&str] = &["auto", "text", "icons"];
pub const DEFAULT_READING_PANE_BUTTONS: &str = "auto";
const META_READING_PANE_BUTTONS: &str = "display.reading_pane_buttons";
/// How chat messages are laid out (Settings → Chat): per network ("auto":
/// bubbles for phone networks, compact for Slack and Matrix), or always
/// "bubbles" or "compact". In `user_meta`.
pub const CHAT_LAYOUT_CHOICES: &[&str] = &["auto", "bubbles", "compact"];
pub const DEFAULT_CHAT_LAYOUT: &str = "auto";
const META_CHAT_LAYOUT: &str = "display.chat_layout";
/// Text contrast (Settings → Appearance, issue #153): "standard", or "high",
/// which takes all text meant to be read to WCAG AAA (7:1) with any palette.
/// In `user_meta`.
pub const TEXT_CONTRAST_CHOICES: &[&str] = &["standard", "high"];
pub const DEFAULT_TEXT_CONTRAST: &str = "standard";
const META_TEXT_CONTRAST: &str = "display.text_contrast";
/// How long chat media stay in the server's cache after they were last
/// opened (Settings → Chat): 30, 90 or 365 days, or "forever" (only the
/// cache's size cap applies). In `user_meta`.
pub const CHAT_MEDIA_RETENTION_CHOICES: &[&str] = &["30", "90", "365", "forever"];
pub const DEFAULT_CHAT_MEDIA_RETENTION: &str = "90";
const META_CHAT_MEDIA_RETENTION: &str = "display.chat_media_retention";
const META_FOLDER_VIEW: &str = "display.folder_view";
const PIN_PREFIX: &str = "display.folder_pin.";
const META_INBOX_BY_ACCOUNT: &str = "display.inbox_by_account";
/// Whether the people in a chat see that the user is typing (Settings →
/// Chat, default on). In `user_meta`.
const META_CHAT_SEND_TYPING: &str = "display.chat_send_typing";
/// Whether WhatsApp's status updates (its "Status Broadcast" room) are in the
/// chat list (Settings → Chat, default off; issue #152). In `user_meta`.
const META_CHAT_STATUS_UPDATES: &str = "display.chat_status_updates";
/// The colour of the mailbox's own mail's dot where the inbox mixes accounts
/// (issue #85): a `fetch_accounts::colour` setting, "auto" by default. The
/// connected accounts keep theirs in `display.account_colours` (see
/// `fetch_accounts::colour`). In `user_meta`.
const META_MAILBOX_COLOUR: &str = "display.mailbox_colour";
/// The account colour dots on message rows at all (default on); off hides
/// them and keeps every account's colour. In `user_meta`.
const META_ACCOUNT_DOTS: &str = "display.account_dots";
/// Task lists whose due tasks the calendar leaves out (issue #157): a comma
/// list of task list ids. Hidden ones are kept, so a new list shows by
/// default. In `user_meta`.
const META_CALENDAR_HIDDEN_TASK_LISTS: &str = "calendar.hidden_task_lists";
/// The most task lists kept hidden from the calendar.
pub const MAX_CALENDAR_HIDDEN_TASK_LISTS: usize = 1000;
/// Calendars and task lists hidden from the calendar view for now with the
/// calendar's quick list (issue #171), unlike the switches in Settings, which
/// take a calendar out of Rave: a JSON array of quick-list keys (see
/// [`valid_calendar_quick_key`]). Hidden ones are kept, so a new calendar
/// shows by default. In `user_meta`.
const META_CALENDAR_QUICK_HIDDEN: &str = "calendar.quick_hidden";
/// The most calendars kept hidden in the quick list.
pub const MAX_CALENDAR_QUICK_HIDDEN: usize = 1000;
/// The longest quick-list key (a Google calendar id is an address).
const MAX_CALENDAR_QUICK_KEY: usize = 512;

/// Whether `key` names a calendar or task list the quick list can hide:
/// `rave:<calendar>` (Rave's own calendars, `calendars.id`; `rave:1` is the
/// default V155 made from the one calendar there was before), `google:<account>:<calendar id>`, `cal:<calendar>`
/// (CalDAV, Microsoft and subscribed calendars, as their event ids name
/// them), `tasks:<list>`, or `share:<share>` (a calendar shared with the
/// user, `calendar::sharing`: 32 hex digits). A key of a calendar that is
/// gone is harmless and dropped with the next "Show all" or "Show only this".
pub fn valid_calendar_quick_key(key: &str) -> bool {
    let positive = |n: &str| !n.starts_with('+') && n.parse::<i64>().is_ok_and(|n| n > 0);
    if key.len() > MAX_CALENDAR_QUICK_KEY || key.chars().any(char::is_control) {
        return false;
    }
    match key.split_once(':') {
        Some(("rave" | "cal" | "tasks", n)) => positive(n),
        Some(("share", id)) => crate::calendar::sharing::id_shape_ok(id),
        Some(("google", rest)) => rest.split_once(':').is_some_and(|(account, cal)| positive(account) && !cal.trim().is_empty()),
        _ => false,
    }
}

/// The calendars hidden in the quick list, in stored order, without repeats
/// or junk.
pub fn calendar_quick_hidden(conn: &Connection) -> Result<Vec<String>, String> {
    let stored: Vec<String> = meta_get(conn, META_CALENDAR_QUICK_HIDDEN)?
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for key in stored {
        if valid_calendar_quick_key(&key) && !out.contains(&key) && out.len() < MAX_CALENDAR_QUICK_HIDDEN {
            out.push(key);
        }
    }
    Ok(out)
}

fn store_calendar_quick_hidden(conn: &Connection, keys: &[String]) -> Result<(), PrefsError> {
    let value = serde_json::to_string(keys).map_err(|e| PrefsError::from(e.to_string()))?;
    Ok(meta_set(conn, META_CALENDAR_QUICK_HIDDEN, &value)?)
}

/// Replaces the hidden calendars ("Show all", "Show only this").
fn set_calendar_quick_hidden(conn: &Connection, keys: &[String]) -> Result<(), PrefsError> {
    if keys.len() > MAX_CALENDAR_QUICK_HIDDEN {
        return Err(PrefsError::invalid("calendar_quick_hidden", "too many hidden calendars"));
    }
    let mut out: Vec<String> = Vec::with_capacity(keys.len());
    for key in keys {
        if !valid_calendar_quick_key(key) {
            return Err(PrefsError::invalid("calendar_quick_hidden", key.chars().take(80).collect::<String>()));
        }
        if !out.contains(key) {
            out.push(key.clone());
        }
    }
    store_calendar_quick_hidden(conn, &out)
}

/// Shows or hides one calendar in the quick list; the others are left as
/// they are (two devices changing different calendars both keep theirs).
fn set_calendar_quick_one(conn: &Connection, choice: &CalendarQuickChoice) -> Result<(), PrefsError> {
    if !valid_calendar_quick_key(&choice.key) {
        return Err(PrefsError::invalid("calendar_quick", choice.key.chars().take(80).collect::<String>()));
    }
    let mut keys = calendar_quick_hidden(conn)?;
    let at = keys.iter().position(|k| *k == choice.key);
    match (at, choice.shown) {
        (Some(at), true) => {
            keys.remove(at);
        }
        (None, false) => {
            if keys.len() >= MAX_CALENDAR_QUICK_HIDDEN {
                return Err(PrefsError::invalid("calendar_quick", "too many hidden calendars"));
            }
            keys.push(choice.key.clone());
        }
        _ => return Ok(()),
    }
    store_calendar_quick_hidden(conn, &keys)
}

/// The task list ids in a stored hidden list, sorted, without repeats or junk.
fn parse_task_list_ids(value: &str) -> Vec<i64> {
    let mut ids: Vec<i64> = value.split(',').filter_map(|p| p.trim().parse().ok()).filter(|id| *id > 0).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(MAX_CALENDAR_HIDDEN_TASK_LISTS);
    ids
}

/// The task lists whose tasks are left out of the calendar.
pub fn calendar_hidden_task_lists(conn: &Connection) -> Result<Vec<i64>, String> {
    Ok(meta_get(conn, META_CALENDAR_HIDDEN_TASK_LISTS)?.map(|v| parse_task_list_ids(&v)).unwrap_or_default())
}

/// Shows or hides one task list's tasks in the calendar; the others are left
/// as they are (two devices changing different lists both keep theirs).
fn set_calendar_task_list(conn: &Connection, choice: &CalendarTaskList) -> Result<(), PrefsError> {
    if choice.id <= 0 {
        return Err(PrefsError::invalid("calendar_task_list", choice.id));
    }
    let mut ids = calendar_hidden_task_lists(conn)?;
    match (ids.binary_search(&choice.id), choice.shown) {
        (Ok(at), true) => {
            ids.remove(at);
        }
        (Err(at), false) => {
            if ids.len() >= MAX_CALENDAR_HIDDEN_TASK_LISTS {
                return Err(PrefsError::invalid("calendar_task_list", "too many hidden lists"));
            }
            ids.insert(at, choice.id);
        }
        _ => return Ok(()),
    }
    let value = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    Ok(meta_set(conn, META_CALENDAR_HIDDEN_TASK_LISTS, &value)?)
}

/// Checks a sender image source list ("" = none) and returns it in canonical order.
fn normalize_sender_images(value: &str) -> Result<String, PrefsError> {
    let mut chosen = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if !SENDER_IMAGE_SOURCES.contains(&part) {
            return Err(PrefsError::invalid("sender_images", value));
        }
        chosen.push(part);
    }
    Ok(SENDER_IMAGE_SOURCES.iter().copied().filter(|f| chosen.contains(f)).collect::<Vec<_>>().join(","))
}

/// One set's changed actions: action → its keys ([] = no key).
pub type ShortcutOverrides = BTreeMap<String, Vec<String>>;

/// A shortcut set that can have the user's own keys (not "off").
fn customizable_set(preset: &str) -> bool {
    preset != "off" && KEYBOARD_SHORTCUT_SETS.contains(&preset)
}

fn valid_shortcut_action(action: &str) -> bool {
    (1..=40).contains(&action.len()) && action.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn valid_shortcut_key(key: &str) -> bool {
    let chords = key.split_whitespace().count();
    !key.trim().is_empty()
        && key.len() <= MAX_SHORTCUT_KEY_LEN
        && !key.chars().any(char::is_control)
        && (1..=MAX_SHORTCUT_CHORDS).contains(&chords)
}

/// The changed keys of every set that has any.
fn shortcut_overrides(conn: &Connection) -> Result<BTreeMap<String, ShortcutOverrides>, String> {
    let mut all = BTreeMap::new();
    for preset in KEYBOARD_SHORTCUT_SETS.iter().copied().filter(|p| customizable_set(p)) {
        // A value that does not read (written by hand) counts as no changes.
        let stored = meta_get(conn, &format!("{SHORTCUTS_PREFIX}{preset}"))?
            .and_then(|v| serde_json::from_str::<ShortcutOverrides>(&v).ok())
            .unwrap_or_default();
        if !stored.is_empty() {
            all.insert(preset.to_string(), stored);
        }
    }
    Ok(all)
}

/// Applies one change of a set's keys: the actions given get their new keys
/// (or the set's own again, for null); the others are left as they are, so
/// two devices changing different actions both keep theirs. `reset` drops
/// the set's changes first.
fn change_shortcut_overrides(conn: &Connection, change: &ShortcutOverridesChange) -> Result<(), PrefsError> {
    const FIELD: &str = "shortcut_overrides";
    if !customizable_set(&change.preset) {
        return Err(PrefsError::invalid(FIELD, format!("unknown set {}", change.preset)));
    }
    for (action, keys) in &change.actions {
        if !valid_shortcut_action(action) {
            return Err(PrefsError::invalid(FIELD, "unknown action"));
        }
        let keys = keys.as_deref().unwrap_or_default();
        if keys.len() > MAX_KEYS_PER_SHORTCUT {
            return Err(PrefsError::invalid(FIELD, "too many keys for one action"));
        }
        if !keys.iter().all(|k| valid_shortcut_key(k)) {
            return Err(PrefsError::invalid(FIELD, "invalid key"));
        }
    }
    let meta_key = format!("{SHORTCUTS_PREFIX}{}", change.preset);
    let mut stored: ShortcutOverrides = if change.reset {
        ShortcutOverrides::new()
    } else {
        meta_get(conn, &meta_key)?.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default()
    };
    for (action, keys) in &change.actions {
        match keys {
            Some(keys) => {
                let mut unique: Vec<String> = Vec::with_capacity(keys.len());
                for k in keys.iter().map(|k| k.trim().to_string()) {
                    if !unique.contains(&k) {
                        unique.push(k);
                    }
                }
                stored.insert(action.clone(), unique);
            }
            None => {
                stored.remove(action);
            }
        }
    }
    if stored.len() > MAX_SHORTCUT_OVERRIDES {
        return Err(PrefsError::invalid(FIELD, "too many changed actions"));
    }
    if stored.is_empty() {
        conn.execute("DELETE FROM user_meta WHERE key = ?1", [&meta_key])
            .map_err(|e| PrefsError::Db(format!("Failed to update display preferences: {e}")))?;
        return Ok(());
    }
    let json = serde_json::to_string(&stored).map_err(|e| PrefsError::Db(format!("Failed to update display preferences: {e}")))?;
    Ok(meta_set(conn, &meta_key, &json)?)
}

fn meta_get(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    match conn.query_row("SELECT value FROM user_meta WHERE key = ?1", [key], |r| r.get::<_, String>(0)) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(format!("Failed to get display preferences: {e}")),
    }
}

fn meta_set(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute("INSERT OR REPLACE INTO user_meta (key, value) VALUES (?1, ?2)", [key, value])
        .map(|_| ())
        .map_err(|e| format!("Failed to update display preferences: {e}"))
}

/// Each pin has its own key so independent updates from two devices merge.
/// Only pins of folders the mailbox has are given out: a folder renamed or
/// deleted in another mail client leaves its pin behind, and that pin must
/// not come back on a later folder of the same name. The stale row stays
/// (a folder list missing a folder for a moment never wipes a pin).
fn folder_pins(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn.prepare("SELECT substr(m.key, length(?1) + 1) FROM user_meta m
        WHERE substr(m.key, 1, length(?1)) = ?1
          AND EXISTS (SELECT 1 FROM folders f WHERE f.name = substr(m.key, length(?1) + 1))
        ORDER BY m.key").map_err(|e| e.to_string())?;
    stmt.query_map([PIN_PREFIX], |r| r.get(0)).map_err(|e| e.to_string())?
        .collect::<Result<_, _>>().map_err(|e| e.to_string())
}

pub fn delete_folder_pin(conn: &Connection, name: &str) -> Result<(), String> {
    conn.execute("DELETE FROM user_meta WHERE key = ?1", [format!("{PIN_PREFIX}{name}")])
        .map(|_| ()).map_err(|e| e.to_string())
}

pub fn rename_folder_pins(conn: &Connection, old: &str, new: &str, delimiter: Option<&str>) -> Result<(), String> {
    let old_key = format!("{PIN_PREFIX}{old}");
    let new_key = format!("{PIN_PREFIX}{new}");
    conn.execute("UPDATE OR REPLACE user_meta SET key = ?2 || substr(key, length(?1) + 1)
        WHERE key = ?1 OR substr(key, 1, length(?1 || ?3)) = ?1 || ?3",
        rusqlite::params![old_key, new_key, delimiter.filter(|d| !d.is_empty())])
        .map(|_| ()).map_err(|e| e.to_string())
}

/// The sender image settings kept in `user_meta`, with their defaults.
fn with_meta(conn: &Connection, mut prefs: DisplayPreferences) -> Result<DisplayPreferences, String> {
    prefs.sender_images = meta_get(conn, META_SENDER_IMAGES)?
        .and_then(|v| normalize_sender_images(&v).ok())
        .unwrap_or_else(|| DEFAULT_SENDER_IMAGES.to_string());
    prefs.list_avatars_phone = meta_get(conn, META_LIST_AVATARS_PHONE)?.is_none_or(|v| v != "0");
    prefs.list_avatars_wide = meta_get(conn, META_LIST_AVATARS_WIDE)?.is_some_and(|v| v == "1");
    prefs.after_delete = meta_get(conn, META_AFTER_DELETE)?
        .filter(|v| AFTER_DELETE_CHOICES.contains(&v.as_str()))
        .unwrap_or_else(|| DEFAULT_AFTER_DELETE.to_string());
    prefs.reading_pane_buttons = meta_get(conn, META_READING_PANE_BUTTONS)?
        .filter(|v| READING_PANE_BUTTONS_CHOICES.contains(&v.as_str()))
        .unwrap_or_else(|| DEFAULT_READING_PANE_BUTTONS.to_string());
    prefs.chat_layout = meta_get(conn, META_CHAT_LAYOUT)?
        .filter(|v| CHAT_LAYOUT_CHOICES.contains(&v.as_str()))
        .unwrap_or_else(|| DEFAULT_CHAT_LAYOUT.to_string());
    prefs.text_contrast = meta_get(conn, META_TEXT_CONTRAST)?
        .filter(|v| TEXT_CONTRAST_CHOICES.contains(&v.as_str()))
        .unwrap_or_else(|| DEFAULT_TEXT_CONTRAST.to_string());
    prefs.chat_media_retention = chat_media_retention(conn)?;
    prefs.folder_view = meta_get(conn, META_FOLDER_VIEW)?.unwrap_or_else(|| "all".into());
    prefs.pinned_folders = folder_pins(conn)?;
    prefs.inbox_by_account = meta_get(conn, META_INBOX_BY_ACCOUNT)?.is_none_or(|v| v != "0");
    prefs.chat_send_typing = chat_send_typing(conn)?;
    prefs.chat_status_updates = chat_status_updates(conn)?;
    prefs.mailbox_colour = meta_get(conn, META_MAILBOX_COLOUR)?
        .filter(|v| crate::db::fetch_accounts::colour::valid(v))
        .unwrap_or_else(|| crate::db::fetch_accounts::colour::AUTO.to_string());
    prefs.account_dots = meta_get(conn, META_ACCOUNT_DOTS)?.is_none_or(|v| v != "0");
    prefs.calendar_hidden_task_lists = calendar_hidden_task_lists(conn)?;
    prefs.calendar_quick_hidden = calendar_quick_hidden(conn)?;
    prefs.keyboard_shortcut_overrides = shortcut_overrides(conn)?;
    Ok(prefs)
}

/// How long chat media are kept in the cache (see CHAT_MEDIA_RETENTION_CHOICES).
pub fn chat_media_retention(conn: &Connection) -> Result<String, String> {
    Ok(meta_get(conn, META_CHAT_MEDIA_RETENTION)?
        .filter(|v| CHAT_MEDIA_RETENTION_CHOICES.contains(&v.as_str()))
        .unwrap_or_else(|| DEFAULT_CHAT_MEDIA_RETENTION.to_string()))
}

/// Whether the user's typing is shown to the people in a chat (default on).
pub fn chat_send_typing(conn: &Connection) -> Result<bool, String> {
    Ok(meta_get(conn, META_CHAT_SEND_TYPING)?.is_none_or(|v| v != "0"))
}

/// Whether status update rooms (WhatsApp's status broadcast) are shown
/// (default off).
pub fn chat_status_updates(conn: &Connection) -> Result<bool, String> {
    Ok(meta_get(conn, META_CHAT_STATUS_UPDATES)?.is_some_and(|v| v == "1"))
}

/// The sender image sources chosen (see SENDER_IMAGE_SOURCES).
pub fn sender_images(conn: &Connection) -> Result<String, String> {
    Ok(meta_get(conn, META_SENDER_IMAGES)?
        .and_then(|v| normalize_sender_images(&v).ok())
        .unwrap_or_else(|| DEFAULT_SENDER_IMAGES.to_string()))
}

/// Checks a quick filter list ("" = none, otherwise a comma list of
/// QUICK_FILTERS) and returns it in canonical order without repeats.
fn normalize_quick_filters(value: &str) -> Result<String, PrefsError> {
    let mut chosen = Vec::new();
    for part in value.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if !QUICK_FILTERS.contains(&part) {
            return Err(PrefsError::invalid("quick_filters", value));
        }
        chosen.push(part);
    }
    if !value.trim().is_empty() && chosen.is_empty() {
        return Err(PrefsError::invalid("quick_filters", value));
    }
    Ok(QUICK_FILTERS.iter().copied().filter(|f| chosen.contains(f)).collect::<Vec<_>>().join(","))
}

#[derive(Debug, Clone, Serialize)]
pub struct DisplayPreferences {
    pub density: String,
    pub theme: String,
    /// "auto" or a language code (see LANGUAGES).
    pub language: String,
    pub compose_format: String,
    pub deep_index: bool,
    pub animation_mode: Option<String>,
    pub updated_at: String,
    pub mobile_nav_style: Option<String>,
    pub mobile_nav_tabs: Option<String>,
    pub mobile_compose: Option<String>,
    /// What swiping a message row right / left does on a phone (see SWIPE_ACTIONS).
    pub swipe_right: String,
    pub swipe_left: String,
    /// The same for an opened message (see READER_SWIPE_ACTIONS).
    pub reader_swipe_right: String,
    pub reader_swipe_left: String,
    /// Seconds to wait before actually sending (0 = send immediately).
    pub undo_send_delay: i64,
    /// 'browser' or 'iso' (Swedish style: 2026-12-03 14:00).
    pub date_format: String,
    /// Colour palette: rave, nordic, forest, ocean, rose, graphite, contrast or custom.
    pub palette: String,
    /// Accent of the custom palette (#rrggbb) and its background tone (warm/neutral/cool).
    pub custom_accent: String,
    pub custom_tint: String,
    /// Text contrast, "standard" or "high" (see TEXT_CONTRAST_CHOICES).
    pub text_contrast: String,
    /// Layout (V057): reading pane right, bottom or off; conversations in the
    /// list on/off; mark read after N seconds (0 = when opened, -1 = never).
    pub reading_pane: String,
    pub conversation_view: bool,
    pub mark_read_delay: i64,
    /// The archive folder's years in the folder tree (V074).
    pub archive_by_year: bool,
    /// Mail designed for a light background in the dark theme, with the
    /// automatic email theme: "dim" (default), "invert" or "show".
    pub light_emails_dark: String,
    /// The keyboard shortcut set (see KEYBOARD_SHORTCUT_SETS, V086).
    pub keyboard_shortcuts: String,
    /// The user's own keys per shortcut set (sets without changes left out).
    pub keyboard_shortcut_overrides: BTreeMap<String, ShortcutOverrides>,
    /// The quick filter chips shown (V089): None = the default (all of
    /// QUICK_FILTERS), "" = none, otherwise a comma list of them.
    pub quick_filters: Option<String>,
    /// Sender image sources, a comma list of SENDER_IMAGE_SOURCES ("" = none).
    pub sender_images: String,
    /// Sender circles in the message list on phones (default on) and in wide
    /// layouts (default off).
    pub list_avatars_phone: bool,
    pub list_avatars_wide: bool,
    /// After Delete or Junk in the reader: "next" opens the next message,
    /// "list" goes back to the message list (see AFTER_DELETE_CHOICES).
    pub after_delete: String,
    /// Text or icons on the reading pane's buttons (see READING_PANE_BUTTONS_CHOICES).
    pub reading_pane_buttons: String,
    /// Chat message layout (see CHAT_LAYOUT_CHOICES).
    pub chat_layout: String,
    /// How long chat media stay cached (see CHAT_MEDIA_RETENTION_CHOICES).
    pub chat_media_retention: String,
    /// The mail sidebar: "all" folders or "unread_pinned" (folders with
    /// unread mail, pinned ones and their parents).
    pub folder_view: String,
    /// Full IMAP paths of the pinned folders, one `user_meta` key each.
    pub pinned_folders: Vec<String>,
    /// The inbox's mail per connected account, as entries under it in the
    /// folder tree (default on).
    pub inbox_by_account: bool,
    /// The people in a chat see that the user is typing (default on).
    pub chat_send_typing: bool,
    /// Status update rooms (WhatsApp's status broadcast) are in the chat
    /// list (default off).
    pub chat_status_updates: bool,
    /// The colour of the dot on the mailbox's own mail where the inbox mixes
    /// accounts ("auto", "none" or a colour name, see `fetch_accounts::colour`).
    pub mailbox_colour: String,
    /// Account colour dots on message rows (default on).
    pub account_dots: bool,
    /// Task lists whose tasks the calendar leaves out (none by default).
    pub calendar_hidden_task_lists: Vec<i64>,
    /// Calendars and task lists hidden from the calendar view with its quick
    /// list (none by default; see [`valid_calendar_quick_key`]).
    pub calendar_quick_hidden: Vec<String>,
}

/// A change of one shortcut set's keys (see `change_shortcut_overrides`).
#[derive(Debug, Deserialize)]
pub struct ShortcutOverridesChange {
    pub preset: String,
    /// Per action: its keys ([] = none), or null for the set's own keys again.
    #[serde(default)]
    pub actions: BTreeMap<String, Option<Vec<String>>>,
    /// Drop all of the set's changes first ("Reset all").
    #[serde(default)]
    pub reset: bool,
}

/// One calendar to show or hide in the calendar's quick list.
#[derive(Debug, Deserialize)]
pub struct CalendarQuickChoice {
    pub key: String,
    pub shown: bool,
}

/// One task list to show in the calendar or hide from it.
#[derive(Debug, Deserialize)]
pub struct CalendarTaskList {
    pub id: i64,
    pub shown: bool,
}

/// One folder to pin or unpin in the "unread_pinned" sidebar.
#[derive(Debug, Deserialize)]
pub struct FolderPin {
    pub name: String,
    pub pinned: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateDisplayPreferences {
    pub density: Option<String>,
    pub theme: Option<String>,
    pub language: Option<String>,
    pub compose_format: Option<String>,
    pub deep_index: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_animation_mode_field")]
    pub animation_mode: Option<Option<String>>,
    pub mobile_nav_style: Option<String>,
    pub mobile_nav_tabs: Option<String>,
    pub mobile_compose: Option<String>,
    #[serde(default)]
    pub swipe_right: Option<String>,
    #[serde(default)]
    pub swipe_left: Option<String>,
    #[serde(default)]
    pub reader_swipe_right: Option<String>,
    #[serde(default)]
    pub reader_swipe_left: Option<String>,
    #[serde(default)]
    pub date_format: Option<String>,
    pub undo_send_delay: Option<i64>,
    #[serde(default)]
    pub palette: Option<String>,
    #[serde(default)]
    pub custom_accent: Option<String>,
    #[serde(default)]
    pub custom_tint: Option<String>,
    #[serde(default)]
    pub text_contrast: Option<String>,
    #[serde(default)]
    pub reading_pane: Option<String>,
    #[serde(default)]
    pub conversation_view: Option<bool>,
    #[serde(default)]
    pub mark_read_delay: Option<i64>,
    #[serde(default)]
    pub archive_by_year: Option<bool>,
    pub light_emails_dark: Option<String>,
    #[serde(default)]
    pub keyboard_shortcuts: Option<String>,
    /// Changes one set's keys; other sets and actions are left as they are.
    #[serde(default)]
    pub shortcut_overrides: Option<ShortcutOverridesChange>,
    /// Some(None) (JSON null) goes back to the default.
    #[serde(default, deserialize_with = "deserialize_animation_mode_field")]
    pub quick_filters: Option<Option<String>>,
    #[serde(default)]
    pub sender_images: Option<String>,
    #[serde(default)]
    pub list_avatars_phone: Option<bool>,
    #[serde(default)]
    pub list_avatars_wide: Option<bool>,
    #[serde(default)]
    pub after_delete: Option<String>,
    #[serde(default)]
    pub reading_pane_buttons: Option<String>,
    #[serde(default)]
    pub chat_layout: Option<String>,
    #[serde(default)]
    pub chat_media_retention: Option<String>,
    #[serde(default)]
    pub inbox_by_account: Option<bool>,
    #[serde(default)]
    pub folder_view: Option<String>,
    /// Pins or unpins one folder; other pins are left as they are.
    #[serde(default)]
    pub folder_pin: Option<FolderPin>,
    #[serde(default)]
    pub chat_send_typing: Option<bool>,
    #[serde(default)]
    pub chat_status_updates: Option<bool>,
    #[serde(default)]
    pub mailbox_colour: Option<String>,
    #[serde(default)]
    pub account_dots: Option<bool>,
    /// Shows or hides one task list's tasks in the calendar; other lists are left as they are.
    #[serde(default)]
    pub calendar_task_list: Option<CalendarTaskList>,
    /// Shows or hides one calendar in the calendar's quick list; others are left as they are.
    #[serde(default)]
    pub calendar_quick: Option<CalendarQuickChoice>,
    /// Replaces the calendars hidden in the quick list ([] shows all).
    #[serde(default)]
    pub calendar_quick_hidden: Option<Vec<String>>,
}

fn deserialize_animation_mode_field<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(Some(value))
}

// The column darken_light_emails (V075) holds the choice as a number: 0 dim
// (the default, also for rows from before the choice had three values),
// 1 invert, 2 show as designed.
fn light_emails_dark_name(code: i64) -> &'static str {
    match code {
        1 => "invert",
        2 => "show",
        _ => "dim",
    }
}

fn light_emails_dark_code(name: &str) -> Option<i64> {
    match name {
        "dim" => Some(0),
        "invert" => Some(1),
        "show" => Some(2),
        _ => None,
    }
}

/// Retrieve the singleton display preferences row.
/// Returns sensible defaults if the row does not yet exist.
pub fn get_preferences(conn: &Connection) -> Result<DisplayPreferences, String> {
    let result = conn.query_row(
        "SELECT density, theme, language, compose_format, deep_index, animation_mode, updated_at,
                mobile_nav_style, mobile_nav_tabs, mobile_compose, undo_send_delay, date_format,
                palette, custom_accent, custom_tint,
                reading_pane, conversation_view, mark_read_delay,
                swipe_right, swipe_left, reader_swipe_right, reader_swipe_left,
                archive_by_year, darken_light_emails, keyboard_shortcuts, quick_filters
         FROM display_preferences WHERE id = 1",
        [],
        |row| {
            let deep_index_int: i32 = row.get(4)?;
            Ok(DisplayPreferences {
                density: row.get(0)?,
                theme: row.get(1)?,
                language: row.get(2)?,
                compose_format: row.get(3)?,
                deep_index: deep_index_int != 0,
                animation_mode: row.get(5)?,
                updated_at: row.get(6)?,
                mobile_nav_style: row.get(7)?,
                mobile_nav_tabs: row.get(8)?,
                mobile_compose: row.get(9)?,
                swipe_right: row.get::<_, Option<String>>("swipe_right")?.unwrap_or_else(|| DEFAULT_SWIPE_RIGHT.to_string()),
                swipe_left: row.get::<_, Option<String>>("swipe_left")?.unwrap_or_else(|| DEFAULT_SWIPE_LEFT.to_string()),
                reader_swipe_right: row
                    .get::<_, Option<String>>("reader_swipe_right")?
                    .unwrap_or_else(|| DEFAULT_READER_SWIPE_RIGHT.to_string()),
                reader_swipe_left: row
                    .get::<_, Option<String>>("reader_swipe_left")?
                    .unwrap_or_else(|| DEFAULT_READER_SWIPE_LEFT.to_string()),
                undo_send_delay: row.get::<_, Option<i64>>(10)?.unwrap_or(5),
                date_format: row.get::<_, Option<String>>(11)?.unwrap_or_else(|| "browser".to_string()),
                palette: row.get::<_, Option<String>>(12)?.unwrap_or_else(|| "rave".to_string()),
                custom_accent: row.get::<_, Option<String>>(13)?.unwrap_or_else(|| "#d9772b".to_string()),
                custom_tint: row.get::<_, Option<String>>(14)?.unwrap_or_else(|| "warm".to_string()),
                reading_pane: row.get::<_, Option<String>>(15)?.unwrap_or_else(|| "right".to_string()),
                conversation_view: row.get::<_, Option<i64>>(16)?.unwrap_or(1) != 0,
                mark_read_delay: row.get::<_, Option<i64>>(17)?.unwrap_or(0),
                archive_by_year: row.get::<_, Option<i64>>("archive_by_year")?.unwrap_or(1) != 0,
                light_emails_dark: light_emails_dark_name(row.get::<_, Option<i64>>("darken_light_emails")?.unwrap_or(0)).to_string(),
                keyboard_shortcuts: row
                    .get::<_, Option<String>>("keyboard_shortcuts")?
                    .filter(|v| KEYBOARD_SHORTCUT_SETS.contains(&v.as_str()))
                    .unwrap_or_else(|| DEFAULT_KEYBOARD_SHORTCUTS.to_string()),
                quick_filters: row
                    .get::<_, Option<String>>("quick_filters")?
                    .and_then(|v| normalize_quick_filters(&v).ok()),
                sender_images: String::new(),
                list_avatars_phone: true,
                list_avatars_wide: false,
                after_delete: String::new(),
                reading_pane_buttons: String::new(),
                chat_layout: String::new(),
                text_contrast: String::new(),
                chat_media_retention: String::new(),
                folder_view: "all".into(),
                pinned_folders: Vec::new(),
                inbox_by_account: true,
                chat_send_typing: true,
                chat_status_updates: false,
                mailbox_colour: String::new(),
                account_dots: true,
                calendar_hidden_task_lists: Vec::new(),
                calendar_quick_hidden: Vec::new(),
                keyboard_shortcut_overrides: BTreeMap::new(),
            })
        },
    );

    let prefs = match result {
        Ok(prefs) => Ok(prefs),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(DisplayPreferences {
            density: "comfortable".to_string(),
            theme: "system".to_string(),
            language: DEFAULT_LANGUAGE.to_string(),
            compose_format: "html".to_string(),
            // Full-text search (bodies and attachments) is what people come for:
            // on for new users; a stored row keeps the user's own choice.
            deep_index: true,
            animation_mode: None,
            updated_at: String::new(),
            mobile_nav_style: None,
            mobile_nav_tabs: None,
            mobile_compose: None,
            swipe_right: DEFAULT_SWIPE_RIGHT.to_string(),
            swipe_left: DEFAULT_SWIPE_LEFT.to_string(),
            reader_swipe_right: DEFAULT_READER_SWIPE_RIGHT.to_string(),
            reader_swipe_left: DEFAULT_READER_SWIPE_LEFT.to_string(),
            undo_send_delay: 5,
            date_format: "browser".to_string(),
            palette: "rave".to_string(),
            custom_accent: "#d9772b".to_string(),
            custom_tint: "warm".to_string(),
            reading_pane: "right".to_string(),
            conversation_view: true,
            mark_read_delay: 0,
            archive_by_year: true,
            light_emails_dark: "dim".to_string(),
            keyboard_shortcuts: DEFAULT_KEYBOARD_SHORTCUTS.to_string(),
            quick_filters: None,
            sender_images: String::new(),
            list_avatars_phone: true,
            list_avatars_wide: false,
            after_delete: String::new(),
            reading_pane_buttons: String::new(),
            chat_layout: String::new(),
            text_contrast: String::new(),
            chat_media_retention: String::new(),
            folder_view: "all".into(),
            pinned_folders: Vec::new(),
            inbox_by_account: true,
            chat_send_typing: true,
            chat_status_updates: false,
            mailbox_colour: String::new(),
            account_dots: true,
            calendar_hidden_task_lists: Vec::new(),
            calendar_quick_hidden: Vec::new(),
            keyboard_shortcut_overrides: BTreeMap::new(),
        }),
        Err(e) => Err(format!("Failed to get display preferences: {e}")),
    }?;
    with_meta(conn, prefs)
}

/// Update the singleton display preferences row.
/// Only provided fields are changed. Returns the updated preferences.
pub fn update_preferences(
    conn: &Connection,
    data: &UpdateDisplayPreferences,
) -> Result<DisplayPreferences, PrefsError> {
    if let Some(view) = &data.folder_view
        && !matches!(view.as_str(), "all" | "unread_pinned")
    {
        return Err(PrefsError::invalid("folder_view", "unknown view"));
    }
    if let Some(pin) = &data.folder_pin
        && (pin.name.is_empty() || pin.name.chars().any(char::is_control))
    {
        return Err(PrefsError::invalid("folder_pin", "invalid folder name"));
    }
    // Ensure the row exists.
    conn.execute(
        // The reader swipe defaults are set here: their column defaults (V059) were swapped by V060.
        // So is the language: its column default is still 'en' (V013), now "auto" (V062).
        "INSERT OR IGNORE INTO display_preferences (id, reader_swipe_right, reader_swipe_left, language, deep_index) VALUES (1, ?1, ?2, ?3, 1)",
        rusqlite::params![DEFAULT_READER_SWIPE_RIGHT, DEFAULT_READER_SWIPE_LEFT, DEFAULT_LANGUAGE],
    )
    .map_err(|e| PrefsError::Db(format!("Failed to ensure preferences row: {e}")))?;

    let mut sets = Vec::new();
    let mut values: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let mut idx = 1;

    if let Some(ref density) = data.density {
        if density != "compact" && density != "comfortable" {
            return Err(PrefsError::invalid("density", density));
        }
        sets.push(format!("density = ?{idx}"));
        values.push(Box::new(density.clone()));
        idx += 1;
    }
    if let Some(ref theme) = data.theme {
        if theme != "light" && theme != "dark" && theme != "system" {
            return Err(PrefsError::invalid("theme", theme));
        }
        sets.push(format!("theme = ?{idx}"));
        values.push(Box::new(theme.clone()));
        idx += 1;
    }
    if let Some(ref language) = data.language {
        if !LANGUAGES.contains(&language.as_str()) {
            return Err(PrefsError::invalid("language", language));
        }
        sets.push(format!("language = ?{idx}"));
        values.push(Box::new(language.clone()));
        idx += 1;
    }
    if let Some(ref compose_format) = data.compose_format {
        if compose_format != "html" && compose_format != "text" {
            return Err(PrefsError::invalid("compose_format", compose_format));
        }
        sets.push(format!("compose_format = ?{idx}"));
        values.push(Box::new(compose_format.clone()));
        idx += 1;
    }
    if let Some(deep_index) = data.deep_index {
        sets.push(format!("deep_index = ?{idx}"));
        values.push(Box::new(deep_index as i32));
        idx += 1;
    }
    if let Some(ref animation_mode) = data.animation_mode {
        if let Some(value) = animation_mode
            && value != "rich"
            && value != "medium"
            && value != "subtle"
            && value != "off"
        {
            return Err(PrefsError::invalid("animation_mode", value));
        }
        sets.push(format!("animation_mode = ?{idx}"));
        values.push(Box::new(animation_mode.clone()));
        idx += 1;
    }
    if let Some(ref v) = data.mobile_nav_style {
        if v != "tabs" && v != "drawer" {
            return Err(PrefsError::invalid("mobile_nav_style", v));
        }
        sets.push(format!("mobile_nav_style = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    if let Some(ref v) = data.mobile_nav_tabs {
        sets.push(format!("mobile_nav_tabs = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    if let Some(ref v) = data.mobile_compose {
        if v != "fab" && v != "tab" {
            return Err(PrefsError::invalid("mobile_compose", v));
        }
        sets.push(format!("mobile_compose = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    for (column, value, allowed) in [
        ("swipe_right", &data.swipe_right, SWIPE_ACTIONS),
        ("swipe_left", &data.swipe_left, SWIPE_ACTIONS),
        ("reader_swipe_right", &data.reader_swipe_right, READER_SWIPE_ACTIONS),
        ("reader_swipe_left", &data.reader_swipe_left, READER_SWIPE_ACTIONS),
    ] {
        if let Some(v) = value {
            if !allowed.contains(&v.as_str()) {
                return Err(PrefsError::invalid(column, v));
            }
            sets.push(format!("{column} = ?{idx}"));
            values.push(Box::new(v.clone()));
            idx += 1;
        }
    }
    if let Some(ref v) = data.date_format {
        if v != "browser" && v != "iso" {
            return Err(PrefsError::invalid("date_format", v));
        }
        sets.push(format!("date_format = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    if let Some(ref v) = data.palette {
        if !matches!(v.as_str(), "rave" | "nordic" | "forest" | "ocean" | "rose" | "graphite" | "contrast" | "custom") {
            return Err(PrefsError::invalid("palette", v));
        }
        sets.push(format!("palette = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    if let Some(ref v) = data.custom_accent {
        let ok = v.len() == 7 && v.starts_with('#') && v[1..].chars().all(|c| c.is_ascii_hexdigit());
        if !ok {
            return Err(PrefsError::invalid("custom_accent", v));
        }
        sets.push(format!("custom_accent = ?{idx}"));
        values.push(Box::new(v.to_ascii_lowercase()));
        idx += 1;
    }
    if let Some(ref v) = data.custom_tint {
        if !matches!(v.as_str(), "warm" | "neutral" | "cool") {
            return Err(PrefsError::invalid("custom_tint", v));
        }
        sets.push(format!("custom_tint = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    if let Some(ref v) = data.reading_pane {
        if !matches!(v.as_str(), "right" | "bottom" | "off") {
            return Err(PrefsError::invalid("reading_pane", v));
        }
        sets.push(format!("reading_pane = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    if let Some(v) = data.conversation_view {
        sets.push(format!("conversation_view = ?{idx}"));
        values.push(Box::new(v as i32));
        idx += 1;
    }
    if let Some(v) = data.archive_by_year {
        sets.push(format!("archive_by_year = ?{idx}"));
        values.push(Box::new(v as i32));
        idx += 1;
    }
    if let Some(v) = &data.light_emails_dark {
        let code = light_emails_dark_code(v).ok_or_else(|| PrefsError::invalid("light_emails_dark", v))?;
        sets.push(format!("darken_light_emails = ?{idx}"));
        values.push(Box::new(code));
        idx += 1;
    }
    if let Some(v) = &data.keyboard_shortcuts {
        if !KEYBOARD_SHORTCUT_SETS.contains(&v.as_str()) {
            return Err(PrefsError::invalid("keyboard_shortcuts", v));
        }
        sets.push(format!("keyboard_shortcuts = ?{idx}"));
        values.push(Box::new(v.clone()));
        idx += 1;
    }
    if let Some(v) = &data.quick_filters {
        let stored = v.as_deref().map(normalize_quick_filters).transpose()?;
        sets.push(format!("quick_filters = ?{idx}"));
        values.push(Box::new(stored));
        idx += 1;
    }
    if let Some(v) = data.mark_read_delay {
        if !(-1..=60).contains(&v) {
            return Err(PrefsError::invalid("mark_read_delay", format!("{v} (must be -1-60)")));
        }
        sets.push(format!("mark_read_delay = ?{idx}"));
        values.push(Box::new(v));
        idx += 1;
    }
    if let Some(delay) = data.undo_send_delay {
        if !(0..=60).contains(&delay) {
            return Err(PrefsError::invalid("undo_send_delay", format!("{delay} (must be 0-60)")));
        }
        sets.push(format!("undo_send_delay = ?{idx}"));
        values.push(Box::new(delay));
        idx += 1;
    }

    // Kept in user_meta (checked before anything is written).
    let sender_images = data.sender_images.as_deref().map(normalize_sender_images).transpose()?;
    if let Some(v) = data.after_delete.as_deref() {
        if !AFTER_DELETE_CHOICES.contains(&v) {
            return Err(PrefsError::invalid("after_delete", v));
        }
        meta_set(conn, META_AFTER_DELETE, v)?;
    }
    if let Some(v) = data.reading_pane_buttons.as_deref() {
        if !READING_PANE_BUTTONS_CHOICES.contains(&v) {
            return Err(PrefsError::invalid("reading_pane_buttons", v));
        }
        meta_set(conn, META_READING_PANE_BUTTONS, v)?;
    }
    if let Some(v) = data.chat_layout.as_deref() {
        if !CHAT_LAYOUT_CHOICES.contains(&v) {
            return Err(PrefsError::invalid("chat_layout", v));
        }
        meta_set(conn, META_CHAT_LAYOUT, v)?;
    }
    if let Some(v) = data.text_contrast.as_deref() {
        if !TEXT_CONTRAST_CHOICES.contains(&v) {
            return Err(PrefsError::invalid("text_contrast", v));
        }
        meta_set(conn, META_TEXT_CONTRAST, v)?;
    }
    if let Some(v) = data.mailbox_colour.as_deref() {
        if !crate::db::fetch_accounts::colour::valid(v) {
            return Err(PrefsError::invalid("mailbox_colour", v));
        }
        meta_set(conn, META_MAILBOX_COLOUR, v)?;
    }
    if let Some(v) = data.chat_media_retention.as_deref() {
        if !CHAT_MEDIA_RETENTION_CHOICES.contains(&v) {
            return Err(PrefsError::invalid("chat_media_retention", v));
        }
        meta_set(conn, META_CHAT_MEDIA_RETENTION, v)?;
    }
    if let Some(v) = &sender_images {
        meta_set(conn, META_SENDER_IMAGES, v)?;
    }
    for (key, value) in [
        (META_LIST_AVATARS_PHONE, data.list_avatars_phone),
        (META_LIST_AVATARS_WIDE, data.list_avatars_wide),
        (META_INBOX_BY_ACCOUNT, data.inbox_by_account),
        (META_CHAT_SEND_TYPING, data.chat_send_typing),
        (META_CHAT_STATUS_UPDATES, data.chat_status_updates),
        (META_ACCOUNT_DOTS, data.account_dots),
    ] {
        if let Some(on) = value {
            meta_set(conn, key, if on { "1" } else { "0" })?;
        }
    }

    if let Some(view) = &data.folder_view {
        meta_set(conn, META_FOLDER_VIEW, view)?;
    }
    if let Some(choice) = &data.calendar_task_list {
        set_calendar_task_list(conn, choice)?;
    }
    if let Some(keys) = &data.calendar_quick_hidden {
        set_calendar_quick_hidden(conn, keys)?;
    }
    if let Some(choice) = &data.calendar_quick {
        set_calendar_quick_one(conn, choice)?;
    }
    if let Some(change) = &data.shortcut_overrides {
        change_shortcut_overrides(conn, change)?;
    }
    if let Some(pin) = &data.folder_pin {
        if pin.pinned {
            // A device with an old folder list may still show a deleted or renamed path.
            let saved = conn.execute("INSERT OR REPLACE INTO user_meta (key, value)
                SELECT ?1 || name, '1' FROM folders WHERE name = ?2",
                rusqlite::params![PIN_PREFIX, pin.name]).map_err(|e| PrefsError::Db(format!("Failed to pin folder: {e}")))?;
            if saved == 0 {
                return Err(PrefsError::invalid("folder_pin", "folder no longer exists"));
            }
        } else {
            delete_folder_pin(conn, &pin.name)?;
        }
    }

    if sets.is_empty() {
        return Ok(get_preferences(conn)?);
    }

    sets.push("updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')".to_string());
    let set_clause = sets.join(", ");
    let sql = format!("UPDATE display_preferences SET {set_clause} WHERE id = ?{idx}");
    values.push(Box::new(1_i32));

    let params_refs: Vec<&dyn rusqlite::types::ToSql> = values.iter().map(|v| v.as_ref()).collect();

    conn.execute(&sql, params_refs.as_slice())
        .map_err(|e| PrefsError::Db(format!("Failed to update display preferences: {e}")))?;

    Ok(get_preferences(conn)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::pool::open_test_db;

    #[test]
    fn test_get_default_preferences() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();

        assert_eq!(prefs.density, "comfortable");
        assert_eq!(prefs.theme, "system");
        assert_eq!(prefs.language, "auto");
        assert_eq!(prefs.compose_format, "html");
    }

    #[test]
    fn test_update_density() {
        let conn = open_test_db();

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: Some("compact".to_string()),
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(prefs.density, "compact");
        assert_eq!(prefs.theme, "system");
        assert_eq!(prefs.language, "auto");
    }

    #[test]
    fn test_update_theme() {
        let conn = open_test_db();

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: Some("dark".to_string()),
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(prefs.density, "comfortable");
        assert_eq!(prefs.theme, "dark");
    }

    #[test]
    fn test_update_all_fields() {
        let conn = open_test_db();

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: Some("compact".to_string()),
                theme: Some("light".to_string()),
                language: Some("sv".to_string()),
                compose_format: None,
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(prefs.density, "compact");
        assert_eq!(prefs.theme, "light");
        assert_eq!(prefs.language, "sv");
    }

    #[test]
    fn test_language_values() {
        let conn = open_test_db();
        for language in ["sv", "en", "de", "nb", "pt", "auto"] {
            let prefs = update_preferences(
                &conn,
                &UpdateDisplayPreferences { language: Some(language.to_string()), ..Default::default() },
            )
            .unwrap();
            assert_eq!(prefs.language, language);
        }
        for bad in ["", "xx", "no", "EN", "sv-SE", "pt-BR", "auto "] {
            let err = update_preferences(
                &conn,
                &UpdateDisplayPreferences { language: Some(bad.to_string()), ..Default::default() },
            )
            .unwrap_err().to_string();
            assert!(err.starts_with("Invalid language"), "{bad}: {err}");
        }
    }

    #[test]
    fn test_v062_moves_the_old_default_to_auto() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        // A database from before V062: a row on the old default and the column default 'en'.
        conn.execute_batch(include_str!("../../migrations/V013__display_preferences.sql")).unwrap();
        conn.execute("INSERT INTO display_preferences (id) VALUES (1)", []).unwrap();
        let before: String = conn.query_row("SELECT language FROM display_preferences", [], |r| r.get(0)).unwrap();
        assert_eq!(before, "en");
        conn.execute_batch(include_str!("../../migrations/V062__language_auto.sql")).unwrap();
        let after: String = conn.query_row("SELECT language FROM display_preferences", [], |r| r.get(0)).unwrap();
        assert_eq!(after, "auto");
    }

    #[test]
    fn test_new_row_gets_auto_language() {
        let conn = open_test_db();
        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences { theme: Some("dark".to_string()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(prefs.language, "auto");
    }

    #[test]
    fn test_invalid_density_rejected() {
        let conn = open_test_db();

        let result = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: Some("invalid".to_string()),
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        );

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid density"));
    }

    #[test]
    fn test_invalid_theme_rejected() {
        let conn = open_test_db();

        let result = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: Some("rainbow".to_string()),
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        );

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid theme"));
    }

    #[test]
    fn test_update_compose_format() {
        let conn = open_test_db();

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: Some("text".to_string()),
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(prefs.compose_format, "text");
        assert_eq!(prefs.density, "comfortable");
    }

    #[test]
    fn test_invalid_compose_format_rejected() {
        let conn = open_test_db();

        let result = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: Some("markdown".to_string()),
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        );

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid compose_format"));
    }

    #[test]
    fn test_empty_update_returns_defaults() {
        let conn = open_test_db();

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(prefs.density, "comfortable");
        assert_eq!(prefs.theme, "system");
    }

    #[test]
    fn test_read_defaults_animation_mode_none() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();

        assert_eq!(prefs.animation_mode, None);
    }

    #[test]
    fn test_update_animation_mode_valid() {
        let conn = open_test_db();

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: Some(Some("medium".to_string())),
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(prefs.animation_mode.as_deref(), Some("medium"));
    }

    #[test]
    fn test_update_animation_mode_invalid() {
        let conn = open_test_db();

        let result = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: Some(Some("ultra".to_string())),
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        );

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid animation_mode"));
    }

    #[test]
    fn test_update_animation_mode_null_clears_value() {
        let conn = open_test_db();

        let set_prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: Some(Some("medium".to_string())),
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(set_prefs.animation_mode.as_deref(), Some("medium"));

        let cleared_prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: Some(None),
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(cleared_prefs.animation_mode, None);
    }

    #[test]
    fn test_update_animation_mode_omitted_keeps_existing_value() {
        let conn = open_test_db();

        let set_prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: None,
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: Some(Some("subtle".to_string())),
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(set_prefs.animation_mode.as_deref(), Some("subtle"));

        let updated_prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences {
                density: Some("compact".to_string()),
                theme: None,
                language: None,
                compose_format: None,
                deep_index: None,
                animation_mode: None,
                mobile_nav_style: None,
                mobile_nav_tabs: None,
                mobile_compose: None,
                swipe_right: None,
                swipe_left: None,
                reader_swipe_right: None,
                reader_swipe_left: None,
                date_format: None,
                undo_send_delay: None,
                palette: None,
                custom_accent: None,
                custom_tint: None,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(updated_prefs.density, "compact");
        assert_eq!(updated_prefs.animation_mode.as_deref(), Some("subtle"));
    }

    #[test]
    fn folder_view_and_individual_pins_follow_folder_changes() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!(prefs.folder_view, "all");
        assert!(prefs.pinned_folders.is_empty());
        let pin = |name: &str, pinned| update_preferences(&conn, &UpdateDisplayPreferences {
            folder_pin: Some(FolderPin { name: name.into(), pinned }), ..Default::default()
        }).unwrap();
        update_preferences(&conn, &UpdateDisplayPreferences {
            folder_view: Some("unread_pinned".into()), ..Default::default()
        }).unwrap();
        for name in ["Work", "Work.Customers", "Workshop", "Receipts"] {
            crate::db::folders::insert_folder_if_new(&conn, name, Some("."), "").unwrap();
        }
        for name in ["Work", "Work.Customers", "Workshop", "Work.Customers"] {
            pin(name, true);
        }
        conn.execute("INSERT INTO messages (uid, folder, date) VALUES (1, 'Work.Customers', '')", []).unwrap();
        conn.execute("INSERT INTO tags (id, name) VALUES ('a','Work')", []).unwrap();
        conn.execute("INSERT INTO message_tags (tag_id, message_uid, message_folder) VALUES ('a',1,'Work.Customers')", []).unwrap();
        crate::db::folders::rename_folder_in_cache(&conn, "Work", "Clients").unwrap();
        let tagged: String = conn.query_row("SELECT message_folder FROM message_tags WHERE tag_id='a'", [], |r| r.get(0)).unwrap();
        assert_eq!(tagged, "Clients.Customers");
        assert!(update_preferences(&conn, &UpdateDisplayPreferences {
            folder_pin: Some(FolderPin { name: "Work".into(), pinned: true }), ..Default::default()
        }).is_err());
        // A second device adds a pin after the rename, using only the changed path.
        let prefs = pin("Receipts", true);
        assert_eq!(prefs.pinned_folders, ["Clients", "Clients.Customers", "Receipts", "Workshop"]);
        assert_eq!(prefs.folder_view, "unread_pinned");
        crate::db::folders::delete_folder_and_messages(&conn, "Clients").unwrap();
        assert_eq!(pin("Workshop", false).pinned_folders, ["Clients.Customers", "Receipts"]);
        assert!(update_preferences(&conn, &UpdateDisplayPreferences {
            folder_view: Some("invalid".into()), ..Default::default()
        }).is_err());
    }

    #[test]
    fn pins_of_folders_gone_elsewhere_are_not_given_out() {
        let conn = open_test_db();
        for name in ["Projects", "Old"] {
            crate::db::folders::insert_folder_if_new(&conn, name, Some("."), "").unwrap();
        }
        for name in ["Projects", "Old"] {
            update_preferences(&conn, &UpdateDisplayPreferences {
                folder_pin: Some(FolderPin { name: name.into(), pinned: true }), ..Default::default()
            }).unwrap();
        }
        // Renamed in another mail client: the sync drops "Old" from the cache, the pin row stays.
        conn.execute("DELETE FROM folders WHERE name = 'Old'", []).unwrap();
        assert_eq!(get_preferences(&conn).unwrap().pinned_folders, ["Projects"]);
        // The row is kept on purpose (a cache rebuilt from scratch must not lose pins),
        // so the folder showing up again brings its pin back.
        crate::db::folders::insert_folder_if_new(&conn, "Old", Some("."), "").unwrap();
        assert_eq!(get_preferences(&conn).unwrap().pinned_folders, ["Old", "Projects"]);
    }

    fn blank() -> UpdateDisplayPreferences {
        UpdateDisplayPreferences::default()
    }

    #[test]
    fn test_undo_send_delay_default_is_5() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!(prefs.undo_send_delay, 5);
    }

    #[test]
    fn test_undo_send_delay_round_trip() {
        let conn = open_test_db();
        for delay in [0_i64, 5, 10, 30, 60] {
            let prefs = update_preferences(&conn, &UpdateDisplayPreferences { undo_send_delay: Some(delay), ..blank() }).unwrap();
            assert_eq!(prefs.undo_send_delay, delay, "failed for delay={delay}");
        }
    }

    #[test]
    fn test_undo_send_delay_invalid_rejected() {
        let conn = open_test_db();
        assert!(update_preferences(&conn, &UpdateDisplayPreferences { undo_send_delay: Some(-1), ..blank() }).is_err());
        assert!(update_preferences(&conn, &UpdateDisplayPreferences { undo_send_delay: Some(61), ..blank() }).is_err());
    }

    #[test]
    fn test_undo_send_delay_none_keeps_existing() {
        let conn = open_test_db();
        update_preferences(&conn, &UpdateDisplayPreferences { undo_send_delay: Some(10), ..blank() }).unwrap();
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { density: Some("compact".to_string()), ..blank() }).unwrap();
        assert_eq!(prefs.undo_send_delay, 10);
    }

    #[test]
    fn test_layout_defaults() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!(prefs.reading_pane, "right");
        assert!(prefs.conversation_view);
        assert_eq!(prefs.mark_read_delay, 0);
        // Also once the row exists (the column defaults of V057).
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { density: Some("compact".to_string()), ..blank() }).unwrap();
        assert_eq!(prefs.reading_pane, "right");
        assert!(prefs.conversation_view);
        assert_eq!(prefs.mark_read_delay, 0);
    }

    #[test]
    fn test_reading_pane_round_trip_and_validation() {
        let conn = open_test_db();
        for pane in ["bottom", "off", "right"] {
            let prefs = update_preferences(&conn, &UpdateDisplayPreferences { reading_pane: Some(pane.to_string()), ..blank() }).unwrap();
            assert_eq!(prefs.reading_pane, pane);
        }
        let err = update_preferences(&conn, &UpdateDisplayPreferences { reading_pane: Some("left".to_string()), ..blank() }).unwrap_err().to_string();
        assert!(err.starts_with("Invalid reading_pane"), "{err}");
        assert_eq!(get_preferences(&conn).unwrap().reading_pane, "right");
    }

    #[test]
    fn test_conversation_view_round_trip() {
        let conn = open_test_db();
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { conversation_view: Some(false), ..blank() }).unwrap();
        assert!(!prefs.conversation_view);
        // Other updates leave it alone.
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".to_string()), ..blank() }).unwrap();
        assert!(!prefs.conversation_view);
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { conversation_view: Some(true), ..blank() }).unwrap();
        assert!(prefs.conversation_view);
    }

    #[test]
    fn test_archive_by_year_default_and_round_trip() {
        let conn = open_test_db();
        assert!(get_preferences(&conn).unwrap().archive_by_year);
        // The column default (V074) once the row exists.
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { density: Some("compact".to_string()), ..blank() }).unwrap();
        assert!(prefs.archive_by_year);
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { archive_by_year: Some(false), ..blank() }).unwrap();
        assert!(!prefs.archive_by_year);
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".to_string()), ..blank() }).unwrap();
        assert!(!prefs.archive_by_year, "other updates leave it alone");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { archive_by_year: Some(true), ..blank() }).unwrap();
        assert!(prefs.archive_by_year);
    }

    #[test]
    fn test_mark_read_delay_round_trip_and_validation() {
        let conn = open_test_db();
        for delay in [-1_i64, 0, 2, 5, 10, 60] {
            let prefs = update_preferences(&conn, &UpdateDisplayPreferences { mark_read_delay: Some(delay), ..blank() }).unwrap();
            assert_eq!(prefs.mark_read_delay, delay);
        }
        for bad in [-2_i64, 61] {
            let err = update_preferences(&conn, &UpdateDisplayPreferences { mark_read_delay: Some(bad), ..blank() }).unwrap_err().to_string();
            assert!(err.starts_with("Invalid mark_read_delay"), "{err}");
        }
        assert_eq!(get_preferences(&conn).unwrap().mark_read_delay, 60);
    }

    #[test]
    fn swipe_actions_default_and_round_trip() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!((prefs.swipe_right.as_str(), prefs.swipe_left.as_str()), ("read", "archive"));

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences { swipe_right: Some("snooze".into()), swipe_left: Some("none".into()), ..blank() },
        )
        .unwrap();
        assert_eq!((prefs.swipe_right.as_str(), prefs.swipe_left.as_str()), ("snooze", "none"));

        // Other fields leave them alone.
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { density: Some("compact".into()), ..blank() }).unwrap();
        assert_eq!((prefs.swipe_right.as_str(), prefs.swipe_left.as_str()), ("snooze", "none"));
    }

    #[test]
    fn swipe_actions_reject_unknown_values() {
        let conn = open_test_db();
        let err = update_preferences(&conn, &UpdateDisplayPreferences { swipe_left: Some("explode".into()), ..blank() }).unwrap_err().to_string();
        assert!(err.starts_with("Invalid swipe_left:"), "{err}");
        let err = update_preferences(&conn, &UpdateDisplayPreferences { swipe_right: Some("".into()), ..blank() }).unwrap_err().to_string();
        assert!(err.starts_with("Invalid swipe_right:"), "{err}");
        // A rejected update changes nothing.
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!((prefs.swipe_right.as_str(), prefs.swipe_left.as_str()), ("read", "archive"));
    }

    #[test]
    fn reader_swipe_actions_default_round_trip_and_validation() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!((prefs.reader_swipe_right.as_str(), prefs.reader_swipe_left.as_str()), ("back", "next"));

        let prefs = update_preferences(
            &conn,
            &UpdateDisplayPreferences { reader_swipe_right: Some("previous".into()), reader_swipe_left: Some("none".into()), ..blank() },
        )
        .unwrap();
        assert_eq!((prefs.reader_swipe_right.as_str(), prefs.reader_swipe_left.as_str()), ("previous", "none"));
        // The list's swipe settings are separate.
        assert_eq!((prefs.swipe_right.as_str(), prefs.swipe_left.as_str()), ("read", "archive"));

        // A list action is not a reader action, and the other way round.
        let err = update_preferences(&conn, &UpdateDisplayPreferences { reader_swipe_left: Some("archive".into()), ..blank() }).unwrap_err().to_string();
        assert!(err.starts_with("Invalid reader_swipe_left:"), "{err}");
        let err = update_preferences(&conn, &UpdateDisplayPreferences { swipe_left: Some("next".into()), ..blank() }).unwrap_err().to_string();
        assert!(err.starts_with("Invalid swipe_left:"), "{err}");
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!(prefs.reader_swipe_left, "none");
    }

    #[test]
    fn full_text_indexing_is_on_for_new_users_and_a_choice_is_kept() {
        let conn = crate::db::pool::open_test_db();
        assert!(get_preferences(&conn).unwrap().deep_index, "no row yet: on");
        // The first saved preference (any) creates the row with indexing on.
        update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert!(get_preferences(&conn).unwrap().deep_index);
        // Turned off by the user: stays off.
        update_preferences(&conn, &UpdateDisplayPreferences { deep_index: Some(false), ..Default::default() }).unwrap();
        assert!(!get_preferences(&conn).unwrap().deep_index);
    }


    #[test]
    fn light_emails_dark_defaults_to_dim_and_round_trips() {
        let conn = crate::db::pool::open_test_db();
        assert_eq!(get_preferences(&conn).unwrap().light_emails_dark, "dim");
        for v in ["invert", "show", "dim"] {
            let prefs = update_preferences(&conn, &UpdateDisplayPreferences { light_emails_dark: Some(v.into()), ..Default::default() }).unwrap();
            assert_eq!(prefs.light_emails_dark, v);
        }
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { light_emails_dark: Some("invert".into()), ..Default::default() }).unwrap();
        let prefs2 = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!((prefs.light_emails_dark.as_str(), prefs2.light_emails_dark.as_str()), ("invert", "invert"), "other updates leave it alone");
        assert!(update_preferences(&conn, &UpdateDisplayPreferences { light_emails_dark: Some("bright".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn keyboard_shortcuts_default_to_gmail_and_round_trip() {
        let conn = crate::db::pool::open_test_db();
        assert_eq!(get_preferences(&conn).unwrap().keyboard_shortcuts, "gmail");
        for v in ["outlook", "thunderbird", "off", "gmail"] {
            let prefs = update_preferences(&conn, &UpdateDisplayPreferences { keyboard_shortcuts: Some(v.into()), ..Default::default() }).unwrap();
            assert_eq!(prefs.keyboard_shortcuts, v);
        }
        update_preferences(&conn, &UpdateDisplayPreferences { keyboard_shortcuts: Some("outlook".into()), ..Default::default() }).unwrap();
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.keyboard_shortcuts, "outlook", "other updates leave it alone");
        for bad in ["vim", "", "Gmail"] {
            assert!(update_preferences(&conn, &UpdateDisplayPreferences { keyboard_shortcuts: Some(bad.into()), ..Default::default() }).is_err(), "{bad}");
        }
        assert_eq!(get_preferences(&conn).unwrap().keyboard_shortcuts, "outlook", "a rejected value changes nothing");
    }

    fn shortcut_change(json: serde_json::Value) -> UpdateDisplayPreferences {
        serde_json::from_value(serde_json::json!({ "shortcut_overrides": json })).unwrap()
    }

    #[test]
    fn shortcut_overrides_are_kept_per_set_and_merge_per_action() {
        let conn = crate::db::pool::open_test_db();
        assert!(get_preferences(&conn).unwrap().keyboard_shortcut_overrides.is_empty());

        update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "gmail", "actions": { "archive": ["y"] } }))).unwrap();
        update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "outlook", "actions": { "archive": ["Ctrl+e"] } }))).unwrap();
        // Another device changes another action: both stay; a repeated key is kept once.
        let prefs = update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "gmail", "actions": { "delete": [" #", "#", "g x"], "spam": [] } }))).unwrap();
        let gmail = &prefs.keyboard_shortcut_overrides["gmail"];
        assert_eq!(gmail["archive"], vec!["y"]);
        assert_eq!(gmail["delete"], vec!["#", "g x"]);
        assert!(gmail["spam"].is_empty(), "[] keeps the action without a key");
        assert_eq!(prefs.keyboard_shortcut_overrides["outlook"]["archive"], vec!["Ctrl+e"]);

        // Switching sets leaves the changes alone.
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { keyboard_shortcuts: Some("thunderbird".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.keyboard_shortcut_overrides["gmail"]["archive"], vec!["y"]);

        // null takes the set's own key again; reset drops the whole set.
        let prefs = update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "gmail", "actions": { "archive": null } }))).unwrap();
        assert!(!prefs.keyboard_shortcut_overrides["gmail"].contains_key("archive"));
        let prefs = update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "gmail", "reset": true }))).unwrap();
        assert!(!prefs.keyboard_shortcut_overrides.contains_key("gmail"), "an emptied set is left out");
        assert!(prefs.keyboard_shortcut_overrides.contains_key("outlook"));
        let stored: i64 = conn.query_row("SELECT COUNT(*) FROM user_meta WHERE key = 'display.shortcuts.gmail'", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, 0, "no empty row left behind");

        // Reset with new keys: the set's other changes go, the new ones stay.
        let prefs = update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "outlook", "reset": true, "actions": { "star": ["s"] } }))).unwrap();
        assert_eq!(prefs.keyboard_shortcut_overrides["outlook"].len(), 1);
        assert_eq!(prefs.keyboard_shortcut_overrides["outlook"]["star"], vec!["s"]);
    }

    #[test]
    fn shortcut_overrides_refuse_bad_changes() {
        let conn = crate::db::pool::open_test_db();
        update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "gmail", "actions": { "archive": ["y"] } }))).unwrap();
        let too_many_keys: Vec<String> = (0..=MAX_KEYS_PER_SHORTCUT).map(|i| format!("Alt+{i}")).collect();
        for bad in [
            serde_json::json!({ "preset": "off", "actions": { "archive": ["y"] } }),
            serde_json::json!({ "preset": "vim", "actions": { "archive": ["y"] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "arch ive": ["y"] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "": ["y"] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "archive": [""] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "archive": ["  "] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "archive": ["g i x"] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "archive": ["a\u{7}"] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "archive": ["x".repeat(MAX_SHORTCUT_KEY_LEN + 1)] } }),
            serde_json::json!({ "preset": "gmail", "actions": { "archive": too_many_keys } }),
        ] {
            let err = update_preferences(&conn, &shortcut_change(bad.clone())).unwrap_err();
            assert!(matches!(err, PrefsError::Invalid { field: "shortcut_overrides", .. }), "{bad}: {err}");
        }
        let many: serde_json::Map<String, serde_json::Value> =
            (0..=MAX_SHORTCUT_OVERRIDES).map(|i| (format!("action{i}"), serde_json::json!(["y"]))).collect();
        assert!(update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "gmail", "actions": many }))).is_err());
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!(prefs.keyboard_shortcut_overrides["gmail"].len(), 1, "a refused change writes nothing");

        // A stored value that does not read counts as no changes.
        conn.execute("UPDATE user_meta SET value = 'not json' WHERE key = 'display.shortcuts.gmail'", []).unwrap();
        assert!(get_preferences(&conn).unwrap().keyboard_shortcut_overrides.is_empty());
        update_preferences(&conn, &shortcut_change(serde_json::json!({ "preset": "gmail", "actions": { "star": ["s"] } }))).unwrap();
        assert_eq!(get_preferences(&conn).unwrap().keyboard_shortcut_overrides["gmail"]["star"], vec!["s"]);
    }

    #[test]
    fn quick_filters_default_to_all_and_round_trip() {
        let conn = crate::db::pool::open_test_db();
        let set = |v: Option<&str>| {
            update_preferences(&conn, &UpdateDisplayPreferences { quick_filters: Some(v.map(String::from)), ..Default::default() })
        };
        assert_eq!(get_preferences(&conn).unwrap().quick_filters, None, "no row yet: the default");
        assert_eq!(set(Some("")).unwrap().quick_filters.as_deref(), Some(""), "none");
        assert_eq!(set(Some("unread")).unwrap().quick_filters.as_deref(), Some("unread"));
        assert_eq!(
            set(Some("attachments, unread,attachments")).unwrap().quick_filters.as_deref(),
            Some("unread,attachments"),
            "canonical order, no repeats"
        );
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.quick_filters.as_deref(), Some("unread,attachments"), "other updates leave it alone");
        for bad in ["starred", "unread,bogus", ",", "Unread"] {
            assert!(set(Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(get_preferences(&conn).unwrap().quick_filters.as_deref(), Some("unread,attachments"), "a rejected value changes nothing");
        assert_eq!(set(None).unwrap().quick_filters, None, "null goes back to the default");
    }

    #[test]
    fn inbox_by_account_defaults_on_and_round_trips() {
        let conn = crate::db::pool::open_test_db();
        assert!(get_preferences(&conn).unwrap().inbox_by_account, "on by default, as before");
        let set = |u: UpdateDisplayPreferences| update_preferences(&conn, &u).unwrap();
        assert!(!set(UpdateDisplayPreferences { inbox_by_account: Some(false), ..Default::default() }).inbox_by_account);
        assert!(!set(UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).inbox_by_account, "other updates leave it alone");
        assert!(set(UpdateDisplayPreferences { inbox_by_account: Some(true), ..Default::default() }).inbox_by_account);
    }

    #[test]
    fn sender_images_and_list_circles_are_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!(prefs.sender_images, "contacts,bimi", "contact photos and BIMI by default");
        assert!(prefs.list_avatars_phone, "circles on phones, as before");
        assert!(!prefs.list_avatars_wide, "none in wide layouts, as before");

        let set = |u: UpdateDisplayPreferences| update_preferences(&conn, &u);
        let prefs = set(UpdateDisplayPreferences {
            sender_images: Some("favicon, contacts,gravatar".into()),
            list_avatars_phone: Some(false),
            list_avatars_wide: Some(true),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(prefs.sender_images, "contacts,gravatar,favicon", "canonical order");
        assert!(!prefs.list_avatars_phone && prefs.list_avatars_wide);
        assert_eq!(sender_images(&conn).unwrap(), "contacts,gravatar,favicon");

        let prefs = set(UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.sender_images, "contacts,gravatar,favicon", "other updates leave it alone");
        assert!(set(UpdateDisplayPreferences { sender_images: Some("contacts,clearbit".into()), ..Default::default() }).is_err());
        assert_eq!(get_preferences(&conn).unwrap().sender_images, "contacts,gravatar,favicon", "a rejected value changes nothing");
        assert_eq!(set(UpdateDisplayPreferences { sender_images: Some(String::new()), ..Default::default() }).unwrap().sender_images, "", "none");
    }

    #[test]
    fn after_delete_defaults_to_next_and_is_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert_eq!(get_preferences(&conn).unwrap().after_delete, "next", "opens the next message, as before");
        let set = |v: &str| update_preferences(&conn, &UpdateDisplayPreferences { after_delete: Some(v.into()), ..Default::default() });
        assert_eq!(set("list").unwrap().after_delete, "list");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.after_delete, "list", "other updates leave it alone");
        assert!(set("previous").is_err());
        assert_eq!(get_preferences(&conn).unwrap().after_delete, "list", "a rejected value changes nothing");
        assert_eq!(set("next").unwrap().after_delete, "next");
    }

    #[test]
    fn account_colours_default_to_automatic_dots_and_round_trip() {
        let conn = open_test_db();
        let prefs = get_preferences(&conn).unwrap();
        assert_eq!((prefs.mailbox_colour.as_str(), prefs.account_dots), ("auto", true), "automatic colour, dots on");
        let set = |u: UpdateDisplayPreferences| update_preferences(&conn, &u);
        let prefs = set(UpdateDisplayPreferences { mailbox_colour: Some("green".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.mailbox_colour, "green");
        let prefs = set(UpdateDisplayPreferences { account_dots: Some(false), ..Default::default() }).unwrap();
        assert_eq!((prefs.mailbox_colour.as_str(), prefs.account_dots), ("green", false), "dots off keeps the colour");
        assert!(set(UpdateDisplayPreferences { mailbox_colour: Some("#00ff00".into()), ..Default::default() }).is_err());
        assert_eq!(get_preferences(&conn).unwrap().mailbox_colour, "green", "a rejected value changes nothing");
        let prefs = set(UpdateDisplayPreferences { mailbox_colour: Some("none".into()), account_dots: Some(true), ..Default::default() }).unwrap();
        assert_eq!((prefs.mailbox_colour.as_str(), prefs.account_dots), ("none", true));
    }

    #[test]
    fn chat_layout_defaults_to_auto_and_is_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert_eq!(get_preferences(&conn).unwrap().chat_layout, "auto", "per network");
        let set = |v: &str| update_preferences(&conn, &UpdateDisplayPreferences { chat_layout: Some(v.into()), ..Default::default() });
        assert_eq!(set("compact").unwrap().chat_layout, "compact");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.chat_layout, "compact", "other updates leave it alone");
        assert!(set("cards").is_err());
        assert_eq!(get_preferences(&conn).unwrap().chat_layout, "compact", "a rejected value changes nothing");
        assert_eq!(set("bubbles").unwrap().chat_layout, "bubbles");
        assert_eq!(set("auto").unwrap().chat_layout, "auto");
    }

    #[test]
    fn text_contrast_defaults_to_standard_and_is_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert_eq!(get_preferences(&conn).unwrap().text_contrast, "standard");
        let set = |v: &str| update_preferences(&conn, &UpdateDisplayPreferences { text_contrast: Some(v.into()), ..Default::default() });
        assert_eq!(set("high").unwrap().text_contrast, "high");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { palette: Some("forest".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.text_contrast, "high", "a palette change keeps it");
        assert!(set("max").is_err());
        assert_eq!(get_preferences(&conn).unwrap().text_contrast, "high", "a rejected value changes nothing");
        assert_eq!(set("standard").unwrap().text_contrast, "standard");
    }

    #[test]
    fn chat_status_updates_default_to_hidden_and_are_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert!(!get_preferences(&conn).unwrap().chat_status_updates, "hidden by default");
        assert!(!chat_status_updates(&conn).unwrap());
        let set = |on: bool| update_preferences(&conn, &UpdateDisplayPreferences { chat_status_updates: Some(on), ..Default::default() });
        assert!(set(true).unwrap().chat_status_updates);
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert!(prefs.chat_status_updates, "other updates leave it alone");
        assert!(chat_status_updates(&conn).unwrap());
        assert!(!set(false).unwrap().chat_status_updates);
    }

    #[test]
    fn chat_send_typing_defaults_to_on_and_is_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert!(get_preferences(&conn).unwrap().chat_send_typing, "on by default");
        assert!(chat_send_typing(&conn).unwrap());
        let set = |on: bool| update_preferences(&conn, &UpdateDisplayPreferences { chat_send_typing: Some(on), ..Default::default() });
        assert!(!set(false).unwrap().chat_send_typing);
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert!(!prefs.chat_send_typing, "other updates leave it alone");
        assert!(!chat_send_typing(&conn).unwrap());
        assert!(set(true).unwrap().chat_send_typing);
    }

    #[test]
    fn chat_media_retention_defaults_to_90_days_and_is_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert_eq!(get_preferences(&conn).unwrap().chat_media_retention, "90");
        let set = |v: &str| update_preferences(&conn, &UpdateDisplayPreferences { chat_media_retention: Some(v.into()), ..Default::default() });
        assert_eq!(set("forever").unwrap().chat_media_retention, "forever");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.chat_media_retention, "forever", "other updates leave it alone");
        assert!(set("7").is_err());
        assert_eq!(chat_media_retention(&conn).unwrap(), "forever", "a rejected value changes nothing");
        assert_eq!(set("30").unwrap().chat_media_retention, "30");
    }

    #[test]
    fn reading_pane_buttons_defaults_to_auto_and_is_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert_eq!(get_preferences(&conn).unwrap().reading_pane_buttons, "auto");
        let set = |v: &str| update_preferences(&conn, &UpdateDisplayPreferences { reading_pane_buttons: Some(v.into()), ..Default::default() });
        assert_eq!(set("icons").unwrap().reading_pane_buttons, "icons");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.reading_pane_buttons, "icons", "other updates leave it alone");
        assert!(set("labels").is_err());
        assert_eq!(get_preferences(&conn).unwrap().reading_pane_buttons, "icons", "a rejected value changes nothing");
        assert_eq!(set("text").unwrap().reading_pane_buttons, "text");
        assert_eq!(set("auto").unwrap().reading_pane_buttons, "auto");
    }

    #[test]
    fn calendar_task_lists_show_by_default_and_are_hidden_one_by_one() {
        let conn = crate::db::pool::open_test_db();
        assert!(get_preferences(&conn).unwrap().calendar_hidden_task_lists.is_empty(), "every list shows");
        let set = |id: i64, shown: bool| update_preferences(&conn, &UpdateDisplayPreferences { calendar_task_list: Some(CalendarTaskList { id, shown }), ..Default::default() });
        assert_eq!(set(7, false).unwrap().calendar_hidden_task_lists, [7]);
        assert_eq!(set(3, false).unwrap().calendar_hidden_task_lists, [3, 7], "sorted, the other list kept");
        assert_eq!(set(7, false).unwrap().calendar_hidden_task_lists, [3, 7], "hiding twice keeps one");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.calendar_hidden_task_lists, [3, 7], "other updates leave it alone");
        assert_eq!(set(3, true).unwrap().calendar_hidden_task_lists, [7]);
        assert_eq!(set(42, true).unwrap().calendar_hidden_task_lists, [7], "showing a shown list changes nothing");
        assert!(set(0, false).is_err());
        assert!(set(-5, false).is_err());
        assert_eq!(calendar_hidden_task_lists(&conn).unwrap(), [7], "a rejected value changes nothing");
    }

    #[test]
    fn calendar_quick_hidden_defaults_to_none_and_is_kept_in_user_meta() {
        let conn = crate::db::pool::open_test_db();
        assert!(get_preferences(&conn).unwrap().calendar_quick_hidden.is_empty(), "every calendar shows");
        let one = |key: &str, shown: bool| {
            update_preferences(&conn, &UpdateDisplayPreferences { calendar_quick: Some(CalendarQuickChoice { key: key.into(), shown }), ..Default::default() })
        };
        let all = |keys: &[&str]| {
            update_preferences(&conn, &UpdateDisplayPreferences { calendar_quick_hidden: Some(keys.iter().map(|k| k.to_string()).collect()), ..Default::default() })
        };
        assert_eq!(one("cal:4", false).unwrap().calendar_quick_hidden, ["cal:4"]);
        assert_eq!(one("google:2:holidays@group.v.calendar.google.com", false).unwrap().calendar_quick_hidden, ["cal:4", "google:2:holidays@group.v.calendar.google.com"]);
        assert_eq!(one("cal:4", false).unwrap().calendar_quick_hidden.len(), 2, "hiding twice keeps one");
        let prefs = update_preferences(&conn, &UpdateDisplayPreferences { theme: Some("dark".into()), ..Default::default() }).unwrap();
        assert_eq!(prefs.calendar_quick_hidden.len(), 2, "other updates leave it alone");
        assert_eq!(calendar_quick_hidden(&conn).unwrap(), prefs.calendar_quick_hidden, "kept in user_meta");
        assert_eq!(one("cal:4", true).unwrap().calendar_quick_hidden, ["google:2:holidays@group.v.calendar.google.com"]);
        let share = "share:0123456789abcdef0123456789abcdef";
        assert_eq!(all(&["rave:1", "tasks:3", "rave:1", share]).unwrap().calendar_quick_hidden, ["rave:1", "tasks:3", share], "replaced, repeats dropped");
        assert!(all(&[]).unwrap().calendar_quick_hidden.is_empty(), "show all");
        for bad in ["", "rave", "rave:0", "shared:9", "share:9", "share:0123456789ABCDEF0123456789ABCDEF", "sub:2", "cal:", "cal:0", "cal:-1", "cal:x", "tasks:+3", "google:2", "google:0:x", "google:2: ", "mail:1", "cal:1\n"] {
            assert!(one(bad, false).is_err(), "{bad:?} refused");
            assert!(all(&[bad]).is_err(), "{bad:?} refused in a list");
        }
        assert!(all(&[&"x".repeat(600)]).is_err());
        assert!(calendar_quick_hidden(&conn).unwrap().is_empty(), "a rejected value changes nothing");
    }

    #[test]
    fn calendar_quick_hidden_is_bounded_and_ignores_junk() {
        let conn = crate::db::pool::open_test_db();
        meta_set(&conn, META_CALENDAR_QUICK_HIDDEN, "not json").unwrap();
        assert!(calendar_quick_hidden(&conn).unwrap().is_empty());
        meta_set(&conn, META_CALENDAR_QUICK_HIDDEN, r#"["cal:2","bogus","cal:2","rave:1"]"#).unwrap();
        assert_eq!(calendar_quick_hidden(&conn).unwrap(), ["cal:2", "rave:1"]);
        let full: Vec<String> = (1..=MAX_CALENDAR_QUICK_HIDDEN).map(|i| format!("cal:{i}")).collect();
        meta_set(&conn, META_CALENDAR_QUICK_HIDDEN, &serde_json::to_string(&full).unwrap()).unwrap();
        let hide = |key: &str| update_preferences(&conn, &UpdateDisplayPreferences { calendar_quick: Some(CalendarQuickChoice { key: key.into(), shown: false }), ..Default::default() });
        assert!(hide("cal:5000").is_err(), "no more than the bound");
        assert!(hide("cal:5").is_ok(), "an already hidden calendar is fine");
        let too_many: Vec<String> = (1..=MAX_CALENDAR_QUICK_HIDDEN as i64 + 1).map(|i| format!("cal:{i}")).collect();
        assert!(update_preferences(&conn, &UpdateDisplayPreferences { calendar_quick_hidden: Some(too_many), ..Default::default() }).is_err());
    }

    #[test]
    fn calendar_hidden_task_lists_are_bounded_and_ignore_junk() {
        let conn = crate::db::pool::open_test_db();
        meta_set(&conn, META_CALENDAR_HIDDEN_TASK_LISTS, "5,x,,-2,5,1").unwrap();
        assert_eq!(calendar_hidden_task_lists(&conn).unwrap(), [1, 5]);
        let full = (1..=MAX_CALENDAR_HIDDEN_TASK_LISTS as i64).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        meta_set(&conn, META_CALENDAR_HIDDEN_TASK_LISTS, &full).unwrap();
        let hide = |id: i64| update_preferences(&conn, &UpdateDisplayPreferences { calendar_task_list: Some(CalendarTaskList { id, shown: false }), ..Default::default() });
        assert!(hide(5000).is_err(), "no more than the bound");
        assert!(hide(5).is_ok(), "an already hidden list is fine");
        assert_eq!(calendar_hidden_task_lists(&conn).unwrap().len(), MAX_CALENDAR_HIDDEN_TASK_LISTS);
    }
}
