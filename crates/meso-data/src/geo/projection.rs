use crate::geo::latlon::LatLon;

/// Convert a geographic lat/lon to Mercator screen pixel coordinates.
///
/// This is a direct port of `genMercator` from wX's JNI C code, used to
/// transform lat/lon overlay points (warnings, fronts, cities, etc.) into
/// the same coordinate space as the radar radial geometry.
///
/// * `center_x` / `center_y` — radar site lat/lon (center of projection)
/// * `x_img` / `y_img`       — pixel center of the image (e.g. 500.0 for a 1000-pixel canvas)
/// * `scale`                  — pixels per degree of latitude at the center lat (one_degree_scale_factor)
pub fn latlon_to_screen(
    point: &LatLon,
    center: &LatLon,
    x_img: f32,
    y_img: f32,
    scale: f32,
) -> (f32, f32) {
    let x = x_img + (point.lon - center.lon) as f32 * scale;
    let y = y_img - (point.lat - center.lat) as f32 * scale;
    (x, y)
}

/// Compute the `scale` (pixels per degree) for a given canvas height and zoom level.
///
/// `zoom` is expressed as degrees of latitude visible on screen (e.g. 4.0 means
/// the canvas spans 4 degrees of latitude total). A smaller zoom = more zoomed in.
pub fn compute_scale(canvas_height_px: f32, zoom_lat_degrees: f32) -> f32 {
    canvas_height_px / zoom_lat_degrees
}

/// Convert a (lat, lon) into the radial geometry coordinate space used by the
/// radar rendering engine.  Returns `(x, y)` in the same float range as the
/// vertex buffer produced by `generate_radial_geometry`.
///
/// This matches the Mercator projection used in `OglBuffers` / `genMercator.c`.
/// The coordinate system is centered at (0,0) with ±1.0 being the canvas edge.
pub fn latlon_to_gl(point: &LatLon, center: &LatLon, scale: f32) -> (f32, f32) {
    let x = (point.lon - center.lon) as f32 * scale;
    let y = (point.lat - center.lat) as f32 * scale;
    (x, y)
}

/// A spherical Lambert grid with a single standard parallel.
///
/// Grid coordinates increase eastward and northward from the first point;
/// raster renderers need to flip the y coordinate for a top-left origin.
#[derive(Clone, Copy, PartialEq)]
pub struct LambertGrid {
    central_lon: f64,
    n: f64,
    rf: f64,
    origin_x: f64,
    origin_y: f64,
    dx: f64,
    dy: f64,
}

impl LambertGrid {
    pub fn new(
        origin: &LatLon,
        central_lon: f64,
        standard_parallel: f64,
        earth_radius: f64,
        dx: f64,
        dy: f64,
    ) -> Option<Self> {
        if !central_lon.is_finite()
            || !standard_parallel.is_finite()
            || standard_parallel.abs() >= 90.0
            || standard_parallel.abs() < f64::EPSILON
            || !earth_radius.is_finite()
            || earth_radius <= 0.0
            || !dx.is_finite()
            || dx <= 0.0
            || !dy.is_finite()
            || dy <= 0.0
        {
            return None;
        }
        let phi = standard_parallel.to_radians();
        let n = phi.sin();
        let rf =
            earth_radius * phi.cos() * (std::f64::consts::FRAC_PI_4 + phi / 2.0).tan().powf(n) / n;
        let mut grid = Self {
            central_lon,
            n,
            rf,
            origin_x: 0.0,
            origin_y: 0.0,
            dx,
            dy,
        };
        (grid.origin_x, grid.origin_y) = grid.project(origin)?;
        Some(grid)
    }

    fn project(&self, point: &LatLon) -> Option<(f64, f64)> {
        if !point.lat.is_finite() || point.lat.abs() >= 90.0 || !point.lon.is_finite() {
            return None;
        }
        let lon = (point.lon - self.central_lon + 180.0).rem_euclid(360.0) - 180.0;
        let theta = self.n * lon.to_radians();
        let rho = self.rf
            / (std::f64::consts::FRAC_PI_4 + point.lat.to_radians() / 2.0)
                .tan()
                .powf(self.n);
        let result = (rho * theta.sin(), -rho * theta.cos());
        (result.0.is_finite() && result.1.is_finite()).then_some(result)
    }

    pub fn grid_point(&self, point: &LatLon) -> Option<(f64, f64)> {
        let (x, y) = self.project(point)?;
        Some(((x - self.origin_x) / self.dx, (y - self.origin_y) / self.dy))
    }

    pub fn subdivided(self, factor: usize) -> Option<Self> {
        if factor == 0 {
            return None;
        }
        Some(Self {
            dx: self.dx / factor as f64,
            dy: self.dy / factor as f64,
            ..self
        })
    }

    pub fn latlon_at(&self, x: f64, y: f64) -> Option<LatLon> {
        let px = self.origin_x + x * self.dx;
        let py = self.origin_y + y * self.dy;
        let sign = self.n.signum();
        let rho = sign * px.hypot(py);
        if !rho.is_finite() || rho == 0.0 {
            return None;
        }
        let theta = (sign * px).atan2(-sign * py);
        let lat = (2.0 * (self.rf / rho).powf(1.0 / self.n).atan() - std::f64::consts::FRAC_PI_2)
            .to_degrees();
        let lon = self.central_lon + (theta / self.n).to_degrees();
        (lat.is_finite() && lon.is_finite())
            .then(|| LatLon::new(lat, (lon + 180.0).rem_euclid(360.0) - 180.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::latlon::LatLon;

    const CENTER: LatLon = LatLon {
        lat: 35.0,
        lon: -97.0,
    };

    #[test]
    fn latlon_to_screen_center_maps_to_image_center() {
        let (x, y) = latlon_to_screen(&CENTER, &CENTER, 500.0, 500.0, 100.0);
        assert!((x - 500.0).abs() < 0.001, "x={x}");
        assert!((y - 500.0).abs() < 0.001, "y={y}");
    }

    #[test]
    fn latlon_to_screen_point_north_has_smaller_y() {
        let north = LatLon::new(CENTER.lat + 1.0, CENTER.lon);
        let (_, y) = latlon_to_screen(&north, &CENTER, 500.0, 500.0, 100.0);
        // Screen y increases downward; north → smaller y value.
        assert!(
            y < 500.0,
            "point north of center should have y < 500.0, got {y}"
        );
    }

    #[test]
    fn latlon_to_screen_point_east_has_larger_x() {
        let east = LatLon::new(CENTER.lat, CENTER.lon + 1.0);
        let (x, _) = latlon_to_screen(&east, &CENTER, 500.0, 500.0, 100.0);
        assert!(
            x > 500.0,
            "point east of center should have x > 500.0, got {x}"
        );
    }

    #[test]
    fn compute_scale_pixels_per_degree() {
        // 1000 px canvas / 10° zoom = 100 px per degree.
        let scale = compute_scale(1000.0, 10.0);
        assert!((scale - 100.0).abs() < 0.001, "scale={scale}");
    }

    #[test]
    fn compute_scale_zoomed_in_gives_larger_value() {
        let wide = compute_scale(1000.0, 20.0);
        let narrow = compute_scale(1000.0, 4.0);
        assert!(narrow > wide, "smaller zoom window → larger px/degree");
    }

    #[test]
    fn latlon_to_gl_center_is_origin() {
        let (x, y) = latlon_to_gl(&CENTER, &CENTER, 100.0);
        assert!(x.abs() < 0.001 && y.abs() < 0.001);
    }

    #[test]
    fn latlon_to_gl_north_positive_y() {
        let north = LatLon::new(CENTER.lat + 1.0, CENTER.lon);
        let (_, y) = latlon_to_gl(&north, &CENTER, 100.0);
        assert!(
            y > 0.0,
            "north of center should have positive y in GL space"
        );
    }

    #[test]
    fn lambert_matches_spc_refs_grid_coordinates() {
        let origin = LatLon::new(21.138123, -122.719528);
        let grid = LambertGrid::new(&origin, -97.5, 38.5, 6_371_229.0, 3000.0, 3000.0).unwrap();
        for (lat, lon, expected_x, expected_y) in [
            (21.138123, -122.719528, 0.0, 0.0),
            (24.364575589254695, -97.5049883644447, 899.0, 0.0),
            (38.49724665100054, -97.505976691042, 899.0, 529.0),
            (47.84219502248866, -60.9171927718378, 1798.0, 1058.0),
        ] {
            let (x, y) = grid.grid_point(&LatLon::new(lat, lon)).unwrap();
            assert!((x - expected_x).abs() < 0.001, "x={x}");
            assert!((y - expected_y).abs() < 0.001, "y={y}");
            let point = grid.latlon_at(expected_x, expected_y).unwrap();
            assert!((point.lat - lat).abs() < 0.00001);
            assert!((point.lon - lon).abs() < 0.00001);
        }
    }

    #[test]
    fn lambert_rejects_invalid_coordinates_and_spacing() {
        let origin = LatLon::new(21.0, -123.0);
        assert!(LambertGrid::new(&origin, -97.5, 38.5, 6_371_229.0, 0.0, 3000.0).is_none());
        let grid = LambertGrid::new(&origin, -97.5, 38.5, 6_371_229.0, 3000.0, 3000.0).unwrap();
        assert!(grid.grid_point(&LatLon::new(f64::NAN, 0.0)).is_none());
        assert!(grid.grid_point(&LatLon::new(90.0, 0.0)).is_none());
    }
}
