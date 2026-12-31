//! System idle time (seconds since the last keyboard/mouse input, system-wide).
//!
//! Windows: `GetLastInputInfo`. Linux: GNOME Mutter IdleMonitor (D-Bus) or the X11 XScreenSaver extension
//! (see `tracker::linux`). macOS: `CGEventSourceSecondsSinceLastEventType`. No hooks, no keylogging.

use super::input::InputAges;

/// Seconds since the last user input, or `None` if the OS call fails.
pub fn system_idle_secs() -> Option<u64> {
    imp::idle_secs()
}

/// Share of the time with keyboard and with mouse input (0–100 each).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Activity {
    pub keyboard: u8,
    pub mouse: u8,
}

/// Activity samples: one every 10 s; a sample is "active" for a device when it was used since the previous one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ActivitySampler {
    samples: u32,
    keyboard: u32,
    mouse: u32,
}

impl ActivitySampler {
    /// `idle_secs`: since any input. Input of an unknown kind counts for both, so that no activity is lost.
    pub fn record(&mut self, idle_secs: u64, ages: InputAges, sample_period_secs: u64) {
        self.samples += 1;
        if idle_secs >= sample_period_secs {
            return;
        }
        let used = |age: Option<u64>| age.is_some_and(|a| a < sample_period_secs);
        let (keyboard, mouse) = (used(ages.keyboard), used(ages.mouse));
        let unknown = !keyboard && !mouse;
        self.keyboard += u32::from(keyboard || unknown);
        self.mouse += u32::from(mouse || unknown);
    }

    /// Share of active samples. With no samples yet, 0.
    pub fn activity(&self) -> Activity {
        let percent = |active: u32| (f64::from(active) * 100.0 / f64::from(self.samples.max(1))).round() as u8;
        Activity { keyboard: percent(self.keyboard), mouse: percent(self.mouse) }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    pub fn idle_secs() -> Option<u64> {
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: `info` is a properly sized LASTINPUTINFO owned by this frame.
        let ok = unsafe { GetLastInputInfo(&mut info) };
        if ok == 0 {
            return None;
        }
        // SAFETY: no arguments; both values are 32-bit tick counts, so wrapping_sub handles the 49-day wrap.
        let now = unsafe { GetTickCount() };
        Some(u64::from(now.wrapping_sub(info.dwTime)) / 1000)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(source_state: i32, event_type: u32) -> f64;
    }
    const COMBINED_SESSION_STATE: i32 = 0;
    const ANY_INPUT_EVENT: u32 = u32::MAX;

    pub fn idle_secs() -> Option<u64> {
        // SAFETY: pure query with constant arguments.
        let s = unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, ANY_INPUT_EVENT) };
        if s.is_finite() && s >= 0.0 { Some(s as u64) } else { None }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    pub fn idle_secs() -> Option<u64> {
        crate::tracker::linux::idle_secs(crate::config::is_wayland())
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod imp {
    pub fn idle_secs() -> Option<u64> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ages(keyboard: Option<u64>, mouse: Option<u64>) -> InputAges {
        InputAges { keyboard, mouse }
    }

    #[test]
    fn keyboard_and_mouse_are_counted_separately() {
        let mut s = ActivitySampler::default();
        assert_eq!(s.activity(), Activity::default());
        s.record(2, ages(Some(2), Some(40)), 10);
        s.record(0, ages(Some(0), Some(3)), 10);
        s.record(1, ages(Some(1), None), 10);
        s.record(15, ages(Some(15), Some(60)), 10);
        assert_eq!(s.activity(), Activity { keyboard: 75, mouse: 25 });
        s.reset();
        s.record(1, ages(None, Some(1)), 10);
        assert_eq!(s.activity(), Activity { keyboard: 0, mouse: 100 });
    }

    #[test]
    fn input_of_an_unknown_kind_counts_for_both() {
        let mut s = ActivitySampler::default();
        s.record(3, ages(None, None), 10);
        s.record(3, ages(Some(300), Some(12)), 10);
        s.record(300, ages(None, None), 10);
        s.record(300, ages(None, None), 10);
        assert_eq!(s.activity(), Activity { keyboard: 50, mouse: 50 });
    }

    #[test]
    fn idle_query_does_not_panic() {
        let _ = system_idle_secs();
    }
}
