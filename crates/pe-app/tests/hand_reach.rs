//! The hand's 9 cm lives in three crates with nothing else tying them (@fable-reviewer): the reach pe-world's pick
//! measures from, the push sphere pe-replica builds the hand body with, and the marker pe-render draws for a hand no
//! fox covers (render.md 6). pe-app sees all three, so it keeps "what is seen is what touches" true if one changes.

#[test]
fn the_hand_marker_is_drawn_at_the_reach_the_hand_pushes_and_picks_with() {
    assert_eq!(pe_world::input::HAND_RADIUS, pe_replica::world::HAND_RADIUS, "the pick and the push sphere");
    assert_eq!(
        pe_render::avatars::HAND_MARKER_RADIUS,
        pe_replica::world::HAND_RADIUS,
        "the marker and the push sphere"
    );
}
