//! Scene 1.3 `layout` documents resolve through the engine layout layer (MON-004).

use ascii_package::{SceneLayout, validate_scene_document};
use ascii_scene::{
    Anchor, AnchorPosition, Layout, Length, ObjectFit, Orientation, SceneDimensions,
    SceneLayoutPolicy, SceneViewport, document_layout,
};

fn layout_for(columns: u32, rows: u32, width: u32, height: u32, scale: u16) -> Layout {
    let viewport = SceneViewport::new(width, height)
        .unwrap()
        .with_scale_percent(scale)
        .unwrap();
    let dimensions = SceneDimensions::new(columns, rows)
        .unwrap()
        .with_viewport(viewport)
        .unwrap();
    Layout::new(dimensions, (8.0, 16.0))
}

fn validated() -> SceneLayout {
    let document = br##"{
        "scene_version": "1.3",
        "seed": 1,
        "nodes": [{ "id": "sky", "kind": "starfield",
                    "params": { "count": 400, "speed": 1, "depth": 8, "color": "#ffffffff" } }],
        "edges": [],
        "output": "sky",
        "controls": [],
        "layout": {
            "fit": "cover",
            "anchor": { "x": "start", "y": "25%" },
            "breakpoints": [
                { "when": { "min_aspect": 2.0 }, "set": { "sky.count": 900 } },
                { "when": { "orientation": "portrait", "max_width": "1200px" },
                  "set": { "sky.count": 300 } },
                { "when": { "min_scale": 1.5, "min_height": "60rem" },
                  "set": { "sky.count": 700, "sky.speed": 2 } }
            ]
        }
    }"##;
    validate_scene_document(document).unwrap().layout.unwrap()
}

#[test]
fn document_fit_and_anchor_become_the_layout_policy() {
    let resolved = document_layout(Some(&validated()), SceneLayoutPolicy::CONTAIN_CENTER).unwrap();
    assert_eq!(resolved.policy.fit, ObjectFit::Cover);
    assert_eq!(
        resolved.policy.anchor,
        Anchor {
            x: AnchorPosition::Start,
            y: AnchorPosition::Percent(25.0)
        }
    );
    assert_eq!(resolved.breakpoints.entries().len(), 3);
    assert_eq!(
        resolved.breakpoints.entries()[1].query.orientation,
        Some(Orientation::Portrait)
    );
    assert_eq!(
        resolved.breakpoints.entries()[1].query.max_width,
        Some(Length::Px(1200.0))
    );
}

#[test]
fn missing_layout_or_fields_keep_the_scene_default() {
    let none = document_layout(None, SceneLayoutPolicy::COVER_BOTTOM).unwrap();
    assert_eq!(none.policy, SceneLayoutPolicy::COVER_BOTTOM);
    assert!(none.breakpoints.is_empty());
    let empty = document_layout(
        Some(&SceneLayout::default()),
        SceneLayoutPolicy::CONTAIN_CENTER,
    )
    .unwrap();
    assert_eq!(empty.policy, SceneLayoutPolicy::CONTAIN_CENTER);
}

#[test]
fn breakpoints_cascade_against_each_viewport() {
    let resolved = document_layout(Some(&validated()), SceneLayoutPolicy::CONTAIN_CENTER).unwrap();
    let breakpoints = &resolved.breakpoints;
    let desktop = layout_for(240, 67, 1920, 1080, 100);
    let ultrawide = layout_for(430, 90, 3440, 1440, 100);
    let portrait = layout_for(68, 120, 1080, 1920, 100);
    // 3840x2160 at 150%: rem is 2160 / 90 = 24 px, so 60rem = 1440 px <= 2160 px.
    let hidpi_ultrawide = layout_for(480, 90, 5120, 2160, 150);
    assert_eq!(breakpoints.resolve(&desktop, "sky.count", 400.0), 400.0);
    assert_eq!(breakpoints.resolve(&ultrawide, "sky.count", 400.0), 900.0);
    assert_eq!(breakpoints.resolve(&portrait, "sky.count", 400.0), 300.0);
    // Both the aspect and the DPI breakpoints match; the later one wins, like CSS.
    assert_eq!(
        breakpoints.resolve(&hidpi_ultrawide, "sky.count", 400.0),
        700.0
    );
    assert_eq!(
        breakpoints.resolve_param(&hidpi_ultrawide, "sky", "speed", 1.0),
        2.0
    );
    assert_eq!(
        breakpoints.resolve_param(&desktop, "sky", "speed", 1.0),
        1.0
    );
    assert_eq!(breakpoints.resolve(&ultrawide, "sky.depth", 8.0), 8.0);
}

#[test]
fn code_built_layouts_are_checked_too() {
    let mut bad = SceneLayout {
        fit: Some("stretch".into()),
        ..SceneLayout::default()
    };
    assert!(document_layout(Some(&bad), SceneLayoutPolicy::CONTAIN_CENTER).is_err());
    bad.fit = None;
    bad.anchor = Some(ascii_package::LayoutAnchor {
        x: "120%".into(),
        y: "center".into(),
    });
    assert!(document_layout(Some(&bad), SceneLayoutPolicy::CONTAIN_CENTER).is_err());
    let mut relative = validated();
    relative.breakpoints[0].when.min_width = Some("50vw".into());
    assert!(document_layout(Some(&relative), SceneLayoutPolicy::CONTAIN_CENTER).is_err());
}
