// SPDX-License-Identifier: GPL-3.0-or-later

//! GStreamer startup and element availability checks.
//!
//! [`init`] initializes GStreamer and reports only initialization failures.
//! Missing elements are not an initialization error; [`check`] reports them so
//! the UI can explain what is unavailable on the current machine.
//!
//! [`required_elements`] describes core elements, including the Linux OpenGL
//! upload/download path needed for DMA-BUF capture. Hardware encoders and
//! optional GPU converters live in [`optional_elements`].

use gstreamer as gst;
use vrc_core::encoder::{ENCODERS, Platform};
use vrc_core::error::StartError;

/// Core elements every recording pipeline needs on Linux.
const LINUX_REQUIRED: &[&str] = &[
    "pipewiresrc",
    "glupload",
    "gldownload",
    "videoconvert",
    "videoscale",
    "videorate",
    "x264enc",
    "audioconvert",
    "audioresample",
    "audiomixer",
    "volume",
    "audiodynamic",
    "audiotestsrc",
    "pulsesrc",
    "h264parse",
    "aacparse",
    "mp4mux",
    "filesink",
    "appsrc",
    "appsink",
];

/// Core elements every recording pipeline needs on Windows.
const WINDOWS_REQUIRED: &[&str] = &[
    "spout2src",
    "wasapi2src",
    "d3d11convert",
    "d3d11download",
    "mfh264enc",
    "x264enc",
    "videoconvert",
    "videoscale",
    "videorate",
    "audioconvert",
    "audioresample",
    "audiomixer",
    "volume",
    "audiodynamic",
    "audiotestsrc",
    "h264parse",
    "aacparse",
    "mp4mux",
    "filesink",
    "appsrc",
    "appsink",
];

/// Hardware encoders and GPU converters that improve Linux performance.
const LINUX_OPTIONAL: &[&str] = &["vapostproc", "vah264enc", "nvh264enc", "vulkanh264enc"];

/// Hardware encoders and GPU upload used by improved Windows paths.
const WINDOWS_OPTIONAL: &[&str] = &["nvd3d11h264enc", "amfh264enc", "qsvh264enc", "d3d11upload"];

/// Initialize GStreamer.
///
/// This only fails when the GStreamer runtime cannot be initialized. Missing
/// elements are reported by [`check`] after a successful initialization.
pub fn init() -> Result<(), StartError> {
    gst::init().map_err(|err| StartError::GstInitFailed(err.to_string()))
}

/// Core elements every recording pipeline needs on `platform`.
///
/// This list is software-only; hardware encoders are covered by
/// [`optional_elements`]. [`Platform::All`] is the platform-independent core
/// and maps to the Linux list. [`check`] is intended to be called with the
/// host platform only.
pub fn required_elements(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Linux | Platform::All => LINUX_REQUIRED,
        Platform::Windows => WINDOWS_REQUIRED,
    }
}

/// Hardware encoders and GPU converters that improve performance on `platform`.
///
/// None of these elements are required; [`check`] reports which ones are
/// missing. [`Platform::All`] maps to the Linux list, matching
/// [`required_elements`].
pub fn optional_elements(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Linux | Platform::All => LINUX_OPTIONAL,
        Platform::Windows => WINDOWS_OPTIONAL,
    }
}

/// Result of inspecting the GStreamer installation on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    /// Version string reported by the linked GStreamer runtime.
    pub gstreamer_version: String,
    /// Required elements that `gst::ElementFactory::find` could not find.
    pub missing_required: Vec<String>,
    /// Optional hardware/GPU elements that could not be found.
    pub missing_optional: Vec<String>,
    /// H.264 encoder factories available at runtime, in [`ENCODERS`] order.
    pub encoders: Vec<String>,
    /// Preferred AAC encoder factory, if one is available.
    pub aac: Option<String>,
}

/// Version string of the linked GStreamer runtime.
pub fn runtime_version() -> String {
    let (major, minor, micro, _nano) = gst::version();
    format!("{major}.{minor}.{micro}")
}

/// Inspect the GStreamer installation for `platform`.
///
/// Call [`init`] first. This is intended to be called with the host platform;
/// [`Platform::All`] uses the Linux element lists and the platform-independent
/// encoder rows.
pub fn check(platform: Platform) -> CheckReport {
    let missing = |elements: &[&str]| {
        elements
            .iter()
            .filter(|name| gst::ElementFactory::find(name).is_none())
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>()
    };

    CheckReport {
        gstreamer_version: runtime_version(),
        missing_required: missing(required_elements(platform)),
        missing_optional: missing(optional_elements(platform)),
        encoders: ENCODERS
            .iter()
            .filter(|spec| spec.platform == platform || spec.platform == Platform::All)
            .filter(|spec| gst::ElementFactory::find(spec.factory).is_some())
            .map(|spec| spec.factory.to_string())
            .collect(),
        aac: aac_factory_for(platform).map(str::to_string),
    }
}

/// AAC encoder factories in preference order on Linux.
const LINUX_AAC_FACTORIES: &[&str] = &["aacenc", "fdkaacenc", "voaacenc"];

/// AAC encoder factories in preference order on Windows.
///
/// The official Windows GStreamer build provides Media Foundation
/// (`mfaacenc`) rather than `fdkaacenc`, so it is the preferred Windows
/// fallback after `aacenc`.
const WINDOWS_AAC_FACTORIES: &[&str] = &["aacenc", "mfaacenc", "fdkaacenc", "voaacenc"];

/// AAC encoder candidates for `platform`.
///
/// [`Platform::All`] uses the Linux order because it is the platform-neutral
/// software list.
fn aac_candidates(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::Windows => WINDOWS_AAC_FACTORIES,
        Platform::Linux | Platform::All => LINUX_AAC_FACTORIES,
    }
}

/// Preferred AAC encoder factory name for `platform`.
///
/// Factories are considered in [`aac_candidates`] order. Call [`init`] first.
pub fn aac_factory_for(platform: Platform) -> Option<&'static str> {
    aac_candidates(platform)
        .iter()
        .copied()
        .find(|factory| gst::ElementFactory::find(factory).is_some())
}

/// Preferred AAC encoder factory name for the host platform.
pub fn aac_factory() -> Option<&'static str> {
    let platform = if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    };
    aac_factory_for(platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_core::encoder::Platform;

    #[test]
    fn required_elements_are_listed_per_platform() {
        assert!(required_elements(Platform::Linux).contains(&"mp4mux"));
        assert!(required_elements(Platform::Linux).contains(&"pipewiresrc"));
        assert!(required_elements(Platform::Linux).contains(&"pulsesrc"));
        assert!(required_elements(Platform::Linux).contains(&"glupload"));
        assert!(required_elements(Platform::Linux).contains(&"gldownload"));
        assert!(required_elements(Platform::Windows).contains(&"wasapi2src"));
        assert!(required_elements(Platform::Windows).contains(&"d3d11convert"));
        assert!(required_elements(Platform::Windows).contains(&"d3d11download"));
        assert!(required_elements(Platform::Windows).contains(&"spout2src"));
        assert!(!required_elements(Platform::Windows).contains(&"d3d11upload"));
    }

    #[test]
    fn check_finds_core_elements_in_this_environment() {
        crate::init().unwrap();
        let platform = if cfg!(target_os = "windows") {
            Platform::Windows
        } else {
            Platform::Linux
        };
        let report = check(platform);
        assert!(report.gstreamer_version.starts_with("1."));
        assert!(!report.missing_required.contains(&"mp4mux".to_string()));
        assert!(!report.missing_required.contains(&"x264enc".to_string()));
    }

    #[test]
    fn aac_candidates_prefer_media_foundation_on_windows() {
        assert_eq!(
            aac_candidates(Platform::Windows),
            ["aacenc", "mfaacenc", "fdkaacenc", "voaacenc"].as_slice()
        );
        assert_eq!(
            aac_candidates(Platform::Linux),
            ["aacenc", "fdkaacenc", "voaacenc"].as_slice()
        );
    }

    #[test]
    fn aac_factory_uses_the_documented_priority() {
        crate::init().unwrap();
        let aac = aac_factory();
        assert!(matches!(
            aac,
            Some("aacenc") | Some("mfaacenc") | Some("fdkaacenc") | Some("voaacenc")
        ));
        for platform in [Platform::Linux, Platform::Windows] {
            if let Some(factory) = aac_factory_for(platform) {
                assert!(
                    aac_candidates(platform).contains(&factory),
                    "{factory} is not a candidate for {platform:?}"
                );
            }
        }
        if gst::ElementFactory::find("aacenc").is_some() {
            assert_eq!(aac, Some("aacenc"));
        }
    }

    #[test]
    fn optional_elements_are_listed_per_platform() {
        assert_eq!(
            optional_elements(Platform::Linux),
            ["vapostproc", "vah264enc", "nvh264enc", "vulkanh264enc"].as_slice()
        );
        assert_eq!(
            optional_elements(Platform::Windows),
            ["nvd3d11h264enc", "amfh264enc", "qsvh264enc", "d3d11upload"].as_slice()
        );
    }

    #[test]
    fn platform_all_required_elements_match_linux() {
        assert_eq!(
            required_elements(Platform::All),
            required_elements(Platform::Linux)
        );
    }
}
