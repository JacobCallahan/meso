use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use meso_data::{
    map_data::{GeoSegment, MapData},
    models::refs::{self, boundaries::BoundaryLayer, GridInfo, Guidance, RefsFrame, RefsRun},
};
use meso_render::{refs as render, RenderedImage};
use reqwest::Client;

use crate::refs_products::{LayerKind, Product, Source};

const GUIDANCE_DISPLAY_FACTOR: usize = 6;

#[derive(Clone)]
pub struct Options {
    pub member: usize,
    pub layers: Vec<bool>,
    pub terrain: bool,
    pub roads: bool,
    pub cwa: bool,
    pub artcc: bool,
    pub convective: bool,
    pub fire: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            member: 0,
            layers: Vec::new(),
            terrain: true,
            roads: false,
            cwa: false,
            artcc: false,
            convective: false,
            fire: false,
        }
    }
}

pub struct Prepared {
    client: Client,
    run: Arc<RefsRun>,
    source: Arc<RefsRun>,
    pub product: &'static Product,
    pub options: Options,
    pub times: usize,
    pub valid_times: Vec<DateTime<Utc>>,
    pub members: Vec<String>,
    grid: GridInfo,
    background: RenderedImage,
    cwa: Vec<GeoSegment>,
    artcc: Vec<GeoSegment>,
    warnings: Vec<String>,
}

pub struct Frame {
    pub image: RenderedImage,
    pub data: RefsFrame,
    pub warnings: Vec<String>,
}

impl Prepared {
    pub async fn new(
        product: &'static Product,
        options: Options,
        run: Option<Arc<RefsRun>>,
        refresh: bool,
    ) -> Result<Self> {
        let client = meso_data::http::wx_client();
        let run = match run {
            Some(run) if !refresh => run,
            _ => Arc::new(RefsRun::discover(&client, Utc::now(), refresh).await?),
        };
        let source = match product.source {
            Source::Ensemble => Arc::clone(&run),
            Source::Thunder => Arc::new(run.guidance(&client, Guidance::Thunder1Hour).await?),
            Source::Grefs4Hour => Arc::new(run.guidance(&client, Guidance::Grefs4Hour).await?),
        };
        let info = source.field_info(product.field)?;
        let mut valid_times = Vec::with_capacity(info.time_count);
        for index in 0..info.time_count {
            match source.frame_time(&client, product.field, index).await {
                Ok(time) => valid_times.push(time),
                Err(_) => {
                    valid_times.clear();
                    break;
                }
            }
        }
        let members = if product.member {
            let names = source.member_names(&client).await?;
            anyhow::ensure!(
                info.member_count == Some(names.len()) && options.member < names.len(),
                "REFS member metadata does not match the field"
            );
            names
        } else {
            anyhow::ensure!(info.member_count.is_none(), "unexpected member field");
            Vec::new()
        };
        let mut warnings = Vec::new();
        let terrain = if options.terrain {
            match refs::terrain(&client, refresh).await {
                Ok(terrain) => Some(terrain),
                Err(error) => {
                    warnings.push(format!("Terrain unavailable: {error:#}"));
                    None
                }
            }
        } else {
            None
        };
        let mut boundary = |name: &str, result: Result<Vec<GeoSegment>>| match result {
            Ok(data) => data,
            Err(error) => {
                warnings.push(format!("{name} unavailable: {error:#}"));
                Vec::new()
            }
        };
        let cwa = if options.cwa {
            boundary(
                "NWS CWA",
                refs::boundaries::fetch(&client, BoundaryLayer::Cwa).await,
            )
        } else {
            Vec::new()
        };
        let artcc = if options.artcc {
            boundary(
                "FAA ARTCC",
                refs::boundaries::fetch(&client, BoundaryLayer::Artcc).await,
            )
        } else {
            Vec::new()
        };
        let mut grid = source.grid_info()?;
        if !matches!(product.source, Source::Ensemble) {
            grid.width = (grid.width - 1)
                .checked_mul(GUIDANCE_DISPLAY_FACTOR)
                .and_then(|n| n.checked_add(1))
                .context("REFS grid size overflow")?;
            grid.height = (grid.height - 1)
                .checked_mul(GUIDANCE_DISPLAY_FACTOR)
                .and_then(|n| n.checked_add(1))
                .context("REFS grid size overflow")?;
            grid.projection = grid.projection.subdivided(GUIDANCE_DISPLAY_FACTOR).unwrap();
        }
        anyhow::ensure!(
            grid.width
                .checked_mul(grid.height)
                .is_some_and(|size| size <= 8 * 1024 * 1024),
            "REFS display grid too large"
        );
        let background = if let Some(terrain) = &terrain {
            render::terrain_background(
                terrain,
                &grid,
                &[
                    render::ColorStop {
                        value: 1.0,
                        rgb: [156, 208, 155],
                    },
                    render::ColorStop {
                        value: 2000.0,
                        rgb: [238, 218, 130],
                    },
                    render::ColorStop {
                        value: 4000.0,
                        rgb: [170, 110, 75],
                    },
                    render::ColorStop {
                        value: 8000.0,
                        rgb: [110, 110, 110],
                    },
                    render::ColorStop {
                        value: 12800.0,
                        rgb: [25, 25, 25],
                    },
                ],
                0.3,
            )?
        } else {
            let mut image = RenderedImage::new(grid.width as u32, grid.height as u32);
            image.data.fill(255);
            image
        };
        Ok(Self {
            client,
            run,
            source,
            product,
            options,
            times: info.time_count,
            valid_times,
            members,
            grid,
            background,
            cwa,
            artcc,
            warnings,
        })
    }

    pub fn run(&self) -> Arc<RefsRun> {
        Arc::clone(&self.run)
    }

    pub fn source_name(&self) -> &str {
        &self.source.source
    }

    pub fn array_count(&self) -> usize {
        self.run.array_count()
    }

    pub async fn frame(&self, index: usize) -> Result<Frame> {
        let member = self.product.member.then_some(self.options.member);
        let mut base = self
            .source
            .frame(&self.client, self.product.field, index, member)
            .await?;
        if self.product.multiplier != 1.0 {
            for value in &mut base.values {
                *value *= self.product.multiplier;
            }
        }
        if !matches!(self.product.source, Source::Ensemble) {
            base = render::subdivide(&base, GUIDANCE_DISPLAY_FACTOR)?;
        }
        let grid = self.grid;
        let mut image = self.background.clone();
        render::overlay_binned(&mut image, &base, &base, self.product.colors, 0.9)?;
        let mut warnings = self.warnings.clone();
        for (i, layer) in self.product.layers.iter().enumerate() {
            if !self.options.layers.get(i).copied().unwrap_or(layer.enabled) {
                continue;
            }
            let result = async {
                let layer_data = if layer.field == self.product.field {
                    None
                } else {
                    Some(self.aligned(layer.field, &base).await?)
                };
                let field = layer_data.as_ref().unwrap_or(&base);
                match layer.kind {
                    LayerKind::Mask { threshold, color } => {
                        render::threshold_mask(&mut image, &base, field, threshold, color)?;
                    }
                    LayerKind::Contours {
                        levels,
                        color,
                        label_multiplier,
                    } => {
                        render::contours(
                            &mut image,
                            &base,
                            field,
                            levels,
                            color,
                            1.5,
                            label_multiplier,
                        )?;
                    }
                    LayerKind::Vectors { north } => {
                        anyhow::ensure!(
                            self.run.grid_info()?.projection == base.projection,
                            "REFS vector reference grid does not match"
                        );
                        let north = self.aligned(north, &base).await?;
                        render::vectors(
                            &mut image,
                            &base,
                            field,
                            &north,
                            256,
                            [0.0, 0.0, 0.0, 1.0],
                        )?;
                    }
                }
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(error) = result {
                warnings.push(format!("{} unavailable: {error:#}", layer.label));
            }
        }
        static MAP: OnceLock<MapData> = OnceLock::new();
        let map = MAP.get_or_init(MapData::load);
        render::boundaries(
            &mut image,
            &grid.projection,
            &map.states,
            [0.2, 0.2, 0.2, 1.0],
            1.0,
        )?;
        if self.options.roads {
            render::boundaries(
                &mut image,
                &grid.projection,
                &map.roads_major,
                [0.0, 0.0, 0.8, 0.8],
                1.0,
            )?;
        }
        render::boundaries(
            &mut image,
            &grid.projection,
            &self.cwa,
            [0.0, 0.0, 0.0, 1.0],
            1.5,
        )?;
        render::boundaries(
            &mut image,
            &grid.projection,
            &self.artcc,
            [0.0, 0.0, 0.0, 1.0],
            1.5,
        )?;
        for (enabled, kind, name) in [
            (
                self.options.convective,
                refs::outlook::OutlookKind::Convective,
                "Convective outlook",
            ),
            (
                self.options.fire,
                refs::outlook::OutlookKind::Fire,
                "Fire outlook",
            ),
        ] {
            if enabled {
                match refs::outlook::for_time(
                    &self.client,
                    kind,
                    base.valid_time,
                    self.run.initialization,
                )
                .await
                {
                    Ok(Some(outlook)) => {
                        for area in outlook.areas {
                            let color = parse_color(&area.stroke)?;
                            render::boundaries(
                                &mut image,
                                &grid.projection,
                                &area.segments,
                                color,
                                2.0,
                            )?;
                            if let Some(first) = area.segments.first() {
                                render::boundary_label(
                                    &mut image,
                                    &grid.projection,
                                    &meso_data::geo::latlon::LatLon::new(
                                        first.lat1 as f64,
                                        first.lon1 as f64,
                                    ),
                                    &area.label,
                                    color,
                                )?;
                            }
                        }
                    }
                    Ok(None) => warnings.push(format!("{name} unavailable for this valid time")),
                    Err(error) => warnings.push(format!("{name} unavailable: {error:#}")),
                }
            }
        }
        Ok(Frame {
            image,
            data: base,
            warnings,
        })
    }

    async fn aligned(&self, name: &str, base: &RefsFrame) -> Result<RefsFrame> {
        let index = self
            .run
            .index_at(&self.client, name, base.valid_time)
            .await?
            .with_context(|| format!("{name} has no frame at {}", base.valid_time))?;
        let frame = self.run.frame(&self.client, name, index, None).await?;
        if frame.width == base.width
            && frame.height == base.height
            && frame.projection == base.projection
        {
            Ok(frame)
        } else {
            render::reproject(
                &frame,
                &refs::GridInfo {
                    width: base.width,
                    height: base.height,
                    projection: base.projection,
                },
            )
        }
    }
}

fn parse_color(hex: &str) -> Result<[f64; 4]> {
    let hex = hex.strip_prefix('#').context("invalid outlook color")?;
    anyhow::ensure!(hex.len() == 6 && hex.is_ascii(), "invalid outlook color");
    Ok([
        u8::from_str_radix(&hex[0..2], 16)? as f64 / 255.0,
        u8::from_str_radix(&hex[2..4], 16)? as f64 / 255.0,
        u8::from_str_radix(&hex[4..6], 16)? as f64 / 255.0,
        1.0,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn outlook_colors_require_valid_hex() {
        assert_eq!(
            parse_color("#ff8000").unwrap(),
            [1.0, 128.0 / 255.0, 0.0, 1.0]
        );
        assert!(parse_color("#ffzz00").is_err());
        assert!(parse_color("ééé").is_err());
    }

    #[tokio::test]
    #[ignore = "requires live SPC REFS data"]
    async fn live_guidance_uses_interpolated_display_grid() {
        let client = meso_data::http::wx_client();
        let run = Arc::new(RefsRun::discover(&client, Utc::now(), false).await.unwrap());
        for id in ["thunder", "grefs_tor4"] {
            let product = crate::refs_products::product(id).unwrap();
            let options = Options {
                terrain: false,
                layers: product.layers.iter().map(|layer| layer.enabled).collect(),
                ..Options::default()
            };
            let prepared = Prepared::new(product, options, Some(Arc::clone(&run)), false)
                .await
                .unwrap();
            let native = prepared.source.grid_info().unwrap();
            let frame = prepared.frame(0).await.unwrap();
            assert_eq!(
                frame.data.width,
                (native.width - 1) * GUIDANCE_DISPLAY_FACTOR + 1
            );
            assert_eq!(frame.image.width as usize, frame.data.width);
            assert!(frame.data.values.iter().any(|v| v.is_finite()));
            assert!(frame.warnings.is_empty(), "{:?}", frame.warnings);
        }
    }

    #[tokio::test]
    #[ignore = "requires live SPC REFS data"]
    async fn live_catalog_renders_each_product() {
        let client = meso_data::http::wx_client();
        let now = Utc.with_ymd_and_hms(2026, 12, 13, 23, 0, 0).unwrap();
        let run = Arc::new(RefsRun::discover(&client, now, false).await.unwrap());
        for category in crate::refs_products::CATEGORIES {
            for product in category.products {
                let options = Options {
                    terrain: false,
                    layers: product.layers.iter().map(|layer| layer.enabled).collect(),
                    ..Options::default()
                };
                let prepared = Prepared::new(product, options, Some(Arc::clone(&run)), false)
                    .await
                    .unwrap_or_else(|e| panic!("{} metadata: {e:#}", product.id));
                let frame = prepared
                    .frame(0)
                    .await
                    .unwrap_or_else(|e| panic!("{} frame: {e:#}", product.id));
                assert_eq!(frame.image.width as usize, frame.data.width);
                assert_eq!(frame.image.height as usize, frame.data.height);
                assert!(
                    frame.data.values.iter().any(|v| v.is_finite()),
                    "{}",
                    product.id
                );
                assert!(
                    frame.warnings.is_empty(),
                    "{}: {:?}",
                    product.id,
                    frame.warnings
                );
            }
        }
    }
}
