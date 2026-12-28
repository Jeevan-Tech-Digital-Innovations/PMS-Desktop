//! Task status workflow, same rules as PMS web (`taskStatusUtils.ts`, `taskMenus.tsx`). Pure.
//!
//! PMS-API accepts any status from anyone, so the role rules are applied here: a member starts a task and submits
//! it for review; only an admin, manager, lead or PM completes it, puts it on hold or reopens it. Re-assigning
//! needs a reason and an assignee, so it stays in the web app.

use crate::types::{TaskStatusInfo, TaskStatusOption};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    OpenTask,
    InProgress,
    Review,
    Completed,
    OnHold,
    Reassigned,
    Archived,
}

impl TaskStatus {
    /// Any stored spelling (key or legacy label) → status, like the API's `normalizeStatusKey`.
    pub fn from_server(raw: Option<&str>) -> Self {
        let s = raw.unwrap_or("").trim().to_lowercase();
        if s.contains("archive") {
            Self::Archived
        } else if s.contains("completed") || s.contains("done") || s.contains("closed") {
            Self::Completed
        } else if s.contains("re-assign") || s.contains("reassign") {
            Self::Reassigned
        } else if s.contains("review") {
            Self::Review
        } else if s.contains("progress") || s.contains("active") {
            Self::InProgress
        } else if s.contains("hold") {
            Self::OnHold
        } else {
            Self::OpenTask
        }
    }

    /// Exact key from the screen.
    pub fn from_key(key: &str) -> Option<Self> {
        let s = Self::from_server(Some(key));
        (s.key() == key).then_some(s)
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::OpenTask => "opentask",
            Self::InProgress => "inprogress",
            Self::Review => "review",
            Self::Completed => "completed",
            Self::OnHold => "onhold",
            Self::Reassigned => "re-assigned",
            Self::Archived => "archived",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OpenTask => "Open Task",
            Self::InProgress => "In Progress",
            Self::Review => "Review",
            Self::Completed => "Completed",
            Self::OnHold => "On Hold",
            Self::Reassigned => "Re-assigned",
            Self::Archived => "Archived",
        }
    }

    /// PMS-API ends **every** open time log of the user (whatever its task) when a task moves to one of these.
    pub fn stops_timer(self) -> bool {
        matches!(self, Self::Completed | Self::OnHold | Self::OpenTask | Self::Reassigned)
    }
}

/// `roles.pms` from Axis: may this person approve and manage tasks?
pub fn is_admin_role(role: &str) -> bool {
    let r = role.trim().to_lowercase();
    r == "pm" || ["admin", "manager", "lead"].iter().any(|k| r.contains(k))
}

/// PMS web: a project has started once it is "In Progress" (or already "Completed").
pub fn project_started(status: &str) -> bool {
    matches!(status.trim().to_lowercase().replace('_', " ").as_str(), "in progress" | "completed")
}

/// What `current` may change to. `creator`: the person created the task, which lets a member also complete it and
/// reopen it (agreed with the PMS-API team). `started`: `None` when the project's status is unknown.
pub fn next_statuses(current: TaskStatus, admin: bool, assigned: bool, creator: bool, started: Option<bool>) -> Vec<TaskStatus> {
    use TaskStatus::*;
    if current == Archived {
        return Vec::new();
    }
    let mut all: Vec<TaskStatus> = if admin {
        vec![InProgress, Review, Completed, OnHold, OpenTask]
    } else if assigned {
        match current {
            OpenTask | Reassigned => vec![InProgress],
            InProgress => vec![Review],
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    if creator && !admin {
        for s in [Completed, OpenTask] {
            if !all.contains(&s) {
                all.push(s);
            }
        }
    }
    all.into_iter().filter(|s| *s != current && !(*s == InProgress && started == Some(false))).collect()
}

pub fn info(current: TaskStatus, options: &[TaskStatus]) -> TaskStatusInfo {
    TaskStatusInfo {
        status: current.key().into(),
        label: current.label().into(),
        options: options.iter().map(|s| TaskStatusOption { status: s.key().into(), label: s.label().into() }).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TaskStatus::*;

    #[test]
    fn reads_keys_and_legacy_labels() {
        for s in [OpenTask, InProgress, Review, Completed, OnHold, Reassigned, Archived] {
            assert_eq!(TaskStatus::from_server(Some(s.key())), s);
            assert_eq!(TaskStatus::from_server(Some(s.label())), s);
            assert_eq!(TaskStatus::from_key(s.key()), Some(s));
        }
        assert_eq!(TaskStatus::from_server(Some("Need to review")), Review);
        assert_eq!(TaskStatus::from_server(Some("To Do")), OpenTask);
        assert_eq!(TaskStatus::from_server(None), OpenTask);
        assert_eq!(TaskStatus::from_key("nonsense"), None);
    }

    #[test]
    fn members_start_and_submit_only() {
        assert_eq!(next_statuses(OpenTask, false, true, false, Some(true)), vec![InProgress]);
        assert_eq!(next_statuses(Reassigned, false, true, false, None), vec![InProgress]);
        assert_eq!(next_statuses(InProgress, false, true, false, Some(true)), vec![Review]);
        assert!(next_statuses(Review, false, true, false, Some(true)).is_empty());
        assert!(next_statuses(Completed, false, true, false, Some(true)).is_empty());
        assert!(next_statuses(InProgress, false, false, false, Some(true)).is_empty(), "not assigned to them");
    }

    #[test]
    fn the_creator_completes_and_reopens() {
        assert_eq!(next_statuses(Review, false, false, true, None), vec![Completed, OpenTask]);
        assert_eq!(next_statuses(Completed, false, false, true, None), vec![OpenTask]);
        assert_eq!(next_statuses(InProgress, false, true, true, Some(true)), vec![Review, Completed, OpenTask]);
        assert!(next_statuses(Review, false, false, false, None).is_empty(), "not the creator");
        assert!(next_statuses(Archived, false, true, true, None).is_empty());
    }

    #[test]
    fn admins_manage_every_task() {
        assert_eq!(next_statuses(Review, true, false, false, Some(true)), vec![InProgress, Completed, OnHold, OpenTask]);
        assert!(next_statuses(Archived, true, true, false, Some(true)).is_empty());
    }

    #[test]
    fn a_project_that_has_not_started_blocks_in_progress() {
        assert!(next_statuses(OpenTask, false, true, false, Some(false)).is_empty());
        assert!(!next_statuses(Review, true, true, false, Some(false)).contains(&InProgress));
        assert!(project_started("In Progress") && project_started("IN_PROGRESS") && project_started("completed"));
        assert!(!project_started("Not Started") && !project_started(""));
    }

    #[test]
    fn roles() {
        for r in ["admin", "Manager", "project_manager", "Team Lead", "PM"] {
            assert!(is_admin_role(r), "{r}");
        }
        for r in ["", "member", "employee", "development"] {
            assert!(!is_admin_role(r), "{r}");
        }
    }
}
