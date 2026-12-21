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
        CopyOptions, MetadataPolicy, ObjectSource,
    },
    lazy::PdfSource,
    load::{load_document, map_file},
    merge::{merge_whole_bytes_inputs_streaming, merge_whole_inputs_streaming},
    range::{PageRangeError, PageRangeGroup},
    repair::{is_byte_offset_damage, with_byte_repair_retry, with_repair_retry},
    split_template::{SinglePageTemplate, WriteGate},
    write::check_pdf_byte_length,
    PdfOpsError, Result, MEMORY_INPUT_LABEL,
};

#[derive(Debug, Clone)]
pub struct SplitOutput {
    pub range: PageRangeGroup,
    pub path: PathBuf,
}

/// One requested PDF in a call to [`split_from_bytes`].
#[derive(Debug, Clone)]
pub struct SplitBytesOutput {
    /// One-based pages in the desired order, including any repeats.
    pub range: PageRangeGroup,
}

/// An owned, unencrypted split result, independent of the input buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfBytesOutput {
    /// Zero-based position in the requested outputs or consecutive chunks.
    pub index: usize,
    /// A complete PDF, including a new cross-reference table.
    pub pdf: Vec<u8>,
}

/// A borrowed PDF for repeated page extraction.
///
/// Opening walks the entire page tree once and retains one object ID per
/// page, the cross-reference table and reader caches. Encrypted inputs are
/// decrypted in memory up front. Prefer [`split_from_bytes`] for a single
/// bounded request, which can stop walking at the last requested page.
///
/// ```
/// # fn main() -> pdq::Result<()> {
/// use pdq::{PageRangeGroup, PdfBytesDocument};
/// let bytes = include_bytes!("../tests/fixtures/11-pages.pdf");
/// let mut doc = PdfBytesDocument::open(bytes)?;
/// assert_eq!(doc.page_count(), 11);
/// let front = doc.extract(&PageRangeGroup::parse("1-2")?)?;
/// let back = doc.extract(&PageRangeGroup::parse("z,r2")?)?;
/// assert_eq!(pdq::page_count_from_bytes(&front)?, 2);
/// assert_eq!(pdq::page_count_from_bytes(&back)?, 2);
/// # Ok(())
/// # }
/// ```
pub struct PdfBytesDocument<'a> {
    input: &'a [u8],
    source: PdfSource<'a>,
    pages: Vec<lopdf::ObjectId>,
}

impl<'a> PdfBytesDocument<'a> {
    /// Open a PDF without copying its input buffer.
    pub fn open(input: &'a [u8]) -> Result<Self> {
        Self::open_with_password(input, None)
    }

    /// Try the empty password first, then `password`. The password is only
    /// needed while opening the document.
    pub fn open_with_password(input: &'a [u8], password: Option<&str>) -> Result<Self> {
        with_byte_repair_retry(input, password, |source| {
            let pages = source.page_ids()?;
            Ok(Self {
                input,
                source,
                pages,
            })
        })
    }

    /// Return the validated page count without another page-tree walk.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Return a standalone, unencrypted PDF in range order, preserving repeats.
    /// The document retains no output bytes. If a lazy fetch reveals a bad
    /// offset, retry once and retain the repaired index for later calls.
    pub fn extract(&mut self, range: &PageRangeGroup) -> Result<Vec<u8>> {
        let extract = |doc: &Self| {
            let output = ResolvedSplitBytesOutput::resolve(
                0,
                range,
                &doc.pages,
                range.bounded_max_page().is_some(),
            )?;
            output.to_pdf(&doc.source)
        };
        match extract(self) {
            Ok(pdf) => Ok(pdf),
            Err(err) => {
                self.repair(err)?;
                extract(self)
            }
        }
    }

    fn repair(&mut self, err: PdfOpsError) -> Result<()> {
        if !is_byte_offset_damage(&err) || self.source.repaired() {
            return Err(err);
        }
        let source =
            PdfSource::open_repaired(self.input, Path::new(MEMORY_INPUT_LABEL)).ok_or(err)?;
        source.validate_byte_input(self.input, Path::new(MEMORY_INPUT_LABEL))?;
        // Object IDs may change on reconstruction. Replace the index and
        // source together only after the new page tree has been walked.
        self.pages = source.page_ids()?;
        self.source = source;
        Ok(())
    }
}

#[test]
fn extraction_retains_the_rebuilt_page_index() {
    let mut input = include_bytes!("../tests/fixtures/11-pages.pdf").to_vec();
    // Only the content stream for page 2 points beyond the input.
    let pos = input.windows(10).rposition(|w| w == b"0000002193").unwrap();
    input[pos..pos + 10].copy_from_slice(b"0000099999");
    let mut doc = PdfBytesDocument::open(&input).unwrap();
    assert!(!doc.source.repaired());
    let range = PageRangeGroup::parse("2").unwrap();
    let first = doc.extract(&range).unwrap();
    assert!(doc.source.repaired());
    let index = doc.pages.as_ptr();
    assert_eq!(doc.extract(&range).unwrap(), first);
    assert_eq!(doc.pages.as_ptr(), index);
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

/// Split a borrowed PDF in request order. All owned outputs are returned
/// together in memory. Use [`PdfBytesDocument::extract`] to process one
/// range at a time. Subsets use the same resource pruning as [`split`].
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
    let walk_limit = outputs
        .iter()
        .map(|output| output.range.bounded_max_page())
        .collect::<Option<Vec<_>>>()
        .and_then(|maxes| maxes.into_iter().max());

    if let [output] = outputs {
        if output.range.is_full_document() {
            let pdf = merge_whole_bytes_inputs_streaming(&[input], password)?;
            return Ok(vec![PdfBytesOutput { index: 0, pdf }]);
        }
    }

    with_byte_repair_retry(input, password, |source| {
        let pages = match walk_limit {
            Some(limit) => source.page_ids_up_to(limit)?,
            None => source.page_ids()?,
        };
        if pages.is_empty() {
            return Err(PdfOpsError::Range(PageRangeError::NoPages));
        }
        let resolved_outputs = outputs
            .iter()
            .enumerate()
            .map(|(index, output)| {
                ResolvedSplitBytesOutput::resolve(
                    index,
                    &output.range,
                    &pages,
                    walk_limit.is_some(),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        run_split_bytes_outputs(&source, &resolved_outputs)
    })
}

#[derive(Debug, Clone)]
struct ResolvedSplitBytesOutput {
    index: usize,
    page_ids: Vec<lopdf::ObjectId>,
    prune_resources: bool,
}

impl ResolvedSplitBytesOutput {
    fn resolve(
        index: usize,
        range: &PageRangeGroup,
        pages: &[lopdf::ObjectId],
        subsets_only: bool,
    ) -> Result<Self> {
        let page_ids: Vec<_> = range
            .resolve(pages.len())?
            .into_iter()
            .map(|n| pages[n - 1])
            .collect();
        let prune_resources =
            subsets_only || page_ids.iter().collect::<BTreeSet<_>>().len() < pages.len();
        Ok(Self {
            index,
            page_ids,
            prune_resources,
        })
    }

    fn to_pdf(&self, source: &impl ObjectSource) -> Result<Vec<u8>> {
        let mut target = empty_document();
        let options = CopyOptions {
            prune_resources: self.prune_resources,
            ..CopyOptions::default()
        };
        let mut context = CopyContext::new(options);
        let copied_pages =
            copy_pages_with_context(source, &mut target, &self.page_ids, &mut context)?;
        let metadata = context.copy_document_metadata_objects(
            source,
            &mut target,
            MetadataPolicy::RetryOffsets,
        )?;
        finish_pages(&mut target, &copied_pages)?;
        attach_document_metadata(&mut target, &metadata)?;
        let mut pdf = Vec::new();
        target.save_to(&mut pdf)?;
        check_pdf_byte_length(pdf.len())?;
        Ok(pdf)
    }
}

fn run_split_bytes_outputs(
    source: &(impl ObjectSource + Sync),
    outputs: &[ResolvedSplitBytesOutput],
) -> Result<Vec<PdfBytesOutput>> {
    let run_one = |output: &ResolvedSplitBytesOutput| -> Result<PdfBytesOutput> {
        Ok(PdfBytesOutput {
            index: output.index,
            pdf: output.to_pdf(source)?,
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

/// Split a borrowed PDF into consecutive chunks of at most
/// [`SplitPagesOptions::pages_per_file`] pages (default one, zero is invalid).
/// Each chunk enables resource pruning. All outputs are held in memory
/// together and returned in page order.
pub fn split_pages_from_bytes(
    input: &[u8],
    options: &SplitPagesOptions,
) -> Result<Vec<PdfBytesOutput>> {
    if options.pages_per_file == 0 {
        return Err(PdfOpsError::InvalidStructure(
            "pages-per-file must be at least 1".into(),
        ));
    }

    with_byte_repair_retry(input, options.password.as_deref(), |source| {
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
            if let Some(template) = SinglePageTemplate::prepare(&source, &pages) {
                return run_template_bytes_outputs(&source, &template, &resolved_outputs);
            }
        }

        run_split_bytes_outputs(&source, &resolved_outputs)
    })
}

fn run_template_bytes_outputs(
    source: &(impl ObjectSource + Sync),
    template: &SinglePageTemplate,
    outputs: &[ResolvedSplitBytesOutput],
) -> Result<Vec<PdfBytesOutput>> {
    let run_one =
        |buffer: &mut Vec<u8>, output: &ResolvedSplitBytesOutput| -> Result<PdfBytesOutput> {
            let pdf = template.page_bytes(
                source,
                output.page_ids[0],
                buffer,
                MetadataPolicy::RetryOffsets,
            )?;
            check_pdf_byte_length(pdf.len())?;
            Ok(PdfBytesOutput {
                index: output.index,
                pdf: pdf.to_vec(),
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
        let metadata = context.copy_document_metadata_objects(
            source,
            &mut target,
            MetadataPolicy::BestEffort,
        )?;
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
