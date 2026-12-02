use figmend_model::ColorSpec;
use palette::color_difference::Ciede2000;
use palette::convert::FromColorUnclamped;
use palette::white_point::D65;
use palette::{Lab, LinSrgb, Srgb};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Okabe–Ito 8-color colorblind-safe scientific reference palette (sRGB8).
pub const OKABE_ITO_SRGB8: &[[u8; 3]; 8] = &[
    [0, 114, 178],   // Blue (#0072B2)
    [213, 94, 0],    // Vermilion (#D55E00)
    [0, 158, 115],   // Bluish Green (#009E73)
    [230, 159, 0],   // Orange (#E69F00)
    [86, 180, 233],  // Sky Blue (#56B4E9)
    [204, 121, 167], // Reddish Purple (#CC79A7)
    [240, 228, 66],  // Yellow (#F0E442)
    [0, 0, 0],       // Black (#000000)
];

/// Paul Tol Bright 7-color colorblind-safe scientific reference palette (sRGB8).
pub const PAUL_TOL_BRIGHT_SRGB8: &[[u8; 3]; 7] = &[
    [68, 119, 170],  // #4477AA
    [238, 102, 119], // #EE6677
    [34, 136, 51],   // #228833
    [204, 187, 68],  // #CCBB44
    [102, 204, 238], // #66CCEE
    [170, 51, 119],  // #AA3377
    [187, 187, 187], // #BBBBBB
];

/// Machado, Oliveira & Fernandes (2009) IEEE TVCG 100%-severity protanopia matrix (in linear RGB).
const MACHADO_PROTANOPIA_100: [[f64; 3]; 3] = [
    [0.152_286, 1.052_583, -0.204_868],
    [0.114_503, 0.786_281, 0.099_216],
    [-0.003_882, -0.048_116, 1.051_998],
];

/// Machado, Oliveira & Fernandes (2009) IEEE TVCG 100%-severity deuteranopia matrix (in linear RGB).
const MACHADO_DEUTERANOPIA_100: [[f64; 3]; 3] = [
    [0.367_322, 0.860_646, -0.227_968],
    [0.280_085, 0.672_501, 0.047_413],
    [-0.011_820, 0.042_940, 0.968_881],
];

/// Machado, Oliveira & Fernandes (2009) 100%-severity tritanopia matrix (in linear RGB).
const MACHADO_TRITANOPIA_100: [[f64; 3]; 3] = [
    [1.255_528, -0.076_749, -0.178_779],
    [-0.078_411, 0.930_809, 0.147_602],
    [0.004_733, 0.691_367, 0.303_900],
];

/// How a preview is altered to show a figure as some readers see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VisionSimulation {
    Deuteranopia,
    Protanopia,
    Tritanopia,
    /// A greyscale print (relative luminance).
    Greyscale,
}

/// The sRGB colour `rgb8` appears as under `sim`.
pub fn simulate_srgb8(rgb8: [u8; 3], sim: VisionSimulation) -> [u8; 3] {
    let lin: LinSrgb<f64> = Srgb::new(
        f64::from(rgb8[0]) / 255.0,
        f64::from(rgb8[1]) / 255.0,
        f64::from(rgb8[2]) / 255.0,
    )
    .into_linear();
    let m = match sim {
        VisionSimulation::Deuteranopia => &MACHADO_DEUTERANOPIA_100,
        VisionSimulation::Protanopia => &MACHADO_PROTANOPIA_100,
        VisionSimulation::Tritanopia => &MACHADO_TRITANOPIA_100,
        VisionSimulation::Greyscale => &[[0.2126, 0.7152, 0.0722]; 3],
    };
    let ch = |row: &[f64; 3]| {
        (row[0] * lin.red + row[1] * lin.green + row[2] * lin.blue).clamp(0.0, 1.0)
    };
    let out: Srgb<f64> = Srgb::from_linear(LinSrgb::new(ch(&m[0]), ch(&m[1]), ch(&m[2])));
    let to8 = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    [to8(out.red), to8(out.green), to8(out.blue)]
}

/// `#RRGGBB` for an sRGB colour.
pub fn hex_color(rgb8: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb8[0], rgb8[1], rgb8[2])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CvdKind {
    Deuteranopia,
    Protanopia,
}

/// Pairwise colorblind contrast failure detected in a categorical palette.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CvdPairViolation {
    pub color_a: ColorSpec,
    pub color_b: ColorSpec,
    pub worst_kind: CvdKind,
    pub deuteranopia_delta_e: f64,
    pub protanopia_delta_e: f64,
    pub normal_delta_e: f64,
}

impl CvdPairViolation {
    #[inline]
    pub fn worst_delta_e(&self) -> f64 {
        self.deuteranopia_delta_e.min(self.protanopia_delta_e)
    }
}

/// Simulates 100%-severity deuteranopia or protanopia in linear sRGB (Machado et al. 2009)
/// and returns CIE `L*a*b*` (D65).
pub fn simulate_cvd_lab(rgb8: [u8; 3], kind: CvdKind) -> Lab<D65, f64> {
    let srgb = Srgb::new(
        f64::from(rgb8[0]) / 255.0,
        f64::from(rgb8[1]) / 255.0,
        f64::from(rgb8[2]) / 255.0,
    );
    let lin: LinSrgb<f64> = srgb.into_linear();
    let m = match kind {
        CvdKind::Deuteranopia => &MACHADO_DEUTERANOPIA_100,
        CvdKind::Protanopia => &MACHADO_PROTANOPIA_100,
    };
    let r = (m[0][0] * lin.red + m[0][1] * lin.green + m[0][2] * lin.blue).clamp(0.0, 1.0);
    let g = (m[1][0] * lin.red + m[1][1] * lin.green + m[1][2] * lin.blue).clamp(0.0, 1.0);
    let b = (m[2][0] * lin.red + m[2][1] * lin.green + m[2][2] * lin.blue).clamp(0.0, 1.0);
    Lab::from_color_unclamped(LinSrgb::new(r, g, b))
}

/// Converts sRGB8 directly to CIE `L*a*b*` (D65) for normal-vision CIEDE2000 comparison.
pub fn srgb8_to_lab(rgb8: [u8; 3]) -> Lab<D65, f64> {
    let srgb = Srgb::new(
        f64::from(rgb8[0]) / 255.0,
        f64::from(rgb8[1]) / 255.0,
        f64::from(rgb8[2]) / 255.0,
    );
    Lab::from_color_unclamped(srgb.into_linear())
}

/// Computes `(normal_de00, deuteranopia_de00, protanopia_de00)` for two sRGB8 colors.
pub fn pairwise_cvd_ciede2000(a: [u8; 3], b: [u8; 3]) -> (f64, f64, f64) {
    let norm = srgb8_to_lab(a).difference(srgb8_to_lab(b));
    let deut = simulate_cvd_lab(a, CvdKind::Deuteranopia)
        .difference(simulate_cvd_lab(b, CvdKind::Deuteranopia));
    let prot = simulate_cvd_lab(a, CvdKind::Protanopia)
        .difference(simulate_cvd_lab(b, CvdKind::Protanopia));
    (norm, deut, prot)
}

/// Returns `true` if `rgb8` is chromatic enough (`C* >= 8.0` in CIE `L*a*b*`) to be part of a
/// color-coded categorical data series rather than neutral black/white/gray structural axes.
pub fn is_chromatic_series_color(rgb8: [u8; 3]) -> bool {
    let lab = srgb8_to_lab(rgb8);
    lab.a.hypot(lab.b) >= 8.0
}

/// Evaluates distinct chromatic colors within a panel or artboard and returns any pairs that are
/// distinguishable in normal vision (`normal_de00 >= min_delta_e`) yet collapse below `min_delta_e`
/// under deuteranopia or protanopia.
pub fn check_categorical_palette_cvd(
    colors: &[ColorSpec],
    min_delta_e: f64,
) -> Vec<CvdPairViolation> {
    let mut unique: Vec<(ColorSpec, [u8; 3])> = Vec::new();
    for &c in colors {
        let rgb = c.to_approx_srgb8();
        if !is_chromatic_series_color(rgb) {
            continue;
        }
        if !unique
            .iter()
            .any(|(_, prev)| srgb8_to_lab(*prev).difference(srgb8_to_lab(rgb)) < 1.5)
        {
            unique.push((c, rgb));
        }
    }

    let mut violations = Vec::new();
    for i in 0..unique.len() {
        for j in (i + 1)..unique.len() {
            let (ca, ra) = unique[i];
            let (cb, rb) = unique[j];
            let (norm, deut, prot) = pairwise_cvd_ciede2000(ra, rb);
            if norm >= min_delta_e && (deut < min_delta_e || prot < min_delta_e) {
                let worst_kind = if deut <= prot {
                    CvdKind::Deuteranopia
                } else {
                    CvdKind::Protanopia
                };
                violations.push(CvdPairViolation {
                    color_a: ca,
                    color_b: cb,
                    worst_kind,
                    deuteranopia_delta_e: deut,
                    protanopia_delta_e: prot,
                    normal_delta_e: norm,
                });
            }
        }
    }
    violations
}

/// Generates a synchronized vector-only remapping from `chromatic_colors` onto distinct
/// Okabe–Ito reference colors (`ColorSpec::Rgb`) guaranteeing pairwise CVD $\Delta E_{00} \ge \text{min\_delta\_e}$.
pub fn suggest_okabe_ito_remap(
    chromatic_colors: &[ColorSpec],
    min_delta_e: f64,
) -> Vec<(ColorSpec, ColorSpec)> {
    let mut unique: Vec<(ColorSpec, [u8; 3])> = Vec::new();
    for &c in chromatic_colors {
        let rgb = c.to_approx_srgb8();
        if !is_chromatic_series_color(rgb) {
            continue;
        }
        if !unique.iter().any(|(_, prev)| *prev == rgb) {
            unique.push((c, rgb));
        }
    }

    let mut chosen_targets: Vec<[u8; 3]> = Vec::with_capacity(unique.len());
    let mut mappings = Vec::new();

    for (orig_spec, orig_rgb) in unique {
        // Pick the closest unused Okabe-Ito chromatic color that keeps >= min_delta_e from all already-chosen colors
        let mut best_candidate: Option<([u8; 3], f64)> = None;
        for &cand in &OKABE_ITO_SRGB8[..7] {
            if chosen_targets.contains(&cand) {
                continue;
            }
            let safe_with_chosen = chosen_targets.iter().all(|&existing| {
                let (_, deut, prot) = pairwise_cvd_ciede2000(existing, cand);
                deut.min(prot) >= min_delta_e
            });
            if !safe_with_chosen {
                continue;
            }
            let dist = srgb8_to_lab(orig_rgb).difference(srgb8_to_lab(cand));
            if best_candidate.is_none_or(|(_, best_d)| dist < best_d) {
                best_candidate = Some((cand, dist));
            }
        }

        if let Some((target_rgb, _)) = best_candidate {
            chosen_targets.push(target_rgb);
            if target_rgb != orig_rgb {
                mappings.push((
                    orig_spec,
                    ColorSpec::Rgb {
                        r: target_rgb[0],
                        g: target_rgb[1],
                        b: target_rgb[2],
                    },
                ));
            }
        }
    }
    mappings
}
