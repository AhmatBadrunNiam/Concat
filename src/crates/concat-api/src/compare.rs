// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! An edit held against the video it is meant to look like: the two
//! pictures at the same instants, one above the other with their
//! difference under them, and how alike each pair is as numbers.

use concat_core::frame::Frame;
use concat_host::media;

use crate::analyze::instant;
use crate::message::{Comparison, Moment};
use crate::{Api, ApiError, encode_picture};

/// The most instants one comparison takes.
const MOMENTS_MOST: usize = 12;
/// How tall each picture is when not asked, and its bounds.
const HEIGHT: u32 = 240;
const HEIGHT_LEAST: u32 = 90;
const HEIGHT_MOST: u32 = 720;
/// The side of the squares [`similarity`] looks at.
const BLOCK: usize = 8;

impl Api {
    /// [`crate::Request::PreviewCompare`].
    pub(crate) fn compare(
        &mut self,
        path: &str,
        file: &str,
        times: &[f64],
        offset: f64,
        height: Option<u32>,
    ) -> Result<Comparison, ApiError> {
        if times.is_empty() || times.len() > MOMENTS_MOST {
            return Err(ApiError::invalid(format!(
                "`times` is 1 to {MOMENTS_MOST} instants"
            )));
        }
        let settings = self.session(path)?.frame();
        let height = height.unwrap_or(HEIGHT).clamp(HEIGHT_LEAST, HEIGHT_MOST) & !1;
        let shape = f64::from(settings.width.get()) / f64::from(settings.height.get());
        let width = ((f64::from(height) * shape).round() as u32).max(2) & !1;
        // Every instant is checked before the first is drawn.
        let instants = times
            .iter()
            .map(|&time| Ok((time, instant(file, time + offset)?)))
            .collect::<Result<Vec<_>, ApiError>>()?;

        let mut sheet = Frame::black(width * times.len() as u32, height * 3);
        let mut moments = Vec::with_capacity(times.len());
        for (column, (time, file_time)) in instants.into_iter().enumerate() {
            let wanted = fitted(file, file_time, width, height)?;
            let (_, _, pixels) = self.pixels(path, time, Some((width, height)))?;
            let made = Frame::from_rgba(width, height, pixels)
                .ok_or_else(|| ApiError::failed("the preview is not the size asked for"))?;
            let (difference, color_difference) = difference(&wanted, &made);
            let x = column as u32 * width;
            sheet.blit(&wanted, x, 0);
            sheet.blit(&made, x, height);
            sheet.blit(&difference, x, height * 2);
            moments.push(Moment {
                time,
                file_time,
                similarity: similarity(&wanted, &made),
                color_difference,
            });
        }
        let count = moments.len() as f64;
        Ok(Comparison {
            similarity: moments.iter().map(|m| m.similarity).sum::<f64>() / count,
            color_difference: moments.iter().map(|m| m.color_difference).sum::<f64>() / count,
            moments,
            picture: encode_picture(sheet.width(), sheet.height(), sheet.pixels())?,
        })
    }
}

/// `file`'s frame at `time`, whole, in the middle of a black `width` ×
/// `height`: as the timeline shows a picture of another shape.
fn fitted(file: &str, time: f64, width: u32, height: u32) -> Result<Frame, ApiError> {
    let shape = media::probe(file)
        .map_err(ApiError::failed)?
        .video
        .map(|video| f64::from(video.width) / f64::from(video.height.max(1)))
        .ok_or_else(|| ApiError::invalid(format!("{file} has no picture")))?;
    let across = (f64::from(height) * shape).round().min(f64::from(width)) as u32;
    let still = media::still_at(file, time, across.max(2) & !1).map_err(ApiError::failed)?;
    let mut tile = Frame::black(width, height);
    tile.blit(
        &still,
        width.saturating_sub(still.width()) / 2,
        height.saturating_sub(still.height()) / 2,
    );
    Ok(tile)
}

/// How far each pixel is off, as a picture, and the average over every
/// channel, 0 (the same) to 1.
fn difference(a: &Frame, b: &Frame) -> (Frame, f64) {
    let mut out = Frame::black(a.width(), a.height());
    let mut sum = 0u64;
    for ((a, b), out) in a
        .pixels()
        .chunks_exact(4)
        .zip(b.pixels().chunks_exact(4))
        .zip(out.pixels_mut().chunks_exact_mut(4))
    {
        for channel in 0..3 {
            out[channel] = a[channel].abs_diff(b[channel]);
            sum += u64::from(out[channel]);
        }
    }
    let samples = f64::from(a.width()) * f64::from(a.height()) * 3.0;
    (out, sum as f64 / 255.0 / samples)
}

/// How alike two pictures of one size are in their light and shapes: the
/// structural similarity (SSIM) of their luma, averaged over squares of
/// [`BLOCK`], 0 (nothing alike) to 1 (the same).
fn similarity(a: &Frame, b: &Frame) -> f64 {
    // SSIM's own constants, for values of 0 to 255.
    const C1: f64 = 6.5025;
    const C2: f64 = 58.5225;
    let (a_luma, b_luma) = (luma(a), luma(b));
    let (width, height) = (a.width() as usize, a.height() as usize);
    let (mut sum, mut blocks) = (0.0, 0.0);
    for top in (0..height).step_by(BLOCK) {
        for left in (0..width).step_by(BLOCK) {
            let (mut n, mut ma, mut mb) = (0.0, 0.0, 0.0);
            let (mut aa, mut bb, mut ab) = (0.0, 0.0, 0.0);
            for y in top..(top + BLOCK).min(height) {
                for x in left..(left + BLOCK).min(width) {
                    let (p, q) = (a_luma[y * width + x], b_luma[y * width + x]);
                    n += 1.0;
                    ma += p;
                    mb += q;
                    aa += p * p;
                    bb += q * q;
                    ab += p * q;
                }
            }
            ma /= n;
            mb /= n;
            let (va, vb, cov) = (aa / n - ma * ma, bb / n - mb * mb, ab / n - ma * mb);
            sum += ((2.0 * ma * mb + C1) * (2.0 * cov + C2))
                / ((ma * ma + mb * mb + C1) * (va + vb + C2));
            blocks += 1.0;
        }
    }
    (sum / blocks).clamp(0.0, 1.0)
}

/// Rec. 709 luma of every pixel, 0 to 255.
fn luma(frame: &Frame) -> Vec<f64> {
    frame
        .pixels()
        .chunks_exact(4)
        .map(|p| 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upright bars `period` pixels wide.
    fn bars(period: u32) -> Frame {
        let mut frame = Frame::black(64, 32);
        for y in 0..32 {
            for x in 0..64 {
                if (x / period).is_multiple_of(2) {
                    frame.set_pixel(x, y, [255, 255, 255, 255]);
                }
            }
        }
        frame
    }

    #[test]
    fn a_picture_is_wholly_like_itself_and_not_at_all_different() {
        let picture = bars(4);
        assert!((similarity(&picture, &picture) - 1.0).abs() < 1e-9);
        let (shown, off) = difference(&picture, &picture);
        assert_eq!(off, 0.0);
        assert_eq!(shown.pixel(0, 0), Some([0, 0, 0, 255]));
    }

    #[test]
    fn a_nearer_picture_scores_above_one_further_off() {
        let wanted = bars(4);
        let mut near = wanted.clone();
        for x in 0..8 {
            near.set_pixel(x, 0, [128, 128, 128, 255]);
        }
        let far = Frame::black(64, 32);
        assert!(similarity(&wanted, &near) > similarity(&wanted, &far));
        assert!(similarity(&wanted, &far) < 0.1);
        let (_, off) = difference(&wanted, &far);
        assert!((off - 0.5).abs() < 1e-9, "{off}");
    }
}
