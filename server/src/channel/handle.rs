// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::result::Result;
use std::str;
use std::sync::Arc;
use std::time::{Duration, Instant};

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
    pub fn client(&mut self, mut stream: TcpStream) {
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
                    " caps(dynamic-config,info-reset,preset-bulk-load,push-capacity,push-multipart,push-new,push-noindex,push-ts,trigger-compact,trigger-flush)"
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

    #[tracing::instrument(level = "info", skip_all, fields(%mode, peer = %stream.peer_addr()?))]
    fn handle_stream(
        &mut self,
        mode: ChannelMode,
        mut stream: TcpStream,
    ) -> Result<(), sonic::Error> {
        const SEP: u8 = BUFFER_LINE_SEPARATOR as u8;

        #[derive(Debug, thiserror::Error)]
        #[error("Buffer overflow: Separator {BUFFER_LINE_SEPARATOR:?} not found after {0} bytes")]
        struct BufferOverflow(usize);

        // Fixed size, never grows. Use `vec![0u8; BUFFER_SIZE].into_boxed_slice()`
        // instead if BUFFER_SIZE is too large for the stack.
        let mut buf = [0u8; BUFFER_SIZE];
        let mut len = 0; // number of valid bytes in `buf`

        let mut period_start = Instant::now();
        let mut waiting_time_total = Duration::ZERO;
        let mut working_time_total = Duration::ZERO;
        let mut period_total = &mut waiting_time_total;

        let res = 'handler: loop {
            // Never read more than the free space. `buf[len..]` is non-empty here,
            // because we error out below whenever the buffer is full, so a
            // 0-byte read really means EOF.
            let n = match tracing::info_span!("tcp_read").in_scope(|| stream.read(&mut buf[len..]))
            {
                Ok(0) => break 'handler Ok(()),
                Ok(n) => n,
                Err(error) => break 'handler Err(error).as_error(),
            };

            {
                let now = Instant::now();
                *period_total += now.duration_since(period_start);
                period_start = now;
                period_total = &mut working_time_total;
            }

            let mut cursor = len; // the old tail has no separator, skip it
            len += n;

            let mut line_start = 0;
            while let Some(p) = buf[cursor..len].iter().position(|&b| b == SEP) {
                let line_end = cursor + p;

                if self.on_message(&mode, &stream, &buf[line_start..line_end])
                    == ChannelMessageResult::Close
                {
                    break 'handler Ok(());
                }

                line_start = line_end + BUFFER_LINE_SEPARATOR.len_utf8();
                cursor = line_start;
            }

            // Move the incomplete tail to the front.
            buf.copy_within(line_start..len, 0);
            len -= line_start;

            // Buffer full and still no separator: the line can't fit with its separator.
            if len == BUFFER_SIZE {
                break 'handler Err(BufferOverflow(len)).as_warn();
            }

            {
                let now = Instant::now();
                *period_total += now.duration_since(period_start);
                period_start = now;
                period_total = &mut waiting_time_total;
            }
        };

        {
            let now = Instant::now();
            *period_total += now.duration_since(period_start);
        }

        tracing::warn!(
            "waiting: {waiting_time_total:?}, working: {working_time_total:?}, working/waiting: {}",
            working_time_total.div_duration_f32(waiting_time_total)
        );

        res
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
        &mut self,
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
                executor: &mut self.executor,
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
