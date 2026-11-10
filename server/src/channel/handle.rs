// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::result::Result;
use std::str;
use std::sync::Arc;
use std::time::Duration;

use sonic::{Context as _, Executor, Leveled as _};

use super::message::{
    ChannelMessageModeControl, ChannelMessageModeIngest, ChannelMessageModeSearch,
    ChannelMessageResult,
};
use super::mode::ChannelMode;
use super::statistics::CLIENTS_CONNECTED;
use crate::LINE_FEED;

pub struct ChannelHandle {
    pub app_conf: Arc<crate::Config>,
    pub executor: Executor,
}

enum ChannelHandleError {
    Closed,
    InvalidMode,
    AuthenticationRequired,
    AuthenticationFailed,
    NotRecognized,
    TimedOut,
    ConnectionAborted,
    Interrupted,
    Unknown,
}

const BUFFER_SIZE: usize = 20000;
const MAX_LINE_SIZE: usize = BUFFER_SIZE - BUFFER_LINE_SEPARATOR.len_utf8();
const TCP_TIMEOUT_NON_ESTABLISHED: u64 = 10;
const PROTOCOL_REVISION: u8 = 1;
const BUFFER_LINE_SEPARATOR: char = '\n';

const CONNECTED_BANNER: &str = concat!(
    "CONNECTED <",
    env!("CARGO_PKG_NAME"),
    " v",
    env!("CARGO_PKG_VERSION"),
    ">"
);

impl ChannelHandleError {
    pub fn to_str(&self) -> &'static str {
        match *self {
            ChannelHandleError::Closed => "closed",
            ChannelHandleError::InvalidMode => "invalid_mode",
            ChannelHandleError::AuthenticationRequired => "authentication_required",
            ChannelHandleError::AuthenticationFailed => "authentication_failed",
            ChannelHandleError::NotRecognized => "not_recognized",
            ChannelHandleError::TimedOut => "timed_out",
            ChannelHandleError::ConnectionAborted => "connection_aborted",
            ChannelHandleError::Interrupted => "interrupted",
            ChannelHandleError::Unknown => "unknown",
        }
    }
}

impl ChannelHandle {
    pub fn client(&self, mut stream: TcpStream) {
        // Configure stream (non-established)
        self.configure_stream(&stream, false);

        // Send connected banner
        write!(stream, "{}{}", CONNECTED_BANNER, LINE_FEED).expect("write failed");

        // Increment connected clients count
        *CLIENTS_CONNECTED.write().unwrap() += 1;

        struct AutoDecrement<'a>(&'a std::sync::RwLock<u32>);

        impl<'a> Drop for AutoDecrement<'a> {
            fn drop(&mut self) {
                *self.0.write().unwrap() -= 1
            }
        }

        // Auto-decrement connected clients count when this finishes.
        // NOTE: Works even when code panics, as long as `panic = "unwind"`.
        let _slot_guard = AutoDecrement(&CLIENTS_CONNECTED);

        // Ensure channel mode is set
        match self.ensure_start(&stream) {
            Ok(mode) => {
                // Configure stream (established)
                self.configure_stream(&stream, true);

                // Send started acknowledgement (with environment variables)
                write!(
                    stream,
                    "STARTED {mode} protocol({PROTOCOL_REVISION}) buffer({BUFFER_SIZE})",
                )
                .expect("write failed");

                // Inform if experimental features are enabled
                #[cfg(feature = "experimental-api")]
                write!(
                    stream,
                    " caps(dynamic-config,info-reset,preset-bulk-load,push-capacity,push-multipart,push-new,push-noindex,trigger-compact,trigger-flush)"
                )
                .expect("write failed");

                // End started acknowledgement
                write!(stream, "{LINE_FEED}").expect("write failed");

                self.handle_stream(mode, stream)
                    .unwrap_or_else(|error| sonic::log!(error.context("Closing channel thread")));
            }
            Err(err) => match write!(stream, "ENDED {}{}", err.to_str(), LINE_FEED) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::BrokenPipe => {}
                Err(err) => panic!("write failed: {err:?}"),
            },
        }
    }

    fn configure_stream(&self, stream: &TcpStream, is_established: bool) {
        let tcp_timeout = if is_established {
            self.app_conf.channel.tcp_timeout
        } else {
            TCP_TIMEOUT_NON_ESTABLISHED
        };

        assert!(stream.set_nodelay(true).is_ok());

        assert!(
            stream
                .set_read_timeout(Some(Duration::new(tcp_timeout, 0)))
                .is_ok()
        );
        assert!(
            stream
                .set_write_timeout(Some(Duration::new(tcp_timeout, 0)))
                .is_ok()
        );
    }

    fn handle_stream(&self, mode: ChannelMode, mut stream: TcpStream) -> Result<(), sonic::Error> {
        // Initialize packet buffer
        // TODO(perf): Rework to use index lookup instead of byte-per-byte processing.
        let mut ring_buffer: VecDeque<u8> = VecDeque::with_capacity(BUFFER_SIZE);

        // TODO(perf): Differenciate chunk size (this buffer) from max line
        //   buffer (ring buffer above) and bench if performance is better with
        //   a small chunk buffer but a large ring buffer. IMO(@RemiBardon) it
        //   could be.
        let mut read = [0; BUFFER_SIZE];

        // Wait for incoming messages
        'handler: loop {
            match stream.read(&mut read) {
                Ok(n) => {
                    // Should close?
                    if n == 0 {
                        break 'handler Ok(());
                    }

                    let read = &read[..n];

                    let (mut chunk, mut read_remaining) =
                        read.split_at(read.len().min(BUFFER_SIZE - ring_buffer.len()));

                    // Add chunk to buffer
                    ring_buffer.extend(chunk);
                    assert!(ring_buffer.len() <= BUFFER_SIZE);

                    // Handle full lines from buffer (keep the last incomplete line in buffer)
                    {
                        let mut processed_line = Vec::with_capacity(MAX_LINE_SIZE);

                        while let Some(byte) = ring_buffer.pop_front() {
                            // Commit line and start a new one?
                            if byte == BUFFER_LINE_SEPARATOR as u8 {
                                if self.on_message(&mode, &stream, &processed_line)
                                    == ChannelMessageResult::Close
                                {
                                    // Should close?
                                    break 'handler Ok(());
                                }

                                // Important: clear the contents of the line, as it has just been \
                                //   processed.
                                processed_line.clear();

                                (chunk, read_remaining) = read_remaining.split_at(
                                    read_remaining.len().min(BUFFER_SIZE - ring_buffer.len()),
                                );

                                // Add chunk to buffer
                                ring_buffer.extend(chunk);
                                assert!(ring_buffer.len() <= BUFFER_SIZE);
                            } else {
                                // Append current byte to processed line
                                processed_line.push(byte);
                            }
                        }

                        // Incomplete line remaining? Put it back in buffer.
                        if !processed_line.is_empty() {
                            ring_buffer.extend(processed_line);
                            assert!(ring_buffer.len() <= BUFFER_SIZE);
                        }
                    }

                    // Check for buffer overflow.
                    // NOTE: To avoid a needless read of `MAX_LINE_SIZE` bytes,
                    //   we also ensure there is enough space for the line
                    //   separator. If there isn’t, next loop cycle will abort
                    //   because the line is too long anyway.
                    if (ring_buffer.len() + read_remaining.len()) <= MAX_LINE_SIZE {
                        ring_buffer.extend(read_remaining);
                    } else {
                        // Do not continue, as there is too much pending data
                        // in the buffer. Most likely the client does not
                        // implement a proper back-pressure management system,
                        // thus we terminate it.

                        #[derive(Debug, thiserror::Error)]
                        #[error(
                            "Buffer overflow: Separator {BUFFER_LINE_SEPARATOR:?} not found after {1} bytes (read {0})"
                        )]
                        struct BufferOverflow(usize, usize);

                        break 'handler Err(BufferOverflow(
                            ring_buffer.len() + read_remaining.len(),
                            ring_buffer.len(),
                        ))
                        .as_warn();
                    }
                }
                Err(err) => break 'handler Err(sonic::Error::from(err)),
            }
        }
    }

    fn ensure_start(&self, mut stream: &TcpStream) -> Result<ChannelMode, ChannelHandleError> {
        #[allow(clippy::never_loop)]
        loop {
            let mut read = [0; MAX_LINE_SIZE];

            match stream.read(&mut read) {
                Ok(n) => {
                    if n == 0 {
                        return Err(ChannelHandleError::Closed);
                    }

                    let mut parts = str::from_utf8(&read[0..n])
                        .unwrap_or("")
                        .split_ascii_whitespace();

                    if parts.next().unwrap_or("").to_ascii_uppercase().as_str() == "START" {
                        if let Some(res_mode) = parts.next() {
                            tracing::trace!("Got mode response: {res_mode}");

                            // Extract mode
                            if let Ok(mode) = ChannelMode::from_str(res_mode) {
                                // Check if authenticated?
                                if let Some(ref auth_password) = self.app_conf.channel.auth_password
                                {
                                    if let Some(provided_auth) = parts.next() {
                                        // Compare provided password with configured password
                                        if provided_auth != auth_password {
                                            tracing::warn!("Password provided, but does not match");

                                            return Err(ChannelHandleError::AuthenticationFailed);
                                        }
                                    } else {
                                        tracing::warn!("No password provided, but one required");

                                        // No password was provided, but we require one
                                        return Err(ChannelHandleError::AuthenticationRequired);
                                    }
                                }

                                return Ok(mode);
                            }
                        }

                        return Err(ChannelHandleError::InvalidMode);
                    }

                    return Err(ChannelHandleError::NotRecognized);
                }
                Err(err) => {
                    let err_reason = match err.kind() {
                        ErrorKind::TimedOut => ChannelHandleError::TimedOut,
                        ErrorKind::ConnectionAborted => ChannelHandleError::ConnectionAborted,
                        ErrorKind::Interrupted => ChannelHandleError::Interrupted,
                        _ => ChannelHandleError::Unknown,
                    };

                    return Err(err_reason);
                }
            }
        }
    }

    #[tracing::instrument(
        level = "info",
        skip_all, fields(%mode, verb = tracing::field::Empty, event_id = tracing::field::Empty),
    )]
    fn on_message(
        &self,
        mode: &ChannelMode,
        stream: &TcpStream,
        message_slice: &[u8],
    ) -> ChannelMessageResult {
        use crate::channel::message::ChannelMessageMode as _;

        match mode {
            ChannelMode::Search => ChannelMessageModeSearch {
                executor: &self.executor,
                search_config: &self.app_conf.sonic.search,
                normalization_config: &self.app_conf.sonic.normalization,
                tokenization_config: &self.app_conf.sonic.tokenization,
                stopwords_config: &self.app_conf.sonic.stopwords,
            }
            .on(stream, message_slice),
            ChannelMode::Ingest => ChannelMessageModeIngest {
                executor: &self.executor,
                normalization_config: &self.app_conf.sonic.normalization,
                tokenization_config: &self.app_conf.sonic.tokenization,
                stopwords_config: &self.app_conf.sonic.stopwords,
            }
            .on(stream, message_slice),
            ChannelMode::Control => ChannelMessageModeControl {
                executor: &self.executor,
            }
            .on(stream, message_slice),
        }
    }
}
