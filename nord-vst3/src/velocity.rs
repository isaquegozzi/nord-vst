//! Linear input keyboard calibration and lock-free MIDI velocity measurements.

use std::sync::atomic::{AtomicU32, Ordering};

/// Remap the velocity range actually produced by a MIDI keyboard into the
/// engine's full MIDI domain. Zero is *never* promoted to a note-on: per MIDI
/// convention it represents note-off, and stays zero here for defense in depth.
///
/// Inputs outside the calibrated endpoints saturate at 1/127, never at 0.
/// For an accidentally inverted range, preserve Input Min and derive an
/// effective Input Max of Input Min+1. The GUI warns about this state.
pub(crate) fn remap_velocity(raw: u8, input_min: i32, input_max: i32) -> u8 {
    if raw == 0 {
        return 0;
    }

    let floor = input_min.clamp(1, 126) as u32;
    let ceiling = input_max.clamp((floor + 1) as i32, 127) as u32;
    let raw = u32::from(raw);
    if raw <= floor {
        1
    } else if raw >= ceiling {
        127
    } else {
        // Round to nearest MIDI step without floating point or overshoot.
        (1 + (raw - floor) * 126 / (ceiling - floor)) as u8
    }
}

/// Four 8-bit values held as one coherent atomic snapshot:
/// bits  0-7: most recent actual MIDI note-on velocity,
/// bits 8-15: smallest nonzero input since reset,
/// bits 16-23: largest input since reset,
/// bits 24-31: last velocity sent to nord-engine.
/// All zeros means no new NoteOn has been observed since reset.
#[derive(Default)]
pub(crate) struct VelocityTelemetry {
    packed: AtomicU32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct VelocitySnapshot {
    pub(crate) raw_last: u8,
    pub(crate) raw_min: u8,
    pub(crate) raw_max: u8,
    pub(crate) effective: u8,
}

impl VelocitySnapshot {
    fn unpack(bits: u32) -> Self {
        Self {
            raw_last: bits as u8,
            raw_min: (bits >> 8) as u8,
            raw_max: (bits >> 16) as u8,
            effective: (bits >> 24) as u8,
        }
    }

    fn pack(self) -> u32 {
        u32::from(self.raw_last)
            | (u32::from(self.raw_min) << 8)
            | (u32::from(self.raw_max) << 16)
            | (u32::from(self.effective) << 24)
    }

    fn with_note_on(mut self, raw: u8, mapped: u8) -> Self {
        debug_assert!(raw > 0 && mapped > 0);
        self.raw_min = if self.raw_min == 0 {
            raw
        } else {
            self.raw_min.min(raw)
        };
        self.raw_max = self.raw_max.max(raw);
        self.raw_last = raw;
        self.effective = mapped;
        self
    }
}

impl VelocityTelemetry {
    pub(crate) fn record_note_on(&self, raw: u8, mapped: u8) {
        if raw == 0 || mapped == 0 {
            return; // Zero-velocity NoteOn is NoteOff; never pollute stats.
        }
        let _ = self
            .packed
            .try_update(Ordering::AcqRel, Ordering::Acquire, |bits| {
                Some(
                    VelocitySnapshot::unpack(bits)
                        .with_note_on(raw, mapped)
                        .pack(),
                )
            });
    }

    pub(crate) fn snapshot(&self) -> VelocitySnapshot {
        VelocitySnapshot::unpack(self.packed.load(Ordering::Acquire))
    }

    pub(crate) fn reset(&self) {
        // The editor can reset asynchronously while notes are arriving. A
        // subsequent note-on simply populates a fresh valid snapshot.
        self.packed.store(0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncalibrated_keyboard_keeps_native_midi_velocity() {
        for velocity in 0..=127 {
            assert_eq!(remap_velocity(velocity, 1, 127), velocity);
        }
    }

    #[test]
    fn min_max_calibration_maps_endpoints_and_saturates() {
        assert_eq!(remap_velocity(0, 50, 100), 0);
        assert_eq!(remap_velocity(1, 50, 100), 1);
        assert_eq!(remap_velocity(49, 50, 100), 1);
        assert_eq!(remap_velocity(50, 50, 100), 1);
        assert_eq!(remap_velocity(75, 50, 100), 64);
        assert_eq!(remap_velocity(100, 50, 100), 127);
        assert_eq!(remap_velocity(127, 50, 100), 127);
        for input in 1..=127 {
            assert!((1..=127).contains(&remap_velocity(input, 50, 100)));
        }
    }

    #[test]
    fn inverted_or_equal_calibration_is_bounded_and_monotonic() {
        for (min, max) in [(60, 60), (126, 2), (1, 2), (126, 127), (1, 127)] {
            let mut previous = 1;
            for raw in 1..=127 {
                let mapped = remap_velocity(raw, min, max);
                assert!(mapped >= previous && mapped <= 127);
                previous = mapped;
            }
            assert_eq!(remap_velocity(0, min, max), 0);
        }
    }

    #[test]
    fn telemetry_tracks_actual_nonzero_notes_and_resets() {
        let stats = VelocityTelemetry::default();
        assert_eq!(stats.snapshot(), VelocitySnapshot::default());
        stats.record_note_on(0, 0);
        assert_eq!(stats.snapshot(), VelocitySnapshot::default());
        stats.record_note_on(80, 64);
        stats.record_note_on(55, 1);
        stats.record_note_on(110, 127);
        assert_eq!(
            stats.snapshot(),
            VelocitySnapshot {
                raw_last: 110,
                raw_min: 55,
                raw_max: 110,
                effective: 127
            },
        );
        stats.reset();
        assert_eq!(stats.snapshot(), VelocitySnapshot::default());
        stats.record_note_on(34, 1);
        assert_eq!(
            stats.snapshot(),
            VelocitySnapshot {
                raw_last: 34,
                raw_min: 34,
                raw_max: 34,
                effective: 1
            },
        );
    }
}
