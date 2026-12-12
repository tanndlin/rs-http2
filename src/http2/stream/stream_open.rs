use std::str::FromStr;

use crate::{
    http2::{
        connection_state::ConnectionState,
        error::{HTTP2Error, HTTP2ErrorCode, StreamError},
        frames::{
            continuation_frame::ContinuationFrame, data_frame::DataFrame, frame::Frame,
            headers_frame::HeadersFrame, priority_frame::PriorityFrame, rst_frame::RstFrame,
        },
        header_builder::HeaderBuilder,
        stream::{
            http_stream::HTTP2Stream, stream_closed::HTTP2StreamClosed,
            stream_half_closed_remote::HTTP2StreamHalfClosedRemote,
        },
    },
    request::{Method, Request},
    util::handle_request,
};

#[derive(Clone, Debug)]
pub struct HTTP2StreamOpen {
    pub id: u32,
    header_builder: HeaderBuilder,
    pending_request: Option<Box<Request>>,
}

impl HTTP2StreamOpen {
    pub fn new(id: u32) -> Self {
        Self {
            id,
            header_builder: HeaderBuilder::default(),
            pending_request: None,
        }
    }

    pub fn handle_frame(
        self,
        frame: Frame,
        state: &mut ConnectionState,
    ) -> Result<(HTTP2Stream, Vec<Frame>), (HTTP2Stream, HTTP2Error)> {
        match frame {
            Frame::Data(data_frame) => self.handle_data_frame(state, data_frame),
            Frame::Headers(headers_frame) => self.handle_headers_frame(state, headers_frame),
            Frame::Continuation(continuation_frame) => {
                self.handle_continuation_frame(state, continuation_frame)
            }
            Frame::Priority(priority_frame) => self.handle_priority_frame(&priority_frame),
            Frame::RstStream(rst_frame) => self.handle_rst_stream_frame(&rst_frame),
            Frame::WindowUpdate(window_update) => {
                println!("Handling window update frame for stream {}", self.id);
                if let Err(e) = state.update_window(&window_update) {
                    println!("Error updating window: {e:?}");
                    return Err((self.close(false), e));
                }
                Ok((self.into(), vec![]))
            }
            _ => todo!("Open stream received unsupported frame type: {:?}", frame),
        }
    }

    // TODO this should be half-closed remote if end stream is set
    fn handle_data_frame(
        mut self,
        state: &mut ConnectionState,
        data_frame: DataFrame,
    ) -> Result<(HTTP2Stream, Vec<Frame>), (HTTP2Stream, HTTP2Error)> {
        println!("Handling data frame for stream {}", self.id);
        let end_stream = data_frame.header.flags.end_stream;
        let Some(mut req) = self.pending_request.take() else {
            return Err((
                self.close(end_stream),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        req.body.extend(data_frame.data);
        if !end_stream {
            self.pending_request = Some(req);
            return Ok((self.into(), vec![]));
        }

        // Make sure content-length header matches body length if it exists
        if let Some(content_length) = req.headers.get("content-length") {
            let Ok(content_length) = content_length.parse::<usize>() else {
                return Err((
                    self.close(end_stream),
                    HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
                ));
            };

            if content_length != req.body.len() {
                return Err((
                    self.close(end_stream),
                    HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
                ));
            }
        }

        let Some(res) = handle_request(&req, state).ok() else {
            return Err((
                self.close(end_stream),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let mut frames = vec![HeadersFrame::from((&res, &mut *state)).into()];
        frames.push(Frame::Data(DataFrame::from(res)));
        Ok((self.into().server_sent_es(), frames))
    }

    fn handle_headers_frame(
        mut self,
        state: &mut ConnectionState,
        headers_frame: HeadersFrame,
    ) -> Result<(HTTP2Stream, Vec<Frame>), (HTTP2Stream, HTTP2Error)> {
        // If pending_request is already set, this is a trailers HEADERS frame.
        // Trailers don't have pseudo-headers, so skip normal header parsing.
        if let Some(req) = self.pending_request.take() {
            if !headers_frame.header.flags.end_stream {
                return Err((
                    self.close(false),
                    HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
                ));
            }
            let Some(res) = handle_request(&req, state).ok() else {
                return Err((
                    self.close(true),
                    HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
                ));
            };
            let mut frames = vec![HeadersFrame::from((&res, &mut *state)).into()];
            frames.push(Frame::Data(DataFrame::from(res)));
            return Ok((self.into().server_sent_es(), frames));
        }

        self.header_builder
            .new_fragment(headers_frame.header_block_fragment);
        if !headers_frame.header.flags.end_headers {
            state.waiting_for_continuation = Some(self.id);
            return Ok((HTTP2Stream::Open(self), vec![]));
        }

        if let Some(dep) = headers_frame.stream_dependency
            && dep == headers_frame.header.stream_id
        {
            return Err((
                self.close(headers_frame.header.flags.end_stream),
                HTTP2Error::Stream(StreamError {
                    stream_id: headers_frame.header.stream_id,
                    error_code: HTTP2ErrorCode::ProtocolError,
                }),
            ));
        }

        let end_stream = headers_frame.header.flags.end_stream;

        let headers = match self
            .header_builder
            .build(&mut state.decoder, headers_frame.header.stream_id)
        {
            Ok(headers) => headers,
            Err(e) => {
                println!("Error building headers: {e:?}");
                return Err((self.close(end_stream), e));
            }
        };

        let Some(method) = headers.get(":method") else {
            return Err((
                self.close(end_stream),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let Ok(method) = Method::from_str(method) else {
            return Err((
                self.close(end_stream),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let Some(path) = headers.get(":path").map(|path| {
            if path == "/" {
                "/index.html".to_string()
            } else {
                path.clone()
            }
        }) else {
            return Err((
                self.close(false),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let req = Request {
            headers,
            method,
            path,
            stream_id: self.id,
            body: vec![],
        };

        dbg!("Built request from headers frame: {:?}", &req);

        if !end_stream {
            self.pending_request = Some(Box::new(req));
            return Ok((HTTP2Stream::Open(self), vec![]));
        }

        let Ok(res) = handle_request(&req, state) else {
            return Err((
                self.close(end_stream),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let mut frames = vec![HeadersFrame::from((&res, &mut *state)).into()];
        frames.push(Frame::Data(DataFrame::from(res)));

        if end_stream {
            Ok((self.half_close_remote(), frames))
        } else {
            Ok((self.into(), frames))
        }
    }

    fn handle_continuation_frame(
        mut self,
        state: &mut ConnectionState,
        continuation_frame: ContinuationFrame,
    ) -> Result<(HTTP2Stream, Vec<Frame>), (HTTP2Stream, HTTP2Error)> {
        println!("Handling continuation frame for stream {}", self.id);

        if !self.header_builder.waiting_for_continuation() {
            return Err((
                self.close(false),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        }

        self.header_builder
            .new_fragment(continuation_frame.header_block_fragment);
        if !continuation_frame.header.flags.end_headers {
            return Ok((HTTP2Stream::Open(self), vec![]));
        }

        let headers = match self
            .header_builder
            .build(&mut state.decoder, continuation_frame.header.stream_id)
        {
            Ok(headers) => headers,
            Err(e) => {
                println!("Error building headers: {e:?}");
                return Err((self.close(false), e));
            }
        };

        let Some(method) = headers.get(":method") else {
            return Err((
                self.close(false),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let Ok(method) = Method::from_str(method) else {
            return Err((
                self.close(false),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let Some(path) = headers.get(":path").map(|path| {
            if path == "/" {
                "/index.html".to_string()
            } else {
                path.clone()
            }
        }) else {
            return Err((
                self.close(false),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let req = Request {
            headers,
            method,
            path,
            stream_id: self.id,
            body: vec![],
        };

        let Ok(res) = handle_request(&req, state) else {
            return Err((
                self.close(false),
                HTTP2Error::Connection(HTTP2ErrorCode::ProtocolError),
            ));
        };

        let mut frames = vec![HeadersFrame::from((&res, &mut *state)).into()];
        frames.push(Frame::Data(DataFrame::from(res)));

        Ok((self.into(), frames))
    }

    fn handle_priority_frame(
        self,
        priority_frame: &PriorityFrame,
    ) -> Result<(HTTP2Stream, Vec<Frame>), (HTTP2Stream, HTTP2Error)> {
        let id = self.id;
        println!("Got priority frame for stream {id}");

        if priority_frame.stream_dependency == id {
            return Err((
                self.close(false),
                HTTP2Error::Stream(StreamError {
                    stream_id: priority_frame.header.stream_id,
                    error_code: HTTP2ErrorCode::ProtocolError,
                }),
            ));
        }

        Ok((self.into(), vec![]))
    }

    fn handle_rst_stream_frame(
        self,
        rst_frame: &RstFrame,
    ) -> Result<(HTTP2Stream, Vec<Frame>), (HTTP2Stream, HTTP2Error)> {
        let Ok(error_code) = HTTP2ErrorCode::try_from(rst_frame.error_code) else {
            return Ok((self.into(), vec![]));
        };

        println!(
            "Received RST_STREAM frame for stream {}, closing stream",
            self.id
        );
        Err((
            self.close(true),
            HTTP2Error::Stream(StreamError {
                stream_id: rst_frame.header.stream_id,
                error_code,
            }),
        ))
    }

    pub fn close(self, end_stream: bool) -> HTTP2Stream {
        println!("Closing stream: {}", self.id);
        HTTP2StreamClosed::new(self.id, end_stream).into()
    }

    pub fn half_close_remote(self) -> HTTP2Stream {
        HTTP2StreamHalfClosedRemote { id: self.id }.into()
    }

    pub fn into(self) -> HTTP2Stream {
        HTTP2Stream::Open(self)
    }
}
