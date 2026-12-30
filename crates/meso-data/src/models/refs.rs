//! SPC REFS cycle discovery and Zarr v2 grid acquisition.

use std::{collections::HashSet, sync::Mutex, time::Duration};

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Timelike, Utc};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    cache::Cache,
    geo::{latlon::LatLon, projection::LambertGrid},
};

pub mod boundaries;
pub mod outlook;

const DATA_ROOT: &str = "https://www.spc.noaa.gov/exper/refs/data/";
const MAX_METADATA: usize = 4 * 1024 * 1024;
const MAX_CHUNK: usize = 32 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct ConsolidatedMetadata {
    metadata: std::collections::HashMap<String, Value>,
}

#[derive(Debug, Deserialize)]
struct Array {
    zarr_format: u8,
    shape: Vec<usize>,
    chunks: Vec<usize>,
    dtype: String,
    order: String,
    compressor: Option<Value>,
    filters: Option<Vec<Value>>,
    #[serde(default)]
    fill_value: Value,
    #[serde(default = "dot_separator")]
    dimension_separator: String,
}

fn dot_separator() -> String {
    ".".to_string()
}

#[derive(Debug, Deserialize)]
struct Attributes {
    #[serde(rename = "_ARRAY_DIMENSIONS")]
    dimensions: Vec<String>,
    #[serde(default)]
    units: String,
}

/// One discovered cycle. All fields fetched through it belong to the same run.
pub struct RefsRun {
    pub initialization: DateTime<Utc>,
    pub source: String,
    base: Url,
    metadata: ConsolidatedMetadata,
    refresh: bool,
    refreshed_chunks: Mutex<HashSet<String>>,
}

#[derive(Clone, Copy)]
pub enum Guidance {
    Grefs4Hour,
    Thunder1Hour,
}

pub struct FieldInfo {
    pub time_count: usize,
    pub member_count: Option<usize>,
    pub units: String,
}

#[derive(Clone, Copy, PartialEq)]
pub struct GridInfo {
    pub width: usize,
    pub height: usize,
    pub projection: LambertGrid,
}

pub struct Terrain {
    pub grid: GridInfo,
    pub values_m: Vec<f32>,
}

/// Read SPC's static terrain grid, stitching its spatial Zarr chunks.
pub async fn terrain(client: &Client, refresh: bool) -> Result<Terrain> {
    let base = Url::parse(&format!("{DATA_ROOT}hrrr_orog.zarr/"))?;
    let response = client
        .get(base.join(".zmetadata")?)
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .await?
        .error_for_status()?;
    let metadata = serde_json::from_slice(&read_limited(response, MAX_METADATA).await?)?;
    let source = RefsRun {
        initialization: Utc::now(),
        source: "hrrr_orog".to_string(),
        base,
        metadata,
        refresh,
        refreshed_chunks: Mutex::new(HashSet::new()),
    };
    let grid = source.grid_info()?;
    let (array, attrs) = source.array("orog")?;
    ensure!(
        attrs.dimensions == ["y", "x"]
            && attrs.units == "m"
            && array.shape == [grid.height, grid.width],
        "unsupported REFS terrain grid"
    );
    let count = grid
        .width
        .checked_mul(grid.height)
        .context("terrain size overflow")?;
    ensure!(count <= MAX_CHUNK / 4, "terrain grid too large");
    let rows = grid.height.div_ceil(array.chunks[0]);
    let cols = grid.width.div_ceil(array.chunks[1]);
    ensure!(
        rows.checked_mul(cols).is_some_and(|n| n <= 256),
        "too many terrain chunks"
    );
    let chunk_count = array.chunks[0]
        .checked_mul(array.chunks[1])
        .context("terrain chunk size overflow")?;
    let mut values_m = vec![f32::NAN; count];
    for cy in 0..rows {
        for cx in 0..cols {
            let bytes = source
                .chunk(client, "orog", &format!("{cy}.{cx}"), &array)
                .await?;
            let values = decode_values(&array, &bytes, chunk_count)?;
            let y0 = cy * array.chunks[0];
            let x0 = cx * array.chunks[1];
            let width = array.chunks[1].min(grid.width - x0);
            let height = array.chunks[0].min(grid.height - y0);
            for y in 0..height {
                let dst = (y0 + y) * grid.width + x0;
                let src = y * array.chunks[1];
                values_m[dst..dst + width].copy_from_slice(&values[src..src + width]);
            }
        }
    }
    Ok(Terrain { grid, values_m })
}

/// Decoded grid in Zarr row order, with the time from its coordinate array.
pub struct RefsFrame {
    pub width: usize,
    pub height: usize,
    pub projection: LambertGrid,
    pub values: Vec<f32>,
    pub initialization: DateTime<Utc>,
    pub valid_time: DateTime<Utc>,
    pub units: String,
}

impl RefsRun {
    /// Fetch metadata without caching, so refresh sees newly published fields.
    pub async fn discover(client: &Client, now: DateTime<Utc>, refresh: bool) -> Result<Self> {
        for cycle in candidate_cycles(now) {
            let base = Url::parse(&format!(
                "{DATA_ROOT}{}/refs-spc_{}.zarr/",
                cycle.format("%Y/%m/%d"),
                cycle.format("%Y%m%d_%H%M")
            ))?;
            let response = client
                .get(base.join(".zmetadata")?)
                .header(reqwest::header::CACHE_CONTROL, "no-cache")
                .send()
                .await
                .with_context(|| format!("fetch REFS metadata for {cycle}"))?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            let response = response.error_for_status()?;
            let bytes = read_limited(response, MAX_METADATA).await?;
            let metadata: ConsolidatedMetadata =
                serde_json::from_slice(&bytes).context("invalid REFS consolidated metadata")?;
            let run = Self {
                initialization: cycle,
                source: "refs-spc".to_string(),
                base,
                metadata,
                refresh,
                refreshed_chunks: Mutex::new(HashSet::new()),
            };
            if run.array("stp_fixed_mean").is_ok() {
                let probe = async {
                    run.check_initialization(client).await?;
                    run.frame(client, "stp_fixed_mean", 0, None).await?;
                    Ok::<_, anyhow::Error>(())
                }
                .await;
                match probe {
                    Ok(_) => return Ok(run),
                    Err(error)
                        if error
                            .downcast_ref::<reqwest::Error>()
                            .and_then(reqwest::Error::status)
                            == Some(StatusCode::NOT_FOUND) =>
                    {
                        continue;
                    }
                    Err(error) => return Err(error.context("probing latest REFS cycle")),
                }
            }
        }
        bail!("No usable SPC REFS cycle found in the last 48 hours")
    }

    /// Open guidance for this initialization without falling back to another cycle.
    pub async fn guidance(&self, client: &Client, guidance: Guidance) -> Result<Self> {
        let sources: &[&str] = match guidance {
            Guidance::Grefs4Hour => &["grefs-4hr", "grefs-tl-4hr"],
            Guidance::Thunder1Hour => &["refsct-1hr"],
        };
        for &source in sources {
            let base = Url::parse(&format!(
                "{DATA_ROOT}{}/{}_{}.zarr/",
                self.initialization.format("%Y/%m/%d"),
                source,
                self.initialization.format("%Y%m%d_%H%M")
            ))?;
            let response = client
                .get(base.join(".zmetadata")?)
                .header(reqwest::header::CACHE_CONTROL, "no-cache")
                .send()
                .await?;
            if response.status() == StatusCode::NOT_FOUND {
                continue;
            }
            let bytes = read_limited(response.error_for_status()?, MAX_METADATA).await?;
            let run = Self {
                initialization: self.initialization,
                source: source.to_string(),
                base,
                metadata: serde_json::from_slice(&bytes)
                    .context("invalid REFS guidance metadata")?,
                refresh: self.refresh,
                refreshed_chunks: Mutex::new(HashSet::new()),
            };
            run.check_initialization(client).await?;
            return Ok(run);
        }
        bail!("SPC guidance unavailable for cycle {}", self.initialization)
    }

    fn array(&self, name: &str) -> Result<(Array, Attributes)> {
        let find = |suffix: &str| {
            self.metadata
                .metadata
                .get(&format!("{name}/{suffix}"))
                .with_context(|| format!("REFS array {name} has no {suffix}"))
        };
        let array: Array = serde_json::from_value(find(".zarray")?.clone())?;
        let attrs: Attributes = serde_json::from_value(find(".zattrs")?.clone())?;
        validate_array(&array, &attrs)?;
        Ok((array, attrs))
    }

    async fn check_initialization(&self, client: &Client) -> Result<()> {
        let (array, attrs) = self.array("time")?;
        ensure!(
            attrs.dimensions.is_empty()
                && array.shape.is_empty()
                && array.dtype == "<i8"
                && attrs.units == "seconds since 1970-01-01",
            "unsupported REFS initialization coordinate"
        );
        let bytes = self.chunk(client, "time", "0", &array).await?;
        let seconds = i64::from_le_bytes(bytes.as_slice().try_into()?);
        ensure!(
            seconds == self.initialization.timestamp(),
            "REFS initialization does not match the requested cycle"
        );
        Ok(())
    }

    pub fn field_info(&self, name: &str) -> Result<FieldInfo> {
        let (array, attrs) = self.array(name)?;
        let time_count = attrs
            .dimensions
            .iter()
            .position(|dim| dim.starts_with("valid_time"))
            .map(|index| array.shape[index])
            .context("REFS field has no valid-time dimension")?;
        let member_count = attrs
            .dimensions
            .iter()
            .position(|dim| dim == "member")
            .map(|index| array.shape[index]);
        Ok(FieldInfo {
            time_count,
            member_count,
            units: attrs.units,
        })
    }

    pub fn array_count(&self) -> usize {
        self.metadata
            .metadata
            .keys()
            .filter(|key| key.ends_with("/.zarray"))
            .count()
    }

    pub async fn frame_time(
        &self,
        client: &Client,
        name: &str,
        index: usize,
    ) -> Result<DateTime<Utc>> {
        let (_, attrs) = self.array(name)?;
        let dimension = attrs
            .dimensions
            .iter()
            .find(|dim| dim.starts_with("valid_time"))
            .context("REFS field has no valid-time dimension")?;
        self.valid_time(client, dimension, index).await
    }

    /// Find a field's frame at an exact valid time; do not pair adjacent periods.
    pub async fn index_at(
        &self,
        client: &Client,
        name: &str,
        valid: DateTime<Utc>,
    ) -> Result<Option<usize>> {
        let mut start = 0;
        let mut end = self.field_info(name)?.time_count;
        while start < end {
            let middle = start + (end - start) / 2;
            match self.frame_time(client, name, middle).await?.cmp(&valid) {
                std::cmp::Ordering::Less => start = middle + 1,
                std::cmp::Ordering::Greater => end = middle,
                std::cmp::Ordering::Equal => return Ok(Some(middle)),
            }
        }
        Ok(None)
    }

    pub fn grid_info(&self) -> Result<GridInfo> {
        #[derive(Deserialize)]
        struct Grid {
            #[serde(rename = "GRIB_gridType")]
            kind: String,
            #[serde(rename = "GRIB_Nx")]
            width: usize,
            #[serde(rename = "GRIB_Ny")]
            height: usize,
            #[serde(rename = "GRIB_LoVInDegrees")]
            central_lon: f64,
            #[serde(rename = "GRIB_Latin1InDegrees")]
            parallel1: f64,
            #[serde(rename = "GRIB_Latin2InDegrees")]
            parallel2: f64,
            #[serde(rename = "GRIB_latitudeOfFirstGridPointInDegrees")]
            first_lat: f64,
            #[serde(rename = "GRIB_longitudeOfFirstGridPointInDegrees")]
            first_lon: f64,
            #[serde(rename = "GRIB_DxInMetres")]
            dx: f64,
            #[serde(rename = "GRIB_DyInMetres")]
            dy: f64,
        }
        let value = self
            .metadata
            .metadata
            .get(".zattrs")
            .context("missing REFS grid metadata")?;
        let grid: Grid = serde_json::from_value(value.clone())?;
        ensure!(
            grid.kind == "lambert" && grid.parallel1 == grid.parallel2,
            "unsupported REFS projection"
        );
        ensure!(
            grid.width > 0 && grid.height > 0,
            "invalid REFS grid dimensions"
        );
        let projection = LambertGrid::new(
            &LatLon::new(grid.first_lat, grid.first_lon),
            grid.central_lon,
            grid.parallel1,
            6_371_229.0,
            grid.dx,
            grid.dy,
        )
        .context("invalid REFS Lambert grid")?;
        Ok(GridInfo {
            width: grid.width,
            height: grid.height,
            projection,
        })
    }

    /// Fetch member identifiers in the order used by member-dimensional fields.
    pub async fn member_names(&self, client: &Client) -> Result<Vec<String>> {
        let (array, attrs) = self.array("member")?;
        ensure!(
            attrs.dimensions == ["member"] && array.shape.len() == 1 && array.chunks == array.shape,
            "unsupported REFS member coordinate layout"
        );
        let width: usize = array
            .dtype
            .strip_prefix("<U")
            .context("unsupported REFS member dtype")?
            .parse()?;
        ensure!(width > 0, "invalid REFS member dtype");
        let bytes = self.chunk(client, "member", "0", &array).await?;
        let stride = width.checked_mul(4).context("member width overflow")?;
        bytes
            .chunks_exact(stride)
            .map(|chars| {
                let mut name = String::new();
                for code in chars.as_chunks::<4>().0 {
                    let code = u32::from_le_bytes(*code);
                    if code == 0 {
                        break;
                    }
                    name.push(char::from_u32(code).context("invalid member name")?);
                }
                ensure!(!name.is_empty(), "empty REFS member name");
                Ok(name)
            })
            .collect()
    }

    async fn chunk(
        &self,
        client: &Client,
        name: &str,
        key: &str,
        array: &Array,
    ) -> Result<Vec<u8>> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid REFS URL"))?
            .pop_if_empty()
            .push(name)
            .push(key);
        let key = url.as_str();
        let cache = Cache::new("models/refs");
        let refresh_chunk = self.refresh
            && !self
                .refreshed_chunks
                .lock()
                .expect("REFS refresh lock poisoned")
                .contains(key);
        if !refresh_chunk {
            if let Some(bytes) = cache.get(key) {
                if let Ok(decoded) = decode_chunk(array, &bytes) {
                    return Ok(decoded);
                }
                cache.invalidate(key);
            }
        }
        let mut request = client.get(url.clone());
        if refresh_chunk {
            request = request.header(reqwest::header::CACHE_CONTROL, "no-cache");
        }
        let response = request
            .send()
            .await
            .context("fetch REFS chunk")?
            .error_for_status()
            .context("REFS chunk unavailable")?;
        let bytes = read_limited(response, MAX_CHUNK).await?;
        let decoded = decode_chunk(array, &bytes)?;
        cache.put(key, &bytes, Duration::from_secs(24 * 3600));
        if refresh_chunk {
            self.refreshed_chunks
                .lock()
                .expect("REFS refresh lock poisoned")
                .insert(key.to_string());
        }
        Ok(decoded)
    }

    /// Load a single full-grid chunk. `member` is required only for member arrays.
    pub async fn frame(
        &self,
        client: &Client,
        name: &str,
        time_index: usize,
        member: Option<usize>,
    ) -> Result<RefsFrame> {
        let (array, attrs) = self.array(name)?;
        let dims = &attrs.dimensions;
        ensure!(dims.len() >= 3, "REFS field is not a spatial grid");
        let height = array.shape[dims.len() - 2];
        let width = array.shape[dims.len() - 1];
        let grid = self.grid_info()?;
        ensure!(
            dims[dims.len() - 2..] == ["y", "x"]
                && array.chunks[dims.len() - 2..] == [height, width]
                && (width, height) == (grid.width, grid.height),
            "unsupported REFS spatial chunk layout"
        );
        let mut indices = Vec::with_capacity(dims.len());
        let mut time_dim = None;
        for (i, dim) in dims.iter().enumerate().take(dims.len() - 2) {
            ensure!(array.chunks[i] == 1, "unsupported REFS leading chunk size");
            let index = if dim == "member" {
                member.context("member index required")?
            } else if dim.starts_with("valid_time") && time_dim.is_none() {
                time_dim = Some(dim.as_str());
                time_index
            } else {
                bail!("unsupported REFS dimension {dim}");
            };
            ensure!(index < array.shape[i], "REFS index outside {dim}");
            indices.push(index.to_string());
        }
        ensure!(
            member.is_none() || dims.iter().any(|d| d == "member"),
            "member supplied for an ensemble field"
        );
        let time_dim = time_dim.context("REFS field has no valid-time dimension")?;
        indices.extend(["0".to_string(), "0".to_string()]);
        let bytes = self.chunk(client, name, &indices.join("."), &array).await?;
        let count = width.checked_mul(height).context("REFS grid too large")?;
        let values = decode_values(&array, &bytes, count)?;
        let valid_time = self.valid_time(client, time_dim, time_index).await?;
        Ok(RefsFrame {
            width,
            height,
            projection: grid.projection,
            values,
            initialization: self.initialization,
            valid_time,
            units: attrs.units,
        })
    }

    async fn valid_time(&self, client: &Client, name: &str, index: usize) -> Result<DateTime<Utc>> {
        let (array, attrs) = self.array(name)?;
        ensure!(
            attrs.dimensions == [name]
                && attrs.units == "seconds since 1970-01-01"
                && array.dtype == "<f8"
                && array.shape.len() == 1
                && index < array.shape[0],
            "unsupported REFS time coordinate {name}"
        );
        let chunk = index / array.chunks[0];
        let offset = index % array.chunks[0];
        let bytes = self.chunk(client, name, &chunk.to_string(), &array).await?;
        let start = offset.checked_mul(8).context("time index overflow")?;
        let end = start.checked_add(8).context("time index overflow")?;
        let seconds = f64::from_le_bytes(
            bytes
                .get(start..end)
                .context("missing REFS time coordinate")?
                .try_into()?,
        );
        ensure!(
            seconds.is_finite() && seconds.fract() == 0.0 && seconds.abs() < i64::MAX as f64,
            "invalid REFS valid time"
        );
        Utc.timestamp_opt(seconds as i64, 0)
            .single()
            .context("REFS valid time out of range")
    }
}

fn candidate_cycles(now: DateTime<Utc>) -> impl Iterator<Item = DateTime<Utc>> {
    let cycle = now
        .with_hour(now.hour() / 6 * 6)
        .and_then(|t| t.with_minute(0))
        .and_then(|t| t.with_second(0))
        .and_then(|t| t.with_nanosecond(0))
        .expect("valid UTC cycle");
    (0..8).map(move |i| cycle - ChronoDuration::hours(i * 6))
}

fn validate_array(array: &Array, attrs: &Attributes) -> Result<()> {
    ensure!(
        array.zarr_format == 2 && array.order == "C",
        "unsupported Zarr layout"
    );
    ensure!(
        array.shape.len() == array.chunks.len()
            && array.shape.len() == attrs.dimensions.len()
            && array.shape.iter().all(|n| *n > 0)
            && array.chunks.iter().all(|n| *n > 0),
        "invalid Zarr dimensions"
    );
    ensure!(
        array.dimension_separator == ".",
        "unsupported Zarr chunk separator"
    );
    if let Some(filters) = &array.filters {
        for filter in filters {
            match filter.get("id").and_then(Value::as_str) {
                Some("quantize") => {
                    ensure!(
                        filter.get("dtype").and_then(Value::as_str) == Some(&array.dtype)
                            && filter.get("astype").and_then(Value::as_str) == Some(&array.dtype),
                        "unsupported quantize dtype conversion"
                    );
                }
                Some("clamp" | "bitround") => {}
                _ => bail!("unsupported Zarr filter"),
            }
        }
    }
    Ok(())
}

async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        response.content_length().is_none_or(|n| n <= limit as u64),
        "REFS response exceeds size limit"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit.saturating_sub(bytes.len()),
            "REFS response exceeds size limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn decode_chunk(array: &Array, bytes: &[u8]) -> Result<Vec<u8>> {
    let item_size = match array.dtype.as_str() {
        "|u1" => 1,
        "<f2" => 2,
        "<f4" | "<i4" => 4,
        "<f8" | "<i8" => 8,
        dtype if dtype.starts_with("<U") => dtype[2..]
            .parse::<usize>()?
            .checked_mul(4)
            .context("Zarr string size overflow")?,
        _ => bail!("unsupported Zarr dtype {}", array.dtype),
    };
    let expected = array.chunks.iter().try_fold(item_size, |size, n| {
        size.checked_mul(*n).context("Zarr chunk size overflow")
    })?;
    ensure!(expected <= MAX_CHUNK, "decoded Zarr chunk too large");
    let Some(compressor) = &array.compressor else {
        ensure!(bytes.len() == expected, "invalid Zarr chunk size");
        return Ok(bytes.to_vec());
    };
    ensure!(
        compressor.get("id").and_then(Value::as_str) == Some("blosc")
            && matches!(
                compressor.get("cname").and_then(Value::as_str),
                Some("lz4" | "zstd")
            ),
        "unsupported Zarr compressor"
    );
    let size = blusc::blosc1_cbuffer_validate(bytes, bytes.len())
        .map_err(|_| anyhow::anyhow!("invalid Blosc header"))?;
    ensure!(size == expected, "invalid decoded Zarr chunk size");
    let mut decoded = vec![0; size];
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        blusc::blosc2_decompress(bytes, &mut decoded)
    }))
    .map_err(|_| anyhow::anyhow!("invalid Blosc chunk"))?;
    ensure!(result == size as i32, "invalid Blosc chunk");
    Ok(decoded)
}

fn decode_values(array: &Array, bytes: &[u8], count: usize) -> Result<Vec<f32>> {
    let size = match array.dtype.as_str() {
        "<f2" => 2,
        "<f4" | "<i4" => 4,
        "|u1" => 1,
        _ => bail!("unsupported REFS field dtype {}", array.dtype),
    };
    ensure!(
        count.checked_mul(size) == Some(bytes.len()),
        "invalid REFS grid chunk size"
    );
    let fill = array.fill_value.as_f64().map(|n| n as f32);
    Ok(bytes
        .chunks_exact(size)
        .map(|b| {
            let value = match array.dtype.as_str() {
                "<f2" => half::f16::from_le_bytes([b[0], b[1]]).to_f32(),
                "<f4" => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                "<i4" => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32,
                "|u1" => f32::from(b[0]),
                _ => unreachable!(),
            };
            if fill == Some(value) {
                f32::NAN
            } else {
                value
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycles_roll_over_day_boundaries() {
        let now = Utc.with_ymd_and_hms(2026, 12, 14, 2, 20, 0).unwrap();
        let cycles: Vec<_> = candidate_cycles(now).take(2).collect();
        assert_eq!(
            cycles[0],
            Utc.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap()
        );
        assert_eq!(
            cycles[1],
            Utc.with_ymd_and_hms(2026, 12, 13, 18, 0, 0).unwrap()
        );
    }

    #[test]
    fn rejects_bad_chunks_and_respects_fill_values() {
        let array: Array = serde_json::from_value(serde_json::json!({
            "zarr_format": 2, "shape": [2], "chunks": [2], "dtype": "<f2",
            "order": "C", "compressor": null, "filters": null, "fill_value": 0
        }))
        .unwrap();
        let one = half::f16::from_f32(1.0).to_le_bytes();
        let values = decode_values(&array, &[0, 0, one[0], one[1]], 2).unwrap();
        assert!(values[0].is_nan());
        assert_eq!(values[1], 1.0);
        assert!(decode_values(&array, &[0, 0], 2).is_err());
        assert!(decode_chunk(&array, &[0, 0]).is_err());
    }

    #[test]
    fn rejects_unknown_filters() {
        let array: Array = serde_json::from_value(serde_json::json!({
            "zarr_format": 2, "shape": [1], "chunks": [1], "dtype": "<f2",
            "order": "C", "compressor": null, "filters": [{"id": "unknown"}]
        }))
        .unwrap();
        let attrs = Attributes {
            dimensions: vec!["valid_time".to_string()],
            units: String::new(),
        };
        assert!(validate_array(&array, &attrs).is_err());
    }

    #[tokio::test]
    async fn refresh_fetches_each_chunk_once_before_reusing_cache() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            for value in [42u8, 43] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = vec![0; 4096];
                let n = socket.read(&mut request).await.unwrap();
                assert!(String::from_utf8_lossy(&request[..n])
                    .to_lowercase()
                    .contains("cache-control: no-cache"));
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
                socket.write_all(&[value]).await.unwrap();
            }
        });
        let cache = Cache::new("models/refs");
        let keys = [base.join("field/0").unwrap(), base.join("field/1").unwrap()];
        for key in &keys {
            cache.put(key.as_str(), &[1], Duration::from_secs(60));
        }
        let run = RefsRun {
            initialization: Utc::now(),
            source: String::new(),
            base,
            metadata: ConsolidatedMetadata {
                metadata: Default::default(),
            },
            refresh: true,
            refreshed_chunks: Mutex::new(HashSet::new()),
        };
        let array: Array = serde_json::from_value(serde_json::json!({
            "zarr_format": 2, "shape": [1], "chunks": [1], "dtype": "|u1",
            "order": "C", "compressor": null, "filters": null
        }))
        .unwrap();
        let client = Client::new();
        assert_eq!(
            run.chunk(&client, "field", "0", &array).await.unwrap(),
            [42]
        );
        assert_eq!(
            run.chunk(&client, "field", "0", &array).await.unwrap(),
            [42]
        );
        assert_eq!(
            run.chunk(&client, "field", "1", &array).await.unwrap(),
            [43]
        );
        server.await.unwrap();
        for key in &keys {
            cache.invalidate(key.as_str());
        }
    }

    #[tokio::test]
    #[ignore = "requires live SPC REFS data"]
    async fn live_ensemble_and_member_frames() {
        let client = crate::http::wx_client();
        let run = RefsRun::discover(&client, Utc::now(), false).await.unwrap();
        let grid = run.grid_info().unwrap();
        let members = run.member_names(&client).await.unwrap();
        assert_eq!((grid.width, grid.height), (1799, 1059));
        assert_eq!(members.len(), 10);
        let stp = run.frame(&client, "stp_fixed_mean", 0, None).await.unwrap();
        let qpf = run.frame(&client, "qpf_06h_acc", 0, Some(0)).await.unwrap();
        let probability = run
            .frame(&client, "stp_fixed_prob_t>001", 0, None)
            .await
            .unwrap();
        assert_eq!((stp.width, stp.height), (1799, 1059));
        assert_eq!((qpf.width, qpf.height), (1799, 1059));
        assert_eq!((probability.width, probability.height), (1799, 1059));
        assert_eq!(
            stp.valid_time - run.initialization,
            ChronoDuration::hours(1)
        );
        assert_eq!(
            qpf.valid_time - run.initialization,
            ChronoDuration::hours(6)
        );
        assert_eq!(
            run.index_at(&client, "stp_fixed_mean", qpf.valid_time)
                .await
                .unwrap(),
            Some(5)
        );
        assert_eq!(
            run.index_at(&client, "qpf_06h_acc", stp.valid_time)
                .await
                .unwrap(),
            None
        );
        let guidance = run.guidance(&client, Guidance::Thunder1Hour).await.unwrap();
        let thunder = guidance
            .frame(&client, "thunder_prob", 0, None)
            .await
            .unwrap();
        assert_eq!((thunder.width, thunder.height), (185, 129));
        assert_eq!(thunder.initialization, run.initialization);
    }

    #[tokio::test]
    #[ignore = "requires live SPC terrain"]
    async fn live_terrain_chunks() {
        let client = crate::http::wx_client();
        let terrain = terrain(&client, false).await.unwrap();
        assert_eq!((terrain.grid.width, terrain.grid.height), (1799, 1059));
        assert_eq!(terrain.values_m.len(), 1799 * 1059);
        assert!(terrain.values_m.iter().any(|height| *height > 1000.0));
    }
}
