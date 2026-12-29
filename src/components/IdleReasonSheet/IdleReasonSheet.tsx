import { useEffect, useState } from "react";
import { formatDuration, formatMoment } from "../../lib/format";
import type { IdleReasonType } from "../../lib/types";
import { useAppState, useStore } from "../../state/StoreProvider";
import { Button } from "../Button/Button";
import { Sheet } from "../Sheet/Sheet";
import styles from "./IdleReasonSheet.module.css";

const REASONS: { type: IdleReasonType; label: string }[] = [
  { type: "MEETING", label: "Meeting" },
  { type: "CALL", label: "Call" },
  { type: "OFFLINE_WORK", label: "Offline work" },
  { type: "OTHER", label: "Other" },
];

/**
 * Asks what the employee did during a long idle time. Opens while they are away (`since`); the answer can be sent once
 * PMS has the finished period, a moment after they return. Stays open until answered, or skipped when that is allowed.
 */
export function IdleReasonSheet() {
  const idle = useAppState((s) => s.idle);
  const away = useAppState((s) => s.timer.state === "idle");
  const online = useAppState((s) => s.timer.online);
  const store = useStore();
  const [reason, setReason] = useState<IdleReasonType | null>(null);
  const [note, setNote] = useState("");
  const [sending, setSending] = useState(false);
  const [hidden, setHidden] = useState(false);

  const period = idle?.periods[0];
  const open = idle !== null;
  useEffect(() => {
    if (open) return;
    setReason(null);
    setNote("");
  }, [open]);
  useEffect(() => setHidden(false), [open, period?.id]);

  if (!idle || hidden) return null;

  const send = async (action: () => Promise<{ ok: boolean }>) => {
    setSending(true);
    const res = await action();
    setSending(false);
    if (res.ok) {
      setReason(null);
      setNote("");
    }
  };
  const more = idle.periods.length - 1;

  return (
    <Sheet
      title="What were you doing?"
      footer={
        <>
          {/* PMS can't be reached: never lock the window behind a question that can't be answered yet. */}
          {!period && (!away || !online) && <Button onClick={() => setHidden(true)}>Later</Button>}
          {period && !idle.mandatory && (
            <Button disabled={sending} onClick={() => void send(() => store.skipIdleReason(period.id))}>
              Skip
            </Button>
          )}
          <Button
            variant="primary"
            disabled={!period || sending || !reason || !note.trim()}
            onClick={() => period && reason && void send(() => store.submitIdleReason(period.id, reason, note.trim()))}
          >
            Submit
          </Button>
        </>
      }
    >
      <p className={styles.text}>
        {period
          ? `You were idle for ${formatDuration(period.durationSeconds)}, ${formatMoment(period.startTime)} to ${formatMoment(period.endTime)}${period.taskName ? `, on ${period.taskName}` : ""}.`
          : away
            ? `You've been idle since ${formatMoment(idle.since ?? "")}.`
            : "Saving your idle time. You can send your answer in a moment."}
        {more > 0 && ` ${more} more after this one.`}
      </p>
      <fieldset className={styles.reasons}>
        <legend className={styles.label}>Reason</legend>
        {REASONS.map((r) => (
          <label key={r.type} className={styles.reason}>
            <input type="radio" name="idle-reason" checked={reason === r.type} onChange={() => setReason(r.type)} />
            {r.label}
          </label>
        ))}
      </fieldset>
      <label className={styles.label} htmlFor="idle-note">
        Note
      </label>
      <textarea
        id="idle-note"
        className={styles.textarea}
        rows={3}
        maxLength={500}
        value={note}
        onChange={(e) => setNote(e.target.value)}
        placeholder="e.g. Call with the client about the release"
      />
    </Sheet>
  );
}
