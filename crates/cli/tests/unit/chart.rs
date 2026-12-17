//! Unit tests for `src/chart.rs`. Compiled as its `tests` module through the `#[path]` there, so
//! they reach private items.

use quantika_core::{Price, Qty};

use super::*;

fn bar(open: f64, close: f64) -> Bar {
    Bar {
        ts: 0,
        open: Price::from_f64(open),
        high: Price::from_f64(open.max(close)),
        low: Price::from_f64(open.min(close)),
        close: Price::from_f64(close),
        volume: Qty::from_f64(1.0),
    }
}

/// The pixel at `(x, y)`, without its alpha.
fn at(image: &RgbaImage, x: u32, y: u32) -> [u8; 3] {
    let [r, g, b, _] = image.get_pixel(x, y).0;
    [r, g, b]
}

#[test]
fn candles_rise_and_fall_where_their_prices_are() {
    // Up from 10 to 20, then down from 20 to 10: two candles, each half the width.
    let bars = [bar(10.0, 20.0), bar(20.0, 10.0)];
    let plot = Plot {
        bars: &bars,
        candles: true,
        overlay: &[],
        cursor: None,
        range: (10.0, 20.0),
    };
    let image = render(&plot, 100, 100).unwrap();
    assert_eq!((image.width(), image.height()), (100, 100));
    // Mid-body, at 15: the left candle rises, the right one falls.
    let middle = (prices_height(100) / 2.0) as u32;
    assert_eq!(at(&image, 25, middle), theme::pixel(RISE));
    assert_eq!(at(&image, 75, middle), theme::pixel(FALL));
    // Clear beside the bodies, between the two candles, over the volume.
    assert_eq!(image.get_pixel(50, middle).0[3], 0, "transparent there");
    assert!(image.get_pixel(25, 99).0[3] > 0, "volume at the bottom");
}

#[test]
fn a_chart_has_room_over_and_under_its_prices() {
    let (low, high) = range(&[bar(100.0, 110.0)]);
    assert!(low < 100.0 && high > 110.0, "{low} {high}");
    assert_eq!(range(&[]), (0.0, 1.0));
}

#[test]
fn a_drawdown_fills_up_to_zero_and_fills_are_marked_at_their_prices() {
    // From 0 down to -10 and back: the area between it and zero, at the top, is filled.
    let drawdown = Series {
        points: vec![(0.0, 0.0), (1.0, -10.0), (2.0, 0.0)],
        color: FALL,
        fill: true,
    };
    let over = ((0.0, 2.0), (-10.0, 0.0));
    let buy = Mark {
        x: 0.5,
        y: -2.0,
        buy: true,
    };
    let image = lines(&[drawdown], &[buy], over, 200, 100).unwrap();
    let [r, g, b, alpha] = image.get_pixel(100, 30).0;
    assert!((1..255).contains(&alpha), "faint under the line, {alpha}");
    let near = |a: u8, b: u8| a.abs_diff(b) <= 4;
    let fall = theme::pixel(FALL);
    assert!(
        near(r, fall[0]) && near(g, fall[1]) && near(b, fall[2]),
        "{r} {g} {b}"
    );
    assert_eq!(image.get_pixel(20, 95).0[3], 0, "nothing under the line");
    // The ▲ points up at -2, at a quarter of the way across.
    assert_eq!(at(&image, 50, 24), theme::pixel(RISE));
    assert_eq!(bounds(&[]), ((0.0, 1.0), (0.0, 1.0)));
}

#[test]
fn an_indicator_s_line_is_drawn_at_its_values() {
    // Flat at 12, under both candles' bodies' middles, which are at 15.
    let bars = [bar(10.0, 20.0), bar(20.0, 10.0)];
    let plot = Plot {
        bars: &bars,
        candles: true,
        overlay: &[12.0, 12.0],
        cursor: None,
        range: (10.0, 20.0),
    };
    let image = render(&plot, 100, 100).unwrap();
    let row = (prices_height(100) * 0.8) as u32;
    assert_eq!(at(&image, 50, row), theme::pixel(OVERLAY));
}
