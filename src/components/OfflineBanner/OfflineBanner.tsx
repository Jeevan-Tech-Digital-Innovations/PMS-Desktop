import { useStore } from "../../state/StoreProvider";
import { Icon } from "../Icon/Icon";
import styles from "./OfflineBanner.module.css";

export function OfflineBanner({ queued }: { queued: number }) {
  const store = useStore();
  return (
    <div className={styles.banner} role="status">
      <Icon name="wifiOff" size={16} />
      <span>
        Offline — tracking is saved and will sync ({queued} waiting)
      </span>
      <button type="button" className={styles.retry} onClick={() => void store.retryConnection()}>
        Retry
      </button>
    </div>
  );
}
