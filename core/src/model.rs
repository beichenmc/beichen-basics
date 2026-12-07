use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Persisted world + coordinates + orientation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedLocation {
    pub world: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    #[serde(default)]
    pub yaw: f32,
    #[serde(default)]
    pub pitch: f32,
}

impl SavedLocation {
    pub fn distance_squared(&self, other: &Self) -> f64 {
        if self.world != other.world {
            return f64::INFINITY;
        }
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }
}

/// Persisted per-player data.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PlayerData {
    pub name: String,
    pub homes: BTreeMap<String, SavedLocation>,
    pub back: Option<SavedLocation>,
    pub nick: Option<String>,
    pub ignored: BTreeSet<String>,
    pub tpa_toggle: bool,
    pub social_spy: bool,
    pub fly: bool,
    pub god: bool,
    pub balance_cents: i64,
    /// Kit name -> last claimed Unix timestamp in milliseconds.
    pub kit_cooldowns: BTreeMap<String, i64>,
    pub rtp_last_ms: i64,
    pub first_join_ms: i64,
    pub last_seen_ms: i64,
    pub last_logout_ms: i64,
}

impl Default for PlayerData {
    fn default() -> Self {
        Self {
            name: String::new(),
            homes: BTreeMap::new(),
            back: None,
            nick: None,
            ignored: BTreeSet::new(),
            tpa_toggle: true,
            social_spy: false,
            fly: false,
            god: false,
            balance_cents: 0,
            kit_cooldowns: BTreeMap::new(),
            rtp_last_ms: 0,
            first_join_ms: 0,
            last_seen_ms: 0,
            last_logout_ms: 0,
        }
    }
}

/// Persisted server-wide spawn & warps.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ServerData {
    pub spawn: Option<SavedLocation>,
    pub warps: BTreeMap<String, SavedLocation>,
}

/// Direction of a teleport request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TpaKind {
    /// Requester wants to teleport to target (`/tpa`).
    ToTarget,
    /// Requester wants target to teleport to requester (`/tpahere`).
    HereToRequester,
}

/// Active teleport request awaiting acceptance or expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TpaRequest {
    pub requester_uuid: String,
    pub requester_name: String,
    pub target_uuid: String,
    pub kind: TpaKind,
    pub created_ms: i64,
    pub expires_ms: i64,
}

/// Pending delayed teleport with warmup and optional move-cancellation.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingTeleport {
    pub player_uuid: String,
    pub destination: SavedLocation,
    pub origin: SavedLocation,
    pub ready_ms: i64,
    pub label: String,
}
