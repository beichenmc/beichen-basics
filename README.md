# beichen-basics

Independent Rust/WASM server essentials plugin for BeichenMC with EssentialsX-compatible commands, dual permission nodes (`basics.*` and `essentials.*`), modular feature toggles, and optional built-in fixed-point economy.

Target runtime: **BeichenMC `v0.2.0-mc26.3`** (`beichenmc:plugin@0.14.0` WIT / `wasm32-wasip2`).

## Features

- **Modular `config.yml` toggles**: Enable or disable homes, warps, spawn, TPA, back, RTP, messaging, nick, AFK, kits, utilities, economy, and join/quit/MOTD messages independently.
- **Teleportation**:
  - Homes (`/sethome`, `/home`, `/delhome`, `/homes`) with per-group and per-permission limits.
  - Warps (`/setwarp`, `/warp`, `/delwarp`, `/warps`) with optional per-warp permissions.
  - Spawn (`/setspawn`, `/spawn`) with first-join and respawn-at-spawn options.
  - Teleport requests (`/tpa`, `/tpahere`, `/tpaccept`, `/tpdeny`, `/tpatoggle`) with configurable expiry, warmups, and cancel-on-move.
  - `/back` (last teleport or death location) and `/rtp` (bounded safe random teleport respecting world border and cooldowns).
- **Social & Utilities**:
  - Private messaging (`/msg`, `/w`, `/tell`, `/r`), `/ignore`, `/socialspy`, `/nick`, `/afk` (toggle + passive idle detection), `/broadcast` (`/bc`).
  - Configurable `/kit` (`/kits`) with per-kit cooldowns and permissions.
  - `/fly`, `/god`, `/heal`, `/feed`, `/gamemode` (`/gm`, `/gmc`, `/gms`, `/gma`, `/gmsp`), `/enderchest` (`/ec`), `/craft` (`/workbench`, `/wb`), `/trash` (`/disposal`), `/hat`, `/seen`, `/whois`.
- **Optional Built-in Economy**:
  - `/balance` (`/bal`, `/money`), `/pay`, `/baltop`, `/eco give|take|set|reset` using overflow-safe fixed-point cents accounting and YAML persistence.
- **Performance Gate**: `PlayerMove`, `EntityDamage`, `GuiClick`, and `MenuClose` listeners remain dynamically muted via `events.set-listening` whenever idle.

## Build

```bash
rustup target add wasm32-wasip2
cargo build --release -p basics --target wasm32-wasip2
```

Output component: `target/wasm32-wasip2/release/basics.wasm`

### Host Unit Tests (`basics-core`)

```bash
cargo test --target x86_64-pc-windows-gnu -p basics-core
```

## Interoperability Notice

This is an independent Rust implementation built for BeichenMC. No upstream source code is copied or bundled. Not affiliated with or endorsed by EssentialsX or its authors.

## License

MIT License (see `LICENSE`).
