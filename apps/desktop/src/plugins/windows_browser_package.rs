//! Pinned upstream Windows Agent Browser archive identity. This checks PE
//! structure and unsigned status, NOT Authenticode or runtime isolation.
use std::io::{Read, Seek, SeekFrom};

pub(super) const ENTRY: &str = "agent-browser-win32-x64.exe";
pub(super) const SIZE: u64 = 25_354_752;
pub(super) const SHA: &str = "a90d64f8b010b0fcba570b4835ccbf8e5b6ca3b0ac9bc325ecb03fa96b19fa29";
pub(super) const URL: &str = "https://github.com/vercel-labs/agent-browser/releases/download/v0.45.1/agent-browser-win32-x64.exe";

/// Require a native AMD64 executable with PE32+ headers and the expected
/// (empty) embedded certificate table. An unexpected certificate table is a
/// different package property and must not be accepted as a valid signature.
pub(super) fn verify_unsigned_amd64(
    mut file: impl Read + Seek,
    size: u64,
) -> Result<(), &'static str> {
    const BAD: &str = "插件不是预期的 Windows x64 原生 PE 可执行文件";
    const CERT: &str = "插件嵌入签名状态与固定版本记录不符";
    let mut dos = [0; 64];
    file.read_exact(&mut dos).map_err(|_| BAD)?;
    if &dos[..2] != b"MZ" {
        return Err(BAD);
    }
    let pe = u64::from(u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]));
    if pe < 64 || pe.checked_add(24 + 152).is_none_or(|end| end > size) {
        return Err(BAD);
    }
    file.seek(SeekFrom::Start(pe)).map_err(|_| BAD)?;
    let mut coff = [0; 24];
    file.read_exact(&mut coff).map_err(|_| BAD)?;
    let machine = u16::from_le_bytes([coff[4], coff[5]]);
    let sections = u16::from_le_bytes([coff[6], coff[7]]);
    let optional_size = u64::from(u16::from_le_bytes([coff[20], coff[21]]));
    let characteristics = u16::from_le_bytes([coff[22], coff[23]]);
    if &coff[..4] != b"PE\0\0"
        || machine != 0x8664
        || sections == 0
        || characteristics & 0x0002 == 0
        || characteristics & 0x2000 != 0
        || optional_size < 152
        || pe + 24 + optional_size + u64::from(sections) * 40 > size
    {
        return Err(BAD);
    }
    let mut optional = [0; 152];
    file.read_exact(&mut optional).map_err(|_| BAD)?;
    if u16::from_le_bytes([optional[0], optional[1]]) != 0x20b
        || u32::from_le_bytes([optional[108], optional[109], optional[110], optional[111]]) < 5
    {
        return Err(BAD);
    }
    // Unlike other data directories, entry 4 addresses a certificate table
    // in the file. Both fields must be zero for the known unsigned asset.
    if optional[144..152] != [0; 8] {
        return Err(CERT);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn pe() -> Vec<u8> {
        let mut data = vec![0u8; 512];
        data[..2].copy_from_slice(b"MZ");
        data[60..64].copy_from_slice(&64u32.to_le_bytes());
        data[64..68].copy_from_slice(b"PE\0\0");
        data[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
        data[70..72].copy_from_slice(&1u16.to_le_bytes());
        data[84..86].copy_from_slice(&240u16.to_le_bytes());
        data[86..88].copy_from_slice(&2u16.to_le_bytes());
        data[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
        data[196..200].copy_from_slice(&16u32.to_le_bytes());
        data
    }

    fn check(data: &[u8]) -> Result<(), &'static str> {
        verify_unsigned_amd64(Cursor::new(data), data.len() as u64)
    }

    #[test]
    fn rejects_non_native_truncated_dll_and_unexpected_certificate() {
        let valid = pe();
        assert!(check(&valid).is_ok());
        for (offset, value) in [(0, 0), (68, 0x4c), (87, 0x20), (196, 1), (232, 1), (236, 1)] {
            let mut bad = valid.clone();
            bad[offset] = value;
            assert!(check(&bad).is_err(), "offset {offset}");
        }
        for limit in [0, 64, 87, 201, 300] {
            assert!(check(&valid[..limit]).is_err());
        }
        let mut bad = valid;
        bad[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(check(&bad).is_err());
    }
}
