//! A tiny TrueType font generated entirely from the constants in this file.
//!
//! It exists so engine-rendered previews of first-party scenes do not rasterize a system or
//! third-party font. Every glyph is a union of straight-edged quadrilaterals on a 600 x 1000 em
//! (ascent 800, descent 200). The font has no name table and is not intended for text layout.

type Quad = [(i16, i16); 4];

fn rect(x0: i16, y0: i16, x1: i16, y1: i16) -> Quad {
    [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
}

/// Characters provided by [`cell_font`], in glyph order after `.notdef`.
pub const CELL_FONT_CHARACTERS: &str = " .-=#/\\|+*'~";

/// Characters provided by [`cell_font_v2`]: the v1 set plus a wider density ramp. The v1 font
/// bytes, and so the Event Horizon v1 preview glyph table, are unchanged.
#[allow(dead_code)]
pub const CELL_FONT_V2_CHARACTERS: &str = " .-=#/\\|+*'~:;,_\"^ox%@";

/// Quadrilateral around the segment `(x0, y0)-(x1, y1)` with the given stroke width.
fn stroke(x0: i16, y0: i16, x1: i16, y1: i16, width: i16) -> Quad {
    let (dx, dy) = (f64::from(x1 - x0), f64::from(y1 - y0));
    let length = (dx * dx + dy * dy).sqrt();
    let (nx, ny) = (
        -dy / length * f64::from(width) / 2.0,
        dx / length * f64::from(width) / 2.0,
    );
    let point = |x: i16, y: i16, sign: f64| {
        (
            (f64::from(x) + sign * nx).round() as i16,
            (f64::from(y) + sign * ny).round() as i16,
        )
    };
    [
        point(x0, y0, -1.0),
        point(x1, y1, -1.0),
        point(x1, y1, 1.0),
        point(x0, y0, 1.0),
    ]
}

fn ring(x0: i16, y0: i16, x1: i16, y1: i16, width: i16) -> Vec<Quad> {
    vec![
        rect(x0, y0, x1, y0 + width),
        rect(x0, y1 - width, x1, y1),
        rect(x0, y0, x0 + width, y1),
        rect(x1 - width, y0, x1, y1),
    ]
}

fn glyph_outline(character: char) -> Vec<Quad> {
    match character {
        ' ' => Vec::new(),
        '.' => vec![rect(230, 0, 370, 130)],
        '\'' => vec![rect(250, 520, 350, 760)],
        '-' => vec![rect(20, 280, 580, 430)],
        '=' => vec![rect(20, 150, 580, 290), rect(20, 420, 580, 560)],
        '#' => vec![
            rect(20, 170, 580, 270),
            rect(20, 440, 580, 540),
            rect(150, 20, 250, 700),
            rect(350, 20, 450, 700),
        ],
        '/' => vec![[(40, -120), (170, -120), (560, 760), (430, 760)]],
        '\\' => vec![[(430, -120), (560, -120), (170, 760), (40, 760)]],
        '|' => vec![rect(250, -160, 350, 780)],
        '+' => vec![rect(90, 300, 510, 400), rect(250, 140, 350, 560)],
        '*' => vec![
            rect(90, 330, 510, 420),
            [(140, 170), (210, 120), (460, 580), (390, 630)],
            [(390, 120), (460, 170), (210, 630), (140, 580)],
        ],
        '~' => vec![
            [(30, 280), (200, 420), (200, 520), (30, 380)],
            [(200, 420), (400, 300), (400, 400), (200, 520)],
            [(400, 300), (570, 440), (570, 540), (400, 400)],
        ],
        ':' => vec![rect(230, 0, 370, 130), rect(230, 370, 370, 500)],
        ';' => vec![
            rect(230, 370, 370, 500),
            rect(230, 0, 370, 130),
            stroke(330, 20, 220, -160, 90),
        ],
        ',' => vec![rect(230, 0, 370, 130), stroke(330, 20, 220, -160, 90)],
        '_' => vec![rect(0, -160, 600, -60)],
        '"' => vec![rect(150, 520, 250, 760), rect(350, 520, 450, 760)],
        '^' => vec![
            stroke(80, 420, 300, 740, 110),
            stroke(300, 740, 520, 420, 110),
        ],
        'o' => ring(110, 0, 490, 500, 95),
        'x' => vec![stroke(100, 0, 500, 500, 110), stroke(100, 500, 500, 0, 110)],
        '%' => vec![
            rect(70, 540, 230, 700),
            rect(370, 0, 530, 160),
            stroke(60, 0, 540, 700, 90),
        ],
        '@' => {
            let mut quads = ring(40, -40, 560, 720, 90);
            quads.push(rect(200, 200, 400, 480));
            quads.push(rect(400, 200, 560, 290));
            quads
        }
        _ => vec![rect(100, 0, 500, 700)],
    }
}

/// Returns the font bytes.
pub fn cell_font() -> Vec<u8> {
    font_for(CELL_FONT_CHARACTERS)
}

/// Returns the font bytes of the extended v2 character set.
#[allow(dead_code)]
pub fn cell_font_v2() -> Vec<u8> {
    font_for(CELL_FONT_V2_CHARACTERS)
}

fn font_for(characters: &str) -> Vec<u8> {
    let mut glyphs = vec![encode_glyph(&[rect(100, 0, 500, 700)])];
    let mut mappings = Vec::new();
    for (index, character) in characters.chars().enumerate() {
        glyphs.push(encode_glyph(&glyph_outline(character)));
        mappings.push((character as u16, u16::try_from(index + 1).unwrap()));
    }
    mappings.sort_unstable();
    let glyph_count = u16::try_from(glyphs.len()).unwrap();

    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for glyph in &glyphs {
        push_u16(&mut loca, u16::try_from(glyf.len() / 2).unwrap());
        glyf.extend_from_slice(glyph);
    }
    push_u16(&mut loca, u16::try_from(glyf.len() / 2).unwrap());

    let mut hmtx = Vec::new();
    for _ in 0..glyph_count {
        push_u16(&mut hmtx, 600);
        push_i16(&mut hmtx, 0);
    }
    sfnt(vec![
        (*b"cmap", cmap(&mappings)),
        (*b"glyf", glyf),
        (*b"head", head()),
        (*b"hhea", hhea(glyph_count)),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp(glyph_count)),
    ])
}

fn encode_glyph(quads: &[Quad]) -> Vec<u8> {
    let mut glyph = Vec::new();
    if quads.is_empty() {
        return glyph;
    }
    let points: Vec<(i16, i16)> = quads.iter().flatten().copied().collect();
    push_i16(&mut glyph, i16::try_from(quads.len()).unwrap());
    push_i16(&mut glyph, points.iter().map(|p| p.0).min().unwrap());
    push_i16(&mut glyph, points.iter().map(|p| p.1).min().unwrap());
    push_i16(&mut glyph, points.iter().map(|p| p.0).max().unwrap());
    push_i16(&mut glyph, points.iter().map(|p| p.1).max().unwrap());
    for contour in 0..quads.len() {
        push_u16(&mut glyph, u16::try_from(contour * 4 + 3).unwrap());
    }
    push_u16(&mut glyph, 0); // no instructions
    glyph.extend(std::iter::repeat_n(1u8, points.len())); // on-curve, 16-bit deltas
    for axis in 0..2 {
        let mut previous = 0i16;
        for point in &points {
            let value = if axis == 0 { point.0 } else { point.1 };
            push_i16(&mut glyph, value - previous);
            previous = value;
        }
    }
    if glyph.len() % 2 == 1 {
        glyph.push(0);
    }
    glyph
}

fn head() -> Vec<u8> {
    let mut table = Vec::new();
    push_u32(&mut table, 0x0001_0000);
    push_u32(&mut table, 0x0001_0000);
    push_u32(&mut table, 0); // checksum adjustment
    push_u32(&mut table, 0x5f0f_3cf5);
    push_u16(&mut table, 0);
    push_u16(&mut table, 1000); // units per em
    table.extend_from_slice(&[0; 16]);
    for bound in [0i16, -200, 600, 800] {
        push_i16(&mut table, bound);
    }
    push_u16(&mut table, 0);
    push_u16(&mut table, 8);
    push_i16(&mut table, 2);
    push_i16(&mut table, 0); // short loca offsets
    push_i16(&mut table, 0);
    table
}

fn hhea(metrics: u16) -> Vec<u8> {
    let mut table = Vec::new();
    push_u32(&mut table, 0x0001_0000);
    push_i16(&mut table, 800);
    push_i16(&mut table, -200);
    push_i16(&mut table, 0);
    push_u16(&mut table, 600);
    for value in [0i16, 0, 600, 1, 0, 0] {
        push_i16(&mut table, value);
    }
    table.extend_from_slice(&[0; 8]);
    push_i16(&mut table, 0);
    push_u16(&mut table, metrics);
    table
}

fn maxp(glyphs: u16) -> Vec<u8> {
    let mut table = Vec::new();
    push_u32(&mut table, 0x0001_0000);
    push_u16(&mut table, glyphs);
    for value in [64, 8, 64, 8, 1, 0, 0, 0, 0, 0, 0, 0, 0] {
        push_u16(&mut table, value);
    }
    table
}

fn cmap(mappings: &[(u16, u16)]) -> Vec<u8> {
    let segments = mappings.len() + 1;
    let segments_x2 = u16::try_from(segments * 2).unwrap();
    let power = 1u16 << segments.ilog2();
    let search_range = power * 2;
    let mut subtable = Vec::new();
    push_u16(&mut subtable, 4);
    push_u16(&mut subtable, 0); // length, patched below
    push_u16(&mut subtable, 0);
    push_u16(&mut subtable, segments_x2);
    push_u16(&mut subtable, search_range);
    push_u16(&mut subtable, u16::try_from(power.ilog2()).unwrap());
    push_u16(&mut subtable, segments_x2 - search_range);
    for &(character, _) in mappings {
        push_u16(&mut subtable, character);
    }
    push_u16(&mut subtable, 0xffff);
    push_u16(&mut subtable, 0);
    for &(character, _) in mappings {
        push_u16(&mut subtable, character);
    }
    push_u16(&mut subtable, 0xffff);
    for &(character, glyph) in mappings {
        push_u16(&mut subtable, glyph.wrapping_sub(character));
    }
    push_u16(&mut subtable, 1);
    for _ in 0..segments {
        push_u16(&mut subtable, 0);
    }
    let length = u16::try_from(subtable.len()).unwrap();
    subtable[2..4].copy_from_slice(&length.to_be_bytes());
    let mut table = Vec::new();
    push_u16(&mut table, 0);
    push_u16(&mut table, 1);
    push_u16(&mut table, 3); // Windows
    push_u16(&mut table, 1); // Unicode BMP
    push_u32(&mut table, 12);
    table.extend_from_slice(&subtable);
    table
}

fn sfnt(mut tables: Vec<([u8; 4], Vec<u8>)>) -> Vec<u8> {
    tables.sort_by_key(|(tag, _)| *tag);
    let count = u16::try_from(tables.len()).unwrap();
    let power = 1u16 << count.ilog2();
    let mut font = Vec::new();
    push_u32(&mut font, 0x0001_0000);
    push_u16(&mut font, count);
    push_u16(&mut font, power * 16);
    push_u16(&mut font, u16::try_from(power.ilog2()).unwrap());
    push_u16(&mut font, count * 16 - power * 16);
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        font.extend_from_slice(tag);
        push_u32(&mut font, checksum(data));
        push_u32(&mut font, u32::try_from(offset).unwrap());
        push_u32(&mut font, u32::try_from(data.len()).unwrap());
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        font.extend_from_slice(data);
        font.resize(font.len().div_ceil(4) * 4, 0);
    }
    font
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0u8; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn push_i16(out: &mut Vec<u8>, value: i16) {
    out.extend_from_slice(&value.to_be_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}
