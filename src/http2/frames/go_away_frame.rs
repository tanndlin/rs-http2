use crate::{
    encode_to::EncodeTo,
    http2::{
        error::{HTTP2Error, HTTP2ErrorCode},
        frames::frame::{FrameHeader, FrameType},
    },
};

#[derive(Debug)]
pub struct GoAwayFrame {
    pub header: FrameHeader<u8>,
    pub last_stream_id: u32, // 31 bits
    pub error_code: u32,
    pub data: Vec<u8>,
}

impl TryFrom<&[u8]> for GoAwayFrame {
    type Error = HTTP2Error;

    fn try_from(buf: &[u8]) -> Result<Self, Self::Error> {
        let header = FrameHeader::try_from(buf)?;
        let n = u32::from_be_bytes(buf[9..13].try_into().unwrap());
        let last_stream_id = n & 0x7FFF_FFFF;
        let error_code = u32::from_be_bytes(buf[13..17].try_into().unwrap());

        let data_len = header.length as usize - 8;
        let data = buf[17..17 + data_len].to_vec();

        Ok(Self {
            header,
            last_stream_id,
            error_code,
            data,
        })
    }
}

impl GoAwayFrame {
    pub fn new(error_code: HTTP2ErrorCode, last_stream_id: u32) -> Self {
        Self {
            header: FrameHeader {
                length: 8,
                frame_type: FrameType::GoAway,
                flags: 0,
                stream_id: 0,
            },
            last_stream_id: last_stream_id & 0x7FFF_FFFF,
            error_code: error_code as u32,
            data: vec![], // TODO
        }
    }
}

impl EncodeTo for GoAwayFrame {
    fn encode_to(self, buf: &mut Vec<u8>) {
        self.header.encode_to(buf);
        buf.extend(self.last_stream_id.to_be_bytes());
        buf.extend(self.error_code.to_be_bytes());
        buf.extend(self.data);
    }
}
