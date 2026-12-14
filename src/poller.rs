use std::process::Command;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use chrono::Local;
use eframe::egui;
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};

use crate::protocol::{
    Q1Reading, UpsStatusFlags, infer_nominal_pack_voltage, nominal_matches_pack_reading,
    parse_f_rating_response, parse_q1_response,
};
use crate::settings::AppSettings;
use crate::state::{MonitorState, SafetyAction};
use crate::tray::{NotifyKind, TrayHandle};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const SERIAL_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_CONSECUTIVE_ERRORS: u8 = 3;

/// Commands sent from the UI or tray menu to the background poller thread.
#[derive(Debug, Clone)]
pub enum PollerCommand {
    SetPort(String),
    RefreshPorts,
    SetAutoShutdown(bool),
    CancelShutdown,
}

/// Enumerates serial ports on the machine, sorted naturally (COM3 before COM10).
pub fn list_available_ports() -> Vec<String> {
    let mut ports: Vec<String> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.port_name)
        .collect();

    ports.sort_by(|a, b| {
        let num = |s: &str| s.strip_prefix("COM").and_then(|n| n.parse::<u32>().ok());
        match (num(a), num(b)) {
            (Some(na), Some(nb)) => na.cmp(&nb),
            _ => a.cmp(b),
        }
    });
    ports.dedup();
    ports
}

/// Spawns the background serial polling thread (or mock generator when `mock` is true).
pub fn spawn_poller(
    state: Arc<Mutex<MonitorState>>,
    rx: mpsc::Receiver<PollerCommand>,
    ctx: egui::Context,
    tray: TrayHandle,
    mock: bool,
) {
    std::thread::Builder::new()
        .name("q1mon-poller".to_string())
        .spawn(move || {
            if mock {
                run_mock_loop(state, rx, ctx, tray);
            } else {
                run_serial_loop(state, rx, ctx, tray);
            }
        })
        .expect("failed to spawn poller thread");
}

struct PollerCtx<'a> {
    state: &'a Arc<Mutex<MonitorState>>,
    tray: &'a TrayHandle,
    ctx: &'a egui::Context,
    mock: bool,
}

fn handle_command(
    cmd: PollerCommand,
    active_port_name: &mut String,
    port_handle: &mut Option<Box<dyn SerialPort>>,
    consecutive_errors: &mut u8,
    pctx: &PollerCtx<'_>,
) {
    match cmd {
        PollerCommand::SetPort(new_port) => {
            if new_port != *active_port_name {
                *active_port_name = new_port.clone();
                *port_handle = None;
                *consecutive_errors = 0;
                let auto_enabled = {
                    let mut guard = pctx.state.lock().expect("state lock poisoned");
                    guard.set_port(new_port.clone(), Local::now());
                    guard.available_ports = list_available_ports();
                    guard.auto_shutdown_enabled
                };
                if !pctx.mock {
                    AppSettings {
                        port: new_port,
                        auto_shutdown_enabled: auto_enabled,
                    }
                    .save();
                }
                pctx.ctx.request_repaint();
            }
        }
        PollerCommand::RefreshPorts => {
            let ports = list_available_ports();
            if let Ok(mut guard) = pctx.state.lock() {
                guard.available_ports = ports;
            }
            pctx.ctx.request_repaint();
        }
        PollerCommand::SetAutoShutdown(enabled) => {
            let actions = {
                let mut guard = pctx.state.lock().expect("state lock poisoned");
                guard.set_auto_shutdown(enabled, Local::now())
            };
            pctx.tray.set_auto_shutdown_checked(enabled);
            if !pctx.mock {
                let mut settings = AppSettings::load();
                settings.auto_shutdown_enabled = enabled;
                settings.save();
            }
            execute_safety_actions(&actions, pctx.tray, pctx.mock);
            pctx.ctx.request_repaint();
        }
        PollerCommand::CancelShutdown => {
            let actions = {
                let mut guard = pctx.state.lock().expect("state lock poisoned");
                guard.cancel_shutdown_manual(Local::now())
            };
            execute_safety_actions(&actions, pctx.tray, pctx.mock);
            pctx.ctx.request_repaint();
        }
    }
}

fn run_serial_loop(
    state: Arc<Mutex<MonitorState>>,
    rx: mpsc::Receiver<PollerCommand>,
    ctx: egui::Context,
    tray: TrayHandle,
) {
    let mut active_port_name = {
        let mut guard = state.lock().expect("state lock poisoned");
        guard.available_ports = list_available_ports();
        guard.port_name.clone()
    };
    ctx.request_repaint();

    let mut port: Option<Box<dyn SerialPort>> = None;
    let mut consecutive_errors: u8 = 0;
    let mut rating_resolved = false;
    let mut last_port_scan = Instant::now();
    let pctx = PollerCtx {
        state: &state,
        tray: &tray,
        ctx: &ctx,
        mock: false,
    };

    loop {
        while let Ok(cmd) = rx.try_recv() {
            handle_command(
                cmd,
                &mut active_port_name,
                &mut port,
                &mut consecutive_errors,
                &pctx,
            );
        }

        if last_port_scan.elapsed() >= Duration::from_secs(5) {
            let ports = list_available_ports();
            if let Ok(mut guard) = state.lock() {
                guard.available_ports = ports;
            }
            last_port_scan = Instant::now();
        }

        let tick_start = Instant::now();

        if port.is_none() {
            match open_q1_port(&active_port_name) {
                Ok(opened) => {
                    consecutive_errors = 0;
                    rating_resolved = false;
                    port = Some(opened);
                }
                Err(err) => {
                    if let Ok(mut guard) = state.lock() {
                        guard.apply_disconnect(err, Local::now());
                    }
                    tray.set_tooltip("Q1mon · Disconnected");
                    ctx.request_repaint();
                }
            }
        }

        if let Some(serial) = port.as_mut() {
            match query_q1(serial.as_mut()) {
                Ok(reading) => {
                    consecutive_errors = 0;
                    if !rating_resolved {
                        let queried = query_rating(serial.as_mut())
                            .or_else(|| query_rating(serial.as_mut()))
                            .filter(|&nominal| {
                                nominal_matches_pack_reading(reading.battery_voltage, nominal)
                            });
                        if let Ok(mut guard) = state.lock() {
                            if let Some(nominal) = queried {
                                guard.set_nominal_battery_voltage(Some(nominal));
                            } else if guard.nominal_battery_voltage.is_none() {
                                let inferred = infer_nominal_pack_voltage(reading.battery_voltage);
                                guard.set_nominal_battery_voltage(inferred);
                            }
                        }
                        rating_resolved = true;
                    }
                    let (actions, tip) = {
                        let mut guard = state.lock().expect("state lock poisoned");
                        let actions = guard.apply_reading(reading, Local::now());
                        let pack_v = guard.battery_pack_voltage.unwrap_or(0.0);
                        let tip = format!(
                            "Q1mon · {} ({}%, {:.1} V)",
                            guard.ups_state.label(),
                            guard.battery_percent,
                            pack_v
                        );
                        (actions, tip)
                    };
                    tray.set_tooltip(&tip);
                    execute_safety_actions(&actions, &tray, false);
                }
                Err(err) => {
                    consecutive_errors = consecutive_errors.saturating_add(1);
                    if consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                        consecutive_errors = 0;
                        port = None;
                        if let Ok(mut guard) = state.lock() {
                            guard.apply_disconnect(err, Local::now());
                        }
                        tray.set_tooltip("Q1mon · Disconnected");
                    }
                }
            }
            ctx.request_repaint();
        }

        if let Ok(mut guard) = state.lock() {
            let active = guard.refresh_shutdown_active(Local::now());
            tray.set_shutdown_active(active);
        }

        let elapsed = tick_start.elapsed();
        if elapsed < POLL_INTERVAL {
            let remaining = POLL_INTERVAL - elapsed;
            if let Ok(cmd) = rx.recv_timeout(remaining) {
                handle_command(
                    cmd,
                    &mut active_port_name,
                    &mut port,
                    &mut consecutive_errors,
                    &pctx,
                );
            }
        }
    }
}

fn execute_safety_actions(actions: &[SafetyAction], tray: &TrayHandle, mock: bool) {
    for action in actions {
        match action {
            SafetyAction::NotifyOutage { pct, pack_v } => {
                tray.notify(
                    "Q1mon — On Battery",
                    &format!("Utility power lost ({pct}%, {pack_v:.1} V)"),
                    NotifyKind::Warning,
                );
            }
            SafetyAction::NotifyRestored { pct, pack_v } => {
                tray.notify(
                    "Q1mon — Power Restored",
                    &format!("AC power restored ({pct}%, {pack_v:.1} V)"),
                    NotifyKind::Info,
                );
            }
            SafetyAction::NotifyCritical { pct, pack_v } => {
                tray.notify(
                    "Q1mon — Battery Critical",
                    &format!("Battery at {pct}% ({pack_v:.1} V). Save your work."),
                    NotifyKind::Error,
                );
            }
            SafetyAction::TriggerShutdown { pct, pack_v } => {
                tray.set_shutdown_active(true);
                if !mock {
                    spawn_shutdown_cmd(&[
                        "/s",
                        "/t",
                        "30",
                        "/c",
                        "Q1mon: UPS battery critical (<= 25%). Shutting down in 30s.",
                    ]);
                }
                let prefix = if mock { "[MOCK] " } else { "" };
                tray.notify(
                    "Q1mon — Auto-Shutdown in 30s",
                    &format!(
                        "{prefix}Critical battery ({pct}%, {pack_v:.1} V). Click Cancel in Q1mon to abort."
                    ),
                    NotifyKind::Error,
                );
            }
            SafetyAction::CancelShutdown { user_cancelled } => {
                tray.set_shutdown_active(false);
                if !mock {
                    spawn_shutdown_cmd(&["/a"]);
                }
                let msg = if *user_cancelled {
                    "Auto-shutdown cancelled by user."
                } else {
                    "Utility power restored. Auto-shutdown aborted."
                };
                tray.notify("Q1mon — Shutdown Cancelled", msg, NotifyKind::Info);
            }
        }
    }
}

fn spawn_shutdown_cmd(args: &[&str]) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("shutdown")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(not(windows))]
    let _ = (Command::new("echo"), args);
}

fn open_q1_port(port_name: &str) -> Result<Box<dyn SerialPort>, String> {
    serialport::new(port_name, 2400)
        .data_bits(DataBits::Eight)
        .parity(Parity::None)
        .stop_bits(StopBits::One)
        .flow_control(FlowControl::None)
        .timeout(SERIAL_TIMEOUT)
        .open()
        .map_err(|e| format!("{port_name}: {e}"))
}

fn exchange_frame(
    port: &mut dyn SerialPort,
    command: &[u8],
    start_byte: u8,
) -> Result<String, String> {
    let _ = port.clear(serialport::ClearBuffer::Input);
    port.write_all(command)
        .map_err(|e| format!("write error: {e}"))?;
    let _ = port.flush();

    read_frame(port, start_byte, Instant::now() + SERIAL_TIMEOUT)
}

fn read_frame(
    reader: &mut dyn std::io::Read,
    start_byte: u8,
    deadline: Instant,
) -> Result<String, String> {
    let mut buf = [0u8; 128];
    let mut collected = Vec::with_capacity(64);
    let mut start_pos: Option<usize> = None;

    while Instant::now() < deadline && collected.len() < 256 {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for &b in &buf[..n] {
                    if start_pos.is_none() {
                        if b == start_byte {
                            start_pos = Some(collected.len());
                            collected.push(b);
                        }
                        continue; // discard trailing \n, \0, and command echo
                    }
                    if b == b'\r' || b == b'\n' {
                        return Ok(String::from_utf8_lossy(&collected).into_owned());
                    }
                    collected.push(b);
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {
                if start_pos.is_some() {
                    break;
                }
            }
            Err(e) => return Err(format!("read error: {e}")),
        }
    }

    if start_pos.is_none() {
        return Err("timeout waiting for UPS response".to_string());
    }
    Ok(String::from_utf8_lossy(&collected).into_owned())
}

fn query_rating(port: &mut dyn SerialPort) -> Option<f32> {
    let text = exchange_frame(port, b"F\r", b'#').ok()?;
    parse_f_rating_response(&text)
        .ok()
        .map(|r| r.battery_nominal_voltage)
        .filter(|&v| v.is_finite() && (6.0..=240.0).contains(&v))
}

fn query_q1(port: &mut dyn SerialPort) -> Result<Q1Reading, String> {
    let text = exchange_frame(port, b"Q1\r", b'(')?;
    parse_q1_response(&text).map_err(|e| e.to_string())
}

/// Deterministic mock loop activated only via `--mock` CLI flag for UI testing without hardware.
fn run_mock_loop(
    state: Arc<Mutex<MonitorState>>,
    rx: mpsc::Receiver<PollerCommand>,
    ctx: egui::Context,
    tray: TrayHandle,
) {
    let mut tick: u64 = 0;
    let mut dummy_port: Option<Box<dyn SerialPort>> = None;
    let mut dummy_errors: u8 = 0;
    let mut active_port_name = "MOCK".to_string();
    let pctx = PollerCtx {
        state: &state,
        tray: &tray,
        ctx: &ctx,
        mock: true,
    };

    {
        let mut guard = state.lock().expect("state lock poisoned");
        guard.available_ports = vec!["COM3".to_string(), "MOCK".to_string()];
        guard.set_nominal_battery_voltage(Some(12.0));
        let now = Local::now();
        for i in (1..=60).rev() {
            let phase = (i as f32) * 0.25;
            let inv = 220.0 + phase.sin() * 2.2;
            let outv = inv - 0.4;
            let sample_time = now - chrono::Duration::seconds(i * 15);
            let _ = guard.apply_reading(
                Q1Reading {
                    input_voltage: inv,
                    fault_voltage: inv,
                    output_voltage: outv,
                    load_percent: 16,
                    frequency_hz: 50.0,
                    battery_voltage: 13.5,
                    temperature_c: Some(30.0),
                    status: UpsStatusFlags {
                        standby_type: true,
                        beeper_on: true,
                        ..UpsStatusFlags::default()
                    },
                },
                sample_time,
            );
        }
    }
    ctx.request_repaint();

    loop {
        while let Ok(cmd) = rx.try_recv() {
            handle_command(
                cmd,
                &mut active_port_name,
                &mut dummy_port,
                &mut dummy_errors,
                &pctx,
            );
        }

        let phase = (tick as f32) * 0.2;
        let cycle = tick % 46;
        let reading = match cycle {
            0..=11 => Q1Reading {
                input_voltage: 220.4 + phase.sin() * 1.1,
                fault_voltage: 220.4,
                output_voltage: 220.0 + phase.sin() * 1.0,
                load_percent: 16 + ((tick % 3) as u8),
                frequency_hz: 50.0,
                battery_voltage: 13.5,
                temperature_c: Some(30.0),
                status: UpsStatusFlags {
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
            12..=19 => Q1Reading {
                input_voltage: 186.5 + phase.cos() * 1.5,
                fault_voltage: 186.5,
                output_voltage: 217.8,
                load_percent: 22,
                frequency_hz: 50.0,
                battery_voltage: 13.5,
                temperature_c: Some(31.5),
                status: UpsStatusFlags {
                    avr_active: true,
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
            20..=26 => Q1Reading {
                input_voltage: 0.0,
                fault_voltage: 0.0,
                output_voltage: 219.2,
                load_percent: 24,
                frequency_hz: 50.0,
                battery_voltage: 12.6 - ((cycle - 20) as f32) * 0.12,
                temperature_c: Some(34.0),
                status: UpsStatusFlags {
                    utility_fail: true,
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
            27..=40 => Q1Reading {
                input_voltage: 0.0,
                fault_voltage: 0.0,
                output_voltage: 216.0,
                load_percent: 24,
                frequency_hz: 50.0,
                battery_voltage: 11.3,
                temperature_c: Some(36.0),
                status: UpsStatusFlags {
                    utility_fail: true,
                    battery_low: true,
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
            _ => Q1Reading {
                input_voltage: 221.0 + phase.sin() * 0.8,
                fault_voltage: 221.0,
                output_voltage: 220.6 + phase.sin() * 0.8,
                load_percent: 17,
                frequency_hz: 50.0,
                battery_voltage: 14.2,
                temperature_c: Some(32.0),
                status: UpsStatusFlags {
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
        };

        let (actions, tip) = {
            let mut guard = state.lock().expect("state lock poisoned");
            let actions = guard.apply_reading(reading, Local::now());
            let pack_v = guard.battery_pack_voltage.unwrap_or(0.0);
            let tip = format!(
                "Q1mon [MOCK] · {} ({}%, {:.1} V)",
                guard.ups_state.label(),
                guard.battery_percent,
                pack_v
            );
            (actions, tip)
        };
        tray.set_tooltip(&tip);
        execute_safety_actions(&actions, &tray, true);
        if let Ok(mut guard) = state.lock() {
            let active = guard.refresh_shutdown_active(Local::now());
            tray.set_shutdown_active(active);
        }
        ctx.request_repaint();

        tick = tick.wrapping_add(1);
        if let Ok(cmd) = rx.recv_timeout(POLL_INTERVAL) {
            handle_command(
                cmd,
                &mut active_port_name,
                &mut dummy_port,
                &mut dummy_errors,
                &pctx,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    struct ChunkedReader {
        chunks: Vec<Vec<u8>>,
        idx: usize,
    }

    impl std::io::Read for ChunkedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.idx >= self.chunks.len() {
                return Ok(0);
            }
            let chunk = &self.chunks[self.idx];
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            self.idx += 1;
            Ok(n)
        }
    }

    #[test]
    fn read_frame_discards_leading_noise_nulls_and_echo() {
        let mut reader = ChunkedReader {
            chunks: vec![
                b"\n\0\0Q1\r".to_vec(),
                b"(220.1 220.1 ".to_vec(),
                b"219.7 016 50.0 13.5 --.- 00001001\r\n".to_vec(),
            ],
            idx: 0,
        };
        let frame = read_frame(&mut reader, b'(', Instant::now() + Duration::from_secs(1))
            .expect("should extract Q1 frame");
        assert_eq!(frame, "(220.1 220.1 219.7 016 50.0 13.5 --.- 00001001");
        let parsed = parse_q1_response(&frame).expect("extracted frame should parse");
        assert_eq!(parsed.temperature_c, None);
    }

    #[test]
    fn read_frame_extracts_rating_and_rejects_missing_start_byte() {
        let mut rating_reader = Cursor::new(b"\0#220.0 003 12.00 50.0\r");
        let rating =
            read_frame(&mut rating_reader, b'#', Instant::now() + Duration::from_secs(1))
                .expect("should extract F frame");
        assert_eq!(rating, "#220.0 003 12.00 50.0");

        let mut noise_only = Cursor::new(b"\n\0Q1\r");
        let err = read_frame(&mut noise_only, b'(', Instant::now() + Duration::from_secs(1))
            .expect_err("should fail without start byte");
        assert!(err.contains("timeout"));
    }
}
