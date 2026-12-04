//! How bytes travel between two devices: length-prefixed frames, with payloads padded to a few
//! fixed sizes.
//!
//! Padding matters because Tor hides who is talking, not how much: without it, the size of each
//! frame would tell an observer of either end's connection a short reply from a photo. Padded,
//! every frame is one of a handful of sizes.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The largest frame either side will send or accept. Larger content is split by the layer above.
pub const MAX_FRAME_LEN: usize = 256 * 1024;
/// The smallest padded size: fits a typical text message.
const MIN_BUCKET: usize = 512;
/// Above this, sizes go up in steps of this much rather than doubling.
const LINEAR_STEP: usize = 16 * 1024;
const LEN_PREFIX: usize = 4;

/// What can go wrong reading or writing frames.
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    /// A frame, or a payload to be framed, is larger than [`MAX_FRAME_LEN`].
    #[error("frame too large")]
    TooLarge,
    /// The bytes don't follow the format: a bad length, or padding that isn't padding.
    #[error("malformed frame")]
    Malformed,
    /// The connection closed cleanly between frames.
    #[error("connection closed")]
    Closed,
    /// The connection failed.
    #[error("connection error: {0}")]
    Io(#[from] std::io::Error),
}

/// The size a payload of `len` bytes is padded to, counting its length prefix: 512 bytes
/// doubling up to 16 KiB, then the next multiple of 16 KiB.
pub fn padded_len(len: usize) -> Result<usize, WireError> {
    let needed = len.checked_add(LEN_PREFIX).ok_or(WireError::TooLarge)?;
    if needed > MAX_FRAME_LEN {
        return Err(WireError::TooLarge);
    }
    let mut bucket = MIN_BUCKET;
    while bucket < needed && bucket < LINEAR_STEP {
        bucket = bucket.saturating_mul(2);
    }
    if bucket >= needed {
        return Ok(bucket);
    }
    Ok(needed.div_ceil(LINEAR_STEP).saturating_mul(LINEAR_STEP))
}

/// Pads `payload`: its length, the payload, then zeros up to the bucket size.
pub fn pad(payload: &[u8]) -> Result<Vec<u8>, WireError> {
    let total = padded_len(payload.len())?;
    let len = u32::try_from(payload.len()).map_err(|_| WireError::TooLarge)?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out.resize(total, 0);
    Ok(out)
}

/// Recovers the payload from padded bytes. Refuses anything [`pad`] would not have produced, so
/// there is exactly one encoding of each payload.
pub fn unpad(padded: &[u8]) -> Result<&[u8], WireError> {
    let (prefix, rest) = padded.split_at_checked(LEN_PREFIX).ok_or(WireError::Malformed)?;
    let len = u32::from_be_bytes(prefix.try_into().map_err(|_| WireError::Malformed)?) as usize;
    let (payload, padding) = rest.split_at_checked(len).ok_or(WireError::Malformed)?;
    if padded_len(len).map_err(|_| WireError::Malformed)? != padded.len() || padding.iter().any(|b| *b != 0) {
        return Err(WireError::Malformed);
    }
    Ok(payload)
}

/// Writes one frame: a four-byte big-endian length, then the bytes.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &[u8]) -> Result<(), WireError> {
    if frame.len() > MAX_FRAME_LEN {
        return Err(WireError::TooLarge);
    }
    let len = u32::try_from(frame.len()).map_err(|_| WireError::TooLarge)?;
    // One buffer, one write: the length never travels in a packet of its own.
    let mut out = Vec::with_capacity(frame.len().saturating_add(LEN_PREFIX));
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(frame);
    writer.write_all(&out).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads one frame. The length is checked before anything is allocated, so a peer can't make us
/// reserve memory by claiming a huge frame.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, WireError> {
    let mut prefix = [0u8; LEN_PREFIX];
    match reader.read_exact(&mut prefix).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(WireError::Closed),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(prefix) as usize;
    if len > MAX_FRAME_LEN {
        return Err(WireError::TooLarge);
    }
    let mut frame = vec![0u8; len];
    match reader.read_exact(&mut frame).await {
        Ok(_) => Ok(frame),
        // Closing in the middle of a frame is not a clean close.
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Err(WireError::Malformed),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn padding_hides_length_within_a_bucket() {
        assert_eq!(pad(b"").unwrap().len(), 512);
        assert_eq!(pad(b"hi").unwrap().len(), 512);
        assert_eq!(pad(&[1; 508]).unwrap().len(), 512);
        assert_eq!(pad(&[1; 509]).unwrap().len(), 1024);
        assert_eq!(pad(&[1; 16 * 1024 - 4]).unwrap().len(), 16 * 1024);
        assert_eq!(pad(&[1; 16 * 1024]).unwrap().len(), 32 * 1024);
        assert_eq!(pad(&[1; 40_000]).unwrap().len(), 48 * 1024);
        assert_eq!(pad(&vec![1; MAX_FRAME_LEN - 4]).unwrap().len(), MAX_FRAME_LEN);
        assert!(matches!(pad(&vec![1; MAX_FRAME_LEN - 3]), Err(WireError::TooLarge)));
    }

    #[test]
    fn padding_round_trips_and_has_one_encoding() {
        for len in [0usize, 1, 507, 508, 509, 4000, 16_380, 16_381, 70_000] {
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let padded = pad(&payload).unwrap();
            assert_eq!(unpad(&padded).unwrap(), &payload[..]);
        }
        let mut padded = pad(b"hello").unwrap();
        *padded.last_mut().unwrap() = 1;
        assert!(matches!(unpad(&padded), Err(WireError::Malformed)));
        let mut longer = pad(b"hello").unwrap();
        longer.extend_from_slice(&[0; 512]);
        assert!(matches!(unpad(&longer), Err(WireError::Malformed)));
        assert!(matches!(unpad(&[0, 0]), Err(WireError::Malformed)));
        assert!(matches!(unpad(&[0, 0, 4, 0, 1]), Err(WireError::Malformed)));
    }

    #[tokio::test]
    async fn frames_round_trip_in_order() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let big = vec![9u8; 100_000];
        let send = big.clone();
        let writer = tokio::spawn(async move {
            write_frame(&mut a, b"one").await.unwrap();
            write_frame(&mut a, b"").await.unwrap();
            write_frame(&mut a, &send).await.unwrap();
        });
        assert_eq!(read_frame(&mut b).await.unwrap(), b"one");
        assert_eq!(read_frame(&mut b).await.unwrap(), b"");
        assert_eq!(read_frame(&mut b).await.unwrap(), big);
        writer.await.unwrap();
        assert!(matches!(read_frame(&mut b).await, Err(WireError::Closed)));
    }

    #[tokio::test]
    async fn refuses_oversized_and_truncated_frames() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        assert!(matches!(write_frame(&mut a, &vec![0; MAX_FRAME_LEN + 1]).await, Err(WireError::TooLarge)));
        // A peer claiming a frame of four gigabytes is refused before any of it is read.
        a.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
        assert!(matches!(read_frame(&mut b).await, Err(WireError::TooLarge)));

        let (mut a, mut b) = tokio::io::duplex(1024);
        a.write_all(&[0, 0, 0, 10, 1, 2, 3]).await.unwrap();
        drop(a);
        assert!(matches!(read_frame(&mut b).await, Err(WireError::Malformed)));
    }
}
