# Q1mon

A minimalist, OLED-dark Windows desktop monitor for UPS units speaking the **Megatec `Q1` protocol** over serial or USB-to-serial (`2400 8N1`). Built in Rust with `eframe`/`egui` and native Win32 system tray integration.

## Screenshots

| Online · Normal | On Battery (Drawer Expanded) | Charging (Power Restored) |
| :---: | :---: | :---: |
| ![Online Normal](screenshots/01-online_normal.png) | ![On Battery](screenshots/02-on_battery.png) | ![Charging](screenshots/03-charging.png) |

## Features

- **Live Megatec `Q1` Telemetry (1s polling)**
  - Monitors battery charge percentage, pack voltage, load percentage, input/output voltage, frequency, UPS temperature (when reported), and status flags (`utility_fail`, `battery_low`, `avr_active`, `ups_failed`, etc.).
  - Queries `F\r` on connect to detect nominal battery pack voltage, with automatic inference fallback when `F\r` is unsupported or mismatched.
- **OLED Dark Interface**
  - **Arc** (270° radial gauge) and **Monolith** (vertical capsule gauge) hero views with subtle state-colored ambient glow.
  - **2×2 Metric Grid**: `LOAD`, `VOLTAGE` (`Input → Output`), `FREQUENCY` (`Line Sync` / `Inverter`), and `UPS TEMP`.
  - **Mini Mode**: Compact always-on-top status bar (`248×56`) showing live status dot, battery percentage, pack voltage, and shutdown countdown if active.
- **Expandable Drawer (`EVENT LOG & 24H VOLTAGE`)**
  - 24-hour Input/Output voltage history chart.
  - Chronological event log of connections, disconnects, state transitions, and shutdown actions (up to 500 entries).
- **Windows System Tray & Single Instance**
  - Closing (`×`) or minimizing hides Q1mon to the system tray (`Show Q1mon`, `Auto-Shutdown (<= 25%)`, `Exit`).
  - Native Windows notifications for power loss (3s debounce), power restoration, critical battery, and shutdown countdowns.
  - Enforces single-instance execution (launching again restores the running window).
- **Optional Auto-Shutdown (`<= 25%`)**
  - When enabled, triggers `shutdown /s /t 30` after battery stays `≤ 25%` (or the UPS raises the `battery_low` flag) for 12 seconds on battery.
  - Displays an in-app countdown banner with a **Cancel** button and automatically aborts (`shutdown /a`) if AC power is restored or if the monitor exits.
- **Port Switching & Mock Mode**
  - Top-bar COM port selector (auto-scanned and persisted) plus `--port` and `--mock` CLI flags.

## Tested Hardware

> **Note:** Q1mon has been personally tested **only** with the **Full Energy BBGP-220/6,5Lite** UPS. Other UPS models implementing the standard Megatec `Q1` protocol should work, though firmware reporting details (such as float voltage levels, temperature availability, or `F\r` rating responses) may vary across manufacturers.

## Battery Estimation & State Detection

The Megatec `Q1` protocol reports raw battery voltage (pack or per-cell) rather than a direct state-of-charge percentage or charging flag. Because lead-acid AGM voltage behaves differently on float charge versus under inverter load, Q1mon normalizes all readings to a 12V-equivalent scale (supporting 12V/24V/36V/48V+ packs via `F` rating or automatic inference) and uses two separate estimation curves:

* **On AC (`Online` / `Charging`):** Piecewise-linear curve from `10.80 V` (0%) to `13.40 V` (100%).
* **On Battery (`On Battery` / `Critical`):** Under-load discharge curve from `10.80 V` (0%) to `12.55 V` (100%), avoiding the artificial ~30% drop that occurs when a charger disconnects and the inverter applies load. A small load-sag compensation (`+0.004 V` per `%` load, capped at `+0.25 V`) is applied in the upper/mid range and tapers to `0` at `≤ 11.40 V`, ensuring heavy loads never delay low-battery warnings or auto-shutdown (`≤ 25%`).

### Notes & Limitations

* **Voltage rebound on AC restore:** When utility power returns, the UPS charger immediately raises terminal voltage, so the displayed percentage jumps upward quickly. This is normal for voltage-based Q1 monitors without a hardware coulomb counter.
* **Charging hysteresis & low-float UPS models:** After an outage, Q1mon stays in the `Charging` state until the battery reaches float voltage (`≥ 99%`, ~`13.35 V`+ 12V-equivalent) and drops below bulk/absorption voltage (`< 13.85 V`). On UPS units with an unusually low resting float voltage (`13.2–13.3 V`), the reported charge may cap at `96–98%` and remain in `Charging` after an outage instead of transitioning back to `Online`.

## Usage

Run `release\Q1mon.exe` (or `cargo run --release`).

### CLI Options

| Flag | Description |
| :--- | :--- |
| `--port <PORT>` / `--port=<PORT>` | Start monitoring a specific serial port (e.g. `Q1mon.exe --port COM4`). |
| `--mock` | Run with a simulated UPS feed for UI testing without hardware (skips single-instance lock, settings persistence, and real OS shutdowns). |

### Configuration

User preferences are saved automatically to `%APPDATA%\Q1mon\settings.cfg`:

```ini
port=COM3
auto_shutdown=false
```

Serial communication uses fixed Megatec `Q1` framing: **`2400` baud, 8 data bits, no parity, 1 stop bit (`8N1`), no flow control**.

## Building from Source

### Prerequisites

- Windows (tray integration, single-instance mutex, and `shutdown` commands target Win32)
- Rust toolchain supporting **Edition 2024**

### Build & Test

Using the included PowerShell script (builds `--release` and copies the binary to `release\Q1mon.exe`):

```powershell
# Run unit tests, build release binary, and copy to release\Q1mon.exe
.\build.ps1 -Test

# Build release binary only
.\build.ps1
```

Or using `build.bat` / Cargo directly:

```powershell
cargo test
cargo build --release
```

## Project Structure

- `src/main.rs` — Entry point, CLI flags (`--port`, `--mock`), window/viewport setup
- `src/protocol.rs` — Megatec `Q1\r` & `F\r` frame parsers, voltage normalization, dual discharge/charge curves, state classification, unit tests
- `src/poller.rs` — Background serial polling loop (`2400 8N1`), safety action execution, mock telemetry generator
- `src/state.rs` — Shared runtime state, 24h voltage ring buffer, event log, debounced outage/shutdown state machine
- `src/settings.rs` — `%APPDATA%\Q1mon\settings.cfg` persistence
- `src/tray.rs` — Native Win32 system tray icon, context menu, toast notifications, and single-instance lock
- `src/ui.rs` — OLED-dark `egui` interface (`Arc` / `Monolith`, `Mini` mode, metric grid, 24h voltage plot, event log)
