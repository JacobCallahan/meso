//! Rendering primitives for SPC REFS grids in their native Lambert coordinates.

use anyhow::{ensure, Context as _, Result};
use cairo::{Context, Format, ImageSurface};
use meso_data::{
    geo::{latlon::LatLon, projection::LambertGrid},
    map_data::GeoSegment,
    models::refs::{GridInfo, RefsFrame, Terrain},
};

use crate::frame::RenderedImage;

#[derive(Clone, Copy)]
pub struct ColorStop {
    pub value: f32,
    pub rgb: [u8; 3],
}

/// Render a scalar grid, flipping its south-to-north rows into image coordinates.
pub fn field(frame: &RefsFrame, stops: &[ColorStop], opacity: f32) -> Result<RenderedImage> {
    validate_frame(frame)?;
    let mut image = RenderedImage::new(frame.width as u32, frame.height as u32);
    image.data.fill(255);
    overlay_field(&mut image, frame, frame, stops, opacity)?;
    Ok(image)
}

/// Composite a field over an existing terrain or background image.
pub fn overlay_field(
    image: &mut RenderedImage,
    base: &RefsFrame,
    frame: &RefsFrame,
    stops: &[ColorStop],
    opacity: f32,
) -> Result<()> {
    validate_frame(frame)?;
    ensure!(
        image.width as usize == frame.width
            && image.height as usize == frame.height
            && matching_grid_and_time(base, frame),
        "REFS raster grid, cycle or valid time does not match"
    );
    validate_scale(stops, opacity)?;
    for (y, row) in frame.values.chunks_exact(frame.width).enumerate() {
        let image_y = frame.height - 1 - y;
        for (x, &value) in row.iter().enumerate() {
            if let Some([r, g, b]) = color(value, stops) {
                image.blend_pixel(x as u32, image_y as u32, r, g, b, (opacity * 255.0) as u8);
            }
        }
    }
    Ok(())
}

/// Draw a discrete meteorological color scale, with values below its first bin transparent.
pub fn overlay_binned(
    image: &mut RenderedImage,
    base: &RefsFrame,
    frame: &RefsFrame,
    stops: &[ColorStop],
    opacity: f32,
) -> Result<()> {
    validate_frame(frame)?;
    validate_scale(stops, opacity)?;
    ensure!(
        image.width as usize == frame.width
            && image.height as usize == frame.height
            && matching_grid_and_time(base, frame),
        "REFS raster grid, cycle or valid time does not match"
    );
    for (y, row) in frame.values.chunks_exact(frame.width).enumerate() {
        for (x, &value) in row.iter().enumerate() {
            if value.is_finite() {
                if let Some(stop) = stops.iter().rev().find(|stop| value >= stop.value) {
                    image.blend_pixel(
                        x as u32,
                        (frame.height - 1 - y) as u32,
                        stop.rgb[0],
                        stop.rgb[1],
                        stop.rgb[2],
                        (opacity * 255.0) as u8,
                    );
                }
            }
        }
    }
    Ok(())
}

fn matching_grid_and_time(base: &RefsFrame, other: &RefsFrame) -> bool {
    base.width == other.width
        && base.height == other.height
        && base.projection == other.projection
        && base.initialization == other.initialization
        && base.valid_time == other.valid_time
}

/// Interpolate a coarse scalar grid for display without extending its coverage.
pub fn subdivide(frame: &RefsFrame, factor: usize) -> Result<RefsFrame> {
    validate_frame(frame)?;
    ensure!(factor > 0, "invalid REFS subdivision factor");
    let width = (frame.width - 1)
        .checked_mul(factor)
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| anyhow::anyhow!("REFS grid size overflow"))?;
    let height = (frame.height - 1)
        .checked_mul(factor)
        .and_then(|n| n.checked_add(1))
        .ok_or_else(|| anyhow::anyhow!("REFS grid size overflow"))?;
    let count = width
        .checked_mul(height)
        .context("REFS grid size overflow")?;
    ensure!(count <= (u32::MAX / 4) as usize, "REFS grid too large");
    let mut values = vec![f32::NAN; count];
    for y in 0..height {
        for x in 0..width {
            let x0 = x / factor;
            let y0 = y / factor;
            let x1 = (x0 + 1).min(frame.width - 1);
            let y1 = (y0 + 1).min(frame.height - 1);
            let tx = (x % factor) as f32 / factor as f32;
            let ty = (y % factor) as f32 / factor as f32;
            let samples = [
                (frame.values[y0 * frame.width + x0], (1.0 - tx) * (1.0 - ty)),
                (frame.values[y0 * frame.width + x1], tx * (1.0 - ty)),
                (frame.values[y1 * frame.width + x0], (1.0 - tx) * ty),
                (frame.values[y1 * frame.width + x1], tx * ty),
            ];
            let mut value = 0.0;
            for (sample, weight) in samples {
                if weight > 0.0 {
                    if !sample.is_finite() {
                        value = f32::NAN;
                        break;
                    }
                    value += sample * weight;
                }
            }
            values[y * width + x] = value;
        }
    }
    Ok(RefsFrame {
        width,
        height,
        projection: frame.projection.subdivided(factor).unwrap(),
        values,
        initialization: frame.initialization,
        valid_time: frame.valid_time,
        units: frame.units.clone(),
    })
}

/// Reproject a scalar field onto another Lambert grid using nearest-neighbor sampling.
pub fn reproject(frame: &RefsFrame, target: &GridInfo) -> Result<RefsFrame> {
    validate_frame(frame)?;
    let count = target
        .width
        .checked_mul(target.height)
        .ok_or_else(|| anyhow::anyhow!("REFS target grid size overflow"))?;
    ensure!(
        target.width > 0 && target.height > 0 && count <= (u32::MAX / 4) as usize,
        "invalid REFS target grid"
    );
    let mut values = vec![f32::NAN; count];
    for y in 0..target.height {
        for x in 0..target.width {
            let Some(point) = target.projection.latlon_at(x as f64, y as f64) else {
                continue;
            };
            let Some((sx, sy)) = frame.projection.grid_point(&point) else {
                continue;
            };
            let (sx, sy) = (sx.round() as isize, sy.round() as isize);
            if sx >= 0 && sy >= 0 && sx < frame.width as isize && sy < frame.height as isize {
                values[y * target.width + x] =
                    frame.values[sy as usize * frame.width + sx as usize];
            }
        }
    }
    Ok(RefsFrame {
        width: target.width,
        height: target.height,
        projection: target.projection,
        values,
        initialization: frame.initialization,
        valid_time: frame.valid_time,
        units: frame.units.clone(),
    })
}

fn validate_scale(stops: &[ColorStop], opacity: f32) -> Result<()> {
    ensure!(
        stops.len() >= 2
            && stops.iter().all(|s| s.value.is_finite())
            && stops.windows(2).all(|s| s[0].value < s[1].value),
        "invalid REFS color scale"
    );
    ensure!((0.0..=1.0).contains(&opacity), "invalid REFS layer opacity");
    Ok(())
}

/// Reproject the static terrain height in feet onto a product grid.
pub fn terrain_background(
    terrain: &Terrain,
    target: &GridInfo,
    stops: &[ColorStop],
    opacity: f32,
) -> Result<RenderedImage> {
    validate_scale(stops, opacity)?;
    ensure!(
        terrain.grid.width.checked_mul(terrain.grid.height) == Some(terrain.values_m.len())
            && target.width > 0
            && target.height > 0
            && target
                .width
                .checked_mul(target.height)
                .is_some_and(|n| n <= (u32::MAX / 4) as usize),
        "invalid terrain or target grid"
    );
    let mut image = RenderedImage::new(target.width as u32, target.height as u32);
    image.data.fill(255);
    for y in 0..target.height {
        for x in 0..target.width {
            let Some(point) = target.projection.latlon_at(x as f64, y as f64) else {
                continue;
            };
            let Some((tx, ty)) = terrain.grid.projection.grid_point(&point) else {
                continue;
            };
            let (tx, ty) = (tx.round() as isize, ty.round() as isize);
            if tx < 0
                || ty < 0
                || tx >= terrain.grid.width as isize
                || ty >= terrain.grid.height as isize
            {
                continue;
            }
            let value = terrain.values_m[ty as usize * terrain.grid.width + tx as usize] * 3.28084;
            if let Some([r, g, b]) = color(value, stops) {
                image.blend_pixel(
                    x as u32,
                    (target.height - 1 - y) as u32,
                    r,
                    g,
                    b,
                    (opacity * 255.0) as u8,
                );
            }
        }
    }
    Ok(image)
}

fn color(value: f32, stops: &[ColorStop]) -> Option<[u8; 3]> {
    if !value.is_finite() || value < stops[0].value {
        return None;
    }
    for pair in stops.windows(2) {
        if value <= pair[1].value {
            let t = (value - pair[0].value) / (pair[1].value - pair[0].value);
            return Some(std::array::from_fn(|i| {
                (pair[0].rgb[i] as f32 * (1.0 - t) + pair[1].rgb[i] as f32 * t).round() as u8
            }));
        }
    }
    Some(stops.last()?.rgb)
}

fn validate_frame(frame: &RefsFrame) -> Result<()> {
    ensure!(
        frame.width > 0
            && frame.height > 0
            && frame.width <= i32::MAX as usize
            && frame.height <= i32::MAX as usize
            && frame.width.checked_mul(frame.height) == Some(frame.values.len())
            && frame.values.len() <= (u32::MAX / 4) as usize,
        "invalid REFS grid"
    );
    Ok(())
}

/// Draw geographic line segments after projecting them into the same grid.
pub fn boundaries(
    image: &mut RenderedImage,
    grid: &LambertGrid,
    segments: &[GeoSegment],
    rgba: [f64; 4],
    width: f64,
) -> Result<()> {
    draw_overlay(image, |ctx, height| {
        ctx.set_source_rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
        ctx.set_line_width(width);
        for segment in segments {
            let start = grid.grid_point(&LatLon::new(segment.lat1 as f64, segment.lon1 as f64));
            let end = grid.grid_point(&LatLon::new(segment.lat2 as f64, segment.lon2 as f64));
            if let (Some((x1, y1)), Some((x2, y2))) = (start, end) {
                ctx.move_to(x1, height - 1.0 - y1);
                ctx.line_to(x2, height - 1.0 - y2);
            }
        }
        ctx.stroke()?;
        Ok(())
    })
}

/// Draw an outlook label at a geographic point, with a white halo for legibility.
pub fn boundary_label(
    image: &mut RenderedImage,
    grid: &LambertGrid,
    point: &LatLon,
    label: &str,
    rgba: [f64; 4],
) -> Result<()> {
    let Some((x, y)) = grid.grid_point(point) else {
        return Ok(());
    };
    draw_overlay(image, |ctx, height| {
        ctx.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
        ctx.set_font_size(14.0);
        ctx.move_to(x, height - 1.0 - y);
        ctx.text_path(label);
        ctx.set_source_rgba(1.0, 1.0, 1.0, 0.9);
        ctx.set_line_width(3.0);
        ctx.stroke_preserve()?;
        ctx.set_source_rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
        ctx.fill()?;
        Ok(())
    })
}

/// Overlay contours from a field with the same grid and valid time.
pub fn contours(
    image: &mut RenderedImage,
    base: &RefsFrame,
    frame: &RefsFrame,
    levels: &[f32],
    rgba: [f64; 4],
    width: f64,
    label_multiplier: f32,
) -> Result<()> {
    validate_frame(frame)?;
    ensure!(
        frame.width == image.width as usize
            && frame.height == image.height as usize
            && matching_grid_and_time(base, frame),
        "REFS contour grid or valid time does not match"
    );
    ensure!(
        levels.iter().all(|x| x.is_finite()) && label_multiplier.is_finite(),
        "invalid contour level"
    );
    if frame.width < 2 || frame.height < 2 {
        return Ok(());
    }
    draw_overlay(image, |ctx, height| {
        ctx.set_source_rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
        ctx.set_line_width(width);
        for &level in levels {
            let mut label_at = None;
            for y in 0..frame.height - 1 {
                for x in 0..frame.width - 1 {
                    let i = y * frame.width + x;
                    let samples = [
                        frame.values[i],
                        frame.values[i + 1],
                        frame.values[i + frame.width + 1],
                        frame.values[i + frame.width],
                    ];
                    if samples.iter().any(|v| !v.is_finite()) {
                        continue;
                    }
                    let corners = [
                        (x as f64, y as f64),
                        ((x + 1) as f64, y as f64),
                        ((x + 1) as f64, (y + 1) as f64),
                        (x as f64, (y + 1) as f64),
                    ];
                    let mut crossings = [(0.0, 0.0); 4];
                    let mut count = 0;
                    for edge in 0..4 {
                        let next = (edge + 1) % 4;
                        if (samples[edge] >= level) != (samples[next] >= level) {
                            let t =
                                ((level - samples[edge]) / (samples[next] - samples[edge])) as f64;
                            crossings[count] = (
                                corners[edge].0 + t * (corners[next].0 - corners[edge].0),
                                height
                                    - 1.0
                                    - (corners[edge].1 + t * (corners[next].1 - corners[edge].1)),
                            );
                            count += 1;
                        }
                    }
                    if count == 4 {
                        let center_high = samples.iter().sum::<f32>() * 0.25 >= level;
                        if (samples[0] >= level) != center_high {
                            crossings.swap(1, 3);
                        }
                    }
                    for pair in crossings[..count].chunks_exact(2) {
                        ctx.move_to(pair[0].0, pair[0].1);
                        ctx.line_to(pair[1].0, pair[1].1);
                        if label_at.is_none()
                            && pair[0].0 > 20.0
                            && pair[0].0 < frame.width as f64 - 40.0
                            && pair[0].1 > 20.0
                            && pair[0].1 < height - 20.0
                        {
                            label_at = Some(pair[0]);
                        }
                    }
                }
            }
            ctx.stroke()?;
            if let Some((x, y)) = label_at {
                ctx.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
                ctx.set_font_size(14.0);
                ctx.move_to(x, y);
                ctx.text_path(&format!("{:.0}", level * label_multiplier));
                ctx.set_source_rgba(1.0, 1.0, 1.0, 0.9);
                ctx.set_line_width(3.0);
                ctx.stroke_preserve()?;
                ctx.set_source_rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
                ctx.fill()?;
                ctx.set_line_width(width);
            }
        }
        Ok(())
    })
}

/// Tint grid cells above a threshold without hiding the underlying field.
pub fn threshold_mask(
    image: &mut RenderedImage,
    base: &RefsFrame,
    mask: &RefsFrame,
    threshold: f32,
    rgba: [u8; 4],
) -> Result<()> {
    validate_frame(base)?;
    validate_frame(mask)?;
    ensure!(
        threshold.is_finite()
            && image.width as usize == mask.width
            && image.height as usize == mask.height
            && matching_grid_and_time(base, mask),
        "REFS mask grid, cycle or valid time does not match"
    );
    for (y, row) in mask.values.chunks_exact(mask.width).enumerate() {
        for (x, &value) in row.iter().enumerate() {
            if value.is_finite() && value > threshold {
                image.blend_pixel(
                    x as u32,
                    (mask.height - 1 - y) as u32,
                    rgba[0],
                    rgba[1],
                    rgba[2],
                    rgba[3],
                );
            }
        }
    }
    Ok(())
}

/// Draw grid-relative wind components as meteorological barbs in knots.
pub fn vectors(
    image: &mut RenderedImage,
    base: &RefsFrame,
    east: &RefsFrame,
    north: &RefsFrame,
    spacing: usize,
    rgba: [f64; 4],
) -> Result<()> {
    validate_frame(east)?;
    validate_frame(north)?;
    ensure!(
        spacing > 0
            && image.width as usize == base.width
            && image.height as usize == base.height
            && matching_grid_and_time(base, east)
            && matching_grid_and_time(base, north),
        "REFS vector grid, cycle or valid time does not match"
    );
    draw_overlay(image, |ctx, height| {
        ctx.set_source_rgba(rgba[0], rgba[1], rgba[2], rgba[3]);
        ctx.set_line_width(1.5);
        for y in (spacing / 2..base.height).step_by(spacing) {
            for x in (spacing / 2..base.width).step_by(spacing) {
                let i = y * base.width + x;
                let (u, v) = (east.values[i] as f64, north.values[i] as f64);
                let speed = u.hypot(v);
                if !speed.is_finite() {
                    continue;
                }
                ensure!(speed <= 300.0, "REFS wind speed exceeds 300 kt");
                let (sx, sy) = (x as f64, height - 1.0 - y as f64);
                if speed < 2.5 {
                    ctx.arc(sx, sy, 3.0, 0.0, std::f64::consts::TAU);
                    ctx.stroke()?;
                    continue;
                }
                let (dx, dy) = (-u / speed, v / speed);
                let mut knots = ((speed / 5.0).round() as u32) * 5;
                let staff = (24.0_f64).max((knots / 50) as f64 * 5.0 + 8.0);
                let (tx, ty) = (sx + dx * staff, sy + dy * staff);
                ctx.move_to(sx, sy);
                ctx.line_to(tx, ty);
                ctx.stroke()?;
                let mut offset = 0.0;
                while knots >= 50 {
                    let (x, y) = (tx - dx * offset, ty - dy * offset);
                    ctx.move_to(x, y);
                    ctx.line_to(x - dy * 9.0 - dx * 4.0, y + dx * 9.0 - dy * 4.0);
                    ctx.line_to(x - dx * 5.0, y - dy * 5.0);
                    ctx.close_path();
                    ctx.fill()?;
                    offset += 5.0;
                    knots -= 50;
                }
                while knots >= 10 {
                    let (x, y) = (tx - dx * offset, ty - dy * offset);
                    ctx.move_to(x, y);
                    ctx.line_to(x - dy * 9.0 - dx * 4.0, y + dx * 9.0 - dy * 4.0);
                    offset += 4.0;
                    knots -= 10;
                }
                if knots >= 5 {
                    let (x, y) = (tx - dx * (offset + 2.0), ty - dy * (offset + 2.0));
                    ctx.move_to(x, y);
                    ctx.line_to(x - dy * 4.5 - dx * 2.0, y + dx * 4.5 - dy * 2.0);
                }
                ctx.stroke()?;
            }
        }
        ctx.stroke()?;
        Ok(())
    })
}

fn draw_overlay(
    image: &mut RenderedImage,
    draw: impl FnOnce(&Context, f64) -> Result<()>,
) -> Result<()> {
    let mut surface =
        ImageSurface::create(Format::ARgb32, image.width as i32, image.height as i32)?;
    {
        let ctx = Context::new(&surface)?;
        draw(&ctx, image.height as f64)?;
    }
    let stride = surface.stride() as usize;
    let data = surface.data()?;
    for y in 0..image.height as usize {
        for x in 0..image.width as usize {
            let offset = y * stride + x * 4;
            let pixel = u32::from_ne_bytes(data[offset..offset + 4].try_into()?);
            let alpha = (pixel >> 24) as u8;
            if alpha == 0 {
                continue;
            }
            let unpremultiply = |c: u8| ((c as u32 * 255 / alpha as u32).min(255)) as u8;
            image.blend_pixel(
                x as u32,
                y as u32,
                unpremultiply((pixel >> 16) as u8),
                unpremultiply((pixel >> 8) as u8),
                unpremultiply(pixel as u8),
                alpha,
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn frame() -> RefsFrame {
        RefsFrame {
            width: 2,
            height: 2,
            projection: LambertGrid::new(
                &LatLon::new(21.138123, -122.719528),
                -97.5,
                38.5,
                6_371_229.0,
                3000.0,
                3000.0,
            )
            .unwrap(),
            values: vec![0.0, 1.0, 2.0, f32::NAN],
            initialization: chrono::Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap(),
            valid_time: chrono::Utc.with_ymd_and_hms(2026, 12, 14, 1, 0, 0).unwrap(),
            units: String::new(),
        }
    }

    #[test]
    fn renders_grid_north_up_and_missing_as_white() {
        let stops = [
            ColorStop {
                value: 0.0,
                rgb: [0, 0, 0],
            },
            ColorStop {
                value: 2.0,
                rgb: [200, 0, 0],
            },
        ];
        let image = field(&frame(), &stops, 1.0).unwrap();
        assert_eq!(&image.data[0..4], &[200, 0, 0, 255]);
        assert_eq!(&image.data[4..8], &[255, 255, 255, 255]);
        assert_eq!(&image.data[8..12], &[0, 0, 0, 255]);
        assert_eq!(&image.data[12..16], &[100, 0, 0, 255]);
    }

    #[test]
    fn subdivides_guidance_with_interpolation_and_preserves_missing_data() {
        let mut source = frame();
        source.values = vec![0.0, 10.0, 20.0, 30.0];
        let fine = subdivide(&source, 2).unwrap();
        assert_eq!((fine.width, fine.height), (3, 3));
        assert_eq!(
            fine.values,
            [0.0, 5.0, 10.0, 10.0, 15.0, 20.0, 20.0, 25.0, 30.0]
        );
        let original = source.projection.latlon_at(1.0, 1.0).unwrap();
        let refined = fine.projection.latlon_at(2.0, 2.0).unwrap();
        assert!((original.lat - refined.lat).abs() < 1e-8);
        assert!((original.lon - refined.lon).abs() < 1e-8);
        source.values[3] = f32::NAN;
        let fine = subdivide(&source, 2).unwrap();
        assert!(fine.values[4].is_nan());
        assert_eq!(fine.values[0], 0.0);
        assert!(subdivide(&source, 0).is_err());
    }

    #[test]
    fn rejects_misaligned_contour_time() {
        let mut other = frame();
        let frame = frame();
        other.valid_time += chrono::Duration::hours(1);
        let stops = [
            ColorStop {
                value: 0.0,
                rgb: [0, 0, 0],
            },
            ColorStop {
                value: 2.0,
                rgb: [200, 0, 0],
            },
        ];
        let mut image = field(&frame, &stops, 1.0).unwrap();
        assert!(contours(
            &mut image,
            &frame,
            &other,
            &[0.5],
            [0.0, 0.0, 0.0, 1.0],
            1.0,
            1.0
        )
        .is_err());
    }

    #[test]
    fn contours_draw_on_the_matching_grid() {
        let mut frame = frame();
        frame.values = vec![0.0, 1.0, 0.0, 1.0];
        let stops = [
            ColorStop {
                value: 0.0,
                rgb: [255; 3],
            },
            ColorStop {
                value: 1.0,
                rgb: [255; 3],
            },
        ];
        let mut image = field(&frame, &stops, 1.0).unwrap();
        contours(
            &mut image,
            &frame,
            &frame,
            &[0.5],
            [1.0, 0.0, 0.0, 1.0],
            1.0,
            1.0,
        )
        .unwrap();
        assert!(image.data.chunks_exact(4).any(|p| p[0] > p[1]));
    }

    #[test]
    fn terrain_reprojects_and_can_be_composited() {
        let grid = || GridInfo {
            width: 2,
            height: 2,
            projection: LambertGrid::new(
                &LatLon::new(21.138123, -122.719528),
                -97.5,
                38.5,
                6_371_229.0,
                3000.0,
                3000.0,
            )
            .unwrap(),
        };
        let terrain = Terrain {
            grid: grid(),
            values_m: vec![0.0, 100.0, 200.0, 300.0],
        };
        let stops = [
            ColorStop {
                value: 0.0,
                rgb: [0; 3],
            },
            ColorStop {
                value: 1000.0,
                rgb: [255; 3],
            },
        ];
        let mut image = terrain_background(&terrain, &grid(), &stops, 1.0).unwrap();
        assert_eq!(image.data[0], 167);
        assert_eq!(image.data[8], 0);
        let mut overlay = frame();
        overlay.values = vec![f32::NAN; 4];
        overlay_field(&mut image, &overlay, &overlay, &stops, 1.0).unwrap();
        assert_eq!(image.data[0], 167);
    }

    #[test]
    fn threshold_mask_does_not_cross_cycle_boundaries() {
        let base = frame();
        let mut other = frame();
        other.initialization -= chrono::Duration::hours(6);
        let stops = [
            ColorStop {
                value: 0.0,
                rgb: [255; 3],
            },
            ColorStop {
                value: 2.0,
                rgb: [255; 3],
            },
        ];
        let mut image = field(&base, &stops, 1.0).unwrap();
        assert!(threshold_mask(&mut image, &base, &other, 0.5, [0, 0, 0, 255]).is_err());
        other.initialization = base.initialization;
        threshold_mask(&mut image, &base, &other, 0.5, [0, 0, 0, 255]).unwrap();
        assert_eq!(&image.data[0..4], &[0, 0, 0, 255]);
        assert_eq!(&image.data[8..12], &[255, 255, 255, 255]);
    }

    #[test]
    fn reprojects_before_compositing_different_grids() {
        let base = frame();
        let mut other = frame();
        other.projection = LambertGrid::new(
            &LatLon::new(21.138123, -122.719528),
            -97.5,
            38.5,
            6_371_229.0,
            1500.0,
            1500.0,
        )
        .unwrap();
        let stops = [
            ColorStop {
                value: 0.0,
                rgb: [0; 3],
            },
            ColorStop {
                value: 2.0,
                rgb: [255; 3],
            },
        ];
        let mut image = field(&base, &stops, 1.0).unwrap();
        assert!(overlay_field(&mut image, &base, &other, &stops, 1.0).is_err());
        let target = GridInfo {
            width: 2,
            height: 2,
            projection: base.projection,
        };
        let projected = reproject(&other, &target).unwrap();
        assert_eq!(projected.values[0], 0.0);
        assert!(projected.values[1].is_nan());
        overlay_field(&mut image, &base, &projected, &stops, 1.0).unwrap();
    }

    #[test]
    fn discrete_bins_and_vector_grid_validation() {
        let base = frame();
        let stops = [
            ColorStop {
                value: 0.5,
                rgb: [100, 0, 0],
            },
            ColorStop {
                value: 2.0,
                rgb: [200, 0, 0],
            },
        ];
        let mut image = field(&base, &stops, 1.0).unwrap();
        overlay_binned(&mut image, &base, &base, &stops, 1.0).unwrap();
        assert_eq!(&image.data[12..16], &[100, 0, 0, 255]);
        let mut other = frame();
        other.valid_time += chrono::Duration::hours(1);
        assert!(vectors(&mut image, &base, &base, &other, 1, [0.0, 0.0, 0.0, 1.0]).is_err());
    }

    #[test]
    fn wind_barbs_use_grid_relative_components_and_encode_speed() {
        let mut north = frame();
        north.width = 128;
        north.height = 128;
        north.projection = LambertGrid::new(
            &LatLon::new(35.0, -97.5),
            -97.5,
            38.5,
            6_371_229.0,
            3000.0,
            3000.0,
        )
        .unwrap();
        north.values = vec![10.0; 128 * 128];
        let mut east = frame();
        east.width = north.width;
        east.height = north.height;
        east.projection = north.projection;
        east.values = vec![0.0; 128 * 128];
        let draw = |north: &RefsFrame, east: &RefsFrame| {
            let mut image = RenderedImage::new(128, 128);
            image.data.fill(255);
            vectors(&mut image, north, east, north, 128, [0.0, 0.0, 0.0, 1.0]).unwrap();
            image
        };
        let ten = draw(&north, &east);
        assert!(ten
            .data
            .chunks_exact(4)
            .enumerate()
            .any(|(i, pixel)| i / 128 > 66 && pixel[0] < 128));
        north.projection = LambertGrid::new(
            &LatLon::new(35.0, -122.0),
            -97.5,
            38.5,
            6_371_229.0,
            3000.0,
            3000.0,
        )
        .unwrap();
        east.projection = north.projection;
        assert_eq!(ten.data, draw(&north, &east).data);
        north.values.fill(20.0);
        assert_ne!(ten.data, draw(&north, &east).data);
    }
}
