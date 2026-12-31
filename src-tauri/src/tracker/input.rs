//! When the keyboard and the mouse were last used, so that their activity can be reported separately.
//! Only the kind of device is looked at: which key was pressed is never read, stored or sent.
//!
//! Windows: Raw Input (event headers only). Linux on X11: XInput2 raw events. macOS: `CGEventSource`.
//! Where the kind is unknown (Wayland, touch, windows running as administrator) `None` or an old age is returned,
//! and `ActivitySampler` counts the input for both.

/// Seconds since the last input of each kind; `None`: none seen.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct InputAges {
    pub keyboard: Option<u64>,
    pub mouse: Option<u64>,
}

/// The first call starts listening (Windows, Linux).
pub fn ages() -> InputAges {
    imp::ages()
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
mod imp {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{LazyLock, Once};
    use std::time::Instant;

    use super::InputAges;

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    /// Milliseconds after `START`, plus one; 0 = not seen yet.
    static KEYBOARD: AtomicU64 = AtomicU64::new(0);
    static MOUSE: AtomicU64 = AtomicU64::new(0);

    fn now() -> u64 {
        START.elapsed().as_millis() as u64 + 1
    }

    fn on_keyboard() {
        KEYBOARD.store(now(), Ordering::Relaxed);
    }

    fn on_mouse() {
        MOUSE.store(now(), Ordering::Relaxed);
    }

    pub fn ages() -> InputAges {
        static LISTEN: Once = Once::new();
        LISTEN.call_once(|| {
            let res = std::thread::Builder::new().name("input-kind".into()).spawn(|| {
                let why = listen().err().unwrap_or_else(|| "listener ended".into());
                log::info!("keyboard and mouse activity can't be told apart: {why}");
            });
            if let Err(e) = res {
                log::warn!("input listener: {e}");
            }
        });
        let now = now();
        let age = |at: &AtomicU64| match at.load(Ordering::Relaxed) {
            0 => None,
            t => Some(now.saturating_sub(t) / 1000),
        };
        InputAges { keyboard: age(&KEYBOARD), mouse: age(&MOUSE) }
    }

    /// Blocks for as long as input can be observed.
    #[cfg(target_os = "windows")]
    fn listen() -> Result<(), String> {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::Input::{
            GetRawInputData, HRAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_HEADER, RIDEV_INPUTSINK, RIM_TYPEKEYBOARD,
            RIM_TYPEMOUSE, RegisterRawInputDevices,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, WM_INPUT,
        };
        const GENERIC_DESKTOP: u16 = 1;
        const USAGE_MOUSE: u16 = 2;
        const USAGE_KEYBOARD: u16 = 6;

        // SAFETY: a message-only window of the built-in STATIC class, owned by this thread.
        let hwnd = unsafe {
            CreateWindowExW(0, windows_sys::w!("STATIC"), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null())
        };
        if hwnd.is_null() {
            return Err(format!("no message window: {}", std::io::Error::last_os_error()));
        }
        // INPUTSINK: also while another program is in front. This replaces tao's registration for its (unused)
        // device events: Windows keeps one target per process and device kind.
        let device = |usage| RAWINPUTDEVICE { usUsagePage: GENERIC_DESKTOP, usUsage: usage, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
        let devices = [device(USAGE_MOUSE), device(USAGE_KEYBOARD)];
        // SAFETY: `devices` is a live array of the given length and element size.
        let ok = unsafe { RegisterRawInputDevices(devices.as_ptr(), devices.len() as u32, size_of::<RAWINPUTDEVICE>() as u32) };
        if ok == 0 {
            return Err(format!("raw input: {}", std::io::Error::last_os_error()));
        }
        let mut msg = MSG::default();
        // SAFETY: `msg` is a valid MSG owned by this frame; 0 = quit, -1 = error.
        while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
            if msg.message == WM_INPUT {
                let mut header = RAWINPUTHEADER::default();
                let size = size_of::<RAWINPUTHEADER>() as u32;
                let mut len = size;
                // SAFETY: lParam of WM_INPUT is a raw input handle; RID_HEADER writes at most `len` bytes to `header`.
                let read = unsafe {
                    GetRawInputData(msg.lParam as HRAWINPUT, RID_HEADER, std::ptr::from_mut(&mut header).cast(), &mut len, size)
                };
                if read == size {
                    match header.dwType {
                        RIM_TYPEKEYBOARD => on_keyboard(),
                        RIM_TYPEMOUSE => on_mouse(),
                        _ => {}
                    }
                }
            }
            // SAFETY: a message just received on this thread (the default handler frees the raw input data).
            unsafe { DispatchMessageW(&msg) };
        }
        Ok(())
    }

    /// Blocks for as long as input can be observed.
    #[cfg(target_os = "linux")]
    fn listen() -> Result<(), String> {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::Event;
        use x11rb::protocol::xinput::{ConnectionExt as _, Device, EventMask, XIEventMask};

        if crate::config::is_wayland() {
            return Err("Wayland session".into());
        }
        let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
        let root = conn.setup().roots.get(screen).ok_or("no X11 screen")?.root;
        conn.xinput_xi_query_version(2, 2).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
        let mask = XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_BUTTON_PRESS | XIEventMask::RAW_MOTION;
        conn.xinput_xi_select_events(root, &[EventMask { deviceid: Device::ALL_MASTER.into(), mask: vec![mask] }])
            .map_err(|e| e.to_string())?
            .check()
            .map_err(|e| e.to_string())?;
        loop {
            match conn.wait_for_event().map_err(|e| e.to_string())? {
                Event::XinputRawKeyPress(_) => on_keyboard(),
                Event::XinputRawButtonPress(_) | Event::XinputRawMotion(_) => on_mouse(),
                _ => {}
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::InputAges;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceSecondsSinceLastEventType(source_state: i32, event_type: u32) -> f64;
    }
    const COMBINED_SESSION_STATE: i32 = 0;
    /// Key down, modifier keys.
    const KEYBOARD: [u32; 2] = [10, 12];
    /// Left / right / other button down, moved, left / right / other drag, scroll wheel.
    const MOUSE: [u32; 8] = [1, 3, 25, 5, 6, 7, 27, 22];

    fn age(types: &[u32]) -> Option<u64> {
        types
            .iter()
            // SAFETY: pure query with constant arguments.
            .map(|t| unsafe { CGEventSourceSecondsSinceLastEventType(COMBINED_SESSION_STATE, *t) })
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| s as u64)
            .min()
    }

    pub fn ages() -> InputAges {
        InputAges { keyboard: age(&KEYBOARD), mouse: age(&MOUSE) }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
mod imp {
    pub fn ages() -> super::InputAges {
        super::InputAges::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn query_does_not_panic() {
        let _ = super::ages();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let _ = super::ages();
    }
}
