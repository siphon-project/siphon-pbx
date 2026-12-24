#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;

fn header() -> Header<'static> {
    Header {
        sent_at: jiff::civil::date(2026, 12, 24).at(9, 5, 0, 0),
        from: "Example Ltd",
        station_id: "+1 202 555 0100",
        to: "+1 202 555 0199",
    }
}

fn solid(width: u32, height: u32) -> Bitmap {
    let stride = width.div_ceil(8) as usize;
    Bitmap::from_packed(width, height, vec![0xFF; stride * height as usize]).unwrap()
}

/// Whether every dot in the rectangle is `black`.
fn all(page: &Bitmap, xs: std::ops::Range<u32>, ys: std::ops::Range<u32>, black: bool) -> bool {
    ys.clone()
        .all(|y| xs.clone().all(|x| page.is_black(x, y) == black))
}

#[test]
fn the_header_line_reads_date_sender_station_recipient_and_page() {
    assert_eq!(
        header_text(&header(), 2, 3),
        (
            "2026-12-24 09:05  FROM: Example Ltd  +1 202 555 0100  TO: +1 202 555 0199".to_owned(),
            "PAGE 2/3".to_owned()
        )
    );
}

#[test]
fn an_empty_field_is_left_out_with_its_label() {
    let sparse = Header {
        from: "",
        station_id: "   ",
        ..header()
    };
    assert_eq!(
        header_text(&sparse, 1, 1).0,
        "2026-12-24 09:05  TO: +1 202 555 0199"
    );
}

#[test]
fn a_character_the_font_cannot_draw_becomes_a_question_mark() {
    let foreign = Header {
        from: "Z\u{fc}rich \u{20ac} \u{4e2d}",
        ..header()
    };
    let (left, _) = header_text(&foreign, 1, 1);
    assert!(left.contains("FROM: Z\u{fc}rich ? ?"), "{left}");
}

#[test]
fn a_long_header_is_cut_on_the_left_and_keeps_its_page_number() {
    let long = "x".repeat(400);
    let wordy = Header {
        from: &long,
        ..header()
    };
    let (left, right) = header_text(&wordy, 10, 12);
    assert_eq!(right, "PAGE 10/12");
    assert_eq!(
        left.chars().count(),
        HEADER_COLUMNS - "PAGE 10/12".len() - 2
    );
    assert!(left.starts_with("2026-12-24 09:05  FROM: xxx"));
}

#[test]
fn no_pages_and_too_many_pages_are_refused() {
    assert_eq!(compose(&[], &header()), Err(ComposeError::NoPages));
    let page = Bitmap::white(8, 8).unwrap();
    // Refused on the count, before any page is made.
    assert_eq!(
        compose(&vec![page.clone(); MAX_PAGES + 1], &header()),
        Err(ComposeError::TooManyPages)
    );
    assert_eq!(
        compose(&[page.clone(), page.clone(), page], &header())
            .unwrap()
            .len(),
        3,
        "positive control: a few pages compose"
    );
}

#[test]
fn every_page_is_an_a4_fine_fax_page() {
    let pages = compose(&[solid(100, 100), solid(3000, 5000)], &header()).unwrap();
    for page in &pages {
        assert_eq!((page.width(), page.height()), (1728, 2292));
    }
}

#[test]
fn the_header_band_holds_only_the_header_text() {
    let pages = compose(&[solid(1728, CONTENT_HEIGHT)], &header()).unwrap();
    let page = &pages[0];
    assert!(
        all(page, 0..PAGE_WIDTH, 0..HEADER_TOP, false),
        "above the text"
    );
    assert!(
        all(
            page,
            0..PAGE_WIDTH,
            HEADER_TOP + font::HEIGHT..HEADER_BAND,
            false
        ),
        "below the text"
    );
    assert!(
        all(page, 0..HEADER_MARGIN, 0..HEADER_BAND, false),
        "left margin"
    );
    assert!(
        !all(
            page,
            HEADER_MARGIN..PAGE_WIDTH,
            HEADER_TOP..HEADER_TOP + font::HEIGHT,
            false
        ),
        "positive control: the text has ink"
    );
    assert!(
        all(page, 0..PAGE_WIDTH, HEADER_BAND..PAGE_HEIGHT, true),
        "a page exactly the content size fills everything under the band"
    );
}

#[test]
fn the_page_number_ends_at_the_right_margin() {
    let page = &compose(&[Bitmap::white(8, 8).unwrap()], &header()).unwrap()[0];
    let text = HEADER_TOP..HEADER_TOP + font::HEIGHT;
    assert!(all(
        page,
        PAGE_WIDTH - HEADER_MARGIN..PAGE_WIDTH,
        text.clone(),
        false
    ));
    // The last glyph, `1`, has ink in its cell, which ends at the margin.
    let last_cell = PAGE_WIDTH - HEADER_MARGIN - font::WIDTH..PAGE_WIDTH - HEADER_MARGIN;
    assert!(!all(page, last_cell, text, false));
}

#[test]
fn a_page_that_fits_is_copied_dot_for_dot_centred_across_and_at_the_top() {
    let mut source = Bitmap::white(1000, 500).unwrap();
    let mut seed = 0x1234_5678_u64;
    for y in 0..500 {
        for x in 0..1000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            source.set(x, y, seed.is_multiple_of(3));
        }
    }
    assert_eq!(
        fit(1000, 500),
        Fit {
            width: 1000,
            height: 500,
            turned: false
        }
    );
    let page = &compose(std::slice::from_ref(&source), &header()).unwrap()[0];
    let left = (1728 - 1000) / 2;
    for y in 0..500 {
        for x in 0..1000 {
            assert_eq!(
                page.is_black(left + x, HEADER_BAND + y),
                source.is_black(x, y),
                "({x}, {y})"
            );
        }
    }
    assert!(all(page, 0..left, HEADER_BAND..PAGE_HEIGHT, false));
    assert!(all(
        page,
        0..PAGE_WIDTH,
        HEADER_BAND + 500..PAGE_HEIGHT,
        false
    ));
}

#[test]
fn an_a4_page_shrinks_just_enough_to_sit_under_the_header() {
    // 210 x 297 mm at 204 x 196 dpi. Shrunk by 2252 / 2292 = 0.98255 in both directions: 1657 x 2252.
    let fitted = fit(1687, 2292);
    assert_eq!(
        fitted,
        Fit {
            width: 1657,
            height: 2252,
            turned: false
        }
    );
    let page = &compose(&[solid(1687, 2292)], &header()).unwrap()[0];
    let left = (1728 - 1657) / 2;
    assert!(all(page, left..left + 1657, HEADER_BAND..PAGE_HEIGHT, true));
    assert!(all(page, 0..left, HEADER_BAND..PAGE_HEIGHT, false));
    assert!(all(
        page,
        left + 1657..PAGE_WIDTH,
        HEADER_BAND..PAGE_HEIGHT,
        false
    ));
}

#[test]
fn a_letter_page_shrinks_to_the_fax_width_keeping_its_shape() {
    // 8.5 x 11 inches is 1734 dots wide, six over: 1728 / 1734 = 0.99654, so 2156 lines become 2148.
    assert_eq!(
        fit(1734, 2156),
        Fit {
            width: 1728,
            height: 2148,
            turned: false
        }
    );
}

/// The content area of a composed page, as `fit` placed it.
fn content(fitted: Fit) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    let left = (CONTENT_WIDTH - fitted.width) / 2;
    (
        left..left + fitted.width,
        HEADER_BAND..HEADER_BAND + fitted.height,
    )
}

/// Compose a white `width` x `height` page with one-dot lines at `column` (full height) and `row` (full
/// width), and require an unbroken black column and row in the result, and a result that is not black.
fn assert_lines_survive(width: u32, height: u32, column: u32, row: u32) {
    let mut source = Bitmap::white(width, height).unwrap();
    for y in 0..height {
        source.set(column, y, true);
    }
    for x in 0..width {
        source.set(x, row, true);
    }
    let fitted = fit(width, height);
    let page = &compose(&[source], &header()).unwrap()[0];
    let (xs, ys) = content(fitted);
    assert!(
        xs.clone().any(|x| all(page, x..x + 1, ys.clone(), true)),
        "{width}x{height}, column {column}: no unbroken column"
    );
    assert!(
        ys.clone().any(|y| all(page, xs.clone(), y..y + 1, true)),
        "{width}x{height}, row {row}: no unbroken row"
    );
    assert!(
        !all(page, xs, ys, true),
        "positive control: not simply black"
    );
}

#[test]
fn a_one_dot_line_survives_a_slight_shrink() {
    // Letter: 1734 -> 1728 across.
    for position in [0, 1, 500, 1000, 1733] {
        assert_lines_survive(1734, 2156, position, position.min(2155));
    }
}

#[test]
fn a_one_dot_line_survives_a_deep_shrink_wherever_it_falls() {
    // 3000 x 4000 shrinks by 0.563 to 1689 x 2252, so a result dot covers 1.78 source dots and a line
    // can fall anywhere across one: every position over several result dots.
    assert_eq!(
        fit(3000, 4000),
        Fit {
            width: 1689,
            height: 2252,
            turned: false
        }
    );
    for position in 0..12 {
        assert_lines_survive(3000, 4000, position, position);
    }
    assert_lines_survive(3000, 4000, 2999, 3999);
}

#[test]
fn a_one_dot_line_survives_turning() {
    for position in [0, 3, 7, 1000, 1620] {
        assert_lines_survive(2385, 1621, position, position);
    }
}

#[test]
fn a_page_of_half_black_dots_is_not_turned_solid_by_a_slight_shrink() {
    // A checkerboard at a slight shrink: majority rule, so it neither fills in nor empties out.
    let mut source = Bitmap::white(1734, 2156).unwrap();
    for y in 0..2156 {
        for x in 0..1734 {
            source.set(x, y, (x + y) % 2 == 0);
        }
    }
    let fitted = fit(1734, 2156);
    let page = &compose(&[source], &header()).unwrap()[0];
    let (xs, ys) = content(fitted);
    let total = u64::from(fitted.width) * u64::from(fitted.height);
    let black = ys
        .flat_map(|y| xs.clone().map(move |x| (x, y)))
        .filter(|&(x, y)| page.is_black(x, y))
        .count() as u64;
    assert!(
        black * 10 > total * 4 && black * 10 < total * 6,
        "{black} of {total} black"
    );
}

#[test]
fn weights_cover_each_result_dot_exactly_once_over() {
    for (out, source) in [(1728, 1734), (1689, 3000), (7, 10), (5, 5)] {
        for mirrored in [false, true] {
            let all = weights(out, source, mirrored);
            assert_eq!(all.len(), out as usize);
            for dots in &all {
                assert_eq!(
                    dots.iter().map(|(_, overlap)| overlap).sum::<u64>(),
                    u64::from(source),
                    "a result dot is `source` units long"
                );
                assert!(dots.iter().all(|(dot, _)| *dot < source));
            }
            // And every source dot is covered by `out` units in total.
            let mut per_source = vec![0_u64; source as usize];
            for (dot, overlap) in all.iter().flatten() {
                per_source[*dot as usize] += overlap;
            }
            assert!(per_source.iter().all(|units| *units == u64::from(out)));
        }
    }
    assert_eq!(
        weights(2, 4, false),
        vec![vec![(0, 2), (1, 2)], vec![(2, 2), (3, 2)]]
    );
    assert_eq!(
        weights(2, 4, true),
        vec![vec![(3, 2), (2, 2)], vec![(1, 2), (0, 2)]],
        "mirrored: result dot 0 lies over the last source dots"
    );
}

#[test]
fn a_landscape_page_is_turned_anticlockwise_and_keeps_its_shape() {
    // A4 landscape at 204 x 196 dpi: 11.69 x 8.27 inches. Turned it is 8.27 x 11.69, shrunk by
    // 11.4898 / 11.6912 = 0.98278 to the height under the header: 1658 x 2252.
    let fitted = fit(2385, 1621);
    assert_eq!(
        fitted,
        Fit {
            width: 1658,
            height: 2252,
            turned: true
        }
    );
    // The shape, in inches, is kept to within a dot.
    let source_ratio: f64 = (2385.0 / 204.0) / (1621.0 / 196.0);
    let result_ratio = (2252.0 / 196.0) / (1658.0 / 204.0);
    assert!((source_ratio - result_ratio).abs() / source_ratio < 1.0 / 1600.0);

    // A mark in the top-left corner of the landscape page ends up bottom-left.
    let mut source = Bitmap::white(2385, 1621).unwrap();
    for y in 0..200 {
        for x in 0..200 {
            source.set(x, y, true);
        }
    }
    let page = &compose(&[source], &header()).unwrap()[0];
    let left = (1728 - 1658) / 2;
    let bottom = HEADER_BAND + 2252;
    assert!(page.is_black(left + 20, bottom - 20), "bottom left");
    assert!(!page.is_black(left + 20, HEADER_BAND + 20), "top left");
    assert!(
        !page.is_black(left + 1658 - 20, bottom - 20),
        "bottom right"
    );
    assert!(
        !page.is_black(left + 1658 - 20, HEADER_BAND + 20),
        "top right"
    );
}

#[test]
fn a_short_wide_page_that_fits_is_not_turned() {
    assert_eq!(
        fit(1500, 400),
        Fit {
            width: 1500,
            height: 400,
            turned: false
        }
    );
}

#[test]
fn an_extremely_thin_page_keeps_at_least_one_dot() {
    let fitted = fit(1, 32_768);
    assert!(fitted.width >= 1 && fitted.height <= CONTENT_HEIGHT);
    assert!(compose(&[solid(1, 32_768)], &header()).is_ok());
}

#[test]
fn the_same_pages_and_header_give_the_same_bitmaps() {
    let pages = [solid(2385, 1621), solid(1000, 500)];
    assert_eq!(
        compose(&pages, &header()).unwrap(),
        compose(&pages, &header()).unwrap()
    );
}
