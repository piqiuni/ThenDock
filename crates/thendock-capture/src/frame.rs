use image::codecs::jpeg::JpegEncoder;
use image::ExtendedColorType;
use sha2::{Digest, Sha256};
use thendock_core::{CoreError, CoreResult};

use crate::policy::{CaptureImageFormat, CompressionPolicy};
use crate::traits::MaskRegion;

const PRIVACY_MASK_PIXEL: [u8; 4] = [0, 0, 0, 255];

/// Uncompressed RGBA pixels returned by a screen source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RawFrame {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> CoreResult<Self> {
        let frame = Self {
            width,
            height,
            rgba,
        };
        frame.validate()?;
        Ok(frame)
    }

    pub fn solid(width: u32, height: u32, rgba: [u8; 4]) -> CoreResult<Self> {
        let len = rgba_len(width, height)?;
        let mut pixels = vec![0_u8; len];
        for pixel in pixels.chunks_exact_mut(4) {
            pixel.copy_from_slice(&rgba);
        }
        Self::new(width, height, pixels)
    }

    pub fn validate(&self) -> CoreResult<()> {
        let expected = rgba_len(self.width, self.height)?;
        if self.rgba.len() != expected {
            return Err(CoreError::InvalidInput(format!(
                "RGBA buffer length {} does not match {}x{} ({expected})",
                self.rgba.len(),
                self.width,
                self.height
            )));
        }
        Ok(())
    }

    pub fn content_hash(&self) -> String {
        content_hash_rgba(self.width, self.height, &self.rgba)
    }

    pub fn perceptual_hash(&self) -> u64 {
        perceptual_dhash_rgba(self.width, self.height, &self.rgba)
    }

    pub fn mean_luma(&self) -> u8 {
        mean_luma_rgba(self.width, self.height, &self.rgba)
    }

    /// Clears all mask regions in place. Every region is validated before any
    /// pixel is changed, so a rejected decision never yields a partial mask.
    pub fn apply_mask(&mut self, regions: &[MaskRegion]) -> CoreResult<()> {
        self.validate()?;
        if regions.is_empty() {
            return Err(CoreError::InvalidInput(
                "privacy mask requires at least one region".into(),
            ));
        }
        for region in regions {
            region.validate_within(self.width, self.height)?;
        }
        for region in regions {
            let x = region.x as usize * 4;
            let row_bytes = region.width as usize * 4;
            for y in region.y..region.y + region.height {
                let start = (y as usize * self.width as usize) * 4 + x;
                for pixel in self.rgba[start..start + row_bytes].chunks_exact_mut(4) {
                    pixel.copy_from_slice(&PRIVACY_MASK_PIXEL);
                }
            }
        }
        Ok(())
    }
}

fn rgba_len(width: u32, height: u32) -> CoreResult<usize> {
    if width == 0 || height == 0 {
        return Err(CoreError::InvalidInput(
            "frame dimensions must be greater than zero".into(),
        ));
    }
    let pixels = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .ok_or_else(|| CoreError::InvalidInput("frame dimensions overflow".into()))?;
    pixels
        .checked_mul(4)
        .ok_or_else(|| CoreError::InvalidInput("RGBA buffer size overflow".into()))
}

/// Deterministic SHA-256 over the RGBA pixels and dimensions.
pub fn content_hash_rgba(width: u32, height: u32, rgba: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"then-dock-rgba-v1\0");
    hasher.update(width.to_le_bytes());
    hasher.update(height.to_le_bytes());
    hasher.update(rgba);
    hex_lower(&hasher.finalize())
}

/// 64-bit dHash over a 9x8 luminance grid sampled from the source frame.
pub fn perceptual_dhash_rgba(width: u32, height: u32, rgba: &[u8]) -> u64 {
    if width == 0 || height == 0 || rgba.len() < rgba_len(width, height).unwrap_or(usize::MAX) {
        return 0;
    }
    let mut grid = [0_u32; 72];
    for gy in 0..8_u64 {
        let y0 = gy * height as u64 / 8;
        let y1 = ((gy + 1) * height as u64 / 8)
            .max(y0 + 1)
            .min(height as u64);
        for gx in 0..9_u64 {
            let x0 = gx * width as u64 / 9;
            let x1 = ((gx + 1) * width as u64 / 9).max(x0 + 1).min(width as u64);
            let mut sum = 0_u64;
            let mut count = 0_u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let offset = ((y as usize * width as usize) + x as usize) * 4;
                    let r = rgba[offset] as u64;
                    let g = rgba[offset + 1] as u64;
                    let b = rgba[offset + 2] as u64;
                    sum += (299 * r + 587 * g + 114 * b) / 1000;
                    count += 1;
                }
            }
            grid[(gy * 9 + gx) as usize] = (sum / count) as u32;
        }
    }

    let mut hash = 0_u64;
    for y in 0..8_usize {
        for x in 0..8_usize {
            let left = grid[y * 9 + x];
            let right = grid[y * 9 + x + 1];
            hash = (hash << 1) | u64::from(right > left);
        }
    }
    hash
}

/// Hamming distance between two 64-bit perceptual dHashes.
pub fn perceptual_hash_distance(left: u64, right: u64) -> u32 {
    (left ^ right).count_ones()
}

/// Sampled average luminance over a 9x8 grid to guard against solid-color collisions.
pub fn mean_luma_rgba(width: u32, height: u32, rgba: &[u8]) -> u8 {
    if width == 0 || height == 0 || rgba.len() < rgba_len(width, height).unwrap_or(usize::MAX) {
        return 0;
    }
    let mut grid_sum = 0_u64;
    for gy in 0..8_u64 {
        let y0 = gy * height as u64 / 8;
        let y1 = ((gy + 1) * height as u64 / 8)
            .max(y0 + 1)
            .min(height as u64);
        for gx in 0..9_u64 {
            let x0 = gx * width as u64 / 9;
            let x1 = ((gx + 1) * width as u64 / 9).max(x0 + 1).min(width as u64);
            let mut sum = 0_u64;
            let mut count = 0_u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let offset = ((y as usize * width as usize) + x as usize) * 4;
                    let r = rgba[offset] as u64;
                    let g = rgba[offset + 1] as u64;
                    let b = rgba[offset + 2] as u64;
                    sum += (299 * r + 587 * g + 114 * b) / 1000;
                    count += 1;
                }
            }
            grid_sum += sum / count;
        }
    }
    (grid_sum / 72) as u8
}

/// Encoded image payload produced according to a `CompressionPolicy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedImage {
    pub bytes: Vec<u8>,
    pub mime_type: &'static str,
    pub quality_used: Option<u8>,
}

/// Encodes RGBA pixels as an RGB baseline JPEG (alpha pre-blended onto black).
pub fn encode_jpeg_rgba(width: u32, height: u32, rgba: &[u8], quality: u8) -> CoreResult<Vec<u8>> {
    let expected = rgba_len(width, height)?;
    if rgba.len() != expected {
        return Err(CoreError::InvalidInput(format!(
            "RGBA buffer length {} does not match {width}x{height}",
            rgba.len()
        )));
    }
    if !(1..=100).contains(&quality) {
        return Err(CoreError::InvalidInput(
            "JPEG quality must be between 1 and 100".into(),
        ));
    }
    let mut rgb = Vec::with_capacity((rgba.len() / 4) * 3);
    for pixel in rgba.chunks_exact(4) {
        let alpha = u16::from(pixel[3]);
        if alpha == 255 {
            rgb.push(pixel[0]);
            rgb.push(pixel[1]);
            rgb.push(pixel[2]);
        } else {
            rgb.push(((u16::from(pixel[0]) * alpha + 127) / 255) as u8);
            rgb.push(((u16::from(pixel[1]) * alpha + 127) / 255) as u8);
            rgb.push(((u16::from(pixel[2]) * alpha + 127) / 255) as u8);
        }
    }
    let mut output = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut output, quality);
    encoder
        .encode(&rgb, width, height, ExtendedColorType::Rgb8)
        .map_err(|error| CoreError::Serialization(format!("JPEG encode: {error}")))?;
    Ok(output)
}

/// Encodes a main frame or thumbnail using the configured compression policy.
pub fn encode_frame_for_policy(
    frame: &RawFrame,
    config: &CompressionPolicy,
    is_thumbnail: bool,
) -> CoreResult<EncodedImage> {
    frame.validate()?;
    config.validate()?;
    if !config.enabled || config.format == CaptureImageFormat::Png {
        let bytes = encode_png_rgba(frame.width, frame.height, &frame.rgba)?;
        return Ok(EncodedImage {
            bytes,
            mime_type: "image/png",
            quality_used: None,
        });
    }

    let initial_quality = if is_thumbnail {
        config.thumbnail_jpeg_quality
    } else {
        config.jpeg_quality
    };
    let max_bytes = if is_thumbnail {
        config.max_thumbnail_bytes
    } else {
        config.max_frame_bytes
    };
    let mut quality = initial_quality;
    let mut encoded = encode_jpeg_rgba(frame.width, frame.height, &frame.rgba, quality)?;
    if let Some(limit) = max_bytes {
        for _ in 0..3 {
            if encoded.len() <= limit || quality <= config.min_jpeg_quality {
                break;
            }
            quality = quality.saturating_sub(10).max(config.min_jpeg_quality);
            encoded = encode_jpeg_rgba(frame.width, frame.height, &frame.rgba, quality)?;
        }
    }
    Ok(EncodedImage {
        bytes: encoded,
        mime_type: "image/jpeg",
        quality_used: Some(quality),
    })
}

/// Encodes RGBA pixels as an opaque 8-bit PNG.
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> CoreResult<Vec<u8>> {
    let expected = rgba_len(width, height)?;
    if rgba.len() != expected {
        return Err(CoreError::InvalidInput(format!(
            "RGBA buffer length {} does not match {width}x{height}",
            rgba.len()
        )));
    }
    let mut output = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut output, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| CoreError::Serialization(format!("PNG header: {error}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|error| CoreError::Serialization(format!("PNG encode: {error}")))?;
    }
    Ok(output)
}

/// Produces a separate thumbnail frame whose longest edge is at most `max_edge`.
pub fn make_thumbnail(frame: &RawFrame, max_edge: u32) -> CoreResult<RawFrame> {
    frame.validate()?;
    if max_edge == 0 {
        return Err(CoreError::InvalidInput(
            "thumbnail max_edge must be greater than zero".into(),
        ));
    }
    if frame.width <= max_edge && frame.height <= max_edge {
        return Ok(frame.clone());
    }

    let (target_width, target_height) = if frame.width >= frame.height {
        let width = max_edge;
        let height = ((frame.height as u64 * max_edge as u64 + frame.width as u64 / 2)
            / frame.width as u64)
            .max(1) as u32;
        (width, height)
    } else {
        let height = max_edge;
        let width = ((frame.width as u64 * max_edge as u64 + frame.height as u64 / 2)
            / frame.height as u64)
            .max(1) as u32;
        (width, height)
    };

    let mut output = vec![0_u8; rgba_len(target_width, target_height)?];
    for ty in 0..target_height {
        let y0 = ty as u64 * frame.height as u64 / target_height as u64;
        let y1 = ((ty as u64 + 1) * frame.height as u64 / target_height as u64)
            .max(y0 + 1)
            .min(frame.height as u64);
        for tx in 0..target_width {
            let x0 = tx as u64 * frame.width as u64 / target_width as u64;
            let x1 = ((tx as u64 + 1) * frame.width as u64 / target_width as u64)
                .max(x0 + 1)
                .min(frame.width as u64);
            let mut totals = [0_u64; 4];
            let mut count = 0_u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let src = ((y as usize * frame.width as usize) + x as usize) * 4;
                    for channel in 0..4 {
                        totals[channel] += frame.rgba[src + channel] as u64;
                    }
                    count += 1;
                }
            }
            let dst = ((ty as usize * target_width as usize) + tx as usize) * 4;
            for channel in 0..4 {
                output[dst + channel] = ((totals[channel] + count / 2) / count) as u8;
            }
        }
    }
    RawFrame::new(target_width, target_height, output)
}

/// Blob key used for the thumbnail derived from a pixel blob.
pub fn thumbnail_blob_id(blob_id: &str) -> String {
    format!("{blob_id}-thumb")
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_frame_validation_and_hashes_are_stable() {
        let frame = RawFrame::solid(16, 16, [10, 20, 30, 255]).unwrap();
        assert_eq!(frame.content_hash().len(), 64);
        assert_eq!(frame.content_hash(), frame.clone().content_hash());
        assert_eq!(perceptual_dhash_rgba(16, 16, &frame.rgba), 0);
        assert!(RawFrame::new(2, 2, vec![0; 3]).is_err());
        assert!(RawFrame::solid(0, 1, [0; 4]).is_err());
    }

    #[test]
    fn png_encoding_and_thumbnail_preserve_pixels() {
        let mut pixels = vec![0_u8; 64 * 64 * 4];
        for (index, pixel) in pixels.chunks_exact_mut(4).enumerate() {
            let x = (index % 64) as u8;
            let y = (index / 64) as u8;
            pixel.copy_from_slice(&[x * 4, y * 4, (x ^ y) * 3, 255]);
        }
        let frame = RawFrame::new(64, 64, pixels).unwrap();
        let png = encode_png_rgba(frame.width, frame.height, &frame.rgba).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");

        let thumb = make_thumbnail(&frame, 16).unwrap();
        assert_eq!((thumb.width, thumb.height), (16, 16));
        assert_eq!(thumb.rgba.len(), 16 * 16 * 4);
    }

    #[test]
    fn mask_validation_is_atomic_and_clears_only_requested_pixels() {
        let sentinel = [222, 173, 190, 239];
        let mut frame = RawFrame::solid(8, 8, sentinel).unwrap();
        let original = frame.rgba.clone();
        let invalid = [MaskRegion::new(1, 1, 4, 4), MaskRegion::new(7, 7, 2, 2)];
        assert!(frame.apply_mask(&invalid).is_err());
        assert_eq!(frame.rgba, original);
        assert!(frame.apply_mask(&[]).is_err());
        assert_eq!(frame.rgba, original);

        let valid = [MaskRegion::new(1, 1, 4, 4), MaskRegion::new(6, 6, 2, 2)];
        frame.apply_mask(&valid).unwrap();
        for y in 0..8 {
            for x in 0..8 {
                let offset = (y * 8 + x) * 4;
                let pixel = &frame.rgba[offset..offset + 4];
                let masked = ((1..5).contains(&x) && (1..5).contains(&y)) || (x >= 6 && y >= 6);
                let expected = if masked { [0, 0, 0, 255] } else { sentinel };
                assert_eq!(pixel, expected, "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn adaptive_jpeg_saves_bytes_and_stays_under_monthly_budget() {
        // Synthetic 1920x1080 desktop-like frame with smooth wallpaper gradients,
        // varied multi-tone media region, and dark header/sidebar chrome.
        let width = 1920_u32;
        let height = 1080_u32;
        let mut rgba = vec![0_u8; (width * height * 4) as usize];
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        for y in 0..height {
            for x in 0..width {
                let offset = ((y * width + x) * 4) as usize;
                let pixel = if y < 48 {
                    [28, 36, 52, 255]
                } else if x < 260 {
                    [36, 42, 56, 255]
                } else {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    let grain = ((seed >> 58) as i16) - 32;
                    let r = (40 + (x * 190 / width) as i16 + grain).clamp(0, 255) as u8;
                    let g = (60 + (y * 160 / height) as i16 + grain).clamp(0, 255) as u8;
                    let b = (110 + (((x ^ y) % 120) as i16) + grain).clamp(0, 255) as u8;
                    [r, g, b, 255]
                };
                rgba[offset..offset + 4].copy_from_slice(&pixel);
            }
        }
        let frame = RawFrame::new(width, height, rgba).unwrap();
        let png = encode_frame_for_policy(&frame, &CompressionPolicy::lossless(), false).unwrap();
        let policy = CompressionPolicy::adaptive();
        let jpeg = encode_frame_for_policy(&frame, &policy, false).unwrap();
        let thumb = make_thumbnail(&frame, 320).unwrap();
        let thumb_jpeg = encode_frame_for_policy(&thumb, &policy, true).unwrap();

        assert_eq!(png.mime_type, "image/png");
        assert_eq!(jpeg.mime_type, "image/jpeg");
        assert_eq!(&jpeg.bytes[..2], b"\xff\xd8");
        assert!(jpeg.quality_used.is_some());
        assert!(
            jpeg.bytes.len() < png.bytes.len(),
            "expected JPEG ({}) < PNG ({})",
            jpeg.bytes.len(),
            png.bytes.len()
        );
        // 8h/day x 22 workdays/month at 1 capture per 60s = 10,560 frames.
        let projected_monthly = (jpeg.bytes.len() + thumb_jpeg.bytes.len()) as u64 * 8 * 60 * 22;
        assert!(
            projected_monthly <= 5_000_000_000,
            "projected monthly storage {projected_monthly} exceeds 5 GB"
        );
    }

    #[test]
    fn adaptive_jpeg_steps_down_quality_when_byte_cap_is_tight() {
        let width = 256_u32;
        let height = 256_u32;
        let mut rgba = vec![0_u8; (width * height * 4) as usize];
        let mut seed = 0x1234_5678_9abc_def0_u64;
        for pixel in rgba.chunks_exact_mut(4) {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let r = (seed >> 32) as u8;
            let g = (seed >> 40) as u8;
            let b = (seed >> 48) as u8;
            pixel.copy_from_slice(&[r, g, b, 255]);
        }
        let frame = RawFrame::new(width, height, rgba).unwrap();
        let mut policy = CompressionPolicy::adaptive();
        policy.jpeg_quality = 90;
        policy.min_jpeg_quality = 55;
        policy.max_frame_bytes = Some(4_000);
        let encoded = encode_frame_for_policy(&frame, &policy, false).unwrap();
        assert_eq!(encoded.mime_type, "image/jpeg");
        assert!(encoded.quality_used.unwrap() < 90);
    }

    #[test]
    fn perceptual_distance_and_mean_luma_behave_as_expected() {
        assert_eq!(perceptual_hash_distance(0b1010, 0b1010), 0);
        assert_eq!(perceptual_hash_distance(0b1010, 0b1111), 2);
        let dark = RawFrame::solid(16, 16, [10, 10, 10, 255]).unwrap();
        let bright = RawFrame::solid(16, 16, [240, 240, 240, 255]).unwrap();
        assert_eq!(dark.perceptual_hash(), 0);
        assert_eq!(bright.perceptual_hash(), 0);
        assert!(dark.mean_luma() < 20);
        assert!(bright.mean_luma() > 230);
    }
}
