mod common;

use common::page_contents;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use lopdf::{dictionary, Dictionary, Document, Object, Stream};
use pdq::{
    merge, merge_from_bytes, merge_from_bytes_with_options, merge_with_options, page_count,
    page_count_fast, page_count_from_bytes, page_count_with_password, split, split_from_bytes,
    split_from_bytes_with_password, split_pages, split_pages_from_bytes, split_pages_with_options,
    split_pages_with_password, split_with_password, MergeBytesInput, MergeBytesOptions, MergeInput,
    MergeOptions, PageRangeError, PageRangeGroup, PdfBytesDocument, PdfOpsError, SplitBytesOutput,
    SplitOutput, SplitPagesOptions,
};
use tempfile::tempdir;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn assert_written(path: &Path) {
    let metadata = fs::metadata(path)
        .unwrap_or_else(|err| panic!("expected {} to be written: {err}", path.display()));
    assert!(metadata.is_file(), "{} is not a file", path.display());
    assert!(metadata.len() > 0, "{} should not be empty", path.display());
}

#[derive(Debug, Clone, Copy)]
struct QpdfValidator {
    available: bool,
}

impl QpdfValidator {
    fn detect() -> Self {
        let available = matches!(
            Command::new("qpdf").arg("--version").output(),
            Ok(output) if output.status.success()
        );
        Self { available }
    }

    fn check_pdf(&self, path: &Path) {
        if !self.available {
            eprintln!(
                "qpdf unavailable; skipping qpdf --check for {}",
                path.display()
            );
            return;
        }

        let output = Command::new("qpdf")
            .arg("--check")
            .arg(path)
            .output()
            .unwrap_or_else(|err| panic!("failed to run qpdf --check {}: {err}", path.display()));
        assert!(
            output.status.success(),
            "qpdf --check failed for {}\nstdout:\n{}\nstderr:\n{}",
            path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn assert_npages(&self, path: &Path, expected: usize) {
        if !self.available {
            eprintln!(
                "qpdf unavailable; skipping qpdf --show-npages for {}",
                path.display()
            );
            return;
        }

        let output = Command::new("qpdf")
            .arg("--show-npages")
            .arg(path)
            .output()
            .unwrap_or_else(|err| {
                panic!("failed to run qpdf --show-npages {}: {err}", path.display())
            });
        assert!(
            output.status.success(),
            "qpdf --show-npages failed for {}\nstdout:\n{}\nstderr:\n{}",
            path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let actual = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse::<usize>()
            .unwrap_or_else(|err| {
                panic!(
                    "qpdf --show-npages returned invalid output for {}: {err}",
                    path.display()
                )
            });
        assert_eq!(
            actual,
            expected,
            "unexpected page count for {}",
            path.display()
        );
    }

    fn validate(&self, path: &Path, expected_pages: usize) {
        self.check_pdf(path);
        self.assert_npages(path, expected_pages);
    }

    /// Encrypt `source` into `dest` by shelling out to qpdf. Returns `false`
    /// when qpdf is unavailable so callers can skip the test.
    fn encrypt(
        &self,
        source: &Path,
        dest: &Path,
        user_password: &str,
        owner_password: &str,
        options: &[&str],
    ) -> bool {
        if !self.available {
            eprintln!(
                "qpdf unavailable; skipping encrypted fixture {}",
                dest.display()
            );
            return false;
        }

        let output = Command::new("qpdf")
            .arg("--allow-weak-crypto")
            .arg("--encrypt")
            .arg(user_password)
            .arg(owner_password)
            .args(options)
            .arg("--")
            .arg(source)
            .arg(dest)
            .output()
            .unwrap_or_else(|err| panic!("failed to run qpdf --encrypt: {err}"));
        assert!(
            output.status.success(),
            "qpdf --encrypt failed for {}\nstdout:\n{}\nstderr:\n{}",
            dest.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    fn assert_not_encrypted(&self, path: &Path) {
        if !self.available {
            eprintln!(
                "qpdf unavailable; skipping qpdf --is-encrypted for {}",
                path.display()
            );
            return;
        }

        let output = Command::new("qpdf")
            .arg("--is-encrypted")
            .arg(path)
            .output()
            .unwrap_or_else(|err| {
                panic!(
                    "failed to run qpdf --is-encrypted {}: {err}",
                    path.display()
                )
            });
        // qpdf --is-encrypted exits 0 for encrypted files and non-zero otherwise.
        assert!(
            !output.status.success(),
            "{} is unexpectedly encrypted",
            path.display()
        );
    }
}

/// Assert with lopdf that `path` is written without encryption, so it also
/// holds when qpdf is unavailable.
fn assert_decrypted(path: &Path) {
    let document = Document::load(path)
        .unwrap_or_else(|err| panic!("failed to load {}: {err}", path.display()));
    assert!(
        !document.is_encrypted() && !document.was_encrypted(),
        "{} should be written unencrypted",
        path.display()
    );
}

#[test]
fn byte_selection_matches_path_content_order_and_duplicates() {
    let temp = tempdir().unwrap();
    let qpdf = QpdfValidator::detect();
    let input = fixture("11-pages-objstm.pdf");
    let bytes = fs::read(&input).unwrap();
    let original = page_contents(&bytes);
    assert_eq!(
        page_count_from_bytes(&bytes).unwrap(),
        page_count(&input).unwrap()
    );

    // Exercise both the bounded walk and the document-relative walk.
    for (selection, expected) in [("3-1,3", [3, 2, 1, 3]), ("z,r2,1,z", [11, 10, 1, 11])] {
        let range = PageRangeGroup::parse(selection).unwrap();
        let path = temp.path().join("split.pdf");
        split(
            &input,
            &[SplitOutput {
                range: range.clone(),
                path: path.clone(),
            }],
        )
        .unwrap();
        let outputs = split_from_bytes(&bytes, &[SplitBytesOutput { range }]).unwrap();
        assert_eq!(outputs.len(), 1);
        let actual = page_contents(&outputs[0].pdf);
        assert_eq!(actual, expected.map(|n| original[n - 1].clone()));
        assert_eq!(actual, page_contents(&fs::read(path).unwrap()));
        let out = temp.path().join("bytes.pdf");
        fs::write(&out, &outputs[0].pdf).unwrap();
        qpdf.validate(&out, expected.len());
    }

    let ranges = vec![
        PageRangeGroup::parse("r2-z").unwrap(),
        PageRangeGroup::parse("2,2").unwrap(),
    ];
    let path = temp.path().join("merge.pdf");
    merge(
        &[
            MergeInput {
                path: input.clone(),
                ranges: ranges.clone(),
            },
            MergeInput::all(input),
        ],
        &path,
    )
    .unwrap();
    let merged = merge_from_bytes(&[
        MergeBytesInput {
            bytes: bytes.clone(),
            ranges,
        },
        MergeBytesInput::all(bytes),
    ])
    .unwrap();
    let mut expected = vec![
        original[9].clone(),
        original[10].clone(),
        original[1].clone(),
        original[1].clone(),
    ];
    expected.extend(original);
    assert_eq!(page_contents(&merged), expected);
    assert_eq!(page_contents(&fs::read(path).unwrap()), expected);
    let out = temp.path().join("merged-bytes.pdf");
    fs::write(&out, merged).unwrap();
    qpdf.validate(&out, expected.len());
}

#[test]
fn byte_chunks_match_path_outputs_in_input_order() {
    let temp = tempdir().unwrap();
    let input = fixture("11-pages.pdf");
    let bytes = fs::read(&input).unwrap();
    let original = page_contents(&bytes);
    for size in [1, 4, 20] {
        let options = SplitPagesOptions {
            pages_per_file: size,
            password: None,
        };
        let pattern = temp.path().join(format!("size-{size}-%d.pdf"));
        split_pages_with_options(&input, pattern.to_str().unwrap(), &options).unwrap();
        let chunks = split_pages_from_bytes(&bytes, &options).unwrap();
        assert_eq!(chunks.len(), original.len().div_ceil(size));
        let width = chunks.len().to_string().len();
        for (i, (output, expected)) in chunks.iter().zip(original.chunks(size)).enumerate() {
            assert_eq!(output.index, i);
            let path = temp
                .path()
                .join(format!("size-{size}-{:0width$}.pdf", i + 1));
            assert_eq!(page_contents(&output.pdf), expected);
            assert_eq!(page_contents(&fs::read(path).unwrap()), expected);
        }
    }
}

#[test]
fn byte_password_errors_identify_the_source_and_outputs_are_decrypted() {
    let bytes = fs::read(fixture("user-password.pdf")).unwrap();
    let selection = [SplitBytesOutput {
        range: PageRangeGroup::parse("2,1").unwrap(),
    }];
    let inputs = [
        MergeBytesInput::all(fs::read(fixture("owner-only.pdf")).unwrap()),
        MergeBytesInput::all(bytes.clone()),
    ];
    for password in [None, Some("wrong")] {
        for err in [
            pdq::page_count_from_bytes_with_password(&bytes, password).unwrap_err(),
            split_from_bytes_with_password(&bytes, &selection, password).unwrap_err(),
            split_pages_from_bytes(
                &bytes,
                &SplitPagesOptions {
                    password: password.map(str::to_owned),
                    ..Default::default()
                },
            )
            .unwrap_err(),
        ] {
            assert!(
                matches!(err, PdfOpsError::Password(ref msg) if msg.contains("<memory:0>")),
                "{err}"
            );
        }
        let err = merge_from_bytes_with_options(
            &inputs,
            MergeBytesOptions {
                password: password.map(str::to_owned),
            },
        )
        .unwrap_err();
        assert!(
            matches!(err, PdfOpsError::Password(ref msg) if msg.contains("<memory:1>")),
            "{err}"
        );
    }
    let expected = page_contents(&fs::read(fixture("11-pages.pdf")).unwrap());
    let split = split_from_bytes_with_password(&bytes, &selection, Some("user")).unwrap();
    assert_eq!(
        page_contents(&split[0].pdf),
        [expected[1].clone(), expected[0].clone()]
    );
    let chunks = split_pages_from_bytes(
        &bytes,
        &SplitPagesOptions {
            pages_per_file: 6,
            password: Some("user".into()),
        },
    )
    .unwrap();
    assert_eq!(page_contents(&chunks[0].pdf), expected[..6]);
    assert_eq!(page_contents(&chunks[1].pdf), expected[6..]);
    let merged = merge_from_bytes_with_options(
        &inputs,
        MergeBytesOptions {
            password: Some("user".into()),
        },
    )
    .unwrap();
    assert_eq!(
        page_contents(&merged),
        [expected.clone(), expected].concat()
    );
}

#[test]
fn open_byte_document_reuses_decrypted_input_across_range_errors() {
    let bytes = fs::read(fixture("user-password.pdf")).unwrap();
    assert!(matches!(
        PdfBytesDocument::open(&bytes),
        Err(PdfOpsError::Password(_))
    ));
    assert!(matches!(
        PdfBytesDocument::open_with_password(&bytes, Some("wrong")),
        Err(PdfOpsError::Password(_))
    ));
    let mut doc = PdfBytesDocument::open_with_password(&bytes, Some("user")).unwrap();
    assert_eq!(doc.page_count(), 11);
    let first = doc.extract(&PageRangeGroup::parse("1").unwrap()).unwrap();
    let err = doc
        .extract(&PageRangeGroup::parse("12").unwrap())
        .unwrap_err();
    assert!(matches!(
        err,
        PdfOpsError::Range(PageRangeError::OutOfBounds {
            page: 12,
            page_count: 11
        })
    ));
    let last = doc
        .extract(&PageRangeGroup::parse("z,r2,z").unwrap())
        .unwrap();
    drop(doc);
    drop(bytes);
    let original = page_contents(&fs::read(fixture("11-pages.pdf")).unwrap());
    assert_eq!(page_contents(&first), original[..1]);
    assert_eq!(
        page_contents(&last),
        [10, 9, 10].map(|n| original[n].clone())
    );
}

#[test]
fn byte_operations_reject_invalid_requests() {
    let bytes = fs::read(fixture("11-pages.pdf")).unwrap();
    let requests = ["1", "r12"].map(|s| SplitBytesOutput {
        range: PageRangeGroup::parse(s).unwrap(),
    });
    assert!(matches!(
        split_from_bytes(&bytes, &requests),
        Err(PdfOpsError::Range(PageRangeError::OutOfBounds { .. }))
    ));
    assert!(matches!(
        merge_from_bytes(&[]),
        Err(PdfOpsError::Range(PageRangeError::NoPages))
    ));
    assert!(matches!(
        split_pages_from_bytes(
            &bytes,
            &SplitPagesOptions {
                pages_per_file: 0,
                password: None
            }
        ),
        Err(PdfOpsError::InvalidStructure(_))
    ));
}

#[test]
fn byte_subsets_prune_unused_resources_and_whole_documents_keep_them() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("shared.pdf");
    write_shared_resources_fixture(&input, false);
    let bytes = fs::read(input).unwrap();
    let qpdf = QpdfValidator::detect();
    let path = temp.path().join("result.pdf");
    let range = PageRangeGroup::parse("1").unwrap();
    let split = split_from_bytes(
        &bytes,
        &[SplitBytesOutput {
            range: range.clone(),
        }],
    )
    .unwrap();
    let chunks = split_pages_from_bytes(&bytes, &SplitPagesOptions::default()).unwrap();
    let merged = merge_from_bytes(&[MergeBytesInput {
        bytes: bytes.clone(),
        ranges: vec![range],
    }])
    .unwrap();
    for subset in [&split[0].pdf, &chunks[0].pdf, &merged] {
        fs::write(&path, subset).unwrap();
        assert_page_resources(&path, &qpdf, &["X0"], &[]);
    }
    let whole = merge_from_bytes(&[MergeBytesInput::all(bytes)]).unwrap();
    fs::write(&path, whole).unwrap();
    assert_page_resources_in_document(
        &path,
        &qpdf,
        3,
        1,
        &["X0", "X1", "X2", "X3", "X4", "X5", "X6"],
        &["F1"],
    );
}

#[test]
fn split_writes_outputs_and_qpdf_validates_page_counts() {
    let temp = tempdir().unwrap();
    let first = temp.path().join("pages-1-3.pdf");
    let rest = temp.path().join("pages-4-z.pdf");

    split(
        &fixture("11-pages.pdf"),
        &[
            SplitOutput {
                range: PageRangeGroup::parse("1-3").unwrap(),
                path: first.clone(),
            },
            SplitOutput {
                range: PageRangeGroup::parse("4-z").unwrap(),
                path: rest.clone(),
            },
        ],
    )
    .unwrap();

    assert_written(&first);
    assert_written(&rest);

    let qpdf = QpdfValidator::detect();
    qpdf.validate(&first, 3);
    qpdf.validate(&rest, 8);
}

#[test]
fn page_count_cli_reports_total_pages() {
    let output = Command::new(env!("CARGO_BIN_EXE_pdq"))
        .arg("page-count")
        .arg(fixture("11-pages.pdf"))
        .output()
        .unwrap_or_else(|err| panic!("failed to run pdq page-count: {err}"));
    assert!(
        output.status.success(),
        "pdq page-count failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let reported = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<usize>()
        .expect("page-count should print an integer");
    assert_eq!(reported, 11);
}

#[test]
fn page_count_library_matches_object_stream_input() {
    // Object-stream (compressed xref) input exercises the lazy reader's
    // compressed-object path, mirroring the split-pages fixtures.
    assert_eq!(page_count(&fixture("11-pages-objstm.pdf")).unwrap(), 11);
}

#[test]
fn operations_handle_filter_abbreviations_in_xref_object_and_content_streams() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("filter-abbreviation.pdf");
    let split_output = temp.path().join("split.pdf");
    let merged = temp.path().join("merged.pdf");

    write_filter_abbreviation_pdf(&input);

    assert_eq!(page_count(&input).unwrap(), 1);
    assert_eq!(page_count_fast(&input).unwrap(), 1);

    split(
        &input,
        &[SplitOutput {
            range: PageRangeGroup::parse("1").unwrap(),
            path: split_output.clone(),
        }],
    )
    .unwrap();
    assert_written(&split_output);

    merge(
        &[MergeInput {
            path: input,
            ranges: vec![PageRangeGroup::parse("1").unwrap()],
        }],
        &merged,
    )
    .unwrap();
    assert_written(&merged);

    let qpdf = QpdfValidator::detect();
    qpdf.validate(&split_output, 1);
    qpdf.validate(&merged, 1);
    assert_page_resources(&split_output, &qpdf, &["X0"], &[]);
}

#[test]
fn page_count_fast_matches_strict_on_fixtures() {
    for name in ["11-pages.pdf", "11-pages-objstm.pdf"] {
        let path = fixture(name);
        let strict = page_count(&path)
            .unwrap_or_else(|err| panic!("strict page_count failed for {name}: {err}"));
        let fast = page_count_fast(&path)
            .unwrap_or_else(|err| panic!("page_count_fast failed for {name}: {err}"));
        assert_eq!(fast, strict, "fast and strict counts diverge for {name}");
        assert_eq!(fast, 11, "unexpected page count for {name}");
    }
}

#[test]
fn page_count_fast_falls_back_when_count_is_missing_or_malformed() {
    let temp = tempdir().unwrap();
    let cases: [(&str, Option<Object>); 4] = [
        ("missing", None),
        ("wrong-type", Some(Object::Name(b"three".to_vec()))),
        ("negative", Some(Object::Integer(-3))),
        // Far larger than the xref size (the fixture has ~6 objects): a page
        // needs at least one object, so this /Count is provably a lie.
        ("implausible", Some(Object::Integer(1_000_000))),
    ];
    for (label, count) in cases {
        let input = temp.path().join(format!("count-{label}.pdf"));
        write_three_page_pdf_with_count(&input, count);
        assert_eq!(
            page_count_fast(&input).unwrap(),
            3,
            "fast path must fall back to the walk for {label} /Count"
        );
        assert_eq!(
            page_count(&input).unwrap(),
            3,
            "strict walk must count real pages for {label} /Count"
        );
    }
}

#[test]
fn page_count_fast_trusts_plausible_count_by_design() {
    // Documented market semantics (same as `qpdf --show-npages`): a lying but
    // plausible /Count is trusted by the fast path and only caught by --strict.
    let temp = tempdir().unwrap();
    let input = temp.path().join("count-lying-plausible.pdf");
    write_three_page_pdf_with_count(&input, Some(Object::Integer(2)));

    assert_eq!(page_count_fast(&input).unwrap(), 2);
    assert_eq!(page_count(&input).unwrap(), 3);
}

#[test]
fn page_count_encrypted_inputs_behave_the_same_in_both_modes() {
    // A real user password is required: without it both modes fail with the
    // password error, never a wrong count.
    let needs_password = fixture("user-password.pdf");
    assert!(
        matches!(
            page_count(&needs_password).unwrap_err(),
            PdfOpsError::Password(_)
        ),
        "strict page_count must ask for a password"
    );
    assert!(
        matches!(
            page_count_fast(&needs_password).unwrap_err(),
            PdfOpsError::Password(_)
        ),
        "page_count_fast must ask for a password"
    );

    // Owner-password-only files decrypt with the empty user password and must
    // count identically in fast and strict modes.
    let owner_only = fixture("owner-only.pdf");
    assert_eq!(page_count(&owner_only).unwrap(), 11);
    assert_eq!(page_count_fast(&owner_only).unwrap(), 11);
}

#[test]
fn merge_cli_writes_output_and_qpdf_validates_page_count() {
    let temp = tempdir().unwrap();
    let first = temp.path().join("pages-1-3.pdf");
    let rest = temp.path().join("pages-4-z.pdf");
    let merged = temp.path().join("merged.pdf");

    split(
        &fixture("11-pages.pdf"),
        &[
            SplitOutput {
                range: PageRangeGroup::parse("1-3").unwrap(),
                path: first.clone(),
            },
            SplitOutput {
                range: PageRangeGroup::parse("4-z").unwrap(),
                path: rest.clone(),
            },
        ],
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_pdq"))
        .arg("merge")
        .arg("--output")
        .arg(&merged)
        .arg(&first)
        .arg(&rest)
        .output()
        .unwrap_or_else(|err| panic!("failed to run pdq merge: {err}"));
    assert!(
        output.status.success(),
        "pdq merge failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert_written(&merged);

    let qpdf = QpdfValidator::detect();
    qpdf.validate(&merged, 11);
}

#[test]
fn merge_library_writes_selected_ranges_and_qpdf_validates_page_count() {
    let temp = tempdir().unwrap();
    let merged = temp.path().join("selected-ranges.pdf");

    merge(
        &[MergeInput {
            path: fixture("11-pages.pdf"),
            ranges: vec![
                PageRangeGroup::parse("1-2").unwrap(),
                PageRangeGroup::parse("10-z").unwrap(),
            ],
        }],
        &merged,
    )
    .unwrap();

    assert_written(&merged);

    let qpdf = QpdfValidator::detect();
    qpdf.validate(&merged, 4);
}

#[test]
fn merge_library_rejects_empty_inputs() {
    let temp = tempdir().unwrap();
    let merged = temp.path().join("merged.pdf");

    let error = merge(&[], &merged).unwrap_err();

    assert!(matches!(error, PdfOpsError::Range(_)));
    assert!(!merged.exists());
}

#[test]
fn merge_with_preserve_whole_single_input_copies_bytes() {
    let temp = tempdir().unwrap();
    let input = fixture("11-pages.pdf");
    let merged = temp.path().join("merged.pdf");

    merge_with_options(
        &[MergeInput::all(&input)],
        &merged,
        MergeOptions {
            preserve_whole_single_input: true,
            ..MergeOptions::default()
        },
    )
    .unwrap();

    assert_eq!(fs::read(&merged).unwrap(), fs::read(&input).unwrap());
}

#[test]
fn merge_with_preserve_whole_single_input_does_not_truncate_same_file() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("in-place.pdf");
    fs::copy(fixture("11-pages.pdf"), &input).unwrap();

    merge_with_options(
        &[MergeInput::all(&input)],
        &input,
        MergeOptions {
            preserve_whole_single_input: true,
            ..MergeOptions::default()
        },
    )
    .unwrap();

    assert_written(&input);

    let qpdf = QpdfValidator::detect();
    qpdf.validate(&input, 11);
}

#[test]
fn split_duplicate_page_range_writes_distinct_valid_pages() {
    let temp = tempdir().unwrap();
    let repeated = temp.path().join("repeated.pdf");

    split(
        &fixture("11-pages.pdf"),
        &[SplitOutput {
            range: PageRangeGroup::parse("1,1,2").unwrap(),
            path: repeated.clone(),
        }],
    )
    .unwrap();

    assert_written(&repeated);

    let qpdf = QpdfValidator::detect();
    qpdf.validate(&repeated, 3);
}

#[test]
fn split_pages_writes_one_output_per_page() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("page-%d.pdf");

    split_pages(&fixture("11-pages.pdf"), pattern.to_str().unwrap()).unwrap();

    let qpdf = QpdfValidator::detect();
    for page in 1..=11 {
        let path = temp.path().join(format!("page-{page:02}.pdf"));
        assert_written(&path);
        qpdf.validate(&path, 1);
    }
}

#[test]
fn split_pages_cli_writes_one_output_per_page() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("cli-page-%d.pdf");

    let output = Command::new(env!("CARGO_BIN_EXE_pdq"))
        .arg("split-pages")
        .arg(fixture("11-pages.pdf"))
        .arg("--output")
        .arg(&pattern)
        .output()
        .unwrap_or_else(|err| panic!("failed to run pdq split-pages: {err}"));
    assert!(
        output.status.success(),
        "pdq split-pages failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let qpdf = QpdfValidator::detect();
    for page in 1..=11 {
        let path = temp.path().join(format!("cli-page-{page:02}.pdf"));
        assert_written(&path);
        qpdf.validate(&path, 1);
    }
}

#[test]
fn split_pages_with_options_chunks_pages_and_qpdf_validates_page_counts() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("five-pages.pdf");
    let pattern = temp.path().join("chunk-%d.pdf");

    write_simple_pdf(&input, 5);
    split_pages_with_options(
        &input,
        pattern.to_str().unwrap(),
        &SplitPagesOptions {
            pages_per_file: 2,
            ..SplitPagesOptions::default()
        },
    )
    .unwrap();

    let qpdf = QpdfValidator::detect();
    for (chunk, expected_pages) in [(1, 2), (2, 2), (3, 1)] {
        let path = temp.path().join(format!("chunk-{chunk}.pdf"));
        assert_written(&path);
        qpdf.validate(&path, expected_pages);
    }
    assert!(!temp.path().join("chunk-4.pdf").exists());
}

#[test]
fn split_pages_with_options_larger_than_page_count_writes_single_output() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("five-pages.pdf");
    let pattern = temp.path().join("all-%d.pdf");

    write_simple_pdf(&input, 5);
    split_pages_with_options(
        &input,
        pattern.to_str().unwrap(),
        &SplitPagesOptions {
            pages_per_file: 9,
            ..SplitPagesOptions::default()
        },
    )
    .unwrap();

    let output = temp.path().join("all-1.pdf");
    assert_written(&output);
    QpdfValidator::detect().validate(&output, 5);
    assert!(!temp.path().join("all-2.pdf").exists());
}

#[test]
fn split_pages_with_options_rejects_zero_pages_per_file() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("should-not-exist-%d.pdf");

    let error = split_pages_with_options(
        &fixture("11-pages.pdf"),
        pattern.to_str().unwrap(),
        &SplitPagesOptions {
            pages_per_file: 0,
            ..SplitPagesOptions::default()
        },
    )
    .unwrap_err();

    assert!(matches!(error, PdfOpsError::InvalidStructure(_)));
    assert!(!temp.path().join("should-not-exist-1.pdf").exists());
}

#[test]
fn split_pages_with_options_pads_numbers_to_chunk_count_width() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("twelve-pages.pdf");

    write_simple_pdf(&input, 12);

    let per_page_pattern = temp.path().join("page-%d.pdf");
    split_pages_with_options(
        &input,
        per_page_pattern.to_str().unwrap(),
        &SplitPagesOptions {
            pages_per_file: 1,
            ..SplitPagesOptions::default()
        },
    )
    .unwrap();
    for page in 1..=12 {
        assert_written(&temp.path().join(format!("page-{page:02}.pdf")));
    }

    let chunk_pattern = temp.path().join("chunk-%d.pdf");
    split_pages_with_options(
        &input,
        chunk_pattern.to_str().unwrap(),
        &SplitPagesOptions {
            pages_per_file: 5,
            ..SplitPagesOptions::default()
        },
    )
    .unwrap();

    let qpdf = QpdfValidator::detect();
    for (chunk, expected_pages) in [(1, 5), (2, 5), (3, 2)] {
        let path = temp.path().join(format!("chunk-{chunk}.pdf"));
        assert_written(&path);
        qpdf.validate(&path, expected_pages);
    }
    assert!(!temp.path().join("chunk-4.pdf").exists());
}

#[test]
fn split_pages_with_options_chunks_and_decrypts_user_password_input() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("chunk-%d.pdf");

    // pages_per_file and password must compose: chunk while decrypting.
    split_pages_with_options(
        &fixture("user-password.pdf"),
        pattern.to_str().unwrap(),
        &SplitPagesOptions {
            pages_per_file: 3,
            password: Some("user".to_string()),
        },
    )
    .unwrap();

    let qpdf = QpdfValidator::detect();
    for (chunk, expected_pages) in [(1, 3), (2, 3), (3, 3), (4, 2)] {
        let path = temp.path().join(format!("chunk-{chunk}.pdf"));
        assert_written(&path);
        assert_decrypted(&path);
        qpdf.validate(&path, expected_pages);
        qpdf.assert_not_encrypted(&path);
    }
    assert!(!temp.path().join("chunk-5.pdf").exists());
}

#[test]
fn split_pages_writes_object_stream_input() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("obj-page-%d.pdf");
    split_pages(&fixture("11-pages-objstm.pdf"), pattern.to_str().unwrap()).unwrap();

    let qpdf = QpdfValidator::detect();
    for page in 1..=11 {
        let path = temp.path().join(format!("obj-page-{page:02}.pdf"));
        assert_written(&path);
        qpdf.validate(&path, 1);
    }
}

#[test]
fn split_pages_treats_missing_references_as_null() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("dangling-reference.pdf");
    let pattern = temp.path().join("dangling-page-%d.pdf");

    write_one_page_pdf_with_dangling_reference(&input);
    split_pages(&input, pattern.to_str().unwrap()).unwrap();

    let output = temp.path().join("dangling-page-1.pdf");
    assert_written(&output);
    QpdfValidator::detect().validate(&output, 1);
}

#[test]
fn split_pages_prunes_shared_page_resources() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("shared-resources.pdf");
    let pattern = temp.path().join("pruned-page-%d.pdf");

    write_shared_resources_fixture(&input, false);
    split_pages(&input, pattern.to_str().unwrap()).unwrap();

    let qpdf = QpdfValidator::detect();
    assert_page_resources(&temp.path().join("pruned-page-1.pdf"), &qpdf, &["X0"], &[]);
    assert_page_resources(
        &temp.path().join("pruned-page-2.pdf"),
        &qpdf,
        &["X1"],
        &["F1"],
    );
    assert_page_resources(&temp.path().join("pruned-page-3.pdf"), &qpdf, &["X2"], &[]);
}

#[test]
fn merge_whole_document_keeps_shared_page_resources() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("shared-resources.pdf");
    let merged = temp.path().join("merged.pdf");

    write_shared_resources_fixture(&input, false);
    merge(&[MergeInput::all(&input)], &merged).unwrap();

    assert_page_resources_in_document(
        &merged,
        &QpdfValidator::detect(),
        3,
        1,
        &["X0", "X1", "X2", "X3", "X4", "X5", "X6"],
        &["F1"],
    );
}

#[test]
fn merge_selected_ranges_prunes_shared_page_resources() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("shared-resources.pdf");
    let merged = temp.path().join("merged-range.pdf");

    write_shared_resources_fixture(&input, false);
    merge(
        &[MergeInput {
            path: input,
            ranges: vec![PageRangeGroup::parse("1").unwrap()],
        }],
        &merged,
    )
    .unwrap();

    assert_page_resources(&merged, &QpdfValidator::detect(), &["X0"], &[]);
}

#[test]
fn split_pages_falls_back_when_content_stream_is_malformed() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("malformed-content.pdf");
    let pattern = temp.path().join("fallback-page-%d.pdf");

    write_shared_resources_fixture(&input, true);
    split_pages(&input, pattern.to_str().unwrap()).unwrap();

    let qpdf = QpdfValidator::detect();
    assert_page_resources(
        &temp.path().join("fallback-page-1.pdf"),
        &qpdf,
        &["X0", "X1", "X2", "X3", "X4", "X5", "X6"],
        &["F1"],
    );
}

#[test]
fn split_pages_falls_back_when_form_with_resources_uses_page_font() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("form-missing-font.pdf");
    let pattern = temp.path().join("form-fallback-%d.pdf");

    write_form_font_fixture(&input, true);
    split_pages(&input, pattern.to_str().unwrap()).unwrap();

    assert_page_resources(
        &temp.path().join("form-fallback-1.pdf"),
        &QpdfValidator::detect(),
        &["X0", "X1", "X2", "X3", "X4", "X5", "X6"],
        &["F1"],
    );
}

#[test]
fn split_pages_keeps_page_font_used_by_form_without_resources() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("form-inherits-font.pdf");
    let pattern = temp.path().join("form-inherits-%d.pdf");

    write_form_font_fixture(&input, false);
    split_pages(&input, pattern.to_str().unwrap()).unwrap();

    assert_page_resources(
        &temp.path().join("form-inherits-1.pdf"),
        &QpdfValidator::detect(),
        &["X0"],
        &["F1"],
    );
}

#[test]
fn split_requires_password_for_user_password_inputs() {
    let temp = tempdir().unwrap();
    let output = temp.path().join("should-not-exist.pdf");

    let error = split(
        &fixture("user-password.pdf"),
        &[SplitOutput {
            range: PageRangeGroup::parse("1").unwrap(),
            path: output.clone(),
        }],
    )
    .unwrap_err();

    assert!(matches!(error, PdfOpsError::Password(_)));
    assert!(
        error.to_string().contains("--password"),
        "error should point at --password: {error}"
    );
    assert!(!output.exists());
}

#[test]
fn split_pages_requires_password_for_user_password_inputs() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("should-not-exist-%d.pdf");

    let error = split_pages(&fixture("user-password.pdf"), pattern.to_str().unwrap()).unwrap_err();

    assert!(matches!(error, PdfOpsError::Password(_)));
    assert!(
        error.to_string().contains("--password"),
        "error should point at --password: {error}"
    );
    assert!(!temp.path().join("should-not-exist-1.pdf").exists());
}

#[test]
fn split_pages_rejects_wrong_password_with_invalid_password_error() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("should-not-exist-%d.pdf");

    let error = split_pages_with_password(
        &fixture("user-password.pdf"),
        pattern.to_str().unwrap(),
        Some("wrong"),
    )
    .unwrap_err();

    assert!(matches!(error, PdfOpsError::Password(_)));
    assert!(
        error.to_string().contains("invalid password"),
        "error should report an invalid password: {error}"
    );
    assert!(!temp.path().join("should-not-exist-1.pdf").exists());
}

#[test]
fn page_count_reads_owner_only_encrypted_input_without_password() {
    assert_eq!(page_count(&fixture("owner-only.pdf")).unwrap(), 11);
}

#[test]
fn page_count_with_password_reads_user_password_input() {
    assert_eq!(
        page_count_with_password(&fixture("user-password.pdf"), Some("user")).unwrap(),
        11
    );
}

#[test]
fn split_with_password_decrypts_user_password_input() {
    let temp = tempdir().unwrap();
    let output = temp.path().join("decrypted-1-3.pdf");

    split_with_password(
        &fixture("user-password.pdf"),
        &[SplitOutput {
            range: PageRangeGroup::parse("1-3").unwrap(),
            path: output.clone(),
        }],
        Some("user"),
    )
    .unwrap();

    assert_written(&output);
    assert_decrypted(&output);
    let qpdf = QpdfValidator::detect();
    qpdf.validate(&output, 3);
    qpdf.assert_not_encrypted(&output);
}

#[test]
fn split_pages_decrypts_owner_only_encrypted_input_without_password() {
    let temp = tempdir().unwrap();
    let pattern = temp.path().join("owner-only-%d.pdf");

    split_pages(&fixture("owner-only.pdf"), pattern.to_str().unwrap()).unwrap();

    let qpdf = QpdfValidator::detect();
    for page in 1..=11 {
        let path = temp.path().join(format!("owner-only-{page:02}.pdf"));
        assert_written(&path);
        assert_decrypted(&path);
        qpdf.validate(&path, 1);
        qpdf.assert_not_encrypted(&path);
    }
}

#[test]
fn merge_decrypts_owner_only_encrypted_input_without_password() {
    let temp = tempdir().unwrap();
    let output = temp.path().join("merged.pdf");

    merge(
        &[
            MergeInput::all(fixture("owner-only.pdf")),
            MergeInput::all(fixture("11-pages.pdf")),
        ],
        &output,
    )
    .unwrap();

    assert_written(&output);
    assert_decrypted(&output);
    let qpdf = QpdfValidator::detect();
    qpdf.validate(&output, 22);
    qpdf.assert_not_encrypted(&output);
}

#[test]
fn merge_preserve_whole_single_encrypted_input_rewrites_decrypted() {
    let temp = tempdir().unwrap();
    let output = temp.path().join("merged.pdf");

    // The byte-copy fast path must not apply: it would keep the output
    // encrypted, while outputs are always written decrypted.
    merge_with_options(
        &[MergeInput::all(fixture("owner-only.pdf"))],
        &output,
        MergeOptions {
            preserve_whole_single_input: true,
            ..MergeOptions::default()
        },
    )
    .unwrap();

    assert_written(&output);
    assert_decrypted(&output);
    let qpdf = QpdfValidator::detect();
    qpdf.validate(&output, 11);
    qpdf.assert_not_encrypted(&output);
}

#[test]
fn merge_with_password_merges_ranges_from_user_password_input() {
    let temp = tempdir().unwrap();
    let output = temp.path().join("merged-ranges.pdf");

    merge_with_options(
        &[MergeInput {
            path: fixture("user-password.pdf"),
            ranges: vec![PageRangeGroup::parse("1-2").unwrap()],
        }],
        &output,
        MergeOptions {
            password: Some("user".to_string()),
            ..MergeOptions::default()
        },
    )
    .unwrap();

    assert_written(&output);
    assert_decrypted(&output);
    let qpdf = QpdfValidator::detect();
    qpdf.validate(&output, 2);
    qpdf.assert_not_encrypted(&output);
}

#[test]
fn split_pages_decrypts_aes128_encrypted_input() {
    let qpdf = QpdfValidator::detect();
    let temp = tempdir().unwrap();
    let encrypted = temp.path().join("aes128.pdf");
    if !qpdf.encrypt(
        &fixture("11-pages.pdf"),
        &encrypted,
        "",
        "ownerpw",
        &["128", "--use-aes=y"],
    ) {
        return;
    }

    let pattern = temp.path().join("aes128-%d.pdf");
    split_pages(&encrypted, pattern.to_str().unwrap()).unwrap();

    for page in 1..=11 {
        let path = temp.path().join(format!("aes128-{page:02}.pdf"));
        assert_written(&path);
        assert_decrypted(&path);
        qpdf.validate(&path, 1);
        qpdf.assert_not_encrypted(&path);
    }
}

#[test]
fn split_decrypts_rc4_encrypted_input() {
    let qpdf = QpdfValidator::detect();
    let temp = tempdir().unwrap();
    let encrypted = temp.path().join("rc4.pdf");
    if !qpdf.encrypt(
        &fixture("11-pages.pdf"),
        &encrypted,
        "",
        "ownerpw",
        &["128", "--use-aes=n"],
    ) {
        return;
    }

    let output = temp.path().join("rc4-1-3.pdf");
    split(
        &encrypted,
        &[SplitOutput {
            range: PageRangeGroup::parse("1-3").unwrap(),
            path: output.clone(),
        }],
    )
    .unwrap();

    assert_written(&output);
    assert_decrypted(&output);
    qpdf.validate(&output, 3);
    qpdf.assert_not_encrypted(&output);
}

#[test]
fn merge_with_password_decrypts_aes256_user_password_input() {
    let qpdf = QpdfValidator::detect();
    let temp = tempdir().unwrap();
    let encrypted = temp.path().join("aes256-user.pdf");
    if !qpdf.encrypt(
        &fixture("11-pages.pdf"),
        &encrypted,
        "userpw",
        "ownerpw",
        &["256"],
    ) {
        return;
    }

    let output = temp.path().join("merged.pdf");
    merge_with_options(
        &[MergeInput::all(&encrypted)],
        &output,
        MergeOptions {
            password: Some("userpw".to_string()),
            ..MergeOptions::default()
        },
    )
    .unwrap();

    assert_written(&output);
    assert_decrypted(&output);
    qpdf.validate(&output, 11);
    qpdf.assert_not_encrypted(&output);
}

#[test]
fn split_resolves_all_ranges_before_writing_any_output() {
    let temp = tempdir().unwrap();
    let first = temp.path().join("first.pdf");
    let bad = temp.path().join("bad.pdf");

    let error = split(
        &fixture("11-pages.pdf"),
        &[
            SplitOutput {
                range: PageRangeGroup::parse("1-3").unwrap(),
                path: first.clone(),
            },
            SplitOutput {
                range: PageRangeGroup::parse("99").unwrap(),
                path: bad.clone(),
            },
        ],
    )
    .unwrap_err();

    assert!(matches!(error, PdfOpsError::Range(_)));
    assert!(!first.exists());
    assert!(!bad.exists());
}

#[test]
fn split_rejects_duplicate_output_paths_before_writing() {
    let temp = tempdir().unwrap();
    let duplicate = temp.path().join("duplicate.pdf");

    let error = split(
        &fixture("11-pages.pdf"),
        &[
            SplitOutput {
                range: PageRangeGroup::parse("1").unwrap(),
                path: duplicate.clone(),
            },
            SplitOutput {
                range: PageRangeGroup::parse("2").unwrap(),
                path: duplicate.clone(),
            },
        ],
    )
    .unwrap_err();

    assert!(matches!(error, PdfOpsError::InvalidStructure(_)));
    assert!(!duplicate.exists());
}

/// Three real leaf pages; the root /Pages carries `count` verbatim as /Count
/// (or omits the key entirely) so tests can probe the trusted-count fast path.
fn write_filter_abbreviation_pdf(path: &Path) {
    let mut pdf = Vec::new();
    let mut offsets = [0usize; 11];

    pdf.extend_from_slice(b"%PDF-1.5\n%\xff\xff\xff\xff\n");

    let (object_stream, first) = object_stream_content(&[
        (2, b"<< /Type /Catalog /Pages 3 0 R >>".as_slice()),
        (3, b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>".as_slice()),
        (
            4,
            b"<< /Type /Page /Parent 3 0 R /MediaBox [0 0 100 100] \
              /Resources 5 0 R /Contents 7 0 R >>"
                .as_slice(),
        ),
        (
            5,
            b"<< /XObject << /X0 8 0 R /X1 9 0 R /X2 9 0 R /X3 9 0 R \
              /X4 9 0 R /X5 9 0 R /X6 9 0 R >> >>"
                .as_slice(),
        ),
    ]);
    let compressed_object_stream = zlib_compress(&object_stream);
    offsets[1] = push_stream_object(
        &mut pdf,
        1,
        &format!("/Type /ObjStm /Filter /Fl /N 4 /First {first}"),
        &compressed_object_stream,
    );

    let compressed_content = zlib_compress(b"q /X0 Do Q");
    offsets[7] = push_stream_object(&mut pdf, 7, "/Filter /Fl", &compressed_content);
    offsets[8] = push_stream_object(
        &mut pdf,
        8,
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << >>",
        b"q Q",
    );
    offsets[9] = push_stream_object(
        &mut pdf,
        9,
        "/Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << >>",
        b"q Q",
    );

    offsets[10] = pdf.len();
    let mut xref_rows = Vec::new();
    push_xref_row(&mut xref_rows, 0, 0, u16::MAX);
    push_xref_row(&mut xref_rows, 1, offsets[1] as u32, 0);
    for (index, object_number) in (2u16..=5).enumerate() {
        assert_eq!(object_number as usize, index + 2);
        push_xref_row(&mut xref_rows, 2, 1, index as u16);
    }
    push_xref_row(&mut xref_rows, 0, 0, u16::MAX);
    push_xref_row(&mut xref_rows, 1, offsets[7] as u32, 0);
    push_xref_row(&mut xref_rows, 1, offsets[8] as u32, 0);
    push_xref_row(&mut xref_rows, 1, offsets[9] as u32, 0);
    push_xref_row(&mut xref_rows, 1, offsets[10] as u32, 0);

    let compressed_xref = zlib_compress(&xref_rows);
    push_stream_object(
        &mut pdf,
        10,
        "/Type /XRef /Filter /Fl /Size 11 /Index [0 11] /W [1 4 2] /Root 2 0 R",
        &compressed_xref,
    );
    write!(pdf, "startxref\n{}\n%%EOF\n", offsets[10]).unwrap();

    fs::write(path, pdf).unwrap_or_else(|err| {
        panic!(
            "failed to write filter abbreviation fixture {}: {err}",
            path.display()
        )
    });
}

fn object_stream_content(objects: &[(u32, &[u8])]) -> (Vec<u8>, usize) {
    let mut header = Vec::new();
    let mut body = Vec::new();
    for (object_number, object) in objects {
        write!(header, "{object_number} {} ", body.len()).unwrap();
        body.extend_from_slice(object);
        body.push(b'\n');
    }
    let first = header.len();
    header.extend_from_slice(&body);
    (header, first)
}

fn push_stream_object(pdf: &mut Vec<u8>, id: u32, dict_entries: &str, content: &[u8]) -> usize {
    let offset = pdf.len();
    write!(
        pdf,
        "{id} 0 obj\n<< {dict_entries} /Length {} >>\nstream\n",
        content.len()
    )
    .unwrap();
    pdf.extend_from_slice(content);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");
    offset
}

fn push_xref_row(rows: &mut Vec<u8>, entry_type: u8, second: u32, third: u16) {
    rows.push(entry_type);
    rows.extend_from_slice(&second.to_be_bytes());
    rows.extend_from_slice(&third.to_be_bytes());
}

fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn write_three_page_pdf_with_count(path: &Path, count: Option<Object>) {
    let mut document = Document::with_version("1.7");
    let catalog_id = document.new_object_id();
    let pages_id = document.new_object_id();
    let page_ids: Vec<_> = (0..3).map(|_| document.new_object_id()).collect();

    document.objects.insert(
        catalog_id,
        dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }
        .into(),
    );
    let mut pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => Object::Array(page_ids.iter().copied().map(Object::Reference).collect()),
    };
    if let Some(count) = count {
        pages_dict.set("Count", count);
    }
    document.objects.insert(pages_id, pages_dict.into());
    for page_id in page_ids {
        document.objects.insert(
            page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => Object::Array(vec![0.into(), 0.into(), 100.into(), 100.into()]),
                "Resources" => dictionary! {},
            }
            .into(),
        );
    }
    document.trailer.set("Root", catalog_id);
    document
        .save(path)
        .unwrap_or_else(|err| panic!("failed to save page-count fixture: {err}"));
}

fn write_simple_pdf(path: &Path, page_count: usize) {
    let mut document = Document::with_version("1.7");
    let catalog_id = document.new_object_id();
    let pages_id = document.new_object_id();

    let kids = (0..page_count)
        .map(|_| {
            let content_id = document.add_object(Object::Stream(Stream::new(
                Dictionary::new(),
                b"q Q".to_vec(),
            )));
            let page_id = document.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => Object::Array(vec![0.into(), 0.into(), 100.into(), 100.into()]),
                "Resources" => dictionary! {},
                "Contents" => content_id,
            });
            Object::Reference(page_id)
        })
        .collect::<Vec<_>>();

    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(kids),
            "Count" => page_count as i64,
        }
        .into(),
    );
    document.objects.insert(
        catalog_id,
        dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }
        .into(),
    );
    document.trailer.set("Root", catalog_id);
    document
        .save(path)
        .unwrap_or_else(|err| panic!("failed to save simple fixture: {err}"));
}

fn write_one_page_pdf_with_dangling_reference(path: &Path) {
    let mut document = Document::with_version("1.7");
    let catalog_id = document.new_object_id();
    let pages_id = document.new_object_id();
    let page_id = document.new_object_id();

    document.objects.insert(
        catalog_id,
        dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(vec![Object::Reference(page_id)]),
            "Count" => 1,
        }
        .into(),
    );
    document.objects.insert(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => Object::Array(vec![0.into(), 0.into(), 100.into(), 100.into()]),
            "Resources" => dictionary! {},
            "Foo" => Object::Reference((99, 0)),
        }
        .into(),
    );
    document.trailer.set("Root", catalog_id);
    document
        .save(path)
        .unwrap_or_else(|err| panic!("failed to save dangling-reference fixture: {err}"));
}

fn write_shared_resources_fixture(path: &Path, malformed_first_page: bool) {
    let mut document = Document::with_version("1.7");
    let catalog_id = document.new_object_id();
    let pages_id = document.new_object_id();
    let resources_id = document.new_object_id();
    let font_id = document.new_object_id();
    let x0_id = document.new_object_id();
    let x1_id = document.new_object_id();
    let x2_id = document.new_object_id();
    let page1_id = document.new_object_id();
    let page2_id = document.new_object_id();
    let page3_id = document.new_object_id();
    let content1_id = document.new_object_id();
    let content2_id = document.new_object_id();
    let content3_id = document.new_object_id();

    document.objects.insert(
        catalog_id,
        dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(vec![
                Object::Reference(page1_id),
                Object::Reference(page2_id),
                Object::Reference(page3_id),
            ]),
            "Count" => 3,
        }
        .into(),
    );
    document.objects.insert(
        resources_id,
        dictionary! {
            "Font" => dictionary! {
                "F1" => font_id,
            },
            "XObject" => dictionary! {
                "X0" => x0_id,
                "X1" => x1_id,
                "X2" => x2_id,
                "X3" => x0_id,
                "X4" => x1_id,
                "X5" => x2_id,
                "X6" => x0_id,
            },
            "ProcSet" => Object::Array(vec![Object::Name(b"PDF".to_vec()), Object::Name(b"Text".to_vec())]),
        }
        .into(),
    );
    document.objects.insert(
        font_id,
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        }
        .into(),
    );

    for (id, label) in [
        (x0_id, b"0".as_slice()),
        (x1_id, b"1".as_slice()),
        (x2_id, b"2".as_slice()),
    ] {
        document.objects.insert(
            id,
            Object::Stream(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => Object::Array(vec![0.into(), 0.into(), 10.into(), 10.into()]),
                    "Resources" => dictionary! {},
                },
                [b"q ".as_slice(), label, b" 0 0 rg Q".as_slice()].concat(),
            )),
        );
    }

    let page1_content = if malformed_first_page {
        b"q /X0 Do @@@ Q".as_slice()
    } else {
        b"q /X0 Do Q".as_slice()
    };
    document.objects.insert(
        content1_id,
        Object::Stream(Stream::new(Dictionary::new(), page1_content.to_vec())),
    );
    document.objects.insert(
        content2_id,
        Object::Stream(Stream::new(
            Dictionary::new(),
            b"BT /F1 12 Tf ET q /X1 Do Q".to_vec(),
        )),
    );
    document.objects.insert(
        content3_id,
        Object::Stream(Stream::new(Dictionary::new(), b"q /X2 Do Q".to_vec())),
    );

    for (page_id, content_id) in [
        (page1_id, content1_id),
        (page2_id, content2_id),
        (page3_id, content3_id),
    ] {
        document.objects.insert(
            page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => Object::Array(vec![0.into(), 0.into(), 100.into(), 100.into()]),
                "Resources" => resources_id,
                "Contents" => content_id,
            }
            .into(),
        );
    }
    document.trailer.set("Root", catalog_id);
    document
        .save(path)
        .unwrap_or_else(|err| panic!("failed to save shared-resources fixture: {err}"));
}

fn write_form_font_fixture(path: &Path, form_has_own_resources: bool) {
    let mut document = Document::with_version("1.7");
    let catalog_id = document.new_object_id();
    let pages_id = document.new_object_id();
    let resources_id = document.new_object_id();
    let font_id = document.new_object_id();
    let form_id = document.new_object_id();
    let page_id = document.new_object_id();
    let content_id = document.new_object_id();

    document.objects.insert(
        catalog_id,
        dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        }
        .into(),
    );
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(vec![Object::Reference(page_id)]),
            "Count" => 1,
        }
        .into(),
    );
    document.objects.insert(
        resources_id,
        dictionary! {
            "Font" => dictionary! {
                "F1" => font_id,
            },
            "XObject" => dictionary! {
                "X0" => form_id,
                "X1" => form_id,
                "X2" => form_id,
                "X3" => form_id,
                "X4" => form_id,
                "X5" => form_id,
                "X6" => form_id,
            },
        }
        .into(),
    );
    document.objects.insert(
        font_id,
        dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        }
        .into(),
    );
    let mut form_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => Object::Array(vec![0.into(), 0.into(), 10.into(), 10.into()]),
    };
    if form_has_own_resources {
        form_dict.set("Resources", dictionary! {});
    }
    document.objects.insert(
        form_id,
        Object::Stream(Stream::new(form_dict, b"BT /F1 12 Tf ET".to_vec())),
    );
    document.objects.insert(
        content_id,
        Object::Stream(Stream::new(Dictionary::new(), b"q /X0 Do Q".to_vec())),
    );
    document.objects.insert(
        page_id,
        dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => Object::Array(vec![0.into(), 0.into(), 100.into(), 100.into()]),
            "Resources" => resources_id,
            "Contents" => content_id,
        }
        .into(),
    );
    document.trailer.set("Root", catalog_id);
    document
        .save(path)
        .unwrap_or_else(|err| panic!("failed to save form-font fixture: {err}"));
}

fn assert_page_resources(path: &Path, qpdf: &QpdfValidator, xobjects: &[&str], fonts: &[&str]) {
    assert_page_resources_in_document(path, qpdf, 1, 1, xobjects, fonts);
}

fn assert_page_resources_in_document(
    path: &Path,
    qpdf: &QpdfValidator,
    expected_pages: usize,
    page_number: u32,
    xobjects: &[&str],
    fonts: &[&str],
) {
    assert_written(path);
    qpdf.validate(path, expected_pages);

    let document = Document::load(path)
        .unwrap_or_else(|err| panic!("failed to load split output {}: {err}", path.display()));
    let pages = document.get_pages();
    let page_id = pages
        .get(&page_number)
        .copied()
        .unwrap_or_else(|| panic!("missing page {page_number} in {}", path.display()));
    let page = document
        .get_object(page_id)
        .unwrap_or_else(|err| panic!("failed to read page object {}: {err}", path.display()))
        .as_dict()
        .unwrap_or_else(|_| panic!("page object is not a dictionary in {}", path.display()));
    let resources_obj = page
        .get(b"Resources")
        .unwrap_or_else(|_| panic!("page resources missing in {}", path.display()));
    let resources_owner;
    let resources = match resources_obj {
        Object::Dictionary(dict) => dict,
        Object::Reference(id) => {
            resources_owner = document
                .get_object(*id)
                .unwrap_or_else(|err| panic!("failed to dereference resources: {err}"));
            resources_owner
                .as_dict()
                .unwrap_or_else(|_| panic!("page resources reference is not a dictionary"))
        }
        _ => panic!("page resources are not a dictionary in {}", path.display()),
    };
    assert_resource_keys(resources, b"XObject", xobjects, path);
    assert_resource_keys(resources, b"Font", fonts, path);
}

fn assert_resource_keys(resources: &lopdf::Dictionary, key: &[u8], expected: &[&str], path: &Path) {
    let names = resources
        .get(key)
        .and_then(Object::as_dict)
        .map(|dict| {
            dict.iter()
                .map(|(name, _)| String::from_utf8_lossy(name).to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut names = names;
    names.sort();
    let mut expected = expected
        .iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(
        names,
        expected,
        "unexpected {} keys in {}",
        String::from_utf8_lossy(key),
        path.display()
    );
}

/// Two-page fixture shaped like a digitally signed document: trailer `/Info`,
/// catalog XMP `/Metadata`, and page 1 carrying a URI link, a signature
/// widget (with a DocMDP `/Data` backreference to the catalog), and a GoTo
/// link pointing at page 2.
fn write_metadata_rich_pdf(path: &Path, author: &str) {
    let mut document = Document::with_version("1.7");
    let catalog_id = document.new_object_id();
    let pages_id = document.new_object_id();
    let page1_id = document.new_object_id();
    let page2_id = document.new_object_id();

    let info_id = document.add_object(dictionary! {
        "Author" => Object::string_literal(author),
        "Producer" => Object::string_literal("Microsoft Word"),
        "CreationDate" => Object::string_literal("D:20250219161350-03'00'"),
    });
    let xmp_id = document.add_object(Object::Stream(Stream::new(
        dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
        b"<?xpacket begin=\"\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/><?xpacket end=\"w\"?>"
            .to_vec(),
    )));

    let uri_link_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => Object::Array(vec![0.into(), 0.into(), 50.into(), 20.into()]),
        "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("mailto:someone@example.com") },
    });
    let sig_ref_id = document.add_object(dictionary! {
        "Type" => "SigRef",
        "TransformMethod" => "DocMDP",
        // Following this from a page-subset copy would pull the whole document.
        "Data" => Object::Reference(catalog_id),
    });
    let sig_dict_id = document.add_object(dictionary! {
        "Type" => "Sig",
        "Filter" => "Adobe.PPKLite",
        "SubFilter" => "adbe.pkcs7.detached",
        "ByteRange" => Object::Array(vec![0.into(), 100.into(), 200.into(), 50.into()]),
        "Contents" => Object::String(vec![0u8; 16], lopdf::StringFormat::Hexadecimal),
        "Reference" => Object::Array(vec![Object::Reference(sig_ref_id)]),
    });
    let sig_widget_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Sig",
        "Rect" => Object::Array(vec![88.into(), 178.into(), 253.into(), 223.into()]),
        "F" => 132,
        "P" => Object::Reference(page1_id),
        "V" => Object::Reference(sig_dict_id),
    });
    let goto_page2_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Link",
        "Rect" => Object::Array(vec![0.into(), 30.into(), 50.into(), 50.into()]),
        "Dest" => Object::Array(vec![Object::Reference(page2_id), "Fit".into()]),
    });

    for (page_id, annots) in [
        (
            page1_id,
            vec![
                Object::Reference(uri_link_id),
                Object::Reference(sig_widget_id),
                Object::Reference(goto_page2_id),
            ],
        ),
        (page2_id, vec![]),
    ] {
        let content_id = document.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            b"q Q".to_vec(),
        )));
        let mut page = dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => Object::Array(vec![0.into(), 0.into(), 100.into(), 100.into()]),
            "Resources" => dictionary! {},
            "Contents" => content_id,
        };
        if !annots.is_empty() {
            page.set("Annots", Object::Array(annots));
        }
        document.objects.insert(page_id, page.into());
    }

    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(vec![
                Object::Reference(page1_id),
                Object::Reference(page2_id),
            ]),
            "Count" => 2,
        }
        .into(),
    );
    document.objects.insert(
        catalog_id,
        dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
            "Metadata" => Object::Reference(xmp_id),
        }
        .into(),
    );
    document.trailer.set("Root", catalog_id);
    document.trailer.set("Info", Object::Reference(info_id));
    document
        .save(path)
        .unwrap_or_else(|err| panic!("failed to save metadata-rich fixture: {err}"));
}

fn resolve_to_dict<'a>(document: &'a Document, value: &Object) -> &'a Dictionary {
    match value {
        Object::Reference(id) => document.get_object(*id).unwrap().as_dict().unwrap(),
        _ => panic!("expected an indirect reference, got {value:?}"),
    }
}

fn author_of(document: &Document) -> String {
    let info = document
        .trailer
        .get(b"Info")
        .expect("output must carry /Info");
    let author = resolve_to_dict(document, info).get(b"Author").unwrap();
    String::from_utf8_lossy(author.as_str().unwrap()).into_owned()
}

fn xmp_content_of(document: &Document) -> Vec<u8> {
    let catalog = document.catalog().unwrap();
    let metadata = catalog
        .get(b"Metadata")
        .expect("output catalog must carry /Metadata");
    let Object::Reference(id) = metadata else {
        panic!("catalog /Metadata should be an indirect reference");
    };
    let Object::Stream(stream) = document.get_object(*id).unwrap() else {
        panic!("catalog /Metadata should resolve to a stream");
    };
    stream.content.clone()
}

#[test]
fn split_preserves_document_metadata_and_sanitized_annotations() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("metadata-rich.pdf");
    write_metadata_rich_pdf(&input, "Marykeller Mello");
    let output = temp.path().join("page-1.pdf");

    split(
        &input,
        &[SplitOutput {
            range: PageRangeGroup::parse("1").unwrap(),
            path: output.clone(),
        }],
    )
    .unwrap();

    let document = Document::load(&output).unwrap();
    let pages = document.get_pages();
    assert_eq!(pages.len(), 1);

    // Document metadata survives the split.
    assert_eq!(author_of(&document), "Marykeller Mello");
    assert!(xmp_content_of(&document).starts_with(b"<?xpacket"));

    // All three annotations survive.
    let page = document.get_dictionary(pages[&1]).unwrap();
    let annots = page.get(b"Annots").unwrap().as_array().unwrap();
    assert_eq!(annots.len(), 3);

    let uri_link = resolve_to_dict(&document, &annots[0]);
    assert_eq!(
        uri_link
            .get(b"A")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"S")
            .and_then(Object::as_name)
            .unwrap(),
        b"URI"
    );

    // The signature widget keeps its /V dictionary, its /P is remapped to the
    // output page, and the DocMDP /Data backreference is nulled.
    let sig_widget = resolve_to_dict(&document, &annots[1]);
    assert_eq!(sig_widget.get(b"P").unwrap(), &Object::Reference(pages[&1]));
    let sig_dict = resolve_to_dict(&document, sig_widget.get(b"V").unwrap());
    assert_eq!(
        sig_dict
            .get(b"ByteRange")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let sig_ref = resolve_to_dict(
        &document,
        &sig_dict.get(b"Reference").unwrap().as_array().unwrap()[0],
    );
    assert_eq!(sig_ref.get(b"Data").unwrap(), &Object::Null);

    // The GoTo destination pointed at page 2, which is not in this output:
    // the reference is nulled and no second page object leaks in.
    let goto_link = resolve_to_dict(&document, &annots[2]);
    let dest = goto_link.get(b"Dest").unwrap().as_array().unwrap();
    assert_eq!(dest[0], Object::Null);
    let page_objects = document
        .objects
        .values()
        .filter(|object| {
            object
                .as_dict()
                .is_ok_and(|dictionary| dictionary.has_type(b"Page"))
        })
        .count();
    assert_eq!(page_objects, 1, "page 2 must not leak into the output");

    QpdfValidator::detect().validate(&output, 1);
}

#[test]
fn split_pages_outputs_carry_document_metadata() {
    let temp = tempdir().unwrap();
    let input = temp.path().join("metadata-rich.pdf");
    write_metadata_rich_pdf(&input, "Marykeller Mello");
    let pattern = temp.path().join("page-%d.pdf");

    split_pages(&input, pattern.to_str().unwrap()).unwrap();

    for page in 1..=2 {
        let document = Document::load(temp.path().join(format!("page-{page}.pdf"))).unwrap();
        assert_eq!(author_of(&document), "Marykeller Mello");
        assert!(xmp_content_of(&document).starts_with(b"<?xpacket"));
    }
}

#[test]
fn merge_takes_document_metadata_from_first_input() {
    let temp = tempdir().unwrap();
    let first = temp.path().join("first.pdf");
    let second = temp.path().join("second.pdf");
    write_metadata_rich_pdf(&first, "First Author");
    write_metadata_rich_pdf(&second, "Second Author");

    // Whole-input merge takes the streaming path.
    let streamed = temp.path().join("streamed.pdf");
    merge(
        &[MergeInput::all(&first), MergeInput::all(&second)],
        &streamed,
    )
    .unwrap();
    let document = Document::load(&streamed).unwrap();
    assert_eq!(document.get_pages().len(), 4);
    assert_eq!(author_of(&document), "First Author");
    assert!(xmp_content_of(&document).starts_with(b"<?xpacket"));
    QpdfValidator::detect().validate(&streamed, 4);

    // A ranged merge takes the eager per-input path; same convention.
    let ranged = temp.path().join("ranged.pdf");
    merge(
        &[
            MergeInput {
                path: first.clone(),
                ranges: vec![PageRangeGroup::parse("1").unwrap()],
            },
            MergeInput::all(&second),
        ],
        &ranged,
    )
    .unwrap();
    let document = Document::load(&ranged).unwrap();
    assert_eq!(document.get_pages().len(), 3);
    assert_eq!(author_of(&document), "First Author");
    assert!(xmp_content_of(&document).starts_with(b"<?xpacket"));
    QpdfValidator::detect().validate(&ranged, 3);
}

#[test]
fn split_keeps_field_value_via_widget_parent_but_drops_field_kids() {
    // A split signature field (value on the field node, widgets as /Kids on
    // several pages): the widget's /Parent stays followable since it carries
    // /V, but the field's /Kids is dropped so sibling widgets from other
    // pages don't leak into the output.
    let temp = tempdir().unwrap();
    let input = temp.path().join("split-field.pdf");

    let mut document = Document::with_version("1.7");
    let catalog_id = document.new_object_id();
    let pages_id = document.new_object_id();
    let page1_id = document.new_object_id();
    let page2_id = document.new_object_id();
    let field_id = document.new_object_id();

    let sig_dict_id = document.add_object(dictionary! {
        "Type" => "Sig",
        "ByteRange" => Object::Array(vec![0.into(), 100.into(), 200.into(), 50.into()]),
    });
    let widget1_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Rect" => Object::Array(vec![0.into(), 0.into(), 50.into(), 20.into()]),
        "P" => Object::Reference(page1_id),
        "Parent" => Object::Reference(field_id),
    });
    let widget2_id = document.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "Rect" => Object::Array(vec![0.into(), 0.into(), 50.into(), 20.into()]),
        "P" => Object::Reference(page2_id),
        "Parent" => Object::Reference(field_id),
    });
    document.objects.insert(
        field_id,
        dictionary! {
            "FT" => "Sig",
            "T" => Object::string_literal("assinatura"),
            "V" => Object::Reference(sig_dict_id),
            "Kids" => Object::Array(vec![
                Object::Reference(widget1_id),
                Object::Reference(widget2_id),
            ]),
        }
        .into(),
    );

    for (page_id, widget_id) in [(page1_id, widget1_id), (page2_id, widget2_id)] {
        let content_id = document.add_object(Object::Stream(Stream::new(
            Dictionary::new(),
            b"q Q".to_vec(),
        )));
        document.objects.insert(
            page_id,
            dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => Object::Array(vec![0.into(), 0.into(), 100.into(), 100.into()]),
                "Resources" => dictionary! {},
                "Contents" => content_id,
                "Annots" => Object::Array(vec![Object::Reference(widget_id)]),
            }
            .into(),
        );
    }
    document.objects.insert(
        pages_id,
        dictionary! {
            "Type" => "Pages",
            "Kids" => Object::Array(vec![
                Object::Reference(page1_id),
                Object::Reference(page2_id),
            ]),
            "Count" => 2,
        }
        .into(),
    );
    document.objects.insert(
        catalog_id,
        dictionary! { "Type" => "Catalog", "Pages" => pages_id }.into(),
    );
    document.trailer.set("Root", catalog_id);
    document.save(&input).unwrap();

    let output = temp.path().join("page-1.pdf");
    split(
        &input,
        &[SplitOutput {
            range: PageRangeGroup::parse("1").unwrap(),
            path: output.clone(),
        }],
    )
    .unwrap();

    let document = Document::load(&output).unwrap();
    let pages = document.get_pages();
    assert_eq!(pages.len(), 1);
    let page = document.get_dictionary(pages[&1]).unwrap();
    let annots = page.get(b"Annots").unwrap().as_array().unwrap();
    let widget = resolve_to_dict(&document, &annots[0]);

    // /Parent → field survives with the signature value…
    let field = resolve_to_dict(&document, widget.get(b"Parent").unwrap());
    let signature = resolve_to_dict(&document, field.get(b"V").unwrap());
    assert_eq!(
        signature
            .get(b"ByteRange")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        4
    );
    // …but /Kids is dropped, and with it page 2's sibling widget.
    assert!(field.get(b"Kids").is_err(), "field /Kids must be dropped");
    let widget_count = document
        .objects
        .values()
        .filter(|object| {
            object.as_dict().is_ok_and(|dictionary| {
                dictionary.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget")
            })
        })
        .count();
    assert_eq!(widget_count, 1, "sibling widgets must not leak");

    QpdfValidator::detect().validate(&output, 1);
}

#[test]
fn split_preserves_streams_with_indented_endstream() {
    let temp = tempdir().unwrap();
    let content = b"q\n1 0 0 rg\n10 10 40 40 re f\nQ\n \t";
    for (index, separator) in [b"\r\n\t".as_slice(), b"\n  ", b"\r\n\t \x00\x0c"]
        .iter()
        .enumerate()
    {
        for indirect_length in [false, true] {
            let input = temp
                .path()
                .join(format!("input-{index}-{indirect_length}.pdf"));
            let mut pdf = b"%PDF-1.4\n".to_vec();
            let mut offsets = vec![0];
            for (id, body) in [
                (1, "<< /Type /Catalog /Pages 2 0 R >>"),
                (2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                (3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources <<>> /Contents 4 0 R >>"),
            ] {
                offsets.push(pdf.len());
                writeln!(pdf, "{id} 0 obj\n{body}\nendobj").unwrap();
            }
            offsets.push(pdf.len());
            let length = if indirect_length {
                "5 0 R".to_string()
            } else {
                content.len().to_string()
            };
            write!(pdf, "4 0 obj\n<< /Length {length} >>\nstream\n").unwrap();
            pdf.extend_from_slice(content);
            pdf.extend_from_slice(separator);
            pdf.extend_from_slice(b"endstream\nendobj\n");
            if indirect_length {
                offsets.push(pdf.len());
                writeln!(pdf, "5 0 obj\n{}\nendobj", content.len()).unwrap();
            }
            let xref = pdf.len();
            writeln!(pdf, "xref\n0 {}\n0000000000 65535 f ", offsets.len()).unwrap();
            for offset in &offsets[1..] {
                writeln!(pdf, "{offset:010} 00000 n ").unwrap();
            }
            writeln!(
                pdf,
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF",
                offsets.len()
            )
            .unwrap();
            fs::write(&input, pdf).unwrap();

            let pattern = temp.path().join("page-%d.pdf");
            split_pages(&input, pattern.to_str().unwrap()).unwrap();
            let output = temp.path().join("page-1.pdf");
            let document = Document::load(&output).unwrap();
            let page = document.get_pages()[&1];
            let stream = document
                .get_object(document.get_page_contents(page)[0])
                .unwrap()
                .as_stream()
                .unwrap();
            assert_eq!(stream.get_plain_content().unwrap(), content,
                "drawing stream lost for separator {separator:?}, indirect length {indirect_length}");

            // Multiple outputs use the eager loader rather than split-pages' lazy reader.
            let eager = temp.path().join("eager.pdf");
            split(
                &input,
                &[
                    SplitOutput {
                        range: PageRangeGroup::parse("1").unwrap(),
                        path: eager.clone(),
                    },
                    SplitOutput {
                        range: PageRangeGroup::parse("1").unwrap(),
                        path: temp.path().join("second.pdf"),
                    },
                ],
            )
            .unwrap();
            let document = Document::load(&eager).unwrap();
            assert_eq!(
                document
                    .get_object(document.get_page_contents(document.get_pages()[&1])[0])
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .get_plain_content()
                    .unwrap(),
                content
            );

            #[cfg(feature = "render")]
            {
                let options = pdq::RenderOptions {
                    dpi: 72.0,
                    pages: None,
                };
                pdq::render_pages(
                    &input,
                    temp.path().join("before-%d.png").to_str().unwrap(),
                    &options,
                )
                .unwrap();
                pdq::render_pages(
                    &output,
                    temp.path().join("after-%d.png").to_str().unwrap(),
                    &options,
                )
                .unwrap();
                assert_eq!(
                    fs::read(temp.path().join("before-1.png")).unwrap(),
                    fs::read(temp.path().join("after-1.png")).unwrap()
                );
            }
        }
    }
}
