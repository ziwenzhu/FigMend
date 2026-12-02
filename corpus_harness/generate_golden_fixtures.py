#!/usr/bin/env python3
"""Deterministic pure-Python generator for FigMend golden `.pdf` and `.ai` fixtures.

Run with `python -B corpus_harness/generate_golden_fixtures.py` (zero `__pycache__` or
temporary files created; uses only the Python 3 standard library).

Generates three spec-compliant binary vector/raster fixtures in `tests/golden/`:
1. `noncompliant_nature_2panel.pdf` — 1-page 2-panel figure (`110.0 x 85.0 mm`) seeding all
   major Nature compliance failures (wrong column width, wrong panel label case/sequence,
   CTM-scaled `3.2 pt` tick labels, ASCII hyphen-minus `-2.5` alongside preserved `IL-6`,
   unembedded `/Type1` `/Symbol` `'10 mM'` (`0x6D` = `μM`), `/Subtype /Type3` font run,
   `0.12 pt` hairline grid stroke, Machado 2009 red/green CVD conflict, and `~61 ppi`
   `60 x 40 px` grayscale `/Image` XObject).
2. `compliant_nature_single.pdf` — Clean Nature single-column (`89.0 x 68.0 mm`) 2-panel
   figure with embedded subset TrueType fonts (`ABCDEF+ArialMT` & `BCDEFG+Arial-BoldMT`,
   `/FontFile2` + `/ToUnicode`), `6.5 pt` axis/tick text, bold `8.0 pt` lowercase `'a'` & `'b'`
   panel labels at uniform offsets, `U+2212` (`−2.5`) minus sign, `0.50 pt` strokes,
   Okabe–Ito blue (`#0072B2`) & vermilion (`#D55E00`) series, and a `360 ppi` grayscale
   Western blot `/Image` XObject (`355 x 236 px` at `25.0 x 16.6 mm`).
3. `multi_artboard_main_and_ed.ai` — Multi-page PDF-compatible Adobe Illustrator `.ai`
   container (`%PDF-1.5` + `/PieceInfo` `/Illustrator` + `%AI9_PrivateDataBegin` stream)
   with Artboard 0 (`"Fig 1"`, `89.0 x 70.0 mm`), Artboard 1 (`"Extended Data Fig 1"`,
   `183.0 x 150.0 mm`), and pasteboard scratch stroke + text outside Page 0's `CropBox`.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import math
from pathlib import Path
import struct
import sys
import zlib

PT_PER_INCH: float = 72.0
MM_PER_INCH: float = 25.4
PT_PER_MM: float = PT_PER_INCH / MM_PER_INCH


def mm_to_pt(mm: float) -> float:
    """Convert millimeters to PDF user-space points (`1 mm = 72 / 25.4 pt`)."""
    return mm * PT_PER_MM


# =============================================================================
# Pure-Python RFC-Spec BLAKE3 (256-bit) Digest for Zero-Dependency Verification
# =============================================================================

_BLAKE3_IV = (
    0x6A09E667,
    0xBB67AE85,
    0x3C6EF372,
    0xA54FF53A,
    0x510E527F,
    0x9B05688C,
    0x1F83D9AB,
    0x5BE0CD19,
)
_MSG_PERMUTATION = (2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8)
_CHUNK_START = 1 << 0
_CHUNK_END = 1 << 1
_PARENT = 1 << 2
_ROOT = 1 << 3


def _rotr32(x: int, n: int) -> int:
    return ((x >> n) | ((x << (32 - n)) & 0xFFFFFFFF)) & 0xFFFFFFFF


def _g(state: list[int], a: int, b: int, c: int, d: int, mx: int, my: int) -> None:
    state[a] = (state[a] + state[b] + mx) & 0xFFFFFFFF
    state[d] = _rotr32(state[d] ^ state[a], 16)
    state[c] = (state[c] + state[d]) & 0xFFFFFFFF
    state[b] = _rotr32(state[b] ^ state[c], 12)
    state[a] = (state[a] + state[b] + my) & 0xFFFFFFFF
    state[d] = _rotr32(state[d] ^ state[a], 8)
    state[c] = (state[c] + state[d]) & 0xFFFFFFFF
    state[b] = _rotr32(state[b] ^ state[c], 7)


def _blake3_compress(
    cv: tuple[int, ...],
    block_words: tuple[int, ...],
    counter: int,
    block_len: int,
    flags: int,
) -> tuple[int, ...]:
    state = [
        cv[0],
        cv[1],
        cv[2],
        cv[3],
        cv[4],
        cv[5],
        cv[6],
        cv[7],
        _BLAKE3_IV[0],
        _BLAKE3_IV[1],
        _BLAKE3_IV[2],
        _BLAKE3_IV[3],
        counter & 0xFFFFFFFF,
        (counter >> 32) & 0xFFFFFFFF,
        block_len,
        flags,
    ]
    m = list(block_words)
    for round_idx in range(7):
        _g(state, 0, 4, 8, 12, m[0], m[1])
        _g(state, 1, 5, 9, 13, m[2], m[3])
        _g(state, 2, 6, 10, 14, m[4], m[5])
        _g(state, 3, 7, 11, 15, m[6], m[7])
        _g(state, 0, 5, 10, 15, m[8], m[9])
        _g(state, 1, 6, 11, 12, m[10], m[11])
        _g(state, 2, 7, 8, 13, m[12], m[13])
        _g(state, 3, 4, 9, 14, m[14], m[15])
        if round_idx < 6:
            m = [m[i] for i in _MSG_PERMUTATION]
    return tuple((state[i] ^ state[i + 8]) & 0xFFFFFFFF for i in range(8))


def _words_from_block(block: bytes) -> tuple[int, ...]:
    padded = block + b"\x00" * (64 - len(block))
    return struct.unpack("<16I", padded)


def _chunk_output(chunk_bytes: bytes, chunk_counter: int) -> tuple[tuple[int, ...], tuple[int, ...], int, int]:
    cv = _BLAKE3_IV
    num_blocks = max(1, (len(chunk_bytes) + 63) // 64)
    for b_idx in range(num_blocks):
        start = b_idx * 64
        block = chunk_bytes[start : start + 64]
        flags = 0
        if b_idx == 0:
            flags |= _CHUNK_START
        if b_idx == num_blocks - 1:
            flags |= _CHUNK_END
        words = _words_from_block(block)
        if b_idx == num_blocks - 1:
            return (cv, words, chunk_counter, len(block) | (flags << 16))
        cv = _blake3_compress(cv, words, chunk_counter, len(block), flags)
    raise AssertionError("unreachable")


def blake3_hex(data: bytes) -> str:
    """Compute canonical 64-hex-char BLAKE3 digest in pure Python."""
    chunks = [data[i : i + 1024] for i in range(0, len(data), 1024)] or [b""]
    cv_stack: list[tuple[int, ...]] = []

    for chunk_idx, chunk in enumerate(chunks):
        in_cv, words, counter, len_and_flags = _chunk_output(chunk, chunk_idx)
        block_len = len_and_flags & 0xFFFF
        flags = len_and_flags >> 16

        if len(chunks) == 1:
            root_cv = _blake3_compress(in_cv, words, counter, block_len, flags | _ROOT)
            return struct.pack("<8I", *root_cv).hex()

        new_cv = _blake3_compress(in_cv, words, counter, block_len, flags)
        total_chunks = chunk_idx + 1
        if total_chunks < len(chunks):
            while (total_chunks & 1) == 0:
                left_cv = cv_stack.pop()
                parent_words = left_cv + new_cv
                new_cv = _blake3_compress(_BLAKE3_IV, parent_words, 0, 64, _PARENT)
                total_chunks >>= 1
            cv_stack.append(new_cv)
        else:
            cv_stack.append(new_cv)

    while len(cv_stack) > 1:
        right_cv = cv_stack.pop()
        left_cv = cv_stack.pop()
        parent_words = left_cv + right_cv
        is_root = len(cv_stack) == 0
        flags = _PARENT | (_ROOT if is_root else 0)
        out_cv = _blake3_compress(_BLAKE3_IV, parent_words, 0, 64, flags)
        if is_root:
            return struct.pack("<8I", *out_cv).hex()
        cv_stack.append(out_cv)

    raise AssertionError("unreachable")


# =============================================================================
# Deterministic Subset TrueType (`sfnt` 0x00010000) Font Synthesizer
# =============================================================================


def _char_advance_per_1000(ch: str, bold: bool) -> int:
    """Arial / Liberation Sans metric-compatible advance width in 1000-upem units."""
    cp = ord(ch)
    if ch == " ":
        return 278
    if ch in ".,:;!|":
        return 278 if not bold else 333
    if ch in "()[]{}":
        return 333 if not bold else 389
    if ch in "Il1":
        return 278 if not bold else 333
    if ch == "-" or ch == "/":
        return 333 if not bold else 389
    if cp == 0x2212 or ch in "+=<>±":
        return 584
    if ch == "%":
        return 889
    if ch in "MWm":
        return 833 if ch != "m" else (833 if not bold else 889)
    if ch == "w":
        return 722
    if "0" <= ch <= "9":
        return 556
    if "A" <= ch <= "Z" or cp == 0x0394:
        return 667 if not bold else 722
    if "a" <= ch <= "z" or cp == 0x03BC:
        return 556 if not bold else 611
    return 556


def _build_simple_rect_glyph(x0: int, y0: int, x1: int, y1: int) -> bytes:
    """Encode a valid 1-contour 4-point TrueType glyph outline rectangle."""
    buf = bytearray()
    buf.extend(struct.pack(">5h", 1, x0, y0, x1, y1))  # numberOfContours=1 + bbox
    buf.extend(struct.pack(">H", 3))  # endPtsOfContours[0] = 3 (4 on-curve points)
    buf.extend(struct.pack(">H", 0))  # instructionLength = 0
    buf.extend(bytes([0x01, 0x01, 0x01, 0x01]))  # 4 on-curve points, 16-bit deltas
    # Clockwise contour: (x0, y0) -> (x0, y1) -> (x1, y1) -> (x1, y0)
    dx = (x0, 0, x1 - x0, 0)
    dy = (y0, y1 - y0, 0, y0 - y1)
    buf.extend(struct.pack(">4h", *dx))
    buf.extend(struct.pack(">4h", *dy))
    if len(buf) % 2 != 0:
        buf.append(0)
    return bytes(buf)


def _glyph_contour_for_char(ch: str, adv: int, bold: bool) -> bytes:
    """Produce a clean, non-empty TrueType contour proportioned to `ch`."""
    if ch == " ":
        return b""
    pad = 45 if bold else 60
    x0 = min(pad, max(20, adv // 5))
    x1 = max(x0 + 80, adv - x0)
    cp = ord(ch)
    if cp == 0x2212:  # U+2212 true minus sign
        return _build_simple_rect_glyph(55, 250, adv - 55, 330 if bold else 315)
    if ch == "-":
        return _build_simple_rect_glyph(45, 240, adv - 45, 315 if bold else 300)
    if ch == ".":
        return _build_simple_rect_glyph(80, 0, max(160, adv - 80), 120)
    if "a" <= ch <= "z" or cp == 0x03BC:
        y0 = -160 if ch in "gjpqy" or cp == 0x03BC else 0
        return _build_simple_rect_glyph(x0, y0, x1, 535 if bold else 520)
    return _build_simple_rect_glyph(x0, 0, x1, 718 if bold else 705)


def _pad4(raw: bytes) -> bytes:
    rem = len(raw) % 4
    return raw if rem == 0 else raw + b"\x00" * (4 - rem)


def _ttf_checksum(padded: bytes) -> int:
    total = 0
    for (word,) in struct.iter_unpack(">I", padded):
        total = (total + word) & 0xFFFFFFFF
    return total


@dataclass(frozen=True)
class SubsetTrueTypeFont:
    base_font: str
    postscript_name: str
    bold: bool
    ttf_bytes: bytes
    char_to_gid: dict[str, int]
    gid_widths: list[int]
    to_unicode_cmap: bytes

    def encode_hex_tj(self, text: str) -> str:
        """Encode `text` as a 2-byte big-endian CID/GID hex string `<00010002...>`."""
        hex_parts = []
        for ch in text:
            gid = self.char_to_gid[ch]
            hex_parts.append(f"{gid:04X}")
        return "<" + "".join(hex_parts) + ">"


def build_subset_truetype_font(
    subset_tag: str,
    family: str,
    postscript_name: str,
    bold: bool,
    charset: str,
) -> SubsetTrueTypeFont:
    """Synthesize a deterministic OpenType/TrueType binary + `/ToUnicode` CMap."""
    unique_chars = sorted(set(charset), key=ord)
    char_to_gid: dict[str, int] = {}
    gid_widths: list[int] = [500]  # GID 0 = .notdef

    glyf_blobs: list[bytes] = [_build_simple_rect_glyph(50, 0, 450, 700)]
    for idx, ch in enumerate(unique_chars, start=1):
        char_to_gid[ch] = idx
        adv = _char_advance_per_1000(ch, bold)
        gid_widths.append(adv)
        glyf_blobs.append(_glyph_contour_for_char(ch, adv, bold))

    num_glyphs = len(glyf_blobs)

    # `glyf` + long `loca` (indexToLocFormat = 1 -> uint32 offsets, 4-byte aligned)
    glyf = bytearray()
    loca_offsets: list[int] = []
    for blob in glyf_blobs:
        loca_offsets.append(len(glyf))
        glyf.extend(_pad4(blob))
    loca_offsets.append(len(glyf))
    loca = struct.pack(f">{len(loca_offsets)}I", *loca_offsets)

    # `hmtx`
    hmtx = bytearray()
    for gid, adv in enumerate(gid_widths):
        lsb = 0 if len(glyf_blobs[gid]) == 0 else (45 if bold else 55)
        hmtx.extend(struct.pack(">Hh", adv, lsb))

    # `head` (54 bytes; checkSumAdjustment patched after assembling sfnt)
    mac_style = 0x0001 if bold else 0x0000
    head = struct.pack(
        ">IIIIHHqqhhhhHHhhh",
        0x00010000,  # version 1.0
        0x00010000,  # fontRevision
        0,           # checkSumAdjustment placeholder
        0x5F0F3CF5,  # magicNumber
        0x000B,      # flags
        1000,        # unitsPerEm = 1000
        0,           # created
        0,           # modified
        0,           # xMin
        -200,        # yMin
        900,         # xMax
        800,         # yMax
        mac_style,   # macStyle
        8,           # lowestRecPPEM
        2,           # fontDirectionHint
        1,           # indexToLocFormat = 1 (long uint32 loca)
        0,           # glyphDataFormat
    )

    # `hhea` (36 bytes)
    hhea = struct.pack(
        ">IhhhHhhhhhhhhhhhH",
        0x00010000,
        800,              # ascender
        -200,             # descender
        0,                # lineGap
        max(gid_widths),  # advanceWidthMax
        0,                # minLeftSideBearing
        0,                # minRightSideBearing
        850,              # xMaxExtent
        1,                # caretSlopeRise
        0,                # caretSlopeRun
        0,                # caretOffset
        0, 0, 0, 0,       # reserved
        0,                # metricDataFormat
        num_glyphs,       # numberOfHMetrics
    )

    # `maxp` v1.0 (32 bytes)
    maxp = struct.pack(
        ">I14H",
        0x00010000,
        num_glyphs,
        4,  # maxPoints
        1,  # maxContours
        0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0,
    )

    # `OS/2` v0 (78 bytes)
    os2 = bytearray(78)
    struct.pack_into(">H", os2, 0, 0)  # version 0
    struct.pack_into(">h", os2, 2, 556)  # xAvgCharWidth
    struct.pack_into(">H", os2, 4, 700 if bold else 400)  # usWeightClass
    struct.pack_into(">H", os2, 6, 5)  # usWidthClass (Medium)
    struct.pack_into(">H", os2, 62, 0x0020 if bold else 0x0040)  # fsSelection (BOLD / REGULAR)
    struct.pack_into(">H", os2, 64, ord(unique_chars[0]) if unique_chars else 32)
    struct.pack_into(">H", os2, 66, min(0xFFFF, ord(unique_chars[-1])) if unique_chars else 126)
    struct.pack_into(">hhhHH", os2, 68, 800, -200, 0, 800, 200)

    # `post` v3.0 (32 bytes)
    post = bytearray(32)
    struct.pack_into(">I", post, 0, 0x00030000)

    # `cmap` format 4 (Windows Unicode BMP, platformID=3, encodingID=1): 1 segment per char + 0xFFFF
    seg_count = len(unique_chars) + 1
    seg_count_x2 = seg_count * 2
    max_pow2 = 1 << (seg_count.bit_length() - 1)
    search_range = 2 * max_pow2
    entry_selector = max_pow2.bit_length() - 1
    range_shift = seg_count_x2 - search_range

    end_counts = [ord(c) for c in unique_chars] + [0xFFFF]
    start_counts = [ord(c) for c in unique_chars] + [0xFFFF]
    id_deltas = [(char_to_gid[c] - ord(c)) & 0xFFFF for c in unique_chars] + [1]
    id_range_offsets = [0] * seg_count

    subtable = bytearray()
    f4_length = 16 + 8 * seg_count
    subtable.extend(
        struct.pack(
            ">HHHHHHH",
            4,
            f4_length,
            0,
            seg_count_x2,
            search_range,
            entry_selector,
            range_shift,
        )
    )
    subtable.extend(struct.pack(f">{seg_count}H", *end_counts))
    subtable.extend(struct.pack(">H", 0))  # reservedPad
    subtable.extend(struct.pack(f">{seg_count}H", *start_counts))
    subtable.extend(struct.pack(f">{seg_count}H", *id_deltas))
    subtable.extend(struct.pack(f">{seg_count}H", *id_range_offsets))

    cmap = struct.pack(">HH", 0, 1) + struct.pack(">HHI", 3, 1, 12) + bytes(subtable)

    # `name` table (platform 3, encoding 1, lang 0x0409)
    subfamily = "Bold" if bold else "Regular"
    full_name = f"{family} {subfamily}" if bold else family
    records_spec = [
        (1, family),
        (2, subfamily),
        (4, full_name),
        (6, postscript_name),
    ]
    str_pool = bytearray()
    name_records = bytearray()
    for name_id, val in records_spec:
        encoded = val.encode("utf-16-be")
        name_records.extend(struct.pack(">6H", 3, 1, 0x0409, name_id, len(encoded), len(str_pool)))
        str_pool.extend(encoded)
    name_tbl = (
        struct.pack(">HHH", 0, len(records_spec), 6 + len(name_records))
        + bytes(name_records)
        + bytes(str_pool)
    )

    raw_tables: dict[bytes, bytes] = {
        b"OS/2": bytes(os2),
        b"cmap": cmap,
        b"glyf": bytes(glyf),
        b"head": head,
        b"hhea": hhea,
        b"hmtx": bytes(hmtx),
        b"loca": loca,
        b"maxp": maxp,
        b"name": name_tbl,
        b"post": bytes(post),
    }
    sorted_tags = sorted(raw_tables.keys())
    num_tables = len(sorted_tags)
    t_pow2 = 1 << (num_tables.bit_length() - 1)
    sfnt_search = t_pow2 * 16
    sfnt_sel = t_pow2.bit_length() - 1
    sfnt_shift = num_tables * 16 - sfnt_search

    sfnt = bytearray(struct.pack(">IHHHH", 0x00010000, num_tables, sfnt_search, sfnt_sel, sfnt_shift))
    table_offset = 12 + num_tables * 16
    head_offset_in_sfnt = 0
    padded_list: list[bytes] = []

    for tag in sorted_tags:
        raw = raw_tables[tag]
        padded = _pad4(raw)
        csum = _ttf_checksum(padded)
        if tag == b"head":
            head_offset_in_sfnt = table_offset
        sfnt.extend(struct.pack(">4sIII", tag, csum, table_offset, len(raw)))
        table_offset += len(padded)
        padded_list.append(padded)

    for padded in padded_list:
        sfnt.extend(padded)

    # Patch exact OpenType `head.checkSumAdjustment` = 0xB1B0AFBA - sum(sfnt)
    total_csum = _ttf_checksum(_pad4(bytes(sfnt)))
    adjustment = (0xB1B0AFBA - total_csum) & 0xFFFFFFFF
    struct.pack_into(">I", sfnt, head_offset_in_sfnt + 8, adjustment)

    # Build `/ToUnicode` CMap stream mapping 2-byte GID -> UTF-16BE Unicode scalar
    bfchar_lines = [f"<{char_to_gid[c]:04X}> <{ord(c):04X}>" for c in unique_chars]
    cmap_text = (
        "/CIDInit /ProcSet findresource begin\n"
        "12 dict begin\n"
        "begincmap\n"
        "/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n"
        "/CMapName /Adobe-Identity-UCS def\n"
        "/CMapType 2 def\n"
        "1 begincodespacerange\n"
        "<0000> <FFFF>\n"
        "endcodespacerange\n"
        f"{len(bfchar_lines)} beginbfchar\n"
        + "\n".join(bfchar_lines)
        + "\nendbfchar\n"
        "endcmap\n"
        "CMapName currentdict /CMap defineresource pop\n"
        "end\n"
        "end\n"
    ).encode("ascii")

    return SubsetTrueTypeFont(
        base_font=f"{subset_tag}+{postscript_name}",
        postscript_name=postscript_name,
        bold=bold,
        ttf_bytes=bytes(sfnt),
        char_to_gid=char_to_gid,
        gid_widths=gid_widths,
        to_unicode_cmap=cmap_text,
    )


# =============================================================================
# Minimal Deterministic PDF 1.5 / 1.7 Binary Assembler
# =============================================================================


class DeterministicPdfWriter:
    """Deterministic binary PDF writer with exact `xref` offsets and `FlateDecode` compression."""

    def __init__(self, version: str = "1.7") -> None:
        self.version = version
        self._objects: list[bytes | None] = []

    def reserve_id(self) -> int:
        self._objects.append(None)
        return len(self._objects)

    def set_object(self, obj_id: int, body: bytes) -> int:
        self._objects[obj_id - 1] = body
        return obj_id

    def add_object(self, body: bytes) -> int:
        self._objects.append(body)
        return len(self._objects)

    def add_stream(self, raw_data: bytes, extra_dict: str = "", compress: bool = True) -> int:
        if compress:
            payload = zlib.compress(raw_data, level=9)
            filter_entry = " /Filter /FlateDecode"
        else:
            payload = raw_data
            filter_entry = ""
        prefix = f" {extra_dict.strip()}" if extra_dict.strip() else ""
        header = f"<<{prefix}{filter_entry} /Length {len(payload)} >>\nstream\n".encode("ascii")
        footer = b"\nendstream"
        return self.add_object(header + payload + footer)

    def add_type0_truetype_font(self, font: SubsetTrueTypeFont) -> int:
        """Add an embedded `/Type0` (`Identity-H` + `CIDFontType2` + `/FontFile2` + `/ToUnicode`)."""
        ff2_id = self.add_stream(
            font.ttf_bytes,
            extra_dict=f"/Length1 {len(font.ttf_bytes)}",
            compress=True,
        )
        flags = 32  # Nonsymbolic
        stem_v = 130 if font.bold else 80
        fd_id = self.add_object(
            (
                f"<< /Type /FontDescriptor /FontName /{font.base_font} /Flags {flags} "
                f"/FontBBox [0 -200 900 800] /ItalicAngle 0 /Ascent 800 /Descent -200 "
                f"/CapHeight 710 /StemV {stem_v} /FontFile2 {ff2_id} 0 R >>"
            ).encode("ascii")
        )
        widths_str = " ".join(str(w) for w in font.gid_widths)
        cid_id = self.add_object(
            (
                f"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{font.base_font} "
                f"/CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> "
                f"/FontDescriptor {fd_id} 0 R /DW 556 /W [ 0 [ {widths_str} ] ] "
                f"/CIDToGIDMap /Identity >>"
            ).encode("ascii")
        )
        tounicode_id = self.add_stream(font.to_unicode_cmap, compress=True)
        return self.add_object(
            (
                f"<< /Type /Font /Subtype /Type0 /BaseFont /{font.base_font} "
                f"/Encoding /Identity-H /DescendantFonts [ {cid_id} 0 R ] "
                f"/ToUnicode {tounicode_id} 0 R >>"
            ).encode("ascii")
        )

    def finish(self, root_id: int, info_id: int | None = None) -> bytes:
        buf = bytearray(f"%PDF-{self.version}\n%\xe2\xe3\xcf\xd3\n".encode("latin1"))
        offsets = [0]
        for idx, body in enumerate(self._objects, start=1):
            if body is None:
                raise ValueError(f"Unpopulated reserved PDF object {idx}")
            offsets.append(len(buf))
            buf.extend(f"{idx} 0 obj\n".encode("ascii"))
            buf.extend(body)
            buf.extend(b"\nendobj\n")

        xref_offset = len(buf)
        count = len(self._objects) + 1
        buf.extend(f"xref\n0 {count}\n".encode("ascii"))
        buf.extend(b"0000000000 65535 f \n")
        for off in offsets[1:]:
            buf.extend(f"{off:010d} 00000 n \n".encode("ascii"))

        digest = blake3_hex(bytes(buf))
        id_hex = digest[:32].upper()
        info_part = f" /Info {info_id} 0 R" if info_id is not None else ""
        buf.extend(
            (
                f"trailer\n<< /Size {count} /Root {root_id} 0 R{info_part} "
                f"/ID [<{id_hex}> <{id_hex}>] >>\n"
                f"startxref\n{xref_offset}\n%%EOF\n"
            ).encode("ascii")
        )
        return bytes(buf)


# =============================================================================
# Deterministic Grayscale Raster Synthesizers
# =============================================================================


def build_low_dpi_micrograph_gray8() -> tuple[int, int, bytes, str]:
    """Deterministic `60 x 40 px` 8-bit grayscale fluorescence/gel crop (`2,400` bytes).

    Formula: `px(x, y) = clamp_u8(218 - 145 * exp(-((x - 28)^2 / 98.0 + (y - 19)^2 / 36.0))
                                      - 110 * exp(-((x - 44)^2 / 50.0 + (y - 22)^2 / 28.0))
                                      + ((x * 7 + y * 13) % 9) - 4)`
    """
    width, height = 60, 40
    pixels = bytearray(width * height)
    idx = 0
    for y in range(height):
        for x in range(width):
            spot_a = 145.0 * math.exp(-(((x - 28.0) ** 2) / 98.0 + ((y - 19.0) ** 2) / 36.0))
            spot_b = 110.0 * math.exp(-(((x - 44.0) ** 2) / 50.0 + ((y - 22.0) ** 2) / 28.0))
            grain = ((x * 7 + y * 13) % 9) - 4
            val = int(round(218.0 - spot_a - spot_b + grain))
            pixels[idx] = max(0, min(255, val))
            idx += 1
    raw = bytes(pixels)
    return width, height, raw, blake3_hex(raw)


def build_360ppi_western_blot_gray8() -> tuple[int, int, bytes, str]:
    """Deterministic `355 x 236 px` 8-bit grayscale Western blot (`83,780` bytes).

    Simulates 4 lanes (WT1, WT2, KO1, KO2) across two rows (pSTAT3 target band + GAPDH loading
    control) on a clean light-gray membrane background.
    """
    width, height = 355, 236
    lane_centers = (58.0, 138.0, 218.0, 298.0)
    top_strengths = (165.0, 158.0, 38.0, 34.0)     # pSTAT3 (reduced in KO lanes)
    bot_strengths = (152.0, 155.0, 150.0, 154.0)   # GAPDH loading control

    pixels = bytearray(width * height)
    idx = 0
    for y in range(height):
        row_top = math.exp(-(((y - 72.0) ** 2) / 128.0))
        row_bot = math.exp(-(((y - 168.0) ** 2) / 115.0))
        for x in range(width):
            darkening = 0.0
            for lx, s_top, s_bot in zip(lane_centers, top_strengths, bot_strengths):
                horiz = math.exp(-(((x - lx) ** 2) / 520.0))
                darkening += horiz * (s_top * row_top + s_bot * row_bot)
            tex = ((x * 5 + y * 11) % 7) - 3
            val = int(round(236.0 - darkening + tex))
            pixels[idx] = max(12, min(250, val))
            idx += 1
    raw = bytes(pixels)
    return width, height, raw, blake3_hex(raw)


# =============================================================================
# Fixture 1: `tests/golden/noncompliant_nature_2panel.pdf`
# =============================================================================


_FULL_SCIENTIFIC_CHARSET: str = (
    "".join(chr(c) for c in range(32, 127)) + "\u2212\u03bc\u0394\u00b1\u00b0"
)


def build_noncompliant_nature_2panel_pdf() -> tuple[bytes, dict[str, object]]:
    """Build `tests/golden/noncompliant_nature_2panel.pdf` (`110.0 mm x 85.0 mm`)."""
    pdf = DeterministicPdfWriter(version="1.7")
    pages_id = pdf.reserve_id()

    f_arial = build_subset_truetype_font(
        "ABCDEF", "Arial", "ArialMT", False, _FULL_SCIENTIFIC_CHARSET
    )
    f_arial_id = pdf.add_type0_truetype_font(f_arial)

    # Unembedded legacy Adobe Symbol Type1 font (no /FontDescriptor, no /ToUnicode)
    # Byte 0x6D ('m') encodes Greek mu 'μ' in `'10 mM'` -> `'10 μM'`.
    f_symbol_id = pdf.add_object(
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Symbol >>"
    )

    # Procedural /Subtype /Type3 font (simulating `pdf.fonttype = 3` export)
    cp_p_id = pdf.add_stream(
        b"550 0 40 -150 500 520 d1 40 -150 90 670 re f 130 220 340 300 re f",
        compress=False,
    )
    cp_v_id = pdf.add_stream(
        b"520 0 40 0 480 520 d1 40 520 m 260 0 l 480 520 l 390 520 l 260 140 l 130 520 l h f",
        compress=False,
    )
    f_type3_id = pdf.add_object(
        (
            f"<< /Type /Font /Subtype /Type3 /Name /T3Matplotlib "
            f"/FontBBox [0 -150 550 550] /FontMatrix [0.001 0 0 0.001 0 0] "
            f"/CharProcs << /p {cp_p_id} 0 R /v {cp_v_id} 0 R >> "
            f"/Encoding << /Type /Encoding /Differences [ 112 /p 118 /v ] >> "
            f"/FirstChar 112 /LastChar 118 /Widths [550 500 500 500 500 500 520] >>"
        ).encode("ascii")
    )

    # 60x40 grayscale /Image XObject placed at 25.0 x 16.7 mm (~60.8 ppi < 300 ppi)
    img_w, img_h, img_bytes, img_blake3 = build_low_dpi_micrograph_gray8()
    img_id = pdf.add_stream(
        img_bytes,
        extra_dict=(
            f"/Type /XObject /Subtype /Image /Width {img_w} /Height {img_h} "
            f"/ColorSpace /DeviceGray /BitsPerComponent 8"
        ),
        compress=True,
    )

    w_pt = mm_to_pt(110.0)
    h_pt = mm_to_pt(85.0)
    ras_w_pt = mm_to_pt(25.0)
    ras_h_pt = mm_to_pt(16.7)
    ras_x_pt = mm_to_pt(68.0)
    ras_y_pt = mm_to_pt(34.0)

    # Panel 1 (left: x = 12..52 mm, y_pdf = 22..66 mm) & Panel 2 (right: x = 65..102 mm)
    p1_x = mm_to_pt(12.0)
    p1_y = mm_to_pt(22.0)
    p1_w = mm_to_pt(40.0)
    p1_h = mm_to_pt(44.0)

    p2_x = mm_to_pt(65.0)
    p2_y = mm_to_pt(22.0)
    p2_w = mm_to_pt(35.0)
    p2_h = mm_to_pt(44.0)

    ops = [
        # Panel labels with wrong uppercase parenthesized style `(A)` and broken sequence `(C)`
        f"0 0 0 rg BT /F1 8 Tf {mm_to_pt(5.0):.4f} {mm_to_pt(76.0):.4f} Td {f_arial.encode_hex_tj('(A)')} Tj ET",
        f"0 0 0 rg BT /F1 8 Tf {mm_to_pt(59.0):.4f} {mm_to_pt(76.0):.4f} Td {f_arial.encode_hex_tj('(C)')} Tj ET",
        # Panel 1 axis frame (0.50 pt)
        f"0.15 0.15 0.15 RG 0.50 w {p1_x:.4f} {p1_y:.4f} {p1_w:.4f} {p1_h:.4f} re S",
        # Thin 0.12 pt hairline grid stroke (< 0.25 pt Nature minimum)
        f"0.65 0.65 0.65 RG 0.12 w {p1_x:.4f} {mm_to_pt(44.0):.4f} m {p1_x + p1_w:.4f} {mm_to_pt(44.0):.4f} l S",
        # Machado 2009 CVD-unsafe red (1.0, 0.0, 0.0) + green (0.0, 0.65, 0.0) series curves
        (
            f"1.0 0.0 0.0 RG 0.75 w "
            f"{mm_to_pt(14.0):.4f} {mm_to_pt(30.0):.4f} m "
            f"{mm_to_pt(26.0):.4f} {mm_to_pt(42.0):.4f} l "
            f"{mm_to_pt(38.0):.4f} {mm_to_pt(50.0):.4f} l "
            f"{mm_to_pt(50.0):.4f} {mm_to_pt(58.0):.4f} l S"
        ),
        (
            f"0.0 0.65 0.0 RG 0.75 w "
            f"{mm_to_pt(14.0):.4f} {mm_to_pt(56.0):.4f} m "
            f"{mm_to_pt(26.0):.4f} {mm_to_pt(47.0):.4f} l "
            f"{mm_to_pt(38.0):.4f} {mm_to_pt(36.0):.4f} l "
            f"{mm_to_pt(50.0):.4f} {mm_to_pt(28.0):.4f} l S"
        ),
        # CTM-scaled tick labels (0.4x * 8.0 pt = 3.20 pt effective!) with ASCII hyphen `-2.5`
        f"q 0.4 0 0 0.4 {mm_to_pt(12.0):.4f} {mm_to_pt(18.0):.4f} cm",
        f"  0 0 0 rg BT /F1 8 Tf 0 0 Td {f_arial.encode_hex_tj('-2.5')} Tj ET",
        f"  0 0 0 rg BT /F1 8 Tf 95 0 Td {f_arial.encode_hex_tj('0.0')} Tj ET",
        f"  0 0 0 rg BT /F1 8 Tf 185 0 Td {f_arial.encode_hex_tj('2.5')} Tj ET",
        "Q",
        # Gene hyphen `IL-6` (must NOT trigger AsciiMinusSign) at 6.0 pt
        f"0 0 0 rg BT /F1 6 Tf {mm_to_pt(18.0):.4f} {mm_to_pt(11.0):.4f} Td {f_arial.encode_hex_tj('IL-6 response')} Tj ET",
        # Unembedded /Type1 /Symbol run encoding `'10 mM'` (`0x6D` = `μ`)
        f"0 0 0 rg BT /F2 6 Tf {mm_to_pt(18.0):.4f} {mm_to_pt(69.0):.4f} Td (10 mM) Tj ET",
        # Type 3 procedural font run (`pv`)
        f"0 0 0 rg BT /F3 6 Tf {mm_to_pt(40.0):.4f} {mm_to_pt(69.0):.4f} Td (pv) Tj ET",
        # Panel 2 frame + low-DPI grayscale /Image XObject (60x40 px at 25.0 x 16.7 mm -> ~61 ppi)
        f"0.15 0.15 0.15 RG 0.50 w {p2_x:.4f} {p2_y:.4f} {p2_w:.4f} {p2_h:.4f} re S",
        f"q {ras_w_pt:.4f} 0 0 {ras_h_pt:.4f} {ras_x_pt:.4f} {ras_y_pt:.4f} cm /Im0 Do Q",
        f"0 0 0 rg BT /F1 6 Tf {mm_to_pt(68.0):.4f} {mm_to_pt(26.0):.4f} Td {f_arial.encode_hex_tj('IL-6 blot')} Tj ET",
    ]
    content_id = pdf.add_stream(("\n".join(ops) + "\n").encode("ascii"), compress=True)

    res_id = pdf.add_object(
        (
            f"<< /Font << /F1 {f_arial_id} 0 R /F2 {f_symbol_id} 0 R /F3 {f_type3_id} 0 R >> "
            f"/XObject << /Im0 {img_id} 0 R >> >>"
        ).encode("ascii")
    )
    box_str = f"[0 0 {w_pt:.4f} {h_pt:.4f}]"
    page_id = pdf.add_object(
        (
            f"<< /Type /Page /Parent {pages_id} 0 R /MediaBox {box_str} /CropBox {box_str} "
            f"/Contents {content_id} 0 R /Resources {res_id} 0 R >>"
        ).encode("ascii")
    )
    pdf.set_object(
        pages_id,
        f"<< /Type /Pages /Kids [ {page_id} 0 R ] /Count 1 >>".encode("ascii"),
    )
    info_id = pdf.add_object(
        b"<< /Title (FigMend Golden Noncompliant Nature 2-Panel) /Producer (FigMend Golden Generator) >>"
    )
    root_id = pdf.add_object(f"<< /Type /Catalog /Pages {pages_id} 0 R >>".encode("ascii"))
    out_bytes = pdf.finish(root_id, info_id)

    meta = {
        "file_blake3": blake3_hex(out_bytes),
        "byte_size": len(out_bytes),
        "raster_width_px": img_w,
        "raster_height_px": img_h,
        "raster_blake3": img_blake3,
        "raster_ppi_min": round(min(img_w / (25.0 / 25.4), img_h / (16.7 / 25.4)), 2),
    }
    return out_bytes, meta


# =============================================================================
# Fixture 2: `tests/golden/compliant_nature_single.pdf`
# =============================================================================


def build_compliant_nature_single_pdf() -> tuple[bytes, dict[str, object]]:
    """Build `tests/golden/compliant_nature_single.pdf` (`89.0 mm x 68.0 mm`)."""
    pdf = DeterministicPdfWriter(version="1.7")
    pages_id = pdf.reserve_id()

    f_arial_reg = build_subset_truetype_font(
        "ABCDEF", "Arial", "ArialMT", False, _FULL_SCIENTIFIC_CHARSET
    )
    f_arial_bold = build_subset_truetype_font(
        "BCDEFG", "Arial", "Arial-BoldMT", True, "ab"
    )
    f_reg_id = pdf.add_type0_truetype_font(f_arial_reg)
    f_bold_id = pdf.add_type0_truetype_font(f_arial_bold)

    # 355 x 236 px grayscale Western blot placed at 25.0 x 16.6 mm (~360.7 ppi >= 300 ppi)
    img_w, img_h, img_bytes, img_blake3 = build_360ppi_western_blot_gray8()
    img_id = pdf.add_stream(
        img_bytes,
        extra_dict=(
            f"/Type /XObject /Subtype /Image /Width {img_w} /Height {img_h} "
            f"/ColorSpace /DeviceGray /BitsPerComponent 8"
        ),
        compress=True,
    )

    w_pt = mm_to_pt(89.0)
    h_pt = mm_to_pt(68.0)

    # Top-down panel geometry converted cleanly to bottom-up PDF points (`y_pdf = h_pt - y_top_mm`)
    # Panel `a`: axis box left=13.0..41.0 mm, top=14.0..48.0 mm -> outer panel [1.0, 6.0, 47.0, 58.0]
    p1_x = mm_to_pt(13.0)
    p1_y = mm_to_pt(68.0 - 48.0)  # 20.0 mm from bottom
    p1_w = mm_to_pt(28.0)
    p1_h = mm_to_pt(34.0)

    # Panel `b`: blot box left=58.0..83.0 mm, top=14.0..30.6 mm -> outer panel [46.0, 6.0, 89.0, 40.6]
    p2_x = mm_to_pt(58.0)
    p2_y = mm_to_pt(68.0 - 30.6)  # 37.4 mm from bottom
    p2_w = mm_to_pt(25.0)
    p2_h = mm_to_pt(16.6)

    # Okabe-Ito colorblind-safe series: Blue (#0072B2) & Vermilion (#D55E00)
    oi_blue = f"{0 / 255.0:.6f} {114 / 255.0:.6f} {178 / 255.0:.6f}"
    oi_verm = f"{213 / 255.0:.6f} {94 / 255.0:.6f} {0 / 255.0:.6f}"

    ops = [
        # Bold 8.0 pt lowercase panel labels 'a' and 'b' at identical corner offsets (+2.0 mm, +2.8 mm)
        f"0 0 0 rg BT /F2 8 Tf {mm_to_pt(3.0):.4f} {mm_to_pt(68.0 - 10.5):.4f} Td {f_arial_bold.encode_hex_tj('a')} Tj ET",
        f"0 0 0 rg BT /F2 8 Tf {mm_to_pt(48.0):.4f} {mm_to_pt(68.0 - 10.5):.4f} Td {f_arial_bold.encode_hex_tj('b')} Tj ET",
        # Panel a axes frame (0.50 pt)
        f"0.15 0.15 0.15 RG 0.50 w {p1_x:.4f} {p1_y:.4f} {p1_w:.4f} {p1_h:.4f} re S",
        # Okabe-Ito Blue (#0072B2) WT series (0.50 pt)
        (
            f"{oi_blue} RG 0.50 w "
            f"{mm_to_pt(15.0):.4f} {mm_to_pt(24.0):.4f} m "
            f"{mm_to_pt(23.0):.4f} {mm_to_pt(31.0):.4f} l "
            f"{mm_to_pt(31.0):.4f} {mm_to_pt(39.0):.4f} l "
            f"{mm_to_pt(39.0):.4f} {mm_to_pt(45.0):.4f} l S"
        ),
        # Okabe-Ito Vermilion (#D55E00) KO series (0.50 pt)
        (
            f"{oi_verm} RG 0.50 w "
            f"{mm_to_pt(15.0):.4f} {mm_to_pt(23.0):.4f} m "
            f"{mm_to_pt(23.0):.4f} {mm_to_pt(25.5):.4f} l "
            f"{mm_to_pt(31.0):.4f} {mm_to_pt(27.0):.4f} l "
            f"{mm_to_pt(39.0):.4f} {mm_to_pt(28.5):.4f} l S"
        ),
        # 6.5 pt tick labels with true Unicode minus U+2212 (`−2.5`)
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(12.5):.4f} {mm_to_pt(16.0):.4f} Td {f_arial_reg.encode_hex_tj('−2.5')} Tj ET",
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(25.0):.4f} {mm_to_pt(16.0):.4f} Td {f_arial_reg.encode_hex_tj('0.0')} Tj ET",
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(36.5):.4f} {mm_to_pt(16.0):.4f} Td {f_arial_reg.encode_hex_tj('2.5')} Tj ET",
        # 6.5 pt X-axis title & rotated Y-axis title (with Unicode micro `10 μM` and preserved `IL-6`)
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(15.0):.4f} {mm_to_pt(10.5):.4f} Td {f_arial_reg.encode_hex_tj('log2(IL-6) (10 μM)')} Tj ET",
        f"q 0 1 -1 0 {mm_to_pt(8.5):.4f} {mm_to_pt(26.0):.4f} cm 0.1 0.1 0.1 rg BT /F1 6.5 Tf 0 0 Td {f_arial_reg.encode_hex_tj('ΔF/F (%)')} Tj ET Q",
        # Panel b: 360 ppi grayscale Western blot XObject + 0.50 pt frame + 6.5 pt lane labels
        f"q {p2_w:.4f} 0 0 {p2_h:.4f} {p2_x:.4f} {p2_y:.4f} cm /Im0 Do Q",
        f"0.15 0.15 0.15 RG 0.50 w {p2_x:.4f} {p2_y:.4f} {p2_w:.4f} {p2_h:.4f} re S",
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(60.0):.4f} {mm_to_pt(33.0):.4f} Td {f_arial_reg.encode_hex_tj('WT')} Tj ET",
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(73.0):.4f} {mm_to_pt(33.0):.4f} Td {f_arial_reg.encode_hex_tj('KO')} Tj ET",
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(58.0):.4f} {mm_to_pt(27.0):.4f} Td {f_arial_reg.encode_hex_tj('pSTAT3 / GAPDH')} Tj ET",
    ]
    content_id = pdf.add_stream(("\n".join(ops) + "\n").encode("ascii"), compress=True)

    res_id = pdf.add_object(
        (
            f"<< /Font << /F1 {f_reg_id} 0 R /F2 {f_bold_id} 0 R >> "
            f"/XObject << /Im0 {img_id} 0 R >> >>"
        ).encode("ascii")
    )
    box_str = f"[0 0 {w_pt:.4f} {h_pt:.4f}]"
    page_id = pdf.add_object(
        (
            f"<< /Type /Page /Parent {pages_id} 0 R "
            f"/MediaBox {box_str} /CropBox {box_str} /TrimBox {box_str} /ArtBox {box_str} "
            f"/Contents {content_id} 0 R /Resources {res_id} 0 R >>"
        ).encode("ascii")
    )
    pdf.set_object(
        pages_id,
        f"<< /Type /Pages /Kids [ {page_id} 0 R ] /Count 1 >>".encode("ascii"),
    )
    info_id = pdf.add_object(
        b"<< /Title (FigMend Golden Compliant Nature Single-Column) /Producer (FigMend Golden Generator) >>"
    )
    root_id = pdf.add_object(f"<< /Type /Catalog /Pages {pages_id} 0 R >>".encode("ascii"))
    out_bytes = pdf.finish(root_id, info_id)

    meta = {
        "file_blake3": blake3_hex(out_bytes),
        "byte_size": len(out_bytes),
        "raster_width_px": img_w,
        "raster_height_px": img_h,
        "raster_blake3": img_blake3,
        "raster_ppi_min": round(min(img_w / (25.0 / 25.4), img_h / (16.6 / 25.4)), 2),
    }
    return out_bytes, meta


# =============================================================================
# Fixture 3: `tests/golden/multi_artboard_main_and_ed.ai`
# =============================================================================


def build_multi_artboard_main_and_ed_ai() -> tuple[bytes, dict[str, object]]:
    """Build `tests/golden/multi_artboard_main_and_ed.ai` (`%PDF-1.5` + Illustrator `PieceInfo`)."""
    pdf = DeterministicPdfWriter(version="1.5")
    pages_id = pdf.reserve_id()

    f_arial_reg = build_subset_truetype_font(
        "ABCDEF", "Arial", "ArialMT", False, _FULL_SCIENTIFIC_CHARSET
    )
    f_arial_bold = build_subset_truetype_font(
        "BCDEFG", "Arial", "Arial-BoldMT", True, "abcd"
    )
    f_reg_id = pdf.add_type0_truetype_font(f_arial_reg)
    f_bold_id = pdf.add_type0_truetype_font(f_arial_bold)

    res_id = pdf.add_object(
        f"<< /Font << /F1 {f_reg_id} 0 R /F2 {f_bold_id} 0 R >> >>".encode("ascii")
    )

    # Illustrator PieceInfo private data stream with `%AI9_PrivateDataBegin` marker & artboard names
    ai_private_payload = (
        b"%!PS-Adobe-3.0\n"
        b"%%Creator: Adobe Illustrator(R) 28.0\n"
        b"%AI5_FileFormat 14.0\n"
        b"%AI9_PrivateDataBegin\n"
        b"%AI13_ArtboardName: (Fig 1)\n"
        b"%AI13_ArtboardName: (Extended Data Fig 1)\n"
        b"%AI5_BeginLayer\n"
        b"%AI5_EndLayer--\n"
        b"%AI9_PrivateDataEnd\n"
    )
    ai_priv_stream_id = pdf.add_stream(ai_private_payload, compress=False)
    piece_info_id = pdf.add_object(
        (
            f"<< /Illustrator << /LastModified (D:20261122120000Z) "
            f"/Private << /CreatorVersion 28 /ContainerVersion 11 /RoundtripVersion 28 "
            f"/AIPrivateData1 {ai_priv_stream_id} 0 R >> >> >>"
        ).encode("ascii")
    )

    oi_blue = f"{0 / 255.0:.6f} {114 / 255.0:.6f} {178 / 255.0:.6f}"
    oi_verm = f"{213 / 255.0:.6f} {94 / 255.0:.6f} {0 / 255.0:.6f}"
    oi_green = f"{0 / 255.0:.6f} {158 / 255.0:.6f} {115 / 255.0:.6f}"

    # -------------------------------------------------------------------------
    # Page / Artboard 0: `"Fig 1"` (`89.0 x 70.0 mm` CropBox)
    # MediaBox extends 25 mm below CropBox (`lly = -25 mm`) to host pasteboard
    # scratch artwork (`0.10 pt` hairline stroke + `3.0 pt` `-2.5` scratch note)
    # while keeping `llx = 0` and `ury = h0_pt` aligned with CropBox!
    # -------------------------------------------------------------------------
    w0_pt = mm_to_pt(89.0)
    h0_pt = mm_to_pt(70.0)
    pasteboard_lly_pt = -mm_to_pt(25.0)

    p0_ops = [
        # Bold 8 pt panel labels 'a' and 'b' at consistent corner offsets
        f"0 0 0 rg BT /F2 8 Tf {mm_to_pt(3.0):.4f} {mm_to_pt(70.0 - 10.5):.4f} Td {f_arial_bold.encode_hex_tj('a')} Tj ET",
        f"0 0 0 rg BT /F2 8 Tf {mm_to_pt(47.0):.4f} {mm_to_pt(70.0 - 10.5):.4f} Td {f_arial_bold.encode_hex_tj('b')} Tj ET",
        # Panel a & b frames (0.50 pt)
        f"0.15 0.15 0.15 RG 0.50 w {mm_to_pt(13.0):.4f} {mm_to_pt(20.0):.4f} {mm_to_pt(28.0):.4f} {mm_to_pt(36.0):.4f} re S",
        f"0.15 0.15 0.15 RG 0.50 w {mm_to_pt(57.0):.4f} {mm_to_pt(20.0):.4f} {mm_to_pt(28.0):.4f} {mm_to_pt(36.0):.4f} re S",
        # Colorblind-safe Okabe-Ito curves
        f"{oi_blue} RG 0.50 w {mm_to_pt(15.0):.4f} {mm_to_pt(25.0):.4f} m {mm_to_pt(39.0):.4f} {mm_to_pt(50.0):.4f} l S",
        f"{oi_verm} RG 0.50 w {mm_to_pt(59.0):.4f} {mm_to_pt(28.0):.4f} m {mm_to_pt(83.0):.4f} {mm_to_pt(48.0):.4f} l S",
        # Compliant 6.5 pt axis labels
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(16.0):.4f} {mm_to_pt(12.0):.4f} Td {f_arial_reg.encode_hex_tj('Fig 1 Time (s)')} Tj ET",
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(60.0):.4f} {mm_to_pt(12.0):.4f} Td {f_arial_reg.encode_hex_tj('−2.5 to 2.5')} Tj ET",
        # PASTEBOARD SCRATCH ITEMS outside CropBox (`y_pdf < 0` -> `y_mm > 70.0 mm`):
        # Intentionally 0.10 pt hairline + 3.0 pt ASCII `-2.5` so if pasteboard filtering
        # were broken, `figmend check` would fail immediately!
        f"0.45 0.45 0.45 RG 0.10 w {mm_to_pt(10.0):.4f} {-mm_to_pt(12.0):.4f} m {mm_to_pt(45.0):.4f} {-mm_to_pt(12.0):.4f} l S",
        f"0.5 0.5 0.5 rg BT /F1 3.0 Tf {mm_to_pt(10.0):.4f} {-mm_to_pt(18.0):.4f} Td {f_arial_reg.encode_hex_tj('SCRATCH -2.5')} Tj ET",
    ]
    c0_id = pdf.add_stream(("\n".join(p0_ops) + "\n").encode("ascii"), compress=True)

    media0 = f"[0 {pasteboard_lly_pt:.4f} {w0_pt:.4f} {h0_pt:.4f}]"
    crop0 = f"[0 0 {w0_pt:.4f} {h0_pt:.4f}]"
    page0_id = pdf.add_object(
        (
            f"<< /Type /Page /Parent {pages_id} 0 R "
            f"/MediaBox {media0} /CropBox {crop0} /TrimBox {crop0} /ArtBox {crop0} "
            f"/Contents {c0_id} 0 R /Resources {res_id} 0 R /PieceInfo {piece_info_id} 0 R >>"
        ).encode("ascii")
    )

    # -------------------------------------------------------------------------
    # Page / Artboard 1: `"Extended Data Fig 1"` (`183.0 x 150.0 mm` double-column)
    # -------------------------------------------------------------------------
    w1_pt = mm_to_pt(183.0)
    h1_pt = mm_to_pt(150.0)

    p1_ops = [
        # Bold 8 pt panel labels 'a' and 'b' at consistent corner offsets
        f"0 0 0 rg BT /F2 8 Tf {mm_to_pt(6.0):.4f} {mm_to_pt(150.0 - 14.0):.4f} Td {f_arial_bold.encode_hex_tj('a')} Tj ET",
        f"0 0 0 rg BT /F2 8 Tf {mm_to_pt(96.0):.4f} {mm_to_pt(150.0 - 14.0):.4f} Td {f_arial_bold.encode_hex_tj('b')} Tj ET",
        # Wide double-column plot frames (0.50 pt)
        f"0.15 0.15 0.15 RG 0.50 w {mm_to_pt(18.0):.4f} {mm_to_pt(32.0):.4f} {mm_to_pt(68.0):.4f} {mm_to_pt(96.0):.4f} re S",
        f"0.15 0.15 0.15 RG 0.50 w {mm_to_pt(108.0):.4f} {mm_to_pt(32.0):.4f} {mm_to_pt(64.0):.4f} {mm_to_pt(96.0):.4f} re S",
        # Okabe-Ito Blue & Bluish-Green curves
        f"{oi_blue} RG 0.60 w {mm_to_pt(22.0):.4f} {mm_to_pt(42.0):.4f} m {mm_to_pt(82.0):.4f} {mm_to_pt(116.0):.4f} l S",
        f"{oi_green} RG 0.60 w {mm_to_pt(112.0):.4f} {mm_to_pt(48.0):.4f} m {mm_to_pt(168.0):.4f} {mm_to_pt(112.0):.4f} l S",
        # 6.5 pt labels (including "Extended Data Fig 1" variant cue)
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(22.0):.4f} {mm_to_pt(20.0):.4f} Td {f_arial_reg.encode_hex_tj('Extended Data Fig 1 Cohort A')} Tj ET",
        f"0.1 0.1 0.1 rg BT /F1 6.5 Tf {mm_to_pt(112.0):.4f} {mm_to_pt(20.0):.4f} Td {f_arial_reg.encode_hex_tj('Cohort B (−2.5 to 5.0)')} Tj ET",
    ]
    c1_id = pdf.add_stream(("\n".join(p1_ops) + "\n").encode("ascii"), compress=True)

    crop1 = f"[0 0 {w1_pt:.4f} {h1_pt:.4f}]"
    page1_id = pdf.add_object(
        (
            f"<< /Type /Page /Parent {pages_id} 0 R "
            f"/MediaBox {crop1} /CropBox {crop1} /TrimBox {crop1} /ArtBox {crop1} "
            f"/Contents {c1_id} 0 R /Resources {res_id} 0 R /PieceInfo {piece_info_id} 0 R >>"
        ).encode("ascii")
    )

    pdf.set_object(
        pages_id,
        f"<< /Type /Pages /Kids [ {page0_id} 0 R {page1_id} 0 R ] /Count 2 >>".encode("ascii"),
    )
    page_labels_id = pdf.add_object(
        b"<< /Nums [ 0 << /P (Fig 1) >> 1 << /P (Extended Data Fig 1) >> ] >>"
    )
    info_id = pdf.add_object(
        b"<< /Title (FigMend Golden Multi-Artboard Main and Extended Data) /Creator (Adobe Illustrator(R) 28.0) /Producer (FigMend Golden Generator) >>"
    )
    root_id = pdf.add_object(
        (
            f"<< /Type /Catalog /Pages {pages_id} 0 R "
            f"/PageLabels {page_labels_id} 0 R /PieceInfo {piece_info_id} 0 R >>"
        ).encode("ascii")
    )
    out_bytes = pdf.finish(root_id, info_id)

    meta = {
        "file_blake3": blake3_hex(out_bytes),
        "byte_size": len(out_bytes),
        "artboards": [
            {"index": 0, "name": "Fig 1", "width_mm": 89.0, "height_mm": 70.0},
            {"index": 1, "name": "Extended Data Fig 1", "width_mm": 183.0, "height_mm": 150.0},
        ],
    }
    return out_bytes, meta


def generate_all(output_dir: Path) -> dict[str, dict[str, object]]:
    """Build and atomically write all three binary golden fixtures into `output_dir`."""
    output_dir.mkdir(parents=True, exist_ok=True)

    noncomp_bytes, noncomp_meta = build_noncompliant_nature_2panel_pdf()
    comp_bytes, comp_meta = build_compliant_nature_single_pdf()
    multi_ai_bytes, multi_ai_meta = build_multi_artboard_main_and_ed_ai()

    (output_dir / "noncompliant_nature_2panel.pdf").write_bytes(noncomp_bytes)
    (output_dir / "compliant_nature_single.pdf").write_bytes(comp_bytes)
    (output_dir / "multi_artboard_main_and_ed.ai").write_bytes(multi_ai_bytes)

    return {
        "noncompliant_nature_2panel.pdf": noncomp_meta,
        "compliant_nature_single.pdf": comp_meta,
        "multi_artboard_main_and_ed.ai": multi_ai_meta,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Generate deterministic binary PDF/AI golden fixtures for FigMend."
    )
    default_out = Path(__file__).resolve().parent.parent / "tests" / "golden"
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=default_out,
        help="Destination directory (default: <repo>/tests/golden)",
    )
    parser.add_argument(
        "--verify-determinism",
        action="store_true",
        help="Generate twice in memory and assert byte-for-byte identity.",
    )
    args = parser.parse_args(argv)

    if args.verify_determinism:
        a1, _ = build_noncompliant_nature_2panel_pdf()
        a2, _ = build_noncompliant_nature_2panel_pdf()
        b1, _ = build_compliant_nature_single_pdf()
        b2, _ = build_compliant_nature_single_pdf()
        c1, _ = build_multi_artboard_main_and_ed_ai()
        c2, _ = build_multi_artboard_main_and_ed_ai()
        if a1 != a2 or b1 != b2 or c1 != c2:
            raise RuntimeError("Non-deterministic bytes detected across consecutive runs!")

    manifest = generate_all(args.output_dir)
    sys.stdout.write(json.dumps(manifest, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
