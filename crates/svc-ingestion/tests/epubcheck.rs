//! The epubcheck runner (builder README, "Validation gate" 5): a valid package passes, a broken
//! one fails with the report, a process that does not end is killed, Java that is not there is
//! an error. The two tests that run real epubcheck are ignored in a plain `cargo test` (they need
//! Java and `tools/epubcheck-5.4.0`; the jar is `ELIBRARY_EPUBCHECK_JAR` or the repository's).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use domain_builders::{PackageFile, write_package};
use svc_ingestion::epubcheck::{Checker, RunError, Verdict};

type Failure = Box<dyn std::error::Error>;

const CONTAINER: &str = r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
const OPF: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="id" xml:lang="bn">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:identifier id="id">urn:uuid:67e55044-10b1-426f-9247-bb680e5fe0c8</dc:identifier>
  <dc:title>নমুনা বই</dc:title><dc:language>bn</dc:language>
  <meta property="dcterms:modified">2026-11-20T00:00:00Z</meta>
 </metadata>
 <manifest>
  <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
  <item id="c1" href="chapter1.xhtml" media-type="application/xhtml+xml"/>
 </manifest>
 <spine><itemref idref="c1"/></spine>
</package>"#;
const NAV: &str = r#"<?xml version="1.0" encoding="utf-8"?><!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" xml:lang="bn"><head><title>নমুনা</title></head><body><nav epub:type="toc"><ol><li><a href="chapter1.xhtml">এক</a></li></ol></nav></body></html>"#;
const CHAPTER: &str = r#"<?xml version="1.0" encoding="utf-8"?><!DOCTYPE html><html xmlns="http://www.w3.org/1999/xhtml" xml:lang="bn"><head><title>এক</title></head><body><p>আমি বাংলায় গান গাই।</p></body></html>"#;

fn file(path: &str, text: &str) -> PackageFile {
    PackageFile {
        path: path.to_owned(),
        bytes: text.as_bytes().to_vec(),
    }
}

fn package(opf: &str) -> Vec<PackageFile> {
    vec![
        file("META-INF/container.xml", CONTAINER),
        file("OEBPS/content.opf", opf),
        file("OEBPS/nav.xhtml", NAV),
        file("OEBPS/chapter1.xhtml", CHAPTER),
    ]
}

fn work(name: &str) -> Result<PathBuf, Failure> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("epubcheck-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn real(timeout: Duration) -> Checker {
    let default = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/epubcheck-5.4.0/epubcheck-5.4.0/epubcheck.jar");
    Checker {
        java: PathBuf::from("java"),
        jar: std::env::var_os("ELIBRARY_EPUBCHECK_JAR").map_or(default, PathBuf::from),
        heap_mb: 256,
        timeout,
    }
}

fn written(dir: &Path, files: &[PackageFile]) -> Result<PathBuf, Failure> {
    let path = dir.join("book.epub");
    std::fs::write(&path, write_package(files)?)?;
    Ok(path)
}

#[test]
#[ignore = "needs Java and tools/epubcheck (run by hand or in the worker image)"]
fn a_valid_package_passes() -> Result<(), Failure> {
    let dir = work("valid")?;
    let epub = written(&dir, &package(OPF))?;
    assert_eq!(
        real(Duration::from_secs(60)).check(&epub, &dir)?,
        Verdict::Passed
    );
    Ok(())
}

#[test]
#[ignore = "needs Java and tools/epubcheck (run by hand or in the worker image)"]
fn a_package_with_a_missing_file_fails_with_the_report() -> Result<(), Failure> {
    let dir = work("broken")?;
    let broken = OPF.replace("chapter1.xhtml\" media-type", "gone.xhtml\" media-type");
    let epub = written(&dir, &package(&broken))?;
    let verdict = real(Duration::from_secs(60)).check(&epub, &dir)?;
    assert!(
        matches!(&verdict, Verdict::Failed { exit: Some(1), report } if report.contains("ERROR")),
        "{verdict:?}"
    );
    Ok(())
}

/// A script standing in for `java` that never ends.
fn endless_java(dir: &Path) -> Result<PathBuf, Failure> {
    let script = dir.join("java");
    std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n")?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(script)
}

#[test]
fn a_process_that_does_not_end_is_killed_at_the_time_limit() -> Result<(), Failure> {
    let dir = work("timeout")?;
    let checker = Checker {
        java: endless_java(&dir)?,
        jar: PathBuf::from("unused.jar"),
        heap_mb: 64,
        timeout: Duration::from_millis(400),
    };
    let started = Instant::now();
    let verdict = checker.check(&dir.join("x.epub"), &dir)?;
    assert_eq!(verdict, Verdict::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "it was killed, not waited for"
    );
    Ok(())
}

#[test]
fn java_that_is_not_there_is_an_error_of_the_run() -> Result<(), Failure> {
    let dir = work("nojava")?;
    let checker = Checker {
        java: dir.join("no-such-java"),
        jar: PathBuf::from("unused.jar"),
        heap_mb: 64,
        timeout: Duration::from_secs(5),
    };
    let refused = checker.check(&dir.join("x.epub"), &dir);
    assert!(matches!(refused, Err(RunError::Start(_))));
    Ok(())
}
