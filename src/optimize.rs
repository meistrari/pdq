//! PDF image optimization (`pdq optimize`).
//!
//! Reduces PDF file size by downscaling oversized raster images and
//! re-encoding heavy lossless (Flate/raw) 8-bit images as JPEG, while
//! preserving vector graphics, text layers, color profiles, `/Decode` arrays,
//! and soft masks.
//!
//! Safety invariants:
//! - Never modifies 1-bit/bi-level images, image masks, CCITT, JBIG2, JPX
//!   (JPEG2000), Indexed, DeviceN, or Separation images.
//! - Applies a 1.25x hysteresis margin to existing JPEG (`/DCTDecode`) images
//!   so already-reasonable JPEGs are never degraded by double lossy compression.
//! - Never overwrites `/ColorSpace` or removes `/Decode`.
//! - Resizes `/SMask` alongside its parent image (keeping 8-bit Gray
//!   `/FlateDecode`, never JPEG), or skips the parent if the mask cannot be
//!   resized safely.
//! - Enforces both a per-image size guard and a global size guard: if no
//!   images are optimized or the saved PDF is not strictly smaller than the
//!   input, the original file is copied intact.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    panic::{catch_unwind, AssertUnwindSafe},
    path::Path,
};

use flate2::{write::ZlibEncoder, Compression};
use image::{
    imageops::{resize, FilterType},
    GrayImage, RgbImage, RgbaImage,
};
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use lopdf::{content::Content, Dictionary, Document, Object, ObjectId, Stream};
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use zune_core::{
    bytestream::ZCursor, colorspace::ColorSpace as ZuneColorSpace, options::DecoderOptions,
};
use zune_jpeg::JpegDecoder;

use crate::{
    filter::{canonical_filter_name, decode_filter},
    load::{load_document, load_document_from_bytes},
    scan::strip_comments,
    PdfOpsError, Result,
};

/// Minimum allowed target DPI.
pub const MIN_DPI: u32 = 36;
/// Maximum allowed target DPI.
pub const MAX_DPI: u32 = 1200;
/// Default target DPI.
pub const DEFAULT_DPI: u32 = 200;
/// Default JPEG quality (1..=100).
pub const DEFAULT_QUALITY: u8 = 85;

/// Hysteresis multiplier for images that are already JPEG (`/DCTDecode`).
/// Existing JPEGs are only downscaled when `eff_dpi > target_dpi * 1.25`.
const JPEG_HYSTERESIS_FACTOR: f64 = 1.25;

/// Byte threshold above which lossless 8-bit RGB/Gray (`/FlateDecode` or raw)
/// images are eligible for JPEG re-encoding even when `eff_dpi <= target_dpi * 1.25`.
const HEAVY_FLATE_THRESHOLD_BYTES: usize = 16 * 1024;

/// Maximum page-tree `/Parent` chain length when resolving inherited `/Resources`.
const MAX_PARENT_DEPTH: usize = 256;
/// Maximum nesting depth for `/Subtype /Form` XObjects.
const MAX_FORM_DEPTH: usize = 64;
/// Maximum graphics state stack depth (`q`/`Q`).
const MAX_GSTATE_DEPTH: usize = 256;
/// Cap on total Form XObject invocations per document to guard against DAG bombs.
const MAX_FORM_INVOCATIONS: usize = 100_000;

/// Options controlling `pdq optimize`.
#[derive(Debug, Clone)]
pub struct OptimizeOptions {
    /// Target effective resolution in DPI (36..=1200, default 200).
    pub dpi: u32,
    /// JPEG encoding quality (1..=100, default 85).
    pub quality: u8,
    /// Optional password for encrypted inputs.
    pub password: Option<String>,
}

impl Default for OptimizeOptions {
    fn default() -> Self {
        Self {
            dpi: DEFAULT_DPI,
            quality: DEFAULT_QUALITY,
            password: None,
        }
    }
}

/// Summary of an optimization run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptimizeReport {
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub images_total: usize,
    pub images_optimized: usize,
    pub images_skipped: usize,
    pub smasks_resized: usize,
    pub kept_original: bool,
    pub skipped_reasons: BTreeMap<String, usize>,
}

impl OptimizeReport {
    pub fn saved_bytes(&self) -> u64 {
        self.input_bytes.saturating_sub(self.output_bytes)
    }

    pub fn saved_percent(&self) -> f64 {
        if self.input_bytes == 0 {
            0.0
        } else {
            (self.saved_bytes() as f64 / self.input_bytes as f64) * 100.0
        }
    }
}

/// Output of [`optimize_from_bytes`]: the resulting PDF bytes together with the
/// optimization report. When [`OptimizeReport::kept_original`] is `true`, `pdf`
/// contains a copy of the original input bytes unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptimizeBytesOutput {
    pub pdf: Vec<u8>,
    pub report: OptimizeReport,
}

/// Optimize `input` and write the result to `output`.
pub fn optimize(input: &Path, output: &Path, options: &OptimizeOptions) -> Result<OptimizeReport> {
    validate_options(options)?;

    let input_bytes = fs::metadata(input)?.len();
    let doc = load_document(input, options.password.as_deref())?;
    let (out_buf, report) = optimize_document(doc, input_bytes, options)?;
    match out_buf {
        Some(bytes) => fs::write(output, &bytes)?,
        None => copy_original_if_needed(input, output)?,
    }
    Ok(report)
}

/// Like [`optimize`], but takes an in-memory PDF instead of file paths and
/// returns the resulting PDF bytes alongside the [`OptimizeReport`].
pub fn optimize_from_bytes(input: &[u8], options: &OptimizeOptions) -> Result<OptimizeBytesOutput> {
    validate_options(options)?;

    let input_bytes = input.len() as u64;
    let doc = load_document_from_bytes(input, options.password.as_deref())?;
    let (out_buf, report) = optimize_document(doc, input_bytes, options)?;
    let pdf = out_buf.unwrap_or_else(|| input.to_vec());
    Ok(OptimizeBytesOutput { pdf, report })
}

fn optimize_document(
    mut doc: Document,
    input_bytes: u64,
    options: &OptimizeOptions,
) -> Result<(Option<Vec<u8>>, OptimizeReport)> {
    // Phase 1: walk every page and nested Form XObject to compute the minimum
    // effective X/Y DPI of each drawn Image XObject across all placements.
    let dpi_map = collect_image_effective_dpi(&doc);

    // Collect SMask references across all drawn images so we never treat an
    // SMask as a standalone image and know whether any SMask is shared.
    let mut smask_refcount: HashMap<ObjectId, usize> = HashMap::new();
    for &img_id in dpi_map.keys() {
        if let Some(stream) = get_stream(&doc, img_id) {
            if let Ok(Object::Reference(smask_id)) = stream.dict.get(b"SMask") {
                *smask_refcount.entry(*smask_id).or_insert(0) += 1;
            }
        }
    }

    // Classify every reachable image and build lightweight jobs referencing
    // compressed stream bytes. Decoding happens lazily inside Phase 2 so peak
    // pixel memory is bounded by the Rayon worker pool.
    let mut ordered_ids: Vec<ObjectId> = dpi_map
        .keys()
        .copied()
        .filter(|id| !smask_refcount.contains_key(id))
        .collect();
    ordered_ids.sort_unstable();

    let images_total = ordered_ids.len();
    let mut skipped_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let results: Vec<(ObjectId, std::result::Result<OptimizedImage, &'static str>)> = {
        let mut jobs: Vec<OptimizationJob<'_>> = Vec::new();

        for img_id in ordered_ids {
            let eff_dpi = dpi_map[&img_id];
            match prepare_job(&doc, img_id, eff_dpi, options, &smask_refcount) {
                Ok(job) => jobs.push(job),
                Err(reason) => {
                    *skipped_reasons.entry(reason.to_string()).or_insert(0) += 1;
                }
            }
        }

        // Phase 2: decode, resize and encode candidate images in parallel on
        // native targets, or sequentially on wasm32 where threads are unavailable.
        let quality = options.quality;
        #[cfg(target_arch = "wasm32")]
        let outcomes = jobs
            .into_iter()
            .map(|job| {
                let id = job.id;
                (id, run_job(job, quality))
            })
            .collect();

        #[cfg(not(target_arch = "wasm32"))]
        let outcomes = jobs
            .into_par_iter()
            .map(|job| {
                let id = job.id;
                (id, run_job(job, quality))
            })
            .collect();

        outcomes
    };

    // Phase 3: apply accepted image updates deterministically.
    let mut images_optimized = 0usize;
    let mut smasks_resized = 0usize;

    for (img_id, outcome) in results {
        match outcome {
            Ok(opt) => {
                let mut new_smask_ref: Option<ObjectId> = None;
                if let Some(smask_update) = opt.smask {
                    if smask_update.clone_object {
                        if let Some(orig_smask) = get_stream(&doc, smask_update.id).cloned() {
                            let mut cloned = orig_smask;
                            apply_smask_update(
                                &mut cloned,
                                smask_update.bytes,
                                opt.new_width,
                                opt.new_height,
                            );
                            let new_id = doc.add_object(Object::Stream(cloned));
                            new_smask_ref = Some(new_id);
                            smasks_resized += 1;
                        }
                    } else if let Some(smask_stream) = get_stream_mut(&mut doc, smask_update.id) {
                        apply_smask_update(
                            smask_stream,
                            smask_update.bytes,
                            opt.new_width,
                            opt.new_height,
                        );
                        smasks_resized += 1;
                    }
                }

                if let Some(img_stream) = get_stream_mut(&mut doc, img_id) {
                    img_stream.content = opt.jpeg_bytes;
                    img_stream
                        .dict
                        .set("Filter", Object::Name(b"DCTDecode".to_vec()));
                    img_stream
                        .dict
                        .set("Width", Object::Integer(i64::from(opt.new_width)));
                    img_stream
                        .dict
                        .set("Height", Object::Integer(i64::from(opt.new_height)));
                    img_stream
                        .dict
                        .set("Length", Object::Integer(img_stream.content.len() as i64));
                    img_stream.dict.remove(b"DecodeParms");
                    img_stream.dict.remove(b"F");
                    img_stream.dict.remove(b"FFilter");
                    img_stream.dict.remove(b"FDecodeParms");
                    if let Some(new_id) = new_smask_ref {
                        img_stream.dict.set("SMask", Object::Reference(new_id));
                    }
                    images_optimized += 1;
                }
            }
            Err(reason) => {
                *skipped_reasons.entry(reason.to_string()).or_insert(0) += 1;
            }
        }
    }

    let images_skipped = images_total.saturating_sub(images_optimized);

    // Global no-op guard: if nothing was optimized, preserve the original bytes
    // intact without rewriting through lopdf.
    if images_optimized == 0 {
        return Ok((
            None,
            OptimizeReport {
                input_bytes,
                output_bytes: input_bytes,
                images_total,
                images_optimized: 0,
                images_skipped,
                smasks_resized: 0,
                kept_original: true,
                skipped_reasons,
            },
        ));
    }

    // Safely compress any uncompressed non-Metadata streams before saving.
    compress_uncompressed_streams(&mut doc);

    let mut out_buf = Vec::new();
    doc.save_to(&mut out_buf)?;

    // Global size guard: never emit a file larger than or equal to the input.
    if (out_buf.len() as u64) >= input_bytes {
        return Ok((
            None,
            OptimizeReport {
                input_bytes,
                output_bytes: input_bytes,
                images_total,
                images_optimized: 0,
                images_skipped: images_total,
                smasks_resized: 0,
                kept_original: true,
                skipped_reasons,
            },
        ));
    }

    let output_bytes = out_buf.len() as u64;
    Ok((
        Some(out_buf),
        OptimizeReport {
            input_bytes,
            output_bytes,
            images_total,
            images_optimized,
            images_skipped,
            smasks_resized,
            kept_original: false,
            skipped_reasons,
        },
    ))
}

/// Serialize an [`OptimizeReport`] as JSON.
pub fn optimize_report_to_json(report: &OptimizeReport) -> String {
    format!(
        "{{\"input_bytes\":{},\"output_bytes\":{},\"saved_bytes\":{},\"saved_percent\":{:.2},\"images_total\":{},\"images_optimized\":{},\"images_skipped\":{},\"smasks_resized\":{},\"kept_original\":{}}}",
        report.input_bytes,
        report.output_bytes,
        report.saved_bytes(),
        report.saved_percent(),
        report.images_total,
        report.images_optimized,
        report.images_skipped,
        report.smasks_resized,
        report.kept_original,
    )
}

fn validate_options(options: &OptimizeOptions) -> Result<()> {
    if !(MIN_DPI..=MAX_DPI).contains(&options.dpi) {
        return Err(PdfOpsError::InvalidStructure(format!(
            "optimize dpi must be between {MIN_DPI} and {MAX_DPI}, got {}",
            options.dpi
        )));
    }
    if !(1..=100).contains(&options.quality) {
        return Err(PdfOpsError::InvalidStructure(format!(
            "optimize quality must be between 1 and 100, got {}",
            options.quality
        )));
    }
    Ok(())
}

fn copy_original_if_needed(input: &Path, output: &Path) -> Result<()> {
    if same_path(input, output) {
        return Ok(());
    }
    fs::copy(input, output)?;
    Ok(())
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn compress_uncompressed_streams(doc: &mut Document) {
    for object in doc.objects.values_mut() {
        if let Object::Stream(stream) = object {
            if !stream.allows_compression {
                continue;
            }
            if stream.dict.has_type(b"Metadata") {
                continue;
            }
            if stream.dict.get(b"Filter").is_err() {
                let _ = stream.compress();
            }
        }
    }
}

fn apply_smask_update(stream: &mut Stream, bytes: Vec<u8>, width: u32, height: u32) {
    stream.content = bytes;
    stream
        .dict
        .set("Filter", Object::Name(b"FlateDecode".to_vec()));
    stream.dict.set("Width", Object::Integer(i64::from(width)));
    stream
        .dict
        .set("Height", Object::Integer(i64::from(height)));
    stream
        .dict
        .set("Length", Object::Integer(stream.content.len() as i64));
    stream.dict.remove(b"DecodeParms");
}

// ---------------------------------------------------------------------------
// Phase 1: Recursive CTM traversal & effective DPI collection
// ---------------------------------------------------------------------------

/// 2D affine transformation matrix `[a b c d e f]` in PDF row-vector convention:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Debug, Clone, Copy)]
struct Matrix {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
}

impl Matrix {
    fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    fn scale(s: f64) -> Self {
        Self {
            a: s,
            b: 0.0,
            c: 0.0,
            d: s,
            e: 0.0,
            f: 0.0,
        }
    }

    /// Concatenate `self * other` (used for `cm` and Form `/Matrix`: `M_op * CTM`).
    fn concat(self, other: Self) -> Self {
        Self {
            a: self.a * other.a + self.b * other.c,
            b: self.a * other.b + self.b * other.d,
            c: self.c * other.a + self.d * other.c,
            d: self.c * other.b + self.d * other.d,
            e: self.e * other.a + self.f * other.c + other.e,
            f: self.e * other.b + self.f * other.d + other.f,
        }
    }

    /// Length of the transformed unit X and Y basis vectors (drawn width & height
    /// in PDF points for a unit-square Image XObject).
    fn drawn_size_pt(self) -> (f64, f64) {
        (self.a.hypot(self.b), self.c.hypot(self.d))
    }
}

/// Minimum effective resolution (in DPI) observed along the X and Y axes
/// across all drawn placements of an Image XObject.
///
/// Keeping the minimum across placements ensures a shared image is never
/// downscaled below the target resolution at its largest placement. Tracking
/// X and Y separately ensures stretched images are only downscaled along axes
/// that exceed the target resolution.
#[derive(Debug, Clone, Copy)]
struct EffectiveDpi {
    x: f64,
    y: f64,
}

struct TraversalState<'a> {
    doc: &'a Document,
    dpi_map: HashMap<ObjectId, EffectiveDpi>,
    visited_forms: HashSet<ObjectId>,
    form_invocations: usize,
}

fn collect_image_effective_dpi(doc: &Document) -> HashMap<ObjectId, EffectiveDpi> {
    let mut state = TraversalState {
        doc,
        dpi_map: HashMap::new(),
        visited_forms: HashSet::new(),
        form_invocations: 0,
    };

    for page_id in doc.page_iter() {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let user_unit = page_dict
            .get(b"UserUnit")
            .ok()
            .and_then(|o| resolve_f64(doc, o))
            .filter(|&u| u.is_finite() && u > 0.0)
            .unwrap_or(1.0);
        let resources = resolve_page_resources(doc, page_id);
        let content_bytes = collect_page_contents(doc, page_dict);
        if content_bytes.is_empty() {
            continue;
        }
        state.walk_content_stream(
            &content_bytes,
            resources.as_ref(),
            Matrix::scale(user_unit),
            0,
        );
    }

    state.dpi_map
}

impl<'a> TraversalState<'a> {
    fn walk_content_stream(
        &mut self,
        bytes: &[u8],
        resources: Option<&Dictionary>,
        initial_ctm: Matrix,
        form_depth: usize,
    ) {
        let stripped = strip_comments(bytes);
        let Ok(content) = Content::decode(&stripped) else {
            return;
        };
        let mut ctm = initial_ctm;
        let mut stack: Vec<Matrix> = Vec::new();

        for op in &content.operations {
            match op.operator.as_str() {
                "q" => {
                    if stack.len() < MAX_GSTATE_DEPTH {
                        stack.push(ctm);
                    }
                }
                "Q" => {
                    if let Some(prev) = stack.pop() {
                        ctm = prev;
                    }
                }
                "cm" if op.operands.len() == 6 => {
                    if let Some(m) = operands_to_matrix(&op.operands) {
                        ctm = m.concat(ctm);
                    }
                }
                "Do" if op.operands.len() == 1 => {
                    let Ok(name) = op.operands[0].as_name() else {
                        continue;
                    };
                    let Some(res) = resources else {
                        continue;
                    };
                    let Some(xobj_id) = lookup_xobject_id(self.doc, res, name) else {
                        continue;
                    };
                    self.visit_xobject(xobj_id, ctm, resources, form_depth);
                }
                _ => {}
            }
        }
    }

    fn visit_xobject(
        &mut self,
        xobj_id: ObjectId,
        ctm: Matrix,
        parent_resources: Option<&Dictionary>,
        form_depth: usize,
    ) {
        let Some(stream) = get_stream(self.doc, xobj_id) else {
            return;
        };
        let subtype = stream
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| resolve_object(self.doc, o))
            .and_then(|o| o.as_name().ok());

        match subtype {
            Some(b"Image") => {
                let Some(w) = dict_u32(self.doc, &stream.dict, b"Width") else {
                    return;
                };
                let Some(h) = dict_u32(self.doc, &stream.dict, b"Height") else {
                    return;
                };
                if w == 0 || h == 0 {
                    return;
                }
                let (draw_w_pt, draw_h_pt) = ctm.drawn_size_pt();
                if draw_w_pt <= 1e-6 || draw_h_pt <= 1e-6 {
                    return;
                }
                let x_dpi = f64::from(w) * 72.0 / draw_w_pt;
                let y_dpi = f64::from(h) * 72.0 / draw_h_pt;
                if x_dpi.is_finite() && x_dpi > 0.0 && y_dpi.is_finite() && y_dpi > 0.0 {
                    self.dpi_map
                        .entry(xobj_id)
                        .and_modify(|prev| {
                            prev.x = prev.x.min(x_dpi);
                            prev.y = prev.y.min(y_dpi);
                        })
                        .or_insert(EffectiveDpi { x: x_dpi, y: y_dpi });
                }
            }
            Some(b"Form") => {
                if form_depth >= MAX_FORM_DEPTH
                    || self.form_invocations >= MAX_FORM_INVOCATIONS
                    || !self.visited_forms.insert(xobj_id)
                {
                    return;
                }
                self.form_invocations += 1;

                let form_matrix = stream
                    .dict
                    .get(b"Matrix")
                    .ok()
                    .and_then(|o| resolve_object(self.doc, o))
                    .and_then(|o| o.as_array().ok())
                    .and_then(|arr| operands_to_matrix(arr))
                    .unwrap_or_else(Matrix::identity);
                let form_ctm = form_matrix.concat(ctm);

                let own_res = stream
                    .dict
                    .get(b"Resources")
                    .ok()
                    .and_then(|o| resolve_dict(self.doc, o));
                let active_res = own_res.or(parent_resources);

                if let Ok(decoded) = decode_pdf_stream(self.doc, stream) {
                    self.walk_content_stream(&decoded, active_res, form_ctm, form_depth + 1);
                }

                self.visited_forms.remove(&xobj_id);
            }
            _ => {}
        }
    }
}

fn operands_to_matrix(operands: &[Object]) -> Option<Matrix> {
    if operands.len() != 6 {
        return None;
    }
    let vals: [f64; 6] = [
        object_as_f64(&operands[0])?,
        object_as_f64(&operands[1])?,
        object_as_f64(&operands[2])?,
        object_as_f64(&operands[3])?,
        object_as_f64(&operands[4])?,
        object_as_f64(&operands[5])?,
    ];
    if vals.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some(Matrix {
        a: vals[0],
        b: vals[1],
        c: vals[2],
        d: vals[3],
        e: vals[4],
        f: vals[5],
    })
}

fn resolve_page_resources(doc: &Document, page_id: ObjectId) -> Option<Dictionary> {
    let mut current_id = page_id;
    for _ in 0..MAX_PARENT_DEPTH {
        let dict = doc.get_dictionary(current_id).ok()?;
        if let Ok(res_obj) = dict.get(b"Resources") {
            if let Some(res_dict) = resolve_dict(doc, res_obj) {
                return Some(res_dict.clone());
            }
        }
        match dict.get(b"Parent").ok() {
            Some(Object::Reference(parent_id)) => current_id = *parent_id,
            _ => break,
        }
    }
    None
}

fn lookup_xobject_id(doc: &Document, resources: &Dictionary, name: &[u8]) -> Option<ObjectId> {
    let xobjects = resources
        .get(b"XObject")
        .ok()
        .and_then(|o| resolve_dict(doc, o))?;
    match xobjects.get(name).ok()? {
        Object::Reference(id) => Some(*id),
        _ => None,
    }
}

fn collect_page_contents(doc: &Document, page_dict: &Dictionary) -> Vec<u8> {
    let Ok(contents) = page_dict.get(b"Contents") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match contents {
        Object::Reference(id) => {
            if let Ok(obj) = doc.get_object(*id) {
                append_content_object(doc, obj, &mut out);
            }
        }
        other => append_content_object(doc, other, &mut out),
    }
    out
}

fn append_content_object(doc: &Document, obj: &Object, out: &mut Vec<u8>) {
    match obj {
        Object::Stream(stream) => {
            if let Ok(decoded) = decode_pdf_stream(doc, stream) {
                if !out.is_empty() {
                    out.push(b'\n');
                }
                out.extend_from_slice(&decoded);
            }
        }
        Object::Array(items) => {
            for item in items {
                if let Some(Object::Stream(stream)) = resolve_object(doc, item) {
                    if let Ok(decoded) = decode_pdf_stream(doc, stream) {
                        if !out.is_empty() {
                            out.push(b'\n');
                        }
                        out.extend_from_slice(&decoded);
                    }
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Phase 1b & 2: Image classification, decode, resize & JPEG encode
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImageColorSpace {
    Gray,
    Rgb,
    Cmyk,
}

impl ImageColorSpace {
    fn channels(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
        }
    }
}

#[derive(Debug, Clone)]
struct StreamDecodeSpec<'a> {
    content: &'a [u8],
    filters: Vec<Vec<u8>>,
    decode_parms: Vec<Option<Dictionary>>,
}

#[derive(Debug, Clone)]
enum ImageSourceData<'a> {
    /// Raw JPEG bitstream borrowed from the loaded document.
    Jpeg(&'a [u8]),
    /// `[/FlateDecode, /DCTDecode]` stream to inflate inside Phase 2.
    FlateJpeg {
        content: &'a [u8],
        flate_parms: Option<Dictionary>,
    },
    /// Flate or uncompressed 8-bit image stream to decode inside Phase 2.
    EncodedRaw(StreamDecodeSpec<'a>),
}

#[derive(Debug, Clone)]
struct SmaskJob<'a> {
    id: ObjectId,
    width: u32,
    height: u32,
    old_len: usize,
    source: StreamDecodeSpec<'a>,
    clone_object: bool,
}

#[derive(Debug, Clone)]
struct OptimizationJob<'a> {
    id: ObjectId,
    width: u32,
    height: u32,
    new_width: u32,
    new_height: u32,
    old_len: usize,
    color_space: ImageColorSpace,
    source: ImageSourceData<'a>,
    smask: Option<SmaskJob<'a>>,
}

struct SmaskUpdate {
    id: ObjectId,
    bytes: Vec<u8>,
    clone_object: bool,
}

struct OptimizedImage {
    jpeg_bytes: Vec<u8>,
    new_width: u32,
    new_height: u32,
    smask: Option<SmaskUpdate>,
}

fn prepare_job<'a>(
    doc: &'a Document,
    img_id: ObjectId,
    eff_dpi: EffectiveDpi,
    options: &OptimizeOptions,
    smask_refcount: &HashMap<ObjectId, usize>,
) -> std::result::Result<OptimizationJob<'a>, &'static str> {
    let stream = get_stream(doc, img_id).ok_or("missing_stream")?;
    let dict = &stream.dict;

    // Skip ImageMask
    if dict
        .get(b"ImageMask")
        .ok()
        .and_then(|o| resolve_object(doc, o))
        .and_then(|o| o.as_bool().ok())
        .unwrap_or(false)
    {
        return Err("image_mask");
    }

    // Skip non-8-bit images (including 1-bit bi-level scans)
    let bpc = dict_u32(doc, dict, b"BitsPerComponent").unwrap_or(8);
    if bpc != 8 {
        return Err("bpc_unsupported");
    }

    let width = dict_u32(doc, dict, b"Width").ok_or("invalid_dimensions")?;
    let height = dict_u32(doc, dict, b"Height").ok_or("invalid_dimensions")?;
    if width == 0 || height == 0 {
        return Err("invalid_dimensions");
    }

    // Filter classification
    let filters = resolve_filters(doc, stream).ok_or("unsupported_filter")?;
    for f in &filters {
        match f.as_slice() {
            b"CCITTFaxDecode" => return Err("ccitt"),
            b"JBIG2Decode" => return Err("jbig2"),
            b"JPXDecode" => return Err("jpx"),
            _ => {}
        }
    }

    let is_jpeg = matches!(
        filters.as_slice(),
        [f] if f == b"DCTDecode"
    ) || matches!(
        filters.as_slice(),
        [f1, f2] if f1 == b"FlateDecode" && f2 == b"DCTDecode"
    );
    let is_flate_or_raw = filters.is_empty()
        || matches!(
            filters.as_slice(),
            [f] if f == b"FlateDecode"
        );

    if !is_jpeg && !is_flate_or_raw {
        return Err("unsupported_filter");
    }

    // Skip DCT streams whose /DecodeParms sets /ColorTransform (e.g. ColorTransform 0
    // on raw RGB JPEGs without an Adobe APP14 marker), since zune-jpeg does not
    // apply PDF's external ColorTransform override and we remove /DecodeParms.
    if is_jpeg {
        let dct_idx = filters.len() - 1;
        if let Some(dct_parms) = resolve_decode_parms_at(doc, stream, dct_idx) {
            if dct_parms.has(b"ColorTransform") {
                return Err("dct_color_transform");
            }
        }
    }

    // ColorSpace classification (never mutating /ColorSpace)
    let color_space = classify_colorspace(doc, dict)?;

    let old_len = stream.content.len();
    let target = f64::from(options.dpi);
    let max_axis_dpi = eff_dpi.x.max(eff_dpi.y);

    // Hysteresis and Flate->JPEG eligibility
    let need_resize = if is_jpeg {
        if max_axis_dpi <= target * JPEG_HYSTERESIS_FACTOR {
            return Err("already_compressed_within_hysteresis");
        }
        true
    } else {
        let heavy_flate = old_len > HEAVY_FLATE_THRESHOLD_BYTES
            && matches!(color_space, ImageColorSpace::Rgb | ImageColorSpace::Gray);
        let resize_needed = max_axis_dpi > target * JPEG_HYSTERESIS_FACTOR
            || (heavy_flate && max_axis_dpi > target);
        if !resize_needed && !heavy_flate {
            return Err("already_small_within_dpi");
        }
        resize_needed
    };

    let (new_width, new_height) = if need_resize {
        let scale_x = (target / eff_dpi.x).min(1.0);
        let scale_y = (target / eff_dpi.y).min(1.0);
        let nw = ((f64::from(width) * scale_x).round() as u32).clamp(1, width);
        let nh = ((f64::from(height) * scale_y).round() as u32).clamp(1, height);
        (nw, nh)
    } else {
        (width, height)
    };

    // JPEG dimensions must fit in u16.
    if u16::try_from(new_width).is_err() || u16::try_from(new_height).is_err() {
        return Err("dimensions_exceed_jpeg_limit");
    }

    let will_resize = new_width < width || new_height < height;

    // Skip explicit /Mask when resizing (or when converting lossless to lossy JPEG,
    // which would break color-key masks).
    if dict.has(b"Mask") && (will_resize || is_flate_or_raw) {
        return Err("explicit_mask");
    }

    // Validate expected pixel buffer size up front so overflow fails fast.
    (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(color_space.channels()))
        .ok_or("dimension_overflow")?;

    // If resizing and image has /SMask, prepare a lazy SMask decode/resize job.
    // If SMask metadata is invalid or decoding fails in Phase 2, skip the parent.
    let smask = if will_resize && dict.has(b"SMask") {
        Some(prepare_smask_job(doc, dict, smask_refcount)?)
    } else {
        None
    };

    // Keep only compressed bytes + decode metadata; actual decompression runs in
    // Phase 2 so peak memory stays bounded by the worker pool.
    let source = if is_jpeg {
        if filters.len() == 1 {
            ImageSourceData::Jpeg(&stream.content)
        } else {
            ImageSourceData::FlateJpeg {
                content: &stream.content,
                flate_parms: resolve_decode_parms_at(doc, stream, 0),
            }
        }
    } else {
        ImageSourceData::EncodedRaw(build_stream_decode_spec(doc, stream, filters))
    };

    Ok(OptimizationJob {
        id: img_id,
        width,
        height,
        new_width,
        new_height,
        old_len,
        color_space,
        source,
        smask,
    })
}

fn prepare_smask_job<'a>(
    doc: &'a Document,
    parent_dict: &Dictionary,
    smask_refcount: &HashMap<ObjectId, usize>,
) -> std::result::Result<SmaskJob<'a>, &'static str> {
    let Object::Reference(smask_id) = parent_dict.get(b"SMask").map_err(|_| "smask_invalid")?
    else {
        return Err("smask_not_indirect");
    };
    let smask_stream = get_stream(doc, *smask_id).ok_or("smask_missing")?;
    let smask_dict = &smask_stream.dict;

    let sw = dict_u32(doc, smask_dict, b"Width").ok_or("smask_invalid_dimensions")?;
    let sh = dict_u32(doc, smask_dict, b"Height").ok_or("smask_invalid_dimensions")?;
    let sbpc = dict_u32(doc, smask_dict, b"BitsPerComponent").unwrap_or(8);
    if sw == 0 || sh == 0 || sbpc != 8 {
        return Err("smask_unsupported_format");
    }

    // SMask must be 1-channel DeviceGray (or omitted).
    if let Ok(cs) = smask_dict.get(b"ColorSpace") {
        let resolved = resolve_object(doc, cs).ok_or("smask_unsupported_colorspace")?;
        if resolved.as_name().ok() != Some(b"DeviceGray") {
            return Err("smask_unsupported_colorspace");
        }
    }

    (sw as usize)
        .checked_mul(sh as usize)
        .ok_or("smask_dimension_overflow")?;
    let filters = resolve_filters(doc, smask_stream).ok_or("smask_decode_error")?;
    let source = build_stream_decode_spec(doc, smask_stream, filters);

    let clone_object = smask_refcount.get(smask_id).copied().unwrap_or(0) > 1;

    Ok(SmaskJob {
        id: *smask_id,
        width: sw,
        height: sh,
        old_len: smask_stream.content.len(),
        source,
        clone_object,
    })
}

fn classify_colorspace(
    doc: &Document,
    dict: &Dictionary,
) -> std::result::Result<ImageColorSpace, &'static str> {
    let cs_obj = dict
        .get(b"ColorSpace")
        .ok()
        .and_then(|o| resolve_object(doc, o))
        .ok_or("missing_colorspace")?;

    match cs_obj {
        Object::Name(name) => match name.as_slice() {
            b"DeviceRGB" => Ok(ImageColorSpace::Rgb),
            b"DeviceGray" => Ok(ImageColorSpace::Gray),
            b"DeviceCMYK" => Ok(ImageColorSpace::Cmyk),
            _ => Err("unsupported_colorspace"),
        },
        Object::Array(arr) => {
            let kind = arr
                .first()
                .and_then(|o| resolve_object(doc, o))
                .and_then(|o| o.as_name().ok())
                .ok_or("unsupported_colorspace")?;
            match kind {
                b"ICCBased" => {
                    let icc_stream = arr
                        .get(1)
                        .and_then(|o| resolve_object(doc, o))
                        .and_then(|o| o.as_stream().ok())
                        .ok_or("invalid_iccbased")?;
                    let n = dict_u32(doc, &icc_stream.dict, b"N").ok_or("invalid_iccbased")?;
                    match n {
                        1 => Ok(ImageColorSpace::Gray),
                        3 => Ok(ImageColorSpace::Rgb),
                        4 => Ok(ImageColorSpace::Cmyk),
                        _ => Err("unsupported_colorspace"),
                    }
                }
                b"Indexed" => Err("indexed"),
                b"DeviceN" => Err("devicen"),
                b"Separation" => Err("separation"),
                _ => Err("unsupported_colorspace"),
            }
        }
        _ => Err("unsupported_colorspace"),
    }
}

fn run_job(
    job: OptimizationJob<'_>,
    quality: u8,
) -> std::result::Result<OptimizedImage, &'static str> {
    let (pixels, encode_color_type) = match job.source {
        ImageSourceData::Jpeg(jpeg_bytes) => {
            decode_jpeg(jpeg_bytes, job.width, job.height, job.color_space)?
        }
        ImageSourceData::FlateJpeg {
            content,
            flate_parms,
        } => {
            let inflated = decode_filter(b"FlateDecode", content, flate_parms.as_ref())
                .map_err(|_| "flate_dct_decode_error")?;
            decode_jpeg(&inflated, job.width, job.height, job.color_space)?
        }
        ImageSourceData::EncodedRaw(spec) => {
            let mut raw = decode_stream_spec(&spec).map_err(|_| "stream_decode_error")?;
            let expected = (job.width as usize)
                .checked_mul(job.height as usize)
                .and_then(|px| px.checked_mul(job.color_space.channels()))
                .ok_or("dimension_overflow")?;
            if raw.len() < expected {
                return Err("truncated_pixel_data");
            }
            raw.truncate(expected);
            let color_type = match job.color_space {
                ImageColorSpace::Gray => ColorType::Luma,
                ImageColorSpace::Rgb => ColorType::Rgb,
                ImageColorSpace::Cmyk => ColorType::Cmyk,
            };
            (raw, color_type)
        }
    };

    let mut resized_pixels = if job.new_width != job.width || job.new_height != job.height {
        resize_pixels(
            pixels,
            job.width,
            job.height,
            job.new_width,
            job.new_height,
            job.color_space.channels(),
        )?
    } else {
        pixels
    };

    // `jpeg-encoder`'s `ColorType::Cmyk` writes `255 - sample` per channel into
    // the JPEG stream (unlike `ColorType::Ycck`, which writes samples verbatim).
    // Both `zune-jpeg` (`ZuneColorSpace::CMYK`) and PDF Flate/raw CMYK streams
    // give us raw stored channel values matching the PDF's `/Decode` array, so
    // pre-invert before encoding to preserve exact sample values without flipping
    // colors.
    if encode_color_type == ColorType::Cmyk {
        for byte in &mut resized_pixels {
            *byte = 255 - *byte;
        }
    }

    let jpeg_bytes = encode_jpeg(
        &resized_pixels,
        job.new_width as u16,
        job.new_height as u16,
        encode_color_type,
        quality,
    )?;

    let (smask_update, old_smask_len, new_smask_len) = if let Some(smask) = job.smask {
        let mut smask_raw = decode_stream_spec(&smask.source).map_err(|_| "smask_decode_error")?;
        let expected = (smask.width as usize)
            .checked_mul(smask.height as usize)
            .ok_or("smask_dimension_overflow")?;
        if smask_raw.len() < expected {
            return Err("smask_truncated");
        }
        smask_raw.truncate(expected);

        let resized_smask = resize_pixels(
            smask_raw,
            smask.width,
            smask.height,
            job.new_width,
            job.new_height,
            1,
        )?;
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(&resized_smask)
            .map_err(|_| "smask_compress_error")?;
        let compressed = encoder.finish().map_err(|_| "smask_compress_error")?;
        let new_len = compressed.len();
        // If we have to clone a shared SMask into a new object, the original
        // SMask stays in the PDF so its old size is not reclaimed.
        let old_len = if smask.clone_object { 0 } else { smask.old_len };
        (
            Some(SmaskUpdate {
                id: smask.id,
                bytes: compressed,
                clone_object: smask.clone_object,
            }),
            old_len,
            new_len,
        )
    } else {
        (None, 0, 0)
    };

    // Per-image size guard: only replace if strictly smaller.
    let old_total = job.old_len.saturating_add(old_smask_len);
    let new_total = jpeg_bytes.len().saturating_add(new_smask_len);
    if new_total >= old_total {
        return Err("size_guard");
    }

    Ok(OptimizedImage {
        jpeg_bytes,
        new_width: job.new_width,
        new_height: job.new_height,
        smask: smask_update,
    })
}

fn decode_jpeg(
    bytes: &[u8],
    expected_w: u32,
    expected_h: u32,
    cs: ImageColorSpace,
) -> std::result::Result<(Vec<u8>, ColorType), &'static str> {
    catch_unwind(AssertUnwindSafe(|| {
        decode_jpeg_inner(bytes, expected_w, expected_h, cs)
    }))
    .unwrap_or(Err("jpeg_decode_panic"))
}

fn decode_jpeg_inner(
    bytes: &[u8],
    expected_w: u32,
    expected_h: u32,
    cs: ImageColorSpace,
) -> std::result::Result<(Vec<u8>, ColorType), &'static str> {
    let mut probe = JpegDecoder::new(ZCursor::new(bytes));
    probe.decode_headers().map_err(|_| "jpeg_decode_error")?;
    let info = probe.info().ok_or("jpeg_decode_error")?;
    if u32::from(info.width) != expected_w || u32::from(info.height) != expected_h {
        return Err("jpeg_dimension_mismatch");
    }
    let input_cs = probe.input_colorspace().ok_or("jpeg_decode_error")?;

    let (zune_out_cs, encode_color_type) = match cs {
        ImageColorSpace::Gray => (ZuneColorSpace::Luma, ColorType::Luma),
        ImageColorSpace::Rgb => (ZuneColorSpace::RGB, ColorType::Rgb),
        ImageColorSpace::Cmyk => match input_cs {
            // Keep YCCK in native YCCK planes so Adobe APP14 transform=2 and
            // /Decode [1 0 1 0 1 0 1 0] are preserved without color-space drift.
            ZuneColorSpace::YCCK => (ZuneColorSpace::YCCK, ColorType::Ycck),
            ZuneColorSpace::CMYK => (ZuneColorSpace::CMYK, ColorType::Cmyk),
            _ => return Err("jpeg_cmyk_colorspace_mismatch"),
        },
    };

    let options = DecoderOptions::default().jpeg_set_out_colorspace(zune_out_cs);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    let pixels = decoder.decode().map_err(|_| "jpeg_decode_error")?;
    let expected_len = (expected_w as usize)
        .checked_mul(expected_h as usize)
        .and_then(|px| px.checked_mul(cs.channels()))
        .ok_or("dimension_overflow")?;
    if pixels.len() < expected_len {
        return Err("jpeg_truncated");
    }
    Ok((pixels[..expected_len].to_vec(), encode_color_type))
}

fn resize_pixels(
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    new_width: u32,
    new_height: u32,
    channels: usize,
) -> std::result::Result<Vec<u8>, &'static str> {
    match channels {
        1 => {
            let img = GrayImage::from_raw(width, height, pixels).ok_or("image_buffer_error")?;
            Ok(resize(&img, new_width, new_height, FilterType::Lanczos3).into_raw())
        }
        3 => {
            let img = RgbImage::from_raw(width, height, pixels).ok_or("image_buffer_error")?;
            Ok(resize(&img, new_width, new_height, FilterType::Lanczos3).into_raw())
        }
        4 => {
            // `image::imageops::resize` filters all 4 channels independently
            // without alpha premultiplication, so RgbaImage safely resizes
            // 4-channel CMYK/YCCK buffers.
            let img = RgbaImage::from_raw(width, height, pixels).ok_or("image_buffer_error")?;
            Ok(resize(&img, new_width, new_height, FilterType::Lanczos3).into_raw())
        }
        _ => Err("unsupported_channel_count"),
    }
}

fn encode_jpeg(
    pixels: &[u8],
    width: u16,
    height: u16,
    color_type: ColorType,
    quality: u8,
) -> std::result::Result<Vec<u8>, &'static str> {
    let mut buf = Vec::new();
    let mut encoder = Encoder::new(&mut buf, quality);
    if matches!(color_type, ColorType::Cmyk | ColorType::Ycck) {
        // Use 4:4:4 interleaved baseline for 4-channel CMYK/YCCK streams:
        // `jpeg-encoder` switches to multi-scan non-interleaved output when
        // optimized Huffman tables are enabled, which triggers IDCT panics
        // and edge-padding drift in `zune-jpeg` 0.5.15 for CMYK.
        encoder.set_sampling_factor(SamplingFactor::F_1_1);
    } else {
        encoder.set_optimized_huffman_tables(true);
    }
    encoder
        .encode(pixels, width, height, color_type)
        .map_err(|_| "jpeg_encode_error")?;
    Ok(buf)
}

// ---------------------------------------------------------------------------
// PDF object & stream helpers
// ---------------------------------------------------------------------------

fn resolve_object<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Object> {
    let mut current = obj;
    for _ in 0..16 {
        match current {
            Object::Reference(id) => current = doc.get_object(*id).ok()?,
            other => return Some(other),
        }
    }
    None
}

fn resolve_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    resolve_object(doc, obj)?.as_dict().ok()
}

fn get_stream(doc: &Document, id: ObjectId) -> Option<&Stream> {
    doc.get_object(id).ok()?.as_stream().ok()
}

fn get_stream_mut(doc: &mut Document, id: ObjectId) -> Option<&mut Stream> {
    doc.objects.get_mut(&id)?.as_stream_mut().ok()
}

fn object_as_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Integer(v) => Some(*v as f64),
        Object::Real(v) => Some(f64::from(*v)),
        _ => None,
    }
}

fn resolve_f64(doc: &Document, obj: &Object) -> Option<f64> {
    object_as_f64(resolve_object(doc, obj)?)
}

fn dict_u32(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<u32> {
    let val = resolve_object(doc, dict.get(key).ok()?)?.as_i64().ok()?;
    u32::try_from(val).ok()
}

fn resolve_filters(doc: &Document, stream: &Stream) -> Option<Vec<Vec<u8>>> {
    let Ok(filter_obj) = stream.dict.get(b"Filter") else {
        return Some(Vec::new());
    };
    let resolved = resolve_object(doc, filter_obj)?;
    match resolved {
        Object::Name(name) => Some(vec![canonical_filter_name(name).to_vec()]),
        Object::Array(items) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let Object::Name(name) = resolve_object(doc, item)? else {
                    return None;
                };
                names.push(canonical_filter_name(name).to_vec());
            }
            Some(names)
        }
        _ => None,
    }
}

fn resolve_decode_parms_at(doc: &Document, stream: &Stream, index: usize) -> Option<Dictionary> {
    let parms = resolve_object(doc, stream.dict.get(b"DecodeParms").ok()?)?;
    match parms {
        Object::Dictionary(dict) => Some(dict.clone()),
        Object::Array(items) => items
            .get(index)
            .and_then(|item| resolve_object(doc, item))
            .and_then(|o| o.as_dict().ok())
            .cloned(),
        _ => None,
    }
}

fn build_stream_decode_spec<'a>(
    doc: &Document,
    stream: &'a Stream,
    filters: Vec<Vec<u8>>,
) -> StreamDecodeSpec<'a> {
    let decode_parms = (0..filters.len())
        .map(|index| resolve_decode_parms_at(doc, stream, index))
        .collect();
    StreamDecodeSpec {
        content: &stream.content,
        filters,
        decode_parms,
    }
}

fn decode_stream_spec(spec: &StreamDecodeSpec<'_>) -> lopdf::Result<Vec<u8>> {
    if spec.filters.is_empty() {
        return Ok(spec.content.to_vec());
    }
    let mut output = spec.content.to_vec();
    for (filter, params) in spec.filters.iter().zip(spec.decode_parms.iter()) {
        output = decode_filter(filter, &output, params.as_ref())?;
    }
    Ok(output)
}

fn decode_pdf_stream(doc: &Document, stream: &Stream) -> lopdf::Result<Vec<u8>> {
    let Some(filters) = resolve_filters(doc, stream) else {
        return Err(lopdf::Error::Unimplemented("decompression algorithms"));
    };
    let spec = build_stream_decode_spec(doc, stream, filters);
    decode_stream_spec(&spec)
}
