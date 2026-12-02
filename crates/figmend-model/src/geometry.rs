use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::units::{ArtboardMm, MM_PER_PT};

/// Floating-point tolerance in millimeters (`0.1 µm`) used when checking artboard containment
/// so IEEE-754 `pt -> mm` rounding on full-bleed background rects does not trigger false clipping warnings.
pub const PLACEMENT_CONTAINMENT_TOL_MM: f64 = 1e-4;

/// 2D point in normalized artboard coordinates (`+X` right, `+Y` down, in [`ArtboardMm`]).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct PointMm {
    pub x: ArtboardMm,
    pub y: ArtboardMm,
}

impl PointMm {
    #[inline]
    pub const fn new(x: ArtboardMm, y: ArtboardMm) -> Self {
        Self { x, y }
    }

    #[inline]
    pub const fn from_mm(x: f64, y: f64) -> Self {
        Self {
            x: ArtboardMm(x),
            y: ArtboardMm(y),
        }
    }

    #[inline]
    pub fn distance_to(self, other: Self) -> ArtboardMm {
        ArtboardMm((self.x.0 - other.x.0).hypot(self.y.0 - other.y.0))
    }
}

/// Classification of an item's bounding box against a document's artboards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "artboard_index", rename_all = "snake_case")]
pub enum Placement {
    /// Item sits wholly inside the artboard with the given index.
    OnArtboard(usize),
    /// Item partially crosses an artboard boundary and risks being clipped on export.
    ClippingRisk(usize),
    /// Item lies wholly outside every artboard (scratch artwork on the pasteboard).
    #[default]
    Pasteboard,
}

impl Placement {
    #[inline]
    pub const fn is_pasteboard(self) -> bool {
        matches!(self, Self::Pasteboard)
    }

    #[inline]
    pub const fn is_clipping_risk(self) -> bool {
        matches!(self, Self::ClippingRisk(_))
    }

    #[inline]
    pub const fn is_on_artboard(self) -> bool {
        matches!(self, Self::OnArtboard(_))
    }

    #[inline]
    pub const fn artboard_index(self) -> Option<usize> {
        match self {
            Self::OnArtboard(idx) | Self::ClippingRisk(idx) => Some(idx),
            Self::Pasteboard => None,
        }
    }
}

/// Optional hint linking an artboard (e.g., `"Extended Data Fig. 1"`) to a journal profile variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArtboardVariantHint {
    Main,
    ExtendedData,
    GraphicalAbstract,
    Supplementary,
}

/// Normalized axis-aligned bounding box in top-left `+Y`-down [`ArtboardMm`] coordinates.
///
/// Invariant enforced by constructors: `left <= right` and `top <= bottom`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
pub struct ArtboardRect {
    pub left: ArtboardMm,
    pub top: ArtboardMm,
    pub right: ArtboardMm,
    pub bottom: ArtboardMm,
}

impl ArtboardRect {
    /// Creates a normalized rectangle (`left <= right`, `top <= bottom`) in [`ArtboardMm`].
    #[inline]
    pub fn new(left: ArtboardMm, top: ArtboardMm, right: ArtboardMm, bottom: ArtboardMm) -> Self {
        Self {
            left: left.min(right),
            top: top.min(bottom),
            right: left.max(right),
            bottom: top.max(bottom),
        }
    }

    #[inline]
    pub fn from_mm(left: f64, top: f64, right: f64, bottom: f64) -> Self {
        Self::new(
            ArtboardMm(left),
            ArtboardMm(top),
            ArtboardMm(right),
            ArtboardMm(bottom),
        )
    }

    #[inline]
    pub fn from_xywh_mm(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self::from_mm(x, y, x + width, y + height)
    }

    /// Converts Illustrator ExtendScript `[left, top, right, bottom]` bounds (`+X` right, `+Y` up, in `pt`)
    /// into global normalized `+Y`-down [`ArtboardMm`] coordinates (`x_mm = x_pt * MM_PER_PT`, `y_mm = -y_pt * MM_PER_PT`).
    ///
    /// For example, an Illustrator artboard `[0.0, 0.0, 252.28346, -200.0]` becomes
    /// `left = 0 mm, top = 0 mm, right = 89 mm, bottom = 70.556 mm`.
    #[inline]
    pub fn from_illustrator_bounds_pt(bounds_pt: [f64; 4]) -> Self {
        let [left_pt, top_pt, right_pt, bottom_pt] = bounds_pt;
        Self::from_mm(
            left_pt * MM_PER_PT,
            -top_pt * MM_PER_PT,
            right_pt * MM_PER_PT,
            -bottom_pt * MM_PER_PT,
        )
    }

    /// Converts Illustrator `[left, top, right, bottom]` (`+Y` up, in `pt`) relative to a reference
    /// artboard's top-left corner `[ab_left_pt, ab_top_pt, _, _]`.
    #[inline]
    pub fn from_illustrator_bounds_in_artboard_pt(
        bounds_pt: [f64; 4],
        artboard_bounds_pt: [f64; 4],
    ) -> Self {
        let [left_pt, top_pt, right_pt, bottom_pt] = bounds_pt;
        let origin_x_pt = artboard_bounds_pt[0].min(artboard_bounds_pt[2]);
        let origin_top_pt = artboard_bounds_pt[1].max(artboard_bounds_pt[3]);
        Self::from_mm(
            (left_pt - origin_x_pt) * MM_PER_PT,
            (origin_top_pt - top_pt) * MM_PER_PT,
            (right_pt - origin_x_pt) * MM_PER_PT,
            (origin_top_pt - bottom_pt) * MM_PER_PT,
        )
    }

    /// Converts a PDF `MediaBox` or `CropBox` `[llx, lly, urx, ury]` (`+Y` up, bottom-left origin, in `pt`)
    /// into a normalized artboard rectangle starting at top-left `(0, 0)` in [`ArtboardMm`].
    #[inline]
    pub fn from_pdf_box_pt(page_box_pt: [f64; 4]) -> Self {
        let [llx, lly, urx, ury] = page_box_pt;
        let width_mm = (urx - llx).abs() * MM_PER_PT;
        let height_mm = (ury - lly).abs() * MM_PER_PT;
        Self::from_mm(0.0, 0.0, width_mm, height_mm)
    }

    /// Converts an item's PDF user-space bounding box `[llx, lly, urx, ury]` (`+Y` up, bottom-left, in `pt`)
    /// relative to its enclosing PDF page box (`MediaBox` or `CropBox` `[page_llx, page_lly, page_urx, page_ury]`)
    /// into top-left `+Y`-down [`ArtboardMm`] coordinates.
    #[inline]
    pub fn from_pdf_rect_in_box_pt(item_rect_pt: [f64; 4], page_box_pt: [f64; 4]) -> Self {
        let [x0, y0, x1, y1] = item_rect_pt;
        let item_llx = x0.min(x1);
        let item_urx = x0.max(x1);
        let item_lly = y0.min(y1);
        let item_ury = y0.max(y1);

        let [px0, py0, px1, py1] = page_box_pt;
        let page_llx = px0.min(px1);
        let page_ury = py0.max(py1);

        Self::from_mm(
            (item_llx - page_llx) * MM_PER_PT,
            (page_ury - item_ury) * MM_PER_PT,
            (item_urx - page_llx) * MM_PER_PT,
            (page_ury - item_lly) * MM_PER_PT,
        )
    }

    #[inline]
    pub fn width(&self) -> ArtboardMm {
        ArtboardMm((self.right.0 - self.left.0).max(0.0))
    }

    #[inline]
    pub fn height(&self) -> ArtboardMm {
        ArtboardMm((self.bottom.0 - self.top.0).max(0.0))
    }

    #[inline]
    pub fn area_mm2(&self) -> f64 {
        self.width().0 * self.height().0
    }

    #[inline]
    pub fn top_left(&self) -> PointMm {
        PointMm::new(self.left, self.top)
    }

    #[inline]
    pub fn bottom_right(&self) -> PointMm {
        PointMm::new(self.right, self.bottom)
    }

    #[inline]
    pub fn center(&self) -> PointMm {
        PointMm::from_mm(
            0.5 * (self.left.0 + self.right.0),
            0.5 * (self.top.0 + self.bottom.0),
        )
    }

    /// Returns `true` if the two bounding boxes share at least one point (including zero-thickness lines).
    #[inline]
    pub fn intersects(&self, other: &Self) -> bool {
        self.left.0 <= other.right.0
            && self.right.0 >= other.left.0
            && self.top.0 <= other.bottom.0
            && self.bottom.0 >= other.top.0
    }

    /// Returns the intersection rectangle if `self` and `other` intersect.
    #[inline]
    pub fn intersection(&self, other: &Self) -> Option<Self> {
        if !self.intersects(other) {
            return None;
        }
        Some(Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        })
    }

    /// Returns `true` if `inner` lies completely within `self` (`0.0` tolerance).
    #[inline]
    pub fn contains_rect(&self, inner: &Self) -> bool {
        self.contains_rect_with_tolerance(inner, 0.0)
    }

    /// Returns `true` if `inner` lies completely within `self` expanded by `tol_mm`.
    #[inline]
    pub fn contains_rect_with_tolerance(&self, inner: &Self, tol_mm: f64) -> bool {
        inner.left.0 >= self.left.0 - tol_mm
            && inner.right.0 <= self.right.0 + tol_mm
            && inner.top.0 >= self.top.0 - tol_mm
            && inner.bottom.0 <= self.bottom.0 + tol_mm
    }

    /// Computes Intersection-over-Union (`IoU`) in `[0.0, 1.0]`.
    ///
    /// Handles degenerate zero-thickness collinear horizontal/vertical segments gracefully via 1D overlap.
    pub fn iou(&self, other: &Self) -> f64 {
        let inter_w = (self.right.0.min(other.right.0) - self.left.0.max(other.left.0)).max(0.0);
        let inter_h = (self.bottom.0.min(other.bottom.0) - self.top.0.max(other.top.0)).max(0.0);
        let inter_area = inter_w * inter_h;
        let union_area = self.area_mm2() + other.area_mm2() - inter_area;

        if union_area > 0.0 {
            return (inter_area / union_area).clamp(0.0, 1.0);
        }

        // Degenerate zero-area lines or points:
        if !self.intersects(other) {
            return 0.0;
        }
        let self_span_x = self.width().0;
        let other_span_x = other.width().0;
        let self_span_y = self.height().0;
        let other_span_y = other.height().0;

        if self_span_y == 0.0 && other_span_y == 0.0 && (self_span_x > 0.0 || other_span_x > 0.0) {
            let union_x = self_span_x + other_span_x - inter_w;
            return if union_x > 0.0 {
                (inter_w / union_x).clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
        if self_span_x == 0.0 && other_span_x == 0.0 && (self_span_y > 0.0 || other_span_y > 0.0) {
            let union_y = self_span_y + other_span_y - inter_h;
            return if union_y > 0.0 {
                (inter_h / union_y).clamp(0.0, 1.0)
            } else {
                0.0
            };
        }
        if self.max_bound_delta(other).0 <= 1e-9 {
            1.0
        } else {
            0.0
        }
    }

    /// Maximum Euclidean distance (in [`ArtboardMm`]) between corresponding corners of `self` and `other`.
    ///
    /// Used by cross-engine [`crate::locator::Locator`] matching (`< 0.05 mm` threshold).
    #[inline]
    pub fn max_corner_delta(&self, other: &Self) -> ArtboardMm {
        let dx = (self.left.0 - other.left.0)
            .abs()
            .max((self.right.0 - other.right.0).abs());
        let dy = (self.top.0 - other.top.0)
            .abs()
            .max((self.bottom.0 - other.bottom.0).abs());
        ArtboardMm(dx.hypot(dy))
    }

    /// Maximum coordinate difference across `[left, top, right, bottom]` ($L_\infty$ bound delta).
    #[inline]
    pub fn max_bound_delta(&self, other: &Self) -> ArtboardMm {
        let dl = (self.left.0 - other.left.0).abs();
        let dt = (self.top.0 - other.top.0).abs();
        let dr = (self.right.0 - other.right.0).abs();
        let db = (self.bottom.0 - other.bottom.0).abs();
        ArtboardMm(dl.max(dt).max(dr).max(db))
    }

    /// Classifies an item's bounding box against all document [`Artboard`]s:
    /// - [`Placement::OnArtboard(index)`] if wholly contained inside an artboard (within `1e-4 mm`).
    /// - [`Placement::ClippingRisk(index)`] if partially crossing an artboard's interior boundary.
    /// - [`Placement::Pasteboard`] if wholly outside every artboard.
    pub fn classify_placement(&self, artboards: &[Artboard]) -> Placement {
        if artboards.is_empty() {
            return Placement::Pasteboard;
        }

        // Pass 1: check full containment against all artboards first so adjacent artboards sharing an edge
        // never misclassify a contained item as ClippingRisk on a neighboring artboard.
        for ab in artboards {
            if ab
                .rect
                .contains_rect_with_tolerance(self, PLACEMENT_CONTAINMENT_TOL_MM)
            {
                return Placement::OnArtboard(ab.index);
            }
        }

        // Pass 2: check partial interior overlap (ClippingRisk), picking the artboard with largest overlap.
        let mut best_clipping: Option<(usize, f64)> = None;
        let item_w = self.width().0;
        let item_h = self.height().0;

        for ab in artboards {
            if !ab.rect.intersects(self) {
                continue;
            }
            let overlap_x =
                (ab.rect.right.0.min(self.right.0) - ab.rect.left.0.max(self.left.0)).max(0.0);
            let overlap_y =
                (ab.rect.bottom.0.min(self.bottom.0) - ab.rect.top.0.max(self.top.0)).max(0.0);

            // An item parked outside an artboard that merely kisses its outer border (`overlap == 0`
            // along a non-zero item dimension) is on the pasteboard, not crossing into the artboard.
            let enters_x = if item_w > PLACEMENT_CONTAINMENT_TOL_MM {
                overlap_x > PLACEMENT_CONTAINMENT_TOL_MM
            } else {
                self.left.0 >= ab.rect.left.0 - PLACEMENT_CONTAINMENT_TOL_MM
                    && self.right.0 <= ab.rect.right.0 + PLACEMENT_CONTAINMENT_TOL_MM
            };
            let enters_y = if item_h > PLACEMENT_CONTAINMENT_TOL_MM {
                overlap_y > PLACEMENT_CONTAINMENT_TOL_MM
            } else {
                self.top.0 >= ab.rect.top.0 - PLACEMENT_CONTAINMENT_TOL_MM
                    && self.bottom.0 <= ab.rect.bottom.0 + PLACEMENT_CONTAINMENT_TOL_MM
            };

            if enters_x && enters_y {
                let score = if overlap_x > 0.0 && overlap_y > 0.0 {
                    overlap_x * overlap_y
                } else {
                    overlap_x + overlap_y
                };
                if best_clipping.is_none_or(|(_, best_score)| score > best_score) {
                    best_clipping = Some((ab.index, score));
                }
            }
        }

        if let Some((idx, _)) = best_clipping {
            Placement::ClippingRisk(idx)
        } else {
            Placement::Pasteboard
        }
    }
}

/// A named artboard within a single- or multi-artboard scientific figure document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Artboard {
    pub index: usize,
    pub name: String,
    pub rect: ArtboardRect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_hint: Option<ArtboardVariantHint>,
}

impl Artboard {
    #[inline]
    pub fn new(index: usize, name: impl Into<String>, rect: ArtboardRect) -> Self {
        let name_str = name.into();
        let variant_hint = Self::infer_variant_hint(&name_str);
        Self {
            index,
            name: name_str,
            rect,
            variant_hint,
        }
    }

    #[inline]
    pub fn from_illustrator_pt(index: usize, name: impl Into<String>, bounds_pt: [f64; 4]) -> Self {
        Self::new(
            index,
            name,
            ArtboardRect::from_illustrator_bounds_pt(bounds_pt),
        )
    }

    #[inline]
    pub fn from_pdf_box_pt(index: usize, name: impl Into<String>, page_box_pt: [f64; 4]) -> Self {
        Self::new(index, name, ArtboardRect::from_pdf_box_pt(page_box_pt))
    }

    #[inline]
    pub fn width_mm(&self) -> ArtboardMm {
        self.rect.width()
    }

    #[inline]
    pub fn height_mm(&self) -> ArtboardMm {
        self.rect.height()
    }

    fn infer_variant_hint(name: &str) -> Option<ArtboardVariantHint> {
        let lower = name.to_ascii_lowercase();
        if lower.contains("extended data") || lower.starts_with("ed ") || lower.starts_with("ed_") {
            Some(ArtboardVariantHint::ExtendedData)
        } else if lower.contains("graphical abstract") || lower.contains("toc") {
            Some(ArtboardVariantHint::GraphicalAbstract)
        } else if lower.contains("supp") || lower.starts_with("fig s") || lower.starts_with("sfig")
        {
            Some(ArtboardVariantHint::Supplementary)
        } else {
            None
        }
    }
}
