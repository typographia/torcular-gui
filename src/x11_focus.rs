use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, PropMode,
    Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Mutter ignores _NET_ACTIVE_WINDOW requests that carry CurrentTime, which is
/// what gpui's X11 backend sends. Without a valid timestamp the request counts
/// as focus stealing, the Xwayland focus stays on the compositor's placeholder
/// window and the client never receives a single key event. We re-issue the same
/// request with a real server timestamp so click-to-type works under GNOME.
struct Activator {
    conn: RustConnection,
    root: Window,
    helper: Window,
    stamp_atom: Atom,
    active_atom: Atom,
    pid_atom: Atom,
    client_list_atom: Atom,
}

impl Activator {
    fn new() -> Option<Self> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let helper = conn.generate_id().ok()?;
        conn.create_window(
            x11rb::COPY_FROM_PARENT as u8,
            helper,
            root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .ok()?;
        let stamp_atom = conn
            .intern_atom(false, b"_TORCULAR_ACTIVATION_STAMP")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let active_atom = conn
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let pid_atom = conn
            .intern_atom(false, b"_NET_WM_PID")
            .ok()?
            .reply()
            .ok()?
            .atom;
        let client_list_atom = conn
            .intern_atom(false, b"_NET_CLIENT_LIST")
            .ok()?
            .reply()
            .ok()?
            .atom;
        conn.flush().ok()?;
        Some(Self {
            conn,
            root,
            helper,
            stamp_atom,
            active_atom,
            pid_atom,
            client_list_atom,
        })
    }

    /// Window belonging to this process, as reported by the window manager.
    fn app_window(&self) -> Option<Window> {
        let list = self
            .conn
            .get_property(
                false,
                self.root,
                self.client_list_atom,
                AtomEnum::WINDOW,
                0,
                256,
            )
            .ok()?
            .reply()
            .ok()?;
        let pid = std::process::id();
        for window in list.value32()? {
            let owner = self
                .conn
                .get_property(false, window, self.pid_atom, AtomEnum::CARDINAL, 0, 1)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .and_then(|property| property.value32().and_then(|mut values| values.next()));
            if owner == Some(pid) {
                return Some(window);
            }
        }
        None
    }

    /// Real server timestamp, read from a PropertyNotify on a throwaway window.
    fn server_time(&self) -> Option<u32> {
        self.conn
            .change_property8(
                PropMode::APPEND,
                self.helper,
                self.stamp_atom,
                AtomEnum::STRING,
                b".",
            )
            .ok()?;
        self.conn.flush().ok()?;
        let deadline = Instant::now() + Duration::from_millis(200);
        while Instant::now() < deadline {
            match self.conn.poll_for_event().ok()? {
                Some(Event::PropertyNotify(event)) if event.window == self.helper => {
                    return Some(event.time);
                }
                Some(_) => continue,
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        None
    }

    fn activate(&mut self) -> bool {
        let Some(window) = self.app_window() else {
            return false;
        };
        let Some(stamp) = self.server_time() else {
            return false;
        };
        let event = ClientMessageEvent::new(32, window, self.active_atom, [1, stamp, 0, 0, 0]);
        let sent = self
            .conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            )
            .is_ok();
        let _ = self.conn.flush();
        sent
    }
}

static ACTIVATOR: OnceLock<Mutex<Option<Activator>>> = OnceLock::new();

fn with_activator<T>(f: impl FnOnce(&mut Activator) -> T) -> Option<T> {
    let slot = ACTIVATOR.get_or_init(|| Mutex::new(Activator::new()));
    let mut guard = slot.lock().ok()?;
    let activator = guard.as_mut()?;
    Some(f(activator))
}

/// Ask the window manager to activate this process' window with a real timestamp.
/// Returns false while the window is not yet mapped.
pub fn activate() -> bool {
    if running_on_wayland() {
        return false;
    }
    with_activator(|activator| activator.activate()).unwrap_or(false)
}

fn running_on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty())
}

/// Activate once the window manager has mapped the window; used at startup.
pub fn activate_when_mapped() {
    if running_on_wayland() {
        return;
    }
    std::thread::spawn(|| {
        for _ in 0..40 {
            if activate() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}
