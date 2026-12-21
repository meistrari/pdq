use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    process,
};

use crate::{
    copy::{
        attach_document_metadata, copy_pages_with_context, CopiedDocumentMetadata, CopyContext,
        CopyOptions, MetadataPolicy,
    },
    lazy::PdfSource,
    load::map_file,
    range::{PageRangeError, PageRangeGroup},
    repair::{is_byte_offset_damage, is_offset_damage, with_repair_retry},
    split::{empty_document, finish_pages},
    write::{check_pdf_byte_length, StreamingCopyContext, StreamingPdfWriter},
    PdfOpsError, Result,
};

const MEMORY_INPUT_LABEL_PREFIX: &str = "<memory:";

#[derive(Debug, Clone)]
pub struct MergeInput {
    pub path: PathBuf,
    pub ranges: Vec<PageRangeGroup>,
}

#[derive(Debug, Clone, Default)]
pub struct MergeOptions {
    pub preserve_whole_single_input: bool,
    /// Password used to decrypt encrypted inputs. The empty user password is
    /// always tried first, so owner-password-only files merge without this.
    /// Outputs are always written unencrypted.
    pub password: Option<String>,
}

impl MergeInput {
    pub fn all(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            ranges: Vec::new(),
        }
    }
}

pub fn merge(inputs: &[MergeInput], output: &Path) -> Result<()> {
    merge_with_options(inputs, output, MergeOptions::default())
}

pub fn merge_with_options(
    inputs: &[MergeInput],
    output: &Path,
    options: MergeOptions,
) -> Result<()> {
    if inputs.is_empty() {
        return Err(PdfOpsError::Range(PageRangeError::NoPages));
    }
    let password = options.password.as_deref();

    if options.preserve_whole_single_input {
        if let [input] = inputs {
            if input.ranges.is_empty() && !same_file(&input.path, output)? {
                return copy_whole_input(input, output, password);
            }
        }
    }

    if inputs.iter().all(|input| input.ranges.is_empty()) {
        return merge_whole_inputs_streaming(inputs, output, password);
    }

    // A fetch error that proves an input's xref lies restarts the merge with
    // that input force-repaired (the in-progress target document is tainted
    // by the failed copy). Each restart adds one input to the repair set, so
    // the loop is bounded by the input count.
    let mut force_repair: BTreeSet<usize> = BTreeSet::new();
    'attempt: loop {
        let mut target = empty_document();
        let mut merged_pages = Vec::new();
        // qpdf convention: the first input donates /Info and XMP.
        let mut document_metadata = CopiedDocumentMetadata::default();

        for (index, input) in inputs.iter().enumerate() {
            let mmap = map_file(&input.path)?;
            let source =
                open_merge_source(&mmap, &input.path, password, force_repair.contains(&index))?;
            source.report_repair(&input.path);
            let mut context = CopyContext::new(CopyOptions {
                prune_resources: !input.ranges.is_empty(),
                ..CopyOptions::default()
            });
            let copied = (|| {
                let pages = source.page_ids()?;
                let page_ids = resolve_merge_page_ids(&pages, input)?;
                copy_pages_with_context(&source, &mut target, &page_ids, &mut context)
            })();
            match copied {
                Ok(pages) => {
                    if index == 0 {
                        document_metadata = context.copy_document_metadata_objects(
                            &source,
                            &mut target,
                            MetadataPolicy::BestEffort,
                        )?;
                    }
                    merged_pages.extend(pages);
                }
                Err(err) if is_offset_damage(&err) && !source.repaired() => {
                    force_repair.insert(index);
                    continue 'attempt;
                }
                Err(err) => return Err(err),
            }
        }

        finish_pages(&mut target, &merged_pages)?;
        attach_document_metadata(&mut target, &document_metadata)?;
        target.save(output)?;
        return Ok(());
    }
}

/// One owned input for [`merge_from_bytes`]. Move an existing `Vec<u8>`
/// into this struct to avoid copying it.
#[derive(Debug, Clone)]
pub struct MergeBytesInput {
    /// PDF data borrowed by the merge for the duration of the call.
    pub bytes: Vec<u8>,
    /// Ordered groups of pages, including repeats. Empty selects all pages.
    pub ranges: Vec<PageRangeGroup>,
}

/// Options shared by every input to [`merge_from_bytes_with_options`].
#[derive(Debug, Clone, Default)]
pub struct MergeBytesOptions {
    /// Password used to decrypt encrypted inputs. The empty user password is
    /// always tried first, so owner-password-only files merge without this.
    /// Outputs are always written unencrypted.
    pub password: Option<String>,
}

impl MergeBytesInput {
    /// Select every page in the original order.
    pub fn all(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            ranges: Vec::new(),
        }
    }
}

/// Merge inputs in slice order into one owned, unencrypted PDF.
///
/// Whole inputs keep their resources. Explicit ranges enable pruning.
/// The first input supplies document metadata. All inputs and the complete
/// output coexist in memory, even when the writer streams whole documents.
pub fn merge_from_bytes(inputs: &[MergeBytesInput]) -> Result<Vec<u8>> {
    merge_from_bytes_with_options(inputs, MergeBytesOptions::default())
}

/// Like [`merge`], but takes in-memory PDFs instead of file paths and returns
/// the merged PDF as owned bytes instead of writing to disk.
pub fn merge_from_bytes_with_options(
    inputs: &[MergeBytesInput],
    options: MergeBytesOptions,
) -> Result<Vec<u8>> {
    if inputs.is_empty() {
        return Err(PdfOpsError::Range(PageRangeError::NoPages));
    }
    let password = options.password.as_deref();

    if inputs.iter().all(|input| input.ranges.is_empty()) {
        let buffers: Vec<&[u8]> = inputs.iter().map(|input| input.bytes.as_slice()).collect();
        return merge_whole_bytes_inputs_streaming(&buffers, password);
    }

    let mut force_repair: BTreeSet<usize> = BTreeSet::new();
    'attempt: loop {
        let mut target = empty_document();
        let mut merged_pages = Vec::new();
        let mut document_metadata = CopiedDocumentMetadata::default();

        for (index, input) in inputs.iter().enumerate() {
            let label = memory_input_label(index);
            let source = open_merge_source(
                &input.bytes,
                &label,
                password,
                force_repair.contains(&index),
            )?;
            source.validate_byte_input(&input.bytes, &label)?;
            let mut context = CopyContext::new(CopyOptions {
                prune_resources: !input.ranges.is_empty(),
                ..CopyOptions::default()
            });
            let copied = (|| {
                let pages = source.page_ids()?;
                let page_ids = resolve_merge_page_ids_for_ranges(&pages, &input.ranges)?;
                let copied =
                    copy_pages_with_context(&source, &mut target, &page_ids, &mut context)?;
                if index == 0 {
                    document_metadata = context.copy_document_metadata_objects(
                        &source,
                        &mut target,
                        MetadataPolicy::RetryOffsets,
                    )?;
                }
                Ok(copied)
            })();
            match copied {
                Ok(pages) => merged_pages.extend(pages),
                Err(err) if is_byte_offset_damage(&err) && !source.repaired() => {
                    force_repair.insert(index);
                    continue 'attempt;
                }
                Err(err) => return Err(err),
            }
        }

        finish_pages(&mut target, &merged_pages)?;
        attach_document_metadata(&mut target, &document_metadata)?;
        let mut pdf = Vec::new();
        target.save_to(&mut pdf)?;
        check_pdf_byte_length(pdf.len())?;
        return Ok(pdf);
    }
}

pub(crate) fn merge_whole_bytes_inputs_streaming(
    inputs: &[&[u8]],
    password: Option<&str>,
) -> Result<Vec<u8>> {
    let mut force_repair: BTreeSet<usize> = BTreeSet::new();
    loop {
        let mut failed_index = None;
        let mut writer = StreamingPdfWriter::new(Vec::new())?;
        let result = (|| {
            for (index, bytes) in inputs.iter().enumerate() {
                let label = memory_input_label(index);
                let source =
                    open_merge_source(bytes, &label, password, force_repair.contains(&index))?;
                source.validate_byte_input(bytes, &label)?;
                let appended = (|| {
                    let page_ids = source.page_ids()?;
                    if page_ids.is_empty() {
                        return Err(PdfOpsError::Range(PageRangeError::NoPages));
                    }
                    append_whole_source(
                        &mut writer,
                        &source,
                        &page_ids,
                        (index == 0).then_some(MetadataPolicy::RetryOffsets),
                    )
                })();
                if let Err(err) = appended {
                    if !source.repaired() {
                        failed_index = Some(index);
                    }
                    return Err(err);
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                let pdf = writer.finish()?;
                check_pdf_byte_length(pdf.len())?;
                return Ok(pdf);
            }
            Err(err) if is_byte_offset_damage(&err) => match failed_index {
                Some(index) if force_repair.insert(index) => continue,
                _ => return Err(err),
            },
            Err(err) => return Err(err),
        }
    }
}

fn memory_input_label(index: usize) -> PathBuf {
    PathBuf::from(format!("{MEMORY_INPUT_LABEL_PREFIX}{index}>"))
}

/// Open one merge input, forcing xref reconstruction for inputs a previous
/// attempt proved damaged. A forced reconstruction that fails is a hard
/// error: the damage is already established, there is nothing to fall back
/// to.
fn open_merge_source<'a>(
    buffer: &'a [u8],
    path: &Path,
    password: Option<&str>,
    force_repair: bool,
) -> Result<PdfSource<'a>> {
    if force_repair {
        PdfSource::open_repaired(buffer).ok_or_else(|| {
            PdfOpsError::InvalidStructure(format!(
                "{}: damaged cross-reference data; automatic repair failed",
                path.display()
            ))
        })
    } else {
        PdfSource::open(buffer, path, password)
    }
}

pub(crate) fn merge_whole_inputs_streaming(
    inputs: &[MergeInput],
    output: &Path,
    password: Option<&str>,
) -> Result<()> {
    // Same restart discipline as the ranged merge above: a lying xref aborts
    // the streaming write (its temp file is discarded) and the whole merge
    // re-runs with the failing input force-repaired.
    let mut force_repair: BTreeSet<usize> = BTreeSet::new();
    loop {
        let mut failed_index = None;
        let result = write_streaming_output(output, |writer| {
            for (index, input) in inputs.iter().enumerate() {
                let mmap = map_file(&input.path)?;
                let source =
                    open_merge_source(&mmap, &input.path, password, force_repair.contains(&index))?;
                source.report_repair(&input.path);
                let appended = (|| {
                    let page_ids = source.page_ids()?;
                    if page_ids.is_empty() {
                        return Err(PdfOpsError::Range(PageRangeError::NoPages));
                    }
                    append_whole_source(
                        writer,
                        &source,
                        &page_ids,
                        (index == 0).then_some(MetadataPolicy::BestEffort),
                    )
                })();
                if let Err(err) = appended {
                    if !source.repaired() {
                        failed_index = Some(index);
                    }
                    return Err(err);
                }
            }
            Ok(())
        });
        match result {
            Err(err) if is_offset_damage(&err) => match failed_index {
                Some(index) if force_repair.insert(index) => continue,
                _ => return Err(err),
            },
            result => return result,
        }
    }
}

/// Write a streaming merge output atomically: build it in a temporary file
/// next to `output` and rename it into place on success.
fn write_streaming_output(
    output: &Path,
    fill: impl FnOnce(&mut StreamingPdfWriter<BufWriter<File>>) -> Result<()>,
) -> Result<()> {
    let temp_output = temp_output_path(output)?;
    let result = (|| {
        let mut writer = StreamingPdfWriter::create(&temp_output)?;
        fill(&mut writer)?;
        writer.finish()?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            fs::rename(&temp_output, output)?;
            Ok(())
        }
        Err(err) => {
            let _ = fs::remove_file(&temp_output);
            Err(err)
        }
    }
}

fn append_whole_source<W: Write>(
    writer: &mut StreamingPdfWriter<W>,
    source: &PdfSource<'_>,
    page_ids: &[lopdf::ObjectId],
    metadata_policy: Option<MetadataPolicy>,
) -> Result<()> {
    let (copied_pages, metadata) = {
        let mut context = StreamingCopyContext::new(
            writer,
            CopyOptions {
                prune_resources: false,
                ..CopyOptions::default()
            },
        );
        let pages = context.copy_pages(source, page_ids)?;
        // Same convention as the ranged merge: only the first input donates.
        let metadata = metadata_policy
            .map(|policy| context.copy_document_metadata_objects(source, policy))
            .transpose()?;
        (pages, metadata)
    };
    writer.extend_pages(copied_pages);
    if let Some(metadata) = metadata {
        writer.set_document_metadata(metadata);
    }
    Ok(())
}

fn temp_output_path(output: &Path) -> Result<PathBuf> {
    let directory = output.parent().unwrap_or_else(|| Path::new("."));
    let file_name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("pdq-output");
    for attempt in 0..1000 {
        let candidate = directory.join(format!(".{file_name}.pdq-{}-{attempt}.tmp", process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => {
                fs::remove_file(&candidate)?;
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(PdfOpsError::InvalidStructure(format!(
        "could not allocate temporary output next to {}",
        output.display()
    )))
}

/// Fast path for a single whole input: byte-copy it to `output`. Encrypted
/// inputs cannot be byte-copied because outputs must always be unencrypted,
/// and repaired inputs cannot either — a byte copy would faithfully preserve
/// the damaged xref the repair just worked around — so both are rewritten
/// through the streaming writer instead.
fn copy_whole_input(input: &MergeInput, output: &Path, password: Option<&str>) -> Result<()> {
    let mmap = map_file(&input.path)?;
    with_repair_retry(&mmap, &input.path, password, |source| {
        let page_ids = source.page_ids()?;
        if page_ids.is_empty() {
            return Err(PdfOpsError::Range(PageRangeError::NoPages));
        }
        if source.was_encrypted() || source.repaired() {
            return write_streaming_output(output, |writer| {
                append_whole_source(writer, source, &page_ids, Some(MetadataPolicy::BestEffort))
            });
        }
        fs::copy(&input.path, output)?;
        Ok(())
    })
}

#[cfg(unix)]
fn same_file(left: &Path, right: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let left = fs::metadata(left)?;
    let right = match fs::metadata(right) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    Ok(left.dev() == right.dev() && left.ino() == right.ino())
}

// Windows has no stable dev/ino equivalent. Canonical paths cover self and
// symlink cases; hard links to the same file slip through, where fs::copy
// then fails with a sharing violation instead of corrupting the input.
#[cfg(not(unix))]
fn same_file(left: &Path, right: &Path) -> Result<bool> {
    let left = fs::canonicalize(left)?;
    let right = match fs::canonicalize(right) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    Ok(left == right)
}

fn resolve_merge_page_ids(
    page_ids: &[lopdf::ObjectId],
    input: &MergeInput,
) -> Result<Vec<lopdf::ObjectId>> {
    resolve_merge_page_ids_for_ranges(page_ids, &input.ranges)
}

fn resolve_merge_page_ids_for_ranges(
    page_ids: &[lopdf::ObjectId],
    ranges: &[PageRangeGroup],
) -> Result<Vec<lopdf::ObjectId>> {
    if page_ids.is_empty() {
        return Err(PdfOpsError::Range(PageRangeError::NoPages));
    }
    if ranges.is_empty() {
        return Ok(page_ids.to_vec());
    }

    let mut resolved = Vec::new();
    for range in ranges {
        for page_number in range.resolve(page_ids.len())? {
            let page_id = page_ids.get(page_number - 1).copied().ok_or_else(|| {
                PdfOpsError::InvalidStructure(format!("missing page {page_number}"))
            })?;
            resolved.push(page_id);
        }
    }
    Ok(resolved)
}
