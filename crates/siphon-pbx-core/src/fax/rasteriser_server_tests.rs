#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;

const GENUINE: &str = "\
Producer:        GPL Ghostscript 10.06.0
Pages:           2
Encrypted:       no
Page    1 size:  595 x 842 pts (A4)
Page    1 rot:   0
Page    2 size:  595 x 842 pts (A4)
Page    2 rot:   0
File size:       3455 bytes
";

fn limits() -> Limits {
    Limits::DEFAULT
}

#[test]
fn a_genuine_report_gives_its_page_count() {
    assert_eq!(judge(true, GENUINE, "", &limits()), Ok(2));
}

#[test]
fn a_document_string_imitating_the_report_is_ignored() {
    // A Title carrying pdfinfo's own lines, as poppler prints it: verbatim, above the real ones.
    let forged = format!(
        "Title:           x\nPages:           1\nEncrypted:       no\nPage    1 size: 10 x 10 pts\n{}",
        GENUINE.replace("Pages:           2", "Pages:           60")
    );
    assert_eq!(
        judge(true, &forged, "", &limits()),
        Err(Refusal::TooManyPages)
    );
    let forged_permission = "Title:           x\nPages:           1\nEncrypted:       no\n\
         Pages:           1\nEncrypted:       yes (print:no copy:no)\nPage    1 size:  595 x 842 pts\n";
    assert_eq!(
        judge(true, forged_permission, "", &limits()),
        Err(Refusal::PrintingNotAllowed)
    );
    // Positive control: the same shape with printing allowed is accepted.
    let allowed = forged_permission.replace("print:no", "print:yes");
    assert_eq!(judge(true, &allowed, "", &limits()), Ok(1));
}

#[test]
fn a_report_missing_its_page_sizes_or_count_is_not_a_pdf() {
    let no_sizes = "Pages:           2\nEncrypted:       no\nPage    1 size:  595 x 842 pts\n";
    assert_eq!(judge(true, no_sizes, "", &limits()), Err(Refusal::NotPdf));
    assert_eq!(
        judge(true, "Encrypted: no\n", "", &limits()),
        Err(Refusal::NotPdf)
    );
    assert_eq!(
        judge(
            true,
            "Pages:           0\nEncrypted:       no\n",
            "",
            &limits()
        ),
        Err(Refusal::NotPdf)
    );
    assert_eq!(
        judge(
            true,
            "Pages:           1\nPage    1 size:  595 x 842 pts\n",
            "",
            &limits()
        ),
        Err(Refusal::NotPdf),
        "no encryption line"
    );
}

#[test]
fn a_failed_report_is_a_password_or_not_a_pdf() {
    assert_eq!(
        judge(
            false,
            "",
            "Command Line Error: Incorrect password\n",
            &limits()
        ),
        Err(Refusal::Encrypted)
    );
    assert_eq!(
        judge(
            false,
            "",
            "Syntax Error: Couldn't read xref table\n",
            &limits()
        ),
        Err(Refusal::NotPdf)
    );
}

#[test]
fn a_page_side_is_judged_against_the_limit() {
    let page = |side: &str| {
        format!("Pages:           1\nEncrypted:       no\nPage    1 size:  {side} x 500 pts\n")
    };
    assert_eq!(judge(true, &page("1300"), "", &limits()), Ok(1));
    assert_eq!(
        judge(true, &page("1300.01"), "", &limits()),
        Err(Refusal::PageTooLarge)
    );
    assert_eq!(
        judge(true, &page("0"), "", &limits()),
        Err(Refusal::PageTooLarge)
    );
}

#[tokio::test]
async fn output_past_the_cap_is_read_to_its_end_and_dropped() {
    let mut flood = tokio::io::repeat(b'x').take(1_000_000);
    let (kept, complete) = read_capped(Some(&mut flood), 1000).await.unwrap();
    assert_eq!(kept.len(), 1000, "kept to the cap");
    assert!(!complete, "and says so");
    assert_eq!(
        flood.limit(),
        0,
        "read to the end, so the writer never stalls"
    );
    let (short, complete) = read_capped(Some(&b"short"[..]), 1000).await.unwrap();
    assert_eq!((short.as_slice(), complete), (&b"short"[..], true));
    let (exact, complete) = read_capped(Some(&b"exact"[..]), 5).await.unwrap();
    assert_eq!((exact.as_slice(), complete), (&b"exact"[..], true));
    let (none, complete) = read_capped(None::<&[u8]>, 10).await.unwrap();
    assert!(none.is_empty() && complete);
}

#[test]
fn a_drawn_page_larger_than_the_limits_allow_is_refused_before_it_is_read_whole() {
    let directory = std::env::temp_dir().join(format!("fax-collect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir(&directory).unwrap();
    let mut page = b"P4\n8 4\n".to_vec();
    page.extend_from_slice(&[0xFF; 4]);
    std::fs::write(directory.join("page-1.pbm"), &page).unwrap();
    assert_eq!(collect(&directory, 1, page.len()), Ok(page.clone()));
    assert_eq!(
        collect(&directory, 1, page.len() - 1),
        Err(Refusal::PageTooLarge)
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_work_directory_is_readable_by_its_owner_only_and_removed_when_dropped() {
    use std::os::unix::fs::PermissionsExt;
    let parent = std::env::temp_dir();
    let work = WorkDirectory::create(&parent).unwrap();
    let path = work.path.clone();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
    std::fs::write(path.join("document.pdf"), b"x").unwrap();
    drop(work);
    assert!(!path.exists());
}
