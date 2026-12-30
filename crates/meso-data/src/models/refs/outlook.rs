//! SPC outlook polygons, including their issuance and valid interval.

use std::{sync::Arc, time::Duration};

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, TimeZone, Utc};
use reqwest::Client;
use serde::Deserialize;

use crate::{cache::Cache, map_data::GeoSegment};

use super::{
    boundaries::{geometry_segments, Geometry},
    read_limited,
};

#[derive(Clone, Copy)]
pub enum OutlookKind {
    Convective,
    Fire,
}

pub struct OutlookArea {
    pub label: String,
    pub stroke: String,
    pub segments: Vec<GeoSegment>,
}

pub struct Outlook {
    pub issued: DateTime<Utc>,
    pub valid: DateTime<Utc>,
    pub expires: DateTime<Utc>,
    pub areas: Vec<OutlookArea>,
}

/// Find the latest outlook issued by `as_of` and valid at the forecast time.
pub async fn for_time(
    client: &Client,
    kind: OutlookKind,
    valid_time: DateTime<Utc>,
    as_of: DateTime<Utc>,
) -> Result<Option<Outlook>> {
    let mut candidates = Vec::new();
    for day in 1..=match kind {
        OutlookKind::Convective => 3,
        OutlookKind::Fire => 2,
    } {
        let hours: &[(u32, u32)] = match (kind, day) {
            (OutlookKind::Convective, 1) => &[(1, 0), (6, 0), (13, 0), (16, 30), (20, 0)],
            (OutlookKind::Convective, 2) => &[(6, 0), (7, 0), (17, 30)],
            (OutlookKind::Convective, 3) => &[(7, 30), (8, 30), (19, 30)],
            (OutlookKind::Fire, 1) => &[(10, 0), (17, 0)],
            (OutlookKind::Fire, 2) => &[(10, 0), (20, 0)],
            _ => unreachable!(),
        };
        for days_back in 0..=3 {
            let date = valid_time.date_naive() - ChronoDuration::days(days_back);
            for &(hour, minute) in hours {
                let scheduled = Utc
                    .from_utc_datetime(&date.and_hms_opt(hour, minute, 0).expect("valid schedule"));
                if scheduled <= as_of + ChronoDuration::hours(1) {
                    candidates.push((scheduled, day));
                }
            }
        }
    }
    let gate = Arc::new(tokio::sync::Semaphore::new(8));
    let mut requests = tokio::task::JoinSet::new();
    for (scheduled, day) in candidates {
        let client = client.clone();
        let gate = Arc::clone(&gate);
        requests.spawn(async move {
            let _permit = gate.acquire_owned().await.expect("semaphore remains open");
            fetch(&client, kind, day, scheduled).await
        });
    }
    let mut best: Option<Outlook> = None;
    while let Some(result) = requests.join_next().await {
        match result.context("SPC outlook request failed")? {
            Ok(outlook) if applies(&outlook, valid_time, as_of) => {
                if best.as_ref().is_none_or(|old| outlook.issued > old.issued) {
                    best = Some(outlook);
                }
            }
            Ok(_) => {}
            Err(error)
                if error
                    .downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status)
                    == Some(reqwest::StatusCode::NOT_FOUND) => {}
            Err(error) => return Err(error.context("fetching SPC outlook")),
        }
    }
    Ok(best)
}

fn applies(outlook: &Outlook, valid_time: DateTime<Utc>, as_of: DateTime<Utc>) -> bool {
    outlook.issued <= as_of && outlook.valid <= valid_time && valid_time < outlook.expires
}

/// Load a specific published outlook; the caller must select one valid for the frame.
pub async fn fetch(
    client: &Client,
    kind: OutlookKind,
    day: u8,
    scheduled: DateTime<Utc>,
) -> Result<Outlook> {
    let suffix = match kind {
        OutlookKind::Convective => {
            ensure!((1..=3).contains(&day), "unsupported convective outlook day");
            "cat"
        }
        OutlookKind::Fire => {
            ensure!((1..=2).contains(&day), "unsupported fire outlook day");
            "fire"
        }
    };
    let url = format!(
        "https://www.spc.noaa.gov/exper/refs/spcotlk/{}/day{day}otlk_{}_{}.lyr.geojson",
        scheduled.format("%Y/%m/%d"),
        scheduled.format("%Y%m%d_%H%M"),
        suffix
    );
    let cache = Cache::new("models/refs-outlooks");
    if let Some(data) = cache.get(&url) {
        if let Ok(outlook) = parse(&data) {
            return Ok(outlook);
        }
        cache.invalidate(&url);
    }
    let response = client.get(&url).send().await?.error_for_status()?;
    let data = read_limited(response, 4 * 1024 * 1024).await?;
    let outlook = parse(&data)?;
    cache.put(&url, &data, Duration::from_secs(24 * 3600));
    Ok(outlook)
}

#[derive(Deserialize)]
struct Collection {
    #[serde(rename = "type")]
    kind: String,
    features: Vec<Feature>,
}

#[derive(Deserialize)]
struct Feature {
    properties: Properties,
    geometry: Geometry,
}

#[derive(Deserialize)]
struct Properties {
    #[serde(rename = "LABEL")]
    label: String,
    #[serde(rename = "ISSUE_ISO")]
    issued: DateTime<Utc>,
    #[serde(rename = "VALID_ISO")]
    valid: DateTime<Utc>,
    #[serde(rename = "EXPIRE_ISO")]
    expires: DateTime<Utc>,
    stroke: String,
}

fn parse(data: &[u8]) -> Result<Outlook> {
    let collection: Collection = serde_json::from_slice(data).context("invalid SPC outlook")?;
    ensure!(
        collection.kind == "FeatureCollection",
        "invalid SPC outlook collection"
    );
    let mut features = collection.features.into_iter();
    let first = features
        .next()
        .context("SPC outlook lacks validity metadata")?;
    let mut outlook = Outlook {
        issued: first.properties.issued,
        valid: first.properties.valid,
        expires: first.properties.expires,
        areas: Vec::new(),
    };
    ensure!(
        outlook.valid < outlook.expires,
        "invalid SPC outlook validity"
    );
    for feature in std::iter::once(first).chain(features) {
        let props = feature.properties;
        ensure!(
            props.issued == outlook.issued
                && props.valid == outlook.valid
                && props.expires == outlook.expires,
            "inconsistent SPC outlook validity"
        );
        let segments = geometry_segments(feature.geometry)?;
        if !segments.is_empty() {
            ensure!(
                props.stroke.len() == 7
                    && props.stroke.starts_with('#')
                    && props.stroke[1..].bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid SPC outlook color"
            );
            outlook.areas.push(OutlookArea {
                label: props.label,
                stroke: props.stroke,
                segments,
            });
        }
    }
    Ok(outlook)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_areas_is_valid_and_preserves_times() {
        let data = br#"{"type":"FeatureCollection","features":[{"properties":{"LABEL":"No Areas","ISSUE_ISO":"2026-12-13T15:43:00Z","VALID_ISO":"2026-12-13T17:00:00Z","EXPIRE_ISO":"2026-12-14T12:00:00Z","stroke":""},"geometry":{"type":"GeometryCollection","geometries":[]}}]}"#;
        let outlook = parse(data).unwrap();
        assert!(outlook.areas.is_empty());
        assert!(outlook.issued < outlook.valid);
        assert!(outlook.valid < outlook.expires);
        assert!(applies(&outlook, outlook.valid, outlook.issued));
        assert!(!applies(&outlook, outlook.expires, outlook.issued));
        assert!(!applies(
            &outlook,
            outlook.valid,
            outlook.issued - ChronoDuration::seconds(1)
        ));
    }

    #[tokio::test]
    #[ignore = "requires live SPC outlook archive"]
    async fn live_convective_and_fire_outlooks() {
        use chrono::TimeZone;
        let client = crate::http::wx_client();
        let convective = fetch(
            &client,
            OutlookKind::Convective,
            1,
            Utc.with_ymd_and_hms(2026, 12, 14, 1, 0, 0).unwrap(),
        )
        .await
        .unwrap();
        assert!(!convective.areas.is_empty());
        let fire = fetch(
            &client,
            OutlookKind::Fire,
            1,
            Utc.with_ymd_and_hms(2026, 12, 13, 17, 0, 0).unwrap(),
        )
        .await
        .unwrap();
        assert!(fire.valid < fire.expires);
        let selected = for_time(
            &client,
            OutlookKind::Convective,
            Utc.with_ymd_and_hms(2026, 12, 14, 3, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 12, 13, 18, 0, 0).unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(applies(
            &selected,
            Utc.with_ymd_and_hms(2026, 12, 14, 3, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 12, 13, 18, 0, 0).unwrap()
        ));
    }
}
