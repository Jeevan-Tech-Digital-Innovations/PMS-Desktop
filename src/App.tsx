import { IdleReasonSheet } from "./components/IdleReasonSheet/IdleReasonSheet";
import { OvertimeDialog } from "./components/OvertimeDialog/OvertimeDialog";
import { Spinner } from "./components/Spinner/Spinner";
import { Toasts } from "./components/Toasts/Toasts";
import { WaylandNotice } from "./components/WaylandNotice/WaylandNotice";
import { useAppState } from "./state/StoreProvider";
import { NoticeView } from "./views/NoticeView";
import { PickerView } from "./views/PickerView";
import { ReconnectView } from "./views/ReconnectView";
import { SignInView } from "./views/SignInView";
import { TimerView } from "./views/TimerView";
import styles from "./views/views.module.css";

function Screen() {
  const booted = useAppState((s) => s.booted);
  const session = useAppState((s) => s.session);
  const stopped = useAppState((s) => s.timer.state === "stopped");
  const pickerOpen = useAppState((s) => s.pickerOpen);
  const restoring = useAppState((s) => s.timer.restoring);

  if (!booted) {
    return (
      <div className={styles.splash}>
        <Spinner label="Starting" />
      </div>
    );
  }
  if (!session) return restoring ? <ReconnectView /> : <SignInView />;
  if (!session.firstRunNoticeAccepted) return <NoticeView />;
  if (stopped || pickerOpen) return <PickerView session={session} />;
  return <TimerView session={session} />;
}

export default function App() {
  const signedIn = useAppState((s) => s.session?.firstRunNoticeAccepted === true);
  return (
    <>
      <div className={styles.shell}>
        <WaylandNotice />
        <div className={styles.screen}>
          <Screen />
        </div>
      </div>
      {signedIn && (
        <>
          <IdleReasonSheet />
          <OvertimeDialog />
        </>
      )}
      <Toasts />
    </>
  );
}
