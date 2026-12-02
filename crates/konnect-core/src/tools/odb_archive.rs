//! Readback of the ODB++ archive kicad-cli writes, before it is published.
//!
//! kicad-cli can exit 0 with an archive that holds no manufacturing data: a
//! 22-byte ZIP with no members, or a truncated tree when concurrent runs
//! shared one native temp directory (#153). Size checks cannot tell those
//! apart from a real export, so the archive is opened and its members read.

use std::path::Path;

use anyhow::{Context, Result};

/// Require the ODB++ layer matrix and at least one step profile, both
/// non-empty, at the archive root where KiCad 10 writes them.
pub(crate) fn verify_odb_zip(path: &Path) -> Result<()> {
    let file = std::fs::File::open(path)
        .with_context(|| format!("cannot open ODB++ archive {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .context("ODB++ export produced a file that is not a readable ZIP archive")?;
    let mut matrix = false;
    let mut profile = false;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .with_context(|| format!("ODB++ archive member {index} is unreadable"))?;
        let name = entry
            .name()
            .with_context(|| format!("ODB++ archive member {index} has an unreadable name"))?
            .to_string();
        if !entry.is_file() || entry.size() == 0 {
            continue;
        }
        if name == MATRIX {
            read_matrix(&mut entry)?;
            matrix = true;
        } else if is_step_profile(&name) {
            profile = true;
        }
    }
    let missing: Vec<&str> = [(matrix, MATRIX), (profile, "steps/<step>/profile")]
        .into_iter()
        .filter_map(|(present, member)| (!present).then_some(member))
        .collect();
    anyhow::ensure!(
        missing.is_empty(),
        "ODB++ export exited successfully but the archive holds no manufacturing data: \
         missing non-empty {} ({} members)",
        missing.join(" and "),
        archive.len()
    );
    Ok(())
}

const MATRIX: &str = "matrix/matrix";

/// Real matrices are a few kilobytes; the bound keeps a hostile archive from
/// forcing an unbounded inflate while still reading to the end, which is when
/// the zip reader checks the CRC.
const MATRIX_READ_LIMIT: u64 = 16 * 1024 * 1024;

fn read_matrix(entry: &mut zip::read::ZipFile<'_, std::fs::File>) -> Result<()> {
    anyhow::ensure!(
        entry.size() <= MATRIX_READ_LIMIT,
        "ODB++ {MATRIX} is {} bytes, over the {MATRIX_READ_LIMIT}-byte limit",
        entry.size()
    );
    std::io::copy(entry, &mut std::io::sink())
        .with_context(|| format!("ODB++ {MATRIX} is corrupt"))?;
    Ok(())
}

fn is_step_profile(name: &str) -> bool {
    matches!(
        name.split('/').collect::<Vec<_>>().as_slice(),
        ["steps", step, "profile"] if !step.is_empty()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::cli::{export_odb, test_support};
    use std::io::Write;
    use std::path::PathBuf;

    const EMPTY_ZIP: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";

    fn zip_with(path: &Path, members: &[(&str, &[u8])]) {
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, contents) in members {
            archive.start_file(*name, options).unwrap();
            archive.write_all(contents).unwrap();
        }
        archive.finish().unwrap();
    }

    fn copying_cli(dir: &Path, archive: &Path) -> PathBuf {
        test_support::write_script(
            dir,
            "fake-kicad-cli",
            &format!("#!/bin/sh\ncp \"{}\" \"$5\"\nexit 0\n", archive.display()),
            &format!(
                "@echo off\r\ncopy /Y \"{}\" \"%~5\" >nul\r\nexit /b 0\r\n",
                archive.display()
            ),
        )
    }

    async fn export_with(archive: &Path, destination: &Path) -> Result<()> {
        let dir = archive.parent().unwrap();
        let cli = copying_cli(dir, archive);
        export_odb(
            cli.to_str().unwrap(),
            &dir.join("board.kicad_pcb"),
            destination,
            "mm",
            "zip",
        )
        .await
    }

    fn staging_leftovers(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".konnect-export-"))
            .collect()
    }

    #[tokio::test]
    async fn an_exit_zero_empty_zip_is_refused_and_the_previous_archive_kept() {
        let source = tempfile::tempdir().unwrap();
        let archive = source.path().join("native.zip");
        std::fs::write(&archive, EMPTY_ZIP).unwrap();
        let out = tempfile::tempdir().unwrap();
        let destination = out.path().join("board-odb.zip");
        std::fs::write(&destination, b"previous good archive").unwrap();

        let error = export_with(&archive, &destination).await.unwrap_err();

        let message = format!("{error:#}");
        assert!(message.contains("matrix/matrix"), "{message}");
        assert!(
            message.contains(&destination.display().to_string()),
            "{message}"
        );
        assert!(!message.contains(".konnect-export-"), "{message}");
        assert_eq!(
            std::fs::read(&destination).unwrap(),
            b"previous good archive"
        );
        assert_eq!(staging_leftovers(out.path()), Vec::<String>::new());
    }

    #[tokio::test]
    async fn an_archive_without_matrix_or_profile_is_refused() {
        for (members, missing) in [
            (
                vec![("steps/pcb/profile", b"profile".as_slice())],
                "matrix/matrix",
            ),
            (
                vec![
                    ("matrix/matrix", b"matrix".as_slice()),
                    ("steps/pcb/eda/data", b"eda".as_slice()),
                ],
                "steps/<step>/profile",
            ),
            (
                vec![
                    ("matrix/matrix", b"".as_slice()),
                    ("steps/pcb/profile", b"profile".as_slice()),
                ],
                "matrix/matrix",
            ),
            (
                vec![
                    ("matrix/matrix", b"matrix".as_slice()),
                    ("steps/pcb/profile", b"".as_slice()),
                ],
                "steps/<step>/profile",
            ),
            (
                vec![
                    ("odb/matrix/matrix", b"matrix".as_slice()),
                    ("odb/steps/pcb/profile", b"profile".as_slice()),
                ],
                "matrix/matrix",
            ),
        ] {
            let source = tempfile::tempdir().unwrap();
            let archive = source.path().join("native.zip");
            zip_with(&archive, &members);
            let out = tempfile::tempdir().unwrap();
            let destination = out.path().join("board-odb.zip");
            std::fs::write(&destination, b"previous good archive").unwrap();

            let error = export_with(&archive, &destination).await.unwrap_err();

            assert!(
                format!("{error:#}").contains(missing),
                "{members:?}: {error:#}"
            );
            assert_eq!(
                std::fs::read(&destination).unwrap(),
                b"previous good archive"
            );
        }
    }

    #[tokio::test]
    async fn a_corrupt_archive_is_refused() {
        let source = tempfile::tempdir().unwrap();
        let archive = source.path().join("native.zip");
        std::fs::write(&archive, b"not a zip archive at all").unwrap();
        let destination = source.path().join("out").join("board-odb.zip");

        let error = export_with(&archive, &destination).await.unwrap_err();

        assert!(
            format!("{error:#}").contains("not a readable ZIP"),
            "{error:#}"
        );
        assert!(!destination.exists());
    }

    #[tokio::test]
    async fn a_matrix_failing_its_crc_is_refused() {
        let source = tempfile::tempdir().unwrap();
        let archive = source.path().join("native.zip");
        let matrix = b"STEP { NAME=PCB }\n";
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file("matrix/matrix", stored).unwrap();
        writer.write_all(matrix).unwrap();
        writer.start_file("steps/pcb/profile", stored).unwrap();
        writer.write_all(b"S P 0\n").unwrap();
        writer.finish().unwrap();
        let mut bytes = std::fs::read(&archive).unwrap();
        let at = bytes
            .windows(matrix.len())
            .position(|window| window == matrix)
            .unwrap();
        bytes[at] ^= 0xff;
        std::fs::write(&archive, bytes).unwrap();
        let destination = source.path().join("out").join("board-odb.zip");

        let error = export_with(&archive, &destination).await.unwrap_err();

        assert!(format!("{error:#}").contains("is corrupt"), "{error:#}");
        assert!(!destination.exists());
    }

    #[test]
    fn a_matrix_over_the_read_limit_is_refused() {
        let source = tempfile::tempdir().unwrap();
        let archive = source.path().join("native.zip");
        let oversized = vec![b'\n'; usize::try_from(MATRIX_READ_LIMIT).unwrap() + 1];
        zip_with(
            &archive,
            &[
                ("matrix/matrix", &oversized),
                ("steps/pcb/profile", b"S P 0\n"),
            ],
        );

        let error = verify_odb_zip(&archive).unwrap_err();

        assert!(format!("{error:#}").contains("-byte limit"), "{error:#}");
    }

    #[tokio::test]
    async fn an_archive_with_matrix_and_profile_is_published() {
        let source = tempfile::tempdir().unwrap();
        let archive = source.path().join("native.zip");
        zip_with(
            &archive,
            &[
                ("misc/info", b"info"),
                ("matrix/matrix", b"STEP {\n}\n"),
                ("steps/pcb/profile", b"S P 0\n"),
            ],
        );
        let out = tempfile::tempdir().unwrap();
        let destination = out.path().join("board-odb.zip");
        std::fs::write(&destination, b"previous good archive").unwrap();

        export_with(&archive, &destination).await.unwrap();

        assert_eq!(
            std::fs::read(&destination).unwrap(),
            std::fs::read(&archive).unwrap()
        );
        assert_eq!(staging_leftovers(out.path()), Vec::<String>::new());
    }

    fn odb_member_report(path: &Path) -> (usize, bool, bool) {
        let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|index| archive.by_index(index).unwrap().name().unwrap().to_string())
            .collect();
        let has = |wanted: &str| names.iter().any(|name| name == wanted);
        (names.len(), has("matrix/matrix"), has("steps/pcb/profile"))
    }

    #[tokio::test]
    #[ignore = "requires KICAD_CLI pointing at a real kicad-cli"]
    async fn real_kicad_concurrent_zip_exports_both_hold_manufacturing_data() {
        let cli = std::env::var("KICAD_CLI").expect("set KICAD_CLI to a real kicad-cli");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/specctra_soic8_roundrect.kicad_pcb");
        for round in 0..3 {
            let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
            let boards: Vec<PathBuf> = dirs
                .iter()
                .map(|dir| {
                    let board = dir.path().join("board.kicad_pcb");
                    std::fs::copy(&fixture, &board).unwrap();
                    board
                })
                .collect();
            let outputs: Vec<PathBuf> = dirs
                .iter()
                .map(|dir| dir.path().join("odb").join("board-odb.zip"))
                .collect();
            let (first, second) = tokio::join!(
                export_odb(&cli, &boards[0], &outputs[0], "mm", "zip"),
                export_odb(&cli, &boards[1], &outputs[1], "in", "zip"),
            );
            for (result, output) in [(first, &outputs[0]), (second, &outputs[1])] {
                result.unwrap_or_else(|error| panic!("round {round}: {error:#}"));
                let (members, matrix, profile) = odb_member_report(output);
                eprintln!("round {round} {}: {members} members", output.display());
                assert!(matrix && profile, "round {round}: {members} members");
            }
        }
    }
}
