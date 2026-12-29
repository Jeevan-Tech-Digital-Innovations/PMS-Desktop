//! "What were you doing?" after a long idle time (PMS-API `docs/idle-time-reasons.md`). Pure: when to ask and what
//! the question holds. PMS-API decides which idle time needs a reason; the app only shows and answers.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

/// Same limit as PMS-API, which counts UTF-16 units like JavaScript does.
pub const MAX_NOTE: usize = 500;
const REASON_TYPES: [&str; 4] = ["MEETING", "CALL", "OFFLINE_WORK", "OTHER"];
/// Pause between attempts to load the setup, or to refresh the question after a failure.
pub const RETRY: Duration = Duration::from_secs(30);

/// `GET /idle-periods/setup` (subset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleSetup {
    pub enabled: bool,
    pub mandatory: bool,
    pub threshold_minutes: u64,
}

impl IdleSetup {
    pub const OFF: Self = Self { enabled: false, mandatory: false, threshold_minutes: 15 };

    pub fn parse(v: &Value) -> Option<Self> {
        Some(Self {
            enabled: v.get("enabled")?.as_bool()?,
            mandatory: v.get("mandatory").and_then(|m| m.as_bool()).unwrap_or(false),
            threshold_minutes: v.get("thresholdMinutes").and_then(|m| m.as_u64()).unwrap_or(15),
        })
    }
}

/// Finished idle time that waits for a reason. Times are RFC 3339.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdlePeriod {
    pub id: i64,
    pub task_name: Option<String>,
    pub start_time: String,
    pub end_time: String,
    pub duration_seconds: u64,
}

impl IdlePeriod {
    pub fn parse(v: &Value) -> Option<Self> {
        let time = |k: &str| v.get(k).and_then(|t| t.as_str()).and_then(crate::time::parse_server_ts).map(|t| t.to_rfc3339());
        Some(Self {
            id: v.get("id")?.as_i64()?,
            task_name: v.get("taskName").and_then(|t| t.as_str()).map(str::to_string),
            start_time: time("startTime")?,
            end_time: time("endTime")?,
            duration_seconds: v.get("durationSeconds").and_then(|d| d.as_u64()).unwrap_or(0),
        })
    }
}

/// What the window shows. `since` is set while the idle time has not reached PMS-API as a period yet.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdleQuestion {
    pub mandatory: bool,
    pub since: Option<String>,
    pub periods: Vec<IdlePeriod>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    LoadSetup,
    Ask(IdleSetup),
}

#[derive(Debug, Default)]
pub struct IdleReasons {
    pub question: Option<IdleQuestion>,
    /// Answered or skipped here: a list that was loaded just before must not bring them back.
    answered: HashSet<i64>,
    // The current idle time.
    setup: Option<IdleSetup>,
    last_try: Option<Instant>,
    asked: bool,
}

impl IdleReasons {
    /// Called every second while idle. `idle_secs`: time since the last keyboard or mouse input.
    pub fn step(&mut self, idle_secs: u64, now: Instant) -> Option<Step> {
        match self.setup {
            None if self.last_try.is_none_or(|t| now.duration_since(t) >= RETRY) => {
                self.last_try = Some(now);
                Some(Step::LoadSetup)
            }
            Some(s) if s.enabled && !self.asked && idle_secs > s.threshold_minutes * 60 => {
                self.asked = true;
                Some(Step::Ask(s))
            }
            _ => None,
        }
    }

    pub fn set_setup(&mut self, setup: IdleSetup) {
        self.setup = Some(setup);
    }

    /// Open the question while the person is still away. Older unanswered periods stay in it.
    pub fn ask(&mut self, setup: IdleSetup, since: String) {
        let periods = self.question.take().map(|q| q.periods).unwrap_or_default();
        self.question = Some(IdleQuestion { mandatory: setup.mandatory, since: Some(since), periods });
    }

    /// The idle time ended: the next one starts from scratch. The question stays open.
    pub fn idle_ended(&mut self) {
        self.setup = None;
        self.last_try = None;
        self.asked = false;
    }

    /// Does the list have the period of the idle time that was just asked about?
    pub fn has_new(&self, list: &[IdlePeriod]) -> bool {
        let known = |id: i64| self.answered.contains(&id) || self.question.iter().any(|q| q.periods.iter().any(|p| p.id == id));
        list.iter().any(|p| !known(p.id))
    }

    /// Take over what PMS-API still waits for. `idle`: the person is away right now, so an open question goes on.
    pub fn update(&mut self, setup: IdleSetup, mut list: Vec<IdlePeriod>, idle: bool) {
        list.retain(|p| !self.answered.contains(&p.id));
        let since = self.question.take().and_then(|q| q.since).filter(|_| idle);
        if since.is_some() || !list.is_empty() {
            self.question = Some(IdleQuestion { mandatory: setup.mandatory, since, periods: list });
        }
    }

    pub fn answered(&mut self, id: i64) {
        self.answered.insert(id);
        if let Some(q) = self.question.as_mut() {
            q.periods.retain(|p| p.id != id);
            if q.periods.is_empty() && q.since.is_none() {
                self.question = None;
            }
        }
    }
}

/// The trimmed note, or what is wrong with the answer.
pub fn check_answer<'a>(reason_type: &str, note: &'a str) -> Result<&'a str, String> {
    let note = note.trim();
    if !REASON_TYPES.contains(&reason_type) {
        Err("Choose a reason.".into())
    } else if note.is_empty() {
        Err("Add a short note about what you were doing.".into())
    } else if note.encode_utf16().count() > MAX_NOTE {
        Err(format!("The note can have up to {MAX_NOTE} characters."))
    } else {
        Ok(note)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ON: IdleSetup = IdleSetup { enabled: true, mandatory: true, threshold_minutes: 15 };

    fn period(id: i64) -> IdlePeriod {
        IdlePeriod::parse(&json!({"id": id, "taskName": "T", "startTime": "2026-12-29T10:15:00",
                                  "endTime": "2026-12-29T11:05:00", "durationSeconds": 3000}))
        .unwrap()
    }

    #[test]
    fn asks_once_one_second_after_the_threshold() {
        let now = Instant::now();
        let mut r = IdleReasons::default();
        assert_eq!(r.step(300, now), Some(Step::LoadSetup));
        assert_eq!(r.step(301, now), None, "one attempt at a time");
        assert_eq!(r.step(330, now + RETRY), Some(Step::LoadSetup), "again after a failure");
        r.set_setup(ON);
        assert_eq!(r.step(900, now), None);
        assert_eq!(r.step(901, now), Some(Step::Ask(ON)));
        assert_eq!(r.step(902, now), None);
        r.idle_ended();
        assert_eq!(r.step(300, now), Some(Step::LoadSetup), "the next idle time reads the setting again");
    }

    #[test]
    fn never_asks_when_the_setting_is_off() {
        let mut r = IdleReasons::default();
        r.set_setup(IdleSetup::OFF);
        assert_eq!(r.step(3000, Instant::now()), None);
    }

    #[test]
    fn question_goes_from_away_to_the_period_to_closed() {
        let mut r = IdleReasons::default();
        r.ask(ON, "x".into());
        r.update(ON, vec![], true);
        assert!(r.question.as_ref().unwrap().since.is_some(), "still away: stays open");
        assert!(r.has_new(&[period(1)]));
        r.update(ON, vec![period(1), period(2)], false);
        let q = r.question.clone().unwrap();
        assert!(q.mandatory && q.since.is_none() && q.periods.len() == 2);
        assert!(!r.has_new(&[period(1), period(2)]));
        r.answered(1);
        r.update(ON, vec![period(1), period(2)], false);
        assert_eq!(r.question.as_ref().unwrap().periods, vec![period(2)], "an old list does not bring 1 back");
        r.answered(2);
        assert_eq!(r.question, None);
    }

    #[test]
    fn parses_api_answers() {
        assert_eq!(IdleSetup::parse(&json!({"enabled": true, "mandatory": true, "thresholdMinutes": 15, "canReview": false})), Some(ON));
        assert_eq!(IdleSetup::parse(&json!({})), None);
        let p = serde_json::to_value(period(12)).unwrap();
        assert_eq!(p["startTime"], "2026-12-29T10:15:00+05:30");
        assert_eq!(p["durationSeconds"], 3000);
    }

    #[test]
    fn answers_are_checked() {
        assert_eq!(check_answer("MEETING", "  Client call "), Ok("Client call"));
        assert!(check_answer("LUNCH", "x").is_err());
        assert!(check_answer("OTHER", "  ").is_err());
        assert!(check_answer("OTHER", &"a".repeat(500)).is_ok());
        assert!(check_answer("OTHER", &"a".repeat(501)).is_err());
    }
}
