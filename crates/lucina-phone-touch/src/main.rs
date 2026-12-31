//! Sits over the compositor's window on her phone's X screen, takes every press there and writes it to
//! Android's touch device. Without it (stopped, crashed, not installed) the presses reach the compositor as a
//! mouse, as before. When the X screen goes away this ends, and its unit starts it again on the next one.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use lucina_phone_touch::{encode, Finger, Input, Touch, WHEEL_REST};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt, CreateGCAux, CreateWindowAux, EventMask, InputFocus,
    MapState, Rectangle, StackMode, Window, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

/// The process that shows Android on the compositor; its root is Android's own file system.
const COMPOSER: &str = "android.hardware.graphics.composer";
const TOUCH_DEVICE: &str = "dev/input/wl_touch_events";
/// The computer driver draws its own pointer in a window of this name; it takes no input and stays on top.
const POINTER_OVERLAY: &[u8] = b"Cua.AgentCursorOverlay";

fn main() -> Result<()> {
    let (conn, screen) = x11rb::connect(None).context("the X screen is not there")?;
    let root = &conn.setup().roots[screen];
    let (width, height) = (root.width_in_pixels, root.height_in_pixels);
    let root = root.root;

    // A finger has no pointer: an empty cursor, or X draws its own cross into the picture.
    let (empty, no_cursor) = (conn.generate_id()?, conn.generate_id()?);
    conn.create_pixmap(1, empty, root, 1, 1)?.check()?;
    let clear = conn.generate_id()?;
    conn.create_gc(clear, empty, &CreateGCAux::new().foreground(0))?
        .check()?;
    let dot = Rectangle {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    };
    conn.poly_fill_rectangle(empty, clear, &[dot])?.check()?;
    conn.create_cursor(no_cursor, empty, empty, 0, 0, 0, 0, 0, 0, 0, 0)?
        .check()?;

    let glass = conn.generate_id()?;
    let events = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
    let look = CreateWindowAux::new()
        .override_redirect(1)
        .event_mask(events)
        .cursor(no_cursor);
    conn.create_window(
        0,
        glass,
        root,
        0,
        0,
        width,
        height,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &look,
    )?
    .check()?;
    let watch = x11rb::protocol::xproto::ChangeWindowAttributesAux::new()
        .event_mask(EventMask::SUBSTRUCTURE_NOTIFY);
    conn.change_window_attributes(root, &watch)?.check()?;
    conn.map_window(glass)?.check()?;

    let mut compositor = settle(&conn, root, glass)?;
    let mut finger = Finger::new(i32::from(width), i32::from(height));
    let mut android = Android::default();
    let mut rest: Option<Instant> = None;
    println!("lucina-phone-touch: {width}x{height}, compositor window {compositor:?}");

    loop {
        while let Some(event) = conn.poll_for_event().context("the X screen went away")? {
            let input = match event {
                Event::ButtonPress(e) => Input::Press {
                    button: e.detail,
                    x: e.event_x.into(),
                    y: e.event_y.into(),
                },
                Event::ButtonRelease(e) => Input::Release {
                    button: e.detail,
                    x: e.event_x.into(),
                    y: e.event_y.into(),
                },
                Event::MotionNotify(e) => Input::Move {
                    x: e.event_x.into(),
                    y: e.event_y.into(),
                },
                // The compositor came, went or was raised: over it again, and the keyboard to it.
                Event::MapNotify(e) if e.window != glass => {
                    compositor = settle(&conn, root, glass)?;
                    continue;
                }
                Event::ConfigureNotify(e) if Some(e.window) == compositor => {
                    compositor = settle(&conn, root, glass)?;
                    continue;
                }
                Event::DestroyNotify(e) if Some(e.window) == compositor => {
                    compositor = settle(&conn, root, glass)?;
                    continue;
                }
                _ => continue,
            };
            for touch in finger.take(input) {
                android.send(touch);
            }
            if matches!(input, Input::Press { .. }) {
                rest = finger.waits_for_rest().then(|| Instant::now() + WHEEL_REST);
            }
        }
        if rest.is_some_and(|at| at <= Instant::now()) {
            rest = None;
            for touch in finger.take(Input::Rest) {
                android.send(touch);
            }
        }
        wait(&conn, rest)?;
    }
}

/// Puts the glass right above the compositor's window and gives that window the keyboard: X hands keys to
/// whatever lies under the pointer otherwise, which is now the glass.
fn settle(conn: &RustConnection, root: Window, glass: Window) -> Result<Option<Window>> {
    let mut found = None;
    for window in conn.query_tree(root)?.reply()?.children {
        if window == glass {
            continue;
        }
        // A window can go away between the list and the question.
        let Ok(state) = conn.get_window_attributes(window)?.reply() else {
            continue;
        };
        let Ok(size) = conn.get_geometry(window)?.reply() else {
            continue;
        };
        let Ok(name) = conn
            .get_property(
                false,
                window,
                x11rb::protocol::xproto::AtomEnum::WM_NAME,
                x11rb::protocol::xproto::AtomEnum::ANY,
                0,
                64,
            )?
            .reply()
        else {
            continue;
        };
        if state.map_state == MapState::VIEWABLE
            && size.width > 1
            && !name.value.starts_with(POINTER_OVERLAY)
        {
            found = Some(window);
        }
    }
    if let Some(window) = found {
        let above = ConfigureWindowAux::new()
            .sibling(window)
            .stack_mode(StackMode::ABOVE);
        // Both may race with the window going away; its DestroyNotify brings us back here.
        let _ = conn.configure_window(glass, &above)?.check();
        let _ = conn
            .set_input_focus(InputFocus::POINTER_ROOT, window, x11rb::CURRENT_TIME)?
            .check();
    }
    conn.flush()?;
    Ok(found)
}

/// Sleeps until X has something to say, or until `until`.
fn wait(conn: &RustConnection, until: Option<Instant>) -> Result<()> {
    conn.flush()?;
    let timeout = until.map_or(-1, |at| {
        at.saturating_duration_since(Instant::now()).as_millis() as i32 + 1
    });
    let mut fd = libc::pollfd {
        fd: conn.stream().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd, for the length of the call.
    if unsafe { libc::poll(&mut fd, 1, timeout) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            bail!("poll: {error}");
        }
    }
    Ok(())
}

/// Android's touch device, opened when it is first needed and again after Android was restarted.
#[derive(Default)]
struct Android {
    device: Option<File>,
    complained: bool,
}

impl Android {
    fn send(&mut self, touch: Touch) {
        let report = encode(touch, monotonic());
        for _ in 0..2 {
            if self.device.is_none() {
                self.device = open_touch_device();
            }
            match self.device.as_mut().map(|d| d.write_all(&report)) {
                Some(Ok(())) => {
                    self.complained = false;
                    return;
                }
                _ => self.device = None,
            }
        }
        if !self.complained {
            self.complained = true;
            eprintln!("lucina-phone-touch: Android's touch device does not take events right now");
        }
    }
}

/// Never blocks: a device nobody reads refuses to open, and one that is full refuses the report.
fn open_touch_device() -> Option<File> {
    let path = composer_root()?.join(TOUCH_DEVICE);
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()
}

fn composer_root() -> Option<PathBuf> {
    fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        entry.file_name().to_str()?.parse::<u32>().ok()?;
        let command = fs::read(entry.path().join("cmdline")).ok()?;
        let program = command.split(|b| *b == 0).next()?;
        String::from_utf8_lossy(program)
            .contains(COMPOSER)
            .then(|| entry.path().join("root"))
    })
}

fn monotonic() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec for the call to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}
