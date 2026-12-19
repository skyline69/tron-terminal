//! smithay-clipboard on Wayland, arboard on X11.

use std::cell::RefCell;

use arboard::{GetExtLinux, LinuxClipboardKind, SetExtLinux};
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::window::Window;

enum Backend {
    Wayland(smithay_clipboard::Clipboard),
    /// arboard serves the selection from its own X connection while alive.
    X11(RefCell<arboard::Clipboard>),
}

pub struct Clipboard {
    inner: Option<Backend>,
}

impl Clipboard {
    /// Regular Wayland reads use Winit's device, which receives the selection
    /// offer even on compositors that only notify the first device per client.
    pub fn needs_event_loop(&self, primary: bool) -> bool {
        !primary && matches!(self.inner, Some(Backend::Wayland(_)))
    }

    pub fn new(window: &dyn Window) -> Self {
        let raw = window.display_handle().ok().map(|handle| handle.as_raw());
        let inner = match raw {
            // SAFETY: the Wayland display outlives the clipboard, because
            // `Session` declares the clipboard before the window and drops it first.
            Some(RawDisplayHandle::Wayland(handle)) => {
                Some(Backend::Wayland(unsafe { smithay_clipboard::Clipboard::new(handle.display.as_ptr()) }))
            }
            Some(RawDisplayHandle::Xlib(_) | RawDisplayHandle::Xcb(_)) => match arboard::Clipboard::new() {
                Ok(clipboard) => Some(Backend::X11(RefCell::new(clipboard))),
                Err(error) => {
                    log::warn!("X11 clipboard unavailable: {error}");
                    None
                }
            },
            _ => {
                log::warn!("clipboard support needs Wayland or X11");
                None
            }
        };
        Self { inner }
    }

    pub fn load(&self, primary: bool) -> Option<String> {
        let result = match self.inner.as_ref()? {
            Backend::Wayland(clipboard) => {
                if primary { clipboard.load_primary() } else { clipboard.load() }.map_err(|error| error.to_string())
            }
            Backend::X11(clipboard) => {
                clipboard.borrow_mut().get().clipboard(kind(primary)).text().map_err(|error| error.to_string())
            }
        };
        result.map_err(|error| log::debug!("clipboard read failed: {error}")).ok()
    }

    /// Reads a PNG image from the clipboard using `wl-paste` (Wayland) or `xclip` (X11).
    pub fn load_image_png(&self) -> Option<Vec<u8>> {
        use std::process::{Command, Stdio};
        let mut command = match self.inner.as_ref()? {
            Backend::Wayland(_) => {
                let mut cmd = Command::new("wl-paste");
                cmd.args(["--no-newline", "--type", "image/png"]);
                cmd
            }
            Backend::X11(_) => {
                let mut cmd = Command::new("xclip");
                cmd.args(["-selection", "clipboard", "-t", "image/png", "-o"]);
                cmd
            }
        };
        let output = command.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        if output.status.success() && output.stdout.starts_with(b"\x89PNG") { Some(output.stdout) } else { None }
    }

    pub fn store(&self, primary: bool, text: String) {
        match &self.inner {
            Some(Backend::Wayland(clipboard)) => {
                if primary {
                    clipboard.store_primary(text);
                } else {
                    clipboard.store(text);
                }
            }
            Some(Backend::X11(clipboard)) => {
                if let Err(error) = clipboard.borrow_mut().set().clipboard(kind(primary)).text(text) {
                    log::debug!("clipboard write failed: {error}");
                }
            }
            None => {}
        }
    }
}

fn kind(primary: bool) -> LinuxClipboardKind {
    if primary { LinuxClipboardKind::Primary } else { LinuxClipboardKind::Clipboard }
}
