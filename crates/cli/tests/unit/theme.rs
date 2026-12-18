//! Unit tests for `src/theme.rs`. Compiled as its `tests` module through the `#[path]` there, so
//! they reach private items.

use super::*;

#[test]
fn themes_become_terminal_colors_and_accents_switch() {
    let netrunner = sequence("Netrunner").unwrap();
    let none = "\x1b]1337;SetUserVar=QUANTIKA_GRADIENT=\x07";
    let netrunner = netrunner.strip_prefix(none).unwrap();
    assert!(netrunner.starts_with("\x1b]4;0;rgb:1b/1d/27\x07"));
    assert!(netrunner.contains("\x1b]4;15;rgb:ff/ff/ff\x07"));
    assert!(
        netrunner
            .ends_with("\x1b]10;rgb:00/ff/cc\x07\x1b]11;rgb:00/1a/22\x07\x1b]12;rgb:ff/00/55\x07")
    );
    assert_eq!(sequence(OWN), Some(format!("{RESET}{none}")));
    assert!(sequence("Nope").is_none());

    assert!(
        sequence(DEFAULT)
            .unwrap()
            .contains("\x1b]11;rgb:0e/11/16\x07"),
        "Quantika Steel is a gradient theme of its own"
    );
    // The window gets a gradient's colors from the top.
    let lights = sequence("Northern Lights").unwrap();
    let colors = "#04211F #0A1430 #1E0B33";
    assert!(lights.starts_with(&user_var("QUANTIKA_GRADIENT", colors)));
    assert!(
        lights.contains("\x1b]11;rgb:0a/14/30\x07"),
        "a terminal gets the middle"
    );

    assert!(!set_accent("Purple"));
    assert!(set_accent("Magenta"));
    assert_eq!(accent(), Color::LightMagenta);
    set_accent("Cyan");
}

#[test]
fn themes_have_their_own_names_and_gradients_are_themes() {
    let mut names: Vec<&str> = THEMES.iter().map(|theme| theme.0).chain([OWN]).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), THEMES.len() + 1);
    for (name, top, bottom) in GRADIENTS {
        let theme = THEMES.iter().find(|theme| theme.0 == name).unwrap();
        assert_eq!(gradient(name), Some([top, theme.1, bottom]));
    }
    assert_eq!(gradient("Netrunner"), None);
    for (name, background, foreground, cursor) in THEMES {
        for color in [background, foreground, cursor] {
            assert!(
                color.len() == 7 && u32::from_str_radix(&color[1..], 16).is_ok(),
                "{name}: {color}"
            );
        }
    }
}

/// `color` as the themes' palette has it.
fn hex(color: Color) -> String {
    let [r, g, b] = pixel(color);
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// WCAG's contrast ratio, from 1 (none) to 21 (black on white).
fn contrast(a: &str, b: &str) -> f64 {
    let luminance = |hex: &str| {
        let channel = |i: usize| {
            let c = u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f64 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn footer_colors_read_on_every_themes_background() {
    // 4.5 is WCAG's minimum for text. Popovers are on the palette's black, and a gradient
    // theme's text can be anywhere on its gradient.
    let gradients =
        (GRADIENTS.iter()).flat_map(|&(name, top, bottom)| [(name, top), (name, bottom)]);
    let backgrounds = (THEMES.iter().map(|theme| (theme.0, theme.1)))
        .chain(gradients)
        .chain([("popover", PALETTE[0])]);
    let text = [MUTED, RISE, FALL, BRANCH, NOTE].into_iter();
    let accents = ACCENTS.iter().map(|&(_, accent)| accent);
    for (theme, background) in backgrounds {
        for color in text.clone().chain(accents.clone()) {
            let ratio = contrast(&hex(color), background);
            assert!(ratio >= 4.5, "{color:?} on {theme}: {ratio:.2}");
        }
    }
    for (name, background, foreground, _) in THEMES {
        for background in gradient(name).unwrap_or([background; 3]) {
            let ratio = contrast(foreground, background);
            assert!(
                ratio >= 4.5,
                "{name}'s own text on {background}: {ratio:.2}"
            );
        }
    }
    // Chips: black text on the accent, and the palette's black.
    for (name, accent) in ACCENTS {
        let ratio = contrast(&hex(Color::Black), &hex(accent));
        assert!(ratio >= 4.5, "black on {name}: {ratio:.2}");
    }
    assert!(
        contrast(&hex(MUTED), "#FFFFFF") >= 3.0,
        "muted reads on a light terminal"
    );
    assert!(
        contrast(&hex(Color::DarkGray), THEMES[0].1) < 2.0,
        "why MUTED exists"
    );
}

#[test]
fn base64_pads_like_the_standard() {
    assert_eq!(base64(b"1"), "MQ==");
    assert_eq!(base64(b"12"), "MTI=");
    assert_eq!(base64(b"123"), "MTIz");
}
