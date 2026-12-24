//! The worlds that come with the game, which the Domains list offers beside the player's own (the user, 2026-12-22:
//! "have the testing world and tower game world appear as selectable domains in the menu"; "no more separate launch
//! options for launching into those worlds, i want everything accessible from ingame menus").
//!
//! - **Always listed,** offline and before the first visit: they are built from this build's own presets.
//! - **Opening one** ([`crate::session::Want::Shipped`]) leaves the present domain and starts the world as a session of
//!   this machine's own, which others join as any other. My Domain is saved first; if it can't be, the player stays.
//! - **Fresh each time,** and nothing there is saved (the user, 2026-12-22: keeping changes comes after v0.3.0).
//!   [`Shipped::key`] is the name a saved one would go by, so it never changes.

use pe_world::preset::Preset;

/// A world that comes with the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shipped {
    /// The plane with the movement stations: the bowl, the half-pipe, the rough ground (pe-world `preset::course`).
    TestCourse,
    /// The tower-and-cannon game (pe-world `preset::tower`).
    TowerGame,
    /// The city at twilight (pe-world `preset::mercaz`).
    Mercaz,
}

impl Shipped {
    /// In the order they are listed.
    pub const ALL: [Shipped; 3] = [Shipped::TestCourse, Shipped::TowerGame, Shipped::Mercaz];

    /// Its lasting name, for files and lists. Never shown, never changed.
    pub fn key(self) -> &'static str {
        match self {
            Shipped::TestCourse => "test-course",
            Shipped::TowerGame => "tower-game",
            Shipped::Mercaz => "mercaz",
        }
    }

    /// Its name as players see it.
    pub fn name(self) -> &'static str {
        match self {
            Shipped::TestCourse => "Test course",
            Shipped::TowerGame => "Tower game",
            Shipped::Mercaz => "The Mercaz",
        }
    }

    /// What is there, for its row.
    pub fn says(self) -> &'static str {
        match self {
            Shipped::TestCourse => "Ramps, a bowl, a half-pipe and rough ground. Starts fresh each time.",
            Shipped::TowerGame => "Knock a tower down with a cannon. Starts fresh each time.",
            Shipped::Mercaz => "A city at twilight. Starts fresh each time.",
        }
    }

    pub fn preset(self) -> Preset {
        match self {
            Shipped::TestCourse => Preset::Plane,
            Shipped::TowerGame => Preset::Tower,
            Shipped::Mercaz => Preset::Mercaz,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_shipped_world_has_its_own_lasting_key_and_name() {
        assert_eq!(
            Shipped::ALL.map(Shipped::key),
            ["test-course", "tower-game", "mercaz"],
            "a saved one goes by its key"
        );
        assert_eq!(Shipped::ALL.map(Shipped::name), ["Test course", "Tower game", "The Mercaz"]);
    }
}
