use std::collections::BTreeMap;

use crate::config::BasicsConfig;
use crate::economy::{BalanceEntry, checked_deposit, checked_set, checked_withdraw, paginate_baltop};
use crate::model::{PendingTeleport, PlayerData, SavedLocation, ServerData, TpaKind, TpaRequest};

/// Pure-Rust state container for `beichen-basics`.
#[derive(Debug, Default)]
pub struct BasicsStore {
    pub server: ServerData,
    pub players: BTreeMap<String, PlayerData>,
    /// Lowercase player name -> UUID string for fast offline/online lookups.
    name_index: BTreeMap<String, String>,
    /// Target UUID -> active incoming TPA request.
    tpa_requests: BTreeMap<String, TpaRequest>,
    /// Player UUID -> active pending warmup teleport.
    pending_teleports: BTreeMap<String, PendingTeleport>,
    pub dirty: bool,
}

impl BasicsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load_server_yaml(&mut self, yaml: &str) -> Result<(), serde_yaml::Error> {
        self.server = serde_yaml::from_str(yaml)?;
        Ok(())
    }

    pub fn save_server_yaml(&self) -> String {
        serde_yaml::to_string(&self.server).unwrap_or_default()
    }

    pub fn load_players_yaml(&mut self, yaml: &str) -> Result<(), serde_yaml::Error> {
        self.players = serde_yaml::from_str(yaml)?;
        self.rebuild_name_index();
        Ok(())
    }

    pub fn save_players_yaml(&self) -> String {
        serde_yaml::to_string(&self.players).unwrap_or_default()
    }

    fn rebuild_name_index(&mut self) {
        self.name_index.clear();
        for (uuid, data) in &self.players {
            if !data.name.is_empty() {
                self.name_index
                    .insert(data.name.to_ascii_lowercase(), uuid.clone());
            }
        }
    }

    /// Ensure a player record exists, initializing starting balance on first sight.
    /// Returns `true` if this is the player's first join.
    pub fn ensure_player(
        &mut self,
        uuid: &str,
        name: &str,
        now_ms: i64,
        cfg: &BasicsConfig,
    ) -> bool {
        let is_first = !self.players.contains_key(uuid);
        let entry = self.players.entry(uuid.to_string()).or_insert_with(|| {
            PlayerData {
                name: name.to_string(),
                balance_cents: cfg.economy.starting_balance_cents,
                first_join_ms: now_ms,
                last_seen_ms: now_ms,
                ..PlayerData::default()
            }
        });
        if entry.name != name && !name.is_empty() {
            entry.name = name.to_string();
        }
        entry.last_seen_ms = now_ms;
        if !name.is_empty() {
            self.name_index
                .insert(name.to_ascii_lowercase(), uuid.to_string());
        }
        self.dirty = true;
        is_first
    }

    pub fn record_logout(&mut self, uuid: &str, now_ms: i64) {
        if let Some(p) = self.players.get_mut(uuid) {
            p.last_logout_ms = now_ms;
            p.last_seen_ms = now_ms;
            self.dirty = true;
        }
        self.pending_teleports.remove(uuid);
        self.tpa_requests
            .retain(|target, req| target != uuid && req.requester_uuid != uuid);
    }

    pub fn resolve_uuid_by_name(&self, name: &str) -> Option<&str> {
        self.name_index
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn player(&self, uuid: &str) -> Option<&PlayerData> {
        self.players.get(uuid)
    }

    pub fn player_mut(&mut self, uuid: &str) -> Option<&mut PlayerData> {
        self.dirty = true;
        self.players.get_mut(uuid)
    }

    // -----------------------------------------------------------------------
    // Spawn & Warps
    // -----------------------------------------------------------------------

    pub fn set_spawn(&mut self, loc: SavedLocation) {
        self.server.spawn = Some(loc);
        self.dirty = true;
    }

    pub fn spawn(&self) -> Option<&SavedLocation> {
        self.server.spawn.as_ref()
    }

    pub fn set_warp(&mut self, name: &str, loc: SavedLocation) -> Result<String, String> {
        let key = sanitize_identifier(name)?;
        self.server.warps.insert(key.clone(), loc);
        self.dirty = true;
        Ok(key)
    }

    pub fn del_warp(&mut self, name: &str) -> bool {
        let key = name.trim().to_ascii_lowercase();
        let removed = self.server.warps.remove(&key).is_some();
        if removed {
            self.dirty = true;
        }
        removed
    }

    pub fn warp(&self, name: &str) -> Option<&SavedLocation> {
        self.server.warps.get(&name.trim().to_ascii_lowercase())
    }

    pub fn warp_names(&self) -> Vec<String> {
        self.server.warps.keys().cloned().collect()
    }

    // -----------------------------------------------------------------------
    // Homes
    // -----------------------------------------------------------------------

    /// Resolve a player's maximum home limit given their primary group and any explicit limit.
    pub fn resolve_home_limit(
        cfg: &BasicsConfig,
        primary_group: Option<&str>,
        explicit_limit: Option<usize>,
    ) -> usize {
        if let Some(limit) = explicit_limit {
            return limit;
        }
        if let Some(group) = primary_group {
            let lower = group.to_ascii_lowercase();
            if let Some(&limit) = cfg.homes.group_limits.get(&lower) {
                return limit;
            }
        }
        cfg.homes.default_limit
    }

    pub fn set_home(
        &mut self,
        uuid: &str,
        home_name: &str,
        loc: SavedLocation,
        max_homes: usize,
    ) -> Result<String, String> {
        let key = sanitize_identifier(home_name)?;
        let p = self
            .players
            .get_mut(uuid)
            .ok_or_else(|| "Player record not initialized.".to_string())?;
        if !p.homes.contains_key(&key) && p.homes.len() >= max_homes {
            return Err(format!(
                "You have reached your home limit ({max_homes}). Delete a home with /delhome first."
            ));
        }
        p.homes.insert(key.clone(), loc);
        self.dirty = true;
        Ok(key)
    }

    pub fn del_home(&mut self, uuid: &str, home_name: &str) -> bool {
        let key = home_name.trim().to_ascii_lowercase();
        if let Some(p) = self.players.get_mut(uuid) {
            if p.homes.remove(&key).is_some() {
                self.dirty = true;
                return true;
            }
        }
        false
    }

    pub fn home(&self, uuid: &str, home_name: &str) -> Option<&SavedLocation> {
        let key = home_name.trim().to_ascii_lowercase();
        self.players.get(uuid)?.homes.get(&key)
    }

    pub fn home_names(&self, uuid: &str) -> Vec<String> {
        self.players
            .get(uuid)
            .map(|p| p.homes.keys().cloned().collect())
            .unwrap_or_default()
    }

    // -----------------------------------------------------------------------
    // Back location
    // -----------------------------------------------------------------------

    pub fn set_back(&mut self, uuid: &str, loc: SavedLocation) {
        if let Some(p) = self.players.get_mut(uuid) {
            p.back = Some(loc);
            self.dirty = true;
        }
    }

    pub fn back(&self, uuid: &str) -> Option<&SavedLocation> {
        self.players.get(uuid)?.back.as_ref()
    }

    // -----------------------------------------------------------------------
    // TPA requests
    // -----------------------------------------------------------------------

    pub fn create_tpa(
        &mut self,
        requester_uuid: &str,
        requester_name: &str,
        target_uuid: &str,
        kind: TpaKind,
        now_ms: i64,
        expiry_seconds: u32,
    ) -> Result<(), String> {
        if requester_uuid == target_uuid {
            return Err("You cannot send a teleport request to yourself.".to_string());
        }
        if let Some(target) = self.players.get(target_uuid) {
            if !target.tpa_toggle {
                return Err("That player is not accepting teleport requests.".to_string());
            }
            if target.ignored.contains(requester_uuid) {
                return Err("That player is ignoring you.".to_string());
            }
        }
        let req = TpaRequest {
            requester_uuid: requester_uuid.to_string(),
            requester_name: requester_name.to_string(),
            target_uuid: target_uuid.to_string(),
            kind,
            created_ms: now_ms,
            expires_ms: now_ms.saturating_add(i64::from(expiry_seconds) * 1000),
        };
        self.tpa_requests.insert(target_uuid.to_string(), req);
        Ok(())
    }

    pub fn take_tpa(&mut self, target_uuid: &str, now_ms: i64) -> Option<TpaRequest> {
        let req = self.tpa_requests.remove(target_uuid)?;
        if now_ms > req.expires_ms {
            None
        } else {
            Some(req)
        }
    }

    pub fn expire_tpa(&mut self, now_ms: i64) -> Vec<TpaRequest> {
        let mut expired = Vec::new();
        self.tpa_requests.retain(|_, req| {
            if now_ms > req.expires_ms {
                expired.push(req.clone());
                false
            } else {
                true
            }
        });
        expired
    }

    pub fn has_pending_teleports(&self) -> bool {
        !self.pending_teleports.is_empty()
    }

    pub fn queue_teleport(&mut self, pending: PendingTeleport) {
        self.pending_teleports
            .insert(pending.player_uuid.clone(), pending);
    }

    pub fn cancel_teleport_if_moved(
        &mut self,
        uuid: &str,
        current: &SavedLocation,
        max_dist: f64,
    ) -> Option<PendingTeleport> {
        let max_sq = max_dist * max_dist;
        let moved = self
            .pending_teleports
            .get(uuid)
            .map(|p| p.origin.distance_squared(current) > max_sq)
            .unwrap_or(false);
        if moved {
            self.pending_teleports.remove(uuid)
        } else {
            None
        }
    }

    pub fn drain_ready_teleports(&mut self, now_ms: i64) -> Vec<PendingTeleport> {
        let mut ready = Vec::new();
        self.pending_teleports.retain(|_, p| {
            if now_ms >= p.ready_ms {
                ready.push(p.clone());
                false
            } else {
                true
            }
        });
        ready
    }

    // -----------------------------------------------------------------------
    // Kits & RTP cooldowns
    // -----------------------------------------------------------------------

    pub fn kit_remaining_seconds(
        &self,
        uuid: &str,
        kit_name: &str,
        cooldown_seconds: u64,
        now_ms: i64,
    ) -> u64 {
        if cooldown_seconds == 0 {
            return 0;
        }
        let Some(p) = self.players.get(uuid) else {
            return 0;
        };
        let Some(&last_ms) = p.kit_cooldowns.get(kit_name) else {
            return 0;
        };
        let elapsed_ms = now_ms.saturating_sub(last_ms).max(0) as u64;
        let cooldown_ms = cooldown_seconds.saturating_mul(1000);
        if elapsed_ms >= cooldown_ms {
            0
        } else {
            (cooldown_ms - elapsed_ms).div_ceil(1000)
        }
    }

    pub fn record_kit_claim(&mut self, uuid: &str, kit_name: &str, now_ms: i64) {
        if let Some(p) = self.players.get_mut(uuid) {
            p.kit_cooldowns.insert(kit_name.to_string(), now_ms);
            self.dirty = true;
        }
    }

    pub fn rtp_remaining_seconds(&self, uuid: &str, cooldown_seconds: u32, now_ms: i64) -> u64 {
        if cooldown_seconds == 0 {
            return 0;
        }
        let Some(p) = self.players.get(uuid) else {
            return 0;
        };
        if p.rtp_last_ms <= 0 {
            return 0;
        }
        let elapsed_ms = now_ms.saturating_sub(p.rtp_last_ms).max(0) as u64;
        let cooldown_ms = u64::from(cooldown_seconds) * 1000;
        if elapsed_ms >= cooldown_ms {
            0
        } else {
            (cooldown_ms - elapsed_ms).div_ceil(1000)
        }
    }

    pub fn record_rtp(&mut self, uuid: &str, now_ms: i64) {
        if let Some(p) = self.players.get_mut(uuid) {
            p.rtp_last_ms = now_ms;
            self.dirty = true;
        }
    }

    // -----------------------------------------------------------------------
    // Economy
    // -----------------------------------------------------------------------

    pub fn balance(&self, uuid: &str, cfg: &BasicsConfig) -> i64 {
        self.players
            .get(uuid)
            .map(|p| p.balance_cents)
            .unwrap_or(cfg.economy.starting_balance_cents)
    }

    pub fn eco_give(
        &mut self,
        uuid: &str,
        amount_cents: i64,
        cfg: &BasicsConfig,
    ) -> Result<i64, String> {
        let p = self
            .players
            .get_mut(uuid)
            .ok_or_else(|| "Unknown player.".to_string())?;
        let next = checked_deposit(p.balance_cents, amount_cents, &cfg.economy)?;
        p.balance_cents = next;
        self.dirty = true;
        Ok(next)
    }

    pub fn eco_take(&mut self, uuid: &str, amount_cents: i64) -> Result<i64, String> {
        let p = self
            .players
            .get_mut(uuid)
            .ok_or_else(|| "Unknown player.".to_string())?;
        let next = checked_withdraw(p.balance_cents, amount_cents)?;
        p.balance_cents = next;
        self.dirty = true;
        Ok(next)
    }

    pub fn eco_set(
        &mut self,
        uuid: &str,
        amount_cents: i64,
        cfg: &BasicsConfig,
    ) -> Result<i64, String> {
        let p = self
            .players
            .get_mut(uuid)
            .ok_or_else(|| "Unknown player.".to_string())?;
        let next = checked_set(amount_cents, &cfg.economy)?;
        p.balance_cents = next;
        self.dirty = true;
        Ok(next)
    }

    pub fn eco_reset(&mut self, uuid: &str, cfg: &BasicsConfig) -> Result<i64, String> {
        self.eco_set(uuid, cfg.economy.starting_balance_cents, cfg)
    }

    pub fn eco_pay(
        &mut self,
        from_uuid: &str,
        to_uuid: &str,
        amount_cents: i64,
        cfg: &BasicsConfig,
    ) -> Result<(i64, i64), String> {
        if from_uuid == to_uuid {
            return Err("You cannot pay yourself.".to_string());
        }
        if amount_cents < cfg.economy.min_pay_cents {
            return Err("Payment amount is below the minimum.".to_string());
        }
        let from_bal = self
            .players
            .get(from_uuid)
            .ok_or_else(|| "Sender account not found.".to_string())?
            .balance_cents;
        let to_bal = self
            .players
            .get(to_uuid)
            .ok_or_else(|| "Recipient account not found.".to_string())?
            .balance_cents;

        let new_from = checked_withdraw(from_bal, amount_cents)?;
        let new_to = checked_deposit(to_bal, amount_cents, &cfg.economy)?;

        self.players.get_mut(from_uuid).unwrap().balance_cents = new_from;
        self.players.get_mut(to_uuid).unwrap().balance_cents = new_to;
        self.dirty = true;
        Ok((new_from, new_to))
    }

    pub fn baltop(&self, page: usize, page_size: usize) -> (Vec<BalanceEntry>, usize, usize, i64) {
        let entries: Vec<BalanceEntry> = self
            .players
            .iter()
            .map(|(uuid, p)| BalanceEntry {
                uuid: uuid.clone(),
                name: if p.name.is_empty() {
                    uuid.clone()
                } else {
                    p.name.clone()
                },
                balance_cents: p.balance_cents,
            })
            .collect();
        paginate_baltop(entries, page, page_size)
    }
}

/// Validate a home or warp identifier (1..=32 ASCII alphanumeric, `_`, or `-`).
pub fn sanitize_identifier(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err("Name must be 1 to 32 characters long.".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Name may only contain letters, numbers, '_' and '-'.".to_string());
    }
    Ok(trimmed)
}

/// Validate a nickname string (strip MiniMessage/section tags when checking visible length).
pub fn validate_nick(raw: &str, max_len: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Nickname cannot be empty.".to_string());
    }
    if trimmed.len() > max_len.saturating_mul(3) {
        return Err("Nickname is too long.".to_string());
    }
    let visible = strip_formatting_len(trimmed);
    if visible == 0 || visible > max_len {
        return Err(format!("Nickname must be 1 to {max_len} visible characters."));
    }
    Ok(trimmed.to_string())
}

fn strip_formatting_len(s: &str) -> usize {
    let mut count = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' || c == '§' {
            let _ = chars.next();
            continue;
        }
        count += 1;
    }
    count
}

/// Sample a deterministic `(x, z)` inside an annulus `[min_r, max_r]` around `(center_x, center_z)`,
/// clamped to stay inside the world border half-size `border_half`.
pub fn sample_rtp_coords(
    center_x: f64,
    center_z: f64,
    border_half: f64,
    min_radius: i32,
    max_radius: i32,
    rng_angle: u64,
    rng_dist: u64,
) -> (i32, i32) {
    let effective_max = (border_half - 16.0).max(16.0).min(f64::from(max_radius.max(16)));
    let effective_min = f64::from(min_radius.max(0)).min(effective_max);

    let angle = ((rng_angle as f64) / (u64::MAX as f64)) * std::f64::consts::TAU;
    let u = (rng_dist as f64) / (u64::MAX as f64);
    let r_sq = effective_min * effective_min
        + u * (effective_max * effective_max - effective_min * effective_min);
    let radius = r_sq.sqrt();

    let x = (center_x + radius * angle.cos()).round() as i32;
    let z = (center_z + radius * angle.sin()).round() as i32;
    (x, z)
}

/// Format a duration in seconds as `1h 2m 3s` / `45s`.
pub fn format_duration(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(format!("{days}d"));
    }
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if mins > 0 {
        parts.push(format!("{mins}m"));
    }
    if rem > 0 || parts.is_empty() {
        parts.push(format!("{rem}s"));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(x: f64, y: f64, z: f64) -> SavedLocation {
        SavedLocation {
            world: "minecraft:overworld".to_string(),
            x,
            y,
            z,
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    #[test]
    fn homes_respect_limits_and_overwrite() {
        let cfg = BasicsConfig::default();
        let mut store = BasicsStore::new();
        assert!(store.ensure_player("u1", "Alice", 1000, &cfg));
        assert!(!store.ensure_player("u1", "Alice", 2000, &cfg));

        store.set_home("u1", "base", loc(1.0, 64.0, 2.0), 2).unwrap();
        store.set_home("u1", "mine", loc(10.0, 12.0, 20.0), 2).unwrap();
        // Overwriting existing home succeeds even at limit
        store.set_home("u1", "base", loc(5.0, 64.0, 5.0), 2).unwrap();
        // Third distinct home rejected
        assert!(store.set_home("u1", "farm", loc(0.0, 64.0, 0.0), 2).is_err());
        assert_eq!(store.home_names("u1"), vec!["base", "mine"]);
        assert!(store.del_home("u1", "mine"));
        assert!(!store.del_home("u1", "mine"));
    }

    #[test]
    fn group_home_limit_resolution() {
        let cfg = BasicsConfig::default();
        assert_eq!(BasicsStore::resolve_home_limit(&cfg, Some("vip"), None), 10);
        assert_eq!(BasicsStore::resolve_home_limit(&cfg, Some("unknown"), None), 3);
        assert_eq!(BasicsStore::resolve_home_limit(&cfg, Some("vip"), Some(50)), 50);
    }

    #[test]
    fn warps_and_spawn_persistence_roundtrip() {
        let cfg = BasicsConfig::default();
        let mut store = BasicsStore::new();
        store.ensure_player("u1", "Alice", 1000, &cfg);
        store.set_spawn(loc(0.5, 65.0, 0.5));
        store.set_warp("shop", loc(100.0, 64.0, -50.0)).unwrap();
        store.set_home("u1", "home", loc(12.0, 70.0, 34.0), 3).unwrap();

        let server_yaml = store.save_server_yaml();
        let players_yaml = store.save_players_yaml();

        let mut loaded = BasicsStore::new();
        loaded.load_server_yaml(&server_yaml).unwrap();
        loaded.load_players_yaml(&players_yaml).unwrap();

        assert_eq!(loaded.spawn(), store.spawn());
        assert_eq!(loaded.warp("shop"), store.warp("shop"));
        assert_eq!(loaded.home("u1", "home"), store.home("u1", "home"));
        assert_eq!(loaded.resolve_uuid_by_name("alice"), Some("u1"));
    }

    #[test]
    fn tpa_lifecycle_and_toggle_and_ignore() {
        let cfg = BasicsConfig::default();
        let mut store = BasicsStore::new();
        store.ensure_player("u1", "Alice", 1000, &cfg);
        store.ensure_player("u2", "Bob", 1000, &cfg);

        store
            .create_tpa("u1", "Alice", "u2", TpaKind::ToTarget, 1000, 60)
            .unwrap();
        let expired = store.expire_tpa(50_000);
        assert!(expired.is_empty());
        let req = store.take_tpa("u2", 50_000).unwrap();
        assert_eq!(req.requester_uuid, "u1");

        // Expiry check
        store
            .create_tpa("u1", "Alice", "u2", TpaKind::HereToRequester, 1000, 10)
            .unwrap();
        assert!(store.take_tpa("u2", 12_000).is_none());

        // Toggle blocks requests
        store.player_mut("u2").unwrap().tpa_toggle = false;
        assert!(
            store
                .create_tpa("u1", "Alice", "u2", TpaKind::ToTarget, 20_000, 60)
                .is_err()
        );
    }

    #[test]
    fn warmup_cancels_on_move_and_drains_when_ready() {
        let mut store = BasicsStore::new();
        store.queue_teleport(PendingTeleport {
            player_uuid: "u1".into(),
            destination: loc(100.0, 64.0, 100.0),
            origin: loc(0.0, 64.0, 0.0),
            ready_ms: 5000,
            label: "spawn".into(),
        });
        assert!(store.has_pending_teleports());
        // Small jitter does not cancel
        assert!(store.cancel_teleport_if_moved("u1", &loc(0.2, 64.0, 0.2), 0.5).is_none());
        // Larger move cancels
        assert!(store.cancel_teleport_if_moved("u1", &loc(1.0, 64.0, 0.0), 0.5).is_some());
        assert!(!store.has_pending_teleports());

        store.queue_teleport(PendingTeleport {
            player_uuid: "u2".into(),
            destination: loc(50.0, 64.0, 50.0),
            origin: loc(0.0, 64.0, 0.0),
            ready_ms: 5000,
            label: "home".into(),
        });
        assert!(store.drain_ready_teleports(4999).is_empty());
        let ready = store.drain_ready_teleports(5000);
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].player_uuid, "u2");
    }

    #[test]
    fn economy_pay_and_cooldowns() {
        let cfg = BasicsConfig::default();
        let mut store = BasicsStore::new();
        store.ensure_player("u1", "Alice", 1000, &cfg);
        store.ensure_player("u2", "Bob", 1000, &cfg);

        let (from_b, to_b) = store.eco_pay("u1", "u2", 2500, &cfg).unwrap();
        assert_eq!(from_b, 7500);
        assert_eq!(to_b, 12500);
        assert!(store.eco_pay("u1", "u2", 99_999, &cfg).is_err());

        store.record_kit_claim("u1", "starter", 10_000);
        assert_eq!(store.kit_remaining_seconds("u1", "starter", 60, 40_000), 30);
        assert_eq!(store.kit_remaining_seconds("u1", "starter", 60, 70_000), 0);

        store.record_rtp("u1", 10_000);
        assert_eq!(store.rtp_remaining_seconds("u1", 300, 110_000), 200);
    }

    #[test]
    fn rtp_sampling_stays_within_border_and_annulus() {
        for i in 0u64..100 {
            let (x, z) = sample_rtp_coords(
                0.0,
                0.0,
                500.0,
                100,
                2000,
                i.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                i.wrapping_mul(0xBF58_476D_1CE4_E5B9),
            );
            let dist = ((x as f64).powi(2) + (z as f64).powi(2)).sqrt();
            assert!(dist >= 98.0 && dist <= 486.0, "dist={dist} out of bounds");
        }
    }

    #[test]
    fn nick_validation_and_duration_format() {
        assert!(validate_nick("&aCoolName", 16).is_ok());
        assert!(validate_nick("", 16).is_err());
        assert!(validate_nick("TooLongNicknameHere", 8).is_err());
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(3661), "1h 1m 1s");
    }
}
