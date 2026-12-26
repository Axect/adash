//! Small previews of chat images (`?thumb=1`): a chat with twenty screenshots is megabytes on a
//! phone's link while each shows 140 px high. The original loads when the picture is opened.
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, Rgb, RgbImage};
use std::io::Cursor;

/// Twice the size shown, for dense screens.
const MAX_W: u32 = 640;
const MAX_H: u32 = 320;
/// Below this the original is as good.
const SMALL: usize = 16 * 1024;

/// JPEG preview, or None when the original should be sent (small already, not decodable, or the
/// preview came out no smaller).
pub fn jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() <= SMALL {
        return None;
    }
    let mut r = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut lim = Limits::default();
    lim.max_image_width = Some(20_000);
    lim.max_image_height = Some(20_000);
    lim.max_alloc = Some(256 << 20);
    r.limits(lim);
    let mut d = r.into_decoder().ok()?;
    let turn = d.orientation().ok();
    let mut img = DynamicImage::from_decoder(d).ok()?;
    if let Some(t) = turn {
        img.apply_orientation(t); // phone photos carry their rotation beside the pixels
    }
    if img.width() > MAX_W || img.height() > MAX_H {
        img = img.thumbnail(MAX_W, MAX_H);
    }
    // JPEG has no transparency: draw on white, as the viewer does
    let rgba = img.into_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in rgb.pixels_mut().zip(rgba.pixels()) {
        let a = p[3] as u32;
        *o = Rgb([0, 1, 2].map(|c| ((p[c] as u32 * a + 255 * (255 - a)) / 255) as u8));
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 72).encode_image(&rgb).ok()?;
    (out.len() < bytes.len()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, RgbaImage};

    fn png(w: u32, h: u32, f: impl Fn(u32, u32) -> Rgba<u8>) -> Vec<u8> {
        let mut b = Vec::new();
        RgbaImage::from_fn(w, h, f).write_to(&mut Cursor::new(&mut b), ImageFormat::Png).unwrap();
        b
    }

    #[test]
    fn a_large_picture_shrinks_and_transparency_turns_white() {
        // noise on the left (does not compress), transparent black on the right
        let src = png(1600, 1200, |x, y| {
            if x < 800 {
                let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).to_le_bytes();
                Rgba([n[0], n[1], n[2], 255])
            } else {
                Rgba([0, 0, 0, 0])
            }
        });
        let t = jpeg(&src).expect("a preview");
        assert!(t.len() * 10 < src.len(), "{} of {}", t.len(), src.len());
        let img = image::load_from_memory(&t).unwrap().into_rgb8();
        assert_eq!((img.width(), img.height()), (427, 320), "aspect kept inside 640×320");
        assert!(img.get_pixel(400, 160).0.iter().all(|c| *c > 240));
    }

    #[test]
    fn what_cannot_be_improved_is_left_alone() {
        assert!(jpeg(&png(20, 20, |_, _| Rgba([1, 2, 3, 255]))).is_none(), "small already");
        assert!(jpeg(&vec![7u8; 100_000]).is_none(), "not a picture");
    }
}
