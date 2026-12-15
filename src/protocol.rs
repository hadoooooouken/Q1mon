use std::fmt;

/// Parsed status bits from a Megatec `Q1` response (`b7..b0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UpsStatusFlags {
    /// `b7`: Utility power failed (running on battery).
    pub utility_fail: bool,
    /// `b6`: Battery voltage is critically low.
    pub battery_low: bool,
    /// `b5`: Automatic Voltage Regulation (Boost/Buck) active.
    pub avr_active: bool,
    /// `b4`: UPS hardware fault detected.
    pub ups_failed: bool,
    /// `b3`: UPS type is standby/off-line (`true`) vs on-line (`false`).
    pub standby_type: bool,
    /// `b2`: Self-test in progress.
    pub test_active: bool,
    /// `b1`: Shutdown command active.
    pub shutdown_active: bool,
    /// `b0`: Audible beeper enabled.
    pub beeper_on: bool,
}

impl UpsStatusFlags {
    /// Parses an 8-character binary flag string ordered `b7b6b5b4b3b2b1b0`.
    pub fn parse(bits: &str) -> Result<Self, ParseError> {
        let bytes = bits.as_bytes();
        if bytes.len() != 8 {
            return Err(ParseError::InvalidStatusBits(bits.to_string()));
        }

        let bit = |idx: usize| -> Result<bool, ParseError> {
            match bytes[idx] {
                b'1' => Ok(true),
                b'0' => Ok(false),
                _ => Err(ParseError::InvalidStatusBits(bits.to_string())),
            }
        };

        Ok(Self {
            utility_fail: bit(0)?,
            battery_low: bit(1)?,
            avr_active: bit(2)?,
            ups_failed: bit(3)?,
            standby_type: bit(4)?,
            test_active: bit(5)?,
            shutdown_active: bit(6)?,
            beeper_on: bit(7)?,
        })
    }
}

/// Telemetry snapshot parsed from one Megatec `Q1\r` response.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Q1Reading {
    pub input_voltage: f32,
    pub fault_voltage: f32,
    pub output_voltage: f32,
    pub load_percent: u8,
    pub frequency_hz: f32,
    pub battery_voltage: f32,
    pub temperature_c: Option<f32>,
    pub status: UpsStatusFlags,
}

/// Rating parameters parsed from a Megatec `F\r` response (`#MMM.M QQQ SS.SS RR.R\r`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RatingInfo {
    pub rating_voltage: f32,
    pub rating_current: f32,
    pub battery_nominal_voltage: f32,
    pub rating_frequency_hz: f32,
}

/// High-level operational state derived from telemetry and connection status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsState {
    Online,
    Charging,
    OnBattery,
    Avr,
    Critical,
    Disconnected,
}

impl UpsState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Online => "Online",
            Self::Charging => "Charging",
            Self::OnBattery => "On Battery",
            Self::Avr => "AVR",
            Self::Critical => "Critical",
            Self::Disconnected => "Disconnected",
        }
    }
}

impl fmt::Display for UpsState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Errors produced when parsing a `Q1` or `F` frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    MissingHeader,
    UnexpectedFieldCount(usize),
    InvalidNumber(&'static str, String),
    InvalidStatusBits(String),
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHeader => write!(f, "missing frame header"),
            Self::UnexpectedFieldCount(n) => write!(f, "unexpected field count {n}"),
            Self::InvalidNumber(field, raw) => write!(f, "invalid {field} value '{raw}'"),
            Self::InvalidStatusBits(bits) => write!(f, "invalid 8-bit status string '{bits}'"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Parses a Megatec `Q1` response line:
/// `(MMM.M NNN.N PPP.P QQQ RR.R SS.S TT.T b7b6b5b4b3b2b1b0\r`
pub fn parse_q1_response(raw: &str) -> Result<Q1Reading, ParseError> {
    let trimmed = raw.trim();
    let body = trimmed.strip_prefix('(').ok_or(ParseError::MissingHeader)?;
    let parts: Vec<&str> = body.split_whitespace().collect();
    if parts.len() != 8 {
        return Err(ParseError::UnexpectedFieldCount(parts.len()));
    }

    let parse_f32 = |idx: usize, name: &'static str| -> Result<f32, ParseError> {
        parts[idx]
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| ParseError::InvalidNumber(name, parts[idx].to_string()))
    };

    let load_raw: u16 = parts[3]
        .parse()
        .map_err(|_| ParseError::InvalidNumber("load_percent", parts[3].to_string()))?;

    let temperature_c = if parts[6].bytes().all(|b| matches!(b, b'-' | b'.')) {
        None
    } else {
        Some(parse_f32(6, "temperature_c")?)
    };

    Ok(Q1Reading {
        input_voltage: parse_f32(0, "input_voltage")?,
        fault_voltage: parse_f32(1, "fault_voltage")?,
        output_voltage: parse_f32(2, "output_voltage")?,
        load_percent: load_raw.min(100) as u8,
        frequency_hz: parse_f32(4, "frequency_hz")?,
        battery_voltage: parse_f32(5, "battery_voltage")?,
        temperature_c,
        status: UpsStatusFlags::parse(parts[7])?,
    })
}

/// Parses a Megatec `F` rating response line:
/// `#MMM.M QQQ SS.SS RR.R\r`
pub fn parse_f_rating_response(raw: &str) -> Result<RatingInfo, ParseError> {
    let trimmed = raw.trim();
    let body = trimmed.strip_prefix('#').ok_or(ParseError::MissingHeader)?;
    let parts: Vec<&str> = body.split_whitespace().collect();
    if parts.len() != 4 {
        return Err(ParseError::UnexpectedFieldCount(parts.len()));
    }

    let parse_f32 = |idx: usize, name: &'static str| -> Result<f32, ParseError> {
        parts[idx]
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| ParseError::InvalidNumber(name, parts[idx].to_string()))
    };

    Ok(RatingInfo {
        rating_voltage: parse_f32(0, "rating_voltage")?,
        rating_current: parse_f32(1, "rating_current")?,
        battery_nominal_voltage: parse_f32(2, "battery_nominal_voltage")?,
        rating_frequency_hz: parse_f32(3, "rating_frequency_hz")?,
    })
}

/// Converts a raw `Q1` battery reading (`f32`) to full battery pack voltage.
///
/// If `raw_voltage < 4.0` (per-cell firmware reporting), multiplies the unrounded `f32`
/// by `nominal_v / 2.0` (falling back to `6.0` for 12V packs when `F\r` is unavailable).
pub fn pack_battery_voltage(raw_voltage: f32, nominal_battery_v: Option<f32>) -> f32 {
    if !raw_voltage.is_finite() || raw_voltage <= 0.0 {
        return 0.0;
    }
    if raw_voltage < 4.0 {
        let multiplier = nominal_battery_v
            .filter(|&v| v.is_finite() && (6.0..=240.0).contains(&v))
            .map_or(6.0, |v| v / 2.0);
        raw_voltage * multiplier
    } else {
        raw_voltage
    }
}

/// Normalizes a pack voltage (or raw reading) onto a 12V-equivalent scale for curve lookup.
pub fn normalize_to_12v_equivalent(raw_voltage: f32, nominal_battery_v: Option<f32>) -> f32 {
    let pack_v = pack_battery_voltage(raw_voltage, nominal_battery_v);
    if pack_v <= 0.0 {
        return 0.0;
    }
    let scale = nominal_battery_v
        .filter(|&v| v.is_finite() && (6.0..=240.0).contains(&v))
        .map_or(1.0, |v| v / 12.0);
    pack_v / scale
}

/// Checks whether an `F\r` nominal battery voltage agrees with the live `Q1` reading.
/// Some 24V/48V UPS models report pack rating in `F\r` while reporting a 12V-normalized
/// voltage in `Q1\r`, or vice versa.
pub fn nominal_matches_pack_reading(raw_voltage: f32, nominal_v: f32) -> bool {
    if !raw_voltage.is_finite() || !nominal_v.is_finite() || nominal_v <= 0.0 {
        return false;
    }
    if raw_voltage < 4.0 {
        return true; // per-cell: nominal from F\r determines the cell multiplier
    }
    let ratio = raw_voltage / nominal_v;
    (0.75..=1.35).contains(&ratio)
}

/// Infers nominal battery pack voltage from the first valid pack-level `Q1` reading (`>= 4.0V`)
/// when the UPS does not respond to `F\r`.
pub fn infer_nominal_pack_voltage(raw_voltage: f32) -> Option<f32> {
    if !raw_voltage.is_finite() || raw_voltage < 4.0 {
        return None; // per-cell: without F\r keep fallback x6 (12V)
    }
    Some(match raw_voltage {
        v if v <= 16.5 => 12.0,
        v if v <= 33.0 => 24.0,
        v if v <= 46.0 => 36.0,
        v if v <= 66.0 => 48.0,
        v => (v / 12.5).round().max(1.0) * 12.0,
    })
}

fn interpolate_curve(v: f32, curve: &[(f32, f32)]) -> u8 {
    if v <= curve[0].0 {
        return curve[0].1 as u8;
    }
    let last = curve[curve.len() - 1];
    if v >= last.0 {
        return last.1 as u8;
    }

    for pair in curve.windows(2) {
        let (v0, p0) = pair[0];
        let (v1, p1) = pair[1];
        if v <= v1 {
            let t = (v - v0) / (v1 - v0);
            return (p0 + t * (p1 - p0)).round().clamp(0.0, 100.0) as u8;
        }
    }

    100
}

/// Maps 12V-equivalent lead-acid AGM voltage to `0..=100`%, using separate curves for
/// AC/float operation and under-load inverter discharge.
pub fn estimate_battery_percent(
    raw_voltage: f32,
    nominal_battery_v: Option<f32>,
    on_battery: bool,
    load_percent: u8,
) -> u8 {
    const CURVE_ONLINE: [(f32, f32); 5] = [
        (10.80, 0.0),
        (11.60, 20.0),
        (12.10, 50.0),
        (12.70, 85.0),
        (13.40, 100.0),
    ];
    const CURVE_ON_BATTERY: [(f32, f32); 5] = [
        (10.80, 0.0),
        (11.50, 20.0),
        (11.90, 50.0),
        (12.25, 85.0),
        (12.55, 100.0),
    ];

    let mut v = normalize_to_12v_equivalent(raw_voltage, nominal_battery_v);
    if on_battery {
        // Compensate load-induced voltage sag in the upper/mid range, fading to 0
        // near cutoff (<= 11.40V) so heavy load never masks critical/shutdown triggers.
        let taper = ((v - 11.40) / 0.80).clamp(0.0, 1.0);
        let load_comp = (f32::from(load_percent) * 0.004).min(0.25) * taper;
        v += load_comp;
        interpolate_curve(v, &CURVE_ON_BATTERY)
    } else {
        interpolate_curve(v, &CURVE_ONLINE)
    }
}

/// Convenience wrapper for AC/online readings (keeps existing callers and tests intact).
#[cfg(test)]
pub fn battery_voltage_to_percent(raw_voltage: f32, nominal_battery_v: Option<f32>) -> u8 {
    estimate_battery_percent(raw_voltage, nominal_battery_v, false, 0)
}

/// Derives the UI state from a live `Q1` reading, computed battery percentage, nominal pack voltage,
/// and previous UPS state (applying hysteresis between `Online` and `Charging`).
pub fn classify_ups_state(
    reading: &Q1Reading,
    battery_percent: u8,
    nominal_battery_v: Option<f32>,
    prev_state: UpsState,
) -> UpsState {
    if reading.status.battery_low || battery_percent <= 20 || reading.status.ups_failed {
        return UpsState::Critical;
    }
    if reading.status.utility_fail {
        return UpsState::OnBattery;
    }
    if reading.status.avr_active {
        return UpsState::Avr;
    }

    // Fallback AVR detection for UPS firmware that switches Boost/Buck taps without setting b5.
    if reading.input_voltage >= 100.0 {
        let v_diff = (reading.output_voltage - reading.input_voltage).abs();
        let avr_threshold = if prev_state == UpsState::Avr {
            12.0
        } else {
            15.0
        };
        if v_diff >= avr_threshold {
            return UpsState::Avr;
        }
    }

    let eq_12v = normalize_to_12v_equivalent(reading.battery_voltage, nominal_battery_v);
    let is_charging = match prev_state {
        UpsState::Charging | UpsState::OnBattery | UpsState::Critical => {
            // Stay in (or enter) Charging after an outage until voltage reaches float (>= 99%)
            eq_12v >= 13.85 || battery_percent < 99
        }
        _ => {
            // From Online/AVR/Disconnected enter Charging only on bulk/absorption or clear discharge
            eq_12v >= 14.00 || battery_percent < 92
        }
    };
    if is_charging {
        return UpsState::Charging;
    }

    UpsState::Online
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_q1_frame() {
        let raw = "(220.1 220.1 219.7 016 50.0 13.5 30.0 00001001\r";
        let reading = parse_q1_response(raw).expect("valid Q1 frame");

        assert!((reading.input_voltage - 220.1).abs() < 0.01);
        assert!((reading.fault_voltage - 220.1).abs() < 0.01);
        assert!((reading.output_voltage - 219.7).abs() < 0.01);
        assert_eq!(reading.load_percent, 16);
        assert!((reading.frequency_hz - 50.0).abs() < 0.01);
        assert!((reading.battery_voltage - 13.5).abs() < 0.01);
        assert!((reading.temperature_c.unwrap() - 30.0).abs() < 0.01);
        assert!(!reading.status.utility_fail);
        assert!(!reading.status.battery_low);
        assert!(!reading.status.avr_active);
        assert!(!reading.status.ups_failed);
        assert!(reading.status.standby_type);
        assert!(!reading.status.test_active);
        assert!(!reading.status.shutdown_active);
        assert!(reading.status.beeper_on);
    }

    #[test]
    fn parses_f_rating_response() {
        let info12 = parse_f_rating_response("#220.0 003 12.00 50.0\r").unwrap();
        assert!((info12.rating_voltage - 220.0).abs() < 0.01);
        assert!((info12.rating_current - 3.0).abs() < 0.01);
        assert!((info12.battery_nominal_voltage - 12.0).abs() < 0.01);
        assert!((info12.rating_frequency_hz - 50.0).abs() < 0.01);

        let info24 = parse_f_rating_response("#230.0 005 24.00 50.0\r").unwrap();
        assert!((info24.battery_nominal_voltage - 24.0).abs() < 0.01);

        assert_eq!(
            parse_f_rating_response("(220.0 003 12.00 50.0"),
            Err(ParseError::MissingHeader)
        );
    }

    #[test]
    fn scales_raw_per_cell_voltage_before_formatting() {
        // Fallback x6 when F\r is unavailable
        assert!((pack_battery_voltage(2.25, None) - 13.5).abs() < 0.001);
        assert!((pack_battery_voltage(2.26, None) - 13.56).abs() < 0.001);
        assert_eq!(format!("{:.1} V", pack_battery_voltage(2.26, None)), "13.6 V");

        // 12V nominal from F\r -> x6
        assert!((pack_battery_voltage(2.25, Some(12.0)) - 13.5).abs() < 0.001);
        // 24V nominal from F\r -> x12
        assert!((pack_battery_voltage(2.25, Some(24.0)) - 27.0).abs() < 0.001);
        // Already pack voltage (>= 4.0V) -> untouched
        assert!((pack_battery_voltage(13.5, Some(12.0)) - 13.5).abs() < 0.001);
    }

    #[test]
    fn decodes_status_bits_and_classifies_states() {
        let on_battery = parse_q1_response("(000.0 000.0 220.0 025 50.0 12.4 33.0 10001001\r").unwrap();
        assert!(on_battery.status.utility_fail);
        assert_eq!(
            classify_ups_state(
                &on_battery,
                battery_voltage_to_percent(on_battery.battery_voltage, None),
                None,
                UpsState::Online,
            ),
            UpsState::OnBattery
        );

        let avr = parse_q1_response("(185.0 185.0 218.0 020 50.0 13.5 31.0 00101001\r").unwrap();
        assert!(avr.status.avr_active);
        assert_eq!(
            classify_ups_state(
                &avr,
                battery_voltage_to_percent(avr.battery_voltage, None),
                None,
                UpsState::Online,
            ),
            UpsState::Avr
        );

        let charging = parse_q1_response("(220.5 220.5 220.2 015 50.0 14.2 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(
                &charging,
                battery_voltage_to_percent(charging.battery_voltage, None),
                None,
                UpsState::Online,
            ),
            UpsState::Charging
        );

        let critical_flag = parse_q1_response("(000.0 000.0 215.0 030 50.0 11.8 35.0 11001001\r").unwrap();
        assert!(critical_flag.status.battery_low);
        assert_eq!(
            classify_ups_state(
                &critical_flag,
                battery_voltage_to_percent(critical_flag.battery_voltage, None),
                None,
                UpsState::Online,
            ),
            UpsState::Critical
        );
    }

    #[test]
    fn maps_pack_and_per_cell_voltage_to_percent() {
        assert_eq!(battery_voltage_to_percent(10.5, None), 0);
        assert_eq!(battery_voltage_to_percent(10.8, None), 0);
        assert_eq!(battery_voltage_to_percent(11.6, None), 20);
        assert_eq!(battery_voltage_to_percent(12.1, None), 50);
        assert_eq!(battery_voltage_to_percent(12.7, None), 85);
        assert_eq!(battery_voltage_to_percent(13.4, None), 100);
        assert_eq!(battery_voltage_to_percent(13.5, None), 100);
        assert_eq!(battery_voltage_to_percent(14.2, None), 100);

        // Per-cell variants with fallback x6 and 24V F\r nominal
        assert_eq!(battery_voltage_to_percent(1.80, None), 0);
        assert_eq!(battery_voltage_to_percent(2.25, None), 100);
        assert_eq!(battery_voltage_to_percent(2.25, Some(24.0)), 100);
        assert_eq!(battery_voltage_to_percent(1.933, Some(24.0)), 20);
    }

    #[test]
    fn rejects_malformed_q1_frames() {
        assert_eq!(
            parse_q1_response("220.0 220.0 220.0 010 50.0 13.5 30.0 00000000"),
            Err(ParseError::MissingHeader)
        );
        assert_eq!(
            parse_q1_response("(220.0 220.0 220.0"),
            Err(ParseError::UnexpectedFieldCount(3))
        );
        assert!(matches!(
            parse_q1_response("(220.0 220.0 220.0 010 50.0 13.5 30.0 00000002"),
            Err(ParseError::InvalidStatusBits(_))
        ));
    }

    #[test]
    fn parses_missing_temperature_as_none() {
        let raw = "(220.1 220.1 219.7 016 50.0 13.5 --.- 00001001\r";
        let reading = parse_q1_response(raw).expect("valid Q1 frame without temp sensor");
        assert_eq!(reading.temperature_c, None);
    }

    #[test]
    fn charging_hysteresis_avoids_float_chatter() {
        let float_13_4 = parse_q1_response("(220.0 220.0 220.0 015 50.0 13.4 30.0 00001001\r").unwrap();
        let pct_13_4 = battery_voltage_to_percent(float_13_4.battery_voltage, None);
        assert_eq!(pct_13_4, 100);
        assert_eq!(
            classify_ups_state(&float_13_4, pct_13_4, None, UpsState::Online),
            UpsState::Online
        );

        // 13.9V from Online stays Online (below 14.00V entry threshold)
        let mid_13_9 = parse_q1_response("(220.0 220.0 220.0 015 50.0 13.9 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(&mid_13_9, 100, None, UpsState::Online),
            UpsState::Online
        );
        // 13.9V from Charging stays Charging (above 13.85V exit threshold)
        assert_eq!(
            classify_ups_state(&mid_13_9, 100, None, UpsState::Charging),
            UpsState::Charging
        );

        // Drops to 13.6V float with >=99% -> exits Charging to Online
        let float_13_6 = parse_q1_response("(220.0 220.0 220.0 015 50.0 13.6 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(&float_13_6, 100, None, UpsState::Charging),
            UpsState::Online
        );
    }

    #[test]
    fn on_battery_curve_accounts_for_load_without_masking_low_cutoff() {
        // Healthy battery right after disconnect: 12.4V @ 21% load should stay near full (~97%)
        let fresh_sag = estimate_battery_percent(12.4, Some(12.0), true, 21);
        assert!((94..=99).contains(&fresh_sag), "got {fresh_sag}%");

        // Heavy load near cutoff must NOT inflate percentage above shutdown threshold
        let heavy_low = estimate_battery_percent(11.3, Some(12.0), true, 80);
        assert!(heavy_low <= 20, "got {heavy_low}%");

        // Moderate load at 11.5V still trips <=25% auto-shutdown
        let low_25 = estimate_battery_percent(11.5, Some(12.0), true, 25);
        assert!(low_25 <= 25, "got {low_25}%");
    }

    #[test]
    fn post_outage_stays_charging_until_float() {
        let recovering =
            parse_q1_response("(222.6 222.6 222.2 015 50.0 13.3 30.0 00001001\r").unwrap();
        let pct = estimate_battery_percent(recovering.battery_voltage, Some(12.0), false, 15);
        assert!(pct < 99);
        assert_eq!(
            classify_ups_state(&recovering, pct, Some(12.0), UpsState::OnBattery),
            UpsState::Charging
        );
        assert_eq!(
            classify_ups_state(&recovering, pct, Some(12.0), UpsState::Charging),
            UpsState::Charging
        );

        let full_float =
            parse_q1_response("(222.6 222.6 222.2 015 50.0 13.5 30.0 00001001\r").unwrap();
        let pct_full = estimate_battery_percent(full_float.battery_voltage, Some(12.0), false, 15);
        assert_eq!(pct_full, 100);
        assert_eq!(
            classify_ups_state(&full_float, pct_full, Some(12.0), UpsState::Charging),
            UpsState::Online
        );
    }

    #[test]
    fn infers_nominal_pack_voltage_from_raw_reading() {
        assert_eq!(infer_nominal_pack_voltage(2.25), None);
        assert_eq!(infer_nominal_pack_voltage(13.5), Some(12.0));
        assert_eq!(infer_nominal_pack_voltage(27.2), Some(24.0));
        assert_eq!(infer_nominal_pack_voltage(40.5), Some(36.0));
        assert_eq!(infer_nominal_pack_voltage(54.4), Some(48.0));
        assert_eq!(infer_nominal_pack_voltage(96.0), Some(96.0));
    }

    #[test]
    fn validates_f_nominal_against_pack_reading() {
        assert!(nominal_matches_pack_reading(13.6, 12.0));
        assert!(nominal_matches_pack_reading(27.2, 24.0));
        assert!(nominal_matches_pack_reading(45.0, 48.0));
        assert!(nominal_matches_pack_reading(2.25, 24.0)); // per-cell always accepted

        assert!(!nominal_matches_pack_reading(13.6, 24.0)); // 24V F\r with 12V-scaled Q1
        assert!(!nominal_matches_pack_reading(27.2, 12.0)); // 12V F\r with 24V pack Q1
        assert!(!nominal_matches_pack_reading(13.6, 0.0));
        assert!(!nominal_matches_pack_reading(f32::NAN, 12.0));
    }

    #[test]
    fn fallback_avr_by_voltage_differential() {
        // Normal utility line (220V in, 220V out) -> Online
        let normal = parse_q1_response("(220.0 220.0 220.0 015 50.0 13.6 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(&normal, 100, None, UpsState::Online),
            UpsState::Online
        );

        // AVR Boost (190V in, 245V out, diff 55V, b5=0) -> Avr
        let avr_boost =
            parse_q1_response("(190.0 220.0 245.0 015 50.0 13.6 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(&avr_boost, 100, None, UpsState::Online),
            UpsState::Avr
        );

        // AVR Buck (255V in, 220V out, diff 35V, b5=0) -> Avr
        let avr_buck =
            parse_q1_response("(255.0 220.0 220.0 015 50.0 13.6 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(&avr_buck, 100, None, UpsState::Online),
            UpsState::Avr
        );

        // Hysteresis: diff = 13V holds Avr when already in Avr, but does not enter from Online
        let borderline =
            parse_q1_response("(210.0 220.0 223.0 015 50.0 13.6 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(&borderline, 100, None, UpsState::Avr),
            UpsState::Avr
        );
        assert_eq!(
            classify_ups_state(&borderline, 100, None, UpsState::Online),
            UpsState::Online
        );

        // Input below 100V without utility_fail bit should not falsely trigger fallback AVR
        let low_line =
            parse_q1_response("(050.0 220.0 220.0 015 50.0 13.6 30.0 00001001\r").unwrap();
        assert_eq!(
            classify_ups_state(&low_line, 100, None, UpsState::Online),
            UpsState::Online
        );
    }
}
