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
    KeepAlive,
    UnloadAfterIdle,
    ShutdownAfterIdle,
    Lru,
    BoundedPool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    Stop,
    Keep,
    Unload,
}

impl Strategy {
    pub const LIFECYCLE: [Self; 5] = [
        Self::PerTurn,
        Self::PerSession,
        Self::PerWorkspace,
        Self::Shared,
        Self::SharedEvict,
    ];
    pub const IDLE: [Self; 5] = [
        Self::KeepAlive,
        Self::UnloadAfterIdle,
        Self::ShutdownAfterIdle,
        Self::Lru,
        Self::BoundedPool,
    ];
    pub const CONCURRENT: [Self; 4] = [
        Self::Shared,
        Self::BoundedPool,
        Self::PerWorkspace,
        Self::PerSession,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::PerTurn => "per-turn",
            Self::PerSession => "per-session",
            Self::PerWorkspace => "per-workspace",
            Self::Shared => "shared",
            Self::SharedEvict => "shared-evict",
            Self::KeepAlive => "keep-alive",
            Self::UnloadAfterIdle => "unload-after-idle",
            Self::ShutdownAfterIdle => "shutdown-after-idle",
            Self::Lru => "lru",
            Self::BoundedPool => "bounded-pool",
        }
    }

    /// Servers sharing a slot can service subsequent turns in this trial.
    pub fn slot(self, session: usize, workspace: usize, pool_size: usize) -> usize {
        match self {
            Self::PerSession => session,
            Self::PerWorkspace => workspace,
            Self::BoundedPool => 1 + (session - 1) % pool_size,
            _ => 1,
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
            (BoundedPool, [1, 2, 1], Release::Keep),
        ] {
            let actual = [1, 2, 3].map(|s| policy.slot(s, 1 + (s - 1) % 2, 2));
            assert_eq!(actual, slots);
            assert_eq!(policy.release(), release);
        }
    }
}
