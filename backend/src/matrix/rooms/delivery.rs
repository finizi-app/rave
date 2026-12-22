//! Use explicit public receipts only. The UI SDK also generates implicit
//! receipts when someone sends a message, which isn't proof they read it.
use super::{Room, RoomMeta, Value};
use matrix_sdk::{RoomMemberships, ruma::events::receipt::{ReceiptThread, ReceiptType}};
use std::collections::{HashMap, HashSet};
use serde_json::json;

/// How many receipt lookups in the store the walk may make for events newer
/// than the page (each event's read receipts, per thread scope).
const MAX_STORE_READS_ABOVE_PAGE: usize = 200;

#[derive(Default)]
struct Confirmation {
    state: Option<&'static str>,
    delivered: HashSet<String>,
}

impl Confirmation {
    fn update(&mut self, content: &Value, recipient: impl Fn(&str) -> bool) {
        match content["status"].as_str() {
            Some("SUCCESS") => {
                self.state = Some("sent");
                if let Some(users) = content["delivered_to_users"].as_array() {
                    self.delivered.extend(users.iter().filter_map(Value::as_str).filter(|u| recipient(u)).map(str::to_owned));
                }
            }
            // Scan newest first. Never downgrade a successful transmission.
            Some("FAIL_PERMANENT" | "FAIL_RETRIABLE") if self.state.is_none() => self.state = Some("failed"),
            Some("PENDING") if self.state.is_none() => self.state = Some("sending"),
            _ => {}
        }
    }

    fn status(&self, readers: &HashSet<String>, total: Option<usize>, bridged: bool) -> Value {
        let delivered = readers.len() + self.delivered.difference(readers).count();
        // A later read marker covers the room timeline, including messages
        // that never made it through the bridge. Respect explicit failures.
        if matches!(self.state, Some("failed" | "sending")) {
            return json!({"state": self.state, "read": 0, "delivered": 0, "total": total});
        }
        let state = if !readers.is_empty() { "read" }
            else if delivered > 0 { "delivered" }
            else if let Some(state) = self.state { state }
            else if bridged { return Value::Null }
            else { "sent" };
        json!({"state": state, "read": readers.len(), "delivered": delivered, "total": total})
    }
}

impl RoomMeta {
    pub async fn add_delivery(&self, room: &Room, bridged: bool, messages: &mut [Value]) {
        let mut outgoing = HashMap::new();
        let mut threads = HashMap::new();
        for (i, message) in messages.iter().enumerate() {
            let Some(id) = message["event_id"].as_str() else { continue };
            if message["own"] == true {
                outgoing.insert(id.to_owned(), i);
            }
            if let Some(root) = message["thread_root"].as_str() {
                threads.insert(id.to_owned(), root.to_owned());
            }
        }
        if outgoing.is_empty() { return }
        let Some(store) = self.client.event_cache() else { return };
        let Ok((cache, _handles)) = store.room(room.room_id()).await else { return };
        let Ok(events) = cache.events().await else { return };
        let info = self.bridge(room).await.info;
        let bots = self.bots_of(room).await;
        let service = room.service_members();
        let recipient = |u: &str| !self.is_own(u) && !bots.iter().any(|b| b == u)
            && !service.as_ref().is_some_and(|ids| ids.iter().any(|id| id.as_str() == u));
        let members = room.human_member_ids(RoomMemberships::JOIN).await.unwrap_or_default();
        let people: HashSet<_> = members.iter().map(|u| u.as_str()).filter(|u| recipient(u)).collect();
        let direct = match info.as_ref().and_then(|b| b.room_type.as_deref()) {
            Some("dm") => true,
            Some(_) => false,
            None => room.is_direct().await.unwrap_or(false) && people.len() <= 1,
        };
        let complete = room.are_members_synced()
            || (!members.is_empty() && members.len() as u64 == room.joined_members_count());
        let mut total = if direct { Some(1) }
            else if complete && !people.is_empty() { Some(people.len()) }
            else { None };
        // For small rooms, look up the latest marker per person. In large
        // or lazily loaded rooms, look up receipts by event instead.
        let by_event = people.is_empty() || (!direct && !complete) || people.len() > events.len();
        let mut markers = HashMap::<String, Vec<(ReceiptThread, String)>>::new();
        if !by_event {
            for user in members.iter().filter(|u| people.contains(u.as_str())) {
                for scope in [ReceiptThread::Unthreaded, ReceiptThread::Main] {
                    if let Ok(Some((id, _))) = room.load_user_receipt(ReceiptType::Read, &scope, user).await {
                        markers.entry(id.to_string()).or_default().push((scope, user.to_string()));
                    }
                }
            }
        }
        // The walk starts at the newest cached event and stops past the page's
        // oldest own message. Receipts read from the store for events newer
        // than the page are capped (paging far back in a long room must not
        // read the store per event); markers and send statuses are in memory.
        let page: HashSet<String> = messages.iter().filter_map(|m| m["event_id"].as_str().map(str::to_owned)).collect();
        let mut store_reads_above = MAX_STORE_READS_ABOVE_PAGE;
        let mut scoped = HashMap::<ReceiptThread, HashSet<String>>::new();
        let mut confirmations = HashMap::<String, Confirmation>::new();
        for ev in events.iter().rev() {
            let Some(id) = ev.event_id() else { continue };
            let scope = threads.get(id.as_str()).and_then(|root| matrix_sdk::ruma::EventId::parse(root).ok())
                .map_or(ReceiptThread::Main, ReceiptThread::Thread);
            for (thread, user) in markers.remove(id.as_str()).unwrap_or_default() {
                scoped.entry(thread).or_default().insert(user);
            }
            let in_page = page.contains(id.as_str());
            for thread in [ReceiptThread::Unthreaded, scope.clone()] {
                if !(by_event || matches!(thread, ReceiptThread::Thread(_))) {
                    continue;
                }
                if !in_page {
                    if store_reads_above == 0 {
                        continue;
                    }
                    store_reads_above -= 1;
                }
                if let Ok(list) = room.load_event_receipts(ReceiptType::Read, &thread, id).await
                {
                    scoped.entry(thread).or_default().extend(list.into_iter()
                        .filter(|(u, _)| recipient(u.as_str())).map(|(u, _)| u.to_string()));
                }
            }
            let Some(sender) = ev.sender() else { continue };
            match ev.kind.event_type().as_deref() {
                Some("com.beeper.message_send_status") if bridged && info.as_ref().and_then(|b| b.bot.as_deref()) == Some(sender.as_str()) => {
                    let Ok(Some(content)) = ev.raw().get_field::<Value>("content") else { continue };
                    if let Some(target) = content["m.relates_to"]["event_id"].as_str() {
                        confirmations.entry(target.to_owned()).or_default().update(&content, recipient);
                    }
                }
                // Current membership cannot establish historical recipients.
                Some("m.room.member") if !direct => total = None,
                _ => {
                    let Some(i) = outgoing.remove(id.as_str()) else { continue };
                    let readers: HashSet<_> = [ReceiptThread::Unthreaded, scope].iter()
                        .filter_map(|key| scoped.get(key)).flatten().cloned().collect();
                    let c = confirmations.remove(id.as_str()).unwrap_or_default();
                    let known = total.filter(|&n| if direct { readers.union(&c.delivered).count() <= n }
                        else { readers.union(&c.delivered).all(|u| people.contains(u.as_str())) });
                    let status = c.status(&readers, known, bridged);
                    if !status.is_null() { messages[i]["delivery_status"] = status }
                    if outgoing.is_empty() { break }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_markers_do_not_make_failed_sends_look_read() {
        let mut c = Confirmation::default();
        let readers = HashSet::from(["bob".to_owned()]);
        c.update(&json!({"status":"FAIL_PERMANENT"}), |_| true);
        assert_eq!(c.status(&readers, Some(1), true)["state"], "failed");
        c.update(&json!({"status":"SUCCESS"}), |_| true);
        assert_eq!(c.status(&readers, Some(1), true)["state"], "read");
    }

    #[test]
    fn sent_is_distinct_from_delivery() {
        let mut c = Confirmation::default();
        let readers = HashSet::new();
        c.update(&json!({"status":"PENDING"}), |_| true);
        assert_eq!(c.status(&readers, Some(2), true)["state"], "sending");
        c.update(&json!({"status":"SUCCESS","delivered_to_users":[]}), |_| true);
        assert_eq!(c.status(&readers, Some(2), true)["state"], "sent");
        c.update(&json!({"status":"SUCCESS","delivered_to_users":["bob"]}), |_| true);
        assert_eq!(c.status(&readers, Some(2), true)["delivered"], 1);
        c.update(&json!({"status":"SUCCESS","delivered_to_users":["alice"]}), |_| true);
        assert_eq!(c.status(&readers, Some(2), true)["delivered"], 2);
    }

    #[test]
    fn distinct_confirmations_and_no_regression() {
        let mut c = Confirmation::default();
        let mut readers = HashSet::new();
        assert!(c.status(&readers, None, true).is_null());
        assert_eq!(c.status(&readers, None, false)["state"], "sent");
        c.update(&json!({"status":"SUCCESS","delivered_to_users":["alice","alice","bot","self"]}), |u| u == "alice");
        c.update(&json!({"status":"FAIL_PERMANENT"}), |_| true);
        assert_eq!(c.status(&readers, Some(2), true)["state"], "delivered");
        readers.insert("alice".into());
        assert_eq!(c.status(&readers, Some(2), true)["delivered"], 1);
        readers.insert("bob".into());
        assert_eq!(c.status(&readers, None, true), json!({"state":"read","read":2,"delivered":2,"total":null}));
    }
}
