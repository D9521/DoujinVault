//! Memory-efficient 3-row rolling-buffer luminance unsharp mask for manga linework.

use crate::model::ReaderSharpenLevel;

fn compute_row_luma(rgba_row: &[u8], out: &mut [u8]) {
    for (dst, px) in out.iter_mut().zip(rgba_row.as_chunks::<4>().0) {
        let y = (77 * i32::from(px[0]) + 150 * i32::from(px[1]) + 29 * i32::from(px[2])) >> 8;
        *dst = y as u8;
    }
}

/// Lightweight, overshoot-clamped luminance unsharp mask tailored for manga linework & text.
///
/// Uses a 3-row rolling luminance buffer (`3 * width` bytes) for the 3x3 integer Gaussian blur
/// `[1,2,1; 2,4,2; 1,2,1]/16`, avoiding full-frame temporary allocations while producing
/// bit-identical output and preserving RGB color balance and alpha.
pub fn apply_manga_sharpen_rgba(
    width: u32,
    height: u32,
    rgba: &mut [u8],
    level: ReaderSharpenLevel,
) {
    let (gain_q8, max_delta, deadzone): (i32, i32, i32) = match level {
        ReaderSharpenLevel::Off => return,
        ReaderSharpenLevel::Light => (92, 28, 3),
        ReaderSharpenLevel::Medium => (168, 48, 3),
    };

    let w = width as usize;
    let h = height as usize;
    if w < 3 || h < 3 {
        return;
    }
    let Some(row_stride) = w.checked_mul(4) else {
        return;
    };
    let Some(expected) = row_stride.checked_mul(h) else {
        return;
    };
    if rgba.len() < expected {
        return;
    }

    let mut prev_row = vec![0u8; w];
    let mut curr_row = vec![0u8; w];
    let mut next_row = vec![0u8; w];

    compute_row_luma(&rgba[0..row_stride], &mut prev_row);
    compute_row_luma(&rgba[row_stride..row_stride * 2], &mut curr_row);

    for y in 1..(h - 1) {
        let next_start = (y + 1) * row_stride;
        compute_row_luma(&rgba[next_start..next_start + row_stride], &mut next_row);

        let rgba_row = &mut rgba[y * row_stride..(y + 1) * row_stride];
        sharpen_row(
            &prev_row, &curr_row, &next_row, rgba_row, gain_q8, max_delta, deadzone,
        );

        std::mem::swap(&mut prev_row, &mut curr_row);
        std::mem::swap(&mut curr_row, &mut next_row);
    }
}

fn sharpen_row(
    prev_row: &[u8],
    curr_row: &[u8],
    next_row: &[u8],
    rgba_row: &mut [u8],
    gain_q8: i32,
    max_delta: i32,
    deadzone: i32,
) {
    let w = curr_row.len();
    for x in 1..(w - 1) {
        let center = i32::from(curr_row[x]);
        let blur = (i32::from(prev_row[x - 1])
            + 2 * i32::from(prev_row[x])
            + i32::from(prev_row[x + 1])
            + 2 * i32::from(curr_row[x - 1])
            + 4 * center
            + 2 * i32::from(curr_row[x + 1])
            + i32::from(next_row[x - 1])
            + 2 * i32::from(next_row[x])
            + i32::from(next_row[x + 1])
            + 8)
            >> 4;

        let diff = center - blur;
        if diff.abs() <= deadzone {
            continue;
        }
        let delta = ((diff * gain_q8) >> 8).clamp(-max_delta, max_delta);
        if delta == 0 {
            continue;
        }
        let base = x * 4;
        rgba_row[base] = (i32::from(rgba_row[base]) + delta).clamp(0, 255) as u8;
        rgba_row[base + 1] = (i32::from(rgba_row[base + 1]) + delta).clamp(0, 255) as u8;
        rgba_row[base + 2] = (i32::from(rgba_row[base + 2]) + delta).clamp(0, 255) as u8;
    }
}
