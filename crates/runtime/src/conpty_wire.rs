//! Bounded private helper protocol, also exercised on Unix.
use std::io::{self, Read, Write};
pub(crate) const MAX_FRAME: usize = 32 * 1024;
pub(crate) fn invalid_io() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid local terminal frame")
}

pub(crate) fn write_frame(w: &mut impl Write, kind: u8, data: &[u8]) -> io::Result<()> {
    let size = data.len().checked_add(1).ok_or_else(invalid_io)?;
    if size > MAX_FRAME {
        return Err(invalid_io());
    }
    w.write_all(&(size as u32).to_le_bytes())?;
    w.write_all(&[kind])?;
    w.write_all(data)?;
    w.flush()
}
/// portable-pty enables PSEUDOCONSOLE_INHERIT_CURSOR. A newly created
/// AgentLink text terminal starts at the origin, with no inherited UI cursor.
/// Respond to the *initial* DSR only, on the local pipe, before accepting any
/// user input. Do not interpret application-generated control sequences later.
/// Reading one byte at a time handles split sequences without consuming
/// bytes from subsequent output.
pub(crate) fn negotiate_startup_cursor(
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> io::Result<Vec<u8>> {
    const QUERY: &[u8] = b"\x1b[6n";
    const RESPONSE: &[u8] = b"\x1b[1;1R";
    let mut prefix = Vec::with_capacity(QUERY.len());
    for expected in QUERY {
        let mut byte = [0u8; 1];
        reader.read_exact(&mut byte)?;
        prefix.push(byte[0]);
        if byte[0] != *expected {
            // On hosts that don't request cursor inheritance, preserve all output.
            return Ok(prefix);
        }
    }
    writer.write_all(RESPONSE)?;
    writer.flush()?;
    Ok(Vec::new())
}

pub(crate) fn read_frame(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut header = [0u8; 4];
    loop {
        match r.read(&mut header[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    r.read_exact(&mut header[1..])?;
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(invalid_io());
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    Ok(Some((body[0], body[1..].to_vec())))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_startup_consumes_only_exact_first_query_and_preserves_other_bytes() -> io::Result<()>
    {
        let mut input = &b"\x1b[6nhello\x1b[6n"[..];
        let mut response = Vec::new();
        assert!(negotiate_startup_cursor(&mut input, &mut response)?.is_empty());
        assert_eq!(response, b"\x1b[1;1R");
        assert_eq!(input, b"hello\x1b[6n");

        for original in [
            &b"Mprompt"[..],
            &b"\x1b[?25hprompt"[..],
            &b"\x1b[5nstatus"[..],
        ] {
            let mut input = original;
            let mut response = Vec::new();
            let mut prefix = negotiate_startup_cursor(&mut input, &mut response)?;
            prefix.extend_from_slice(input);
            assert_eq!(prefix, original);
            assert!(response.is_empty());
        }
        let mut partial = &b"\x1b[6"[..];
        let mut response = Vec::new();
        assert!(negotiate_startup_cursor(&mut partial, &mut response).is_err());
        assert!(response.is_empty());
        Ok(())
    }
    #[test]
    fn frame_preserves_binary_unicode_and_rejects_partial_or_oversized() -> io::Result<()> {
        let mut wire = Vec::new();
        let mut bytes = "中文😀
"
        .as_bytes()
        .to_vec();
        bytes.extend([0, 255, 1]);
        write_frame(&mut wire, 11, &bytes)?;
        write_frame(&mut wire, 12, &0u32.to_le_bytes())?;
        let mut input = wire.as_slice();
        assert_eq!(read_frame(&mut input)?, Some((11, bytes)));
        assert_eq!(
            read_frame(&mut input)?,
            Some((12, 0u32.to_le_bytes().to_vec()))
        );
        assert_eq!(read_frame(&mut input)?, None);
        assert!(write_frame(&mut Vec::new(), 1, &vec![0; MAX_FRAME]).is_err());
        let mut oversize = ((MAX_FRAME + 1) as u32).to_le_bytes().to_vec();
        oversize.push(1);
        assert!(read_frame(&mut oversize.as_slice()).is_err());
        assert!(read_frame(&mut &[3, 0, 0, 0, 1][..]).is_err());
        Ok(())
    }
}
