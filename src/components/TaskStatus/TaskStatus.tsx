import { useCallback, useEffect, useState } from "react";
import { api } from "../../lib/backend";
import type { TaskRef, TaskStatusInfo, TaskStatusKey } from "../../lib/types";
import { useAppState, useStore } from "../../state/StoreProvider";
import { Icon } from "../Icon/Icon";
import { Menu, MenuItem, MenuLabel } from "../Menu/Menu";
import styles from "./TaskStatus.module.css";

const TONE: Record<TaskStatusKey, string> = {
  opentask: styles.grey,
  inprogress: styles.teal,
  review: styles.amber,
  completed: styles.green,
  onhold: styles.grey,
  "re-assigned": styles.amber,
  archived: styles.grey,
};

/** PMS stops the running timer when a task moves to one of these. */
const STOPS_TIMER: TaskStatusKey[] = ["completed", "onhold", "opentask"];

/** The task's status in PMS, with a menu of what this person may change it to. */
export function TaskStatus({ task, placement }: { task: TaskRef; placement?: "bottom" | "top" }) {
  const store = useStore();
  const busy = useAppState((s) => s.busy);
  const online = useAppState((s) => s.timer.online);
  const timing = useAppState((s) => s.timer.task?.taskId === task.taskId);
  const [info, setInfo] = useState<TaskStatusInfo | null>(null);
  const { taskId } = task;

  const load = useCallback(() => {
    let live = true;
    api.getTaskStatus(taskId).then(
      (i) => live && setInfo(i),
      () => undefined, // Not essential: the status shows again on the next focus or reconnect.
    );
    return () => {
      live = false;
    };
  }, [taskId]);

  useEffect(() => {
    setInfo(null);
  }, [taskId]);

  useEffect(() => (online ? load() : undefined), [online, load]);

  // It may have been approved or sent back on the web while this window was hidden.
  useEffect(() => {
    let cancel: (() => void) | undefined;
    const onFocus = () => {
      cancel?.();
      cancel = load();
    };
    window.addEventListener("focus", onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      cancel?.();
    };
  }, [load]);

  if (!info) return null;

  const pill = (
    <>
      <span className={styles.dot} aria-hidden="true" />
      {info.label}
    </>
  );
  const cls = `${styles.pill} ${TONE[info.status]}`;

  if (info.options.length === 0) {
    return (
      <span className={cls} title={info.status === "review" ? "Waiting for your manager's review" : undefined}>
        {pill}
      </span>
    );
  }

  const change = async (status: TaskStatusKey) => {
    const res = await store.setTaskStatus(task, status);
    if (res.ok) setInfo(res.value);
    else load();
  };

  const hint = (status: TaskStatusKey) => {
    if (status === "inprogress" && !timing) return " (starts timer)";
    if (STOPS_TIMER.includes(status) && timing) return " (stops timer)";
    return "";
  };

  return (
    <Menu
      label={`Task status: ${info.label}. Change`}
      placement={placement}
      align="right"
      triggerClassName={`${cls} ${styles.button}`}
      trigger={
        <>
          {pill}
          <Icon name="chevronDown" size={12} />
        </>
      }
    >
      {({ close }) => (
        <>
          <MenuLabel>Change status to</MenuLabel>
          {info.options.map((o) => (
            <MenuItem
              key={o.status}
              disabled={busy}
              onSelect={() => {
                close();
                void change(o.status);
              }}
            >
              {o.label}
              {hint(o.status)}
            </MenuItem>
          ))}
        </>
      )}
    </Menu>
  );
}
