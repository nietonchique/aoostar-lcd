//! Minimal drawing surface: tiny-skia shapes plus `ab_glyph` text on an opaque
//! background. Because every pixel stays opaque, premultiplied and straight
//! colour are identical and text coverage blends directly into the pixmap.

use ab_glyph::{Font, FontRef, Glyph, GlyphId, PxScale, ScaleFont, point};
use image::RgbImage;
use std::sync::LazyLock;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Rect, Transform};

use super::theme::{MIN_SIZE, Rgb};

#[derive(Debug, Clone, Copy)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Weight {
    Medium,
    Bold,
}

struct Family {
    medium: FontRef<'static>,
    bold: FontRef<'static>,
}

impl Family {
    fn load(medium: &'static [u8], bold: &'static [u8]) -> anyhow::Result<Self> {
        Ok(Self {
            medium: FontRef::try_from_slice(medium)?,
            bold: FontRef::try_from_slice(bold)?,
        })
    }
}

struct Fonts {
    default: Family,
    cyrillic_supplement: Family,
    chinese: Family,
    korean: Family,
    armenian: Family,
    georgian: Family,
}

impl Fonts {
    fn load() -> anyhow::Result<Self> {
        Ok(Self {
            default: Family::load(
                include_bytes!("../../fonts/RobotoCondensed-Medium.ttf"),
                include_bytes!("../../fonts/RobotoCondensed-Bold.ttf"),
            )?,
            cyrillic_supplement: Family::load(
                include_bytes!("../../fonts/NotoSansCyrillicSupplement-Medium.ttf"),
                include_bytes!("../../fonts/NotoSansCyrillicSupplement-Bold.ttf"),
            )?,
            chinese: Family::load(
                include_bytes!("../../fonts/NotoSansSC-Medium.ttf"),
                include_bytes!("../../fonts/NotoSansSC-Bold.ttf"),
            )?,
            korean: Family::load(
                include_bytes!("../../fonts/NotoSansKR-Medium.ttf"),
                include_bytes!("../../fonts/NotoSansKR-Bold.ttf"),
            )?,
            armenian: Family::load(
                include_bytes!("../../fonts/NotoSansArmenian-Medium.ttf"),
                include_bytes!("../../fonts/NotoSansArmenian-Bold.ttf"),
            )?,
            georgian: Family::load(
                include_bytes!("../../fonts/NotoSansGeorgian-Medium.ttf"),
                include_bytes!("../../fonts/NotoSansGeorgian-Bold.ttf"),
            )?,
        })
    }
}

// ohmyrust:allow PROD_UNWRAP reason="All fonts are immutable include_bytes assets parsed by the glyph coverage test before release."
static FONTS: LazyLock<Fonts> = LazyLock::new(|| Fonts::load().expect("embedded fonts parse"));

pub fn check_fonts() -> anyhow::Result<()> {
    Fonts::load().map(|_| ())
}

#[cfg(test)]
pub(crate) fn has_glyph(weight: Weight, ch: char) -> bool {
    ch.is_whitespace() || font_for(weight, ch).glyph_id(ch).0 != 0
}

fn font_for(weight: Weight, ch: char) -> &'static FontRef<'static> {
    let family = match ch as u32 {
        0x0514..=0x052F => &FONTS.cyrillic_supplement,
        0x0530..=0x058F | 0xFB13..=0xFB17 => &FONTS.armenian,
        0x10A0..=0x10FF | 0x1C90..=0x1CBF | 0x2D00..=0x2D2F => &FONTS.georgian,
        0x1100..=0x11FF | 0xAC00..=0xD7AF => &FONTS.korean,
        0x2E80..=0x9FFF | 0xF900..=0xFAFF => &FONTS.chinese,
        _ => &FONTS.default,
    };
    match weight {
        Weight::Medium => &family.medium,
        Weight::Bold => &family.bold,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Text style: pixel size is the font's em height.
#[derive(Debug, Clone, Copy)]
pub struct Style {
    pub size: f32,
    pub weight: Weight,
    pub color: Rgb,
}

impl Style {
    pub const fn new(size: f32, weight: Weight, color: Rgb) -> Self {
        Self {
            size,
            weight,
            color,
        }
    }

    pub const fn color(self, color: Rgb) -> Self {
        Self { color, ..self }
    }

    pub const fn size(self, size: f32) -> Self {
        Self { size, ..self }
    }
}

pub struct Canvas {
    pixmap: Pixmap,
}

impl Canvas {
    pub fn new(width: u32, height: u32, background: Rgb) -> Self {
        let mut pixmap = Pixmap::new(width, height).expect("non-zero canvas size");
        pixmap.fill(background.into());
        Self { pixmap }
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgb) {
        if let Some(rect) = Rect::from_xywh(x, y, w, h) {
            self.pixmap
                .fill_rect(rect, &paint(color), Transform::identity(), None);
        }
    }

    pub fn rounded_rect(
        &mut self,
        left: f32,
        top: f32,
        width: f32,
        height: f32,
        radius: f32,
        color: Rgb,
    ) {
        let radius = radius.min(width / 2.0).min(height / 2.0);
        if radius <= 0.0 {
            self.rect(left, top, width, height, color);
            return;
        }
        // Cubic approximation of a quarter circle.
        let ctrl = radius * 0.552_284_8;
        let right = left + width;
        let bottom = top + height;
        let mut builder = PathBuilder::new();
        builder.move_to(left + radius, top);
        builder.line_to(right - radius, top);
        builder.cubic_to(
            right - radius + ctrl,
            top,
            right,
            top + radius - ctrl,
            right,
            top + radius,
        );
        builder.line_to(right, bottom - radius);
        builder.cubic_to(
            right,
            bottom - radius + ctrl,
            right - radius + ctrl,
            bottom,
            right - radius,
            bottom,
        );
        builder.line_to(left + radius, bottom);
        builder.cubic_to(
            left + radius - ctrl,
            bottom,
            left,
            bottom - radius + ctrl,
            left,
            bottom - radius,
        );
        builder.line_to(left, top + radius);
        builder.cubic_to(
            left,
            top + radius - ctrl,
            left + radius - ctrl,
            top,
            left + radius,
            top,
        );
        builder.close();
        if let Some(path) = builder.finish() {
            self.pixmap.fill_path(
                &path,
                &paint(color),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: Rgb) {
        if let Some(path) = PathBuilder::from_circle(cx, cy, radius) {
            self.pixmap.fill_path(
                &path,
                &paint(color),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    /// Horizontal meter: track plus a filled share, `fraction` clamped to 0..=1.
    pub fn meter(&mut self, area: Area, fraction: f32, fill: Rgb, track: Rgb) {
        let Area { x, y, w, h } = area;
        self.rounded_rect(x, y, w, h, h / 2.0, track);
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if fraction > 0.0 {
            self.rounded_rect(x, y, (w * fraction).max(h), h, h / 2.0, fill);
        }
    }

    /// Width of `text` in pixels.
    pub fn measure(style: Style, text: &str) -> f32 {
        layout_glyphs(style, text, 0.0, 0.0, |_, _| {})
    }

    /// Cap height for vertical centring of digits and capitals.
    pub const fn cap_height(style: Style) -> f32 {
        style.size * 0.711
    }

    /// Exact ink extents of `text`: how far the drawn pixels reach above
    /// and below the baseline. Vertical centring must use this, not a
    /// size ratio: without descenders the block would sit too low, without
    /// overshoot digits (Å) too high.
    pub fn ink_box(style: Style, text: &str) -> (f32, f32) {
        let mut top = 0.0_f32;
        let mut bottom = 0.0_f32;
        layout_glyphs(style, text, 0.0, 0.0, |font, glyph| {
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                top = top.min(bounds.min.y);
                bottom = bottom.max(bounds.max.y);
            }
        });
        (-top, bottom)
    }

    /// Draws `text` with its baseline at `baseline`; returns the drawn width.
    pub fn text(&mut self, x: f32, baseline: f32, align: Align, style: Style, text: &str) -> f32 {
        let width = Self::measure(style, text);
        let start = match align {
            Align::Left => x,
            Align::Center => x - width / 2.0,
            Align::Right => x - width,
        };
        let (canvas_w, canvas_h) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let stride = self.pixmap.width() as usize;
        let pixels = self.pixmap.pixels_mut();
        layout_glyphs(style, text, start, baseline, |font, glyph| {
            let Some(outlined) = font.outline_glyph(glyph) else {
                return;
            };
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, coverage| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px < 0 || py < 0 || px >= canvas_w || py >= canvas_h {
                    return;
                }
                let coverage = coverage.clamp(0.0, 1.0);
                let index = py as usize * stride + px as usize;
                let old = pixels[index];
                let blend = |dst: u8, src: u8| -> u8 {
                    f32::from(dst)
                        .mul_add(1.0 - coverage, f32::from(src) * coverage)
                        .round() as u8
                };
                if let Some(color) = tiny_skia::PremultipliedColorU8::from_rgba(
                    blend(old.red(), style.color.0),
                    blend(old.green(), style.color.1),
                    blend(old.blue(), style.color.2),
                    255,
                ) {
                    pixels[index] = color;
                }
            });
        });
        width
    }

    /// Like [`Canvas::text`] but shrinks the font down to [`MIN_SIZE`], then
    /// truncates with an ellipsis, so the text never exceeds `max_width`.
    pub fn text_fit(
        &mut self,
        x: f32,
        baseline: f32,
        align: Align,
        style: Style,
        max_width: f32,
        text: &str,
    ) -> f32 {
        let fitted = fit(style, MIN_SIZE.min(style.size), max_width, text);
        self.text(x, baseline, align, fitted.0, &fitted.1)
    }

    /// Tightly packed RGBA8888 pixel buffer of the opaque pixmap.
    pub fn rgba(&self) -> &[u8] {
        self.pixmap.data()
    }

    pub fn into_rgb(self) -> RgbImage {
        let (width, height) = (self.pixmap.width(), self.pixmap.height());
        let mut out = RgbImage::new(width, height);
        for (target, source) in out.pixels_mut().zip(self.pixmap.pixels()) {
            *target = image::Rgb([source.red(), source.green(), source.blue()]);
        }
        out
    }
}

/// Walks positioned glyphs for `text` with per-character font selection and
/// same-font kerning. Returns total horizontal advance.
fn layout_glyphs(
    style: Style,
    text: &str,
    start_x: f32,
    baseline: f32,
    mut visit: impl FnMut(&'static FontRef<'static>, Glyph),
) -> f32 {
    let scale = PxScale::from(style.size);
    let mut caret = start_x;
    let mut previous: Option<(GlyphId, &'static FontRef<'static>)> = None;
    for ch in text.chars() {
        let font = font_for(style.weight, ch);
        let scaled = font.as_scaled(scale);
        let id = scaled.glyph_id(ch);
        if let Some((prev_id, prev_font)) = previous
            && std::ptr::eq(prev_font, font)
        {
            caret += scaled.kern(prev_id, id);
        }
        let glyph = id.with_scale_and_position(scale, point(caret, baseline));
        caret += scaled.h_advance(id);
        previous = Some((id, font));
        visit(font, glyph);
    }
    caret - start_x
}

/// Picks the largest size ≥ `min_size` that fits, otherwise truncates.
pub fn fit(style: Style, min_size: f32, max_width: f32, text: &str) -> (Style, String) {
    let mut size = style.size;
    while size > min_size && Canvas::measure(style.size(size), text) > max_width {
        size -= 1.0;
    }
    let style = style.size(size.max(min_size));
    if Canvas::measure(style, text) <= max_width {
        return (style, text.to_owned());
    }
    let mut candidate = String::with_capacity(text.len() + '…'.len_utf8());
    for (byte_index, _) in text.char_indices().rev() {
        candidate.clear();
        candidate.push_str(text[..byte_index].trim_end());
        candidate.push('…');
        if Canvas::measure(style, &candidate) <= max_width {
            return (style, candidate);
        }
    }
    (style, String::new())
}

fn paint(color: Rgb) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.0, color.1, color.2, 255);
    paint.anti_alias = true;
    paint
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::theme::TEXT;

    #[test]
    fn fit_shrinks_then_truncates_within_width() {
        let style = Style::new(40.0, Weight::Bold, TEXT);
        let (fitted, text) = fit(style, 28.0, 120.0, "example-service-very-long-name");
        assert_eq!(fitted.size, 28.0);
        assert!(text.ends_with('…'));
        assert!(Canvas::measure(fitted, &text) <= 120.0);

        let (fitted, text) = fit(style, 28.0, 400.0, "gitea");
        assert_eq!(fitted.size, 40.0);
        assert_eq!(text, "gitea");
    }

    #[test]
    fn panel_fonts_cover_regional_alphabets_and_symbols() {
        for weight in [Weight::Medium, Weight::Bold] {
            for ch in "ПАМЯТЬ თავისუფალი Დ ԴԻՍԿ սկավառակ Ӕӕ Ӏӏ Ҧҧ Ԥԥ Ҩҩ Əə İı ° … ·".chars()
            {
                assert_ne!(font_for(weight, ch).glyph_id(ch).0, 0, "{ch:?} missing");
            }
        }
    }
}
