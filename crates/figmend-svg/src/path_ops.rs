use kurbo::{
    Arc, BezPath, CubicBez, Line, ParamCurve, ParamCurveArclen, ParamCurveNearest, PathEl, PathSeg,
    Point, QuadBez, Rect, Shape, SvgArc, Vec2, fit_to_bezpath_opt,
    simplify::{SimplifyBezPath, SimplifyOptLevel, SimplifyOptions, simplify_bezpath},
};
use svgtypes::{PathParser, PathSegment};

use crate::style::format_float;

/// Summary metrics for a parsed `<path>`, `<polyline>`, or `<polygon>`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PathMetrics {
    pub subpath_count: usize,
    pub closed_subpath_count: usize,
    pub segment_count: usize,
    pub line_segment_count: usize,
    pub curve_segment_count: usize,
    pub micro_segments_under_half_px: usize,
    pub total_length: f64,
    pub bbox: Rect,
    pub rdp_reducible_ratio: f64,
}

/// Statistics returned when simplifying a `<path>` or `<polyline>`/`<polygon>`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PathSimplifyStats {
    pub segments_before: usize,
    pub segments_after: usize,
    pub changed: bool,
    pub simplified: bool,
}

/// Parses any SVG `d="..."` path string (including compact numbers, relative commands,
/// smooth curves `S`/`T`, `H`/`V`, and elliptical arcs `A`/`a`) into a `kurbo::BezPath`.
pub fn parse_svg_path_to_bezpath(d: &str) -> Option<BezPath> {
    let trimmed = d.trim();
    if trimmed.is_empty() {
        return Some(BezPath::new());
    }

    let mut path = BezPath::new();
    let mut cur = Point::ORIGIN;
    let mut subpath_start = Point::ORIGIN;
    let mut last_cubic_ctrl: Option<Point> = None;
    let mut last_quad_ctrl: Option<Point> = None;
    let mut has_moveto = false;

    for seg_res in PathParser::from(trimmed) {
        let seg = match seg_res {
            Ok(s) => s,
            Err(_) => return BezPath::from_svg(trimmed).ok(),
        };

        match seg {
            PathSegment::MoveTo { abs, x, y } => {
                let pt = if abs || !has_moveto {
                    Point::new(x, y)
                } else {
                    Point::new(cur.x + x, cur.y + y)
                };
                path.move_to(pt);
                cur = pt;
                subpath_start = pt;
                has_moveto = true;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            PathSegment::LineTo { abs, x, y } => {
                if !has_moveto {
                    return None;
                }
                let pt = if abs {
                    Point::new(x, y)
                } else {
                    Point::new(cur.x + x, cur.y + y)
                };
                path.line_to(pt);
                cur = pt;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            PathSegment::HorizontalLineTo { abs, x } => {
                if !has_moveto {
                    return None;
                }
                let nx = if abs { x } else { cur.x + x };
                let pt = Point::new(nx, cur.y);
                path.line_to(pt);
                cur = pt;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            PathSegment::VerticalLineTo { abs, y } => {
                if !has_moveto {
                    return None;
                }
                let ny = if abs { y } else { cur.y + y };
                let pt = Point::new(cur.x, ny);
                path.line_to(pt);
                cur = pt;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            PathSegment::CurveTo {
                abs,
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                if !has_moveto {
                    return None;
                }
                let (p1, p2, p3) = if abs {
                    (Point::new(x1, y1), Point::new(x2, y2), Point::new(x, y))
                } else {
                    (
                        Point::new(cur.x + x1, cur.y + y1),
                        Point::new(cur.x + x2, cur.y + y2),
                        Point::new(cur.x + x, cur.y + y),
                    )
                };
                path.curve_to(p1, p2, p3);
                cur = p3;
                last_cubic_ctrl = Some(p2);
                last_quad_ctrl = None;
            }
            PathSegment::SmoothCurveTo { abs, x2, y2, x, y } => {
                if !has_moveto {
                    return None;
                }
                let p1 = match last_cubic_ctrl {
                    Some(prev_c2) => Point::new(2.0 * cur.x - prev_c2.x, 2.0 * cur.y - prev_c2.y),
                    None => cur,
                };
                let (p2, p3) = if abs {
                    (Point::new(x2, y2), Point::new(x, y))
                } else {
                    (
                        Point::new(cur.x + x2, cur.y + y2),
                        Point::new(cur.x + x, cur.y + y),
                    )
                };
                path.curve_to(p1, p2, p3);
                cur = p3;
                last_cubic_ctrl = Some(p2);
                last_quad_ctrl = None;
            }
            PathSegment::Quadratic { abs, x1, y1, x, y } => {
                if !has_moveto {
                    return None;
                }
                let (p1, p2) = if abs {
                    (Point::new(x1, y1), Point::new(x, y))
                } else {
                    (
                        Point::new(cur.x + x1, cur.y + y1),
                        Point::new(cur.x + x, cur.y + y),
                    )
                };
                path.quad_to(p1, p2);
                cur = p2;
                last_quad_ctrl = Some(p1);
                last_cubic_ctrl = None;
            }
            PathSegment::SmoothQuadratic { abs, x, y } => {
                if !has_moveto {
                    return None;
                }
                let p1 = match last_quad_ctrl {
                    Some(prev_c1) => Point::new(2.0 * cur.x - prev_c1.x, 2.0 * cur.y - prev_c1.y),
                    None => cur,
                };
                let p2 = if abs {
                    Point::new(x, y)
                } else {
                    Point::new(cur.x + x, cur.y + y)
                };
                path.quad_to(p1, p2);
                cur = p2;
                last_quad_ctrl = Some(p1);
                last_cubic_ctrl = None;
            }
            PathSegment::EllipticalArc {
                abs,
                rx,
                ry,
                x_axis_rotation,
                large_arc,
                sweep,
                x,
                y,
            } => {
                if !has_moveto {
                    return None;
                }
                let target = if abs {
                    Point::new(x, y)
                } else {
                    Point::new(cur.x + x, cur.y + y)
                };
                let svg_arc = SvgArc {
                    from: cur,
                    to: target,
                    radii: Vec2::new(rx.abs(), ry.abs()),
                    x_rotation: x_axis_rotation.to_radians(),
                    large_arc,
                    sweep,
                };
                if let Some(arc) = Arc::from_svg_arc(&svg_arc) {
                    arc.to_cubic_beziers(0.02, |p1, p2, p3| {
                        path.curve_to(p1, p2, p3);
                    });
                } else if cur.distance(target) > 1e-9 {
                    path.line_to(target);
                }
                cur = target;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            PathSegment::ClosePath { .. } => {
                if !has_moveto {
                    return None;
                }
                path.close_path();
                cur = subpath_start;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
        }
    }

    Some(path)
}

/// Parses an SVG `points="..."` attribute (`<polyline>` or `<polygon>`) into coordinate pairs.
pub fn parse_svg_points(points_str: &str) -> Option<Vec<Point>> {
    let nums = parse_svg_number_list(points_str)?;
    if nums.len() < 2 || nums.len() % 2 != 0 {
        return None;
    }
    let mut pts = Vec::with_capacity(nums.len() / 2);
    for pair in nums.as_chunks::<2>().0 {
        pts.push(Point::new(pair[0], pair[1]));
    }
    Some(pts)
}

/// Parses a list of SVG numbers separated by whitespace, commas, or implicit sign/dot boundaries.
pub fn parse_svg_number_list(s: &str) -> Option<Vec<f64>> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let n = bytes.len();
    let mut out = Vec::new();

    while i < n {
        while i < n && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start = i;
        if bytes[i] == b'+' || bytes[i] == b'-' {
            i += 1;
        }
        let mut saw_digit = false;
        while i < n && bytes[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
        if i < n && bytes[i] == b'.' {
            i += 1;
            while i < n && bytes[i].is_ascii_digit() {
                saw_digit = true;
                i += 1;
            }
        }
        if !saw_digit {
            return None;
        }
        if i < n && (bytes[i] == b'e' || bytes[i] == b'E') {
            i += 1;
            if i < n && (bytes[i] == b'+' || bytes[i] == b'-') {
                i += 1;
            }
            let exp_start = i;
            while i < n && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i == exp_start {
                return None;
            }
        }
        let val = s[start..i].parse::<f64>().ok()?;
        if !val.is_finite() {
            return None;
        }
        out.push(val);
    }

    Some(out)
}

/// Computes geometric and segment-density metrics for a `BezPath` under uniform CTM scale `ctm_scale`.
pub fn analyze_bezpath(path: &BezPath, ctm_scale: f64) -> PathMetrics {
    let scale = if ctm_scale.is_finite() && ctm_scale > 1e-6 {
        ctm_scale
    } else {
        1.0
    };

    let mut metrics = PathMetrics {
        bbox: path.bounding_box(),
        ..Default::default()
    };

    for el in path.elements() {
        match el {
            PathEl::MoveTo(_) => metrics.subpath_count += 1,
            PathEl::ClosePath => metrics.closed_subpath_count += 1,
            _ => {}
        }
    }

    let mut anchor_chain: Vec<Point> = Vec::new();
    let mut rdp_saved_segments = 0usize;
    let mut rdp_tested_segments = 0usize;
    let rdp_tol = 0.5 / scale;

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                if anchor_chain.len() >= 10 {
                    let orig_segs = anchor_chain.len() - 1;
                    let simplified = rdp_simplify_open(&anchor_chain, rdp_tol);
                    let new_segs = simplified.len().saturating_sub(1);
                    rdp_tested_segments += orig_segs;
                    rdp_saved_segments += orig_segs.saturating_sub(new_segs);
                }
                anchor_chain.clear();
                anchor_chain.push(p);
            }
            PathEl::LineTo(p) => {
                anchor_chain.push(p);
            }
            PathEl::QuadTo(_, p2) => {
                anchor_chain.push(p2);
            }
            PathEl::CurveTo(_, _, p3) => {
                anchor_chain.push(p3);
            }
            PathEl::ClosePath => {
                if let Some(&first) = anchor_chain.first()
                    && anchor_chain
                        .last()
                        .is_some_and(|last| last.distance(first) > 1e-6)
                {
                    anchor_chain.push(first);
                }
            }
        }
    }
    if anchor_chain.len() >= 10 {
        let orig_segs = anchor_chain.len() - 1;
        let simplified = rdp_simplify_open(&anchor_chain, rdp_tol);
        let new_segs = simplified.len().saturating_sub(1);
        rdp_tested_segments += orig_segs;
        rdp_saved_segments += orig_segs.saturating_sub(new_segs);
    }

    for seg in path.segments() {
        metrics.segment_count += 1;
        match seg {
            PathSeg::Line(_) => metrics.line_segment_count += 1,
            PathSeg::Quad(_) | PathSeg::Cubic(_) => metrics.curve_segment_count += 1,
        }
        let len = seg.arclen(1e-3) * scale;
        metrics.total_length += len;
        if len < 0.5 {
            metrics.micro_segments_under_half_px += 1;
        }
    }

    if rdp_tested_segments > 0 {
        metrics.rdp_reducible_ratio = rdp_saved_segments as f64 / rdp_tested_segments as f64;
    }

    metrics
}

/// Checks whether a `<path>` represents a simple axis-aligned rectangle and returns `(x, y, w, h)`.
pub fn bezpath_as_axis_aligned_rect(path: &BezPath) -> Option<(f64, f64, f64, f64)> {
    let mut subpaths = split_subpaths(path);
    if subpaths.len() != 1 {
        return None;
    }
    let sp = subpaths.pop()?;
    if sp.segs.iter().any(|s| !matches!(s, PathSeg::Line(_))) {
        return None;
    }
    let mut pts = Vec::with_capacity(sp.segs.len() + 1);
    pts.push(sp.start);
    for seg in &sp.segs {
        pts.push(seg.end());
    }
    if pts.len() >= 2 && pts.first()?.distance(*pts.last()?) < 1e-4 {
        pts.pop();
    }
    if pts.len() != 4 {
        return None;
    }
    let bbox = path.bounding_box();
    let w = bbox.width();
    let h = bbox.height();
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    // Verify every edge is horizontal or vertical and every vertex lies on a bbox corner.
    for i in 0..4 {
        let a = pts[i];
        let b = pts[(i + 1) % 4];
        let horiz = (a.y - b.y).abs() < 1e-3 && (a.x - b.x).abs() - w < 1e-2;
        let vert = (a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() - h < 1e-2;
        if !horiz && !vert {
            return None;
        }
        let on_x = (a.x - bbox.x0).abs() < 1e-3 || (a.x - bbox.x1).abs() < 1e-3;
        let on_y = (a.y - bbox.y0).abs() < 1e-3 || (a.y - bbox.y1).abs() < 1e-3;
        if !on_x || !on_y {
            return None;
        }
    }
    Some((bbox.x0, bbox.y0, w, h))
}

#[derive(Debug, Clone)]
struct Subpath {
    start: Point,
    segs: Vec<PathSeg>,
    closed: bool,
}

fn split_subpaths(path: &BezPath) -> Vec<Subpath> {
    let mut out = Vec::new();
    let mut cur_start: Option<Point> = None;
    let mut cur_pt = Point::ORIGIN;
    let mut cur_segs: Vec<PathSeg> = Vec::new();
    // A subpath that draws without moving ("M70 20 L70 20", "M100 20 h0", "M5 5 Z") has no
    // length but is not empty: with round or square caps it paints a dot. It is kept as a
    // single zero-length line so that dot survives.
    let mut drew_in_place = false;
    let dot = |at: Point| vec![PathSeg::Line(Line::new(at, at))];

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                if let Some(start) = cur_start.take() {
                    if !cur_segs.is_empty() {
                        out.push(Subpath {
                            start,
                            segs: std::mem::take(&mut cur_segs),
                            closed: false,
                        });
                    } else if drew_in_place {
                        out.push(Subpath {
                            start,
                            segs: dot(start),
                            closed: false,
                        });
                    }
                }
                drew_in_place = false;
                cur_start = Some(p);
                cur_pt = p;
            }
            PathEl::LineTo(p) => {
                if cur_start.is_some() {
                    if cur_pt.distance(p) > 1e-9 {
                        cur_segs.push(PathSeg::Line(Line::new(cur_pt, p)));
                        cur_pt = p;
                    } else {
                        drew_in_place = true;
                    }
                }
            }
            PathEl::QuadTo(p1, p2) => {
                if cur_start.is_some() && (cur_pt.distance(p1) > 1e-9 || cur_pt.distance(p2) > 1e-9)
                {
                    cur_segs.push(PathSeg::Quad(QuadBez::new(cur_pt, p1, p2)));
                    cur_pt = p2;
                }
            }
            PathEl::CurveTo(p1, p2, p3) => {
                if cur_start.is_some()
                    && (cur_pt.distance(p1) > 1e-9
                        || cur_pt.distance(p2) > 1e-9
                        || cur_pt.distance(p3) > 1e-9)
                {
                    cur_segs.push(PathSeg::Cubic(CubicBez::new(cur_pt, p1, p2, p3)));
                    cur_pt = p3;
                }
            }
            PathEl::ClosePath => {
                if let Some(start) = cur_start.take() {
                    if cur_pt.distance(start) > 1e-9 {
                        cur_segs.push(PathSeg::Line(Line::new(cur_pt, start)));
                    }
                    if !cur_segs.is_empty() {
                        out.push(Subpath {
                            start,
                            segs: std::mem::take(&mut cur_segs),
                            closed: true,
                        });
                    } else {
                        out.push(Subpath {
                            start,
                            segs: dot(start),
                            closed: true,
                        });
                    }
                    // After a close the current point is the subpath's start, and a drawing
                    // command that follows without a new move begins a new subpath there
                    // ("M10 10 H50 V50 Z L30 90" draws the last line; it used to be dropped).
                    cur_pt = start;
                    cur_start = Some(start);
                    drew_in_place = false;
                }
            }
        }
    }

    if let Some(start) = cur_start {
        if !cur_segs.is_empty() {
            out.push(Subpath {
                start,
                segs: cur_segs,
                closed: false,
            });
        } else if drew_in_place {
            out.push(Subpath {
                start,
                segs: dot(start),
                closed: false,
            });
        }
    }

    out
}

/// Ramer-Douglas-Peucker simplification on an open polyline.
/// Naturally preserves all sharp corners whose perpendicular deviation exceeds `tol`.
pub fn rdp_simplify_open(points: &[Point], tol: f64) -> Vec<Point> {
    if points.len() <= 2 || tol <= 0.0 {
        return points.to_vec();
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let tol_sq = tol * tol;

    let mut stack = vec![(0usize, points.len() - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = points[start];
        let b = points[end];
        let mut max_dist_sq = -1.0_f64;
        let mut max_idx = start;

        for (idx, &pt) in points.iter().enumerate().take(end).skip(start + 1) {
            let d_sq = point_to_segment_dist_sq(pt, a, b);
            if d_sq > max_dist_sq {
                max_dist_sq = d_sq;
                max_idx = idx;
            }
        }

        if max_dist_sq > tol_sq && max_idx > start && max_idx < end {
            keep[max_idx] = true;
            stack.push((start, max_idx));
            stack.push((max_idx, end));
        }
    }

    points
        .iter()
        .zip(keep)
        .filter_map(|(&p, k)| k.then_some(p))
        .collect()
}

/// Corner- and closure-preserving Ramer-Douglas-Peucker simplification on a closed polygon ring.
/// Splits at the farthest antipodal vertex so non-degenerate closed rings never collapse to 2 points.
pub fn rdp_simplify_closed(ring: &[Point], tol: f64) -> Vec<Point> {
    let mut pts: Vec<Point> = ring.to_vec();
    if pts.len() >= 2 && pts[0].distance(*pts.last().unwrap()) < 1e-6 {
        pts.pop();
    }
    if pts.len() <= 3 || tol <= 0.0 {
        return pts;
    }

    // Find vertex 0's farthest vertex `far_idx`, then `far_idx`'s farthest `anchor_idx`
    // so both split pivots sit on genuine extremal corners of the closed contour.
    let mut far_idx = 1usize;
    let mut far_dist = -1.0_f64;
    for (i, &p) in pts.iter().enumerate().skip(1) {
        let d = pts[0].distance_squared(p);
        if d > far_dist {
            far_dist = d;
            far_idx = i;
        }
    }
    if far_dist <= tol * tol {
        return pts[..3].to_vec();
    }

    let mut chain1 = Vec::with_capacity(far_idx + 1);
    chain1.extend_from_slice(&pts[..=far_idx]);

    let mut chain2 = Vec::with_capacity(pts.len() - far_idx + 1);
    chain2.extend_from_slice(&pts[far_idx..]);
    chain2.push(pts[0]);

    let simp1 = rdp_simplify_open(&chain1, tol);
    let simp2 = rdp_simplify_open(&chain2, tol);

    let mut merged = Vec::with_capacity(simp1.len() + simp2.len());
    merged.extend_from_slice(&simp1);
    if simp2.len() > 2 {
        merged.extend_from_slice(&simp2[1..simp2.len() - 1]);
    }

    // Guarantee at least 3 vertices for any closed polygon that started with >= 3 vertices.
    if merged.len() < 3 {
        return pts;
    }
    merged
}

fn point_to_segment_dist_sq(p: Point, a: Point, b: Point) -> f64 {
    let ab = b - a;
    let len_sq = ab.hypot2();
    if len_sq <= 1e-12 {
        return p.distance_squared(a);
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    let proj = a + ab * t;
    p.distance_squared(proj)
}

fn seg_end_tangent(seg: PathSeg) -> Vec2 {
    let v = match seg {
        PathSeg::Line(l) => l.p1 - l.p0,
        PathSeg::Quad(q) => {
            let d = q.p2 - q.p1;
            if d.hypot2() > 1e-10 { d } else { q.p2 - q.p0 }
        }
        PathSeg::Cubic(c) => {
            let d1 = c.p3 - c.p2;
            if d1.hypot2() > 1e-10 {
                d1
            } else {
                let d2 = c.p3 - c.p1;
                if d2.hypot2() > 1e-10 { d2 } else { c.p3 - c.p0 }
            }
        }
    };
    let h = v.hypot();
    if h > 1e-12 { v / h } else { Vec2::ZERO }
}

fn seg_start_tangent(seg: PathSeg) -> Vec2 {
    let v = match seg {
        PathSeg::Line(l) => l.p1 - l.p0,
        PathSeg::Quad(q) => {
            let d = q.p1 - q.p0;
            if d.hypot2() > 1e-10 { d } else { q.p2 - q.p0 }
        }
        PathSeg::Cubic(c) => {
            let d1 = c.p1 - c.p0;
            if d1.hypot2() > 1e-10 {
                d1
            } else {
                let d2 = c.p2 - c.p0;
                if d2.hypot2() > 1e-10 { d2 } else { c.p3 - c.p0 }
            }
        }
    };
    let h = v.hypot();
    if h > 1e-12 { v / h } else { Vec2::ZERO }
}

fn is_sharp_corner(prev: PathSeg, next: PathSeg, cos_thresh: f64) -> bool {
    let t1 = seg_end_tangent(prev);
    let t2 = seg_start_tangent(next);
    if t1.hypot2() < 0.5 || t2.hypot2() < 0.5 {
        return false;
    }
    t1.dot(t2) < cos_thresh
}

/// Coalesces tiny micro-segments (`arclen < micro_tol`) inside a curved subpath into clean
/// chords so high-frequency sub-pixel jitter does not block `kurbo::simplify_bezpath`.
fn coalesce_micro_segments(segs: &[PathSeg], micro_tol: f64, cos_thresh: f64) -> Vec<PathSeg> {
    if segs.len() <= 2 {
        return segs.to_vec();
    }
    let mut out: Vec<PathSeg> = Vec::with_capacity(segs.len());
    let mut run_pts: Vec<Point> = Vec::new();

    for &seg in segs {
        let is_tiny = seg.arclen(1e-3) < micro_tol * 2.0;
        if is_tiny {
            if run_pts.is_empty() {
                run_pts.push(seg.start());
            }
            run_pts.push(seg.end());
        } else {
            if run_pts.len() >= 2 {
                let simplified = rdp_simplify_open(&run_pts, micro_tol);
                for w in simplified.windows(2) {
                    if w[0].distance(w[1]) > 1e-9 {
                        out.push(PathSeg::Line(Line::new(w[0], w[1])));
                    }
                }
                run_pts.clear();
            }
            // Merge collinear adjacent lines directly.
            if let (Some(PathSeg::Line(prev_l)), PathSeg::Line(cur_l)) = (out.last().copied(), seg)
                && !is_sharp_corner(PathSeg::Line(prev_l), PathSeg::Line(cur_l), cos_thresh)
                && point_to_segment_dist_sq(prev_l.p1, prev_l.p0, cur_l.p1) <= micro_tol * micro_tol
            {
                *out.last_mut().unwrap() = PathSeg::Line(Line::new(prev_l.p0, cur_l.p1));
                continue;
            }
            out.push(seg);
        }
    }

    if run_pts.len() >= 2 {
        let simplified = rdp_simplify_open(&run_pts, micro_tol);
        for w in simplified.windows(2) {
            if w[0].distance(w[1]) > 1e-9 {
                out.push(PathSeg::Line(Line::new(w[0], w[1])));
            }
        }
    }

    out
}

fn max_chain_deviation(orig_segs: &[PathSeg], candidate: &BezPath) -> f64 {
    let cand_segs: Vec<PathSeg> = candidate.segments().collect();
    if cand_segs.is_empty() {
        return f64::INFINITY;
    }
    let mut max_err_sq = 0.0_f64;
    for seg in orig_segs {
        for step in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let pt = seg.eval(step);
            let mut best_sq = f64::INFINITY;
            for cseg in &cand_segs {
                let d_sq = cseg.nearest(pt, 1e-3).distance_sq;
                if d_sq < best_sq {
                    best_sq = d_sq;
                }
            }
            max_err_sq = max_err_sq.max(best_sq);
        }
    }
    max_err_sq.sqrt()
}

/// Simplifies a `BezPath` within geometric `tol` (in user units) while strictly preserving
/// sharp corners (`> corner_angle_deg`) and closed subpaths (`Z`).
pub fn simplify_bezpath_preserving_corners(
    path: &BezPath,
    tol: f64,
    corner_angle_deg: f64,
) -> BezPath {
    if tol <= 0.0 || path.elements().len() <= 2 {
        return path.clone();
    }

    let angle_rad = corner_angle_deg.clamp(2.0, 120.0).to_radians();
    let cos_thresh = angle_rad.cos();
    let simp_opts = SimplifyOptions::default()
        .opt_level(SimplifyOptLevel::Optimize)
        .angle_thresh(angle_rad.tan());

    let mut result = BezPath::new();

    for sp in split_subpaths(path) {
        let all_lines = sp.segs.iter().all(|s| matches!(s, PathSeg::Line(_)));

        if all_lines {
            let mut pts = Vec::with_capacity(sp.segs.len() + 1);
            pts.push(sp.start);
            for seg in &sp.segs {
                pts.push(seg.end());
            }

            if sp.closed {
                let ring = rdp_simplify_closed(&pts, tol);
                if let Some(&first) = ring.first() {
                    result.move_to(first);
                    for &p in &ring[1..] {
                        result.line_to(p);
                    }
                    result.close_path();
                }
            } else {
                let chain = rdp_simplify_open(&pts, tol);
                if let Some(&first) = chain.first() {
                    result.move_to(first);
                    for &p in &chain[1..] {
                        result.line_to(p);
                    }
                }
            }
            continue;
        }

        // Subpath has quadratic/cubic curves: coalesce micro-jitter first, then split at corners
        // and simplify each smooth span via `kurbo::simplify::simplify_bezpath`.
        let cleaned_segs = coalesce_micro_segments(&sp.segs, tol, cos_thresh);
        if cleaned_segs.is_empty() {
            continue;
        }

        let mut spans: Vec<Vec<PathSeg>> = Vec::new();
        let mut cur_span: Vec<PathSeg> = Vec::new();
        for seg in cleaned_segs {
            if let Some(&prev) = cur_span.last()
                && is_sharp_corner(prev, seg, cos_thresh)
            {
                spans.push(std::mem::take(&mut cur_span));
            }
            cur_span.push(seg);
        }
        if !cur_span.is_empty() {
            spans.push(cur_span);
        }

        let mut emitted_moveto = false;
        let sp_first_start = spans[0][0].start();
        let total_spans = spans.len();

        for (span_idx, span) in spans.into_iter().enumerate() {
            let span_bp = BezPath::from_path_segments(span.iter().copied());
            let chosen = if span.len() >= 2 {
                let candidate = simplify_bezpath(span_bp.clone(), tol, &simp_opts);
                let cand_segs = candidate.segments().count();
                let mut best = if cand_segs > 0
                    && cand_segs < span.len()
                    && max_chain_deviation(&span, &candidate) <= tol * 1.6
                {
                    candidate
                } else {
                    span_bp.clone()
                };

                // Fallback for noisy-handle AI Bézier chains: whole-span moment curve fit.
                if best.segments().count() * 2 >= span.len() && span.len() >= 6 {
                    let s_fit = SimplifyBezPath::new(&span_bp);
                    let fitted = fit_to_bezpath_opt(&s_fit, tol);
                    let fit_segs = fitted.segments().count();
                    if fit_segs > 0
                        && fit_segs < best.segments().count()
                        && max_chain_deviation(&span, &fitted) <= tol * 1.6
                    {
                        best = fitted;
                    }
                }
                best
            } else {
                span_bp
            };

            let is_last_span = span_idx + 1 == total_spans;
            let chosen_els = chosen.elements();
            for (el_idx, &el) in chosen_els.iter().enumerate() {
                match el {
                    PathEl::MoveTo(p) => {
                        if !emitted_moveto {
                            result.move_to(p);
                            emitted_moveto = true;
                        }
                    }
                    PathEl::LineTo(p) => {
                        // On closed subpaths, omit redundant closing LineTo back to start before Z.
                        if sp.closed
                            && is_last_span
                            && el_idx + 1 == chosen_els.len()
                            && p.distance(sp_first_start) < 1e-5
                            && result.elements().len() >= 3
                        {
                            continue;
                        }
                        result.line_to(p);
                    }
                    PathEl::QuadTo(p1, p2) => result.quad_to(p1, p2),
                    PathEl::CurveTo(p1, p2, p3) => result.curve_to(p1, p2, p3),
                    PathEl::ClosePath => {}
                }
            }
        }

        if sp.closed && emitted_moveto {
            result.close_path();
        }
    }

    result
}

/// Formats a `BezPath` into a compact, standards-compliant SVG `d` string with bounded float precision.
pub fn format_bezpath_svg(path: &BezPath, precision: u8) -> String {
    let mut out = String::with_capacity(path.elements().len() * 12);
    let mut cur = Point::ORIGIN;
    let mut subpath_start = Point::ORIGIN;
    let eps = 0.5 * 10_f64.powi(-i32::from(precision));

    for (idx, &el) in path.elements().iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        match el {
            PathEl::MoveTo(p) => {
                out.push('M');
                out.push_str(&format_float(p.x, precision));
                out.push(' ');
                out.push_str(&format_float(p.y, precision));
                cur = p;
                subpath_start = p;
            }
            PathEl::LineTo(p) => {
                let dx = (p.x - cur.x).abs();
                let dy = (p.y - cur.y).abs();
                if dy <= eps && dx > eps {
                    out.push('H');
                    out.push_str(&format_float(p.x, precision));
                } else if dx <= eps && dy > eps {
                    out.push('V');
                    out.push_str(&format_float(p.y, precision));
                } else {
                    out.push('L');
                    out.push_str(&format_float(p.x, precision));
                    out.push(' ');
                    out.push_str(&format_float(p.y, precision));
                }
                cur = p;
            }
            PathEl::QuadTo(p1, p2) => {
                out.push('Q');
                out.push_str(&format_float(p1.x, precision));
                out.push(' ');
                out.push_str(&format_float(p1.y, precision));
                out.push(' ');
                out.push_str(&format_float(p2.x, precision));
                out.push(' ');
                out.push_str(&format_float(p2.y, precision));
                cur = p2;
            }
            PathEl::CurveTo(p1, p2, p3) => {
                out.push('C');
                out.push_str(&format_float(p1.x, precision));
                out.push(' ');
                out.push_str(&format_float(p1.y, precision));
                out.push(' ');
                out.push_str(&format_float(p2.x, precision));
                out.push(' ');
                out.push_str(&format_float(p2.y, precision));
                out.push(' ');
                out.push_str(&format_float(p3.x, precision));
                out.push(' ');
                out.push_str(&format_float(p3.y, precision));
                cur = p3;
            }
            PathEl::ClosePath => {
                out.push('Z');
                cur = subpath_start;
            }
        }
    }

    out
}

/// Simplifies an SVG `<path d="...">` string via `kurbo::BezPath`.
pub fn simplify_svg_path_data(
    d: &str,
    tol: f64,
    corner_angle_deg: f64,
    precision: u8,
) -> Option<(String, PathSimplifyStats)> {
    let orig_bp = parse_svg_path_to_bezpath(d)?;
    let segments_before = orig_bp.segments().count();
    if segments_before == 0 {
        return None;
    }

    let simplified_bp = simplify_bezpath_preserving_corners(&orig_bp, tol, corner_angle_deg);
    let segments_after = simplified_bp.segments().count();
    if segments_after == 0 {
        return None;
    }

    let formatted = format_bezpath_svg(&simplified_bp, precision);
    let simplified = segments_after < segments_before;
    if simplified || formatted.len() < d.trim().len() {
        Some((
            formatted,
            PathSimplifyStats {
                segments_before,
                segments_after,
                changed: true,
                simplified,
            },
        ))
    } else {
        Some((
            d.trim().to_string(),
            PathSimplifyStats {
                segments_before,
                segments_after: segments_before,
                changed: false,
                simplified: false,
            },
        ))
    }
}

/// Simplifies an SVG `<polyline>` or `<polygon>` `points="..."` attribute using corner-preserving RDP.
pub fn simplify_svg_points_attr(
    points_str: &str,
    is_closed_polygon: bool,
    tol: f64,
    precision: u8,
) -> Option<(String, PathSimplifyStats)> {
    let pts = parse_svg_points(points_str)?;
    let segments_before = if is_closed_polygon {
        pts.len()
    } else {
        pts.len().saturating_sub(1)
    };
    if segments_before == 0 {
        return None;
    }

    let simplified = if is_closed_polygon {
        rdp_simplify_closed(&pts, tol)
    } else {
        rdp_simplify_open(&pts, tol)
    };

    let segments_after = if is_closed_polygon {
        simplified.len()
    } else {
        simplified.len().saturating_sub(1)
    };

    let mut formatted = String::with_capacity(simplified.len() * 10);
    for (idx, p) in simplified.iter().enumerate() {
        if idx > 0 {
            formatted.push(' ');
        }
        formatted.push_str(&format_float(p.x, precision));
        formatted.push(',');
        formatted.push_str(&format_float(p.y, precision));
    }

    let geom_simplified = segments_after < segments_before;
    if geom_simplified || formatted.len() < points_str.trim().len() {
        Some((
            formatted,
            PathSimplifyStats {
                segments_before,
                segments_after,
                changed: true,
                simplified: geom_simplified,
            },
        ))
    } else {
        Some((
            points_str.trim().to_string(),
            PathSimplifyStats {
                segments_before,
                segments_after: segments_before,
                changed: false,
                simplified: false,
            },
        ))
    }
}
