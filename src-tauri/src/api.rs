//! PMS-API client (docs/ARCHITECTURE.md section 3). JSON is camelCase; the bearer token never leaves Rust.
//! A 401 triggers one token refresh and one retry.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, Local};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::Auth;
use crate::config;
use crate::error::{AppError, AppResult};
use crate::idle_reason::{IdlePeriod, IdleSetup};
use crate::time;
use crate::tracker::idle::Activity;
use crate::types::BreakReason;

pub fn build_client() -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent(config::user_agent())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(45))
        // Connections die silently during sleep or a Wi-Fi change; do not keep reusing them.
        .pool_idle_timeout(Duration::from_secs(15))
        .tcp_keepalive(Duration::from_secs(30))
        .build()
        .expect("HTTP client")
}

/// `TaskTimeLogResponse` (subset).
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimeLog {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub task_id: Option<i64>,
    #[serde(default)]
    pub task_name: Option<String>,
    #[serde(default)]
    pub project_id: Option<i64>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub start_time: Option<String>,
    #[serde(default)]
    pub end_time: Option<String>,
    #[serde(default)]
    pub time_type: Option<String>,
    #[serde(default)]
    pub accumulated_seconds_today: Option<i64>,
}

/// Server timer states for `/time-logs/transition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerState {
    ActiveProductive,
    ProductivePause,
    Away,
    Idle,
    Overtime,
}

impl ServerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActiveProductive => "ACTIVE_PRODUCTIVE",
            Self::ProductivePause => "PRODUCTIVE_PAUSE",
            Self::Away => "AWAY",
            Self::Idle => "IDLE",
            Self::Overtime => "OVERTIME",
        }
    }
}

/// Unwrap the common `{status, data: …}` envelope.
pub fn unwrap_data(v: Value) -> Value {
    match v {
        Value::Object(mut m) if m.contains_key("data") => m.remove("data").unwrap_or(Value::Null),
        other => other,
    }
}

/// A list from a bare array, `{data: [...]}`, `{content: [...]}` (Spring page) or `{data: {content: [...]}}`.
pub fn as_list(v: Value) -> Vec<Value> {
    match unwrap_data(v) {
        Value::Array(a) => a,
        Value::Object(mut m) => match m.remove("content") {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn parse_body(text: &str) -> AppResult<Option<Value>> {
    let t = text.trim();
    if t.is_empty() || t == "null" {
        return Ok(None);
    }
    serde_json::from_str(t).map(Some).map_err(|_| AppError::server("Unexpected response from PMS."))
}

fn as_u64(v: Option<Value>) -> u64 {
    match v.map(unwrap_data) {
        Some(Value::Number(n)) => n.as_f64().map(|f| f.max(0.0) as u64).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<f64>().map(|f| f.max(0.0) as u64).unwrap_or(0),
        _ => 0,
    }
}

/// Body of `PUT /tasks/{id}/time-logs/end`: `{"endTime": "<ISO-8601 with offset>"}`, or none to stop now.
pub fn end_body(end_time: Option<&DateTime<Local>>) -> Option<Value> {
    end_time.map(|t| json!({ "endTime": time::api_ts(t) }))
}

fn timezone_name() -> String {
    iana_time_zone::get_timezone().unwrap_or_default()
}

pub struct Api {
    http: reqwest::Client,
    base: std::sync::RwLock<String>,
    auth: Arc<Auth>,
    online: AtomicBool,
    recovered: tokio::sync::Notify,
}

impl Api {
    pub fn new(http: reqwest::Client, base: String, auth: Arc<Auth>) -> Self {
        Self { http, base: std::sync::RwLock::new(base), auth, online: AtomicBool::new(true), recovered: tokio::sync::Notify::new() }
    }

    pub fn is_online(&self) -> bool {
        self.online.load(Ordering::Relaxed)
    }

    fn set_online(&self, online: bool) {
        if !self.online.swap(online, Ordering::Relaxed) && online {
            log::info!("PMS is reachable again");
            self.recovered.notify_waiters();
        }
    }

    /// Resolves the next time the connection comes back.
    pub async fn recovered(&self) {
        self.recovered.notified().await;
    }

    /// Cheap reachability check used while offline: any HTTP answer (a 401 included) means the network is back.
    pub async fn probe(&self) -> bool {
        let url = self.url("/tasks/time-logs/active");
        let reachable = self.http.get(url).timeout(Duration::from_secs(8)).send().await.is_ok();
        if reachable {
            self.set_online(true);
        }
        reachable
    }

    pub fn base(&self) -> String {
        self.base.read().map(|b| b.clone()).unwrap_or_default()
    }

    /// Debug-only end-to-end check: point the client at another base (e.g. an unreachable port).
    #[cfg(debug_assertions)]
    pub fn set_base(&self, base: &str) {
        if let Ok(mut b) = self.base.write() {
            *b = base.trim_end_matches('/').to_string();
        }
    }

    pub fn auth(&self) -> &Arc<Auth> {
        &self.auth
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base(), path)
    }

    async fn once<F>(&self, build: &F, token: &str) -> AppResult<(u16, String)>
    where
        F: Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    {
        let res = build(&self.http).bearer_auth(token).send().await;
        match res {
            Ok(resp) => {
                self.set_online(true);
                let status = resp.status().as_u16();
                let text = resp.text().await.unwrap_or_default();
                Ok((status, text))
            }
            Err(e) => {
                let err = AppError::from(e);
                if err.code == crate::error::ErrorCode::Offline {
                    self.set_online(false);
                }
                Err(err)
            }
        }
    }

    /// Send with auth, refreshing once on 401. Returns the raw body of a 2xx response.
    pub async fn send<F>(&self, build: F) -> AppResult<String>
    where
        F: Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    {
        let (token, generation) = self.auth.access_token().await?;
        let (mut status, mut text) = self.once(&build, &token).await?;
        if status == 401 {
            self.auth.refresh(generation).await?;
            let (token, _) = self.auth.access_token().await?;
            (status, text) = self.once(&build, &token).await?;
        }
        if (200..300).contains(&status) {
            Ok(text)
        } else {
            Err(AppError::from_status(status, &text))
        }
    }

    async fn get(&self, path: &str) -> AppResult<Option<Value>> {
        let url = self.url(path);
        parse_body(&self.send(|c| c.get(&url)).await?)
    }

    /// A read the app can do without. Unlike `get`, its failure never marks the app offline and a 401 never refreshes
    /// or ends the session: the caller just tries again later.
    async fn get_optional(&self, path: &str) -> AppResult<Option<Value>> {
        let (token, _) = self.auth.access_token().await?;
        let resp = self.http.get(self.url(path)).bearer_auth(token).send().await.map_err(AppError::from)?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(AppError::from)?;
        if (200..300).contains(&status) { parse_body(&text) } else { Err(AppError::from_status(status, &text)) }
    }

    async fn post(&self, path: &str, body: Option<Value>) -> AppResult<Option<Value>> {
        let url = self.url(path);
        let text = self
            .send(|c| {
                let r = c.post(&url);
                match &body {
                    Some(b) => r.json(b),
                    None => r,
                }
            })
            .await?;
        parse_body(&text)
    }

    async fn put(&self, path: &str, body: Option<Value>) -> AppResult<Option<Value>> {
        let url = self.url(path);
        let text = self
            .send(|c| {
                let r = c.put(&url);
                match &body {
                    Some(b) => r.json(b),
                    None => r,
                }
            })
            .await?;
        parse_body(&text)
    }

    fn time_log(v: Option<Value>) -> AppResult<TimeLog> {
        let v = v.map(unwrap_data).ok_or_else(|| AppError::server("Empty time log response."))?;
        serde_json::from_value(v).map_err(|_| AppError::server("Unexpected time log response."))
    }

    // ── Profile / catalogue ──

    pub async fn employee_me(&self) -> AppResult<Value> {
        Ok(self.get("/employees/me").await?.map(unwrap_data).unwrap_or(Value::Null))
    }

    pub async fn projects(&self) -> AppResult<Vec<Value>> {
        Ok(self.get("/projects?assignedOnly=true&includeStats=false").await?.map(as_list).unwrap_or_default())
    }

    /// Top-level tasks of a project with `subTasks` populated recursively by the API.
    pub async fn project_tasks(&self, project_id: i64) -> AppResult<Vec<Value>> {
        Ok(self.get(&format!("/projects/{project_id}/tasks?page=1&size=500")).await?.map(as_list).unwrap_or_default())
    }

    pub async fn subtasks(&self, task_id: i64) -> AppResult<Vec<Value>> {
        Ok(self.get(&format!("/tasks/{task_id}/subtasks")).await?.map(as_list).unwrap_or_default())
    }

    /// One task (with `status`, `projectId` and its assignees).
    pub async fn task(&self, task_id: i64) -> AppResult<Value> {
        self.get(&format!("/tasks/{task_id}")).await?.map(unwrap_data).ok_or_else(|| AppError::server("Empty task response."))
    }

    /// Partial update: PMS-API leaves every field that is not sent unchanged. It also starts (`inprogress`) or ends
    /// (see `TaskStatus::stops_timer`) the user's time log.
    /// On a shared task, `for_user` names whose status changes (the API changes only that person's); `None` leaves
    /// the body as `{status}`.
    pub async fn set_task_status(&self, task_id: i64, status: &str, for_user: Option<&str>) -> AppResult<()> {
        let body = match for_user {
            Some(user) => json!({ "status": status, "statusUserId": user }),
            None => json!({ "status": status }),
        };
        self.put(&format!("/tasks/{task_id}"), Some(body)).await.map(|_| ())
    }

    // ── Notifications (optional reads) ──

    pub async fn unread_notifications(&self) -> AppResult<u64> {
        let v = self.get_optional("/notifications/unread-count").await?.map(unwrap_data);
        v.and_then(|v| v.get("unreadCount").and_then(|c| c.as_u64())).ok_or_else(|| AppError::server("Unexpected response from PMS."))
    }

    /// Every notification of the user, read ones included (the API has no paging here), so load it only when needed.
    pub async fn notifications(&self) -> AppResult<Vec<Value>> {
        match self.get_optional("/notifications").await?.map(unwrap_data) {
            Some(Value::Object(mut m)) => match m.remove("notifications") {
                Some(Value::Array(a)) => Ok(a),
                _ => Err(AppError::server("Unexpected response from PMS.")),
            },
            _ => Err(AppError::server("Unexpected response from PMS.")),
        }
    }

    // ── Time logs ──

    pub async fn start(&self, task_id: i64) -> AppResult<TimeLog> {
        let url = self.url(&format!("/tasks/{task_id}/time-logs/start"));
        let tz = timezone_name();
        let text = self
            .send(|c| {
                let r = c.post(&url).json(&json!([]));
                if tz.is_empty() { r } else { r.header("Timezone", &tz) }
            })
            .await?;
        Self::time_log(parse_body(&text)?)
    }

    /// Stop the running log of a task. `end_time`: when the work really ended (ISO-8601 with offset in the body);
    /// `None` stops at "now" on the server. An API that ignores `endTime` still stops the log, at now.
    pub async fn end(&self, task_id: i64, end_time: Option<DateTime<Local>>) -> AppResult<()> {
        self.put(&format!("/tasks/{task_id}/time-logs/end"), end_body(end_time.as_ref())).await.map(|_| ())
    }

    /// The stop sent while the OS is shutting down, from a plain thread (blocking). It deliberately shares nothing
    /// with the app: no tokio runtime of ours (its workers may be stuck waiting for the blocked UI thread), no
    /// `op` lock (a poll can hold it for 45 s), no token refresh. One request with its own short timeout.
    pub fn end_standalone(&self, token: &str, task_id: i64, end_time: DateTime<Local>, timeout: Duration) -> AppResult<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| AppError::server(e.to_string()))?;
        let url = self.url(&format!("/tasks/{task_id}/time-logs/end"));
        let body = end_body(Some(&end_time));
        rt.block_on(async {
            let http = reqwest::Client::builder()
                .user_agent(config::user_agent())
                .connect_timeout(timeout)
                .timeout(timeout)
                .build()
                .map_err(|e| AppError::server(e.to_string()))?;
            let mut req = http.put(&url).bearer_auth(token);
            if let Some(b) = &body {
                req = req.json(b);
            }
            let resp = req.send().await.map_err(AppError::from)?;
            let status = resp.status().as_u16();
            if (200..300).contains(&status) {
                Ok(())
            } else {
                Err(AppError::from_status(status, &resp.text().await.unwrap_or_default()))
            }
        })
    }

    pub async fn transition(&self, task_id: i64, state: ServerState, effective: DateTime<Local>) -> AppResult<TimeLog> {
        let body = json!({ "newState": state.as_str(), "effectiveTime": time::api_ts(&effective) });
        Self::time_log(self.post(&format!("/tasks/{task_id}/time-logs/transition"), Some(body)).await?)
    }

    /// `None` when no timer runs (the API answers 200 with an empty body).
    pub async fn active(&self) -> AppResult<Option<TimeLog>> {
        match self.get("/tasks/time-logs/active").await?.map(unwrap_data) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => {
                let log: TimeLog = serde_json::from_value(v).map_err(|_| AppError::server("Unexpected active timer response."))?;
                Ok(if log.id.is_some() && log.end_time.is_none() { Some(log) } else { None })
            }
        }
    }

    pub async fn accumulated_today(&self) -> AppResult<u64> {
        Ok(as_u64(self.get("/tasks/time-logs/accumulated-today").await?))
    }

    pub async fn accumulated_break_today(&self) -> AppResult<u64> {
        Ok(as_u64(self.get("/tasks/time-logs/accumulated-break-today").await?))
    }

    pub async fn task_accumulated_today(&self, task_id: i64) -> AppResult<u64> {
        Ok(as_u64(self.get(&format!("/tasks/{task_id}/time-logs/accumulated-today")).await?))
    }

    pub async fn time_logs(&self) -> AppResult<Vec<TimeLog>> {
        let list = self.get("/tasks/time-logs").await?.map(as_list).unwrap_or_default();
        Ok(list.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
    }

    pub async fn heartbeat(&self, time_log_id: i64) -> AppResult<()> {
        self.put(&format!("/tasks/time-logs/{time_log_id}/heartbeat"), None).await.map(|_| ())
    }

    // ── Breaks / notes ──

    pub async fn break_reasons(&self) -> AppResult<Vec<BreakReason>> {
        let list = self.get("/breaks/reasons").await?.map(as_list).unwrap_or_default();
        Ok(list
            .into_iter()
            .filter_map(|v| {
                let id = match v.get("id")? {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let reason_text = v.get("reasonText")?.as_str()?.to_string();
                let duration_limit_minutes =
                    v.get("durationLimitMinutes").and_then(Value::as_u64).filter(|m| *m > 0).map(|m| m as u32);
                Some(BreakReason { id, reason_text, duration_limit_minutes })
            })
            .collect())
    }

    pub async fn break_start(&self, time_log_id: i64, reason_id: &str) -> AppResult<()> {
        let body = json!({ "breakReasonId": reason_id });
        self.post(&format!("/tasks/time-logs/{time_log_id}/breaks/start"), Some(body)).await.map(|_| ())
    }

    pub async fn break_stop(&self, time_log_id: i64) -> AppResult<()> {
        self.put(&format!("/tasks/time-logs/{time_log_id}/breaks/stop"), None).await.map(|_| ())
    }

    // ── Reasons for idle time (the reads are optional: a failure is retried and touches nothing else) ──

    pub async fn idle_setup(&self) -> AppResult<IdleSetup> {
        let v = self.get_optional("/idle-periods/setup").await?.map(unwrap_data);
        v.as_ref().and_then(IdleSetup::parse).ok_or_else(|| AppError::server("Unexpected response from PMS."))
    }

    /// Own idle time that still needs a reason, oldest first.
    pub async fn idle_awaiting_reason(&self) -> AppResult<Vec<IdlePeriod>> {
        let list = self.get_optional("/idle-periods/awaiting-reason").await?.map(as_list).unwrap_or_default();
        Ok(list.iter().filter_map(IdlePeriod::parse).collect())
    }

    pub async fn submit_idle_reason(&self, id: i64, reason_type: &str, note: &str) -> AppResult<()> {
        let body = json!({ "reasonType": reason_type, "note": note });
        self.put(&format!("/idle-periods/{id}/reason"), Some(body)).await.map(|_| ())
    }

    pub async fn skip_idle_reason(&self, id: i64) -> AppResult<()> {
        self.put(&format!("/idle-periods/{id}/skip"), None).await.map(|_| ())
    }

    // ── Tracking uploads ──

    pub async fn upload_screenshot(
        &self,
        time_log_id: i64,
        jpeg: Vec<u8>,
        captured_at: &str,
        activity: Activity,
        active_window_title: &str,
    ) -> AppResult<Option<i64>> {
        let url = self.url(&format!("/screenshots/upload/{time_log_id}"));
        let file_name = format!("screenshot_{time_log_id}_{}.jpg", chrono::Utc::now().timestamp_millis());
        let text = self
            .send(|c| {
                let part = reqwest::multipart::Part::bytes(jpeg.clone())
                    .file_name(file_name.clone())
                    .mime_str("image/jpeg")
                    .expect("static mime");
                let form = reqwest::multipart::Form::new()
                    .part("file", part)
                    .text("capturedAt", captured_at.to_string())
                    .text("keyboardActivityPercent", activity.keyboard.to_string())
                    .text("mouseActivityPercent", activity.mouse.to_string())
                    .text("activeWindowTitle", active_window_title.to_string());
                c.post(&url).multipart(form)
            })
            .await?;
        Ok(parse_body(&text)?.map(unwrap_data).and_then(|d| d.get("screenshotId").and_then(Value::as_i64)))
    }

    /// Returns how many rows the server accepted (length of the returned list, if any).
    pub async fn app_usage(&self, items: &Value) -> AppResult<usize> {
        Ok(self.post("/activity/apps/bulk", Some(items.clone())).await?.map(as_list).map(|l| l.len()).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelopes() {
        assert_eq!(as_list(json!([1, 2])).len(), 2);
        assert_eq!(as_list(json!({"data": [1]})).len(), 1);
        assert_eq!(as_list(json!({"content": [1, 2, 3], "totalElements": 3})).len(), 3);
        assert_eq!(as_list(json!({"data": {"content": [1]}})).len(), 1);
        assert_eq!(unwrap_data(json!({"status": "success", "data": {"a": 1}})), json!({"a": 1}));
        assert!(parse_body("").unwrap().is_none());
        assert!(parse_body("  ").unwrap().is_none());
        assert_eq!(as_u64(Some(json!(42))), 42);
        assert_eq!(as_u64(Some(json!({"data": 7}))), 7);
        assert_eq!(as_u64(None), 0);
    }

    #[test]
    fn end_body_carries_the_offset_time() {
        use chrono::TimeZone;
        assert_eq!(end_body(None), None);
        let t = Local.with_ymd_and_hms(2026, 11, 17, 15, 7, 9).unwrap();
        let b = end_body(Some(&t)).unwrap();
        let sent = b["endTime"].as_str().unwrap();
        assert!(sent.starts_with("2026-11-17T15:07:09"), "{sent}");
        assert_eq!(sent.len(), "2026-11-17T15:07:09+05:30".len());
    }

    fn test_api(base: String) -> Api {
        let http = build_client();
        let auth = Arc::new(Auth::new(http.clone(), "http://127.0.0.1:9".into(), Arc::new(crate::auth::MemoryStore::default())));
        Api::new(http, base, auth)
    }

    #[test]
    fn standalone_end_sends_token_and_end_time() {
        use std::io::{Read, Write};
        use chrono::TimeZone;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/api/v1", l.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = c.read(&mut buf).unwrap();
            c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        let t = Local.with_ymd_and_hms(2026, 11, 17, 15, 7, 9).unwrap();
        test_api(base).end_standalone("tok123", 42, t, Duration::from_secs(3)).unwrap();
        let req = server.join().unwrap();
        assert!(req.starts_with("PUT /api/v1/tasks/42/time-logs/end "), "{req}");
        assert!(req.to_lowercase().contains("authorization: bearer tok123"), "{req}");
        assert!(req.contains("\"endTime\":\"2026-11-17T15:07:09"), "{req}");
    }

    #[test]
    fn standalone_end_gives_up_after_its_timeout() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/api/v1", l.local_addr().unwrap());
        // Accepts (the kernel does) but never answers.
        let started = std::time::Instant::now();
        let r = test_api(base).end_standalone("t", 1, Local::now(), Duration::from_millis(400));
        assert!(r.is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
        drop(l);
    }

    fn closed_base() -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        format!("http://{addr}/api/v1")
    }

    #[tokio::test]
    async fn any_http_answer_means_the_network_is_back() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/api/v1", l.local_addr().unwrap());
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = l.accept() {
                let mut buf = [0u8; 4096];
                let _ = c.read(&mut buf);
                let _ = c.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let api = test_api(base);
        api.set_online(false);
        assert!(api.probe().await);
        assert!(api.is_online());
    }

    #[tokio::test]
    async fn probe_stays_offline_without_network() {
        let api = test_api(closed_base());
        api.set_online(false);
        assert!(!api.probe().await);
        assert!(!api.is_online());
    }

    #[tokio::test]
    async fn waiters_wake_when_the_connection_returns() {
        let api = Arc::new(test_api(closed_base()));
        let waiter = {
            let api = api.clone();
            tokio::spawn(async move { api.recovered().await })
        };
        // Let the waiter register before the connection changes.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        api.set_online(false);
        api.set_online(true);
        tokio::time::timeout(Duration::from_secs(2), waiter).await.expect("woken").expect("task ok");
    }

    #[test]
    fn parses_time_log() {
        let v = json!({"id": 9, "taskId": 3, "taskName": "T", "projectId": 1, "startTime": "2026-11-14T10:00:00",
                       "endTime": null, "timeType": "ACTIVE_PRODUCTIVE"});
        let log = Api::time_log(Some(v)).unwrap();
        assert_eq!(log.id, Some(9));
        assert_eq!(log.time_type.as_deref(), Some("ACTIVE_PRODUCTIVE"));
    }
}
