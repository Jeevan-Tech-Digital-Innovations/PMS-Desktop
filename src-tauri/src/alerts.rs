//! Review and completion alerts: which of the notifications PMS-API stored for this person become a desktop
//! notification, and what it says. Pure, plus the small file that remembers what was already shown.
//!
//! PMS-API decides who is told (project manager and task creator, never the person who made the change). This
//! only reads: nothing is marked as read, so the bell in PMS web is not affected.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

const FILE_NAME: &str = "alerts-seen.json";
/// More new ones than this at once (first check of the morning) become one summary.
const MAX_SINGLE: usize = 2;
/// The list is loaded when the unread count changes. One read and one new cancel out, so load it now and then anyway.
const FULL_CHECK: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub title: String,
    pub body: String,
}

/// Highest notification id in the list (0 when empty).
fn newest_id(list: &[Value]) -> i64 {
    list.iter().filter_map(id).max().unwrap_or(0)
}

fn id(n: &Value) -> Option<i64> {
    n.get("id").and_then(|v| v.as_i64())
}

fn text<'a>(n: &'a Value, key: &str) -> &'a str {
    n.get(key).and_then(|v| v.as_str()).unwrap_or("").trim()
}

fn is_review(n: &Value) -> bool {
    text(n, "notificationType").eq_ignore_ascii_case("REVIEW")
}

fn is_completed(n: &Value) -> bool {
    text(n, "notificationType").eq_ignore_ascii_case("COMPLETED")
}

/// PMS-API starts the message with the sender's email; show their name instead when it is known.
fn body(n: &Value) -> String {
    let message = text(n, "message");
    let name = text(n, "senderName");
    match message.split_once(' ') {
        Some((first, rest)) if first.contains('@') && !name.is_empty() => format!("{name} {rest}"),
        _ => message.to_string(),
    }
}

/// Alerts for the unread review / completed notifications newer than `seen`, oldest first.
pub fn build(list: &[Value], seen: i64) -> Vec<Alert> {
    let mut new: Vec<&Value> = list
        .iter()
        .filter(|n| id(n).is_some_and(|i| i > seen))
        .filter(|n| n.get("isRead").and_then(|r| r.as_bool()) != Some(true))
        .filter(|n| is_review(n) || is_completed(n))
        .collect();
    new.sort_by_key(|n| id(n));
    if new.len() > MAX_SINGLE {
        let reviews = new.iter().filter(|n| is_review(n)).count();
        let completed = new.len() - reviews;
        let body = match (reviews, completed) {
            (r, 0) => format!("{r} tasks are ready for your review."),
            (0, c) => format!("{c} tasks were completed."),
            (r, c) => format!("{r} ready for your review, {c} completed."),
        };
        return vec![Alert { title: "Task updates".into(), body }];
    }
    new.into_iter()
        .map(|n| {
            let title = if is_review(n) { "Task ready for review" } else { "Task completed" };
            Alert { title: title.into(), body: body(n) }
        })
        .collect()
}

#[derive(Default)]
struct State {
    /// Account → highest notification id already handled.
    seen: BTreeMap<String, i64>,
    /// Account, unread count and time of the last full load.
    last: Option<(String, u64, Instant)>,
}

/// What was already shown, per account (user + company), kept across restarts.
pub struct Seen {
    path: PathBuf,
    state: Mutex<State>,
}

impl Seen {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let path = data_dir.join(FILE_NAME);
        let seen = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Self { path, state: Mutex::new(State { seen, last: None }) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Is the full list worth loading? Also yes for an account this computer has not seen yet.
    pub fn needs_list(&self, account: &str, unread: u64) -> bool {
        let s = self.lock();
        if !s.seen.contains_key(account) {
            return true;
        }
        match &s.last {
            Some((a, count, at)) if a == account => unread > 0 && (*count != unread || at.elapsed() >= FULL_CHECK),
            _ => unread > 0,
        }
    }

    /// Take the new alerts out of the list. They count as shown from here on, so none can appear twice. The first
    /// list of an account only sets the starting point: old notifications never pop up.
    pub fn take(&self, account: &str, unread: u64, list: &[Value]) -> Vec<Alert> {
        let mut s = self.lock();
        s.last = Some((account.to_string(), unread, Instant::now()));
        let before = s.seen.get(account).copied();
        let newest = newest_id(list).max(before.unwrap_or(0));
        if before != Some(newest) {
            s.seen.insert(account.to_string(), newest);
            self.save(&s.seen);
        }
        before.map(|b| build(list, b)).unwrap_or_default()
    }

    /// Atomic, like `alive.rs`.
    fn save(&self, seen: &BTreeMap<String, i64>) {
        let write = || -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec(seen).map_err(std::io::Error::other)?)?;
            std::fs::rename(&tmp, &self.path)
        };
        if let Err(e) = write() {
            log::debug!("alerts file: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn n(id: i64, kind: &str) -> Value {
        json!({"id": id, "notificationType": kind, "isRead": false, "senderName": "Priya",
               "message": format!("priya@x.com moved task \"T{id}\" to Review.")})
    }

    fn dir() -> PathBuf {
        std::env::temp_dir().join(format!("pms-alerts-test-{}", uuid::Uuid::new_v4().simple()))
    }

    #[test]
    fn only_new_unread_review_and_completed_ones() {
        let mut read = n(12, "REVIEW");
        read["isRead"] = json!(true);
        let list = [n(14, "COMPLETED"), n(13, "COMMENT"), read, n(11, "REVIEW"), n(10, "REVIEW")];
        let a = build(&list, 10);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0], Alert { title: "Task ready for review".into(), body: "Priya moved task \"T11\" to Review.".into() });
        assert_eq!(a[1].title, "Task completed");
    }

    #[test]
    fn message_is_kept_without_a_sender_name() {
        let v = json!({"id": 1, "notificationType": "REVIEW", "message": "priya@x.com moved task \"A\" to Review."});
        assert_eq!(build(&[v], 0)[0].body, "priya@x.com moved task \"A\" to Review.");
    }

    #[test]
    fn many_become_one_summary() {
        let a = build(&[n(1, "REVIEW"), n(2, "REVIEW"), n(3, "COMPLETED")], 0);
        assert_eq!(a, vec![Alert { title: "Task updates".into(), body: "2 ready for your review, 1 completed.".into() }]);
        assert_eq!(build(&[n(1, "REVIEW"), n(2, "REVIEW"), n(3, "REVIEW")], 0)[0].body, "3 tasks are ready for your review.");
    }

    #[test]
    fn first_list_is_silent_then_each_shows_once_even_after_a_restart() {
        let d = dir();
        let s = Seen::new(&d);
        assert!(s.needs_list("u1:c1", 0));
        assert!(s.take("u1:c1", 1, &[n(5, "REVIEW")]).is_empty(), "old ones never pop up");
        assert!(!s.needs_list("u1:c1", 1), "count unchanged");
        assert!(s.needs_list("u1:c1", 2));
        let list = [n(6, "REVIEW"), n(5, "REVIEW")];
        assert_eq!(s.take("u1:c1", 2, &list).len(), 1);
        assert!(s.take("u1:c1", 2, &list).is_empty());

        let restarted = Seen::new(&d);
        assert!(restarted.take("u1:c1", 2, &list).is_empty());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn accounts_are_separate_and_an_empty_start_counts() {
        let d = dir();
        let s = Seen::new(&d);
        assert!(s.take("u1:c1", 0, &[]).is_empty());
        assert_eq!(s.take("u1:c1", 1, &[n(9, "REVIEW")]).len(), 1, "the first ever notification is shown");
        assert!(s.needs_list("u1:c2", 0));
        assert!(s.take("u1:c2", 1, &[n(20, "REVIEW")]).is_empty());
        assert!(!s.needs_list("u1:c1", 0), "nothing unread");
        let _ = std::fs::remove_dir_all(d);
    }
}
