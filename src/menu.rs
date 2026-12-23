//! The menu-bar item: "Start at login" and Quit.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAlert, NSApplication, NSApplicationActivationOptions, NSControlStateValue,
    NSControlStateValueMixed, NSControlStateValueOff, NSControlStateValueOn, NSImage, NSMenu,
    NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSWorkspace,
};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol, NSString};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

/// The menu-bar item and its menu. Kept for as long as the item should show.
pub struct Menu {
    _item: Retained<NSStatusItem>,
    /// The menu holds its delegate weakly.
    _delegate: Retained<Delegate>,
}

struct Ivars {
    login: Retained<NSMenuItem>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Delegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSMenuDelegate for Delegate {
        /// Reads the state each time the menu opens: it can also change in System Settings.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            self.ivars().login.setState(mark(login_status()));
        }
    }

    impl Delegate {
        #[unsafe(method(toggleLogin:))]
        fn toggle_login(&self, _sender: &NSMenuItem) {
            if let Err(e) = toggle_login() {
                alert(self.mtm(), &e);
            }
        }
    }
);

impl Menu {
    pub fn new(mtm: MainThreadMarker) -> Menu {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            let name = NSString::from_str("Tabhop");
            match NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str("rectangle.stack"),
                Some(&name),
            ) {
                Some(img) => button.setImage(Some(&img)),
                None => button.setTitle(&name),
            }
        }
        let login = menu_item(mtm, "Start at login", sel!(toggleLogin:), "");
        let quit = menu_item(mtm, "Quit Tabhop", sel!(terminate:), "q");
        let delegate = Delegate::alloc(mtm).set_ivars(Ivars {
            login: login.clone(),
        });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        unsafe { login.setTarget(Some(&delegate)) };
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        menu.addItem(&login);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&quit);
        item.setMenu(Some(&menu));
        Menu {
            _item: item,
            _delegate: delegate,
        }
    }
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: objc2::runtime::Sel,
    key: &str,
) -> Retained<NSMenuItem> {
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    }
}

fn login_status() -> SMAppServiceStatus {
    unsafe { SMAppService::mainAppService().status() }
}

/// The menu mark for a login item's status: ticked when macOS will start it, a dash when it is
/// registered but switched off in System Settings.
fn mark(status: SMAppServiceStatus) -> NSControlStateValue {
    match status {
        SMAppServiceStatus::Enabled => NSControlStateValueOn,
        SMAppServiceStatus::RequiresApproval => NSControlStateValueMixed,
        _ => NSControlStateValueOff,
    }
}

/// Registers this app as a login item, or takes it off the list. One that is switched off in
/// System Settings can only be switched on there, so that opens instead.
fn toggle_login() -> Result<(), Retained<NSError>> {
    let app = unsafe { SMAppService::mainAppService() };
    match login_status() {
        SMAppServiceStatus::Enabled => unsafe { app.unregisterAndReturnError() },
        SMAppServiceStatus::RequiresApproval => {
            unsafe { SMAppService::openSystemSettingsLoginItems() };
            Ok(())
        }
        _ => unsafe { app.registerAndReturnError() },
    }
}

/// Says why the login item could not be changed, and waits for OK.
fn alert(mtm: MainThreadMarker, e: &NSError) {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("Start at login could not be changed"));
    alert.setInformativeText(&e.localizedDescription());
    // A menu-bar app is never the active one, and its alert would open behind other windows. The
    // app in use gets the focus back after it.
    let front = NSWorkspace::sharedWorkspace().frontmostApplication();
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    alert.runModal();
    if let Some(app) = front {
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_shows_what_macos_will_do() {
        assert_eq!(mark(SMAppServiceStatus::Enabled), NSControlStateValueOn);
        assert_eq!(
            mark(SMAppServiceStatus::RequiresApproval),
            NSControlStateValueMixed
        );
        assert_eq!(
            mark(SMAppServiceStatus::NotRegistered),
            NSControlStateValueOff
        );
        assert_eq!(mark(SMAppServiceStatus::NotFound), NSControlStateValueOff);
    }
}
