//! The switcher panel: built once, filled and shown on demand. A non-activating panel, so
//! showing it never takes the focus from the window you are in.

use crate::mru;
use crate::tabs::Tab;
use crate::windows::Window;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSBackingStoreType, NSBox, NSBoxType, NSColor, NSEvent, NSFont, NSImage, NSImageScaling,
    NSImageView, NSLineBreakMode, NSPanel, NSRunningApplication, NSScreen, NSTextField, NSView,
    NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState, NSVisualEffectView,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::collections::HashMap;

const WIDTH: f64 = 600.0;
const ROW_H: f64 = 44.0;
const PAD: f64 = 8.0;
const ICON: f64 = 32.0;
/// Rows built up front; also the most ever shown at once.
const MAX_ROWS: usize = 24;
/// Above the menu bar and the Dock, like the system switcher.
const LEVEL: isize = 101;

/// Something the panel lists: a window or a tab.
pub trait Entry {
    /// The app whose icon the row shows.
    fn pid(&self) -> i32;
    /// The row's text; `names` maps pids to app names.
    fn label<'a>(&'a self, names: &'a HashMap<i32, String>) -> &'a str;
    /// An icon of its own, in place of its app's.
    fn image(&self) -> Option<&NSImage> {
        None
    }
}

impl Entry for Window {
    fn pid(&self) -> i32 {
        self.pid
    }

    fn label<'a>(&'a self, names: &'a HashMap<i32, String>) -> &'a str {
        if self.title.is_empty() {
            names.get(&self.pid).map(String::as_str).unwrap_or("")
        } else {
            &self.title
        }
    }
}

/// A tab and its favicon, once read.
pub struct TabRow {
    pub tab: Tab,
    pub icon: Option<Retained<NSImage>>,
}

impl Entry for TabRow {
    fn pid(&self) -> i32 {
        self.tab.pid
    }

    fn label<'a>(&'a self, _: &'a HashMap<i32, String>) -> &'a str {
        &self.tab.title
    }

    fn image(&self) -> Option<&NSImage> {
        self.icon.as_deref()
    }
}

struct Row {
    bg: Retained<NSBox>,
    icon: Retained<NSImageView>,
    label: Retained<NSTextField>,
}

pub struct Panel {
    mtm: MainThreadMarker,
    panel: Retained<NSPanel>,
    root: Retained<NSVisualEffectView>,
    rows: Vec<Row>,
    /// A line of text under the rows, such as why a window's tabs cannot be shown.
    note: Retained<NSTextField>,
    icons: HashMap<i32, Retained<NSImage>>,
    /// Index of the first item shown, when there are more than fit.
    first: usize,
    shown: usize,
    pub visible: bool,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

impl Panel {
    pub fn new(mtm: MainThreadMarker) -> Panel {
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            rect(0.0, 0.0, WIDTH, ROW_H),
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        panel.setLevel(LEVEL);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Transient
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setHidesOnDeactivate(false);
        unsafe { panel.setReleasedWhenClosed(false) };

        let root = NSVisualEffectView::initWithFrame(mtm.alloc(), rect(0.0, 0.0, WIDTH, ROW_H));
        root.setMaterial(NSVisualEffectMaterial::HUDWindow);
        root.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        root.setState(NSVisualEffectState::Active);
        root.setWantsLayer(true);
        if let Some(layer) = root.layer() {
            layer.setCornerRadius(12.0);
            layer.setMasksToBounds(true);
        }
        panel.setContentView(Some(&root));

        let rows = (0..MAX_ROWS).map(|_| Row::new(mtm, &root)).collect();
        let note = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        note.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        note.setTextColor(Some(&NSColor::secondaryLabelColor()));
        note.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        note.setHidden(true);
        root.addSubview(&note);
        Panel {
            mtm,
            panel,
            root,
            rows,
            note,
            icons: HashMap::new(),
            first: 0,
            shown: 0,
            visible: false,
        }
    }

    /// Fills the panel with `items`, `sel` highlighted and `note` under them, and shows it
    /// on the active screen.
    pub fn show<E: Entry>(
        &mut self,
        items: &[E],
        names: &HashMap<i32, String>,
        sel: usize,
        note: Option<&str>,
    ) {
        let Some(screen) = screen_under_mouse(self.mtm) else {
            return;
        };
        let area = screen.visibleFrame();
        let lines = usize::from(note.is_some());
        let fit = (((area.size.height * 0.8) - 2.0 * PAD) / ROW_H)
            .floor()
            .max(1.0 + lines as f64) as usize
            - lines;
        let cap = fit.min(MAX_ROWS);
        self.shown = items.len().min(cap);
        self.first = mru::first_visible(sel, items.len(), cap, 0);
        let h = (self.shown + lines) as f64 * ROW_H + 2.0 * PAD;
        let x = area.origin.x + (area.size.width - WIDTH) / 2.0;
        let y = area.origin.y + (area.size.height - h) / 2.0;
        self.panel.setFrame_display(rect(x, y, WIDTH, h), false);
        self.root.setFrame(rect(0.0, 0.0, WIDTH, h));
        self.fill(items, names, sel, h);
        match note {
            Some(text) => {
                self.note.setStringValue(&NSString::from_str(text));
                self.note.setFrame(rect(
                    PAD + 8.0,
                    PAD + (ROW_H - 18.0) / 2.0,
                    WIDTH - 4.0 * PAD,
                    18.0,
                ));
                self.note.setHidden(false);
            }
            None => self.note.setHidden(true),
        }
        self.panel.orderFrontRegardless();
        self.panel.display();
        self.visible = true;
    }

    /// Fills the rows again, as after their icons changed.
    pub fn refresh<E: Entry>(&mut self, items: &[E], names: &HashMap<i32, String>, sel: usize) {
        self.select(items, names, sel);
    }

    /// Moves the highlight, scrolling if the selection left the visible rows.
    pub fn select<E: Entry>(&mut self, items: &[E], names: &HashMap<i32, String>, sel: usize) {
        if !self.visible {
            return;
        }
        let cap = self.shown;
        self.first = mru::first_visible(sel, items.len(), cap, self.first);
        let h = self.root.frame().size.height;
        self.fill(items, names, sel, h);
    }

    /// Draws the panel once, invisibly, so the first real show does not pay for loading
    /// fonts, icons and the window's backing store.
    pub fn warm(&mut self, items: &[Window], names: &HashMap<i32, String>) {
        self.panel.setAlphaValue(0.0);
        self.show(items, names, 0, None);
        self.hide();
        self.panel.setAlphaValue(1.0);
    }

    pub fn hide(&mut self) {
        if self.visible {
            self.panel.orderOut(None);
            self.visible = false;
        }
    }

    /// Forgets the cached icon of an app that quit.
    pub fn forget_app(&mut self, pid: i32) {
        self.icons.remove(&pid);
    }

    /// Places the rows from the top of a panel `h` high.
    fn fill<E: Entry>(&mut self, items: &[E], names: &HashMap<i32, String>, sel: usize, h: f64) {
        for i in 0..self.rows.len() {
            let row = &self.rows[i];
            let Some(item) = items.get(self.first + i).filter(|_| i < self.shown) else {
                row.bg.setHidden(true);
                continue;
            };
            let icon = match item.image() {
                Some(img) => img.retain(),
                None => self
                    .icons
                    .entry(item.pid())
                    .or_insert_with(|| app_icon(item.pid()))
                    .clone(),
            };
            // Rows run top to bottom; AppKit's y axis runs up.
            let y = h - PAD - (i as f64 + 1.0) * ROW_H;
            row.place(y, &icon, item.label(names), self.first + i == sel);
        }
    }
}

impl Row {
    fn new(mtm: MainThreadMarker, root: &NSView) -> Row {
        let bg = NSBox::initWithFrame(mtm.alloc(), rect(PAD, 0.0, WIDTH - 2.0 * PAD, ROW_H));
        bg.setBoxType(NSBoxType::Custom);
        bg.setBorderWidth(0.0);
        bg.setCornerRadius(7.0);
        bg.setFillColor(&NSColor::selectedContentBackgroundColor());
        bg.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        bg.setContentViewMargins(NSSize::new(0.0, 0.0));
        let icon =
            NSImageView::initWithFrame(mtm.alloc(), rect(8.0, (ROW_H - ICON) / 2.0, ICON, ICON));
        // Every icon fills the same box, whatever size its image says it is: favicons come
        // as 16 px ICOs, 256 px PNGs or SVGs of any size.
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        label.setFrame(rect(
            8.0 + ICON + 10.0,
            (ROW_H - 20.0) / 2.0,
            WIDTH - 2.0 * PAD - ICON - 26.0,
            20.0,
        ));
        label.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        if let Some(content) = bg.contentView() {
            content.addSubview(&icon);
            content.addSubview(&label);
        }
        bg.setHidden(true);
        root.addSubview(&bg);
        Row { bg, icon, label }
    }

    fn place(&self, y: f64, icon: &NSImage, title: &str, selected: bool) {
        self.bg.setFrameOrigin(NSPoint::new(PAD, y));
        self.bg.setTransparent(!selected);
        self.icon.setImage(Some(icon));
        self.label.setStringValue(&NSString::from_str(title));
        let color = if selected {
            NSColor::alternateSelectedControlTextColor()
        } else {
            NSColor::labelColor()
        };
        self.label.setTextColor(Some(&color));
        self.bg.setHidden(false);
    }
}

fn app_icon(pid: i32) -> Retained<NSImage> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|a| a.icon())
        .unwrap_or_default()
}

/// The screen the pointer is on, where the user is working; the menu-bar screen otherwise.
fn screen_under_mouse(mtm: MainThreadMarker) -> Option<Retained<NSScreen>> {
    let p = NSEvent::mouseLocation();
    NSScreen::screens(mtm)
        .iter()
        .find(|s| {
            let f = s.frame();
            p.x >= f.origin.x
                && p.x < f.origin.x + f.size.width
                && p.y >= f.origin.y
                && p.y < f.origin.y + f.size.height
        })
        .or_else(|| NSScreen::mainScreen(mtm))
}
