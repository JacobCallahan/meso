use anyhow::{bail, Context, Result};
use chrono::{TimeZone, Utc};
use meso_data::geo::sites;
use meso_data::http::wx_client;
use meso_data::radar::download::RadarDownloader;
use meso_data::radar::level2::{self, Level2Moment, Level2MomentRadial, Level2Moments};
use safetensors::tensor::{serialize, Dtype, TensorView};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::task::JoinSet;

const GRID_SIDE: usize = 512;
const CELL_KM: f32 = 1.0;
const MAX_RADIAL_GAP_DEG: f32 = 2.0;
const MOMENTS: [Level2Moment; 4] = [
    Level2Moment::Reflectivity,
    Level2Moment::Velocity,
    Level2Moment::DifferentialReflectivity,
    Level2Moment::CorrelationCoefficient,
];

#[derive(Serialize)]
struct ScenarioMetadata<'a> {
    schema_version: u32,
    site_id: &'a str,
    spatial: SpatialMetadata,
    temporal: TemporalMetadata,
    meteorology: MeteorologyMetadata<'a>,
    channels: BTreeMap<&'static str, &'static str>,
    valid_mask_semantics: &'static str,
}

#[derive(Serialize)]
struct SpatialMetadata {
    resolution_km_per_px: f32,
    dimensions: [usize; 2],
    projection: &'static str,
    origin_lat_lon: [f64; 2],
    bounding_box: [f64; 4],
}

#[derive(Serialize)]
struct TemporalMetadata {
    start_time_utc: String,
    frame_interval_sec: i64,
    total_frames: usize,
    frame_times_utc: Vec<String>,
    missing_frame_indices: Vec<usize>,
}

#[derive(Serialize)]
struct MeteorologyMetadata<'a> {
    regime_tag: &'a str,
    description: &'a str,
    coverage_pct_above_5dbz: f32,
    coverage_pct_above_30dbz: f32,
    coverage_pct_above_50dbz: f32,
}

struct GriddedMoment {
    values: Vec<f32>,
    mask: Vec<u8>,
}

/// Granular export stage reported through `export_site_scenario`'s callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportProgress {
    Listing,
    /// Scans found; total is the number that will be fetched.
    Found { total: usize },
    Downloaded { done: usize, total: usize },
    Decoded { done: usize, total: usize },
    Writing { frames: usize },
}

impl std::fmt::Display for ExportProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Listing => write!(f, "Listing available Level 2 scans…"),
            Self::Found { total } => write!(f, "Found {total} scans, starting downloads…"),
            Self::Downloaded { done, total } => write!(f, "Downloaded {done}/{total} scans"),
            Self::Decoded { done, total } => write!(f, "Decoded {done}/{total} scans"),
            Self::Writing { frames } => {
                write!(f, "Rasterizing and writing {frames} frames to disk…")
            }
        }
    }
}

/// Download the newest `frame_count` (30-36) complete Level 2 scans for `site`
/// and write them as a scenario, reporting each stage via `on_progress`.
pub async fn export_site_scenario(
    site: &str,
    regime_tag: &str,
    frame_count: usize,
    scenarios_dir: &Path,
    description: &str,
    on_progress: impl Fn(ExportProgress) + Send + Sync + 'static,
) -> Result<PathBuf> {
    let site = site.to_ascii_uppercase();
    anyhow::ensure!(
        (30..=36).contains(&frame_count),
        "FRAME_COUNT must be between 30 and 36"
    );
    let on_progress = Arc::new(on_progress);
    on_progress(ExportProgress::Listing);
    let downloader = RadarDownloader::new(wx_client());
    let filenames = downloader
        .level2_filenames_for_animation(&site, frame_count)
        .await?;
    anyhow::ensure!(
        filenames.len() >= 30,
        "Only {} complete scans are available; need at least 30",
        filenames.len()
    );

    let total = filenames.len();
    on_progress(ExportProgress::Found { total });
    let downloaded = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let decoded = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let base_url = RadarDownloader::level2_dir_url(&site);
    let semaphore = Arc::new(tokio::sync::Semaphore::new(4));
    let mut tasks = JoinSet::new();
    for (index, filename) in filenames.into_iter().enumerate() {
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .context("download semaphore closed")?;
        let downloader = downloader.clone();
        let url = format!("{base_url}{filename}");
        let (on_progress, downloaded, decoded) =
            (on_progress.clone(), downloaded.clone(), decoded.clone());
        tasks.spawn(async move {
            let _permit = permit;
            let bytes = downloader.fetch_level2_full_decompressed(&url).await?;
            let done = downloaded.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            on_progress(ExportProgress::Downloaded { done, total });
            let moments = tokio::task::spawn_blocking(move || level2::decode_moments(&bytes))
                .await
                .context("Level 2 decoder task failed")??;
            let done = decoded.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            on_progress(ExportProgress::Decoded { done, total });
            Ok::<_, anyhow::Error>((index, moments))
        });
    }

    let mut indexed = Vec::with_capacity(frame_count);
    while let Some(task) = tasks.join_next().await {
        indexed.push(task.context("Level 2 download task failed")??);
    }
    indexed.sort_by_key(|(index, _)| *index);
    let frames: Vec<Level2Moments> = indexed.into_iter().map(|(_, frame)| frame).collect();
    on_progress(ExportProgress::Writing {
        frames: frames.len(),
    });
    let (dir, site, tag, desc) = (
        scenarios_dir.to_path_buf(),
        site,
        regime_tag.to_string(),
        description.to_string(),
    );
    tokio::task::spawn_blocking(move || write_scenario(&dir, &site, &tag, &desc, &frames))
        .await
        .context("scenario writer task failed")?
}

/// Write calibrated Level 2 volumes as a versioned, radar-centered scenario.
/// The destination is published by rename only after every tensor and the
/// metadata file have been written successfully.
pub fn write_scenario(
    output_root: &Path,
    site_id: &str,
    regime_tag: &str,
    description: &str,
    frames: &[Level2Moments],
) -> Result<PathBuf> {
    anyhow::ensure!((30..=36).contains(&frames.len()), "expected 30–36 frames");
    let site_id = site_id.to_ascii_uppercase();
    let site = sites::site_latlon(&site_id)
        .with_context(|| format!("unknown radar site: {site_id}"))?;
    let regime_tag = safe_component(regime_tag)?;
    let start_epoch = frame_epoch(&frames[0])?;
    let start = Utc
        .timestamp_opt(start_epoch, 0)
        .single()
        .context("invalid first frame timestamp")?;
    let timestamps = frames
        .iter()
        .map(frame_epoch)
        .collect::<Result<Vec<_>>>()?;
    anyhow::ensure!(
        timestamps.windows(2).all(|pair| pair[1] > pair[0]),
        "scenario scan timestamps must be strictly increasing"
    );
    let frame_indices = timeline_indices(&timestamps, 300);
    anyhow::ensure!(
        frame_indices.windows(2).all(|pair| pair[1] > pair[0]),
        "multiple scans map to the same five-minute timeline slot"
    );
    let scenario_name = format!(
        "{}_{}_{}",
        start.format("%Y-%m-%d"),
        site_id,
        regime_tag
    );
    std::fs::create_dir_all(output_root)?;
    let final_dir = output_root.join(&scenario_name);
    anyhow::ensure!(
        !final_dir.exists(),
        "scenario already exists: {}",
        final_dir.display()
    );
    let partial_dir = output_root.join(format!(".{scenario_name}.partial"));
    std::fs::create_dir(&partial_dir)
        .with_context(|| format!("create scenario staging directory {}", partial_dir.display()))?;

    let result = write_scenario_files(
        &partial_dir,
        &site_id,
        site.lat,
        site.lon,
        regime_tag.as_str(),
        description,
        start_epoch,
        &timestamps,
        &frame_indices,
        frames,
    );
    if let Err(error) = result {
        return Err(error.context(format!(
            "scenario export incomplete; staging data remains at {}",
            partial_dir.display()
        )));
    }
    std::fs::rename(&partial_dir, &final_dir)
        .with_context(|| format!("publish scenario {}", final_dir.display()))?;
    Ok(final_dir)
}

fn write_scenario_files(
    dir: &Path,
    site_id: &str,
    lat: f64,
    lon: f64,
    regime_tag: &str,
    description: &str,
    start_epoch: i64,
    timestamps: &[i64],
    frame_indices: &[usize],
    frames: &[Level2Moments],
) -> Result<()> {
    anyhow::ensure!(
        timestamps.len() == frames.len() && frame_indices.len() == frames.len(),
        "scenario timestamp and frame index counts must match"
    );
    let mut coverage = vec![0u8; GRID_SIDE * GRID_SIDE];
    let mut reflectivity_stats = [0usize; 3];
    let mut reflectivity_valid = 0usize;

    for (frame_index, frame) in frames.iter().enumerate() {
        let frame_dir = dir
            .join("frames")
            .join(format!("frame_{:03}", frame_indices[frame_index]));
        std::fs::create_dir_all(&frame_dir)?;

        for moment in MOMENTS {
            let radials = frame
                .radials
                .get(&moment)
                .with_context(|| format!("frame {frame_index} is missing {moment:?}"))?;
            let grid = rasterize(radials)?;
            for (dst, valid) in coverage.iter_mut().zip(&grid.mask) {
                *dst |= *valid;
            }
            if moment == Level2Moment::Reflectivity {
                for (&value, &valid) in grid.values.iter().zip(&grid.mask) {
                    if valid == 0 {
                        continue;
                    }
                    reflectivity_valid += 1;
                    for (i, threshold) in [5.0, 30.0, 50.0].into_iter().enumerate() {
                        if value > threshold {
                            reflectivity_stats[i] += 1;
                        }
                    }
                }
            }
            write_tensor_file(
                &frame_dir.join(moment_file_name(moment)),
                &grid.values,
                &grid.mask,
            )?;
        }
    }

    write_mask_file(&dir.join("valid_mask.safetensors"), &coverage)?;
    let coverage_pct = |count: usize| {
        if reflectivity_valid == 0 {
            0.0
        } else {
            100.0 * count as f32 / reflectivity_valid as f32
        }
    };
    let half_width_deg = (GRID_SIDE as f64 * CELL_KM as f64 / 2.0) / 111.32;
    let half_lon_deg = half_width_deg / lat.to_radians().cos().abs().max(0.01);
    let metadata = ScenarioMetadata {
        schema_version: 1,
        site_id,
        spatial: SpatialMetadata {
            resolution_km_per_px: CELL_KM,
            dimensions: [GRID_SIDE, GRID_SIDE],
            projection: "local radar-centered azimuthal equidistant approximation",
            origin_lat_lon: [lat, lon],
            bounding_box: [
                lat - half_width_deg,
                lon - half_lon_deg,
                lat + half_width_deg,
                lon + half_lon_deg,
            ],
        },
        temporal: TemporalMetadata {
            start_time_utc: Utc
                .timestamp_opt(start_epoch, 0)
                .single()
                .context("invalid scenario timestamp")?
                .to_rfc3339(),
            frame_interval_sec: 300,
            total_frames: frames.len(),
            frame_times_utc: timestamps
                .iter()
                .map(|&timestamp| {
                    Utc.timestamp_opt(timestamp, 0)
                        .single()
                        .context("invalid frame timestamp")
                        .map(|time| time.to_rfc3339())
                })
                .collect::<Result<Vec<_>>>()?,
            missing_frame_indices: missing_frame_indices(frame_indices),
        },
        meteorology: MeteorologyMetadata {
            regime_tag,
            description,
            coverage_pct_above_5dbz: coverage_pct(reflectivity_stats[0]),
            coverage_pct_above_30dbz: coverage_pct(reflectivity_stats[1]),
            coverage_pct_above_50dbz: coverage_pct(reflectivity_stats[2]),
        },
        channels: BTreeMap::from([
            ("reflectivity", "dBZ"),
            ("velocity", "knots"),
            ("zdr", "dB"),
            ("cc", "ratio"),
        ]),
        valid_mask_semantics: "union of valid gates across frames and moments",
    };
    std::fs::write(dir.join("metadata.json"), serde_json::to_vec_pretty(&metadata)?)?;
    Ok(())
}

fn rasterize(radials: &[Level2MomentRadial]) -> Result<GriddedMoment> {
    anyhow::ensure!(!radials.is_empty(), "moment has no radials");
    let lowest_elevation = radials
        .iter()
        .map(|radial| radial.elevation_num)
        .min()
        .context("moment has no elevation data")?;
    let mut scan: Vec<_> = radials
        .iter()
        .filter(|radial| radial.elevation_num == lowest_elevation)
        .collect();
    scan.sort_by(|a, b| a.azimuth_deg.total_cmp(&b.azimuth_deg));
    anyhow::ensure!(scan.len() > 1, "moment has insufficient radial coverage");

    let mut values = vec![0.0; GRID_SIDE * GRID_SIDE];
    let mut mask = vec![0u8; GRID_SIDE * GRID_SIDE];
    for row in 0..GRID_SIDE {
        let y_km = ((GRID_SIDE - 1) as f32 / 2.0 - row as f32) * CELL_KM;
        for col in 0..GRID_SIDE {
            let x_km = (col as f32 - (GRID_SIDE - 1) as f32 / 2.0) * CELL_KM;
            let range_m = (x_km.hypot(y_km) * 1000.0) as f32;
            let azimuth = x_km.atan2(y_km).to_degrees().rem_euclid(360.0);
            let radial_index = nearest_radial(&scan, azimuth);
            let radial = scan[radial_index];
            let max_gap = angular_gap(&scan, radial_index);
            let delta = angular_distance(radial.azimuth_deg, azimuth);
            if delta > max_gap.min(MAX_RADIAL_GAP_DEG) {
                continue;
            }
            let gate = ((range_m - radial.first_gate_m) / radial.gate_spacing_m).round();
            if gate < 0.0 || gate >= radial.values.len() as f32 {
                continue;
            }
            let Some(value) = radial.values[gate as usize] else {
                continue;
            };
            let index = row * GRID_SIDE + col;
            values[index] = value;
            mask[index] = 1;
        }
    }
    Ok(GriddedMoment { values, mask })
}

fn nearest_radial(radials: &[&Level2MomentRadial], azimuth: f32) -> usize {
    let next = radials.partition_point(|radial| radial.azimuth_deg < azimuth) % radials.len();
    let prev = (next + radials.len() - 1) % radials.len();
    if angular_distance(radials[prev].azimuth_deg, azimuth)
        <= angular_distance(radials[next].azimuth_deg, azimuth)
    {
        prev
    } else {
        next
    }
}

fn angular_gap(radials: &[&Level2MomentRadial], index: usize) -> f32 {
    let current = radials[index].azimuth_deg;
    let previous = radials[(index + radials.len() - 1) % radials.len()].azimuth_deg;
    let next = radials[(index + 1) % radials.len()].azimuth_deg;
    angular_distance(previous, current)
        .max(angular_distance(current, next))
        .max(0.0)
        * 0.5
}

fn angular_distance(a: f32, b: f32) -> f32 {
    (a - b).abs().min(360.0 - (a - b).abs())
}

fn write_tensor_file(path: &Path, values: &[f32], mask: &[u8]) -> Result<()> {
    let tensors = [
        (
            "values",
            TensorView::new(Dtype::F32, vec![GRID_SIDE, GRID_SIDE], bytemuck::cast_slice(values))?,
        ),
        (
            "valid_mask",
            TensorView::new(Dtype::U8, vec![GRID_SIDE, GRID_SIDE], mask)?,
        ),
    ];
    write_safetensors(path, tensors)
}

fn write_mask_file(path: &Path, mask: &[u8]) -> Result<()> {
    let tensors = [(
        "valid_mask",
        TensorView::new(Dtype::U8, vec![GRID_SIDE, GRID_SIDE], mask)?,
    )];
    write_safetensors(path, tensors)
}

fn write_safetensors<'a>(
    path: &Path,
    tensors: impl IntoIterator<Item = (&'static str, TensorView<'a>)>,
) -> Result<()> {
    let bytes = serialize(tensors, &None)?;
    let temp_path = path.with_extension("safetensors.tmp");
    std::fs::write(&temp_path, bytes)?;
    std::fs::rename(temp_path, path)?;
    Ok(())
}

fn moment_file_name(moment: Level2Moment) -> &'static str {
    match moment {
        Level2Moment::Reflectivity => "reflectivity.safetensors",
        Level2Moment::Velocity => "velocity.safetensors",
        Level2Moment::DifferentialReflectivity => "zdr.safetensors",
        Level2Moment::CorrelationCoefficient => "cc.safetensors",
    }
}

fn frame_epoch(frame: &Level2Moments) -> Result<i64> {
    let radial = frame
        .radials
        .get(&Level2Moment::Reflectivity)
        .and_then(|radials| radials.first())
        .context("frame has no reflectivity timestamp")?;
    Ok((radial.julian_date as i64 - 1) * 86_400 + radial.millis as i64 / 1000)
}

fn timeline_indices(timestamps: &[i64], interval_secs: i64) -> Vec<usize> {
    let start = timestamps[0];
    timestamps
        .iter()
        .map(|&timestamp| ((timestamp - start) as f64 / interval_secs as f64).round() as usize)
        .collect()
}

fn missing_frame_indices(frame_indices: &[usize]) -> Vec<usize> {
    let mut missing = Vec::new();
    let mut expected = 0usize;
    for &frame_index in frame_indices {
        while expected < frame_index {
            missing.push(expected);
            expected += 1;
        }
        expected = frame_index + 1;
    }
    missing
}

fn safe_component(value: &str) -> Result<String> {
    let component: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let component = component.trim_matches('-');
    if component.is_empty() || component == "." || component == ".." {
        bail!("invalid empty regime tag");
    }
    Ok(component.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterize_keeps_negative_reflectivity_and_marks_missing_gates() {
        let radials: Vec<_> = (0..360)
            .map(|azimuth| Level2MomentRadial {
                azimuth_deg: azimuth as f32,
                elevation_num: 1,
                elevation_angle_deg: 0.5,
                julian_date: 20_000,
                millis: 60_000,
                first_gate_m: 0.0,
                gate_spacing_m: 1_000.0,
                values: vec![None, Some(-10.0), Some(40.0)],
            })
            .collect();
        let grid = rasterize(&radials).unwrap();
        let center_index = 255 * GRID_SIDE + 256;
        assert_eq!(grid.mask[center_index], 1);
        assert_eq!(grid.values[center_index], -10.0);
    }

    #[test]
    fn regime_tag_is_a_safe_filename_component() {
        assert_eq!(safe_component("Severe Weather / Test").unwrap(), "severe-weather---test");
        assert!(safe_component("../").is_err());
    }

    #[test]
    fn scan_gaps_remain_visible_in_the_export_timeline() {
        let indices = timeline_indices(&[0, 300, 900], 300);
        assert_eq!(indices, vec![0, 1, 3]);
        assert_eq!(missing_frame_indices(&indices), vec![2]);
    }

    #[test]
    fn writes_tensor_values_and_per_channel_mask() {
        let path = std::env::temp_dir().join(format!(
            "meso-nowcast-export-{}.safetensors",
            std::process::id()
        ));
        let values = vec![-32.0; GRID_SIDE * GRID_SIDE];
        let mask = vec![1u8; GRID_SIDE * GRID_SIDE];
        write_tensor_file(&path, &values, &mask).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let tensors = safetensors::SafeTensors::deserialize(&bytes).unwrap();
        assert_eq!(tensors.tensor("values").unwrap().dtype(), Dtype::F32);
        assert_eq!(tensors.tensor("values").unwrap().shape(), &[GRID_SIDE, GRID_SIDE]);
        assert_eq!(tensors.tensor("valid_mask").unwrap().dtype(), Dtype::U8);
        std::fs::remove_file(path).unwrap();
    }
}
