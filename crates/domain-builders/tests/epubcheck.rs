//! The package `assemble` writes, run through the real epubcheck (builder README, "Validation
//! gate" 5). Ignored in a plain `cargo test`: it needs Java and `tools/epubcheck-5.4.0` (the jar
//! path is `ELIBRARY_EPUBCHECK_JAR`, default `tools/epubcheck-5.4.0/epubcheck-5.4.0/epubcheck.jar`
//! from the repository root).

mod common;

use std::path::PathBuf;
use std::process::Command;

use common::{Failure, fixture, input};
use domain_builders::{Cover, Font, assemble, write_package};

fn jar() -> PathBuf {
    std::env::var_os("ELIBRARY_EPUBCHECK_JAR").map_or_else(
        || {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
            root.join("tools/epubcheck-5.4.0/epubcheck-5.4.0/epubcheck.jar")
        },
        PathBuf::from,
    )
}

fn crc_step(crc: u32, _bit: u32) -> u32 {
    (crc >> 1) ^ (0xEDB8_8320 * (crc & 1))
}

fn crc32(bytes: &[u8]) -> u32 {
    let crc = bytes.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), crc_step)
    });
    !crc
}

fn chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let length = u32::try_from(data.len()).unwrap_or(0);
    let body = [kind.as_slice(), data].concat();
    [
        length.to_be_bytes().to_vec(),
        body.clone(),
        crc32(&body).to_be_bytes().to_vec(),
    ]
    .concat()
}

/// A 1x1 RGB PNG: the IDAT is one stored deflate block.
fn tiny_png() -> Vec<u8> {
    let header = [1_u32.to_be_bytes(), 1_u32.to_be_bytes()].concat();
    let ihdr = [header, vec![8, 2, 0, 0, 0]].concat();
    let raw = [0_u8, 200, 120, 40];
    // adler32 of the four raw bytes
    let (a, b) = raw.iter().fold((1_u32, 0_u32), |(a, b), x| {
        let a = (a + u32::from(*x)) % 65_521;
        (a, (b + a) % 65_521)
    });
    let adler = ((b << 16) | a).to_be_bytes();
    let idat = [
        vec![0x78, 0x01, 0x01, 4, 0, 0xFB, 0xFF],
        raw.to_vec(),
        adler.to_vec(),
    ]
    .concat();
    [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        chunk(*b"IHDR", &ihdr),
        chunk(*b"IDAT", &idat),
        chunk(*b"IEND", &[]),
    ]
    .concat()
}

/// A font file for the package; any bytes do for epubcheck's structure checks only when they
/// are a real font, so the system's Noto Sans Bengali is used when the machine has it.
fn font() -> Option<Font> {
    let path = "/usr/share/fonts/noto/NotoSansBengali-Light.ttf";
    std::fs::read(path).ok().map(|bytes| Font {
        file_name: "NotoSansBengali-Regular.ttf".to_owned(),
        bytes,
    })
}

fn run_epubcheck(name: &str, files: &[domain_builders::PackageFile]) -> Result<(), Failure> {
    let bytes = write_package(files)?;
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::write(&path, bytes)?;
    let output = Command::new("java")
        .args(["-Xmx256m", "-jar"])
        .arg(jar())
        .arg(&path)
        .output()?;
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "epubcheck refused the package:\n{report}"
    );
    Ok(())
}

#[test]
#[ignore = "needs Java and tools/epubcheck (run by hand or in the worker image)"]
fn the_package_assemble_writes_passes_epubcheck() -> Result<(), Failure> {
    let f = fixture();
    run_epubcheck("assembled.epub", &assemble(&input(&f, None, &[]))?)
}

#[test]
#[ignore = "needs Java and tools/epubcheck (run by hand or in the worker image)"]
fn a_package_with_a_cover_and_a_font_passes_epubcheck() -> Result<(), Failure> {
    let f = fixture();
    let cover = Cover {
        bytes: tiny_png(),
        media_type: "image/png".to_owned(),
    };
    let fonts: Vec<Font> = font().into_iter().collect();
    let files = assemble(&input(&f, Some(&cover), &fonts))?;
    run_epubcheck("assembled-cover.epub", &files)
}
