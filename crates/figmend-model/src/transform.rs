use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::geometry::PointMm;
use crate::units::{ArtboardMm, EffectivePt, LocalPt};

/// Standard FigMend anisotropy threshold (`sigma_max / sigma_min > 1.02`) flagging
/// non-uniformly stretched or squished embedded panels (`anisotropic_panel_scale`).
pub const DEFAULT_ANISOTROPY_THRESHOLD: f64 = 1.02;

/// 2D affine transformation matrix `[a, b, c, d, tx, ty]`:
///
/// Maps `(x, y)` to `(a * x + c * y + tx, b * x + d * y + ty)` (standard PDF / SVG / PostScript CTM).
/// Note that the singular values of the 2x2 linear part `[[a, c], [b, d]]` and its transpose
/// `[[a, b], [c, d]]` are mathematically identical.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct Transform2D(pub [f64; 6]);

impl Default for Transform2D {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform2D {
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    #[inline]
    pub const fn new(a: f64, b: f64, c: f64, d: f64, tx: f64, ty: f64) -> Self {
        Self([a, b, c, d, tx, ty])
    }

    #[inline]
    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self([sx, 0.0, 0.0, sy, 0.0, 0.0])
    }

    #[inline]
    pub const fn uniform_scale(s: f64) -> Self {
        Self::scale(s, s)
    }

    #[inline]
    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, tx, ty])
    }

    /// Counter-clockwise rotation by `theta_rad` radians.
    #[inline]
    pub fn rotate_rad(theta_rad: f64) -> Self {
        let (sin_t, cos_t) = theta_rad.sin_cos();
        Self([cos_t, sin_t, -sin_t, cos_t, 0.0, 0.0])
    }

    /// Counter-clockwise rotation by `degrees`.
    #[inline]
    pub fn rotate_deg(degrees: f64) -> Self {
        Self::rotate_rad(degrees.to_radians())
    }

    /// 2D shear transformation (`x' = x + shx * y`, `y' = shy * x + y`).
    #[inline]
    pub const fn shear(shx: f64, shy: f64) -> Self {
        Self([1.0, shy, shx, 1.0, 0.0, 0.0])
    }

    #[inline]
    pub const fn components(&self) -> (f64, f64, f64, f64, f64, f64) {
        let [a, b, c, d, tx, ty] = self.0;
        (a, b, c, d, tx, ty)
    }

    /// Determinant `a * d - b * c` of the 2x2 linear submatrix.
    #[inline]
    pub fn determinant(&self) -> f64 {
        let [a, b, c, d, _, _] = self.0;
        a * d - b * c
    }

    /// Returns `true` if the linear transformation flips orientation (`det < 0`).
    #[inline]
    pub fn is_reflection(&self) -> bool {
        self.determinant() < 0.0
    }

    /// Exact, numerically stable closed-form 2x2 SVD of the linear submatrix `[[a, c], [b, d]]`,
    /// returning `(sigma_min, sigma_max)` in ascending order (`0.0 <= sigma_min <= sigma_max`).
    ///
    /// Uses Blinn's polar `hypot` decomposition:
    /// `q = hypot((a + d) / 2, (c - b) / 2)` and `r = hypot((a - d) / 2, (c + b) / 2)`,
    /// avoiding catastrophic cancellation on pure rotations (`r == 0` identically) and
    /// handling reflections (`det < 0`), shears, and extreme scales cleanly.
    #[inline]
    pub fn singular_values(&self) -> (f64, f64) {
        let [a, b, c, d, _, _] = self.0;
        let e = 0.5 * (a + d);
        let f = 0.5 * (a - d);
        let g = 0.5 * (c + b);
        let h = 0.5 * (c - b);

        let q = e.hypot(h);
        let r = f.hypot(g);

        let sigma_max = q + r;
        let sigma_min = (q - r).abs();
        (sigma_min, sigma_max)
    }

    /// Smallest singular value `sigma_min` (rotation-invariant minimum linear scale factor).
    #[inline]
    pub fn sigma_min(&self) -> f64 {
        self.singular_values().0
    }

    /// Largest singular value `sigma_max` (rotation-invariant maximum linear scale factor).
    #[inline]
    pub fn sigma_max(&self) -> f64 {
        self.singular_values().1
    }

    /// Ratio `sigma_max / sigma_min` (`>= 1.0` for all invertible transforms).
    ///
    /// Returns `1.0` for the degenerate all-zero matrix (`0 / 0`) and `f64::INFINITY`
    /// for rank-1 collapsed projections (`sigma_max > 0, sigma_min == 0`).
    #[inline]
    pub fn anisotropy_ratio(&self) -> f64 {
        let (s_min, s_max) = self.singular_values();
        if s_max == 0.0 {
            1.0
        } else if s_min <= f64::EPSILON * s_max {
            f64::INFINITY
        } else {
            s_max / s_min
        }
    }

    /// Returns `true` if `anisotropy_ratio() > threshold` (e.g., [`DEFAULT_ANISOTROPY_THRESHOLD`] = `1.02`).
    #[inline]
    pub fn is_anisotropic(&self, threshold: f64) -> bool {
        self.anisotropy_ratio() > threshold
    }

    /// Rotation-invariant minimum printed size (`local * sigma_min`) used for journal
    /// minimum font-size and minimum stroke-width compliance rules.
    #[inline]
    pub fn effective_size(&self, local: LocalPt) -> EffectivePt {
        local.scale_to_effective(self.sigma_min())
    }

    /// Rotation-invariant maximum printed size (`local * sigma_max`).
    #[inline]
    pub fn effective_max_size(&self, local: LocalPt) -> EffectivePt {
        local.scale_to_effective(self.sigma_max())
    }

    /// Returns `(min_effective_pt, max_effective_pt)` from `(sigma_min, sigma_max)`.
    #[inline]
    pub fn effective_size_range(&self, local: LocalPt) -> (EffectivePt, EffectivePt) {
        let (s_min, s_max) = self.singular_values();
        (
            local.scale_to_effective(s_min),
            local.scale_to_effective(s_max),
        )
    }

    /// Composes `self` followed by `post` (`post * self`, i.e., `p -> post(self(p))`).
    #[inline]
    pub fn then(&self, post: &Self) -> Self {
        let [a1, b1, c1, d1, tx1, ty1] = self.0;
        let [a2, b2, c2, d2, tx2, ty2] = post.0;
        Self([
            a2 * a1 + c2 * b1,
            b2 * a1 + d2 * b1,
            a2 * c1 + c2 * d1,
            b2 * c1 + d2 * d1,
            a2 * tx1 + c2 * ty1 + tx2,
            b2 * tx1 + d2 * ty1 + ty2,
        ])
    }

    /// Computes the inverse affine transformation if `determinant()` is non-zero.
    pub fn inverse(&self) -> Option<Self> {
        let det = self.determinant();
        if !det.is_finite() || det.abs() <= 1e-15 {
            return None;
        }
        let [a, b, c, d, tx, ty] = self.0;
        let inv_det = 1.0 / det;
        let ia = d * inv_det;
        let ib = -b * inv_det;
        let ic = -c * inv_det;
        let id = a * inv_det;
        let itx = -(ia * tx + ic * ty);
        let ity = -(ib * tx + id * ty);
        Some(Self([ia, ib, ic, id, itx, ity]))
    }

    /// Applies the affine matrix to `(x, y)`.
    #[inline]
    pub fn transform_point(&self, x: f64, y: f64) -> (f64, f64) {
        let [a, b, c, d, tx, ty] = self.0;
        (a * x + c * y + tx, b * x + d * y + ty)
    }

    /// Applies the affine matrix to a [`PointMm`].
    #[inline]
    pub fn transform_mm_point(&self, pt: PointMm) -> PointMm {
        let (x, y) = self.transform_point(pt.x.0, pt.y.0);
        PointMm::new(ArtboardMm(x), ArtboardMm(y))
    }
}
