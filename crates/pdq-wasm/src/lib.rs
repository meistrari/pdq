use wasm_bindgen::prelude::*;

#[wasm_bindgen(typescript_custom_section)]
const TS_TYPES: &'static str = r#"
export interface PageDimensions {
  width: number;
  height: number;
  rotation: number;
}

export interface RenderedPage {
  page: number;
  width: number;
  height: number;
  png: Uint8Array;
}

export interface PdfBytesOutput {
  index: number;
  pdf: Uint8Array;
}

export interface MergeInput {
  pdf: Uint8Array;
  ranges?: string[];
}

export interface OptimizeReport {
  inputBytes: number;
  outputBytes: number;
  savedBytes: number;
  savedPercent: number;
  imagesTotal: number;
  imagesOptimized: number;
  imagesSkipped: number;
  smasksResized: number;
  keptOriginal: boolean;
  skippedReasons: Record<string, number>;
}

export interface OptimizeOutput {
  pdf: Uint8Array;
  report: OptimizeReport;
}
"#;

fn map_error(err: pdq::PdfOpsError) -> JsValue {
    JsValue::from_str(&err.to_string())
}

fn parse_pages(raw: Option<String>) -> pdq::Result<Option<pdq::PageRangeGroup>> {
    raw.map(pdq::PageRangeGroup::parse)
        .transpose()
        .map_err(pdq::PdfOpsError::from)
}

fn uint8_array(bytes: &[u8]) -> js_sys::Uint8Array {
    js_sys::Uint8Array::from(bytes)
}

fn set_prop(object: &js_sys::Object, key: &str, value: &JsValue) -> Result<(), JsValue> {
    js_sys::Reflect::set(object, &JsValue::from_str(key), value).map(|_| ())
}

fn parse_ranges(raw: &[String]) -> pdq::Result<Vec<pdq::PageRangeGroup>> {
    raw.iter()
        .map(|range| pdq::PageRangeGroup::parse(range.as_str()))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(pdq::PdfOpsError::from)
}

fn js_string_array(array: &js_sys::Array) -> Result<Vec<String>, JsValue> {
    array
        .iter()
        .map(|value| {
            value
                .as_string()
                .ok_or_else(|| JsValue::from_str("expected an array of strings"))
        })
        .collect()
}

fn page_dimensions_to_object(dim: pdq::PageDimensions) -> Result<js_sys::Object, JsValue> {
    let object = js_sys::Object::new();
    set_prop(&object, "width", &JsValue::from_f64(dim.width as f64))?;
    set_prop(&object, "height", &JsValue::from_f64(dim.height as f64))?;
    set_prop(&object, "rotation", &JsValue::from_f64(dim.rotation as f64))?;
    Ok(object)
}

fn rendered_page_to_object(page: pdq::RenderedPage) -> Result<js_sys::Object, JsValue> {
    let object = js_sys::Object::new();
    set_prop(&object, "page", &JsValue::from_f64(page.page as f64))?;
    set_prop(&object, "width", &JsValue::from_f64(page.width as f64))?;
    set_prop(&object, "height", &JsValue::from_f64(page.height as f64))?;
    set_prop(&object, "png", &uint8_array(&page.png))?;
    Ok(object)
}

fn pdf_bytes_output_to_object(output: pdq::PdfBytesOutput) -> Result<js_sys::Object, JsValue> {
    let object = js_sys::Object::new();
    set_prop(&object, "index", &JsValue::from_f64(output.index as f64))?;
    set_prop(&object, "pdf", &uint8_array(&output.pdf))?;
    Ok(object)
}

fn optimize_report_to_object(report: &pdq::OptimizeReport) -> Result<js_sys::Object, JsValue> {
    let skipped_reasons = js_sys::Object::new();
    for (reason, &count) in &report.skipped_reasons {
        set_prop(&skipped_reasons, reason, &JsValue::from_f64(count as f64))?;
    }

    let object = js_sys::Object::new();
    set_prop(
        &object,
        "inputBytes",
        &JsValue::from_f64(report.input_bytes as f64),
    )?;
    set_prop(
        &object,
        "outputBytes",
        &JsValue::from_f64(report.output_bytes as f64),
    )?;
    set_prop(
        &object,
        "savedBytes",
        &JsValue::from_f64(report.saved_bytes() as f64),
    )?;
    set_prop(
        &object,
        "savedPercent",
        &JsValue::from_f64(report.saved_percent()),
    )?;
    set_prop(
        &object,
        "imagesTotal",
        &JsValue::from_f64(report.images_total as f64),
    )?;
    set_prop(
        &object,
        "imagesOptimized",
        &JsValue::from_f64(report.images_optimized as f64),
    )?;
    set_prop(
        &object,
        "imagesSkipped",
        &JsValue::from_f64(report.images_skipped as f64),
    )?;
    set_prop(
        &object,
        "smasksResized",
        &JsValue::from_f64(report.smasks_resized as f64),
    )?;
    set_prop(
        &object,
        "keptOriginal",
        &JsValue::from_bool(report.kept_original),
    )?;
    set_prop(&object, "skippedReasons", &skipped_reasons)?;
    Ok(object)
}

fn optimize_output_to_object(output: pdq::OptimizeBytesOutput) -> Result<js_sys::Object, JsValue> {
    let object = js_sys::Object::new();
    set_prop(&object, "pdf", &uint8_array(&output.pdf))?;
    let report = optimize_report_to_object(&output.report)?;
    set_prop(&object, "report", &report)?;
    Ok(object)
}

#[wasm_bindgen(js_name = version)]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[wasm_bindgen(js_name = pageCount)]
pub fn page_count(
    input: &[u8],
    strict: Option<bool>,
    password: Option<String>,
) -> Result<usize, JsValue> {
    let password = password.as_deref();
    if strict.unwrap_or(false) {
        pdq::page_count_from_bytes_with_password(input, password).map_err(map_error)
    } else {
        pdq::page_count_fast_from_bytes_with_password(input, password).map_err(map_error)
    }
}

#[wasm_bindgen(js_name = pageDimensions, unchecked_return_type = "PageDimensions[]")]
pub fn page_dimensions(input: &[u8], password: Option<String>) -> Result<js_sys::Array, JsValue> {
    let dims = pdq::page_dimensions_from_bytes_with_password(input, password.as_deref())
        .map_err(map_error)?;
    let out = js_sys::Array::new();
    for dim in dims {
        out.push(&page_dimensions_to_object(dim)?.into());
    }
    Ok(out)
}

#[wasm_bindgen(js_name = readOutlineJson)]
pub fn read_outline_json(input: &[u8], password: Option<String>) -> Result<String, JsValue> {
    let outline = pdq::read_outline_from_bytes_with_password(input, password.as_deref())
        .map_err(map_error)?;
    Ok(pdq::outline_to_json(&outline))
}

#[wasm_bindgen(js_name = fingerprintPagesJson)]
pub fn fingerprint_pages_json(
    input: &[u8],
    pages: Option<String>,
    password: Option<String>,
) -> Result<String, JsValue> {
    let options = pdq::FingerprintOptions {
        pages: parse_pages(pages).map_err(map_error)?,
        password,
    };
    let fingerprints = pdq::fingerprint_pages_from_bytes(input, &options).map_err(map_error)?;
    Ok(pdq::fingerprints_to_json(&fingerprints))
}

#[wasm_bindgen(js_name = extractTextJson)]
pub fn extract_text_json(
    input: &[u8],
    pages: Option<String>,
    password: Option<String>,
    annotations: Option<bool>,
) -> Result<String, JsValue> {
    let options = pdq::ExtractTextOptions {
        pages: parse_pages(pages).map_err(map_error)?,
        password,
        annotations: annotations.unwrap_or(true),
    };
    let pages = pdq::extract_text_from_bytes(input, &options).map_err(map_error)?;
    Ok(pdq::text::pages_to_json(&pages))
}

#[wasm_bindgen(js_name = renderPages, unchecked_return_type = "RenderedPage[]")]
pub fn render_pages(
    input: &[u8],
    pages: Option<String>,
    dpi: Option<f32>,
) -> Result<js_sys::Array, JsValue> {
    let options = pdq::RenderOptions {
        dpi: dpi.unwrap_or(pdq::RenderOptions::default().dpi),
        pages: parse_pages(pages).map_err(map_error)?,
    };
    let rendered = pdq::render_pages_from_bytes(input, &options).map_err(map_error)?;

    let out = js_sys::Array::new();
    for page in rendered {
        out.push(&rendered_page_to_object(page)?.into());
    }
    Ok(out)
}

#[wasm_bindgen(js_name = split, unchecked_return_type = "PdfBytesOutput[]")]
pub fn split(
    input: &[u8],
    #[wasm_bindgen(unchecked_param_type = "string[]")] ranges: js_sys::Array,
    password: Option<String>,
) -> Result<js_sys::Array, JsValue> {
    let ranges = js_string_array(&ranges)?;
    let ranges = parse_ranges(&ranges).map_err(map_error)?;
    let outputs: Vec<pdq::SplitBytesOutput> = ranges
        .into_iter()
        .map(|range| pdq::SplitBytesOutput { range })
        .collect();

    let results = pdq::split_from_bytes_with_password(input, &outputs, password.as_deref())
        .map_err(map_error)?;

    let out = js_sys::Array::new();
    for result in results {
        out.push(&pdf_bytes_output_to_object(result)?.into());
    }
    Ok(out)
}

#[wasm_bindgen(js_name = splitPages, unchecked_return_type = "PdfBytesOutput[]")]
pub fn split_pages(
    input: &[u8],
    pages_per_file: usize,
    password: Option<String>,
) -> Result<js_sys::Array, JsValue> {
    let options = pdq::SplitPagesOptions {
        pages_per_file,
        password,
    };
    let results = pdq::split_pages_from_bytes(input, &options).map_err(map_error)?;

    let out = js_sys::Array::new();
    for result in results {
        out.push(&pdf_bytes_output_to_object(result)?.into());
    }
    Ok(out)
}

#[wasm_bindgen(js_name = merge)]
pub fn merge(
    #[wasm_bindgen(unchecked_param_type = "MergeInput[]")] inputs: js_sys::Array,
    password: Option<String>,
) -> Result<js_sys::Uint8Array, JsValue> {
    let mut merge_inputs = Vec::with_capacity(inputs.length() as usize);
    for value in inputs.iter() {
        let object: js_sys::Object = value
            .dyn_into()
            .map_err(|_| JsValue::from_str("merge input must be an object"))?;

        let pdf_value = js_sys::Reflect::get(&object, &JsValue::from_str("pdf"))?;
        let pdf: js_sys::Uint8Array = pdf_value
            .dyn_into()
            .map_err(|_| JsValue::from_str("merge input.pdf must be a Uint8Array"))?;

        let ranges_value = js_sys::Reflect::get(&object, &JsValue::from_str("ranges"))?;
        let ranges = if ranges_value.is_undefined() || ranges_value.is_null() {
            Vec::new()
        } else {
            let ranges_array: js_sys::Array = ranges_value
                .dyn_into()
                .map_err(|_| JsValue::from_str("merge input.ranges must be an array of strings"))?;
            parse_ranges(&js_string_array(&ranges_array)?).map_err(map_error)?
        };

        merge_inputs.push(pdq::MergeBytesInput {
            bytes: pdf.to_vec(),
            ranges,
        });
    }

    let options = pdq::MergeBytesOptions { password };
    let merged = pdq::merge_from_bytes_with_options(&merge_inputs, options).map_err(map_error)?;
    Ok(uint8_array(&merged))
}

fn parse_optimize_dpi(raw: Option<f64>) -> Result<u32, String> {
    let Some(value) = raw else {
        return Ok(pdq::DEFAULT_DPI);
    };
    if !value.is_finite()
        || value.fract() != 0.0
        || value < f64::from(pdq::MIN_DPI)
        || value > f64::from(pdq::MAX_DPI)
    {
        return Err(format!(
            "optimize dpi must be an integer between {} and {}, got {value}",
            pdq::MIN_DPI,
            pdq::MAX_DPI
        ));
    }
    Ok(value as u32)
}

fn parse_optimize_quality(raw: Option<f64>) -> Result<u8, String> {
    let Some(value) = raw else {
        return Ok(pdq::DEFAULT_QUALITY);
    };
    if !value.is_finite() || value.fract() != 0.0 || !(1.0..=100.0).contains(&value) {
        return Err(format!(
            "optimize quality must be an integer between 1 and 100, got {value}"
        ));
    }
    Ok(value as u8)
}

#[wasm_bindgen(js_name = optimize, unchecked_return_type = "OptimizeOutput")]
pub fn optimize(
    input: &[u8],
    dpi: Option<f64>,
    quality: Option<f64>,
    password: Option<String>,
) -> Result<js_sys::Object, JsValue> {
    let options = pdq::OptimizeOptions {
        dpi: parse_optimize_dpi(dpi).map_err(|msg| JsValue::from_str(&msg))?,
        quality: parse_optimize_quality(quality).map_err(|msg| JsValue::from_str(&msg))?,
        password,
    };
    let output = pdq::optimize_from_bytes(input, &options).map_err(map_error)?;
    optimize_output_to_object(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pages_none_stays_none() {
        assert_eq!(parse_pages(None).unwrap(), None);
    }

    #[test]
    fn parse_pages_parses_a_valid_range() {
        let parsed = parse_pages(Some("1-3,5".to_string())).unwrap().unwrap();
        assert_eq!(parsed.raw(), "1-3,5");
    }

    #[test]
    fn parse_pages_rejects_an_invalid_range() {
        assert!(parse_pages(Some(String::new())).is_err());
    }

    #[test]
    fn parse_ranges_empty_list_is_empty() {
        assert_eq!(parse_ranges(&[]).unwrap(), Vec::new());
    }

    #[test]
    fn parse_ranges_parses_every_entry_in_order() {
        let ranges = parse_ranges(&["1-2".to_string(), "r1".to_string()]).unwrap();
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].raw(), "1-2");
        assert_eq!(ranges[1].raw(), "r1");
    }

    #[test]
    fn parse_ranges_rejects_an_invalid_entry() {
        assert!(parse_ranges(&["1-2".to_string(), String::new()]).is_err());
    }

    #[test]
    fn page_count_accepts_default_and_strict_call_shapes() {
        let bytes = include_bytes!("../../../tests/fixtures/11-pages.pdf");
        assert_eq!(page_count(bytes, None, None).unwrap(), 11);
        assert_eq!(page_count(bytes, Some(false), None).unwrap(), 11);
        assert_eq!(page_count(bytes, Some(true), None).unwrap(), 11);
    }

    #[test]
    fn parse_optimize_options_reject_out_of_range_and_non_integer_values() {
        assert_eq!(parse_optimize_dpi(None).unwrap(), pdq::DEFAULT_DPI);
        assert_eq!(parse_optimize_dpi(Some(150.0)).unwrap(), 150);
        assert!(parse_optimize_dpi(Some(10.0)).is_err());
        assert!(parse_optimize_dpi(Some(-1.0)).is_err());
        assert!(parse_optimize_dpi(Some(150.5)).is_err());
        assert!(parse_optimize_dpi(Some(f64::NAN)).is_err());
        assert!(parse_optimize_dpi(Some(5000.0)).is_err());

        assert_eq!(parse_optimize_quality(None).unwrap(), pdq::DEFAULT_QUALITY);
        assert_eq!(parse_optimize_quality(Some(85.0)).unwrap(), 85);
        assert!(parse_optimize_quality(Some(0.0)).is_err());
        assert!(parse_optimize_quality(Some(101.0)).is_err());
        assert!(parse_optimize_quality(Some(256.0)).is_err());
        assert!(parse_optimize_quality(Some(300.0)).is_err());
        assert!(parse_optimize_quality(Some(-1.0)).is_err());
        assert!(parse_optimize_quality(Some(80.5)).is_err());
        assert!(parse_optimize_quality(Some(f64::INFINITY)).is_err());
    }
}
