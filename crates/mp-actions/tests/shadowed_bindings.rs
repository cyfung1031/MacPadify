//! SETTINGS_SPEC §9 rule 2b must agree with the mapper. For every drag style, page swipe,
//! desktops, Mission Control and App Exposé choice, and every set/unset pattern of the eight
//! swipe bindings, `mp_config::normalize` raises `warn-binding-shadowed` for a row exactly when
//! `mapper::binding_key` does not resolve that swipe to the row's own binding. An unset row
//! (`none`) is never reported.

use mp_actions::mapper::binding_key;
use mp_config::{
    normalize, Action, Bindings, DragStyle, FingerChoice, PageSwipe, Settings, SystemAction,
};
use mp_core::Direction;
use mp_engine::GestureKind;

/// The eight swipe bindings, with the finger count and direction each one is bound to.
const ROWS: [(&str, u8, Direction); 8] = [
    ("swipe_left_three", 3, Direction::Left),
    ("swipe_right_three", 3, Direction::Right),
    ("swipe_up_three", 3, Direction::Up),
    ("swipe_down_three", 3, Direction::Down),
    ("swipe_left_four", 4, Direction::Left),
    ("swipe_right_four", 4, Direction::Right),
    ("swipe_up_four", 4, Direction::Up),
    ("swipe_down_four", 4, Direction::Down),
];

const DRAG_STYLES: [DragStyle; 4] = [
    DragStyle::Off,
    DragStyle::ThreeFinger,
    DragStyle::DoubleTap,
    DragStyle::DoubleTapLock,
];
const PAGE_SWIPES: [PageSwipe; 4] = [
    PageSwipe::Off,
    PageSwipe::TwoFingerScroll,
    PageSwipe::Three,
    PageSwipe::TwoOrThree,
];
const CHOICES: [FingerChoice; 3] = [FingerChoice::Off, FingerChoice::Three, FingerChoice::Four];

fn binding_mut<'a>(b: &'a mut Bindings, row: &str) -> &'a mut Action {
    match row {
        "swipe_left_three" => &mut b.swipe_left_three,
        "swipe_right_three" => &mut b.swipe_right_three,
        "swipe_up_three" => &mut b.swipe_up_three,
        "swipe_down_three" => &mut b.swipe_down_three,
        "swipe_left_four" => &mut b.swipe_left_four,
        "swipe_right_four" => &mut b.swipe_right_four,
        "swipe_up_four" => &mut b.swipe_up_four,
        "swipe_down_four" => &mut b.swipe_down_four,
        other => panic!("not a swipe binding: {other}"),
    }
}

#[test]
fn shadowed_warning_agrees_with_the_mapper_for_every_swipe_configuration() {
    let mut configurations = 0usize;
    let mut checked = 0usize;
    for &drag in &DRAG_STYLES {
        for &pages in &PAGE_SWIPES {
            for &desktops in &CHOICES {
                for &mission in &CHOICES {
                    for &expose in &CHOICES {
                        configurations += 1;
                        // Each bit of `bits` sets one swipe binding; the others are `none`.
                        for bits in 0u32..(1 << ROWS.len()) {
                            let mut s = Settings::default();
                            s.dragging.style = drag;
                            s.gestures.swipe_between_pages = pages;
                            s.gestures.swipe_between_desktops = desktops;
                            s.gestures.mission_control = mission;
                            s.gestures.app_expose = expose;
                            let mut is_set = [false; 8];
                            for (i, &(row, _, _)) in ROWS.iter().enumerate() {
                                is_set[i] = bits & (1 << i) != 0;
                                *binding_mut(&mut s.bindings, row) = if is_set[i] {
                                    Action::system(SystemAction::ShowDesktop)
                                } else {
                                    Action::None
                                };
                            }

                            let warnings = normalize(&mut s);
                            for (i, &(row, fingers, dir)) in ROWS.iter().enumerate() {
                                // Warnings name the setting path, e.g. `bindings.swipe_up_four`.
                                let path = format!("bindings.{row}");
                                let warned = warnings.iter().any(|w| {
                                    w.key == path && w.message_id == "warn-binding-shadowed"
                                });
                                let resolves_to_own =
                                    binding_key(&GestureKind::Swipe { fingers, dir }, &s)
                                        == Some(row);
                                let expected = is_set[i] && !resolves_to_own;
                                assert_eq!(
                                    warned, expected,
                                    "row {row} (set: {}), drag {drag:?}, pages {pages:?}, \
                                     desktops {desktops:?}, mission {mission:?}, \
                                     app_expose {expose:?}, bits {bits:#010b}",
                                    is_set[i]
                                );
                                checked += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(
        configurations,
        DRAG_STYLES.len() * PAGE_SWIPES.len() * CHOICES.len().pow(3)
    );
    assert_eq!(checked, configurations * (1 << ROWS.len()) * ROWS.len());
}
