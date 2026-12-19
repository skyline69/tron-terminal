//! The general pasteboard through arboard. macOS has no primary selection, so
//! tron keeps its own for middle click paste.

use std::cell::RefCell;

use winit::window::Window;

pub struct Clipboard {
    pasteboard: Option<RefCell<arboard::Clipboard>>,
    selection: RefCell<String>,
}

impl Clipboard {
    pub fn needs_event_loop(&self, _primary: bool) -> bool {
        false
    }

    pub fn new(_window: &dyn Window) -> Self {
        let pasteboard = arboard::Clipboard::new()
            .map_err(|error| log::warn!("pasteboard unavailable: {error}"))
            .ok()
            .map(RefCell::new);
        Self { pasteboard, selection: RefCell::default() }
    }

    pub fn load(&self, primary: bool) -> Option<String> {
        if primary {
            return Some(self.selection.borrow().clone());
        }
        let result = self.pasteboard.as_ref()?.borrow_mut().get_text();
        result.map_err(|error| log::debug!("clipboard read failed: {error}")).ok()
    }

    /// Reads an image from the general pasteboard as PNG bytes. Checks PNG first,
    /// then converts TIFF (used by macOS screenshots) via `NSBitmapImageRep`.
    pub fn load_image_png(&self) -> Option<Vec<u8>> {
        use objc2_app_kit::{
            NSBitmapImageFileType, NSBitmapImageRep, NSPasteboard, NSPasteboardTypePNG, NSPasteboardTypeTIFF,
        };
        use objc2_foundation::NSDictionary;

        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: accessing AppKit pasteboard constants on the main thread.
        if let Some(data) = unsafe { pasteboard.dataForType(NSPasteboardTypePNG) } {
            let bytes = data.to_vec();
            if bytes.starts_with(b"\x89PNG") {
                return Some(bytes);
            }
        }
        let tiff = unsafe { pasteboard.dataForType(NSPasteboardTypeTIFF) }?;
        let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
        let properties = NSDictionary::new();
        // SAFETY: empty properties dictionary is valid for PNG encoding.
        let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &properties) }?;
        let bytes = png.to_vec();
        bytes.starts_with(b"\x89PNG").then_some(bytes)
    }

    pub fn store(&self, primary: bool, text: String) {
        if primary {
            *self.selection.borrow_mut() = text;
        } else if let Some(pasteboard) = &self.pasteboard
            && let Err(error) = pasteboard.borrow_mut().set_text(text)
        {
            log::debug!("clipboard write failed: {error}");
        }
    }
}
