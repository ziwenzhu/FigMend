#!/usr/bin/env python3
"""FigMend `.ai` Corpus Triage & Release-Gate Analyzer.

Dependency-light Python 3 CLI (works out-of-the-box with Python's standard library and optionally
enriches reports with `pandas` summary tables and `matplotlib` diagnostic charts when installed).

Key invariants:
- `.ai` draft gate: evaluates whether VectorCraft `.ai` round-trip passes >= 98.0% of
  corpus figures with zero panics before `save_draft` may be unlocked.
- latency targets: evaluates p50 / p95 / max wall-clock latencies across typical
  (< 5,000 items) and large (~50,000 items) figures.
- root-cause triage: groups failures by `feature_used`, `missing_font`, `ai_version`,
  and `plotting_tool` to surface actionable upstream patterns.
- strict privacy guard: outputs ONLY sanitized filename stems + truncated 12-hex-char
  `blake3` hashes (`<stem>#<blake3_12>`), actively scrubbing any directory paths or figure text.
"""

from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass, field
import hashlib
import json
from pathlib import Path
import re
import statistics
import sys
from typing import Any, Iterable, Mapping, Sequence

# gate: VectorCraft `.ai` draft saving requires >= 98% structural + SSIM round-trip pass.
AI_DRAFT_ROUND_TRIP_GATE: float = 0.98
DEFAULT_SSIM_THRESHOLD: float = 0.985
LARGE_FIGURE_ITEM_THRESHOLD: int = 5_000

# Latency budgets in milliseconds: (typical_budget_ms, large_budget_ms)
LATENCY_TARGETS_MS: dict[str, tuple[float, float]] = {
    "headless_check_ms": (200.0, 1500.0),
    "ai_attach_ms": (3000.0, 25000.0),
    "fix_plan_ms": (50.0, 500.0),
    "apply_batch_ms": (2000.0, 6000.0),
    "preview_render_ms": (3000.0, 10000.0),
    "pdf_export_ms": (10000.0, 30000.0),
}
BATCH_50_FILES_TARGET_MS: float = 10_000.0

_WINDOWS_PATH_RE = re.compile(r"[A-Za-z]:\\[^\s\"'`]+")
_POSIX_ABS_PATH_RE = re.compile(r"(?<![A-Za-z0-9_])/(?:Users|home|var|tmp|mnt|Volumes|opt|private)/[^\s\"'`]+")
_HEX_RE = re.compile(r"^[0-9a-fA-F]{6,128}$")
_SAFE_STEM_RE = re.compile(r"[^A-Za-z0-9._\-]+")


def sanitize_privacy_id(raw_name_or_path: str, raw_blake3: str | None) -> str:
    """Return strictly `<stem>#<blake3_12>` with zero directory components (privacy)."""
    normalized = str(raw_name_or_path or "unknown").replace("\\", "/")
    leaf = normalized.rsplit("/", 1)[-1]
    if "." in leaf and not leaf.startswith("."):
        leaf = leaf.rsplit(".", 1)[0]
    safe_stem = _SAFE_STEM_RE.sub("_", leaf).strip("_") or "figure"
    if len(safe_stem) > 48:
        safe_stem = safe_stem[:48]

    candidate_hash = (raw_blake3 or "").strip().lower()
    if candidate_hash.startswith("blake3:"):
        candidate_hash = candidate_hash.split(":", 1)[1]
    if not _HEX_RE.match(candidate_hash):
        candidate_hash = hashlib.blake2s(safe_stem.encode("utf-8"), digest_size=6).hexdigest()
    return f"{safe_stem}#{candidate_hash[:12]}"


def redact_sensitive_text(value: str) -> str:
    """Scrub any accidental filesystem paths from error codes or feature labels."""
    scrubbed = _WINDOWS_PATH_RE.sub("<redacted-path>", str(value))
    scrubbed = _POSIX_ABS_PATH_RE.sub("<redacted-path>", scrubbed)
    return scrubbed


def assert_privacy_clean(report_text: str) -> None:
    """Verify rendered report contains no leaked host paths."""
    if _WINDOWS_PATH_RE.search(report_text) or _POSIX_ABS_PATH_RE.search(report_text):
        raise ValueError("Privacy guard violation: filesystem path detected in corpus report output")


@dataclass(frozen=True)
class FigureRecord:
    figure_id: str
    tier: str
    item_count: int
    opens_ok: bool
    panicked: bool
    structure_ok: bool
    measurements_ok: bool
    max_text_delta_pt: float
    max_stroke_delta_pt: float
    rendering_ok: bool
    min_ssim: float
    export_ok: bool
    ai_round_trip_ok: bool | None
    checker_agreement_ok: bool
    overall_passed: bool = True
    features_used: tuple[str, ...] = field(default_factory=tuple)
    missing_fonts: tuple[str, ...] = field(default_factory=tuple)
    ai_version: str = "unknown"
    plotting_tool: str = "unknown"
    timings_ms: Mapping[str, float] = field(default_factory=dict)
    failed_metrics: tuple[str, ...] = field(default_factory=tuple)


def _as_bool(entry: Mapping[str, Any], keys: Sequence[str], default: bool) -> bool:
    for key in keys:
        if key in entry and entry[key] is not None:
            return bool(entry[key])
    return default


def _as_opt_bool(entry: Mapping[str, Any], keys: Sequence[str]) -> bool | None:
    for key in keys:
        if key in entry and entry[key] is not None:
            return bool(entry[key])
    return None


def _as_float(entry: Mapping[str, Any], keys: Sequence[str], default: float) -> float:
    for key in keys:
        if key in entry and entry[key] is not None:
            try:
                return float(entry[key])
            except (TypeError, ValueError):
                continue
    return default


def _as_str_tuple(raw: Any) -> tuple[str, ...]:
    if raw is None:
        return ()
    if isinstance(raw, str):
        cleaned = redact_sensitive_text(raw).strip()
        return (cleaned,) if cleaned else ()
    if isinstance(raw, Iterable):
        out: list[str] = []
        for item in raw:
            cleaned = redact_sensitive_text(str(item)).strip()
            if cleaned:
                out.append(cleaned)
        return tuple(out)
    return ()


def normalize_figure_entry(raw: Mapping[str, Any]) -> FigureRecord:
    """Normalize a single figure entry from `figmend corpus` JSON while stripping private fields."""
    stem_source = (
        raw.get("stem")
        or raw.get("figure_stem")
        or raw.get("id")
        or raw.get("file_name")
        or raw.get("path")
        or "figure"
    )
    blake3_source = (
        raw.get("blake3_short")
        or raw.get("blake3_hex")
        or raw.get("source_blake3_hex")
        or raw.get("blake3")
    )
    fig_id = sanitize_privacy_id(str(stem_source), str(blake3_source) if blake3_source else None)

    metrics = raw.get("metrics") if isinstance(raw.get("metrics"), Mapping) else raw
    triage = raw.get("triage") if isinstance(raw.get("triage"), Mapping) else raw

    raw_failure_cause = raw.get("failure_cause") or metrics.get("failure_cause") or triage.get("failure_cause")
    failure_cause_str = (
        redact_sensitive_text(str(raw_failure_cause)).strip()
        if raw_failure_cause is not None
        else ""
    )

    panicked = (
        _as_bool(metrics, ("panicked", "caught_panic"), False)
        or failure_cause_str == "panic_caught"
    )
    opens_ok = (
        (not panicked)
        and _as_bool(metrics, ("opened_ok", "opens_ok", "opens", "open_ok"), True)
        and failure_cause_str not in ("ai_private_stream_only", "parse_failure")
    )

    max_text_delta = _as_float(metrics, ("max_text_delta_pt", "text_size_delta_pt"), 0.0)
    max_stroke_delta = _as_float(metrics, ("max_stroke_delta_pt", "stroke_width_delta_pt"), 0.0)
    min_ssim = _as_float(metrics, ("render_ssim", "min_ssim", "ssim"), 1.0)

    structure_ok = (
        opens_ok
        and _as_bool(metrics, ("structure_match", "structure_ok", "structure"), True)
        and failure_cause_str != "structure_mismatch"
    )
    measurements_ok = (
        opens_ok
        and _as_bool(metrics, ("measurements_match", "measurements_ok", "measurements"), True)
        and failure_cause_str != "measurement_drift"
        and max_text_delta <= 0.05 + 1e-9
        and max_stroke_delta <= 0.01 + 1e-9
    )

    has_render_ssim_only = (
        "render_ssim" in metrics
        and metrics.get("render_ssim") is not None
        and "rendering_ok" not in metrics
        and "rendering" not in metrics
    )
    ssim_gate = 0.95 if has_render_ssim_only else DEFAULT_SSIM_THRESHOLD
    rendering_ok = (
        opens_ok
        and failure_cause_str != "ssim_below_threshold"
        and _as_bool(metrics, ("rendering_ok", "rendering"), min_ssim >= ssim_gate)
    )
    export_ok = opens_ok and _as_bool(metrics, ("export_ok", "export"), True)
    ai_round_trip_ok = _as_opt_bool(metrics, ("ai_round_trip_ok", "ai_round_trip", "round_trip_ok"))
    if not opens_ok and ai_round_trip_ok is True:
        ai_round_trip_ok = False
    checker_agreement_ok = (
        opens_ok
        and _as_bool(metrics, ("checker_agreement_ok", "checker_agreement"), True)
        and failure_cause_str != "checker_disagreement"
    )

    base_features = list(
        _as_str_tuple(
            triage.get("features_used") or triage.get("features") or triage.get("feature_used")
        )
    )
    if failure_cause_str and failure_cause_str not in base_features:
        base_features.append(failure_cause_str)
    features = tuple(base_features)

    missing_fonts = _as_str_tuple(triage.get("missing_fonts") or triage.get("missing_font"))
    ai_version = redact_sensitive_text(
        str(triage.get("ai_version") or triage.get("creator_version") or "unknown")
    ).strip() or "unknown"
    plotting_tool = redact_sensitive_text(
        str(triage.get("plotting_tool") or triage.get("tool_hint") or "unknown")
    ).strip() or "unknown"

    raw_timings = raw.get("timings_ms") if isinstance(raw.get("timings_ms"), Mapping) else {}
    timings: dict[str, float] = {}
    for metric_key in LATENCY_TARGETS_MS:
        if metric_key in raw_timings and raw_timings[metric_key] is not None:
            timings[metric_key] = float(raw_timings[metric_key])
        elif metric_key in raw and raw[metric_key] is not None:
            timings[metric_key] = float(raw[metric_key])
    if "headless_check_ms" not in timings:
        elapsed_raw = raw.get("elapsed_ms")
        if elapsed_raw is None and isinstance(metrics, Mapping):
            elapsed_raw = metrics.get("elapsed_ms")
        if elapsed_raw is not None:
            try:
                timings["headless_check_ms"] = float(elapsed_raw)
            except (TypeError, ValueError):
                pass

    failed: list[str] = []
    if not opens_ok:
        failed.append("opens")
    if not structure_ok:
        failed.append("structure")
    if not measurements_ok:
        failed.append("measurements")
    if not rendering_ok:
        failed.append("rendering")
    if not export_ok:
        failed.append("export")
    if ai_round_trip_ok is False:
        failed.append("ai_round_trip")
    if not checker_agreement_ok:
        failed.append("checker_agreement")

    explicit_passed = _as_opt_bool(raw, ("passed",))
    if explicit_passed is False and not failed:
        failed.append(failure_cause_str or "corpus_record_failed")
    overall_passed = (explicit_passed is not False) and (len(failed) == 0)

    return FigureRecord(
        figure_id=fig_id,
        tier=str(raw.get("tier") or "bulk"),
        item_count=int(raw.get("item_count") or raw.get("page_item_count") or 0),
        opens_ok=opens_ok,
        panicked=panicked,
        structure_ok=structure_ok,
        measurements_ok=measurements_ok,
        max_text_delta_pt=max_text_delta,
        max_stroke_delta_pt=max_stroke_delta,
        rendering_ok=rendering_ok,
        min_ssim=min_ssim,
        export_ok=export_ok,
        ai_round_trip_ok=ai_round_trip_ok,
        checker_agreement_ok=checker_agreement_ok,
        overall_passed=overall_passed,
        features_used=features,
        missing_fonts=missing_fonts,
        ai_version=ai_version,
        plotting_tool=plotting_tool,
        timings_ms=timings,
        failed_metrics=tuple(failed),
    )


def load_corpus_records(payload: Mapping[str, Any] | Sequence[Any]) -> tuple[list[FigureRecord], dict[str, Any]]:
    meta: dict[str, Any] = {}
    if isinstance(payload, Mapping):
        raw_list: Any = []
        for list_key in ("records", "figures", "results", "entries"):
            if list_key in payload and payload[list_key] is not None:
                raw_list = payload[list_key]
                break
        if isinstance(raw_list, Mapping):
            raw_list = list(raw_list.values())
        if "batch_50_files_ms" in payload and payload["batch_50_files_ms"] is not None:
            meta["batch_50_files_ms"] = float(payload["batch_50_files_ms"])
        if "vectorcraft_rev" in payload and payload["vectorcraft_rev"] is not None:
            meta["vectorcraft_rev"] = redact_sensitive_text(str(payload["vectorcraft_rev"]))[:40]
        if "draft_save_gate_passed" in payload and payload["draft_save_gate_passed"] is not None:
            meta["draft_save_gate_passed"] = bool(payload["draft_save_gate_passed"])
        if "pass_rate" in payload and payload["pass_rate"] is not None:
            meta["pass_rate"] = float(payload["pass_rate"])
        if "median_check_ms" in payload and payload["median_check_ms"] is not None:
            meta["median_check_ms"] = float(payload["median_check_ms"])
    else:
        raw_list = payload

    records = [normalize_figure_entry(item) for item in raw_list if isinstance(item, Mapping)]
    return records, meta


def _percentile(sorted_vals: Sequence[float], q: float) -> float:
    if not sorted_vals:
        return 0.0
    if len(sorted_vals) == 1:
        return sorted_vals[0]
    pos = (len(sorted_vals) - 1) * q
    lo = int(pos)
    hi = min(lo + 1, len(sorted_vals) - 1)
    frac = pos - lo
    return sorted_vals[lo] * (1.0 - frac) + sorted_vals[hi] * frac


def analyze_records(records: Sequence[FigureRecord], meta: Mapping[str, Any]) -> dict[str, Any]:
    total = len(records)
    panic_count = sum(1 for r in records if r.panicked)

    def rate(pred_count: int, denom: int) -> float:
        return (pred_count / denom) if denom > 0 else 0.0

    opens_pass = sum(1 for r in records if r.opens_ok)
    structure_pass = sum(1 for r in records if r.structure_ok)
    measurements_pass = sum(1 for r in records if r.measurements_ok)
    rendering_pass = sum(1 for r in records if r.rendering_ok)
    export_pass = sum(1 for r in records if r.export_ok)
    agreement_pass = sum(1 for r in records if r.checker_agreement_ok)

    rt_evaluated = [r for r in records if r.ai_round_trip_ok is not None]
    if rt_evaluated:
        rt_pass = sum(1 for r in rt_evaluated if r.ai_round_trip_ok is True)
        rt_denom = len(rt_evaluated)
        rt_rate = rate(rt_pass, rt_denom)
        draft_gate_passed = (
            rt_denom > 0
            and panic_count == 0
            and rt_rate >= AI_DRAFT_ROUND_TRIP_GATE
        )
    else:
        # `figmend_core::CorpusSummaryReport` reports overall `passed` / `pass_rate` / `draft_save_gate_passed`
        overall_pass_count = sum(1 for r in records if r.overall_passed)
        rt_pass = overall_pass_count
        rt_denom = total
        rt_rate = float(meta["pass_rate"]) if "pass_rate" in meta else rate(overall_pass_count, total)
        computed_gate = total > 0 and panic_count == 0 and rt_rate >= AI_DRAFT_ROUND_TRIP_GATE
        if "draft_save_gate_passed" in meta:
            draft_gate_passed = bool(meta["draft_save_gate_passed"]) and panic_count == 0
        else:
            draft_gate_passed = computed_gate

    metric_rates = {
        "opens": {"passed": opens_pass, "total": total, "rate": round(rate(opens_pass, total), 6)},
        "structure": {
            "passed": structure_pass,
            "total": total,
            "rate": round(rate(structure_pass, total), 6),
        },
        "measurements": {
            "passed": measurements_pass,
            "total": total,
            "rate": round(rate(measurements_pass, total), 6),
        },
        "rendering": {
            "passed": rendering_pass,
            "total": total,
            "rate": round(rate(rendering_pass, total), 6),
        },
        "export": {"passed": export_pass, "total": total, "rate": round(rate(export_pass, total), 6)},
        "checker_agreement": {
            "passed": agreement_pass,
            "total": total,
            "rate": round(rate(agreement_pass, total), 6),
        },
        "ai_round_trip": {
            "passed": rt_pass,
            "total": rt_denom,
            "rate": round(rt_rate, 6),
        },
    }

    # Latency evaluation (partitioned into typical <5k items vs large >=5k items)
    latency_summary: dict[str, Any] = {}
    for metric_key, (typ_budget, lg_budget) in LATENCY_TARGETS_MS.items():
        for bucket_name, budget_ms, pred in (
            ("typical_lt_5k", typ_budget, lambda r: r.item_count < LARGE_FIGURE_ITEM_THRESHOLD),
            ("large_ge_5k", lg_budget, lambda r: r.item_count >= LARGE_FIGURE_ITEM_THRESHOLD),
        ):
            vals = sorted(
                r.timings_ms[metric_key]
                for r in records
                if pred(r) and metric_key in r.timings_ms
            )
            if not vals:
                continue
            p50 = _percentile(vals, 0.50)
            p95 = _percentile(vals, 0.95)
            max_v = vals[-1]
            latency_summary[f"{metric_key}.{bucket_name}"] = {
                "samples": len(vals),
                "budget_ms": budget_ms,
                "mean_ms": round(statistics.fmean(vals), 2),
                "p50_ms": round(p50, 2),
                "p95_ms": round(p95, 2),
                "max_ms": round(max_v, 2),
                "within_p95_target": p95 <= budget_ms,
            }

    if "batch_50_files_ms" in meta:
        batch_ms = float(meta["batch_50_files_ms"])
    else:
        headless_vals = [r.timings_ms["headless_check_ms"] for r in records if "headless_check_ms" in r.timings_ms]
        # Estimate 8-core lock-free rayon throughput if explicit batch wall time wasn't supplied
        batch_ms = (statistics.fmean(headless_vals) * 50.0 / 8.0) if headless_vals else 0.0

    if batch_ms > 0.0:
        latency_summary["batch_check_50_files"] = {
            "budget_ms": BATCH_50_FILES_TARGET_MS,
            "measured_or_projected_ms": round(batch_ms, 2),
            "within_target": batch_ms <= BATCH_50_FILES_TARGET_MS,
        }

    # Failure root-cause triage (feature_used, missing_font, ai_version, plotting_tool)
    by_feature: Counter[str] = Counter()
    by_missing_font: Counter[str] = Counter()
    by_ai_version: Counter[str] = Counter()
    by_plotting_tool: Counter[str] = Counter()
    metric_feature_matrix: dict[str, Counter[str]] = defaultdict(Counter)
    failing_figure_ids: list[dict[str, Any]] = []

    for rec in records:
        if not rec.failed_metrics:
            continue
        failing_figure_ids.append(
            {
                "figure": rec.figure_id,
                "tier": rec.tier,
                "failed_metrics": list(rec.failed_metrics),
            }
        )
        for feat in rec.features_used or ("unspecified_feature",):
            by_feature[feat] += 1
            for fm in rec.failed_metrics:
                metric_feature_matrix[fm][feat] += 1
        for mf in rec.missing_fonts:
            by_missing_font[mf] += 1
        by_ai_version[rec.ai_version] += 1
        by_plotting_tool[rec.plotting_tool] += 1

    headlines: list[str] = []
    for metric_name, feat_counts in sorted(metric_feature_matrix.items()):
        total_for_metric = sum(1 for r in records if metric_name in r.failed_metrics)
        if total_for_metric == 0 or not feat_counts:
            continue
        top_feat, top_cnt = feat_counts.most_common(1)[0]
        if top_cnt == total_for_metric:
            headlines.append(
                f"{total_for_metric} figure(s) fail {metric_name}, all with `{top_feat}`"
            )
        else:
            headlines.append(
                f"{total_for_metric} figure(s) fail {metric_name} ({top_cnt}/{total_for_metric} involve `{top_feat}`)"
            )

    return {
        "schema_version": 1,
        "vectorcraft_rev": meta.get("vectorcraft_rev", "unspecified"),
        "total_figures": total,
        "panic_count": panic_count,
        "section_2_3_ai_draft_gate": {
            "required_pass_rate": AI_DRAFT_ROUND_TRIP_GATE,
            "measured_pass_rate": round(rt_rate, 6),
            "evaluated_figures": len(rt_evaluated),
            "zero_panics": panic_count == 0,
            "gate_passed": draft_gate_passed,
            "recommendation": (
                "PASS: eligible to unlock experimental VectorCraft `save_draft` for passing figures."
                if draft_gate_passed
                else "HOLD: keep `save_draft` disabled; use `.figmend-plan.json` -> `apply_plan` in Illustrator."
            ),
        },
        "metrics": metric_rates,
        "table_6_3_latency": latency_summary,
        "triage": {
            "headlines": headlines,
            "by_feature_used": dict(by_feature.most_common()),
            "by_missing_font": dict(by_missing_font.most_common()),
            "by_ai_version": dict(by_ai_version.most_common()),
            "by_plotting_tool": dict(by_plotting_tool.most_common()),
            "failing_figures": failing_figure_ids,
        },
    }


def format_markdown_summary(summary: Mapping[str, Any]) -> str:
    gate = summary["section_2_3_ai_draft_gate"]
    gate_badge = "PASS" if gate["gate_passed"] else "HOLD"
    lines: list[str] = [
        "# FigMend Corpus Evaluation Report",
        "",
        f"- **Total Figures Evaluated**: {summary['total_figures']} (`panics`: {summary['panic_count']})",
        f"- **VectorCraft Pin**: `{summary['vectorcraft_rev']}`",
        (
            f"- **`.ai` Draft Gate (>= {gate['required_pass_rate'] * 100:.1f}%)**: "
            f"**{gate_badge}** ({gate['measured_pass_rate'] * 100:.2f}% across {gate['evaluated_figures']} round-trip figures) — {gate['recommendation']}"
        ),
        "",
        "## 1. Automated Corpus Metrics",
        "",
        "| Metric | Passed | Evaluated | Pass Rate |",
        "|---|---:|---:|---:|",
    ]
    for m_name, m_val in summary["metrics"].items():
        lines.append(
            f"| `{m_name}` | {m_val['passed']} | {m_val['total']} | {m_val['rate'] * 100:.2f}% |"
        )

    lines.extend(
        [
            "",
            "## 2. Latency vs. Targets",
            "",
            "| Operation Bucket | Samples | p50 (ms) | p95 (ms) | Max (ms) | Budget (ms) | Status |",
            "|---|---:|---:|---:|---:|---:|---|",
        ]
    )
    for k, lat in summary["table_6_3_latency"].items():
        if k == "batch_check_50_files":
            status = "PASS" if lat["within_target"] else "SLOW"
            lines.append(
                f"| `batch_check` (50 files) | — | — | {lat['measured_or_projected_ms']:.1f} | — | {lat['budget_ms']:.1f} | {status} |"
            )
        else:
            status = "PASS" if lat["within_p95_target"] else "SLOW"
            lines.append(
                f"| `{k}` | {lat['samples']} | {lat['p50_ms']:.1f} | {lat['p95_ms']:.1f} | {lat['max_ms']:.1f} | {lat['budget_ms']:.1f} | {status} |"
            )

    triage = summary["triage"]
    lines.extend(["", "## 3. Root-Cause Failure Triage", ""])
    if triage["headlines"]:
        for hl in triage["headlines"]:
            lines.append(f"- {hl}")
    else:
        lines.append("- Zero corpus failures recorded.")

    for title, key in (
        ("By Illustrator / PDF Feature", "by_feature_used"),
        ("By Missing Font", "by_missing_font"),
        ("By `.ai` Creator Version", "by_ai_version"),
        ("By Source Plotting Tool", "by_plotting_tool"),
    ):
        bucket = triage[key]
        if bucket:
            pairs = ", ".join(f"`{name}` ({cnt})" for name, cnt in bucket.items())
            lines.append(f"- **{title}**: {pairs}")

    if triage["failing_figures"]:
        lines.extend(
            [
                "",
                "### Failing Figures (Privacy-Safe `stem#blake3_12`)",
                "",
                "| Figure ID | Tier | Failed Metrics |",
                "|---|---|---|",
            ]
        )
        for item in triage["failing_figures"]:
            joined = ", ".join(f"`{m}`" for m in item["failed_metrics"])
            lines.append(f"| `{item['figure']}` | {item['tier']} | {joined} |")

    md = "\n".join(lines) + "\n"
    assert_privacy_clean(md)
    return md


def maybe_emit_optional_plots(summary: Mapping[str, Any], plot_dir: Path) -> list[Path]:
    """Optionally emit CSV + PNG charts when `pandas` / `matplotlib` are installed."""
    written: list[Path] = []
    plot_dir.mkdir(parents=True, exist_ok=True)

    try:
        import pandas as pd  # type: ignore[import-not-found]

        metrics_df = pd.DataFrame.from_dict(summary["metrics"], orient="index")
        csv_path = plot_dir / "corpus_metrics.csv"
        metrics_df.to_csv(csv_path, index_label="metric")
        written.append(csv_path)
    except ImportError:
        pass

    try:
        import matplotlib  # type: ignore[import-not-found]

        matplotlib.use("Agg")
        import matplotlib.pyplot as plt  # type: ignore[import-not-found]

        names = list(summary["metrics"].keys())
        rates = [summary["metrics"][k]["rate"] * 100.0 for k in names]
        fig, ax = plt.subplots(figsize=(7.0, 3.6), dpi=150)
        ax.barh(names, rates, color="#0072B2")
        ax.axvline(AI_DRAFT_ROUND_TRIP_GATE * 100.0, color="#D55E00", linestyle="--", label="98% Gate")
        ax.set_xlim(0.0, 102.0)
        ax.set_xlabel("Pass Rate (%)")
        ax.set_title("FigMend Corpus Pass Rates")
        ax.legend(loc="lower right")
        fig.tight_layout()
        chart_path = plot_dir / "corpus_pass_rates.png"
        fig.savefig(chart_path)
        plt.close(fig)
        written.append(chart_path)
    except ImportError:
        pass

    return written


def build_demo_corpus_payload() -> dict[str, Any]:
    """Synthetic privacy-check corpus payload exercising gates, latencies, and triage."""
    figures: list[dict[str, Any]] = []
    for idx in range(1, 50):
        digest = hashlib.blake2s(f"fig_{idx}".encode("utf-8"), digest_size=16).hexdigest()
        has_mesh = idx in (17, 39)
        figures.append(
            {
                # Intentionally pass a full Windows path + raw text snippet to verify privacy scrubbing!
                "path": f"C:\\LabPrivate\\UnpublishedStudy2026\\Fig_{idx:02d}.ai",
                "secret_text_should_be_ignored": "Patient_ID_9941_confidential",
                "blake3_hex": digest,
                "tier": "labeled" if idx <= 20 else "bulk",
                "item_count": 1800 if idx % 10 != 0 else 12000,
                "metrics": {
                    "opens_ok": True,
                    "panicked": False,
                    "structure_ok": True,
                    "measurements_ok": True,
                    "max_text_delta_pt": 0.012,
                    "max_stroke_delta_pt": 0.002,
                    "rendering_ok": not has_mesh,
                    "min_ssim": 0.941 if has_mesh else 0.996,
                    "export_ok": True,
                    "ai_round_trip_ok": not has_mesh,
                    "checker_agreement_ok": True,
                },
                "triage": {
                    "features_used": ["gradient_mesh"] if has_mesh else ["clipping_mask", "live_text"],
                    "missing_fonts": [],
                    "ai_version": "Illustrator 28.0",
                    "plotting_tool": "matplotlib" if idx % 2 == 0 else "ggplot2",
                },
                "timings_ms": {
                    "headless_check_ms": 42.0 if idx % 10 != 0 else 480.0,
                    "fix_plan_ms": 6.5 if idx % 10 != 0 else 95.0,
                },
            }
        )
    return {
        "vectorcraft_rev": "409d821751b9",
        "batch_50_files_ms": 1850.0,
        "figures": figures,
    }


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Analyze `figmend corpus` JSON output against the release gates."
    )
    parser.add_argument(
        "corpus_json",
        nargs="?",
        help="Path to `figmend corpus` JSON report (omit when passing --demo).",
    )
    parser.add_argument(
        "--demo",
        action="store_true",
        help="Run against a built-in synthetic 49-figure corpus report (verifies privacy scrubbing).",
    )
    parser.add_argument("--markdown-out", type=Path, help="Write Markdown report to this file.")
    parser.add_argument("--json-out", type=Path, help="Write normalized JSON triage summary to this file.")
    parser.add_argument(
        "--plot-dir",
        type=Path,
        help="Optional directory for pandas CSV + matplotlib PNG charts when installed.",
    )
    parser.add_argument(
        "--strict-gate",
        action="store_true",
        help="Exit with status 1 if the 98%% `.ai` draft gate is not met.",
    )
    args = parser.parse_args(argv)

    if args.demo:
        raw_payload: Any = build_demo_corpus_payload()
    elif args.corpus_json:
        raw_payload = json.loads(Path(args.corpus_json).read_text(encoding="utf-8"))
    else:
        parser.error("Provide `corpus_json` or pass `--demo`.")

    records, meta = load_corpus_records(raw_payload)
    summary = analyze_records(records, meta)
    markdown = format_markdown_summary(summary)
    serialized_json = json.dumps(summary, indent=2, sort_keys=False) + "\n"
    assert_privacy_clean(serialized_json)

    if args.markdown_out:
        args.markdown_out.parent.mkdir(parents=True, exist_ok=True)
        args.markdown_out.write_text(markdown, encoding="utf-8")
    else:
        sys.stdout.write(markdown)

    if args.json_out:
        args.json_out.parent.mkdir(parents=True, exist_ok=True)
        args.json_out.write_text(serialized_json, encoding="utf-8")

    if args.plot_dir:
        maybe_emit_optional_plots(summary, args.plot_dir)

    if args.strict_gate and not summary["section_2_3_ai_draft_gate"]["gate_passed"]:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
