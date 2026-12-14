use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use lopdf::{dictionary, Document, Object};
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;

use crate::{
    copy::{
        attach_document_metadata, copy_pages_with_context, resolve_page_ids, CopyContext,
        CopyOptions, ObjectSource,
    },
    load::{load_document, map_file},
    merge::{merge_whole_bytes_inputs_streaming, merge_whole_inputs_streaming, MergeBytesInput},
    range::{PageRangeError, PageRangeGroup},
    repair::with_repair_retry,
    split_template::{SinglePageTemplate, WriteGate},
    PdfOpsError, Result,
};

const MEMORY_INPUT_LABEL: &str = "<memory>";

#[derive(Debug, Clone)]
pub struct SplitOutput {
    pub range: PageRangeGroup,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct SplitBytesOutput {
    pub range: PageRangeGroup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfBytesOutput {
    pub index: usize,
    pub pdf: Vec<u8>,
}

pub fn split(input: &Path, outputs: &[SplitOutput]) -> Result<()> {
    split_with_password(input, outputs, None)
}

/// Like [`split`], additionally decrypting encrypted inputs with `password`
/// when the empty user password does not authenticate. Outputs are always
/// written unencrypted.
pub fn split_with_password(
    input: &Path,
    outputs: &[SplitOutput],
    password: Option<&str>,
) -> Result<()> {
    // When every requested range is bounded (no `z`/`rN` endpoint), the page
    // walk can stop at the highest page any output needs — extracting a small
    // range from a huge document must not pay for parsing or enumerating the
    // rest. Unbounded ranges enumerate every page anyway and usually copy
    // most of the document, where the eager parse-once source beats
    // per-object lazy fetches.
    let walk_limit = outputs
        .iter()
        .map(|output| output.range.bounded_max_page())
        .collect::<Option<Vec<_>>>()
        .and_then(|maxes| maxes.into_iter().max());

    if let Some(limit) = walk_limit {
        // Lazy, mmap-backed source (same as `split-pages`): xref-only
        // bootstrap plus a walk that stops at `limit` pages (encrypted inputs
        // transparently fall back to the eager decrypted document inside
        // `PdfSource`). A shorter result means the document really has fewer
        // pages, so the bounds checks in `resolve` still see the true count.
        // Every bounded output is treated as a subset (a prefix walk cannot
        // prove full coverage), so pruning stays on.
        let mmap = map_file(input)?;
        return with_repair_retry(&mmap, input, password, |source| {
            let ordered_pages = source.page_ids_up_to(limit)?;
            if ordered_pages.is_empty() {
                return Err(PdfOpsError::Range(PageRangeError::NoPages));
            }
            let pages: BTreeMap<u32, lopdf::ObjectId> = (1u32..).zip(ordered_pages).collect();
            let resolved_outputs = resolve_split_outputs(outputs, &pages, true)?;
            reject_duplicate_output_paths(&resolved_outputs)?;
            run_split_outputs(source, &resolved_outputs)
        });
    }

    // A single `1-z` output is a whole-document rewrite: stream it from the
    // lazy source straight to disk instead of materializing the eager parse
    // plus a full in-memory copy. Peak heap stays near-constant in file size
    // (~5% of the eager path on a 200 MB input) for comparable wall time,
    // and the streaming merge path brings its own repair retry, encrypted
    // fallback, and atomic temp-file write.
    if let [output] = outputs {
        if output.range.is_full_document() {
            return merge_whole_inputs_streaming(
                &[crate::MergeInput::all(input)],
                &output.path,
                password,
            );
        }
    }

    let source = match load_document(input, password) {
        Ok(source) => source,
        // The eager parse failed structurally, or tolerated its way to an
        // empty page tree. Retry through the lazy source, which can bootstrap
        // a syntactically-fine xref, reconstruct a damaged one, and
        // repair-retry offsets that lie (issue #14). Password and I/O errors
        // keep their meaning and propagate.
        Err(PdfOpsError::Pdf(_)) | Err(PdfOpsError::Range(PageRangeError::NoPages)) => {
            return split_via_lazy(input, password, outputs);
        }
        Err(err) => return Err(err),
    };
    let pages = source.get_pages();
    // A successful eager parse can still be lossy on damaged files: lopdf
    // (non-strict) skips objects whose xref offset points at the wrong
    // object, silently shrinking the page tree. When the declared /Count
    // disagrees with the walked tree, distrust the eager document and reroute
    // through the lazy source, whose strict fetches surface the damage and
    // drive the repair retry.
    if eager_page_tree_is_suspect(&source, pages.len()) {
        return split_via_lazy(input, password, outputs);
    }
    let resolved_outputs = resolve_split_outputs(outputs, &pages, false)?;
    reject_duplicate_output_paths(&resolved_outputs)?;
    run_split_outputs(&source, &resolved_outputs)
}

/// Like [`split`], but takes an in-memory PDF and returns each split range as
/// owned PDF bytes instead of writing files to disk.
pub fn split_from_bytes(input: &[u8], outputs: &[SplitBytesOutput]) -> Result<Vec<PdfBytesOutput>> {
    split_from_bytes_with_password(input, outputs, None)
}

/// Like [`split_with_password`], but takes an in-memory PDF and returns each
/// split range as owned PDF bytes instead of writing files to disk.
pub fn split_from_bytes_with_password(
    input: &[u8],
    outputs: &[SplitBytesOutput],
    password: Option<&str>,
) -> Result<Vec<PdfBytesOutput>> {
    let label = Path::new(MEMORY_INPUT_LABEL);
    let walk_limit = outputs
        .iter()
        .map(|output| output.range.bounded_max_page())
        .collect::<Option<Vec<_>>>()
        .and_then(|maxes| maxes.into_iter().max());

    if let Some(limit) = walk_limit {
        return with_repair_retry(input, label, password, |source| {
            let ordered_pages = source.page_ids_up_to(limit)?;
            if ordered_pages.is_empty() {
                return Err(PdfOpsError::Range(PageRangeError::NoPages));
            }
            let pages: BTreeMap<u32, lopdf::ObjectId> = (1u32..).zip(ordered_pages).collect();
            let resolved_outputs = resolve_split_bytes_outputs(outputs, &pages, true)?;
            run_split_bytes_outputs(source, &resolved_outputs)
        });
    }

    if let [output] = outputs {
        if output.range.is_full_document() {
            let pdf = merge_whole_bytes_inputs_streaming(
                &[MergeBytesInput::all(input.to_vec())],
                password,
            )?;
            return Ok(vec![PdfBytesOutput { index: 0, pdf }]);
        }
    }

    with_repair_retry(input, label, password, |source| {
        let ordered_pages = source.page_ids()?;
        if ordered_pages.is_empty() {
            return Err(PdfOpsError::Range(PageRangeError::NoPages));
        }
        let pages: BTreeMap<u32, lopdf::ObjectId> = (1u32..).zip(ordered_pages).collect();
        let resolved_outputs = resolve_split_bytes_outputs(outputs, &pages, false)?;
        run_split_bytes_outputs(source, &resolved_outputs)
    })
}

#[derive(Debug, Clone)]
struct ResolvedSplitBytesOutput {
    index: usize,
    page_ids: Vec<lopdf::ObjectId>,
    prune_resources: bool,
}

fn resolve_split_bytes_outputs(
    outputs: &[SplitBytesOutput],
    pages: &BTreeMap<u32, lopdf::ObjectId>,
    subsets_only: bool,
) -> Result<Vec<ResolvedSplitBytesOutput>> {
    outputs
        .iter()
        .enumerate()
        .map(|(index, output)| {
            let page_numbers = output.range.resolve(pages.len())?;
            let page_ids = resolve_page_ids(pages, &page_numbers)?;
            let prune_resources =
                subsets_only || page_ids.iter().collect::<BTreeSet<_>>().len() < pages.len();
            Ok(ResolvedSplitBytesOutput {
                index,
                page_ids,
                prune_resources,
            })
        })
        .collect()
}

fn run_split_bytes_outputs(
    source: &(impl ObjectSource + Sync),
    outputs: &[ResolvedSplitBytesOutput],
) -> Result<Vec<PdfBytesOutput>> {
    let run_one = |output: &ResolvedSplitBytesOutput| -> Result<PdfBytesOutput> {
        let mut target = empty_document();
        let options = CopyOptions {
            prune_resources: output.prune_resources,
            ..CopyOptions::default()
        };
        let mut context = CopyContext::new(options);
        let copied_pages =
            copy_pages_with_context(source, &mut target, &output.page_ids, &mut context)?;
        let metadata = context.copy_document_metadata_objects(source, &mut target);
        finish_pages(&mut target, &copied_pages)?;
        attach_document_metadata(&mut target, &metadata)?;
        let mut pdf = Vec::new();
        target.save_to(&mut pdf)?;
        Ok(PdfBytesOutput {
            index: output.index,
            pdf,
        })
    };

    #[cfg(target_arch = "wasm32")]
    let mut results = outputs.iter().map(run_one).collect::<Result<Vec<_>>>()?;

    #[cfg(not(target_arch = "wasm32"))]
    let mut results = match rayon::ThreadPoolBuilder::new().build() {
        Ok(pool) => pool.install(|| outputs.par_iter().map(run_one).collect::<Result<Vec<_>>>())?,
        Err(_) => outputs.iter().map(run_one).collect::<Result<Vec<_>>>()?,
    };

    results.sort_by_key(|output| output.index);
    Ok(results)
}

/// Unbounded split through the lazy source: the fallback when the eager
/// parse fails or cannot be trusted. Fetch errors that prove the xref lies
/// re-run the split against a reconstructed table.
fn split_via_lazy(input: &Path, password: Option<&str>, outputs: &[SplitOutput]) -> Result<()> {
    let mmap = map_file(input)?;
    with_repair_retry(&mmap, input, password, |source| {
        let ordered_pages = source.page_ids()?;
        if ordered_pages.is_empty() {
            return Err(PdfOpsError::Range(PageRangeError::NoPages));
        }
        let pages: BTreeMap<u32, lopdf::ObjectId> = (1u32..).zip(ordered_pages).collect();
        let resolved_outputs = resolve_split_outputs(outputs, &pages, false)?;
        reject_duplicate_output_paths(&resolved_outputs)?;
        run_split_outputs(source, &resolved_outputs)
    })
}

/// True when the root `/Pages` `/Count` is a direct integer that disagrees
/// with the pages the eager document actually enumerates — the signature of
/// lopdf's non-strict loader having skipped damaged objects. Documents
/// without a readable direct /Count cannot be judged and are trusted as-is.
fn eager_page_tree_is_suspect(document: &Document, walked: usize) -> bool {
    let declared = (|| {
        document
            .catalog()
            .ok()?
            .get(b"Pages")
            .ok()?
            .as_reference()
            .ok()
            .and_then(|id| document.get_dictionary(id).ok())?
            .get(b"Count")
            .ok()?
            .as_i64()
            .ok()
    })();
    declared.is_some_and(|count| count != walked as i64)
}

fn resolve_split_outputs(
    outputs: &[SplitOutput],
    pages: &BTreeMap<u32, lopdf::ObjectId>,
    subsets_only: bool,
) -> Result<Vec<ResolvedSplitOutput>> {
    outputs
        .iter()
        .map(|output| {
            let page_numbers = output.range.resolve(pages.len())?;
            let page_ids = resolve_page_ids(pages, &page_numbers)?;
            // Pruning unreferenced resources only pays when the output keeps a
            // subset of the pages: a full-document copy retains every resource
            // anyway, so scanning each page's content (and nested form
            // XObjects) to prove usage is pure overhead. Matches qpdf's
            // `--remove-unreferenced-resources=auto`, which skips pruning for
            // whole-file copies.
            let prune_resources =
                subsets_only || page_ids.iter().collect::<BTreeSet<_>>().len() < pages.len();
            Ok(ResolvedSplitOutput {
                path: output.path.clone(),
                page_ids,
                prune_resources,
            })
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct SplitPagesOptions {
    /// Maximum number of consecutive pages written to each output file.
    pub pages_per_file: usize,
    /// Password used to decrypt encrypted inputs. The empty user password is
    /// always tried first, so owner-password-only files split without this.
    /// Outputs are always written unencrypted.
    pub password: Option<String>,
}

impl Default for SplitPagesOptions {
    fn default() -> Self {
        Self {
            pages_per_file: 1,
            password: None,
        }
    }
}

pub fn split_pages(input: &Path, output_pattern: &str) -> Result<()> {
    split_pages_with_options(input, output_pattern, &SplitPagesOptions::default())
}

/// Like [`split_pages`], additionally decrypting encrypted inputs with
/// `password` when the empty user password does not authenticate. Outputs are
/// always written unencrypted.
pub fn split_pages_with_password(
    input: &Path,
    output_pattern: &str,
    password: Option<&str>,
) -> Result<()> {
    split_pages_with_options(
        input,
        output_pattern,
        &SplitPagesOptions {
            password: password.map(str::to_owned),
            ..SplitPagesOptions::default()
        },
    )
}

pub fn split_pages_with_options(
    input: &Path,
    output_pattern: &str,
    options: &SplitPagesOptions,
) -> Result<()> {
    validate_output_pattern(output_pattern)?;
    if options.pages_per_file == 0 {
        return Err(PdfOpsError::InvalidStructure(
            "pages-per-file must be at least 1".into(),
        ));
    }

    let mmap = map_file(input)?;
    with_repair_retry(&mmap, input, options.password.as_deref(), |source| {
        let pages = source.page_ids()?;
        let page_count = pages.len();
        if page_count == 0 {
            return Err(PdfOpsError::Range(PageRangeError::NoPages));
        }
        let chunk_count = page_count.div_ceil(options.pages_per_file);
        let width = chunk_count.to_string().len();
        let resolved_outputs = pages
            .chunks(options.pages_per_file)
            .enumerate()
            .map(|(chunk_index, chunk)| {
                Ok(ResolvedSplitOutput {
                    path: render_output_pattern(output_pattern, chunk_index + 1, width)?,
                    page_ids: chunk.to_vec(),
                    // split-pages always prunes: emitting page subsets is its
                    // whole purpose, and pruning single-page outputs (including
                    // the one-page-document edge) is long-standing behavior.
                    prune_resources: true,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        // Fast path (single-page outputs only — the template writer emits
        // exactly one page per file): serialize the objects shared by every
        // page once, then emit only page-specific objects per output. Falls
        // back to the generic per-output Document path whenever the template
        // cannot be prepared.
        if options.pages_per_file == 1 {
            if let Some(template) = SinglePageTemplate::prepare(source, &pages) {
                return run_template_outputs(source, &template, &resolved_outputs);
            }
        }

        run_split_outputs(source, &resolved_outputs)
    })
}

/// Like [`split_pages_with_options`], but takes an in-memory PDF instead of a
/// file path and returns each chunk as owned bytes instead of writing to
/// disk.
pub fn split_pages_from_bytes(
    input: &[u8],
    options: &SplitPagesOptions,
) -> Result<Vec<PdfBytesOutput>> {
    if options.pages_per_file == 0 {
        return Err(PdfOpsError::InvalidStructure(
            "pages-per-file must be at least 1".into(),
        ));
    }

    with_repair_retry(
        input,
        Path::new(MEMORY_INPUT_LABEL),
        options.password.as_deref(),
        |source| {
            let pages = source.page_ids()?;
            if pages.is_empty() {
                return Err(PdfOpsError::Range(PageRangeError::NoPages));
            }
            let resolved_outputs: Vec<ResolvedSplitBytesOutput> = pages
                .chunks(options.pages_per_file)
                .enumerate()
                .map(|(index, chunk)| ResolvedSplitBytesOutput {
                    index,
                    page_ids: chunk.to_vec(),
                    prune_resources: true,
                })
                .collect();

            if options.pages_per_file == 1 {
                if let Some(template) = SinglePageTemplate::prepare(source, &pages) {
                    return run_template_bytes_outputs(source, &template, &resolved_outputs);
                }
            }

            run_split_bytes_outputs(source, &resolved_outputs)
        },
    )
}

fn run_template_bytes_outputs(
    source: &(impl ObjectSource + Sync),
    template: &SinglePageTemplate,
    outputs: &[ResolvedSplitBytesOutput],
) -> Result<Vec<PdfBytesOutput>> {
    let run_one =
        |buffer: &mut Vec<u8>, output: &ResolvedSplitBytesOutput| -> Result<PdfBytesOutput> {
            let pdf = template
                .page_bytes(source, output.page_ids[0], buffer)?
                .to_vec();
            Ok(PdfBytesOutput {
                index: output.index,
                pdf,
            })
        };

    #[cfg(target_arch = "wasm32")]
    let mut results = {
        let mut buffer = Vec::new();
        outputs
            .iter()
            .map(|output| run_one(&mut buffer, output))
            .collect::<Result<Vec<_>>>()?
    };

    #[cfg(not(target_arch = "wasm32"))]
    let mut results = match rayon::ThreadPoolBuilder::new().build() {
        Ok(pool) => pool.install(|| {
            outputs
                .par_iter()
                .map_init(Vec::new, |buffer, output| run_one(buffer, output))
                .collect::<Result<Vec<_>>>()
        })?,
        Err(_) => {
            let mut buffer = Vec::new();
            outputs
                .iter()
                .map(|output| run_one(&mut buffer, output))
                .collect::<Result<Vec<_>>>()?
        }
    };

    results.sort_by_key(|output| output.index);
    Ok(results)
}

/// Concurrent output-file writes allowed during a template split; see
/// [`WriteGate`] for why this is small.
const MAX_CONCURRENT_SPLIT_WRITES: usize = 4;

fn run_template_outputs(
    source: &(impl ObjectSource + Sync),
    template: &SinglePageTemplate,
    outputs: &[ResolvedSplitOutput],
) -> Result<()> {
    let gate = WriteGate::new(
        std::env::var("PDQ_SPLIT_WRITERS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(MAX_CONCURRENT_SPLIT_WRITES),
    );
    let run_one = |buffer: &mut Vec<u8>, output: &ResolvedSplitOutput| -> Result<()> {
        template.write_page(source, output.page_ids[0], &output.path, buffer, &gate)
    };

    #[cfg(target_arch = "wasm32")]
    {
        let mut buffer = Vec::new();
        outputs
            .iter()
            .try_for_each(|output| run_one(&mut buffer, output))?;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let pool = rayon::ThreadPoolBuilder::new().build();
        match pool {
            Ok(pool) => pool.install(|| {
                outputs
                    .par_iter()
                    .try_for_each_init(Vec::new, |buffer, output| run_one(buffer, output))
            })?,
            Err(_) => {
                let mut buffer = Vec::new();
                outputs
                    .iter()
                    .try_for_each(|output| run_one(&mut buffer, output))?
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ResolvedSplitOutput {
    path: PathBuf,
    page_ids: Vec<lopdf::ObjectId>,
    prune_resources: bool,
}

fn run_split_outputs(
    source: &(impl ObjectSource + Sync),
    outputs: &[ResolvedSplitOutput],
) -> Result<()> {
    let run_one = |output: &ResolvedSplitOutput| -> Result<()> {
        let mut target = empty_document();
        let options = CopyOptions {
            prune_resources: output.prune_resources,
            ..CopyOptions::default()
        };
        let mut context = CopyContext::new(options);
        let copied_pages =
            copy_pages_with_context(source, &mut target, &output.page_ids, &mut context)?;
        let metadata = context.copy_document_metadata_objects(source, &mut target);
        finish_pages(&mut target, &copied_pages)?;
        attach_document_metadata(&mut target, &metadata)?;
        target.save(&output.path)?;
        Ok(())
    };

    #[cfg(target_arch = "wasm32")]
    {
        outputs.iter().try_for_each(run_one)?;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let pool = rayon::ThreadPoolBuilder::new().build();
        match pool {
            Ok(pool) => pool.install(|| outputs.par_iter().try_for_each(run_one))?,
            Err(_) => outputs.iter().try_for_each(run_one)?,
        }
    }
    Ok(())
}

fn reject_duplicate_output_paths(outputs: &[ResolvedSplitOutput]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for output in outputs {
        if !seen.insert(&output.path) {
            return Err(PdfOpsError::InvalidStructure(format!(
                "duplicate split output path: {}",
                output.path.display()
            )));
        }
    }
    Ok(())
}

pub(crate) fn render_output_pattern(
    pattern: &str,
    page_number: usize,
    width: usize,
) -> Result<PathBuf> {
    let page = format!("{page_number:0width$}");
    Ok(PathBuf::from(pattern.replacen("%d", &page, 1)))
}

pub(crate) fn validate_output_pattern(pattern: &str) -> Result<()> {
    let occurrences = pattern.match_indices("%d").count();
    if occurrences != 1 {
        return Err(PdfOpsError::InvalidStructure(
            "output pattern must contain exactly one %d".into(),
        ));
    }
    Ok(())
}

pub(crate) fn empty_document() -> Document {
    Document::with_version("1.7")
}

pub(crate) fn finish_pages(target: &mut Document, pages: &[lopdf::ObjectId]) -> Result<()> {
    let pages_id = target.new_object_id();
    let catalog_id = target.new_object_id();
    let kids: Vec<Object> = pages.iter().copied().map(Object::Reference).collect();
    target.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(kids),
            "Count" => pages.len() as i64,
        }
        .into(),
    );
    for page_id in pages {
        let page = target
            .get_object_mut(*page_id)?
            .as_dict_mut()
            .map_err(|_| PdfOpsError::InvalidStructure("page is not a dictionary".into()))?;
        if !page.has_type(b"Page") {
            return Err(PdfOpsError::InvalidStructure(
                "pages tree kid does not have /Type /Page".into(),
            ));
        }
        page.set("Parent", pages_id);
    }
    target.objects.insert(
        catalog_id,
        dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }
        .into(),
    );
    target.trailer.set("Root", catalog_id);
    Ok(())
}
