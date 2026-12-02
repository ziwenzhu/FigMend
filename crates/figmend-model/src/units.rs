use std::fmt;
use std::ops::{Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Exact millimeters per inch (`1 in = 25.4 mm`).
pub const MM_PER_INCH: f64 = 25.4;

/// Exact PostScript/PDF points per inch (`1 in = 72 pt`).
pub const PT_PER_INCH: f64 = 72.0;

/// Exact millimeters per PostScript/PDF point (`25.4 / 72.0`).
pub const MM_PER_PT: f64 = MM_PER_INCH / PT_PER_INCH;

/// Exact PostScript/PDF points per millimeter (`72.0 / 25.4`).
pub const PT_PER_MM: f64 = PT_PER_INCH / MM_PER_INCH;

macro_rules! define_scalar_unit {
    ($(#[$meta:meta])* $name:ident, $suffix:literal) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(
            Debug, Clone, Copy, PartialEq, PartialOrd, Default, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(pub f64);

        impl $name {
            pub const ZERO: Self = Self(0.0);

            #[inline]
            pub const fn new(value: f64) -> Self {
                Self(value)
            }

            #[inline]
            pub const fn value(self) -> f64 {
                self.0
            }

            #[inline]
            pub fn is_finite(self) -> bool {
                self.0.is_finite()
            }

            #[inline]
            pub fn abs(self) -> Self {
                Self(self.0.abs())
            }

            #[inline]
            pub fn min(self, other: Self) -> Self {
                Self(self.0.min(other.0))
            }

            #[inline]
            pub fn max(self, other: Self) -> Self {
                Self(self.0.max(other.0))
            }

            #[inline]
            pub fn approx_eq(self, other: Self, eps: f64) -> bool {
                (self.0 - other.0).abs() <= eps
            }
        }

        impl From<f64> for $name {
            #[inline]
            fn from(v: f64) -> Self {
                Self(v)
            }
        }

        impl From<$name> for f64 {
            #[inline]
            fn from(u: $name) -> Self {
                u.0
            }
        }

        impl Add for $name {
            type Output = Self;
            #[inline]
            fn add(self, rhs: Self) -> Self::Output {
                Self(self.0 + rhs.0)
            }
        }

        impl AddAssign for $name {
            #[inline]
            fn add_assign(&mut self, rhs: Self) {
                self.0 += rhs.0;
            }
        }

        impl Sub for $name {
            type Output = Self;
            #[inline]
            fn sub(self, rhs: Self) -> Self::Output {
                Self(self.0 - rhs.0)
            }
        }

        impl SubAssign for $name {
            #[inline]
            fn sub_assign(&mut self, rhs: Self) {
                self.0 -= rhs.0;
            }
        }

        impl Neg for $name {
            type Output = Self;
            #[inline]
            fn neg(self) -> Self::Output {
                Self(-self.0)
            }
        }

        impl Mul<f64> for $name {
            type Output = Self;
            #[inline]
            fn mul(self, rhs: f64) -> Self::Output {
                Self(self.0 * rhs)
            }
        }

        impl MulAssign<f64> for $name {
            #[inline]
            fn mul_assign(&mut self, rhs: f64) {
                self.0 *= rhs;
            }
        }

        impl Div<f64> for $name {
            type Output = Self;
            #[inline]
            fn div(self, rhs: f64) -> Self::Output {
                Self(self.0 / rhs)
            }
        }

        impl DivAssign<f64> for $name {
            #[inline]
            fn div_assign(&mut self, rhs: f64) {
                self.0 /= rhs;
            }
        }

        impl Div for $name {
            type Output = f64;
            #[inline]
            fn div(self, rhs: Self) -> Self::Output {
                self.0 / rhs.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{:.3} {}", self.0, $suffix)
            }
        }
    };
}

define_scalar_unit!(
    /// Physical distance on an artboard in millimeters (`1 in = 25.4 mm`).
    ArtboardMm,
    "mm"
);

define_scalar_unit!(
    /// Physical distance in inches (`1 in = 25.4 mm = 72 pt`).
    Inch,
    "in"
);

define_scalar_unit!(
    /// Raster resolution in pixels per inch (`ppi` / `dpi`).
    Ppi,
    "ppi"
);

define_scalar_unit!(
    /// Authored typographic or stroke size in points before affine CTM scaling.
    ///
    /// Intentionally distinct from [`EffectivePt`] at compile time so unscaled local sizes
    /// inside scaled-down embedded plot panels are never mistaken for printed sizes.
    LocalPt,
    "pt (local)"
);

define_scalar_unit!(
    /// Printed typographic or stroke size on the artboard in points (`1 in = 72 pt`),
    /// after applying the accumulated 2D affine transform.
    EffectivePt,
    "pt"
);

impl ArtboardMm {
    #[inline]
    pub const fn to_inch(self) -> Inch {
        Inch(self.0 / MM_PER_INCH)
    }

    #[inline]
    pub const fn from_inch(inch: Inch) -> Self {
        Self(inch.0 * MM_PER_INCH)
    }

    #[inline]
    pub const fn to_effective_pt(self) -> EffectivePt {
        EffectivePt(self.0 * PT_PER_MM)
    }

    #[inline]
    pub const fn from_effective_pt(pt: EffectivePt) -> Self {
        Self(pt.0 * MM_PER_PT)
    }
}

impl Inch {
    #[inline]
    pub const fn to_mm(self) -> ArtboardMm {
        ArtboardMm(self.0 * MM_PER_INCH)
    }

    #[inline]
    pub const fn from_mm(mm: ArtboardMm) -> Self {
        Self(mm.0 / MM_PER_INCH)
    }

    #[inline]
    pub const fn to_effective_pt(self) -> EffectivePt {
        EffectivePt(self.0 * PT_PER_INCH)
    }

    #[inline]
    pub const fn from_effective_pt(pt: EffectivePt) -> Self {
        Self(pt.0 / PT_PER_INCH)
    }
}

impl EffectivePt {
    #[inline]
    pub const fn to_mm(self) -> ArtboardMm {
        ArtboardMm(self.0 * MM_PER_PT)
    }

    #[inline]
    pub const fn from_mm(mm: ArtboardMm) -> Self {
        Self(mm.0 * PT_PER_MM)
    }

    #[inline]
    pub const fn to_inch(self) -> Inch {
        Inch(self.0 / PT_PER_INCH)
    }

    #[inline]
    pub const fn from_inch(inch: Inch) -> Self {
        Self(inch.0 * PT_PER_INCH)
    }

    #[inline]
    pub fn unscale_to_local(self, scale_factor: f64) -> Option<LocalPt> {
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            None
        } else {
            Some(LocalPt(self.0 / scale_factor))
        }
    }
}

impl LocalPt {
    /// Applies an explicit linear scale factor (such as `sigma_min` from 2x2 SVD)
    /// to obtain the printed [`EffectivePt`] on the artboard.
    #[inline]
    pub const fn scale_to_effective(self, scale_factor: f64) -> EffectivePt {
        EffectivePt(self.0 * scale_factor)
    }

    /// Converts an unscaled (`1.0x` identity transform) local point value to [`EffectivePt`].
    #[inline]
    pub const fn unscaled_effective(self) -> EffectivePt {
        EffectivePt(self.0)
    }
}

impl Ppi {
    /// Computes effective resolution (`px / inch`) along one axis.
    #[inline]
    pub fn from_pixels_and_inch(pixels: u32, span: Inch) -> Option<Self> {
        if !span.is_finite() || span.0 <= 0.0 {
            None
        } else {
            Some(Self(f64::from(pixels) / span.0))
        }
    }

    /// Computes effective resolution (`px / (mm / 25.4)`) along one axis.
    #[inline]
    pub fn from_pixels_and_mm(pixels: u32, span: ArtboardMm) -> Option<Self> {
        Self::from_pixels_and_inch(pixels, span.to_inch())
    }

    /// Computes the conservative (minimum) effective PPI across horizontal and vertical axes.
    #[inline]
    pub fn effective_2d_min(
        width_px: u32,
        height_px: u32,
        width_mm: ArtboardMm,
        height_mm: ArtboardMm,
    ) -> Option<Self> {
        let ppi_x = Self::from_pixels_and_mm(width_px, width_mm)?;
        let ppi_y = Self::from_pixels_and_mm(height_px, height_mm)?;
        Some(ppi_x.min(ppi_y))
    }
}

impl From<Inch> for ArtboardMm {
    #[inline]
    fn from(inch: Inch) -> Self {
        inch.to_mm()
    }
}

impl From<ArtboardMm> for Inch {
    #[inline]
    fn from(mm: ArtboardMm) -> Self {
        mm.to_inch()
    }
}

impl From<Inch> for EffectivePt {
    #[inline]
    fn from(inch: Inch) -> Self {
        inch.to_effective_pt()
    }
}

impl From<EffectivePt> for Inch {
    #[inline]
    fn from(pt: EffectivePt) -> Self {
        pt.to_inch()
    }
}

impl From<ArtboardMm> for EffectivePt {
    #[inline]
    fn from(mm: ArtboardMm) -> Self {
        mm.to_effective_pt()
    }
}

impl From<EffectivePt> for ArtboardMm {
    #[inline]
    fn from(pt: EffectivePt) -> Self {
        pt.to_mm()
    }
}
