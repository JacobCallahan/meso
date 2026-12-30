//! Public-use FAA ARTCC and NOAA NWS forecast-office boundaries.

use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use serde_json::Value;

use crate::{cache::Cache, map_data::GeoSegment};

use super::read_limited;

const FAA: &str = "https://services6.arcgis.com/ssFJjBXIUyZDrSYZ/arcgis/rest/services/Boundary_Airspace/FeatureServer/0/query";
const NWS: &str = "https://mapservices.weather.noaa.gov/static/rest/services/nws_reference_maps/nws_reference_map/MapServer/1/query";
const LIMIT: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum BoundaryLayer {
    /// FAA low-altitude enroute airspace; not ground-level control areas.
    Artcc,
    /// NOAA/NWS forecast-office county warning areas.
    Cwa,
}

/// Retrieve boundaries from the publishing agencies, cached for one day.
pub async fn fetch(client: &Client, layer: BoundaryLayer) -> Result<Vec<GeoSegment>> {
    let (base, where_clause, key, fields) = match layer {
        BoundaryLayer::Artcc => (
            FAA,
            "TYPE_CODE='ARTCC' AND LOCAL_TYPE='ARTCC_L'",
            "artcc-low",
            "IDENT",
        ),
        BoundaryLayer::Cwa => (NWS, "1=1", "cwa", "cwa"),
    };
    let cache = Cache::new("models/refs-boundaries");
    if let Some(data) = cache.get(key) {
        if let Ok(segments) = parse_geojson(&data) {
            return Ok(segments);
        }
        cache.invalidate(key);
    }
    let response = client
        .get(base)
        .query(&[
            ("where", where_clause),
            ("outFields", fields),
            ("outSR", "4326"),
            ("geometryPrecision", "5"),
            ("maxAllowableOffset", "0.01"),
            ("f", "geojson"),
        ])
        .send()
        .await?
        .error_for_status()?;
    let data = read_limited(response, LIMIT).await?;
    let segments = parse_geojson(&data)?;
    cache.put(key, &data, Duration::from_secs(24 * 3600));
    Ok(segments)
}

#[derive(Deserialize)]
struct Collection {
    #[serde(rename = "type")]
    kind: String,
    features: Vec<Feature>,
    #[serde(rename = "exceededTransferLimit", default)]
    exceeded_transfer_limit: bool,
}

#[derive(Deserialize)]
struct Feature {
    geometry: Geometry,
}

#[derive(Deserialize)]
pub(super) struct Geometry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    coordinates: Value,
    #[serde(default)]
    geometries: Vec<Value>,
}

fn parse_geojson(data: &[u8]) -> Result<Vec<GeoSegment>> {
    let collection: Collection =
        serde_json::from_slice(data).context("invalid boundary GeoJSON")?;
    ensure!(
        collection.kind == "FeatureCollection" && !collection.exceeded_transfer_limit,
        "incomplete boundary collection"
    );
    ensure!(!collection.features.is_empty(), "empty boundary collection");
    let mut segments = Vec::new();
    for feature in collection.features {
        segments.extend(geometry_segments(feature.geometry)?);
    }
    ensure!(!segments.is_empty(), "no boundary segments");
    Ok(segments)
}

pub(super) fn geometry_segments(geometry: Geometry) -> Result<Vec<GeoSegment>> {
    let mut segments = Vec::new();
    let polygons = match geometry.kind.as_str() {
        "Polygon" => vec![geometry.coordinates],
        "MultiPolygon" => geometry
            .coordinates
            .as_array()
            .context("invalid multipolygon")?
            .clone(),
        "GeometryCollection" if geometry.geometries.is_empty() => return Ok(segments),
        _ => bail!("unsupported boundary geometry"),
    };
    for polygon in polygons {
        for ring in polygon.as_array().context("invalid polygon")? {
            let points = ring.as_array().context("invalid boundary ring")?;
            ensure!(points.len() >= 4, "incomplete boundary ring");
            let mut previous = None;
            let mut first = None;
            for point in points {
                let point = point.as_array().context("invalid boundary coordinate")?;
                let lon = point
                    .first()
                    .and_then(Value::as_f64)
                    .context("missing longitude")?;
                let lat = point
                    .get(1)
                    .and_then(Value::as_f64)
                    .context("missing latitude")?;
                ensure!(
                    (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat),
                    "boundary coordinate out of range"
                );
                let current = (lat as f32, lon as f32);
                first.get_or_insert(current);
                if let Some((lat1, lon1)) = previous {
                    segments.push(GeoSegment {
                        lat1,
                        lon1,
                        lat2: current.0,
                        lon2: current.1,
                    });
                }
                previous = Some(current);
            }
            ensure!(first == previous, "unclosed boundary ring");
        }
    }
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_polygon_and_rejects_unclosed_ring() {
        let valid = br#"{"type":"FeatureCollection","features":[{"geometry":{"type":"Polygon","coordinates":[[[-100,30],[-99,30],[-99,31],[-100,30]]]}}]}"#;
        let segments = parse_geojson(valid).unwrap();
        assert_eq!(segments.len(), 3);
        assert_eq!((segments[0].lat1, segments[0].lon1), (30.0, -100.0));
        let invalid = br#"{"type":"FeatureCollection","features":[{"geometry":{"type":"Polygon","coordinates":[[[-100,30],[-99,30],[-99,31],[-100,31]]]}}]}"#;
        assert!(parse_geojson(invalid).is_err());
    }

    #[tokio::test]
    #[ignore = "requires live FAA and NWS services"]
    async fn live_boundaries() {
        let client = crate::http::wx_client();
        assert!(!fetch(&client, BoundaryLayer::Artcc)
            .await
            .unwrap()
            .is_empty());
        assert!(!fetch(&client, BoundaryLayer::Cwa).await.unwrap().is_empty());
    }
}
