use crate::errors::AppError;
use std::time::{Duration, Instant};

/// Cumulative crank revolutions and last crank event time (1/1024 s), both u16 and
/// wrapping, exactly as a CSC sensor reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrankSample {
    pub revs: u16,
    pub event_time: u16,
}

const WHEEL_PRESENT_FLAG: u8 = 1 << 0;
const CRANK_PRESENT_FLAG: u8 = 1 << 1;
// Wheel data = u32 cumulative revolutions + u16 event time.
const WHEEL_FIELD_LEN: usize = 6;
// Crank data = u16 cumulative revolutions + u16 event time.
const CRANK_FIELD_LEN: usize = 4;
const EVENT_TICKS_PER_MIN: u32 = 60 * 1024;
// Anything above this between two samples is a glitch, not a human cadence.
const MAX_PLAUSIBLE_RPM: u32 = 250;
// Sensors repeat the last crank event while the rider is not pedaling; after this
// long without a new one the cadence is reported as 0.
const STOPPED_AFTER: Duration = Duration::from_secs(2);

/// Extracts the crank sample from a CSC Measurement packet. `None` for a speed-only
/// sensor. Combined speed+cadence sensors (e.g. Bontrager DuoTrap S) carry wheel data
/// first, which is skipped.
pub fn parse_csc_measurement(packet: &[u8]) -> Result<Option<CrankSample>, AppError> {
    let Some(&flags) = packet.first() else {
        return Err(AppError::CSCParseError("Empty packet".into()));
    };
    let wheel_len = if flags & WHEEL_PRESENT_FLAG != 0 {
        WHEEL_FIELD_LEN
    } else {
        0
    };
    let has_crank = flags & CRANK_PRESENT_FLAG != 0;
    let crank_len = if has_crank { CRANK_FIELD_LEN } else { 0 };
    if packet.len() < 1 + wheel_len + crank_len {
        return Err(AppError::CSCParseError(format!(
            "Packet too short for flags {flags:#04x}: {} bytes",
            packet.len()
        )));
    }
    if !has_crank {
        return Ok(None);
    }
    let crank = &packet[1 + wheel_len..];
    Ok(Some(CrankSample {
        revs: u16::from_le_bytes([crank[0], crank[1]]),
        event_time: u16::from_le_bytes([crank[2], crank[3]]),
    }))
}

/// Turns successive crank samples into rpm. Owned by the notification task, so it
/// keeps no reference to the actor.
#[derive(Default)]
pub struct CadenceTracker {
    last: Option<CrankSample>,
    last_event_at: Option<Instant>,
    rpm: Option<u16>,
}

impl CadenceTracker {
    /// Current cadence estimate after seeing `sample` at `now`. `None` until a first
    /// value can be derived.
    pub fn update(&mut self, sample: CrankSample, now: Instant) -> Option<u16> {
        let (Some(prev), Some(last_event_at)) = (self.last, self.last_event_at) else {
            self.last = Some(sample);
            self.last_event_at = Some(now);
            return None;
        };
        // wrapping_sub: both counters are u16 and roll over (event time every 64 s).
        let ticks = sample.event_time.wrapping_sub(prev.event_time);
        if ticks == 0 {
            if now.duration_since(last_event_at) >= STOPPED_AFTER {
                self.rpm = Some(0);
            }
            return self.rpm;
        }
        let revs = sample.revs.wrapping_sub(prev.revs);
        self.last = Some(sample);
        self.last_event_at = Some(now);
        let ticks = u32::from(ticks);
        let rpm = (u32::from(revs) * EVENT_TICKS_PER_MIN + ticks / 2) / ticks;
        if rpm <= MAX_PLAUSIBLE_RPM {
            self.rpm = Some(rpm as u16);
        }
        self.rpm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(revs: u16, event_time: u16) -> CrankSample {
        CrankSample { revs, event_time }
    }

    #[test]
    fn parse_given_empty_packet_should_return_parse_error() {
        assert!(matches!(
            parse_csc_measurement(&[]),
            Err(AppError::CSCParseError(_))
        ));
    }

    #[test]
    fn parse_given_crank_only_packet_should_return_crank_sample() -> Result<(), AppError> {
        let packet = [0x02, 0x10, 0x00, 0x00, 0x04];
        assert_eq!(
            parse_csc_measurement(&packet)?,
            Some(sample(0x0010, 0x0400))
        );
        Ok(())
    }

    #[test]
    fn parse_given_wheel_and_crank_packet_should_skip_wheel_data() -> Result<(), AppError> {
        // Combined speed+cadence sensor: flags, 6 wheel bytes, then crank.
        let packet = [
            0x03, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x2A, 0x01, 0x34, 0x12,
        ];
        assert_eq!(
            parse_csc_measurement(&packet)?,
            Some(sample(0x012A, 0x1234))
        );
        Ok(())
    }

    #[test]
    fn parse_given_speed_only_packet_should_return_none() -> Result<(), AppError> {
        let packet = [0x01, 1, 0, 0, 0, 2, 0];
        assert_eq!(parse_csc_measurement(&packet)?, None);
        Ok(())
    }

    #[test]
    fn parse_given_truncated_crank_data_should_return_parse_error() {
        let packet = [0x02, 0x10, 0x00, 0x00];
        assert!(matches!(
            parse_csc_measurement(&packet),
            Err(AppError::CSCParseError(_))
        ));
    }

    #[test]
    fn tracker_given_first_sample_should_have_no_cadence() {
        let mut t = CadenceTracker::default();
        assert_eq!(t.update(sample(10, 1000), Instant::now()), None);
    }

    #[test]
    fn tracker_given_one_rev_in_683_ticks_should_report_90_rpm() {
        let now = Instant::now();
        let mut t = CadenceTracker::default();
        t.update(sample(10, 1000), now);
        assert_eq!(t.update(sample(11, 1683), now), Some(90));
    }

    #[test]
    fn tracker_given_counter_wraparound_should_still_compute_cadence() {
        let now = Instant::now();
        let mut t = CadenceTracker::default();
        t.update(sample(65535, 65200), now);
        // Both u16 counters wrap: 2 revs over 683 ticks.
        assert_eq!(t.update(sample(1, 347), now), Some(180));
    }

    #[test]
    fn tracker_given_no_new_event_should_hold_value_then_report_zero() {
        let t0 = Instant::now();
        let mut t = CadenceTracker::default();
        t.update(sample(10, 1000), t0);
        t.update(sample(11, 1683), t0);
        assert_eq!(
            t.update(sample(11, 1683), t0 + Duration::from_millis(1500)),
            Some(90)
        );
        assert_eq!(
            t.update(sample(11, 1683), t0 + Duration::from_millis(2100)),
            Some(0)
        );
    }

    #[test]
    fn tracker_given_rider_stopped_from_start_should_report_zero() {
        let t0 = Instant::now();
        let mut t = CadenceTracker::default();
        assert_eq!(t.update(sample(10, 1000), t0), None);
        assert_eq!(
            t.update(sample(10, 1000), t0 + Duration::from_millis(2100)),
            Some(0)
        );
    }

    #[test]
    fn tracker_given_implausible_spike_should_keep_previous_value() {
        let now = Instant::now();
        let mut t = CadenceTracker::default();
        t.update(sample(10, 1000), now);
        t.update(sample(11, 1683), now);
        // 10 revs in 100 ticks would be ~6000 rpm.
        assert_eq!(t.update(sample(21, 1783), now), Some(90));
    }

    #[test]
    fn tracker_given_pedaling_resumes_after_stop_should_report_new_cadence() {
        let t0 = Instant::now();
        let mut t = CadenceTracker::default();
        t.update(sample(10, 1000), t0);
        t.update(sample(10, 1000), t0 + Duration::from_secs(3));
        assert_eq!(
            t.update(sample(11, 1683), t0 + Duration::from_secs(4)),
            Some(90)
        );
    }
}
