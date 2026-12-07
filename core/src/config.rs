use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Modular feature toggles so lobbies, minigames, and SMPs can enable only what they need.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "kebab-case")]
pub struct ModulesConfig {
    pub homes: bool,
    pub warps: bool,
    pub spawn: bool,
    pub tpa: bool,
    pub back: bool,
    pub rtp: bool,
    pub messaging: bool,
    pub nick: bool,
    pub afk: bool,
    pub kits: bool,
    pub utilities: bool,
    pub economy: bool,
    pub join_quit_motd: bool,
}

impl Default for ModulesConfig {
    fn default() -> Self {
        Self {
            homes: true,
            warps: true,
            spawn: true,
            tpa: true,
            back: true,
            rtp: true,
            messaging: true,
            nick: true,
            afk: true,
            kits: true,
            utilities: true,
            economy: true,
            join_quit_motd: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct SpawnConfig {
    pub teleport_on_first_join: bool,
    pub teleport_on_respawn: bool,
    pub warmup_seconds: u32,
}

impl Default for SpawnConfig {
    fn default() -> Self {
        Self {
            teleport_on_first_join: true,
            teleport_on_respawn: false,
            warmup_seconds: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct HomesConfig {
    pub default_limit: usize,
    pub group_limits: BTreeMap<String, usize>,
    pub warmup_seconds: u32,
}

impl Default for HomesConfig {
    fn default() -> Self {
        let mut group_limits = BTreeMap::new();
        group_limits.insert("default".to_string(), 3);
        group_limits.insert("vip".to_string(), 10);
        group_limits.insert("staff".to_string(), 25);
        Self {
            default_limit: 3,
            group_limits,
            warmup_seconds: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct WarpsConfig {
    pub per_warp_permission: bool,
    pub warmup_seconds: u32,
}

impl Default for WarpsConfig {
    fn default() -> Self {
        Self {
            per_warp_permission: false,
            warmup_seconds: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct TpaConfig {
    pub expiry_seconds: u32,
    pub warmup_seconds: u32,
    pub cancel_on_move_blocks: f64,
}

impl Default for TpaConfig {
    fn default() -> Self {
        Self {
            expiry_seconds: 60,
            warmup_seconds: 3,
            cancel_on_move_blocks: 0.5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct RtpConfig {
    pub min_radius: i32,
    pub max_radius: i32,
    pub cooldown_seconds: u32,
    pub max_attempts: u32,
    pub allowed_worlds: Vec<String>,
}

impl Default for RtpConfig {
    fn default() -> Self {
        Self {
            min_radius: 100,
            max_radius: 2500,
            cooldown_seconds: 300,
            max_attempts: 16,
            allowed_worlds: vec!["minecraft:overworld".to_string()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct AfkConfig {
    pub idle_seconds: u32,
    pub broadcast_afk: bool,
}

impl Default for AfkConfig {
    fn default() -> Self {
        Self {
            idle_seconds: 300,
            broadcast_afk: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "kebab-case")]
pub struct EconomyConfig {
    pub currency_symbol: String,
    pub currency_singular: String,
    pub currency_plural: String,
    /// Fixed-point cents (100 = 1.00).
    pub starting_balance_cents: i64,
    /// Upper bound for any single account balance in cents.
    pub max_balance_cents: i64,
    /// Minimum transfer amount in cents for `/pay`.
    pub min_pay_cents: i64,
}

impl Default for EconomyConfig {
    fn default() -> Self {
        Self {
            currency_symbol: "$".to_string(),
            currency_singular: "coin".to_string(),
            currency_plural: "coins".to_string(),
            starting_balance_cents: 10_000,            // $100.00
            max_balance_cents: 100_000_000_000_000,    // $1,000,000,000,000.00
            min_pay_cents: 1,                          // $0.01
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "kebab-case")]
pub struct KitItemConfig {
    pub item: String,
    pub count: u32,
}

impl Default for KitItemConfig {
    fn default() -> Self {
        Self {
            item: "minecraft:bread".to_string(),
            count: 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "kebab-case")]
pub struct KitConfig {
    pub cooldown_seconds: u64,
    pub items: Vec<KitItemConfig>,
}

impl Default for KitConfig {
    fn default() -> Self {
        Self {
            cooldown_seconds: 3600,
            items: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "kebab-case")]
pub struct MessagesConfig {
    pub prefix: String,
    pub join_message: String,
    pub first_join_message: String,
    pub quit_message: String,
    pub motd: Vec<String>,
}

impl Default for MessagesConfig {
    fn default() -> Self {
        Self {
            prefix: "<gold>[Basics]</gold> ".to_string(),
            join_message: "<yellow>{player} joined the server.</yellow>".to_string(),
            first_join_message: "<gold>Welcome <white>{player}</white> to the server!</gold>".to_string(),
            quit_message: "<gray>{player} left the server.</gray>".to_string(),
            motd: vec![
                "<gold>Welcome back, <white>{player}</white>!</gold>".to_string(),
                "<gray>Type <yellow>/help</yellow> or <yellow>/spawn</yellow> to get started.</gray>".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "kebab-case")]
pub struct BasicsConfig {
    pub modules: ModulesConfig,
    pub spawn: SpawnConfig,
    pub homes: HomesConfig,
    pub warps: WarpsConfig,
    pub tpa: TpaConfig,
    pub rtp: RtpConfig,
    pub afk: AfkConfig,
    pub economy: EconomyConfig,
    pub kits: BTreeMap<String, KitConfig>,
    pub messages: MessagesConfig,
    pub max_nick_length: usize,
    pub autosave_seconds: u32,
}

impl Default for BasicsConfig {
    fn default() -> Self {
        let mut kits = BTreeMap::new();
        kits.insert(
            "starter".to_string(),
            KitConfig {
                cooldown_seconds: 86_400,
                items: vec![
                    KitItemConfig {
                        item: "minecraft:stone_sword".to_string(),
                        count: 1,
                    },
                    KitItemConfig {
                        item: "minecraft:stone_pickaxe".to_string(),
                        count: 1,
                    },
                    KitItemConfig {
                        item: "minecraft:bread".to_string(),
                        count: 16,
                    },
                ],
            },
        );
        Self {
            modules: ModulesConfig::default(),
            spawn: SpawnConfig::default(),
            homes: HomesConfig::default(),
            warps: WarpsConfig::default(),
            tpa: TpaConfig::default(),
            rtp: RtpConfig::default(),
            afk: AfkConfig::default(),
            economy: EconomyConfig::default(),
            kits,
            messages: MessagesConfig::default(),
            max_nick_length: 24,
            autosave_seconds: 30,
        }
    }
}

impl BasicsConfig {
    pub fn from_yaml(text: &str) -> Result<Self, serde_yaml::Error> {
        serde_yaml::from_str(text)
    }

    pub fn to_yaml(&self) -> String {
        serde_yaml::to_string(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrips_yaml() {
        let cfg = BasicsConfig::default();
        let yaml = cfg.to_yaml();
        let parsed = BasicsConfig::from_yaml(&yaml).expect("valid yaml");
        assert_eq!(cfg, parsed);
        assert!(parsed.modules.economy);
        assert!(parsed.kits.contains_key("starter"));
    }

    #[test]
    fn partial_config_uses_defaults() {
        let yaml = "modules:\n  economy: false\n  rtp: false\nhomes:\n  default-limit: 5\n";
        let cfg = BasicsConfig::from_yaml(yaml).expect("parse partial");
        assert!(!cfg.modules.economy);
        assert!(!cfg.modules.rtp);
        assert!(cfg.modules.homes);
        assert_eq!(cfg.homes.default_limit, 5);
        assert_eq!(cfg.tpa.expiry_seconds, 60);
    }
}
