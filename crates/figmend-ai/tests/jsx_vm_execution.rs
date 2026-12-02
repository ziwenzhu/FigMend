#![deny(clippy::print_stdout)]

use std::path::Path;
use std::process::Command;

use figmend_ai::{
    ApplyBatchRequest, AttachOptions, BatchOp, BridgeError, ExportFormat, IllustratorBridge,
    IllustratorTransport, ItemMoveSpec, PanelLabelSpec, RgbColorMapping, TextConsolidationGroup,
};
use tempfile::Builder as TempBuilder;

/// Transport that executes the real embedded `bridge.jsx` inside an isolated VM context
/// with `JSON: undefined` (proving the self-contained ES3 JSON codec works with zero built-in JSON)
/// and a faithful ExtendScript DOM shim (`app`, `File`, `UserInteractionLevel`, etc.).
#[derive(Debug)]
struct NodeExtendScriptVmTransport {
    state_file: std::path::PathBuf,
    harness_js: std::path::PathBuf,
}

impl NodeExtendScriptVmTransport {
    fn new(work_dir: &Path) -> Self {
        let state_file = work_dir.join("dom_state.json");
        let harness_js = work_dir.join("extendscript_vm_harness.js");

        let initial_state = serde_json::json!({
            "userInteractionLevel": "DISPLAYALERTS",
            "redrawCount": 0,
            "fonts": ["ArialMT", "Arial-BoldMT", "Helvetica", "Symbol"],
            "doc": {
                "name": "Master_All_Figs.ai",
                "fullPath": work_dir.join("Master_All_Figs.ai").to_string_lossy(),
                "saved": true,
                "colorSpace": "DocumentColorSpace.RGB",
                "rasterEffectsDpi": 72,
                "artboards": [
                    { "name": "Main_Fig1", "artboardRect": [0, 0, 510.236, -340.157] },
                    { "name": "ED_Fig1", "artboardRect": [600, 0, 1110.236, -340.157] }
                ],
                "layers": [
                    { "name": "Artwork", "locked": false, "visible": true },
                    { "name": "Guides", "locked": true, "visible": true }
                ],
                "textFrames": [
                    {
                        "name": "unit_txt",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [20, -20, 90, -32],
                        "matrix": [1, 0, 0, 1, 20, -20],
                        "contents": "10 mM (-5 to -1)",
                        "fontName": "Symbol",
                        "size": 4.5,
                        "fillRgb": [255, 0, 0],
                        "note": "Lab note: keep unit"
                    },
                    {
                        "name": "split_part_1",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [120, -40, 140, -50],
                        "matrix": [1, 0, 0, 1, 120, -40],
                        "contents": "Time ",
                        "fontName": "Helvetica",
                        "size": 6.0,
                        "fillRgb": [0, 0, 0],
                        "note": ""
                    },
                    {
                        "name": "split_part_2",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [141, -40, 165, -50],
                        "matrix": [1, 0, 0, 1, 141, -40],
                        "contents": "(min)",
                        "fontName": "Helvetica",
                        "size": 6.0,
                        "fillRgb": [0, 0, 0],
                        "note": ""
                    },
                    {
                        "name": "pasteboard_scratch",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [-400, 200, -320, 180],
                        "matrix": [1, 0, 0, 1, -400, 200],
                        "contents": "draft",
                        "fontName": "Helvetica",
                        "size": 10.0,
                        "fillRgb": [0, 0, 0],
                        "note": ""
                    },
                    {
                        "name": "locked_guide_label",
                        "layer": "Guides",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [10, -10, 50, -18],
                        "matrix": [1, 0, 0, 1, 10, -10],
                        "contents": "Slot A",
                        "fontName": "Helvetica",
                        "size": 6.0,
                        "fillRgb": [128, 128, 128],
                        "note": "\n__FIGMEND_V1__:{\"id\":\"fm_locked_guide\"}"
                    }
                ],
                "pathItems": [
                    {
                        "name": "axis_line",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [20, -200, 200, -200],
                        "stroked": true,
                        "strokeWidth": 0.12,
                        "strokeRgb": [255, 0, 0],
                        "filled": false,
                        "fillRgb": [0, 0, 0],
                        "closed": false,
                        "clipping": false,
                        "points": 2,
                        "note": ""
                    },
                    {
                        "name": "temp_marker",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [50, -60, 55, -65],
                        "stroked": true,
                        "strokeWidth": 0.5,
                        "strokeRgb": [0, 128, 0],
                        "filled": true,
                        "fillRgb": [255, 0, 0],
                        "closed": true,
                        "clipping": false,
                        "points": 4,
                        "note": ""
                    }
                ],
                "placedItems": [],
                "rasterItems": [
                    {
                        "name": "blot_gel",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "geometricBounds": [30, -80, 102, -152],
                        "matrix": [0.24, 0, 0, 0.24, 30, -80],
                        "width": 72,
                        "height": 72,
                        "embedded": true,
                        "note": ""
                    }
                ],
                "groupItems": [
                    {
                        "name": "panel_a",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "clipped": true,
                        "geometricBounds": [20, -20, 180, -160],
                        "note": "\n__FIGMEND_V1__:{\"id\":\"fm_panel_a\",\"script\":\"scripts/fig1a.py\"}"
                    },
                    {
                        "name": "panel_b",
                        "layer": "Artwork",
                        "locked": false,
                        "hidden": false,
                        "clipped": true,
                        "geometricBounds": [210, -22, 370, -162],
                        "note": "\n__FIGMEND_V1__:{\"id\":\"fm_panel_b\"}"
                    }
                ],
                "saves": [],
                "exports": []
            }
        });
        std::fs::write(&state_file, serde_json::to_vec(&initial_state).unwrap()).unwrap();

        let harness_src = r#"
const fs = require("fs");
const path = require("path");
const vm = require("vm");

const [jsxPath, reqPath, respPath, statePath] = process.argv.slice(2);
const state = JSON.parse(fs.readFileSync(statePath, "utf8"));

function ExtendScriptFile(p) {
    this._path = String(p);
    this.fsName = path.resolve(this._path);
    this.exists = fs.existsSync(this._path);
    this.encoding = "Windows-1252";
    this.lineFeed = "Windows";
    this._mode = null;
    this._buf = "";
}
ExtendScriptFile.prototype.open = function(mode) {
    this._mode = mode;
    if (mode === "r") {
        if (!fs.existsSync(this._path)) return false;
        const enc = this.encoding === "UTF-8" ? "utf8" : "latin1";
        this._buf = fs.readFileSync(this._path, enc);
    } else {
        this._buf = "";
    }
    return true;
};
ExtendScriptFile.prototype.read = function() { return this._buf; };
ExtendScriptFile.prototype.write = function(s) {
    const enc = this.encoding === "UTF-8" ? "utf8" : "latin1";
    fs.writeFileSync(this._path, String(s), { encoding: enc });
    return true;
};
ExtendScriptFile.prototype.close = function() { return true; };

function RGBColor() { this.typename = "RGBColor"; this.red = 0; this.green = 0; this.blue = 0; }
function makeRgb(arr) { const c = new RGBColor(); c.red = arr[0]; c.green = arr[1]; c.blue = arr[2]; return c; }

const docState = state.doc;
const layersByName = {};
const layersArr = docState.layers.map(l => {
    const lo = {
        typename: "Layer",
        name: l.name,
        locked: l.locked,
        visible: l.visible,
        parent: { typename: "Document" },
        pageItems: [],
        textFrames: {
            pointText: function(pos) {
                const raw = {
                    name: "created_lbl",
                    layer: l.name,
                    locked: false,
                    hidden: false,
                    geometricBounds: [pos[0], pos[1], pos[0] + 8, pos[1] - 8],
                    matrix: [1, 0, 0, 1, pos[0], pos[1]],
                    contents: "",
                    fontName: "Arial-BoldMT",
                    size: 8,
                    fillRgb: [0, 0, 0],
                    note: ""
                };
                docState.textFrames.push(raw);
                const wrapped = wrapTextFrame(raw);
                docObj.textFrames.push(wrapped);
                docObj.pageItems.push(wrapped);
                lo.pageItems.unshift(wrapped);
                return wrapped;
            }
        },
        placedItems: {
            add: function() {
                const raw = {
                    name: "placed",
                    layer: l.name,
                    locked: false,
                    hidden: false,
                    geometricBounds: [0, 0, 100, -100],
                    matrix: [1, 0, 0, 1, 0, 0],
                    width: 100,
                    height: 100,
                    filePath: null,
                    note: ""
                };
                const wrapped = wrapPlaced(raw, lo);
                docObj.placedItems.push(wrapped);
                docObj.pageItems.push(wrapped);
                lo.pageItems.unshift(wrapped);
                return wrapped;
            }
        },
        // SVG is imported as a group of editable artwork (it cannot be linked as a placed item).
        groupItems: {
            createFromFile: function(f) {
                const raw = {
                    name: "imported_svg",
                    layer: l.name,
                    locked: false,
                    hidden: false,
                    geometricBounds: [0, 0, 100, -100],
                    matrix: [1, 0, 0, 1, 0, 0],
                    width: 100,
                    height: 100,
                    filePath: f.fsName,
                    note: ""
                };
                const wrapped = wrapPlaced(raw, lo);
                docObj.pageItems.push(wrapped);
                lo.pageItems.unshift(wrapped);
                return wrapped;
            }
        }
    };
    layersByName[l.name] = lo;
    return lo;
});

function translateBounds(b, dx, dy) {
    b[0] += dx; b[2] += dx; b[1] += dy; b[3] += dy;
}

function wrapTextFrame(raw) {
    const ca = {
        get textFont() { return { name: raw.fontName, family: raw.fontName, style: "Regular" }; },
        set textFont(f) { raw.fontName = f.name; docState.saved = false; },
        get size() { return raw.size; },
        set size(v) { raw.size = v; docState.saved = false; },
        get fillColor() { return makeRgb(raw.fillRgb); },
        set fillColor(c) { raw.fillRgb = [c.red, c.green, c.blue]; docState.saved = false; }
    };
    const obj = {
        typename: "TextFrame",
        get name() { return raw.name; },
        get locked() { return raw.locked; },
        get hidden() { return raw.hidden; },
        get parent() { return layersByName[raw.layer]; },
        get layer() { return layersByName[raw.layer]; },
        get geometricBounds() { return raw.geometricBounds; },
        get matrix() {
            const m = raw.matrix;
            return { mValueA: m[0], mValueB: m[1], mValueC: m[2], mValueD: m[3], mValueTX: m[4], mValueTY: m[5] };
        },
        get contents() { return raw.contents; },
        set contents(v) { raw.contents = String(v); docState.saved = false; },
        kind: "TextType.POINTTEXT",
        get note() { return raw.note; },
        set note(v) { raw.note = String(v); },
        textRange: { characterAttributes: ca },
        get characters() {
            const arr = [];
            for (let i = 0; i < raw.contents.length; i++) {
                arr.push({ characterAttributes: ca });
            }
            return arr;
        },
        set position(p) {
            const w = raw.geometricBounds[2] - raw.geometricBounds[0];
            const h = raw.geometricBounds[1] - raw.geometricBounds[3];
            raw.geometricBounds = [p[0], p[1], p[0] + w, p[1] - h];
            docState.saved = false;
        },
        translate: function(dx, dy) { translateBounds(raw.geometricBounds, dx, dy); docState.saved = false; },
        resize: function(sx, sy) {
            const w = (raw.geometricBounds[2] - raw.geometricBounds[0]) * (sx / 100);
            const h = (raw.geometricBounds[1] - raw.geometricBounds[3]) * (sy / 100);
            raw.geometricBounds[2] = raw.geometricBounds[0] + w;
            raw.geometricBounds[3] = raw.geometricBounds[1] - h;
            docState.saved = false;
        },
        zOrder: function() {},
        remove: function() {
            raw._removed = true;
            const i1 = docObj.textFrames.indexOf(obj); if (i1 !== -1) docObj.textFrames.splice(i1, 1);
            const i2 = docObj.pageItems.indexOf(obj); if (i2 !== -1) docObj.pageItems.splice(i2, 1);
            const ri = docState.textFrames.indexOf(raw); if (ri !== -1) docState.textFrames.splice(ri, 1);
            docState.saved = false;
        }
    };
    return obj;
}

function wrapPath(raw) {
    const obj = {
        typename: "PathItem",
        name: raw.name,
        locked: raw.locked,
        hidden: raw.hidden,
        get parent() { return layersByName[raw.layer]; },
        get geometricBounds() { return raw.geometricBounds; },
        stroked: raw.stroked,
        get strokeWidth() { return raw.strokeWidth; },
        set strokeWidth(w) { raw.strokeWidth = w; docState.saved = false; },
        get strokeColor() { return makeRgb(raw.strokeRgb); },
        set strokeColor(c) { raw.strokeRgb = [c.red, c.green, c.blue]; docState.saved = false; },
        filled: raw.filled,
        get fillColor() { return makeRgb(raw.fillRgb); },
        set fillColor(c) { raw.fillRgb = [c.red, c.green, c.blue]; docState.saved = false; },
        closed: raw.closed,
        clipping: raw.clipping,
        pathPoints: new Array(raw.points),
        get note() { return raw.note; },
        set note(v) { raw.note = String(v); },
        translate: function(dx, dy) { translateBounds(raw.geometricBounds, dx, dy); docState.saved = false; },
        resize: function(sx, sy) {
            const w = (raw.geometricBounds[2] - raw.geometricBounds[0]) * (sx / 100);
            const h = (raw.geometricBounds[1] - raw.geometricBounds[3]) * (sy / 100);
            raw.geometricBounds[2] = raw.geometricBounds[0] + w;
            raw.geometricBounds[3] = raw.geometricBounds[1] - h;
            docState.saved = false;
        },
        remove: function() {
            const i1 = docObj.pathItems.indexOf(obj); if (i1 !== -1) docObj.pathItems.splice(i1, 1);
            const i2 = docObj.pageItems.indexOf(obj); if (i2 !== -1) docObj.pageItems.splice(i2, 1);
            const ri = docState.pathItems.indexOf(raw); if (ri !== -1) docState.pathItems.splice(ri, 1);
            docState.saved = false;
        }
    };
    return obj;
}

function wrapPlaced(raw, layerObj) {
    const obj = {
        typename: "PlacedItem",
        name: raw.name,
        locked: false,
        hidden: false,
        parent: layerObj,
        layer: layerObj,
        get geometricBounds() { return raw.geometricBounds; },
        get width() { return Math.abs(raw.geometricBounds[2] - raw.geometricBounds[0]); },
        get height() { return Math.abs(raw.geometricBounds[1] - raw.geometricBounds[3]); },
        matrix: { mValueA: 1, mValueB: 0, mValueC: 0, mValueD: 1, mValueTX: 0, mValueTY: 0 },
        set file(f) { raw.filePath = f.fsName; },
        get file() { return raw.filePath ? { fsName: raw.filePath } : null; },
        get note() { return raw.note; },
        set note(v) { raw.note = String(v); },
        resize: function(sx, sy) {
            const w = this.width * (sx / 100);
            const h = this.height * (sy / 100);
            raw.geometricBounds[2] = raw.geometricBounds[0] + w;
            raw.geometricBounds[3] = raw.geometricBounds[1] - h;
        },
        set position(p) {
            const w = this.width;
            const h = this.height;
            raw.geometricBounds = [p[0], p[1], p[0] + w, p[1] - h];
        },
        embed: function() {
            const grpRaw = {
                name: "embedded_group",
                layer: layerObj.name,
                locked: false,
                hidden: false,
                clipped: true,
                geometricBounds: raw.geometricBounds.slice(),
                note: raw.note
            };
            docState.groupItems.unshift(grpRaw);
            const grpWrap = wrapGroup(grpRaw);
            docObj.groupItems.unshift(grpWrap);
            docObj.pageItems.unshift(grpWrap);
            layerObj.pageItems.unshift(grpWrap);
            const idx = docObj.placedItems.indexOf(obj);
            if (idx !== -1) docObj.placedItems.splice(idx, 1);
            const pIdx = docObj.pageItems.indexOf(obj);
            if (pIdx !== -1) docObj.pageItems.splice(pIdx, 1);
            docState.saved = false;
        }
    };
    return obj;
}

function wrapRaster(raw) {
    return {
        typename: "RasterItem",
        name: raw.name,
        locked: raw.locked,
        hidden: raw.hidden,
        parent: layersByName[raw.layer],
        geometricBounds: raw.geometricBounds,
        matrix: { mValueA: raw.matrix[0], mValueB: raw.matrix[1], mValueC: raw.matrix[2], mValueD: raw.matrix[3], mValueTX: raw.matrix[4], mValueTY: raw.matrix[5] },
        width: raw.width,
        height: raw.height,
        embedded: raw.embedded,
        file: null,
        get note() { return raw.note; },
        set note(v) { raw.note = String(v); },
        translate: function(dx, dy) { translateBounds(raw.geometricBounds, dx, dy); },
        resize: function() {}
    };
}

function wrapGroup(raw) {
    const obj = {
        typename: "GroupItem",
        name: raw.name,
        locked: raw.locked,
        hidden: raw.hidden,
        clipped: raw.clipped,
        parent: layersByName[raw.layer],
        layer: layersByName[raw.layer],
        get geometricBounds() { return raw.geometricBounds; },
        get note() { return raw.note; },
        set note(v) { raw.note = String(v); },
        translate: function(dx, dy) { translateBounds(raw.geometricBounds, dx, dy); docState.saved = false; },
        resize: function(sx, sy) {
            const w = (raw.geometricBounds[2] - raw.geometricBounds[0]) * (sx / 100);
            const h = (raw.geometricBounds[1] - raw.geometricBounds[3]) * (sy / 100);
            raw.geometricBounds[2] = raw.geometricBounds[0] + w;
            raw.geometricBounds[3] = raw.geometricBounds[1] - h;
            docState.saved = false;
        },
        remove: function() {
            const i1 = docObj.groupItems.indexOf(obj); if (i1 !== -1) docObj.groupItems.splice(i1, 1);
            const i2 = docObj.pageItems.indexOf(obj); if (i2 !== -1) docObj.pageItems.splice(i2, 1);
            const ri = docState.groupItems.indexOf(raw); if (ri !== -1) docState.groupItems.splice(ri, 1);
            docState.saved = false;
        }
    };
    return obj;
}

const docObj = {
    typename: "Document",
    name: docState.name,
    fullName: { fsName: docState.fullPath },
    get saved() { return docState.saved; },
    documentColorSpace: docState.colorSpace,
    rasterEffectSettings: {
        get resolution() { return docState.rasterEffectsDpi; },
        set resolution(v) { docState.rasterEffectsDpi = v; docState.saved = false; }
    },
    artboards: Object.assign(
        docState.artboards.map(ab => ({
            name: ab.name,
            get artboardRect() { return ab.artboardRect; },
            set artboardRect(r) { ab.artboardRect = r; docState.saved = false; }
        })),
        { setActiveArtboardIndex: function() {} }
    ),
    layers: layersArr,
    activeLayer: layersByName["Artwork"],
    textFrames: [],
    pathItems: [],
    placedItems: [],
    rasterItems: [],
    groupItems: [],
    pageItems: [],
    saveAs: function(f) { docState.saves.push(f.fsName); },
    exportFile: function(f, kind) { docState.exports.push({ path: f.fsName, kind: String(kind) }); }
};

docObj.textFrames = docState.textFrames.map(wrapTextFrame);
docObj.pathItems = docState.pathItems.map(wrapPath);
docObj.rasterItems = docState.rasterItems.map(wrapRaster);
docObj.groupItems = docState.groupItems.map(wrapGroup);
docObj.pageItems = [].concat(docObj.textFrames, docObj.pathItems, docObj.rasterItems, docObj.groupItems);

const appObj = {
    name: "Adobe Illustrator",
    version: "29.2.0",
    get userInteractionLevel() { return state.userInteractionLevel; },
    set userInteractionLevel(v) { state.userInteractionLevel = v; },
    documents: [docObj],
    activeDocument: docObj,
    textFonts: {
        getByName: function(name) {
            if (state.fonts.indexOf(name) === -1) throw new Error("No such element: " + name);
            return { name: name, family: name, style: "Regular" };
        }
    },
    redraw: function() { state.redrawCount += 1; }
};

const sandbox = {
    // Explicitly remove built-in JSON so bridge.jsx MUST use its own pure-ES3 codec!
    JSON: undefined,
    arguments: [reqPath, respPath],
    app: appObj,
    File: ExtendScriptFile,
    RGBColor: RGBColor,
    UserInteractionLevel: { DONTDISPLAYALERTS: "DONTDISPLAYALERTS", DISPLAYALERTS: "DISPLAYALERTS" },
    Transformation: { TOPLEFT: "TOPLEFT" },
    ZOrderMethod: { BRINGTOFRONT: "BRINGTOFRONT" },
    IllustratorSaveOptions: function() {},
    PDFSaveOptions: function() {},
    EPSSaveOptions: function() {},
    ExportOptionsPNG24: function() {},
    ExportOptionsTIFF: function() {},
    ExportOptionsSVG: function() {},
    ExportType: { PNG24: "PNG24", TIFF: "TIFF", SVG: "SVG" }
};

const jsxSource = fs.readFileSync(jsxPath, "utf8");
const result = vm.runInNewContext(jsxSource, sandbox, { filename: "bridge.jsx" });
fs.writeFileSync(statePath, JSON.stringify(state), "utf8");
process.stdout.write(String(result));
"#;
        std::fs::write(&harness_js, harness_src.as_bytes()).unwrap();
        Self {
            state_file,
            harness_js,
        }
    }

    fn read_state(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(&self.state_file).unwrap()).unwrap()
    }
}

impl IllustratorTransport for NodeExtendScriptVmTransport {
    fn transport_name(&self) -> &'static str {
        "node-es3-vm"
    }

    fn is_registered_on_system(&self) -> bool {
        true
    }

    fn execute_jsx_file(
        &self,
        jsx_path: &Path,
        request_path: &Path,
        response_path: &Path,
    ) -> Result<String, BridgeError> {
        let out = Command::new("node")
            .arg(&self.harness_js)
            .arg(jsx_path)
            .arg(request_path)
            .arg(response_path)
            .arg(&self.state_file)
            .output()?;
        if !out.status.success() {
            return Err(BridgeError::Transport {
                detail: format!("Node VM failed: {}", String::from_utf8_lossy(&out.stderr)),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

#[test]
fn real_bridge_jsx_executes_probe_attach_preflight_and_all_19_apply_ops_without_builtin_json() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }

    let tmp = TempBuilder::new().prefix("figmend-vm-").tempdir().unwrap();
    let panel_pdf = tmp.path().join("panel_a_reexport.pdf");
    let new_panel_pdf = tmp.path().join("panel_c.pdf");
    let cleaned_svg = tmp.path().join("diagram.svg");
    std::fs::write(&panel_pdf, b"%PDF-1.7 mock").unwrap();
    std::fs::write(&new_panel_pdf, b"%PDF-1.7 panel c").unwrap();
    std::fs::write(&cleaned_svg, b"<svg/>").unwrap();

    let vm_transport = NodeExtendScriptVmTransport::new(tmp.path());
    let bridge = IllustratorBridge::with_transport(vm_transport).unwrap();

    // 1. Probe
    let probe = bridge.probe(&["ArialMT", "MissingFont"]);
    assert!(probe.available, "probe failed: {probe:?}");
    assert_eq!(probe.app_version.as_deref(), Some("29.2.0"));
    assert_eq!(probe.fonts_available.get("ArialMT"), Some(&true));
    assert_eq!(probe.fonts_available.get("MissingFont"), Some(&false));

    // 2. Attach & Dump (pasteboard skipped, user notes preserved, IDs tagged)
    let dump = bridge.attach(AttachOptions::default()).unwrap();
    assert_eq!(dump.artboards.len(), 2);
    assert_eq!(dump.skipped_pasteboard_count, 1);
    assert_eq!(dump.raster_effects_dpi, Some(72.0));
    assert_eq!(dump.images.len(), 1);
    assert_eq!(dump.images[0].pixel_width, Some(300));

    let unit_tf = dump
        .text_frames
        .iter()
        .find(|t| t.name == "unit_txt")
        .unwrap();
    let unit_id = unit_tf.id.clone().unwrap();
    let split1_id = dump
        .text_frames
        .iter()
        .find(|t| t.name == "split_part_1")
        .unwrap()
        .id
        .clone()
        .unwrap();
    let split2_id = dump
        .text_frames
        .iter()
        .find(|t| t.name == "split_part_2")
        .unwrap()
        .id
        .clone()
        .unwrap();
    let stroke_id = dump
        .strokes
        .iter()
        .find(|s| s.name == "axis_line")
        .unwrap()
        .id
        .clone()
        .unwrap();
    let marker_id = dump
        .strokes
        .iter()
        .find(|s| s.name == "temp_marker")
        .unwrap()
        .id
        .clone()
        .unwrap();

    // 3. Two-phase Preflight Failure: locked layer + missing font -> ZERO mutations, dialog level restored!
    let mut bad_batch = ApplyBatchRequest::new(vec![
        BatchOp::SetRasterEffectsDpi { dpi: 600.0 },
        BatchOp::EditText {
            target_id: "fm_locked_guide".to_owned(),
            contents: "Should fail".to_owned(),
            position_pt: None,
        },
        BatchOp::SetFonts {
            target_ids: vec![unit_id.clone()],
            font_name: Some("UninstalledFont-Bold".to_owned()),
            size_pt: Some(7.0),
            transcoded_contents: None,
            span_updates: Vec::new(),
        },
    ]);
    bad_batch.expected_fingerprint = Some(dump.fingerprint.clone());

    let preflight_err = bridge.apply_batch(bad_batch).unwrap_err();
    match preflight_err {
        BridgeError::PreflightFailed { errors, .. } => {
            assert!(errors.iter().any(|e| e.code == "LOCKED_LAYER"));
            assert!(errors.iter().any(|e| e.code == "MISSING_FONT"));
        }
        other => panic!("Expected PreflightFailed, got {other:?}"),
    }

    let state_after_abort = bridge.transport().read_state();
    assert_eq!(
        state_after_abort["userInteractionLevel"], "DISPLAYALERTS",
        "try/finally must restore app.userInteractionLevel"
    );
    assert_eq!(
        state_after_abort["doc"]["rasterEffectsDpi"], 72,
        "op #0 must NOT execute when preflight rejects later ops"
    );
    assert_eq!(state_after_abort["redrawCount"], 0);

    // 4. Full 19-Operation Batch Apply in a single call with UTF-8 scientific symbols & single redraw!
    let copy_out = tmp.path().join("Master_Copy.ai");
    let pdf_out = tmp.path().join("Main_Fig1.pdf");

    let mut full_batch = ApplyBatchRequest::new(vec![
        BatchOp::ResizeToWidth {
            artboard_index: 0,
            target_width_mm: 89.0,
            target_height_mm: None,
            scale_artwork: true,
            scale_strokes: false,
        },
        BatchOp::SetFonts {
            target_ids: vec![unit_id.clone()],
            font_name: Some("ArialMT".to_owned()),
            size_pt: Some(6.5),
            transcoded_contents: Some("10 μM ± 0.2 μM at 25 °C (ΔG = -4.2)".to_owned()),
            span_updates: Vec::new(),
        },
        BatchOp::FixMicroTypography {
            target_ids: vec![unit_id.clone()],
            replacement_text: None,
        },
        BatchOp::EnforceMinStroke {
            target_ids: vec![stroke_id],
            min_width_pt: 0.25,
            target_width_pt: Some(0.25),
            force_exact: false,
        },
        BatchOp::SetRasterEffectsDpi { dpi: 600.0 },
        BatchOp::ConsolidateText {
            groups: vec![TextConsolidationGroup {
                primary_id: split1_id.clone(),
                merge_ids: vec![split2_id],
                merged_contents: "Time (min)".to_owned(),
                position_pt: None,
            }],
        },
        BatchOp::AddPanelLabels {
            layer_name: Some("Artwork".to_owned()),
            labels: vec![PanelLabelSpec {
                existing_id: None,
                id: Some("fm_lbl_a".to_owned()),
                text: "a".to_owned(),
                x_pt: 8.0,
                y_pt: -8.0,
                font_name: "Arial-BoldMT".to_owned(),
                size_pt: 8.0,
                color_rgb: Some([0, 0, 0]),
            }],
        },
        BatchOp::AlignPanels {
            target_ids: vec!["fm_panel_a".to_owned(), "fm_panel_b".to_owned()],
            axis: Some("top".to_owned()),
            coordinate_pt: None,
            moves: vec![ItemMoveSpec {
                target_id: "fm_panel_b".to_owned(),
                dx_pt: 0.0,
                dy_pt: 1.0,
            }],
        },
        BatchOp::SetSpacing {
            target_ids: vec!["fm_panel_a".to_owned(), "fm_panel_b".to_owned()],
            direction: "horizontal".to_owned(),
            gutter_mm: 4.0,
        },
        BatchOp::RemapColors {
            target_ids: Vec::new(),
            mappings: vec![RgbColorMapping {
                from_rgb: [255, 0, 0],
                to_rgb: [0, 114, 178],
            }],
            tolerance: Some(2.0),
        },
        BatchOp::EditText {
            target_id: split1_id.clone(),
            contents: "Elapsed Time (min)".to_owned(),
            position_pt: None,
        },
        BatchOp::FindReplaceText {
            find: "Elapsed ".to_owned(),
            replace: "Total ".to_owned(),
            target_ids: vec![split1_id.clone()],
        },
        BatchOp::Move {
            target_ids: vec![split1_id.clone()],
            dx_mm: Some(1.5),
            dy_mm: Some(0.5),
            dx_pt: None,
            dy_pt: None,
        },
        BatchOp::Delete {
            target_ids: vec![marker_id],
        },
        BatchOp::PlacePanel {
            file_path: new_panel_pdf.to_string_lossy().into_owned(),
            slot_rect_pt: [20.0, -180.0, 100.0, -250.0],
            layer_name: Some("Artwork".to_owned()),
            embed: true,
            assign_id: Some("fm_panel_c".to_owned()),
            source_file: None,
            script: Some("scripts/fig1c.R".to_owned()),
        },
        BatchOp::ReplacePanel {
            panel_id: "fm_panel_a".to_owned(),
            new_file_path: panel_pdf.to_string_lossy().into_owned(),
            align_rect_pt: None,
            annotation_ids: vec!["fm_lbl_a".to_owned()],
            embed: true,
            script: None,
        },
        BatchOp::PlaceSvg {
            svg_path: cleaned_svg.to_string_lossy().into_owned(),
            target_rect_pt: [110.0, -180.0, 180.0, -250.0],
            layer_name: Some("Artwork".to_owned()),
            assign_id: Some("fm_svg_1".to_owned()),
        },
    ]);
    full_batch.expected_fingerprint = Some(dump.fingerprint);

    // A save-as style export re-points the open document, so the bridge only allows it alone
    // and on a saved document. Mixed into a batch it is refused in preflight, before anything
    // has been changed.
    let mut mixed = full_batch.clone();
    mixed.ops.push(BatchOp::SaveCopy {
        output_path: copy_out.to_string_lossy().into_owned(),
        pdf_compatible: true,
        allow_overwrite_active: false,
    });
    let mixed_err = bridge
        .apply_batch(mixed)
        .expect_err("export inside a batch");
    assert!(
        matches!(&mixed_err, BridgeError::PreflightFailed { errors, .. }
            if errors.iter().any(|e| e.code == "EXPORT_MUST_RUN_ALONE")),
        "{mixed_err}"
    );

    let applied = bridge.apply_batch(full_batch).unwrap();
    assert!(applied.mutated);
    assert_eq!(applied.applied_count, 17);

    // The document now has unsaved changes, so a PDF export on its own is refused too.
    let unsaved_err = bridge
        .apply_batch(ApplyBatchRequest::new(vec![BatchOp::Export {
            format: ExportFormat::Pdf,
            output_path: pdf_out.to_string_lossy().into_owned(),
            artboard_index: Some(0),
            dpi: Some(600.0),
            transparent: false,
            preserve_editability: false,
        }]))
        .expect_err("export with unsaved changes");
    assert!(
        matches!(&unsaved_err, BridgeError::PreflightFailed { errors, .. }
            if errors.iter().any(|e| e.code == "UNSAVED_CHANGES")),
        "{unsaved_err}"
    );

    // Verify single-redraw discipline & modal dialog restoration
    let final_state = bridge.transport().read_state();
    assert_eq!(
        final_state["redrawCount"], 1,
        "app.redraw() must run once at batch end"
    );
    assert_eq!(final_state["userInteractionLevel"], "DISPLAYALERTS");

    // Re-dump through real bridge.jsx and verify UTF-8 micro-typography + Symbol transcoding + consolidation
    let post_dump = bridge.dump(true).unwrap();
    assert_eq!(post_dump.raster_effects_dpi, Some(600.0));

    let post_unit = post_dump
        .text_frames
        .iter()
        .find(|t| t.id.as_deref() == Some(unit_id.as_str()))
        .unwrap();
    assert_eq!(
        post_unit.canonical_contents(),
        "10 μM ± 0.2 μM at 25 °C (ΔG = −4.2)"
    );
    assert_eq!(
        post_unit
            .note_payload
            .as_ref()
            .and_then(|p| p.id.as_deref()),
        Some(unit_id.as_str())
    );

    let post_merged = post_dump
        .text_frames
        .iter()
        .find(|t| t.id.as_deref() == Some(split1_id.as_str()))
        .unwrap();
    assert_eq!(post_merged.canonical_contents(), "Total Time (min)");

    let replaced_panel = post_dump
        .groups
        .iter()
        .find(|g| g.id.as_deref() == Some("fm_panel_a"))
        .unwrap();
    assert_eq!(
        replaced_panel
            .note_payload
            .as_ref()
            .and_then(|p| p.to_model_note_payload(Some("fm_panel_a")))
            .and_then(|m| m.panel_source)
            .and_then(|s| s.script),
        Some("scripts/fig1a.py".to_owned()),
        "replace_panel must preserve canonical panel_source.script provenance in __FIGMEND_V1__"
    );
}

#[test]
fn real_es3_vm_figure_model_symbol_transcode_in_place_cache_and_inverse_undo() {
    use figmend_ai::{dump_to_figure_model, extract_locator_candidates, resolve_locator_to_id};
    use figmend_model::{
        ArtboardMm, BackendOp, ColorSpec, EffectivePt, FontEncodingClass, Locator, ObjectKind,
        OpTarget, PointMm, Ppi, hash_canonical_text_blake3,
    };

    if Command::new("node").arg("--version").output().is_err() {
        return;
    }

    let tmp = TempBuilder::new()
        .prefix("figmend-vm-w2-")
        .tempdir()
        .unwrap();
    let vm_transport = NodeExtendScriptVmTransport::new(tmp.path());
    let bridge = IllustratorBridge::with_transport(vm_transport).unwrap();

    // 1. Attach (with pasteboard skipped = false to verify FigureModel pasteboard classification too)
    let dump = bridge
        .attach(AttachOptions {
            skip_pasteboard: false,
            ..AttachOptions::default()
        })
        .unwrap();
    let mut model = dump_to_figure_model(&dump).unwrap();

    // Verify +Y conversion and pasteboard exclusion in FigureModel
    assert_eq!(model.artboards.len(), 2);
    assert!((model.artboards[0].rect.top.value() - 0.0).abs() < 1e-9);
    assert!(model.artboards[0].rect.bottom.value() > 119.0);
    assert!(
        model.texts.iter().any(|t| t.placement.is_pasteboard()),
        "pasteboard scratch text must be classified as Placement::Pasteboard"
    );
    assert!(
        model
            .active_texts(None)
            .all(|t| !t.placement.is_pasteboard()),
        "active_texts must exclude pasteboard items"
    );

    // Locate '10 mM (-5 to -1)' in Symbol font via cross-engine Locator
    let cands = extract_locator_candidates(&model);
    assert!(!cands.is_empty());
    let sym_run = model
        .texts
        .iter()
        .find(|t| t.content == "10 mM (-5 to -1)")
        .unwrap();
    assert_eq!(sym_run.encoding_class, FontEncodingClass::AdobeSymbol);
    let sym_loc = Locator {
        artboard_index: 0,
        artboard_name: Some("Main_Fig1".to_owned()),
        layer_path: vec!["Artwork".to_owned()],
        kind: ObjectKind::Text,
        anchor_count: None,
        subpath_count: None,
        text_blake3_hex: Some(hash_canonical_text_blake3("10 mM (-5 to -1)")),
        geometric_bounds: sym_run.bounds,
        start_anchor: None,
        end_anchor: None,
    };
    let resolved_sym_id = resolve_locator_to_id(&sym_loc, &model).unwrap();
    let axis_stroke_id = model
        .strokes
        .iter()
        .find(|s| (s.effective_width.value() - 0.12).abs() < 1e-6)
        .unwrap()
        .id
        .clone()
        .unwrap();

    // 2. Execute BackendOps against real bridge.jsx in ES3 VM (Symbol '10 mM (-5 to -1)' -> '10 μM (−5 to −1)' + ArialMT)
    let ops = vec![
        BackendOp::ResizeToWidth {
            artboard_index: 0,
            target_width: ArtboardMm::new(89.0),
        },
        BackendOp::SetFonts {
            target: OpTarget::Locator(Box::new(sym_loc)),
            font_family: "ArialMT".to_owned(),
            size: Some(EffectivePt::new(6.5)),
            transcoded_text: None,
        },
        BackendOp::EnforceMinStroke {
            target: OpTarget::Id(axis_stroke_id.clone()),
            min_width: EffectivePt::new(0.25),
        },
        BackendOp::SetRasterEffectsDpi {
            dpi: Ppi::new(600.0),
        },
        BackendOp::AddPanelLabels {
            artboard_index: 0,
            labels: vec![("a".to_owned(), PointMm::from_mm(2.0, 3.0))],
            font_family: "Arial".to_owned(),
            size: EffectivePt::new(8.0),
            bold: true,
        },
        BackendOp::RemapColors {
            mappings: vec![(
                ColorSpec::Rgb { r: 255, g: 0, b: 0 },
                ColorSpec::Rgb {
                    r: 0,
                    g: 114,
                    b: 178,
                },
            )],
        },
    ];

    let batch_outcome = bridge.execute_backend_ops(&ops, &mut model).unwrap();

    // Verify in-place cache update matches real bridge.jsx DOM state!
    let cached_sym = model
        .texts
        .iter()
        .find(|t| t.id.as_deref() == Some(resolved_sym_id.as_str()))
        .unwrap();
    assert!(
        cached_sym.content.starts_with("10 \u{03BC}M"),
        "Expected automatic Symbol -> Unicode '10 μM', got: {}",
        cached_sym.content
    );
    assert_eq!(cached_sym.encoding_class, FontEncodingClass::Unicode);

    let live_dump_after_apply = bridge.dump(true).unwrap();
    let live_sym = live_dump_after_apply
        .text_frames
        .iter()
        .find(|t| t.id.as_deref() == Some(resolved_sym_id.as_str()))
        .unwrap();
    assert_eq!(live_sym.canonical_contents(), cached_sym.content);
    assert_eq!(live_sym.runs[0].font_name.as_deref(), Some("ArialMT"));

    // 3. Execute deterministic Undo in the real ES3 VM and verify live DOM & FigureModel both revert!
    bridge
        .undo_batch(&batch_outcome.undo_plan, &mut model)
        .unwrap();

    let live_dump_after_undo = bridge.dump(true).unwrap();
    let undone_model = dump_to_figure_model(&live_dump_after_undo).unwrap();

    assert!(
        (undone_model.artboards[0].width_mm().value() - 180.0).abs() < 1e-2,
        "Artboard width must revert to 180 mm, got {}",
        undone_model.artboards[0].width_mm().value()
    );
    assert_eq!(undone_model.raster_effects_dpi, Some(Ppi::new(72.0)));
    let undone_sym = undone_model
        .texts
        .iter()
        .find(|t| t.id.as_deref() == Some(resolved_sym_id.as_str()))
        .unwrap();
    assert_eq!(undone_sym.content, "10 mM (-5 to -1)");
    assert_eq!(undone_sym.encoding_class, FontEncodingClass::AdobeSymbol);
    let undone_stroke = undone_model
        .strokes
        .iter()
        .find(|s| s.id.as_deref() == Some(axis_stroke_id.as_str()))
        .unwrap();
    assert!((undone_stroke.effective_width.value() - 0.12).abs() < 1e-6);
}
