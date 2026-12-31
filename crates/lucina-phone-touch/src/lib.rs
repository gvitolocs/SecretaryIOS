//! From pointer events on her phone's X screen to what a finger looks like to Android.
//!
//! The screen is Waydroid inside a nested compositor, and whoever drives it does so with X pointer events.
//! Android then sees a mouse: lists scroll, but a drag over a web page selects its text. Waydroid's own answer
//! (`persist.waydroid.fake_touch`) changes only the event's source, not its tool, and a web view asks for the
//! tool. Android's touch device is there and unused, so the events are written to it instead.
//!
//! Everything here is pure: [`Finger`] turns [`Input`]s into [`Touch`]es, [`encode`] turns those into the
//! kernel's `input_event`s.

use std::time::Duration;

/// How far one wheel click moves the finger: past Android's touch slop at once, a few lines of text.
pub const WHEEL_STEP: i32 = 48;
/// A wheel that has been still this long has let go of the glass.
pub const WHEEL_REST: Duration = Duration::from_millis(120);
/// A wheel finger this close to the edge is put down again in the middle.
const EDGE: i32 = 24;

const EV_SYN: u16 = 0;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;
const ABS_MT_PRESSURE: u16 = 0x3a;
const PRESSURE: i32 = 50;

/// What the X screen reports. Buttons are X's: 1 is left, 4 to 7 are the wheel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Press {
        button: u8,
        x: i32,
        y: i32,
    },
    Release {
        button: u8,
        x: i32,
        y: i32,
    },
    Move {
        x: i32,
        y: i32,
    },
    /// The wheel has been still for [`WHEEL_REST`].
    Rest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Down { x: i32, y: i32 },
    Move { x: i32, y: i32 },
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Lifted,
    Pressed,
    Wheel { x: i32, y: i32 },
}

/// One finger on a screen of `width` by `height`.
#[derive(Debug)]
pub struct Finger {
    width: i32,
    height: i32,
    state: State,
}

impl Finger {
    pub fn new(width: i32, height: i32) -> Self {
        Self {
            width,
            height,
            state: State::Lifted,
        }
    }

    /// The wheel holds the finger down, so somebody has to say when it rests.
    pub fn waits_for_rest(&self) -> bool {
        matches!(self.state, State::Wheel { .. })
    }

    fn inside(&self, x: i32, y: i32) -> (i32, i32) {
        (x.clamp(0, self.width - 1), y.clamp(0, self.height - 1))
    }

    pub fn take(&mut self, input: Input) -> Vec<Touch> {
        match (input, self.state) {
            (Input::Press { button: 1, x, y }, was) => {
                let (x, y) = self.inside(x, y);
                self.state = State::Pressed;
                let mut out = Vec::new();
                if was != State::Lifted {
                    out.push(Touch::Up);
                }
                out.push(Touch::Down { x, y });
                out
            }
            (Input::Move { x, y }, State::Pressed) => {
                let (x, y) = self.inside(x, y);
                vec![Touch::Move { x, y }]
            }
            (Input::Release { button: 1, x, y }, State::Pressed) => {
                let (x, y) = self.inside(x, y);
                self.state = State::Lifted;
                vec![Touch::Move { x, y }, Touch::Up]
            }
            (
                Input::Press {
                    button: button @ 4..=7,
                    x,
                    y,
                },
                State::Lifted | State::Wheel { .. },
            ) => self.wheel(button, x, y),
            (Input::Rest, State::Wheel { .. }) => {
                self.state = State::Lifted;
                vec![Touch::Up]
            }
            _ => Vec::new(),
        }
    }

    /// Wheel down (5) shows what is further down, which a finger does by moving up; the others follow.
    fn wheel(&mut self, button: u8, x: i32, y: i32) -> Vec<Touch> {
        let (dx, dy) = match button {
            4 => (0, WHEEL_STEP),
            5 => (0, -WHEEL_STEP),
            6 => (WHEEL_STEP, 0),
            _ => (-WHEEL_STEP, 0),
        };
        let mut out = Vec::new();
        let fits = |x: i32, y: i32| {
            (EDGE..=self.width - EDGE).contains(&x) && (EDGE..=self.height - EDGE).contains(&y)
        };
        let from = match self.state {
            State::Wheel { x, y } if fits(x + dx, y + dy) => (x, y),
            was => {
                if was != State::Lifted {
                    out.push(Touch::Up);
                }
                let start = if fits(x + dx, y + dy) {
                    self.inside(x, y)
                } else {
                    (self.width / 2, self.height / 2)
                };
                out.push(Touch::Down {
                    x: start.0,
                    y: start.1,
                });
                start
            }
        };
        let (x, y) = self.inside(from.0 + dx, from.1 + dy);
        self.state = State::Wheel { x, y };
        out.push(Touch::Move { x, y });
        out
    }
}

/// `struct input_event` as a 64-bit kernel lays it out: seconds, microseconds, type, code, value.
fn event(at: Duration, kind: u16, code: u16, value: i32) -> [u8; 24] {
    let mut out = [0; 24];
    out[..8].copy_from_slice(&(at.as_secs() as i64).to_ne_bytes());
    out[8..16].copy_from_slice(&i64::from(at.subsec_micros()).to_ne_bytes());
    out[16..18].copy_from_slice(&kind.to_ne_bytes());
    out[18..20].copy_from_slice(&code.to_ne_bytes());
    out[20..].copy_from_slice(&value.to_ne_bytes());
    out
}

/// One report of the multi-touch protocol, slot 0. `at` is the monotonic clock, which Android checks.
pub fn encode(touch: Touch, at: Duration) -> Vec<u8> {
    let mut pairs = vec![(ABS_MT_SLOT, 0)];
    match touch {
        Touch::Down { x, y } | Touch::Move { x, y } => pairs.extend([
            (ABS_MT_TRACKING_ID, 0),
            (ABS_MT_POSITION_X, x),
            (ABS_MT_POSITION_Y, y),
            (ABS_MT_PRESSURE, PRESSURE),
        ]),
        Touch::Up => pairs.push((ABS_MT_TRACKING_ID, -1)),
    }
    let mut out: Vec<u8> = pairs
        .into_iter()
        .flat_map(|(code, value)| event(at, EV_ABS, code, value))
        .collect();
    out.extend(event(at, EV_SYN, SYN_REPORT, 0));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finger() -> Finger {
        Finger::new(540, 1200)
    }

    #[test]
    fn a_press_is_a_finger_from_down_to_up() {
        let mut f = finger();
        assert_eq!(
            f.take(Input::Move { x: 5, y: 5 }),
            [],
            "a pointer that only passes by touches nothing"
        );
        assert_eq!(
            f.take(Input::Press {
                button: 1,
                x: 10,
                y: 20
            }),
            [Touch::Down { x: 10, y: 20 }]
        );
        assert_eq!(
            f.take(Input::Move { x: 10, y: 60 }),
            [Touch::Move { x: 10, y: 60 }]
        );
        assert_eq!(
            f.take(Input::Release {
                button: 1,
                x: 10,
                y: 90
            }),
            [Touch::Move { x: 10, y: 90 }, Touch::Up]
        );
        assert_eq!(
            f.take(Input::Release {
                button: 1,
                x: 10,
                y: 90
            }),
            [],
            "there is nothing left to lift"
        );
    }

    #[test]
    fn a_touch_never_leaves_the_screen() {
        let mut f = finger();
        assert_eq!(
            f.take(Input::Press {
                button: 1,
                x: -4,
                y: 1300
            }),
            [Touch::Down { x: 0, y: 1199 }]
        );
        assert_eq!(
            f.take(Input::Move { x: 900, y: -1 }),
            [Touch::Move { x: 539, y: 0 }]
        );
    }

    #[test]
    fn other_buttons_and_a_wheel_under_a_finger_do_nothing() {
        let mut f = finger();
        assert_eq!(
            f.take(Input::Press {
                button: 3,
                x: 1,
                y: 1
            }),
            []
        );
        f.take(Input::Press {
            button: 1,
            x: 100,
            y: 100,
        });
        assert_eq!(
            f.take(Input::Press {
                button: 5,
                x: 100,
                y: 100
            }),
            []
        );
        assert!(!f.waits_for_rest());
    }

    #[test]
    fn the_wheel_drags_one_finger_until_it_rests() {
        let mut f = finger();
        assert_eq!(
            f.take(Input::Press {
                button: 5,
                x: 200,
                y: 600
            }),
            [
                Touch::Down { x: 200, y: 600 },
                Touch::Move {
                    x: 200,
                    y: 600 - WHEEL_STEP
                }
            ]
        );
        assert_eq!(
            f.take(Input::Release {
                button: 5,
                x: 200,
                y: 600
            }),
            []
        );
        assert_eq!(
            f.take(Input::Press {
                button: 5,
                x: 200,
                y: 600
            }),
            [Touch::Move {
                x: 200,
                y: 600 - 2 * WHEEL_STEP
            }]
        );
        assert!(f.waits_for_rest());
        assert_eq!(f.take(Input::Rest), [Touch::Up]);
        assert!(!f.waits_for_rest());
        assert_eq!(f.take(Input::Rest), []);
    }

    #[test]
    fn a_wheel_that_runs_out_of_screen_starts_again() {
        let mut f = finger();
        let mut downs = 0;
        for _ in 0..60 {
            let out = f.take(Input::Press {
                button: 5,
                x: 200,
                y: 600,
            });
            downs += out
                .iter()
                .filter(|t| matches!(t, Touch::Down { .. }))
                .count();
            for touch in out {
                if let Touch::Move { x, y } | Touch::Down { x, y } = touch {
                    assert!((0..540).contains(&x) && (0..1200).contains(&y));
                }
            }
        }
        assert!(downs > 1);
        // At the very edge there is no room to drag, so it happens in the middle.
        let mut f = finger();
        assert_eq!(
            f.take(Input::Press {
                button: 5,
                x: 200,
                y: 2
            })[0],
            Touch::Down { x: 270, y: 600 }
        );
    }

    #[test]
    fn a_press_ends_the_wheel_first() {
        let mut f = finger();
        f.take(Input::Press {
            button: 4,
            x: 200,
            y: 600,
        });
        assert_eq!(
            f.take(Input::Press {
                button: 1,
                x: 9,
                y: 9
            }),
            [Touch::Up, Touch::Down { x: 9, y: 9 }]
        );
    }

    #[test]
    fn reports_are_whole_kernel_events() {
        let at = Duration::new(7, 5_000);
        let down = encode(Touch::Down { x: 3, y: 4 }, at);
        assert_eq!(down.len(), 6 * 24);
        assert_eq!(down[..8], 7i64.to_ne_bytes());
        assert_eq!(down[8..16], 5i64.to_ne_bytes());
        assert_eq!(
            down[2 * 24 + 18..2 * 24 + 20],
            ABS_MT_POSITION_X.to_ne_bytes()
        );
        assert_eq!(down[2 * 24 + 20..3 * 24], 3i32.to_ne_bytes());
        let up = encode(Touch::Up, at);
        assert_eq!(up.len(), 3 * 24);
        assert_eq!(up[24 + 20..2 * 24], (-1i32).to_ne_bytes());
        assert_eq!(
            up[2 * 24 + 16..2 * 24 + 18],
            EV_SYN.to_ne_bytes(),
            "a report ends with SYN"
        );
    }
}
