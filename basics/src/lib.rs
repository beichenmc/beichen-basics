#![forbid(unsafe_code)]
//! `basics` — Independent Rust/WASM server essentials plugin for BeichenMC.
//!
//! Modular EssentialsX-compatible command suite (`essentials.*` and `basics.*` permissions):
//! - Homes, Warps, Spawn, TPA/TPAHere (with expiry + warmup + cancel-on-move), Back, RTP
//! - Messaging (`/msg`, `/r`, `/ignore`, `/socialspy`), `/nick`, `/afk`, `/broadcast`, MOTD/Join/Quit
//! - Kits with per-kit cooldowns, Utilities (`/fly`, `/god`, `/heal`, `/feed`, `/gamemode`,
//!   `/enderchest`, `/craft`, `/trash`, `/hat`, `/seen`, `/whois`)
//! - Optional overflow-safe fixed-point economy (`/balance`, `/pay`, `/baltop`, `/eco`)
//!
//! Performance gate (50+ players, 20.0 TPS):
//! - `EventKind::PlayerMove` is muted via `events::set_listening` whenever 0 teleport warmups
//!   are pending (0.000 ms/tick idle overhead).
//! - `EventKind::EntityDamage` is muted whenever 0 online players have `/god` enabled.
//! - `EventKind::GuiClick` and `EventKind::MenuClose` are muted whenever 0 plugin GUIs are open.
//! - All lookups are O(1) HashMap / O(log N) BTreeMap; persistence flushes on a periodic timer.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use basics_core::config::BasicsConfig;
use basics_core::economy::{format_cents, parse_amount_cents};
use basics_core::model::{PendingTeleport, SavedLocation, TpaKind};
use basics_core::store::{
    BasicsStore, format_duration, sample_rtp_coords, validate_nick,
};
use beichen_plugin_bindings::Guest;
use beichen_plugin_bindings::bindings;
use beichen_plugin_bindings::bindings::beichenmc::plugin::commands::{CommandSender, SenderKind};
use beichen_plugin_bindings::bindings::beichenmc::plugin::events::{
    self, EntityRef, Event, EventKind, GuiClickResult,
};
use beichen_plugin_bindings::bindings::beichenmc::plugin::types::{
    BlockPos, ChatTarget, Flight, GameMode, GuiItem, Location, Priority, Vec3,
};
use beichen_plugin_bindings::bindings::beichenmc::plugin::{
    clock, extras, gui, inventory, log, player, scheduler, server, storage, world,
};
use parking_lot::Mutex;

const CONFIG_FILE: &str = "config.yml";
const SERVER_FILE: &str = "server.yml";
const PLAYERS_FILE: &str = "players.yml";

const HOUSEKEEPING_PERIOD_TICKS: u32 = 100; // 5 seconds
const WARMUP_PERIOD_TICKS: u32 = 10; // 0.5 seconds

#[derive(Debug, Clone)]
enum OpenGuiKind {
    EnderChest { target_uuid: String },
    Trash,
    Workbench,
}

#[derive(Debug, Default)]
struct Handlers {
    player_join: u32,
    player_quit: u32,
    player_death: u32,
    player_respawn: u32,
    player_move: u32,
    entity_damage: u32,
    async_chat: u32,
    gui_click: u32,
    menu_close: u32,
}

struct Runtime {
    config: BasicsConfig,
    store: BasicsStore,
    handlers: Handlers,
    /// Online player UUID -> last activity timestamp (ms) for AFK tracking.
    last_activity_ms: HashMap<String, i64>,
    /// Online player UUID -> last sampled position for passive AFK movement detection.
    last_sampled_pos: HashMap<String, (String, i32, i32, i32)>,
    /// Online player UUIDs currently marked AFK.
    afk_players: HashSet<String>,
    /// Online player UUIDs with `/god` active.
    god_players: HashSet<String>,
    /// Player UUID -> last private-message partner UUID (for `/r`).
    last_reply_partner: HashMap<String, String>,
    /// Player UUID -> currently open plugin GUI.
    open_guis: HashMap<String, OpenGuiKind>,
    /// Scheduled task IDs.
    housekeeping_task: u32,
    warmup_task: Option<u32>,
    /// One-shot deferred fly/god restore tasks (`task_id -> player_uuid`) so first-time
    /// non-op joins waiting on async permissions still restore persisted fly/god.
    pending_perm_restores: HashMap<u32, String>,
    last_save_ms: i64,
}

const JOIN_PERM_RETRY_TICKS: u32 = 10;

static RUNTIME: LazyLock<Mutex<Option<Runtime>>> = LazyLock::new(|| Mutex::new(None));

// ---------------------------------------------------------------------------
// Formatting & Permission Helpers
// ---------------------------------------------------------------------------

fn mm_json(mm: &str) -> String {
    beichen_plugin_fmt::minimessage_to_json(mm)
}

fn send_mm(target: &ChatTarget, mm: &str) {
    server::send_chat(target, &mm_json(mm));
}

fn sender_target(sender: &CommandSender) -> ChatTarget {
    match sender.kind {
        SenderKind::Player => match &sender.player {
            Some(uid) => ChatTarget::Player(uid.clone()),
            None => ChatTarget::Console,
        },
        SenderKind::Console => ChatTarget::Console,
    }
}

fn escape_mm(input: &str) -> String {
    input.replace('<', "\\<")
}

/// Checks both `basics.<node>` and `essentials.<node>` for drop-in permission compatibility.
fn has_perm(sender: &CommandSender, node: &str) -> bool {
    if sender.kind == SenderKind::Console {
        return true;
    }
    let Some(uid) = sender.player.as_deref() else {
        return false;
    };
    has_perm_uid(uid, node)
}

fn has_perm_uid(uid: &str, node: &str) -> bool {
    player::has_permission(uid, &format!("basics.{node}"))
        || player::has_permission(uid, &format!("essentials.{node}"))
        || player::has_permission(uid, "basics.*")
        || player::has_permission(uid, "essentials.*")
}

fn require_player<'a>(sender: &'a CommandSender, prefix: &str) -> Option<&'a str> {
    if sender.kind != SenderKind::Player {
        send_mm(
            &ChatTarget::Console,
            &format!("{prefix}<red>This command can only be used by players.</red>"),
        );
        return None;
    }
    sender.player.as_deref()
}

fn loc_to_saved(loc: &Location) -> SavedLocation {
    SavedLocation {
        world: loc.world.clone(),
        x: loc.pos.x,
        y: loc.pos.y,
        z: loc.pos.z,
        yaw: loc.yaw,
        pitch: loc.pitch,
    }
}

fn saved_to_loc(loc: &SavedLocation) -> Location {
    Location {
        world: loc.world.clone(),
        pos: Vec3 {
            x: loc.x,
            y: loc.y,
            z: loc.z,
        },
        yaw: loc.yaw,
        pitch: loc.pitch,
    }
}

/// Convert legacy `&` color codes into MiniMessage-friendly text for `/nick`.
fn legacy_to_mm(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' || c == '§' {
            if let Some(&code) = chars.peek() {
                let tag = match code.to_ascii_lowercase() {
                    '0' => Some("<black>"),
                    '1' => Some("<dark_blue>"),
                    '2' => Some("<dark_green>"),
                    '3' => Some("<dark_aqua>"),
                    '4' => Some("<dark_red>"),
                    '5' => Some("<dark_purple>"),
                    '6' => Some("<gold>"),
                    '7' => Some("<gray>"),
                    '8' => Some("<dark_gray>"),
                    '9' => Some("<blue>"),
                    'a' => Some("<green>"),
                    'b' => Some("<aqua>"),
                    'c' => Some("<red>"),
                    'd' => Some("<light_purple>"),
                    'e' => Some("<yellow>"),
                    'f' => Some("<white>"),
                    'l' => Some("<bold>"),
                    'o' => Some("<italic>"),
                    'n' => Some("<underlined>"),
                    'm' => Some("<strikethrough>"),
                    'k' => Some("<obfuscated>"),
                    'r' => Some("<reset>"),
                    _ => None,
                };
                if let Some(t) = tag {
                    chars.next();
                    out.push_str(t);
                    continue;
                }
            }
        }
        if c == '<' {
            out.push_str("\\<");
        } else {
            out.push(c);
        }
    }
    out
}

fn is_safe_standing_block(state: &str) -> bool {
    let base = state.split('[').next().unwrap_or(state);
    !matches!(
        base,
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:water"
            | "minecraft:lava"
            | "minecraft:fire"
            | "minecraft:soul_fire"
            | "minecraft:cactus"
            | "minecraft:magma_block"
            | "minecraft:sweet_berry_bush"
            | "minecraft:powder_snow"
            | "minecraft:campfire"
            | "minecraft:soul_campfire"
    )
}

fn is_passable_block(state: &str) -> bool {
    let base = state.split('[').next().unwrap_or(state);
    matches!(
        base,
        "minecraft:air"
            | "minecraft:cave_air"
            | "minecraft:void_air"
            | "minecraft:short_grass"
            | "minecraft:tall_grass"
            | "minecraft:snow"
    )
}

// ---------------------------------------------------------------------------
// Runtime Methods
// ---------------------------------------------------------------------------

impl Runtime {
    fn sync_dynamic_listeners(&mut self) {
        let need_move = self.store.has_pending_teleports();
        events::set_listening(EventKind::PlayerMove, need_move);
        if need_move && self.warmup_task.is_none() {
            self.warmup_task = Some(scheduler::run_task_timer(
                WARMUP_PERIOD_TICKS,
                WARMUP_PERIOD_TICKS,
            ));
        } else if !need_move {
            if let Some(tid) = self.warmup_task.take() {
                scheduler::cancel_task(tid);
            }
        }

        let need_damage = !self.god_players.is_empty();
        events::set_listening(EventKind::EntityDamage, need_damage);

        let need_gui = !self.open_guis.is_empty();
        events::set_listening(EventKind::GuiClick, need_gui);
        events::set_listening(EventKind::MenuClose, need_gui);
    }

    fn save_if_dirty(&mut self, force: bool) {
        if !self.store.dirty && !force {
            return;
        }
        let server_yaml = self.store.save_server_yaml();
        let players_yaml = self.store.save_players_yaml();
        let _ = storage::write_file(SERVER_FILE, server_yaml.as_bytes());
        let _ = storage::write_file(PLAYERS_FILE, players_yaml.as_bytes());
        self.store.dirty = false;
        self.last_save_ms = clock::now_millis();
    }

    fn touch_activity(&mut self, uid: &str, name: &str) {
        let now = clock::now_millis();
        self.last_activity_ms.insert(uid.to_string(), now);
        if self.afk_players.remove(uid) && self.config.afk.broadcast_afk {
            send_mm(
                &ChatTarget::All,
                &format!(
                    "{}<gray>{} is no longer AFK.</gray>",
                    self.config.messages.prefix,
                    escape_mm(name)
                ),
            );
        }
    }

    fn initiate_teleport(
        &mut self,
        uid: &str,
        destination: SavedLocation,
        warmup_secs: u32,
        label: &str,
    ) {
        let prefix = self.config.messages.prefix.clone();
        let bypass = has_perm_uid(uid, "teleport.cooldown.bypass")
            || has_perm_uid(uid, "teleport.timer.bypass");
        let delay = if bypass { 0 } else { warmup_secs };

        if delay == 0 {
            if let Some(cur) = player::position(uid) {
                self.store.set_back(uid, loc_to_saved(&cur));
            }
            if player::teleport_in(uid, &saved_to_loc(&destination)) {
                send_mm(
                    &ChatTarget::Player(uid.to_string()),
                    &format!("{prefix}<green>Teleported to <white>{label}</white>.</green>"),
                );
            } else {
                send_mm(
                    &ChatTarget::Player(uid.to_string()),
                    &format!("{prefix}<red>Teleport failed (target world unavailable).</red>"),
                );
            }
            return;
        }

        let Some(cur) = player::position(uid) else {
            return;
        };
        let now = clock::now_millis();
        self.store.queue_teleport(PendingTeleport {
            player_uuid: uid.to_string(),
            destination,
            origin: loc_to_saved(&cur),
            ready_ms: now + i64::from(delay) * 1000,
            label: label.to_string(),
        });
        self.sync_dynamic_listeners();
        send_mm(
            &ChatTarget::Player(uid.to_string()),
            &format!(
                "{prefix}<yellow>Teleporting to <white>{label}</white> in <white>{delay}s</white>. Do not move!</yellow>"
            ),
        );
    }

    fn resolve_explicit_home_limit(&self, uid: &str) -> Option<usize> {
        if has_perm_uid(uid, "sethome.multiple.unlimited") {
            return Some(1000);
        }
        // Check common numeric permission nodes descending.
        for n in [100usize, 50, 25, 20, 15, 10, 8, 5, 4, 3, 2, 1] {
            if player::explicit_permission(uid, &format!("basics.sethome.multiple.{n}"))
                == Some(true)
                || player::explicit_permission(uid, &format!("essentials.sethome.multiple.{n}"))
                    == Some(true)
            {
                return Some(n);
            }
        }
        None
    }

    fn resolve_target_uuid(&self, query: &str) -> Option<(String, String)> {
        if let Some(info) = server::get_player_info(query) {
            return Some((info.uuid, info.name));
        }
        if let Some(uid) = self.store.resolve_uuid_by_name(query) {
            let name = self
                .store
                .player(uid)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| query.to_string());
            return Some((uid.to_string(), name));
        }
        player::offline_player(query)
    }

    fn find_safe_rtp(&self, world_id: &str) -> Option<SavedLocation> {
        let border = world::get_world_border(world_id);
        let half = (border.size * 0.5).max(32.0);
        let min_r = self.config.rtp.min_radius;
        let max_r = self.config.rtp.max_radius;

        for _ in 0..self.config.rtp.max_attempts.max(1) {
            let r1 = extras::rng_u64();
            let r2 = extras::rng_u64();
            let (x, z) = sample_rtp_coords(
                border.center_x,
                border.center_z,
                half,
                min_r,
                max_r,
                r1,
                r2,
            );
            if let Some(ground) = world::ground_at(world_id, x, z) {
                let gy = ground.y.floor() as i32;
                let below = world::get_block(
                    world_id,
                    BlockPos {
                        x,
                        y: gy - 1,
                        z,
                    },
                );
                let feet = world::get_block(world_id, BlockPos { x, y: gy, z });
                let head = world::get_block(
                    world_id,
                    BlockPos {
                        x,
                        y: gy + 1,
                        z,
                    },
                );
                if is_safe_standing_block(&below)
                    && is_passable_block(&feet)
                    && is_passable_block(&head)
                {
                    return Some(SavedLocation {
                        world: world_id.to_string(),
                        x: f64::from(x) + 0.5,
                        y: ground.y,
                        z: f64::from(z) + 0.5,
                        yaw: 0.0,
                        pitch: 0.0,
                    });
                }
            }
        }
        None
    }
}

fn load_config() -> BasicsConfig {
    match storage::read_config(CONFIG_FILE) {
        Some(text) => BasicsConfig::from_yaml(&text).unwrap_or_default(),
        None => {
            let cfg = BasicsConfig::default();
            let _ = storage::write_file(CONFIG_FILE, cfg.to_yaml().as_bytes());
            cfg
        }
    }
}

fn load_store() -> BasicsStore {
    let mut store = BasicsStore::new();
    if let Some(bytes) = storage::read_file(SERVER_FILE) {
        if let Ok(s) = std::str::from_utf8(&bytes) {
            let _ = store.load_server_yaml(s);
        }
    }
    if let Some(bytes) = storage::read_file(PLAYERS_FILE) {
        if let Ok(s) = std::str::from_utf8(&bytes) {
            let _ = store.load_players_yaml(s);
        }
    }
    store.dirty = false;
    store
}

// ---------------------------------------------------------------------------
// Command Dispatch
// ---------------------------------------------------------------------------

impl Runtime {
    fn handle_command(&mut self, sender: &CommandSender, label: &str, args: &[String]) -> bool {
        let cmd = label.to_ascii_lowercase();
        let target = sender_target(sender);
        let prefix = self.config.messages.prefix.clone();

        if let Some(uid) = sender.player.as_deref() {
            self.touch_activity(uid, &sender.name);
        }

        match cmd.as_str() {
            // --- Admin reload/status ---
            "basics" => {
                if !has_perm(sender, "admin") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("reload") => {
                        self.config = load_config();
                        send_mm(
                            &target,
                            &format!("{prefix}<green>Configuration reloaded.</green>"),
                        );
                    }
                    _ => {
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<yellow>BeichenMC Basics</yellow> <gray>| Players stored: <white>{}</white>, Warps: <white>{}</white>. Use <yellow>/basics reload</yellow>.</gray>",
                                self.store.players.len(),
                                self.store.server.warps.len()
                            ),
                        );
                    }
                }
                true
            }

            // --- Spawn ---
            "setspawn" => {
                if !self.config.modules.spawn {
                    send_mm(&target, &format!("{prefix}<red>Spawn module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "setspawn") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                if let Some(loc) = player::position(uid) {
                    self.store.set_spawn(loc_to_saved(&loc));
                    world::set_spawn_location(
                        &loc.world,
                        BlockPos {
                            x: loc.pos.x.floor() as i32,
                            y: loc.pos.y.floor() as i32,
                            z: loc.pos.z.floor() as i32,
                        },
                    );
                    self.save_if_dirty(false);
                    send_mm(&target, &format!("{prefix}<green>Spawn location updated.</green>"));
                }
                true
            }
            "spawn" => {
                if !self.config.modules.spawn {
                    send_mm(&target, &format!("{prefix}<red>Spawn module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "spawn") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(spawn) = self.store.spawn().cloned() else {
                    send_mm(&target, &format!("{prefix}<red>Spawn has not been set yet.</red>"));
                    return true;
                };
                let warmup = self.config.spawn.warmup_seconds;
                self.initiate_teleport(uid, spawn, warmup, "spawn");
                true
            }

            // --- Homes ---
            "sethome" => {
                if !self.config.modules.homes {
                    send_mm(&target, &format!("{prefix}<red>Homes module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "sethome") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let name = args.first().map(String::as_str).unwrap_or("home");
                let Some(loc) = player::position(uid) else {
                    return true;
                };
                let group = player::primary_group(uid);
                let explicit = self.resolve_explicit_home_limit(uid);
                let limit =
                    BasicsStore::resolve_home_limit(&self.config, group.as_deref(), explicit);
                match self.store.set_home(uid, name, loc_to_saved(&loc), limit) {
                    Ok(key) => {
                        send_mm(
                            &target,
                            &format!("{prefix}<green>Home <white>{key}</white> saved.</green>"),
                        );
                    }
                    Err(e) => send_mm(&target, &format!("{prefix}<red>{e}</red>")),
                }
                true
            }
            "home" => {
                if !self.config.modules.homes {
                    send_mm(&target, &format!("{prefix}<red>Homes module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "home") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let name = args.first().map(String::as_str).unwrap_or("home");
                let Some(dest) = self.store.home(uid, name).cloned() else {
                    let homes = self.store.home_names(uid);
                    if homes.is_empty() {
                        send_mm(
                            &target,
                            &format!("{prefix}<red>You have no homes set. Use <yellow>/sethome</yellow>.</red>"),
                        );
                    } else {
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<red>Home not found.</red> <gray>Your homes: <white>{}</white></gray>",
                                homes.join(", ")
                            ),
                        );
                    }
                    return true;
                };
                let warmup = self.config.homes.warmup_seconds;
                self.initiate_teleport(uid, dest, warmup, &format!("home '{name}'"));
                true
            }
            "delhome" => {
                if !self.config.modules.homes {
                    send_mm(&target, &format!("{prefix}<red>Homes module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "delhome") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(name) = args.first().map(String::as_str) else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /delhome <name></yellow>"));
                    return true;
                };
                if self.store.del_home(uid, name) {
                    send_mm(
                        &target,
                        &format!("{prefix}<green>Deleted home <white>{name}</white>.</green>"),
                    );
                } else {
                    send_mm(&target, &format!("{prefix}<red>Home '{name}' not found.</red>"));
                }
                true
            }
            "homes" => {
                if !self.config.modules.homes {
                    send_mm(&target, &format!("{prefix}<red>Homes module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "home") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let homes = self.store.home_names(uid);
                if homes.is_empty() {
                    send_mm(&target, &format!("{prefix}<gray>You have no homes set.</gray>"));
                } else {
                    send_mm(
                        &target,
                        &format!(
                            "{prefix}<yellow>Homes ({}):</yellow> <white>{}</white>",
                            homes.len(),
                            homes.join(", ")
                        ),
                    );
                }
                true
            }

            // --- Warps ---
            "setwarp" => {
                if !self.config.modules.warps {
                    send_mm(&target, &format!("{prefix}<red>Warps module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "setwarp") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(name) = args.first().map(String::as_str) else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /setwarp <name></yellow>"));
                    return true;
                };
                let Some(loc) = player::position(uid) else {
                    return true;
                };
                match self.store.set_warp(name, loc_to_saved(&loc)) {
                    Ok(key) => {
                        self.save_if_dirty(false);
                        send_mm(
                            &target,
                            &format!("{prefix}<green>Warp <white>{key}</white> saved.</green>"),
                        );
                    }
                    Err(e) => send_mm(&target, &format!("{prefix}<red>{e}</red>")),
                }
                true
            }
            "warp" => {
                if !self.config.modules.warps {
                    send_mm(&target, &format!("{prefix}<red>Warps module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "warp") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(name) = args.first().map(String::as_str) else {
                    let warps = self.store.warp_names();
                    send_mm(
                        &target,
                        &format!(
                            "{prefix}<yellow>Warps:</yellow> <white>{}</white>",
                            if warps.is_empty() {
                                "(none)".to_string()
                            } else {
                                warps.join(", ")
                            }
                        ),
                    );
                    return true;
                };
                if self.config.warps.per_warp_permission
                    && !has_perm(sender, &format!("warps.{}", name.to_ascii_lowercase()))
                    && !has_perm(sender, "warps.*")
                {
                    send_mm(&target, &format!("{prefix}<red>No permission for warp '{name}'.</red>"));
                    return true;
                }
                let Some(dest) = self.store.warp(name).cloned() else {
                    send_mm(&target, &format!("{prefix}<red>Warp '{name}' does not exist.</red>"));
                    return true;
                };
                let warmup = self.config.warps.warmup_seconds;
                self.initiate_teleport(uid, dest, warmup, &format!("warp '{name}'"));
                true
            }
            "delwarp" => {
                if !self.config.modules.warps {
                    send_mm(&target, &format!("{prefix}<red>Warps module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "delwarp") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(name) = args.first().map(String::as_str) else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /delwarp <name></yellow>"));
                    return true;
                };
                if self.store.del_warp(name) {
                    self.save_if_dirty(false);
                    send_mm(
                        &target,
                        &format!("{prefix}<green>Deleted warp <white>{name}</white>.</green>"),
                    );
                } else {
                    send_mm(&target, &format!("{prefix}<red>Warp '{name}' not found.</red>"));
                }
                true
            }
            "warps" => {
                if !self.config.modules.warps {
                    send_mm(&target, &format!("{prefix}<red>Warps module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "warp") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let warps = self.store.warp_names();
                send_mm(
                    &target,
                    &format!(
                        "{prefix}<yellow>Warps ({}):</yellow> <white>{}</white>",
                        warps.len(),
                        if warps.is_empty() {
                            "(none)".to_string()
                        } else {
                            warps.join(", ")
                        }
                    ),
                );
                true
            }

            // --- TPA ---
            "tpa" | "tpahere" => {
                if !self.config.modules.tpa {
                    send_mm(&target, &format!("{prefix}<red>TPA module is disabled.</red>"));
                    return true;
                }
                let perm = if cmd == "tpa" { "tpa" } else { "tpahere" };
                if !has_perm(sender, perm) {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(target_name) = args.first() else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /{cmd} <player></yellow>"));
                    return true;
                };
                let Some(info) = server::get_player_info(target_name) else {
                    send_mm(&target, &format!("{prefix}<red>Player not found online.</red>"));
                    return true;
                };
                let kind = if cmd == "tpa" {
                    TpaKind::ToTarget
                } else {
                    TpaKind::HereToRequester
                };
                let now = clock::now_millis();
                match self.store.create_tpa(
                    uid,
                    &sender.name,
                    &info.uuid,
                    kind,
                    now,
                    self.config.tpa.expiry_seconds,
                ) {
                    Ok(()) => {
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<green>Teleport request sent to <white>{}</white>.</green>",
                                escape_mm(&info.name)
                            ),
                        );
                        let desc = match kind {
                            TpaKind::ToTarget => "has requested to teleport to you",
                            TpaKind::HereToRequester => "has requested that you teleport to them",
                        };
                        send_mm(
                            &ChatTarget::Player(info.uuid),
                            &format!(
                                "{prefix}<yellow><white>{}</white> {desc}. Type <green>/tpaccept</green> or <red>/tpdeny</red> ({}s).</yellow>",
                                escape_mm(&sender.name),
                                self.config.tpa.expiry_seconds
                            ),
                        );
                    }
                    Err(e) => send_mm(&target, &format!("{prefix}<red>{e}</red>")),
                }
                true
            }
            "tpaccept" => {
                if !self.config.modules.tpa {
                    send_mm(&target, &format!("{prefix}<red>TPA module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "tpaccept") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let now = clock::now_millis();
                let Some(req) = self.store.take_tpa(uid, now) else {
                    send_mm(
                        &target,
                        &format!("{prefix}<red>You have no pending teleport requests.</red>"),
                    );
                    return true;
                };
                let warmup = self.config.tpa.warmup_seconds;
                match req.kind {
                    TpaKind::ToTarget => {
                        let Some(dest) = player::position(uid) else {
                            return true;
                        };
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<green>Accepted teleport request from <white>{}</white>.</green>",
                                escape_mm(&req.requester_name)
                            ),
                        );
                        self.initiate_teleport(
                            &req.requester_uuid,
                            loc_to_saved(&dest),
                            warmup,
                            &sender.name,
                        );
                    }
                    TpaKind::HereToRequester => {
                        let Some(dest) = player::position(&req.requester_uuid) else {
                            send_mm(
                                &target,
                                &format!("{prefix}<red>Requester is no longer online.</red>"),
                            );
                            return true;
                        };
                        send_mm(
                            &ChatTarget::Player(req.requester_uuid.clone()),
                            &format!(
                                "{prefix}<green><white>{}</white> accepted your teleport request.</green>",
                                escape_mm(&sender.name)
                            ),
                        );
                        self.initiate_teleport(
                            uid,
                            loc_to_saved(&dest),
                            warmup,
                            &req.requester_name,
                        );
                    }
                }
                true
            }
            "tpdeny" => {
                if !self.config.modules.tpa {
                    send_mm(&target, &format!("{prefix}<red>TPA module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "tpdeny") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let now = clock::now_millis();
                if let Some(req) = self.store.take_tpa(uid, now) {
                    send_mm(&target, &format!("{prefix}<yellow>Teleport request denied.</yellow>"));
                    send_mm(
                        &ChatTarget::Player(req.requester_uuid),
                        &format!(
                            "{prefix}<red><white>{}</white> denied your teleport request.</red>",
                            escape_mm(&sender.name)
                        ),
                    );
                } else {
                    send_mm(
                        &target,
                        &format!("{prefix}<red>You have no pending teleport requests.</red>"),
                    );
                }
                true
            }
            "tpatoggle" => {
                if !self.config.modules.tpa {
                    send_mm(&target, &format!("{prefix}<red>TPA module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "tpatoggle") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                if let Some(p) = self.store.player_mut(uid) {
                    p.tpa_toggle = !p.tpa_toggle;
                    let state = if p.tpa_toggle { "enabled" } else { "disabled" };
                    send_mm(
                        &target,
                        &format!("{prefix}<yellow>Teleport requests <white>{state}</white>.</yellow>"),
                    );
                }
                true
            }

            // --- Back & RTP ---
            "back" => {
                if !self.config.modules.back {
                    send_mm(&target, &format!("{prefix}<red>Back module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "back") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(dest) = self.store.back(uid).cloned() else {
                    send_mm(&target, &format!("{prefix}<red>No previous location recorded.</red>"));
                    return true;
                };
                let warmup = self.config.homes.warmup_seconds;
                self.initiate_teleport(uid, dest, warmup, "previous location");
                true
            }
            "rtp" => {
                if !self.config.modules.rtp {
                    send_mm(&target, &format!("{prefix}<red>RTP module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "rtp") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(world_id) = player::world_of(uid) else {
                    return true;
                };
                if !self.config.rtp.allowed_worlds.is_empty()
                    && !self
                        .config
                        .rtp
                        .allowed_worlds
                        .iter()
                        .any(|w| w == &world_id)
                {
                    send_mm(
                        &target,
                        &format!("{prefix}<red>Random teleport is not allowed in this world.</red>"),
                    );
                    return true;
                }
                let now = clock::now_millis();
                if !has_perm(sender, "rtp.bypass") {
                    let rem = self
                        .store
                        .rtp_remaining_seconds(uid, self.config.rtp.cooldown_seconds, now);
                    if rem > 0 {
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<red>RTP cooldown: wait <white>{}</white>.</red>",
                                format_duration(rem)
                            ),
                        );
                        return true;
                    }
                }
                let Some(dest) = self.find_safe_rtp(&world_id) else {
                    send_mm(
                        &target,
                        &format!("{prefix}<red>Could not find a safe random location. Please try again.</red>"),
                    );
                    return true;
                };
                self.store.record_rtp(uid, now);
                if let Some(cur) = player::position(uid) {
                    self.store.set_back(uid, loc_to_saved(&cur));
                }
                player::teleport_in(uid, &saved_to_loc(&dest));
                send_mm(
                    &target,
                    &format!(
                        "{prefix}<green>Randomly teleported to <white>{}, {}, {}</white>.</green>",
                        dest.x.floor() as i32,
                        dest.y.floor() as i32,
                        dest.z.floor() as i32
                    ),
                );
                true
            }

            // --- Messaging & Social ---
            "msg" | "w" | "tell" => {
                if !self.config.modules.messaging {
                    send_mm(&target, &format!("{prefix}<red>Messaging is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "msg") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                if args.len() < 2 {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /msg <player> <message></yellow>"));
                    return true;
                }
                let Some(info) = server::get_player_info(&args[0]) else {
                    send_mm(&target, &format!("{prefix}<red>Player not found online.</red>"));
                    return true;
                };
                let msg = args[1..].join(" ");
                self.deliver_pm(sender, &info.uuid, &info.name, &msg);
                true
            }
            "r" => {
                if !self.config.modules.messaging {
                    send_mm(&target, &format!("{prefix}<red>Messaging is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "msg") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                if args.is_empty() {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /r <message></yellow>"));
                    return true;
                }
                let Some(partner_uid) = self.last_reply_partner.get(uid).cloned() else {
                    send_mm(&target, &format!("{prefix}<red>No one to reply to.</red>"));
                    return true;
                };
                let Some(info) = server::get_player_info(&partner_uid) else {
                    send_mm(&target, &format!("{prefix}<red>That player is no longer online.</red>"));
                    return true;
                };
                let msg = args.join(" ");
                self.deliver_pm(sender, &info.uuid, &info.name, &msg);
                true
            }
            "ignore" => {
                if !self.config.modules.messaging {
                    send_mm(&target, &format!("{prefix}<red>Messaging is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "ignore") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(query) = args.first() else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /ignore <player></yellow>"));
                    return true;
                };
                let Some((other_uid, other_name)) = self.resolve_target_uuid(query) else {
                    send_mm(&target, &format!("{prefix}<red>Player not found.</red>"));
                    return true;
                };
                if other_uid == uid {
                    send_mm(&target, &format!("{prefix}<red>You cannot ignore yourself.</red>"));
                    return true;
                }
                if let Some(p) = self.store.player_mut(uid) {
                    if p.ignored.remove(&other_uid) {
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<green>No longer ignoring <white>{}</white>.</green>",
                                escape_mm(&other_name)
                            ),
                        );
                    } else {
                        p.ignored.insert(other_uid);
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<yellow>Now ignoring <white>{}</white>.</yellow>",
                                escape_mm(&other_name)
                            ),
                        );
                    }
                }
                true
            }
            "socialspy" => {
                if !has_perm(sender, "socialspy") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                if let Some(p) = self.store.player_mut(uid) {
                    p.social_spy = !p.social_spy;
                    let st = if p.social_spy { "enabled" } else { "disabled" };
                    send_mm(
                        &target,
                        &format!("{prefix}<yellow>SocialSpy <white>{st}</white>.</yellow>"),
                    );
                }
                true
            }
            "nick" => {
                if !self.config.modules.nick {
                    send_mm(&target, &format!("{prefix}<red>Nicknames are disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "nick") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(raw) = args.first() else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /nick <name|off></yellow>"));
                    return true;
                };
                if raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("reset") {
                    if let Some(p) = self.store.player_mut(uid) {
                        p.nick = None;
                    }
                    player::set_chat_name(uid, None);
                    send_mm(&target, &format!("{prefix}<green>Nickname cleared.</green>"));
                    return true;
                }
                match validate_nick(raw, self.config.max_nick_length) {
                    Ok(nick) => {
                        let mm = legacy_to_mm(&nick);
                        let json = mm_json(&mm);
                        if let Some(p) = self.store.player_mut(uid) {
                            p.nick = Some(nick);
                        }
                        player::set_chat_name(uid, Some(&json));
                        send_mm(
                            &target,
                            &format!("{prefix}<green>Nickname set to {mm}<reset><green>.</green>"),
                        );
                    }
                    Err(e) => send_mm(&target, &format!("{prefix}<red>{e}</red>")),
                }
                true
            }
            "afk" => {
                if !self.config.modules.afk {
                    send_mm(&target, &format!("{prefix}<red>AFK module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "afk") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let now_afk = !self.afk_players.contains(uid);
                if now_afk {
                    self.afk_players.insert(uid.to_string());
                    if self.config.afk.broadcast_afk {
                        send_mm(
                            &ChatTarget::All,
                            &format!(
                                "{prefix}<gray>{} is now AFK.</gray>",
                                escape_mm(&sender.name)
                            ),
                        );
                    } else {
                        send_mm(&target, &format!("{prefix}<gray>You are now AFK.</gray>"));
                    }
                } else {
                    self.afk_players.remove(uid);
                    if self.config.afk.broadcast_afk {
                        send_mm(
                            &ChatTarget::All,
                            &format!(
                                "{prefix}<gray>{} is no longer AFK.</gray>",
                                escape_mm(&sender.name)
                            ),
                        );
                    } else {
                        send_mm(&target, &format!("{prefix}<gray>You are no longer AFK.</gray>"));
                    }
                }
                true
            }
            "broadcast" | "bc" => {
                if !has_perm(sender, "broadcast") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                if args.is_empty() {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /broadcast <message></yellow>"));
                    return true;
                }
                let msg = legacy_to_mm(&args.join(" "));
                send_mm(
                    &ChatTarget::All,
                    &format!("<gold><bold>[Broadcast]</bold></gold> <white>{msg}</white>"),
                );
                true
            }

            // --- Kits ---
            "kits" => {
                if !self.config.modules.kits {
                    send_mm(&target, &format!("{prefix}<red>Kits module is disabled.</red>"));
                    return true;
                }
                let names: Vec<String> = self
                    .config
                    .kits
                    .keys()
                    .filter(|k| has_perm(sender, &format!("kits.{k}")) || has_perm(sender, "kits.*"))
                    .cloned()
                    .collect();
                send_mm(
                    &target,
                    &format!(
                        "{prefix}<yellow>Available kits:</yellow> <white>{}</white>",
                        if names.is_empty() {
                            "(none)".to_string()
                        } else {
                            names.join(", ")
                        }
                    ),
                );
                true
            }
            "kit" => {
                if !self.config.modules.kits {
                    send_mm(&target, &format!("{prefix}<red>Kits module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "kit") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(kit_name) = args.first().map(|s| s.to_ascii_lowercase()) else {
                    let names: Vec<String> = self.config.kits.keys().cloned().collect();
                    send_mm(
                        &target,
                        &format!("{prefix}<yellow>Kits:</yellow> <white>{}</white>", names.join(", ")),
                    );
                    return true;
                };
                let Some(kit) = self.config.kits.get(&kit_name).cloned() else {
                    send_mm(&target, &format!("{prefix}<red>Unknown kit '{kit_name}'.</red>"));
                    return true;
                };
                if !has_perm(sender, &format!("kits.{kit_name}")) && !has_perm(sender, "kits.*") {
                    send_mm(
                        &target,
                        &format!("{prefix}<red>You do not have permission for kit '{kit_name}'.</red>"),
                    );
                    return true;
                }
                let now = clock::now_millis();
                if !has_perm(sender, "kit.exemptdelay") {
                    let rem = self.store.kit_remaining_seconds(
                        uid,
                        &kit_name,
                        kit.cooldown_seconds,
                        now,
                    );
                    if rem > 0 {
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<red>Kit '{kit_name}' is on cooldown (<white>{}</white> remaining).</red>",
                                format_duration(rem)
                            ),
                        );
                        return true;
                    }
                }
                for item in &kit.items {
                    let _ = player::give_item(uid, &item.item, item.count);
                }
                self.store.record_kit_claim(uid, &kit_name, now);
                send_mm(
                    &target,
                    &format!("{prefix}<green>Received kit <white>{kit_name}</white>.</green>"),
                );
                true
            }

            // --- Utilities ---
            "fly" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "fly") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let target_uid = if let Some(other) = args.first() {
                    if !has_perm(sender, "fly.others") {
                        send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                        return true;
                    }
                    match server::get_player_info(other) {
                        Some(i) => i.uuid,
                        None => {
                            send_mm(&target, &format!("{prefix}<red>Player not online.</red>"));
                            return true;
                        }
                    }
                } else {
                    match require_player(sender, &prefix) {
                        Some(u) => u.to_string(),
                        None => return true,
                    }
                };
                let cur = player::get_flight(&target_uid).unwrap_or(Flight {
                    allow: false,
                    flying: false,
                    fly_speed: 0.05,
                });
                let next_allow = !cur.allow;
                player::set_flight(
                    &target_uid,
                    Flight {
                        allow: next_allow,
                        flying: next_allow && cur.flying,
                        fly_speed: cur.fly_speed,
                    },
                );
                if let Some(p) = self.store.player_mut(&target_uid) {
                    p.fly = next_allow;
                }
                let st = if next_allow { "enabled" } else { "disabled" };
                send_mm(&target, &format!("{prefix}<green>Flight <white>{st}</white>.</green>"));
                true
            }
            "god" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "god") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let enabled = if self.god_players.contains(uid) {
                    self.god_players.remove(uid);
                    false
                } else {
                    self.god_players.insert(uid.to_string());
                    true
                };
                if let Some(p) = self.store.player_mut(uid) {
                    p.god = enabled;
                }
                self.sync_dynamic_listeners();
                let st = if enabled { "enabled" } else { "disabled" };
                send_mm(&target, &format!("{prefix}<green>God mode <white>{st}</white>.</green>"));
                true
            }
            "heal" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "heal") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let target_uid = if let Some(other) = args.first() {
                    if !has_perm(sender, "heal.others") {
                        send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                        return true;
                    }
                    match server::get_player_info(other) {
                        Some(i) => i.uuid,
                        None => {
                            send_mm(&target, &format!("{prefix}<red>Player not online.</red>"));
                            return true;
                        }
                    }
                } else {
                    match require_player(sender, &prefix) {
                        Some(u) => u.to_string(),
                        None => return true,
                    }
                };
                let max_hp = player::online_players()
                    .into_iter()
                    .find(|s| s.player == target_uid)
                    .map(|s| f64::from(s.max_health))
                    .unwrap_or(20.0);
                player::set_health(&target_uid, max_hp);
                player::set_food(&target_uid, 20, 5.0);
                player::set_fire_ticks(&target_uid, 0);
                send_mm(&target, &format!("{prefix}<green>Healed.</green>"));
                true
            }
            "feed" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "feed") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let target_uid = if let Some(other) = args.first() {
                    if !has_perm(sender, "feed.others") {
                        send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                        return true;
                    }
                    match server::get_player_info(other) {
                        Some(i) => i.uuid,
                        None => {
                            send_mm(&target, &format!("{prefix}<red>Player not online.</red>"));
                            return true;
                        }
                    }
                } else {
                    match require_player(sender, &prefix) {
                        Some(u) => u.to_string(),
                        None => return true,
                    }
                };
                player::set_food(&target_uid, 20, 10.0);
                send_mm(&target, &format!("{prefix}<green>Appetite satisfied.</green>"));
                true
            }
            "gamemode" | "gm" | "gmc" | "gms" | "gma" | "gmsp" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "gamemode") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let (mode, target_arg) = match cmd.as_str() {
                    "gmc" => (Some(GameMode::Creative), args.first()),
                    "gms" => (Some(GameMode::Survival), args.first()),
                    "gma" => (Some(GameMode::Adventure), args.first()),
                    "gmsp" => (Some(GameMode::Spectator), args.first()),
                    _ => {
                        let parsed = args.first().and_then(|s| parse_gamemode(s));
                        (parsed, args.get(1))
                    }
                };
                let Some(mode) = mode else {
                    send_mm(
                        &target,
                        &format!("{prefix}<yellow>Usage: /gamemode <survival|creative|adventure|spectator> [player]</yellow>"),
                    );
                    return true;
                };
                let target_uid = if let Some(other) = target_arg {
                    if !has_perm(sender, "gamemode.others") {
                        send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                        return true;
                    }
                    match server::get_player_info(other) {
                        Some(i) => i.uuid,
                        None => {
                            send_mm(&target, &format!("{prefix}<red>Player not online.</red>"));
                            return true;
                        }
                    }
                } else {
                    match require_player(sender, &prefix) {
                        Some(u) => u.to_string(),
                        None => return true,
                    }
                };
                player::set_game_mode(&target_uid, mode);
                send_mm(
                    &target,
                    &format!("{prefix}<green>Game mode updated to <white>{mode:?}</white>.</green>"),
                );
                true
            }
            "enderchest" | "ec" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "enderchest") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let target_uid = if let Some(other) = args.first() {
                    if !has_perm(sender, "enderchest.others") {
                        send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                        return true;
                    }
                    match server::get_player_info(other) {
                        Some(i) => i.uuid,
                        None => {
                            send_mm(&target, &format!("{prefix}<red>Player not online.</red>"));
                            return true;
                        }
                    }
                } else {
                    uid.to_string()
                };
                let ec = inventory::ender_chest(&target_uid);
                let items: Vec<GuiItem> = ec
                    .into_iter()
                    .enumerate()
                    .filter(|(_, stack)| !stack.is_empty())
                    .map(|(slot, stack)| GuiItem {
                        slot: slot as i32,
                        stack,
                    })
                    .collect();
                self.open_guis
                    .insert(uid.to_string(), OpenGuiKind::EnderChest { target_uuid: target_uid });
                self.sync_dynamic_listeners();
                gui::open_free(uid, &mm_json("<dark_purple>Ender Chest</dark_purple>"), 3, &items);
                true
            }
            "trash" | "disposal" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "trash") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                self.open_guis.insert(uid.to_string(), OpenGuiKind::Trash);
                self.sync_dynamic_listeners();
                gui::open_free(uid, &mm_json("<red>Disposal (Items Destroyed)</red>"), 3, &[]);
                true
            }
            "craft" | "workbench" | "wb" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "workbench") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                self.open_guis
                    .insert(uid.to_string(), OpenGuiKind::Workbench);
                self.sync_dynamic_listeners();
                gui::open_free(uid, &mm_json("<gold>Portable Workbench</gold>"), 3, &[]);
                true
            }
            "hat" => {
                if !self.config.modules.utilities {
                    send_mm(&target, &format!("{prefix}<red>Utilities module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "hat") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                let Some(held) = inventory::held_item(uid) else {
                    send_mm(&target, &format!("{prefix}<red>Hold an item to wear as a hat.</red>"));
                    return true;
                };
                if held.is_empty() {
                    send_mm(&target, &format!("{prefix}<red>Hold an item to wear as a hat.</red>"));
                    return true;
                }
                let held_slot = player::online_players()
                    .into_iter()
                    .find(|s| s.player == uid)
                    .map(|s| (36 + s.held_slot.clamp(0, 8)) as u32)
                    .unwrap_or(36);
                let old_helmet = inventory::get_item(uid, 5).filter(|s| !s.is_empty());
                inventory::equip_armor(uid, "helmet", &held);
                inventory::set_item(uid, held_slot, old_helmet.as_deref());
                send_mm(&target, &format!("{prefix}<green>Enjoy your new hat!</green>"));
                true
            }
            "seen" => {
                if !has_perm(sender, "seen") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(query) = args.first() else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /seen <player></yellow>"));
                    return true;
                };
                if let Some(info) = server::get_player_info(query) {
                    send_mm(
                        &target,
                        &format!(
                            "{prefix}<green><white>{}</white> is currently online in <white>{}</white>.</green>",
                            escape_mm(&info.name),
                            escape_mm(&info.world)
                        ),
                    );
                    return true;
                }
                let Some((uid, name)) = self.resolve_target_uuid(query) else {
                    send_mm(&target, &format!("{prefix}<red>Player not found.</red>"));
                    return true;
                };
                let now = clock::now_millis();
                if let Some(p) = self.store.player(&uid) {
                    let ago_secs = now.saturating_sub(p.last_seen_ms).max(0) as u64 / 1000;
                    send_mm(
                        &target,
                        &format!(
                            "{prefix}<yellow><white>{}</white> was last seen <white>{}</white> ago.</yellow>",
                            escape_mm(&name),
                            format_duration(ago_secs)
                        ),
                    );
                } else {
                    send_mm(&target, &format!("{prefix}<gray>No activity recorded for {name}.</gray>"));
                }
                true
            }
            "whois" => {
                if !has_perm(sender, "whois") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(query) = args.first() else {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /whois <player></yellow>"));
                    return true;
                };
                let Some((uid, name)) = self.resolve_target_uuid(query) else {
                    send_mm(&target, &format!("{prefix}<red>Player not found.</red>"));
                    return true;
                };
                let online = server::get_player_info(&uid);
                let bal = format_cents(
                    self.store.balance(&uid, &self.config),
                    &self.config.economy,
                );
                let homes_count = self.store.home_names(&uid).len();
                let status = if let Some(ref i) = online {
                    format!(
                        "<green>Online</green> ({}, {}, {} in {}, ping {}ms)",
                        i.x.floor() as i32,
                        i.y.floor() as i32,
                        i.z.floor() as i32,
                        i.world,
                        i.ping_ms
                    )
                } else {
                    "<red>Offline</red>".to_string()
                };
                send_mm(
                    &target,
                    &format!(
                        "{prefix}<gold>Whois <white>{}</white></gold> <gray>({uid})</gray>\n<gray>- Status:</gray> {status}\n<gray>- Balance:</gray> <white>{bal}</white> <gray>| Homes:</gray> <white>{homes_count}</white>",
                        escape_mm(&name)
                    ),
                );
                true
            }

            // --- Economy ---
            "balance" | "bal" | "money" => {
                if !self.config.modules.economy {
                    send_mm(&target, &format!("{prefix}<red>Economy module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "balance") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let (uid, name) = if let Some(query) = args.first() {
                    if !has_perm(sender, "balance.others") {
                        send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                        return true;
                    }
                    match self.resolve_target_uuid(query) {
                        Some(pair) => pair,
                        None => {
                            send_mm(&target, &format!("{prefix}<red>Player not found.</red>"));
                            return true;
                        }
                    }
                } else {
                    match require_player(sender, &prefix) {
                        Some(u) => (u.to_string(), sender.name.clone()),
                        None => return true,
                    }
                };
                let bal = self.store.balance(&uid, &self.config);
                send_mm(
                    &target,
                    &format!(
                        "{prefix}<yellow>Balance of <white>{}</white>:</yellow> <green>{}</green>",
                        escape_mm(&name),
                        format_cents(bal, &self.config.economy)
                    ),
                );
                true
            }
            "pay" => {
                if !self.config.modules.economy {
                    send_mm(&target, &format!("{prefix}<red>Economy module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "pay") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let Some(uid) = require_player(sender, &prefix) else {
                    return true;
                };
                if args.len() < 2 {
                    send_mm(&target, &format!("{prefix}<yellow>Usage: /pay <player> <amount></yellow>"));
                    return true;
                }
                let Some((to_uid, to_name)) = self.resolve_target_uuid(&args[0]) else {
                    send_mm(&target, &format!("{prefix}<red>Player not found.</red>"));
                    return true;
                };
                let amount_cents = match parse_amount_cents(&args[1]) {
                    Ok(v) => v,
                    Err(e) => {
                        send_mm(&target, &format!("{prefix}<red>{e}</red>"));
                        return true;
                    }
                };
                let now = clock::now_millis();
                self.store.ensure_player(&to_uid, &to_name, now, &self.config);
                match self.store.eco_pay(uid, &to_uid, amount_cents, &self.config) {
                    Ok(_) => {
                        let fmt = format_cents(amount_cents, &self.config.economy);
                        send_mm(
                            &target,
                            &format!(
                                "{prefix}<green>Paid <white>{fmt}</white> to <white>{}</white>.</green>",
                                escape_mm(&to_name)
                            ),
                        );
                        if server::get_player_info(&to_uid).is_some() {
                            send_mm(
                                &ChatTarget::Player(to_uid),
                                &format!(
                                    "{prefix}<green>Received <white>{fmt}</white> from <white>{}</white>.</green>",
                                    escape_mm(&sender.name)
                                ),
                            );
                        }
                    }
                    Err(e) => send_mm(&target, &format!("{prefix}<red>{e}</red>")),
                }
                true
            }
            "baltop" | "balancetop" => {
                if !self.config.modules.economy {
                    send_mm(&target, &format!("{prefix}<red>Economy module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "balancetop") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                let page = args
                    .first()
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(1);
                let (entries, cur_page, total_pages, total_eco) = self.store.baltop(page, 10);
                let mut lines = vec![format!(
                    "{prefix}<gold>Top Balances</gold> <gray>(Page {cur_page}/{total_pages} | Server Total: <green>{}</green>)</gray>",
                    format_cents(total_eco, &self.config.economy)
                )];
                let offset = (cur_page - 1) * 10;
                for (i, e) in entries.iter().enumerate() {
                    lines.push(format!(
                        "<gray>{}.</gray> <white>{}</white> <gray>-</gray> <green>{}</green>",
                        offset + i + 1,
                        escape_mm(&e.name),
                        format_cents(e.balance_cents, &self.config.economy)
                    ));
                }
                send_mm(&target, &lines.join("\n"));
                true
            }
            "eco" | "economy" => {
                if !self.config.modules.economy {
                    send_mm(&target, &format!("{prefix}<red>Economy module is disabled.</red>"));
                    return true;
                }
                if !has_perm(sender, "eco") {
                    send_mm(&target, &format!("{prefix}<red>No permission.</red>"));
                    return true;
                }
                if args.len() < 2 {
                    send_mm(
                        &target,
                        &format!("{prefix}<yellow>Usage: /eco <give|take|set|reset> <player> [amount]</yellow>"),
                    );
                    return true;
                }
                let action = args[0].to_ascii_lowercase();
                let Some((to_uid, to_name)) = self.resolve_target_uuid(&args[1]) else {
                    send_mm(&target, &format!("{prefix}<red>Player not found.</red>"));
                    return true;
                };
                let now = clock::now_millis();
                self.store.ensure_player(&to_uid, &to_name, now, &self.config);
                let result = match action.as_str() {
                    "reset" => self.store.eco_reset(&to_uid, &self.config),
                    "give" | "take" | "set" => {
                        let Some(raw) = args.get(2) else {
                            send_mm(&target, &format!("{prefix}<yellow>Amount required.</yellow>"));
                            return true;
                        };
                        let amt = match parse_amount_cents(raw) {
                            Ok(v) => v,
                            Err(e) => {
                                send_mm(&target, &format!("{prefix}<red>{e}</red>"));
                                return true;
                            }
                        };
                        match action.as_str() {
                            "give" => self.store.eco_give(&to_uid, amt, &self.config),
                            "take" => self.store.eco_take(&to_uid, amt),
                            "set" => self.store.eco_set(&to_uid, amt, &self.config),
                            _ => unreachable!(),
                        }
                    }
                    _ => {
                        send_mm(
                            &target,
                            &format!("{prefix}<yellow>Usage: /eco <give|take|set|reset> <player> [amount]</yellow>"),
                        );
                        return true;
                    }
                };
                match result {
                    Ok(new_bal) => send_mm(
                        &target,
                        &format!(
                            "{prefix}<green>Updated <white>{}</white>'s balance to <white>{}</white>.</green>",
                            escape_mm(&to_name),
                            format_cents(new_bal, &self.config.economy)
                        ),
                    ),
                    Err(e) => send_mm(&target, &format!("{prefix}<red>{e}</red>")),
                }
                true
            }

            _ => false,
        }
    }

    fn deliver_pm(&mut self, sender: &CommandSender, to_uid: &str, to_name: &str, msg: &str) {
        let prefix = self.config.messages.prefix.clone();
        let target = sender_target(sender);
        if let Some(from_uid) = sender.player.as_deref() {
            if self
                .store
                .player(to_uid)
                .map(|p| p.ignored.contains(from_uid))
                .unwrap_or(false)
            {
                send_mm(&target, &format!("{prefix}<red>That player is ignoring you.</red>"));
                return;
            }
            self.last_reply_partner
                .insert(from_uid.to_string(), to_uid.to_string());
            self.last_reply_partner
                .insert(to_uid.to_string(), from_uid.to_string());
        }
        let safe_msg = escape_mm(msg);
        send_mm(
            &target,
            &format!(
                "<gray>[<gold>me</gold> -> <yellow>{}</yellow>]</gray> <white>{safe_msg}</white>",
                escape_mm(to_name)
            ),
        );
        send_mm(
            &ChatTarget::Player(to_uid.to_string()),
            &format!(
                "<gray>[<yellow>{}</yellow> -> <gold>me</gold>]</gray> <white>{safe_msg}</white>",
                escape_mm(&sender.name)
            ),
        );
        // Notify online SocialSpy listeners.
        let spy_line = format!(
            "<dark_gray>[Spy] {} -> {}: {}</dark_gray>",
            escape_mm(&sender.name),
            escape_mm(to_name),
            safe_msg
        );
        for online in server::online_players() {
            if online.uuid == to_uid || sender.player.as_deref() == Some(online.uuid.as_str()) {
                continue;
            }
            if self
                .store
                .player(&online.uuid)
                .map(|p| p.social_spy)
                .unwrap_or(false)
            {
                send_mm(&ChatTarget::Player(online.uuid), &spy_line);
            }
        }
    }
}

fn parse_gamemode(raw: &str) -> Option<GameMode> {
    match raw.to_ascii_lowercase().as_str() {
        "0" | "s" | "survival" => Some(GameMode::Survival),
        "1" | "c" | "creative" => Some(GameMode::Creative),
        "2" | "a" | "adventure" => Some(GameMode::Adventure),
        "3" | "sp" | "spectator" => Some(GameMode::Spectator),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Guest Implementation
// ---------------------------------------------------------------------------

struct BasicsPlugin;

impl Guest for BasicsPlugin {
    fn on_enable() {
        let config = load_config();
        let store = load_store();
        let handlers = Handlers {
            player_join: events::register(EventKind::PlayerJoin, Priority::Normal, false),
            player_quit: events::register(EventKind::PlayerQuit, Priority::Monitor, false),
            player_death: events::register(EventKind::PlayerDeath, Priority::Monitor, false),
            player_respawn: events::register(EventKind::PlayerRespawn, Priority::Normal, false),
            player_move: events::register(EventKind::PlayerMove, Priority::Monitor, true),
            entity_damage: events::register(EventKind::EntityDamage, Priority::High, true),
            async_chat: events::register(EventKind::AsyncChat, Priority::Monitor, true),
            gui_click: events::register(EventKind::GuiClick, Priority::Normal, false),
            menu_close: events::register(EventKind::MenuClose, Priority::Monitor, false),
        };

        // Performance gate: mute high-frequency listeners until needed.
        events::set_listening(EventKind::PlayerMove, false);
        events::set_listening(EventKind::EntityDamage, false);
        events::set_listening(EventKind::GuiClick, false);
        events::set_listening(EventKind::MenuClose, false);

        let housekeeping_task =
            scheduler::run_task_timer(HOUSEKEEPING_PERIOD_TICKS, HOUSEKEEPING_PERIOD_TICKS);

        let players_count = store.players.len();
        let warps_count = store.server.warps.len();
        *RUNTIME.lock() = Some(Runtime {
            config,
            store,
            handlers,
            last_activity_ms: HashMap::new(),
            last_sampled_pos: HashMap::new(),
            afk_players: HashSet::new(),
            god_players: HashSet::new(),
            last_reply_partner: HashMap::new(),
            open_guis: HashMap::new(),
            housekeeping_task,
            warmup_task: None,
            pending_perm_restores: HashMap::new(),
            last_save_ms: clock::now_millis(),
        });

        log::log(
            log::Level::Info,
            &format!("[basics] enabled ({players_count} players, {warps_count} warps)"),
        );
    }

    fn on_disable() {
        if let Some(mut rt) = RUNTIME.lock().take() {
            scheduler::cancel_task(rt.housekeeping_task);
            if let Some(tid) = rt.warmup_task.take() {
                scheduler::cancel_task(tid);
            }
            for tid in rt.pending_perm_restores.keys().copied().collect::<Vec<_>>() {
                scheduler::cancel_task(tid);
            }
            rt.pending_perm_restores.clear();
            rt.save_if_dirty(true);
        }
    }

    fn on_event(handler: u32, mut event: Event) -> Event {
        let mut guard = RUNTIME.lock();
        let Some(rt) = guard.as_mut() else {
            return event;
        };

        match &mut event {
            Event::PlayerJoin(ev) if handler == rt.handlers.player_join => {
                let uid = ev.player.clone();
                let name = server::get_player_info(&uid)
                    .map(|i| i.name)
                    .unwrap_or_else(|| uid.clone());
                let now = clock::now_millis();
                let is_first = rt.store.ensure_player(&uid, &name, now, &rt.config);
                rt.last_activity_ms.insert(uid.clone(), now);

                // Restore persisted nick, fly, god
                if let Some(p) = rt.store.player(&uid).cloned() {
                    if let Some(nick) = p.nick {
                        let json = mm_json(&legacy_to_mm(&nick));
                        player::set_chat_name(&uid, Some(&json));
                    }
                    let mut needs_perm_retry = false;
                    if p.fly {
                        if has_perm_uid(&uid, "fly") {
                            player::set_flight(
                                &uid,
                                Flight {
                                    allow: true,
                                    flying: false,
                                    fly_speed: 0.05,
                                },
                            );
                        } else {
                            needs_perm_retry = true;
                        }
                    }
                    if p.god {
                        if has_perm_uid(&uid, "god") {
                            rt.god_players.insert(uid.clone());
                            rt.sync_dynamic_listeners();
                        } else {
                            needs_perm_retry = true;
                        }
                    }
                    if needs_perm_retry {
                        let tid = scheduler::run_task_later(JOIN_PERM_RETRY_TICKS);
                        rt.pending_perm_restores.insert(tid, uid.clone());
                    }
                }

                // First-join teleport to spawn
                if is_first && rt.config.modules.spawn && rt.config.spawn.teleport_on_first_join {
                    if let Some(spawn) = rt.store.spawn().cloned() {
                        player::teleport_in(&uid, &saved_to_loc(&spawn));
                    }
                }

                // Join / First-join / MOTD messages
                if rt.config.modules.join_quit_motd {
                    let msg_tmpl = if is_first && !rt.config.messages.first_join_message.is_empty()
                    {
                        &rt.config.messages.first_join_message
                    } else {
                        &rt.config.messages.join_message
                    };
                    if !msg_tmpl.is_empty() {
                        let rendered = msg_tmpl.replace("{player}", &escape_mm(&name));
                        send_mm(&ChatTarget::All, &rendered);
                    }
                    for line in &rt.config.messages.motd {
                        let rendered = line.replace("{player}", &escape_mm(&name));
                        send_mm(&ChatTarget::Player(uid.clone()), &rendered);
                    }
                }
            }

            Event::PlayerQuit(ev) if handler == rt.handlers.player_quit => {
                let uid = ev.player.clone();
                let name = rt
                    .store
                    .player(&uid)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| uid.clone());
                rt.store.record_logout(&uid, clock::now_millis());
                rt.last_activity_ms.remove(&uid);
                rt.last_sampled_pos.remove(&uid);
                rt.afk_players.remove(&uid);
                rt.god_players.remove(&uid);
                rt.open_guis.remove(&uid);
                rt.sync_dynamic_listeners();

                if rt.config.modules.join_quit_motd && !rt.config.messages.quit_message.is_empty() {
                    let rendered = rt
                        .config
                        .messages
                        .quit_message
                        .replace("{player}", &escape_mm(&name));
                    send_mm(&ChatTarget::All, &rendered);
                }
            }

            Event::PlayerDeath(ev) if handler == rt.handlers.player_death => {
                if rt.config.modules.back {
                    let world_id = player::world_of(&ev.player)
                        .unwrap_or_else(|| "minecraft:overworld".to_string());
                    rt.store.set_back(
                        &ev.player,
                        SavedLocation {
                            world: world_id,
                            x: ev.pos.x,
                            y: ev.pos.y,
                            z: ev.pos.z,
                            yaw: 0.0,
                            pitch: 0.0,
                        },
                    );
                }
            }

            Event::PlayerRespawn(ev) if handler == rt.handlers.player_respawn => {
                if rt.config.modules.spawn && rt.config.spawn.teleport_on_respawn {
                    if let Some(spawn) = rt.store.spawn().cloned() {
                        player::teleport_in(&ev.player, &saved_to_loc(&spawn));
                    }
                }
            }

            Event::PlayerMove(ev) if handler == rt.handlers.player_move => {
                let world_id = player::world_of(&ev.player)
                    .unwrap_or_else(|| "minecraft:overworld".to_string());
                let cur = SavedLocation {
                    world: world_id,
                    x: ev.to.x,
                    y: ev.to.y,
                    z: ev.to.z,
                    yaw: 0.0,
                    pitch: 0.0,
                };
                if let Some(cancelled) = rt.store.cancel_teleport_if_moved(
                    &ev.player,
                    &cur,
                    rt.config.tpa.cancel_on_move_blocks,
                ) {
                    send_mm(
                        &ChatTarget::Player(ev.player.clone()),
                        &format!(
                            "{}<red>Teleport to <white>{}</white> cancelled because you moved.</red>",
                            rt.config.messages.prefix, cancelled.label
                        ),
                    );
                    rt.sync_dynamic_listeners();
                }
            }

            Event::EntityDamage(ev) if handler == rt.handlers.entity_damage => {
                if let EntityRef::Player(ref uid) = ev.victim {
                    if rt.god_players.contains(uid) {
                        ev.cancelled = true;
                    }
                }
            }

            Event::AsyncChat(ev) if handler == rt.handlers.async_chat => {
                let name = rt
                    .store
                    .player(&ev.player)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| ev.player.clone());
                rt.touch_activity(&ev.player, &name);
            }

            Event::GuiClick(ev) if handler == rt.handlers.gui_click => {
                if rt.open_guis.contains_key(&ev.player) {
                    ev.result = GuiClickResult::Allow;
                }
            }

            Event::MenuClose(ev) if handler == rt.handlers.menu_close => {
                if let Some(kind) = rt.open_guis.remove(&ev.player) {
                    match kind {
                        OpenGuiKind::EnderChest { target_uuid } => {
                            let mut slots = vec![Vec::new(); 27];
                            for item in &ev.items {
                                if item.slot >= 0 && (item.slot as usize) < 27 {
                                    slots[item.slot as usize] = item.stack.clone();
                                }
                            }
                            inventory::set_ender_chest(&target_uuid, &slots);
                        }
                        OpenGuiKind::Trash => {
                            // Items left in disposal GUI are intentionally discarded.
                        }
                        OpenGuiKind::Workbench => {
                            // Return any items left in the portable workbench so nothing is lost.
                            for item in &ev.items {
                                if !item.stack.is_empty() {
                                    inventory::add_item(&ev.player, &item.stack);
                                }
                            }
                        }
                    }
                    rt.sync_dynamic_listeners();
                }
            }

            _ => {}
        }

        event
    }

    fn on_command(sender: CommandSender, label: String, args: Vec<String>) -> bool {
        let mut guard = RUNTIME.lock();
        let Some(rt) = guard.as_mut() else {
            return false;
        };
        rt.handle_command(&sender, &label, &args)
    }

    fn on_tab_complete(sender: CommandSender, label: String, args: Vec<String>) -> Vec<String> {
        let guard = RUNTIME.lock();
        let Some(rt) = guard.as_ref() else {
            return Vec::new();
        };
        let pfx = args
            .last()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let filter = |items: Vec<String>| -> Vec<String> {
            items
                .into_iter()
                .filter(|s| s.to_ascii_lowercase().starts_with(&pfx))
                .collect()
        };

        match label.to_ascii_lowercase().as_str() {
            "home" | "delhome" => {
                if args.len() <= 1 {
                    if let Some(uid) = sender.player.as_deref() {
                        return filter(rt.store.home_names(uid));
                    }
                }
                Vec::new()
            }
            "warp" | "delwarp" => {
                if args.len() <= 1 {
                    return filter(rt.store.warp_names());
                }
                Vec::new()
            }
            "kit" => {
                if args.len() <= 1 {
                    return filter(rt.config.kits.keys().cloned().collect());
                }
                Vec::new()
            }
            "eco" | "economy" => {
                if args.len() <= 1 {
                    return filter(
                        ["give", "take", "set", "reset"]
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                    );
                }
                if args.len() == 2 {
                    return filter(
                        server::online_players()
                            .into_iter()
                            .map(|p| p.name)
                            .collect(),
                    );
                }
                Vec::new()
            }
            "gamemode" | "gm" => {
                if args.len() <= 1 {
                    return filter(
                        ["survival", "creative", "adventure", "spectator"]
                            .into_iter()
                            .map(str::to_string)
                            .collect(),
                    );
                }
                Vec::new()
            }
            "tpa" | "tpahere" | "msg" | "w" | "tell" | "ignore" | "pay" | "seen" | "whois"
            | "balance" | "bal" | "money" | "fly" | "heal" | "feed" | "enderchest" | "ec" => {
                if args.len() <= 1 {
                    return filter(
                        server::online_players()
                            .into_iter()
                            .map(|p| p.name)
                            .collect(),
                    );
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn on_task(task_id: u32) {
        let mut guard = RUNTIME.lock();
        let Some(rt) = guard.as_mut() else {
            return;
        };
        let now = clock::now_millis();

        if let Some(uid) = rt.pending_perm_restores.remove(&task_id) {
            if server::get_player_info(&uid).is_some()
                && let Some(p) = rt.store.player(&uid).cloned()
            {
                if p.fly && has_perm_uid(&uid, "fly") {
                    player::set_flight(
                        &uid,
                        Flight {
                            allow: true,
                            flying: false,
                            fly_speed: 0.05,
                        },
                    );
                }
                if p.god && !rt.god_players.contains(&uid) && has_perm_uid(&uid, "god") {
                    rt.god_players.insert(uid);
                    rt.sync_dynamic_listeners();
                }
            }
            return;
        }

        if rt.warmup_task == Some(task_id) {
            let ready = rt.store.drain_ready_teleports(now);
            let prefix = rt.config.messages.prefix.clone();
            for p in ready {
                if let Some(cur) = player::position(&p.player_uuid) {
                    rt.store.set_back(&p.player_uuid, loc_to_saved(&cur));
                }
                if player::teleport_in(&p.player_uuid, &saved_to_loc(&p.destination)) {
                    send_mm(
                        &ChatTarget::Player(p.player_uuid),
                        &format!("{prefix}<green>Teleported to <white>{}</white>.</green>", p.label),
                    );
                }
            }
            rt.sync_dynamic_listeners();
            return;
        }

        if task_id == rt.housekeeping_task {
            // 1. Expire old TPA requests
            let expired = rt.store.expire_tpa(now);
            for req in expired {
                send_mm(
                    &ChatTarget::Player(req.requester_uuid),
                    &format!(
                        "{}<gray>Your teleport request expired.</gray>",
                        rt.config.messages.prefix
                    ),
                );
            }

            // 2. Passive AFK detection (sampled every 5s without needing PlayerMove listener)
            if rt.config.modules.afk && rt.config.afk.idle_seconds > 0 {
                let idle_ms = i64::from(rt.config.afk.idle_seconds) * 1000;
                for info in server::online_players() {
                    let key = (
                        info.world.clone(),
                        info.x.floor() as i32,
                        info.y.floor() as i32,
                        info.z.floor() as i32,
                    );
                    let moved = rt
                        .last_sampled_pos
                        .insert(info.uuid.clone(), key.clone())
                        .map(|prev| prev != key)
                        .unwrap_or(false);
                    if moved {
                        rt.touch_activity(&info.uuid, &info.name);
                        continue;
                    }
                    let last = *rt.last_activity_ms.entry(info.uuid.clone()).or_insert(now);
                    if now.saturating_sub(last) >= idle_ms && !rt.afk_players.contains(&info.uuid) {
                        rt.afk_players.insert(info.uuid.clone());
                        if rt.config.afk.broadcast_afk {
                            send_mm(
                                &ChatTarget::All,
                                &format!(
                                    "{}<gray>{} is now AFK.</gray>",
                                    rt.config.messages.prefix,
                                    escape_mm(&info.name)
                                ),
                            );
                        }
                    }
                }
            }

            // 3. Periodic dirty flush
            let save_interval_ms = i64::from(rt.config.autosave_seconds.max(5)) * 1000;
            if rt.store.dirty && now.saturating_sub(rt.last_save_ms) >= save_interval_ms {
                rt.save_if_dirty(false);
            }
        }
    }
}

bindings::export!(BasicsPlugin with_types_in bindings);
