use meso_render::refs::ColorStop;

#[derive(Clone, Copy)]
pub enum Source {
    Ensemble,
    Thunder,
    Grefs4Hour,
}

#[derive(Clone, Copy)]
pub enum LayerKind {
    Mask {
        threshold: f32,
        color: [u8; 4],
    },
    Contours {
        levels: &'static [f32],
        color: [f64; 4],
        label_multiplier: f32,
    },
    Vectors {
        north: &'static str,
    },
}

pub struct Layer {
    pub label: &'static str,
    pub field: &'static str,
    pub kind: LayerKind,
    pub enabled: bool,
}

pub struct Product {
    pub id: &'static str,
    pub label: &'static str,
    pub field: &'static str,
    pub source: Source,
    pub member: bool,
    pub multiplier: f32,
    pub units: &'static str,
    pub colors: &'static [ColorStop],
    pub layers: &'static [Layer],
}

pub struct Category {
    pub name: &'static str,
    pub products: &'static [Product],
}

macro_rules! colors {
    ($(($value:expr, $rgb:expr)),+ $(,)?) => {
        &[$(ColorStop { value: $value, rgb: $rgb }),+]
    };
}

const PROBABILITY: &[ColorStop] = colors![
    (10.0, [128, 179, 255]),
    (20.0, [77, 115, 217]),
    (30.0, [26, 51, 179]),
    (40.0, [128, 255, 128]),
    (50.0, [70, 179, 70]),
    (60.0, [13, 102, 13]),
    (70.0, [255, 255, 102]),
    (80.0, [210, 140, 51]),
    (90.0, [166, 26, 0]),
    (100.1, [166, 26, 0]),
];
const TORNADO_PROBABILITY: &[ColorStop] = colors![
    (2.0, [93, 166, 77]),
    (5.0, [160, 116, 95]),
    (10.0, [250, 225, 96]),
    (15.0, [235, 81, 39]),
    (30.0, [187, 48, 246]),
    (45.0, [108, 73, 160]),
    (60.0, [165, 207, 227]),
];
const SEVERE_PROBABILITY: &[ColorStop] = colors![
    (5.0, [160, 116, 95]),
    (15.0, [250, 225, 96]),
    (30.0, [235, 81, 39]),
    (45.0, [187, 48, 246]),
    (60.0, [108, 73, 160]),
];
const MOISTURE: &[ColorStop] = colors![
    (0.0, [255, 255, 255]),
    (0.4, [175, 159, 131]),
    (0.5, [143, 125, 105]),
    (0.6, [111, 92, 78]),
    (0.7, [80, 59, 52]),
    (0.8, [223, 234, 172]),
    (0.9, [213, 228, 156]),
    (1.0, [184, 232, 161]),
    (1.2, [142, 189, 128]),
    (1.4, [100, 147, 95]),
    (1.6, [60, 105, 62]),
    (1.8, [23, 62, 29]),
    (2.0, [111, 158, 171]),
    (2.2, [94, 139, 148]),
    (2.4, [79, 120, 126]),
    (2.6, [62, 100, 104]),
    (2.8, [46, 80, 80]),
    (3.0, [115, 71, 110]),
];
const SEVERE: &[ColorStop] = colors![
    (0.1, [204, 204, 204]),
    (0.2, [191, 191, 191]),
    (0.3, [179, 179, 179]),
    (0.4, [166, 166, 166]),
    (0.5, [153, 153, 153]),
    (0.6, [140, 140, 140]),
    (0.7, [128, 128, 128]),
    (0.8, [115, 115, 115]),
    (0.9, [102, 102, 102]),
    (1.0, [128, 179, 255]),
    (1.1, [116, 164, 246]),
    (1.2, [105, 150, 238]),
    (1.3, [94, 136, 230]),
    (1.4, [82, 122, 221]),
    (1.5, [71, 108, 212]),
    (1.6, [60, 94, 204]),
    (1.7, [48, 79, 195]),
    (1.8, [37, 65, 187]),
    (1.9, [26, 51, 179]),
    (2.0, [128, 255, 128]),
    (2.2, [115, 238, 115]),
    (2.4, [102, 221, 102]),
    (2.6, [89, 204, 89]),
    (2.8, [77, 187, 77]),
    (3.0, [64, 170, 64]),
    (3.2, [51, 153, 51]),
    (3.4, [38, 136, 38]),
    (3.6, [26, 119, 26]),
    (3.8, [13, 102, 13]),
    (4.0, [255, 255, 102]),
    (4.4, [245, 229, 91]),
    (4.8, [235, 204, 79]),
    (5.2, [225, 179, 68]),
    (5.6, [215, 153, 57]),
    (6.0, [205, 128, 45]),
    (6.4, [196, 102, 34]),
    (6.8, [186, 77, 23]),
    (7.2, [176, 51, 11]),
    (7.6, [166, 26, 0]),
    (8.0, [255, 153, 255]),
    (8.4, [238, 137, 238]),
    (8.8, [221, 121, 221]),
    (9.2, [204, 105, 204]),
    (9.6, [187, 88, 187]),
    (10.0, [170, 72, 170]),
    (10.4, [153, 56, 153]),
    (10.8, [136, 40, 136]),
    (11.2, [119, 24, 119]),
    (11.6, [102, 8, 102]),
    (12.0, [102, 8, 102]),
];
const SNOW: &[ColorStop] = colors![
    (0.1, [204, 204, 204]),
    (0.25, [170, 170, 170]),
    (0.5, [136, 136, 136]),
    (0.75, [102, 102, 102]),
    (1.0, [128, 179, 255]),
    (1.25, [94, 136, 230]),
    (1.5, [60, 94, 204]),
    (1.75, [26, 51, 179]),
    (2.0, [255, 153, 255]),
    (2.5, [204, 105, 204]),
    (3.0, [153, 56, 153]),
    (3.5, [102, 8, 102]),
    (4.0, [102, 8, 102]),
];
const FIRE: &[ColorStop] = colors![
    (40.0, [204, 204, 204]),
    (42.5, [170, 170, 170]),
    (45.0, [136, 136, 136]),
    (47.5, [102, 102, 102]),
    (50.0, [128, 179, 255]),
    (52.5, [94, 136, 230]),
    (55.0, [60, 94, 204]),
    (57.5, [26, 51, 179]),
    (60.0, [128, 255, 128]),
    (62.5, [89, 204, 89]),
    (65.0, [51, 153, 51]),
    (67.5, [13, 102, 13]),
    (70.0, [255, 255, 102]),
    (72.5, [225, 179, 68]),
    (75.0, [196, 102, 34]),
    (77.5, [166, 26, 0]),
    (80.0, [255, 153, 255]),
    (85.0, [204, 105, 204]),
    (90.0, [153, 56, 153]),
    (95.0, [102, 8, 102]),
    (100.0, [102, 8, 102]),
];
const QPF: &[ColorStop] = colors![
    (0.01, [199, 231, 192]),
    (0.1, [161, 227, 155]),
    (0.25, [116, 196, 118]),
    (0.5, [49, 163, 83]),
    (0.75, [0, 109, 44]),
    (1.0, [255, 250, 138]),
    (1.25, [255, 204, 79]),
    (1.5, [254, 141, 60]),
    (1.75, [252, 78, 42]),
    (2.0, [214, 26, 28]),
    (2.5, [173, 0, 38]),
    (3.0, [105, 0, 0]),
    (4.0, [255, 170, 250]),
    (5.0, [255, 131, 249]),
    (7.0, [255, 87, 247]),
    (10.0, [230, 25, 249]),
    (15.0, [148, 0, 204]),
];
const HELICITY: &[ColorStop] = colors![
    (25.0, [204, 204, 204]),
    (30.0, [179, 179, 179]),
    (35.0, [153, 153, 153]),
    (40.0, [128, 128, 128]),
    (45.0, [102, 102, 102]),
    (50.0, [128, 179, 255]),
    (55.0, [102, 147, 236]),
    (60.0, [77, 115, 217]),
    (65.0, [51, 83, 198]),
    (70.0, [26, 51, 179]),
    (75.0, [128, 255, 128]),
    (90.0, [99, 217, 99]),
    (105.0, [70, 179, 70]),
    (120.0, [41, 140, 41]),
    (135.0, [13, 102, 13]),
    (150.0, [255, 255, 102]),
    (180.0, [233, 198, 77]),
    (210.0, [210, 140, 51]),
    (240.0, [188, 83, 26]),
    (270.0, [166, 26, 0]),
    (300.0, [255, 153, 255]),
    (340.0, [217, 117, 217]),
    (380.0, [179, 80, 179]),
    (420.0, [140, 44, 140]),
    (460.0, [102, 8, 102]),
    (500.0, [102, 8, 102]),
];
const REFLECTIVITY: &[ColorStop] = colors![
    (10.0, [218, 226, 241]),
    (12.5, [181, 196, 227]),
    (15.0, [144, 167, 214]),
    (17.5, [106, 137, 200]),
    (20.0, [71, 108, 187]),
    (22.5, [39, 79, 174]),
    (25.0, [37, 79, 93]),
    (27.5, [78, 118, 77]),
    (30.0, [126, 154, 115]),
    (32.5, [173, 191, 143]),
    (35.0, [253, 243, 132]),
    (37.5, [240, 212, 110]),
    (40.0, [228, 181, 89]),
    (42.5, [217, 152, 68]),
    (45.0, [205, 121, 51]),
    (47.5, [195, 92, 36]),
    (50.0, [187, 39, 26]),
    (52.5, [147, 29, 21]),
    (55.0, [108, 20, 19]),
    (57.5, [147, 62, 168]),
    (60.0, [119, 44, 155]),
    (62.5, [89, 25, 141]),
    (65.0, [130, 130, 130]),
    (67.5, [180, 180, 180]),
];

const PROB_LEVELS: &[f32] = &[0.1, 0.3, 0.5, 0.7, 0.9];
const BLACK: [f64; 4] = [0.0, 0.0, 0.0, 1.0];
const RED: [f64; 4] = [0.67, 0.0, 0.0, 1.0];
const PURPLE: [f64; 4] = [0.36, 0.05, 0.38, 1.0];

const TOR_CONTOURS: &[Layer] = &[Layer {
    label: "Probability contours (%)",
    field: "tor_prob",
    kind: LayerKind::Contours {
        levels: &[1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 45.0, 60.0],
        color: BLACK,
        label_multiplier: 1.0,
    },
    enabled: true,
}];
const WIND_CONTOURS: &[Layer] = &[Layer {
    label: "Probability contours (%)",
    field: "wind_prob",
    kind: LayerKind::Contours {
        levels: &[2.0, 5.0, 15.0, 30.0, 45.0, 60.0],
        color: BLACK,
        label_multiplier: 1.0,
    },
    enabled: true,
}];
const HAIL_CONTOURS: &[Layer] = &[Layer {
    label: "Probability contours (%)",
    field: "hail_prob",
    kind: LayerKind::Contours {
        levels: &[2.0, 5.0, 15.0, 30.0, 45.0, 60.0],
        color: BLACK,
        label_multiplier: 1.0,
    },
    enabled: true,
}];
const PWAT_LAYERS: &[Layer] = &[
    Layer {
        label: "Reflectivity > 40 dBZ",
        field: "cref_max",
        kind: LayerKind::Mask {
            threshold: 40.0,
            color: [187, 39, 149, 153],
        },
        enabled: false,
    },
    Layer {
        label: "700 mb wind barbs (kt)",
        field: "u700_mean",
        kind: LayerKind::Vectors { north: "v700_mean" },
        enabled: true,
    },
];
const PWAT_PROB_LAYERS: &[Layer] = &[
    Layer {
        label: "Reflectivity > 40 dBZ",
        field: "cref_max",
        kind: LayerKind::Mask {
            threshold: 40.0,
            color: [0, 0, 0, 153],
        },
        enabled: false,
    },
    Layer {
        label: "700 mb wind barbs (kt)",
        field: "u700_mean",
        kind: LayerKind::Vectors { north: "v700_mean" },
        enabled: true,
    },
];
const STP_LAYERS: &[Layer] = &[
    Layer {
        label: "1-h max UH > 75 m²/s²",
        field: "uh25_01h_max_max",
        kind: LayerKind::Mask {
            threshold: 75.0,
            color: [0, 0, 0, 153],
        },
        enabled: false,
    },
    Layer {
        label: "0–6 km shear magnitude (kt)",
        field: "shrmag06_mean",
        kind: LayerKind::Contours {
            levels: &[
                30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 100.0, 110.0, 120.0, 130.0, 140.0, 150.0,
            ],
            color: PURPLE,
            label_multiplier: 1.0,
        },
        enabled: false,
    },
    Layer {
        label: "0–6 km shear barbs (kt)",
        field: "ushr06_mean",
        kind: LayerKind::Vectors {
            north: "vshr06_mean",
        },
        enabled: false,
    },
];
const FIRE_LAYERS: &[Layer] = &[
    Layer {
        label: "32 °F contour",
        field: "t2m_mean",
        kind: LayerKind::Contours {
            levels: &[32.0],
            color: [0.0, 0.0, 0.77, 1.0],
            label_multiplier: 1.0,
        },
        enabled: false,
    },
    Layer {
        label: "60 °F contour",
        field: "t2m_mean",
        kind: LayerKind::Contours {
            levels: &[60.0],
            color: [0.73, 0.15, 0.1, 1.0],
            label_multiplier: 1.0,
        },
        enabled: false,
    },
];
const QPF_LAYERS: &[Layer] = &[
    Layer {
        label: "40 km NMEP > 1 in",
        field: "qpf_03h_acc_nmep_r013_t>001",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: BLACK,
        },
        enabled: true,
    },
    Layer {
        label: "40 km NMEP > 3 in",
        field: "qpf_03h_acc_nmep_r013_t>003",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: RED,
        },
        enabled: false,
    },
];
const UH_LAYERS: &[Layer] = &[
    Layer {
        label: "40 km NMEP > 99.85th percentile",
        field: "uh25_04h_max_overlap_nmep_r013_t>99.85p",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: BLACK,
        },
        enabled: true,
    },
    Layer {
        label: "40 km NMEP > 99.95th percentile",
        field: "uh25_04h_max_overlap_nmep_r013_t>99.95p",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: RED,
        },
        enabled: false,
    },
];
const MEMBER_LAYERS: &[Layer] = &[
    Layer {
        label: "UH NMEP > 99.85th percentile",
        field: "uh25_04h_max_overlap_nmep_r013_t>99.85p",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: BLACK,
        },
        enabled: false,
    },
    Layer {
        label: "UH NMEP > 99.95th percentile",
        field: "uh25_04h_max_overlap_nmep_r013_t>99.95p",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: RED,
        },
        enabled: false,
    },
    Layer {
        label: "Updraft NMEP > 20 m/s",
        field: "wmax_04h_max_overlap_nmep_r013_t020",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: BLACK,
        },
        enabled: false,
    },
    Layer {
        label: "Updraft NMEP > 30 m/s",
        field: "wmax_04h_max_overlap_nmep_r013_t030",
        kind: LayerKind::Contours {
            levels: PROB_LEVELS,
            label_multiplier: 100.0,
            color: RED,
        },
        enabled: false,
    },
];

macro_rules! product {
    ($id:expr, $label:expr, $field:expr, $source:expr, $member:expr, $factor:expr, $units:expr, $colors:expr, $layers:expr) => {
        Product {
            id: $id,
            label: $label,
            field: $field,
            source: $source,
            member: $member,
            multiplier: $factor,
            units: $units,
            colors: $colors,
            layers: $layers,
        }
    };
}

pub static CATEGORIES: &[Category] = &[
    Category {
        name: "SPC Guidance",
        products: &[
            product!(
                "thunder",
                "1-h Thunder Probability",
                "thunder_prob",
                Source::Thunder,
                false,
                1.0,
                "%",
                PROBABILITY,
                &[]
            ),
            product!(
                "grefs_tor4",
                "GREFS 4-h Tornado Probability",
                "tor_prob",
                Source::Grefs4Hour,
                false,
                1.0,
                "%",
                TORNADO_PROBABILITY,
                TOR_CONTOURS
            ),
            product!(
                "grefs_wind4",
                "GREFS 4-h Wind Probability",
                "wind_prob",
                Source::Grefs4Hour,
                false,
                1.0,
                "%",
                SEVERE_PROBABILITY,
                WIND_CONTOURS
            ),
            product!(
                "grefs_hail4",
                "GREFS 4-h Hail Probability",
                "hail_prob",
                Source::Grefs4Hour,
                false,
                1.0,
                "%",
                SEVERE_PROBABILITY,
                HAIL_CONTOURS
            ),
        ],
    },
    Category {
        name: "Synoptic",
        products: &[
            product!(
                "pwat",
                "Mean Precipitable Water and 700 mb Wind",
                "pwat_mean",
                Source::Ensemble,
                false,
                1.0,
                "in",
                MOISTURE,
                PWAT_LAYERS
            ),
            product!(
                "pwat_prob",
                "P[Precipitable Water 0.5–0.8 in]",
                "pwat_prob_t>0p500_t<0p800",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                PWAT_PROB_LAYERS
            ),
        ],
    },
    Category {
        name: "Severe",
        products: &[
            product!(
                "stp",
                "Mean Fixed-Layer Significant Tornado Parameter",
                "stp_fixed_mean",
                Source::Ensemble,
                false,
                1.0,
                "",
                SEVERE,
                STP_LAYERS
            ),
            product!(
                "stp_prob1",
                "P[Fixed-Layer STP > 1]",
                "stp_fixed_prob_t>001",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                STP_LAYERS
            ),
            product!(
                "stp_prob3",
                "P[Fixed-Layer STP > 3]",
                "stp_fixed_prob_t>003",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                STP_LAYERS
            ),
        ],
    },
    Category {
        name: "Winter",
        products: &[
            product!(
                "snow1",
                "1-h Snowfall Mean",
                "snow_01h_acc_mean",
                Source::Ensemble,
                false,
                1.0,
                "in",
                SNOW,
                &[]
            ),
            product!(
                "snow_prob1",
                "P[1-h Snowfall > 1 in]",
                "snow_01h_acc_prob_t>001",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                &[]
            ),
            product!(
                "snow_prob2",
                "P[1-h Snowfall > 2 in]",
                "snow_01h_acc_prob_t>002",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                &[]
            ),
        ],
    },
    Category {
        name: "Fire",
        products: &[
            product!(
                "fosberg",
                "Fosberg Index Mean",
                "fosberg_mean",
                Source::Ensemble,
                false,
                1.0,
                "",
                FIRE,
                FIRE_LAYERS
            ),
            product!(
                "fosberg_min",
                "Fosberg Index Minimum",
                "fosberg_min",
                Source::Ensemble,
                false,
                1.0,
                "",
                FIRE,
                FIRE_LAYERS
            ),
            product!(
                "fosberg_max",
                "Fosberg Index Maximum",
                "fosberg_max",
                Source::Ensemble,
                false,
                1.0,
                "",
                FIRE,
                FIRE_LAYERS
            ),
            product!(
                "fosberg_prob50",
                "P[Fosberg Index > 50]",
                "fosberg_prob_t>050",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                FIRE_LAYERS
            ),
            product!(
                "fosberg_prob75",
                "P[Fosberg Index > 75]",
                "fosberg_prob_t>075",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                FIRE_LAYERS
            ),
        ],
    },
    Category {
        name: "Precipitation",
        products: &[
            product!(
                "qpf3",
                "3-h QPF Mean",
                "qpf_03h_acc_mean",
                Source::Ensemble,
                false,
                1.0,
                "in",
                QPF,
                QPF_LAYERS
            ),
            product!(
                "qpf3_pm",
                "3-h QPF Probability-Matched Mean",
                "qpf_03h_acc_pmmean",
                Source::Ensemble,
                false,
                1.0,
                "in",
                QPF,
                QPF_LAYERS
            ),
            product!(
                "qpf3_max",
                "3-h QPF Maximum",
                "qpf_03h_acc_max",
                Source::Ensemble,
                false,
                1.0,
                "in",
                QPF,
                QPF_LAYERS
            ),
            product!(
                "qpf6",
                "6-h QPF Mean",
                "qpf_06h_acc_mean",
                Source::Ensemble,
                false,
                1.0,
                "in",
                QPF,
                &[]
            ),
            product!(
                "qpf6_pm",
                "6-h QPF Probability-Matched Mean",
                "qpf_06h_acc_pmmean",
                Source::Ensemble,
                false,
                1.0,
                "in",
                QPF,
                &[]
            ),
            product!(
                "qpf6_max",
                "6-h QPF Maximum",
                "qpf_06h_acc_max",
                Source::Ensemble,
                false,
                1.0,
                "in",
                QPF,
                &[]
            ),
            product!(
                "qpf1_prob",
                "P[1-h QPF > 0.01 in]",
                "qpf_01h_acc_prob_t>0p010",
                Source::Ensemble,
                false,
                100.0,
                "%",
                PROBABILITY,
                &[]
            ),
        ],
    },
    Category {
        name: "Storm Attributes",
        products: &[product!(
            "uh4",
            "4-h Maximum 2–5 km UH",
            "uh25_04h_max_overlap_max",
            Source::Ensemble,
            false,
            1.0,
            "m²/s²",
            HELICITY,
            UH_LAYERS
        )],
    },
    Category {
        name: "Members",
        products: &[product!(
            "member_cref",
            "Member Composite Reflectivity",
            "cref",
            Source::Ensemble,
            true,
            1.0,
            "dBZ",
            REFLECTIVITY,
            MEMBER_LAYERS
        )],
    },
];

pub fn product(id: &str) -> Option<&'static Product> {
    CATEGORIES
        .iter()
        .flat_map(|cat| cat.products)
        .find(|p| p.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_unique_ids_and_ordered_scales() {
        let products: Vec<_> = CATEGORIES.iter().flat_map(|c| c.products).collect();
        for (i, p) in products.iter().enumerate() {
            assert!(!products[..i].iter().any(|other| other.id == p.id));
            assert!(p.colors.windows(2).all(|s| s[0].value < s[1].value));
        }
    }
}
