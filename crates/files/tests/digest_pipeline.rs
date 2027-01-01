use devbridge_domain::RequestId;
use devbridge_files::{sha256_file, FileScope, TransferManager, TransferOffer};
use std::time::Instant;

// Run explicitly in release mode on a local disk; constants independently generated using
// Python hashlib. Time the durable write and protected commit separately from output readback.
#[test]
#[ignore = "16/64 MiB local disk timing fixture"]
fn durable_install_readback_profile() -> Result<(), Box<dyn std::error::Error>> {
    let block: Vec<u8> = (0..256 * 1024u32)
        .map(|i| ((i * 131 + i / 253) % 256) as u8)
        .collect();
    let tail = b"final-19-byte-tail!";
    for (mib, sha) in [
        (
            16,
            "c8c8b6a29d03ac77c523f53676d55827c710faf5d7abeba44d9969d4e64ba5e7",
        ),
        (
            64,
            "7cb1b3688426f04eb96be15137257fec1d9a2095b50bbea969ee59b80e290336",
        ),
    ] {
        let root = tempfile::tempdir()?;
        let size = mib * 1024 * 1024 + tail.len() as u64;
        let id = RequestId::new();
        let manager = TransferManager::new(FileScope::new("PROJECT", root.path(), None)?, size * 2);
        manager.offer(TransferOffer {
            transfer_id: id,
            relative_path: "sample.bin".into(),
            expected_size: size,
            expected_sha256: sha.to_owned(),
        })?;
        let start = Instant::now();
        let mut offset = 0;
        for _ in 0..mib * 4 {
            offset = manager.write_chunk(id, offset, &block)?;
        }
        assert_eq!(manager.write_chunk(id, offset, tail)?, size);
        let write_ms = start.elapsed().as_secs_f64() * 1000.;
        let check = Instant::now();
        assert_eq!(manager.commit(id)?, sha);
        let commit_ms = check.elapsed().as_secs_f64() * 1000.;
        let path = root.path().join("sample.bin");
        let mut scans = Vec::new();
        let mut serial = Vec::new();
        for turn in 0..7 {
            let mut sample = || -> Result<(), Box<dyn std::error::Error>> {
                let read = Instant::now();
                assert_eq!(sha256_file(&path)?, (size, sha.to_owned()));
                scans.push(read.elapsed().as_secs_f64() * 1000.);
                Ok(())
            };
            let mut reference = || -> Result<(), Box<dyn std::error::Error>> {
                use sha2::{Digest, Sha256};
                use std::io::Read;
                let read = Instant::now();
                let mut file = std::fs::File::open(&path)?;
                let mut digest = Sha256::new();
                let mut buf = vec![0; 256 * 1024];
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    digest.update(&buf[..n]);
                }
                assert_eq!(hex::encode(digest.finalize()), sha);
                serial.push(read.elapsed().as_secs_f64() * 1000.);
                Ok(())
            };
            if turn % 2 == 0 {
                reference()?;
                sample()?;
            } else {
                sample()?;
                reference()?;
            }
        }
        scans.sort_by(f64::total_cmp);
        serial.sort_by(f64::total_cmp);
        eprintln!("{mib}MiB+19 write_ms={write_ms:.2} commit_ms={commit_ms:.2} output_readback_median_ms={:.2} same_backend_serial_ms={:.2}", scans[3], serial[3]);
    }
    Ok(())
}

#[test]
fn prefix_snapshot_survives_short_reads_and_resumes_exact_bytes(
) -> Result<(), Box<dyn std::error::Error>> {
    use devbridge_files::{read_file_digests, sha256_hex};
    use std::io::{self, Cursor, Read};
    // Non-aligned short reads exercise checkpoints before, within and beyond the large-scan boundary.
    struct Short(Cursor<Vec<u8>>, bool);
    impl Read for Short {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if !self.1 {
                self.1 = true;
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = out.len().min(12347);
            self.0.read(&mut out[..n])
        }
    }
    let data: Vec<u8> = (0..1_837_051).map(|n| (n % 233) as u8).collect();
    let full = sha256_hex(&data);
    for pos in [
        0,
        1,
        63,
        64,
        65535,
        65536,
        (1 << 20) - 11,
        (1 << 20) + 7,
        data.len(),
    ] {
        let digests = read_file_digests(
            Short(Cursor::new(data.clone()), false),
            data.len() as u64,
            pos as u64,
            || Ok(()),
        )?;
        assert_eq!(digests.bytes, data.len() as u64);
        assert_eq!(digests.full_sha256, full);
        assert_eq!(digests.prefix.clone().into_hex(), sha256_hex(&data[..pos]));
        let mut continued = digests.prefix;
        continued.update(&data[pos..]);
        assert_eq!(continued.into_hex(), full);
    }
    let empty = read_file_digests(&[][..], 0, 0, || Ok(()))?;
    assert_eq!(empty.bytes, 0);
    assert_eq!(empty.full_sha256, sha256_hex(&[]));
    assert_eq!(empty.prefix.into_hex(), empty.full_sha256);
    Ok(())
}

#[test]
fn failed_and_cancelled_scans_never_return_digest_state() -> Result<(), Box<dyn std::error::Error>>
{
    use devbridge_domain::{DomainError, ErrorCode};
    use devbridge_files::read_file_digests;
    use std::io::{self, Read};
    fn code<T>(r: Result<T, DomainError>) -> Option<ErrorCode> {
        r.err().map(|e| e.code())
    }
    let data = vec![17; (1 << 20) + 800_001];
    let size = data.len() as u64;
    assert_eq!(
        code(read_file_digests(&data[..], size - 1, 0, || Ok(()))),
        Some(ErrorCode::RequestConflict)
    );
    assert_eq!(
        code(read_file_digests(&data[..], size + 1, size + 1, || Ok(()))),
        Some(ErrorCode::RequestConflict)
    );
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("fixture read failed"))
        }
    }
    assert_eq!(
        code(read_file_digests(
            (&data[..]).chain(Broken),
            size + 1,
            0,
            || Ok(())
        )),
        Some(ErrorCode::InternalError)
    );
    let mut reads = 0;
    assert_eq!(
        code(read_file_digests(&data[..], size, size / 2, || {
            reads += 1;
            if reads == 18 {
                return Err(DomainError::new(ErrorCode::SessionRevoked, "fixture stop"));
            }
            Ok(())
        })),
        Some(ErrorCode::SessionRevoked)
    );
    assert_eq!(reads, 18);
    Ok(())
}
