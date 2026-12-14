use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use chrono::Local;
use eframe::egui;
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};

use crate::protocol::{
    Q1Reading, UpsStatusFlags, parse_f_rating_response, parse_q1_response,
};
use crate::state::MonitorState;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const SERIAL_TIMEOUT: Duration = Duration::from_millis(750);

/// Commands sent from the UI to the background poller thread.
#[derive(Debug, Clone)]
pub enum PollerCommand {
    SetPort(String),
    RefreshPorts,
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
    ctx: egui::Context,
    mock: bool,
) -> mpsc::Sender<PollerCommand> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("q1mon-poller".to_string())
        .spawn(move || {
            if mock {
                run_mock_loop(state, rx, ctx);
            } else {
                run_serial_loop(state, rx, ctx);
            }
        })
        .expect("failed to spawn poller thread");
    tx
}

fn run_serial_loop(
    state: Arc<Mutex<MonitorState>>,
    rx: mpsc::Receiver<PollerCommand>,
    ctx: egui::Context,
) {
    let mut active_port_name = {
        let mut guard = state.lock().expect("state lock poisoned");
        guard.available_ports = list_available_ports();
        guard.port_name.clone()
    };
    ctx.request_repaint();

    let mut port: Option<Box<dyn SerialPort>> = None;
    let mut last_port_scan = Instant::now();

    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                PollerCommand::SetPort(new_port) => {
                    if new_port != active_port_name {
                        active_port_name = new_port.clone();
                        port = None;
                        let mut guard = state.lock().expect("state lock poisoned");
                        guard.set_port(new_port, Local::now());
                        guard.available_ports = list_available_ports();
                        ctx.request_repaint();
                    }
                }
                PollerCommand::RefreshPorts => {
                    let ports = list_available_ports();
                    let mut guard = state.lock().expect("state lock poisoned");
                    guard.available_ports = ports;
                    ctx.request_repaint();
                }
            }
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
                Ok(mut opened) => {
                    let nominal = query_rating(opened.as_mut());
                    if let Ok(mut guard) = state.lock() {
                        guard.set_nominal_battery_voltage(nominal);
                    }
                    port = Some(opened);
                }
                Err(err) => {
                    if let Ok(mut guard) = state.lock() {
                        guard.apply_disconnect(err, Local::now());
                    }
                    ctx.request_repaint();
                }
            }
        }

        if let Some(serial) = port.as_mut() {
            match query_q1(serial.as_mut()) {
                Ok(reading) => {
                    if let Ok(mut guard) = state.lock() {
                        guard.apply_reading(reading, Local::now());
                    }
                }
                Err(err) => {
                    port = None;
                    if let Ok(mut guard) = state.lock() {
                        guard.apply_disconnect(err, Local::now());
                    }
                }
            }
            ctx.request_repaint();
        }

        let elapsed = tick_start.elapsed();
        if elapsed < POLL_INTERVAL {
            let remaining = POLL_INTERVAL - elapsed;
            if let Ok(cmd) = rx.recv_timeout(remaining) {
                match cmd {
                    PollerCommand::SetPort(new_port) if new_port != active_port_name => {
                        active_port_name = new_port.clone();
                        port = None;
                        if let Ok(mut guard) = state.lock() {
                            guard.set_port(new_port, Local::now());
                            guard.available_ports = list_available_ports();
                        }
                        ctx.request_repaint();
                    }
                    PollerCommand::RefreshPorts | PollerCommand::SetPort(_) => {
                        if let Ok(mut guard) = state.lock() {
                            guard.available_ports = list_available_ports();
                        }
                        ctx.request_repaint();
                    }
                }
            }
        }
    }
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

fn exchange_frame(port: &mut dyn SerialPort, command: &[u8]) -> Result<String, String> {
    let _ = port.clear(serialport::ClearBuffer::Input);
    port.write_all(command)
        .map_err(|e| format!("write error: {e}"))?;
    let _ = port.flush();

    let mut buf = [0u8; 128];
    let mut collected = Vec::with_capacity(64);
    let deadline = Instant::now() + SERIAL_TIMEOUT;

    while Instant::now() < deadline && collected.len() < 128 {
        match port.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                collected.extend_from_slice(&buf[..n]);
                if collected.contains(&b'\r') || collected.contains(&b'\n') {
                    break;
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::TimedOut => {
                if !collected.is_empty() {
                    break;
                }
            }
            Err(e) => return Err(format!("read error: {e}")),
        }
    }

    if collected.is_empty() {
        return Err("timeout waiting for UPS response".to_string());
    }

    Ok(String::from_utf8_lossy(&collected).into_owned())
}

fn query_rating(port: &mut dyn SerialPort) -> Option<f32> {
    let text = exchange_frame(port, b"F\r").ok()?;
    parse_f_rating_response(&text)
        .ok()
        .map(|r| r.battery_nominal_voltage)
}

fn query_q1(port: &mut dyn SerialPort) -> Result<Q1Reading, String> {
    let text = exchange_frame(port, b"Q1\r")?;
    parse_q1_response(&text).map_err(|e| e.to_string())
}

/// Deterministic mock loop activated only via `--mock` CLI flag for UI testing without hardware.
fn run_mock_loop(
    state: Arc<Mutex<MonitorState>>,
    rx: mpsc::Receiver<PollerCommand>,
    ctx: egui::Context,
) {
    let mut tick: u64 = 0;

    {
        let mut guard = state.lock().expect("state lock poisoned");
        guard.available_ports = vec!["COM3".to_string(), "MOCK".to_string()];
        guard.set_nominal_battery_voltage(Some(12.0));
        // Seed a realistic recent voltage history curve so the 24h drawer is immediately legible.
        let now = Local::now();
        for i in (1..=60).rev() {
            let phase = (i as f32) * 0.25;
            let inv = 220.0 + phase.sin() * 2.2;
            let outv = inv - 0.4;
            let sample_time = now - chrono::Duration::seconds(i * 15);
            guard.apply_reading(
                Q1Reading {
                    input_voltage: inv,
                    fault_voltage: inv,
                    output_voltage: outv,
                    load_percent: 16,
                    frequency_hz: 50.0,
                    battery_voltage: 13.5,
                    temperature_c: 30.0,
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
            if let PollerCommand::SetPort(p) = cmd
                && let Ok(mut guard) = state.lock()
            {
                guard.set_port(p, Local::now());
            }
        }

        let phase = (tick as f32) * 0.2;
        let cycle = tick % 40;
        let reading = match cycle {
            0..=11 => Q1Reading {
                input_voltage: 220.4 + phase.sin() * 1.1,
                fault_voltage: 220.4,
                output_voltage: 220.0 + phase.sin() * 1.0,
                load_percent: 16 + ((tick % 3) as u8),
                frequency_hz: 50.0,
                battery_voltage: 13.5,
                temperature_c: 30.0,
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
                temperature_c: 31.5,
                status: UpsStatusFlags {
                    avr_active: true,
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
            20..=27 => Q1Reading {
                input_voltage: 0.0,
                fault_voltage: 0.0,
                output_voltage: 219.2,
                load_percent: 24,
                frequency_hz: 50.0,
                battery_voltage: 12.6 - ((cycle - 20) as f32) * 0.14,
                temperature_c: 34.0,
                status: UpsStatusFlags {
                    utility_fail: true,
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
            28..=32 => Q1Reading {
                input_voltage: 0.0,
                fault_voltage: 0.0,
                output_voltage: 216.0,
                load_percent: 24,
                frequency_hz: 50.0,
                battery_voltage: 11.3,
                temperature_c: 36.0,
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
                temperature_c: 32.0,
                status: UpsStatusFlags {
                    standby_type: true,
                    beeper_on: true,
                    ..UpsStatusFlags::default()
                },
            },
        };

        if let Ok(mut guard) = state.lock() {
            guard.apply_reading(reading, Local::now());
        }
        ctx.request_repaint();

        tick = tick.wrapping_add(1);
        match rx.recv_timeout(POLL_INTERVAL) {
            Ok(PollerCommand::SetPort(p)) => {
                if let Ok(mut guard) = state.lock() {
                    guard.set_port(p, Local::now());
                }
            }
            Ok(PollerCommand::RefreshPorts) | Err(_) => {}
        }
    }
}
