# Flit

A light Cmd+Tab window switcher for macOS, in Rust. It lists windows, not apps: every window on
every Space, most recently used first, each with a thumbnail, its app icon and title. Without
the Screen Recording permission it is a plain list of icons and titles. Working name.

## Build

```sh
./bundle.sh          # builds target/Flit.app
```

Needs Rust (`cargo`). If Homebrew's rustup is keg-only: `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`.

`bundle.sh` signs the app with a certificate named "Flit Local Dev" when the login keychain has
one, so macOS keeps the permission grant across rebuilds. Without it the app is signed ad hoc and
macOS asks again after every build. To make the certificate once: create a self-signed
certificate with the Code Signing extended key usage (Keychain Access > Certificate Assistant >
Create a Certificate, type "Code Signing") named `Flit Local Dev`.

## Run and grant access

```sh
open target/Flit.app
```

Flit lives in the menu bar (a stack of rectangles) and has no Dock icon. On first run macOS asks
for permission to control other apps. On macOS 27.3 that grant is under System Settings >
Privacy & Security > **System & App Protection Override** (earlier versions: Accessibility).
Switch on Flit; it starts by itself once the grant applies.

Thumbnails need a second, optional grant: System Settings > Privacy & Security > **Screen &
System Audio Recording**, add Flit and switch it on, then quit and reopen Flit. Flit never asks
for it; without it the panel is a list.

## Use

| Keys | What |
| --- | --- |
| Cmd+Tab | open, then next window |
| Cmd+Shift+Tab | previous window |
| Left, Right | move the selection by one |
| Up, Down | move by a row of tiles (by one in the list) |
| release Cmd, or Return | switch to the selected window |
| Esc | close without switching |
| M | minimise the selected window (it stays minimised when you let go) |
| Q | quit the selected window's app |

M and Q are key positions on a US layout, as the other shortcuts are.

A quick Cmd+Tab tap switches to the previous window without showing the panel: the panel waits
100 ms before it shows, on the screen under the pointer. Minimised windows and hidden apps' windows are listed last.

Switching to a window on another Space skips macOS's slide: Flit posts a synthetic trackpad
swipe that the Dock completes at once (about 40 ms instead of 390 ms), then brings the window
forward. Every other animation is unchanged, and no setting or SIP change is needed. This is
done only on a Mac with one display, since a swipe acts on the display under the pointer; with
more displays Flit falls back to the normal slide.

## Quit

Menu-bar icon > Quit Flit. The keyboard hook lives only in Flit's process, so the system Cmd+Tab
comes back the moment Flit stops, even if it crashes.

## Debugging

```sh
target/Flit.app/Contents/MacOS/flit list            # every window, titles shown as lengths
target/Flit.app/Contents/MacOS/flit list --titles   # with titles
target/Flit.app/Contents/MacOS/flit focus WID       # bring one window forward, timing any Space change
target/Flit.app/Contents/MacOS/flit focus WID --plain   # the same with macOS's slide
target/Flit.app/Contents/MacOS/flit space-jump N    # swipe to Space N (as `list` numbers them)
```

Run from a terminal, these need the terminal itself to have the grant; through the app bundle
they use Flit's: `open -W --stdout /dev/stdout target/Flit.app --args list`.
`FLIT_TRACE=1` prints a latency line per panel shown to stderr.

## Thumbnails

With Screen Recording granted, the panel is a centred grid of tiles: a thumbnail above the app
icon and title. Each window is captured once when Cmd+Tab is pressed, four at a time, with
SkyLight's private capture call, the only one that returns minimised windows and windows on other
Spaces; if a future macOS drops it, ScreenCaptureKit is used instead, which misses windows on
other Spaces. A thumbnail fills its tile as it arrives, usually before the panel shows. Nothing
is captured while the panel is closed, and the images are dropped when it closes.

`flit bench [N]` opens the panel N times (10 by default) invisibly, without the keyboard hook,
and prints the median and worst panel-ready and last-thumbnail times. `flit dummies N` opens N
plain windows in a separate process, so the bench can reach a set window count. Run both
through the app bundle, as above, so they use Flit's grants.

## Credits

The remote-token sweep that reaches windows on other Spaces and the SkyLight focus records follow
ztab (MIT, Dmitry Tsigelnik) and flick (MIT, George Nijo), which in turn follow AltTab's approach.
No AltTab code is used. The instant Space switch follows InstantSpaceSwitcher (MIT, jurplel). The SkyLight capture
call is declared as yabai (MIT) declares it. Their notices are in `THIRD_PARTY.md`.
