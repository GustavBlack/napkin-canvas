//! Folders macOS hands to the app: dropped on its Dock icon, or `Open With` in Finder.
//!
//! They arrive through the application delegate, which `winit` leaves for the app to provide.
//! The delegate only notes the paths and wakes the event loop; the [`crate::shell`] opens them
//! when it is ready, because the first can come before there is a window.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSApplication, NSApplicationDelegate};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSURL};
use winit::event_loop::EventLoopProxy;

static PATHS: Mutex<VecDeque<PathBuf>> = Mutex::new(VecDeque::new());

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and the class has no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NapkinAppDelegate"]
    #[ivars = EventLoopProxy]
    pub(crate) struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(application:openURLs:))]
        fn open_urls(&self, _app: &NSApplication, urls: &NSArray<NSURL>) {
            let paths = urls
                .iter()
                .filter(|url| url.isFileURL())
                .filter_map(|url| url.path())
                .map(|path| PathBuf::from(path.to_string()));
            PATHS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(paths);
            self.ivars().wake_up();
        }
    }
);

/// Starts listening. Call after the event loop is made and before it runs, on the main thread,
/// and keep the result: the application does not.
pub(crate) fn listen(proxy: EventLoopProxy) -> Option<Retained<AppDelegate>> {
    let mtm = MainThreadMarker::new()?;
    let this = AppDelegate::alloc(mtm).set_ivars(proxy);
    // SAFETY: `init` is `NSObject`'s, which takes no arguments and returns the object.
    let delegate: Retained<AppDelegate> = unsafe { msg_send![super(this), init] };
    let app = NSApplication::sharedApplication(mtm);
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    Some(delegate)
}

/// The path to open next. One window shows one board, so of several at once the last wins.
pub(crate) fn take_path() -> Option<PathBuf> {
    PATHS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drain(..)
        .next_back()
}
