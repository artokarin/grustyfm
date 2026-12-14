// SPDX-License-Identifier: GPL-3.0-or-later

//! The colour a mark is drawn in — the system's accent, one of GNOME's accent colours, or
//! any colour picked in GTK's chooser — and the stylesheet that draws it.
//!
//! A colour here is a background colour, the one its swatch in the preferences shows; text
//! in it as it is would not read on both a white list and a dark grey one. So a mark takes
//! its *standalone* version, by libadwaita 1.6's own rule for the accent: in OKLab, the
//! lightness at most 0.5 on a light style and at least 0.85 on a dark one, the hue and the
//! chroma kept. libadwaita 1.5, which this builds against, has neither the accent colours
//! nor CSS that could do it, so the rule is here, and the stylesheet is loaded again when
//! the style turns dark or light.

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use libadwaita as adw;
use tr::tr;

/// The colour of a mark: [`MarkColor`].
pub const MARK_COLOR_KEY: &str = "mark-color";

/// An sRGB colour, a byte a channel.
pub type Rgb = [u8; 3];

const BLUE: Rgb = [0x35, 0x84, 0xe4];
const TEAL: Rgb = [0x21, 0x90, 0xa4];
const GREEN: Rgb = [0x3a, 0x94, 0x4a];
const YELLOW: Rgb = [0xc8, 0x88, 0x00];
const ORANGE: Rgb = [0xed, 0x5b, 0x00];
const RED: Rgb = [0xe6, 0x2d, 0x42];
const PINK: Rgb = [0xd5, 0x61, 0x99];
const PURPLE: Rgb = [0x91, 0x41, 0xac];
const SLATE: Rgb = [0x6f, 0x83, 0x96];

/// GNOME's accent colours, in libadwaita 1.6's order and values (`adw_accent_color_to_rgba`).
pub const PALETTE: [Rgb; 9] = [BLUE, TEAL, GREEN, YELLOW, ORANGE, RED, PINK, PURPLE, SLATE];

/// The names of [`PALETTE`]'s colours, in its order.
pub fn palette_names() -> [String; 9] {
    [
        tr!("Blue"),
        tr!("Teal"),
        tr!("Green"),
        tr!("Yellow"),
        tr!("Orange"),
        tr!("Red"),
        tr!("Pink"),
        tr!("Purple"),
        tr!("Slate"),
    ]
}

/// The colour a mark is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkColor {
    /// The system's accent, whatever the user made it.
    #[default]
    Accent,
    /// A colour of the palette, or any other.
    Rgb(Rgb),
}

impl MarkColor {
    /// `accent` or `#rrggbb`, and the names the first version of the setting held. Anything
    /// else is the accent.
    pub fn from_setting(value: &str) -> Self {
        match value {
            "yellow" => MarkColor::Rgb(YELLOW),
            "red" => MarkColor::Rgb(RED),
            "green" => MarkColor::Rgb(GREEN),
            _ => parse_hex(value).map_or(MarkColor::Accent, MarkColor::Rgb),
        }
    }

    pub fn setting(self) -> String {
        match self {
            MarkColor::Accent => "accent".to_owned(),
            MarkColor::Rgb(rgb) => hex(rgb),
        }
    }

    /// What the text of a mark is drawn in. The accent's is libadwaita's, which the light
    /// and the dark style each define for themselves.
    fn css(self, dark: bool) -> String {
        match self {
            MarkColor::Accent => "@accent_color".to_owned(),
            MarkColor::Rgb(rgb) => hex(standalone(rgb, dark)),
        }
    }
}

/// `#rrggbb`.
pub fn hex([r, g, b]: Rgb) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn parse_hex(value: &str) -> Option<Rgb> {
    let digits = value.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// What GTK's colour chooser hands back, as a colour here.
pub fn rgb_of(rgba: &gdk::RGBA) -> Rgb {
    let byte = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(rgba.red()), byte(rgba.green()), byte(rgba.blue())]
}

/// A colour here, as GTK's colour chooser takes it.
pub fn rgba_of([r, g, b]: Rgb) -> gdk::RGBA {
    gdk::RGBA::new(f32::from(r) / 255.0, f32::from(g) / 255.0, f32::from(b) / 255.0, 1.0)
}

/// The style class of `rgb`'s swatch in the preferences, which [`marks_css`] fills in.
pub fn swatch_class(rgb: Rgb) -> String {
    format!("swatch-{}", &hex(rgb)[1..])
}

/// The colour text in `rgb` is drawn in on a dark style or a light one: libadwaita 1.6's
/// rule for the accent (`adw_rgba_to_standalone`).
fn standalone(rgb: Rgb, dark: bool) -> Rgb {
    let [lightness, a, b] = oklab(rgb);
    let lightness = if dark { lightness.max(0.85) } else { lightness.min(0.5) };
    srgb([lightness, a, b])
}

/// Björn Ottosson's OKLab, from sRGB.
fn oklab(rgb: Rgb) -> [f64; 3] {
    let [r, g, b] = rgb.map(|channel| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    let l = (0.412_221_470_8 * r + 0.536_332_536_3 * g + 0.051_445_992_9 * b).cbrt();
    let m = (0.211_903_498_2 * r + 0.680_699_545_1 * g + 0.107_396_956_6 * b).cbrt();
    let s = (0.088_302_461_9 * r + 0.281_718_837_6 * g + 0.629_978_700_5 * b).cbrt();
    [
        0.210_454_255_3 * l + 0.793_617_785_0 * m - 0.004_072_046_8 * s,
        1.977_998_495_1 * l - 2.428_592_205_0 * m + 0.450_593_709_9 * s,
        0.025_904_037_1 * l + 0.782_771_766_2 * m - 0.808_675_766_0 * s,
    ]
}

/// Back from OKLab to sRGB, what falls outside it clamped.
fn srgb([lightness, a, b]: [f64; 3]) -> Rgb {
    let l = (lightness + 0.396_337_777_4 * a + 0.215_803_757_3 * b).powi(3);
    let m = (lightness - 0.105_561_345_8 * a - 0.063_854_172_8 * b).powi(3);
    let s = (lightness - 0.089_484_177_5 * a - 1.291_485_548_0 * b).powi(3);
    [
        4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s,
        -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s,
        -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s,
    ]
    .map(|linear| {
        let c = linear.clamp(0.0, 1.0);
        let c = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
        (c * 255.0).round() as u8
    })
}

/// The look of a mark, of the cursor of the panel that is not active, and of the swatches
/// the preferences pick the colour with.
///
/// A mark (`marked`) is bold, in the colour `mark-color` names; the secondary columns
/// lose their dimming, or a mark would be half there. The other panel's cursor is a frame,
/// as in Total Commander: where it is still shows, and which panel the keys go to does too.
/// A swatch is a round button in its colour, its tick dark where the colour is light; the
/// accent's button is filled with the accent, its tick there all along and seen only when
/// it is pressed, so that the button keeps its width.
fn marks_css(color: MarkColor, dark: bool) -> String {
    let mut css = format!(
        ".marked {{ color: {}; font-weight: bold; opacity: 1; }}
         .inactive columnview > listview > row:selected {{
             background-color: transparent;
             box-shadow: inset 0 0 0 1px alpha(@accent_bg_color, .6);
         }}
         button.mark-swatch {{ min-width: 28px; min-height: 28px; padding: 0; border-radius: 9999px; }}
         button.mark-accent {{ background-color: @accent_bg_color; color: @accent_fg_color; }}
         button.mark-accent image {{ opacity: 0; }}
         button.mark-accent:checked image {{ opacity: 1; }}",
        color.css(dark)
    );
    let custom = match color {
        MarkColor::Rgb(rgb) if !PALETTE.contains(&rgb) => Some(rgb),
        _ => None,
    };
    for rgb in PALETTE.into_iter().chain(custom) {
        let tick = if oklab(rgb)[0] > 0.75 { "rgba(0, 0, 0, .8)" } else { "white" };
        css.push_str(&format!(
            "\nbutton.mark-swatch.{} {{ background-color: {}; color: {tick}; }}",
            swatch_class(rgb),
            hex(rgb)
        ));
    }
    css
}

thread_local! {
    /// The provider of [`marks_css`], kept to be loaded again when the colour or the style
    /// changes.
    static MARKS_CSS: std::cell::RefCell<Option<gtk::CssProvider>> = const { std::cell::RefCell::new(None) };
}

/// Installs [`marks_css`] once for the whole display, and follows `mark-color` and the
/// style turning dark or light — both panels ask; the first one does it.
pub(super) fn install_marks_css(settings: &gio::Settings) {
    if MARKS_CSS.with_borrow(Option::is_some) {
        return;
    }
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    MARKS_CSS.set(Some(provider));
    load_marks_css(settings);
    settings.connect_changed(Some(MARK_COLOR_KEY), |settings, _| load_marks_css(settings));
    adw::StyleManager::default().connect_dark_notify(glib::clone!(
        #[strong]
        settings,
        move |_| load_marks_css(&settings)
    ));
}

fn load_marks_css(settings: &gio::Settings) {
    let color = MarkColor::from_setting(&settings.string(MARK_COLOR_KEY));
    let dark = adw::StyleManager::default().is_dark();
    MARKS_CSS.with_borrow(|provider| {
        if let Some(provider) = provider {
            provider.load_from_string(&marks_css(color, dark));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setting_reads_back_as_it_was_written() {
        for color in [MarkColor::Accent, MarkColor::Rgb(BLUE), MarkColor::Rgb([0x12, 0x34, 0x56])] {
            assert_eq!(MarkColor::from_setting(&color.setting()), color);
        }
        assert_eq!(MarkColor::Rgb(BLUE).setting(), "#3584e4");
        assert_eq!(MarkColor::from_setting("#ABCDEF"), MarkColor::Rgb([0xab, 0xcd, 0xef]));
    }

    #[test]
    fn the_first_version_s_names_are_the_palette_s_colours() {
        assert_eq!(MarkColor::from_setting("yellow"), MarkColor::Rgb(YELLOW));
        assert_eq!(MarkColor::from_setting("red"), MarkColor::Rgb(RED));
        assert_eq!(MarkColor::from_setting("green"), MarkColor::Rgb(GREEN));
    }

    #[test]
    fn anything_else_is_the_accent() {
        for value in
            ["accent", "", "whatever", "#12345", "#1234567", "#+12345", "#ggghhh", "3584e4"]
        {
            assert_eq!(MarkColor::from_setting(value), MarkColor::Accent, "{value:?}");
        }
    }

    #[test]
    fn the_palette_s_text_colours_are_libadwaita_s() {
        // libadwaita 1.6's own, light and dark, for each of its accent colours.
        let expected = [
            ("#0461be", "#81d0ff"),
            ("#007184", "#7bdff4"),
            ("#15772e", "#8de698"),
            ("#905300", "#ffc057"),
            ("#b62200", "#ff9c5b"),
            ("#c00023", "#ff888c"),
            ("#a2326c", "#ffa0d8"),
            ("#8939a4", "#fba7ff"),
            ("#526678", "#bbd1e5"),
        ];
        for (rgb, (light, dark)) in PALETTE.into_iter().zip(expected) {
            assert_eq!(hex(standalone(rgb, false)), light, "{}", hex(rgb));
            assert_eq!(hex(standalone(rgb, true)), dark, "{}", hex(rgb));
        }
    }

    #[test]
    fn a_colour_that_already_reads_is_left_as_it_is() {
        let navy = [0x1a, 0x23, 0x5f];
        assert_eq!(standalone(navy, false), navy);
        let pale = [0xf0, 0xe0, 0xa0];
        assert_eq!(standalone(pale, true), pale);
    }

    #[test]
    fn a_light_colour_is_darkened_on_a_light_style_and_keeps_its_hue() {
        let pale = [0xff, 0xee, 0x88];
        let text = standalone(pale, false);
        let [lightness, a, b] = oklab(text);
        assert!(lightness <= 0.5 + 0.005, "{lightness}");
        let [_, a0, b0] = oklab(pale);
        assert!((b.atan2(a) - b0.atan2(a0)).abs() < 0.1, "{} against {}", hex(text), hex(pale));
    }

    #[test]
    fn oklab_goes_there_and_back() {
        for rgb in PALETTE.into_iter().chain([[0, 0, 0], [255, 255, 255], [0x12, 0x34, 0x56]]) {
            assert_eq!(srgb(oklab(rgb)), rgb);
        }
    }

    #[test]
    fn the_accent_is_the_style_s_and_a_colour_follows_the_style() {
        assert!(marks_css(MarkColor::Accent, false).contains(".marked { color: @accent_color;"));
        assert!(marks_css(MarkColor::Rgb(BLUE), false).contains(".marked { color: #0461be;"));
        assert!(marks_css(MarkColor::Rgb(BLUE), true).contains(".marked { color: #81d0ff;"));
    }

    #[test]
    fn every_swatch_is_drawn_and_another_colour_too() {
        let css = marks_css(MarkColor::Rgb([0x12, 0x34, 0x56]), false);
        for rgb in PALETTE {
            assert!(css.contains(&format!(
                ".{} {{ background-color: {};",
                swatch_class(rgb),
                hex(rgb)
            )));
        }
        assert!(css.contains(".swatch-123456 { background-color: #123456; color: white; }"));
        let css = marks_css(MarkColor::Rgb([0xf0, 0xf0, 0xd0]), false);
        assert!(
            css.contains(".swatch-f0f0d0 { background-color: #f0f0d0; color: rgba(0, 0, 0, .8); }")
        );
    }
}
