use serde::{Deserialize, Serialize};

/// Exact conversion constants (`1 in = 25.4 mm = 72 pt`).
pub const PT_PER_INCH: f64 = 72.0;
pub const MM_PER_INCH: f64 = 25.4;
pub const MM_PER_PT: f64 = MM_PER_INCH / PT_PER_INCH;
pub const PT_PER_MM: f64 = PT_PER_INCH / MM_PER_INCH;

/// Convert PDF points to millimeters (`1 pt = 25.4 / 72.0 mm`).
#[inline]
pub fn pt_to_mm(pt: f64) -> f64 {
    pt * MM_PER_PT
}

/// Convert millimeters to PDF points (`1 mm = 72.0 / 25.4 pt`).
#[inline]
pub fn mm_to_pt(mm: f64) -> f64 {
    mm * PT_PER_MM
}

/// Normalized axis-aligned rectangle in millimeters with top-left origin and `+Y` pointing down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RectMm {
    pub x_mm: f64,
    pub y_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
}

impl RectMm {
    #[inline]
    pub const fn new(x_mm: f64, y_mm: f64, width_mm: f64, height_mm: f64) -> Self {
        Self {
            x_mm,
            y_mm,
            width_mm,
            height_mm,
        }
    }

    #[inline]
    pub fn right_mm(&self) -> f64 {
        self.x_mm + self.width_mm
    }

    #[inline]
    pub fn bottom_mm(&self) -> f64 {
        self.y_mm + self.height_mm
    }

    /// Convert a PDF box `[llx, lly, urx, ury]` (`+Y` up, in user-space units scaled by `user_unit`)
    /// relative to the page's reference origin box (`media_box_pt`) into a normalized top-left
    /// `+Y`-down `RectMm`.
    pub fn from_pdf_box(box_pt: [f64; 4], reference_box_pt: [f64; 4], user_unit: f64) -> Self {
        let unit = if user_unit.is_finite() && user_unit > 0.0 {
            user_unit
        } else {
            1.0
        };
        let x0 = box_pt[0].min(box_pt[2]);
        let y0 = box_pt[1].min(box_pt[3]);
        let x1 = box_pt[0].max(box_pt[2]);
        let y1 = box_pt[1].max(box_pt[3]);

        let ref_x0 = reference_box_pt[0].min(reference_box_pt[2]);
        let ref_y1 = reference_box_pt[1].max(reference_box_pt[3]);

        let left_pt = (x0 - ref_x0) * unit;
        let top_pt = (ref_y1 - y1) * unit;
        let width_pt = (x1 - x0) * unit;
        let height_pt = (y1 - y0) * unit;

        Self {
            x_mm: pt_to_mm(left_pt),
            y_mm: pt_to_mm(top_pt),
            width_mm: pt_to_mm(width_pt),
            height_mm: pt_to_mm(height_pt),
        }
    }

    /// Convert a `kurbo::Rect` already in top-left `+Y`-down PDF points into `RectMm`.
    pub fn from_top_left_pt_rect(rect: hayro::kurbo::Rect) -> Self {
        let x0 = rect.x0.min(rect.x1);
        let y0 = rect.y0.min(rect.y1);
        let w = (rect.x1 - rect.x0).abs();
        let h = (rect.y1 - rect.y0).abs();
        Self {
            x_mm: pt_to_mm(x0),
            y_mm: pt_to_mm(y0),
            width_mm: pt_to_mm(w),
            height_mm: pt_to_mm(h),
        }
    }
}

/// 2D affine transformation matrix `[a, b, c, d, e, f]` mapping `(x, y)` to
/// `(a*x + c*y + e, b*x + d*y + f)`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Matrix2D(pub [f64; 6]);

impl Default for Matrix2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix2D {
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    #[inline]
    pub fn from_kurbo(affine: hayro::kurbo::Affine) -> Self {
        Self(affine.as_coeffs())
    }

    #[inline]
    pub fn to_kurbo(self) -> hayro::kurbo::Affine {
        hayro::kurbo::Affine::new(self.0)
    }

    /// Closed-form 2×2 singular value decomposition of the linear part `[[a, c], [b, d]]`.
    ///
    /// Returns `(sigma_min, sigma_max)` with `0.0 <= sigma_min <= sigma_max`.
    /// This is strictly rotation-invariant: a pure rotation has `(1.0, 1.0)`.
    pub fn singular_values(&self) -> (f64, f64) {
        let [a, b, c, d, _, _] = self.0;
        // Using polar/half-sum-difference formulation for numerical stability:
        // e = (a + d)/2, f = (a - d)/2, g = (b + c)/2, h = (b - c)/2
        // sigma_max = hypot(e, h) + hypot(f, g)
        // sigma_min = |hypot(e, h) - hypot(f, g)|
        let e = 0.5 * (a + d);
        let f = 0.5 * (a - d);
        let g = 0.5 * (b + c);
        let h = 0.5 * (b - c);
        let q = e.hypot(h);
        let r = f.hypot(g);
        let sigma_max = q + r;
        let sigma_min = (q - r).abs();
        (sigma_min, sigma_max)
    }

    /// Ratio `sigma_max / sigma_min` (`1.0` for uniform scaling/rotation; `INFINITY` if singular).
    pub fn anisotropy_ratio(&self) -> f64 {
        let (s_min, s_max) = self.singular_values();
        if s_min <= 1e-12 {
            if s_max <= 1e-12 { 1.0 } else { f64::INFINITY }
        } else {
            s_max / s_min
        }
    }

    #[inline]
    pub fn is_anisotropic(&self, max_ratio: f64) -> bool {
        self.anisotropy_ratio() > max_ratio
    }
}
