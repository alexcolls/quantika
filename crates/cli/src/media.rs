//! Pictures in the terminal: real pixels where it can draw them (the Quantika window, kitty,
//! iTerm2, sixel terminals), half blocks elsewhere. From kalipso's media.rs, cut down to what
//! Quantika draws.

use std::sync::OnceLock;

use image::{DynamicImage, RgbaImage};
use ratatui::Frame;
use ratatui::layout::{Rect, Size};
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{FontSize, Resize, StatefulImage};

static PICKER: OnceLock<Picker> = OnceLock::new();

/// Asks the terminal how it draws pictures. Must run before anything else reads stdin, which
/// would take the answer. The Quantika window takes iTerm2's pictures, and needn't be asked.
pub fn init() {
    let mut picker = Picker::halfblocks();
    if std::env::var_os("QUANTIKA_APP").is_some() {
        picker.set_protocol_type(ProtocolType::Iterm2);
    } else if std::env::var_os("TERM_PROGRAM").is_none_or(|name| name != "quantika") {
        picker = Picker::from_query_stdio().unwrap_or(picker);
    } // Or else it's in a Terminal tab, which draws none, whatever the terminal around it does.
    let _ = PICKER.set(picker);
}

fn picker() -> &'static Picker {
    PICKER.get_or_init(Picker::halfblocks)
}

/// Whether the terminal draws real pixels, not half blocks.
pub fn pixels() -> bool {
    picker().protocol_type() != ProtocolType::Halfblocks
}

/// A cell's size in pixels, as the terminal says now. The answer asked for at startup can come
/// before the window has its font, and a font size change makes it stale. Half blocks show two
/// pixels a cell, one over the other, so pictures for them are drawn that small.
pub fn cell_size() -> (u16, u16) {
    if !pixels() {
        return (1, 2);
    }
    let asked = picker().font_size();
    match crossterm::terminal::window_size() {
        Ok(size) if size.columns > 0 && size.rows > 0 && size.width >= size.columns => {
            (size.width / size.columns, size.height / size.rows)
        }
        _ => (asked.width, asked.height),
    }
}

/// A picture ready to draw.
pub struct Shown {
    protocol: StatefulProtocol,
}

impl Shown {
    pub fn new(image: DynamicImage) -> Shown {
        // How the terminal draws pictures, from the picker, with the cell size it has now.
        let kind =
            (picker().new_resize_protocol(DynamicImage::new_rgba8(1, 1))).protocol_type_owned();
        let (width, height) = cell_size();
        Shown {
            protocol: StatefulProtocol::new(image, FontSize::new(width, height), None, kind),
        }
    }
}

/// An SVG document drawn as large as fits `area`, in cells, transparent where it is.
pub fn svg(text: &str, area: Size) -> Result<Shown, String> {
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(text, &options, &resvg::usvg::Resolvers::default())
        .map_err(|err| err.to_string())?;
    let size = tree.size();
    let cell = cell_size();
    let room = (
        f32::from(area.width.max(1)) * f32::from(cell.0),
        f32::from(area.height.max(1)) * f32::from(cell.1),
    );
    let scale = (room.0 / size.width()).min(room.1 / size.height());
    let (width, height) = (
        (size.width() * scale).ceil() as u32,
        (size.height() * scale).ceil() as u32,
    );
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(width, height).ok_or("the SVG has no size".to_owned())?;
    let scaled = resvg::tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, scaled, &mut pixmap.as_mut());
    let image = RgbaImage::from_raw(width, height, pixmap.take_demultiplied())
        .ok_or("the SVG didn't draw".to_owned())?;
    Ok(Shown::new(DynamicImage::ImageRgba8(image)))
}

/// The picture fitted in `area`, at its top left.
pub fn draw(frame: &mut Frame, area: Rect, shown: &mut Shown) {
    let fits = (shown.protocol).size_for(Resize::Fit(None), Size::new(area.width, area.height));
    let at = Rect {
        width: fits.width.min(area.width),
        height: fits.height.min(area.height),
        ..area
    };
    frame.render_stateful_widget(StatefulImage::default(), at, &mut shown.protocol);
}
