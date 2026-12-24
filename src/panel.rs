//! The switcher panel: built once, filled and shown on demand. A non-activating panel, so
//! showing it never takes the focus from the window you are in. A list of rows; with
//! thumbnails on, a grid of tiles, thumbnail above icon and title.

use crate::mru;
use crate::tabs::Tab;
use crate::windows::Window;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSBackingStoreType, NSBezierPath, NSBox, NSBoxType, NSColor, NSEvent, NSFont, NSImage,
    NSImageScaling, NSImageView, NSLineBreakMode, NSPanel, NSRunningApplication, NSScreen,
    NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectState,
    NSVisualEffectView, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSEdgeInsets, NSPoint, NSRect, NSSize, NSString};
use std::collections::HashMap;

const WIDTH: f64 = 600.0;
const ROW_H: f64 = 44.0;
const PAD: f64 = 8.0;
const ICON: f64 = 32.0;
const FONT: f64 = 14.0;
/// The panel's corner radius.
const RADIUS: f64 = 12.0;
/// Narrowest panel with a note, so one tile's width does not cut its text.
const NOTE_W: f64 = 300.0;
/// The most of the screen's height the rows take.
const MAX_H: f64 = 0.8;
/// Tiles with thumbnails on: the box, and the thumbnail and icon inside it.
const TILE_W: f64 = 220.0;
const TILE_H: f64 = 182.0;
const THUMB_W: f64 = 200.0;
const THUMB_H: f64 = 125.0;
const TILE_ICON: f64 = 28.0;
/// In place of a thumbnail there is none of: a card of the thumbnail box's size, and the
/// icon on it, which looks 40 points wide inside its margin.
const CARD_ICON: f64 = 50.0;
const CARD_RADIUS: f64 = 6.0;
/// The room a thumbnail is drawn in, and the largest an icon is, in points.
pub const THUMB: (f64, f64) = (THUMB_W, THUMB_H);
pub const LARGEST_ICON: f64 = CARD_ICON;
/// A label's height; its text draws from the top, its middle `LABEL_MID` below it.
const LABEL_H: f64 = 20.0;
const LABEL_MID: f64 = 9.0;
/// Rows (or tiles) built up front; also the most ever shown at once.
const MAX_ROWS: usize = 24;
/// A row's size, and a tile's.
const ROW: (f64, f64) = (WIDTH - 2.0 * PAD, ROW_H);
const TILE: (f64, f64) = (TILE_W, TILE_H);
/// Above the menu bar and the Dock, like the system switcher.
const LEVEL: isize = 101;

/// Whose thumbnail an image is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThumbKey {
    /// A window, by its id.
    Window(u32),
    /// A tab, by the tab read it came from and its place in it.
    Tab(u64, usize),
}

/// Something the panel lists: a window or a tab.
pub trait Entry {
    /// The thumbnails its tile may show, best first.
    fn thumbs(&self) -> [Option<ThumbKey>; 2];
    /// Known to have no thumbnail of its own, so its tile shows its icon on a card.
    fn bare(&self) -> bool {
        false
    }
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
    fn thumbs(&self) -> [Option<ThumbKey>; 2] {
        [Some(ThumbKey::Window(self.wid)), None]
    }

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

/// A tab, and its favicon once read.
pub struct TabRow {
    pub tab: Tab,
    /// The window it is in.
    pub wid: u32,
    /// The key of the image Zen saved of its page.
    pub key: ThumbKey,
    pub icon: Option<Retained<NSImage>>,
    /// Zen saved no image of its page, or none that can be read.
    pub bare: bool,
}

impl Entry for TabRow {
    /// The shown tab is what its window looks like now; Zen's image may be old.
    fn thumbs(&self) -> [Option<ThumbKey>; 2] {
        let window = self.tab.shown.then_some(ThumbKey::Window(self.wid));
        [window, Some(self.key)]
    }

    fn bare(&self) -> bool {
        self.bare
    }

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
    thumb: Option<Thumb>,
}

/// The upper part of a tile: a thumbnail, or a card with a large icon.
struct Thumb {
    view: Retained<NSImageView>,
    card: Retained<NSBox>,
    icon: Retained<NSImageView>,
}

/// How the shown items are laid out: `cols` columns of `tile`-sized cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub cols: usize,
    pub rows: usize,
    /// Most items shown at once.
    pub cap: usize,
    /// Items shown now.
    pub shown: usize,
}

impl Grid {
    /// The grid for `n` items of `tile` (w, h) in `area` (w, h), using at most 90% of its
    /// width and 80% of its height and at most `MAX_ROWS` cells; one column unless `wrap`.
    /// Rows are as even as they can be (11 in rows of 8 are 6 and 5). At least one cell.
    pub fn fit(n: usize, tile: (f64, f64), area: (f64, f64), wrap: bool) -> Grid {
        let cells = |room: f64, side: f64| ((room - 2.0 * PAD) / side).floor().max(1.0) as usize;
        let max_cols = if wrap { cells(area.0 * 0.9, tile.0) } else { 1 }.min(MAX_ROWS);
        let cap = (max_cols * cells(area.1 * MAX_H, tile.1)).min(MAX_ROWS);
        let shown = n.min(cap);
        let rows = shown.div_ceil(max_cols).max(1);
        let cols = shown.div_ceil(rows).max(1);
        Grid {
            cols,
            rows,
            cap,
            shown,
        }
    }

    /// The panel's size in points.
    pub fn size(&self, tile: (f64, f64)) -> (f64, f64) {
        (
            self.cols as f64 * tile.0 + 2.0 * PAD,
            self.rows as f64 * tile.1 + 2.0 * PAD,
        )
    }

    /// The origin of cell `i`, counted left to right and top to bottom, in AppKit
    /// coordinates (y runs up) for a panel `h` high. A short last row is centred.
    pub fn origin(&self, i: usize, tile: (f64, f64), h: f64) -> (f64, f64) {
        let (col, row) = (i % self.cols, i / self.cols);
        let in_row = (self.shown - row * self.cols).min(self.cols);
        let indent = (self.cols - in_row) as f64 * tile.0 / 2.0;
        (
            PAD + indent + col as f64 * tile.0,
            h - PAD - (row as f64 + 1.0) * tile.1,
        )
    }
}

pub struct Panel {
    mtm: MainThreadMarker,
    panel: Retained<NSPanel>,
    root: Retained<NSVisualEffectView>,
    rows: Vec<Row>,
    /// A line of text under the rows, such as why a window's tabs cannot be shown.
    note: Retained<NSTextField>,
    icons: HashMap<i32, Retained<NSImage>>,
    /// The cells are tiles, not rows: thumbnails are on.
    tiles: bool,
    /// Cell size: a row, or a tile.
    tile: (f64, f64),
    grid: Grid,
    /// The panel's size, a note included.
    size: (f64, f64),
    /// Thumbnails of the current opening; empty when thumbnails are off.
    thumbs: HashMap<ThumbKey, Retained<NSImage>>,
    /// The thumbnails each visible cell may show.
    row_thumbs: Vec<[Option<ThumbKey>; 2]>,
    /// Index of the first item shown, when there are more than fit.
    first: usize,
    shown: usize,
    pub visible: bool,
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

impl Panel {
    /// The panel; a grid of tiles with room for a thumbnail when `tiles`.
    pub fn new(mtm: MainThreadMarker, tiles: bool) -> Panel {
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
        root.setMaskImage(Some(&rounded_mask(RADIUS)));
        panel.setContentView(Some(&root));

        let rows = (0..MAX_ROWS).map(|_| Row::new(mtm, &root, tiles)).collect();
        let note = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        note.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        note.setTextColor(Some(&NSColor::secondaryLabelColor()));
        note.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        note.setHidden(true);
        root.addSubview(&note);
        let tile = if tiles { TILE } else { ROW };
        Panel {
            mtm,
            panel,
            root,
            rows,
            note,
            icons: HashMap::new(),
            tiles,
            tile,
            grid: Grid::fit(0, ROW, (WIDTH, ROW_H), false),
            size: (WIDTH, ROW_H),
            thumbs: HashMap::new(),
            row_thumbs: Vec::new(),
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
        let Some(area) = self.lay_out(items.len()) else {
            return;
        };
        self.shown = items.len().min(self.grid.cap);
        self.first = mru::first_visible_in_rows(sel, items.len(), self.grid.cap, 0, self.grid.cols);
        let (mut w, mut h) = self.grid.size(self.tile);
        if note.is_some() {
            // Below the grid, in the height it leaves free: the grid keeps its shape, so Up
            // and Down move as they do without the note.
            w = w.max(NOTE_W);
            h += ROW_H;
        }
        self.size = (w, h);
        // Whole points, so text and icons stay sharp on a 1x display.
        let x = (area.origin.x + (area.size.width - w) / 2.0).round();
        let y = (area.origin.y + (area.size.height - h) / 2.0).round();
        self.panel.setFrame_display(rect(x, y, w, h), false);
        self.root.setFrame(rect(0.0, 0.0, w, h));
        self.fill(items, names, sel);
        if let Some(text) = note {
            self.note.setStringValue(&NSString::from_str(text));
            self.note.setFrame(rect(
                PAD + icon_x(self.tiles),
                PAD + (ROW_H - 18.0) / 2.0,
                w - 4.0 * PAD,
                18.0,
            ));
        }
        self.note.setHidden(note.is_none());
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
        self.first =
            mru::first_visible_in_rows(sel, items.len(), self.grid.cap, self.first, self.grid.cols);
        self.fill(items, names, sel);
    }

    /// Draws the panel once, invisibly, so the first real show does not pay for loading
    /// fonts, icons and the window's backing store.
    pub fn warm(&mut self, items: &[Window], names: &HashMap<i32, String>) {
        self.panel.setAlphaValue(0.0);
        self.show(items, names, 0, None);
        self.hide();
        self.panel.setAlphaValue(1.0);
    }

    /// Draws as usual but is never seen and lets clicks through, for `tabhop bench`.
    pub fn set_invisible(&self) {
        self.panel.setAlphaValue(0.0);
        self.panel.setIgnoresMouseEvents(true);
    }

    pub fn hide(&mut self) {
        if self.visible {
            self.panel.orderOut(None);
            self.visible = false;
        }
    }

    /// Whether the cells are tiles, with room for a thumbnail.
    pub fn tiles(&self) -> bool {
        self.tiles
    }

    /// Keeps `image` as a thumbnail for the rest of this opening. A cell on screen that may
    /// show it is redrawn at the end of this run-loop pass, with any others that arrived in
    /// it: a full redraw per thumbnail kept later ones waiting.
    pub fn set_thumb(&mut self, key: ThumbKey, image: Retained<NSImage>) {
        self.thumbs.insert(key, image);
        if !self.visible {
            return;
        }
        for (row, keys) in self.rows.iter().zip(&self.row_thumbs) {
            if keys.contains(&Some(key))
                && let Some(thumb) = &row.thumb
            {
                thumb.show(best(&self.thumbs, keys));
            }
        }
    }

    /// Drops the thumbnails of the last opening.
    pub fn clear_thumbs(&mut self) {
        self.thumbs.clear();
        for thumb in self.rows.iter().filter_map(|r| r.thumb.as_ref()) {
            thumb.show(None);
            thumb.icon.setImage(None);
        }
        self.row_thumbs.clear();
    }

    /// Drops the thumbnails of a tab list left for the windows.
    pub fn clear_tab_thumbs(&mut self) {
        self.thumbs
            .retain(|key, _| matches!(key, ThumbKey::Window(_)));
    }

    /// Lays the grid out for `n` windows. Called at the press, so Up and Down before the
    /// panel shows move by the columns it will have.
    pub fn fit(&mut self, n: usize) {
        self.lay_out(n);
    }

    /// Lays out `n` cells. Returns the visible area of the screen under the mouse.
    fn lay_out(&mut self, n: usize) -> Option<NSRect> {
        let area = screen_under_mouse(self.mtm)?.visibleFrame();
        let room = (area.size.width, area.size.height);
        self.grid = Grid::fit(n, self.tile, room, self.tiles);
        Some(area)
    }

    /// Columns of the grid laid out last; 1 for the list.
    pub fn columns(&self) -> usize {
        self.grid.cols
    }

    /// Forgets the cached icon of an app that quit.
    pub fn forget_app(&mut self, pid: i32) {
        self.icons.remove(&pid);
    }

    fn fill<E: Entry>(&mut self, items: &[E], names: &HashMap<i32, String>, sel: usize) {
        self.row_thumbs.clear();
        let (w, h) = self.size;
        // A note can make the panel wider than its grid.
        let indent = (w - self.grid.size(self.tile).0) / 2.0;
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
            let (x, y) = self.grid.origin(i, self.tile, h);
            let selected = self.first + i == sel;
            row.place(x + indent, y, &icon, item.label(names), selected);
            let keys = item.thumbs();
            if let Some(thumb) = &row.thumb {
                thumb.set_card(item.bare().then_some(&*icon));
                thumb.show(best(&self.thumbs, &keys));
            }
            self.row_thumbs.push(keys);
        }
    }
}

/// The best of the thumbnails `keys` that has arrived.
fn best<'a>(
    thumbs: &'a HashMap<ThumbKey, Retained<NSImage>>,
    keys: &[Option<ThumbKey>; 2],
) -> Option<&'a NSImage> {
    keys.iter()
        .flatten()
        .find_map(|k| thumbs.get(k))
        .map(|t| &**t)
}

impl Thumb {
    /// Laid out for the top of a tile.
    fn new(mtm: MainThreadMarker) -> Thumb {
        let m = (TILE_W - THUMB_W) / 2.0;
        let frame = rect(m, TILE_H - m - THUMB_H, THUMB_W, THUMB_H);
        let view = NSImageView::initWithFrame(mtm.alloc(), frame);
        view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        let card = plain_box(mtm, frame, CARD_RADIUS);
        card.setFillColor(&NSColor::quinaryLabelColor());
        card.setHidden(true);
        let icon = NSImageView::initWithFrame(
            mtm.alloc(),
            rect(
                (THUMB_W - CARD_ICON) / 2.0,
                ((THUMB_H - CARD_ICON) / 2.0).floor(),
                CARD_ICON,
                CARD_ICON,
            ),
        );
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        if let Some(content) = card.contentView() {
            content.addSubview(&icon);
        }
        Thumb { view, card, icon }
    }

    /// Shows `image`, or the card if there is none and the card has an icon.
    fn show(&self, image: Option<&NSImage>) {
        self.view.setImage(image);
        self.card
            .setHidden(image.is_some() || self.icon.image().is_none());
    }

    /// Puts `icon` on the card, or none for a tile that has no card.
    fn set_card(&self, icon: Option<&NSImage>) {
        self.icon.setImage(icon);
    }
}

/// A box without a border or title, filled when not transparent.
fn plain_box(mtm: MainThreadMarker, frame: NSRect, radius: f64) -> Retained<NSBox> {
    let b = NSBox::initWithFrame(mtm.alloc(), frame);
    b.setBoxType(NSBoxType::Custom);
    b.setBorderWidth(0.0);
    b.setCornerRadius(radius);
    b.setTitlePosition(objc2_app_kit::NSTitlePosition::NoTitle);
    b.setContentViewMargins(NSSize::new(0.0, 0.0));
    b
}

impl Row {
    /// A cell: a tile with a thumbnail if `tiles`, else a row.
    fn new(mtm: MainThreadMarker, root: &NSView, tiles: bool) -> Row {
        let size = if tiles { TILE } else { ROW };
        let bg = plain_box(mtm, rect(PAD, 0.0, size.0, size.1), 7.0);
        bg.setFillColor(&NSColor::selectedContentBackgroundColor());
        let thumb = tiles.then(|| Thumb::new(mtm));
        let icon = NSImageView::initWithFrame(mtm.alloc(), rect(0.0, 0.0, ICON, ICON));
        // Every icon fills the same box, whatever size its image says it is: favicons come
        // as 16 px ICOs, 256 px PNGs or SVGs of any size.
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(FONT)));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        if let Some(content) = bg.contentView() {
            if let Some(t) = &thumb {
                content.addSubview(&t.card);
                content.addSubview(&t.view);
            }
            content.addSubview(&icon);
            content.addSubview(&label);
        }
        bg.setHidden(true);
        root.addSubview(&bg);
        let row = Row {
            bg,
            icon,
            label,
            thumb,
        };
        row.arrange(tiles);
        row
    }

    /// Lays the cell out as a tile, a thumbnail above a small icon and the title, or as a
    /// row, icon and title in a line.
    fn arrange(&self, tiled: bool) {
        let (tw, th) = if tiled { TILE } else { ROW };
        let (icon, label) = if tiled {
            let m = icon_x(true);
            let y = ((th - THUMB_H - m - TILE_ICON) / 2.0).floor();
            let label_y = label_y(y + TILE_ICON / 2.0);
            let label_w = tw - 2.0 * m - TILE_ICON - 8.0;
            (
                rect(m, y, TILE_ICON, TILE_ICON),
                rect(m + TILE_ICON + 8.0, label_y, label_w, LABEL_H),
            )
        } else {
            (
                rect(icon_x(false), (th - ICON) / 2.0, ICON, ICON),
                rect(
                    icon_x(false) + ICON + 10.0,
                    label_y(th / 2.0),
                    tw - ICON - 26.0,
                    LABEL_H,
                ),
            )
        };
        self.icon.setFrame(icon);
        self.label.setFrame(label);
    }

    fn place(&self, x: f64, y: f64, icon: &NSImage, title: &str, selected: bool) {
        self.bg.setFrameOrigin(NSPoint::new(x, y));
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

/// The x of the icon in a tile, level with the thumbnail's box, or in a row.
fn icon_x(tiled: bool) -> f64 {
    if tiled { (TILE_W - THUMB_W) / 2.0 } else { 8.0 }
}

/// The y of a label whose text is centred on `mid`, as an icon beside it is.
fn label_y(mid: f64) -> f64 {
    mid + LABEL_MID - LABEL_H
}

/// A mask with rounded corners that stretches to any size (an image's default). A layer's corner radius would clip
/// the panel's content but not the blur behind it, which then shows as square corners.
fn rounded_mask(radius: f64) -> Retained<NSImage> {
    let side = 2.0 * radius + 1.0;
    let draw = RcBlock::new(move |r: NSRect| {
        NSColor::blackColor().set();
        NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(r, radius, radius).fill();
        true.into()
    });
    let mask = NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(side, side), false, &draw);
    mask.setCapInsets(NSEdgeInsets {
        top: radius,
        left: radius,
        bottom: radius,
        right: radius,
    });
    mask
}

fn app_icon(pid: i32) -> Retained<NSImage> {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|a| a.icon())
        .unwrap_or_default()
}

/// The screen the pointer is on, where the user is working; the menu-bar screen otherwise.
pub fn screen_under_mouse(mtm: MainThreadMarker) -> Option<Retained<NSScreen>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_and_window_thumbnails_do_not_collide() {
        let keys = [
            ThumbKey::Window(7),
            ThumbKey::Tab(7, 0),
            ThumbKey::Tab(0, 7),
            // The same place in a later read is another tab.
            ThumbKey::Tab(8, 0),
        ];
        let distinct: std::collections::HashSet<ThumbKey> = keys.into();
        assert_eq!(distinct.len(), keys.len());
    }

    #[test]
    fn list_is_one_column() {
        let g = Grid::fit(5, ROW, (1512.0, 900.0), false);
        assert_eq!((g.cols, g.rows), (1, 5));
        assert_eq!(g.size(ROW), (600.0, 5.0 * 44.0 + 16.0));
    }

    #[test]
    fn list_caps_at_height_and_max_rows() {
        // 80% of 300 = 240 - 16 = 224 / 44 = 5 rows.
        assert_eq!(Grid::fit(30, ROW, (1512.0, 300.0), false).cap, 5);
        assert_eq!(Grid::fit(30, ROW, (1512.0, 5000.0), false).cap, MAX_ROWS);
    }

    #[test]
    fn tiles_wrap_into_rows() {
        // 90% of 1512 = 1360.8 - 16 = 1344.8 / 220 = 6 columns; 15 in 3 even rows of 5.
        let g = Grid::fit(15, TILE, (1512.0, 900.0), true);
        assert_eq!((g.cols, g.rows), (5, 3));
        // 80% of 900 = 720 - 16 = 704 / 182 = 3 rows of 6.
        assert_eq!(g.cap, 18);
        let g = Grid::fit(5, TILE, (1512.0, 900.0), true);
        assert_eq!((g.cols, g.rows), (5, 1));
    }

    #[test]
    fn rows_are_even() {
        // 8 columns fit: 11 become 6 and 5, not 8 and 3.
        let g = Grid::fit(11, TILE, (2000.0, 900.0), true);
        assert_eq!((g.cols, g.rows), (6, 2));
    }

    #[test]
    fn empty_still_one_cell() {
        let g = Grid::fit(0, TILE, (1512.0, 900.0), true);
        assert_eq!((g.cols, g.rows), (1, 1));
    }

    #[test]
    fn origins_run_left_to_right_top_to_bottom() {
        let g = Grid {
            cols: 2,
            rows: 2,
            cap: 4,
            shown: 4,
        };
        let h = 2.0 * 10.0 + 2.0 * PAD;
        assert_eq!(g.origin(0, (10.0, 10.0), h), (PAD, PAD + 10.0));
        assert_eq!(g.origin(1, (10.0, 10.0), h), (PAD + 10.0, PAD + 10.0));
        assert_eq!(g.origin(2, (10.0, 10.0), h), (PAD, PAD));
    }

    #[test]
    fn short_last_row_is_centred() {
        let g = Grid {
            cols: 3,
            rows: 2,
            cap: 6,
            shown: 4,
        };
        let h = 2.0 * 10.0 + 2.0 * PAD;
        // One item in the last row, indented by one tile.
        assert_eq!(g.origin(3, (10.0, 10.0), h), (PAD + 10.0, PAD));
        assert_eq!(g.origin(0, (10.0, 10.0), h).0, PAD);
    }
}
