// SPDX-License-Identifier: GPL-3.0-or-later

//! Automatic bitrate selection and aspect-preserving output sizing.
//!
//! [`auto_bitrate_kbps`] picks a bitrate from a small height/fps table, and
//! [`output_dimensions`] scales a source frame into a [`ResolutionCap`] without
//! upscaling, using integer math so the aspect ratio does not drift.

use crate::config::ResolutionCap;

/// Automatic video bitrate in kbps for an output height and frame rate.
///
/// Heights are bucketed into 720p, 1080p, 1440p, and 2160p rows; frame rates at
/// or below 30 use the 30 fps column and everything else uses the 60 fps
/// column.
pub fn auto_bitrate_kbps(height: u32, fps: u32) -> u32 {
    let row = if fps <= 30 {
        [4_000, 6_000, 12_000, 22_000]
    } else {
        [6_000, 10_000, 20_000, 40_000]
    };
    let tier = if height <= 720 {
        0
    } else if height <= 1080 {
        1
    } else if height <= 1440 {
        2
    } else {
        3
    };
    row[tier]
}

/// Round `n` down to an even number, with 2 as the minimum.
pub fn even_floor(n: u32) -> u32 {
    (n & !1).max(2)
}

/// Output dimensions `(width, height)` for `src_w`x`src_h` fitted inside `cap`.
///
/// The source aspect ratio is preserved, the result is never upscaled, and both
/// sides are rounded down to even numbers (encoders require even dimensions) to
/// a minimum of 2x2.
pub fn output_dimensions(src_w: u32, src_h: u32, cap: ResolutionCap) -> (u32, u32) {
    if src_w == 0 || src_h == 0 {
        return (2, 2);
    }

    let (cap_w, cap_h) = cap.bounds();
    if src_w <= cap_w && src_h <= cap_h {
        return (even_floor(src_w), even_floor(src_h));
    }

    // Compare the two scale factors without floats: width is the limiting side
    // when src_w / cap_w >= src_h / cap_h.
    if u64::from(src_w) * u64::from(cap_h) >= u64::from(src_h) * u64::from(cap_w) {
        let out_h = u64::from(src_h) * u64::from(cap_w) / u64::from(src_w);
        (
            even_floor(cap_w),
            even_floor(u32::try_from(out_h).unwrap_or(u32::MAX)),
        )
    } else {
        let out_w = u64::from(src_w) * u64::from(cap_h) / u64::from(src_h);
        (
            even_floor(u32::try_from(out_w).unwrap_or(u32::MAX)),
            even_floor(cap_h),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ResolutionCap;

    #[test]
    fn auto_bitrate_table_matches_requirements() {
        assert_eq!(auto_bitrate_kbps(720, 30), 4_000);
        assert_eq!(auto_bitrate_kbps(720, 60), 6_000);
        assert_eq!(auto_bitrate_kbps(1080, 30), 6_000);
        assert_eq!(auto_bitrate_kbps(1080, 60), 10_000);
        assert_eq!(auto_bitrate_kbps(1440, 30), 12_000);
        assert_eq!(auto_bitrate_kbps(1440, 60), 20_000);
        assert_eq!(auto_bitrate_kbps(2160, 30), 22_000);
        assert_eq!(auto_bitrate_kbps(2160, 60), 40_000);
    }

    #[test]
    fn auto_bitrate_buckets_round_up_to_the_next_tier() {
        // Anything at or below a tier height uses that tier's row.
        assert_eq!(auto_bitrate_kbps(480, 30), 4_000);
        assert_eq!(auto_bitrate_kbps(721, 60), 10_000);
        assert_eq!(auto_bitrate_kbps(1081, 30), 12_000);
        // Above 1440 falls through to the 2160 row.
        assert_eq!(auto_bitrate_kbps(2160, 60), 40_000);
        assert_eq!(auto_bitrate_kbps(4320, 30), 22_000);
        // 24 fps is treated as the 30 fps row.
        assert_eq!(auto_bitrate_kbps(1080, 24), 6_000);
        assert_eq!(auto_bitrate_kbps(1080, 31), 10_000);
    }

    #[test]
    fn output_dimensions_scale_down_and_keep_aspect() {
        assert_eq!(
            output_dimensions(1920, 1080, ResolutionCap::P720),
            (1280, 720)
        );
        assert_eq!(
            output_dimensions(2560, 1080, ResolutionCap::P1080),
            (1920, 810)
        );
        assert_eq!(
            output_dimensions(3840, 2160, ResolutionCap::P2160),
            (3840, 2160)
        );
        assert_eq!(
            output_dimensions(1280, 720, ResolutionCap::P2160),
            (1280, 720)
        );
    }

    #[test]
    fn output_dimensions_handle_portrait_and_ultrawide_sources() {
        // Portrait 9:16 limited by height.
        assert_eq!(
            output_dimensions(1080, 1920, ResolutionCap::P720),
            (404, 720)
        );
        // 21:9 source limited by width.
        assert_eq!(
            output_dimensions(3440, 1440, ResolutionCap::P1440),
            (2560, 1070)
        );
        // 32:9 source limited by width.
        assert_eq!(
            output_dimensions(5120, 1440, ResolutionCap::P1080),
            (1920, 540)
        );
    }

    #[test]
    fn output_dimensions_are_even() {
        let (w, h) = output_dimensions(1919, 1079, ResolutionCap::P1080);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn output_dimensions_never_upscale() {
        assert_eq!(
            output_dimensions(640, 360, ResolutionCap::P1080),
            (640, 360)
        );
    }

    #[test]
    fn output_dimensions_clamp_to_at_least_two_by_two() {
        assert_eq!(output_dimensions(0, 0, ResolutionCap::P720), (2, 2));
        assert_eq!(output_dimensions(1920, 0, ResolutionCap::P720), (2, 2));
        assert_eq!(output_dimensions(0, 1080, ResolutionCap::P720), (2, 2));
        // A 1x1 source still fits within every cap but must round up to 2x2.
        assert_eq!(output_dimensions(1, 1, ResolutionCap::P720), (2, 2));
    }

    #[test]
    fn even_floor_rounds_down_and_clamps() {
        assert_eq!(even_floor(1920), 1920);
        assert_eq!(even_floor(1919), 1918);
        assert_eq!(even_floor(2), 2);
        assert_eq!(even_floor(1), 2);
        assert_eq!(even_floor(0), 2);
    }
}
