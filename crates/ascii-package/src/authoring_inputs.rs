//! SDK-010: TypeScript + CSS authoring inputs never enter a package.
//!
//! A scene authored in TypeScript and CSS is packaged as its compiled, verified `scene.json`
//! only. The sources (`src/`, `*.ts`, `*.css`) and the compiler's source map (`*.map.json`, or
//! any JSON document whose `format` is `asciiwall-scene-map`) are build inputs, like
//! `manifest.source.json`: packing refuses them, and manifest validation and import staging
//! reject an archive that carries one anyway, so data-only packages hold no source text
//! (SEC-007).

/// The `format` value of the compiler's source map.
pub const SCENE_SOURCE_MAP_FORMAT: &str = "asciiwall-scene-map";

/// File name suffixes of authoring inputs, compared ASCII case-insensitively.
const SOURCE_SUFFIXES: &[(&str, &str)] = &[
    (".map.json", "a scene source map"),
    (".ts", "a TypeScript source"),
    (".mts", "a TypeScript source"),
    (".cts", "a TypeScript source"),
    (".tsx", "a TypeScript source"),
    (".css", "a CSS stylesheet"),
];

/// Why `path` (a package-relative `/` path) is an authoring input that must not be packaged,
/// or `None` when it may be.
#[must_use]
pub fn authoring_input_reason(path: &str) -> Option<&'static str> {
    let first = path.split('/').next().unwrap_or_default();
    if first.eq_ignore_ascii_case("src") && path.len() > first.len() {
        return Some("the authoring sources directory `src/`");
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    SOURCE_SUFFIXES.iter().find_map(|(suffix, reason)| {
        (name.len() > suffix.len()
            && name.as_bytes()[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes()))
        .then_some(*reason)
    })
}

/// Whether the leading bytes of a JSON document are a scene source map, whatever the file is
/// called: the canonical writer puts `"format"` first, so a few KiB of head always show it.
#[must_use]
pub fn is_scene_source_map(head: &[u8]) -> bool {
    let needle = b"\"asciiwall-scene-map\"";
    head.windows(needle.len()).any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_stylesheets_and_maps_are_inputs() {
        for path in [
            "src/scene.ts",
            "src/notes.txt",
            "SRC/a.png",
            "scene.ts",
            "lib/x.MTS",
            "a.cts",
            "a.tsx",
            "style.css",
            "deep/Style.CSS",
            "scene.map.json",
            "out/Scene.MAP.JSON",
        ] {
            assert!(authoring_input_reason(path).is_some(), "{path}");
        }
        for path in [
            "scene.json",
            "previews/still.png",
            "srcs/a.png",
            "source/a.png",
            "src",
            "ts",
            ".css",
            "a.tsv",
            "licenses/LICENSE.txt",
            "map.json",
        ] {
            assert_eq!(authoring_input_reason(path), None, "{path}");
        }
    }

    #[test]
    fn source_maps_are_recognized_by_content() {
        assert!(is_scene_source_map(
            br#"{ "format": "asciiwall-scene-map", "programs": [] }"#
        ));
        assert!(!is_scene_source_map(br#"{ "scene_version": "1.4" }"#));
        assert!(!is_scene_source_map(b"asciiwall-scene-map"));
    }
}
