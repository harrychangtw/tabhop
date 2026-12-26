# Tabhop

A light Cmd+Tab for macOS that switches windows, not apps. It lists every window on every Space,
most recently used first, each with a thumbnail, its app icon and its title. Written in Rust.

- **A quick tap** switches to the previous window without showing anything. Hold Cmd to see the panel.
- **Windows on other Spaces** open without macOS's slide.
- **Cmd+backtick** switches within the app in front, and between tabs in Zen Browser.
- **Zen Browser tabs** are one key away.
- **Nothing polls while it is closed,** and no window is captured in the background.

## Numbers

Measured on an Apple M5 Max with macOS 27.3, on AC power, with thumbnails on unless noted. These
are times and CPU time, not energy.

| What | Result | How |
| --- | --- | --- |
| CPU while idle | about 0.003% of one core, 0 idle wakeups | one 10-minute sample (one run) of the process's own counters, 7 windows |
| CPU per opening | about 0.03 s | `tabhop bench 20` with 5 windows, start-up included, middle of three runs; the system's capture service and WindowServer not counted |
| Panel ready after the hold | 4 to 9 ms | `tabhop bench`, median of 30 openings in each of two runs at 8 to 12 windows; the 100 ms hold not counted |
| Tab to panel on screen | about 118 ms, of which 100 ms is the deliberate hold | one run, 20 openings with 7 windows, keys posted by a script and seen from outside the app |
| Last thumbnail in place | about 110 ms after Tab | `tabhop bench` with 15 windows, middle of three runs of 10 |
| Memory | 19 MB idle; 30 MB peak with 7 windows | footprint from the same one run as the idle sample, peaking during 20 openings |
| Switch to a window on another Space | 31 to 38 ms, against 383 to 395 ms with macOS's slide | medians of 10 each way between two Spaces, before thumbnails were added |
| Key press to Zen's tabs listed | 28 ms | median of 11 tries by hand, 2 or 3 tabs |

## Install

There is no download yet; build it from source. You need the Xcode command line tools
(`xcode-select --install`) and [Rust](https://rustup.rs) 1.88 or later.

```sh
git clone https://github.com/harrychangtw/tabhop.git
cd tabhop
./bundle.sh
ditto target/Tabhop.app /Applications/Tabhop.app
open /Applications/Tabhop.app
```

It is built for macOS 14 and later, and has only been tested on macOS 27.3 on Apple silicon.

### Keep permissions across rebuilds

macOS ties an app's permissions to its signature. By default `bundle.sh` signs ad hoc, so macOS
asks again after every build. To avoid that, make a certificate once:

1. Open Keychain Access and choose Keychain Access > Certificate Assistant > Create a Certificate.
2. Name it, for example, `Tabhop Local`, with identity type Self-Signed Root and certificate type
   Code Signing.
3. Build with its name:

```sh
TABHOP_SIGN_ID="Tabhop Local" ./bundle.sh
```

The author's own builds use a local certificate named `Flit Local Dev`, passed as
`TABHOP_SIGN_ID="Flit Local Dev"`. A fresh clone needs no certificate; any name works.

To update, quit Tabhop, delete `/Applications/Tabhop.app`, then pull, rebuild (with your
`TABHOP_SIGN_ID` if you use a certificate) and install again:

```sh
git pull
./bundle.sh
ditto target/Tabhop.app /Applications/Tabhop.app
open /Applications/Tabhop.app
```

## Permissions

**Accessibility, required.** Tabhop reads window titles and brings windows forward with it. macOS
asks on the first start. On macOS 27.3 the switch is in System Settings > Privacy & Security >
**System & App Protection Override**; on earlier versions it is under **Accessibility**. Turn on
Tabhop there, and it starts working by itself.

**Screen Recording, optional.** This is for thumbnails only. Tabhop never asks for it: add it
yourself in System Settings > Privacy & Security > **Screen & System Audio Recording**, then quit
and reopen Tabhop. macOS may then ask whether Tabhop can bypass its private window picker; that is
the same access. Without Screen Recording the panel is a plain list of icons and titles, and
everything else works.

Tabhop makes no network connections.

## Use

| Keys | What they do |
| --- | --- |
| Cmd+Tab | Open the panel, then move to the next window |
| Cmd+Shift+Tab | Move to the previous window |
| Cmd+` (backtick) | Open the panel with only the front app's windows, or in Zen the front window's tabs, then move to the next |
| Cmd+Shift+` | Move to the previous one |
| Left, Right, or J, L | Move by one |
| Up, Down, or I, K | Move by a row of tiles, or by one in a plain list |
| ` on a Zen window, after Cmd+Tab | List its tabs; `, Left or J goes back to the windows |
| K on a Zen window in the last row | List its tabs too |
| Release Cmd, or Return | Switch to the selected window |
| Esc | Close without switching |
| M | Minimise the selected window |
| W | Close the selected window, or the selected tab among Zen's tabs |
| Q | Quit the selected window's app |
| Shift+3, 4 or 5 | Take a screenshot as usual; Cmd+Shift+3 keeps the panel in it |

Cmd+backtick replaces macOS's own shortcut for the next window of an app while Tabhop runs; no
system setting is changed. A quick tap goes to the app's previous window, or in Zen to the tab
used before this one; if you type or click elsewhere before Zen has answered, it stays where you
are. Minimised windows count too, after the others. With nothing to switch to, it does nothing.
With Ctrl or Option also held, the keys go to the app as usual.

The panel opens on the screen under the pointer. Minimised windows and the windows of hidden apps
come last. A window you minimise with M moves to the end of the list and stays minimised when you let go
of Cmd. A window that asks to save before closing stays open.

### Zen tabs

In [Zen Browser](https://zen-browser.app), press Cmd+backtick to list the tabs of the window in
front, with the one used before selected. From the Cmd+Tab panel, press backtick on any Zen window.
Release Cmd or press Return to go to one. Tabs are tiles like windows, or a plain
list without Screen Recording. Titles appear first, favicons and images a moment later.

As in Zen's own Ctrl+Tab panel, the last used tab comes first. Essentials, the pinned icons above
every workspace, and other pinned tabs are listed only while their page is loaded.

- **Images:** the tab on show has the picture of its window. For the others Tabhop reads the
  images Zen has saved for its Ctrl+Tab panel, in `~/Library/Caches/zen/Profiles`. Tabhop never
  makes Zen load or capture a page, and changes nothing there.
- **Missing or old images** are normal. Zen saves an image when its panel shows a loaded tab, and
  keeps it until the tab goes to another page. It saves none of private windows, `about:` pages
  and pages that ask not to be stored, and clears old ones out. A tab without one shows its
  favicon on a card.
- **To get more images,** use Zen's panel: `browser.ctrlTab.sortByRecentlyUsed` in `about:config`
  turns it on, and each use saves the tabs it shows. `browser.ctrlTab.maxPreviews`, optional, sets
  how many that is; it is 7 unless changed.
- **Compact mode:** Zen shows its tabs to other apps only while its sidebar is on screen. With the
  sidebar hidden, or no tab open, backtick does nothing in the Cmd+Tab panel. Cmd+backtick then
  lists Zen's windows, as it does when the window has only one tab; with a single window it does
  nothing.
- **Left and J,** in the list Cmd+backtick opens, go back to Zen's windows if there is more than
  one, and otherwise move by one.
- **Favicons, order and which pinned tabs are open** come from the session file that Zen saves in its profile
  folder (`sessionstore-backups/recovery.jsonlz4`). Tabhop reads it only when a tab list opens and
  the file has changed. Of your open tabs it keeps the icon, address, time of last use and whether
  they are pinned and loaded, in memory only. The file is some seconds behind: a tab opened just now may show Zen's own icon, and
  a pinned tab opened just now and left again may be missing. A tab just opened in the background
  comes before the one used last, so a quick tap may go there first. One that Zen unloaded to save memory
  may still be listed.
- **W** does nothing on an essential.

### Menu bar: start at login, hide and quit

Click the stack of rectangles in the menu bar.

- **Start at login** is ticked when macOS will start Tabhop. A dash means it was switched off in
  System Settings > General > Login Items. Choosing it then opens that page, as it does if macOS
  refuses the change. Move Tabhop to `/Applications` before you turn this on.
- **Hide from menu bar** takes the item away, and it stays away after a restart. To bring it
  back, open Tabhop again from Spotlight or Finder while it runs.
- **Quit Tabhop** gives Cmd+Tab and Cmd+backtick back to macOS at once. So does a crash: the
  keyboard hook lives only in Tabhop's process.

## Known limits

- The selection is drawn in the system accent colour. With the graphite accent in dark mode over
  a mid-grey desktop it is faint.
- Instant Space switching works with one display. With more, the normal slide is used.
- Letters and backtick are the keys in those places on a US keyboard, whatever your layout:
  backtick is the key above Tab there, and may be another key on yours.
- At most 24 windows or tabs show at once; the panel scrolls to the rest.
- With two Zen profiles running at once, Tabhop knows only the tabs of the one that saved its
  session last; the other's pinned tabs are left out and its icons are missing.
- Tabs are listed in Zen only, not in other browsers.
- Thumbnails and Space switching use private macOS calls, which a macOS update can break. If the
  capture call goes away, Tabhop uses ScreenCaptureKit, which cannot see windows on other Spaces.

## How it works

The keyboard hook runs on its own thread and passes commands to the main thread, which owns
everything else. App and window events keep an up-to-date list, so opening the panel does not
search for windows.

| Where | What |
| --- | --- |
| `src/tap.rs`, `src/keys.rs` | The keyboard hook, and the state machine that turns keys into commands |
| `src/app.rs` | The running app: takes commands and events, drives the panel |
| `src/observe.rs`, `src/model.rs`, `src/mru.rs` | App and window events, the live window list, and its order |
| `src/windows.rs`, `src/ax.rs`, `src/server.rs` | Finding and focusing windows through Accessibility and the window server |
| `src/panel.rs`, `src/menu.rs` | The panel and the menu-bar item |
| `src/thumbs.rs` | One capture per window, started when Tab is pressed, four at a time, dropped when the panel closes |
| `src/swipe.rs`, `src/landing.rs` | Reaching another Space with a synthetic trackpad swipe that the Dock completes at once |
| `src/direct.rs` | What is pressed while the tab list that Cmd+backtick opens is still being read |
| `src/tabs.rs` | Zen's tabs, read through Accessibility, and which are listed in what order |
| `src/zen.rs`, `src/mozlz4.rs`, `src/images.rs` | What Zen keeps on disk about them (session file, page images), and decoding it off the main thread; page images are dropped when the panel closes |
| `src/ffi.rs` | C declarations |

Zen exposes its tabs only while a client sets `AXEnhancedUserInterface` on it. Tabhop sets it when
a tab list opens and clears it when the list closes or Tabhop quits.

### Develop

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

The app also has commands for looking at what it sees. Run them through the bundle, so they use
Tabhop's permissions:

```sh
open -n -W --stdout "$(tty)" --stderr "$(tty)" target/Tabhop.app --args list
```

| Command | What it does |
| --- | --- |
| `list [--titles]` | Every window with its id and Space; titles show as lengths unless asked for |
| `focus WID [--plain]` | Bring a window forward and time the Space change; `--plain` uses macOS's slide |
| `space-jump N` | Swipe to Space N, as `list` numbers them |
| `tabs WID [--titles]` | A Zen window's tabs |
| `tab WID N` | Show tab N of a Zen window, as `tabs` numbers them now, last used first, and bring it forward |
| `bench [N]` | Open the panel N times unseen (10 by default) and print how long it took |
| `dummies N` | Open N plain windows, so `bench` has a known number to list |

To print a line of timings for each opening, quit any Tabhop that is running, since two would
compete for the keys, and start it with `TABHOP_TRACE=1`:

```sh
open -n --env TABHOP_TRACE=1 --stderr "$(tty)" target/Tabhop.app
```

## Credits

Finding windows on other Spaces and focusing them follow
[ztab](https://github.com/dimazigel/ztab) and [flick](https://github.com/georgenijo/flick),
which took the approach from AltTab; no AltTab code is used here. The instant Space switch follows
[InstantSpaceSwitcher](https://github.com/jurplel/InstantSpaceSwitcher), and the capture call is
declared as in [yabai](https://github.com/koekeishiya/yabai). All are MIT; their notices are in
[THIRD_PARTY.md](THIRD_PARTY.md).

## License

[MIT](LICENSE)
