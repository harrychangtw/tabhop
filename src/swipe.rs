//! Instant Space switching without SIP changes: synthetic Dock swipe gestures whose progress
//! is near zero and whose release is a fast fling, so the Dock lands on the next Space with
//! nothing left to animate. The event layout for macOS 27 follows InstantSpaceSwitcher (MIT,
//! jurplel); see `THIRD_PARTY.md`.

use crate::ffi::*;
use crate::server;

/// Which way the Spaces strip moves: `Right` goes to the Space after the current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
}

/// The direction and number of one-Space swipes from `current` to `target` on one display's
/// ordered Spaces; `None` if either is missing or they are the same.
pub fn plan(spaces: &[i64], current: i64, target: i64) -> Option<(Dir, usize)> {
    let from = spaces.iter().position(|&s| s == current)?;
    let to = spaces.iter().position(|&s| s == target)?;
    match to.cmp(&from) {
        std::cmp::Ordering::Greater => Some((Dir::Right, to - from)),
        std::cmp::Ordering::Less => Some((Dir::Left, from - to)),
        std::cmp::Ordering::Equal => None,
    }
}

/// The Spaces passed going from `current` to `target`, both included, in passing order.
pub fn path(spaces: &[i64], current: i64, target: i64) -> Option<Vec<i64>> {
    let from = spaces.iter().position(|&s| s == current)?;
    let to = spaces.iter().position(|&s| s == target)?;
    let mut p = spaces[from.min(to)..=from.max(to)].to_vec();
    if to < from {
        p.reverse();
    }
    Some(p)
}

/// Moves to Space `target` by swipes: the Spaces it passes, the current one first. `None`,
/// with nothing posted, when it is current, not found, or the Mac has more than one display:
/// a swipe acts on the display under the pointer, which may not be the one holding `target`.
pub fn to_space(target: i64) -> Option<Vec<i64>> {
    let displays = server::displays();
    let [d] = displays.as_slice() else {
        return None;
    };
    let current = d.current?;
    let ids = d.ids();
    let (dir, steps) = plan(&ids, current, target)?;
    let passed = path(&ids, current, target)?;
    jump(dir, steps).then_some(passed)
}

/// Swipes `steps` Spaces in `dir` on the display under the pointer. Every event is built
/// before the first is posted, so a failure posts nothing rather than half a gesture. False
/// if an event could not be built, or the event format is not the one this layout was built
/// for.
pub fn jump(dir: Dir, steps: usize) -> bool {
    let sign = sign(dir, natural_scrolling());
    // The Dock needs all three phases; with two, Mission Control stops responding. Each
    // step gets its own events and timestamps, so none looks like a repeat of another.
    let phases = [PHASE_BEGAN, PHASE_CHANGED, PHASE_ENDED];
    let Some(events) = (0..steps)
        .flat_map(|_| phases)
        .map(|phase| phase_events(phase, sign))
        .collect::<Option<Vec<[Cf; 2]>>>()
    else {
        return false;
    };
    for ev in events.iter().flatten() {
        unsafe { CGEventPost(kCGSessionEventTap, ev.0 as CGEventRef) };
    }
    true
}

// Private CGEvent fields and values of a Dock swipe.
const FIELD_TYPE: u32 = 55;
const FIELD_HID_TYPE: u32 = 110;
const FIELD_SWIPE_MASK: u32 = 115;
const FIELD_MOTION: u32 = 123;
const FIELD_PROGRESS: u32 = 124;
const FIELD_POS_X: u32 = 125;
const FIELD_POS_Y: u32 = 126;
const FIELD_VEL_X: u32 = 129;
const FIELD_VEL_Y: u32 = 130;
const FIELD_PHASE: u32 = 132;
const FIELD_PHASE_ALIAS: u32 = 134;
const FIELD_ZOOM_DELTA_Y: u32 = 138;
const FIELD_TIME_ALIAS: u32 = 169;

const TYPE_GESTURE: i64 = 29;
const TYPE_DOCK_CONTROL: i64 = 30;
const HID_DOCK_SWIPE: i64 = 23;
const MOTION_HORIZONTAL: i64 = 1;

const PHASE_BEGAN: u8 = 1;
const PHASE_CHANGED: u8 = 2;
const PHASE_ENDED: u8 = 4;

/// The smallest non-zero 16.16 progress: the Dock commits without drawing the slide.
const PROGRESS: f64 = 0.000016;
/// Release velocity; 16.16 fixed point caps near 32767.
const FLING: f64 = 9999.0;

/// Sign of progress and velocity. A real swipe to the right-hand Space moves the fingers
/// left, so the sign flips with the scroll direction setting.
fn sign(dir: Dir, natural: bool) -> f64 {
    let s = if dir == Dir::Right { -1.0 } else { 1.0 };
    if natural { s } else { -s }
}

/// The trackpad's "natural" scroll direction; macOS defaults to on when the key is unset.
fn natural_scrolling() -> bool {
    let key = cfstr("com.apple.swipescrolldirection");
    let mut valid = false;
    let natural =
        unsafe { CFPreferencesGetAppBooleanValue(key.0, kCFPreferencesAnyApplication, &mut valid) };
    !valid || natural
}

/// One phase, in posting order: the Dock-control event with its IOHID payload, then the
/// plain gesture event without which the Dock ignores it.
fn phase_events(phase: u8, sign: f64) -> Option<[Cf; 2]> {
    let ev = new_event()?;
    unsafe {
        CGEventSetIntegerValueField(ev.0 as CGEventRef, FIELD_TYPE, TYPE_DOCK_CONTROL);
        CGEventSetIntegerValueField(ev.0 as CGEventRef, FIELD_HID_TYPE, HID_DOCK_SWIPE);
        CGEventSetIntegerValueField(ev.0 as CGEventRef, FIELD_PHASE, phase as i64);
        CGEventSetIntegerValueField(ev.0 as CGEventRef, FIELD_PHASE_ALIAS, phase as i64);
        CGEventSetIntegerValueField(ev.0 as CGEventRef, FIELD_MOTION, MOTION_HORIZONTAL);
        CGEventSetDoubleValueField(ev.0 as CGEventRef, FIELD_PROGRESS, sign * PROGRESS);
        // Fields a real trackpad swipe carries.
        CGEventSetDoubleValueField(ev.0 as CGEventRef, FIELD_ZOOM_DELTA_Y, 3.0);
        CGEventSetDoubleValueField(
            ev.0 as CGEventRef,
            FIELD_TIME_ALIAS,
            mach_absolute_time() as f64,
        );
        CGEventSetDoubleValueField(ev.0 as CGEventRef, FIELD_POS_X, 0.1);
        if phase == PHASE_ENDED {
            CGEventSetDoubleValueField(ev.0 as CGEventRef, FIELD_VEL_X, sign * FLING);
        }
    }
    let dock = augmented(&ev)?;
    let gesture = new_event()?;
    unsafe { CGEventSetIntegerValueField(gesture.0 as CGEventRef, FIELD_TYPE, TYPE_GESTURE) };
    Some([dock, gesture])
}

fn new_event() -> Option<Cf> {
    Cf::new(unsafe { CGEventCreate(std::ptr::null()) } as CFTypeRef)
}

/// What the payload is built from, read back from the event's own fields.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Swipe {
    phase: u8,
    motion: u16,
    swipe_mask: u32,
    progress: f64,
    pos: (f64, f64),
    vel: (f64, f64),
    timestamp: u64,
}

/// A copy of `ev` with the IOHID gesture data macOS 27's Dock reads appended.
fn augmented(ev: &Cf) -> Option<Cf> {
    let e = ev.0 as CGEventRef;
    let swipe = unsafe {
        let ts = CGEventGetTimestamp(e);
        Swipe {
            phase: (CGEventGetIntegerValueField(e, FIELD_PHASE) & 0xff) as u8,
            motion: CGEventGetIntegerValueField(e, FIELD_MOTION) as u16,
            swipe_mask: CGEventGetIntegerValueField(e, FIELD_SWIPE_MASK) as u32,
            progress: CGEventGetDoubleValueField(e, FIELD_PROGRESS),
            pos: (
                CGEventGetDoubleValueField(e, FIELD_POS_X),
                CGEventGetDoubleValueField(e, FIELD_POS_Y),
            ),
            vel: (
                CGEventGetDoubleValueField(e, FIELD_VEL_X),
                CGEventGetDoubleValueField(e, FIELD_VEL_Y),
            ),
            timestamp: if ts == 0 { mach_absolute_time() } else { ts },
        }
    };
    let data = Cf::new(unsafe { CGEventCreateData(std::ptr::null(), e) })?;
    let (ptr, len) = unsafe { (CFDataGetBytePtr(data.0), CFDataGetLength(data.0)) };
    if ptr.is_null() || len <= 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
    let out = append_payload(bytes, &payload(&swipe))?;
    let new_data =
        Cf::new(unsafe { CFDataCreate(std::ptr::null(), out.as_ptr(), out.len() as isize) })?;
    Cf::new(unsafe { CGEventCreateFromData(std::ptr::null(), new_data.0) } as CFTypeRef)
}

/// Serialized-event field id that carries the IOHID data.
const IOHID_FIELD: u16 = 4205;
const IOHID_FLUID_TOUCH_GESTURE: u32 = 23;
const IOHID_VELOCITY: u32 = 9;
const FLAVOR_DOCK_PRIMARY: u16 = 3;

/// `bytes` (a serialized CGEvent) with `payload` appended as a tagged field. `None` unless
/// the data is serialization format 2, the one this layout was taken from.
fn append_payload(bytes: &[u8], payload: &[u8]) -> Option<Vec<u8>> {
    if bytes.get(..4)? != [0, 0, 0, 2] {
        return None;
    }
    let len = u16::try_from(payload.len()).ok()?;
    let mut out = Vec::with_capacity(bytes.len() + 4 + payload.len());
    out.extend_from_slice(bytes);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&IOHID_FIELD.to_be_bytes());
    out.extend_from_slice(payload);
    Some(out)
}

/// An IOHID queue element: a 28-byte header, the 40-byte fluid-touch gesture event and, for
/// a release or a moving swipe, a 28-byte velocity event. Native byte order, packed.
fn payload(s: &Swipe) -> Vec<u8> {
    let velocity = s.vel != (0.0, 0.0) || s.phase == PHASE_ENDED;
    let mut p = Vec::with_capacity(96);
    // Header: timestamp, sender id, options, attribute length, event count.
    p.extend_from_slice(&s.timestamp.to_ne_bytes());
    p.extend_from_slice(&0u64.to_ne_bytes());
    p.extend_from_slice(&0u32.to_ne_bytes());
    p.extend_from_slice(&0u32.to_ne_bytes());
    p.extend_from_slice(&(1 + velocity as u32).to_ne_bytes());
    // Fluid-touch gesture.
    event_base(
        &mut p,
        40,
        IOHID_FLUID_TOUCH_GESTURE,
        (s.phase as u32) << 24,
        0,
    );
    for v in [fixed(s.pos.0), fixed(s.pos.1), 0] {
        p.extend_from_slice(&v.to_ne_bytes());
    }
    p.extend_from_slice(&s.swipe_mask.to_ne_bytes());
    p.extend_from_slice(&s.motion.to_ne_bytes());
    p.extend_from_slice(&FLAVOR_DOCK_PRIMARY.to_ne_bytes());
    p.extend_from_slice(&fixed(s.progress).to_ne_bytes());
    if velocity {
        event_base(&mut p, 28, IOHID_VELOCITY, 0, 1);
        for v in [fixed(s.vel.0), fixed(s.vel.1), 0] {
            p.extend_from_slice(&v.to_ne_bytes());
        }
    }
    p
}

/// The 16-byte header every IOHID event starts with.
fn event_base(p: &mut Vec<u8>, size: u32, ty: u32, options: u32, depth: u8) {
    p.extend_from_slice(&size.to_ne_bytes());
    p.extend_from_slice(&ty.to_ne_bytes());
    p.extend_from_slice(&options.to_ne_bytes());
    p.extend_from_slice(&[depth, 0, 0, 0]);
}

/// 16.16 fixed point; a non-zero value never rounds to zero.
fn fixed(v: f64) -> i32 {
    let f = (v * 65536.0) as i32;
    if f == 0 && v != 0.0 {
        if v > 0.0 { 1 } else { -1 }
    } else {
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_counts_steps_both_ways() {
        let s = [10, 20, 30, 40];
        assert_eq!(plan(&s, 10, 40), Some((Dir::Right, 3)));
        assert_eq!(plan(&s, 30, 20), Some((Dir::Left, 1)));
        assert_eq!(plan(&s, 20, 20), None);
        assert_eq!(plan(&s, 20, 99), None);
        assert_eq!(plan(&s, 99, 20), None);
        assert_eq!(plan(&[], 1, 2), None);
    }

    #[test]
    fn path_runs_from_current_to_target() {
        let s = [10, 20, 30, 40];
        assert_eq!(path(&s, 10, 30), Some(vec![10, 20, 30]));
        assert_eq!(path(&s, 40, 20), Some(vec![40, 30, 20]));
        assert_eq!(path(&s, 20, 20), Some(vec![20]));
        assert_eq!(path(&s, 20, 99), None);
    }

    #[test]
    fn sign_follows_scroll_direction() {
        assert_eq!(sign(Dir::Right, true), -1.0);
        assert_eq!(sign(Dir::Left, true), 1.0);
        assert_eq!(sign(Dir::Right, false), 1.0);
        assert_eq!(sign(Dir::Left, false), -1.0);
    }

    #[test]
    fn fixed_point_keeps_tiny_values_non_zero() {
        assert_eq!(fixed(1.0), 65536);
        assert_eq!(fixed(-0.5), -32768);
        assert_eq!(fixed(0.0), 0);
        assert_eq!(fixed(PROGRESS), 1);
        assert_eq!(fixed(-PROGRESS), -1);
        assert_eq!(fixed(1e-9), 1);
        assert_eq!(fixed(-1e-9), -1);
        assert_eq!(fixed(FLING), 655_294_464);
    }

    fn i32_at(p: &[u8], at: usize) -> i32 {
        i32::from_ne_bytes(p[at..at + 4].try_into().unwrap())
    }

    fn u32_at(p: &[u8], at: usize) -> u32 {
        u32::from_ne_bytes(p[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn payload_without_velocity_is_header_and_gesture() {
        let s = Swipe {
            phase: PHASE_BEGAN,
            motion: 1,
            swipe_mask: 7,
            progress: -PROGRESS,
            pos: (0.1, 0.0),
            timestamp: 0x1122_3344_5566_7788,
            ..Swipe::default()
        };
        let p = payload(&s);
        assert_eq!(p.len(), 28 + 40);
        assert_eq!(u64::from_ne_bytes(p[0..8].try_into().unwrap()), s.timestamp);
        assert_eq!(u32_at(&p, 24), 1, "event count");
        assert_eq!(u32_at(&p, 28), 40, "gesture size");
        assert_eq!(u32_at(&p, 32), IOHID_FLUID_TOUCH_GESTURE);
        assert_eq!(u32_at(&p, 36), 1 << 24, "phase in the options' top byte");
        assert_eq!(p[40], 0, "depth");
        assert_eq!(i32_at(&p, 44), fixed(0.1));
        assert_eq!(u32_at(&p, 56), 7, "swipe mask");
        assert_eq!(u16::from_ne_bytes([p[60], p[61]]), 1, "motion");
        assert_eq!(u16::from_ne_bytes([p[62], p[63]]), FLAVOR_DOCK_PRIMARY);
        assert_eq!(i32_at(&p, 64), -1, "progress");
    }

    #[test]
    fn release_adds_a_velocity_event() {
        let s = Swipe {
            phase: PHASE_ENDED,
            vel: (-FLING, 0.0),
            ..Swipe::default()
        };
        let p = payload(&s);
        assert_eq!(p.len(), 96);
        assert_eq!(u32_at(&p, 24), 2, "event count");
        assert_eq!(u32_at(&p, 36), 4 << 24);
        assert_eq!(u32_at(&p, 68), 28, "velocity size");
        assert_eq!(u32_at(&p, 72), IOHID_VELOCITY);
        assert_eq!(p[80], 1, "depth");
        assert_eq!(i32_at(&p, 84), fixed(-FLING));
        assert_eq!(i32_at(&p, 88), 0);
        // An ended phase carries velocity even when it is zero.
        let still = Swipe {
            phase: PHASE_ENDED,
            ..Swipe::default()
        };
        assert_eq!(payload(&still).len(), 96);
    }

    #[test]
    fn append_tags_the_payload_and_checks_the_format() {
        let out = append_payload(&[0, 0, 0, 2, 9], &[0xaa; 96]).unwrap();
        assert_eq!(&out[..5], &[0, 0, 0, 2, 9]);
        assert_eq!(&out[5..9], &[0, 96, 0x10, 0x6d]);
        assert_eq!(out.len(), 5 + 4 + 96);
        assert_eq!(append_payload(&[0, 0, 0, 1, 9], &[1]), None);
        assert_eq!(append_payload(&[0, 0], &[1]), None);
        assert_eq!(append_payload(&[0, 0, 0, 2], &[0; 70_000]), None);
    }
}
