use ascii_convert::{CropRect, FitMode, FitTransform};
use ascii_core::Error;

#[test]
fn contain_rejects_extreme_unrepresentable_centering_through_public_api() {
    let maximum_exact_f64_integer = 1_u64 << 53;

    assert_eq!(
        FitTransform::new(1, 1, maximum_exact_f64_integer, 1, FitMode::Contain),
        Err(Error::SizeOverflow)
    );
    // A wider rectangle can pass the extent tolerance while its margins still skew.
    assert_eq!(
        FitTransform::new(5, 1, maximum_exact_f64_integer, 1, FitMode::Contain),
        Err(Error::SizeOverflow)
    );
}

#[test]
fn contain_keeps_ordinary_letterbox_margins_equal() {
    let transform = FitTransform::new(1, 1, 100, 1, FitMode::Contain)
        .expect("ordinary centered geometry is representable");
    let display_rect = transform.display_rect();
    let left_margin = display_rect.x();
    let right_margin = 100.0 - (display_rect.x() + display_rect.width());

    assert_eq!(display_rect.width(), 1.0);
    assert_eq!(left_margin, 49.5);
    assert_eq!(right_margin, 49.5);
}
#[test]
fn contain_cover_and_custom_crop_share_invertible_pixel_edge_regions() {
    let contain =
        FitTransform::new(2, 1, 4, 4, FitMode::Contain).expect("contain geometry is representable");
    let contain_rect = contain.display_rect();
    assert_eq!(contain_rect.y(), 1.0);
    assert_eq!(contain_rect.height(), 2.0);
    assert_eq!(contain.map_display_to_source(2.0, 1.0), Some((1.0, 0.0)));
    assert_eq!(contain.map_display_to_source(2.0, 0.0), None);
    assert_eq!(contain.map_source_to_display(1.0, 0.0), Some((2.0, 1.0)));

    let cover =
        FitTransform::new(4, 2, 2, 2, FitMode::Cover).expect("cover geometry is representable");
    assert_eq!(cover.source_rect().x(), 1.0);
    assert_eq!(cover.map_source_to_display(0.0, 1.0), None);
    assert_eq!(cover.map_source_to_display(1.0, 1.0), Some((0.0, 1.0)));

    let crop = CropRect::new(0.25, 0.0, 0.75, 1.0).expect("normalized crop is valid");
    let custom = FitTransform::new(4, 2, 4, 2, FitMode::CustomCrop(crop))
        .expect("custom crop geometry is representable");
    assert_eq!(custom.source_rect().x(), 1.0);
    assert_eq!(custom.map_display_to_source(0.0, 1.0), Some((1.0, 1.0)));
    assert_eq!(custom.map_source_to_display(0.0, 1.0), None);
}
