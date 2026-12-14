use std::collections::VecDeque;

use chrono::{DateTime, Duration, Local};

use crate::protocol::{
    Q1Reading, UpsState, classify_ups_state, estimate_battery_percent, infer_nominal_pack_voltage,
    pack_battery_voltage,
};

const HISTORY_WINDOW_SECS: i64 = 24 * 60 * 60;
const SAMPLE_INTERVAL_SECS: i64 = 5;
const MAX_HISTORY_SAMPLES: usize = 17_500;
const MAX_EVENTS: usize = 500;

pub const OUTAGE_NOTIFY_DEBOUNCE_SECS: i64 = 3;
pub const SHUTDOWN_DEBOUNCE_SECS: i64 = 12;
pub const SHUTDOWN_COUNTDOWN_SECS: i64 = 30;
pub const AUTO_SHUTDOWN_THRESHOLD_PCT: u8 = 25;

/// Side-effect actions emitted by [`MonitorState`] for the poller/tray agent to execute.
#[derive(Debug, Clone, PartialEq)]
pub enum SafetyAction {
    NotifyOutage { pct: u8, pack_v: f32 },
    NotifyRestored { pct: u8, pack_v: f32 },
    NotifyCritical { pct: u8, pack_v: f32 },
    TriggerShutdown { pct: u8, pack_v: f32 },
    CancelShutdown { user_cancelled: bool },
}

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
    pub auto_shutdown_enabled: bool,
    pub shutdown_deadline: Option<DateTime<Local>>,
    pub voltage_history: VecDeque<VoltageSample>,
    pub events: VecDeque<EventEntry>,
    has_ever_connected: bool,
    last_low_battery_alert: bool,
    outage_since: Option<DateTime<Local>>,
    outage_notified: bool,
    critical_since: Option<DateTime<Local>>,
    critical_notified: bool,
    shutdown_triggered_this_outage: bool,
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
            auto_shutdown_enabled: false,
            shutdown_deadline: None,
            voltage_history: VecDeque::with_capacity(1024),
            events: VecDeque::with_capacity(64),
            has_ever_connected: false,
            last_low_battery_alert: false,
            outage_since: None,
            outage_notified: false,
            critical_since: None,
            critical_notified: false,
            shutdown_triggered_this_outage: false,
        }
    }

    /// Stores the nominal battery pack voltage discovered via `F\r` on connect.
    pub fn set_nominal_battery_voltage(&mut self, nominal: Option<f32>) {
        self.nominal_battery_voltage = nominal;
    }

    /// Enables or disables automatic shutdown, cancelling any active countdown when turned off.
    pub fn set_auto_shutdown(&mut self, enabled: bool, now: DateTime<Local>) -> Vec<SafetyAction> {
        self.auto_shutdown_enabled = enabled;
        if !enabled {
            return self.cancel_shutdown_manual(now);
        }
        Vec::new()
    }

    /// Cancels an active auto-shutdown countdown manually.
    pub fn cancel_shutdown_manual(&mut self, now: DateTime<Local>) -> Vec<SafetyAction> {
        if self.shutdown_deadline.take().is_some() {
            self.push_event(
                now,
                self.ups_state,
                "Auto-shutdown cancelled by user".to_string(),
            );
            return vec![SafetyAction::CancelShutdown {
                user_cancelled: true,
            }];
        }
        Vec::new()
    }

    /// Remaining seconds of an active auto-shutdown countdown, if any.
    pub fn shutdown_remaining_secs(&self, now: DateTime<Local>) -> Option<i64> {
        self.shutdown_deadline
            .filter(|deadline| *deadline > now)
            .map(|deadline| (deadline - now).num_seconds().max(0))
    }

    /// Clears an expired auto-shutdown deadline (after a 3s grace period) and reports whether
    /// a countdown is active.
    pub fn refresh_shutdown_active(&mut self, now: DateTime<Local>) -> bool {
        if let Some(deadline) = self.shutdown_deadline
            && now >= deadline + Duration::seconds(3)
        {
            self.shutdown_deadline = None;
        }
        self.shutdown_deadline.is_some()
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
        self.outage_since = None;
        self.outage_notified = false;
        self.critical_since = None;
        self.critical_notified = false;
        self.shutdown_triggered_this_outage = false;
        self.last_low_battery_alert = false;
        self.last_error = Some(format!("Switching to {port_name}..."));
        self.push_event(
            now,
            UpsState::Disconnected,
            format!("Switched port to {port_name}"),
        );
    }

    /// Applies a fresh `Q1` reading, records 24h voltage samples, logs state transitions,
    /// and evaluates debounced notification & auto-shutdown safety actions.
    pub fn apply_reading(&mut self, reading: Q1Reading, now: DateTime<Local>) -> Vec<SafetyAction> {
        if self.nominal_battery_voltage.is_none() {
            self.nominal_battery_voltage = infer_nominal_pack_voltage(reading.battery_voltage);
        }

        let pack_v = pack_battery_voltage(reading.battery_voltage, self.nominal_battery_voltage);
        let pct = estimate_battery_percent(
            reading.battery_voltage,
            self.nominal_battery_voltage,
            reading.status.utility_fail,
            reading.load_percent,
        );
        let prev_state = self.ups_state;
        let next_state =
            classify_ups_state(&reading, pct, self.nominal_battery_voltage, prev_state);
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
                (
                    UpsState::OnBattery | UpsState::Critical | UpsState::Avr,
                    UpsState::Online | UpsState::Charging,
                ) => {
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

        self.evaluate_safety(reading, pct, pack_v, now)
    }

    fn evaluate_safety(
        &mut self,
        reading: Q1Reading,
        pct: u8,
        pack_v: f32,
        now: DateTime<Local>,
    ) -> Vec<SafetyAction> {
        let mut actions = Vec::new();

        if let Some(deadline) = self.shutdown_deadline
            && now >= deadline + Duration::seconds(3)
        {
            self.shutdown_deadline = None;
        }

        if reading.status.utility_fail && !reading.status.test_active {
            let outage_start = *self.outage_since.get_or_insert(now);
            if !self.outage_notified
                && (now - outage_start).num_seconds() >= OUTAGE_NOTIFY_DEBOUNCE_SECS
            {
                self.outage_notified = true;
                actions.push(SafetyAction::NotifyOutage { pct, pack_v });
            }

            let is_low_or_critical =
                pct <= AUTO_SHUTDOWN_THRESHOLD_PCT || reading.status.battery_low;
            if is_low_or_critical {
                let crit_start = *self.critical_since.get_or_insert(now);
                if (now - crit_start).num_seconds() >= SHUTDOWN_DEBOUNCE_SECS {
                    if self.auto_shutdown_enabled {
                        if self.shutdown_deadline.is_none() && !self.shutdown_triggered_this_outage
                        {
                            self.shutdown_deadline =
                                Some(now + Duration::seconds(SHUTDOWN_COUNTDOWN_SECS));
                            self.shutdown_triggered_this_outage = true;
                            self.push_event(
                                now,
                                self.ups_state,
                                format!(
                                    "Auto-shutdown scheduled ({SHUTDOWN_COUNTDOWN_SECS}s, {pct}%)"
                                ),
                            );
                            actions.push(SafetyAction::TriggerShutdown { pct, pack_v });
                        }
                    } else if !self.critical_notified {
                        self.critical_notified = true;
                        actions.push(SafetyAction::NotifyCritical { pct, pack_v });
                    }
                }
            } else {
                self.critical_since = None;
            }
        } else {
            self.outage_since = None;
            self.critical_since = None;
            self.critical_notified = false;
            self.shutdown_triggered_this_outage = false;

            if self.shutdown_deadline.take().is_some() {
                self.push_event(
                    now,
                    self.ups_state,
                    "Auto-shutdown cancelled (Power restored)".to_string(),
                );
                actions.push(SafetyAction::CancelShutdown {
                    user_cancelled: false,
                });
            }

            if self.outage_notified {
                self.outage_notified = false;
                actions.push(SafetyAction::NotifyRestored { pct, pack_v });
            }
        }

        actions
    }

    /// Marks the monitor disconnected and logs a transition if previously connected.
    /// Intentionally preserves `shutdown_deadline` if an auto-shutdown countdown is already
    /// running so the user continues to see the countdown banner and Cancel button.
    pub fn apply_disconnect(&mut self, reason: impl Into<String>, now: DateTime<Local>) {
        let reason = reason.into();
        let was_connected = self.connected;
        let prev_state = self.ups_state;

        self.connected = false;
        self.ups_state = UpsState::Disconnected;
        self.battery_pack_voltage = None;
        self.outage_since = None;
        self.critical_since = None;
        self.last_error = Some(reason.clone());

        if was_connected {
            self.push_event(
                now,
                UpsState::Disconnected,
                format!("{prev_state} → Disconnected ({reason})"),
            );
        }
    }

    fn record_voltage_sample(
        &mut self,
        input_voltage: f32,
        output_voltage: f32,
        now: DateTime<Local>,
    ) {
        let should_push = match self.voltage_history.back() {
            None => true,
            Some(last) => {
                let dt = (now.timestamp() - last.timestamp.timestamp()).abs();
                let dv = (input_voltage - last.input_voltage)
                    .abs()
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
            if front.timestamp.timestamp() < cutoff
                || self.voltage_history.len() > MAX_HISTORY_SAMPLES
            {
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

        let on_batt =
            parse_q1_response("(000.0 000.0 219.0 022 50.0 12.2 31.0 10001001\r").unwrap();
        state.apply_reading(on_batt, t0 + Duration::seconds(6));
        assert_eq!(state.ups_state, UpsState::OnBattery);
        assert_eq!(state.events.back().unwrap().message, "Online → On Battery");

        let critical =
            parse_q1_response("(000.0 000.0 215.0 022 50.0 11.4 33.0 11001001\r").unwrap();
        state.apply_reading(critical, t0 + Duration::seconds(12));
        assert_eq!(state.ups_state, UpsState::Critical);
        assert!(state.events.back().unwrap().message.contains("Critical"));

        state.apply_reading(online, t0 + Duration::seconds(18));
        assert_eq!(state.ups_state, UpsState::Online);
        assert!(state.events.back().unwrap().message.contains("Restored"));
    }

    #[test]
    fn debounces_short_flickers_and_notifies_real_outages() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();
        let online = parse_q1_response("(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r").unwrap();
        let on_batt =
            parse_q1_response("(000.0 000.0 219.0 022 50.0 12.4 31.0 10001001\r").unwrap();

        // Short 2s flicker should NOT emit outage or restored notifications
        assert!(state.apply_reading(online, t0).is_empty());
        assert!(state.apply_reading(on_batt, t0 + Duration::seconds(1)).is_empty());
        assert!(state.apply_reading(on_batt, t0 + Duration::seconds(2)).is_empty());
        assert!(state.apply_reading(online, t0 + Duration::seconds(3)).is_empty());

        // Real outage >= 3s emits NotifyOutage once, then NotifyRestored when AC returns
        assert!(state.apply_reading(on_batt, t0 + Duration::seconds(10)).is_empty());
        let actions = state.apply_reading(on_batt, t0 + Duration::seconds(13));
        assert!(matches!(actions.as_slice(), [SafetyAction::NotifyOutage { .. }]));

        assert!(state.apply_reading(on_batt, t0 + Duration::seconds(15)).is_empty());

        let restored = state.apply_reading(online, t0 + Duration::seconds(16));
        assert!(matches!(restored.as_slice(), [SafetyAction::NotifyRestored { .. }]));
    }

    #[test]
    fn debounces_auto_shutdown_and_cancels_on_power_restore() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();
        state.set_auto_shutdown(true, t0);

        let online = parse_q1_response("(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r").unwrap();
        // 11.5V is ~18% (<= 25%)
        let low_batt =
            parse_q1_response("(000.0 000.0 218.0 025 50.0 11.5 32.0 10001001\r").unwrap();
        // 12.1V is 50% (> 25%)
        let mid_batt =
            parse_q1_response("(000.0 000.0 218.0 025 50.0 12.1 32.0 10001001\r").unwrap();

        state.apply_reading(online, t0);
        // Temporary sag <=25% for 6s then recovers to 50% -> must NOT trigger shutdown
        state.apply_reading(low_batt, t0 + Duration::seconds(1));
        state.apply_reading(low_batt, t0 + Duration::seconds(7));
        let recovery = state.apply_reading(mid_batt, t0 + Duration::seconds(8));
        assert!(!recovery.iter().any(|a| matches!(a, SafetyAction::TriggerShutdown { .. })));
        assert!(state.shutdown_deadline.is_none());

        // Continuous <=25% for 12s -> triggers shutdown
        state.apply_reading(low_batt, t0 + Duration::seconds(10));
        let before = state.apply_reading(low_batt, t0 + Duration::seconds(21));
        assert!(!before.iter().any(|a| matches!(a, SafetyAction::TriggerShutdown { .. })));

        let triggered = state.apply_reading(low_batt, t0 + Duration::seconds(22));
        assert!(triggered.iter().any(|a| matches!(a, SafetyAction::TriggerShutdown { .. })));
        assert!(state.shutdown_deadline.is_some());

        // AC returns during 30s countdown -> auto-cancels shutdown
        let cancelled = state.apply_reading(online, t0 + Duration::seconds(26));
        assert!(cancelled.contains(&SafetyAction::CancelShutdown { user_cancelled: false }));
        assert!(state.shutdown_deadline.is_none());
    }

    #[test]
    fn prunes_samples_older_than_24_hours() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 1, 0, 0).unwrap();
        let online = parse_q1_response("(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r").unwrap();

        state.apply_reading(online, t0);
        state.apply_reading(online, t0 + Duration::hours(25));

        assert_eq!(state.voltage_history.len(), 1);
        assert_eq!(state.voltage_history[0].timestamp, t0 + Duration::hours(25));
    }

    #[test]
    fn disconnect_logs_once_per_drop() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();
        let online = parse_q1_response("(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r").unwrap();

        state.apply_reading(online, t0);
        state.apply_disconnect("Access denied", t0 + Duration::seconds(2));
        state.apply_disconnect("Access denied", t0 + Duration::seconds(3));

        assert_eq!(state.ups_state, UpsState::Disconnected);
        assert_eq!(state.events.len(), 2);
        assert!(state.events.back().unwrap().message.contains("Disconnected"));
    }

    #[test]
    fn disconnect_preserves_active_shutdown_deadline() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();
        state.set_auto_shutdown(true, t0);

        let low_batt =
            parse_q1_response("(000.0 000.0 218.0 025 50.0 11.5 32.0 10001001\r").unwrap();
        state.apply_reading(low_batt, t0);
        let triggered = state.apply_reading(low_batt, t0 + Duration::seconds(SHUTDOWN_DEBOUNCE_SECS));
        assert!(triggered.iter().any(|a| matches!(a, SafetyAction::TriggerShutdown { .. })));
        let deadline = state.shutdown_deadline.expect("shutdown deadline must be active");

        state.apply_disconnect("timeout waiting for UPS response", t0 + Duration::seconds(15));

        assert_eq!(state.ups_state, UpsState::Disconnected);
        assert_eq!(state.shutdown_deadline, Some(deadline));
        assert_eq!(
            state.shutdown_remaining_secs(t0 + Duration::seconds(15)),
            Some(SHUTDOWN_COUNTDOWN_SECS - (15 - SHUTDOWN_DEBOUNCE_SECS))
        );

        let cancelled = state.cancel_shutdown_manual(t0 + Duration::seconds(16));
        assert_eq!(
            cancelled,
            vec![SafetyAction::CancelShutdown {
                user_cancelled: true
            }]
        );
        assert!(state.shutdown_deadline.is_none());
    }

    #[test]
    fn expired_shutdown_deadline_clears_active_flag() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();
        state.set_auto_shutdown(true, t0);

        let low_batt =
            parse_q1_response("(000.0 000.0 218.0 025 50.0 11.5 32.0 10001001\r").unwrap();
        state.apply_reading(low_batt, t0);
        state.apply_reading(low_batt, t0 + Duration::seconds(SHUTDOWN_DEBOUNCE_SECS));
        assert!(state.refresh_shutdown_active(t0 + Duration::seconds(SHUTDOWN_DEBOUNCE_SECS + 1)));

        let expired_at =
            t0 + Duration::seconds(SHUTDOWN_DEBOUNCE_SECS + SHUTDOWN_COUNTDOWN_SECS + 3);
        assert!(!state.refresh_shutdown_active(expired_at));
        assert!(state.shutdown_deadline.is_none());
        assert!(state.shutdown_remaining_secs(expired_at).is_none());

        // Subsequent low-battery readings during the same outage must not re-trigger shutdown
        let after_expiry = state.apply_reading(low_batt, expired_at + Duration::seconds(1));
        assert!(!after_expiry.iter().any(|a| matches!(a, SafetyAction::TriggerShutdown { .. })));
        assert!(state.shutdown_deadline.is_none());
    }

    #[test]
    fn infers_and_locks_24v_nominal_when_f_rating_unavailable() {
        let mut state = MonitorState::new("COM3");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();

        let online_24v =
            parse_q1_response("(220.0 220.0 220.0 020 50.0 27.0 30.0 00001001\r").unwrap();
        state.apply_reading(online_24v, t0);
        assert_eq!(state.nominal_battery_voltage, Some(24.0));
        assert_eq!(state.battery_percent, 100);
        assert_eq!(state.ups_state, UpsState::Online);

        // Even if voltage drops during discharge, inferred nominal stays locked at 24V
        let sag_24v =
            parse_q1_response("(000.0 000.0 220.0 025 50.0 24.8 32.0 10001001\r").unwrap();
        state.apply_reading(sag_24v, t0 + Duration::seconds(6));
        assert_eq!(state.nominal_battery_voltage, Some(24.0));
        assert_eq!(state.ups_state, UpsState::OnBattery);

        // And a 48V pack sagging into the 36V voltage range (45.0V) stays locked at 48V
        let mut state_48v = MonitorState::new("COM4");
        let online_48v =
            parse_q1_response("(220.0 220.0 220.0 020 50.0 54.0 30.0 00001001\r").unwrap();
        state_48v.apply_reading(online_48v, t0);
        assert_eq!(state_48v.nominal_battery_voltage, Some(48.0));

        let sag_48v =
            parse_q1_response("(000.0 000.0 220.0 025 50.0 45.0 32.0 10001001\r").unwrap();
        state_48v.apply_reading(sag_48v, t0 + Duration::seconds(6));
        assert_eq!(state_48v.nominal_battery_voltage, Some(48.0));
    }

    #[test]
    fn disconnect_preserves_nominal_voltage_while_set_port_resets_it() {
        let mut state = MonitorState::new("COM4");
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();

        let online_48v =
            parse_q1_response("(220.0 220.0 220.0 020 50.0 54.0 30.0 00001001\r").unwrap();
        state.apply_reading(online_48v, t0);
        assert_eq!(state.nominal_battery_voltage, Some(48.0));

        // Brief disconnect during discharge at 45.0V must keep 48V nominal instead of re-inferring 36V
        state.apply_disconnect("timeout", t0 + Duration::seconds(3));
        assert_eq!(state.nominal_battery_voltage, Some(48.0));

        let sag_48v =
            parse_q1_response("(000.0 000.0 220.0 025 50.0 45.0 32.0 10001001\r").unwrap();
        state.apply_reading(sag_48v, t0 + Duration::seconds(6));
        assert_eq!(state.nominal_battery_voltage, Some(48.0));
        assert!(state.battery_percent < 100);

        // Switching to a different COM port must reset nominal_battery_voltage
        state.set_port("COM5".to_string(), t0 + Duration::seconds(9));
        assert_eq!(state.nominal_battery_voltage, None);
    }

    #[test]
    fn set_port_resets_outage_and_alert_flags() {
        let mut state = MonitorState::new("COM3");
        state.auto_shutdown_enabled = true;
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 21, 0, 0).unwrap();

        let low_batt =
            parse_q1_response("(000.0 000.0 220.0 025 50.0 11.4 30.0 10101001\r").unwrap();
        state.apply_reading(low_batt, t0);
        let actions = state.apply_reading(low_batt, t0 + Duration::seconds(OUTAGE_NOTIFY_DEBOUNCE_SECS));
        assert!(actions.iter().any(|a| matches!(a, SafetyAction::NotifyOutage { .. })));
        let actions = state.apply_reading(low_batt, t0 + Duration::seconds(SHUTDOWN_DEBOUNCE_SECS));
        assert!(actions.iter().any(|a| matches!(a, SafetyAction::TriggerShutdown { .. })));

        // Cancel shutdown manually so shutdown_deadline is None while shutdown_triggered_this_outage is true
        state.cancel_shutdown_manual(t0 + Duration::seconds(SHUTDOWN_DEBOUNCE_SECS + 1));
        assert!(state.outage_notified);
        assert!(state.shutdown_triggered_this_outage);
        assert!(state.last_low_battery_alert);

        // Switch port while outage flags were active
        state.set_port("COM4".to_string(), t0 + Duration::seconds(10));
        assert!(!state.outage_notified);
        assert!(!state.critical_notified);
        assert!(!state.shutdown_triggered_this_outage);
        assert!(!state.last_low_battery_alert);

        // Online reading on the new port must NOT fire a false NotifyRestored
        let online =
            parse_q1_response("(220.0 220.0 220.0 020 50.0 13.5 30.0 00001001\r").unwrap();
        let after_switch = state.apply_reading(online, t0 + Duration::seconds(11));
        assert!(!after_switch.iter().any(|a| matches!(a, SafetyAction::NotifyRestored { .. })));

        // A new outage on COM4 must still be able to trigger auto-shutdown
        state.apply_reading(low_batt, t0 + Duration::seconds(20));
        let retrigger = state.apply_reading(
            low_batt,
            t0 + Duration::seconds(20 + SHUTDOWN_DEBOUNCE_SECS),
        );
        assert!(retrigger.iter().any(|a| matches!(a, SafetyAction::TriggerShutdown { .. })));
    }

    #[test]
    fn self_test_with_utility_fail_does_not_trigger_outage_or_shutdown() {
        let mut state = MonitorState::new("COM3");
        state.auto_shutdown_enabled = true;
        let t0 = Local.with_ymd_and_hms(2026, 12, 15, 0, 0, 0).unwrap();

        // Status bits: utility_fail=1 (b7), battery_low=1 (b6), test_active=1 (b2)
        let self_test_low =
            parse_q1_response("(220.0 220.0 220.0 025 50.0 11.4 30.0 11001101\r").unwrap();
        assert!(self_test_low.status.utility_fail);
        assert!(self_test_low.status.test_active);

        let a1 = state.apply_reading(self_test_low, t0);
        let a2 = state.apply_reading(self_test_low, t0 + Duration::seconds(SHUTDOWN_DEBOUNCE_SECS + 5));
        assert!(a1.is_empty());
        assert!(a2.is_empty());
        assert!(state.shutdown_deadline.is_none());
    }
}
