// SPDX-License-Identifier: GPL-3.0-or-later

//! Audio gain math and limiter constants.
//!
//! Volume settings are stored in decibels. [`db_to_linear`] converts them to the
//! linear multiplier applied by a GStreamer `volume` element. The limiter
//! constants describe the compressor settings used after the mix; configuring
//! the element itself lives in `vrc-gstpipe`.

/// Linear threshold of the output limiter (about -1 dBFS).
pub const LIMITER_THRESHOLD: f64 = 0.891;

/// Compression ratio of the output limiter.
pub const LIMITER_RATIO: f64 = 20.0;

/// Convert a decibel gain to a linear multiplier.
pub fn db_to_linear(db: f32) -> f64 {
    10f64.powf(f64::from(db) / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_conversion_matches_reference_values() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-12);
        assert!((db_to_linear(-6.0) - 0.501187).abs() < 1e-3);
        assert!((db_to_linear(6.0) - 1.995262).abs() < 1e-3);
    }

    #[test]
    fn db_conversion_covers_config_range() {
        // The configuration allows -60 dB to +12 dB.
        assert!((db_to_linear(-60.0) - 0.001).abs() < 1e-6);
        assert!((db_to_linear(12.0) - 3.981_071_7).abs() < 1e-4);
        // A gain and its inverse multiply to unity.
        assert!((db_to_linear(6.0) * db_to_linear(-6.0) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn limiter_constants_match_requirements() {
        assert_eq!(LIMITER_THRESHOLD, 0.891);
        assert_eq!(LIMITER_RATIO, 20.0);
    }
}
