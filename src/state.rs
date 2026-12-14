use std::collections::VecDeque;

use chrono::{DateTime, Local};

use crate::protocol::{
    Q1Reading, UpsState, battery_voltage_to_percent, classify_ups_state, pack_battery_voltage,
};

const HISTORY_WINDOW_SECS: i64 = 24 * 60 * 60;
const SAMPLE_INTERVAL_SECS: i64 = 5;
const MAX_HISTORY_SAMPLES: usize = 17_500;
const MAX_EVENTS: usize = 500;

/// Single voltage telemetry point for the 24h Input/Output chart.
#[derive(Debug, Clone)]
pub struct VoltageSample {
    pub timestamp: DateTime<Local>,
    pub input_voltage: f32,
    pub output_voltage: f32,
}

/// Chronological state-transition log entry.
#[derive(Debug, Clone)]
pub struct EventEntry {
    pub timestamp: DateTime<Local>,
    pub state: UpsState,
    pub message: String,
}

/// Complete runtime monitor state shared between the poller thread and UI.
#[derive(Debug)]
pub struct MonitorState {
    pub port_name: String,
    pub available_ports: Vec<String>,
    pub connected: bool,
    pub ups_state: UpsState,
    pub latest: Option<Q1Reading>,
    pub nominal_battery_voltage: Option<f32>,
    pub battery_pack_voltage: Option<f32>,
    pub battery_percent: u8,
    pub last_error: Option<String>,
    pub voltage_history: VecDeque<VoltageSample>,
    pub events: VecDeque<EventEntry>,
    has_ever_connected: bool,
    last_low_battery_alert: bool,
}

impl MonitorState {
    pub fn new(port_name: impl Into<String>) -> Self {
        Self {
            port_name: port_name.into(),
            available_ports: Vec::new(),
            connected: false,
            ups_state: UpsState::Disconnected,
            latest: None,
            nominal_battery_voltage: None,
            battery_pack_voltage: None,
            battery_percent: 0,
            last_error: None,
            voltage_history: VecDeque::with_capacity(1024),
            events: VecDeque::with_capacity(64),
            has_ever_connected: false,
            last_low_battery_alert: false,
        }
    }

    /// Stores the nominal battery pack voltage discovered via `F\r` on connect.
    pub fn set_nominal_battery_voltage(&mut self, nominal: Option<f32>) {
        self.nominal_battery_voltage = nominal;
    }

    /// Updates port name when the user selects another COM port from the top bar.
    pub fn set_port(&mut self, port_name: String, now: DateTime<Local>) {
        if self.port_name == port_name {
            return;
        }
        self.port_name = port_name.clone();
        self.connected = false;
        self.ups_state = UpsState::Disconnected;
        self.latest = None;
        self.nominal_battery_voltage = None;
        self.battery_pack_voltage = None;
        self.last_error = Some(format!("Switching to {port_name}..."));
        self.push_event(now, UpsState::Disconnected, format!("Switched port to {port_name}"));
    }

    /// Applies a fresh `Q1` reading, records 24h voltage samples, and logs state transitions.
    pub fn apply_reading(&mut self, reading: Q1Reading, now: DateTime<Local>) {
        let pack_v = pack_battery_voltage(reading.battery_voltage, self.nominal_battery_voltage);
        let pct = battery_voltage_to_percent(reading.battery_voltage, self.nominal_battery_voltage);
        let next_state = classify_ups_state(&reading, pct, self.nominal_battery_voltage);
        let prev_state = self.ups_state;
        let was_connected = self.connected;

        self.connected = true;
        self.last_error = None;
        self.latest = Some(reading);
        self.battery_pack_voltage = Some(pack_v);
        self.battery_percent = pct;
        self.ups_state = next_state;

        self.record_voltage_sample(reading.input_voltage, reading.output_voltage, now);

        if !was_connected {
            let msg = if self.has_ever_connected {
                format!("Restored ({next_state})")
            } else {
                format!("Connected on {} ({next_state})", self.port_name)
            };
            self.has_ever_connected = true;
            self.push_event(now, next_state, msg);
        } else if prev_state != next_state {
            let msg = match (prev_state, next_state) {
                (UpsState::OnBattery | UpsState::Critical | UpsState::Avr, UpsState::Online | UpsState::Charging) => {
                    format!("{prev_state} → {next_state} (Restored)")
                }
                (_, UpsState::Critical) => {
                    if reading.status.battery_low {
                        format!("{prev_state} → Critical (Low Battery flag)")
                    } else if pct <= 20 {
                        format!("{prev_state} → Critical (Battery <= 20%)")
                    } else {
                        format!("{prev_state} → Critical (UPS Fault)")
                    }
                }
                _ => format!("{prev_state} → {next_state}"),
            };
            self.push_event(now, next_state, msg);
        } else if pct <= 20 && !self.last_low_battery_alert {
            self.push_event(now, next_state, "Battery <= 20%".to_string());
        }

        self.last_low_battery_alert = pct <= 20 || reading.status.battery_low;
    }

    /// Marks the monitor disconnected and logs a transition if previously connected.
    pub fn apply_disconnect(&mut self, reason: impl Into<String>, now: DateTime<Local>) {
        let reason = reason.into();
        let was_connected = self.connected;
        let prev_state = self.ups_state;

        self.connected = false;
        self.ups_state = UpsState::Disconnected;
        self.nominal_battery_voltage = None;
        self.battery_pack_voltage = None;
        self.last_error = Some(reason.clone());

        if was_connected {
            self.push_event(
                now,
                UpsState::Disconnected,
                format!("{prev_state} → Disconnected ({reason})"),
            );
        }
    }

    fn record_voltage_sample(&mut self, input_voltage: f32, output_voltage: f32, now: DateTime<Local>) {
        let should_push = match self.voltage_history.back() {
            None => true,
            Some(last) => {
                let dt = (now.timestamp() - last.timestamp.timestamp()).abs();
                let dv = (input_voltage - last.input_voltage).abs()
                    .max((output_voltage - last.output_voltage).abs());
                dt >= SAMPLE_INTERVAL_SECS || dv >= 1.5
            }
        };

        if should_push {
            self.voltage_history.push_back(VoltageSample {
                timestamp: now,
                input_voltage,
                output_voltage,
            });
        }

        let cutoff = now.timestamp() - HISTORY_WINDOW_SECS;
        while let Some(front) = self.voltage_history.front() {
            if front.timestamp.timestamp() < cutoff || self.voltage_history.len() > MAX_HISTORY_SAMPLES {
                self.voltage_history.pop_front();
            } else {
                break;
            }
        }
    }

    fn push_event(&mut self, timestamp: DateTime<Local>, state: UpsState, message: String) {
        self.events.push_back(EventEntry {
            timestamp,
            state,
            message,
        });
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::protocol::parse_q1_response;

    #[test]
    fn logs_state_transitions_and_restoration() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();

        let online = parse_q1_response("(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r").unwrap();
        state.apply_reading(online, t0);
        assert_eq!(state.ups_state, UpsState::Online);
        assert_eq!(state.events.len(), 1);
        assert!(state.events[0].message.contains("Connected"));

        let on_batt = parse_q1_response("(000.0 000.0 219.0 022 50.0 12.2 31.0 10001001\r").unwrap();
        state.apply_reading(on_batt, t0 + chrono::Duration::seconds(6));
        assert_eq!(state.ups_state, UpsState::OnBattery);
        assert_eq!(state.events.back().unwrap().message, "Online → On Battery");

        let critical = parse_q1_response("(000.0 000.0 215.0 022 50.0 11.4 33.0 11001001\r").unwrap();
        state.apply_reading(critical, t0 + chrono::Duration::seconds(12));
        assert_eq!(state.ups_state, UpsState::Critical);
        assert!(state.events.back().unwrap().message.contains("Critical"));

        state.apply_reading(online, t0 + chrono::Duration::seconds(18));
        assert_eq!(state.ups_state, UpsState::Online);
        assert!(state.events.back().unwrap().message.contains("Restored"));
    }

    #[test]
    fn prunes_samples_older_than_24_hours() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 1, 0, 0).unwrap();
        let online = parse_q1_response("(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r").unwrap();

        state.apply_reading(online, t0);
        state.apply_reading(online, t0 + chrono::Duration::hours(25));

        assert_eq!(state.voltage_history.len(), 1);
        assert_eq!(
            state.voltage_history[0].timestamp,
            t0 + chrono::Duration::hours(25)
        );
    }

    #[test]
    fn disconnect_logs_once_per_drop() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();
        let online = parse_q1_response("(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r").unwrap();

        state.apply_reading(online, t0);
        state.apply_disconnect("Access denied", t0 + chrono::Duration::seconds(2));
        state.apply_disconnect("Access denied", t0 + chrono::Duration::seconds(3));

        assert_eq!(state.ups_state, UpsState::Disconnected);
        assert_eq!(state.events.len(), 2);
        assert!(state.events.back().unwrap().message.contains("Disconnected"));
    }
}
