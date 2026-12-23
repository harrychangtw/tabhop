//! The switcher panel: built once, filled and shown on demand. A non-activating panel, so
//! showing it never takes the focus from the window you are in.

use crate::mru;
use crate::windows::Window;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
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
/// Row height and thumbnail box with thumbnails on (010 spike).
const THUMB_ROW_H: f64 = 124.0;
const THUMB_W: f64 = 200.0;
const THUMB_H: f64 = 112.0;
const PAD: f64 = 8.0;
const ICON: f64 = 32.0;
/// Rows built up front; also the most ever shown at once.
const MAX_ROWS: usize = 24;
/// Above the menu bar and the Dock, like the system switcher.
const LEVEL: isize = 101;

struct Row {
    bg: Retained<NSBox>,
    icon: Retained<NSImageView>,
    label: Retained<NSTextField>,
    thumb: Option<Retained<NSImageView>>,
}

pub struct Panel {
    mtm: MainThreadMarker,
    panel: Retained<NSPanel>,
    root: Retained<NSVisualEffectView>,
    rows: Vec<Row>,
    icons: HashMap<i32, Retained<NSImage>>,
    /// Row height: taller when thumbnails are on.
    row_h: f64,
    /// Thumbnails of the current opening, by window; empty when thumbnails are off.
    thumbs: HashMap<u32, Retained<NSImage>>,
    /// The window shown in each visible row.
    row_wids: Vec<u32>,
    /// Index of the first item shown, when there are more than fit.
    first: usize,
    shown: usize,
    pub visible: bool,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

impl Panel {
    /// The panel, with room for a thumbnail in each row when `thumbs`.
    pub fn new(mtm: MainThreadMarker, thumbs: bool) -> Panel {
        let row_h = if thumbs { THUMB_ROW_H } else { ROW_H };
        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            rect(0.0, 0.0, WIDTH, row_h),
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

        let root = NSVisualEffectView::initWithFrame(mtm.alloc(), rect(0.0, 0.0, WIDTH, row_h));
        root.setMaterial(NSVisualEffectMaterial::HUDWindow);
        root.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        root.setState(NSVisualEffectState::Active);
        root.setWantsLayer(true);
        if let Some(layer) = root.layer() {
            layer.setCornerRadius(12.0);
            layer.setMasksToBounds(true);
        }
        panel.setContentView(Some(&root));

        let rows = (0..MAX_ROWS)
            .map(|_| Row::new(mtm, &root, row_h, thumbs))
            .collect();
        Panel {
            mtm,
            panel,
            root,
            rows,
            icons: HashMap::new(),
            row_h,
            thumbs: HashMap::new(),
            row_wids: Vec::new(),
            first: 0,
            shown: 0,
            visible: false,
        }
    }

    /// Fills the panel with `items`, `sel` highlighted, and shows it on the active screen.
    pub fn show(&mut self, items: &[Window], names: &HashMap<i32, String>, sel: usize) {
        let Some(screen) = screen_under_mouse(self.mtm) else {
            return;
        };
        let area = screen.visibleFrame();
        let fit = (((area.size.height * 0.8) - 2.0 * PAD) / self.row_h)
            .floor()
            .max(1.0) as usize;
        let cap = fit.min(MAX_ROWS);
        self.shown = items.len().min(cap);
        self.first = mru::first_visible(sel, items.len(), cap, 0);
        let h = self.shown as f64 * self.row_h + 2.0 * PAD;
        let x = area.origin.x + (area.size.width - WIDTH) / 2.0;
        let y = area.origin.y + (area.size.height - h) / 2.0;
        self.panel.setFrame_display(rect(x, y, WIDTH, h), false);
        self.root.setFrame(rect(0.0, 0.0, WIDTH, h));
        self.fill(items, names, sel);
        self.panel.orderFrontRegardless();
        self.panel.display();
        self.visible = true;
    }

    /// Moves the highlight, scrolling if the selection left the visible rows.
    pub fn select(&mut self, items: &[Window], names: &HashMap<i32, String>, sel: usize) {
        if !self.visible {
            return;
        }
        let cap = self.shown;
        self.first = mru::first_visible(sel, items.len(), cap, self.first);
        self.fill(items, names, sel);
    }

    /// Draws the panel once, invisibly, so the first real show does not pay for loading
    /// fonts, icons and the window's backing store.
    pub fn warm(&mut self, items: &[Window], names: &HashMap<i32, String>) {
        self.panel.setAlphaValue(0.0);
        self.show(items, names, 0);
        self.hide();
        self.panel.setAlphaValue(1.0);
    }

    pub fn hide(&mut self) {
        if self.visible {
            self.panel.orderOut(None);
            self.visible = false;
        }
    }

    /// Shows `image` as the thumbnail of `wid` from now on, drawing it at once if its row is
    /// on screen. True if it was drawn.
    pub fn set_thumb(&mut self, wid: u32, image: Retained<NSImage>) -> bool {
        let row = self.row_wids.iter().position(|w| *w == wid);
        if let Some(view) = row.and_then(|i| self.rows[i].thumb.as_ref())
            && self.visible
        {
            view.setImage(Some(&image));
            self.panel.display();
            self.thumbs.insert(wid, image);
            return true;
        }
        self.thumbs.insert(wid, image);
        false
    }

    /// Drops the thumbnails of the last opening.
    pub fn clear_thumbs(&mut self) {
        self.thumbs.clear();
    }

    /// Forgets the cached icon of an app that quit.
    pub fn forget_app(&mut self, pid: i32) {
        self.icons.remove(&pid);
    }

    fn fill(&mut self, items: &[Window], names: &HashMap<i32, String>, sel: usize) {
        self.row_wids.clear();
        let h = self.shown as f64 * self.row_h + 2.0 * PAD;
        for i in 0..self.rows.len() {
            let row = &self.rows[i];
            let Some(w) = items.get(self.first + i).filter(|_| i < self.shown) else {
                row.bg.setHidden(true);
                continue;
            };
            let icon = self
                .icons
                .entry(w.pid)
                .or_insert_with(|| app_icon(w.pid))
                .clone();
            let title = if w.title.is_empty() {
                names.get(&w.pid).map(String::as_str).unwrap_or("")
            } else {
                &w.title
            };
            // Rows run top to bottom; AppKit's y axis runs up.
            let y = h - PAD - (i as f64 + 1.0) * self.row_h;
            row.place(y, &icon, title, self.first + i == sel);
            if let Some(view) = &row.thumb {
                view.setImage(self.thumbs.get(&w.wid).map(|t| &**t));
            }
            self.row_wids.push(w.wid);
        }
    }
}

impl Row {
    fn new(mtm: MainThreadMarker, root: &NSView, row_h: f64, thumbs: bool) -> Row {
        let bg = NSBox::initWithFrame(mtm.alloc(), rect(PAD, 0.0, WIDTH - 2.0 * PAD, row_h));
        bg.setBoxType(NSBoxType::Custom);
        bg.setBorderWidth(0.0);
        bg.setCornerRadius(7.0);
        bg.setFillColor(&NSColor::selectedContentBackgroundColor());
        bg.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
        bg.setContentViewMargins(NSSize::new(0.0, 0.0));
        let x = if thumbs { 8.0 + THUMB_W + 10.0 } else { 8.0 };
        let thumb = thumbs.then(|| {
            let v = NSImageView::initWithFrame(
                mtm.alloc(),
                rect(8.0, (row_h - THUMB_H) / 2.0, THUMB_W, THUMB_H),
            );
            v.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            v
        });
        let icon =
            NSImageView::initWithFrame(mtm.alloc(), rect(x, (row_h - ICON) / 2.0, ICON, ICON));
        let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        label.setFrame(rect(
            x + ICON + 10.0,
            (row_h - 20.0) / 2.0,
            WIDTH - 2.0 * PAD - x - ICON - 18.0,
            20.0,
        ));
        label.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        if let Some(content) = bg.contentView() {
            if let Some(t) = &thumb {
                content.addSubview(t);
            }
            content.addSubview(&icon);
            content.addSubview(&label);
        }
        bg.setHidden(true);
        root.addSubview(&bg);
        Row {
            bg,
            icon,
            label,
            thumb,
        }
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
