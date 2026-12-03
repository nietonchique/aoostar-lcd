// SPDX-License-Identifier: MIT OR Apache-2.0
// SPDX-FileCopyrightText: Copyright (c) 2025 Markus Zehnder

#![forbid(non_ascii_idents)]
#![deny(unsafe_code)]

use bytes::{BufMut, BytesMut};
use image::{RgbImage, RgbaImage};

mod aoo_screen;
mod fake_serialport;

pub use aoo_screen::{AooScreen, AooScreenBuilder, DISPLAY_SIZE};
pub use fake_serialport::FakeSerialPort;

/// Trait definition to get a RGB 565 representation from a source image.
pub trait ToRgb565 {
    /// Get an RGB 565 representation of the image in little endian format.
    fn to_rgb565_le(&self) -> BytesMut;

    /// Convert a single RGB 888 pixel to 16 bit RGB 565 format.
    fn convert_rgb(&self, r: u8, g: u8, b: u8) -> u16 {
        rgb888_to_rgb565(r, g, b)
    }
}

#[inline]
const fn rgb888_to_rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((r & 0xF8) as u16) << 8 | ((g & 0xFC) as u16) << 3 | ((b as u16) >> 3)
}

fn encode_rgb565_le(
    width: u32,
    height: u32,
    pixels: impl Iterator<Item = (u8, u8, u8)>,
) -> BytesMut {
    let mut out = BytesMut::with_capacity(width as usize * height as usize * 2);
    for (r, g, b) in pixels {
        out.put_u16_le(rgb888_to_rgb565(r, g, b));
    }
    out
}

impl ToRgb565 for &RgbImage {
    fn to_rgb565_le(&self) -> BytesMut {
        encode_rgb565_le(
            self.width(),
            self.height(),
            self.pixels().map(|p| (p.0[0], p.0[1], p.0[2])),
        )
    }
}

impl ToRgb565 for &RgbaImage {
    fn to_rgb565_le(&self) -> BytesMut {
        encode_rgb565_le(
            self.width(),
            self.height(),
            self.pixels().map(|p| (p.0[0], p.0[1], p.0[2])),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, Rgba};

    #[test]
    fn rgb_and_rgba_encode_identical_rgb565_le() {
        let mut rgb = RgbImage::new(2, 1);
        rgb.put_pixel(0, 0, Rgb([0xFF, 0x00, 0x00])); // red -> 0xF800
        rgb.put_pixel(1, 0, Rgb([0x00, 0xFF, 0x00])); // green -> 0x07E0

        let mut rgba = RgbaImage::new(2, 1);
        rgba.put_pixel(0, 0, Rgba([0xFF, 0x00, 0x00, 0x80]));
        rgba.put_pixel(1, 0, Rgba([0x00, 0xFF, 0x00, 0xFF]));

        let expected: &[u8] = &[0x00, 0xF8, 0xE0, 0x07];
        assert_eq!((&rgb).to_rgb565_le().as_ref(), expected);
        assert_eq!((&rgba).to_rgb565_le().as_ref(), expected);
    }
}
