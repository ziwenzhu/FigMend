/*
 * FigMend Adobe Illustrator ExtendScript Bridge (Strict ECMAScript 3 / 1999)
 *
 * Transport pattern inspired by ie3jp/illustrator-mcp (MIT), upgraded for
 * FigMend with embedded ES3 UTF-8 JSON codec, __FIGMEND_V1__ note envelopes,
 * single-pass O(N) ID indexing, modal suppression, and two-phase preflight.
 *
 * STRICT ES3 INVARIANTS:
 * - Only var, function, classic for/while loops, hasOwnProperty guards.
 * - Zero ES5/ES6 features (no block-scoped bindings, no arrow functions,
 *   no template strings, no Array extras, no built-in JSON object assumed).
 * - Explicit File.encoding = "UTF-8" on all request/response file I/O.
 */

(function (scriptArgs) {
    var NOTE_MARKER = "__FIGMEND_V1__:";
    var PT_PER_MM = 72.0 / 25.4;

    /* ======================================================================
     * 1. Pure ES3 Helpers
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

    function padHex4(code) {
        var h = Number(code).toString(16);
        while (h.length < 4) {
            h = "0" + h;
        }
        return h;
    }

    function normalizeLineEndingsToCr(text) {
        return String(text).replace(/\r\n/g, "\r").replace(/\n/g, "\r");
    }

    function normalizePathStr(p) {
        if (p === null || typeof p === "undefined") {
            return "";
        }
        return String(p).replace(/\\/g, "/").toLowerCase();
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
                out.push("\\u" + padHex4(code));
            } else if (code >= 0xD800 && code <= 0xDBFF) {
                if (i + 1 < len) {
                    var lo = s.charCodeAt(i + 1);
                    if (lo >= 0xDC00 && lo <= 0xDFFF) {
                        out.push(ch + s.charAt(i + 1));
                        i++;
                    } else {
                        out.push("\\u" + padHex4(code));
                    }
                } else {
                    out.push("\\u" + padHex4(code));
                }
            } else if (code >= 0xDC00 && code <= 0xDFFF) {
                out.push("\\u" + padHex4(code));
            } else {
                out.push(ch);
            }
        }
        out.push('"');
        return out.join("");
    }

    function jsonStringify(value) {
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
        if (isArray(value)) {
            var arrParts = [];
            var i;
            for (i = 0; i < value.length; i++) {
                var elem = value[i];
                if (typeof elem === "undefined" || typeof elem === "function") {
                    arrParts.push("null");
                } else {
                    arrParts.push(jsonStringify(elem));
                }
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
                        objParts.push(jsonEscapeString(k) + ":" + jsonStringify(propVal));
                    }
                }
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
                fail("Expected '\"'");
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
                        if (hi >= 0xD800 && hi <= 0xDBFF && pos + 2 <= len && text.charAt(pos) === "\\" && text.charAt(pos + 1) === "u") {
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
                if (text.charAt(pos) !== '"') {
                    fail("Expected string key in object");
                }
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
            if (ch === "t") {
                if (text.substring(pos, pos + 4) === "true") {
                    pos += 4;
                    return true;
                }
                fail("Invalid literal");
            }
            if (ch === "f") {
                if (text.substring(pos, pos + 5) === "false") {
                    pos += 5;
                    return false;
                }
                fail("Invalid literal");
            }
            if (ch === "n") {
                if (text.substring(pos, pos + 4) === "null") {
                    pos += 4;
                    return null;
                }
                fail("Invalid literal");
            }
            if (ch === "-" || (text.charCodeAt(pos) >= 0x30 && text.charCodeAt(pos) <= 0x39)) {
                return parseNumber();
            }
            fail("Unexpected character: " + ch);
        }

        var result = parseValue();
        skipWs();
        if (pos !== len) {
            fail("Trailing characters after JSON value");
        }
        return result;
    }

    /* ======================================================================
     * 3. UTF-8 File I/O
     * ====================================================================== */

    function readUtf8File(filePath) {
        var f = new File(filePath);
        if (!f.exists) {
            throw new Error("Request file does not exist: " + filePath);
        }
        f.encoding = "UTF-8";
        if (!f.open("r")) {
            throw new Error("Failed to open request file for reading: " + filePath);
        }
        var content = "";
        try {
            content = f.read();
        } finally {
            f.close();
        }
        return content;
    }

    function writeUtf8File(filePath, content) {
        var f = new File(filePath);
        f.encoding = "UTF-8";
        f.lineFeed = "Unix";
        if (!f.open("w")) {
            throw new Error("Failed to open response file for writing: " + filePath);
        }
        try {
            f.write(content);
        } finally {
            f.close();
        }
    }

    /* ======================================================================
     * 4. __FIGMEND_V1__ item.note Envelope Codec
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
        } catch (e) {
            return { userNote: s, payload: null };
        }
        return { userNote: s, payload: null };
    }

    function encodeNote(userNote, payload) {
        var prefix = userNote ? String(userNote) : "";
        return prefix + "\n" + NOTE_MARKER + jsonStringify(payload);
    }

    function mergeNotePayload(item, updates) {
        var decoded = decodeNote(item.note);
        var payload = decoded.payload || {};
        var k;
        for (k in updates) {
            if (hasOwn(updates, k) && typeof updates[k] !== "undefined") {
                payload[k] = updates[k];
            }
        }
        item.note = encodeNote(decoded.userNote, payload);
        return payload;
    }

    /* ======================================================================
     * 5. Single O(N) ID Map, Layer Inspection & Artboard Geometry
     * ====================================================================== */

    function buildIdIndex(doc) {
        var idMap = {};
        var maxNumericSuffix = 0;
        var items = doc.pageItems;
        var count = items.length;
        var i;
        for (i = 0; i < count; i++) {
            var item = items[i];
            var raw = item.note;
            if (raw && raw.indexOf(NOTE_MARKER) !== -1) {
                var decoded = decodeNote(raw);
                if (decoded.payload && decoded.payload.id) {
                    var id = String(decoded.payload.id);
                    idMap[id] = item;
                    if (id.indexOf("fm_") === 0) {
                        var num = parseInt(id.substring(3), 10);
                        if (!isNaN(num) && num > maxNumericSuffix) {
                            maxNumericSuffix = num;
                        }
                    }
                }
            }
        }
        return { map: idMap, nextCounter: maxNumericSuffix + 1 };
    }

    function inspectHierarchy(item) {
        var layerNames = [];
        var isLocked = false;
        var isHidden = false;
        var lockedOwner = null;

        try {
            if (item.locked) {
                isLocked = true;
                lockedOwner = item.name || "pageItem";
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
                layerNames.unshift(cur.name || "");
                if (cur.locked && !isLocked) {
                    isLocked = true;
                    lockedOwner = cur.name || "Layer";
                }
                if (!cur.visible) {
                    isHidden = true;
                }
            } else if (tn === "GroupItem") {
                if (cur.locked && !isLocked) {
                    isLocked = true;
                    lockedOwner = cur.name || "GroupItem";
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
            lockedOwner: lockedOwner,
            hidden: isHidden
        };
    }

    function ensureTagOnItem(item, hierarchy, indexState, allowMutate) {
        var decoded = decodeNote(item.note);
        if (decoded.payload && decoded.payload.id) {
            var existingId = String(decoded.payload.id);
            indexState.map[existingId] = item;
            return { id: existingId, payload: decoded.payload };
        }
        if (!allowMutate || hierarchy.locked || hierarchy.hidden) {
            return { id: null, payload: decoded.payload };
        }
        var newId = "fm_" + String(indexState.nextCounter);
        indexState.nextCounter++;
        var nextPayload = decoded.payload || {};
        nextPayload.id = newId;
        try {
            item.note = encodeNote(decoded.userNote, nextPayload);
            indexState.map[newId] = item;
            return { id: newId, payload: nextPayload };
        } catch (e) {
            return { id: null, payload: decoded.payload };
        }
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
            var abRect = artboardList[i].rect_pt;
            if (rectsIntersectPt(boundsPt, abRect)) {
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
        } catch (e) {}
        return [1, 0, 0, 1, 0, 0];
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

    function makeRgbColor(rgb) {
        var col = new RGBColor();
        col.red = Math.max(0, Math.min(255, Number(rgb[0])));
        col.green = Math.max(0, Math.min(255, Number(rgb[1])));
        col.blue = Math.max(0, Math.min(255, Number(rgb[2])));
        return col;
    }

    function computeFingerprint(doc) {
        var fullPath = null;
        try {
            if (doc.fullName) {
                fullPath = String(doc.fullName.fsName);
            }
        } catch (e) {
            fullPath = null;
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
            group_item_count: Number(doc.groupItems.length)
        };
    }

    /* ======================================================================
     * 6. Multi-Artboard & Pasteboard Document Dump
     * ====================================================================== */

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

        var maxPerCharScan = 256;
        if (totalChars > maxPerCharScan) {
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
                var fallbackCa = tf.textRange.characterAttributes;
                var fallbackFont = fallbackCa.textFont;
                runs.push({
                    start: 0,
                    end: totalChars,
                    contents: fullContents,
                    font_name: fallbackFont ? String(fallbackFont.name) : null,
                    font_family: fallbackFont ? String(fallbackFont.family) : null,
                    font_style: fallbackFont ? String(fallbackFont.style) : null,
                    size_pt: Number(fallbackCa.size),
                    fill_color: extractColorSpec(fallbackCa.fillColor)
                });
            } catch (e3) {}
        }
        return runs;
    }

    function dumpDocument(doc, opts) {
        var skipPasteboard = opts && opts.skip_pasteboard === false ? false : true;
        var tagItems = opts && opts.tag_items === true ? true : false;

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

        var indexState = buildIdIndex(doc);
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
            if (skipPasteboard && tfAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var tfHier = inspectHierarchy(tf);
            if (tfHier.hidden) {
                continue;
            }
            var tfTag = ensureTagOnItem(tf, tfHier, indexState, tagItems);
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
                id: tfTag.id,
                name: String(tf.name || ""),
                artboard_index: tfAb >= 0 ? tfAb : null,
                layer_path: tfHier.layerPath,
                locked: tfHier.locked,
                geometric_bounds_pt: tfBounds,
                matrix: extractMatrix(tf),
                contents: contents,
                kind: kindStr,
                runs: extractTextRuns(tf, contents),
                note_payload: tfTag.payload
            });
        }

        /* 2. Stroked PathItems */
        var strokesOut = [];
        var paths = doc.pathItems;
        var pathLen = paths.length;
        var pi;
        for (pi = 0; pi < pathLen; pi++) {
            var pItem = paths[pi];
            if (!pItem.stroked && !(opts && opts.include_filled_paths && pItem.filled)) {
                continue;
            }
            var pBounds = boundsToArray(pItem.geometricBounds);
            var pAb = classifyArtboardPlacement(pBounds, artboardList);
            if (skipPasteboard && pAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var pHier = inspectHierarchy(pItem);
            if (pHier.hidden) {
                continue;
            }
            var pTag = ensureTagOnItem(pItem, pHier, indexState, tagItems);
            var anchorCount = 0;
            try {
                anchorCount = Number(pItem.pathPoints.length);
            } catch (ePts) {}

            strokesOut.push({
                id: pTag.id,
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
                note_payload: pTag.payload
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
            if (skipPasteboard && plAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var plHier = inspectHierarchy(pl);
            if (plHier.hidden) {
                continue;
            }
            var plTag = ensureTagOnItem(pl, plHier, indexState, tagItems);
            var plFile = null;
            try {
                if (pl.file) {
                    plFile = String(pl.file.fsName);
                }
            } catch (ePlFile) {
                plFile = null;
            }
            imagesOut.push({
                id: plTag.id,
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
                note_payload: plTag.payload
            });
        }

        var rasterList = doc.rasterItems;
        var rasterLen = rasterList.length;
        var ri;
        for (ri = 0; ri < rasterLen; ri++) {
            var ras = rasterList[ri];
            var rasBounds = boundsToArray(ras.geometricBounds);
            var rasAb = classifyArtboardPlacement(rasBounds, artboardList);
            if (skipPasteboard && rasAb === -1) {
                skippedPasteboardCount++;
                continue;
            }
            var rasHier = inspectHierarchy(ras);
            if (rasHier.hidden) {
                continue;
            }
            var rasTag = ensureTagOnItem(ras, rasHier, indexState, tagItems);
            var rasFile = null;
            try {
                if (ras.file) {
                    rasFile = String(ras.file.fsName);
                }
            } catch (eRasFile) {
                rasFile = null;
            }
            var m = extractMatrix(ras);
            var sx = Math.sqrt(m[0] * m[0] + m[1] * m[1]);
            var sy = Math.sqrt(m[2] * m[2] + m[3] * m[3]);
            var pxW = sx > 1e-6 ? Math.round(Number(ras.width) / sx) : Math.round(Number(ras.width));
            var pxH = sy > 1e-6 ? Math.round(Number(ras.height) / sy) : Math.round(Number(ras.height));

            imagesOut.push({
                id: rasTag.id,
                kind: "raster",
                name: String(ras.name || ""),
                artboard_index: rasAb >= 0 ? rasAb : null,
                layer_path: rasHier.layerPath,
                locked: rasHier.locked,
                geometric_bounds_pt: rasBounds,
                matrix: m,
                width_pt: Number(ras.width),
                height_pt: Number(ras.height),
                file_path: rasFile,
                embedded: Boolean(ras.embedded),
                pixel_width: pxW > 0 ? pxW : null,
                pixel_height: pxH > 0 ? pxH : null,
                note_payload: rasTag.payload
            });
        }

        /* 4. Top-level / tagged GroupItems for panel slots & provenance */
        var groupsOut = [];
        var grpList = doc.groupItems;
        var grpLen = grpList.length;
        var gi;
        for (gi = 0; gi < grpLen; gi++) {
            var grp = grpList[gi];
            var isTopGroup = false;
            try {
                isTopGroup = grp.parent && grp.parent.typename === "Layer";
            } catch (eGrpP) {
                isTopGroup = false;
            }
            var hasNote = grp.note && grp.note.indexOf(NOTE_MARKER) !== -1;
            if (!isTopGroup && !hasNote) {
                continue;
            }
            var grpBounds = boundsToArray(grp.geometricBounds);
            var grpAb = classifyArtboardPlacement(grpBounds, artboardList);
            if (skipPasteboard && grpAb === -1) {
                continue;
            }
            var grpHier = inspectHierarchy(grp);
            if (grpHier.hidden) {
                continue;
            }
            var grpTag = ensureTagOnItem(grp, grpHier, indexState, tagItems);
            groupsOut.push({
                id: grpTag.id,
                name: String(grp.name || ""),
                artboard_index: grpAb >= 0 ? grpAb : null,
                layer_path: grpHier.layerPath,
                locked: grpHier.locked,
                clipped: Boolean(grp.clipped),
                geometric_bounds_pt: grpBounds,
                note_payload: grpTag.payload
            });
        }

        return {
            ok: true,
            stage: "dump",
            document_name: String(doc.name),
            document_path: computeFingerprint(doc).doc_path,
            color_space: colorSpace,
            raster_effects_dpi: rasterEffectsDpi,
            skipped_pasteboard_count: skippedPasteboardCount,
            fingerprint: computeFingerprint(doc),
            artboards: artboardList,
            text_frames: textFramesOut,
            strokes: strokesOut,
            images: imagesOut,
            groups: groupsOut
        };
    }

    /* ======================================================================
     * 7. Two-Phase Preflight -> Apply Engine
     * ====================================================================== */

    function collectOpTargetIds(op) {
        var ids = [];
        if (op.target_id) {
            ids.push(String(op.target_id));
        }
        if (op.panel_id) {
            ids.push(String(op.panel_id));
        }
        if (isArray(op.target_ids)) {
            var i;
            for (i = 0; i < op.target_ids.length; i++) {
                ids.push(String(op.target_ids[i]));
            }
        }
        if (isArray(op.annotation_ids)) {
            var j;
            for (j = 0; j < op.annotation_ids.length; j++) {
                ids.push(String(op.annotation_ids[j]));
            }
        }
        if (isArray(op.moves)) {
            var m;
            for (m = 0; m < op.moves.length; m++) {
                if (op.moves[m] && op.moves[m].target_id) {
                    ids.push(String(op.moves[m].target_id));
                }
            }
        }
        if (isArray(op.groups)) {
            var g;
            for (g = 0; g < op.groups.length; g++) {
                var grp = op.groups[g];
                if (grp) {
                    if (grp.primary_id) {
                        ids.push(String(grp.primary_id));
                    }
                    if (isArray(grp.merge_ids)) {
                        var k;
                        for (k = 0; k < grp.merge_ids.length; k++) {
                            ids.push(String(grp.merge_ids[k]));
                        }
                    }
                }
            }
        }
        if (isArray(op.labels)) {
            var li;
            for (li = 0; li < op.labels.length; li++) {
                if (op.labels[li] && op.labels[li].existing_id) {
                    ids.push(String(op.labels[li].existing_id));
                }
            }
        }
        return ids;
    }

    function resolveTargetLayer(doc, layerName) {
        if (layerName) {
            var i;
            for (i = 0; i < doc.layers.length; i++) {
                if (doc.layers[i].name === layerName) {
                    return doc.layers[i];
                }
            }
            return null;
        }
        return doc.activeLayer;
    }

    /* Document.saveAs re-points the open document at the file it writes: after exporting a PDF
       the window IS the PDF, and the user's next Ctrl+S goes into the export instead of the
       master (seen in the first live run). The scripting API has no "save a copy", so the only
       way back is to close the re-pointed document and reopen the master, which is only safe
       when the master on disk already holds everything, i.e. when there are no unsaved
       changes. Otherwise the export is refused and the user is asked to save first. */
    function saveAsKeepingMaster(doc, outFile, saveOpts) {
        runKeepingMaster(doc, function () {
            doc.saveAs(outFile, saveOpts);
        });
    }

    /* Same protection for any call that re-points the document. SVG export through
       exportFile does it too (seen live), although PNG and TIFF export do not. */
    function runKeepingMaster(doc, writeFn) {
        var masterFile = null;
        try {
            masterFile = doc.fullName;
        } catch (eFull) {
            masterFile = null;
        }
        if (!doc.saved || !masterFile || !masterFile.exists) {
            throw new Error("UNSAVED_CHANGES: save the document in Illustrator first (File > Save), then export again. Exporting this format re-points the open document at the exported file; FigMend only does it when it can reopen the saved original afterwards. PNG and TIFF exports do not need this.");
        }
        writeFn();
        doc.close(SaveOptions.DONOTSAVECHANGES);
        app.open(masterFile);
    }

    function preflightBatch(doc, req, indexState, resolvedFonts) {
        var errors = [];
        var actualFp = computeFingerprint(doc);

        if (req.expected_document) {
            var expDoc = req.expected_document;
            if (expDoc.doc_name && String(expDoc.doc_name) !== actualFp.doc_name) {
                errors.push({
                    code: "DOCUMENT_MISMATCH",
                    message: "Active document '" + actualFp.doc_name + "' does not match expected '" + expDoc.doc_name + "'",
                    op_index: null
                });
            }
            if (expDoc.doc_path && actualFp.doc_path) {
                if (normalizePathStr(expDoc.doc_path) !== normalizePathStr(actualFp.doc_path)) {
                    errors.push({
                        code: "DOCUMENT_MISMATCH",
                        message: "Active document path '" + actualFp.doc_path + "' does not match expected '" + expDoc.doc_path + "'",
                        op_index: null
                    });
                }
            }
        }

        if (req.expected_fingerprint) {
            var expFp = req.expected_fingerprint;
            var fpMismatch = false;
            var coreFields = ["artboard_count", "page_item_count"];
            var cfi;
            for (cfi = 0; cfi < coreFields.length; cfi++) {
                var cKey = coreFields[cfi];
                if (typeof expFp[cKey] === "number" && expFp[cKey] !== actualFp[cKey]) {
                    fpMismatch = true;
                }
            }
            if (expFp.check_subcounts !== false) {
                var fpFields = [
                    "text_frame_count",
                    "path_item_count",
                    "placed_item_count",
                    "raster_item_count"
                ];
                var fi;
                for (fi = 0; fi < fpFields.length; fi++) {
                    var key = fpFields[fi];
                    if (typeof expFp[key] === "number" && expFp[key] !== actualFp[key]) {
                        fpMismatch = true;
                    }
                }
            }
            if (typeof expFp.modified === "boolean" && expFp.modified !== actualFp.modified) {
                fpMismatch = true;
            }
            if (fpMismatch) {
                errors.push({
                    code: "FINGERPRINT_MISMATCH",
                    message: "Document fingerprint changed since last dump; refresh before applying mutations",
                    op_index: null
                });
            }
        }

        var ops = isArray(req.ops) ? req.ops : [];
        var createdInBatch = {};
        var oi;
        for (oi = 0; oi < ops.length; oi++) {
            var op = ops[oi];
            var opType = String(op.op || "");

            /* A save-as style export closes and reopens the document (see saveAsKeepingMaster),
               so it must run alone and on a saved document. Refusing here, in preflight, means
               nothing has been changed yet. */
            var exportFmt = opType === "export" ? String(op.format || "pdf").toLowerCase() : "";
            if (opType === "save_copy" || exportFmt === "pdf" || exportFmt === "eps" || exportFmt === "ai" || exportFmt === "svg") {
                if (ops.length > 1) {
                    errors.push({
                        code: "EXPORT_MUST_RUN_ALONE",
                        message: "A PDF/EPS/AI/SVG export closes and reopens the document, so it cannot share a batch with other operations",
                        op_index: oi
                    });
                } else if (!doc.saved) {
                    errors.push({
                        code: "UNSAVED_CHANGES",
                        message: "Save the document in Illustrator first (File > Save), then export again. A PDF/EPS/AI/SVG export re-points the open document at the exported file; FigMend only does it when it can reopen the saved original afterwards. PNG and TIFF exports do not need this.",
                        op_index: oi
                    });
                }
            }

            if (typeof op.artboard_index === "number") {
                if (op.artboard_index < 0 || op.artboard_index >= doc.artboards.length) {
                    errors.push({
                        code: "INVALID_ARTBOARD",
                        message: "Artboard index " + op.artboard_index + " out of range (0.." + (doc.artboards.length - 1) + ")",
                        op_index: oi
                    });
                }
            }

            var targetIds = collectOpTargetIds(op);
            var ti;
            for (ti = 0; ti < targetIds.length; ti++) {
                var tid = targetIds[ti];
                var targetItem = indexState.map[tid];
                if (!targetItem) {
                    if (!hasOwn(createdInBatch, tid)) {
                        errors.push({
                            code: "MISSING_TARGET",
                            message: "Target item ID '" + tid + "' not found in document",
                            op_index: oi
                        });
                    }
                } else {
                    var hier = inspectHierarchy(targetItem);
                    if (hier.locked) {
                        errors.push({
                            code: "LOCKED_LAYER",
                            message: "Target item '" + tid + "' is locked by '" + (hier.lockedOwner || "layer") + "'",
                            op_index: oi
                        });
                    }
                }
            }

            if (opType === "add_panel_labels" || opType === "place_panel" || opType === "place_svg") {
                var destLayer = resolveTargetLayer(doc, op.layer_name || null);
                if (!destLayer) {
                    errors.push({
                        code: "MISSING_LAYER",
                        message: "Target layer '" + op.layer_name + "' does not exist",
                        op_index: oi
                    });
                } else if (destLayer.locked || !destLayer.visible) {
                    errors.push({
                        code: "LOCKED_LAYER",
                        message: "Destination layer '" + destLayer.name + "' is locked or hidden",
                        op_index: oi
                    });
                }
            }

            if (opType === "set_fonts") {
                var fontCandidates = [];
                if (op.font_name) {
                    fontCandidates.push(String(op.font_name));
                }
                if (isArray(op.span_updates)) {
                    var si;
                    for (si = 0; si < op.span_updates.length; si++) {
                        if (op.span_updates[si] && op.span_updates[si].font_name) {
                            fontCandidates.push(String(op.span_updates[si].font_name));
                        }
                    }
                }
                var fcIdx;
                for (fcIdx = 0; fcIdx < fontCandidates.length; fcIdx++) {
                    var fn = fontCandidates[fcIdx];
                    if (!hasOwn(resolvedFonts, fn)) {
                        try {
                            resolvedFonts[fn] = app.textFonts.getByName(fn);
                        } catch (eFont) {
                            resolvedFonts[fn] = null;
                        }
                    }
                    if (!resolvedFonts[fn]) {
                        errors.push({
                            code: "MISSING_FONT",
                            message: "Font '" + fn + "' is not available in app.textFonts",
                            op_index: oi
                        });
                    }
                }
            }

            if (opType === "add_panel_labels" && isArray(op.labels)) {
                var li;
                for (li = 0; li < op.labels.length; li++) {
                    var lbl = op.labels[li];
                    if (lbl && lbl.font_name) {
                        var lfn = String(lbl.font_name);
                        if (!hasOwn(resolvedFonts, lfn)) {
                            try {
                                resolvedFonts[lfn] = app.textFonts.getByName(lfn);
                            } catch (eLblFont) {
                                resolvedFonts[lfn] = null;
                            }
                        }
                        if (!resolvedFonts[lfn]) {
                            errors.push({
                                code: "MISSING_FONT",
                                message: "Panel label font '" + lfn + "' is not available in app.textFonts",
                                op_index: oi
                            });
                        }
                    }
                    if (lbl && lbl.id) {
                        createdInBatch[String(lbl.id)] = true;
                    }
                }
            }

            if (opType === "place_panel" || opType === "replace_panel" || opType === "place_svg") {
                var inPath = op.file_path || op.new_file_path || op.svg_path;
                if (!inPath || !(new File(String(inPath))).exists) {
                    errors.push({
                        code: "MISSING_INPUT_FILE",
                        message: "Input file does not exist: " + String(inPath || ""),
                        op_index: oi
                    });
                }
                if (op.assign_id) {
                    createdInBatch[String(op.assign_id)] = true;
                }
            }

            if (opType === "save_copy" && !op.allow_overwrite_active && actualFp.doc_path && op.output_path) {
                if (normalizePathStr(actualFp.doc_path) === normalizePathStr(op.output_path)) {
                    errors.push({
                        code: "OVERWRITE_FORBIDDEN",
                        message: "save_copy refuses to overwrite active master document without allow_overwrite_active",
                        op_index: oi
                    });
                }
            }
        }

        return errors;
    }

    function summarizeChangedItem(id, item) {
        var b = [0, 0, 0, 0];
        try {
            b = boundsToArray(item.geometricBounds);
        } catch (e) {}
        return {
            id: id,
            typename: String(item.typename || ""),
            geometric_bounds_pt: b
        };
    }

    function placeAndOptionallyEmbed(doc, layer, filePath, targetRectPt, embedFlag, indexState, noteFields) {
        var placed;
        var isSvgFile = /\.svgz?$/i.test(String(filePath));
        if (isSvgFile) {
            /* Illustrator refuses to link an SVG as a placed item (seen live); it imports
               SVG as a group of editable artwork, which also keeps the text live. */
            placed = layer.groupItems.createFromFile(new File(filePath));
            embedFlag = false;
        } else {
            placed = layer.placedItems.add();
            placed.file = new File(filePath);
        }

        if (isArray(targetRectPt) && targetRectPt.length >= 4) {
            var tLeft = Number(targetRectPt[0]);
            var tTop = Number(targetRectPt[1]);
            var tRight = Number(targetRectPt[2]);
            var tBottom = Number(targetRectPt[3]);
            var slotW = Math.abs(tRight - tLeft);
            var slotH = Math.abs(tTop - tBottom);
            if (placed.width > 1e-6 && placed.height > 1e-6 && slotW > 1e-6 && slotH > 1e-6) {
                var sx = (slotW / placed.width) * 100.0;
                var sy = (slotH / placed.height) * 100.0;
                var uniform = Math.min(sx, sy);
                placed.resize(uniform, uniform, true, true, true, true, uniform, Transformation.TOPLEFT);
            }
            placed.position = [tLeft, tTop];
        }

        var finalItem = placed;
        if (embedFlag !== false) {
            try {
                placed.embed();
                if (layer.pageItems.length > 0) {
                    finalItem = layer.pageItems[0];
                }
            } catch (eEmbed) {
                finalItem = placed;
            }
        }

        var assignedId = noteFields && noteFields.id ? String(noteFields.id) : ("fm_" + String(indexState.nextCounter++));
        var mergedFields = noteFields || {};
        mergedFields.id = assignedId;
        mergeNotePayload(finalItem, mergedFields);
        indexState.map[assignedId] = finalItem;
        return { id: assignedId, item: finalItem };
    }

    function colorsMatchRgb(spec, fromRgb, tol) {
        if (!spec || spec.kind !== "rgb") {
            return false;
        }
        return (
            Math.abs(spec.r - Number(fromRgb[0])) <= tol &&
            Math.abs(spec.g - Number(fromRgb[1])) <= tol &&
            Math.abs(spec.b - Number(fromRgb[2])) <= tol
        );
    }

    function applySingleOp(doc, op, indexState, resolvedFonts, changedItems) {
        var opType = String(op.op || "");
        var idMap = indexState.map;

        /* 1. resize_to_width */
        if (opType === "resize_to_width") {
            var abIdx = typeof op.artboard_index === "number" ? op.artboard_index : 0;
            var ab = doc.artboards[abIdx];
            var oldRect = boundsToArray(ab.artboardRect);
            var oldLeft = oldRect[0];
            var oldTop = oldRect[1];
            var oldW = Math.abs(oldRect[2] - oldRect[0]);
            var oldH = Math.abs(oldRect[1] - oldRect[3]);
            var newW = Number(op.target_width_mm) * PT_PER_MM;
            var scaleRatio = oldW > 1e-6 ? newW / oldW : 1.0;
            var newH = typeof op.target_height_mm === "number" ? Number(op.target_height_mm) * PT_PER_MM : oldH * scaleRatio;

            if (op.scale_artwork !== false && Math.abs(scaleRatio - 1.0) > 1e-6) {
                var pct = scaleRatio * 100.0;
                var strokePct = op.scale_strokes === true ? pct : 100.0;
                var topItems = doc.pageItems;
                var ti;
                for (ti = 0; ti < topItems.length; ti++) {
                    var it = topItems[ti];
                    var isTop = false;
                    try {
                        isTop = it.parent && it.parent.typename === "Layer";
                    } catch (eP) {
                        isTop = false;
                    }
                    if (!isTop) {
                        continue;
                    }
                    var itHier = inspectHierarchy(it);
                    if (itHier.locked || itHier.hidden) {
                        continue;
                    }
                    var itBounds = boundsToArray(it.geometricBounds);
                    if (!rectsIntersectPt(itBounds, oldRect)) {
                        continue;
                    }
                    var dxFromLeft = itBounds[0] - oldLeft;
                    var dyFromTop = itBounds[1] - oldTop;
                    it.resize(pct, pct, true, true, true, true, strokePct, Transformation.TOPLEFT);
                    var afterBounds = boundsToArray(it.geometricBounds);
                    var targetLeft = oldLeft + dxFromLeft * scaleRatio;
                    var targetTop = oldTop + dyFromTop * scaleRatio;
                    it.translate(targetLeft - afterBounds[0], targetTop - afterBounds[1]);
                }
            }

            ab.artboardRect = [oldLeft, oldTop, oldLeft + newW, oldTop - newH];
            return;
        }

        /* 2. set_fonts */
        if (opType === "set_fonts") {
            var fontTargets = isArray(op.target_ids) ? op.target_ids : (op.target_id ? [op.target_id] : []);
            var fti;
            for (fti = 0; fti < fontTargets.length; fti++) {
                var fid = String(fontTargets[fti]);
                var tf = idMap[fid];
                if (!tf) {
                    continue;
                }
                if (typeof op.transcoded_contents === "string") {
                    tf.contents = normalizeLineEndingsToCr(op.transcoded_contents);
                }
                if (isArray(op.span_updates) && op.span_updates.length > 0) {
                    var si;
                    for (si = 0; si < op.span_updates.length; si++) {
                        var sp = op.span_updates[si];
                        var spFont = sp.font_name ? resolvedFonts[String(sp.font_name)] : null;
                        var cStart = Math.max(0, Number(sp.start));
                        var cEnd = Math.min(tf.characters.length, Number(sp.end));
                        var ci;
                        for (ci = cStart; ci < cEnd; ci++) {
                            if (spFont) {
                                tf.characters[ci].characterAttributes.textFont = spFont;
                            }
                            if (typeof sp.size_pt === "number") {
                                tf.characters[ci].characterAttributes.size = Number(sp.size_pt);
                            }
                        }
                    }
                } else {
                    if (op.font_name && resolvedFonts[String(op.font_name)]) {
                        tf.textRange.characterAttributes.textFont = resolvedFonts[String(op.font_name)];
                    }
                    if (typeof op.size_pt === "number") {
                        tf.textRange.characterAttributes.size = Number(op.size_pt);
                    }
                }
                changedItems.push(summarizeChangedItem(fid, tf));
            }
            return;
        }

        /* 3. enforce_min_stroke */
        if (opType === "enforce_min_stroke") {
            var minW = Number(op.min_width_pt);
            var forceExact = op.force_exact === true;
            var sTargets = isArray(op.target_ids) ? op.target_ids : [];
            if (sTargets.length > 0) {
                var sti;
                for (sti = 0; sti < sTargets.length; sti++) {
                    var sid = String(sTargets[sti]);
                    var sItem = idMap[sid];
                    if (sItem && sItem.stroked) {
                        var desired = typeof op.target_width_pt === "number" ? Number(op.target_width_pt) : minW;
                        if (forceExact || Number(sItem.strokeWidth) < desired) {
                            sItem.strokeWidth = desired;
                            changedItems.push(summarizeChangedItem(sid, sItem));
                        }
                    }
                }
            } else {
                var allPaths = doc.pathItems;
                var pi;
                for (pi = 0; pi < allPaths.length; pi++) {
                    var p = allPaths[pi];
                    if (!p.stroked) {
                        continue;
                    }
                    var pHier = inspectHierarchy(p);
                    if (pHier.locked || pHier.hidden) {
                        continue;
                    }
                    if (forceExact || Number(p.strokeWidth) < minW) {
                        p.strokeWidth = minW;
                        var dec = decodeNote(p.note);
                        changedItems.push(summarizeChangedItem(dec.payload ? dec.payload.id : null, p));
                    }
                }
            }
            return;
        }

        /* 4. set_raster_effects_dpi */
        if (opType === "set_raster_effects_dpi") {
            var res = doc.rasterEffectSettings;
            res.resolution = Number(op.dpi);
            try {
                doc.rasterEffectSettings = res;
            } catch (eReassign) {}
            return;
        }

        /* 5. consolidate_text */
        if (opType === "consolidate_text") {
            var groups = isArray(op.groups) ? op.groups : [];
            var gi;
            for (gi = 0; gi < groups.length; gi++) {
                var grp = groups[gi];
                var primId = String(grp.primary_id);
                var primTf = idMap[primId];
                if (!primTf) {
                    continue;
                }
                primTf.contents = normalizeLineEndingsToCr(grp.merged_contents);
                if (isArray(grp.position_pt) && grp.position_pt.length >= 2) {
                    primTf.position = [Number(grp.position_pt[0]), Number(grp.position_pt[1])];
                }
                if (isArray(grp.merge_ids)) {
                    var mi;
                    for (mi = 0; mi < grp.merge_ids.length; mi++) {
                        var mid = String(grp.merge_ids[mi]);
                        if (mid !== primId && idMap[mid]) {
                            idMap[mid].remove();
                            delete idMap[mid];
                        }
                    }
                }
                changedItems.push(summarizeChangedItem(primId, primTf));
            }
            return;
        }

        /* 6. fix_micro_typography */
        if (opType === "fix_micro_typography") {
            var mtTargets = isArray(op.target_ids) ? op.target_ids : [];
            var explicitReplacement = typeof op.replacement_text === "string" ? normalizeLineEndingsToCr(op.replacement_text) : null;
            var minusChar = "\u2212";
            var applyMinusFix = function (tfObj, tfId) {
                var orig = String(tfObj.contents || "");
                var fixed = explicitReplacement !== null ? explicitReplacement : orig.replace(/(^|[\s(\[=,:\/^])-(\d)/g, "$1" + minusChar + "$2");
                if (fixed !== orig) {
                    tfObj.contents = fixed;
                    changedItems.push(summarizeChangedItem(tfId, tfObj));
                }
            };
            if (mtTargets.length > 0) {
                var mti;
                for (mti = 0; mti < mtTargets.length; mti++) {
                    var mtId = String(mtTargets[mti]);
                    if (idMap[mtId]) {
                        applyMinusFix(idMap[mtId], mtId);
                    }
                }
            } else {
                var allTfs = doc.textFrames;
                var ati;
                for (ati = 0; ati < allTfs.length; ati++) {
                    var atf = allTfs[ati];
                    var atfHier = inspectHierarchy(atf);
                    if (!atfHier.locked && !atfHier.hidden) {
                        var atfDec = decodeNote(atf.note);
                        applyMinusFix(atf, atfDec.payload ? atfDec.payload.id : null);
                    }
                }
            }
            return;
        }

        /* 7. add_panel_labels */
        if (opType === "add_panel_labels") {
            var lblLayer = resolveTargetLayer(doc, op.layer_name || null);
            var labels = isArray(op.labels) ? op.labels : [];
            var li;
            for (li = 0; li < labels.length; li++) {
                var lbl = labels[li];
                var lblTf = null;
                var lblId = null;
                if (lbl.existing_id && idMap[String(lbl.existing_id)]) {
                    lblId = String(lbl.existing_id);
                    lblTf = idMap[lblId];
                    lblTf.position = [Number(lbl.x_pt), Number(lbl.y_pt)];
                } else {
                    lblTf = lblLayer.textFrames.pointText([Number(lbl.x_pt), Number(lbl.y_pt)]);
                    lblId = lbl.id ? String(lbl.id) : ("fm_" + String(indexState.nextCounter++));
                }
                lblTf.contents = String(lbl.text);
                if (lbl.font_name && resolvedFonts[String(lbl.font_name)]) {
                    lblTf.textRange.characterAttributes.textFont = resolvedFonts[String(lbl.font_name)];
                }
                if (typeof lbl.size_pt === "number") {
                    lblTf.textRange.characterAttributes.size = Number(lbl.size_pt);
                }
                if (isArray(lbl.color_rgb) && lbl.color_rgb.length >= 3) {
                    lblTf.textRange.characterAttributes.fillColor = makeRgbColor(lbl.color_rgb);
                }
                mergeNotePayload(lblTf, {
                    id: lblId,
                    text_role_override: "panel_label"
                });
                idMap[lblId] = lblTf;
                changedItems.push(summarizeChangedItem(lblId, lblTf));
            }
            return;
        }

        /* 8. align_panels */
        if (opType === "align_panels") {
            if (isArray(op.moves)) {
                var mvi;
                for (mvi = 0; mvi < op.moves.length; mvi++) {
                    var mv = op.moves[mvi];
                    var mvItem = idMap[String(mv.target_id)];
                    if (mvItem) {
                        mvItem.translate(Number(mv.dx_pt || 0), Number(mv.dy_pt || 0));
                        changedItems.push(summarizeChangedItem(String(mv.target_id), mvItem));
                    }
                }
            } else if (isArray(op.target_ids) && op.target_ids.length > 0) {
                var axis = String(op.axis || "left");
                var refItem = idMap[String(op.target_ids[0])];
                var refB = boundsToArray(refItem.geometricBounds);
                var refCoord = typeof op.coordinate_pt === "number" ? Number(op.coordinate_pt) : (axis === "top" ? refB[1] : refB[0]);
                var ai2;
                for (ai2 = 0; ai2 < op.target_ids.length; ai2++) {
                    var aid = String(op.target_ids[ai2]);
                    var aItem = idMap[aid];
                    if (!aItem) {
                        continue;
                    }
                    var ab2 = boundsToArray(aItem.geometricBounds);
                    var dx = 0;
                    var dy = 0;
                    if (axis === "left") {
                        dx = refCoord - ab2[0];
                    } else if (axis === "right") {
                        dx = refCoord - ab2[2];
                    } else if (axis === "top") {
                        dy = refCoord - ab2[1];
                    } else if (axis === "bottom") {
                        dy = refCoord - ab2[3];
                    }
                    if (Math.abs(dx) > 1e-5 || Math.abs(dy) > 1e-5) {
                        aItem.translate(dx, dy);
                        changedItems.push(summarizeChangedItem(aid, aItem));
                    }
                }
            }
            return;
        }

        /* 9. set_spacing */
        if (opType === "set_spacing") {
            var spIds = isArray(op.target_ids) ? op.target_ids : [];
            if (spIds.length >= 2) {
                var gutterPt = typeof op.gutter_pt === "number" ? Number(op.gutter_pt) : (Number(op.gutter_mm || 0) * PT_PER_MM);
                var dir = String(op.direction || "horizontal");
                var prevBounds = boundsToArray(idMap[String(spIds[0])].geometricBounds);
                var spi;
                for (spi = 1; spi < spIds.length; spi++) {
                    var curId = String(spIds[spi]);
                    var curItem = idMap[curId];
                    var curBounds = boundsToArray(curItem.geometricBounds);
                    if (dir === "vertical") {
                        var desiredTop = prevBounds[3] - gutterPt;
                        var dySp = desiredTop - curBounds[1];
                        curItem.translate(0, dySp);
                    } else {
                        var desiredLeft = prevBounds[2] + gutterPt;
                        var dxSp = desiredLeft - curBounds[0];
                        curItem.translate(dxSp, 0);
                    }
                    prevBounds = boundsToArray(curItem.geometricBounds);
                    changedItems.push(summarizeChangedItem(curId, curItem));
                }
            }
            return;
        }

        /* 10. remap_colors (vector-only; NEVER alters RasterItem / PlacedItem pixels) */
        if (opType === "remap_colors") {
            var mappings = isArray(op.mappings) ? op.mappings : [];
            var tol = typeof op.tolerance === "number" ? Number(op.tolerance) : 2.0;
            var applyColorMappingsToPath = function (pObj, pId) {
                var touched = false;
                var mi2;
                if (pObj.filled) {
                    var fSpec = extractColorSpec(pObj.fillColor);
                    for (mi2 = 0; mi2 < mappings.length; mi2++) {
                        if (colorsMatchRgb(fSpec, mappings[mi2].from_rgb, tol)) {
                            pObj.fillColor = makeRgbColor(mappings[mi2].to_rgb);
                            touched = true;
                            break;
                        }
                    }
                }
                if (pObj.stroked) {
                    var sSpec = extractColorSpec(pObj.strokeColor);
                    for (mi2 = 0; mi2 < mappings.length; mi2++) {
                        if (colorsMatchRgb(sSpec, mappings[mi2].from_rgb, tol)) {
                            pObj.strokeColor = makeRgbColor(mappings[mi2].to_rgb);
                            touched = true;
                            break;
                        }
                    }
                }
                if (touched) {
                    changedItems.push(summarizeChangedItem(pId, pObj));
                }
            };

            if (isArray(op.target_ids) && op.target_ids.length > 0) {
                var rci;
                for (rci = 0; rci < op.target_ids.length; rci++) {
                    var rcId = String(op.target_ids[rci]);
                    var rcItem = idMap[rcId];
                    if (!rcItem) {
                        continue;
                    }
                    if (rcItem.typename === "PathItem") {
                        applyColorMappingsToPath(rcItem, rcId);
                    } else if (rcItem.typename === "TextFrame") {
                        var tSpec = extractColorSpec(rcItem.textRange.characterAttributes.fillColor);
                        var mi3;
                        for (mi3 = 0; mi3 < mappings.length; mi3++) {
                            if (colorsMatchRgb(tSpec, mappings[mi3].from_rgb, tol)) {
                                rcItem.textRange.characterAttributes.fillColor = makeRgbColor(mappings[mi3].to_rgb);
                                changedItems.push(summarizeChangedItem(rcId, rcItem));
                                break;
                            }
                        }
                    }
                }
            } else {
                var vp = doc.pathItems;
                var vpi;
                for (vpi = 0; vpi < vp.length; vpi++) {
                    var vpHier = inspectHierarchy(vp[vpi]);
                    if (!vpHier.locked && !vpHier.hidden) {
                        var vpDec = decodeNote(vp[vpi].note);
                        applyColorMappingsToPath(vp[vpi], vpDec.payload ? vpDec.payload.id : null);
                    }
                }
            }
            return;
        }

        /* 11. edit_text */
        if (opType === "edit_text") {
            var etId = String(op.target_id);
            var etTf = idMap[etId];
            if (etTf) {
                etTf.contents = normalizeLineEndingsToCr(op.contents);
                if (isArray(op.position_pt) && op.position_pt.length >= 2) {
                    etTf.position = [Number(op.position_pt[0]), Number(op.position_pt[1])];
                }
                changedItems.push(summarizeChangedItem(etId, etTf));
            }
            return;
        }

        /* 12. find_replace_text */
        if (opType === "find_replace_text") {
            var needle = String(op.find || "");
            var replacement = normalizeLineEndingsToCr(op.replace || "");
            if (needle.length === 0) {
                return;
            }
            var replaceInFrame = function (fr, frId) {
                var cur = String(fr.contents || "");
                if (cur.indexOf(needle) !== -1) {
                    var parts = cur.split(needle);
                    fr.contents = parts.join(replacement);
                    changedItems.push(summarizeChangedItem(frId, fr));
                }
            };
            if (isArray(op.target_ids) && op.target_ids.length > 0) {
                var fri;
                for (fri = 0; fri < op.target_ids.length; fri++) {
                    var frId = String(op.target_ids[fri]);
                    if (idMap[frId]) {
                        replaceInFrame(idMap[frId], frId);
                    }
                }
            } else {
                var frAll = doc.textFrames;
                var fra;
                for (fra = 0; fra < frAll.length; fra++) {
                    var frHier = inspectHierarchy(frAll[fra]);
                    if (!frHier.locked && !frHier.hidden) {
                        var frDec = decodeNote(frAll[fra].note);
                        replaceInFrame(frAll[fra], frDec.payload ? frDec.payload.id : null);
                    }
                }
            }
            return;
        }

        /* 13. move */
        if (opType === "move") {
            var dxPt = typeof op.dx_pt === "number" ? Number(op.dx_pt) : (Number(op.dx_mm || 0) * PT_PER_MM);
            var dyPt = typeof op.dy_pt === "number" ? Number(op.dy_pt) : (-Number(op.dy_mm || 0) * PT_PER_MM);
            var mvTargets = isArray(op.target_ids) ? op.target_ids : (op.target_id ? [op.target_id] : []);
            var mi4;
            for (mi4 = 0; mi4 < mvTargets.length; mi4++) {
                var mId = String(mvTargets[mi4]);
                var mObj = idMap[mId];
                if (mObj) {
                    mObj.translate(dxPt, dyPt);
                    changedItems.push(summarizeChangedItem(mId, mObj));
                }
            }
            return;
        }

        /* 14. delete */
        if (opType === "delete") {
            var delTargets = isArray(op.target_ids) ? op.target_ids : (op.target_id ? [op.target_id] : []);
            var di;
            for (di = 0; di < delTargets.length; di++) {
                var dId = String(delTargets[di]);
                var dObj = idMap[dId];
                if (dObj) {
                    dObj.remove();
                    delete idMap[dId];
                    changedItems.push({ id: dId, typename: "deleted", geometric_bounds_pt: [0, 0, 0, 0] });
                }
            }
            return;
        }

        /* 15. place_panel */
        if (opType === "place_panel") {
            var pLayer = resolveTargetLayer(doc, op.layer_name || null);
            var pSrcFile = op.source_file || String(op.file_path);
            var placedRes = placeAndOptionallyEmbed(
                doc,
                pLayer,
                String(op.file_path),
                op.slot_rect_pt,
                op.embed !== false,
                indexState,
                {
                    id: op.assign_id || undefined,
                    panel_source: {
                        source_file: pSrcFile,
                        script: op.script || undefined
                    },
                    source_file: pSrcFile,
                    script: op.script || undefined
                }
            );
            changedItems.push(summarizeChangedItem(placedRes.id, placedRes.item));
            return;
        }

        /* 16. replace_panel */
        if (opType === "replace_panel") {
            var oldPanelId = String(op.panel_id);
            var oldPanel = idMap[oldPanelId];
            var oldDec = decodeNote(oldPanel.note);
            var oldPayload = oldDec.payload || {};
            var prevScript = op.script || (oldPayload.panel_source && oldPayload.panel_source.script) || oldPayload.script;
            var oldBounds = boundsToArray(oldPanel.geometricBounds);
            var destRect = isArray(op.align_rect_pt) && op.align_rect_pt.length >= 4 ? op.align_rect_pt : oldBounds;
            var hostLayer = oldPanel.layer || doc.activeLayer;

            delete idMap[oldPanelId];
            oldPanel.remove();

            var replRes = placeAndOptionallyEmbed(
                doc,
                hostLayer,
                String(op.new_file_path),
                destRect,
                op.embed !== false,
                indexState,
                {
                    id: oldPanelId,
                    panel_source: {
                        source_file: String(op.new_file_path),
                        script: prevScript || undefined
                    },
                    source_file: String(op.new_file_path),
                    script: prevScript || undefined
                }
            );

            var newBounds = boundsToArray(replRes.item.geometricBounds);
            var shiftDx = newBounds[0] - oldBounds[0];
            var shiftDy = newBounds[1] - oldBounds[1];
            if (isArray(op.annotation_ids)) {
                var ani;
                for (ani = 0; ani < op.annotation_ids.length; ani++) {
                    var anId = String(op.annotation_ids[ani]);
                    var anItem = idMap[anId];
                    if (anItem) {
                        if (Math.abs(shiftDx) > 1e-4 || Math.abs(shiftDy) > 1e-4) {
                            anItem.translate(shiftDx, shiftDy);
                        }
                        try {
                            anItem.zOrder(ZOrderMethod.BRINGTOFRONT);
                        } catch (eZ) {}
                        changedItems.push(summarizeChangedItem(anId, anItem));
                    }
                }
            }
            changedItems.push(summarizeChangedItem(replRes.id, replRes.item));
            return;
        }

        /* 17. place_svg */
        if (opType === "place_svg") {
            var svgLayer = resolveTargetLayer(doc, op.layer_name || null);
            var svgRes = placeAndOptionallyEmbed(
                doc,
                svgLayer,
                String(op.svg_path),
                op.target_rect_pt,
                true,
                indexState,
                {
                    id: op.assign_id || undefined,
                    source_file: String(op.svg_path)
                }
            );
            changedItems.push(summarizeChangedItem(svgRes.id, svgRes.item));
            return;
        }

        /* 18. save_copy */
        if (opType === "save_copy") {
            var saveFile = new File(String(op.output_path));
            var aiOpts = new IllustratorSaveOptions();
            aiOpts.pdfCompatible = op.pdf_compatible !== false;
            aiOpts.embedICCProfile = true;
            aiOpts.compressed = true;
            saveAsKeepingMaster(doc, saveFile, aiOpts);
            return;
        }

        /* 19. export */
        if (opType === "export") {
            var fmt = String(op.format || "pdf").toLowerCase();
            var outFile = new File(String(op.output_path));
            var exportDpi = typeof op.dpi === "number" ? Number(op.dpi) : 300.0;
            if (typeof op.artboard_index === "number" && op.artboard_index >= 0 && op.artboard_index < doc.artboards.length) {
                doc.artboards.setActiveArtboardIndex(op.artboard_index);
            }

            if (fmt === "pdf") {
                var pdfOpts = new PDFSaveOptions();
                pdfOpts.preserveEditability = Boolean(op.preserve_editability);
                if (typeof op.artboard_index === "number") {
                    pdfOpts.saveMultipleArtboards = true;
                    pdfOpts.artboardRange = String(op.artboard_index + 1);
                }
                saveAsKeepingMaster(doc, outFile, pdfOpts);
            } else if (fmt === "eps") {
                var epsOpts = new EPSSaveOptions();
                epsOpts.embedAllFonts = true;
                if (typeof op.artboard_index === "number") {
                    epsOpts.saveMultipleArtboards = true;
                    epsOpts.artboardRange = String(op.artboard_index + 1);
                }
                saveAsKeepingMaster(doc, outFile, epsOpts);
            } else if (fmt === "png") {
                var pngOpts = new ExportOptionsPNG24();
                var scalePct = (exportDpi / 72.0) * 100.0;
                pngOpts.horizontalScale = scalePct;
                pngOpts.verticalScale = scalePct;
                pngOpts.artBoardClipping = true;
                pngOpts.antiAliasing = true;
                pngOpts.transparency = Boolean(op.transparent);
                doc.exportFile(outFile, ExportType.PNG24, pngOpts);
            } else if (fmt === "tiff" || fmt === "tif") {
                var tifOpts = new ExportOptionsTIFF();
                tifOpts.resolution = Math.max(72, Math.min(2400, exportDpi));
                tifOpts.lZWCompression = true;
                if (typeof op.artboard_index === "number") {
                    tifOpts.saveMultipleArtboards = true;
                    tifOpts.artboardRange = String(op.artboard_index + 1);
                }
                doc.exportFile(outFile, ExportType.TIFF, tifOpts);
            } else if (fmt === "svg") {
                var svgOpts = new ExportOptionsSVG();
                svgOpts.embedRasterImages = true;
                runKeepingMaster(doc, function () {
                    doc.exportFile(outFile, ExportType.SVG, svgOpts);
                });
            } else if (fmt === "ai") {
                var copyOpts = new IllustratorSaveOptions();
                copyOpts.pdfCompatible = true;
                copyOpts.embedICCProfile = true;
                copyOpts.compressed = true;
                saveAsKeepingMaster(doc, outFile, copyOpts);
            } else {
                throw new Error("Unsupported export format: " + fmt);
            }
            return;
        }

        /* 20. set_note */
        if (opType === "set_note") {
            var noteTargetId = String(op.target_id || "");
            var noteTarget = idMap[noteTargetId];
            if (noteTarget && op.note_payload) {
                mergeNotePayload(noteTarget, op.note_payload);
                changedItems.push(summarizeChangedItem(noteTargetId, noteTarget));
            }
            return;
        }

        throw new Error("Unknown batch operation: " + opType);
    }

    function executeApplyBatch(doc, req) {
        var indexState = buildIdIndex(doc);
        var resolvedFonts = {};
        var preflightErrors = preflightBatch(doc, req, indexState, resolvedFonts);

        if (preflightErrors.length > 0) {
            return {
                ok: false,
                stage: "preflight",
                mutated: false,
                preflight_errors: preflightErrors,
                fingerprint: computeFingerprint(doc)
            };
        }

        if (req.dry_run === true) {
            return {
                ok: true,
                stage: "preflight",
                mutated: false,
                applied_count: 0,
                changed_items: [],
                fingerprint: computeFingerprint(doc)
            };
        }

        var ops = isArray(req.ops) ? req.ops : [];
        var changedItems = [];
        var i;
        for (i = 0; i < ops.length; i++) {
            applySingleOp(doc, ops[i], indexState, resolvedFonts, changedItems);
        }

        if (req.redraw_at_end === true) {
            app.redraw();
        }

        /* A save-as style export closes the document and reopens its master (see
           saveAsKeepingMaster), which leaves `doc` pointing at a closed object. The reopened
           master is the active document. */
        var liveDoc = doc;
        try {
            var probeName = doc.name;
            if (probeName === undefined) {
                liveDoc = app.activeDocument;
            }
        } catch (eStale) {
            liveDoc = app.activeDocument;
        }

        return {
            ok: true,
            stage: "apply",
            mutated: ops.length > 0,
            applied_count: ops.length,
            changed_items: changedItems,
            fingerprint: computeFingerprint(liveDoc)
        };
    }

    /* ======================================================================
     * 8. Command Dispatcher & Modal Suppression Wrapper
     * ====================================================================== */

    function dispatchRequest(req) {
        var cmd = String(req.command || "");

        if (cmd === "probe") {
            var fontCheck = {};
            if (isArray(req.check_fonts)) {
                var fi;
                for (fi = 0; fi < req.check_fonts.length; fi++) {
                    var fname = String(req.check_fonts[fi]);
                    try {
                        var tfObj = app.textFonts.getByName(fname);
                        fontCheck[fname] = Boolean(tfObj);
                    } catch (eF) {
                        fontCheck[fname] = false;
                    }
                }
            }
            return {
                ok: true,
                stage: "probe",
                app_name: String(app.name || "Adobe Illustrator"),
                app_version: String(app.version || ""),
                open_documents: Number(app.documents.length),
                fonts_available: fontCheck
            };
        }

        if (cmd === "attach" || cmd === "dump") {
            var targetDoc = null;
            if (req.open_path) {
                var fToOpen = new File(String(req.open_path));
                if (!fToOpen.exists) {
                    return {
                        ok: false,
                        stage: "attach",
                        error_code: "FILE_NOT_FOUND",
                        message: "Document file does not exist: " + String(req.open_path)
                    };
                }
                var normOpen = normalizePathStr(fToOpen.fsName);
                var di;
                for (di = 0; di < app.documents.length; di++) {
                    try {
                        if (app.documents[di].fullName && normalizePathStr(app.documents[di].fullName.fsName) === normOpen) {
                            targetDoc = app.documents[di];
                            app.activeDocument = targetDoc;
                            break;
                        }
                    } catch (eDoc) {}
                }
                if (!targetDoc) {
                    targetDoc = app.open(fToOpen);
                }
            } else {
                if (app.documents.length === 0) {
                    return {
                        ok: false,
                        stage: "attach",
                        error_code: "NO_ACTIVE_DOCUMENT",
                        message: "No active document is open in Illustrator"
                    };
                }
                targetDoc = app.activeDocument;
            }
            return dumpDocument(targetDoc, {
                skip_pasteboard: req.skip_pasteboard !== false,
                tag_items: cmd === "attach" ? (req.tag_items !== false) : Boolean(req.tag_items),
                include_filled_paths: Boolean(req.include_filled_paths)
            });
        }

        if (cmd === "apply_batch") {
            if (app.documents.length === 0) {
                return {
                    ok: false,
                    stage: "preflight",
                    mutated: false,
                    preflight_errors: [
                        {
                            code: "NO_ACTIVE_DOCUMENT",
                            message: "No active document is open in Illustrator",
                            op_index: null
                        }
                    ],
                    fingerprint: null
                };
            }
            return executeApplyBatch(app.activeDocument, req);
        }

        return {
            ok: false,
            stage: "dispatch",
            error_code: "UNKNOWN_COMMAND",
            message: "Unknown command: " + cmd
        };
    }

    function main() {
        var reqPath = null;
        var respPath = null;

        if (scriptArgs && scriptArgs.length >= 2) {
            reqPath = String(scriptArgs[0]);
            respPath = String(scriptArgs[1]);
        } else if (typeof $ !== "undefined" && $ && $.getenv) {
            reqPath = $.getenv("FIGMEND_REQ_PATH");
            respPath = $.getenv("FIGMEND_RESP_PATH");
        }

        if (!reqPath || !respPath) {
            return "ERR:Missing request/response file paths";
        }

        var responseObj = null;
        var savedLevel = app.userInteractionLevel;
        try {
            app.userInteractionLevel = UserInteractionLevel.DONTDISPLAYALERTS;
            var rawJson = readUtf8File(reqPath);
            var req = jsonParse(rawJson);
            responseObj = dispatchRequest(req);
        } catch (err) {
            responseObj = {
                ok: false,
                stage: "runtime",
                error_code: "EXTENDSCRIPT_EXCEPTION",
                message: String(err && err.message ? err.message : err),
                line: err && typeof err.line === "number" ? Number(err.line) : null
            };
        } finally {
            app.userInteractionLevel = savedLevel;
        }

        try {
            writeUtf8File(respPath, jsonStringify(responseObj));
            return "OK";
        } catch (writeErr) {
            return "ERR:" + String(writeErr && writeErr.message ? writeErr.message : writeErr);
        }
    }

    return main();
})(typeof arguments !== "undefined" ? arguments : null);
