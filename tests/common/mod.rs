// The 11-page fixtures have a distinct content stream for every page.
// Check the actual order, including repeats, independently of pdq's walker.
pub fn page_contents(pdf: &[u8]) -> Vec<Vec<u8>> {
    let doc = lopdf::Document::load_mem(pdf).unwrap();
    assert!(!doc.is_encrypted() && !doc.was_encrypted());
    doc.page_iter()
        .map(|id| doc.get_page_content(id).unwrap())
        .collect()
}
