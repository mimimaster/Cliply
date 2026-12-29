pub mod cache;

pub use cache::{BitmapCacheKey, BoundedBitmapCache};

use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};

use cpui::Bitmap;
use png::{BitDepth, ColorType, Decoder, Encoder, Limits, Transformations};

use crate::contracts::{PixelBytes, PREVIEW_MAX_PX};

pub const MAX_BOUNDED_DECODE_DIMENSION: u32 = 4096;
const MAX_BOUNDED_DECODE_BYTES: usize = 68 * 1024 * 1024;

static GLOBAL_DECODE_COUNTER: MediaDecodeCounter = MediaDecodeCounter {
    thumb_decodes: AtomicUsize::new(0),
    full_image_decodes: AtomicUsize::new(0),
};

pub fn global_decode_counter() -> &'static MediaDecodeCounter {
    &GLOBAL_DECODE_COUNTER
}

#[derive(Debug, Default)]
pub struct MediaDecodeCounter {
    thumb_decodes: AtomicUsize,
    full_image_decodes: AtomicUsize,
}

impl MediaDecodeCounter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_thumb(&self) {
        self.thumb_decodes.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_full(&self) {
        self.full_image_decodes.fetch_add(1, Ordering::Relaxed);
    }

    pub fn thumb_decodes(&self) -> usize {
        self.thumb_decodes.load(Ordering::Relaxed)
    }

    pub fn full_image_decodes(&self) -> usize {
        self.full_image_decodes.load(Ordering::Relaxed)
    }

    pub fn reset(&self) {
        self.thumb_decodes.store(0, Ordering::Relaxed);
        self.full_image_decodes.store(0, Ordering::Relaxed);
    }
}

/// Decodes a PNG into raw 8-bit RGBA pixels `(width, height, rgba)`, rejecting headers larger
/// than `4096×4096` before allocating full pixel buffers.
pub fn decode_png_to_rgba_bounded(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.is_empty() {
        return Err("PNG 数据为空".to_string());
    }
    let mut decoder = Decoder::new_with_limits(
        Cursor::new(bytes),
        Limits {
            bytes: MAX_BOUNDED_DECODE_BYTES,
        },
    );
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|err| format!("读取 PNG 头信息失败: {err}"))?;

    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width == 0 || height == 0 {
        return Err("PNG 尺寸不能为 0".to_string());
    }
    if width > MAX_BOUNDED_DECODE_DIMENSION || height > MAX_BOUNDED_DECODE_DIMENSION {
        return Err(format!(
            "PNG 尺寸超出有界解码上限: {width}×{height} (上限 {MAX_BOUNDED_DECODE_DIMENSION}×{MAX_BOUNDED_DECODE_DIMENSION})"
        ));
    }

    let expected_rgba_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("PNG 像素缓冲尺寸溢出: {width}×{height}"))?;

    let buf_len = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG 解码缓冲区大小溢出".to_string())?;
    if buf_len > MAX_BOUNDED_DECODE_BYTES {
        return Err(format!("PNG 解码缓冲区超出限制: {buf_len} bytes"));
    }

    let mut raw = vec![0u8; buf_len];
    let out_info = reader
        .next_frame(&mut raw)
        .map_err(|err| format!("解码 PNG 像素失败: {err}"))?;
    let frame_len = out_info.buffer_size().min(raw.len());

    let rgba = match out_info.color_type {
        ColorType::Rgba => {
            if frame_len == expected_rgba_len {
                raw.truncate(expected_rgba_len);
                raw
            } else {
                let frame = raw
                    .get(..frame_len)
                    .ok_or_else(|| "PNG 输出切片越界".to_string())?;
                compact_rows_rgba(frame, out_info.line_size, width, height)?
            }
        }
        ColorType::Rgb => {
            let frame = raw
                .get(..frame_len)
                .ok_or_else(|| "PNG 输出切片越界".to_string())?;
            expand_rgb_to_rgba(frame, out_info.line_size, width, height)?
        }
        ColorType::Grayscale => {
            let frame = raw
                .get(..frame_len)
                .ok_or_else(|| "PNG 输出切片越界".to_string())?;
            expand_gray_to_rgba(frame, out_info.line_size, width, height)?
        }
        ColorType::GrayscaleAlpha => {
            let frame = raw
                .get(..frame_len)
                .ok_or_else(|| "PNG 输出切片越界".to_string())?;
            expand_gray_alpha_to_rgba(frame, out_info.line_size, width, height)?
        }
        other => return Err(format!("不支持的 PNG 颜色类型: {other:?}")),
    };

    if width.max(height) <= PREVIEW_MAX_PX {
        global_decode_counter().record_thumb();
    } else {
        global_decode_counter().record_full();
    }

    Ok((width, height, rgba))
}

/// Decodes a PNG into an 8-bit RGBA `cpui::Bitmap`, rejecting headers larger than
/// `4096×4096` before allocating full pixel buffers.
pub fn decode_png_to_bitmap_bounded(bytes: &[u8]) -> Result<Bitmap, String> {
    let (width, height, rgba) = decode_png_to_rgba_bounded(bytes)?;
    Bitmap::from_rgba(width, height, rgba)
        .ok_or_else(|| "解码后 RGBA 数据长度与尺寸不匹配".to_string())
}

/// Pure-Rust box-averaging downsampler (alpha-weighted) returning `PixelBytes`.
pub fn downsample_rgba_nearest_or_box(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    max_px: u32,
) -> Result<(u32, u32, PixelBytes), String> {
    if src_w == 0 || src_h == 0 || max_px == 0 {
        return Err("缩放尺寸参数必须大于 0".to_string());
    }
    let expected = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "源图片尺寸溢出".to_string())?;
    if src.len() != expected {
        return Err(format!(
            "源 RGBA 长度不匹配: 实际 {}，预期 {expected}",
            src.len()
        ));
    }

    if src_w <= max_px && src_h <= max_px {
        return Ok((src_w, src_h, PixelBytes::from_vec_smart(src.to_vec())));
    }

    let (dst_w, dst_h) = fit_dimensions(src_w, src_h, max_px);
    let dst_len = (dst_w as usize)
        .checked_mul(dst_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "目标缩略图尺寸溢出".to_string())?;

    let mut dst = vec![0u8; dst_len];
    let scale_x = src_w as f64 / dst_w as f64;
    let scale_y = src_h as f64 / dst_h as f64;

    for dy in 0..dst_h {
        let sy0 = dy as f64 * scale_y;
        let sy1 = ((dy + 1) as f64 * scale_y).min(src_h as f64);
        let y_start = sy0.floor() as u32;
        let y_end = sy1.ceil().min(src_h as f64) as u32;

        for dx in 0..dst_w {
            let sx0 = dx as f64 * scale_x;
            let sx1 = ((dx + 1) as f64 * scale_x).min(src_w as f64);
            let x_start = sx0.floor() as u32;
            let x_end = sx1.ceil().min(src_w as f64) as u32;

            let mut sum_w = 0.0f64;
            let mut sum_a = 0.0f64;
            let mut sum_r = 0.0f64;
            let mut sum_g = 0.0f64;
            let mut sum_b = 0.0f64;

            for sy in y_start..y_end {
                let wy = (sy1.min((sy + 1) as f64) - sy0.max(sy as f64)).max(0.0);
                if wy <= 0.0 {
                    continue;
                }
                let row_base = (sy as usize).saturating_mul(src_w as usize);
                for sx in x_start..x_end {
                    let wx = (sx1.min((sx + 1) as f64) - sx0.max(sx as f64)).max(0.0);
                    let w = wx * wy;
                    if w <= 0.0 {
                        continue;
                    }
                    let offset = row_base.saturating_add(sx as usize).saturating_mul(4);
                    let Some(px) = src.get(offset..offset + 4) else {
                        continue;
                    };
                    let (Some(&r), Some(&g), Some(&b), Some(&a)) =
                        (px.first(), px.get(1), px.get(2), px.get(3))
                    else {
                        continue;
                    };
                    let af = f64::from(a) / 255.0;
                    sum_w += w;
                    sum_a += af * w;
                    sum_r += f64::from(r) * af * w;
                    sum_g += f64::from(g) * af * w;
                    sum_b += f64::from(b) * af * w;
                }
            }

            let out_offset = (dy as usize)
                .saturating_mul(dst_w as usize)
                .saturating_add(dx as usize)
                .saturating_mul(4);
            if let Some(out_px) = dst.get_mut(out_offset..out_offset + 4) {
                let (r, g, b, a) = if sum_w > 0.0 && sum_a > 0.0 {
                    (
                        (sum_r / sum_a).round().clamp(0.0, 255.0) as u8,
                        (sum_g / sum_a).round().clamp(0.0, 255.0) as u8,
                        (sum_b / sum_a).round().clamp(0.0, 255.0) as u8,
                        ((sum_a / sum_w) * 255.0).round().clamp(0.0, 255.0) as u8,
                    )
                } else {
                    (0, 0, 0, 0)
                };
                out_px.copy_from_slice(&[r, g, b, a]);
            }
        }
    }

    Ok((dst_w, dst_h, PixelBytes::from_vec_smart(dst)))
}

pub fn encode_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 {
        return Err("PNG 编码尺寸必须大于 0".to_string());
    }
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "PNG 编码缓冲尺寸溢出".to_string())?;
    if rgba.len() != expected {
        return Err(format!(
            "RGBA 字节长度不匹配: 实际 {}，预期 {expected}",
            rgba.len()
        ));
    }

    let mut out = Vec::new();
    {
        let mut encoder = Encoder::new(&mut out, w, h);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|err| format!("写入 PNG 头失败: {err}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|err| format!("写入 PNG 像素失败: {err}"))?;
        writer
            .finish()
            .map_err(|err| format!("结束 PNG 编码失败: {err}"))?;
    }
    Ok(out)
}

pub fn make_thumb_png_from_rgba(
    w: u32,
    h: u32,
    rgba: &[u8],
    max_px: u32,
) -> Result<Vec<u8>, String> {
    let (tw, th, scaled) = downsample_rgba_nearest_or_box(rgba, w, h, max_px)?;
    encode_rgba_png(tw, th, scaled.as_slice())
}

fn fit_dimensions(src_w: u32, src_h: u32, max_px: u32) -> (u32, u32) {
    if src_w >= src_h {
        let h = ((src_h as f64) * (max_px as f64) / (src_w as f64))
            .round()
            .max(1.0)
            .min(max_px as f64) as u32;
        (max_px, h)
    } else {
        let w = ((src_w as f64) * (max_px as f64) / (src_h as f64))
            .round()
            .max(1.0)
            .min(max_px as f64) as u32;
        (w, max_px)
    }
}

fn compact_rows_rgba(
    frame: &[u8],
    line_size: usize,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "PNG 行宽溢出".to_string())?;
    let mut out = Vec::with_capacity(row_bytes.saturating_mul(height as usize));
    for y in 0..height as usize {
        let start = y.saturating_mul(line_size);
        let row = frame
            .get(start..start.saturating_add(row_bytes))
            .ok_or_else(|| "RGBA 行数据越界".to_string())?;
        out.extend_from_slice(row);
    }
    Ok(out)
}

fn expand_rgb_to_rgba(
    frame: &[u8],
    line_size: usize,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let row_bytes = (width as usize)
        .checked_mul(3)
        .ok_or_else(|| "RGB 行宽溢出".to_string())?;
    let mut out = Vec::with_capacity(
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4),
    );
    for y in 0..height as usize {
        let start = y.saturating_mul(line_size);
        let row = frame
            .get(start..start.saturating_add(row_bytes))
            .ok_or_else(|| "RGB 行数据越界".to_string())?;
        for chunk in row.chunks_exact(3) {
            let (Some(&r), Some(&g), Some(&b)) = (chunk.first(), chunk.get(1), chunk.get(2)) else {
                return Err("RGB 像素切片长度异常".to_string());
            };
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Ok(out)
}

fn expand_gray_to_rgba(
    frame: &[u8],
    line_size: usize,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let row_bytes = width as usize;
    let mut out = Vec::with_capacity(row_bytes.saturating_mul(height as usize).saturating_mul(4));
    for y in 0..height as usize {
        let start = y.saturating_mul(line_size);
        let row = frame
            .get(start..start.saturating_add(row_bytes))
            .ok_or_else(|| "灰度行数据越界".to_string())?;
        for &g in row {
            out.extend_from_slice(&[g, g, g, 255]);
        }
    }
    Ok(out)
}

fn expand_gray_alpha_to_rgba(
    frame: &[u8],
    line_size: usize,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, String> {
    let row_bytes = (width as usize)
        .checked_mul(2)
        .ok_or_else(|| "灰度透明行宽溢出".to_string())?;
    let mut out = Vec::with_capacity(
        (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4),
    );
    for y in 0..height as usize {
        let start = y.saturating_mul(line_size);
        let row = frame
            .get(start..start.saturating_add(row_bytes))
            .ok_or_else(|| "灰度透明行数据越界".to_string())?;
        for chunk in row.chunks_exact(2) {
            let (Some(&g), Some(&a)) = (chunk.first(), chunk.get(1)) else {
                return Err("灰度透明像素切片长度异常".to_string());
            };
            out.extend_from_slice(&[g, g, g, a]);
        }
    }
    Ok(out)
}
