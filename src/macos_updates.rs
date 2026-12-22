//! Native update UI and installation via the app's embedded, pinned Sparkle.

use std::cell::{Cell, RefCell};
use std::ptr;

use block2::{Block, RcBlock};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, Bool};
use objc2::{DefinedClass, MainThreadOnly, class, define_class, msg_send};
use objc2_foundation::{MainThreadMarker, NSDictionary, NSError, NSObject, NSString, ns_string};

#[derive(Default)]
struct UpdateState {
    ready: Cell<bool>,
    postponed_install: RefCell<Option<RcBlock<dyn Fn()>>>,
}

define_class!(
    // SAFETY: NSObject permits subclassing and these optional delegate
    // methods match the pinned Sparkle SPUUpdaterDelegate declarations.
    // Sparkle dispatches its updater and delegate on the main thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = UpdateState]
    struct CalendarUpdateDelegate;

    impl CalendarUpdateDelegate {
        #[unsafe(method(updater:mayPerformUpdateCheck:error:))]
        fn may_perform_update_check(
            &self,
            _updater: &NSObject,
            _check: isize,
            error: *mut *mut NSError,
        ) -> Bool {
            let ready = self.ivars().ready.get();
            if !ready && !error.is_null() {
                let info = NSDictionary::from_slices(
                    &[ns_string!("NSLocalizedDescription")],
                    &[ns_string!("Дождитесь завершения текущей операции и повторите проверку.")],
                );
                // SAFETY: Sparkle provides the optional writable,
                // autoreleasing NSError** parameter documented in its API.
                unsafe {
                    *error = msg_send![
                        class!(NSError),
                        errorWithDomain: ns_string!("g-calendar.updates"),
                        code: 1_isize,
                        userInfo: &*info
                    ];
                }
            }
            Bool::new(ready)
        }

        #[unsafe(method(updater:shouldPostponeRelaunchForUpdate:untilInvokingBlock:))]
        fn should_postpone_relaunch(
            &self,
            _updater: &NSObject,
            _item: &NSObject,
            install: &Block<dyn Fn()>,
        ) -> Bool {
            if self.ivars().ready.get() {
                return Bool::NO;
            }
            self.ivars().postponed_install.replace(Some(install.copy()));
            Bool::YES
        }
    }
);

/// Sparkle's standard controller and its weakly held delegate. The application
/// owns this object only in a normal launch, never in synthetic/probe modes.
pub struct NativeUpdater {
    controller: Retained<NSObject>,
    updater: Retained<NSObject>,
    delegate: Retained<CalendarUpdateDelegate>,
    started: Cell<bool>,
    configured_automatic: Cell<Option<bool>>,
    _framework: Retained<NSObject>,
}

impl NativeUpdater {
    /// Load the embedded framework only from the official application bundle.
    /// No arbitrary paths, alternate feed configuration or signature bypass.
    pub fn install() -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        // SAFETY: NSBundle's selectors use the declared Foundation object types.
        // The controller selectors below are from the pinned Sparkle headers.
        unsafe {
            let bundle: Retained<NSObject> = msg_send![class!(NSBundle), mainBundle];
            let identifier: Option<Retained<NSString>> = msg_send![&*bundle, bundleIdentifier];
            if !identifier?.isEqualToString(ns_string!("com.alexbeketov.gcalendar")) {
                return None;
            }
            let frameworks: Option<Retained<NSString>> = msg_send![&*bundle, privateFrameworksPath];
            let path: Retained<NSString> = msg_send![&*frameworks?, stringByAppendingPathComponent: ns_string!("Sparkle.framework")];
            let framework: Option<Retained<NSObject>> =
                msg_send![class!(NSBundle), bundleWithPath: &*path];
            let framework = framework?;
            let loaded: Bool = msg_send![&*framework, load];
            if !loaded.as_bool() {
                return None;
            }
            let class = AnyClass::get(c"SPUStandardUpdaterController")?;
            let target = CalendarUpdateDelegate::alloc(mtm).set_ivars(UpdateState::default());
            let delegate: Retained<CalendarUpdateDelegate> = msg_send![super(target), init];
            let allocated: Allocated<NSObject> = msg_send![class, alloc];
            let controller: Option<Retained<NSObject>> = msg_send![
                allocated,
                initWithStartingUpdater: Bool::NO,
                updaterDelegate: &*delegate,
                userDriverDelegate: None::<&NSObject>
            ];
            let controller = controller?;
            let updater: Retained<NSObject> = msg_send![&*controller, updater];
            Some(Self {
                controller,
                updater,
                delegate,
                started: Cell::new(false),
                configured_automatic: Cell::new(None),
                _framework: framework,
            })
        }
    }

    /// Safe only after onboarding and outside unsettled Google mutations.
    /// Refresh this state after UI actions, before returning to AppKit.
    pub fn sync(&self, automatic: bool, may_install: bool) {
        self.delegate.ivars().ready.set(may_install);
        if self.started.get() || may_install {
            // SAFETY: The object was obtained from the pinned controller's
            // typed updater property; these setters take Objective-C BOOL.
            unsafe {
                if !self.started.get() {
                    let _: () = msg_send![&*self.updater, setSendsSystemProfile: Bool::NO];
                }
                if self.configured_automatic.replace(Some(automatic)) != Some(automatic) {
                    let enabled = Bool::new(automatic);
                    let _: () =
                        msg_send![&*self.updater, setAutomaticallyChecksForUpdates: enabled];
                    let _: () =
                        msg_send![&*self.updater, setAutomaticallyDownloadsUpdates: enabled];
                }
                if !self.started.replace(true) {
                    let _: () = msg_send![&*self.controller, startUpdater];
                }
            }
        }
        if may_install {
            let install = self.delegate.ivars().postponed_install.borrow_mut().take();
            if let Some(install) = install {
                install.call(());
            }
        }
    }

    pub fn can_check(&self) -> bool {
        if !self.started.get() || !self.delegate.ivars().ready.get() {
            return false;
        }
        // SAFETY: canCheckForUpdates is a BOOL property of SPUUpdater.
        let ready: Bool = unsafe { msg_send![&*self.updater, canCheckForUpdates] };
        ready.as_bool()
    }

    /// Hand off to Sparkle's standard checked update/install flow.
    pub fn check_for_updates(&self) {
        if self.can_check() {
            // SAFETY: checkForUpdates: is an IBAction and accepts a nil sender.
            unsafe {
                let _: () = msg_send![&*self.controller, checkForUpdates: ptr::null::<NSObject>()];
            }
        }
    }
}
