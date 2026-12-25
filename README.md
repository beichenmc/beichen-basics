# Beichen Basics

Native Blood server utility plugin for BeichenMC providing homes, warps, teleport requests, kits, and economy.

**v1.0.0-alpha.1 · BeichenMC v1.0.0-alpha.1 · Linux x86_64 · MIT**

Provides homes, warps, spawn, teleport requests, random teleport, private messaging, AFK/nick/broadcast tools, player utilities, kits, and a fixed-point economy stored in plugin state across reloads.

Commands: `/sethome`, `/home`, `/delhome`, `/homes`, `/setwarp`, `/warp`, `/delwarp`, `/warps`, `/setspawn`, `/spawn`, `/tpa`, `/tpahere`, `/tpaccept`, `/tpdeny`, `/tpatoggle`, `/back`, `/rtp`, `/msg` (`/w`, `/tell`), `/r`, `/ignore`, `/socialspy`, `/nick`, `/afk`, `/bc`, `/gm` (`/gmc`, `/gms`, `/gma`, `/gmsp`), `/heal`, `/feed`, `/fly`, `/god`, `/kit`, `/kits`, `/bal`, `/pay`, `/baltop`, `/eco`, `/basics [status|reload]`.

Native package: `xb_basics` (live-reloadable, `caps: []`).

## Install

Download `xb_basics.so` and `SHA256SUMS` from the [alpha release](https://github.com/beichenmc/beichen-basics/releases/tag/v1.0.0-alpha.1). Run `sha256sum -c SHA256SUMS` in the download directory. With the server stopped, copy the verified libraries into `plugins/` and start BeichenMC with `--plugin-dir ./plugins`. Replace files with the same names rather than loading duplicate copies.

Native plugins run in the server process. Only load trusted code. Back up your data and test in a separate server directory before migrating; this alpha does not guarantee feature or data compatibility with [Rust/WASM v0.5](https://github.com/beichenmc/beichen-basics/tree/rust-v0.5).

## Build and test

Install [Blood 0.0.23](https://github.com/anomalyco/blood/releases/tag/v0.0.23), Clang 16+ and GNU binutils. From the repository root:

```sh
./build.sh
```

This checks and tests the workspace, then writes the native libraries and checksums to `dist/`. The [BeichenMC SDK snapshot](https://github.com/beichenmc/beichenmc/tree/e2c9d90a37ef1d018fd225722fb59e318aa90fee/pkg/xb_api) is included in `vendor/` with `xb_math`. No engine checkout or Rust toolchain is required.

## Interoperability Notice

This is an independent Blood implementation for BeichenMC. No third-party plugin source is bundled. Command and protocol names identify compatibility only; no affiliation or endorsement is implied.
