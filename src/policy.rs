//! Process placement and thread retention are independent decisions.
//! Session and workspace numbers in the workload are one-based.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Strategy {
    /// Start a fresh process for every prompt, resuming the persisted thread.
    PerTurn,
    /// Keep one server for each conversation.
    PerSession,
    /// Share one server among the conversations assigned to each workspace.
    PerWorkspace,
    /// Keep all conversations loaded in one server.
    Shared,
    /// Keep one server and unload the active thread immediately after every turn.
    SharedEvict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    Stop,
    Keep,
    Unload,
}

impl Strategy {
    pub const ALL: [Self; 5] = [
        Self::PerTurn,
        Self::PerSession,
        Self::PerWorkspace,
        Self::Shared,
        Self::SharedEvict,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::PerTurn => "per-turn",
            Self::PerSession => "per-session",
            Self::PerWorkspace => "per-workspace",
            Self::Shared => "shared",
            Self::SharedEvict => "shared-evict",
        }
    }

    /// Servers sharing a slot can service subsequent turns in this trial.
    pub fn slot(self, session: usize, workspace: usize) -> usize {
        match self {
            Self::PerSession => session,
            Self::PerWorkspace => workspace,
            Self::PerTurn | Self::Shared | Self::SharedEvict => 1,
        }
    }

    pub fn release(self) -> Release {
        match self {
            Self::PerTurn => Release::Stop,
            Self::SharedEvict => Release::Unload,
            _ => Release::Keep,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_slots_and_release_are_independent() {
        use Strategy::*;
        for (policy, slots, release) in [
            (PerTurn, [1, 1, 1], Release::Stop),
            (PerSession, [1, 2, 3], Release::Keep),
            (PerWorkspace, [1, 2, 1], Release::Keep),
            (Shared, [1, 1, 1], Release::Keep),
            (SharedEvict, [1, 1, 1], Release::Unload),
        ] {
            let actual = [1, 2, 3].map(|s| policy.slot(s, 1 + (s - 1) % 2));
            assert_eq!(actual, slots);
            assert_eq!(policy.release(), release);
        }
    }
}
