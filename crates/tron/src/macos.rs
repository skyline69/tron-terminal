//! macOS integration: Option as Alt, notifications, the title bar folder icon and Look Up.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Imp, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AllocAnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSEvent, NSFont, NSFontAttributeName, NSFontManager, NSFontTraitMask, NSFontWeightRegular, NSView,
};
use objc2_foundation::{NSAttributedString, NSBundle, NSDictionary, NSError, NSPoint, NSString, NSURL, NSUUID};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationResponse, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use tron_config::OptionAsAlt as Setting;
use winit::event::Modifiers;
use winit::event_loop::EventLoopProxy;
use winit::keyboard::ModifiersKeyState;
use winit::platform::macos::{BlurMaterial, OptionAsAlt, WindowAttributesMacOS, WindowExtMacOS};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowAttributes};

/// The window's content view.
pub(crate) fn content_view(window: &dyn Window) -> Option<&NSView> {
    let RawWindowHandle::AppKit(handle) = window.window_handle().ok()?.as_raw() else { return None };
    // SAFETY: winit's handle is the window's content view, used on the main thread
    // while the window is alive.
    Some(unsafe { handle.ns_view.cast().as_ref() })
}

/// A word to show in the Look Up panel.
pub struct LookUpWord {
    pub text: String,
    /// Where the word's text baseline starts, in points from the view's top left.
    pub baseline: (f64, f64),
    pub font_family: String,
    pub font_size: f64,
}

/// Finds the word under a point of a window's view, in points from its top left.
pub trait WordAt {
    fn word_at(&self, x: f64, y: f64) -> Option<LookUpWord>;
}

thread_local! {
    /// Each window's word finder, by its view. A closed window's entry stops answering.
    static LOOK_UP: RefCell<HashMap<usize, Weak<dyn WordAt>>> = RefCell::new(HashMap::new());
}

/// Shows the dictionary panel for the word `target` finds when a word in the window
/// is force clicked or tapped with three fingers.
///
/// AppKit sends `quickLookWithEvent:` to the view, which is winit's own class. The
/// method is added to that class at runtime; `class_addMethod` leaves the class
/// unchanged when it is already there.
pub fn install_look_up(window: &dyn Window, target: &Rc<dyn WordAt>) {
    type QuickLook = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
    let Some(view) = content_view(window) else { return };
    let object: &AnyObject = view.as_ref();
    let class = std::ptr::from_ref(object.class()).cast_mut();
    // SAFETY: `quick_look` takes self, the selector and one object and returns nothing,
    // as the type encoding `v@:@` says, which is how AppKit calls `quickLookWithEvent:`.
    // Function pointers all have the size of `Imp`.
    unsafe {
        let imp = std::mem::transmute::<QuickLook, Imp>(quick_look);
        objc2::ffi::class_addMethod(class, sel!(quickLookWithEvent:), imp, c"v@:@".as_ptr());
    }
    LOOK_UP.with_borrow_mut(|targets| {
        targets.retain(|_, target| target.strong_count() > 0);
        targets.insert(std::ptr::from_ref(view).addr(), Rc::downgrade(target));
    });
}

/// `- (void)quickLookWithEvent:(NSEvent *)event`
extern "C-unwind" fn quick_look(this: *mut AnyObject, _cmd: Sel, event: *mut AnyObject) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: AppKit calls this on the main thread with the view and a live event.
    let (view, event) = unsafe { (&*this.cast::<NSView>(), &*event.cast::<NSEvent>()) };
    // winit's view is flipped: the point is measured from its top left.
    let point = view.convertPoint_fromView(event.locationInWindow(), None);
    let key = std::ptr::from_ref(view).addr();
    let target = LOOK_UP.with_borrow(|targets| targets.get(&key).and_then(Weak::upgrade));
    let Some(word) = target.and_then(|target| target.word_at(point.x, point.y)) else { return };

    // The panel draws the word over the terminal's text, so it uses the terminal's font.
    let family = NSString::from_str(&word.font_family);
    let size = word.font_size;
    let font = NSFont::fontWithName_size(&family, size)
        .or_else(|| {
            NSFontManager::sharedFontManager(mtm).fontWithFamily_traits_weight_size(
                &family,
                NSFontTraitMask::empty(),
                5,
                size,
            )
        })
        // SAFETY: AppKit's constant, read-only.
        .unwrap_or_else(|| NSFont::monospacedSystemFontOfSize_weight(size, unsafe { NSFontWeightRegular }));
    let font: &AnyObject = &font;
    // SAFETY: AppKit's constant, read-only.
    let attributes = NSDictionary::from_slices(&[unsafe { NSFontAttributeName }], &[font]);
    // SAFETY: the font attribute's value is an NSFont.
    let text = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(&word.text),
            Some(&attributes),
        )
    };
    view.showDefinitionForAttributedString_atPoint(Some(&text), NSPoint::new(word.baseline.0, word.baseline.1));
}

/// Shows `directory` as the window's proxy icon, the folder icon beside the
/// title. It can be dragged, and Command-clicking it lists the parent folders.
pub fn set_represented_directory(window: &dyn Window, directory: Option<&Path>) {
    let Some(view) = content_view(window) else { return };
    let Some(ns_window) = view.window() else { return };
    let url = directory
        .and_then(Path::to_str)
        .map(|path| NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), true));
    ns_window.setRepresentedURL(url.as_deref());
}

fn option_as_alt(setting: Setting) -> OptionAsAlt {
    match setting {
        Setting::None => OptionAsAlt::None,
        Setting::Left => OptionAsAlt::OnlyLeft,
        Setting::Right => OptionAsAlt::OnlyRight,
        Setting::Both => OptionAsAlt::Both,
    }
}

pub fn window_attributes(attributes: WindowAttributes, setting: Setting) -> WindowAttributes {
    // The terminal background, with its opacity and shaders, extends under a
    // transparent title bar. A translucent window otherwise leaves the title bar
    // without any background. Text starts below it, see `top_inset` in main.rs.
    let platform = WindowAttributesMacOS::default()
        .with_option_as_alt(option_as_alt(setting))
        .with_titlebar_transparent(true)
        .with_fullsize_content_view(true);
    attributes.with_platform_attributes(Box::new(platform))
}

pub fn set_option_as_alt(window: &dyn Window, setting: Setting) {
    let value = option_as_alt(setting);
    if window.option_as_alt() != value {
        window.set_option_as_alt(value);
    }
}

pub fn set_blur_material(window: &dyn Window, material: tron_config::BlurMaterial) {
    let value = match material {
        tron_config::BlurMaterial::FullscreenUi => BlurMaterial::FullScreenUI,
        tron_config::BlurMaterial::HudWindow => BlurMaterial::HudWindow,
        tron_config::BlurMaterial::Menu => BlurMaterial::Menu,
        tron_config::BlurMaterial::Popover => BlurMaterial::Popover,
        tron_config::BlurMaterial::Sidebar => BlurMaterial::Sidebar,
        tron_config::BlurMaterial::Selection => BlurMaterial::Selection,
        tron_config::BlurMaterial::Titlebar => BlurMaterial::Titlebar,
        tron_config::BlurMaterial::HeaderView => BlurMaterial::HeaderView,
        tron_config::BlurMaterial::Tooltip => BlurMaterial::ToolTip,
        tron_config::BlurMaterial::UnderWindowBackground => BlurMaterial::UnderWindowBackground,
    };
    if window.blur_material() != value {
        window.set_blur_material(value);
    }
}

/// Whether the left and right Option keys are held.
pub fn option_keys(modifiers: &Modifiers) -> (bool, bool) {
    (modifiers.lalt_state() == ModifiersKeyState::Pressed, modifiers.ralt_state() == ModifiersKeyState::Pressed)
}

/// Whether the held Option keys act as Alt rather than composing characters.
pub fn option_is_alt(setting: Setting, (left, right): (bool, bool)) -> bool {
    match setting {
        Setting::None => false,
        Setting::Left => left,
        Setting::Right => right,
        Setting::Both => true,
    }
}

const AUTH_UNKNOWN: u8 = 0;
const AUTH_PENDING: u8 = 1;
const AUTH_GRANTED: u8 = 2;
const AUTH_DENIED: u8 = 3;
const MAX_PENDING_NOTIFICATIONS: usize = 16;
const MAX_TRACKED_NOTIFICATIONS: usize = 64;

static AUTH_STATE: AtomicU8 = AtomicU8::new(AUTH_UNKNOWN);
static PENDING_NOTIFICATIONS: Mutex<Vec<(String, String, Option<u64>)>> = Mutex::new(Vec::new());
static NOTIFICATION_WINDOWS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
static ACTIVATED_WINDOWS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static NOTIFICATION_PROXY: OnceLock<EventLoopProxy> = OnceLock::new();

/// Brings tron to the foreground after a user clicks a notification banner.
pub fn activate_app() {
    if let Some(mtm) = MainThreadMarker::new() {
        #[allow(deprecated)]
        objc2_app_kit::NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    }
}

/// Registers the event loop proxy used to wake tron when a notification banner is clicked.
pub fn install_notification_proxy(proxy: EventLoopProxy) {
    let _ = NOTIFICATION_PROXY.set(proxy);
}

/// Window identifiers whose notification banners were clicked since the last call.
pub fn take_activated_windows() -> Vec<u64> {
    std::mem::take(&mut *ACTIVATED_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner))
}

thread_local! {
    /// `UNUserNotificationCenter` does not retain its delegate, so keep it alive here.
    static NOTIFICATION_DELEGATE: RefCell<Option<Retained<NotificationDelegate>>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `NotificationDelegate` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TronNotificationDelegate"]
    struct NotificationDelegate;

    // SAFETY: No extra protocol invariants.
    unsafe impl NSObjectProtocol for NotificationDelegate {}

    // SAFETY: Method signatures match `UNUserNotificationCenterDelegate`.
    unsafe impl UNUserNotificationCenterDelegate for NotificationDelegate {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present_notification(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            // `main.rs` already filters by `notifications.mode`; when a notification
            // reaches macOS while focused, present it as a banner and list entry.
            completion_handler
                .call((UNNotificationPresentationOptions::Banner | UNNotificationPresentationOptions::List,));
        }

        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn did_receive_notification_response(
            &self,
            _center: &UNUserNotificationCenter,
            response: &UNNotificationResponse,
            completion_handler: &DynBlock<dyn Fn()>,
        ) {
            let id = response.notification().request().identifier().to_string();
            let window = NOTIFICATION_WINDOWS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
                .and_then(|map| map.remove(&id));
            if let Some(window_id) = window {
                ACTIVATED_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner).push(window_id);
                if let Some(proxy) = NOTIFICATION_PROXY.get() {
                    proxy.wake_up();
                }
            }
            completion_handler.call(());
        }
    }
);

impl NotificationDelegate {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: `init` is NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// Whether this process runs inside a macOS app bundle with a bundle identifier.
/// Calling `UNUserNotificationCenter::currentNotificationCenter` without one
/// raises `NSInternalInconsistencyException` and aborts the process.
pub fn in_app_bundle() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

fn post_native(title: &str, body: &str, window_id: Option<u64>) {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(body));
    let id = NSUUID::UUID().UUIDString();
    if let Some(window_id) = window_id {
        let mut guard = NOTIFICATION_WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
        let map = guard.get_or_insert_with(HashMap::new);
        if map.len() >= MAX_TRACKED_NOTIFICATIONS
            && let Some(stale) = map.keys().next().cloned()
        {
            map.remove(&stale);
        }
        map.insert(id.to_string(), window_id);
    }
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
    let completion = RcBlock::new(|error: *mut NSError| {
        if !error.is_null() {
            // SAFETY: Apple passes either null or a valid `NSError` for the duration of the callback.
            let description = unsafe { &*error }.localizedDescription();
            log::debug!("native notification failed: {description}");
        }
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&completion));
}

fn send_native(title: &str, body: &str, window_id: Option<u64>) {
    if let Some(mtm) = MainThreadMarker::new() {
        NOTIFICATION_DELEGATE.with_borrow_mut(|slot| {
            if slot.is_none() {
                let delegate = NotificationDelegate::new(mtm);
                let center = UNUserNotificationCenter::currentNotificationCenter();
                center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
                *slot = Some(delegate);
            }
        });
    }
    match AUTH_STATE.load(Ordering::Acquire) {
        AUTH_GRANTED => post_native(title, body, window_id),
        AUTH_DENIED => {}
        AUTH_PENDING => {
            if let Ok(mut pending) = PENDING_NOTIFICATIONS.lock()
                && pending.len() < MAX_PENDING_NOTIFICATIONS
            {
                pending.push((title.to_owned(), body.to_owned(), window_id));
            }
        }
        _ => {
            if AUTH_STATE.compare_exchange(AUTH_UNKNOWN, AUTH_PENDING, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                if let Ok(mut pending) = PENDING_NOTIFICATIONS.lock() {
                    pending.push((title.to_owned(), body.to_owned(), window_id));
                }
                let center = UNUserNotificationCenter::currentNotificationCenter();
                let options = UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound;
                let completion = RcBlock::new(|granted: Bool, error: *mut NSError| {
                    if !error.is_null() {
                        // SAFETY: Apple passes either null or a valid `NSError` for the duration of the callback.
                        let description = unsafe { &*error }.localizedDescription();
                        log::debug!("notification authorization failed: {description}");
                    }
                    let queued = PENDING_NOTIFICATIONS.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default();
                    if granted.as_bool() {
                        AUTH_STATE.store(AUTH_GRANTED, Ordering::Release);
                        for (title, body, window_id) in queued {
                            post_native(&title, &body, window_id);
                        }
                    } else {
                        AUTH_STATE.store(AUTH_DENIED, Ordering::Release);
                    }
                });
                center.requestAuthorizationWithOptions_completionHandler(options, &completion);
            } else {
                send_native(title, body, window_id);
            }
        }
    }
}

/// Sends a native Notification Center banner when running inside `tron.app`
/// with the default `osascript` command. Returns a fallback command when
/// running as a bare binary (no bundle identifier) or using a custom command.
pub fn notify(program: &str, title: &str, body: &str, window_id: Option<u64>) -> Option<Command> {
    if program == "osascript" && in_app_bundle() {
        send_native(title, body, window_id);
        return None;
    }
    Some(notification(program, title, body))
}

/// `program --app-name tron -- title body`, or a Notification Center banner when
/// `program` is `osascript`. The text is passed as arguments, never as script source.
pub fn notification(program: &str, title: &str, body: &str) -> Command {
    let mut command = Command::new(program);
    if program == "osascript" {
        command.args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            title,
            body,
        ]);
    } else {
        command.args(["--app-name", "tron", "--", title, body]);
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_osascript_outside_app_bundle() {
        assert!(!in_app_bundle());
        let cmd = notify("osascript", "Title", "Body", Some(7)).expect("bare binary uses fallback");
        assert_eq!(cmd.get_program(), "osascript");
        let custom = notify("terminal-notifier", "Title", "Body", None).expect("custom command preserved");
        assert_eq!(custom.get_program(), "terminal-notifier");
    }
}
