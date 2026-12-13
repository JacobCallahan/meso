/*
 * Level-of-detail rules and styling shared by the Cairo and wgpu map renderers.
 *
 * Zoom levels: level 0 is fully zoomed in; each zoom-out button press
 * (a 1.5x zoom step) adds one level. See `Viewport::zoom_level`.
 */

use crate::viewport::Viewport;

/// Major roads are hidden at this level and above.
pub const ROADS_HIDDEN_LEVEL: f64 = 4.0;
/// Counties and lakes/rivers are hidden at this level and above.
pub const COUNTIES_HIDDEN_LEVEL: f64 = 7.0;

pub type Rgba = [f32; 4];

// Counties are drawn more prominently than roads.
pub const COUNTY_COLOR: Rgba = [0.75, 0.75, 0.75, 0.95];
pub const COUNTY_WIDTH: f64 = 1.1;
pub const STATE_COLOR: Rgba = [1.0, 1.0, 1.0, 1.0];
pub const STATE_WIDTH: f64 = 1.6;
pub const LAKE_COLOR: Rgba = [0.40, 0.60, 0.90, 0.85];
pub const LAKE_WIDTH: f64 = 1.0;
pub const ROAD_COLOR: Rgba = [0.45, 0.45, 0.45, 0.8];
pub const ROAD_WIDTH: f64 = 0.8;

/// Which line layers are drawn at the viewport's current zoom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerLod {
    pub counties: bool,
    pub lakes: bool,
    pub roads: bool,
}

impl LayerLod {
    /// `roads_enabled` is the user's road toggle; LOD can only hide roads further.
    pub fn for_viewport(viewport: &Viewport, roads_enabled: bool) -> Self {
        let level = viewport.zoom_level();
        LayerLod {
            counties: level < COUNTIES_HIDDEN_LEVEL,
            lakes: level < COUNTIES_HIDDEN_LEVEL,
            roads: roads_enabled && level < ROADS_HIDDEN_LEVEL,
        }
    }
}

/// City LOD: (minimum population, max labels, min label separation in px).
/// Smaller cities appear as the user zooms in.
pub fn city_lod_params(zoom: f64) -> (u32, usize, f64) {
    if zoom < 0.7 {
        (1_500_000, 20, 78.0)
    } else if zoom < 1.0 {
        (800_000, 30, 66.0)
    } else if zoom < 1.5 {
        (300_000, 55, 54.0)
    } else if zoom < 2.5 {
        (120_000, 90, 44.0)
    } else if zoom < 4.0 {
        (50_000, 140, 34.0)
    } else if zoom < 6.0 {
        (20_000, 220, 26.0)
    } else {
        (5_000, 320, 20.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewport::{Viewport, ZOOM_STEP};
    use meso_data::geo::latlon::LatLon;

    fn vp_at_level(level: f64) -> Viewport {
        let mut vp = Viewport::new(LatLon { lat: 35.0, lon: -97.0 }, 800, 600);
        vp.zoom = crate::viewport::MAX_ZOOM / ZOOM_STEP.powf(level);
        vp
    }

    #[test]
    fn roads_hide_at_level_5() {
        assert!(LayerLod::for_viewport(&vp_at_level(4.9), true).roads);
        assert!(!LayerLod::for_viewport(&vp_at_level(5.0), true).roads);
        assert!(!LayerLod::for_viewport(&vp_at_level(0.0), false).roads);
    }

    #[test]
    fn counties_and_lakes_hide_at_level_7() {
        let lod = LayerLod::for_viewport(&vp_at_level(6.9), true);
        assert!(lod.counties && lod.lakes);
        let lod = LayerLod::for_viewport(&vp_at_level(7.0), true);
        assert!(!lod.counties && !lod.lakes);
    }
}
