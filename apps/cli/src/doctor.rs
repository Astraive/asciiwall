//! `asciiwall doctor`: build-accurate image and animation decode capability report.

use ascii_media::{
    ImageCapabilities, MAX_ANIMATION_DURATION, MAX_ANIMATION_FRAMES, MIN_FRAME_DURATION,
    image_capabilities,
};
use serde_json::{Value, json};

use crate::package::Report;

/// Builds the capability report from the exact `ascii-media` build; reads no input.
pub fn report() -> Report {
    let capabilities = image_capabilities();
    let mut human = String::from("asciiwall doctor: image decode capabilities\n");
    for line in capabilities.doctor_lines() {
        human.push_str(&line);
        human.push('\n');
    }
    Report {
        command: "doctor",
        human,
        json: capabilities_json(&capabilities),
    }
}

fn capabilities_json(capabilities: &ImageCapabilities) -> Value {
    json!({
        "image": {
            "png": {
                "still": capabilities.png.still,
                "animated": capabilities.png.animated,
                "apng_8bit": capabilities.png.apng_8bit,
                "apng_16bit": capabilities.png.apng_16bit,
                "apng_separate_default_image": capabilities.png.apng_separate_default_image,
            },
            "jpeg": {
                "baseline": capabilities.jpeg.baseline,
                "progressive": capabilities.jpeg.progressive,
            },
            "gif": {
                "still": capabilities.gif.still,
                "animated": capabilities.gif.animated,
            },
            "webp": {
                "lossy": capabilities.webp.lossy,
                "lossless": capabilities.webp.lossless,
                "alpha": capabilities.webp.alpha,
                "animated": capabilities.webp.animated,
            },
        },
        "animation": {
            "min_frame_duration_ms": MIN_FRAME_DURATION.as_millis(),
            "max_frames": MAX_ANIMATION_FRAMES,
            "max_loop_duration_s": MAX_ANIMATION_DURATION.as_secs(),
        },
        "lines": capabilities.doctor_lines(),
    })
}

#[cfg(test)]
mod tests {
    use super::report;

    #[test]
    fn report_gates_unsupported_animation_variants() {
        let report = report();
        assert_eq!(report.command, "doctor");
        assert_eq!(report.json["image"]["webp"]["animated"], false);
        assert_eq!(report.json["image"]["gif"]["animated"], true);
        assert_eq!(report.json["image"]["png"]["apng_16bit"], true);
        assert_eq!(report.json["animation"]["min_frame_duration_ms"], 10);
        assert!(report.human.contains("webp animated: unsupported"));
        assert!(report.human.contains("webp animated gate:"));
    }
}
