//! The menu-bar item: "Start at login", "Hide from menu bar" and Quit. Once hidden, opening
//! Tabhop again while it runs brings the item back.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationDelegate, NSControlStateValue, NSControlStateValueMixed,
    NSControlStateValueOff, NSControlStateValueOn, NSImage, NSMenu, NSMenuDelegate, NSMenuItem,
    NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString, NSUserDefaults};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

/// Where "Hide from menu bar" is remembered between launches.
const HIDDEN_KEY: &str = "HideMenuBarItem";

/// The menu-bar item and its menu. Kept for as long as Tabhop runs.
pub struct Menu {
    /// The menu and the app hold their delegate weakly.
    _delegate: Retained<Delegate>,
}

struct Ivars {
    item: Retained<NSStatusItem>,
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

    unsafe impl NSApplicationDelegate for Delegate {
        /// Opening Tabhop while it runs brings a hidden item back.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            self.set_hidden(false);
            false
        }
    }

    impl Delegate {
        #[unsafe(method(toggleLogin:))]
        fn toggle_login(&self, _sender: &NSMenuItem) {
            toggle_login();
        }

        #[unsafe(method(hideItem:))]
        fn hide_item(&self, _sender: &NSMenuItem) {
            self.set_hidden(true);
        }
    }
);

impl Delegate {
    fn set_hidden(&self, hidden: bool) {
        self.ivars().item.setVisible(!hidden);
        NSUserDefaults::standardUserDefaults()
            .setBool_forKey(hidden, &NSString::from_str(HIDDEN_KEY));
    }
}

impl Menu {
    /// Builds the item, hidden if the user hid it last time, and makes its delegate the app's,
    /// so that opening Tabhop again shows it.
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
        let hide = menu_item(mtm, "Hide from menu bar", sel!(hideItem:), "");
        let quit = menu_item(mtm, "Quit Tabhop", sel!(terminate:), "q");
        let delegate = Delegate::alloc(mtm).set_ivars(Ivars {
            item: item.clone(),
            login: login.clone(),
        });
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        unsafe {
            login.setTarget(Some(&delegate));
            hide.setTarget(Some(&delegate));
        }
        let menu = NSMenu::new(mtm);
        menu.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        menu.addItem(&login);
        menu.addItem(&hide);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&quit);
        item.setMenu(Some(&menu));
        let hidden =
            NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str(HIDDEN_KEY));
        item.setVisible(!hidden);
        NSApplication::sharedApplication(mtm)
            .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        Menu {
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

/// Registers this app as a login item, or takes it off the list. Opens the list in System
/// Settings when only the user can change it there: the item is switched off, or macOS refused.
fn toggle_login() {
    let app = unsafe { SMAppService::mainAppService() };
    let done = match login_status() {
        SMAppServiceStatus::Enabled => unsafe { app.unregisterAndReturnError() },
        SMAppServiceStatus::RequiresApproval => {
            unsafe { SMAppService::openSystemSettingsLoginItems() };
            return;
        }
        _ => unsafe { app.registerAndReturnError() },
    };
    if let Err(e) = done {
        eprintln!("tabhop: Start at login: {}", e.localizedDescription());
        unsafe { SMAppService::openSystemSettingsLoginItems() };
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
