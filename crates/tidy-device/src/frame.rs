//! Framing of service messages: a 4-byte big-endian length, then a plist.
//!
//! The reader checks the length against a cap before it allocates anything (G2). A 4 GiB length from a
//! hostile or broken peer costs four bytes of reading and no memory.

use tidy_core::DeviceError;

use crate::wire::Wire;

/// Writes one frame: `payload.len()` as 4 bytes big-endian, then `payload`.
///
/// The header and the payload go out in one `send`, so a peer never sees a header without its payload.
pub(crate) async fn write_frame<W: Wire>(wire: &mut W, payload: &[u8]) -> Result<(), DeviceError> {
    let len = u32::try_from(payload.len()).map_err(|_| DeviceError::TooLarge(u32::MAX))?;
    wire.send(&frame(len, payload)).await
}

fn frame(len: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Reads one frame and returns its payload.
///
/// `max` is the largest payload accepted. A longer one is [`DeviceError::TooLarge`], and the payload is
/// not read. A zero length is a protocol error: no service answers with an empty plist.
pub(crate) async fn read_frame<W: Wire>(wire: &mut W, max: u32) -> Result<Vec<u8>, DeviceError> {
    let head = wire.recv(4).await?;
    let head: [u8; 4] = head
        .as_slice()
        .try_into()
        .map_err(|_| DeviceError::Protocol("short frame header".into()))?;
    let len = u32::from_be_bytes(head);
    if len > max {
        return Err(DeviceError::TooLarge(len));
    }
    if len == 0 {
        return Err(DeviceError::Protocol("empty frame".into()));
    }
    let body = wire.recv(len as usize).await?;
    if body.len() != len as usize {
        return Err(DeviceError::Protocol("short frame body".into()));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// An in-memory wire: reads come from `input`, writes go to `sent`.
    struct Mem {
        input: VecDeque<u8>,
        sent: Vec<u8>,
        /// Sizes of every `recv`, to see what the reader asked for.
        asked: Vec<usize>,
    }

    impl Mem {
        fn new(input: &[u8]) -> Self {
            Self {
                input: input.iter().copied().collect(),
                sent: Vec::new(),
                asked: Vec::new(),
            }
        }
    }

    impl Wire for Mem {
        async fn send(&mut self, bytes: &[u8]) -> Result<(), DeviceError> {
            self.sent.extend_from_slice(bytes);
            Ok(())
        }

        async fn recv(&mut self, len: usize) -> Result<Vec<u8>, DeviceError> {
            self.asked.push(len);
            if self.input.len() < len {
                return Err(DeviceError::Gone);
            }
            Ok(self.input.drain(..len).collect())
        }
    }

    fn framed(payload: &[u8]) -> Vec<u8> {
        frame(u32::try_from(payload.len()).unwrap(), payload)
    }

    #[tokio::test]
    async fn length_is_big_endian() {
        let mut w = Mem::new(&[]);
        let payload = vec![7u8; 0x0102];
        write_frame(&mut w, &payload).await.unwrap();
        assert_eq!(&w.sent[..4], &[0, 0, 1, 2]);
        assert_eq!(&w.sent[4..], payload.as_slice());
    }

    #[tokio::test]
    async fn round_trip() {
        let mut w = Mem::new(&framed(b"<plist/>"));
        assert_eq!(read_frame(&mut w, 100).await.unwrap(), b"<plist/>");
    }

    #[tokio::test]
    async fn reads_exactly_one_frame() {
        let mut bytes = framed(b"one");
        bytes.extend(framed(b"two"));
        let mut w = Mem::new(&bytes);
        assert_eq!(read_frame(&mut w, 100).await.unwrap(), b"one");
        assert_eq!(read_frame(&mut w, 100).await.unwrap(), b"two");
    }

    #[tokio::test]
    async fn length_at_the_cap_passes_and_one_over_fails() {
        let mut w = Mem::new(&framed(&[1u8; 16]));
        assert_eq!(read_frame(&mut w, 16).await.unwrap().len(), 16);
        let mut w = Mem::new(&framed(&[1u8; 17]));
        assert_eq!(read_frame(&mut w, 16).await, Err(DeviceError::TooLarge(17)));
    }

    #[tokio::test]
    async fn oversized_length_allocates_nothing() {
        let mut w = Mem::new(&u32::MAX.to_be_bytes());
        assert_eq!(
            read_frame(&mut w, 1 << 20).await,
            Err(DeviceError::TooLarge(u32::MAX))
        );
        // Only the 4-byte header was requested. The body read, which allocates, never happened.
        assert_eq!(w.asked, vec![4]);
    }

    #[tokio::test]
    async fn truncated_header_and_body_fail() {
        let mut w = Mem::new(&[0, 0]);
        assert_eq!(read_frame(&mut w, 100).await, Err(DeviceError::Gone));
        let mut bytes = framed(b"hello");
        bytes.truncate(7);
        let mut w = Mem::new(&bytes);
        assert_eq!(read_frame(&mut w, 100).await, Err(DeviceError::Gone));
    }

    #[tokio::test]
    async fn empty_frame_is_a_protocol_error() {
        let mut w = Mem::new(&0u32.to_be_bytes());
        assert!(matches!(
            read_frame(&mut w, 100).await,
            Err(DeviceError::Protocol(_))
        ));
    }
}
