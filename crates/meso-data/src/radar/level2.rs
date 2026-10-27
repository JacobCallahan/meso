/*
 * NEXRAD Level 2 (WSR-88D) binary decoder.
 *
 * Ported from wX's Level2.kt and Level2Record.kt, which are derived from
 * UCAR/Unidata's Level2VolumeScan.java (© 1998–2009 UCAR, used under their
 * open-source terms).  This Rust implementation is independently rewritten.
 *
 * Decodes message types 1 (legacy) and 31 (high-resolution super-res) to
 * extract 720 radials of reflectivity or velocity gate data at 916 bins each.
 */

use anyhow::{bail, Context, Result};
use byteorder::{BigEndian, ReadBytesExt};
use bzip2::read::BzDecoder;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Seek, SeekFrom};

// ── Constants ────────────────────────────────────────────────────────────────

const FILE_HEADER_SIZE: u64 = 24;
const RADAR_DATA_SIZE: u64 = 2432;
const CTM_HEADER_SIZE: i64 = 12;
const MESSAGE_HEADER_SIZE: u64 = 28;
const REFLECTIVITY_HIGH: u8 = 5;
const VELOCITY_HIGH: u8 = 6;
const NUM_RADIALS: usize = 720;
pub const NUM_RANGE_BINS: usize = 916;

// ── Public output types ───────────────────────────────────────────────────────

/// The decoded output of a Level 2 radial scan.
#[derive(Debug, Clone)]
pub struct Level2Data {
    /// Start azimuth for each radial (degrees, 0–360).
    pub azimuths: Vec<f32>,
    /// Raw gate data: n_radials × NUM_RANGE_BINS bytes.
    pub bins: Vec<u8>,
    /// Julian date (days since 1 Jan 1970).
    pub julian_date: i16,
    /// Collection time in milliseconds since midnight UTC.
    pub millis: i32,
    /// Gate size in km.
    pub bin_size_km: f32,
    /// Number of radials decoded (may be < 720 on higher tilts).
    pub num_radials: usize,
    /// Elevation angle (degrees) for the decoded tilt.
    pub elevation_angle_deg: f32,
}

/// A single elevation tilt available in a Level 2 scan.
#[derive(Debug, Clone)]
pub struct TiltInfo {
    /// Sequential elevation number within the VCP (1-based).
    pub elevation_num: u8,
    /// Elevation angle in degrees above horizontal.
    pub angle_deg: f32,
}

/// Calibrated Level 2 moments available to the nowcast dataset exporter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level2Moment {
    Reflectivity,
    Velocity,
    DifferentialReflectivity,
    CorrelationCoefficient,
}

/// One moment's gate data for a single radial.
#[derive(Debug, Clone)]
pub struct Level2MomentRadial {
    pub azimuth_deg: f32,
    pub elevation_num: u8,
    pub elevation_angle_deg: f32,
    pub julian_date: i16,
    pub millis: i32,
    pub first_gate_m: f32,
    pub gate_spacing_m: f32,
    /// `None` represents an absent or below-threshold gate.
    pub values: Vec<Option<f32>>,
}

/// Calibrated radial data, grouped by moment. Radials retain their own gate
/// geometry because it can differ between moments and scans.
#[derive(Debug, Default)]
pub struct Level2Moments {
    pub radials: BTreeMap<Level2Moment, Vec<Level2MomentRadial>>,
}

impl Level2Data {
    /// Format the scan time as a UTC timestamp string, e.g. "2024-06-15 21:45 UTC".
    pub fn timestamp_str(&self) -> String {
        use chrono::{Local, TimeZone, Utc};
        // Level 2 julian_date is 1-indexed days from 1 Jan 1970.
        let days = self.julian_date as i64 - 1;
        let secs = days * 86400 + self.millis as i64 / 1000;
        match Utc.timestamp_opt(secs, 0).single() {
            Some(dt) => dt
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M %Z")
                .to_string(),
            None => format!("Day {} {:08}ms", self.julian_date, self.millis),
        }
    }
}

/// Decode the lowest elevation cut of each supported moment from a decompressed
/// Level 2 volume. Gate values use each moment block's calibration; velocity is
/// converted from the encoded m/s units to knots.
pub fn decode_moments(data: &[u8]) -> Result<Level2Moments> {
    let mut cursor = Cursor::new(data);
    let mut moments = Level2Moments::default();
    let mut lowest_elevation = BTreeMap::new();
    let mut extra_offset = 0u64;
    let mut record_number = 0u64;

    loop {
        let msg_offset = record_number * RADAR_DATA_SIZE + FILE_HEADER_SIZE + extra_offset;
        if msg_offset >= data.len() as u64 {
            break;
        }
        cursor.seek(SeekFrom::Start(msg_offset))?;
        cursor.seek(SeekFrom::Current(CTM_HEADER_SIZE))?;
        let message_size = cursor.read_i16::<BigEndian>().unwrap_or(0);
        cursor.seek(SeekFrom::Current(1))?;
        let message_type = cursor.read_u8().unwrap_or(0);
        cursor.seek(SeekFrom::Current(12))?;

        if message_type == 31 {
            extra_offset +=
                (message_size as i32 * 2 + 12 - RADAR_DATA_SIZE as i32).max(0) as u64;
            let record = parse_record_meta(&mut cursor, message_type, msg_offset)?;
            for block in &record.moment_blocks {
                let elevation = lowest_elevation
                    .entry(block.moment)
                    .or_insert(record.elevation_num as u8);
                if record.elevation_num > *elevation as i16 {
                    continue;
                }
                if record.elevation_num < *elevation as i16 {
                    *elevation = record.elevation_num as u8;
                    moments.radials.entry(block.moment).or_default().clear();
                }
                let radial = decode_moment_block(data, &record, block)?;
                moments.radials.entry(block.moment).or_default().push(radial);
            }
        }
        record_number += 1;
    }

    anyhow::ensure!(
        !moments.radials.is_empty(),
        "No supported Level 2 moment data found"
    );
    Ok(moments)
}

fn decode_moment_block(
    data: &[u8],
    record: &RecordMeta,
    block: &MomentBlockMeta,
) -> Result<Level2MomentRadial> {
    let block_start = record.message_offset + MESSAGE_HEADER_SIZE + block.pointer as u64;
    let header_end = block_start + 28;
    anyhow::ensure!(
        header_end <= data.len() as u64,
        "Level 2 moment header extends beyond the volume"
    );
    let mut cursor = Cursor::new(&data[block_start as usize..header_end as usize]);
    cursor.seek(SeekFrom::Start(8))?;
    let gate_count = cursor.read_u16::<BigEndian>()? as usize;
    let first_gate_m = cursor.read_i16::<BigEndian>()? as f32;
    let gate_spacing_m = cursor.read_i16::<BigEndian>()? as f32;
    cursor.seek(SeekFrom::Current(5))?;
    let word_size = cursor.read_u8()?;
    let scale = cursor.read_f32::<BigEndian>()?;
    let offset = cursor.read_f32::<BigEndian>()?;

    anyhow::ensure!(
        gate_spacing_m > 0.0 && scale.is_finite() && scale != 0.0 && offset.is_finite(),
        "Invalid Level 2 {:?} gate geometry or calibration",
        block.moment
    );
    anyhow::ensure!(
        word_size == 8 || word_size == 16,
        "Unsupported Level 2 {:?} word size: {word_size}",
        block.moment
    );

    let bytes_per_gate = (word_size / 8) as usize;
    let values_start = header_end as usize;
    let data_len = gate_count
        .checked_mul(bytes_per_gate)
        .context("Level 2 moment gate count overflow")?;
    let values_end = values_start
        .checked_add(data_len)
        .context("Level 2 moment data length overflow")?;
    anyhow::ensure!(
        values_end <= data.len(),
        "Level 2 {:?} data extends beyond the volume",
        block.moment
    );

    let raw_values = if word_size == 8 {
        data[values_start..values_end]
            .iter()
            .map(|&raw| raw as u16)
            .collect::<Vec<_>>()
    } else {
        data[values_start..values_end]
            .chunks_exact(2)
            .map(|raw| u16::from_be_bytes([raw[0], raw[1]]))
            .collect()
    };

    let unit_factor = if block.moment == Level2Moment::Velocity {
        1.943_844_5
    } else {
        1.0
    };
    let values = raw_values
        .into_iter()
        .map(|raw| {
            if raw <= 1 {
                return Ok(None);
            }
            let value = ((raw as f32 - offset) / scale) * unit_factor;
            anyhow::ensure!(
                value.is_finite(),
                "Non-finite decoded Level 2 {:?} gate value",
                block.moment
            );
            Ok(Some(value))
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(Level2MomentRadial {
        azimuth_deg: record.azimuth,
        elevation_num: record.elevation_num as u8,
        elevation_angle_deg: record.elevation_angle_deg,
        julian_date: record.julian_date,
        millis: record.millis,
        first_gate_m,
        gate_spacing_m,
        values,
    })
}

// ── BZ2 decompressor ─────────────────────────────────────────────────────────

/// Decompress a NEXRAD Level 2 file in-memory.
///
/// Level 2 archives consist of a 24-byte file header followed by a series
/// of BZ2-compressed records.  Each record is preceded by a 4-byte signed
/// big-endian integer whose absolute value is the compressed block length.
pub fn decompress_level2(compressed: &[u8]) -> Result<Vec<u8>> {
    let mut decompressed = Vec::new();
    // First 24 bytes are the uncompressed file header — copy as-is.
    if compressed.len() < FILE_HEADER_SIZE as usize {
        bail!("Level 2 file too short for header");
    }
    if !compressed.starts_with(b"AR2V") && !compressed.starts_with(b"ARCH") {
        bail!("Invalid Level 2 header (expected AR2V or ARCH)");
    }
    decompressed.extend_from_slice(&compressed[..FILE_HEADER_SIZE as usize]);

    let mut cursor = Cursor::new(compressed);
    cursor.seek(SeekFrom::Start(FILE_HEADER_SIZE))?;

    while let Ok(block_size) = cursor.read_i32::<BigEndian>() {
        let block_len = block_size.unsigned_abs() as usize;
        if block_len == 0 {
            break;
        }

        let pos = cursor.position() as usize;
        let end = pos + block_len;
        if end > compressed.len() {
            break;
        }

        let block = &compressed[pos..end];
        let mut decoder = BzDecoder::new(block);
        decoder
            .read_to_end(&mut decompressed)
            .context("BZ2 decompression failed")?;
        cursor.seek(SeekFrom::Start(end as u64))?;
    }

    if decompressed.len() <= FILE_HEADER_SIZE as usize {
        bail!("No BZ2 blocks could be decompressed from Level 2 data");
    }

    Ok(decompressed)
}

/// Decode a decompressed Level 2 binary into radial data and tilt information in a single pass.
///
/// `velocity`  — if true, decode velocity moment; otherwise reflectivity.
/// `tilt_idx`  — which elevation tilt to decode (0 = lowest).  If the index
///               exceeds the number of available tilts, the highest is used.
pub fn decode_with_tilts(
    data: &[u8],
    velocity: bool,
    tilt_idx: usize,
) -> Result<(Level2Data, Vec<TiltInfo>)> {
    let _moment_type = if velocity {
        VELOCITY_HIGH
    } else {
        REFLECTIVITY_HIGH
    };

    let mut cursor = Cursor::new(data);
    let mut records_ref: Vec<RecordMeta> = Vec::new();
    let mut records_vel: Vec<RecordMeta> = Vec::new();
    let mut extra_offset: u64 = 0;
    let mut record_number: u64 = 0;

    loop {
        let msg_offset = record_number * RADAR_DATA_SIZE + FILE_HEADER_SIZE + extra_offset;
        if msg_offset >= data.len() as u64 {
            break;
        }
        cursor.seek(SeekFrom::Start(msg_offset))?;

        // CTM header
        cursor.seek(SeekFrom::Current(CTM_HEADER_SIZE))?;
        let message_size = cursor.read_i16::<BigEndian>().unwrap_or(0);
        cursor.seek(SeekFrom::Current(1))?; // channel
        let message_type = cursor.read_u8().unwrap_or(0);
        cursor.seek(SeekFrom::Current(12))?; // skip seq/date/time/seg counts

        if message_type == 31 {
            extra_offset += (message_size as i32 * 2 + 12 - 2432).max(0) as u64;
        }

        if message_type != 1 && message_type != 31 {
            record_number += 1;
            continue;
        }

        let meta = parse_record_meta(&mut cursor, message_type, msg_offset)?;

        if message_type == 31 {
            if meta.has_ref {
                records_ref.push(meta.clone());
            }
            if meta.has_vel {
                records_vel.push(meta);
            }
        }
        // message type 1 not needed for high-res decode

        record_number += 1;
    }

    let all_records = if velocity { &records_vel } else { &records_ref };
    if all_records.is_empty() {
        bail!(
            "No {} records found",
            if velocity { "velocity" } else { "reflectivity" }
        );
    }

    // Group records by elevation_num, preserving scan order
    let mut tilts: Vec<(i16, Vec<&RecordMeta>)> = Vec::new();
    for rec in all_records {
        if let Some(entry) = tilts.iter_mut().find(|(n, _)| *n == rec.elevation_num) {
            entry.1.push(rec);
        } else {
            tilts.push((rec.elevation_num, vec![rec]));
        }
    }
    // Sort by elevation_num ascending (lowest tilt first)
    tilts.sort_by_key(|(n, _)| *n);

    let tilt_infos: Vec<TiltInfo> = tilts
        .iter()
        .map(|(n, recs)| TiltInfo {
            elevation_num: *n as u8,
            angle_deg: recs.first().map(|r| r.elevation_angle_deg).unwrap_or(0.0),
        })
        .collect();

    let tilt_idx = tilt_idx.min(tilts.len() - 1);
    let (_, records) = &tilts[tilt_idx];
    let elevation_angle_deg = records
        .first()
        .map(|r| r.elevation_angle_deg)
        .unwrap_or(0.0);

    let n_radials = records.len().min(NUM_RADIALS);
    let mut azimuths = Vec::with_capacity(n_radials);
    let mut bins = vec![0u8; n_radials * NUM_RANGE_BINS];
    let mut julian_date: i16 = 0;
    let mut millis: i32 = 0;

    for (i, rec) in records[..n_radials].iter().enumerate() {
        azimuths.push(rec.azimuth);
        if i == 1 {
            julian_date = rec.julian_date;
            millis = rec.millis;
        }

        let data_offset = if velocity {
            rec.velocity_offset
        } else {
            rec.reflect_offset
        };
        let abs_offset = rec.message_offset + MESSAGE_HEADER_SIZE + data_offset as u64;
        let slice = &mut bins[i * NUM_RANGE_BINS..(i + 1) * NUM_RANGE_BINS];
        let end = (abs_offset + NUM_RANGE_BINS as u64) as usize;
        if end <= data.len() {
            slice.copy_from_slice(&data[abs_offset as usize..end]);
        }
    }

    // Pad azimuths to n_radials if needed
    azimuths.resize(n_radials, 0.0);

    Ok((
        Level2Data {
            azimuths,
            bins,
            julian_date,
            millis,
            bin_size_km: 0.25,
            num_radials: n_radials,
            elevation_angle_deg,
        },
        tilt_infos,
    ))
}

/// Decode a decompressed Level 2 binary into radial data.
///
/// `velocity`  — if true, decode velocity moment; otherwise reflectivity.
/// `tilt_idx`  — which elevation tilt to decode (0 = lowest).  If the index
///               exceeds the number of available tilts, the highest is used.
pub fn decode(data: &[u8], velocity: bool, tilt_idx: usize) -> Result<Level2Data> {
    decode_with_tilts(data, velocity, tilt_idx).map(|(l2, _)| l2)
}

/// Return the list of available elevation tilts in a Level 2 scan.
///
/// `velocity` — if true, list tilts that have velocity data; otherwise reflectivity.
/// Returns tilts sorted by elevation number (lowest first).
pub fn list_tilts(data: &[u8], velocity: bool) -> Result<Vec<TiltInfo>> {
    let mut cursor = Cursor::new(data);
    let mut records_ref: Vec<RecordMeta> = Vec::new();
    let mut records_vel: Vec<RecordMeta> = Vec::new();
    let mut extra_offset: u64 = 0;
    let mut record_number: u64 = 0;

    loop {
        let msg_offset = record_number * RADAR_DATA_SIZE + FILE_HEADER_SIZE + extra_offset;
        if msg_offset >= data.len() as u64 {
            break;
        }
        cursor.seek(SeekFrom::Start(msg_offset))?;
        cursor.seek(SeekFrom::Current(CTM_HEADER_SIZE))?;
        let message_size = cursor.read_i16::<BigEndian>().unwrap_or(0);
        cursor.seek(SeekFrom::Current(1))?;
        let message_type = cursor.read_u8().unwrap_or(0);
        cursor.seek(SeekFrom::Current(12))?;

        if message_type == 31 {
            extra_offset += (message_size as i32 * 2 + 12 - 2432).max(0) as u64;
        }
        if message_type != 31 {
            record_number += 1;
            continue;
        }

        let meta = parse_record_meta(&mut cursor, message_type, msg_offset)?;
        if meta.has_ref {
            records_ref.push(meta.clone());
        }
        if meta.has_vel {
            records_vel.push(meta);
        }
        record_number += 1;
    }

    let records = if velocity { &records_vel } else { &records_ref };
    // Collect unique elevation_num values, preserving first occurrence's angle
    let mut seen: Vec<(i16, f32)> = Vec::new();
    for rec in records {
        if !seen.iter().any(|(n, _)| *n == rec.elevation_num) {
            seen.push((rec.elevation_num, rec.elevation_angle_deg));
        }
    }
    seen.sort_by_key(|(n, _)| *n);

    Ok(seen
        .into_iter()
        .map(|(elevation_num, angle_deg)| TiltInfo {
            elevation_num: elevation_num as u8,
            angle_deg,
        })
        .collect())
}

// ── Internal record parser ───────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct MomentBlockMeta {
    moment: Level2Moment,
    pointer: u32,
}

#[derive(Debug, Clone)]
struct RecordMeta {
    message_offset: u64,
    _message_type: u8,
    millis: i32,
    julian_date: i16,
    elevation_num: i16,
    elevation_angle_deg: f32,
    azimuth: f32,
    vcp: i16,
    has_ref: bool,
    has_vel: bool,
    reflect_offset: u32,
    velocity_offset: u32,
    moment_blocks: Vec<MomentBlockMeta>,
}

fn parse_record_meta(
    cursor: &mut Cursor<&[u8]>,
    message_type: u8,
    msg_offset: u64,
) -> Result<RecordMeta> {
    let mut meta = RecordMeta {
        message_offset: msg_offset,
        _message_type: message_type,
        millis: 0,
        julian_date: 0,
        elevation_num: 0,
        elevation_angle_deg: 0.0,
        azimuth: 0.0,
        vcp: 0,
        has_ref: false,
        has_vel: false,
        reflect_offset: 0,
        velocity_offset: 0,
        moment_blocks: Vec::new(),
    };

    if message_type == 1 {
        meta.millis = cursor.read_i32::<BigEndian>()?;
        meta.julian_date = cursor.read_i16::<BigEndian>()?;
        cursor.seek(SeekFrom::Current(10))?;
        meta.elevation_num = cursor.read_i16::<BigEndian>()?;
        cursor.seek(SeekFrom::Current(26))?;
        meta.vcp = cursor.read_i16::<BigEndian>()?;
    } else if message_type == 31 {
        cursor.seek(SeekFrom::Current(4))?; // ICAO
        meta.millis = cursor.read_i32::<BigEndian>()?;
        meta.julian_date = cursor.read_i16::<BigEndian>()?;
        cursor.seek(SeekFrom::Current(2))?;
        meta.azimuth = cursor.read_f32::<BigEndian>()?;
        cursor.seek(SeekFrom::Current(6))?;
        meta.elevation_num = cursor.read_u8()? as i16;
        cursor.seek(SeekFrom::Current(1))?; // cutSectorNum
        meta.elevation_angle_deg = cursor.read_f32::<BigEndian>()?;
        cursor.seek(SeekFrom::Current(4))?; // radialSpotBlanking(1) + azimuthIndexingValue(2) + dataBlockCount(2) – but 4 aligns to dbp1

        // Read data block pointers (dbp1–dbp9 in wX terminology)
        let dbp1 = cursor.read_u32::<BigEndian>()?;
        cursor.seek(SeekFrom::Current(8))?; // skip dbp2, dbp3
        let dbps = [
            cursor.read_u32::<BigEndian>()?,
            cursor.read_u32::<BigEndian>()?,
            cursor.read_u32::<BigEndian>()?,
            cursor.read_u32::<BigEndian>()?,
            cursor.read_u32::<BigEndian>()?,
            cursor.read_u32::<BigEndian>()?,
        ];

        // Read VCP from volume header block at dbp1
        if dbp1 > 0 {
            let vcp_pos = msg_offset + MESSAGE_HEADER_SIZE + dbp1 as u64 + 40;
            if (vcp_pos + 2) as usize <= cursor.get_ref().len() {
                cursor.seek(SeekFrom::Start(vcp_pos))?;
                meta.vcp = cursor.read_i16::<BigEndian>()?;
            }
        }

        // Keep only the moments used by the nowcast dataset pipeline.
        for &dbp in &dbps {
            if dbp == 0 {
                continue;
            }
            let name_pos = msg_offset + MESSAGE_HEADER_SIZE + dbp as u64 + 1;
            if (name_pos + 3) as usize > cursor.get_ref().len() {
                continue;
            }
            cursor.seek(SeekFrom::Start(name_pos))?;
            let mut name = [0u8; 3];
            cursor.read_exact(&mut name)?;
            let moment = match &name {
                b"REF" => {
                    meta.has_ref = true;
                    meta.reflect_offset = dbp + 28;
                    Some(Level2Moment::Reflectivity)
                }
                b"VEL" => {
                    meta.has_vel = true;
                    meta.velocity_offset = dbp + 28;
                    Some(Level2Moment::Velocity)
                }
                b"ZDR" => Some(Level2Moment::DifferentialReflectivity),
                b"RHO" => Some(Level2Moment::CorrelationCoefficient),
                _ => None,
            };
            if let Some(moment) = moment {
                meta.moment_blocks.push(MomentBlockMeta {
                    moment,
                    pointer: dbp,
                });
            }
        }
    }

    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_moment_block(
        volume: &mut [u8],
        pointer: u32,
        name: &[u8; 3],
        scale: f32,
        offset: f32,
        raw: u8,
    ) {
        let start = FILE_HEADER_SIZE as usize + MESSAGE_HEADER_SIZE as usize + pointer as usize;
        volume[start] = b'D';
        volume[start + 1..start + 4].copy_from_slice(name);
        volume[start + 8..start + 10].copy_from_slice(&1u16.to_be_bytes());
        volume[start + 10..start + 12].copy_from_slice(&500i16.to_be_bytes());
        volume[start + 12..start + 14].copy_from_slice(&250i16.to_be_bytes());
        volume[start + 19] = 8;
        volume[start + 20..start + 24].copy_from_slice(&scale.to_be_bytes());
        volume[start + 24..start + 28].copy_from_slice(&offset.to_be_bytes());
        volume[start + 28] = raw;
    }

    fn one_radial_volume() -> Vec<u8> {
        let mut volume = vec![0u8; FILE_HEADER_SIZE as usize + RADAR_DATA_SIZE as usize];
        let msg = FILE_HEADER_SIZE as usize;
        volume[msg + 12..msg + 14].copy_from_slice(&1210u16.to_be_bytes());
        volume[msg + 15] = 31;
        let payload = msg + MESSAGE_HEADER_SIZE as usize;
        volume[payload + 4..payload + 8].copy_from_slice(&60_000u32.to_be_bytes());
        volume[payload + 8..payload + 10].copy_from_slice(&20_000u16.to_be_bytes());
        volume[payload + 12..payload + 16].copy_from_slice(&180.0f32.to_be_bytes());
        volume[payload + 22] = 1;
        volume[payload + 24..payload + 28].copy_from_slice(&0.5f32.to_be_bytes());

        for (index, pointer) in [128u32, 180, 232, 284].into_iter().enumerate() {
            volume[payload + 44 + index * 4..payload + 48 + index * 4]
                .copy_from_slice(&pointer.to_be_bytes());
        }
        write_moment_block(&mut volume, 128, b"REF", 2.0, 66.0, 100);
        write_moment_block(&mut volume, 180, b"VEL", 2.0, 129.0, 149);
        write_moment_block(&mut volume, 232, b"ZDR", 16.0, 128.0, 144);
        write_moment_block(&mut volume, 284, b"RHO", 10_000.0, 0.0, 200);
        volume
    }

    fn moment_bytes(
        name: &[u8; 3],
        word_size: u8,
        scale: f32,
        offset: f32,
        raw: &[u16],
    ) -> Vec<u8> {
        let mut bytes = vec![0u8; MESSAGE_HEADER_SIZE as usize + 28];
        let header = MESSAGE_HEADER_SIZE as usize;
        bytes[header] = b'D';
        bytes[header + 1..header + 4].copy_from_slice(name);
        bytes[header + 8..header + 10].copy_from_slice(&(raw.len() as u16).to_be_bytes());
        bytes[header + 10..header + 12].copy_from_slice(&500i16.to_be_bytes());
        bytes[header + 12..header + 14].copy_from_slice(&250i16.to_be_bytes());
        bytes[header + 19] = word_size;
        bytes[header + 20..header + 24].copy_from_slice(&scale.to_be_bytes());
        bytes[header + 24..header + 28].copy_from_slice(&offset.to_be_bytes());
        for value in raw {
            if word_size == 8 {
                bytes.push(*value as u8);
            } else {
                bytes.extend_from_slice(&value.to_be_bytes());
            }
        }
        bytes
    }

    fn test_record() -> RecordMeta {
        RecordMeta {
            message_offset: 0,
            _message_type: 31,
            millis: 60_000,
            julian_date: 20_000,
            elevation_num: 1,
            elevation_angle_deg: 0.5,
            azimuth: 180.0,
            vcp: 212,
            has_ref: true,
            has_vel: false,
            reflect_offset: 0,
            velocity_offset: 0,
            moment_blocks: Vec::new(),
        }
    }

    #[test]
    fn decodes_reflectivity_calibration_and_missing_gates() {
        let bytes = moment_bytes(b"REF", 8, 2.0, 66.0, &[1, 66, 100]);
        let block = MomentBlockMeta {
            moment: Level2Moment::Reflectivity,
            pointer: 0,
        };
        let radial = decode_moment_block(&bytes, &test_record(), &block).unwrap();
        assert_eq!(radial.first_gate_m, 500.0);
        assert_eq!(radial.gate_spacing_m, 250.0);
        assert_eq!(radial.values, vec![None, Some(0.0), Some(17.0)]);
    }

    #[test]
    fn decodes_16_bit_velocity_and_converts_to_knots() {
        let bytes = moment_bytes(b"VEL", 16, 2.0, 129.0, &[149]);
        let block = MomentBlockMeta {
            moment: Level2Moment::Velocity,
            pointer: 0,
        };
        let radial = decode_moment_block(&bytes, &test_record(), &block).unwrap();
        assert!((radial.values[0].unwrap() - 19.438_445).abs() < 0.001);
    }

    #[test]
    fn decodes_four_level2_moments_from_one_volume() {
        let moments = decode_moments(&one_radial_volume()).unwrap();
        assert_eq!(moments.radials.len(), 4);
        assert_eq!(
            moments.radials[&Level2Moment::Reflectivity][0].values,
            vec![Some(17.0)]
        );
        assert!(
            (moments.radials[&Level2Moment::Velocity][0].values[0].unwrap() - 19.438_445).abs()
                < 0.001
        );
        assert_eq!(
            moments.radials[&Level2Moment::DifferentialReflectivity][0].values,
            vec![Some(1.0)]
        );
        assert_eq!(
            moments.radials[&Level2Moment::CorrelationCoefficient][0].values,
            vec![Some(0.02)]
        );
    }
}
