/*
 * Cairo CPU rendering backend.
 *
 * Implements the full radar render pipeline using cairo-rs for CPU-only
 * systems (no GPU / Mesa fallback failed).
 *
 * Renders:
 * - Radial quad geometry → cairo fill paths
 * - Range rings → arc strokes
 * - Warning polygons → line strokes
 * - Background → solid black fill
 */

use anyhow::Result;
use cairo::{Context, Format, ImageSurface};

use meso_data::map_data::MapData;
use meso_data::radar::color_palette::ColorPalette;
use meso_data::radar::level2::Level2Data;
use meso_data::radar::level3::Level3Data;

use crate::frame::RenderedImage;
use crate::geometry::{level2_to_quads, level3_to_quads, QuadBuffer};
use crate::lod::{
    city_lod_params, LayerLod, Rgba, COUNTY_COLOR, COUNTY_WIDTH, LAKE_COLOR, LAKE_WIDTH, ROAD_COLOR,
    ROAD_WIDTH, STATE_COLOR, STATE_WIDTH,
};
use crate::overlay::{OverlaySet, Polyline};
use crate::viewport::Viewport;

// ── Public render functions ───────────────────────────────────────────────────

/// Render a Level 2 scan to a CPU image using Cairo.
pub fn render_level2(
    data: &Level2Data,
    palette: &ColorPalette,
    viewport: &Viewport,
    overlays: &OverlaySet,
    is_velocity: bool,
    map: Option<&MapData>,
) -> Result<ImageSurface> {
    let quads = level2_to_quads(
        data,
        is_velocity,
        overlays.qc_hide_no_data,
        overlays.qc_mask_weak_echoes,
    );
    render_quads_cairo(&quads, palette, viewport, overlays, map)
}

/// Render a Level 2 scan to RGBA bytes suitable for cross-thread transport.
pub fn render_level2_rgba(
    data: &Level2Data,
    palette: &ColorPalette,
    viewport: &Viewport,
    overlays: &OverlaySet,
    is_velocity: bool,
    map: Option<&MapData>,
) -> Result<RenderedImage> {
    let quads = level2_to_quads(
        data,
        is_velocity,
        overlays.qc_hide_no_data,
        overlays.qc_mask_weak_echoes,
    );
    let surface = render_quads_cairo(&quads, palette, viewport, overlays, map)?;
    surface_to_rgba(surface, viewport.width, viewport.height)
}

/// Render a Level 3 scan to a CPU image using Cairo.
pub fn render_level3(
    data: &Level3Data,
    palette: &ColorPalette,
    viewport: &Viewport,
    overlays: &OverlaySet,
    is_velocity: bool,
    map: Option<&MapData>,
) -> Result<ImageSurface> {
    let quads = level3_to_quads(
        data,
        is_velocity,
        overlays.qc_hide_no_data,
        overlays.qc_mask_weak_echoes,
    );
    render_quads_cairo(&quads, palette, viewport, overlays, map)
}

/// Render a Level 3 scan to RGBA bytes suitable for cross-thread transport.
pub fn render_level3_rgba(
    data: &Level3Data,
    palette: &ColorPalette,
    viewport: &Viewport,
    overlays: &OverlaySet,
    is_velocity: bool,
    map: Option<&MapData>,
) -> Result<RenderedImage> {
    let quads = level3_to_quads(
        data,
        is_velocity,
        overlays.qc_hide_no_data,
        overlays.qc_mask_weak_echoes,
    );
    let surface = render_quads_cairo(&quads, palette, viewport, overlays, map)?;
    surface_to_rgba(surface, viewport.width, viewport.height)
}

/// Render only the map layer (no radar quads) — used for immediate viewport feedback
/// while radar frames are re-rendered in the background after a zoom or pan.
pub fn render_map_only(
    viewport: &Viewport,
    overlays: &OverlaySet,
    map: Option<&MapData>,
) -> Result<ImageSurface> {
    let w = viewport.width as i32;
    let h = viewport.height as i32;
    let surface = ImageSurface::create(Format::ARgb32, w, h)?;
    {
        let ctx = Context::new(&surface)?;

        ctx.set_source_rgb(0.0, 0.0, 0.0);
        ctx.paint()?;

        let (site_sx, site_sy) = viewport.latlon_to_screen(&viewport.site_origin);
        let ppkm = viewport.pixels_per_km();

        if overlays.rings_visible {
            for ring in &overlays.range_rings {
                let (r, g, b) = ring.color;
                ctx.set_source_rgba(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 0.5);
                ctx.set_line_width(ring.line_width as f64);
                let radius_px = ring.radius_km * ppkm;
                ctx.arc(site_sx, site_sy, radius_px, 0.0, 2.0 * std::f64::consts::PI);
                ctx.stroke()?;
            }
        }

        if let Some(map) = map {
            draw_map_cairo(&ctx, map, viewport, overlays.roads_visible)?;
        }
    }
    Ok(surface)
}

// ── Internal implementation ───────────────────────────────────────────────────

#[inline]
fn gate_color(level: u8, palette: &ColorPalette) -> (u8, u8, u8) {
    if level == 0 {
        (18, 18, 18)
    } else {
        palette.color(level)
    }
}

fn render_quads_cairo(
    quads: &QuadBuffer,
    palette: &ColorPalette,
    viewport: &Viewport,
    overlays: &OverlaySet,
    map: Option<&MapData>,
) -> Result<ImageSurface> {
    let w = viewport.width as i32;
    let h = viewport.height as i32;

    let surface = ImageSurface::create(Format::ARgb32, w, h)?;

    // All drawing in its own scope so ctx is dropped before we access surface data
    {
        let ctx = Context::new(&surface)?;

        // Black background
        ctx.set_source_rgb(0.0, 0.0, 0.0);
        ctx.paint()?;

        // Draw radar quads. Group by color to avoid one fill() per quad.
        let positions = &quads.positions;
        let levels = &quads.levels;
        let n = quads
            .quad_count
            .min(positions.len() / 8)
            .min(levels.len() / 4);
        // Group quads by gate level (0..=255) using a direct-mapped array to avoid
        // hash collisions, heap allocations, and redundant color lookups.
        let mut level_buckets: [Vec<usize>; 256] = std::array::from_fn(|_| Vec::new());
        for i in 0..n {
            let lvl = levels[i * 4];
            level_buckets[lvl as usize].push(i);
        }
        for (lvl, indices) in level_buckets.into_iter().enumerate() {
            if indices.is_empty() {
                continue;
            }
            let (r, g, b) = gate_color(lvl as u8, palette);
            ctx.set_source_rgb(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
            for i in indices {
                let base_p = i * 8;
                let (x0_km, y0_km) = (positions[base_p] as f64, positions[base_p + 1] as f64);
                let (x1_km, y1_km) = (positions[base_p + 2] as f64, positions[base_p + 3] as f64);
                let (x2_km, y2_km) = (positions[base_p + 4] as f64, positions[base_p + 5] as f64);
                let (x3_km, y3_km) = (positions[base_p + 6] as f64, positions[base_p + 7] as f64);

                let (x0, y0) = viewport.radar_km_to_screen(x0_km, y0_km);
                let (x1, y1) = viewport.radar_km_to_screen(x1_km, y1_km);
                let (x2, y2) = viewport.radar_km_to_screen(x2_km, y2_km);
                let (x3, y3) = viewport.radar_km_to_screen(x3_km, y3_km);

                ctx.move_to(x0, y0);
                ctx.line_to(x1, y1);
                ctx.line_to(x2, y2);
                ctx.line_to(x3, y3);
                ctx.close_path();
            }
            ctx.fill()?;
        }

        // Draw range rings (centered on the radar site, not the widget center)
        let (site_sx, site_sy) = viewport.latlon_to_screen(&viewport.site_origin);
        let ppkm = viewport.pixels_per_km();

        if overlays.rings_visible {
            for ring in &overlays.range_rings {
                let (r, g, b) = ring.color;
                ctx.set_source_rgba(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0, 0.5);
                ctx.set_line_width(ring.line_width as f64);
                let radius_px = ring.radius_km * ppkm;
                ctx.arc(site_sx, site_sy, radius_px, 0.0, 2.0 * std::f64::consts::PI);
                ctx.stroke()?;
            }
        }

        // Draw map layers (counties, states, lakes, roads, cities)
        if let Some(map) = map {
            draw_map_cairo(&ctx, map, viewport, overlays.roads_visible)?;
        }

        // Draw visible overlay layers
        for layer in &overlays.layers {
            if !layer.visible {
                continue;
            }
            for poly in &layer.polylines {
                draw_polyline_cairo(&ctx, poly, viewport)?;
            }
            for cell in &layer.storm_cells {
                let ll = meso_data::geo::latlon::LatLon {
                    lat: cell.lat as f64,
                    lon: cell.lon as f64,
                };
                let (cx, cy) = viewport.latlon_to_screen(&ll);

                // The STI bearing is a FROM-direction (met convention); add 180° to get
                // the actual direction of motion.
                let motion_bearing = (cell.bearing_deg as f64 + 180.0) % 360.0;
                let speed_kt = cell.speed_kt as f64;

                ctx.set_source_rgb(1.0, 1.0, 1.0);
                ctx.set_line_width(1.8);

                // Main vector line: current position → 60-min position
                let (end_lat, end_lon) = meso_data::storm_tracks::bearing_point(
                    ll.lat,
                    ll.lon,
                    motion_bearing,
                    speed_kt * 1852.0,
                );
                let end_ll = meso_data::geo::latlon::LatLon {
                    lat: end_lat,
                    lon: end_lon,
                };
                let (ex, ey) = viewport.latlon_to_screen(&end_ll);
                ctx.move_to(cx, cy);
                ctx.line_to(ex, ey);
                let _ = ctx.stroke();

                // Cell dot
                ctx.arc(cx, cy, 4.0, 0.0, std::f64::consts::TAU);
                let _ = ctx.fill();

                // Arrowhead at 60-min tip
                if speed_kt > 0.5 {
                    let head_len = 8.0;
                    let rev = (motion_bearing + 180.0).to_radians();
                    for off in [-25.0_f64, 25.0] {
                        let a = rev + off.to_radians();
                        ctx.move_to(ex, ey);
                        ctx.line_to(ex + a.sin() * head_len, ey - a.cos() * head_len);
                        let _ = ctx.stroke();
                    }
                }

                // Dots at 15, 30, 45 min positions
                for &frac in &[0.25_f64, 0.50, 0.75] {
                    let dist = speed_kt * 1852.0 * frac;
                    let (tlat, tlon) = meso_data::storm_tracks::bearing_point(
                        ll.lat,
                        ll.lon,
                        motion_bearing,
                        dist,
                    );
                    let tick_ll = meso_data::geo::latlon::LatLon {
                        lat: tlat,
                        lon: tlon,
                    };
                    let (tx, ty) = viewport.latlon_to_screen(&tick_ll);
                    ctx.arc(tx, ty, 2.5, 0.0, std::f64::consts::TAU);
                    let _ = ctx.fill();
                }

                // Storm ID label
                ctx.set_font_size(9.0);
                ctx.move_to(cx + 6.0, cy - 6.0);
                let _ = ctx.show_text(&cell.id);
            }
        }
    } // ctx dropped here

    Ok(surface)
}

fn surface_to_rgba(mut surface: ImageSurface, width: u32, height: u32) -> Result<RenderedImage> {
    let stride = surface.stride() as usize;
    let w = width as usize;
    let h = height as usize;
    let data = surface.data()?;
    let mut out = RenderedImage::new(width, height);
    for y in 0..h {
        let src_row = &data[y * stride..y * stride + w * 4];
        let dst_row = &mut out.data[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let s = x * 4;
            let d = s;
            dst_row[d] = src_row[s + 2];
            dst_row[d + 1] = src_row[s + 1];
            dst_row[d + 2] = src_row[s];
            dst_row[d + 3] = src_row[s + 3];
        }
    }
    Ok(out)
}

fn draw_polyline_cairo(ctx: &Context, poly: &Polyline, viewport: &Viewport) -> Result<()> {
    if poly.points.is_empty() {
        return Ok(());
    }
    let (r, g, b) = poly.color;
    ctx.set_source_rgb(r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    ctx.set_line_width(poly.line_width as f64);

    // Points in the warnings layer are stored as (lat, lon) — convert to screen
    let (x0, y0) = viewport.latlon_to_screen(&meso_data::geo::latlon::LatLon {
        lat: poly.points[0].0 as f64,
        lon: poly.points[0].1 as f64,
    });
    ctx.move_to(x0, y0);
    for pt in poly.points.iter().skip(1) {
        let (x, y) = viewport.latlon_to_screen(&meso_data::geo::latlon::LatLon {
            lat: pt.0 as f64,
            lon: pt.1 as f64,
        });
        ctx.line_to(x, y);
    }
    if poly.closed {
        ctx.close_path();
    }
    ctx.stroke()?;
    Ok(())
}

/// Draw all map geometry layers (counties, states, lakes, cities) using Cairo.
fn draw_map_cairo(
    ctx: &Context,
    map: &MapData,
    viewport: &Viewport,
    roads_visible: bool,
) -> Result<()> {
    let w = viewport.width as f64;
    let h = viewport.height as f64;
    let (min_lat, max_lat, min_lon, max_lon) = viewport.visible_latlon_bounds(20.0);

    // Helper: check if a segment might be visible (rough bounding check)
    let in_view = |x1: f64, y1: f64, x2: f64, y2: f64| -> bool {
        let margin = 20.0_f64;
        let min_x = x1.min(x2);
        let max_x = x1.max(x2);
        let min_y = y1.min(y2);
        let max_y = y1.max(y2);
        max_x >= -margin && min_x <= w + margin && max_y >= -margin && min_y <= h + margin
    };

    let draw_segments = |ctx: &Context, segs: &[meso_data::map_data::GeoSegment]| -> Result<()> {
        for seg in segs {
            // Fast bounding box cull in lat/lon space prior to projection
            let seg_min_lat = seg.lat1.min(seg.lat2);
            let seg_max_lat = seg.lat1.max(seg.lat2);
            let seg_min_lon = seg.lon1.min(seg.lon2);
            let seg_max_lon = seg.lon1.max(seg.lon2);

            if seg_max_lat < min_lat
                || seg_min_lat > max_lat
                || seg_max_lon < min_lon
                || seg_min_lon > max_lon
            {
                continue;
            }

            let (x1, y1) = viewport.latlon_to_screen(&meso_data::geo::latlon::LatLon {
                lat: seg.lat1 as f64,
                lon: seg.lon1 as f64,
            });
            let (x2, y2) = viewport.latlon_to_screen(&meso_data::geo::latlon::LatLon {
                lat: seg.lat2 as f64,
                lon: seg.lon2 as f64,
            });
            if !in_view(x1, y1, x2, y2) {
                continue;
            }
            ctx.move_to(x1, y1);
            ctx.line_to(x2, y2);
        }
        ctx.stroke()?;
        Ok(())
    };

    let lod = LayerLod::for_viewport(viewport, roads_visible);
    let set_color = |c: Rgba| ctx.set_source_rgba(c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64);

    if lod.counties {
        set_color(COUNTY_COLOR);
        ctx.set_line_width(COUNTY_WIDTH);
        draw_segments(ctx, &map.counties)?;
    }

    set_color(STATE_COLOR);
    ctx.set_line_width(STATE_WIDTH);
    draw_segments(ctx, &map.states)?;

    if lod.lakes {
        set_color(LAKE_COLOR);
        ctx.set_line_width(LAKE_WIDTH);
        draw_segments(ctx, &map.lakes)?;
    }

    // Major roads — dimmer than county lines
    if lod.roads {
        set_color(ROAD_COLOR);
        ctx.set_line_width(ROAD_WIDTH);
        draw_segments(ctx, &map.roads_major)?;
    }

    draw_cities_cairo(ctx, &map.cities, viewport)
}

/// Composite city dots and labels onto an RGBA image (used by the GPU path,
/// which only draws line layers).
pub fn overlay_cities_rgba(
    img: &mut crate::frame::RenderedImage,
    cities: &[meso_data::map_data::City],
    viewport: &Viewport,
) -> Result<()> {
    let (w, h) = (img.width as i32, img.height as i32);
    let mut surface = ImageSurface::create(Format::ARgb32, w, h)?;
    let stride = surface.stride() as usize;
    {
        let mut data = surface.data()?;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let s = (y * w as usize + x) * 4;
                let d = y * stride + x * 4;
                let a = img.data[s + 3] as u16;
                data[d] = ((img.data[s + 2] as u16 * a + 127) / 255) as u8;
                data[d + 1] = ((img.data[s + 1] as u16 * a + 127) / 255) as u8;
                data[d + 2] = ((img.data[s] as u16 * a + 127) / 255) as u8;
                data[d + 3] = a as u8;
            }
        }
    }
    {
        let ctx = Context::new(&surface)?;
        draw_cities_cairo(&ctx, cities, viewport)?;
    }
    let data = surface.data()?;
    for y in 0..h as usize {
        for x in 0..w as usize {
            let s = (y * w as usize + x) * 4;
            let d = y * stride + x * 4;
            let a = data[d + 3] as u16;
            let un = |c: u8| if a == 0 { 0 } else { ((c as u16 * 255 + a / 2) / a).min(255) as u8 };
            img.data[s] = un(data[d + 2]);
            img.data[s + 1] = un(data[d + 1]);
            img.data[s + 2] = un(data[d]);
            img.data[s + 3] = a as u8;
        }
    }
    Ok(())
}

/// City dots and labels — LOD tuned by zoom (smaller towns appear as users zoom in).
fn draw_cities_cairo(
    ctx: &Context,
    cities: &[meso_data::map_data::City],
    viewport: &Viewport,
) -> Result<()> {
    let w = viewport.width as f64;
    let h = viewport.height as f64;
    let (min_lat, max_lat, min_lon, max_lon) = viewport.visible_latlon_bounds(20.0);
    let zoom = viewport.zoom;
    let (pop_threshold, max_labels, min_sep_px) = city_lod_params(zoom);
    ctx.set_source_rgba(1.0, 1.0, 0.6, 1.0);
    ctx.set_font_size((9.0 + zoom.min(5.0) * 0.7).clamp(8.5, 12.5));
    let mut placed: Vec<(f64, f64)> = Vec::new();

    for city in cities {
        if city.population < pop_threshold {
            break; // sorted descending, no need to continue
        }
        if city.lat < min_lat || city.lat > max_lat || city.lon < min_lon || city.lon > max_lon {
            continue;
        }
        let (cx, cy) = viewport.latlon_to_screen(&meso_data::geo::latlon::LatLon {
            lat: city.lat as f64,
            lon: city.lon as f64,
        });
        if cx < -10.0 || cx > w + 10.0 || cy < -10.0 || cy > h + 10.0 {
            continue;
        }
        if placed.len() >= max_labels {
            break;
        }

        // Avoid dense overlaps by requiring a minimum screen-space separation.
        let too_close = placed.iter().any(|(px, py)| {
            let dx = cx - *px;
            let dy = cy - *py;
            (dx * dx + dy * dy) < (min_sep_px * min_sep_px)
        });
        if too_close {
            continue;
        }
        placed.push((cx, cy));

        // Dark halo keeps dots and labels legible over radar echoes.
        ctx.set_source_rgba(0.0, 0.0, 0.0, 0.85);
        ctx.set_line_width(3.0);
        ctx.new_sub_path();
        ctx.arc(cx, cy, 2.0, 0.0, 2.0 * std::f64::consts::PI);
        ctx.stroke()?;
        ctx.move_to(cx + 3.0, cy - 3.0);
        ctx.text_path(&city.name);
        ctx.stroke()?;

        ctx.set_source_rgba(1.0, 1.0, 0.6, 1.0);
        ctx.new_sub_path();
        ctx.arc(cx, cy, 2.0, 0.0, 2.0 * std::f64::consts::PI);
        ctx.fill()?;
        ctx.move_to(cx + 3.0, cy - 3.0);
        ctx.show_text(&city.name)?;
    }

    Ok(())
}

#[cfg(test)]
mod city_overlay_tests {
    use super::*;
    use meso_data::geo::latlon::LatLon;
    use meso_data::map_data::City;

    #[test]
    fn overlay_draws_city_dot_on_rgba() {
        let center = LatLon { lat: 35.0, lon: -97.0 };
        let vp = Viewport::new(center, 200, 200);
        let city = City {
            name: "X".into(),
            state: "OK".into(),
            lat: 35.0,
            lon: -97.0,
            population: 2_000_000,
        };
        let mut img = RenderedImage::new(200, 200);
        overlay_cities_rgba(&mut img, &[city], &vp).unwrap();
        let i = (100 * 200 + 100) * 4;
        assert_eq!(&img.data[i..i + 4], &[255, 255, 153, 255]);
    }
}
