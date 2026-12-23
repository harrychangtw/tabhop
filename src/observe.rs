//! Event sources that keep the window model current: Accessibility observers per app and
//! NSWorkspace notifications. Nothing here runs on a timer.

use crate::ffi::*;
use crate::windows::{self, App};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    NSWorkspaceApplicationKey, NSWorkspaceDidActivateApplicationNotification,
    NSWorkspaceDidHideApplicationNotification, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidUnhideApplicationNotification,
};
use objc2_foundation::{NSNotification, NSNotificationName, NSObjectProtocol, NSOperationQueue};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;

/// Something that changed the window model.
pub enum Event {
    Launched(App),
    Terminated(i32),
    Activated(i32),
    Hidden(i32, bool),
    SpaceChanged,
    WindowCreated(i32, Cf),
    WindowGone(u32),
    FocusChanged(i32),
    TitleChanged(u32),
    Minimized(u32, bool),
}

impl Event {
    /// A short name, for traces.
    pub fn name(&self) -> &'static str {
        match self {
            Event::Launched(_) => "launched",
            Event::Terminated(_) => "terminated",
            Event::Activated(_) => "activated",
            Event::Hidden(..) => "hidden",
            Event::SpaceChanged => "space",
            Event::WindowCreated(..) => "window-created",
            Event::WindowGone(_) => "window-gone",
            Event::FocusChanged(_) => "focus",
            Event::TitleChanged(_) => "title",
            Event::Minimized(..) => "minimized",
        }
    }
}

static SINK: OnceLock<fn(Event)> = OnceLock::new();

fn send(e: Event) {
    if let Some(sink) = SINK.get() {
        sink(e);
    }
}

const APP_NOTES: [&str; 2] = ["AXWindowCreated", "AXFocusedWindowChanged"];
const WINDOW_NOTES: [&str; 4] = [
    "AXUIElementDestroyed",
    "AXTitleChanged",
    "AXWindowMiniaturized",
    "AXWindowDeminiaturized",
];

/// An AX observer on one app, delivering on the main run loop until dropped.
pub struct AppObserver {
    obs: Cf,
    source: Cf,
}

impl AppObserver {
    /// Observes window creation and focus in app `pid`. `None` while the app is not ready
    /// for Accessibility (just launched) or refuses it.
    pub fn new(pid: i32) -> Option<AppObserver> {
        let mut raw: AXObserverRef = std::ptr::null_mut();
        if unsafe { AXObserverCreate(pid, on_ax, &mut raw) } != kAXErrorSuccess {
            return None;
        }
        let obs = Cf::new(raw)?;
        let app = crate::ax::app_element(pid);
        let info = pid as usize as *mut c_void;
        // Both are needed; a half-ready app is tried again later rather than kept half
        // observed.
        let all = APP_NOTES.iter().all(|n| {
            let err = unsafe { AXObserverAddNotification(obs.0 as _, app.0, cfstr(n).0, info) };
            err == kAXErrorSuccess
        });
        if !all {
            return None;
        }
        let source = Cf::retain(unsafe { AXObserverGetRunLoopSource(obs.0 as _) });
        unsafe { CFRunLoopAddSource(CFRunLoopGetMain(), source.0, kCFRunLoopDefaultMode) };
        Some(AppObserver { obs, source })
    }

    /// Also observes one window's title, minimising and closing. False unless all took.
    pub fn watch(&self, wid: u32, el: &Cf) -> bool {
        let info = wid as usize as *mut c_void;
        WINDOW_NOTES.iter().all(|n| {
            let err = unsafe { AXObserverAddNotification(self.obs.0 as _, el.0, cfstr(n).0, info) };
            err == kAXErrorSuccess || err == kAXErrorNotificationAlreadyRegistered
        })
    }
}

impl Drop for AppObserver {
    fn drop(&mut self) {
        unsafe { CFRunLoopRemoveSource(CFRunLoopGetMain(), self.source.0, kCFRunLoopDefaultMode) };
    }
}

extern "C" fn on_ax(_obs: AXObserverRef, el: CFTypeRef, name: CFTypeRef, info: *mut c_void) {
    let Some(name) = string_of(name) else { return };
    let n = info as usize;
    let e = match name.as_str() {
        "AXWindowCreated" => Event::WindowCreated(n as i32, Cf::retain(el)),
        "AXFocusedWindowChanged" => Event::FocusChanged(n as i32),
        "AXUIElementDestroyed" => Event::WindowGone(n as u32),
        "AXTitleChanged" => Event::TitleChanged(n as u32),
        "AXWindowMiniaturized" => Event::Minimized(n as u32, true),
        "AXWindowDeminiaturized" => Event::Minimized(n as u32, false),
        _ => return,
    };
    send(e);
}

/// Keeps the workspace observers alive.
pub struct Workspace {
    _tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

fn app_of(note: &NSNotification) -> Option<Retained<NSRunningApplication>> {
    let info = note.userInfo()?;
    let app = info.objectForKey(unsafe { NSWorkspaceApplicationKey })?;
    app.downcast::<NSRunningApplication>().ok()
}

/// Starts delivering events to `sink` on the main thread. Call once, on the main thread.
pub fn start(sink: fn(Event)) -> Workspace {
    let _ = SINK.set(sink);
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let queue = NSOperationQueue::mainQueue();
    let mut tokens = Vec::new();
    let mut on = |name: &NSNotificationName, f: fn(&NSNotification) -> Option<Event>| {
        let block = RcBlock::new(move |note: NonNull<NSNotification>| {
            if let Some(e) = f(unsafe { note.as_ref() }) {
                send(e);
            }
        });
        tokens.push(unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                Some(&queue),
                &block,
            )
        });
    };
    unsafe {
        on(NSWorkspaceDidLaunchApplicationNotification, |n| {
            let app = app_of(n)?;
            windows::listed_app(&app).map(Event::Launched)
        });
        on(NSWorkspaceDidTerminateApplicationNotification, |n| {
            Some(Event::Terminated(app_of(n)?.processIdentifier()))
        });
        on(NSWorkspaceDidActivateApplicationNotification, |n| {
            Some(Event::Activated(app_of(n)?.processIdentifier()))
        });
        on(NSWorkspaceDidHideApplicationNotification, |n| {
            Some(Event::Hidden(app_of(n)?.processIdentifier(), true))
        });
        on(NSWorkspaceDidUnhideApplicationNotification, |n| {
            Some(Event::Hidden(app_of(n)?.processIdentifier(), false))
        });
        on(NSWorkspaceActiveSpaceDidChangeNotification, |_| {
            Some(Event::SpaceChanged)
        });
    }
    Workspace { _tokens: tokens }
}
