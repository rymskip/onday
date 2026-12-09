//! Cutting a box out of a viewport screenshot.

use std::io::Cursor;

use anyhow::{Context, Result, ensure};
use png::{Decoder, Encoder, Transformations};
use serde::Deserialize;

/// A box's edges in device pixels of the viewport, as the page measured them.
/// They may run past the viewport on any side.
#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct PixelEdges {
    pub(crate) left: i64,
    pub(crate) top: i64,
    pub(crate) right: i64,
    pub(crate) bottom: i64,
}

/// The part of the PNG `shot` that `edges` covers, clipped to the shot.
pub(crate) fn crop(shot: &[u8], edges: PixelEdges) -> Result<Vec<u8>> {
    let mut decoder = Decoder::new(Cursor::new(shot));
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().context("read the screenshot")?;
    let mut pixels = vec![0; reader.output_buffer_size().context("size the screenshot")?];
    let info = reader
        .next_frame(&mut pixels)
        .context("decode the screenshot")?;
    let within = |edge: i64, limit: u32| {
        usize::try_from(edge.clamp(0, i64::from(limit))).context("a pixel edge past usize")
    };
    let (left, right) = (
        within(edges.left, info.width)?,
        within(edges.right, info.width)?,
    );
    let (top, bottom) = (
        within(edges.top, info.height)?,
        within(edges.bottom, info.height)?,
    );
    ensure!(
        left < right && top < bottom,
        "the box {edges:?} lies outside the {}x{} screenshot",
        info.width,
        info.height
    );
    let samples = info.color_type.samples();
    let (width, height) = (right.saturating_sub(left), bottom.saturating_sub(top));
    let row_bytes = width.checked_mul(samples).context("a cropped row's size")?;
    let mut cropped = Vec::with_capacity(row_bytes.saturating_mul(height));
    for row in top..bottom {
        let start = row
            .checked_mul(info.line_size)
            .and_then(|offset| offset.checked_add(left.checked_mul(samples)?))
            .context("a cropped row's offset")?;
        let end = start
            .checked_add(row_bytes)
            .context("a cropped row's end")?;
        cropped.extend_from_slice(
            pixels
                .get(start..end)
                .context("a cropped row lies past the screenshot")?,
        );
    }
    let mut encoded = Vec::new();
    let mut encoder = Encoder::new(
        &mut encoded,
        u32::try_from(width).context("the cropped width")?,
        u32::try_from(height).context("the cropped height")?,
    );
    encoder.set_color(info.color_type);
    encoder.set_depth(info.bit_depth);
    let mut writer = encoder.write_header().context("start the cropped PNG")?;
    writer
        .write_image_data(&cropped)
        .context("write the cropped PNG")?;
    writer.finish().context("finish the cropped PNG")?;
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result, ensure};
    use png::{BitDepth, ColorType, Decoder, Encoder};
    use std::io::Cursor;

    use super::{PixelEdges, crop};

    /// A 4x3 RGB image whose pixel at (column, row) is [column, row, 7].
    fn grid() -> Result<Vec<u8>> {
        let mut pixels = Vec::new();
        for row in 0..3u8 {
            for column in 0..4u8 {
                pixels.extend_from_slice(&[column, row, 7]);
            }
        }
        let mut encoded = Vec::new();
        let mut encoder = Encoder::new(&mut encoded, 4, 3);
        encoder.set_color(ColorType::Rgb);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&pixels)?;
        writer.finish()?;
        Ok(encoded)
    }

    fn decode(png: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
        let mut reader = Decoder::new(Cursor::new(png)).read_info()?;
        let mut pixels = vec![0; reader.output_buffer_size().context("size")?];
        let info = reader.next_frame(&mut pixels)?;
        pixels.truncate(info.buffer_size());
        Ok((info.width, info.height, pixels))
    }

    #[test]
    fn cuts_the_box_out() -> Result<()> {
        let edges = PixelEdges {
            left: 1,
            top: 1,
            right: 3,
            bottom: 3,
        };
        let (width, height, pixels) = decode(&crop(&grid()?, edges)?)?;
        ensure!((width, height) == (2, 2), "cropped to {width}x{height}");
        ensure!(
            pixels == [1, 1, 7, 2, 1, 7, 1, 2, 7, 2, 2, 7],
            "cropped pixels {pixels:?}"
        );
        Ok(())
    }

    #[test]
    fn clips_a_box_that_runs_past_the_shot() -> Result<()> {
        let edges = PixelEdges {
            left: -5,
            top: 2,
            right: 1,
            bottom: 40,
        };
        let (width, height, pixels) = decode(&crop(&grid()?, edges)?)?;
        ensure!((width, height) == (1, 1), "cropped to {width}x{height}");
        ensure!(pixels == [0, 2, 7], "cropped pixels {pixels:?}");
        Ok(())
    }

    #[test]
    fn refuses_a_box_outside_the_shot() -> Result<()> {
        let edges = PixelEdges {
            left: 4,
            top: 0,
            right: 9,
            bottom: 3,
        };
        let refused = crop(&grid()?, edges)
            .err()
            .context("cropped an empty box")?;
        ensure!(
            refused.to_string().contains("lies outside"),
            "unexpected refusal: {refused:#}"
        );
        Ok(())
    }
}
