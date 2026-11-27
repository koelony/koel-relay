use iroh::endpoint::{RecvStream, SendStream};

use crate::{Error, MAX_PAYLOAD_BYTES, transport_error};

// Preserve wire compatibility with the initial proof of concept.
pub(crate) const ALPN: &[u8] = b"koel-connect/1";
const VERSION: u8 = 1;
const HEADER_BYTES: usize = 6;

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Kind {
    Hello = 1,
    Ready = 2,
    Request = 3,
    Result = 4,
    HandlerFailed = 5,
}

impl Kind {
    fn max_size(self) -> usize {
        match self {
            Self::Request | Self::Result => MAX_PAYLOAD_BYTES,
            _ => 0,
        }
    }
}

pub(crate) async fn write(send: &mut SendStream, kind: Kind, data: &[u8]) -> Result<(), Error> {
    if data.len() > kind.max_size() {
        return Err(Error::TooLarge);
    }

    let mut header = [VERSION, kind as u8, 0, 0, 0, 0];
    header[2..].copy_from_slice(&(data.len() as u32).to_be_bytes());
    send.write_all(&header).await.map_err(transport_error)?;
    send.write_all(data).await.map_err(transport_error)?;
    Ok(())
}

pub(crate) async fn read(recv: &mut RecvStream, expected: &[Kind]) -> Result<(u8, Vec<u8>), Error> {
    let mut header = [0; HEADER_BYTES];
    recv.read_exact(&mut header)
        .await
        .map_err(transport_error)?;
    let [version, tag, a, b, c, d] = header;
    let len = u32::from_be_bytes([a, b, c, d]) as usize;
    let kind = expected
        .iter()
        .find(|kind| **kind as u8 == tag)
        .ok_or(Error::InvalidFrame)?;
    if version != VERSION || len > kind.max_size() {
        return Err(Error::InvalidFrame);
    }

    let mut data = vec![0; len];
    recv.read_exact(&mut data).await.map_err(transport_error)?;
    Ok((tag, data))
}
