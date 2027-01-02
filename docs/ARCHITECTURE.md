# PMS Desktop 2 (Tauri): architecture and contract

PMS Desktop is a tray time-tracking agent. The employee signs in, picks an **existing** project → task → sub-task →
sub-sub-task, and starts the timer. While a timer runs, the agent sends heartbeats, screenshots and app usage to PMS-API.
**Platforms: Windows and Ubuntu** (22.04+, GNOME). The macOS code paths still compile but are not built or shipped.

It replaces the Electron app (removed; see git history before this branch for its code).

```
React screen (src/, TS, CSS Modules, PMS design tokens)
   │  invoke(command) / listen(event)          ← this file is the contract
Rust core (src-tauri/src/)
   ├─ config.rs    build/runtime config (API + Axis URLs, dev auto sign-in)
   ├─ auth.rs      Axis mobile login/refresh/logout, company switch, keychain
   ├─ api.rs       PMS-API client (token stays in Rust; UI never sees it)
   ├─ timer.rs     timer state machine, heartbeat 30s, active-timer poll 30s, overtime
   ├─ alive.rs     "last known alive" record + start-up guard decision (section 6)
   ├─ updater.rs   automatic updates (section 11)
   ├─ tracker/     idle.rs · screenshot.rs · apps.rs · power.rs (sleep/lock) · linux.rs (X11/D-Bus) · logind.rs (Ubuntu shutdown/sleep)
   ├─ queue.rs     offline queue on disk with backoff
   ├─ settings.rs  employee tracking settings cache (15 min)
   ├─ tray.rs      tray menu + state icons
   └─ commands.rs  every #[tauri::command] below
```

## 1. Config

### Channels

| | Staging | Production |
|---|---|---|
| URLs (compiled in by CI) | `stagingpmsapi` / `stagingaxisapi` / `stagingpms` `.enjev.com` | `pmsapi` / `axisapi` / `pms` `.enjev.com` |
| `productName` | PMS Desktop Staging | PMS Desktop |
| `identifier` | `com.jeevantech.pms.desktop.staging` | `com.jeevantech.pms.desktop` |
| Tauri config | `tauri.conf.json` + `tauri.staging.conf.json` (`--config`) | `tauri.conf.json` |

`build.rs` reads `identifier` and `productName` after the overlay (the Tauri CLI passes it in `TAURI_CONFIG`) and compiles
them in as `config::APP_IDENTIFIER` / `config::PRODUCT_NAME`. Everything per-install keys off the identifier: the keychain
service, the data folder `<OS data dir>/<identifier>/` (queue, first-run flag, device-id fallback; Tauri's app data and
log folders use the same identifier), the single-instance lock and the autostart entry (product name). Staging and
production therefore install side by side and never share a session.

### Variables

Read at startup from environment variables (dev) with compile-time defaults (release, via `option_env!`):

| Variable | Dev value | Meaning |
|---|---|---|
| `PMS_API_URL` | `http://localhost:8080/api/v1` (release default: `https://stagingpmsapi.enjev.com/api/v1`) | PMS-API base |
| `AXIS_API_URL` | `https://stagingaxisapi.enjev.com` | Axis identity base (paths below add `/api/v1/auth/...`) |
| `PMS_WEB_URL` | `https://stagingpms.enjev.com` | "Open PMS" target |
| `PMS_DEV_EMAIL` / `PMS_DEV_PASSWORD` | from the shell | **Debug builds only**: sign in automatically at start-up. Ignored in release builds. |
| `PMS_DEV_FAST` | `1` to enable | **Debug builds only**: idle 30 s instead of 5 min, auto-stop 2 min instead of 60, screenshot every 60 s, overtime at 3 min, sleep-stop after 60 s instead of 5 min. |
| `UPDATER_PUBKEY` | – | **Build time only.** Public key of the update signing key pair (content of the `.pub` file). Empty: the updater is disabled (section 11). |
| `UPDATER_ENDPOINT` | – | **Build time only.** URL of `latest.json`. Default per channel: production `https://github.com/Jeevan-Tech-Digital-Innovations/PMS-Desktop-Releases/releases/latest/download/latest.json`, staging `…/releases/download/desktop-staging/latest.json`. |
| `PMS_SELFTEST_HEADLESS` | `1` to enable | `--selftest` only: failing desktop steps (screenshot, active window, idle) are SKIP instead of FAIL. Used by CI. |

## 2. Axis (identity) — JSON is **snake_case**

Every HTTP request (Axis and PMS-API) must send `User-Agent: PMS-Desktop/<version> (<os>)`. Cloudflare in front of staging
returns `403 error code: 1010` for library default user agents.

| Call | Request | Response |
|---|---|---|
| `POST {AXIS}/api/v1/auth/mobile/authenticate` | `{email, password, device_id, device_name, platform}` | `{access_token, refresh_token, expires_in (s, 900), active_tenant_id, user{id,email,first_name,last_name,display_name,avatar_url}, memberships[{tenant_id, tenant_name, slug, status, apps_enabled}], roles, permissions, active_orgs}` |
| `POST {AXIS}/api/v1/auth/mobile/refresh` | `{refresh_token, device_id}` | same as authenticate; **refresh token rotates**, so only one refresh in flight |
| `POST {AXIS}/api/v1/auth/mobile/logout` | `{refresh_token}` | 204 |
| `POST {AXIS}/api/v1/auth/switch-tenant` | Bearer access token, `{tenant_id}` | `{access_token, active_tenant_id, roles, permissions, active_orgs, expires_in}`; Axis remembers the choice, so later refreshes stay on that company |

- `device_id`: a UUID generated once per install and stored. `device_name`: the computer name. `platform`: `"windows"` /
  `"linux"` (`"macos"` in dev builds on a Mac).
- Refresh token + device id live in the OS keychain (`keyring` crate; service = the app identifier, see section 1):
  Windows Credential Manager, Linux Secret Service (GNOME Keyring). If the keychain refuses a write (no Secret Service
  running), the value is held in memory for this run only and the employee signs in again next start; the refresh token
  is never written to a file. The device id (not a secret) also gets a file copy in the data folder in that case. The
  access token is kept in memory.
- macOS (`mac_keychain.rs`): a keychain entry belongs to the exact build that saved it, unless the app has an Apple
  certificate. The app never shows the keychain password popup; it removes an entry it may not read, so the employee
  signs in once after an update. The device id always has the file copy there, so it stays the same.
- macOS keeps the Screen Recording permission for the app's signing certificate. `macos-build.yml` signs every build
  with the same self-made certificate (secrets `MACOS_SIGNING_CERTIFICATE`, `MACOS_SIGNING_PASSWORD`) and fails if the
  signature is not tied to it. A different certificate makes macOS ask every employee again.
- Refresh 60 s before expiry, and once on any 401 from PMS-API (then retry the call once). Sign out only when Axis
  itself rejects the refresh token (400/403 with a JSON body, or 401). HTML pages and Cloudflare blocks (captive portal,
  proxy, firewall) and every other status keep the session and are retried.
- If the session cannot be restored because the network is not there yet, `TimerSnapshot.restoring` is true and the
  window shows "Waiting for connection" instead of the sign-in form. The restore is retried every 5 s.
- While offline, the reachability of PMS-API is probed every 5 s; when it answers, the timer re-syncs, the offline
  queue is sent at once and failed lists reload. `retry_connection` does the same on demand.

## 3. PMS-API calls used (`{API}` = `PMS_API_URL`; JSON camelCase; Bearer access token)

Response shapes: see `src-tauri/src/api.rs`; many wrap data in `{data: ...}`.

| Purpose | Call |
|---|---|
| Profile + tracking settings | `GET /employees/me` → `data.{screenshotTimer ("5min."/"10min."/"15min."), screenshotBlur ("On"/"Off"), screenshotNotifications ("Enable"/"Disable"), trackAppsUrls ("OFF"/"Track Apps only"/"Track URLs only"/"Track Apps & URLs both"), trackingScenario ("Visible"/"Silent")}` |
| Projects (assigned) | `GET /projects` |
| Tasks of a project | `GET /projects/{projectId}/tasks` |
| Sub-tasks (also sub-sub) | `GET /tasks/{taskId}/subtasks` |
| Start | `POST /tasks/{taskId}/time-logs/start` |
| Stop | `PUT /tasks/{taskId}/time-logs/end`, body optional: `{"endTime": "<ISO-8601 with offset>"}` = when the work really ended (sleep start, last heartbeat, shutdown). Without a body (or with an API that ignores `endTime`) the log ends at the server's now. |
| State change | `POST /tasks/{taskId}/time-logs/transition` `{newState: ACTIVE_PRODUCTIVE \| PRODUCTIVE_PAUSE \| AWAY \| IDLE \| OVERTIME, effectiveTime}` → new/updated time log |
| Active timer | `GET /tasks/time-logs/active` |
| Today totals | `GET /tasks/time-logs/accumulated-today`, `/accumulated-break-today`, `/tasks/{taskId}/time-logs/accumulated-today` |
| Recent tasks | `GET /tasks/time-logs` (latest distinct tasks) |
| Heartbeat (**required**: server ends timers with no heartbeat for 5 min, ending the log at the last heartbeat) | `PUT /tasks/time-logs/{timeLogId}/heartbeat` every 30 s |
| Breaks | `GET /breaks/reasons`, `POST /tasks/time-logs/{timeLogId}/breaks/start` `{breakReasonId}`, `PUT /tasks/time-logs/{timeLogId}/breaks/stop` |
| Review / completed alerts | `GET /notifications/unread-count` every 30 s → `{unreadCount}`; `GET /notifications` → `{notifications: [{id, notificationType, message, senderName, isRead}]}` only when the count changed (or every 10 min while something is unread) |
| Reasons for idle time | `GET /idle-periods/setup`, `GET /idle-periods/awaiting-reason`, `PUT /idle-periods/{id}/reason` `{reasonType, note}`, `PUT /idle-periods/{id}/skip` |
| Screenshot | `POST /screenshots/upload/{timeLogId}` multipart: `file` (JPEG), `capturedAt`, `keyboardActivityPercent`, `mouseActivityPercent`, `activeWindowTitle` |
| App usage | `POST /activity/apps/bulk` `[{appName, url, startTime, endTime, durationSeconds, timeLogId}]` |

**Times sent to the API**: ISO-8601 **with offset** (e.g. `2026-11-14T18:04:00+05:30`). The API is being changed to accept
offsets and convert to IST; until that lands it also accepts local `YYYY-MM-DDTHH:mm:ss`. One helper (`time::api_ts`) owns this
(`time::SEND_OFFSET` switches formats). Times the API *returns* (`startTime`, …) have no offset and are IST wall time.

**App usage fields (fixes the Chrome grouping bug):** `appName` is always the **program** (from the OS process: e.g.
`Google Chrome`, `Microsoft Edge`, `Visual Studio Code`, `Microsoft Excel`), never a window title. `url` is the window title
with the program suffix removed (`"Dashboard ‹ SIMTA Astrix — WordPress - Google Chrome"` → `"Dashboard ‹ SIMTA Astrix — WordPress"`).
`trackAppsUrls` masking: "Track Apps only" → `url = "Restricted"`; "Track URLs only" → `appName = "Restricted"`; "OFF" → send nothing.

## 4. Commands (`invoke`) — names and payloads are fixed

All return `Result<T, AppError>` where `AppError = { code: "offline" | "unauthorized" | "server" | "validation" | "busy", message: string }`.

```ts
type Company   = { tenantId: string; name: string; status: string };
type Session   = { user: { id: string; email: string; displayName: string; avatarUrl?: string };
                   companies: Company[]; activeTenantId: string;
                   trackingMode: "visible" | "silent"; firstRunNoticeAccepted: boolean };
type Project   = { id: number; name: string; clientName?: string; clientId?: number };
type TaskStatusInfo = { status: TaskStatusKey; label: string; options: { status: TaskStatusKey; label: string }[] };
type TaskNode  = { id: number; title: string; status?: string; hasChildren: boolean };
type TaskRef   = { taskId: number; title: string; projectId: number; projectName: string; path: string[] }; // path = breadcrumb titles
type BreakReason = { id: string; reasonText: string; durationLimitMinutes?: number };
type TimerState = "stopped" | "working" | "paused" | "away" | "break" | "idle";
type TimerSnapshot = {
  state: TimerState; timeLogId: number | null; task: TaskRef | null;
  startedAt: string | null;           // ISO of current log
  elapsedSeconds: number;             // current task today (server total + live)
  todayWorkSeconds: number; todayBreakSeconds: number;
  overtime: boolean;
  breakInfo: { reasonText: string; limitSeconds: number | null; startedAt: string } | null;
  queued: number;                     // items waiting in the offline queue
  online: boolean;
  restoring: boolean;                 // stored session waiting for the network (not signed out)
};
```

| Command | Args | Returns |
|---|---|---|
| `get_session` | – | `Session \| null` |
| `sign_in` | `{ email, password }` | `Session` |
| `sign_out` | – | `void` (stops the timer first if running) |
| `accept_first_run_notice` | – | `void` |
| `switch_company` | `{ tenantId }` | `Session` (error `busy` if a timer is running) |
| `list_projects` | – | `Project[]` |
| `list_tasks` | `{ projectId }` | `TaskNode[]` |
| `list_subtasks` | `{ taskId }` | `TaskNode[]` |
| `search_tasks` | `{ query }` | `TaskRef[]` (searches a cached index of all assigned tasks, max 30) |
| `recent_tasks` | – | `TaskRef[]` (max 5) |
| `get_task_status` | `{ taskId }` | `TaskStatusInfo` |
| `set_task_status` | `{ task: TaskRef, status }` | `TaskStatusInfo` (see "Task status" below) |
| `get_timer` | – | `TimerSnapshot` |
| `retry_connection` | – | `TimerSnapshot` (probe the server and re-sync now) |
| `start_timer` | `{ task: TaskRef }` | `TimerSnapshot` (stops any running log first) |
| `pause_timer` / `resume_timer` / `away_timer` / `stop_timer` | – | `TimerSnapshot` |
| `list_break_reasons` | – | `BreakReason[]` |
| `start_break` | `{ reasonId }` | `TimerSnapshot` |
| `end_break` | – | `TimerSnapshot` |
| `get_idle_question` | – | `{ mandatory, since, periods: { id, taskName, startTime, endTime, durationSeconds }[] } \| null` |
| `submit_idle_reason` | `{ id; reasonType: "MEETING" \| "CALL" \| "OFFLINE_WORK" \| "OTHER"; note }` (note 1–500 characters) | same as `get_idle_question` |
| `skip_idle_reason` | `{ id }` (only when not mandatory) | same as `get_idle_question` |
| `overtime_decision` | `{ continueOvertime: boolean }` | `TimerSnapshot` |
| `open_pms_web` | – | `void` |
| `app_info` | – | `{ version: string; platform: "windows" \| "linux" \| "macos"; apiUrl: string; dev: boolean; linuxSession: "x11" \| "wayland" \| null }` |

`linuxSession` comes from `XDG_SESSION_TYPE`, else `WAYLAND_DISPLAY` / `DISPLAY`; `null` on Windows. On `"wayland"` the
screen shows a one-time dismissible notice (UI-only flag in `localStorage`): "For full tracking on Ubuntu, choose
“Ubuntu on Xorg” at the login screen (gear icon)."

**Client drop-down.** The picker goes Client → Project → Task → Sub-task. Clients come from the assigned projects
(`clientCompanyId`, else the client's name); projects without one are under "No client". A single client is preselected.

**Task status** (`task_status.rs`, the rules of PMS web; PMS-API does not check them). Members: Open Task / Re-assigned →
In Progress → Review, on their own tasks. Admins, managers, leads and PMs (`roles.pms` from Axis): any of In Progress,
Review, Completed, On Hold, Open Task. The task's creator who is not one of those may also Completed and Open Task (agreed
with the PMS-API team, 2026-12-28). Re-assign needs a reason and an assignee: web only. In Progress needs a started
project. On a shared task (several assignees) the change is to the signed-in person's own status only, sent as
`{status, statusUserId}`; someone who is not an assignee gets no options there. A refused change (403) is shown as its message. `PUT /tasks/{id}` with only `{status}` also changes the server's time log: In Progress starts it (we call
`start` instead, which sets the status), Completed / On Hold / Open Task end **every** open log of the user, so these are
refused (`busy`) while the timer runs on another task, and stop the local timer when it runs on this one. Review leaves
the timer running.

## 5. Events (`listen`)

| Event | Payload | When |
|---|---|---|
| `timer:changed` | `TimerSnapshot` | any state change, and every 1 s while running (UI never counts time itself) |
| `session:changed` | `Session \| null` | sign in/out, company switch, forced sign-out |
| `idle:question` | result of `get_idle_question` | idle time needs a reason, or the question changed or closed |
| `overtime:prompt` | `{}` | 8 h of work reached (visible mode) |
| `toast` | `{ kind: "info" \| "success" \| "warning" \| "error"; message: string }` | short feedback |
| `navigate` | `{ to: "picker" \| "timer" }` | tray "Choose another task…" |

## 6. Rules carried over from the Electron app (keep exactly)

- **Idle:** no keyboard/mouse input for 5 min (system idle time) → transition `IDLE` on the server and subtract those 5 min
  from work time. Input returns → transition `ACTIVE_PRODUCTIVE` (if that fails, start a
  new log on the same task) and toast "Tracking resumed". 60 min idle (counted from the last input) → stop the timer and notify.
- **Reason for idle time** (`idle_reason.rs`, API guide: PMS-API `docs/idle-time-reasons.md`): settings from
  `GET /idle-periods/setup`, read once per idle time. One second after `thresholdMinutes` without input the question opens and
  stays open. After the idle time ended (however it ended) `GET /idle-periods/awaiting-reason` gives its period, tried for up
  to 6 s; also checked at start, after sign-in and when the network returns. A failure is retried every 30 s and touches
  neither the timer nor the session. No questions in silent mode, or when the API has no such endpoint.
- **Breaks:** reasons from the API with `durationLimitMinutes`; fallback limit by name (tea/coffee/snack 15 min,
  lunch/dinner/meal 30 min); warn once when the limit passes. Capture and idle detection pause during a break.
- **Overtime:** at 8 h of work → prompt "Continue as overtime?" → `OVERTIME` transition, or stop.
- **Sleep/lock:** detected by a 5 s loop (clock jump > 30 s = slept; lock = idle rising / OS session lock where available) →
  send a heartbeat immediately, pause capture, re-check the active timer on wake. OS lock: Windows = input desktop not
  openable; Linux = `org.gnome.ScreenSaver.GetActive` (session bus), else systemd-logind `LockedHint` of the session
  (system bus). No answer counts as "not locked". **A sleep of at least 5 minutes** (`SLEEP_STOP_AFTER`; 60 s with
  `PMS_DEV_FAST`) stops the timer on wake (any running state) with `endTime` = the moment sleep began (rule D below).
- **Web timers:** the 30 s active-timer poll picks up a timer started in the web app and starts tracking; if the server
  says no timer, stop tracking (15 s grace after a local start).

### Shutdown, sleep and start-up guard

The server ends an abandoned timer at its last heartbeat after 5 minutes, but until then the web shows "Working", and if
the computer comes back sooner the 30 s poll would re-adopt the still-open log as a "web timer" so the off time would count
as work. Three rules close that gap:

**A. Stop on shutdown / restart / log-off (best effort).** `Core::stop_on_exit(3 s)` sends one `PUT …/time-logs/end` with
`endTime` = now. It runs on its own thread with its own tokio runtime and HTTP client, using the cached access token, and
shares nothing with the app (no `op` lock, which a poll can hold for 45 s; no app runtime, tray or webview, which can be
stuck waiting for the blocked UI thread). Uploads (screenshots, app usage) stay in the disk queue; the stop is sent first.
On success the alive record is deleted; on failure it stays, and rule C ends the log at the next start.
- **Windows:** tao turns `WM_ENDSESSION` (shutdown, restart, log-off; also the Restart Manager) into `RunEvent::Exit` on the
  UI thread and ends the process when it returns; `lib.rs` calls `stop_on_exit` there (a no-op when no timer runs, which
  includes tray Quit, which stops the timer first). `WM_QUERYENDSESSION` is not handled (tao answers "yes").
  `ShutdownBlockReasonCreate` is deliberately not used: it declares that the app *blocks* shutdown (the user then waits
  at "this app is preventing shutdown" until the reason is destroyed or they force it), it must be called on the window's
  thread, and Windows shows the text only for a blocking app, which we are not (we need three seconds).
- **Ubuntu:** `tracker/logind.rs`, on its own system-bus connection, takes a systemd-logind **delay** inhibitor
  (`Inhibit("shutdown:sleep", "PMS Desktop", "Stopping your timer", "delay")`) while a timer runs. On
  `PrepareForShutdown(true)` it calls `stop_on_exit` and drops the inhibitor (logind waits at most `InhibitDelayMaxSec`,
  5 s by default). On `PrepareForSleep(true)` it records the exact sleep start (used by rule D) and drops the inhibitor at
  once so suspend is never delayed; after resume the inhibitor is taken again. Log-out and `kill` send **SIGTERM**: the
  same stop, then the app exits.

**C. Start-up guard (power loss, battery death, forced shutdown, crash).** While a timer runs, `{ timeLogId, taskId,
lastAliveAt (UTC) }` is written to `<app data>/timer-alive.json` on every heartbeat (30 s) and every state change; only a
confirmed stop deletes it. At start-up the file is loaded; the **first active-timer poll after sign-in** (under the `op`
lock, before any adoption) decides: server log id equals the saved id and `now - lastAliveAt > 2 min` → `PUT …/end` with
`endTime` = `lastAliveAt`, do **not** adopt, and (visible mode) toast + notification "Your timer was stopped at h:mm AM/PM
when this computer turned off." Another log id (for example started on the web) or no log → the record is dropped and the
poll behaves as before; within 2 minutes (an app restart) the log is adopted as before. If that call cannot reach the server
the guard retries on the next poll. An API that ignores `endTime` still ends the log, at now.

**D. Sleep / lid close.** A clock jump of more than 30 s in the 5 s loop is a sleep. Sleeping **under 5 minutes**: as before
(heartbeat, pause capture, go idle if the gap is at least the idle threshold, re-check the active timer). **5 minutes or
more:** on wake the timer is stopped with `endTime` = the moment sleep began (the last check before the jump; on Ubuntu the
exact `PrepareForSleep(true)` time) and the employee is notified "…when this computer went to sleep." If that stop cannot
reach the server (often no network right after resume) the timer still stops locally and the log is remembered
(`lastAliveAt` = the sleep start), so the poll ends it before it can be adopted. On Windows **Modern Standby** the PC can keep
running with the screen off and no clock jump: the app then keeps running and the normal idle rules apply (5 minutes →
IDLE, 60 minutes → stop).

Pure decision functions with unit tests: `alive::decide`, `alive::clamp_end`, `power::sleep_began`, `power::sleep_stop_at`.

## 7. Tracking

Platform sources:

| | Windows | Ubuntu, Xorg session | Ubuntu, Wayland session |
|---|---|---|---|
| Idle time | `GetLastInputInfo` | XScreenSaver extension (`x11rb`), else GNOME Mutter | GNOME Mutter `org.gnome.Mutter.IdleMonitor.GetIdletime` (D-Bus) |
| Active window | `active-win-pos-rs` | `active-win-pos-rs` (EWMH `_NET_ACTIVE_WINDOW`, `/proc/<pid>/exe`) | X11 (XWayland) windows only; otherwise app `"Unknown"`, empty title |
| Screenshots | `xcap` (GDI) | X11 root window via `x11rb` (all monitors) | Not available (no X11 root); a failure is logged once per run |
| Tray | Click toggles the window | AppIndicator: click opens the menu; menu item **Open PMS Desktop** | same |

- Screenshots: every `screenshotTimer` minutes (default 10), at a random moment inside each interval; all monitors stitched
  side by side; longest edge ≤ 1920 px; JPEG quality 70; `screenshotBlur = On` → pixelate (downscale ×16 then upscale);
  activity % for the interval = share of 10 s samples with input (keyboard/mouse not distinguished; send the same value in both fields).
- App usage: poll the active window every 5 s; a session closes when the program or title changes; flush every 60 s.
- Offline queue: screenshots and app-usage batches are written to `<app data>/queue/` and retried with backoff
  (5 s → 5 min); cap 500 MB / 7 days; heartbeats are not queued.
- Employee settings: cached 15 min.
- Screenshots, app usage, activity samples and idle detection run only in `working`. Work time accrues in `working` and
  `paused` (the server counts `PRODUCTIVE_PAUSE` as productive), break time in `break`, nothing in `away` / `idle`.

### Review and completed alerts (`alerts.rs`)

PMS-API stores a notification for the project manager and the task's creator when someone else moves a task to Review
(`REVIEW`) or Completed (`COMPLETED`). The app shows those two types as desktop notifications; all others stay web-only.

- Each is shown once: the highest id handled is kept per user + company in `<app data>/alerts-seen.json`. The first check of
  an account only sets the starting point. More than two at once become one summary.
- Read-only: nothing is marked as read. No `op` lock, and a failed check never marks the app offline or touches the session.
- Not in silent mode. The user's notification switches in PMS web apply, because PMS-API then stores nothing.

## 8. Tracking mode

| | Visible | Silent |
|---|---|---|
| Window | Opens on tray click and at start-up when signed out | Opens only from the tray |
| Notifications / toasts / idle reason / overtime prompt | Yes | None (idle rules still apply silently; overtime continues as overtime) |
| Task choice | Employee picks | Employee picks (no auto-start) |
| Tray | Full menu | Same icon, short menu: Open, Pause/Stop, About, Quit |
| First sign-in | One-time notice: "This computer's activity (screenshots, apps and idle time) is tracked by your company while a timer runs." Must be accepted. | Same |

## 9. Tray menu (visible mode)

```
● Working · <project> · <task>   02:14      (disabled status line)
  Pause | Resume
  Away
  Stop
  Start on ▸  <5 recent tasks> · ─── · Choose another task…
  Switch company ▸ <companies> (disabled while running)
  Open PMS
  Start at login ✓
  Quit                                       (confirms if running)
```

Icon per state: working (teal), paused/away/break (amber), idle (grey), stopped (outline). Left-click toggles the window
next to the tray (Windows). Linux AppIndicator icons send no clicks, so on Linux the menu starts with **Open PMS Desktop**
and the window opens at the top right. Single instance: a second launch focuses the window.

## 10. CI and releases

`.github/workflows/desktop-build.yml`:

| Job | Runner | What |
|---|---|---|
| `checks` | windows-latest | typecheck, frontend tests, `cargo test`, `cargo clippy --all-targets -D warnings` |
| `checks-linux` | ubuntu-22.04 | system packages (`.github/scripts/install-linux-deps.sh`), `cargo test`, clippy |
| `selftest-windows` | windows-latest | `cargo run -- --selftest` against staging with secrets `PMS_STAGING_TEST_EMAIL` / `PMS_STAGING_TEST_PASSWORD` (read-only: no timers, no uploads; skipped with a notice when unset) |
| `build` | via `desktop-bundle.yml` | pull requests (staging) and manual runs (`channel` input): Windows NSIS + Ubuntu deb/AppImage as artifacts |
| `release` | via `desktop-bundle.yml` | push to `build/staging` → staging pre-release; push to `main` → release `desktop-v<version>`; `contents: write` only here |

**Where releases go.** With the secret `RELEASES_REPO_TOKEN` (fine-grained PAT, *Contents: read and write* on the public
repository `Jeevan-Tech-Digital-Innovations/PMS-Desktop-Releases`, which needs at least one commit), installers and
`latest.json` are published there: production as `desktop-v<version>` (the repository's "latest" release), staging as one
**moving pre-release `desktop-staging`**, deleted (with its tag) and recreated by a job that runs once before the build
matrix, so `releases/download/desktop-staging/latest.json` is a stable URL. Without the token, releases are created in this
repository as before (`desktop-staging-v<version>-<run>`) and there is nothing for the updater to read.

Repository variables `PMS_API_URL_<CHANNEL>`, `AXIS_API_URL_<CHANNEL>`, `PMS_WEB_URL_<CHANNEL>` (`STAGING` /
`PRODUCTION`) override the default URLs.

## 11. Automatic updates (from 2.0.1)

`tauri-plugin-updater` (+ `tauri-plugin-process` for the restart). Each channel reads its own `latest.json` (section 1,
`UPDATER_ENDPOINT`); packages are signed, the app verifies them against the public key compiled in (`UPDATER_PUBKEY`).

- **Policy** (`updater.rs`): check 1 minute after start-up and every 6 hours; download in the background (signature checked
  while downloading); **install only when no timer is running** and no timer operation is in flight (the install is done
  while holding the same `op` lock that start/stop use), then the app restarts. While a timer runs the update waits and the
  tray shows **Restart to update (vX.Y.Z)**; choosing it asks for confirmation when a timer runs, stops the timer and
  installs. Windows: the NSIS installer runs in passive mode and starts the app again. Ubuntu: only an **AppImage** (the
  `APPIMAGE` environment variable is set) can replace itself; a `.deb` install shows **New version available — Download**,
  which opens the release page.
- **Disabled** (one log line) when the build has no `UPDATER_PUBKEY`, or the Tauri config has no `plugins.updater`. CI writes
  that config (`tauri.updater.conf.json`, not committed) together with `bundle.createUpdaterArtifacts: true` only when the
  signing key and the public key are both configured; unsigned builds still work, they just do not update.
- A staging build only updates to a **higher version number**: bump `version` for every staging release you want to roll out.
