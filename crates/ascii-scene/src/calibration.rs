use ascii_core::{Error, MalformedReason};

use crate::{NormalizedPoint, SceneDimensions};

/// Optional diagnostic monitor label, omitted by default and written only to the caller-owned
/// diagnostic buffer on explicit opt-in. This renderer performs no logging or export.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CalibrationDiagnostics<'a> {
    /// Label text to overlay in available interior cells of the first row.
    pub monitor_label: Option<&'a str>,
}

/// Render deterministic diagnostic ASCII cells into caller-owned row-major character storage.
///
/// Pointer coordinates use normalized Q0.16 values; `None` leaves the grid without a crosshair.
/// Coordinates select equal-sized cell intervals, with the inclusive maximum clamped to the last
/// cell. The phase selects a row modulo grid height. This surface is separate from normal scene export.
/// The output must contain exactly `dimensions.cell_count()` characters.
pub fn render_calibration(
    dimensions: SceneDimensions,
    pointer: Option<NormalizedPoint>,
    phase: u32,
    diagnostics: CalibrationDiagnostics<'_>,
    output: &mut [char],
) -> Result<(), Error> {
    if output.len() != dimensions.cell_count() {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }
    if dimensions.columns() < 2 || dimensions.rows() < 2 {
        return Err(Error::Malformed(MalformedReason::InvalidConfiguration));
    }

    let columns = dimensions.columns() as usize;
    let rows = dimensions.rows() as usize;
    for y in 0..rows {
        for x in 0..columns {
            output[y * columns + x] = char::from(b'0' + ((y * columns + x) % 10) as u8);
        }
    }

    let phase_y = (phase % dimensions.rows()) as usize;
    output[phase_y * columns..(phase_y + 1) * columns].fill('=');

    if let Some(label) = diagnostics.monitor_label {
        for (cell, character) in output[1..columns - 1].iter_mut().zip(label.chars()) {
            *cell = if character.is_ascii() && !character.is_ascii_control() {
                character
            } else {
                '?'
            };
        }
    }

    if let Some(pointer) = pointer {
        let pointer_x = ((u64::from(pointer.x_q16()) * columns as u64 / u64::from(u16::MAX))
            as usize)
            .min(columns - 1);
        let pointer_y = ((u64::from(pointer.y_q16()) * rows as u64 / u64::from(u16::MAX))
            as usize)
            .min(rows - 1);
        output[pointer_y * columns + pointer_x] = '+';
    }

    // Corner glyphs have final priority, including on a coincident crosshair/phase row.
    output[0] = 'A';
    output[columns - 1] = 'B';
    output[(rows - 1) * columns] = 'C';
    output[rows * columns - 1] = 'D';
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(
        columns: u32,
        rows: u32,
        pointer: Option<NormalizedPoint>,
        phase: u32,
        monitor_label: Option<&str>,
    ) -> Vec<char> {
        let dimensions = SceneDimensions::new(columns, rows).unwrap();
        let mut output = vec!['\0'; dimensions.cell_count()];
        render_calibration(
            dimensions,
            pointer,
            phase,
            CalibrationDiagnostics { monitor_label },
            &mut output,
        )
        .unwrap();
        output
    }

    #[test]
    fn corner_markers_are_distinct_and_override_other_layers() {
        let image = render(5, 4, Some(NormalizedPoint::new(0, 0)), 0, None);
        assert_eq!(
            [image[0], image[4], image[15], image[19]],
            ['A', 'B', 'C', 'D']
        );
    }

    #[test]
    fn grid_numbers_advance_in_row_major_order() {
        let image = render(5, 4, None, 99, None);
        assert_eq!(&image[6..10], &['6', '7', '8', '9']);
        assert_eq!(&image[10..15], &['0', '1', '2', '3', '4']);
    }

    #[test]
    fn absent_pointer_draws_no_crosshair_and_endpoints_map_correctly() {
        let absent = render(5, 4, None, 3, None);
        assert!(!absent.contains(&'+'));
        let left = render(5, 4, Some(NormalizedPoint::new(0, u16::MAX / 2)), 3, None);
        let right = render(
            5,
            4,
            Some(NormalizedPoint::new(u16::MAX, u16::MAX / 2)),
            3,
            None,
        );
        assert_eq!(left[5], '+');
        assert_eq!(right[9], '+');
        let top = render(5, 4, Some(NormalizedPoint::new(u16::MAX / 2, 0)), 3, None);
        let bottom = render(
            5,
            4,
            Some(NormalizedPoint::new(u16::MAX / 2, u16::MAX)),
            1,
            None,
        );
        assert_eq!(top[2], '+');
        assert_eq!(bottom[17], '+');
    }

    #[test]
    fn pointer_uses_equal_cell_intervals_including_last_cell_interior() {
        let center = render(5, 4, Some(NormalizedPoint::new(32_768, 32_768)), 3, None);
        assert_eq!(center[12], '+');
        let last_column = render(5, 4, Some(NormalizedPoint::new(60_000, 20_000)), 3, None);
        assert_eq!(last_column[9], '+');
        let last_row = render(5, 4, Some(NormalizedPoint::new(20_000, 60_000)), 1, None);
        assert_eq!(last_row[16], '+');
    }

    #[test]
    fn phase_wraps_by_grid_height() {
        let a = render(5, 4, None, 1, None);
        let b = render(5, 4, None, 5, None);
        assert_eq!(a, b);
        assert_eq!(&a[5..10], &['=', '=', '=', '=', '=']);
    }

    #[test]
    fn rejects_short_and_long_buffers_without_writing() {
        let dimensions = SceneDimensions::new(4, 3).unwrap();
        for mut output in [vec!['X'; 11], vec!['X'; 13]] {
            assert!(
                render_calibration(
                    dimensions,
                    None,
                    0,
                    CalibrationDiagnostics::default(),
                    &mut output
                )
                .is_err()
            );
            assert!(output.iter().all(|character| *character == 'X'));
        }
    }

    #[test]
    fn monitor_label_is_absent_by_default_and_sanitized_when_opted_in() {
        let plain = render(9, 3, None, 2, None);
        let labeled = render(9, 3, None, 2, Some("Mø\nN very long"));
        assert_eq!(&plain[1..4], &['1', '2', '3']);
        assert_eq!(&labeled[1..8], &['M', '?', '?', 'N', ' ', 'v', 'e']);
        assert_eq!(labeled[8], 'B');
    }

    #[test]
    fn pointer_crosshair_overrides_monitor_label() {
        let image = render(
            9,
            3,
            Some(NormalizedPoint::new(32_768, 0)),
            2,
            Some("LABEL"),
        );
        assert_eq!(image[4], '+');
    }

    #[test]
    fn rejects_dimensions_below_two_by_two_without_writing() {
        for (columns, rows) in [(1, 1), (1, 2), (2, 1)] {
            let dimensions = SceneDimensions::new(columns, rows).unwrap();
            let mut output = vec!['X'; dimensions.cell_count()];
            let result = render_calibration(
                dimensions,
                None,
                0,
                CalibrationDiagnostics::default(),
                &mut output,
            );
            assert!(matches!(
                result,
                Err(Error::Malformed(MalformedReason::InvalidConfiguration))
            ));
            assert!(output.iter().all(|character| *character == 'X'));
        }
    }
}
