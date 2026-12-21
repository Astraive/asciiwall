//! The `overlay-layout` node (SDK-005): flex and grid fixtures with hand-computed cell
//! rectangles at three viewport sizes, centred clock goldens in landscape and portrait, caption
//! clipping, container queries on widget boxes, widget limits, edge cases, and deterministic
//! export of an animated overlay (SDK-004).
//!
//! Style tables and widget trees are scene 1.4 data and go through the canonical decoders.
//! Every grid uses 8x16 pixel cells, so `1ch` is one column and `1lh` one row.

use std::time::Duration;

use ascii_convert::{GlyphConfig, GlyphRepertoire, GlyphTable, build_glyph_table};
use ascii_core::{Budget, CancellationToken};
use ascii_program::style::StyleTables;
use ascii_program::{
    ErrorCode, Ident, OverlayLayoutParams, ParamDecl, decode_overlay_layout_at, decode_sections,
};
use ascii_scene::style::{CellBox, StyleEngine, StyleEnv, StyleTree};
use ascii_scene::{
    ApprovedSnapshots, ClockLocale, ExportContext, ExportSignalTrack, MediaPreferences,
    OverlayClock, OverlayLayoutGenerator, SceneDimensions, SceneGenerator, SceneParameters,
    SceneResourceBudget, SceneRuntime, ViewportMetrics, WidgetBox, lay_out_overlay,
};
use serde_json::{Value, json};

#[allow(dead_code)]
mod font {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../ascii-convert/tests/support/synthetic_font.rs"
    ));

    /// Printable ASCII on the fixture's rectangle glyphs.
    pub fn overlay_font() -> Vec<u8> {
        let glyphs = vec![
            rectangle(600, 800),
            Vec::new(),
            rectangle(500, 700),
            rectangle(350, 700),
        ];
        let mut mappings: Vec<(u16, u16)> = vec![(0x20, 1)];
        mappings.extend((0x21_u16..=0x7e).map(|code| (code, 2 + code % 2)));
        let segments = mappings.len() + 1;
        let segments_x2 = u16::try_from(segments * 2).unwrap();
        let search_power = 1u16 << segments.ilog2();
        let search_range = search_power * 2;
        let mut subtable = Vec::new();
        push_u16(&mut subtable, 4);
        push_u16(&mut subtable, 0);
        push_u16(&mut subtable, 0);
        push_u16(&mut subtable, segments_x2);
        push_u16(&mut subtable, search_range);
        push_u16(&mut subtable, u16::try_from(search_power.ilog2()).unwrap());
        push_u16(&mut subtable, segments_x2 - search_range);
        for &(code, _) in &mappings {
            push_u16(&mut subtable, code);
        }
        push_u16(&mut subtable, 0xffff);
        push_u16(&mut subtable, 0);
        for &(code, _) in &mappings {
            push_u16(&mut subtable, code);
        }
        push_u16(&mut subtable, 0xffff);
        for &(code, glyph) in &mappings {
            push_u16(&mut subtable, glyph.wrapping_sub(code));
        }
        push_u16(&mut subtable, 1);
        for _ in 0..segments {
            push_u16(&mut subtable, 0);
        }
        let length = u16::try_from(subtable.len()).unwrap();
        subtable[2..4].copy_from_slice(&length.to_be_bytes());
        let mut cmap = Vec::new();
        push_u16(&mut cmap, 0);
        push_u16(&mut cmap, 1);
        push_u16(&mut cmap, 3);
        push_u16(&mut cmap, 1);
        push_u32(&mut cmap, 12);
        cmap.extend_from_slice(&subtable);
        font_with_glyphs_and_cmap(glyphs, cmap)
    }
}

const Q: i64 = 1 << 16;
/// 2024-02-29T13:07:30.000Z
const T0: i64 = 1_709_212_050_000;
const GOLDENS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/goldens/overlay_layout.txt"
);

fn table() -> GlyphTable {
    let repertoire: String = (0x20_u8..=0x7e).map(char::from).collect();
    build_glyph_table(
        &font::overlay_font(),
        &GlyphRepertoire::new(&repertoire).unwrap(),
        &GlyphConfig::new(8.0, 8, 12, 9).unwrap(),
        &Budget::new(10_000_000, 10_000_000, 10_000_000),
        &CancellationToken::new(),
    )
    .unwrap()
}

fn len(value: i64, unit: &str) -> Value {
    json!({"len": value * Q, "unit": unit})
}

fn kw(word: &str) -> Value {
    json!({ "kw": word })
}

fn num(value: i64) -> Value {
    json!({ "num": value })
}

fn decl(prop: &str, value: Value) -> Value {
    json!({ "prop": prop, "value": value })
}

fn rule(widget: &str, decls: Vec<Value>) -> Value {
    json!({ "node": "hud", "widget": widget, "decls": decls })
}

/// An overlay `hud` covering the grid with `widgets` styled by `style` (the style section;
/// missing tables default to empty).
struct Overlay {
    params: OverlayLayoutParams,
    tables: StyleTables,
    decls: Vec<ParamDecl>,
}

fn overlay(widgets: Value, mut style: Value) -> Overlay {
    let params = decode_overlay_layout_at(&json!({ "widgets": widgets }), None).unwrap();
    let map = style.as_object_mut().unwrap();
    for table in [
        "properties",
        "conditions",
        "rules",
        "keyframes",
        "animations",
        "transitions",
    ] {
        map.entry(table).or_insert_with(|| json!([]));
    }
    let program = decode_sections(&json!({ "style": style }))
        .expect("valid style section")
        .unwrap();
    Overlay {
        params,
        decls: program.params().to_vec(),
        tables: program.style.unwrap(),
    }
}

impl Overlay {
    fn tree(&self) -> StyleTree {
        let mut tree = StyleTree::new();
        let hud = tree.add_layer(Ident::new("hud").unwrap(), None).unwrap();
        let mut elements: Vec<usize> = Vec::new();
        for widget in &self.params.widgets {
            let parent = widget.parent.map(|p| elements[usize::from(p)]);
            elements.push(tree.add_widget(hud, widget.id.clone(), parent).unwrap());
        }
        tree
    }

    fn engine(&self) -> StyleEngine {
        StyleEngine::new(self.tables.clone(), &self.decls, self.tree()).unwrap()
    }

    /// One layout pass at `columns` x `rows` (texts as written).
    fn boxes(&self, columns: u32, rows: u32) -> Vec<WidgetBox> {
        let metrics = metrics(columns, rows);
        let mut engine = self.engine();
        engine.relayout(StyleEnv {
            metrics,
            preferences: MediaPreferences::default(),
        });
        let styles: Vec<_> = (1..=self.params.widgets.len())
            .map(|element| engine.computed(element).unwrap())
            .collect();
        let texts: Vec<Vec<char>> = self
            .params
            .widgets
            .iter()
            .map(|w| {
                w.text
                    .as_ref()
                    .map_or_else(Vec::new, |t| t.as_str().chars().collect())
            })
            .collect();
        lay_out_overlay(
            &self.params,
            &styles,
            &texts,
            engine.computed(0).unwrap().box_cells(),
            metrics,
        )
        .0
    }

    fn generator<'a>(
        &self,
        glyphs: &'a GlyphTable,
        clock: OverlayClock,
    ) -> OverlayLayoutGenerator<'a> {
        OverlayLayoutGenerator::new(glyphs, "hud", self.params.clone(), self.engine(), 0, clock)
            .unwrap()
    }
}

fn metrics(columns: u32, rows: u32) -> ViewportMetrics {
    ViewportMetrics::new(SceneDimensions::new(columns, rows).unwrap(), (8, 16))
}

fn cell(x: i64, y: i64, width: i64, height: i64) -> CellBox {
    CellBox {
        x,
        y,
        width,
        height,
    }
}

fn borders(boxes: &[WidgetBox]) -> Vec<CellBox> {
    boxes.iter().map(|b| b.border).collect()
}

fn parameters(hz: u16) -> SceneParameters {
    SceneParameters::new(7, 1.0, 0, hz, true).unwrap()
}

fn runtime<'a>(
    generator: OverlayLayoutGenerator<'a>,
    columns: u32,
    rows: u32,
) -> SceneRuntime<OverlayLayoutGenerator<'a>> {
    SceneRuntime::try_new(
        parameters(60),
        SceneDimensions::new(columns, rows).unwrap(),
        generator,
        &SceneResourceBudget::default(),
    )
    .unwrap()
}

fn rows_of(cells: &[char], columns: usize) -> Vec<String> {
    cells
        .chunks(columns)
        .map(|row| row.iter().collect::<String>())
        .collect()
}

/// The non-blank bounding box `(x, y, width, height)` of a frame.
fn ink(cells: &[char], columns: usize) -> Option<(usize, usize, usize, usize)> {
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for (i, ch) in cells.iter().enumerate() {
        if *ch != ' ' {
            let (x, y) = (i % columns, i / columns);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    (x0 != usize::MAX).then(|| (x0, y0, x1 - x0, y1 - y0))
}

// --- flex ---------------------------------------------------------------------------------------

/// ```css
/// #root { display: flex; column-gap: 2ch; padding: 1lh 2ch; }
/// #a { flex-grow: 1; height: 3lh; }  #b { flex-grow: 2; }  #c { width: 10ch; }
/// ```
fn flex_grow() -> Overlay {
    overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "a", "type": "box", "parent": 0},
            {"id": "b", "type": "box", "parent": 0},
            {"id": "c", "type": "box", "parent": 0}
        ]),
        json!({"rules": [
            rule("root", vec![
                decl("display", kw("flex")),
                decl("column-gap", len(2, "ch")),
                decl("padding", json!({"list": [len(1, "lh"), len(2, "ch")]}))
            ]),
            rule("a", vec![decl("flex-grow", num(Q)), decl("height", len(3, "lh"))]),
            rule("b", vec![decl("flex-grow", num(2 * Q))]),
            rule("c", vec![decl("width", len(10, "ch"))])
        ]}),
    )
}

#[test]
fn flex_grow_matches_hand_computed_rects_at_three_viewports() {
    let fixture = flex_grow();
    // Content width W - 4; free = W - 4 - 10 - 2 * 2 shared 1:2, floors first and the
    // remainder cell to the first grower. `a` keeps its height; `b` and `c` stretch.
    let cases: [((u32, u32), [CellBox; 4]); 3] = [
        // free 62: 20.67 / 41.33 -> 20 + 1, 41
        (
            (80, 20),
            [
                cell(0, 0, 80, 20),
                cell(2, 1, 21, 3),
                cell(25, 1, 41, 18),
                cell(68, 1, 10, 18),
            ],
        ),
        // free 142: 47.33 / 94.67 -> 47 + 1, 94
        (
            (160, 45),
            [
                cell(0, 0, 160, 45),
                cell(2, 1, 48, 3),
                cell(52, 1, 94, 43),
                cell(148, 1, 10, 43),
            ],
        ),
        // free 222: 74 / 148 exactly
        (
            (240, 67),
            [
                cell(0, 0, 240, 67),
                cell(2, 1, 74, 3),
                cell(78, 1, 148, 65),
                cell(228, 1, 10, 65),
            ],
        ),
    ];
    for ((columns, rows), expected) in cases {
        assert_eq!(
            borders(&fixture.boxes(columns, rows)),
            expected,
            "{columns}x{rows}"
        );
    }
}

/// Five 30x2 boxes in `display: flex; flex-wrap: wrap; gap: 1lh 1ch;
/// justify-content: space-between; align-items: center`.
fn flex_wrap() -> Overlay {
    let mut widgets = vec![json!({"id": "root", "type": "box"})];
    let mut rules = vec![rule(
        "root",
        vec![
            decl("display", kw("flex")),
            decl("flex-wrap", kw("wrap")),
            decl("gap", json!({"list": [len(1, "lh"), len(1, "ch")]})),
            decl("justify-content", kw("space-between")),
            decl("align-items", kw("center")),
        ],
    )];
    for i in 0..5 {
        let id = format!("i{i}");
        widgets.push(json!({"id": id, "type": "box", "parent": 0}));
        rules.push(rule(
            &id,
            vec![decl("width", len(30, "ch")), decl("height", len(2, "lh"))],
        ));
    }
    overlay(Value::Array(widgets), json!({ "rules": rules }))
}

#[test]
fn flex_wrap_and_justification_match_hand_computed_rects_at_three_viewports() {
    let fixture = flex_wrap();
    // 80 wide: two per line (30 + 1 + 30 = 61; a third would need 92). Three lines of 2 rows
    // share 20 - 6 - 2 = 12 extra rows (4 each), so each line is 6 rows and the items centre
    // 2 rows down: y = 2, 9, 16. space-between puts the second item at 80 - 30 = 50.
    let narrow = borders(&fixture.boxes(80, 20));
    assert_eq!(
        narrow[1..],
        [
            cell(0, 2, 30, 2),
            cell(50, 2, 30, 2),
            cell(0, 9, 30, 2),
            cell(50, 9, 30, 2),
            cell(0, 16, 30, 2),
        ]
    );
    // 160 wide: one line of 154; 6 spare columns over 4 gaps -> 2, 2, 1, 1. The single line
    // takes all 45 rows; centred items sit at (45 - 2) / 2 = 21.
    let wide = borders(&fixture.boxes(160, 45));
    let xs: Vec<i64> = wide[1..].iter().map(|b| b.x).collect();
    assert_eq!(xs, vec![0, 33, 66, 98, 130]);
    assert!(wide[1..].iter().all(|b| b.y == 21 && b.width == 30));
    // 240 wide: 86 spare over 4 gaps -> 22, 22, 21, 21; rows (67 - 2) / 2 = 32.
    let widest = borders(&fixture.boxes(240, 67));
    let xs: Vec<i64> = widest[1..].iter().map(|b| b.x).collect();
    assert_eq!(xs, vec![0, 53, 106, 158, 210]);
    assert!(widest[1..].iter().all(|b| b.y == 32));
}

#[test]
fn reversed_directions_mirror_the_main_axis() {
    let fixture = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "a", "type": "box", "parent": 0},
            {"id": "b", "type": "box", "parent": 0}
        ]),
        json!({"rules": [
            rule("root", vec![
                decl("display", kw("flex")),
                decl("flex-direction", kw("column-reverse")),
                decl("align-items", kw("flex-end"))
            ]),
            rule("a", vec![decl("width", len(4, "ch")), decl("height", len(2, "lh"))]),
            rule("b", vec![decl("width", len(6, "ch")), decl("height", len(3, "lh"))])
        ]}),
    );
    // Column-reverse stacks from the bottom: `a` occupies the last two rows, `b` above it;
    // flex-end aligns both to the right edge.
    assert_eq!(
        borders(&fixture.boxes(40, 20))[1..],
        [cell(36, 18, 4, 2), cell(34, 15, 6, 3)]
    );
}

// --- grid ---------------------------------------------------------------------------------------

/// ```css
/// #root { display: grid; grid-template-columns: 10ch 1fr 2fr; grid-template-rows: 2lh 1fr;
///         column-gap: 1ch; row-gap: 1lh; }
/// #head { grid-column: 1 / -1; grid-row: 1; }   #side { }   #main { grid-column: 2 / 4; grid-row: 2; }
/// ```
fn grid() -> Overlay {
    overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "head", "type": "box", "parent": 0},
            {"id": "side", "type": "box", "parent": 0},
            {"id": "main", "type": "box", "parent": 0}
        ]),
        json!({"rules": [
            rule("root", vec![
                decl("display", kw("grid")),
                decl("grid-template-columns", json!({"list": [
                    len(10, "ch"), {"fr": Q}, {"fr": 2 * Q}
                ]})),
                decl("grid-template-rows", json!({"list": [len(2, "lh"), {"fr": Q}]})),
                decl("column-gap", len(1, "ch")),
                decl("row-gap", len(1, "lh"))
            ]),
            rule("head", vec![
                decl("grid-column", json!({"list": [{"int": 1}, {"int": -1}]})),
                decl("grid-row", json!({"int": 1}))
            ]),
            rule("main", vec![
                decl("grid-column", json!({"list": [{"int": 2}, {"int": 4}]})),
                decl("grid-row", json!({"int": 2}))
            ])
        ]}),
    )
}

#[test]
fn grid_matches_hand_computed_rects_at_three_viewports() {
    let fixture = grid();
    let cases: [((u32, u32), [CellBox; 3]); 3] = [
        // columns: 78 - 10 = 68 shared 1:2 -> 22 + 1, 45; rows: 19 - 2 = 17.
        (
            (80, 20),
            [cell(0, 0, 80, 2), cell(0, 3, 10, 17), cell(11, 3, 69, 17)],
        ),
        // columns: 158 - 10 = 148 -> 49 + 1, 98; rows: 44 - 2 = 42.
        (
            (160, 45),
            [cell(0, 0, 160, 2), cell(0, 3, 10, 42), cell(11, 3, 149, 42)],
        ),
        // columns: 238 - 10 = 228 -> 76, 152; rows: 66 - 2 = 64.
        (
            (240, 67),
            [cell(0, 0, 240, 2), cell(0, 3, 10, 64), cell(11, 3, 229, 64)],
        ),
    ];
    for ((columns, rows), expected) in cases {
        assert_eq!(
            borders(&fixture.boxes(columns, rows))[1..],
            expected,
            "{columns}x{rows}"
        );
    }
}

#[test]
fn zero_fr_tracks_gaps_wider_than_the_box_and_zero_size_boxes() {
    // `grid-template-columns: 0fr 1fr`: the first track takes nothing.
    let fixture = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "a", "type": "box", "parent": 0},
            {"id": "b", "type": "box", "parent": 0}
        ]),
        json!({"rules": [rule("root", vec![
            decl("display", kw("grid")),
            decl("grid-template-columns", json!({"list": [{"fr": 0}, {"fr": Q}]}))
        ])]}),
    );
    assert_eq!(
        borders(&fixture.boxes(40, 10))[1..],
        [cell(0, 0, 0, 10), cell(0, 0, 40, 10)]
    );
    // A 100-column gap in a 40-column overlay: the second item lands outside and is clipped.
    let glyphs = table();
    let gap = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "a", "type": "text", "parent": 0, "text": "A"},
            {"id": "b", "type": "text", "parent": 0, "text": "B"}
        ]),
        json!({"rules": [rule("root", vec![
            decl("display", kw("flex")),
            decl("column-gap", len(100, "ch"))
        ])]}),
    );
    assert_eq!(gap.boxes(40, 10)[2].border.x, 101);
    let live = runtime(gap.generator(&glyphs, OverlayClock::default()), 40, 10);
    let text: String = live.frame().iter().collect();
    assert_eq!(text.trim(), "A");
    // A zero-width box draws nothing, not even its text child.
    let zero = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "z", "type": "box", "parent": 0},
            {"id": "t", "type": "text", "parent": 1, "text": "hidden"}
        ]),
        json!({"rules": [rule("z", vec![decl("width", len(0, "px"))])]}),
    );
    assert_eq!(zero.boxes(40, 10)[1].border.width, 0);
    let live = runtime(zero.generator(&glyphs, OverlayClock::default()), 40, 10);
    assert!(live.frame().iter().all(|ch| *ch == ' '));
}

// --- text and clocks ----------------------------------------------------------------------------

fn centred_clock() -> Overlay {
    overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "time", "type": "clock", "parent": 0, "format": "HH:mm:ss"}
        ]),
        json!({"rules": [
            rule("root", vec![
                decl("display", kw("flex")),
                decl("justify-content", kw("center")),
                decl("align-items", kw("center"))
            ]),
            rule("time", vec![decl("font-size", len(4, "lh"))])
        ]}),
    )
}

fn read_goldens() -> std::collections::BTreeMap<String, String> {
    let text = std::fs::read_to_string(GOLDENS).unwrap_or_default();
    let mut out = std::collections::BTreeMap::new();
    let mut key: Option<String> = None;
    let mut body = String::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("== ") {
            if let Some(previous) = key.replace(name.to_owned()) {
                out.insert(previous, std::mem::take(&mut body).trim_end().to_owned());
            }
        } else if key.is_some() {
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some(previous) = key {
        out.insert(previous, body.trim_end().to_owned());
    }
    out
}

#[test]
fn clock_overlay_is_centred_and_unclipped_in_landscape_and_portrait() {
    let glyphs = table();
    let clock = OverlayClock::new(T0, 0, ClockLocale::EnUs).unwrap();
    let mut produced = std::collections::BTreeMap::new();
    // 1920x1080 and 1080x1920 at 8x16 px cells.
    for (columns, rows, name) in [(240_u32, 67_u32, "1920x1080"), (135, 120, "1080x1920")] {
        let live = runtime(centred_clock().generator(&glyphs, clock), columns, rows);
        let cells = live.frame();
        // "13:07:30": 8 glyphs at scale 4 (4 columns x 2 rows on 1:2 cells) = 32 x 2.
        let (x, y, width, height) = ink(cells, columns as usize).unwrap();
        assert_eq!((width, height), (32, 2), "{name}: unclipped");
        assert_eq!(
            x,
            (columns as usize - 32) / 2,
            "{name}: centred horizontally"
        );
        assert_eq!(y, (rows as usize - 2) / 2, "{name}: centred vertically");
        let rows_text = rows_of(cells, columns as usize);
        let block: Vec<String> = rows_text[y..y + height]
            .iter()
            .map(|row| row[x..x + width].to_owned())
            .collect();
        produced.insert(
            format!("clock HH:mm:ss {name} at ({x}, {y})"),
            block.join("\n"),
        );
    }
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        let mut text = String::from(
            "# SDK-005 overlay goldens: the inked block of each frame and its origin.\n\
             # Regenerate with UPDATE_GOLDENS=1 only for an intended layout or glyph change.\n",
        );
        for (name, body) in &produced {
            text.push_str(&format!("== {name}\n{body}\n"));
        }
        std::fs::write(GOLDENS, text).unwrap();
    }
    assert_eq!(
        produced,
        read_goldens(),
        "goldens differ (UPDATE_GOLDENS=1 to regenerate)"
    );
}

#[test]
fn an_oversized_caption_clips_at_its_box_edge() {
    let glyphs = table();
    let fixture = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "card", "type": "box", "parent": 0},
            {"id": "caption", "type": "text", "parent": 1, "text": "This caption is far too long"}
        ]),
        json!({"rules": [
            rule("card", vec![decl("width", len(10, "ch")), decl("height", len(1, "lh")),
                              decl("margin", json!({"list": [len(2, "lh"), len(3, "ch")]}))]),
            rule("caption", vec![decl("white-space", kw("nowrap"))])
        ]}),
    );
    let live = runtime(fixture.generator(&glyphs, OverlayClock::default()), 40, 8);
    let rows = rows_of(live.frame(), 40);
    assert_eq!(rows[2], format!("   This capti{}", " ".repeat(27)));
    for (index, row) in rows.iter().enumerate() {
        if index != 2 {
            assert!(row.trim().is_empty(), "row {index}: {row:?}");
        }
    }
    // With `white-space: normal` the caption wraps inside its box; rows past the box height
    // are clipped too.
    let wrapped = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "card", "type": "box", "parent": 0},
            {"id": "caption", "type": "text", "parent": 1, "text": "This caption is far too long"}
        ]),
        json!({"rules": [
            rule("card", vec![decl("width", len(12, "ch")), decl("height", len(2, "lh"))])
        ]}),
    );
    let live = runtime(wrapped.generator(&glyphs, OverlayClock::default()), 40, 8);
    let rows = rows_of(live.frame(), 40);
    assert_eq!(rows[0].trim_end(), "This caption");
    assert_eq!(rows[1].trim_end(), "is far too");
    assert!(rows[2..].iter().all(|row| row.trim().is_empty()));
}

#[test]
fn rtl_text_keeps_logical_order_and_combining_marks_drop() {
    let glyphs = table();
    let fixture = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "hebrew", "type": "text", "parent": 0, "text": "\u{05d0}\u{05d1}\u{05d2} ok"},
            {"id": "accent", "type": "text", "parent": 0, "text": "e\u{0301}x\u{4e2d}"}
        ]),
        json!({}),
    );
    let live = runtime(fixture.generator(&glyphs, OverlayClock::default()), 20, 4);
    let rows = rows_of(live.frame(), 20);
    // Glyph tables hold single-cell scalars only (ASCII, blocks, braille): Hebrew letters
    // take the fallback glyph (`?` here, the table has no U+FFFD) one cell each, in logical
    // order, with no bidi reordering of the Latin run.
    assert_eq!(rows[0].trim_end(), "??? ok");
    // The combining acute is dropped rather than taking a cell; U+4E2D becomes the fallback.
    assert_eq!(rows[1].trim_end(), "ex?");
}

#[test]
fn a_clock_crosses_midnight_and_the_date_line_during_export() {
    let glyphs = table();
    // 2024-12-31T23:59:59Z
    let clock = OverlayClock::new(1_735_689_599_000, 0, ClockLocale::EnGb).unwrap();
    let fixture = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "time", "type": "clock", "parent": 0, "format": "HH:mm:ss"},
            {"id": "date", "type": "clock", "parent": 0, "format": "yyyy-MM-dd"}
        ]),
        json!({}),
    );
    let export = |steps: u64| {
        let frame = ExportContext::new(
            parameters(60),
            0,
            [3; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::IdleFallback,
        )
        .unwrap()
        .execute_frame_with(
            SceneDimensions::new(20, 3).unwrap(),
            steps,
            &SceneResourceBudget::default(),
            fixture.generator(&glyphs, clock),
        )
        .unwrap();
        rows_of(frame.cells(), 20)
            .iter()
            .map(|row| row.trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(export(0)[..2], ["23:59:59", "2024-12-31"]);
    assert_eq!(export(59)[..2], ["23:59:59", "2024-12-31"]);
    assert_eq!(export(60)[..2], ["00:00:00", "2025-01-01"]);
    // Live playback agrees with the export at the same step.
    let mut live = runtime(fixture.generator(&glyphs, clock), 20, 3);
    let step = Duration::from_nanos(1_000_000_000_u64.div_ceil(60));
    while live.simulation_step_count() < 60 {
        live.advance(step, &ApprovedSnapshots::empty()).unwrap();
    }
    assert_eq!(rows_of(live.frame(), 20)[0].trim_end(), "00:00:00");
}

// --- container queries --------------------------------------------------------------------------

#[test]
fn container_queries_on_widget_boxes_use_the_previous_layout_pass() {
    // #card { width: 50%; }  @container card (width > 40ch) { #label { display: none } }
    let glyphs = table();
    let fixture = overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "card", "type": "box", "parent": 0},
            {"id": "label", "type": "text", "parent": 1, "text": "narrow"}
        ]),
        json!({
            "conditions": [{"container": {"node": "hud", "widget": "card"},
                            "feature": "width", "cmp": "gt", "value": len(320, "px")}],
            "rules": [
                rule("card", vec![decl("width", len(50, "%"))]),
                {"node": "hud", "widget": "label", "when": 0,
                 "decls": [decl("display", kw("none"))]}
            ]
        }),
    );
    // 80 columns: the card is 40 columns (320 px), not wider than 320 px: the label shows.
    let live = runtime(fixture.generator(&glyphs, OverlayClock::default()), 80, 4);
    assert_eq!(rows_of(live.frame(), 80)[0].trim_end(), "narrow");
    // 160 columns: the first pass lays the card out at 80 columns; the one bounded
    // re-layout applies the query and hides the label.
    let live = runtime(fixture.generator(&glyphs, OverlayClock::default()), 160, 4);
    assert!(live.frame().iter().all(|ch| *ch == ' '));
}

// --- limits -------------------------------------------------------------------------------------

#[test]
fn over_limit_widget_trees_are_rejected_by_schema_validation() {
    let flat = |count: usize| {
        let mut widgets = vec![json!({"id": "root", "type": "box"})];
        widgets.extend(
            (1..count)
                .map(|i| json!({"id": format!("t{i}"), "type": "text", "parent": 0, "text": "x"})),
        );
        json!({ "widgets": widgets })
    };
    let nested = |depth: usize| {
        let widgets: Vec<Value> = (0..depth)
            .map(|i| match i {
                0 => json!({"id": "b0", "type": "box"}),
                _ => json!({"id": format!("b{i}"), "type": "box", "parent": i - 1}),
            })
            .collect();
        json!({ "widgets": widgets })
    };
    assert!(decode_overlay_layout_at(&flat(64), None).is_ok());
    assert!(decode_overlay_layout_at(&nested(8), None).is_ok());
    for (doc, path) in [
        (flat(65), "/widgets"),
        (nested(9), "/widgets/8/parent"),
        (nested(64), "/widgets/8/parent"),
    ] {
        let error = decode_overlay_layout_at(&doc, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::LimitExceeded, "{path}");
        assert_eq!(error.pointer, path);
    }
    // The package validator runs the same decoder on every overlay-layout node.
    let scene = |widgets: Value| {
        json!({
            "scene_version": "1.4", "seed": 1,
            "nodes": [{"id": "hud", "kind": "overlay-layout", "params": widgets}],
            "edges": [], "output": "hud", "controls": []
        })
    };
    assert!(ascii_package::validate_scene(&serde_json::to_vec(&scene(flat(64))).unwrap()).is_ok());
    assert!(ascii_package::validate_scene(&serde_json::to_vec(&scene(flat(65))).unwrap()).is_err());
    assert!(
        ascii_package::validate_scene(&serde_json::to_vec(&scene(nested(64))).unwrap()).is_err()
    );
}

#[test]
fn activation_binds_the_scene_style_to_its_overlay() {
    let glyphs = table();
    let document = json!({
        "scene_version": "1.4", "seed": 1,
        "style": {
            "properties": [], "conditions": [], "keyframes": [], "animations": [],
            "transitions": [],
            "rules": [rule("root", vec![
                decl("display", kw("flex")),
                decl("justify-content", kw("flex-end"))
            ])]
        },
        "nodes": [{"id": "hud", "kind": "overlay-layout", "params": {"widgets": [
            {"id": "root", "type": "box"},
            {"id": "hi", "type": "text", "parent": 0, "text": "hi"}
        ]}}],
        "edges": [], "output": "hud", "controls": []
    });
    let scene = ascii_package::validate_scene(&serde_json::to_vec(&document).unwrap()).unwrap();
    let node = ascii_scene::activate_overlay_from_scene(&scene, "hud").unwrap();
    let live = runtime(
        node.generator(&glyphs, OverlayClock::default()).unwrap(),
        10,
        1,
    );
    assert_eq!(live.frame().iter().collect::<String>(), "        hi");
    assert!(matches!(
        ascii_scene::activate_overlay_from_scene(&scene, "nope"),
        Err(ascii_scene::ActivationError::UnknownNode)
    ));
}

// --- motion (SDK-004) on overlays ---------------------------------------------------------------

/// A label spun by `@keyframes spin { to { transform: rotate(360deg) } }` over 2 s, infinite,
/// next to an `HH:mm:ss` clock.
fn spinning() -> Overlay {
    overlay(
        json!([
            {"id": "root", "type": "box"},
            {"id": "label", "type": "text", "parent": 0, "text": "SPIN-ME"},
            {"id": "time", "type": "clock", "parent": 0, "format": "HH:mm:ss"}
        ]),
        json!({
            "keyframes": [{"name": "spin", "stops": [
                {"at": Q, "decls": [decl("transform",
                    json!({"call": "rotate", "args": [{"angle": 360 * Q}]}))]}
            ]}],
            "animations": [{"keyframes": 0, "duration_ms": 2_000, "delay_ms": 0,
                "iterations": "infinite", "direction": "normal", "fill_mode": "none",
                "play_state": "running", "easing": kw("linear")}],
            "rules": [
                rule("root", vec![
                    decl("display", kw("flex")),
                    decl("justify-content", kw("space-evenly")),
                    decl("align-items", kw("center"))
                ]),
                rule("label", vec![
                    decl("animation", json!({"anims": [0]})),
                    decl("font-size", len(2, "lh"))
                ])
            ]
        }),
    )
}

#[test]
fn a_600_step_animated_overlay_exports_byte_identically_and_matches_live_playback() {
    let glyphs = table();
    let clock = OverlayClock::new(T0, 60, ClockLocale::EnUs).unwrap();
    let export = || {
        let frame = ExportContext::new(
            parameters(60),
            T0,
            [3; 32],
            *glyphs.fingerprint(),
            ExportSignalTrack::IdleFallback,
        )
        .unwrap()
        .execute_frame_with(
            SceneDimensions::new(60, 20).unwrap(),
            600,
            &SceneResourceBudget::default(),
            spinning().generator(&glyphs, clock),
        )
        .unwrap();
        frame.cells().to_vec()
    };
    let first = export();
    assert_eq!(first, export(), "byte-identical across runs");
    // The label is mid-turn at other steps, so the frame really animates.
    let mut live = runtime(spinning().generator(&glyphs, clock), 60, 20);
    let at_zero = live.frame().to_vec();
    let step = Duration::from_nanos(1_000_000_000_u64.div_ceil(60));
    let mut seen_rotated = false;
    while live.simulation_step_count() < 600 {
        live.advance(step, &ApprovedSnapshots::empty()).unwrap();
        if live.simulation_step_count() == 30 {
            seen_rotated = live.frame() != at_zero.as_slice();
        }
    }
    assert!(seen_rotated, "a quarter turn changes the frame");
    assert_eq!(
        live.frame(),
        first.as_slice(),
        "export equals live playback"
    );
}

#[test]
fn a_finite_overlay_animation_reports_static_after_it_ends() {
    let glyphs = table();
    let mut fixture = spinning();
    // One iteration, no clock.
    fixture.params.widgets.truncate(2);
    fixture.tables.animations[0].iterations = ascii_program::style::Iterations::Finite(Q as i32);
    let mut live = runtime(fixture.generator(&glyphs, OverlayClock::default()), 60, 20);
    let step = Duration::from_nanos(1_000_000_000_u64.div_ceil(60));
    assert!(!live.generator().is_static());
    // A static generator stops stepping, so drive a fixed number of advances.
    for _ in 0..130 {
        live.advance(step, &ApprovedSnapshots::empty()).unwrap();
    }
    assert!(
        live.generator().is_static(),
        "the animation ended at step 120"
    );
    assert!(live.simulation_step_count() >= 120);
    // Reduced motion freezes the infinite spin at its first frame from the start.
    let frozen = spinning();
    let generator = frozen
        .generator(&glyphs, OverlayClock::default())
        .with_preferences(MediaPreferences {
            reduced_motion: true,
            ..MediaPreferences::default()
        });
    let mut live = runtime(generator, 60, 20);
    let label = live.generator().boxes()[1].border;
    let region = |cells: &[char]| -> String {
        rows_of(cells, 60)[label.y as usize..(label.y + label.height) as usize]
            .iter()
            .map(|row| row[label.x as usize..(label.x + label.width) as usize].to_owned())
            .collect()
    };
    let first = region(live.frame());
    // Scale 2 on 1:2 cells: two columns by one row per glyph.
    assert_eq!(first, "SSPPIINN--MMEE");
    for _ in 0..90 {
        live.advance(step, &ApprovedSnapshots::empty()).unwrap();
        // Only the clock changes (once per second); the label never leaves its first frame.
        assert_eq!(region(live.frame()), first);
    }
}
