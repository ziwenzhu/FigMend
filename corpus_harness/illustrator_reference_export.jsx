/*
 * FigMend Corpus Reference Batch Exporter for Adobe Illustrator (Strict ECMAScript 3 / 1999)
 *
 * Reference export for the corpus harness:
 * - Iterates over `.ai` files in FIGMEND_CORPUS_DIR (from script argument, $.getenv("FIGMEND_CORPUS_DIR"),
 *   or interactive Folder.selectDialog fallback).
 * - Suppresses all modal Illustrator dialogs (UserInteractionLevel.DONTDISPLAYALERTS) in try/finally.
 * - Incrementally skips `.ai` files whose recorded byte_size + mtime_ms + sampled content digest
 *   (or external blake3_hex) in `reference_manifest.json` has not changed when reference outputs exist.
 * - Exports for each `.ai` figure (without mutating or re-saving the master `.ai` file):
 *     1. Authoritative UTF-8 JSON DOM dump (`dump.json`, File.encoding = "UTF-8") matching
 *        `figmend-ai`'s `AttachOrDumpResponse` (`DocumentDump`) schema.
 *     2. Per-artboard 150 ppi and 300 ppi opaque PNG24 renders (`artboard_<idx>_150ppi.png`,
 *        `artboard_<idx>_300ppi.png`).
 *     3. Reference PDF (`reference.pdf`).
 *
 * STRICT ES3 INVARIANTS:
 * - Uses only `var`, `function`, classic `for`/`while` loops, and `Object.prototype.hasOwnProperty`.
 * - Zero post-ES3 syntax or APIs: no block-scoped bindings, no arrow functions, no template literals,
 *   no Array.prototype extras, no trailing commas, and no built-in global JSON assumptions.
 */

(function (scriptArgs) {
    var NOTE_MARKER = "__FIGMEND_V1__:";
    var MANIFEST_FILENAME = "reference_manifest.json";
    var DEFAULT_REF_SUBDIR = "_figmend_reference";

    /* ======================================================================
     * 1. Pure ES3 Utility Helpers
     * ====================================================================== */

    function hasOwn(obj, key) {
        return Object.prototype.hasOwnProperty.call(obj, key);
    }

    function isArray(val) {
        return Object.prototype.toString.call(val) === "[object Array]";
    }

    function strTrim(s) {
        return String(s).replace(/^\s+|\s+$/g, "");
    }

    function endsWithIgnoreCase(str, suffix) {
        var s = String(str).toLowerCase();
        var suf = String(suffix).toLowerCase();
        if (s.length < suf.length) {
            return false;
        }
        return s.substring(s.length - suf.length) === suf;
    }

    function startsWithStr(str, prefix) {
        var s = String(str);
        var p = String(prefix);
        if (s.length < p.length) {
            return false;
        }
        return s.substring(0, p.length) === p;
    }

    function padHex(num, width) {
        var h = (num >>> 0).toString(16);
        while (h.length < width) {
            h = "0" + h;
        }
        return h;
    }

    function sanitizeStem(rawName) {
        var name = String(rawName);
        var dotIdx = name.lastIndexOf(".");
        if (dotIdx > 0) {
            name = name.substring(0, dotIdx);
        }
        return name.replace(/[^A-Za-z0-9._\-]/g, "_");
    }

    /* ======================================================================
     * 2. Self-Contained ES3 JSON Codec (RFC 8259 + UTF-16 Surrogates)
     * ====================================================================== */

    function jsonEscapeString(str) {
        var s = String(str);
        var out = ['"'];
        var len = s.length;
        var i;
        for (i = 0; i < len; i++) {
            var ch = s.charAt(i);
            var code = s.charCodeAt(i);
            if (code === 0x22) {
                out.push('\\"');
            } else if (code === 0x5C) {
                out.push("\\\\");
            } else if (code === 0x08) {
                out.push("\\b");
            } else if (code === 0x0C) {
                out.push("\\f");
            } else if (code === 0x0A) {
                out.push("\\n");
            } else if (code === 0x0D) {
                out.push("\\r");
            } else if (code === 0x09) {
                out.push("\\t");
            } else if (code < 0x20) {
                out.push("\\u" + padHex(code, 4));
            } else if (code >= 0xD800 && code <= 0xDBFF) {
                if (i + 1 < len) {
                    var lo = s.charCodeAt(i + 1);
                    if (lo >= 0xDC00 && lo <= 0xDFFF) {
                        out.push(ch + s.charAt(i + 1));
                        i++;
                    } else {
                        out.push("\\u" + padHex(code, 4));
                    }
                } else {
                    out.push("\\u" + padHex(code, 4));
                }
            } else if (code >= 0xDC00 && code <= 0xDFFF) {
                out.push("\\u" + padHex(code, 4));
            } else {
                out.push(ch);
            }
        }
        out.push('"');
        return out.join("");
    }

    function jsonStringify(value, indentLevel) {
        var indent = typeof indentLevel === "number" ? indentLevel : -1;
        if (value === null || typeof value === "undefined") {
            return "null";
        }
        var t = typeof value;
        if (t === "boolean") {
            return value ? "true" : "false";
        }
        if (t === "number") {
            return isFinite(value) ? String(value) : "null";
        }
        if (t === "string") {
            return jsonEscapeString(value);
        }
        var padCur = "";
        var padNext = "";
        var p;
        if (indent >= 0) {
            for (p = 0; p < indent; p++) {
                padCur += "  ";
            }
            padNext = padCur + "  ";
        }
        if (isArray(value)) {
            if (value.length === 0) {
                return "[]";
            }
            var arrParts = [];
            var i;
            for (i = 0; i < value.length; i++) {
                var elem = value[i];
                var nextIndent = indent >= 0 ? indent + 1 : -1;
                if (typeof elem === "undefined" || typeof elem === "function") {
                    arrParts.push(indent >= 0 ? padNext + "null" : "null");
                } else {
                    var renderedElem = jsonStringify(elem, nextIndent);
                    arrParts.push(indent >= 0 ? padNext + renderedElem : renderedElem);
                }
            }
            if (indent >= 0) {
                return "[\n" + arrParts.join(",\n") + "\n" + padCur + "]";
            }
            return "[" + arrParts.join(",") + "]";
        }
        if (t === "object") {
            var objParts = [];
            var k;
            for (k in value) {
                if (hasOwn(value, k)) {
                    var propVal = value[k];
                    if (typeof propVal !== "undefined" && typeof propVal !== "function") {
                        var childIndent = indent >= 0 ? indent + 1 : -1;
                        var sep = indent >= 0 ? ": " : ":";
                        var pair = jsonEscapeString(k) + sep + jsonStringify(propVal, childIndent);
                        objParts.push(indent >= 0 ? padNext + pair : pair);
                    }
                }
            }
            if (objParts.length === 0) {
                return "{}";
            }
            if (indent >= 0) {
                return "{\n" + objParts.join(",\n") + "\n" + padCur + "}";
            }
            return "{" + objParts.join(",") + "}";
        }
        return "null";
    }

    function jsonParse(source) {
        var text = String(source);
        var pos = 0;
        var len = text.length;

        if (len > 0 && text.charCodeAt(0) === 0xFEFF) {
            pos = 1;
        }

        function skipWs() {
            while (pos < len) {
                var c = text.charCodeAt(pos);
                if (c === 0x20 || c === 0x09 || c === 0x0A || c === 0x0D) {
                    pos++;
                } else {
                    break;
                }
            }
        }

        function fail(msg) {
            throw new Error("JSON parse error at offset " + pos + ": " + msg);
        }

        function parseHex4() {
            if (pos + 4 > len) {
                fail("Incomplete unicode escape");
            }
            var hex = text.substring(pos, pos + 4);
            if (!/^[0-9a-fA-F]{4}$/.test(hex)) {
                fail("Invalid unicode hex escape: " + hex);
            }
            pos += 4;
            return parseInt(hex, 16);
        }

        function parseString() {
            if (text.charCodeAt(pos) !== 0x22) {
                fail("Expected double quote");
            }
            pos++;
            var chunks = [];
            while (pos < len) {
                var ch = text.charAt(pos);
                var code = text.charCodeAt(pos);
                if (code === 0x22) {
                    pos++;
                    return chunks.join("");
                }
                if (code === 0x5C) {
                    pos++;
                    if (pos >= len) {
                        fail("Unterminated escape sequence");
                    }
                    var esc = text.charAt(pos);
                    pos++;
                    if (esc === '"') {
                        chunks.push('"');
                    } else if (esc === "\\") {
                        chunks.push("\\");
                    } else if (esc === "/") {
                        chunks.push("/");
                    } else if (esc === "b") {
                        chunks.push("\b");
                    } else if (esc === "f") {
                        chunks.push("\f");
                    } else if (esc === "n") {
                        chunks.push("\n");
                    } else if (esc === "r") {
                        chunks.push("\r");
                    } else if (esc === "t") {
                        chunks.push("\t");
                    } else if (esc === "u") {
                        var hi = parseHex4();
                        if (
                            hi >= 0xD800 &&
                            hi <= 0xDBFF &&
                            pos + 2 <= len &&
                            text.charAt(pos) === "\\" &&
                            text.charAt(pos + 1) === "u"
                        ) {
                            var savedPos = pos;
                            pos += 2;
                            var lo = parseHex4();
                            if (lo >= 0xDC00 && lo <= 0xDFFF) {
                                chunks.push(String.fromCharCode(hi, lo));
                            } else {
                                pos = savedPos;
                                chunks.push(String.fromCharCode(hi));
                            }
                        } else {
                            chunks.push(String.fromCharCode(hi));
                        }
                    } else {
                        fail("Invalid escape character: " + esc);
                    }
                } else if (code < 0x20) {
                    fail("Unescaped control character in string");
                } else {
                    chunks.push(ch);
                    pos++;
                }
            }
            fail("Unterminated string literal");
        }

        function parseNumber() {
            var start = pos;
            if (text.charAt(pos) === "-") {
                pos++;
            }
            if (pos >= len) {
                fail("Unexpected end of number");
            }
            if (text.charAt(pos) === "0") {
                pos++;
            } else if (text.charCodeAt(pos) >= 0x31 && text.charCodeAt(pos) <= 0x39) {
                while (pos < len && text.charCodeAt(pos) >= 0x30 && text.charCodeAt(pos) <= 0x39) {
                    pos++;
                }
            } else {
                fail("Invalid number");
            }
            if (pos < len && text.charAt(pos) === ".") {
                pos++;
                if (pos >= len || text.charCodeAt(pos) < 0x30 || text.charCodeAt(pos) > 0x39) {
                    fail("Expected digit after decimal point");
                }
                while (pos < len && text.charCodeAt(pos) >= 0x30 && text.charCodeAt(pos) <= 0x39) {
                    pos++;
                }
            }
            if (pos < len && (text.charAt(pos) === "e" || text.charAt(pos) === "E")) {
                pos++;
                if (pos < len && (text.charAt(pos) === "+" || text.charAt(pos) === "-")) {
                    pos++;
                }
                if (pos >= len || text.charCodeAt(pos) < 0x30 || text.charCodeAt(pos) > 0x39) {
                    fail("Expected digit in exponent");
                }
                while (pos < len && text.charCodeAt(pos) >= 0x30 && text.charCodeAt(pos) <= 0x39) {
                    pos++;
                }
            }
            var numStr = text.substring(start, pos);
            var n = Number(numStr);
            if (isNaN(n)) {
                fail("Invalid numeric value: " + numStr);
            }
            return n;
        }

        function parseArray() {
            pos++;
            skipWs();
            var arr = [];
            if (pos < len && text.charAt(pos) === "]") {
                pos++;
                return arr;
            }
            while (pos < len) {
                arr.push(parseValue());
                skipWs();
                if (pos < len && text.charAt(pos) === ",") {
                    pos++;
                    skipWs();
                } else if (pos < len && text.charAt(pos) === "]") {
                    pos++;
                    return arr;
                } else {
                    fail("Expected ',' or ']' in array");
                }
            }
            fail("Unterminated array");
        }

        function parseObject() {
            pos++;
            skipWs();
            var obj = {};
            if (pos < len && text.charAt(pos) === "}") {
                pos++;
                return obj;
            }
            while (pos < len) {
                skipWs();
                var key = parseString();
                skipWs();
                if (pos >= len || text.charAt(pos) !== ":") {
                    fail("Expected ':' after object key");
                }
                pos++;
                skipWs();
                obj[key] = parseValue();
                skipWs();
                if (pos < len && text.charAt(pos) === ",") {
                    pos++;
                    skipWs();
                } else if (pos < len && text.charAt(pos) === "}") {
                    pos++;
                    return obj;
                } else {
                    fail("Expected ',' or '}' in object");
                }
            }
            fail("Unterminated object");
        }

        function parseValue() {
            skipWs();
            if (pos >= len) {
                fail("Unexpected end of JSON input");
            }
            var ch = text.charAt(pos);
            if (ch === '"') {
                return parseString();
            }
            if (ch === "{") {
                return parseObject();
            }
            if (ch === "[") {
                return parseArray();
            }
            if (ch === "t" && text.substring(pos, pos + 4) === "true") {
                pos += 4;
                return true;
            }
            if (ch === "f" && text.substring(pos, pos + 5) === "false") {
                pos += 5;
                return false;
            }
            if (ch === "n" && text.substring(pos, pos + 4) === "null") {
                pos += 4;
                return null;
            }
            return parseNumber();
        }

        var result = parseValue();
        skipWs();
        if (pos !== len) {
            fail("Trailing content after JSON root value");
        }
        return result;
    }

    /* ======================================================================
     * 3. UTF-8 File I/O & Fast Sampled File Signature
     * ====================================================================== */

    function readUtf8File(fileObj) {
        fileObj.encoding = "UTF-8";
        if (!fileObj.open("r")) {
            throw new Error("Failed to open UTF-8 file for reading: " + fileObj.fsName);
        }
        try {
            return fileObj.read();
        } finally {
            fileObj.close();
        }
    }

    function writeUtf8File(fileObj, content) {
        var parentFolder = fileObj.parent;
        if (parentFolder && !parentFolder.exists) {
            parentFolder.create();
        }
        fileObj.encoding = "UTF-8";
        fileObj.lineFeed = "Unix";
        if (!fileObj.open("w")) {
            throw new Error("Failed to open UTF-8 file for writing: " + fileObj.fsName);
        }
        try {
            fileObj.write(content);
        } finally {
            fileObj.close();
        }
    }

    /*
     * Compute a fast, deterministic 64-bit sampled FNV-1a hex signature across up to three
     * 16 KiB binary windows (head, midpoint, tail) plus exact byte length and mtime_ms.
     * When `figmend corpus` pre-populates `blake3_hex` in `reference_manifest.json`, both
     * `blake3_hex` and this fast file signature are preserved for instant change detection.
     */
    function computeFileSignature(fileObj) {
        var byteLen = Number(fileObj.length || 0);
        var mtimeMs = 0;
        try {
            if (fileObj.modified) {
                mtimeMs = Number(fileObj.modified.getTime());
            }
        } catch (eMod) {
            mtimeMs = 0;
        }

        var h1 = 0x811C9DC5;
        var h2 = 0x9E3779B9;

        function mixChunk(str) {
            var i;
            var n = str.length;
            for (i = 0; i < n; i++) {
                var c = str.charCodeAt(i) & 0xFFFF;
                h1 = h1 ^ (c & 0xFF);
                h1 = (h1 + (h1 << 1) + (h1 << 4) + (h1 << 7) + (h1 << 8) + (h1 << 24)) >>> 0;
                h2 = h2 ^ ((c >>> 8) & 0xFF);
                h2 = (h2 + (h2 << 1) + (h2 << 4) + (h2 << 7) + (h2 << 8) + (h2 << 24)) >>> 0;
            }
        }

        mixChunk(String(byteLen) + ":" + String(mtimeMs));

        fileObj.encoding = "BINARY";
        if (fileObj.open("r")) {
            try {
                var windowBytes = 16384;
                var head = fileObj.read(windowBytes);
                mixChunk(head);
                if (byteLen > windowBytes * 2) {
                    var midOffset = Math.floor(byteLen / 2) - Math.floor(windowBytes / 2);
                    if (fileObj.seek(midOffset, 0)) {
                        mixChunk(fileObj.read(windowBytes));
                    }
                }
                if (byteLen > windowBytes) {
                    var tailOffset = Math.max(0, byteLen - windowBytes);
                    if (fileObj.seek(tailOffset, 0)) {
                        mixChunk(fileObj.read(windowBytes));
                    }
                }
            } catch (eRead) {
                /* Keep size+mtime signature if binary seek fails on network share */
            } finally {
                fileObj.close();
            }
        }

        return {
            byte_size: byteLen,
            mtime_ms: mtimeMs,
            fast_digest_hex: padHex(h1, 8) + padHex(h2, 8)
        };
    }

    /* ======================================================================
     * 4. DocumentDump Extraction (Exact `figmend-ai` AttachOrDumpResponse Schema)
     * ====================================================================== */

    function decodeNote(rawNote) {
        var s = rawNote ? String(rawNote) : "";
        if (s.length === 0) {
            return { userNote: "", payload: null };
        }
        var idx = s.lastIndexOf(NOTE_MARKER);
        if (idx === -1) {
            return { userNote: s, payload: null };
        }
        var prefix = s.substring(0, idx);
        if (prefix.length >= 2 && prefix.substring(prefix.length - 2) === "\r\n") {
            prefix = prefix.substring(0, prefix.length - 2);
        } else if (prefix.length >= 1) {
            var lastCh = prefix.charAt(prefix.length - 1);
            if (lastCh === "\n" || lastCh === "\r") {
                prefix = prefix.substring(0, prefix.length - 1);
            }
        }
        var jsonPart = strTrim(s.substring(idx + NOTE_MARKER.length));
        try {
            var parsed = jsonParse(jsonPart);
            if (parsed && typeof parsed === "object" && !isArray(parsed)) {
                return { userNote: prefix, payload: parsed };
            }
        } catch (eNote) {
            return { userNote: s, payload: null };
        }
        return { userNote: s, payload: null };
    }

    function boundsToArray(b) {
        if (!b || b.length < 4) {
            return [0, 0, 0, 0];
        }
        return [Number(b[0]), Number(b[1]), Number(b[2]), Number(b[3])];
    }

    function rectsIntersectPt(a, b) {
        var aMinX = Math.min(a[0], a[2]);
        var aMaxX = Math.max(a[0], a[2]);
        var aMinY = Math.min(a[1], a[3]);
        var aMaxY = Math.max(a[1], a[3]);

        var bMinX = Math.min(b[0], b[2]);
        var bMaxX = Math.max(b[0], b[2]);
        var bMinY = Math.min(b[1], b[3]);
        var bMaxY = Math.max(b[1], b[3]);

        return aMinX <= bMaxX && aMaxX >= bMinX && aMinY <= bMaxY && aMaxY >= bMinY;
    }

    function classifyArtboardPlacement(boundsPt, artboardList) {
        var i;
        for (i = 0; i < artboardList.length; i++) {
            if (rectsIntersectPt(boundsPt, artboardList[i].rect_pt)) {
                return i;
            }
        }
        return -1;
    }

    function extractMatrix(item) {
        try {
            var m = item.matrix;
            if (m) {
                return [
                    Number(m.mValueA),
                    Number(m.mValueB),
                    Number(m.mValueC),
                    Number(m.mValueD),
                    Number(m.mValueTX),
                    Number(m.mValueTY)
                ];
            }
        } catch (eMat) {}
        return [1, 0, 0, 1, 0, 0];
    }

    function inspectHierarchy(item) {
        var layerNames = [];
        var isLocked = false;
        var isHidden = false;

        try {
            if (item.locked) {
                isLocked = true;
            }
            if (item.hidden) {
                isHidden = true;
            }
        } catch (e1) {}

        var cur = null;
        try {
            cur = item.parent;
        } catch (e2) {
            cur = null;
        }

        while (cur) {
            var tn = cur.typename;
            if (tn === "Document") {
                break;
            }
            if (tn === "Layer") {
                layerNames.unshift(String(cur.name || ""));
                if (cur.locked) {
                    isLocked = true;
                }
                if (!cur.visible) {
                    isHidden = true;
                }
            } else if (tn === "GroupItem") {
                if (cur.locked) {
                    isLocked = true;
                }
                if (cur.hidden) {
                    isHidden = true;
                }
            }
            try {
                cur = cur.parent;
            } catch (e3) {
                break;
            }
        }

        return {
            layerPath: layerNames,
            locked: isLocked,
            hidden: isHidden
        };
    }

    function extractColorSpec(c) {
        if (!c) {
            return null;
        }
        var tn = c.typename;
        if (tn === "NoColor") {
            return { kind: "none" };
        }
        if (tn === "RGBColor") {
            return {
                kind: "rgb",
                r: Number(c.red),
                g: Number(c.green),
                b: Number(c.blue)
            };
        }
        if (tn === "CMYKColor") {
            return {
                kind: "cmyk",
                c: Number(c.cyan),
                m: Number(c.magenta),
                y: Number(c.yellow),
                k: Number(c.black)
            };
        }
        if (tn === "GrayColor") {
            return {
                kind: "gray",
                gray: Number(c.gray)
            };
        }
        if (tn === "SpotColor" && c.spot && c.spot.color) {
            return extractColorSpec(c.spot.color);
        }
        return { kind: "other", typename: String(tn) };
    }

    function extractTextRuns(tf, fullContents) {
        var runs = [];
        var totalChars = fullContents.length;
        if (totalChars === 0) {
            try {
                var emptyCa = tf.textRange.characterAttributes;
                var emptyTf = emptyCa.textFont;
                runs.push({
                    start: 0,
                    end: 0,
                    contents: "",
                    font_name: emptyTf ? String(emptyTf.name) : null,
                    font_family: emptyTf ? String(emptyTf.family) : null,
                    font_style: emptyTf ? String(emptyTf.style) : null,
                    size_pt: Number(emptyCa.size),
                    fill_color: extractColorSpec(emptyCa.fillColor)
                });
            } catch (e0) {}
            return runs;
        }

        if (totalChars > 256) {
            try {
                var bulkCa = tf.textRange.characterAttributes;
                var bulkFont = bulkCa.textFont;
                runs.push({
                    start: 0,
                    end: totalChars,
                    contents: fullContents,
                    font_name: bulkFont ? String(bulkFont.name) : null,
                    font_family: bulkFont ? String(bulkFont.family) : null,
                    font_style: bulkFont ? String(bulkFont.style) : null,
                    size_pt: Number(bulkCa.size),
                    fill_color: extractColorSpec(bulkCa.fillColor)
                });
                return runs;
            } catch (e1) {}
        }

        try {
            var chars = tf.characters;
            var nChars = chars.length;
            var curRun = null;
            var ci;
            for (ci = 0; ci < nChars; ci++) {
                var ca = chars[ci].characterAttributes;
                var fObj = null;
                try {
                    fObj = ca.textFont;
                } catch (ef) {
                    fObj = null;
                }
                var fName = fObj ? String(fObj.name) : "";
                var fFam = fObj ? String(fObj.family) : "";
                var fSty = fObj ? String(fObj.style) : "";
                var sz = Number(ca.size);
                var fc = extractColorSpec(ca.fillColor);

                if (
                    curRun &&
                    curRun.font_name === (fName || null) &&
                    Math.abs(curRun.size_pt - sz) < 1e-4
                ) {
                    curRun.end = ci + 1;
                } else {
                    if (curRun) {
                        curRun.contents = fullContents.substring(curRun.start, curRun.end);
                        runs.push(curRun);
                    }
                    curRun = {
                        start: ci,
                        end: ci + 1,
                        contents: "",
                        font_name: fName || null,
                        font_family: fFam || null,
                        font_style: fSty || null,
                        size_pt: sz,
                        fill_color: fc
                    };
                }
            }
            if (curRun) {
                curRun.contents = fullContents.substring(curRun.start, curRun.end);
                runs.push(curRun);
            }
        } catch (e2) {
            try {
                var fbCa = tf.textRange.characterAttributes;
                var fbFont = fbCa.textFont;
                runs.push({
                    start: 0,
                    end: totalChars,
                    contents: fullContents,
                    font_name: fbFont ? String(fbFont.name) : null,
                    font_family: fbFont ? String(fbFont.family) : null,
                    font_style: fbFont ? String(fbFont.style) : null,
                    size_pt: Number(fbCa.size),
                    fill_color: extractColorSpec(fbCa.fillColor)
                });
            } catch (e3) {}
        }
        return runs;
    }

    function computeFingerprint(doc, redactPath) {
        var fullPath = null;
        if (!redactPath) {
            try {
                if (doc.fullName) {
                    fullPath = String(doc.fullName.fsName);
                }
            } catch (ePath) {
                fullPath = null;
            }
        }
        return {
            doc_name: String(doc.name),
            doc_path: fullPath,
            modified: !doc.saved,
            artboard_count: Number(doc.artboards.length),
            page_item_count: Number(doc.pageItems.length),
            text_frame_count: Number(doc.textFrames.length),
            path_item_count: Number(doc.pathItems.length),
            placed_item_count: Number(doc.placedItems.length),
            raster_item_count: Number(doc.rasterItems.length),
            group_item_count: Number(doc.groupItems.length),
            check_subcounts: true
        };
    }

    /*
     * Build a zero-mutation `DocumentDump` (`AttachOrDumpResponse`) matching `figmend-ai`.
     * Read-only: never modifies `item.note` or document state.
     */
    function buildReferenceDump(doc, redactPaths) {
        var artboardList = [];
        var abCount = doc.artboards.length;
        var ai;
        for (ai = 0; ai < abCount; ai++) {
            var ab = doc.artboards[ai];
            artboardList.push({
                index: ai,
                name: String(ab.name),
                rect_pt: boundsToArray(ab.artboardRect)
            });
        }

        var rasterEffectsDpi = null;
        try {
            if (doc.rasterEffectSettings) {
                rasterEffectsDpi = Number(doc.rasterEffectSettings.resolution);
            }
        } catch (eRes) {
            rasterEffectsDpi = null;
        }

        var colorSpace = "RGB";
        try {
            var csStr = String(doc.documentColorSpace);
            if (csStr.indexOf("CMYK") !== -1) {
                colorSpace = "CMYK";
            }
        } catch (eCs) {}

        var skippedPasteboardCount = 0;

        /* 1. TextFrames */
        var textFramesOut = [];
        var tfs = doc.textFrames;
        var tfLen = tfs.length;
        var ti;
        for (ti = 0; ti < tfLen; ti++) {
            var tf = tfs[ti];
            var tfBounds = boundsToArray(tf.geometricBounds);
            var tfAb = classifyArtboardPlacement(tfBounds, artboardList);
            if (tfAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var tfHier = inspectHierarchy(tf);
            if (tfHier.hidden) {
                continue;
            }
            var tfNote = decodeNote(tf.note);
            var tfId = tfNote.payload && tfNote.payload.id ? String(tfNote.payload.id) : null;
            var contents = String(tf.contents || "");
            var kindStr = "point";
            try {
                var kRaw = String(tf.kind);
                if (kRaw.indexOf("AREATEXT") !== -1) {
                    kindStr = "area";
                } else if (kRaw.indexOf("PATHTEXT") !== -1) {
                    kindStr = "path";
                }
            } catch (eKind) {}

            textFramesOut.push({
                id: tfId,
                name: String(tf.name || ""),
                artboard_index: tfAb >= 0 ? tfAb : null,
                layer_path: tfHier.layerPath,
                locked: tfHier.locked,
                geometric_bounds_pt: tfBounds,
                matrix: extractMatrix(tf),
                contents: contents,
                kind: kindStr,
                runs: extractTextRuns(tf, contents),
                note_payload: tfNote.payload
            });
        }

        /* 2. PathItems (stroked + filled for background/outlined-text verification) */
        var strokesOut = [];
        var paths = doc.pathItems;
        var pathLen = paths.length;
        var pi;
        for (pi = 0; pi < pathLen; pi++) {
            var pItem = paths[pi];
            if (!pItem.stroked && !pItem.filled && !pItem.clipping) {
                continue;
            }
            var pBounds = boundsToArray(pItem.geometricBounds);
            var pAb = classifyArtboardPlacement(pBounds, artboardList);
            if (pAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var pHier = inspectHierarchy(pItem);
            if (pHier.hidden) {
                continue;
            }
            var pNote = decodeNote(pItem.note);
            var pId = pNote.payload && pNote.payload.id ? String(pNote.payload.id) : null;
            var anchorCount = 0;
            try {
                anchorCount = Number(pItem.pathPoints.length);
            } catch (ePts) {}

            strokesOut.push({
                id: pId,
                name: String(pItem.name || ""),
                artboard_index: pAb >= 0 ? pAb : null,
                layer_path: pHier.layerPath,
                locked: pHier.locked,
                geometric_bounds_pt: pBounds,
                stroked: Boolean(pItem.stroked),
                stroke_width_pt: pItem.stroked ? Number(pItem.strokeWidth) : 0,
                stroke_color: pItem.stroked ? extractColorSpec(pItem.strokeColor) : null,
                filled: Boolean(pItem.filled),
                fill_color: pItem.filled ? extractColorSpec(pItem.fillColor) : null,
                closed: Boolean(pItem.closed),
                clipping: Boolean(pItem.clipping),
                anchor_count: anchorCount,
                note_payload: pNote.payload
            });
        }

        /* 3. PlacedItems & RasterItems */
        var imagesOut = [];
        var placedList = doc.placedItems;
        var placedLen = placedList.length;
        var pli;
        for (pli = 0; pli < placedLen; pli++) {
            var pl = placedList[pli];
            var plBounds = boundsToArray(pl.geometricBounds);
            var plAb = classifyArtboardPlacement(plBounds, artboardList);
            if (plAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var plHier = inspectHierarchy(pl);
            if (plHier.hidden) {
                continue;
            }
            var plNote = decodeNote(pl.note);
            var plId = plNote.payload && plNote.payload.id ? String(plNote.payload.id) : null;
            var plFile = null;
            if (!redactPaths) {
                try {
                    if (pl.file) {
                        plFile = String(pl.file.fsName);
                    }
                } catch (ePlFile) {
                    plFile = null;
                }
            }
            imagesOut.push({
                id: plId,
                kind: "placed",
                name: String(pl.name || ""),
                artboard_index: plAb >= 0 ? plAb : null,
                layer_path: plHier.layerPath,
                locked: plHier.locked,
                geometric_bounds_pt: plBounds,
                matrix: extractMatrix(pl),
                width_pt: Number(pl.width),
                height_pt: Number(pl.height),
                file_path: plFile,
                embedded: false,
                pixel_width: null,
                pixel_height: null,
                note_payload: plNote.payload
            });
        }

        var rasterList = doc.rasterItems;
        var rasterLen = rasterList.length;
        var ri;
        for (ri = 0; ri < rasterLen; ri++) {
            var ras = rasterList[ri];
            var rasBounds = boundsToArray(ras.geometricBounds);
            var rasAb = classifyArtboardPlacement(rasBounds, artboardList);
            if (rasAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var rasHier = inspectHierarchy(ras);
            if (rasHier.hidden) {
                continue;
            }
            var rasNote = decodeNote(ras.note);
            var rasId = rasNote.payload && rasNote.payload.id ? String(rasNote.payload.id) : null;
            var rasFile = null;
            if (!redactPaths) {
                try {
                    if (ras.file) {
                        rasFile = String(ras.file.fsName);
                    }
                } catch (eRasFile) {
                    rasFile = null;
                }
            }
            var rm = extractMatrix(ras);
            var sx = Math.sqrt(rm[0] * rm[0] + rm[1] * rm[1]);
            var sy = Math.sqrt(rm[2] * rm[2] + rm[3] * rm[3]);
            var pxW = sx > 1e-6 ? Math.round(Number(ras.width) / sx) : Math.round(Number(ras.width));
            var pxH = sy > 1e-6 ? Math.round(Number(ras.height) / sy) : Math.round(Number(ras.height));

            imagesOut.push({
                id: rasId,
                kind: "raster",
                name: String(ras.name || ""),
                artboard_index: rasAb >= 0 ? rasAb : null,
                layer_path: rasHier.layerPath,
                locked: rasHier.locked,
                geometric_bounds_pt: rasBounds,
                matrix: rm,
                width_pt: Number(ras.width),
                height_pt: Number(ras.height),
                file_path: rasFile,
                embedded: Boolean(ras.embedded),
                pixel_width: pxW > 0 ? pxW : null,
                pixel_height: pxH > 0 ? pxH : null,
                note_payload: rasNote.payload
            });
        }

        /* 4. Top-level / tagged GroupItems */
        var groupsOut = [];
        var grpList = doc.groupItems;
        var grpLen = grpList.length;
        var gi;
        for (gi = 0; gi < grpLen; gi++) {
            var grp = grpList[gi];
            var isTopGroup = false;
            try {
                isTopGroup = Boolean(grp.parent && grp.parent.typename === "Layer");
            } catch (eGrpP) {
                isTopGroup = false;
            }
            var hasNote = Boolean(grp.note && String(grp.note).indexOf(NOTE_MARKER) !== -1);
            if (!isTopGroup && !hasNote) {
                continue;
            }
            var grpBounds = boundsToArray(grp.geometricBounds);
            var grpAb = classifyArtboardPlacement(grpBounds, artboardList);
            if (grpAb === -1) {
                continue;
            }
            var grpHier = inspectHierarchy(grp);
            if (grpHier.hidden) {
                continue;
            }
            var grpNote = decodeNote(grp.note);
            var grpId = grpNote.payload && grpNote.payload.id ? String(grpNote.payload.id) : null;

            groupsOut.push({
                id: grpId,
                name: String(grp.name || ""),
                artboard_index: grpAb >= 0 ? grpAb : null,
                layer_path: grpHier.layerPath,
                locked: grpHier.locked,
                clipped: Boolean(grp.clipped),
                geometric_bounds_pt: grpBounds,
                note_payload: grpNote.payload
            });
        }

        var fp = computeFingerprint(doc, redactPaths);
        return {
            document_name: String(doc.name),
            document_path: fp.doc_path,
            color_space: colorSpace,
            raster_effects_dpi: rasterEffectsDpi,
            skipped_pasteboard_count: skippedPasteboardCount,
            fingerprint: fp,
            artboards: artboardList,
            text_frames: textFramesOut,
            strokes: strokesOut,
            images: imagesOut,
            groups: groupsOut
        };
    }

    /* ======================================================================
     * 5. PNG (150 & 300 PPI per Artboard) & PDF Reference Exporters
     * ====================================================================== */

    function exportArtboardPngAtDpi(doc, artboardIndex, outPngFile, dpi) {
        var parentFolder = outPngFile.parent;
        if (parentFolder && !parentFolder.exists) {
            parentFolder.create();
        }
        doc.artboards.setActiveArtboardIndex(artboardIndex);
        var scalePct = (Number(dpi) / 72.0) * 100.0;
        var pngOpts = new ExportOptionsPNG24();
        pngOpts.antiAliasing = true;
        pngOpts.transparency = false;
        pngOpts.artBoardClipping = true;
        pngOpts.horizontalScale = scalePct;
        pngOpts.verticalScale = scalePct;
        doc.exportFile(outPngFile, ExportType.PNG24, pngOpts);
    }

    function exportReferencePdf(doc, outPdfFile) {
        var parentFolder = outPdfFile.parent;
        if (parentFolder && !parentFolder.exists) {
            parentFolder.create();
        }
        var pdfOpts = new PDFSaveOptions();
        pdfOpts.preserveEditability = false;
        pdfOpts.compatibility = PDFCompatibility.ACROBAT7;
        pdfOpts.generateThumbnails = false;
        doc.saveAs(outPdfFile, pdfOpts);
    }

    /* ======================================================================
     * 6. Corpus Folder Walker & Incremental Manifest Check
     * ====================================================================== */

    function collectAiFilesRecursive(folderObj, skipDirFsName, outFiles) {
        var entries = folderObj.getFiles();
        if (!entries) {
            return;
        }
        var i;
        for (i = 0; i < entries.length; i++) {
            var entry = entries[i];
            var entryName = String(entry.name || "");
            if (startsWithStr(entryName, ".")) {
                continue;
            }
            if (entry instanceof Folder) {
                if (String(entry.fsName) === skipDirFsName || entryName === DEFAULT_REF_SUBDIR) {
                    continue;
                }
                collectAiFilesRecursive(entry, skipDirFsName, outFiles);
            } else if (entry instanceof File) {
                if (
                    endsWithIgnoreCase(entryName, ".ai") &&
                    !endsWithIgnoreCase(entryName, ".figmend-orig.ai")
                ) {
                    outFiles.push(entry);
                }
            }
        }
    }

    function allExpectedOutputsExist(outRootFolder, entryRecord) {
        if (!entryRecord || !entryRecord.figure_dir) {
            return false;
        }
        var figDir = new Folder(outRootFolder.fsName + "/" + entryRecord.figure_dir);
        if (!figDir.exists) {
            return false;
        }
        var dumpFile = new File(figDir.fsName + "/dump.json");
        var pdfFile = new File(figDir.fsName + "/reference.pdf");
        if (!dumpFile.exists || !pdfFile.exists) {
            return false;
        }
        var abCount = typeof entryRecord.artboard_count === "number" ? entryRecord.artboard_count : 0;
        if (abCount <= 0) {
            return false;
        }
        var ai;
        for (ai = 0; ai < abCount; ai++) {
            var p150 = new File(figDir.fsName + "/artboard_" + ai + "_150ppi.png");
            var p300 = new File(figDir.fsName + "/artboard_" + ai + "_300ppi.png");
            if (!p150.exists || !p300.exists) {
                return false;
            }
        }
        return true;
    }

    function isEntryUnchanged(prevEntry, curSig, externalBlake3) {
        if (!prevEntry || prevEntry.status !== "ok") {
            return false;
        }
        if (externalBlake3 && prevEntry.blake3_hex) {
            return String(prevEntry.blake3_hex) === String(externalBlake3);
        }
        return (
            Number(prevEntry.byte_size) === Number(curSig.byte_size) &&
            Number(prevEntry.mtime_ms) === Number(curSig.mtime_ms) &&
            String(prevEntry.fast_digest_hex || "") === String(curSig.fast_digest_hex)
        );
    }

    function resolveConfig(rawArgs) {
        var corpusPath = null;
        var outputPath = null;
        var forceExport = false;
        var redactPaths = true;
        var externalHashes = {};

        if (rawArgs && rawArgs.length > 0 && rawArgs[0]) {
            var arg0 = String(rawArgs[0]);
            var candidateJson = new File(arg0);
            if (candidateJson.exists && endsWithIgnoreCase(arg0, ".json")) {
                var parsedCfg = jsonParse(readUtf8File(candidateJson));
                if (parsedCfg.corpus_dir) {
                    corpusPath = String(parsedCfg.corpus_dir);
                }
                if (parsedCfg.output_dir) {
                    outputPath = String(parsedCfg.output_dir);
                }
                if (parsedCfg.force === true) {
                    forceExport = true;
                }
                if (parsedCfg.redact_paths === false) {
                    redactPaths = false;
                }
                if (parsedCfg.blake3_by_rel_path && typeof parsedCfg.blake3_by_rel_path === "object") {
                    externalHashes = parsedCfg.blake3_by_rel_path;
                }
            } else {
                corpusPath = arg0;
                if (rawArgs.length > 1 && rawArgs[1]) {
                    outputPath = String(rawArgs[1]);
                }
            }
        }

        if (!corpusPath) {
            try {
                var envDir = $.getenv("FIGMEND_CORPUS_DIR");
                if (envDir && strTrim(envDir).length > 0) {
                    corpusPath = strTrim(envDir);
                }
            } catch (eEnv) {}
        }

        if (!outputPath) {
            try {
                var envOut = $.getenv("FIGMEND_REFERENCE_DIR");
                if (envOut && strTrim(envOut).length > 0) {
                    outputPath = strTrim(envOut);
                }
            } catch (eEnvOut) {}
        }

        var corpusFolder = corpusPath ? new Folder(corpusPath) : null;
        if (!corpusFolder || !corpusFolder.exists) {
            corpusFolder = Folder.selectDialog("Select FigMend .ai Corpus Directory (FIGMEND_CORPUS_DIR)");
        }
        if (!corpusFolder || !corpusFolder.exists) {
            throw new Error(
                "No valid corpus directory supplied via scriptArgs, FIGMEND_CORPUS_DIR, or Folder.selectDialog."
            );
        }

        var outFolder = outputPath
            ? new Folder(outputPath)
            : new Folder(corpusFolder.fsName + "/" + DEFAULT_REF_SUBDIR);
        if (!outFolder.exists) {
            outFolder.create();
        }

        return {
            corpusFolder: corpusFolder,
            outFolder: outFolder,
            forceExport: forceExport,
            redactPaths: redactPaths,
            externalHashes: externalHashes
        };
    }

    function computeRelativeKey(rootFolder, fileObj) {
        var rootFs = String(rootFolder.fsName).replace(/\\/g, "/");
        var fileFs = String(fileObj.fsName).replace(/\\/g, "/");
        if (startsWithStr(fileFs.toLowerCase(), rootFs.toLowerCase())) {
            var rel = fileFs.substring(rootFs.length);
            if (startsWithStr(rel, "/")) {
                rel = rel.substring(1);
            }
            if (rel.length > 0) {
                return rel;
            }
        }
        return String(fileObj.name);
    }

    /* ======================================================================
     * 7. Main Batch Execution Loop (DONTDISPLAYALERTS Guarded)
     * ====================================================================== */

    function runBatchReferenceExport(rawArgs) {
        var cfg = resolveConfig(rawArgs);
        var manifestFile = new File(cfg.outFolder.fsName + "/" + MANIFEST_FILENAME);
        var prevEntries = {};

        if (manifestFile.exists) {
            try {
                var oldManifest = jsonParse(readUtf8File(manifestFile));
                if (oldManifest && oldManifest.entries && typeof oldManifest.entries === "object") {
                    prevEntries = oldManifest.entries;
                }
            } catch (eOldMan) {
                prevEntries = {};
            }
        }

        var aiFiles = [];
        collectAiFilesRecursive(cfg.corpusFolder, String(cfg.outFolder.fsName), aiFiles);
        aiFiles.sort(function (a, b) {
            var ka = String(a.fsName).toLowerCase();
            var kb = String(b.fsName).toLowerCase();
            return ka < kb ? -1 : (ka > kb ? 1 : 0);
        });

        var nextEntries = {};
        var exportedCount = 0;
        var skippedCount = 0;
        var failedCount = 0;

        var prevInteraction = app.userInteractionLevel;
        app.userInteractionLevel = UserInteractionLevel.DONTDISPLAYALERTS;

        try {
            var idx;
            for (idx = 0; idx < aiFiles.length; idx++) {
                var aiFile = aiFiles[idx];
                var relKey = computeRelativeKey(cfg.corpusFolder, aiFile);
                var stem = sanitizeStem(aiFile.name);
                var sig = computeFileSignature(aiFile);
                var extBlake3 = hasOwn(cfg.externalHashes, relKey)
                    ? String(cfg.externalHashes[relKey])
                    : null;
                var prev = hasOwn(prevEntries, relKey) ? prevEntries[relKey] : null;
                if (!extBlake3 && prev && prev.blake3_hex &&
                    Number(prev.byte_size) === Number(sig.byte_size) &&
                    Number(prev.mtime_ms) === Number(sig.mtime_ms)) {
                    extBlake3 = String(prev.blake3_hex);
                }

                if (
                    !cfg.forceExport &&
                    isEntryUnchanged(prev, sig, extBlake3) &&
                    allExpectedOutputsExist(cfg.outFolder, prev)
                ) {
                    nextEntries[relKey] = prev;
                    skippedCount++;
                    continue;
                }

                var shortTag = extBlake3
                    ? extBlake3.substring(0, 12)
                    : sig.fast_digest_hex.substring(0, 12);
                var figSubdirName = stem + "__" + shortTag;
                var figFolder = new Folder(cfg.outFolder.fsName + "/" + figSubdirName);
                if (!figFolder.exists) {
                    figFolder.create();
                }

                var startMs = new Date().getTime();
                var doc = null;
                try {
                    doc = app.open(aiFile);

                    /*
                     * 1. Dump DOM FIRST before `saveAs` PDF so `document_name` reflects the `.ai`
                     *    source rather than `reference.pdf`, and never save changes back to `.ai`.
                     */
                    var dumpObj = buildReferenceDump(doc, cfg.redactPaths);
                    var dumpFile = new File(figFolder.fsName + "/dump.json");
                    writeUtf8File(dumpFile, jsonStringify(dumpObj, 2) + "\n");

                    /* 2. Export 150 ppi & 300 ppi PNG24 renders for every artboard */
                    var abTotal = Number(doc.artboards.length);
                    var pngArtifacts = [];
                    var abIdx;
                    for (abIdx = 0; abIdx < abTotal; abIdx++) {
                        var rel150 = figSubdirName + "/artboard_" + abIdx + "_150ppi.png";
                        var rel300 = figSubdirName + "/artboard_" + abIdx + "_300ppi.png";
                        exportArtboardPngAtDpi(
                            doc,
                            abIdx,
                            new File(cfg.outFolder.fsName + "/" + rel150),
                            150
                        );
                        exportArtboardPngAtDpi(
                            doc,
                            abIdx,
                            new File(cfg.outFolder.fsName + "/" + rel300),
                            300
                        );
                        pngArtifacts.push({
                            artboard_index: abIdx,
                            png_150ppi: rel150,
                            png_300ppi: rel300
                        });
                    }

                    /* 3. Export reference PDF last, then close without touching master `.ai` */
                    var relPdf = figSubdirName + "/reference.pdf";
                    exportReferencePdf(doc, new File(cfg.outFolder.fsName + "/" + relPdf));

                    var elapsedMs = new Date().getTime() - startMs;
                    nextEntries[relKey] = {
                        status: "ok",
                        stem: stem,
                        figure_dir: figSubdirName,
                        byte_size: sig.byte_size,
                        mtime_ms: sig.mtime_ms,
                        fast_digest_hex: sig.fast_digest_hex,
                        blake3_hex: extBlake3,
                        artboard_count: abTotal,
                        dump_json: figSubdirName + "/dump.json",
                        reference_pdf: relPdf,
                        artboard_pngs: pngArtifacts,
                        export_ms: elapsedMs
                    };
                    exportedCount++;
                } catch (eFig) {
                    nextEntries[relKey] = {
                        status: "error",
                        stem: stem,
                        figure_dir: figSubdirName,
                        byte_size: sig.byte_size,
                        mtime_ms: sig.mtime_ms,
                        fast_digest_hex: sig.fast_digest_hex,
                        blake3_hex: extBlake3,
                        error: String(eFig && eFig.message ? eFig.message : eFig)
                    };
                    failedCount++;
                } finally {
                    if (doc !== null) {
                        try {
                            doc.close(SaveOptions.DONOTSAVECHANGES);
                        } catch (eClose) {}
                    }
                }
            }
        } finally {
            app.userInteractionLevel = prevInteraction;
        }

        var appVer = null;
        try {
            appVer = String(app.version);
        } catch (eVer) {
            appVer = null;
        }

        var manifestOut = {
            schema_version: 1,
            generator: "figmend-illustrator-reference-export-es3",
            illustrator_version: appVer,
            total_ai_files: aiFiles.length,
            exported_count: exportedCount,
            skipped_unchanged_count: skippedCount,
            failed_count: failedCount,
            entries: nextEntries
        };
        writeUtf8File(manifestFile, jsonStringify(manifestOut, 2) + "\n");
        return jsonStringify({
            ok: failedCount === 0,
            total_ai_files: aiFiles.length,
            exported_count: exportedCount,
            skipped_unchanged_count: skippedCount,
            failed_count: failedCount,
            manifest_file: MANIFEST_FILENAME
        });
    }

    var passedArgs = [];
    if (typeof scriptArgs !== "undefined" && scriptArgs && scriptArgs.length) {
        passedArgs = scriptArgs;
    } else if (typeof arguments !== "undefined" && arguments && arguments.length) {
        passedArgs = arguments;
    }
    return runBatchReferenceExport(passedArgs);
})(typeof arguments !== "undefined" ? arguments : []);
