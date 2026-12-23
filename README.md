<div align="center">

<img src="assets/icons/rustic.ico" alt="Rustic logo" width="128" height="128">

# Rustic

**An independent web browser and engine, written from scratch in safe Rust.**

[![CI](https://github.com/MoeJoe37/Rustic/actions/workflows/ci.yml/badge.svg)](https://github.com/MoeJoe37/Rustic/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/MoeJoe37/Rustic?include_prereleases&label=release)](https://github.com/MoeJoe37/Rustic/releases)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](rust-toolchain.toml)

[Download](https://github.com/MoeJoe37/Rustic/releases) ·
[Architecture](docs/ARCHITECTURE.md) ·
[Roadmap](docs/ROADMAP.md) ·
[Contributing](CONTRIBUTING.md)

</div>

---

## About

Rustic is an original browser engine — HTML parser, DOM, CSS cascade, layout,
text shaping, painting, GPU compositing, networking and its own JavaScript and
WebAssembly runtime — paired with a minimalist desktop browser. It does not
embed Chromium/Blink, WebKit, Gecko, Servo or any existing JavaScript engine,
on desktop or mobile.

> [!NOTE]
> Rustic is **alpha software**. Many sites work; heavy modern web apps may
> still render incompletely or slowly. Please report problems in
> [Issues](https://github.com/MoeJoe37/Rustic/issues).

## Highlights

- **Original engine** — HTML5 tree construction, CSS cascade, block / inline /
  flex / grid / table layout, OpenType shaping with bidi, CPU and wgpu GPU
  compositors.
- **Own JavaScript & Wasm runtime** — bytecode VM with tracing GC, modules,
  Intl, and WebAssembly 3.0.
- **Modern web platform** — Fetch, Service Workers, IndexedDB, Canvas 2D,
  WebGL, WebGPU, Media Source Extensions, Web Components.
- **Security by design** — multi-process architecture with confined renderer,
  network and GPU processes (seccomp / AppContainer / Seatbelt).
- **Privacy by default** — tracking-parameter stripping, bounce-tracking
  mitigation, fingerprinting defenses, built-in content blocking.
- **Clean, system-aware UI** — vertical tabs, workspaces, split view and an
  OLED-black dark theme that follows your OS appearance.
- **Extensions** — Rustic Manifest V2 extension support.

## Install

Prebuilt alpha builds are published on the
[Releases page](https://github.com/MoeJoe37/Rustic/releases):

| Platform | Packages |
| --- | --- |
| Windows (x64, ARM64) | `setup.exe` installer, `.msi`, portable `.zip` |
| macOS (Apple Silicon, Intel) | `.dmg`, `.pkg`, portable `.zip` |
| Linux (x64, ARM64) | AppImage, `.deb`, `.rpm`, portable `.tar.gz` |

Each release includes `SHA256SUMS.txt` and a CycloneDX SBOM per platform.

Android and iOS/iPadOS are planned; see the [mobile plan](docs/MOBILE.md).

## Build from source

Requires [Rust](https://rustup.rs/) (toolchain pinned in
`rust-toolchain.toml`; MSRV 1.85).

```sh
git clone https://github.com/MoeJoe37/Rustic.git
cd Rustic
cargo run --release --locked -p rustic-cli -- view https://example.com --allow-remote
```

Useful developer commands:

```sh
cargo run --locked -p rustic-cli -- --help                         # all commands
cargo run --locked -p rustic-cli -- render --output out.png page.html
cargo run --locked -p rustic-cli -- dump-layout page.html
cargo test --locked --workspace --all-targets
```

See [DEVELOPMENT.md](docs/DEVELOPMENT.md) for the full check suite run by CI.

## Architecture

```mermaid
flowchart LR
    UI["Browser UI (broker)"] --> NET["Network process"]
    UI --> R["Renderer process<br/>HTML · CSS · DOM · JS · Layout · Paint"]
    R --> GPU["GPU compositor process"]
```

The workspace is split into focused crates — `rustic-html`, `rustic-dom`,
`rustic-css`, `rustic-style`, `rustic-layout`, `rustic-text`, `rustic-paint`,
`rustic-raster`, `rustic-gpu`, `rustic-js`, `rustic-bindings`, `rustic-net`,
`rustic-storage`, `rustic-sandbox`, `rustic-engine`, `rustic-shell` and more.
See [ARCHITECTURE.md](docs/ARCHITECTURE.md) and the
[architecture decision records](docs/adr/README.md).

## Documentation

| Topic | Document |
| --- | --- |
| Current behavior | [IMPLEMENTATION.md](docs/IMPLEMENTATION.md) |
| Product goals | [PRODUCT.md](docs/PRODUCT.md) |
| Roadmap | [ROADMAP.md](docs/ROADMAP.md) |
| Security model | [SECURITY.md](docs/SECURITY.md) |
| Platforms | [PLATFORMS.md](docs/PLATFORMS.md) |
| Testing | [TESTING.md](docs/TESTING.md) |
| Dependencies policy | [DEPENDENCIES.md](docs/DEPENDENCIES.md) |

## Contributing

Contributions are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) and
the [code of conduct](CODE_OF_CONDUCT.md). Report security issues privately as
described in [SECURITY.md](SECURITY.md).

## License

Rustic is licensed under the
[GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`).
