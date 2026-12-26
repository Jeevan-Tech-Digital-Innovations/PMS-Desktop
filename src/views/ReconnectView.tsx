import { Button } from "../components/Button/Button";
import { Icon } from "../components/Icon/Icon";
import { useAppState, useStore } from "../state/StoreProvider";
import styles from "./NoticeView.module.css";

/** A stored session is waiting for the network: the employee is still signed in. */
export function ReconnectView() {
  const store = useStore();
  const busy = useAppState((s) => s.busy);
  return (
    <div className={styles.view}>
      <span className={styles.icon}>
        <Icon name="wifiOff" size={32} />
      </span>
      <h1 className={styles.title}>Waiting for connection</h1>
      <p className={styles.text} role="status">
        You&apos;re still signed in. We&apos;ll continue as soon as PMS can be reached.
      </p>
      <div className={styles.actions}>
        <Button variant="primary" size="lg" block disabled={busy} onClick={() => void store.retryConnection()}>
          Retry now
        </Button>
        <Button variant="ghost" block onClick={() => void store.signOut()}>
          Sign out
        </Button>
      </div>
    </div>
  );
}
