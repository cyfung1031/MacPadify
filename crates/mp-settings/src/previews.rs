//! Gesture preview table (UI_DESIGN.md §6). Ids are referenced by `Row.preview` in ui/panes.

use crate::PreviewSpec;

struct P {
    fingers: i32,
    thumb: bool,
    dx: f32,
    dy: f32,
    spread: f32,
    rotate: f32,
    taps: i32,
    pressed: bool,
    edge: bool,
    caption: &'static str,
}

const BASE: P = P {
    fingers: 0,
    thumb: false,
    dx: 0.0,
    dy: 0.0,
    spread: 0.0,
    rotate: 0.0,
    taps: 0,
    pressed: false,
    edge: false,
    caption: "",
};

fn table(id: &str) -> P {
    match id {
        "tap1" => P {
            fingers: 1,
            taps: 1,
            caption: "Tap with one finger to click",
            ..BASE
        },
        "tap3" => P {
            fingers: 3,
            taps: 1,
            caption: "Tap with three fingers to look up",
            ..BASE
        },
        "twofinger-tap" => P {
            fingers: 2,
            taps: 1,
            caption: "Click or tap with two fingers",
            ..BASE
        },
        "scroll-v" => P {
            fingers: 2,
            dy: 0.35,
            caption: "Slide two fingers to scroll",
            ..BASE
        },
        "pinch" => P {
            fingers: 2,
            spread: 1.2,
            caption: "Spread or pinch two fingers to zoom",
            ..BASE
        },
        "rotate" => P {
            fingers: 2,
            rotate: 60.0,
            caption: "Rotate two fingers",
            ..BASE
        },
        "smart-zoom" => P {
            fingers: 2,
            taps: 2,
            caption: "Double-tap with two fingers",
            ..BASE
        },
        "swipe2-h" => P {
            fingers: 2,
            dx: -0.3,
            caption: "Scroll left or right with two fingers",
            ..BASE
        },
        "swipe3-h" => P {
            fingers: 3,
            dx: -0.3,
            caption: "Swipe left or right with three fingers",
            ..BASE
        },
        "swipe4-h" => P {
            fingers: 4,
            dx: -0.3,
            caption: "Swipe left or right between desktops",
            ..BASE
        },
        "swipe4-up" => P {
            fingers: 4,
            dy: -0.3,
            caption: "Swipe up to see all windows",
            ..BASE
        },
        "swipe4-down" => P {
            fingers: 4,
            dy: 0.3,
            caption: "Swipe down to see this app's windows",
            ..BASE
        },
        "edge-right" => P {
            fingers: 2,
            edge: true,
            dx: -0.3,
            caption: "Swipe left from the right edge",
            ..BASE
        },
        "thumb-pinch-in" => P {
            fingers: 3,
            thumb: true,
            spread: -0.6,
            caption: "Pinch thumb and three fingers",
            ..BASE
        },
        "thumb-spread" => P {
            fingers: 3,
            thumb: true,
            spread: 1.0,
            caption: "Spread thumb and three fingers",
            ..BASE
        },
        "drag3" => P {
            fingers: 3,
            dx: 0.25,
            dy: 0.2,
            caption: "Drag with three fingers",
            ..BASE
        },
        "double-tap-drag" => P {
            fingers: 1,
            taps: 2,
            dx: 0.25,
            caption: "Double-tap and drag",
            ..BASE
        },
        _ => P {
            caption: "Hover an option to see the gesture",
            ..BASE
        },
    }
}

pub fn spec(id: &str) -> PreviewSpec {
    let p = table(id);
    PreviewSpec {
        fingers: p.fingers,
        thumb: p.thumb,
        dx: p.dx,
        dy: p.dy,
        spread: p.spread,
        rotate: p.rotate,
        taps: p.taps,
        pressed: p.pressed,
        from_right_edge: p.edge,
        caption: mp_i18n::t(p.caption).into(),
    }
}

/// Every caption, in English.
#[cfg(test)]
pub fn captions() -> impl Iterator<Item = &'static str> {
    let source = include_str!("previews.rs");
    let arms = source.split("fn table").nth(1).unwrap_or_default();
    let ids = arms.split('"').filter(|s| !s.contains(' '));
    ids.chain([""]).map(|id| table(id).caption)
}
